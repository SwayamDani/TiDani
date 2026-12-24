# RFC 0001 — Control plane on Cloudflare Workers and Durable Objects

| | |
|---|---|
| Status | **Proposed**, implemented. **Revision 2**: one QueryDO per question replaces the pipeline Worker and the session capability; routing metadata (descriptions, teams, file-type counts) joins tier 0. Diagrams: [0001-architecture.html](0001-architecture.html). The plan's phases (P0–P9) supersede §15 here. |
| Written | 2026-10-20, against `6e8c97d` |
| Scope | `server/` (replaced), `orchestrator/` (re-hosted, then ported), `aligner/` + `app/` (node identity, connect path), `web-ui/` (endpoints), `shared/` (contracts) |
| Supersedes | The "One replica" constraint in `server/docs/architecture.md` → Relay Architecture |

---

## 0. Summary

**The verdict on the original proposal:**

| Proposal | Keep / change | Why, in one line |
|---|---|---|
| A Worker as the control plane | **Keep** | Removes the one-process limit on the relay. Edge-terminated TLS and WebSockets suit nodes that dial out. |
| One Durable Object per org | **Keep**: it is the authority for the org's policy | Per-org isolation is built into the structure, and the org gets a natural point where its writes are ordered. This replaces Postgres RLS with physical separation. |
| DOs for teams | **Change**: no team DO | The access rule crosses team boundaries (ancestry, collaborations, company nodes). Splitting it across objects turns every policy decision into a distributed read, and every revocation into a distributed write, for no capacity gain: an org's policy data is megabytes. |
| Each DO is an orchestrator instance | **Change**: an orchestrator instance per **question**, not per org or team | A DO is single-threaded, so running the pipeline in a team or org DO serializes that team's queries. One `QueryDO` per question serializes nothing but that question: it holds the question's grants and deadline, runs retrieval and the context engine, and calls the GPU pool, placed near it. It deletes its storage when the answer is done (§4.2, §6). |
| Encryption keys in the DO, different per DO | **Change**: a key per org, yes; *stored only in* the DO, no | A key kept next to its ciphertext protects nothing at rest. The org KEK must be wrapped by a root that lives **outside** Cloudflare (a KMS), bound to the org id. That gives you crypto-shredding, BYOK, a revocation switch, and an audit trail the platform can't forge. |
| A routing table of DO instance names | **Drop** | DOs are addressed by deterministic name (`idFromName`), so there is nothing to look up. What you need is a *directory* (which nodes exist, and which are online), and the org DO already is one. |
| Metadata for routing queries to a subset of nodes | **Keep, as a separate, rebuildable DO**, with strict leakage rules | It solves a real problem: `MAX_NODES_PER_SESSION = 256` is a hard cap today, and fanning out to every node puts load on users' laptops and sets latency by the slowest node. The aligner and its index stay on the user's PC, so the default router ranks from what people wrote (node and team descriptions), where the asker sits (teams, position), file-type counts per clearance band, and what it learns (citations, latency). It stores nothing derived from the local index's content (§10.2). Content sketches are an opt-in tier, and built carelessly they leak content above a user's clearance (§10.4). |

**The target is six object types behind one public Worker:**

```text
                           ┌───────────────────────── Cloudflare ─────────────────────────┐
 browser / app ──WSS/HTTPS─► gateway Worker ──RPC──► UserDO(org,user)     history, browser sockets, questions in flight
                           │   (authn, WAF,  │        │ start(grants, nodes, turns)   ▲ tokens
                           │    routing)     │        ▼                               │
                           │                 │      QueryDO(org,sid)    one question: retrieval, context engine ──► LLM / rerank / STT pool
                           │                 │        │   placed near the GPU pool; deletes itself         (GPU, via Tunnel)
                           │                 ├──RPC──► OrgDO(org)         policy, membership, teams, grant keys, KEK, audit
                           │                 │        RouterDO(org)       routing metadata copy, citations, latency (rebuildable)
 aligner (user's PC: index stays local) ──WSS──► gateway ────────┴──────► NodeDO(org,node)   node socket (hibernated), classification rules, presence, file-type counts
                           │                          AccountDO(user)     credentials, refresh tokens, OTP, MFA
                           │  D1 `directory`: email blind index → user_id, org_id, jurisdiction (no plaintext PII)
                           │  Workflows: provisioning, deletion grace + purge   Queues → R2: audit WORM, query events
                           └──────────────────────────────────────────────────────────────┘
```

---

## 1. Where we are, and what that forces

The current system (see `server/docs/architecture.md`, `orchestrator/docs/architecture.md`, `REMEDIATION_PLAN.md`) is the baseline. Several of its properties are good, and the new design must **preserve** them:

| Property today | Where | Must survive as |
|---|---|---|
| **The aligner and its index live only on the user's PC** (ChromaDB, BM25, DuckDB, offset store under `~/.swarm/aligner/`; text is reconstructed from the original files at query time) | `aligner/docs/architecture.md` | Unchanged. Cloudflare holds **no** index, no embedding of a document chunk, no file content. See the data-locality invariant below. |
| The orchestrator holds no key and decides no access | `orchestrator/docs/architecture.md` → Access | QueryDO decides no access: it receives the grants OrgDO minted for its question and attaches them to retrievals. It holds no org key, and no grant ever enters the model's context. |
| Ed25519 grants per (session, node, level), verified on the node | `services/grant_keys.py`, `swarm_contracts/grants.py` | The same format, but signed by **per-org** keys held in the OrgDO (§8.3) |
| Results above the grant's level are dropped again server-side | `relay_hub.aligner_response` | NodeDO re-checks every result against the grant level |
| Values sealed with AAD naming scope/table/column/row/subject | `services/crypto.py`, `services/keys.py` | Byte-compatible envelope `v2:{dek_id}:…`, pinned by cross-language vectors |
| Admins never read members' chats | RLS `org AND user` on `conversations`/`messages` | Structural: `UserDO` exposes no admin RPC at all |
| `audit_log` is append-only | DB trigger | SQLite trigger in the OrgDO, plus a hash chain and a WORM export to R2 |
| A single access rule, `access_policy.decide` | `services/access_policy.py` | Ported unchanged, run *only* in the OrgDO, with the same decision table as test vectors |
| Nodes dial out; nothing dials in | relay | Unchanged |

### 1.1 The data-locality invariant

The aligner is a local process on the user's PC, and its indexes are stored on that PC. Nothing in this RFC moves them. What may cross the device boundary is exactly what crosses it today, and nothing more by default:

