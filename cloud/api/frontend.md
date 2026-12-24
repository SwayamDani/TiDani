# Frontend API

Everything a client (the web UI, the desktop app, a new frontend) needs to talk to Swarm. A
frontend talks **only to the API** (the `gateway` Worker, which hands every request to `control`).
The nodes and the Workers behind the gateway are never reached from a client, and nothing here
requires running or changing them.

The contract is three files:

| File | What it is |
|---|---|
| this document | flows, the question socket, rendering, errors, limits |
| [`openapi.json`](openapi.json) | every HTTP operation, with request schemas: generate a typed client from it |
| [`auth.md`](auth.md), [`admin.md`](admin.md) | sign-in and the superadmin API, endpoint by endpoint |

`openapi.json` is checked against the code by two tests, so it cannot drift: control's
(`cloud/workers/control/test/routes.test.ts`, every operation reaches a handler) and the gateway's
(`test/conformance.test.ts`, every operation passes the edge unchanged, its token checked where
it carries one). Several endpoints return untyped JSON objects in the snapshot; their shapes are
given below.

## Guarantees

The end-to-end suite (`e2e/`) checks these against the real stack:

- **No input produces a server error.** Every HTTP operation is fuzzed from `openapi.json`
  (boundary, invalid and random values for every field, as an anonymous caller, a member, an admin
  and a superadmin): the answer is always a deliberate 2xx, 3xx or 4xx, never a 5xx (E11).
- **The question socket answers every frame.** Malformed, oversized, binary or unusual frames each
  get a coded error and the socket stays usable; valid questions in any script, length or form are
  answered or refused with a code, never `internal` (E10).
- **Nothing escapes a handler.** After the whole suite, no service has logged a 5xx, an unhandled
  exception or a traceback (E12).

---

## Basics

| | |
|---|---|
| Base URL | the API's public origin (the environment's `api_hostname`, e.g. `https://api.swarm.example`) |
| Format | JSON in, JSON out (`Content-Type: application/json`); uploads are `multipart/form-data` |
| Auth | `Authorization: Bearer <access token>` on every authenticated request |
| CORS | origins in the server's `CORS_ORIGINS` (default: the web UI, the Electron desktop app's `app://tidani`, and the Tauri app's `tauri://localhost` and, on Windows, `http://tauri.localhost`) |

### HTTP errors

