# relay

The node's connection to the cloud (RFC 0002 §14.2): the relay socket, grant verification,
classification sync, and the routing frames the node sends. A port of `aligner/src/relay/`,
`aligner/src/security/manifest_sync.py` and the parts of `swarm_contracts` they use,
behaviour for behaviour (RFC 0002 §14.4). The Python tests were translated into the tests
here.

The crate does not depend on the index or the embedder. What it needs from them is behind
traits:

| Trait | Implemented by | For |
|---|---|---|
| `retrieval::RetrievalHandler` | the `retrieve` crate | one retrieval at the grant's level (`ctx.level`) over `request.verticals` |
| `retrieval::AccessLog` | the aligner binary | the local record of every retrieval (RFC 0002 §10) |
| `classifications::RulesTarget` | the aligner binary | the live rules, links, retagging, unmatched rules, retag progress |
| `egress::ProfileSource` | the index | `node_stats` and `node_profile` contents |
| `grants::KeySetSource`, `classifications::ClassificationApi` | `HttpKeySets`, `HttpClassifications` here | fetching (fakes in tests) |

## Modules

| Module | Ports |
|---|---|
| `routing` | `swarm_contracts.routing` (`routing_key`, `node_profile` v3) |
| `frames` | `swarm_contracts.aligner`, `.retrieve` (node-protocol-v2), the client's control frames |
| `clearance`, `ids`, `limits` | `swarm_contracts.clearance`, `.ids`, `.limits` |
| `grants` | `swarm_contracts.grants.verify_grant`, `keys_from_jwks`; `relay/grants.py` |
| `connect` | `swarm_contracts.node_connect.sign`; `relay/node_auth.py`; `device_key_from_environment` |
| `retrieval` | `AlignRelayClient.answer`; `relay/pool.py`; the relay-layer result rules of `relay/retrieval.py` |
| `classifications` | `security/manifest_sync.py`; the validation of `SecurityManifest._parse` / `reload_from` |
| `client` | `AlignRelayClient` |
| `egress` | the stats/profile loops of `AlignRelayClient`; owner controls (new) |
| `logs` | `relay/log_stream.py` |

## The contract as implemented

Every contract frame has `v: 2` (filled in when absent, anything else refused) and refuses
unknown fields. Ids are canonicalised UUIDs, levels canonical clearances. Pinned to the
shared vectors: `frames.json` (all 37 node-protocol cases), `grants.json` (sign, 42 verify
cases, JWKS parsing), `node_connect.json` (connect and API tokens byte for byte),
`clearance_vectors.json`.

### Server → node

| Frame | In contract | What the node does | If it does not validate |
|---|---|---|---|
| `node_config` | yes | applies the floor, unless it names another node, workspace or issuer than the node's own (then logged and ignored) | logged, ignored |
| `manifest_version` | yes | pulls the classifications if `version` is newer than the applied one | logged, ignored |
| `retrieve` | yes | verifies the grant, runs the retrieval, answers `retrieve_response` | answered `bad_request` (nil UUID if the id is unreadable) |
| `routing_key` | yes (`node-routing-v3`) | keeps `key_id`, key and `profile_version` for this connection only; the profile is rebuilt at once. An invalid one is logged by type (never the key) and ignored | logged, ignored |
| `manifest_update` | no (legacy) | applies `entries` at `version` | logged |
| `ping` | no | answers `{"type": "pong"}` | — |
| `restart` | no | closes (1000) and reconnects | — |
| `full_restart` | no | closes (1000); `run` returns `FullRestart` | — |
| `watch_start` / `watch_stop` | no | starts / stops forwarding log lines | — |
| `deregister` | no | closes (1000); `run` returns `Deregistered` | — |
| anything else, non-JSON, non-object | — | ignored | — |

Dispatch is on `type` alone, as in Python; a control frame with extra fields is still that
frame. Text and binary WebSocket messages are both read as JSON (`json.loads` takes bytes).

### Node → server