| Crosses the boundary (as today) | When | Persisted in Cloudflare? |
|---|---|---|
| The retrieved chunks for one retrieval, filtered at the grant's level on the device | Only in answer to a granted `retrieve` | **No.** In QueryDO for the question only. A resume checkpoint QueryDO saves is sealed under a key that exists only in its memory, and its storage is deleted when the answer is done (§6). Answers are stored in the user's history with citations **without** snippets, as today. A deep-mode answer also keeps, sealed with it, a short note of what its search steps found (up to 3 excerpts of 300 characters each, with paths) for later turns. |
| Table schemas (`schema` mode), schema cards (a `search` over the `tabular` vertical) and SQL results (`sql` mode), at the grant's level | Only in answer to a granted `retrieve` | No. Cards, the model-written SQL, node errors and rows are held in QueryDO's memory for the question; none is logged or sent to error reporting (§12) |
| Node health, presence, verticals present, unmatched classification paths (sealed) | On connect or on change | Presence: yes. Unmatched paths: yes, sealed, as today in `node_manifest_state` |
| Classification rules (server → node) | Pushed on change | Yes, sealed. They are authored on the server today too (`node_classifications`). |
| **New:** file-type counts per clearance band (`node_stats`: counts per extension in 8 quantile bands of the node's own levels; no names) | On change, debounced 60 s | Yes, in NodeDO, copied to RouterDO. Counts, not content, and the router reads only bands at or below the asker's level on that node (§10.4). |
| **New:** the node's description, optional | Written by its owner or an admin, like a team description | Yes, in OrgDO's node registry. Written by people for people, not derived from the index. |
| **New (revised 2026-10-30):** the node's profile (`node_profile`: at most 4 averaged embeddings per clearance band, each of at least 20 chunks; no text, chunk ids or file names; about 12 KB at most) | Computed on the PC with the node's own embedding model. Rebuilt when 5 % of its chunks have changed or its rules change; sent only if it moved | Yes, in NodeDO, copied to RouterDO, in the org's jurisdiction. **Derived from the index's content**, on by default with no opt-out for now (§10.2). The router reads only bands at or below the asker's level on that node (§10.4). |

**NodeDO is not "the node in the cloud".** It is the server-side end of the node's WebSocket: it authenticates the device, holds the socket (asleep when idle), forwards granted retrievals, re-checks result levels, and stores that node's classification rules. It never stores an index, an embedding of a chunk or a file. Deleting a NodeDO deletes no customer data on the PC, and losing the PC loses nothing the cloud could restore. That is the product's sovereignty promise, unchanged.

Anything else that would send data derived from the index's *content* off the device, such as the other content sketches for routing, is an explicit opt-in tier (§10.2, tier 2) and off by default. The node profile is the one exception (revised 2026-10-30): nobody keeps a hand-written description current as files come and go, so nodes describe themselves. File-type counts are derived from the file list, not the content.

What the current system **cannot** do, and why this RFC exists:

1. **It runs as one process.** `RelayBroker`, `RelayHub`, every browser session and the orchestrator link live in memory in one Uvicorn worker on one replica ("Scaling out needs a routed broker"). That makes the process a single point of failure and a hard throughput ceiling, and every deploy drops every session and every node socket at once.
2. **Tenant isolation is logical.** RLS is well done here (forced, tested per table), but every tenant still shares one database, one pool, one blast radius, and one `MASTER_KEY` in an environment variable.
3. **Fan-out is unbounded until it hits a hard wall.** Every query reaches every eligible online node, up to `MAX_NODES_PER_SESSION = 256`. A query's latency is the maximum over those nodes, which are consumer laptops.
4. **Data residency is impossible.** One Postgres instance sits in one region.

---

## 2. Goals, non-goals, SLOs

**Goals**

- G1. Remove every process-level singleton from the request path. No component's failure takes down more than one org's coordination.
- G2. Make tenant isolation physical (separate storage per org) **and** cryptographic (separate key per org, wrapped by an external root).
- G3. Revocation is linearizable per org. Once a policy write commits, no *new* grant reflects the old policy. Grants in flight expire at the session deadline plus 10 s, as today.
- G4. Per-org data residency (EU, and later FedRAMP), chosen at provisioning and immutable.
- G5. Selective query routing that never widens access and never leaks content above clearance.
- G6. Zero-downtime deploys for the control plane. Node reconnect storms are bounded.

**Non-goals**

- Moving the aligner off the user's device. Data sovereignty is the product.
- Hosting the GPU models on Cloudflare. They stay on a dedicated GPU pool (§12).
- Cross-org learning. No routing model or other model is trained on more than one org's signals.

**SLOs to design against** (proposed; they are the inputs to the capacity math in §11):

| SLO | Target |
|---|---|
| Control-plane availability (auth, session start), per org | 99.95 % monthly |
| Session start overhead (prompt received → first `retrieve` sent), p95 | ≤ 150 ms excluding the LLM rewrite |
| Revocation to effect (new sessions) | ≤ 1 s after commit |
| Revocation to effect (open browser sockets) | ≤ 5 s (push) |
| Node presence staleness | ≤ 30 s, corrected on use |
| RPO / RTO for org state | RPO 0 (synchronous replicated storage), RTO ≤ 15 min (PITR or logical restore) |

---

## 3. Threat model and trust boundaries

Moving to Cloudflare **puts Cloudflare inside the trusted computing base** (TCB) for everything except the aligner's index. TLS terminates at its edge, and plaintext prompts, answers and retrieved chunks pass through DO and Worker memory. That holds today for Railway and the Postgres host as well, but it has to be written into the DPA and the sub-processor list, and enterprise buyers will ask.

| Adversary | Mitigation in this design |
|---|---|
| Another tenant | Separate DO storage per org. Every DO RPC re-checks `org_id` against its own identity. Per-org grant keys mean a forged grant can't cross orgs (§8.3). |
| A compromised QueryDO, or prompt injection in a chunk | A QueryDO holds one question's grants, which name only that question's nodes, at their granted levels, and expire at its deadline. Retrieved text reaches the model only as escaped, untrusted data, and no grant or key is ever put in the model's context. It holds no org key: its only key is the per-question one in its memory. |
| A malicious or compromised aligner | It holds only its own device key. It can't mint grants, can't see other nodes' traffic, and its results are level-checked again in NodeDO. It can poison the routing index, which is bounded in §10.4. |
| A compromised gateway Worker (public surface) | It has no KMS credentials and no DO storage access, only RPC into DOs, which authorize independently (§5.1). |
| A Cloudflare storage or backup exposure | Values are sealed under org DEKs. KEKs are wrapped by the external KMS. PITR history contains only ciphertext. |
| A Cloudflare insider with code-execution capability | **Not defended.** Keys are in Worker memory while in use. That is inherent to any non-confidential-computing host, and it is stated plainly in the DPA. |
| A stolen user access token | 10-minute lifetime, sender-constrained for WebSockets (§9.1), revocation pushed to open sockets. |

---

## 4. A closer look at the original proposal

### 4.1 Why not team DOs

The access rule in `services/access_policy.py` is a function of **the whole org graph**:

- A team node is visible through direct membership, **through any ancestor team** (hierarchy inheritance), or **through a collaboration** from another team, capped at `max_clearance`.
- A node reachable through several routes takes `highest_clearance()` over all of them.
- Company nodes ignore teams entirely.

If teams are DOs, one `decide(principal, node)` reads the user's memberships (spread across N team DOs), each ancestor chain (more DOs), and collaborations (more DOs). There are no cross-DO transactions, so a decision is assembled from reads taken at **different moments**. Concretely: an admin removes Alice from team *Finance* and, in the same minute, adds a collaboration from *Finance* to *Audit*. A session start that reads Finance before the first write and Audit after the second has seen a state that never existed. That is a correctness bug in the security core, and it can only be "fixed" with version vectors and retries, which rebuild a single serialization point badly.

The capacity case for sharding is also absent. A 10,000-person org with 2,000 teams, 50,000 memberships, 5,000 nodes and 2,000 collaborations is about **5–10 MB** of SQLite and well under 1 ms of indexed lookups per decision. One object serializes it trivially (§11).

**Where the team-sharding instinct is right** is *derived, high-volume, rebuildable* state, where staleness costs recall and not security: the routing index (§10), and per-node classification rules, which can be large (§5.2, NodeDO).

### 4.2 Why the orchestrator is not "an instance per DO"

A DO is single-threaded: one isolate, one event loop, and CPU work blocks every other request to the object. The pipeline does real CPU work: RRF fusion across up to 256 × 20 chunks, token counting for budget packing, deep-mode loops. Run per team, one deep-mode query blocks every other query from that team. Run per org, it is worse.

Run per **question**, the objection disappears: the only thing a question's pipeline can block is that question. So the orchestrator becomes one Durable Object per question:

| Half | Nature | Home |
|---|---|---|
| History, the person's sockets, the list of their questions in flight | Stateful, one writer per person | `UserDO` |
| One question: grants, deadline, retrieval fan-out, context engine, LLM calls, resume checkpoints | Stateful for its lifetime (seconds to minutes), then gone | `QueryDO`, named `query:{org}:{sid}`, created with a `locationHint` near the GPU pool |

Revision 1 put the pipeline in a stateless Worker driven by a capability from UserDO. Per-question state (grants, the deadline, partial results for resume) then lived in UserDO, far from the GPUs, and every retrieval and every LLM hop crossed between the two. A QueryDO keeps that state next to the compute, makes each LLM hop short, gives cancellation and the deadline one owner (its alarm), and lets a dropped browser resume against an object that still exists. The price is DO duration billed for the question's lifetime, including the LLM stream (§11.4).

### 4.3 Why keys "in the DO" aren't enough

- **At rest:** Cloudflare already encrypts DO storage. A DEK stored in plaintext next to the data it protects adds nothing.
- **Isolation:** the boundary between DOs is *code*, not crypto. Any code with the namespace binding can `idFromName("org:<any>")`. A key per DO limits blast radius only if unwrapping it requires something that is checked **per org, outside the code path**: a KMS decrypt with `EncryptionContext = {org_id}`, logged in the KMS audit trail.
- **Deletion:** DO PITR keeps 30 days of history. Deleting rows doesn't delete them from PITR. Only destroying the key, or never storing plaintext, does (§13.2).

So: **one KEK per org**, wrapped by an external KMS root, cached unwrapped in DO memory only while the object is active. This is the existing `KeyService` hierarchy with the root swapped from `MASTER_KEY` to KMS, as `REMEDIATION_PLAN.md` §3.4 already anticipated.

---

## 5. Target architecture

### 5.1 Workers, and privilege separation by script

Separate Worker scripts, each with only the bindings its role needs. A bug in the public surface can't reach a KMS credential, because that script has none.

| Script | Public? | Bindings | Holds secrets |
|---|---|---|---|
| `gateway` | Yes (`api.…`, `ws.…`) | Service-binding RPC to `control`; rate-limit binding; D1 `directory` (read-only token); access-token **public** keys | None |
| `control` | No (service bindings only) | DO namespaces `OrgDO`, `UserDO`, `QueryDO`, `NodeDO`, `RouterDO`, `AccountDO`, `HandoffDO`; KMS credentials; Queues; Workflows; R2; Tunnel/VPC binding to the GPU pool | KMS client credentials, email blind-index key, GPU pool service token |
| `consumers` | No | Queue consumers: email, audit → R2, query events → R2 | Email provider token |
| `admin` | Behind Cloudflare Access (hardware-key SSO) | Service binding to `control` (superadmin RPCs only) | None |
| `tail` | No | Tail consumer for all of the above | Log-sink token |

QueryDO handles untrusted retrieved text, so its class lives in a script of its own (`query`), with only the GPU binding and bindings to `UserDO` and `NodeDO` in `control`: no KMS credential, no `OrgDO` (Q4, decided at P5).

The `tail` Worker applies the existing telemetry allowlist (`swarm_contracts/telemetry.py`, `logs.py`) **before** anything leaves Cloudflare. No other script ships logs directly.

### 5.2 Durable Object classes

| Class | Name key | Owns (authoritative) | Never holds | Size, worst case | Hot-path rate |
|---|---|---|---|---|---|
| **OrgDO** | `org:{org_id}` | Membership (role, baseline clearance), team tree and **team descriptions**, team_nodes, collaborations, positions, node registry (id, name, scope, floor, owner, device public key, **description**), presence view, invites, **org KEK (wrapped)**, **grant signing keys**, audit log (hot window), query-event rollups, policy epoch, outbox | Chat content, retrieved text, classification rules, raw query events | ≤ 50 MB for a 10k-person org | 1 `authorize` per session; rare admin writes |
| **UserDO** | `user:{org_id}:{user_id}` | Conversations and messages (sealed under the user's DEK), the user's browser sockets, the list of their questions in flight | Anyone else's data; any admin read path | ≤ 10 GB per user (history) | Token stream for the user's own questions |
| **QueryDO** | `query:{org_id}:{sid}`, `locationHint` near the GPU pool | One question: its grants and eligible nodes, the deadline alarm, retrieval and the context engine, LLM calls, resume checkpoints sealed under an in-memory key | Anything after the answer: `deleteAll()` when done, plus a cleanup alarm. Policy (it receives grants; it never decides) | KB to a few MB, for minutes | One per question |
| **NodeDO** | `node:{org_id}:{node_id}` | The server end of the local aligner's WebSocket (hibernated), outstanding retrievals (≤ 16), classification rules + manifest version + change history, node-reported unmatched paths, file-type counts per clearance band | Policy (it receives grants; it never decides). **Any index data**: the index stays on the user's PC (§1.1) | Rules for ~10^5 files ≈ 50 MB | Retrievals for queries that route to it |
| **RouterDO** | `router:{org_id}` (sharded `router:{org_id}:{k}` beyond ~5k nodes) | A copy of the routing metadata, kept current by OrgDO's and NodeDO's outboxes (node and team descriptions, embedded once per change; teams and positions; file-type counts per band), per-node bandit statistics (citations × question cluster × asker's team), per-node latency history, routing-model version; per-band content sketches **only for nodes opted into tier 2** | Anything authoritative; it is rebuildable from OrgDO, the NodeDOs and query events (and, for tier 2, from the devices) | Tier 0/1: ≈ 5k nodes × 64 clusters × 16 B ≈ 5 MB. Tier 2: up to ≈ 650 MB → sharded | 1 `route` per session |
| **AccountDO** | `acct:{user_id}` (jurisdictional) | Email (plaintext, sealed), password hash, OAuth links, MFA, refresh-token families, OTP state, login throttling, deletion state | Org data | KB | Login, refresh |

**`D1 directory`** (global, no plaintext PII):

```sql
CREATE TABLE account_index (
  email_bidx   BLOB PRIMARY KEY,        -- HMAC-SHA256(platform_index_key, normalize(email))
  user_id      TEXT NOT NULL UNIQUE,
  jurisdiction TEXT NOT NULL CHECK (jurisdiction IN ('default','eu','fedramp')),
  org_id       TEXT,                    -- NULL = solo; the authority for "one org per person"
  status       TEXT NOT NULL CHECK (status IN ('active','deleted_grace','purged'))
);
CREATE TABLE org_index (
  org_id TEXT PRIMARY KEY, owner_user_id TEXT NOT NULL UNIQUE,   -- one org per owner
  jurisdiction TEXT NOT NULL, status TEXT NOT NULL, plan TEXT NOT NULL
);
```

The directory holds exactly what the gateway needs to compute a DO id **before** it knows anything else: which object, in which jurisdiction. Emails live only in the jurisdictional `AccountDO`, so EU residency holds for PII.

**Other platform pieces:**

| Need | Primitive | Why this and not a DO alarm |
|---|---|---|
| Provisioning (Stripe → org) | **Workflows** | Multi-step and must be idempotent across Stripe, D1 and several DOs, with visible step history |
| Deletion grace (30 days) → warning (−7 days) → purge | **Workflows** with `step.sleep` | Month-long durable timers with a per-step audit trail; cancellable on restore |
| Emails, audit export, query events | **Queues** → consumer Workers | At-least-once delivery with retries and a DLQ, decoupled from the request path |
| Audit archive, query-event lake, org logical backups | **R2** (bucket lock / WORM for audit) | Volume beyond the 10 GB-per-DO cap (§11.3) |
| Coarse abuse limits | Rate Limiting binding + WAF + Turnstile | Per-location and approximate, which is fine for abuse. Exact limits (OTP attempts) live in `AccountDO`. |

### 5.3 Addressing: no routing table

```ts
// gateway, after authentication: every id is derived, never looked up per request.
const ns = (b: DurableObjectNamespace, jur: Jurisdiction) =>
  jur === "default" ? b : b.jurisdiction(jur);

const org  = ns(env.ORG,  claims.jur).getByName(`org:${claims.org}`);
const user = ns(env.USER, claims.jur).getByName(`user:${claims.org}:${claims.sub}`);
```

- Names are built **only** from ids taken from verified tokens, never from request bodies or paths.
- Every DO stores its own identity (`org_id`, plus `user_id` or `node_id`) on first activation and **rejects** any RPC whose arguments name a different org. This guards against a gateway bug that addresses the wrong object.
- `jurisdiction` is an access-token claim (`jur`), copied from the directory at login. An org can't change jurisdiction. Moving it is an export/import migration, not a flag.

---

## 6. A query, end to end

```text
browser ─WS─► gateway ──► UserDO(org,u)              OrgDO(org)          QueryDO(org,sid)               RouterDO    NodeDO(n_i) ─WS─► aligner
   │ {prompt, conv?, deep, scope, filter}
   │                        1 persist user msg (sealed, user DEK)
   │                        2 authorize(u, scope, filter) ─► decide() over policy @epoch
   │                                                       mint grants (org Ed25519 key)
   │                          ◄── {eligible[{node,lvl,grant}], epoch, presence}
   │                        3 load turns (downgrade watermark)
   │                        4 start({grants, eligible, turns, deadline, ceiling}) ─────► set deadline alarm
   │                                                                                    rewrite (LLM)
   │                                                                                    route(q, asker teams) ─────► subset of eligible
   │                                                                                    retrieve(n_i, req) + grant ────────────► NodeDO.retrieve
   │                                                                                                                             verify org, grant.aud
   │                                                                                                                             send frame, await ────► verify grant
   │                                                                                                                             re-check lvl, ceiling ◄── filter at lvl
   │                                                                                    context engine, synthesize (LLM stream)
   │  ◄── token batches ◄── tokens (coalesced 50 ms, credit-based flow control) ◄────────
   │                        5 done: seal answer + sources (no snippets) + source_levels (+ deep-mode excerpt note); enqueue query event
   │                                                                                    deleteAll()
   │  ◄── done{sources, nodes_queried, conv}
```

**QueryDO's surface** is a typed RPC interface in `@swarm/contracts`, called only by UserDO:

```ts
interface QueryDORpc {
  /** Once. Grants come from OrgDO through UserDO; QueryDO decides nothing about access. */
  start(q: { orgId: OrgId; userId: UserId; sid: Sid; grants: Grant[]; eligible: Eligible[];
             turns: Turn[]; prompt: string; deadlineMs: number; ceiling: Level }): ReadableStream<QueryFrame>;
  /** Browser close, revocation (OrgDO's outbox reaches UserDO, which cancels by name), or the user. */
  cancel(reason: CancelReason): Promise<void>;
  /** A browser that reconnected after a deploy picks the stream up from its last frame. */
  resume(fromSeq: number): ReadableStream<QueryFrame>;
}
```

- **Grants stay outside the model's context.** QueryDO attaches the grant for node *n* to a retrieval on *n*. A node that is not in `eligible` has no grant, so it can't be retrieved from, whatever the pipeline code or the model asks for.
- **The per-question key.** Anything QueryDO saves mid-question (resume checkpoints, fetched chunks) is sealed under a key generated in its memory and never wrapped or stored. If the object is evicted, the saved data can't be read; the question restarts its retrievals by chunk id or fails within its deadline. When the answer is done, QueryDO deletes its storage, and a cleanup alarm does so if it never finishes.
- **Identity.** QueryDO stores `{org_id, user_id, sid}` on `start` and refuses any later call naming others (§5.3).

Compared with relay protocol v2 today, this **removes** the orchestrator WebSocket, the `org_id` cross-checks on every frame (each question is its own object), and the shared process that sees every org's grants.

**Cancellation.** A browser close, the deadline, or a policy revocation cancels the question: QueryDO rejects its pending retrievals and aborts its LLM fetches, so the stream stops. The deadline is QueryDO's own **alarm**, so it fires even if a fetch hangs.

**Latency budget** (excluding the LLM):

| Hop | p95 |
|---|---|
| Browser → gateway → UserDO (same region) | 20 ms |
| UserDO → OrgDO `authorize` (cross-region worst case) | 120 ms |
| Grant minting, Ed25519 × 256 | 15 ms |
| UserDO → QueryDO `start` (QueryDO near the GPU pool) | 50 ms |
| `route` | 20 ms |
| QueryDO → NodeDO → aligner, per retrieval | node RTT + 10 ms |
| QueryDO → GPU pool, per LLM hop | ≤ 5 ms (same location) |

The OrgDO round trip dominates, so OrgDO is created with a `locationHint` taken from the org's billing region. QueryDO sits near the GPUs because a question makes several LLM calls (rewrite, SQL, deep-mode hops, synthesis) and only one round trip to UserDO.

---

## 7. Consistency model

There are no cross-object transactions. Every cross-object invariant is therefore upheld by **one** of the following, and the design names which.

### 7.1 Single-writer authority

| Invariant | Sole authority | Mechanism |
|---|---|---|
| Who may read which node, at what level | OrgDO | `decide()` runs only there; grants are minted only there, at a known `epoch` |
| Classification rules of node *n* | NodeDO(n) | Writes arrive with an OrgDO-signed **admin capability token** (actor, node, `max_level`, exp 60 s), which replaces today's in-transaction `_enforce_grant_cap` |
| One email ↔ one account | D1 `account_index.email_bidx` PK | Unique constraint on the single primary |
| One org per person, one per owner | D1 `account_index.org_id`, `org_index.owner_user_id UNIQUE` | Compare-and-set `UPDATE … WHERE org_id IS NULL` |
| A user's history | UserDO | Only writer |
| A question in flight | QueryDO | Only writer; UserDO holds only its name |

### 7.2 Cross-object effects: a transactional outbox per DO

Every DO that causes effects elsewhere writes them to an `outbox` table **in the same SQLite transaction** as its state change. An alarm drains the outbox with idempotency keys. Receivers dedupe on `(source, seq)`.

```ts
// Inside any DO. ctx.storage.transactionSync gives atomicity across the state change and the outbox row.
this.ctx.storage.transactionSync(() => {
  this.sql.exec("DELETE FROM team_members WHERE team_id=? AND user_id=?", team, user);
  this.bumpEpoch();                                                     // policy epoch, monotonic
  this.sql.exec(
    "INSERT INTO outbox(seq, target, kind, payload) VALUES (?, ?, 'revoke_sessions', ?)",
    this.nextSeq(), `user:${this.orgId}:${user}`, JSON.stringify({ epoch: this.epoch }),
  );
  this.audit("security", "team_member_removed", { team, user });     // same transaction
});
await this.ensureAlarm();   // drain: exponential backoff, at-least-once, DLQ after N attempts
```

Receivers apply effects **monotonically by epoch**: a `revoke_sessions{epoch: 41}` that arrives after `{epoch: 42}` is a no-op.

### 7.3 Sagas for the invariants that span the directory

**Accept invite** (`one org per person`):

1. OrgDO: invite `pending → accepting` (idempotency key = invite id).
2. D1: `UPDATE account_index SET org_id=:org WHERE user_id=:u AND org_id IS NULL` → 0 rows means 409.
3. OrgDO: `accepting → member` (commit role and clearance), plus an audit row.
4. On a failure after step 2: compensate with `SET org_id = NULL WHERE org_id = :org`. Driven by a Workflow so it survives crashes.

A nightly **reconciler** (Workflow) compares D1's `org_id` with OrgDO membership and pages on drift. Drift should be impossible; the reconciler is the proof.

### 7.4 What may be stale, and how much

| Data | Staleness allowed | Corrected by |
|---|---|---|
| Presence in OrgDO | ≤ 30 s | NodeDO pushes connect/close with a connection epoch; a retrieve to an offline node fails fast and NodeDO pushes `offline` |
| Routing sketches | Minutes | Staleness costs recall, never access: routing only narrows an already-authorized set |
| Policy in an open session | ≤ session deadline + 10 s | Same as today's grant expiry, plus the push revocation in §7.2, which reaches UserDO, which cancels its QueryDOs by name, within seconds |
| Routing metadata in RouterDO | Seconds to minutes | The outbox copies descriptions, teams and counts on change; staleness costs recall, never access |

---

## 8. Key management

### 8.1 Hierarchy

```text
External KMS key (AWS KMS multi-region, or customer BYOK)          ← never leaves the HSM
  └── Org KEK v{n}   wrapped: KMS.Encrypt(ctx={org_id, kek_version}); stored in OrgDO
        ├── DEK (org, purpose)                 wrapped by KEK; in OrgDO
        ├── DEK (org, user, purpose)           wrapped by KEK; stored in UserDO (user history)
        ├── DEK (org, node, purpose)           wrapped by KEK; stored in NodeDO (classification paths)
        ├── grant signing keys (Ed25519)       private half sealed by DEK(org, "grant_keys")
        └── blind-index keys (per purpose)     sealed by DEK(org, "bidx:<purpose>")
Platform scope (accounts): KMS key "platform" → platform KEK → DEKs in AccountDO
Outside the tree: QueryDO's per-question key, generated in memory, never wrapped or stored
```

- **Unwrapping a KEK is a KMS call with an encryption context**, which the KMS key policy *requires* to contain `org_id`. Every unwrap is logged in CloudTrail with the org. That log is the cross-check on our own code: an unwrap for an org with no corresponding session or admin activity is an alert.
- **Child DOs never call KMS.** UserDO and NodeDO request their DEK from OrgDO over RPC (`OrgDO.unwrapDek(wrapped, purpose, subject)`). OrgDO verifies the caller's identity (`purpose`/`subject` must match the requesting object's name) and returns the DEK. It is cached in the child's memory and dropped on hibernation or eviction. Child objects never hold the KEK, so a bug in UserDO can't decrypt another user's history: OrgDO refuses a DEK whose subject isn't the caller.
- **Caching:** the KEK is cached in OrgDO memory for the object's active life, hard-capped at 1 hour, then re-unwrapped. Cost: about one KMS call per org-activation-hour, which is cheap. The availability coupling is real (a KMS outage means a cold OrgDO can't start) and is mitigated with multi-region KMS keys plus regional failover in the KMS client.
- **Envelope format unchanged:** `v2:{dek_id}:{base64(nonce‖ct‖tag)}`, AES-256-GCM via WebCrypto, AAD = canonical `{scope, table, column, row, subject}` exactly as `services/crypto.py` builds it. Cross-language test vectors under `shared/src/swarm_contracts/data/crypto_vectors.json` pin Python and TypeScript to identical bytes, so data migrates **without** re-encryption (§15).

### 8.2 BYOK and HYOK

Enterprise orgs can supply their own KMS key ARN. Their org KEK is wrapped under *their* key, via a cross-account grant. The customer can revoke that grant at any time, and the next OrgDO activation then fails closed. That is a real, sellable control, and it costs nothing extra in this design.

### 8.3 Per-org grant keys

Today one platform Ed25519 key set signs every org's grants. Under this design each OrgDO holds its **own** key set with the existing four-state lifecycle (`next → active → retiring → retired`, `services/grant_keys.py`), driven by an OrgDO alarm:

- JWKS moves to `GET /.well-known/swarm-grant-keys/{org_id}`, served by the gateway from OrgDO and edge-cached for 60 s. The aligner already knows its org.
- A leaked org key forges grants **for that org only**, and the aligner's existing `org` claim check now has a cryptographic backing instead of only a claim comparison.
- Grant claims are unchanged (`iss, aud=node_id, org, sub, sid, lvl, jti, iat, nbf, exp`), so the aligner verifier changes only its JWKS URL.

---

## 9. Authentication and authorization

### 9.1 People

| Token | Format | Lifetime | Verified by |
|---|---|---|---|
| Access | EdDSA JWT: `sub = user_id` (**not** the email, as today), `org`, `jur`, `role`, `epoch`, `cnf` | 10 min | `gateway`, statelessly, against public keys |
| Refresh | Opaque, 256-bit, stored hashed in `AccountDO` as a *family* | 30 days, rotated on every use | `AccountDO`. Reuse of a rotated token revokes the whole family (theft detection). |
| WebSocket | Access token at upgrade (subprotocol header, never the URL); the socket must receive a fresh token within each 10-min window or UserDO closes it (4001) | — | `UserDO` |

- `token_version` becomes `AccountDO.epoch`. Bumping it (sign-out everywhere, password reset, deletion) makes `AccountDO` push `revoke` to UserDO, which closes sockets immediately. Access tokens die by expiry at most 10 minutes later. Sensitive HTTP routes (admin writes, deletion) also check `epoch` against `AccountDO`.
- **Argon2id inside Workers:** the isolate has 128 MB, so the current parameters must be checked. Use a WASM Argon2id at m = 19 MiB, t = 2, p = 1 (the OWASP minimum) in `AccountDO`, and keep the transparent rehash-on-login that already exists to migrate old hashes. Login throttling per account is exact, in `AccountDO`. Per IP it is approximate, through the rate-limit binding and Turnstile.
- **OAuth desktop handoff** (`oauth_sessions`): this becomes a short-lived `HandoffDO:{session_id}` (5 min, alarm self-destruct). That replaces a sweep job and table with an object whose lifetime *is* the TTL.

### 9.2 Nodes

The current registration token is a bearer credential. Replace it with a **device key**:

1. At registration the app generates an Ed25519 keypair. The private key goes in the OS keychain (Tauri already uses it) and never leaves the device.
2. An admin-authorized enrollment, or the user's own node within the org policy, stores the **public** key in OrgDO's node registry and in NodeDO.
3. Connecting: the aligner sends a JWT it signs with the device key (`aud = ws.…`, `sub = node_id`, `org`, `jti`, `exp ≤ 60 s`) in the upgrade request. The gateway routes to NodeDO, which verifies it against the stored public key and rejects a reused `jti` (cache size ≤ 2 × the exp window).
4. Revoking a node deletes its public key in NodeDO and OrgDO. The socket closes with 4003, and the aligner exits 77 as it does today.

The node holds no shared secret, so a database leak gives an attacker nothing to impersonate a node with.

### 9.3 Authorization surface

All authorization **decisions** stay in OrgDO's ported `decide()` plus the existing role ladders (`_require_team_admin`, `_require_team_manager`, `can_delete_user`), ported with their decision tables as JSON test vectors shared by both implementations during migration. Other objects check **capabilities** that OrgDO issued (grants, admin capability tokens), never policy.

---

## 10. Selective query routing

### 10.1 The problem, quantified

Today every eligible online node is queried, up to 256. The cost of fan-out to *N* nodes:

- **Latency** ≈ the p99 of the max of *N* draws from a heavy-tailed laptop latency distribution. At *N* = 100, the session's p50 is roughly a single node's p99.
- **Load**: *N* local hybrid searches on users' machines per question.
- **Exposure**: *N* nodes see the query text.
- **Hard wall**: an org with more than 256 eligible nodes *can't* be served correctly today, because the rest are silently out of reach.

### 10.2 Signals, in three tiers of data locality

The index is on the user's PC, so the router can't search it. The router can only use signals that cross the device boundary. The tiers are ordered by what they require to leave the device, and each is a per-org setting. Tier 2 is also per node, with the node owner's consent.

**Tier 0: no content leaves the device (the default).** Signals people wrote, signals the server already has, and file-type counts:

| Signal | Source of truth | Notes |
|---|---|---|
| Node profile (revised 2026-10-30) | NodeDO, computed on the PC | Averaged chunk embeddings per clearance band, in the node's own model, which the question must be embedded with too. Makes a node useful from its first question with nobody writing anything. The router reads only bands at or below the asker's level on that node. |
| Node description, optional | OrgDO's node registry, written by the node's owner or an admin | People wrote it for people. Adds to the profile, and replaces nothing. Embedded once per change in RouterDO. |
| Team descriptions | OrgDO (`teams.description`, exists today), optional | Visible to anyone who can reach the team's nodes; the admin UI says so when editing. A team without one is described by the mean of its nodes' profiles, computed per asker from the bands they may read, so no team text is generated |
| Asker's teams and position | OrgDO | A **prior, not a filter**: exploration keeps other teams' nodes reachable |
| Behavioral utility | `done` citations: did node *i* contribute a cited chunk, keyed by a cluster of the **question's** embedding and the asker's team | The question is the asker's own text, embedded in QueryDO. No node content is embedded off-device. Learned within one org only. |
| File-type counts per clearance band | NodeDO (`node_stats`, counted on the PC) | Counts per extension in 8 quantile bands of the node's own levels. The router reads only bands at or below the asker's level on that node. |
| Structural | Verticals the node reports in health (text/code/tabular), node scope and teams | Already sent today |
| Latency and availability | NodeDO timings per retrieval | Lets the router drop a chronically slow laptop below a useful node, and sets a per-node soft deadline |
| `source_mentions` | File names in the prompt | Nodes resolve names locally (as today), so a mention sends that retrieval to every eligible node: it is cheap and exact |

Descriptions and teams make a new node useful from its first question, before any citation history exists; forced exploration (§10.3) covers nodes without a description. Expect a real cut in fan-out for orgs whose nodes are described and whose teams have stable topics, and little for orgs that ask about everything everywhere. Shadow mode measures which.

**Tier 1: a score-only probe (opt-in per org).** Phase 1 sends the query to every eligible node in a new `probe` mode. On the PC, at the grant's level, the node runs its normal hybrid search and returns **only** a summary: the top-3 fused scores and the count of hits above a threshold. It returns no text, no chunk ids and no file names. Phase 2 retrieves fully from the top-*B*. The probe has a short soft deadline (≈ 300 ms), so slow laptops are skipped unless their tier-0 utility is high.
- *What it saves:* text reconstruction, transfer, and rerank/LLM context for the nodes that drop out, plus tail latency through the probe deadline.
- *What it doesn't save:* the search on each PC, which is most of a retrieval's CPU, or exposure, since every eligible node still sees the query, exactly as today. Be clear-eyed: tier 1 helps latency and context quality, not device load or privacy.

**Tier 2: content sketches (opt-in per org *and* per node, with explicit consent; off by default).** These are the only signals derived from the local index that are ever stored off the device. They are computed **on the PC** per **clearance band**. A band is a contiguous range of levels; with 8 quantiles of the node's own level distribution, a band never exceeds its contents. Only aggregates leave the device:

| Signal | Computed on the PC | Sent to RouterDO | Leak bound |
|---|---|---|---|
| Semantic | k-means (k ≤ 32) over each band's chunk embeddings | Centroids, int8, **only for clusters with ≥ 20 chunks**; optional Gaussian noise σ tuned to keep routing recall loss < 1 % | Centroids of ≥ 20 chunks resist embedding inversion far better than single vectors. This is *not* a formal guarantee, and it is opt-out per node. |
| Lexical | Top-*m* BM25 terms per band, **HMAC'd with the org's routing key** into a 4096-bit Bloom filter | Bloom filter per band | Cloudflare sees keyed hashes; the key is an org DEK |
| Structural | Verticals present (text/code/tabular), table schema hash, file-class histogram | Counts | Low |
| File names | HMAC'd normalized file names | Bloom filter | Lets `source_mentions` force-route to the node that holds the file |

**Recommendation:** ship tier 0 first. Its only aligner change is the `node_stats` counts, and it keeps the sovereignty story intact. Offer tier 1 to orgs where latency is the complaint. Treat tier 2 as an enterprise feature that customers turn on knowingly, and only if shadow data shows tiers 0 and 1 leave real recall or latency on the table.

### 10.3 The algorithm

For a session with eligible set *E* (from OrgDO), where each node *i* has its granted level ℓᵢ. Terms whose signal a node's tier doesn't provide are zero, and *w* is fit per tier.

```text
util_i    = Thompson sample from Beta(α_{i,k,t}, β_{i,k,t}),  k = cluster(q), t = asker's team   # tier 0
desc_i    = cos(q, embed(description_i ⊕ descriptions of node i's teams))           # tier 0
prior_i   = f(asker's teams and position, node i's teams)                           # tier 0: a prior, never a filter
ft_i      = match(file types q implies, counts_{i,b}) over b ≤ ℓ_i                  # tier 0: ONLY bands the user may read on node i
lat_i     = P(node i answers within the soft deadline)                              # tier 0
probe_i   = calibrated top score from the on-device probe                          # tier 1
bands_i   = { b : b.max ≤ ℓ_i }                                                     # tier 2: ONLY bands the user may read on node i
sem_i     = max_{b∈bands_i, c∈b} cos(q, centroid_{i,b,c})                           # tier 2
lex_i     = |terms(q) ∩ Bloom_{i,b}| / |terms(q)|  over b ∈ bands_i                 # tier 2
score_i   = w·[util_i, desc_i, prior_i, ft_i, lat_i, struct_i, probe_i, sem_i, lex_i]  # w fit offline per org, then frozen
forced    = nodes for source_mentions ∪ cold nodes (no description and too little evidence; capped)
S         = forced ∪ top_B(score) ∪ ε-explore(E \ top_B)
```

- **Adaptive *B*** (default 8, at most 32; superseded 2026-11-10: the budget is now the settled `ceil(3·sqrt(online eligible nodes))` clamped to 3..32, see §10.5): expand to the next *B* when (a) the fused results' top rerank score is below τ, or (b) the score distribution is flat (normalized entropy above η). This is a two-phase cascade: phase 2 costs one extra round trip and runs only on low confidence.
- **Fallback:** if more than 30 % of *E* is cold (no description and no citation history), or the router errors or misses its 20 ms budget, query all of *E* (capped at `MAX_NODES_PER_SESSION`, sorted by score). **Failing open on recall is correct here, because access was already decided.**
- **Complexity:** tier 0/1 is O(|E|), well under 1 ms. Tier 2 is O(|E| · Σ_b k · d). For |E| = 1,000, 8 bands, k = 32, d = 512 that is about 1.3 × 10⁸ int8 multiply-adds, roughly 40–80 ms in JS, which is over budget. So: keep a per-node *max-band* summary centroid for a first pass (about 1.6 × 10⁷ operations, ≈ 8 ms), then do exact scoring on the top 64. Above roughly 5k nodes, shard RouterDO by `hash(node_id) mod K` with scatter-gather, or move centroids into **Vectorize** with an `org_id` namespace and `node_id`/`band` metadata filters.
- **`no_match` (2026-11-16):** a node that answered every search of a question `no_match` (RFC 0002 decision 11) is reported in `RouteOutcome.noMatch`. In a clustered question it counts as a miss for `util` even when the answer cited nothing (otherwise an uncited answer teaches nothing), and RouterDO keeps a per-(node, cluster, team) `no_match` count beside `cited` and `missed`. Node ids and counts only: no question text.
- **Profiles v3 and the Bloom lane (2026-11-19, RFC 0002 §9):** `node_profile` v3 carries up to 16 centroids per band (the node ships a k-means codebook of at most 8) and two keyed Bloom filters per band, `terms` and `names`; it replaces the tier-2 lexical and file-name rows above, and is on by default with an owner opt-out on the node (RFC 0002 decision 1). `sem_i` stays the best readable centroid. `lex_i` is not a weight: it is a lane. The question's gate terms (the WebAssembly build of the node's tokenizer, `gate_terms`) are tested against each node's `terms` filters in bands at or below the asker's level there, and a node whose readable filters hold *all* of them is forced in; a node whose readable `names` filters hold any of the question's gate terms or name entries is forced in too. At most 4 lane nodes, best-scored first, on top of the budget, like cold nodes. Filters under a routing key other than the workspace's current one, or built by another tokenizer version, are not read. A question without gate terms is routed exactly as before. The workspace's routing key is one per org, sealed in OrgDO (`routing_keys.key`), sent to each node in `routing_key` after `node_config` on every connect, and rotated by an operator (AdminApi); a node sends v3 only after receiving it, v2 otherwise, and both are read. The lane's additions are returned in `RouteAnswer.gated` and recorded per node and lane (`lane_evidence`: routed, cited, no_match) beside the ordinary evidence, where a lane node that answered `no_match` also counts as a miss.
- **Learning:** `util` is a contextual Thompson sampler (Beta per node × query cluster, with clusters as k-means over query embeddings and k = 64 per org). ε-exploration prevents starvation: a node that is never queried never earns evidence. The weights *w* are refit offline weekly, per org, by logistic regression on "node contributed a cited chunk", using shadow-mode data (§10.5).