| Status | Meaning | Body |
|---|---|---|
| 400 | the request is understood but not acceptable | `{"detail": "<message safe to show>"}` |
| 401 | no token, or an invalid, expired or revoked one | `{"detail": "..."}` → refresh, or sign in again |
| 403 | signed in, but not allowed (wrong role or workspace); or the closed beta (below) | `{"detail": "..."}`; the beta's: `{"detail": "TiDani is still in beta and is not taking any new signups right now.", "code": "beta_closed"}` |
| 404 | not found, **or not yours** (a resource in another workspace or another person's conversation is reported as not found); also an account with no workspace yet (`No workspace for this account`), and a sign-in provider this deployment does not offer | `{"detail": "..."}` |
| 409 | conflicts with the current state (e.g. email already registered); or the plan's limit (below, "Plans and limits"); or Enterprise asked for self-serve | `{"detail": "..."}`; the limit's: `{"detail": "Your plan allows up to N people. Remove someone or change your plan.", "code": "plan_limit"}` (or `"... up to N computers. Remove one or change your plan."`); Enterprise's: `{"detail": "Enterprise is arranged with us: contact us.", "code": "contact_sales"}` |
| 413 | an upload over its limit | `{"detail": "..."}` |
| 422 | the body or query does not match the schema: `detail` lists where (`loc`, e.g. `["body", "title"]`) and why (`msg`, `type`), never the value you sent. A value the database cannot store (a NUL character, say) gives `{"detail": "A value in the request is not valid"}` | `{"detail": [{"loc", "msg", "type"}]}` |
| 429 | rate limited (sign-in, OTP, set-password, OAuth status) | `{"error": "Rate limit exceeded: ..."}`; retry later |
| 502, 503, 504 | an upstream (the orchestrator, a node, Google) is down or slow; never caused by what you sent | `{"detail": "..."}`; retry |

`detail` strings are safe to show. They never contain exception text.

---

## Signing in

Endpoint by endpoint in [`auth.md`](auth.md). The flows:

| Flow | Calls |
|---|---|
| Email and password | `POST /auth/register` or `POST /auth/login` → `{token, refresh_token, ...}` (the website: `{token, ...}` and the refresh cookie, below) |
| Google (web) | send the browser to `GET /auth/google`; it comes back to the website's `/signed-in` (`?restored=1` when the sign-in cancelled a pending deletion) with the refresh cookie set, or to `/sign-in?error=<code>`. Then `POST /auth/refresh` for the access token |
| Google (desktop) | make a random UUID `session_id` and a PKCE pair (`verifier`: 32 random bytes as 64 lowercase hex; `verifier_hash`: its SHA-256, also 64 lowercase hex); open the browser at `/auth/google?session_id=&verifier_hash=`, then poll `GET /auth/oauth/status?session_id=&verifier=` (rate limited) until it holds the tokens or a refusal. Any other shape is a 422. The browser ends on the website's `/signed-in?app=desktop` (with `&error=<code>` on a refusal) |
| Forgotten password | `POST /auth/request-otp` (always answers the same, registered or not) → `POST /auth/set-password` with the code |
| Invitation | `GET /auth/invite-info?token=` → `POST /auth/accept-invite` |
| A provider this deployment does not offer | `/auth/google` and `/connectors/gdrive/oauth/start` answer 404 ("not enabled on this deployment"): hide the button |
| A callback with no sign-in to finish | declined consent, an expired or forged `state`: back to the website's `/sign-in?error=cancelled`; a callback opened directly, with no sign-in in progress at all: 400 (`The sign-in was cancelled or has expired. Start it again.`). A desktop session polling `/auth/oauth/status` gets the reason as its `error` |
| Google's error codes | `cancelled`, `unavailable` (Google unreachable), `account_gone`, `deleted_by_admin`, `workspace_deleted`, `no_verified_email`, `conflict`, `beta_closed`, `failed`: the website words each one; never a token or a message in the URL |
| The closed beta | while the deployment's `ALLOWED_EMAILS` lists anyone, an email not on it is refused with 403 `{"detail": "TiDani is still in beta and is not taking any new signups right now.", "code": "beta_closed"}` on `POST /auth/register`, `/auth/login`, `/billing/checkout`, `/auth/refresh` (the website's cookie is cleared), `/auth/accept-invite` and `/auth/set-password` (after the code is checked); Google sends the browser to `/sign-in?error=beta_closed` (desktop: `/signed-in?app=desktop&error=beta_closed`, and `/auth/oauth/status` holds the message as its `error`). `POST /auth/request-otp` and `/auth/resend-invite` keep their one answer for everyone and mail no one off the list. Show it as a notice, not a mistake; switch on `code`. An access token already issued lasts out its 10 minutes. An admin gets the same 403 for an email off the list on `POST /relay/workspace-users/add` (and `/relay/users/add`), `/relay/workspace-users/invite-link`, `/relay/workspace-users/resend-invite` and `POST /relay/teams/{id}/members`: nobody is added, invited or mailed. The People screen can show `detail` as is |
| Who am I | `GET /auth/me` → `{email, name, orchestrator_id, role, clearance, is_owner, memberships}` (`name` is `null` until set) |
| Your name | `PATCH /auth/me` `{"name"}` → as `GET /auth/me`, with the new name. Trimmed, 1 to 80 characters, no control characters (else 422 on `["body", "name"]`). Only your own: nobody sets another person's. Google fills a name only while there is none |
| Sign out everywhere | `POST /auth/sign-out`: every token issued before it stops working |
| Delete the account | `DELETE /auth/account`: scheduled, cancelled by signing in again within the grace period |

**Tokens.** The access token lives 10 minutes, the refresh token 30 days. On a 401, call
`POST /auth/refresh` with the refresh token once and **store the `refresh_token` it returns in
place of the one you sent**: each refresh token works once. Sending a spent one again more than
30 s later signs the account out of that sign-in everywhere, so run one refresh at a time per
stored token (the web UI holds a Web Lock across tabs). If the refresh fails, sign in again. Store tokens
where your platform keeps secrets (the desktop app uses the OS keychain), not in `localStorage`.

