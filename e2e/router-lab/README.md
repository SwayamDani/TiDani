# Router lab

Scores routing methods offline, on public data only (LoTTE, BEIR), before any of them is built
into the router (RFC 0001 §10). No customer data goes near it. Data and results stay out of the
repo, in `LAB_ROOT` (default `~/swarm-router-lab`).

    python prepare.py          # sample passages and questions, embed them with the nodes' model
    python lab.py              # shard into virtual nodes, score every method, write results.json
    python lab.py curve --ext [--cite-max 2] [--options '{"budgetK":3}'] [--stream 1000] [--tag T]
    python fit.py --metric hit [--steady] [--cite-max 2] --tag T   # leave-one-domain-out fit of weights and budgetK

The node set comes from LoTTE's `test` split and the codebook from its `dev` split, so the
codebook never sees what it is scored on. `replay.ts` runs the real `packages/router` code
(`route`, `assign`, `warmth`, `auditShare`, `mustTurnOff`, `mayTurnOn`), so the lab measures what
ships; a change to `gate.ts` or `route.ts` changes the lab's results, and old result files made
under an earlier gate cannot be reproduced.

## The cold-start curve (`lab.py curve`, `replay.ts` curve mode)

Shapes of 3, 15, 30 and 100 computers, each holding about 4 topics from different domains (20% of
topics copied to a second computer, 15% of passages scattered), 4 centroids per computer, 3 seeds.
A stream of questions (default 1,000) goes through a faithful RouterDO: clusters, evidence
learning, audits and the gate. Routing is live from the first question. At checkpoints 1, 50,
200 and 1000 it reports, cumulative and over the last 50 questions: computers asked, node
recall, **hit**, the route alone (`chosen*`), share of audited questions, warmth; and per run the
switch-offs, the re-opens (with the question number of each) and the share of questions 200 to the
end that were served to fewer than all computers.

**The metric is hit, per question.** A question has a *holder* if some computer holds a judged
passage. Hit = an asked computer is a holder; node recall (the share of holders asked) is still
reported but is not what the gate judges. Citations are simulated: strict = the answer cites every
asked holder, `--cite-max 2` = at most 2 of them (random).

The gate is tallied as the shipped one is (gate.ts, `RouterDO.outcome`): a measured question
adds `cited` = 1 if the answer cited any computer and `kept` = 1 if the route held at least one
cited computer. While live, audits (all computers asked) judge the route as served, at
`warmth(tally)`; whenever routing is not live (switched off by itself) every computer is asked
and the route judged is the settled one (warmth 1), as `RouterDO.route` records it. Routing turns
off at `cited >= 30` and `kept/cited < 0.95`, and may come back at `cited >= 50` with the Wilson
lower bound of `kept/cited` at least 0.95 (over the last 1,000 measured questions).

## The fit (`fit.py`)

Scores each (weights, budgetK) by one replay per shape and seed of a mixed stream, per question
domain. `--metric hit` (what the gate measures; the original used node recall) scores
`asked share + 5 * max(0, 0.98 - hit)`. `--steady` scores the settled route alone (warmth 1, the
gate never switches off) instead of what the gate served. A change is shippable only with higher
or equal held-out hit at fewer nodes asked, and confirmation seeds that agree.

A method's main number in `lab.py` (the older comparison) is **nodes asked for 98% recall**: how
many nodes must be asked, on average per question, to reach a node holding a judged passage 98%
of the time.

## C6 cold-start (Bloom filters against the cold start)

Question: before the router changes, can the per-computer Bloom/term data the node already exports narrow the cold start?
Same data and stream as SWA-18 (`lab.py curve --ext`, cite-max 2, 1,000 questions, the hit metric, the gate with SWA-18's
exclusion of all-computer routes). Sizes 12, 100 and 1,000 computers, 2 seeds. Code: `c6.py` (run), `c6_report.py` (tables),
`bloom-export/` (Rust), `bloom_check.ts` (fidelity); the arms are in `replay.ts` (`arm`, `lane`, `armOptions`). `cloud/packages/router` is untouched.

    c6.py texts                                   # passage text in embedding order (prepare.py's own sampling code)
    cd bloom-export && CARGO_TARGET_DIR=~/swarm-router-lab/c6-target cargo build --release --offline -j 2
    c6.py run --sizes 12,100,1000 --seeds 2 --terms gate|words [--arms A,B,D] [--arm-options '{"idfCut":0.25,"bloomShare":0.5,"probeFactor":1.5}']
    c6_report.py ~/swarm-router-lab/c6-gate.json   # the full per-arm, per-checkpoint tables