### 10.4 Security rules (non-negotiable)

1. **Routing only narrows.** `route()` takes *E* from the session and returns a subset of it. It is impossible to route to a node without a grant, because `retrieve` checks the session's grant map.
2. **Bands at or below the granted level only** (file-type counts in tier 0, sketches in tier 2), and **probes run at the grant's level on the device** (tier 1). Without this rule, the *choice* of nodes reveals that "node X has content close to your question at a level you can't read". The browser receives `nodes_queried`, so that is an observable channel. With the rule, routing reveals nothing the user couldn't learn by querying.
3. **`nodes_queried` is the routed set**, which is safe given rule 2.
4. **Poisoning:** a node owner can craft probe scores or sketches to attract queries. The worst case is that node receives query text it would have received anyway under full fan-out, so the exposure is bounded by today's behaviour. Per-node attraction rate is monitored (score share far above citation share is an alert).
5. **No cross-org signal, ever.** RouterDO is per org, weights are per org, and there is no global model.
6. **Query embeddings** used for clustering are sealed under the org DEK and retained 30 days. Prompts are never stored outside the user's history.
7. **Descriptions are disclosed by design.** A team description is visible to anyone who can reach the team's nodes, and a node description to anyone who can reach the node; the admin UI says so where they are written. The router never shows a description to someone who could not otherwise see it.