**The website's session.** A request with `X-Swarm-Client: web` (the gateway passes that header,
and only as `web` or `desktop`) gets its refresh token as a cookie instead of in the body:
`__Secure-swarm_refresh`, `HttpOnly; Secure; SameSite=Strict; Path=/auth`, for 30 days. The
page's scripts never see it; keep the access token in memory. Sign-ins that set it: login,
register, set-password, accept-invite, and Google. `POST /auth/refresh` with no body, sent with
credentials, spends it and sets its successor; it is refused (403) unless the request's `Origin`
is the website's (`WEB_BASE_URL`), and a refused cookie is cleared. With no cookie it answers
401 `Not signed in`, so a page opened signed out can try it and show sign-in. `POST /auth/sign-out` and
`DELETE /auth/account` clear it. The website and the API must share a site (`app.example.com`
and `api-staging.example.com`) for the browser to send it.

**Roles.** `member` (asks questions, sees their own history), workspace `admin` (also manages
people, teams, positions, nodes, classifications and metrics), and `superadmin` (the platform
operator: [`admin.md`](admin.md)). An endpoint a role may not call answers 403.

---

## Asking a question: `WS /relay/ws`

One WebSocket per open chat. It carries one question at a time; each question is its own session,
answered as a stream.

### Connecting

Pass the access token as the WebSocket **subprotocol**; the server echoes it back:

```js
const ws = new WebSocket(`${origin.replace(/^http/, "ws")}/relay/ws`, [accessToken]);
```

(`?token=` in the URL also works, for old clients only: a token in a URL ends up in proxy logs.)

A refused socket is opened and closed at once, before any frame, with one of these codes and the
reason (`SOCKET_REFUSED` in `cloud/packages/contracts/src/chat.ts`). A browser can read the code;
a handshake refused with an HTTP status would show it only a failed connection.

| Close code | Meaning | What to do |
|---|---|---|
| 4001 | no token (before any frame); the socket's token expired unrenewed (mid-answer, below) | sign in; mid-answer, refresh and resume |
| 4003 | invalid, expired or revoked token, or not allowed this socket | refresh the token and reconnect |
| 4004 | the account has no workspace | send the person to onboarding or billing |
| 4002 | the assistant is not connected | show "unavailable", retry with backoff |
| 1000/1001 | normal close | reconnect when the person next asks |

A connection that fails outright (no close code, 1006) is the network, or an old deployment that
still refused with a 403: try once more with a fresh token.

### Sending a question

One JSON text frame:

```json
{
  "prompt": "What changed in the Q3 plan?",
  "deep_mode": false,
  "scope": "all",
  "node_filter": ["finance-laptop"],
  "conversation_id": "3f2b8c1e-..."
}
```

| Field | Type | Default | Notes |
|---|---|---|---|
| `prompt` | string, 1–16,000 characters | required | also at most 4,000 tokens of the model (checked by the orchestrator) |
| `deep_mode` | boolean | `false` | follow-up searches; slower (up to 5 minutes) and more thorough |
| `scope` | `"all"` \| `"company"` \| `"team"` | `"all"` | which nodes: every node the person may use, company nodes, or their teams' nodes |
| `node_filter` | list of node names, at most 256 | all | narrows to these nodes (names from `GET /relay/nodes`) |
| `conversation_id` | string, ≤ 64 characters | a new conversation | continue a conversation; the server gives the id in `done` |

Unknown fields are ignored. Anything else that is not a valid question (not JSON, wrong types, an
unknown scope, a binary frame) is answered with an `error` frame (`invalid_request`), and the
socket stays open.

A `conversation_id` that is not one of the person's own conversations starts a new one: earlier
turns are never read from someone else's conversation.

### What comes back

Frames, in order, all JSON text:

| Frame | When | Shape |
|---|---|---|
| `thinking_step` | progress (deep mode mostly) | `{"type": "thinking_step", "content": "Searching: Q3 plan changes"}` |
| `token` | the answer, streamed | `{"type": "token", "content": "The Q3 plan"}`: append in order |
| `done` | the end of a successful answer | see below |
| `error` | the end of a failed one, or a refused frame | `{"type": "error", "code": "...", "message": "..."}` |

