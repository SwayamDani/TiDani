# Load test (P0.5)

How much the stack takes before it bends, so every phase has a number to compare
against (RFC 0001, §4: each phase exit re-runs it).

It runs on the Durable Objects:
browsers on UserDO and QueryDO, fake nodes on NodeDO with device keys, through the gateway.
On the local stack the Workers run under `wrangler dev` in one container, so its numbers
describe the harness and the objects, not Cloudflare; `--base-url` points it at a staging
gateway (the P3 and P5 exit measurements).

```bash
cd e2e && uv run python -m load.run --browsers 50 --aligners 20 --duration 120
```

Needs Docker and [k6](https://grafana.com/docs/k6/latest/set-up/install-k6/)
(`K6=/path/to/k6` if it is not on PATH).

## What runs

[`run.py`](run.py) brings up the e2e stack on the stub LLM without the real
aligners, seeds one workspace (`load`) through the gateway, and runs
[`load.js`](load.js):

- **Aligners** (`--aligners`): k6 sockets on `/relay/aligner`, each with a one-time
  connect token `run.py` signed with its node's device key. They speak the node protocol: answer pings, and
  answer every `retrieve` after `--aligner-ms` with canned chunks of a real
  chunk's size (`schema` and `sql` get an empty, successful answer). They do not
  verify grants. Every node is company-scoped, so every question fans out to all
  of them (OrgDO caps a session at 256 nodes).
- **Browsers** (`--browsers`): k6 sockets on `/relay/ws`, one per tab, sharing
  `--users` accounts. Each asks a question, waits for `done`, pauses
  `--think-ms`, and asks again, for `--duration` seconds. An answer slower than
  60 s counts as a timeout; the tab still waits for it, since a socket gets
  `busy` for a second question.

## What it records

`.runtime/load/report.md`: answers and failures, answers per second, the
success rate, time to first token and to `done` (p50, p95, p99), retrievals
answered, aligner sockets that were dropped, and the Workers' CPU and
peak memory (`docker stats` every 5 s). The raw k6
summary is `k6-summary.json`; container logs land in `.runtime/logs/`.

This measures the control plane and the pipeline around the model, not the
model: the stub LLM answers at once. The staging-scale runs in RFC 0001 §4
(5,000 nodes, 2,000 browsers, a reconnect storm after a deploy) reuse
`load.js` against the deployed gateway.