### 10.5 How it ships

1. **Shadow:** full fan-out continues, and the router logs what it *would* have chosen.
2. **Metric** (revised 2026-10-31): *cited-node recall* = |nodes the answer cited that the route kept| / |nodes the answer cited|, plus node-count reduction and p95 session latency. "Cited" means named as `[n]` in the answer, not merely given to it: the documents packed into a prompt come from nearly every node, so counting those scores any route at about the share of nodes it keeps. An answer that cites nothing teaches nothing.
3. **Gate per org:** enable when cited-node recall ≥ 0.98 over the last 1,000 sessions. Disable automatically if it drops below 0.95.

> **Note (2026-11-10):** The 1,000-session shadow gate above is replaced. Routing is live from the first question when the org's mode is `on`, using node profiles. The number of nodes asked is the settled budget `ceil(3·sqrt(online eligible nodes))`, clamped to 3..32 (replacing the fixed 8). It starts wider (half the online nodes) and tightens as audited recall reaches 0.98 over 200 cited sources. Early questions are audited (sent to everyone) 20% of the time, falling to 5%. Routing turns itself off if recall over ≥ 30 cited sources is below 0.95, and re-opens when the Wilson lower bound of recall is ≥ 0.95 over ≥ 50 cited. Recall is counted per question: a question is kept when the route held at least one computer the answer cited, which is what keeps the answer reachable. The settled route is what is measured whenever routing is not live (shadow, or switched off by itself), so a switched-off route can re-open once the settled route keeps 0.95; while live, the audited questions measure the route as served.

