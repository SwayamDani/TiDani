# retrieve

The node's retrieval contract (RFC 0002 §7) over the index store: keyword,
dense and exact lanes, fusion, read-time verification, passage selection, a
calibrated relevance floor with a `no_match` refusal, and probe mode.

It depends on `index` (store, BM25, sign-bit scan, `read_chunk`), `ingest`
(passage selection, file classes) and `swarm-tokenizer`. The model is behind
a trait (`QueryEmbedder`), so the crate and its tests never need one; the
`embed` feature implements the trait for `embed::Embedder`.

**Not in this crate:** the tabular vertical (§8.2; reported as
`unsupported`), the relay frames that carry requests and responses, the
access log (§10), and the cloud reranker.

## Public API

```rust
use retrieve::*;

let r = Retriever::new(index, Some(embedder), Config::default());
    // .with_source(Arc<dyn SourceReader>) to read files through something else

let mut req = Request::new("how much did the budget grow", grant_level);
req.verticals = vec![Vertical::Text, Vertical::Code];
req.query_type = QueryType::Auto;      // Auto | Keyword | Semantic
req.k = 5;                             // 1..=50 per vertical
req.caps = Caps { passage_bytes: 600, result_bytes: 4_000, total_bytes: 32_000, whole_chunk: false };
req.budget_ms = 2_000;
let resp: Response = r.retrieve(&req)?;

let p: ProbeResponse = r.probe(&ProbeRequest::new("question", grant_level))?;
```

`max_level` is the caller's clearance from the verified grant, never from
the request body. Nothing above it is ranked, counted, read or returned: the
level filter is applied inside every index query (BM25, the bit scan, the
exact lane, the coverage feature and `read_chunk`).

`Response`:

| Field | What |
|---|---|
| `lists` | One `VerticalList` per requested vertical, in request order: `status` (`ok`, `no_match`, `unsupported`, `incomplete`) and at most `k` `Hit`s, best first |
| `confidence`, `floor`, `floor_model` | The question's confidence (best candidate's probability), the floor it was compared with, and which weight set (`full` or `keyword_only`) produced both |
| `lanes` | Each lane (`keyword`, `dense`, `exact`) and its state: `ok {ms, candidates}`, `skipped {reason}`, `timed_out`, `failed {error}` |
| `dropped` | Candidates not served because verification failed: `stale`, `not_found`, and `stale_files` (local ids for the re-index queue; not serialised) |
| `truncated` | `deadline` (the read phase ran out of time) and `bytes` (`caps.total_bytes` stopped further results) |
| `elapsed_ms` | Wall time |

