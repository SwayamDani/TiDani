# Multi-node test

Real aligners against a deployed staging API: one process per node, each with its own account,
device key, corpus and `~/.swarm`. Unlike the rest of `e2e/` there are no stubs, no local Workers
and no Docker. Questions run through the real gateway, QueryDO and the staging LLM.

It proves what a fleet of more than 8 nodes does: routing, clearance across nodes, churn. A node
is an ordinary process: each gets its own `HOME`, so its index can't mix with another's.

## What you need

- [uv](https://docs.astral.sh/uv/) on PATH, on macOS, Linux or Windows
- The testing server up: `curl https://llm-staging.example.com/health` shows every model `up`
- About 7 GB of disk: 5.7 GB of LoTTE, plus each node's index
- A release build of the Rust node and its model directory (see below)
- RAM: about 900 MB per running node (12 nodes need about 16 GB free), plus 2.4 GB for the one indexing

Check first that the machine is quiet: an endpoint security agent scanning the nodes' files can
load the machine enough that many retrievals run out their 25 s. Exclude `FLEET_ROOT` from
scanning if you can.

## Run it

```bash
cd e2e/multinode
python setup_fleet.py                     # once per machine; 5-20 minutes
export FLEET=~/swarm-fleet/venv/bin/python   # Windows: ~\swarm-fleet\venv\Scripts\python.exe

$FLEET build_corpus.py 2500               # chunks per node, estimated high
$FLEET provision.py                       # the two workspaces
$FLEET index_nodes.py lifestyle-a recreation-a technology-a bravo-a bravo-b   # one at a time, about 5 minutes each
$FLEET start_fleet.py lifestyle-a recreation-a technology-a bravo-a bravo-b
$FLEET tests.py s3 B:10 C:0:5:0 D D3:lifestyle-a E:nowait F:2,4
```

Then the large stage: index the rest and repeat. Routing only chooses above 8 eligible nodes, so
use at least 9 in workspace A.

```bash
NODES="lifestyle-a lifestyle-b recreation-a recreation-b science-a science-b technology-a technology-b writing-a writing-b extra-a extra-b"
$FLEET index_nodes.py $NODES
$FLEET start_fleet.py $NODES bravo-a bravo-b
$FLEET tests.py s12 B:30 C:15:50:15 D D3:lifestyle-a E:wait F:2,4,8,9
```

## Across several machines

One machine runs the tests, and the others only run nodes. Give every machine the same username
and `FLEET_ROOT`, because a classification names a file's full path. Put at least one workspace A
node on the first machine: test `D3`'s node and test `E`'s victims must run where `tests.py` does.

```bash
# On the first machine: build, then register every node, once.
python setup_fleet.py
$FLEET build_corpus.py 2500
$FLEET provision.py $ALL_NODES

# Copy what the others need, then run setup_fleet.py on each of them.
rsync -a ~/swarm-fleet/run ~/swarm-fleet/data other:swarm-fleet/
rsync -a ~/swarm-fleet/nodes/<its node>/corpus other:swarm-fleet/nodes/<its node>/   # for each of its nodes

# On each machine, its own nodes only: index_nodes.py indexes, start_fleet.py starts.
$FLEET index_nodes.py $ITS_NODES
$FLEET start_fleet.py $ITS_NODES
```

Start every machine's nodes, then run `tests.py` on the first. It counts nodes from staging's online
list, so it sees them all. `run/` holds passwords and device keys: run `cleanup.py --delete` on
every machine. On a burstable VM, check its CPU credits: at zero, timings measure the VM.

Watch it from another terminal with `$FLEET status.py`. Finish with `$FLEET cleanup.py`, or
`$FLEET cleanup.py --delete` to remove `~/swarm-fleet` as well. Results and logs are copied to
`reports/<tag>/` first.

## The node

Every node is the Rust node (`node/crates/aligner`); the legacy Python aligner is gone. Each node
is started the way the agent starts it (`agent/src/process.rs`, `spawn_aligner`):
`aligner serve --secrets-stdin`, with the ids in the environment and the storage key and device
key in one `tidani-secrets/1` line on stdin, never in the environment. `HOME` is
`nodes/<name>/rust`. The storage key is made once in `nodes/<name>/rust/.swarm/agent/secrets`,
where `TIDANI_HEADLESS=1` keeps it, so `aligner status` run by hand with that `HOME` reads the
same index.

```bash
export FLEET_RUST_BIN=/path/to/aligner FLEET_RUST_MODEL=/path/to/embed-model
$FLEET index_nodes.py $NODES       # the node embeds its own corpus; FLEET_INDEX_PARALLEL=n at once
$FLEET start_fleet.py $NODES
```

`FLEET_RUST_BIN` defaults to `FLEET_ROOT/rust/aligner`; without `FLEET_RUST_MODEL` the node looks
for `model/` beside the binary. Indexing is done when `/health` says `ready` and the ledger has
seen every corpus file. `E`'s `profile-word-edit` is NOT RUN: it logs no
profile build to count.

To rerun on an earlier run's accounts, set `FLEET_TAG` to that run's tag, copy its `run/` in,
delete `run/*.pid`, and set `FLEET_NO_SIGNUPS=1`: anything that would sign someone up stops
instead. `reuse_check.py $NODES` checks first that the accounts still log in and the nodes are
still registered. `E` then registers its temporary node to the earlier temporary node's owner,
and `D`'s `remove-member` signs up a new member each run, `delivered+<tag>-rm-<stage>-<time>@resend.dev` (removing it deletes the account, and an address signs up once; staging's allowlist takes any `@resend.dev` address). `E` removes any earlier `tmpnode-*` computer before adding its own, and its own again in a `finally`. `C:auto` and `E:auto` pick the counts from the stage's size: more than 8 nodes asks the `off`/`shadow`/`on` questions (15:50:15) and waits for `profile-word-edit`; smaller stages ask 0:5:0 and do not wait.