---

## 11. Scalability analysis

### 11.1 Platform limits that shape the design

| Limit (SQLite-backed DO) | Value | Consequence here |
|---|---|---|
| Storage per object | 10 GB | Query events (§11.3) and audit beyond the hot window go to R2; history is sharded per user |
| Memory per isolate | 128 MB, shared by co-located objects of a class | Never hold a whole org's membership in memory. Use indexed SQLite and an LRU of compiled per-user `Access` (≤ 10 MB). Argon2 parameters (§9.1). |
| CPU per request/message | 30 s default, up to 5 min configured | Not a constraint for coordination. QueryDO's pipeline is mostly waiting on nodes and the GPU pool; its CPU (fusion, rerank cut, packing) is well under the default per question, and deep mode is bounded by the question's deadline. |
| WebSocket message received | 32 MiB | **`MAX_FRAME_BYTES` today is ≈ 33.4 MB** (25 MiB audio base64 + 64 KiB), which is over the limit. Transcription audio moves to an HTTP upload (to R2 via pre-signed URL, or a streamed `POST`), never a WS frame. |
| Hibernatable sockets per object | 32,768 | Irrelevant (one per NodeDO, a few per UserDO) |
| Throughput per object | ~1k simple req/s (soft) | OrgDO sizing below |

### 11.2 Hot spots