Exactly one `done` or `error` ends each question. After it the socket is ready for the next one.

```json
{
  "type": "done",
  "sources": [
    {"text": "Q3 revenue grew 12%…", "score": 0.031, "source": "/Users/ana/Reports/q3.pdf",
     "node_id": "finance-laptop", "node_role": "shared", "metadata": {}}
  ],
  "nodes_queried": ["finance-laptop"],
  "intent": "finance",
  "verticals": ["text", "tabular"],
  "conversation_id": "3f2b8c1e-..."
}
```

| Field | Meaning |
|---|---|
| `sources` | the documents the answer was written from, **in citation order**: `[1]` in the answer is `sources[0]` |
| `sources[].text` | a snippet (up to 1,000 characters) of what was used; shown live, never stored |
| `sources[].source` | the document's path on its node |
| `sources[].node_id` | the node's **name** (for display); `"removed node"` if it has since left |
| `sources[].score` | relevance, for ordering only: not a probability, not comparable across answers |
| `sources[].node_role`, `sources[].metadata` | always `"shared"` and `{}`: reserved, ignore |
| `nodes_queried` | names of the nodes that contributed |
| `conversation_id` | send it with the next question to continue |

### Errors

| `code` | `message` (safe to show) | Retry? |
|---|---|---|
| `invalid_request` | That request could not be read. | fix the frame |
| `too_large` | That question is too long. Shorten it, or split it into separate questions. | shorten |
| `busy` | Wait for the current answer to finish. | after the current `done`/`error` |
| `deadline_exceeded` | The answer took too long. Try a narrower question. | yes |
| `llm_unavailable` | The language model is unavailable right now. Try again shortly. | yes, with backoff |
| `relay_disconnected` | The assistant disconnected. Try again. | yes |
| `backpressure` | The answer could not be delivered fast enough. Try again. | yes |
| `node_offline` | That node is not connected right now. | later |
| `no_nodes` | None of your nodes can answer right now. | later |
| `cancelled` | The answer was cancelled. | — |
| anything else | Something went wrong answering this question. Try again. | yes |

Show `message` as is; switch on `code` for behaviour. Never show anything else from a frame as an
error.

### Cancelling

Close the socket: the answer in progress stops at once (the orchestrator cancels the model's
stream). Open a new socket for the next question.

### Time limits

A normal question ends within **2 minutes**, a deep one within **5**, with `done` or
`deadline_exceeded`. Show progress (`thinking_step`, the first `token`) rather than a spinner
alone.

### On the Durable Objects (RFC 0001 P5)

For a workspace whose questions run on the Durable Objects, the socket ends at the person's
UserDO. It speaks the same protocol, with these additions. A client knows it has them from the
first frame, `hello`; the server never sends one, so a client that waits for `hello` before using
any of this works against both.

| Frame | Direction | Shape |
|---|---|---|
| `hello` | first, on connect | `{"type": "hello", "v": 1, "reauth_by": 1792874198}`: the socket's token expires then (Unix seconds) |
| `started` | once a question has its session | `{"type": "started", "sid": "…", "seq": 0, "conversation_id": "…"}` |
| `thinking_step`, `token`, `done`, `error` | as above | each also carries `sid` and `seq` (1, 2, … per question; keep each `seq` once) |
| `auth` | client → server, before `reauth_by` | `{"type": "auth", "token": "<fresh access token>"}`, answered `{"type": "reauthed", "reauth_by": …}` |
| `resume` | client → server, on a new socket | `{"type": "resume", "sid": "…", "after": <last seq you have>}`: every later frame, then the rest live |
| `cancel` | client → server | `{"type": "cancel"}` (or with `"sid"`): ends the answer, answered with `error` `cancelled` |

- **Re-auth.** A socket must be handed a fresh token within its token's life (10 minutes), or
  it is closed with **4001**: refresh the token, reconnect, and `resume`. A token for another
  person or workspace closes it with 4003.
- **Resume.** A socket that drops mid-answer (a deploy, the network) loses nothing: reconnect
  and send `resume` with the question's `sid` and the last `seq` you have. A question that
  finished meanwhile answers with its stored `done`, which then carries the whole answer as
  `answer`: replace what you streamed with it.
