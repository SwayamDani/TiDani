# Security and privacy of the node

What the TiDani node (the Rust `aligner` in `node/crates/aligner`, its relay connection in
`node/crates/relay`, and the agent in `node/crates/agent` that runs it) keeps on the computer,
what it sends, and what protects both. Written from the egress manifest
([`node/egress-manifest.json`](../node/egress-manifest.json)) and the code (RFC 0002 §10 and its
phase 7 gate: every claim here names the test that proves it). A claim with no test is not
made here; it is under [Not yet](#not-yet).

Test references are `crate/path::test_name`, run with `cargo test -j 2 -p <crate>` from `node/`.
Platform: the tests run on Linux. Nothing here has been run on macOS or Windows (see
[Platforms](#platforms)).

This replaces, for the Rust node, the Python aligner's `aligner/docs/security.md` (deleted with that aligner); see
[Older wording](#older-wording-that-is-wrong-for-the-rust-node).

## Threat model, in plain words

The node protects your files and everything derived from them **at rest** against:

- another person with an account on the same computer (another OS user),
- someone who takes the disk, or a copy of it (a stolen laptop, a discarded drive),
- backups and sync tools that copy the node's folder (`~/.swarm/aligner`) somewhere else.

It does **not** protect against malware running as you, or anyone using your account, while
the node runs or your OS keystore is unlocked: such a program can ask the keystore for the
key, read the files you shared directly, or attach to the process. Full-disk encryption and
your OS's account security are still what protect a computer that is on and logged in.

## The storage key

| Claim | Proved by |
|---|---|
| A 256-bit key is made on this computer from the OS's random generator, the first time the node needs it. | `secrets/src/keystore.rs::the_file_store_creates_once_and_reads_back_the_same_key` |
| It is kept in the OS keystore (macOS Keychain, Windows Credential Manager, Linux Secret Service), service `com.swarm.app`, account `aligner_storage_key`. After writing it, the node reads it back and refuses to continue if the keystore did not keep it. | code: `secrets::keystore::os_key`; **not tested** (no keystore in the test environment) |
| Each store uses its own key derived with HKDF-SHA256 under a distinct label; no key has two uses. | `secrets/src/key.rs::derived_keys_differ_per_label_and_salt_and_are_stable` |
| The key is never sent off the computer. No frame or HTTP call carries it. | `relay/tests/egress_manifest.rs::a_real_session_sends_only_what_the_manifest_lists`, `::the_http_calls_are_the_manifests`, `::relay_source_has_no_unlisted_frame_or_http_caller` (every outbound frame and call is listed, none carries a key) |
| The agent hands the key (and the device key) to the node as one line on the node's stdin: neither is in the node's command line or environment, so process listings and environment dumps do not show them. | `agent/tests/agent.rs::the_node_gets_its_secrets_on_stdin_never_in_its_environment` |
| The older Python aligner, if that is what is installed, is still started the old way (device key in its environment) and gets no storage key. | `agent/tests/agent.rs::an_old_aligner_still_gets_the_device_key_the_old_way` |
| The key's type prints nothing of the key in debug output, and the handoff line's debug output shows no secret. | `secrets/src/key.rs::debug_prints_no_key_material`, `secrets/src/handoff.rs::debug_of_a_handoff_shows_no_secret` |
| Store errors never contain the key. | `index/tests/at_rest.rs::the_error_never_shows_the_key`; tabular: `a_wrong_missing_or_surplus_key_is_a_typed_error` (fixed messages) |
| `aligner serve` turns core dumps off before it reads the key (`RLIMIT_CORE` 0; on Linux also not dumpable, which also stops other processes of the same user from reading its memory through `/proc`). | code: `secrets::harden::no_core_dumps`; **not tested** |

**No keystore (a headless server).** The node does not quietly fall back to a file. Without a
usable keystore it refuses to open its stores and says why
(`secrets/src/keystore.rs::the_unavailable_message_names_the_deliberate_fallback`). The file
fallback is used only when it is asked for: `TIDANI_HEADLESS=1`, which the agent's
`--headless` flag and its system unit set. The key is then a 0600 file in
`~/.swarm/agent/secrets/` (directory 0700) (`::the_file_store_creates_once_and_reads_back_the_same_key`,
`agent/tests/agent.rs::the_node_gets_its_secrets_on_stdin_never_in_its_environment`). This
protects against other OS users, and against backups or sync of `~/.swarm/aligner` alone, but
**not** against a stolen disk: the key is on the same disk. `GET /health` reports where the
key is (`at_rest.key_store`: `os_keystore` or `file`).

**Losing the key.** If the keystore entry is removed or replaced, the node cannot read its
stores and stops with a message saying the index is rebuilt from your files and how
(`index/tests/at_rest.rs::another_key_none_or_a_key_on_plaintext_is_a_typed_error`, tabular
`a_wrong_missing_or_surplus_key_is_a_typed_error`; the message: `aligner::node::Node::open`).
Nothing is lost: the stores are derived data. The access log written under the old key can no
longer be read.

## What is stored, and how

Everything under `~/.swarm/aligner` (the node's home; `--home` or `SWARM_ALIGNER_HOME` move it).

| What | Derived from your files? | Protection | Proved by |
|---|---|---|---|
| `index/index.db` and its WAL: the file ledger (paths, sizes, levels), keyword index, stored converted text of documents, routing sums | yes | SQLCipher 4 (AES-256 page encryption with a per-page HMAC), raw key, first statement on every connection; temporary tables kept in memory, not in temp files | `index/tests/at_rest.rs::sqlcipher_is_linked`, `::nothing_readable_on_disk_before_or_after_checkpoint`, control `::the_check_finds_the_marker_in_a_plaintext_index` |
| `index/index.db-vectors.b1` and `.i8`: the vectors | yes | AES-256-CTR, length-preserving, per-file random salt, counter = text id; ids are never reused, even after a rolled-back transaction | `::vector_records_round_trip_and_are_ciphertext_on_disk`, `::two_indexes_with_one_key_differ_on_disk`, `::a_reset_file_set_gets_a_new_salt`, `::a_rolled_back_transaction_burns_its_text_ids`, `::ids_after_a_reopen_start_past_the_reservation` |
| `index/index.db-vectors.own` and `.lvl`: which text owns each slot, its level | no (numbers) | plaintext | — |
| `index/tabular.registry` (SQLite): spreadsheet cards and plans | yes | SQLCipher, as above | `tabular/tests/at_rest.rs::an_encrypted_store_holds_no_plaintext_before_or_after_a_checkpoint` |
| `index/tabular.duckdb` and its WAL (large spreadsheets only) | yes | DuckDB's own encryption, AES-GCM; temporary spill files encrypted too | `::an_encrypted_store_holds_no_plaintext_before_or_after_a_checkpoint`, `::a_wal_left_by_a_crash_is_encrypted`, control `::the_scan_finds_the_marker_in_a_plaintext_store` |
| `access.log`: one record per retrieval (time, request and grant ids, level, mode, verticals, counts, outcome; no question, no result text, no paths) | no, but it is a record of who asked | ChaCha20-Poly1305 per record, random nonce | `aligner/src/access.rs::the_file_shows_no_field_names_and_no_ids`, `::records_round_trip`, `::a_tampered_line_fails_and_the_others_still_read` |
| `gdrive.state`: the Google Drive sync's file map (Drive file ids, names, content hashes, link state; no Google tokens, which the node never holds) | names of files | AES-256-GCM, random nonce, key derived for `gdrive/state/aead`; no plaintext form | `gdrive/src/state.rs::tests::the_storage_key_derives_the_state_key`, `::sealed_state_hides_names_and_wrong_key_fails`, `gdrive/tests/egress_manifest.rs::the_state_on_disk_is_sealed` |
| `.gdrive_cache/`: a Drive file being indexed | yes | plaintext, owner-only (0700 directory, 0600 file), for one indexing job only, then deleted | `gdrive/tests/sync.rs` (`assert_clean`: no staged file left) |
| `sources.json`, `links.json`: the folders you shared | names of folders | plaintext, owner-only | — |
| `security.json`, `.security_version`: classification rules from the server (paths and levels) | paths | plaintext, owner-only | — |
| `.swarmignore`, `egress.json`, `serve.json`, `.admin_token` | no | plaintext, owner-only | — |
| `models/`: the embedding model | no | plaintext | — |
| Converter: documents are converted in a separate process over pipes | — | no temporary files are written | code: `convert::isolate`; covered by the home scan below |

The acceptance test (`aligner/tests/at_rest_home.rs::nothing_of_the_corpus_is_readable_in_the_home`)
indexes a corpus with marked content (text, Markdown, code, converted HTML and RTF, non-UTF-8
text, a small and a large spreadsheet) and marked file and folder names, asks questions in
every mode (and checks the answers do contain the marks, so the stores were read), writes the
access log, settles and closes the node, then scans every byte of the home directory and the
temporary directory for the markers in plain, lower and upper case, UTF-16, hex and base64
form and inside every zstd, gzip and zlib stream: it finds none, no store has a plaintext
SQLite header, the encrypted stores' bytes are near 8 bits of entropy, every file is 0600 and
every directory 0700, and the node's local log has no content mark. The same run without a key
finds every kind of mark the node stores (documents, non-UTF-8 text, both spreadsheets, names),
which shows the scan works. Plain UTF-8 text and code are not copied into the index at all
(passages are read back from your file), so for them there is nothing to find either way.

**File permissions.** The home and its index directory are 0700, and every file in them is
0600 from the moment it exists: the node sets its process umask to 077 before it opens
anything, so the files SQLite and DuckDB create (WALs, `-shm`, temporary files) are owner-only
too; at start it also tightens any file it finds looser, and refuses to run if it cannot. The agent's log directory
(`~/.swarm/logs`, where the node's own log goes) is 0700 and the log 0600. On Windows the same
places get a protected DACL granting only the owner and SYSTEM. Proved on Linux by
`secrets/src/perms.rs::files_and_dirs_are_owner_only`,
`agent/tests/agent.rs::the_node_gets_its_secrets_on_stdin_never_in_its_environment` (log
directory) and the mode check in `aligner/tests/at_rest_home.rs::nothing_of_the_corpus_is_readable_in_the_home`. **Windows: compiled, not run.**

### What an attacker who can write the vector files can do

The vector files are encrypted but not authenticated (CTR mode keeps them the same size and
each slot writable on its own; a tag per slot would add 16 bytes to a 48-byte record). Someone
who can **write** `.b1`/`.i8` can flip bits of the stored sign codes without the key. That
changes similarity scores, so it can change which chunks rank highly, or make the vector part
of search useless. It cannot:

- **read anything**: without the key the bytes are noise;
- **make the node return content above the asker's level**: every vector hit is checked
  against the SQLCipher database, whose pages are authenticated, for the text that owns the
  slot and for a chunk at or below the grant's level, before anything is returned
  (`index/tests/vectors.rs`, `index/tests/lifecycle.rs::level_filter_is_inside_the_ranking`);
  the relay drops anything above the grant again
  (`relay/src/retrieval/tests.rs::results_above_the_grant_are_dropped_and_the_rest_shaped`);
- **change the text that is returned**: it comes from the authenticated database or from your
  file, verified against its stored hash.

One combination is weaker: someone who can both write these files and see the scores of
answers (an asker on your workspace) could flip bits and watch scores move, learning bits of
the sign codes, a coarse fingerprint of the text. Writing the files requires your OS account
(they are 0600 in a 0700 directory) or tampering with the disk and putting it back; both are
outside the threat model above, and an attacker with your account can read the keystore
anyway. A header edit (salt, flag, id reservation) makes the node refuse the files or rank
badly; lowering the id reservation could, after an earlier rolled-back transaction, make an id
be used twice, which needs the same write access. Integrity of the index against someone with
write access to your account's files is therefore **not** claimed.

## What leaves the computer

Every frame and HTTP call is listed in the manifest with its fields, whether it is derived
from your files, its size bound, your control over it, and its test. The list is enforced:
the tests fail if a frame type, a field or a network caller appears that the manifest does not
list (`relay/tests/egress_manifest.rs`: `::retrieve_response_fields_are_the_manifests`,
`::node_stats_fields_are_the_manifests`, `::node_profile_fields_are_the_manifests`,
`::log_line_fields_are_the_manifests`, `::a_real_session_sends_only_what_the_manifest_lists`,
`::the_http_calls_are_the_manifests`, `::relay_source_has_no_unlisted_frame_or_http_caller`;
`aligner/tests/egress_manifest.rs`). Nothing else on the node uses the network: no telemetry,
crash reporting or log upload (`::relay_source_has_no_unlisted_frame_or_http_caller` checks the
relay crate; the aligner and embed crates have no network client, by inspection).

### Without a question

| What | Derived from your files? | Your control | Proved by |
|---|---|---|---|
| Connecting: a 60-second token signed with the device key (node, workspace, a one-time id) | no | stop sharing | `::a_real_session_sends_only_what_the_manifest_lists` |
| Presence pings and WebSocket keep-alives | no | stop sharing | same |
| `node_stats`: how many files of each type, per band of levels; no names, paths, sizes or content | yes (counts) | `PUT /egress {"stats": false}`: sent empty once, then nothing; saved in `egress.json` | `::node_stats_fields_are_the_manifests`, `aligner/tests/local_api.rs::egress_settings_are_read_changed_saved_and_live_and_search_paths_are_off_device` |
| `node_profile` v2 (a cloud that sent no routing key): per band of levels, one centroid (the average direction of the band's vectors); no text, no names | yes (vectors) | `PUT /egress {"profile": false}`, as above | `::node_profile_fields_are_the_manifests`, `relay/tests/relay_client.rs::profile_off_without_a_routing_key_sends_the_empty_v2` |
| `node_profile` v3 (only on a connection where the cloud sent a valid `routing_key`): per band, up to 16 centroids with their chunk counts, and two keyed Bloom filters, `terms` (identifier-like terms of the band's chunks, at most 32 KiB) and `names` (names of files whose lowest chunk is in the band, at most 8 KiB); no text, no names in the clear | yes (vectors, keyed hashes of terms and names) | `profile` for the frame; `PUT /egress {"bloom": false}` keeps the centroids and drops the filters, at once | `relay/tests/relay_client.rs::a_routing_key_makes_the_profile_v3_and_a_connection_without_one_stays_v2`, `::the_bloom_switch_rebuilds_the_profile_at_once_and_profile_off_sends_the_empty_v3`, `aligner/tests/routing_export.rs::opt_outs`, `::level_isolation_bounds_and_keying`, `::a_band_over_capacity_drops_terms_and_the_frame_still_checks` |
| `log_line`: the node's log while an admin watches it | only through what a line says, see Logs | **off by default**; only `PUT /egress {"log_watch": true}` lets a watch start; turning it off ends a watch at once | `relay/src/client.rs::watch_start_without_the_owners_setting_sends_no_log_line`, `::with_the_setting_lines_flow_and_turning_it_off_stops_them` |
| Classification sync: version check, rule download, and a status report of the rule version, retag progress and the server's own rule paths that match no file here | the unmatched rule paths say which of the server's paths do not exist here | none (needed for access rules) | `::the_http_calls_are_the_manifests` |
| Grant key fetches (the platform's and the workspace's public keys) | no | none | same |
| Agent: registration check and enrollment | no | stop sharing / run the command | listed; body **not tested** |

The four switches (`stats`, `profile`, `bloom`, `log_watch`) live in `egress.json` and change
through `GET`/`PUT /egress`; a change reaches the live connection at once, even if it cannot be
saved. `stats`, `profile` and `bloom` are on by default (the owner's decision), `log_watch` off.
A broken `egress.json` turns all four off rather than back on
(`aligner/src/egress.rs::defaults_round_trip_and_a_damaged_file_turns_everything_off`,
`::a_change_holds_live_even_if_it_cannot_be_saved`,
`aligner/tests/routing_export.rs::the_egress_route_reads_and_changes_the_owner_switches_and_persists_them`).

**The routing key and what a Bloom filter reveals.** The cloud sends each connection the
workspace's routing key (`routing_key`, server to node). The node keeps it in memory only, for
that connection: it is not written to disk, not logged (an unreadable one is logged as a fixed
line without its content), not serialisable and not printed by its debug form, and never put in
a frame (code: `relay::routing::RoutingConfig`, `relay::client`;
`relay/src/routing/tests.rs::a_routing_key_is_checked_and_decoded`; no outbound frame carries
it: `relay/tests/egress_manifest.rs::a_real_session_sends_only_what_the_manifest_lists`). It is
not zeroed when the connection ends. The filters hold 16-byte keyed hashes (HMAC-SHA-256) of
terms and file names, under keys derived from the routing key, the filter's kind and the band's
level labels. So:

- **whoever holds the workspace routing key** (the cloud's router; anyone the cloud gives it to)
  can test any word or file name for membership in a band, with about 1% false positives, and so
  learn whether this node holds that identifier or file name at that band's levels. That is the
  purpose of the filters (the router asks "does this node hold this identifier at a level the
  asker may read") and why they have an owner switch;
- **without the key** a filter reveals only its size and fill, hence roughly how many distinct
  terms or names the band holds;
- a term that occurs only in chunks above a band's levels is never in that band's filter, and a
  term whose file was deleted or raised leaves the lower band at the next profile computation
  (at most 60 s), because a profile is never sent with filters built before a removal
  (`aligner/tests/routing_export.rs::level_isolation_bounds_and_keying`,
  `::deletes_leave_the_filters_once_they_are_rebuilt_and_adds_do_not_need_a_rebuild`,
  `::a_file_moved_up_a_level_leaves_the_lower_band_at_the_next_profile`).

The centroids are computed from the stored, encrypted sign codes through the index's decrypting
reads; on an encrypted index they equal an offline recomputation
(`aligner/tests/routing_export.rs::centroids_equal_an_offline_recomputation_from_the_codes`,
`index/tests/routing.rs::sums_equal_offline_recomputation_through_edits_and_reclusters`, the
latter run keyed with `INDEX_TEST_KEY=1`).

### Because of a question

A question reaches the node only with a grant: a statement signed by the server, for one
person, this node, one level and one session. The node checks the algorithm, key, signature,
audience, workspace, issuer, times and level before searching anything
(`relay/src/grants/tests.rs`, one test per check), refuses any grant before the server has
sent this node's floor (`::nothing_is_accepted_before_the_server_sent_the_floor`), searches at
the grant's level only (`relay/src/retrieval/tests.rs::a_valid_grant_is_served_at_its_level_not_the_requests`),
and drops anything above it again before answering (`::results_above_the_grant_are_dropped_and_the_rest_shaped`).

What can leave, at or below the grant's level only, at most 50 results and 20,000 characters
each (`retrieve_response` in the manifest): passages of your files; the file's path relative to
its shared folder, as `<folder name>/<path under it>`, with `~` for a shared folder that is your
home directory or above it, never an absolute path
(`aligner/src/paths.rs::sources_leave_the_node_relative_and_never_name_the_home_directory`; the
local `/search` answers in the same form through the same handler); schema cards of
spreadsheets (column names, types, sample values); rows of a spreadsheet query; names of
matching documents (`sources` mode); and the retriever's verdict per answer and per result
(`match`, `weak` or no match).

| Claim | Proved by |
|---|---|
| A file name mentioned in a question is looked up only among files at or below the asker's level. Mentioning a higher-level file's exact name gives exactly the same answer as a name that exists nowhere, or no mention, in every mode: same results, scores, names, errors and access-log counts, and nothing names the file. Files above the level are never compared with the mention. | `aligner/tests/mentions.rs::a_mention_above_the_level_answers_exactly_as_no_mention_in_every_mode` |
| At or above the file's level, a mention pins the search to it. | `::at_or_above_the_level_a_mention_pins_the_search`, `::a_pinned_file_is_found_even_when_k_ranks_other_files_first` |
| Schema cards are sent only for spreadsheets among the results actually returned. | `::cards_come_only_from_files_among_the_results_returned` |
| Refusals carry a fixed reason code, never error text. | `relay/tests/egress_manifest.rs::a_refusal_has_exactly_the_refusal_fields` |

## Logs

| Claim | Proved by |
|---|---|
| Every log event has a fixed message and fields marked local or streamable. Paths, file names, SQL, question text and error text are local. | `aligner/src/nodelog.rs::local_fields_never_reach_the_buffer_or_the_frames` |
| What can be streamed to the cloud (the buffer behind `log_line`) holds only the message and the streamable fields (counts, durations, states); local fields never enter it, from the node's own events or from the libraries' (relay) events. | `::local_fields_never_reach_the_buffer_or_the_frames`, `::tracing_events_are_local_except_a_few_numbers`, `::a_dependencys_message_never_reaches_the_buffer`, `::tracing_messages_in_the_relay_crate_and_here_are_literals` |
| After real retrievals with marked questions and marked file names, the streamable buffer contains neither. | `aligner/tests/private_logs.rs::the_streamed_buffer_holds_no_marker_after_real_retrievals` |
| The local log names files by their path relative to the shared folder. | `::a_path_field_is_in_wire_form` |
| Streaming happens only while you allow watching (see above). | `relay/src/client.rs::watch_start_without_the_owners_setting_sends_no_log_line` |

The local log (`~/.swarm/logs/aligner.log`, written by the agent) holds the local fields:
paths, error text and SQL. It is owner-only but **not encrypted** (see Not yet).

## The local API

The node's HTTP API listens on 127.0.0.1 only and refuses another address (code:
`aligner::serve::run`, **not tested**). Every route but `/health` needs the admin token, a
0600 file only your account can read. `/search` returns paths relative to the shared folder
(`aligner/tests/local_api.rs::egress_settings_are_read_changed_saved_and_live_and_search_paths_are_off_device`);
the ledger and file-tree routes return absolute paths, because they are your own file
browsers on your own computer.

## Platforms

- **Linux:** everything above is tested.
- **macOS:** the keystore (Keychain), SQLCipher with CommonCrypto, and the permissions are
  compiled in, **not built or run here**. Run by hand without the agent, the node asks the
  Keychain for an item the agent created, and macOS may ask you to allow it.
- **Windows:** the keystore (Credential Manager) and the owner-only DACL code are compiled for
  Windows (`x86_64-pc-windows-gnu`, the DACL module on its own), **not run**. SQLCipher there
  uses OpenSSL compiled into the binary. Crash dumps (Windows Error Reporting) are not turned
  off.

## Not yet

- **The local log is not encrypted.** It holds paths, SQL and error text (never passages or
  questions' answers). It is owner-only.
- **DuckDB's encryption** is the bundled build's mbedtls fallback (`force_mbedtls_unsafe`): its
  GCM nonces come from a PCG32 generator seeded from the OS for each instance, and its AES is
  not constant-time. The alternative, OpenSSL through DuckDB's `httpfs` extension, needs a
  different DuckDB build; not done. The DuckDB file exists only for large spreadsheets.
- **Plaintext metadata**: the vector slot owners and levels, the shared folders, the rules
  from the server (paths), `.swarmignore`.
- **Probe summaries** are not sent (not on the wire yet); when they are, they join the manifest
  with their owner control.
- **The routing key is not zeroed** in memory when its connection ends.
- **Core dumps on Windows**; the hardening on Linux and macOS is not tested.
- **Swap and hibernation**: decrypted pages in memory can be written to an unencrypted swap
  file by the OS; use encrypted swap or full-disk encryption.
- **The agent's enrollment and verify calls**: their bodies are listed but not tested.
- **Keystore behaviour**: the OS keystore path is not tested here (no keystore on the test
  machine); the file path is.

## Older wording that is wrong for the Rust node

`aligner/docs/security.md` (now deleted) described the Python aligner. For the Rust node these statements
are wrong: "Data stored in ChromaDB and DuckDB is not encrypted" (it is, above); "Access is not
logged per-query" (it is, encrypted, `access.log`); "one thing leaves the node unasked:
`node_stats`" (also `node_profile`, presence, classification sync and key fetches, and
`log_line` when you allow it); the ChromaDB/BM25 enforcement points (the Rust node has one
SQLite index; the level filter is inside the ranking).