| Object | Load at the 10k-person reference org | Ceiling | Headroom / scale path |
|---|---|---|---|
| OrgDO | Peak ≈ 20 session starts/s → 20 `authorize` (≈ 1–2 ms CPU each with 256 grants) + presence events ≈ 5/s | ≈ 400 authorize/s | 20×. Past that: a **compiled per-user Access cache** in UserDO, keyed by `epoch` and invalidated by the outbox push, so OrgDO only mints grants (~0.06 ms each) |
| UserDO | One person's questions; tokens coalesced at 20 Hz | Trivial | — |
| QueryDO | One question | Trivial: there is one per question, so load spreads across objects | Placement near the GPU pool; admission (§12) |
| NodeDO | ≤ 16 outstanding retrievals (existing limit) | Bound by the laptop, not the DO | — |
| RouterDO | 20 `route`/s × ≈ 8 ms | ≈ 120/s | Shard (§10.3) |
| D1 directory | Logins/refresh reads (read replicas); writes only on signup/invite/delete | Single-primary writes ≈ hundreds/s | Ample; shard by `email_bidx` prefix into several D1s if ever needed |
| **GPU pool** | Every session | **The real bottleneck** | §12: per-org weighted fair admission |

### 11.3 Where data volume goes

| Data | Volume, 10k-person org | Home |
|---|---|---|
| Policy and registry | ≈ 10 MB | OrgDO |
| Audit hot window (90 days) | ≈ 50 MB | OrgDO, then archived to R2 (WORM) |
| Query events (400-day retention, 20 q/person/day, ~300 B) | **≈ 24 GB** | **Cannot live in OrgDO.** Queue → R2 (Parquet, partitioned `org_id/date`), plus hourly rollups in OrgDO for the admin dashboards |
| History | Up to 10 GB per person | UserDO |
| Classification rules | Up to ~50 MB per node | NodeDO |