## The tests

Arguments follow a colon. Each writes `results/<stage>/<test>.jsonl`, one line per question with
its UTC time and session id, and a line in `verdicts.jsonl`.

| Test | Argument | What |
|---|---|---|
| `B` | questions | Invented facts and LoTTE questions, then SQL, PDF, code, two-node, follow-up, no-answer, long, deep, injection |
| `C` | off:shadow:on | Questions in each routing mode, the gate, a member's 403. Sets it back to off |
| `D` | | Members never see a restricted marker; file counts; history; a second workspace; token crossover; member removal. **A leak is a blocker: its verdict says so** |
| `D3` | node | The member's view with the secret file present and removed |
| `E` | `wait` or `nowait` | Restart a quarter of the nodes mid-question, kill one mid-answer, add and remove a file, remove a node, bad tokens. `wait` adds the 11-minute profile check |
| `F` | levels | Questions at once. Above 8 for one org, admission should refuse them |

If `E` fails partway it can leave a `tmpnode-<stage>` node behind: remove it with `POST /relay/nodes/{name}/remove`.

## Settings

| Variable | Default | |
|---|---|---|
| `FLEET_API` | staging | Refuses anything without `staging` in the host, unless `FLEET_ALLOW_NON_STAGING=1` |
| `FLEET_ROOT` | `~/swarm-fleet` | Everything generated, including secrets |
| `FLEET_TAG` | random, once per root | In every account's address: a new root is a new set of accounts |

Secrets stay in `FLEET_ROOT/run/`. Accounts and workspaces stay on staging afterwards and need an
admin to remove; `created.json` lists them. Mode `on` needs 1,000 shadow sessions at 0.98 recall,
so expect `live: false`: that's the gate working.

## Known

- macOS: each node logs two `Cannot add watch ... it is already scheduled` errors at start. The
  three pipelines watch one folder and FSEvents allows one. It's a real aligner bug, and test `E`
  shows what it costs. The node keeps running.
- Don't raise the corpus much: BM25 costs about 16.5 KB of RAM per chunk.