### How the Bloom filters are built (fidelity)

`bloom-export` links the node's own `swarm-tokenizer` crate (tokeniser, `is_gate_term`, `filter_key`, `keyed_hash`, `Bloom`) and applies the
build rules of `node/crates/aligner/src/routing.rs`: gate terms with chunk df <= 256 per computer (a lab passage is one chunk),
`Bloom::with_capacity` at 1% FPR with 25% headroom, at most 262,144 bits, the most common terms dropped first, one test routing key and band.
`sized`, `capacity_for_bits` and the keep-rarest rule are copies (they are private to the aligner crate, which can't be linked without its
index), so this is the node's crate and rules but not its full `Filters::build`. `routing_eval` was not used: it builds its own corpus, not the lab's sharding.
Check (`bloom_check.ts`): the filters read by the cloud's wasm tokenizer (`gateTerms`, `filterKey`, `contains`, the code the router
runs) are compared against the exporter's matches for every question: gate terms, match counts and match lists must agree.

### Arms (lab-only route functions in `replay.ts`)

- **A** today's router (SWA-18 replay: wide cold start of half the fleet capped at 256; settled budget `ceil(3 sqrt N)` capped at 32).
  **A+** = A plus the shipped Bloom lane (all gate terms must match, `maxGated` 4) fed by the node-built filters.
- **B** centroid top-k at the settled budget from question 1 (the router's own ranking at warmth 1, evidence learning and exploration kept).
- **C** Bloom alone: computers matching the question's terms, ranked by summed IDF `ln(N / m)` (m = computers whose filter matches the term; a
  term counts only if m <= 25% of N: `idfCut`), top budget plus the router's exploration pick. No match: fails open to everyone.
- **D** union: up to half the budget (`bloomShare`) from the Bloom ranking, the rest from the centroid ranking, then the same exploration.
- **E** D, and everyone is asked when N <= 1.5 x budget (`probeFactor`).
- Two filters: `gate` = what the node exports today (identifier-like terms), and `words` = counterfactual: every term with df <= 256 goes into the same filter (same cap and FPR). The node does not export this.
- With the shipped caps the budget is 11 (N=12), 30 (N=100), 32 (N=1,000). At N=12 budget plus exploration already covers all 12, so every arm asks everyone there.
- Audits and the gate are the shipped ones; routes that hold every computer are not tallied (SWA-18).
- Pass coverage: 12 and 100 computers ran every arm with both filters; 1,000 computers ran every arm with the `gate` filter and A, B, D with `words` (C and E skipped there: C at 1,000 asks everyone on `gate`; E equals D above N = 1.5 x budget).

### Conclusions

- **Narrowing the cold start does not survive the gate.** Arms that ask fewer computers at first (B, D, E) have a route that alone is
  judged below the gate's close bar, so the gate switches routing off and everyone is asked; over a long stream they ask as many as A.
  At large N the limit is the settled route itself, not the cold start.
- **The node's Bloom filter (identifier terms) rarely fires on these questions**, so C fails open to everyone (safe, saves nothing), and
  D and E behave like B.
- **A wider term filter (`words`, counterfactual) covers most questions but ranks poorly alone**; as a helper in D it adds hit at
  large N for more computers asked, and does not delay the switch-off.
- **False positives** cost an extra computer asked, never a miss.
- A+ (the shipped lane on real filters) is neutral.

Recommendation: do not ship a Bloom-based cold start (C, D or E). Leave the router as is (A; A+ if the lane is wired, it does no
harm). The lever is the gate at large N: test a larger `maxBudget` (the uncapped `ceil(3 sqrt N)`) with its cost, or the gate's
judgement. If the Bloom signal is revisited, D with a filter wider than identifiers (`words`) is the arm. Parameters to tune then:
`budgetK` / `maxBudget`; `idfCut`; `bloomShare`; Bloom size; and whether non-identifier terms are exported at all.
Limits: public LoTTE/BEIR questions have few identifiers (the corpus RFC 0002 §9.3 targets has more); per-node retrieval is assumed
perfect; citations are simulated.