`Hit`: `chunk_id`, `file` (path relative to the source root), `unit_kind`
(`ingest::document::UnitKind` as `u8`) and `unit_ref` (page, slide, sheet,
symbol, heading path), `level`, `score` (calibrated probability of relevance
in [0, 1], the one score of §7), `above_floor`, `provenance` (`lexical`,
`dense`, `both`, `exact`), `signals` (keyword rank and BM25, dense rank and
cosine, exact kind, fused score, the floor's features), `passage_mode`
(`keyword`, `dense`, `whole`), `passages` (each with `start`/`end` in the
chunk, `file_start`/`file_end` in the file's text, and the verified text),
and `cut` (a passage was dropped or shortened to meet `result_bytes`).

`Retriever::rank` (lanes, fusion and scores without reads) is public for the
bench binary; `retrieve` and `probe` are the contract.

## How a request runs

1. **Parse.** Quoted spans of two or more terms become phrases; terms the
   tokeniser's classifier marks identifier-like (`rare`), and single quoted
   words, become identifiers (at most 8 of each). The keyword and dense
   lanes see the question with the quote marks removed.
2. **Lanes**, each on its own thread against its own `Index` handle, under
   the lane deadline (`lane_share` = 60% of `budget_ms`):
   - *keyword*: BM25 (term frequency 1, §3.2) top `depths.keyword` = 100;
     `word*` is a prefix term;
   - *dense*: the question embedded at full precision, scored against the
     sign-bit codes (asymmetric), top `depths.dense` = 100;
   - *exact*: chunks holding every identifier (else each identifier on its
     own), and chunks with every word of a phrase whose text, read through
     the index's verification, contains the words in sequence. A term or
     set matching more than `depths.exact` = 50 visible chunks is not
     selective and is ignored.
   A lane that has not reported by the deadline is dropped and reported
   `timed_out`; its thread runs to completion and its result is discarded
   (neither SQLite nor ONNX Runtime is interrupted from here). A failed lane
   is reported `failed`; the request continues without it.
3. **Fuse** within the request (below), then place exact matches.
4. **Score** each candidate with the floor model. If no lane that ranks
   produced a result set, every served vertical is `incomplete` (not a
   refusal). Then the three-state decision ("Relevance floor"): `match` and
   `weak` go on to read and return results; on `no_match` every served
   vertical is `no_match` with no results and nothing is read.
5. **Read** candidates in fused order through `Reader::read_chunk`, which
   refuses text unless the file's size, mtime and the text's hash still match
   the index. `Stale` and `NotFound` are counted in `dropped` and skipped;
   unverified text is never returned. Results go to the vertical of their
   file class (code or text) until each list has `k`. One file takes at most
   `Config::max_per_file` results (default 2, 0 = no cap) in one list on the
   first walk: a candidate over the cap is skipped before any read and kept.
   If a list is still short of `k` afterwards, the skipped candidates are
   walked in fused order and fill it, so the cap is a priority and the same
   file can still fill a list when nothing else is relevant. Results stay in
   the order they were admitted: first-walk results, then backfilled ones.
6. **Passages** (`ingest::passage`): the best passage(s) of the chunk at
   `caps.passage_bytes`, with every question term present in the chunk kept;
   rescored with the embedder when the remaining budget covers the measured
   (or estimated) cost, keyword-only otherwise; the whole chunk when
   `caps.whole_chunk`. Then `result_bytes` keeps the best-scoring passages
   that fit (or cuts a single one at a character boundary), and
   `total_bytes` stops adding results.

Query types: `auto` ranks keyword and dense together with the exact lane;
`keyword` never embeds the question (keyword and exact lanes); `semantic`
ranks by the dense lane only, but the keyword lane still runs for the floor.
Without an embedder, `auto` degrades to keyword ranking and reports the dense
lane as `skipped: no_embedder`.

## Fusion

Candidates are keyed by distinct text (`text_id`; a text shared by several
files is one candidate seen through the oldest chunk the caller may read).

- `Fusion::Rrf { k }`: `sum 1 / (k + rank)`.
- `Fusion::Weighted { keyword: w }`: each lane's scores min-max normalised
  over its own list, `w * keyword + (1 - w) * dense`; absent from a lane
  scores 0 there.

The order is total and deterministic: fused score, then `text_id`, then the
exact policy's stable reordering. The default, `Weighted { keyword: 0.4 }`,
was chosen over RRF (k = 60) and other keyword weights on the training split
of a public judged question set, for both sign-bit and float32 vectors.
Weighted fusion recovers most of what sign-bit codes lose against float32
when used alone, which is why the node ships bit codes only (RFC 0002
decision 6), with the 4-bit tier kept as the fallback.

### Exact identifiers and phrases

`ExactPolicy` decides where exact-lane matches go:

- `Lift` (default): each exact match is moved up past every candidate with
  weaker keyword evidence (a dense-only hit, or lower BM25), and no further.
  So no loosely related dense hit can outrank a chunk holding the identifier
  or phrase the asker typed, while a candidate with more keyword evidence
  still can.
- `Tier`: every exact match above everything else.
- `Off`: recorded on the candidate, no reordering, exact lane not run.

On a public judged set, Lift keeps most of what an exact match gains and costs
less ranking quality than Tier. The behaviour on real identifier questions
(invoice numbers, error codes, symbol names) is held by the synthetic test
`identifier_outranks_loosely_related_hits`.

An exact match's probability is raised to the floor: an identifier or
phrase the asker typed, found verbatim in a chunk they may read, counts as
a match. The public judged sets have almost no such questions, so this is a
rule, not a learned weight.

## Relevance floor

Each candidate gets a probability of relevance from a logistic model over
signals available without reading text (`floor.rs`):

| Feature | Meaning |
|---|---|
| `keyword` | BM25 / idf mass of the question's content terms (stop words dropped) |
| `coverage` | Share of the idf of the question's 16 rarest terms that is visible at the caller's level (a term present only above it counts as absent) |
| `dense_cos` | Cosine of the question against the chunk's sign-bit code |
| `dense_z` | That cosine standardised over this question's own dense top 100: how much the hit stands out from what the model finds for any text |
| `both` | In the top 10 of both keyword and dense lanes (lane agreement) |
| `exact` | Matched by the exact lane (not learned; see above) |

A candidate absent from a lane gets that lane's last score when the lane
filled its depth (an upper bound), or 0 / the last cosine when it did not.

The question's confidence is its best candidate's probability; below the
floor the node answers `no_match`. Two weight sets are shipped:

- `full`: all features, valid only when the dense lane ran with the model
  named in `Calibration::model` (the int8 `bge-small-en-v1.5` identity of
  the embed crate's model directory). Floor 0.724.
- `keyword_only`: `keyword` and `coverage`, used when the dense lane did not
  run, timed out, failed, or runs another model. Floor 0.657.

Weights were fitted by `retrieve-bench eval` (class-balanced logistic
regression, L2 1e-3, standardised features) on the top 30 candidates of each
training question of a public judged set (labelled by its relevance
judgments) and of each calibration unanswerable question (all negative). The
floor is the threshold on question confidence with the best balanced accuracy
between training questions and the calibration unanswerable questions.

### Three states: match, weak, no_match

A small embedding model over sign-bit codes cannot judge whether a passage
*answers* a question; the cloud's reranker, which reads question and passage
together, can. So the node does not refuse everything below the floor. It
answers in one of three states (`Response::state`, `MatchState`):

- **match**: some candidate is a match on its own: probability at or above
  the floor, an exact match, or (full model only) a dense cosine at or above
  `dense_match` (0.52), so strong dense evidence clears the floor even when
  the keyword features are weak. Results are returned; each says whether it
  is a match in `above_floor`.
- **weak**: no candidate is a match, but the question is on a topic this
  node holds. Results are returned, every one `above_floor: false`, for the
  reranker to judge. Paraphrases are expected to end here. Near-miss
  questions (the answer's words, not the answer) often end `match`: the chunk
  that names the subject gets a high candidate probability, and telling
  "names the subject" from "answers the question" is the reranker's job; the
  node only flags.
- **no_match**: nothing here is on the question's topic. No results; nothing
  is read. Decided by a question-level *topic score* below its threshold.

The topic score is linear over five question-level features computed from
the ranking without reading text (`TopicFeatures`): the logit of the
question's confidence, the dense lane's best cosine, the best `keyword`
feature, `coverage`, and `names_absent`: the share of the terms of the
question's names (capitalised words after the first) that are not visible at
the caller's level. A question about something the node has never seen
usually names it; a paraphrase of something it holds usually does not. A
name present only above the caller's level counts as absent, like
`coverage`, so the state never reveals what the caller may not see (tested).

`keyword_only` has its own topic weights (no dense cosine).

**Calibration.** In-domain, on the eval corpus (fitted offline over
`aligner search --explain --batch` output from a kept run): class-balanced
logistic regression, answerable questions against out-of-domain questions;
the `no_match` threshold is the 1% quantile of the answerable training
scores, so that at most about 2% of answerable questions are refused.
Near-miss and clearance-below questions are never fitted on. `dense_match` is
the smallest cosine (0.01 grid) above every wrong chunk of an answerable
training question; it is a safeguard, and the `weak` state is what keeps
paraphrases. The fit is cross-validated (5 folds, 20 shuffles). One weight
set for text and code: the eval has no out-of-domain code questions, so the
data cannot support a separate code fit.

The topic score cannot separate every out-of-domain question from a
paraphrase without reading text: a question that names nothing, or shares
ordinary words with the corpus, can still end `weak`, and the reranker
decides.

The candidate-level weights and the floor are the ones above. In a `match`
response, results below the floor are still returned (up to `k`), flagged
`above_floor: false`, so the reranker sees the candidate list.

On the wire (`retrieve_response`, the aligner's relay handler): `no_match`
is `ok` with no results, as before; each result carries `metadata.match`
(`match` or `weak`); a response whose results are all `weak` is the `weak`
state. The frame also carries the response-level
`match_state` (`match`, `weak`, `no_match`; aligner README, "Wire"), and
the cloud keeps `weak` results only when its reranker scores them above
its own threshold.

### Recalibration after a model or tokeniser change

The dense features are properties of the model (cosine distributions move
with it), and `keyword` depends on the tokeniser. When either changes:

1. Until refitted, nothing silently breaks: `Calibration::select` compares
   the embedder's identity with `Calibration::model` and falls back to the
   keyword-only weights on any mismatch.
2. Rebuild the model directory and the bench index with the new model
   (`build` in the commands below; the vector caches are keyed by text only, so use a new
   `--work` directory).
3. Run `eval`. It refits both weight sets and floors into `report.json`.
4. Copy the `floor.full.weights`, `floor.keyword_only.weights` and both
   `floor` values from `report.json` into `SHIPPED_*` in `floor.rs`, set
   `SHIPPED_MODEL` to the new identity (`report.json`'s `model`), update
   `SHIPPED_PROVENANCE`, and run the tests (two of them hold the shipped
   calibration to refusing nonsense and answering a real question).
5. The fit is a property of the judged set as well. When the phase 0 corpus
   gets its unanswerable slice, refit on it (and per vertical, see below).

```sh
S=<scratch>                    # anything; holds the work directory
BEIR=<dir>                     # BEIR layout: $BEIR/scifact/scifact/{corpus,queries}.jsonl, qrels/{train,test}.tsv
                               # and $BEIR/fiqa/fiqa/queries.jsonl, $BEIR/nfcorpus/nfcorpus/queries.jsonl
                               # (the public BEIR zips: public.ukp.informatik.tu-darmstadt.de/thakur/BEIR/datasets/)
CAP="systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 --"

HF_HUB_OFFLINE=1 $CAP node/crates/embed/scripts/build-model.sh $S/embed/model <python with the embed export deps>
cd node
$CAP cargo build -j 2 --release -p retrieve --features bench --bin retrieve-bench
$CAP target/release/retrieve-bench build --beir-root $BEIR --set scifact --work $S/work \
    --model-dir $S/embed/model --threads 2 --budget 400      # vectors cached, resumable
$CAP target/release/retrieve-bench eval  --beir-root $BEIR --set scifact --work $S/work \
    --model-dir $S/embed/model --out $S/report.json
```

`eval` is deterministic, and checks that the bench's fusion equals
`Retriever::rank`.

## Probe mode

`probe` ranks without reading any chunk text (phrases count when all their
words are present, unverified) and returns only numbers and enums derived
from scores: no text, ids, names or paths (RFC 0001 §10.2 tier 1). Bounded
by `budget_ms` (default 250): lanes still running then are dropped.

```json
{
  "status": "match",            // match | weak | no_match | unavailable
  "confidence": 0.93,           // best candidate's probability, rounded to 0.01
  "floor": 0.7238,
  "floor_model": "full",        // full | keyword_only
  "above_floor": 3,             // candidates that are a match (floor, exact, dense_match), capped at 20
  "lanes_agree": true,          // best candidate in the top 10 of both lanes
  "exact_match": false,         // best candidate was an exact match
  "keyword": "ok",              // ok | skipped | timed_out | failed (no messages)
  "dense": "ok",
  "exact": "skipped",
  "elapsed_ms": 9
}
```

The probe's states are the retriever's (above): `weak` when no candidate of
the asked verticals is a match but the question-level topic score says the
node holds its topic (the topic decision is the question's, over every
vertical, since a probe reads no text to restrict it). `above_floor` is capped because a larger count says how much a node holds on
a topic, not how well it can answer. A chunk above the caller's level never
contributes to any field, including the count (tested).

## Tests

`cargo test -j 2 -p retrieve` runs offline: a bag-of-words fake embedder and
hand-set weights for the behaviour tests, plus two tests on the shipped
calibration.

| Test | Holds |
|---|---|
| `level_filter_holds_in_results_and_probes` | A level-5 chunk never appears in level-0 results (k up to 50) and never in probe status, count or exact flag; at level 5 it does |
| `stale_files_are_dropped_and_reported` | An edited or deleted file is never served; counted in `dropped` with the file to re-queue |
| `identifier_outranks_loosely_related_hits` | With Lift nothing above the identifier match is dense-only or keyword-weaker; Tier puts it first; Off does not move it |
| `quoted_phrase_is_verified_word_order` | Same words in another order are not a phrase match |
| `fusion_is_deterministic` | Identical results, scores and passages on repeat, for both methods |
| `nonsense_is_refused`, `shipped_floor_without_a_model_...` | `no_match` and probe `no_match` with zero count on pseudo-words |
| `byte_caps_hold` | Per-result and total byte caps; whole-chunk mode |
| `slow_dense_lane_is_dropped_not_fatal` | An 800 ms embedder under a 150 ms budget: dense `timed_out`, keyword-only floor, still answered, bounded wall time; same for the probe |
| `query_types_and_unsupported_vertical` | Keyword mode never embeds; semantic ranks by dense; no embedder degrades; tabular is `unsupported` |
| `probe_carries_no_content` | The serialised probe holds no text, path or id |
| `cap_gives_other_files_a_slot` | With the default cap with k = 3 one file has at most 2 results and the other file gets the third; with `max_per_file = 0` the big file has all 3 |
| `cap_backfills_when_nothing_else_matches` | Only one file is indexed: with k = 4 the list is still full, best-ranked first |
| `cap_is_deterministic` | Same request twice gives the same chunk ids in the same order |

## Not verified

- **No reranker.** The RFC's end-to-end gate is fused *and* reranked; fusion
  and the floor were fitted without the reranker, on English public sets.
- **Chunk size.** Fitted at 400-token chunks only.
- **Decision 9** (term counts) is not decided here: only the tf = 1 keyword
  index was fused; frequency buckets were not tried.
- **One floor for text and code.** §7 asks for a floor per vertical; there is
  no judged code set to fit a second one.
- **The floor's fit** is on public sets; same-domain unanswerable questions
  are its weakest case.
- **Exact lane** gain on real identifier questions is not evaluated (no
  judged identifier set).
- **Dense passage selection** is off in the bench; its time estimate before
  the first timed run is a guess (4x the query embedding per candidate).
- **Deadlines** bound the caller's latency, not the machine's work: a dropped
  lane's thread finishes in the background.
- **Probe phrases** count without verification (no reads in a probe).