### 11.4 Cost guardrail

DO duration is billed while an object is in memory. A non-hibernating NodeDO costs 128 MB × 86,400 s ≈ 11,000 GB-s per day; at 5,000 nodes that is ~5.5 × 10⁷ GB-s per day (on the order of hundreds of dollars per day at list price, so verify current pricing). Hence:

- Node sockets are accepted with `ctx.acceptWebSocket()` (hibernation).
- Heartbeats use `setWebSocketAutoResponse`, which never wakes the object.
- **The aligner's 60 s classification poll (`manifest_sync.py`) must become push-only.** NodeDO sends `manifest_version` when it changes, plus once on connect. Otherwise every node wakes its DO every minute, all day.
- **QueryDO is billed for each question's lifetime.** At the reference org (10k people, 20 questions per person per day, ≈ 30 s each, 128 MB) that is 200,000 × 30 s × 0.125 GB ≈ 7.5 × 10⁵ GB-s per day, about 1 % of an always-awake node fleet. It ends at `deleteAll()` or the deadline, never later.

---

## 12. Compute: the pipeline and the GPU pool

**Target:** the pipeline is ported to TypeScript (`@swarm/context`) and runs inside QueryDO (§6). Until then, QueryDO drives the existing Python orchestrator over one relay-v2 session per question (plan P5.3).

| Python dependency | Replacement |
|---|---|
| `sqlglot` pre-validation | **Move validation to the aligner's `sql` mode**, which is already the security boundary because it runs DuckDB. The correction loop feeds the aligner's parse/plan error back to the LLM. That is a stronger design: one validator, at the boundary. |

> **Note (2026-11-15), spreadsheet questions (RFC 0002 decision 4):** for a question the rewrite sends to the `tabular` vertical (and not broad), QueryDO's pipeline (`@swarm/context` `tabular.ts`) asks each node it searches for **schema cards** (a `search` over `tabular` only), has the `sql` stage model write **one statement or decline** from the question, the cards (their warnings included) and the node validator's dialect rules, and sends the statement to **the same node in `sql` mode under the same grant**. A validator rejection or execution error gets **one repair** with the node's message; then it gives up, so at most two statements reach a node per question. Rows, provenance and the tables' warnings go to the answer as its first documents; the answer ends with the warnings as fixed text, and opens with "I could not compute this" when the model declined or SQL failed. Bounds (`TABULAR`): 4 nodes, 8 cards a node, 40,000 prompt characters, 50 rows, 45 s for the stage. The request carries no level; the node takes it from the grant, and its validator and read-only DuckDB are the boundary, so a model fooled by text in a card can only produce a statement the node refuses or runs at the grant's level. Card text, SQL, node errors and rows are never logged (counts and outcome codes only) and never reach error reporting.
| Token counting for budget packing | The model's tokenizer through the LLM server's `/tokenize`, batched once per session, or a WASM tokenizer for the deployed model family |
| Prompts (`prompts/`) | Ported as typed functions. Prompt name and version stay in telemetry. |
| RRF, budget, deep-mode loop | Straight ports; covered by the existing orchestrator tests rewritten as shared JSON fixtures |

**The context engine.** After the parity port, QueryDO assembles the context in stages, each behind a flag and kept only if the answer eval (plan P0.4) improves or holds: pool the results of every node and sub-question; drop near-duplicates across laptops (cosine > 0.95); rerank with a cross-encoder; cut at a relevance threshold τ calibrated on the eval set; give each sub-question its share; diversify by node (MMR) so one node can't flood the context; compress extractively, keeping offsets so citations stay exact; put the best evidence at the ends. It spends a **fixed evidence budget** (≈ 6–12k tokens, tuned by eval), not the whole window. When the evidence is weak it widens the routed set once; if it is still weak, it answers that the sources the user can access don't cover the question instead of guessing. Broad questions go through map-reduce.

> **Note (2026-11-16, RFC 0002 decision 11):** a node answers a search in one of three states, `retrieve_response.match_state` (absent from older nodes: treated as before). `no_match` is an ok answer with no results: it contributes nothing, is not a failure, and is reported to RouterDO as a wasted route (below). `weak` results (also flagged per result in `metadata.match`) are only candidates: after the cross-encoder they are kept only when their rerank score is at least `CONTEXT_WEAK_MIN_SCORE` (default 0.5, uncalibrated), and dropped when there is no rerank score (`CONTEXT_WEAK_UNJUDGED=drop`, the default); a broad question's survey, which reads documents by name, ignores the flags. When every result was weak and none survived, or every node said `no_match`, and nothing was computed, the answer is the fixed "not in the sources you can access" text and no model is called. `match` results behave as before. A spreadsheet statement that hits a file changed since indexing (`sql_error.error_kind = stale`) is not repaired; the answer says the file is being re-indexed. Results name documents relative to the shared folder (`<folder>/<path>`, RFC 0002 §10); QueryDO's Session cuts an absolute path from an older node to the same form before anything sees it.

**GPU pool access:** the LLM, rerank and STT servers stay off Cloudflare and are reached over **Cloudflare Tunnel** (no public endpoint), with a service token checked at the tunnel. QueryDO is created with a `locationHint` near the pool.

**Admission control:** an `AdmissionDO` per GPU backend runs weighted fair queuing across orgs. The weight comes from the plan, and the per-org cap is the existing `SWARM_MAX_SESSIONS_PER_ORG`. Each object handles admit/release at ≈ 2 ops per session, far below its ceiling. Without this, one org's burst starves everyone, because the pool, unlike the control plane, is shared.

`SWARM_EXTERNAL_MAX_LEVEL` (the LLM ceiling) stays. UserDO passes it to QueryDO on `start`, and NodeDO drops chunks above `min(grant level, ceiling)` before they reach QueryDO, which is stricter than enforcing it in pipeline code.

---

## 13. Data lifecycle

### 13.1 Residency

Org, user, query, node, router, account and handoff objects are created in the org's jurisdiction. A QueryDO's `locationHint` near the GPU pool applies within that jurisdiction, so an EU org needs GPU capacity in the EU. D1 holds only blind indexes and ids. R2 buckets are per jurisdiction. The `tail` Worker strips PII before export (existing allowlist). Telemetry sinks must be in-region or receive nothing identifying.

### 13.2 Deletion, purge, crypto-shredding

The `account_lifecycle.py` semantics (soft delete, grace, restore-on-login by owner only, warnings, hierarchical authority) are ported **as a Workflow**:

```text
DeleteWorkspace(org):  mark suspended (OrgDO + D1)  → sleep(grace − warning) → email warning
                     → sleep(warning) → check not restored → PURGE
PURGE: KMS.ScheduleKeyDeletion / drop org KEK wraps → OrgDO.deleteAll()
       → for each user: UserDO.deleteAll(), AccountDO.purge(), D1 status='purged'
       → for each node: NodeDO.deleteAll(); RouterDO.deleteAll()
       → QueryDOs: none outlive their question; an unfinished one is cancelled by its UserDO and deleted by its cleanup alarm
       → R2: delete query-event partitions; audit archive kept per legal hold policy
```

**PITR caveat, stated plainly.** Durable Object PITR retains 30 days, so a "deleted" object's prior state is restorable for 30 days. Rows there are sealed, but the **wrapped KEK is in that history too**, and it unwraps as long as the KMS key that wrapped it exists. Two honest options:

1. **Per-org KMS key** (≈ $1/key/month on AWS): purge schedules deletion of the org's KMS key, and the PITR history becomes undecryptable. Recommended for growth and enterprise plans, and mandatory for BYOK.
2. **Shared KMS key** (starter): data is unrecoverable 30 days after purge, when PITR rolls off. The DPA must say exactly that.

### 13.3 Audit

- OrgDO `audit_log` is append-only through SQLite triggers. Each row also carries `hash = SHA-256(prev_hash ‖ canonical(row))`.
- Every hour the outbox ships the new rows plus the chain head to R2 with a **bucket lock** (WORM retention). A periodic verifier recomputes the chain against R2.
- The purge exception (`swarm.allow_audit_purge`) becomes a Workflow step that is itself recorded in the platform audit (superadmin plane), outside the org being purged.

### 13.4 Backups and DR

- PITR (30 days) per object, for "undo a bad deploy".
- A nightly **logical export** of every OrgDO (sealed JSON, schema-versioned) to the jurisdiction's R2 bucket. This guards against PITR-scope disasters and is the basis of org export (GDPR portability) and of jurisdiction moves.
- A quarterly restore drill into a staging account. A backup that has never been restored is not a backup.

