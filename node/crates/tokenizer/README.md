# swarm-tokenizer

One tokeniser, two targets. The PC turns its documents into terms with this
crate (native) and the cloud turns a question into terms with the same code
(WebAssembly), so a Bloom filter built on one side can be queried on the other.
RFC 0002 sections 3.2, 9.3 and 14. No file, network, clock or randomness is
used anywhere in the crate.

Behaviour is a contract. `tests/vectors.json` is that contract; the native
tests and the WebAssembly test both assert against it. `TOKENIZER_VERSION`
(in `src/lib.rs`) names it.

## Public API

| Item | What it does |
|---|---|
| `tokenize_document(text) -> Vec<Token>` | Terms in text order, repeats kept. `Token` = `term`, `start`/`end` byte offsets into `normalize(text)`, `rare` flag. |
| `tokenize_query(text) -> Vec<Token>` | The same rules, each term kept once (first occurrence). |
| `is_identifier_like(term)` | The rare-term classifier. |
| `normalize`, `fold` | NFKC; NFKC + full case fold + NFKC. |
| `keyed_hash(key, term)` / `keyed_hash64` | HMAC-SHA-256, truncated. Leaves the device. |
| `stable_hash64(bytes)` / `term_hash64(term)` | FNV-1a 64, local bookkeeping only. |
| `Bloom` | Sizing, insert, contains, serialise, parse, `contains_serialized`. |

The WebAssembly layer (feature `wasm`) exports only what the router needs:
`tokenize_query`, `rare_query_terms`, `classify_term`, `keyed_hash`,
`stable_hash64`, `bloom_contains`, `tokenizer_version`.

## The rules

Everything below is implemented once and applied to documents and queries
alike. Worked examples are in `tests/vectors.json`.

1. **Normalise.** Remove invisible formatting characters (soft hyphen,
   ZWNJ, ZWJ, directional marks, word joiner, BOM; not the zero width space,
   which is a word break), then Unicode NFKC. Offsets refer to this text.
   Case is kept at this stage, because `getUserById` needs its capitals.