| Frame | In contract | When |
|---|---|---|
| `retrieve_response` | yes | for every `retrieve`; `error` is one of `grant_rejected`, `not_configured`, `bad_request`, `busy`, `node_error`, never exception text; `match_state` (`match`, `weak`, `no_match`, or null when unknown) only on a served answer, and `no_match` with no results (`shape` enforces both) |
| `node_stats` | yes | on connect, then when changed, checked every 60 s; empty while turned off (below) |
| `node_profile` | yes | the same; `None` from the source sends nothing. v2 (centroids) until a `routing_key` arrives on the connection, then v3 (centroids with `n`, and per-band `terms` / `names` Bloom filters); rebuilt at once when the key or the Bloom switch changes |
| `{"type": "ping"}` | no | every 30 s (presence) |
| `{"type": "pong"}` | no | answer to the server's `ping` |
| `log_line` | no | while watched, every new buffered line (`line`, `ts`, optional `phase: "ready"`) |

`node_stats` / `node_profile` that the contract would refuse (bands, types, centroid sizes)
are not sent.

**Profile version negotiation.** `node_config` cannot gain fields (an old node would refuse it
and every grant), so the capability is a new frame: after `node_config` the cloud sends
`routing_key` (`v: 2`, `key_id`, `key` = 32 bytes base64url, `profile_version` ≥ 3). A node sends
`node_profile` v3 only on a connection where it holds a valid one; every new connection starts
without, so against a cloud that sends none (an old one) the node sends v2 exactly as before,
and an old node ignores the unknown frame type. The `routing` module holds the v3 frames
(caps: terms filter 262144 bits, names filter 65536, ≥ 64 bits, 1-32 hashes, ≤ 16 centroids of
≥ 20 chunks, ≤ 8 bands) and pins them to `vectors/routing.json`. Filters are keyed with the
routing key through `swarm_tokenizer::filter_key`; the key is never logged (`Debug` redacts it)
and never sent. `ProfileSource::profile(&ProfileRequest { routing, bloom })` returns a
`ProfileFrame` (V2 or V3); a V3 answer without a routing key, or a frame that fails `check()`,
is not sent.

### Connection

- URL `{server}/relay/aligner` (`http(s)` → `ws(s)`); the credential is a fresh connect
  token (Ed25519, `typ: swarm-node-connect+jwt`, `aud: swarm-relay-aligner`, 60 s) in
  `Sec-WebSocket-Protocol`, never in the URL.
- Reconnect: full jitter `uniform(0, min(60, 2·2^min(n,16)))`; `n` grows on a failed connect
  and on every connection that ends, and resets to 0 only after a connection has stayed up
  for 30 s (`Timing::healthy_after`; `RelayClient::backoff_attempt()` shows `n`).
- HTTP 401/403 on the handshake, close 4001/4003, or no device key → `RunOutcome::AccessRevoked`;
  exit with `EXIT_ACCESS_REVOKED` (77).
- HTTP 400 with `{"code": "clock_skew", ...}` or close 4011 → `problem()` holds the answer,
  retries go on; cleared on the next successful connect.
- WebSocket ping every 20 s, 15 s for its pong, else the connection is dropped. Inbound
  messages over 1 MiB end it.
- `stop()` sends close 1000 and waits ≤ 5 s.
- One writer, fed by a bounded queue (back-pressure). Retrievals: at most 4 running and 8
  queued (`busy` past that), 25 s each from admission (`node_error` past it; the slot is held
  until the handler returns), and all retrievals of a connection are cancelled when it ends.
  Cancellation is cooperative: `RetrievalContext::cancel`.
- Every retrieval goes to `AccessLog` with request id, grant id (`jti`), level, mode,
  verticals, result and name counts, and the outcome; refusals too.

### Results (the relay-layer rules of `relay/retrieval.py`)

Text cut to 20,000 characters and source names to 512 (an empty source becomes `unknown`);
any chunk above the grant's level dropped and logged as an error; at most 50 results and
2,000 names. An answer the contract would still refuse becomes `node_error`.

## Security checks (grants)

In order; the first failure refuses (`grant_rejected`), and nothing is searched.

1. Exactly three base64url segments; the header a JSON object with no `crit`, no
   `b64: false`, and a string `kid` if any.
2. `alg` is exactly `EdDSA` (`none`, `HS256` keyed with the public key, `Ed25519` refused).
3. `kid` a non-empty string in the key set. Unknown → re-fetch at most once per 30 s, then
   one more try.
4. The Ed25519 signature over `header.payload` (ring).
5. Payload a JSON object with non-null `iss aud exp nbf iat sub`.
6. `nbf ≤ now + 10 s`, `exp > now − 10 s`.
7. `iss` a string equal to `SWARM_GRANT_ISSUER`.
8. `aud` a string (or list of strings) holding `SWARM_NODE_ID` exactly as written.
9. `sub`, `jti` strings.
10. Exactly the claims `iss aud org sub lvl sid jti iat nbf exp`; `aud org sub sid` UUIDs,
    `lvl` a clearance, times integers (so a list `aud` fails here).