- **Closing** no longer cancels at once, since it may be a deploy. A close with 1000 (or no
  code) cancels now; any other close leaves the question running for 30 s for a `resume`, and
  then cancels it. To stop an answer, send `cancel`.
- **4004** comes on the first question from someone who is no longer a member of the workspace.

`web-ui/lib/question-socket.ts` (and the app's `lib/api/questionSocket.ts`) implement all of this.

---

## Rendering an answer

Answers are Markdown written by a model that has read the person's documents, and a document can
contain instructions meant to subvert it. Render accordingly (the web UI's
`lib/safe-markdown.tsx` and the app's `lib/safeMarkdown.tsx` do exactly this):

- **No raw HTML** (react-markdown's default; never add `rehype-raw`).
- **No remote images.** Replace `img` with its alt text: an image URL can carry data out the moment
  it loads.
- **Links only to an allowlist.** `a` is clickable only for `https:` hosts you list
  (`NEXT_PUBLIC_ALLOWED_LINK_HOSTS`) and `#source-N` anchors; render anything else as plain text.
- **Citations.** `[n]` refers to `done.sources[n-1]`; link it to that source's card.
- While tokens stream, `done.sources` is not known yet: render `[n]` as plain text until `done`.

---

## Voice: `POST /relay/transcribe`

`multipart/form-data` with one file field, `audio` (any common format: webm/opus from
`MediaRecorder`, wav, ogg, mp3, m4a), at most **25 MB**.

| Status | Body |
|---|---|
| 200 | `{"text": "what changed in the Q3 plan"}`: put it in the prompt box for the person to send |
| 400 | empty recording |
| 413 | over 25 MB |
| 404 | the account has no workspace |
| 415 | the recording could not be read (not audio, or a format the transcriber can't decode): record again |
| 502 | transcription failed (the transcriber is down, or voice is off on this deployment): retry later |
| 503 | the assistant is not connected |
| 504 | timed out |

---

## History

A person's own conversations only. An admin cannot read anyone else's.

| Call | Body / query | Response |
|---|---|---|
| `GET /relay/history/conversations` | — | `{"conversations": [{"id", "title", "preview", "created_at", "updated_at"}]}`, newest first |
| `POST /relay/history/conversations` | `{"title"?: string 1–200 (default "New conversation"), "preview"?: string ≤ 200}`; any other field is a 422 | `{"conversation": {...}}` (the server chooses the id) |
| `PATCH /relay/history/conversations/{id}` | `{"title": string 1–200}` | `{"conversation": {...}}`; 404 if not yours |
| `DELETE /relay/history/conversations/{id}` | — | `{"deleted": true, "conversation_id": "..."}`; 404 if not yours or already deleted |
| `GET /relay/history/messages?conversation_id=` | — | `{"messages": [{"id", "conversation_id", "seq", "role", "content", "metadata": {"sources": [...]}, "created_at"}]}`, oldest first |

A question sent without a `conversation_id` creates its conversation; `done.conversation_id` names
it. Stored sources have no snippet (`text` is empty): a citation keeps the file path, not the
passage. A deep-mode answer is the exception: it keeps a short note of what each search step
found (up to 3 excerpts of 300 characters, with their paths), sealed with the answer, so that
later turns can build on it. The note is never shown: `GET /relay/history/messages` does not return it.

Deleting a conversation removes it: the conversation, every message, citation and deep-mode note
in it, and the kept last frame of any question asked in it. It is gone from the list and from
`messages` at once (which then answers `{"messages": []}`), and a question that names it starts
a new conversation instead. An answer still being written when it is deleted is not stored.

An answer drawn from a document the person can no longer read (their clearance was lowered, the
node left) is left out of the turns the model sees, but stays in their visible history.

Timestamps are ISO 8601 in UTC with a `Z` (`2026-10-12T09:12:00.123456Z`).

---

## Nodes and status

| Call | Response |
|---|---|
| `GET /relay/health` | `{"connected": true, "orchestrator_id": "...", "plan": "cloud"}`; 503 when the assistant is down, 404 when the account has no workspace |
| `GET /relay/nodes` | `[{"name", "node_id", "kind": "computer"\|"server", "owner": "<owner email>"\|null, "status": "online"\|"offline", "min_clearance", "scope": "company"\|"team", "owned_by_caller", "description", "sources": [], "compute_score": 0}]`. `owner` is the email of the person who runs a computer; `null` for a server, which the workspace owns (`owned_by_caller` is then false). Rename and remove by `name` |
| `GET /relay/company` | `{"name": "Acme"}` |
| `GET /relay/nodes/{name}/summary` | `{"node_name", "description", "files": {".pdf": 12, ...}}`: counts, only of what you may read on that node |
| `WS /relay/nodes/{name}/logs` | a node admin's live tail of that node's log (below) |

**Node logs.** Connect like `/relay/ws` (token as subprotocol). Only the node's owner, an admin of
a team that holds it, or a workspace admin may: anyone else is refused as the question socket is
(closed at once with 4003 and the reason), as is an unknown node; no token gets 4001, no workspace
4004. Frames are `{"type": "log_line", ...}`; if the node is offline you get one
`{"type": "error", "code": "node_offline", "message": "..."}` and the socket closes. The socket is
one-way: anything you send is ignored. A viewer that falls more than 1,000 lines behind is closed with code 1013 (try again later); reconnect.

---

## Workspace administration

For workspace admins; every call answers 403 to a member. Request schemas are in
[`openapi.json`](openapi.json).

| Area | Calls |
|---|---|
| People | `GET /relay/workspace-users` → `[{email, name, role, clearance, tag, status: "active"\|"pending", last_seen}]` (`name` is `string\|null`), `POST /relay/workspace-users/add`, `/clearance`, `/remove`, `/restore`, `GET .../pending-deletions` (`/relay/users/...` are older aliases of the same calls); `POST /relay/users/{email}/tag` (a cosmetic label), `GET /relay/users/{email}/teams`, `GET /relay/users/{email}/clearance-map` |
| Inviting | `POST /relay/workspace-users/add` `{email, role?, clearance?, name?}` → `{success, email}`, and while the person is pending also `invite_url` and `expires_at` (ISO 8601). `name` (as for `PATCH /auth/me`) is the invitee's name until they accept; after that it is theirs. `POST /relay/workspace-users/invite-link` `{email}` → `{invite_url, expires_at}`: the link to copy, nothing emailed; `POST /relay/workspace-users/resend-invite` `{email}` → the same, and the email goes again. Both: admins only (403), 404 for someone not in the workspace, 409 once they have accepted. A person has at most one valid link: all of these (and `POST /auth/resend-invite`) hand back the one still valid, with its original `expires_at`; a new link is made only when there is none (none yet, or it expired). The link is a secret: answers carrying it are `Cache-Control: no-store`; don't log it or keep it |
| Activity | `GET /relay/logs?category=&search=&limit=` (≤ 500): security and system events, and for admins recent queries (never the prompt) |
| Teams | `GET/POST /relay/teams`, `GET /relay/teams/tree`, `GET/PATCH/DELETE /relay/teams/{id}`, members, nodes, collaborations under `/relay/teams/{id}/...`. A team's `members` are `[{email, name, role, clearance}]` (`name` is `string\|null`) |
| Positions | `GET/POST /relay/positions`, `PUT/DELETE /relay/positions/{id}` |
| Routing | `GET /relay/routing` (`{"mode", "live", "profiled", "sessions", "recall"}`), `PUT /relay/routing` (`{"mode": "off"\|"shadow"\|"on"}`); `on` goes live only once the shadow gate opens |
| Node description | `PUT /relay/nodes/{name}/description`: optional, up to 500 characters; nodes describe themselves without it |
| Node access | `PUT /relay/nodes/{name}/access` (scope, minimum clearance), `POST /relay/nodes/{name}/remove` (a person removes their own computer; anyone else's, and any server, is an admin's), `/restart` |
| Classifications | `GET/POST/PUT /relay/nodes/{name}/classifications`, `GET .../history`, `POST .../apply`; `GET /relay/classifications`, `GET /relay/classifications/version`, `POST /relay/classifications/status`. `POST`/`PUT` on a node's classifications require an integer `expected_version` (the `version` the rules were loaded at; missing or not a non-negative integer is 422); if it is not the rules' current `version`, nothing is saved and the answer is `409 {"detail", "current": {version, entries, unmatched, applied}}` (the current rules, so no second call). `GET` also answers `applied: {version, reported_at, retag}`: the version the node last reported applying (`null` if it never reported), when (epoch ms or `null`), and `retag: {in_progress, done, total, target_version, failed}` for a retag towards the current version, else `null`. The node's status report (`POST .../classifications/status`, node token) is `{version, unmatched[], retag?: {in_progress, done, total, target_version, last_error}}`; `last_error` is not stored, only whether it was set (`failed`). `POST .../apply` (admin, no body) pushes the node its rules' version again so it pulls now if it is behind: `200 {"pushed": true}`, or `200 {"pushed": false, "reason": "offline"}` when it is not connected |
| Metrics | `GET /relay/metrics?range=24h` → `{total_queries, successful, failed, avg_duration_ms, per_user, recent}`; `GET /relay/metrics/breakdown`, `/by-team`; `GET /relay/metrics/daily?range=24h\|7d\|30d` (default `30d`; anything else is 422) → `[{day: "YYYY-MM-DD", total, successful, failed}]`, one per UTC day the range touches, oldest first, days with none as zeros (`24h`: yesterday and today; `7d`: 8 days; `30d`: 31); `DELETE /relay/metrics` (this workspace only) |
| Billing | `GET /billing/status`, `POST /billing/subscribe`, `/confirm`, `/change-plan`, `/checkout`. Paying is optional (Stripe, TEST MODE in the beta): a workspace is made by `/subscribe` + `/confirm` without it. `GET /billing/status` also answers `payment`: `{state: "none"\|"incomplete"\|"active"\|"past_due"\|"canceled", plan: "starter"\|"growth"\|"enterprise"\|null, renews_at: epoch ms\|null, can_manage: bool, configured: bool}` for the subscription's owner, and only `{state, plan}` for anyone else. Offer "Pay" only when `configured`, "Manage payment" only when `can_manage`. `POST /billing/stripe/checkout` `{plan, return_path?}` → `{url}` and `POST /billing/stripe/portal` (no body) → `{url}`: the owner only (403 member, 404 no active subscription); open `url` in the browser, never keep or log it. Stripe sends the browser back to `return_path` (`/workspace/billing`, the default, or `/dashboard`) with `?payment=success` or `?payment=cancelled`; that is not proof of payment: poll `GET /billing/status` until `payment.state` changes (the webhook brings it, usually within seconds). Checkout is a 409 while the plan is paid for (`active` or `past_due`), as is `POST /billing/change-plan` (`"Change your plan in the payment portal."`): the portal is then the one place to manage it (card, invoices, cancel at the period's end; it offers no plan switching in the beta). The portal is a 409 before any checkout. Both are 409 `"Payments are not set up yet."` on a deployment without Stripe, and 502 if Stripe can't be reached. `POST /billing/stripe/webhook` is Stripe's, never a client's. Enterprise is never self-serve: `POST /billing/stripe/checkout` and `/billing/change-plan` with `plan: "enterprise"` are 409 `{"detail": "Enterprise is arranged with us: contact us.", "code": "contact_sales"}` (show "Contact us"; we set it) |
| Plans and limits | Per workspace per month, USD: Starter $20, Growth $50, Enterprise "contact us". Starter allows 5 people, 3 computers (1 per person) and no servers; Growth 25 people, 15 computers (3 per person) and 1 server; Enterprise no limit. People are the workspace's members, active or still invited (pending), the owner included; someone deleted (pending their purge) is not counted. Computers are the workspace's registered nodes, online or offline, servers included; a removed one is not counted. A person's computer is identified by their device public key: `POST /aligner/register` with the same key (a rename, a second run) is never a new one, a different key is a new computer; a computer registered before device keys (no key) is reused as theirs. A removed computer coming back counts as new. `GET /billing/status` answers `limits: {people, computers, per_person, servers}` (numbers; `null`: no limit; all `null` without a plan), and for the workspace's owner and admins also `usage: {people, computers, servers}` (absent for anyone else). At the limit, 409 `{"detail", "code": "plan_limit"}` with `detail` one of: `"Your plan allows up to N people. Remove someone or change your plan."` on `POST /relay/workspace-users/add` (and `/relay/users/add`) for someone not yet in the workspace (a role change of someone in it is never refused; an invite link or resend makes no new count) and on `POST /relay/workspace-users/restore`; on `POST /aligner/register` for a new computer `"Your plan allows 1 computer per person. Remove your other computer or change your plan."` (`"... N computers per person. Remove one of your computers or change your plan."` above Starter) or `"Your plan allows up to N computers. Remove one or change your plan."`; on `POST /relay/server-nodes/enroll-key` and `POST /aligner/enroll` `"Your plan allows up to N servers. Remove one or change your plan."`, and on a plan with none (Starter) `"Your plan does not include servers: servers need the Growth plan. Change your plan to add one."` (the desktop app shows `detail` as is). The closed beta's 403 and the admin-only 403 come first. `POST /billing/change-plan` to a plan the workspace is already over is the same 409, naming the first of people, computers, servers, then computers per person to remove. A workspace over its plan (set by us) keeps everything; it only can't add. Switch on `code`, show `detail` |
| Servers | A server is a node the workspace owns (`kind: "server"`, `owner: null`), for an always-on machine; admins only. `POST /relay/server-nodes/enroll-key` (admin, body `{}`) answers `200 {"key": "<org id>.<43 url-safe characters>", "expires_at": "<ISO 8601, 24 hours out>"}`: single use, only its hash is stored, and unused unexpired keys count against the plan's servers limit with the servers there are (a non-admin is 403; at the limit 409 `plan_limit`). `POST /aligner/enroll` (no sign-in, rate limited per address) takes `{"key", "node_name", "device_public_key"}` (the Ed25519 public key as `/aligner/register` takes it, 43 base64url characters) and answers as `/aligner/register` does: `{orchestrator_id, grant_issuer, grant_keys_path, node_id, node_name, role: "node", clearance: "A", min_clearance: "A", scope: "company", device_key: true}`. The server joins company-wide at the lowest clearance floor (an admin changes that with `PUT /relay/nodes/{name}/access`). Any key that is not good (malformed, unknown, used, expired) is the same 403 `{"detail": "This enrollment key is not valid. Ask an admin for a new one."}`; the key is spent only when it enrolled, so a refused name (409, taken) or limit (409 `plan_limit`) leaves it good. Servers show in `GET /relay/nodes`, cannot be renamed (remove it and enroll again) and are removed by an admin with `POST /relay/nodes/{name}/remove` |
| Google Drive | `POST /connectors/gdrive/oauth/link` (`{session_id?}`) → `{url}`: open it in the browser; it holds a one-time ticket, never your token. Then `/connectors/gdrive/oauth/...` (status, files, synced, add, export, revoke). `GET .../start?token=` is the old apps' way in, until the cutover |

Metrics hold no prompts and no answers: counts, outcomes, durations and error codes.

People's names are personal data, like their emails: sealed where they are kept, never in
logs, the audit trail or telemetry. Audit lines name people by id and show their email to an
admin reading them.

---

## Limits

| What | Limit | Where it is enforced |
|---|---|---|
| A prompt | 16,000 characters, 4,000 model tokens | the server (`too_large`), the orchestrator (`too_large`); show a counter from 80 % and disable Send above it |
| A recording | 25 MB | the server (413) |
| `node_filter` | 256 names | the server (`invalid_request`) |
| A conversation title or preview | 200 characters | the server (422) |
| Questions in flight per socket | 1 | the server (`busy`) |
| A normal / deep answer | 2 / 5 minutes | the server (`deadline_exceeded`) |
| Sources per answer | 200 | the orchestrator |

The shared values live in `shared/src/swarm_contracts/limits.py`; mirror them as constants (the web
UI's `lib/limits.ts`).

---

## Keeping a frontend in step

- Generate API types from [`openapi.json`](openapi.json) (`openapi-typescript`, `orval`, …).
  Re-generate when it changes; an API change that alters it fails control's and the gateway's
  tests until the file is updated, so a diff to it in a pull request is the signal.
- The question socket is not in OpenAPI: this document is its contract. Its frames are tested by
  `e2e/tests/test_ws_inputs.py`.
- Run the end-to-end suite against your frontend's backend assumptions: `cd e2e && uv run pytest`
  (a deterministic stub LLM), or `E2E_LLM=real uv run pytest` with `testing-server/` running
  (real models).