2. **Segment** by Unicode word boundaries (UAX #29). Spaces, punctuation,
   symbols and emoji separate words and are dropped.
3. **Runs.** Two words joined by exactly one of `-` `@` `/` `\` `.` `_` `:`
   or `::` with no spaces form one run: `kebab-case`, `a@b.com`,
   `src/lib/foo.rs`, `foo::bar`, `key:value`. Trailing and leading
   separators are not part of a run. `foo - bar`, `foo--bar`, `foo.` and
   `.foo` yield `foo`, `bar`.
4. **Cut a run into parts** at `_ . , : ; - @ / \` and the middle dot,
   at lower-to-upper case changes (`get|User|By|Id`), before the last capital
   of an acronym followed by lowercase (`HTTP|Server`), and between letters
   and digits (`sha|256`, `Server|2`).
5. **Emit.** A run that was cut yields its whole token first (case folded,
   separators kept: `get_user_by_id`, `inv-2029-00418`, `john.doe@example.com`)
   and then each part. A run that was not cut yields one term, the word.
   A part that is a single letter is dropped when there are other parts
   (`x86_64` gives `x86_64`, `86`, `64`; `iPhone` gives `iphone`, `phone`). A
   single-letter word standing alone is kept (`C`, `R`, `x`).
6. **Fold** each term: NFKC, Unicode full default case fold, NFKC.
   `Straße`, `STRASSE` and `strasse` are one term.
7. **Drop** any term longer than 128 UTF-8 bytes after folding (blobs, not
   words).

Decisions on the awkward cases, and why:

- **Apostrophes** (`'` and `’`) inside a word join it and also cut it:
  `don't` gives `dont` and `don`; `O'Brien` gives `obrien` and `brien`;
  `John's` gives `johns` and `john`. A search for the name, the possessive or
  the apostrophe-less spelling all hit.
- **Numbers with thousands separators** (`1,234,567.89`) become one term with
  the commas removed (`1234567.89`), so `1234567` and `1,234,567` meet. No
  parts. Other separators (`1.234,56`, `1_000_000`) are ordinary runs: whole
  plus parts. Digits of other scripts are not rewritten to ASCII.
- **Version strings** (`v1.2.3`, `10.4.2-beta.1`): whole token plus numeric
  parts. A leading `v` is not stripped, so a query `1.2.3` matches a document
  `v1.2.3` through the parts `1`, `2`, `3`, not through the whole token.
- **File names** (`report.pdf`, `archive.tar.gz`, `.gitignore`): the whole
  name and its pieces; a leading dot is dropped (`gitignore`), because the
  segmentation drops it.
- **Email addresses**: the whole address, folded, then local-part pieces and
  domain pieces. **Paths and URLs** behave the same way: `/`, `.`, `:` join,
  and `?`, `&`, `=`, `#` end a run.
- **Identifiers such as `INV-2029-00418`**: whole token plus `inv`, `2029`,
  `00418`. A query for any of the four forms matches.
- **Dates and times** (`2024-01-05`, `12:30`): whole plus numeric parts; none is rare.
- **Acronym rule side effects.** `IPv4` gives `ipv4`, `pv`, `4`, and `ABc`
  gives `abc`, `bc`: the rule that makes `HTTPServer` split cannot tell them
  apart. The whole token is always present, so exact search is unaffected.
- **Symbols are not terms.** `C++` and `C#` give `c`. `@alice` and
  `#tag` give `alice` and `tag`.
- **Scripts without spaces** (Han, Hiragana, Katakana, Thai, Lao, Khmer,
  Myanmar, Bopomofo): each unbroken run becomes overlapping character
  bigrams (`我爱猫咪` gives `我爱`, `爱猫`, `猫咪`). A run of exactly one
  character is kept as that character. Punctuation and spaces end a run.
  Mixed text works: `iPhone手机` gives `iphone`, `phone`, `手机`; `2024年`
  gives `2024`, `年`. Bigrams are never rare. Known limitation: a one-character
  query word inside a longer run (`猫` in `我爱猫咪`) does not match, because
  the document only has bigrams.
- **Hangul, Cyrillic, Arabic, Hebrew, Indic, Greek** use spaces and follow
  the ordinary word rules; no stemming or morphology is attempted.

## Rare terms

`is_identifier_like` marks the terms the router treats specially: exact
identifiers (error codes, ticket and part numbers, function and file names)
that a question can be routed on. It runs on each run's surface text, so it
sees `2024-03-15` or `12:30pm` whole, with separators and capitals. It works
in two stages (tokenizer version 2).

**Stage 1, veto.** A term with at least one digit that consists only of digit
groups (any script), separators (`- . , : ; / _ ·`, apostrophe, space) and
the following ASCII letter groups is never rare, whatever its length:

- nothing else: numbers, decimals, versions without a letter (`1.2.3`),
  IP addresses, phone and card numbers, page ranges, ratios (`16:9`, `24/7`),
  and every numeric date or time (`2024-03-15`, `15/03/2024`, `12:30:15.123`);
- after digits: ordinals, am/pm, time zones and common units (`1st`, `5pm`,
  `10kg`, `3.5mm`, `2.5GB`, `100ms`, `100USD`);
- before digits: `q h w wk fy cy p pp pg` and currency codes (`Q3`, `H1`,
  `FY2024`, `pp12-14`, `USD1000`), so `2024Q3` and `Q3-2024` go;
- between digits: `t`, `x`, `e` (`2024-03-15T10:15:22Z`, `1920x1080`, `1e10`);
- month and weekday names anywhere (`15-Mar-2024`, `March-2024`).

The tables are in `src/classify.rs`. Any other letter group (`INV`, `AB`, `v`,
`fffe`) means the term is not numeric text and goes to stage 2. A term that
starts `0x` is never vetoed. The tokeniser removes symbols before
classification, so `$1,234.50`, `50%` and `+1-555-123-4567` arrive as plain
numbers.

**Stage 2, signals.** A term is rare if any of:

- it has letters and digits and is at least four characters long (`sha256`,
  `INV-2029-00418`, `v2.14.3`, `0x10`; not `v2`, `h2`, `q3`, `ec2`);
- it contains `_`, `@`, `/` or `\`;
- it has a dot between characters and letters, unless every piece is a single
  character (`report.pdf` yes, `e.g` no);
- it has three or more hyphen-separated pieces (`kebab-case-name` yes,
  `well-known` no);
- it has a capital after the first letter together with a lowercase letter
  (`getUserById`, `iPhone`, `McDonald`; not `NASA`, not `Hello`);
- it is twenty or more characters long.

The tokeniser applies it to each term's source text before folding, so the
`rare` flag on a `Token` sees the original capitals. Calling it on an already
folded term works for every signal except the capitals. The classifier does not
look at how common a term is; the node's document-frequency filter does
(RFC 0002 section 9.3). The parts of an identifier are classified separately:
`INV-2024-00817` is rare, its part `00817` is not.

Judgement calls (the owner may overrule; each is one table entry or one line
in `classify.rs`):

- Bare digit strings are dropped at any length (`1234567`, `9876543210`), even
  when they are order or serial numbers. A question about such a number is
  served by the keyword index, not the Bloom lane. This also keeps card, phone
  and national-id numbers out of what leaves the device (RFC 0002 section 9.5).
- Letters and digits shorter than four characters are dropped (`v2`, `a1`,
  `h2o`, `2fa`, `mp3`, `Qt5`, ICD-style `I10`); `E11.9` stays.
- Kept: semantic versions with a `v` (`v2.14.3`); e-mail-like and host-like
  tokens (`john.doe@example.com`, `example.com`), since they are exactly the
  exact-match identifiers the lane is for, with the section 9.5 caveat that
  the key holder can test guesses; file names and paths.
- Dropped by the same rule: IPv4 addresses, and any part code made only of
  month or weekday names and numbers (`MAR-15`, `Mon-15`).
- Not changed: hyphen compounds such as `mother-in-law` (three pieces) are
  still rare; so are `and/or` and `w/o`.

`tests/classifier_table.rs` holds about 250 tokens with the expected decision,
plus property tests that digit-only, separator-joined and date/time-shaped
terms are never rare. `tests/vectors.json` carries the same rows for the
WebAssembly test.

### Effect (version 1 against version 2)

Version 2 removes number-like terms (float literals, digit runs, `2m`) from
the rare set; no term became rare. Code- and JSON-heavy text, rich in float
literals, loses the most; prose loses fewer. Many remaining rare terms are
ordinary code member accesses (`prev.find`, `s.id`); the node's
document-frequency filter is what thins those.

## Hashing

- **Keyed**: `HMAC-SHA-256(key, utf8(term))`, first 16 bytes. Any key length.
  The term must already be a tokeniser output. `keyed_hash64` is the first 8
  bytes as a big-endian integer.
- **Stable**: FNV-1a 64-bit over the UTF-8 bytes (offset `0xcbf29ce484222325`,
  prime `0x100000001b3`). Not secret, not for export.

## Bloom filter

Sizing: `m = ceil(-n ln p / (ln 2)^2)` bits rounded up to a multiple of 8, at
least 64; `k = round(m / n * ln 2)`, 1 to 32. About 9.6 bits per term at 1%.

Wire format (little-endian): byte 0 format version (1); byte 1 hash count `k`;
bytes 2-5 bit count `m` (u32); then exactly `ceil(m/8)` bytes, bit `i` being
`byte[i/8] & (1 << (i%8))`. Probe `i` of a term with keyed hash `h`:
`(h1 + i*h2) mod 2^64 mod m` where `h1` is `h[0..8]` and `h2 = h[8..16] | 1`,
both big-endian. The reader takes `m` and `k` from the header, so the writer's
sizing can change without breaking readers. The header does not carry the
tokeniser version or the term count; the relay frame carries the former.

## Routing filters (`src/routing.rs`)

What the node and the router must compute alike for the routing Bloom filters
(RFC 0002 §9.3, contract `node_profile` v3):

- `filter_key(routing_key, kind, lo, hi)` = `HMAC-SHA-256(routing_key,
  "swarm-routing-filter/v1" 0x00 kind 0x00 lo 0x00 hi)`, 32 bytes; `kind` is
  `terms` or `names`, `lo`/`hi` the band's clearance labels as the frame
  carries them. Terms go in as `keyed_hash(filter_key, term)`.
- `is_gate_term(term)`: `is_identifier_like` on the **folded** term and at
  most 64 bytes (the keyword index keeps nothing longer). The node can only
  see folded terms, so the capitals signal is not used on either side:
  `getUserById` is not a gate term, `get_user_by_id` is.
- `gate_terms(question)`: the query terms that pass `is_gate_term`.
- `name_entries(base_name)`: the whole name folded (if 1..64 bytes), then its
  gate terms.

WebAssembly exports `routing_filter_key`, `gate_terms`, `name_entries`. The
key derivation and filter membership are pinned to the shared contract's
`shared/src/swarm_contracts/data/vectors/routing.json` in the WebAssembly test.
New APIs; `TOKENIZER_VERSION` is unchanged.

## Tests

Native (the tests live in `tests/`):

    cd node && cargo test -p swarm-tokenizer

WebAssembly, against the same `vectors.json`, in Node:

    rustup target add wasm32-unknown-unknown
    cargo install wasm-bindgen-cli --version 0.2.100
    node/crates/tokenizer/scripts/wasm-test.sh

The `wasm-bindgen` CLI version must equal the `wasm-bindgen` crate version
pinned in `Cargo.toml`. The test loads the `--target nodejs` build; Workers
will use the `bundler` or `web` build of the same `.wasm` bytes, which differ
only in glue.

`scripts/gen_hash_vectors.py` regenerates the hash, Bloom and sizing sections
of the vectors with an independent Python implementation. The tokenisation
section is reviewed and edited by hand.

## Changing behaviour: what bumping the version means

`TOKENIZER_VERSION` must be bumped for any change that alters the output of
any public function for any input, including: a rule above; the classifier;
either hash; the Bloom layout or probing; and an upgrade of a Unicode
dependency (`unicode-normalization`, `unicode-segmentation`, `caseless`) that
changes normalisation, segmentation or folding for some text. Do not bump it
for refactors, performance work or new APIs. When you bump it:

1. Change the constant and the `tokenizer_version` in `tests/vectors.json`.
2. Update the vectors you changed, by hand and with a reason in the commit.
3. Run native and WebAssembly tests.
4. Know that every Bloom filter on every PC was built with the old rules: the
   router must ignore filters whose version it does not know, and nodes must
   rebuild and re-send theirs. The version travels with each filter for that
   reason (RFC 0002 section 9.4). A node cannot update its terms in place; a
   changed tokeniser means re-tokenising the stored text, which is why the
   keyword index should record the version it was built with.

Dependency versions are locked by `node/Cargo.lock`; keep that file committed.