11. `org` (canonical) equals `SWARM_ORG_ID`.
12. `lvl` at or above the floor from `node_config`; before one has arrived every grant is
    refused as `not_configured`.

Keys: the platform set and the workspace's own (`/.well-known/swarm-grant-keys[/{org}]`,
404 = none); refreshed when older than 300 s; a set that fails keeps its keys; only all
sets failing is an error (and then the grant is refused). A workspace key never shadows a
platform key of the same kid. A JWKS entry Python cannot parse makes the whole document
unreadable, as in Python. Each check has its own test (`grants/tests.rs`).

Classification HTTP calls carry a fresh API token (`aud: swarm-node-api`) each.

## Classification sync

As `manifest_sync.py`: rows → manifest (folders with one trailing `/`, strictest level per
folder or whole file, ranges win over a whole-file rule, `\` → `/`), the rule set validated
before anything is replaced (levels `A`–`ZZ` upper case, ranges `start ≥ 1`, `end ≥ start`,
no overlaps), applied only when the version is newer, saved atomically to `security.json` and
`.security_version`, reported as applied only once the retag finished, status reports
deduplicated and throttled to one per 2 s while a retag runs. Boot pull (20 s), pull on
`manifest_version`, safety poll every 6 h, unmatched-rule check every 60 s when idle.

**Unreachable cloud.** A failed pull keeps the rules in force and the node keeps serving under
the last synced ones. A node that has *never* synced (no saved rules from a previous run and
no successful pull) fails closed: `ClassificationSync::default_level()` is `ZZ`, the top of
the ladder, so a file no rule covers is served to no grant below it; `is_synced()` is false,
for the local API to show. After the first sync (or with rules saved by an earlier run) an
uncovered file is `A` as before.

## Owner controls (`EgressControls`)

`node_stats`, `node_profile` and the Bloom filters in it can each be turned off, live. The Python client has no such
switch, although the contract says the owner can turn `node_stats` off; RFC 0002 §10 asks for
it. Off sends the empty frame once per connection (no bands: "nothing to say"; in v3 when the
connection has a routing key, else v2), so the copy the cloud stored earlier is replaced; then
nothing until it is turned on again. Default: on. A third switch, `bloom` (`set_bloom`), keeps
`node_profile` on but asks the source to leave the Bloom filters out (`ProfileRequest::bloom`);
a new frame is sent at once. Default: on.

`log_watch` (default **off**): while it is off, `watch_start` is ignored (logged locally) and no
`log_line` is sent; turning it off ends a watch in progress within one forwarder poll (0.3 s)
(`client::tests::watch_start_without_the_owners_setting_sends_no_log_line`,
`::with_the_setting_lines_flow_and_turning_it_off_stops_them`).

The aligner keeps the four in `~/.swarm/aligner/egress.json` and changes them through
`GET`/`PUT /egress` (aligner README, "Egress"). Everything this crate sends is listed in
[`node/egress-manifest.json`](../../egress-manifest.json); `tests/egress_manifest.rs` fails on a
frame, field or network caller it does not list.

## Differences from the Python client

All intended:

- **Stricter input, fail-closed.** Integers in frames and grants must be JSON integers or
  whole floats; pydantic's lax mode also took `"7"`, and Python accepted a grant with
  `exp: "…"` or `iat: true`. Times beyond 64 bits are refused (Python took `exp: 10**30`).
  UUIDs: upper case, braces, `urn:uuid:` and hyphens anywhere are accepted as in Python;
  what only `int(x, 16)` accepts (sign, `0x`, underscores, whitespace) is refused.
  base64url characters outside the alphabet are refused (PyJWT skips them). Rule rows with a
  non-string path or level are refused rather than `str()`-ed; levels are upper-cased in
  ASCII (Python's `upper()` turns `ß` into `SS`).
- **A non-object JSON frame** (`[1]`) is ignored; in Python it raised inside `_handle` and
  dropped the connection.
- **Log forwarding** keeps working after the 200-line buffer wraps (sequence numbers; see
  Findings).
- **Cancellation**: retrievals of a closed connection, and ones past their time, are told to
  stop. Python let them run to the end.
- **Owner controls** for `node_stats` / `node_profile` (above).
- **Exits**: `run()` returns `FullRestart` / `AccessRevoked` for the binary to act on, where
  Python sent itself SIGTERM or called the app's exit hook.
- **Negative cache for key-set fetches.** Python re-tried the fetch on every grant while the
  keys were stale and the endpoints down. Here, after a fetch that failed (every set down),
  no further fetch is made until a jittered, doubling wait has passed (1 s up to 60 s:
  `min(60, 2^(n-1))` seconds, uniform over its upper half); grants that need a fetch are
  refused meanwhile (fail closed), and so are unknown key ids, which never fetch during the
  wait. Grants signed by a key already held still verify. A success resets it.
- **Reconnect backoff resets only after a healthy connection.** Python reset it whenever a
  connection ended, so a server that accepted and then dropped at once was re-tried every
  0-2 s. Here the backoff grows with every drop and resets only once a connection has stayed
  up 30 s: longer than the 20 s WebSocket ping interval, so at least one ping/pong round trip
  proved the peer alive, yet short enough that a drop after real service reconnects at once.
- **Key refreshes** are serialised: concurrent verifications wait for one fetch instead of
  each fetching.
- **Fail closed before the first classification sync.** Python resolved uncovered files to `A`
  (public) on a first boot without the cloud. Here, until rules have been synced once (or
  loaded from a previous sync), they resolve to `ZZ` (`UNSYNCED_LEVEL`); afterwards `A`.
- **Saving rules**: a failed write is logged and retried on the next drain; in Python it
  raised. A pull answered with a non-object is "keep current rules"; in Python it raised.

## Findings (Python behaviour that looks questionable; ported unless listed above)

1. **No stats opt-out** existed, though the contract and the cloud describe one. Implemented here.
2. **Log forwarding stops after 200 lines**: `_log_forward_loop` slices `drain_all()[sent:]`
   while the deque stays at 200, so nothing new is ever sent. Not ported.
3. **Key-set outage**: once the keys are older than 300 s and both key endpoints fail, every
   grant is refused (fail closed). Python also re-tried the fetch on every retrieval (10 s
   timeout per set); changed to a negative cache with backoff (above).
4. **No bound on grant lifetime** on the node: `iat` is not checked and any future `exp` is
   accepted; the node trusts the issuer's lifetime. Ported.
5. **Grants carry no verticals** and no replay protection: a grant is per (session, node),
   valid for every retrieval in its lifetime, at its level, for any vertical the request
   names. There is no verticals check to port, and no `jti` replay check (by design; the
   `jti` is in the access log).
6. **Identity compared as written**: `SWARM_ORG_ID` must be the canonical lower-case UUID,
   or every grant fails the org check (the claim is canonicalised, the configured value is
   not). Ported.
7. **Fail-open classification** at first boot: changed to fail closed (above).
8. **Backoff resets on any closed connection**: changed (above).

## Tests

`cargo test -p relay`: unit tests (frames and every node-protocol vector, every grant
rejection and the grant/JWKS/connect vectors, pool, shaping, access records, classification
sync translated from `test_manifest_sync.py`, egress, logs); `tests/relay_client.rs` against
an in-process WebSocket server (connect token, config, retrieve, pings, reconnect, 401/403,
4001/4003, 400/4011 clock, 500s, deadline, busy, cancellation, restart/deregister/full_restart,
keepalive, owner controls, log watching, no device key).

## Not done, or unverified

- **Unverified against the real cloud** (NodeDO behind the gateway): only in-process fake servers
  and the shared vectors. `wss://` (TLS) is compiled in but not exercised by a test; nor are
  proxies or Windows.
- Cloudflare's handling of WebSocket protocol pings on a hibernating Durable Object is assumed
  to answer them, as it does for the Python client's identical keepalive.
- What the cloud does with the empty `node_stats` / `node_profile` frames is not checked by a
  test here; NodeDO stores the last frame by its code.
- Not here, by design: relative result paths and the mention filter (the aligner's handler and
  `mentions` module), local-only log fields (the aligner's `nodelog`: what reaches `LogBuffer`
  is already stripped), computing the centroids and Bloom filters (the aligner's profile
  source), the persistent `AccessLog` (the aligner's encrypted `access.log`), level resolution
  and retagging (`RulesTarget`). Not yet: the Google Drive calls (they can use
  `DeviceKey::fresh`).