---

## 14. Schema evolution and deploys

These are the operational consequences that differ most from Postgres plus Alembic.

1. **There is no central migration.** There are millions of SQLite databases, and each migrates **itself** on activation, inside `blockConcurrencyWhile`, gated by `PRAGMA user_version`.
2. **Every migration must be expand/contract.** Code version *N* reads schema *N − 1* and *N*. Objects that aren't activated stay on the old schema indefinitely, so a contract step ships only after a sweep Workflow has touched every object (`OrgDO.ping()` iterating `org_index`).
3. **Activation migrations must finish well under the CPU limit.** Anything that touches many rows runs as a chunked backfill driven by alarms, with progress stored in the object.
4. **Deploying a DO class disconnects its WebSockets.** Mitigations:
   - Gradual deployments for the `control` script.
   - The aligner's reconnect uses **full jitter** (`sleep = rand(0, min(60, 2·2^n))`), not the plain capped exponential it uses today, so 5,000 nodes don't reconnect in lockstep.
   - The browser resumes an in-flight question by `sid` (QueryDO keeps the question and its frames; a deploy loses only the socket, and QueryDO retries a retrieval once on a transient error).
5. **Tests:** `@cloudflare/vitest-pool-workers` runs real DO SQLite in workerd. The two-org isolation suite (`tests/test_row_level_security.py`) is reborn as: every RPC on every class, called with another org's ids, is refused.

---

## 15. Migration plan (strangler, no big bang)

Each phase is shippable and reversible. The Python server keeps running until phase 5.

| Phase | Deliverable | Exit criterion |
|---|---|---|
| **0. Contracts** | TS types generated from `shared/schema/relay-protocol-v2.json`; cross-language vectors for clearance (exists), crypto envelope, `decide()` decision table, role ladders, grants | Python and TS agree byte for byte on every vector, in CI |
| **1. Edge in front** | `gateway` Worker proxies everything to the existing FastAPI (WAF, Turnstile, rate limits, strict CORS) | No behaviour change; latency delta < 10 ms |
| **2. Nodes onto NodeDO** | Aligner connects to NodeDO with a device key. NodeDO forwards retrievals to the Python server through a `LegacyBridgeDO` that speaks the existing aligner protocol. Push-only manifests. Jittered reconnect. | Every node on the device-key path; Python's `RelayBroker` empty |
| **3. Orgs onto OrgDO** | Per-org export from Postgres → OrgDO import (**ciphertexts copied as is**: same envelope, same AAD; KEKs re-wrapped from `MASTER_KEY` to KMS). Postgres becomes read-only per org behind a per-org flag. Per-org grant keys; per-org JWKS. | The two-org isolation suite and the access-policy decision table are green on TS; 5 % of orgs, then 100 % |
| **4. Sessions and history onto UserDO and QueryDO** | Browser sockets terminate at UserDO; each question gets a QueryDO. The Python orchestrator still computes: each QueryDO opens one relay-v2 session to it, so QueryDO plays `RelayHub` for one question. The orchestrator is optionally hosted as a Cloudflare Container to leave Railway. History migrates per user. | Session p95 within SLO; zero `org_id` mismatch drops (the counter in `RelayHub.dropped` has an equivalent) |
| **5. Accounts onto AccountDO + D1** | Login, refresh, OTP, OAuth handoff. Postgres retired. | Postgres has zero connections for 30 days, then it is archived and destroyed |
| **6. Pipeline ported into QueryDO** | The TS pipeline and context engine replace relay v2; the orchestrator is deleted | E2E (`e2e/`) real-model suite green on the TS pipeline; answer-quality evals within noise of Python |
| **7. Routing** | Tier 0 (descriptions, teams, citations; the aligner adds only `node_stats` counts) in shadow, then gated per org. Then tier 1 (`probe` mode in the aligner). Tier 2 only on customer request. | §10.5 gate, per tier |

The implementation plan re-cuts these into P0–P9 (KMS root first, routing tier 1 as its own phase); its phases are the ones being built. Phases 2 and 3 here are the risky cutovers. Each is gated by a per-org flag in D1 `org_index`, so rollback is a flag flip, not a deploy.

---

## 16. Risks and open questions

| # | Risk / question | Position |
|---|---|---|
| R1 | Vendor lock-in: DOs, D1 and Workflows have no portable equivalent | Accepted for the control plane. Mitigated by nightly logical exports in a documented schema, so the state is always portable even if the code isn't. The aligner and the GPU pool stay portable. |
| R2 | KMS outside Cloudflare adds a dependency on a second provider | Deliberate: the root of trust *should* sit outside the platform it protects. Multi-region keys. |
| R3 | The TS rewrite of server and pipeline is large | Phased, contract-vector-driven, with the Python server as the oracle during phases 2–5 |
| R4 | DO placement: the OrgDO is single-homed, so a far-away user pays an RTT on session start | `locationHint` from the billing region; the per-user Access cache (§11.2) removes OrgDO from the hot path if needed |
| R5 | Tier-2 sketches would be a new data class derived from the local index, the only one ever stored off the device | Off by default; opt-in per org **and** per node; documented in the DPA; per-band, k-anonymous centroids. Tier 1 stores nothing derived from the index; tier 0 stores the node profile (R5a). |
| R5a | The node profile (revised 2026-10-30) is derived from the local index, stored off the device, on by default, with no opt-out yet. Its centroids resist inversion but carry no formal guarantee | Per-band, at least 20 chunks each, no text; documented in the DPA; an opt-out follows once the routing models are good. To be weighed before any regulated customer is onboarded. |
| Q1 | Should `MAX_NODES_PER_SESSION` stay at 256 once routing exists? | Proposal: keep 256 as the *queried* cap and let *eligible* grow unbounded. Grants are minted for routed nodes plus phase-2 candidates only. |
| Q2 | Containers vs. Railway for the interim Python orchestrator | Containers if GA in the jurisdictions we need by phase 4; otherwise Railway behind a Tunnel |
| Q3 | Does an enterprise org need its *own* GPU capacity (dedicated pool) for isolation? | Product decision. The architecture supports it (`AdmissionDO` per backend, routing by org). |
| Q4 | Should QueryDO's class live in its own script, away from `control`'s KMS credentials? | **Decided at P5 (2026-10-24): yes.** `cloud/workers/query` holds QueryDO alone, with bindings to `UserDO` and `NodeDO` in `control`, no KMS credential and no `OrgDO`. It also lets a browser resume after a `control` deploy, which restarts every UserDO but no QueryDO (plan §3.4). |

---

## 17. Alternatives considered

| Alternative | Rejected because |
|---|---|
| Keep FastAPI, add Redis pub/sub for the relay, run N replicas | Already tried and removed (`architecture.md` → "One replica"). Aligner routing stays process-local; this solves fan-out of messages, not ownership of sockets. |
| Postgres via Hyperdrive as the store behind Workers | It keeps a shared database as the tenant boundary and a regional single point of failure, and loses the per-org physical isolation, residency and crypto boundary that justify the move |
| TeamDO as the policy authority | §4.1: distributed reads in the security core, for no capacity gain |
| Pipeline in a stateless Worker, driven by a capability from UserDO (revision 1) | Per-question state lived in UserDO, far from the GPUs, so every retrieval and LLM hop crossed between the two, and resume had no object to come back to. Replaced by QueryDO (§4.2). |
| Pipeline inside a team or org DO | §4.2: single-threaded CPU serializes every question of that team or org |
| D1 for all org data, with one database per org | D1's per-database limits and lack of in-process transactional coupling with sockets, alarms and outbox make it strictly worse than DO SQLite for this |

---

## Sources (platform facts)

- [SQLite-backed Durable Objects limits](https://developers.cloudflare.com/durable-objects/platform/limits/): 10 GB per object, 128 MB memory, CPU limits, 32,768 hibernatable sockets
- [Durable Objects release notes](https://developers.cloudflare.com/durable-objects/release-notes/): received WebSocket message limit raised to 32 MiB
- [WebSockets with Durable Objects](https://developers.cloudflare.com/durable-objects/best-practices/websockets/) and the [hibernation example](https://developers.cloudflare.com/durable-objects/examples/websocket-hibernation-server/): `acceptWebSocket`, `setWebSocketAutoResponse`
- [Durable Object State API](https://developers.cloudflare.com/durable-objects/api/state/) and the [SQLite storage API](https://developers.cloudflare.com/durable-objects/api/sqlite-storage-api/): PITR bookmarks (30 days)
- [Containers limits](https://developers.cloudflare.com/containers/platform/limits/) and the [Durable Object Container API](https://developers.cloudflare.com/containers/api/durable-object-container/)
- [Durable Objects pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/)

Check pricing, Containers' GA status, and jurisdiction availability per product (DO, D1, R2) against current docs before phase 3. They were not all confirmed while writing this.
