// UserDO (RFC 0001 §4.2, §6; implementation plan P5.1): one person in one org,
// `user:{org_id}:{user_id}`. It holds their browser sockets, their history and the list of
// their questions in flight, and nothing of anyone else's: there is no admin RPC.
//
// A question: the prompt is stored (sealed under the person's DEKs, which OrgDO hands to
// this object only), OrgDO authorizes the session (the connected nodes this person may
// query, a grant for each, their current levels for history's downgrade watermark), the
// earlier turns are loaded, and a QueryDO is started near the GPU pool. Its stream comes
// back through frames() and its end through finish(), which stores the answer and records
// the query event. Every frame carries the question's sid and a seq, so a browser whose
// socket dropped (a deploy) reconnects and resumes from the last frame it had.
//
// The socket is the access token's: the gateway checked it at the upgrade and passed its
// expiry. Before it expires the browser sends a fresh one ({type: "auth"}), or the socket
// is closed with 4001 (RFC 0001 §9.1).

import { alert, report, targetOf } from "@swarm/telemetry";
import {
  BrowserControlSchema, type BrowserFrame, BrowserPromptSchema, type BrowserSource, coverageCueOf, DEADLINE_MS, HARD_CEILING_MS, IDLE_GRACE_MS, MAX_PROMPT_CHARS,
  type QueryEnd, type QueryFrame, type QueryNode, type QueryRpc, type relayProtocolV2, SOCKET_REFUSED,
} from "@swarm/contracts";
import { CryptoError, type DataKey, openWith, placeAad, sealWith } from "@swarm/crypto";
import { DurableObject } from "cloudflare:workers";
import { AccessTokenError, verifyAccess } from "./auth-keys.ts";
import { ConversationNotFoundError, History, HISTORY_SCHEMA, titleFrom } from "./history.ts";
import { log } from "./log.ts";
import { migrate } from "./schema.ts";
import { refusedSocket } from "./socket-refusal.ts";
import { type QueryEvent, recordQueryEvent } from "./query-events.ts";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** The access token's leeway: a socket is closed this long after its token expired. */
export const REAUTH_LEEWAY_MS = 30_000;
/** A socket that dropped mid-answer (1001, 1006: maybe a deploy) has this long to resume before the question is cancelled. */
export const CANCEL_GRACE_MS = 30_000;
/** A question QueryDO never reported the end of is ended here this long after its deadline. */
export const WATCHDOG_MS = 90_000;
/** A streaming question's deadline is moved at most this often. */
export const EXTEND_EVERY_MS = 5_000;
/** How long a finished question's last frame is kept for a browser that resumes late. */
export const FINISHED_KEPT_MS = 10 * 60_000;

// What a person is told when a question fails: codes, never exception text (relay_hub.user_message).
const USER_MESSAGES: Readonly<Record<string, string>> = {
  llm_unavailable: "The language model is unavailable right now. Try again shortly.",
  deadline_exceeded: "The answer took too long. Try a narrower question.",
  relay_disconnected: "The assistant disconnected. Try again.",
  backpressure: "The answer could not be delivered fast enough. Try again.",
  too_large: "That question is too long. Shorten it, or split it into separate questions.",
  invalid_request: "That request could not be read.",
  node_offline: "That node is not connected right now.",
  no_nodes: "None of your nodes can answer right now.",
  cancelled: "The answer was cancelled.",
};

export function userMessage(code: string): string {
  return USER_MESSAGES[code] ?? "Something went wrong answering this question. Try again.";
}

const STEPS = [
  `CREATE TABLE identity (one INTEGER PRIMARY KEY CHECK (one = 1), org_id TEXT NOT NULL, user_id TEXT NOT NULL);
   ${HISTORY_SCHEMA}
   -- Questions in flight, and for a while after: only the name of each QueryDO is kept here
   -- (RFC 0001 §7), with what UserDO needs to store and render its end.
   CREATE TABLE questions (
     sid TEXT PRIMARY KEY,
     conversation_id TEXT NOT NULL,
     state TEXT NOT NULL CHECK (state IN ('running', 'ended')),
     started_at INTEGER NOT NULL,
     deadline_at INTEGER NOT NULL,
     last_seq INTEGER NOT NULL DEFAULT 0,
     names TEXT NOT NULL,
     denials TEXT NOT NULL,
     cancel_at INTEGER,
     final TEXT,
     ended_at INTEGER
   );`,
  // P7: user_ingest_file_cache, the person's Drive files their node syncs (Path A, OAuth).
  // The name is sealed at user_ingest_file_cache.name, the row being {user_id}:{drive_file_id}.
  `CREATE TABLE drive_files (
     drive_file_id TEXT PRIMARY KEY,
     name_enc TEXT,
     mime_type TEXT,
     modified_time TEXT,
     added_at INTEGER NOT NULL
   );`,
  // Deleting a conversation removes it (History.delete); this purges the soft deletes made before.
  `DELETE FROM messages WHERE conversation_id IN (SELECT id FROM conversations WHERE deleted_at IS NOT NULL);
   UPDATE questions SET final = NULL WHERE conversation_id IN (SELECT id FROM conversations WHERE deleted_at IS NOT NULL);
   DELETE FROM conversations WHERE deleted_at IS NOT NULL;`,
];

type Identity = { org_id: string; user_id: string };
type QuestionRow = {
  sid: string; conversation_id: string; state: string; started_at: number; deadline_at: number; last_seq: number;
  names: string; denials: string; cancel_at: number | null; final: string | null; ended_at: number | null;
};
/** What a socket carries through hibernation: when its token expires, and the question it follows. */
type Attachment = { exp: number; sid: string | null };

function attachment(ws: WebSocket): Attachment {
  const a = ws.deserializeAttachment() as Attachment | null;
  return a ?? { exp: 0, sid: null };
}

function json(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

function browserSource(ref: relayProtocolV2.SourceRef, names: Readonly<Record<string, string>>): BrowserSource {
  return { text: ref.snippet ?? "", score: ref.score, source: ref.source, node_id: names[ref.node_id] ?? "removed node", node_role: "shared", metadata: {} };
}

const errorFrame = (code: string, at?: { sid: string; seq: number }): BrowserFrame =>
  ({ type: "error", ...(at ?? {}), code, message: userMessage(code) });

export class UserDO extends DurableObject<Env> {
  private readonly sql: SqlStorage;
  #keys: Promise<ReadonlyMap<string, DataKey>> | null = null;
  /**
   * Sockets whose question is being started: it has no sid on the socket until OrgDO has
   * authorized it, and a prompt arriving meanwhile (an RPC awaited lets the next message in)
   * is busy, not a second question.
   */
  readonly #starting = new WeakSet<WebSocket>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    migrate(this.sql, STEPS);
  }

  // --- Identity (RFC 0001 §5.3) ------------------------------------------------------------

  /** This object's person, stored on first use; null for a call naming anyone else. */
  #identity(orgId: string, userId: string): Identity | null {
    const name = this.ctx.id.name;
    if (name !== undefined && name !== `user:${orgId}:${userId}`) return null;
    if (!UUID.test(orgId) || !UUID.test(userId)) return null;
    const row = this.sql.exec<Identity>("SELECT org_id, user_id FROM identity").toArray()[0];
    if (row === undefined) {
      this.sql.exec("INSERT INTO identity (one, org_id, user_id) VALUES (1, ?, ?)", orgId, userId);
      return { org_id: orgId, user_id: userId };
    }
    return row.org_id === orgId && row.user_id === userId ? row : null;
  }

  #stored(): Identity | undefined {
    return this.sql.exec<Identity>("SELECT org_id, user_id FROM identity").toArray()[0];
  }

  #org(orgId: string) {
    return this.env.ORG.getByName(`org:${orgId}`);
  }

  #query(orgId: string, sid: string): QueryRpc {
    const hint = this.env.QUERY_LOCATION_HINT.trim();
    const id = this.env.QUERY.idFromName(`query:${orgId}:${sid}`);
    const stub = hint === "" ? this.env.QUERY.get(id) : this.env.QUERY.get(id, { locationHint: hint as DurableObjectLocationHint });
    return stub as unknown as QueryRpc;
  }

  /** The person's history DEKs, from OrgDO, held for this object's life. A refusal is not kept. */
  async #history(id: Identity): Promise<History> {
    this.#keys ??= (async () => {
      const keys = await this.#org(id.org_id).historyKeys(id.org_id, id.user_id);
      return new Map(keys.map((k) => [k.purpose, k]));
    })();
    let keys: ReadonlyMap<string, DataKey>;
    try {
      keys = await this.#keys;
    } catch (err) {
      this.#keys = null;
      throw err;
    }
    return new History(this.sql, this.ctx.storage, `org:${id.org_id}`, id.user_id, keys);
  }

  // --- From the gateway: the browser's socket and the history routes -----------------------

  override async fetch(request: Request): Promise<Response> {
    const orgId = request.headers.get("X-Swarm-Org") ?? "";
    const userId = request.headers.get("X-Swarm-User") ?? "";
    const id = this.#identity(orgId, userId);
    if (id === null) {
      log("user_wrong_object", { org_id: orgId });
      return Response.json({ detail: "No workspace for this account" }, { status: 404 });
    }
    if (request.headers.get("Upgrade")?.toLowerCase() === "websocket") return this.#accept(request);
    return this.#historyRoute(id, request);
  }

  #accept(request: Request): Response {
    const exp = Number(request.headers.get("X-Swarm-Token-Exp") ?? "");
    if (!Number.isFinite(exp) || exp * 1000 <= Date.now()) return refusedSocket(request, SOCKET_REFUSED.badToken, "Token has expired");
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server);
    server.serializeAttachment({ exp, sid: null } satisfies Attachment);
    this.#send(server, { type: "hello", v: 1, reauth_by: exp });
    this.ctx.waitUntil(this.#schedule());
    const protocol = request.headers.get("Sec-WebSocket-Protocol")?.split(",")[0]?.trim();
    return new Response(null, { status: 101, webSocket: client, headers: protocol ? { "Sec-WebSocket-Protocol": protocol } : {} });
  }

  #send(ws: WebSocket, frame: BrowserFrame): void {
    try {
      ws.send(JSON.stringify(frame));
    } catch {
      // Gone: its close handler runs.
    }
  }

  #following(sid: string): WebSocket[] {
    return this.ctx.getWebSockets().filter((ws) => attachment(ws).sid === sid);
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const id = this.#stored();
    if (id === undefined) return;
    // A binary frame is not a question: answered like any unreadable one (relay._read_browser).
    const value = typeof message === "string" ? json(message) : undefined;
    if (typeof value === "object" && value !== null && "type" in value) {
      const control = BrowserControlSchema.safeParse(value);
      if (!control.success) {
        this.#send(ws, errorFrame("invalid_request"));
        return;
      }
      const frame = control.data;
      if (frame.type === "auth") await this.#reauth(ws, id, frame.token);
      else if (frame.type === "resume") await this.#resume(ws, id, frame.sid, frame.after);
      else await this.#cancelFrom(ws, id, frame.sid);
      return;
    }
    const prompt = BrowserPromptSchema.safeParse(value);
    if (!prompt.success) {
      const tooLong = typeof value === "object" && value !== null && typeof (value as { prompt?: unknown }).prompt === "string"
        && Array.from((value as { prompt: string }).prompt).length > MAX_PROMPT_CHARS;
      this.#send(ws, errorFrame(tooLong ? "too_large" : "invalid_request"));
      return;
    }
    const current = attachment(ws).sid;
    if (this.#starting.has(ws) || (current !== null && this.#question(current)?.state === "running")) {
      this.#send(ws, { type: "error", code: "busy", message: "Wait for the current answer to finish." });
      return;
    }
    this.#starting.add(ws);
    try {
      await this.#ask(ws, id, prompt.data);
    } catch (err) {
      log("user_question_failed", { org_id: id.org_id, error_type: err instanceof Error ? err.name : typeof err });
      this.ctx.waitUntil(report(targetOf(this.env, "control"), err, { where: "user_question", org_id: id.org_id }));
      this.#send(ws, errorFrame("internal"));
    } finally {
      this.#starting.delete(ws);
    }
  }

  override async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    await this.#gone(ws, code);
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    await this.#gone(ws, 1006);
  }

  /**
   * A socket closed. A question it followed, followed by no other: cancelled now if the
   * browser closed it on purpose (1000, or no code), else after a grace for it to resume.
   */
  async #gone(ws: WebSocket, code: number): Promise<void> {
    const { sid } = attachment(ws);
    const id = this.#stored();
    if (sid === null || id === undefined) return;
    if (this.#following(sid).some((other) => other !== ws)) return;
    const q = this.#question(sid);
    if (q?.state !== "running") return;
    if (code === 1000 || code === 1005) {
      await this.#cancel(id, q, "client disconnected");
      return;
    }
    if (code === 1006) this.ctx.waitUntil(alert(targetOf(this.env, "control"), "user_socket_unclean", { code, org_id: id.org_id, sid }));
    this.sql.exec("UPDATE questions SET cancel_at = ? WHERE sid = ?", Date.now() + CANCEL_GRACE_MS, sid);
    await this.#schedule();
  }

  // --- A question ---------------------------------------------------------------------------

  #question(sid: string): QuestionRow | undefined {
    return this.sql.exec<QuestionRow>("SELECT * FROM questions WHERE sid = ?", sid).toArray()[0];
  }

  async #ask(ws: WebSocket, id: Identity, prompt: ReturnType<typeof BrowserPromptSchema.parse>): Promise<void> {
    let history: History;
    try {
      history = await this.#history(id);
    } catch (err) {
      // Not (or no longer) a member: the server closes 4004 at connect for the same.
      log("user_not_member", { org_id: id.org_id, error_type: err instanceof Error ? err.name : typeof err });
      ws.close(4004, "No workspace for this account");
      return;
    }
    const sid = crypto.randomUUID();
    const mode = prompt.deep_mode ? "deep" : "normal";
    // The deadline is fixed before the pipeline reads the question. One that asks for everything in the
    // documents (a coverage cue) reads and condenses them all: it gets the long deadline, though the
    // pipeline still runs it in normal mode (no deep hops).
    const deadlineMs = prompt.deep_mode || coverageCueOf(prompt.prompt) !== null ? DEADLINE_MS.deep : DEADLINE_MS.normal;
    const org = this.#org(id.org_id);
    const authorized = await org.authorize(id.org_id, {
      userId: id.user_id, sessionId: sid, deadlineMs, scope: prompt.scope, online: true,
      ...(prompt.node_filter ? { nodes: prompt.node_filter } : {}),
    });

    let conversationId = prompt.conversation_id ?? null;
    let turns: relayProtocolV2.Turn[] = [];
    if (conversationId !== null && history.exists(conversationId)) {
      turns = await history.contextTurns(conversationId, authorized.levels);
    } else {
      conversationId = (await history.create(titleFrom(prompt.prompt), prompt.prompt)).id;
    }
    await history.append(conversationId, "user", prompt.prompt);

    const nodes: QueryNode[] = authorized.eligible.map((e) => ({ nodeId: e.nodeId, name: e.name, scope: e.scope, level: e.level, grant: e.grant }));
    const names = Object.fromEntries(nodes.map((n) => [n.nodeId, n.name]));
    const denials = authorized.belowFloor.map((nodeId) => ({ node_id: nodeId, reason: "below_floor" }));
    const now = Date.now();
    // Recorded, and the socket following it, before QueryDO can send a frame back.
    this.sql.exec(
      "INSERT INTO questions (sid, conversation_id, state, started_at, deadline_at, names, denials) VALUES (?, ?, 'running', ?, ?, ?, ?)",
      sid, conversationId, now, now + deadlineMs, JSON.stringify(names), JSON.stringify(denials),
    );
    ws.serializeAttachment({ ...attachment(ws), sid } satisfies Attachment);
    this.#send(ws, { type: "started", sid, seq: 0, conversation_id: conversationId });
    await this.#schedule();

    let refused: string | null;
    try {
      refused = await this.#query(id.org_id, sid).start({
        orgId: id.org_id, userId: id.user_id, sid, role: authorized.role, prompt: prompt.prompt, mode, turns, nodes, teams: authorized.teams, deadlineMs,
      });
    } catch (err) {
      log("user_query_unreachable", { org_id: id.org_id, error_type: err instanceof Error ? err.name : typeof err });
      refused = "relay_disconnected";
    }
    if (refused !== null) {
      await this.#end(id, sid, { kind: "failed", outcome: "error", code: refused as relayProtocolV2.ErrorCode }, 0, { record: false });
      return;
    }
    log("user_question_started", { org_id: id.org_id, sid, nodes: nodes.length });
  }

  // --- From the question's QueryDO ---------------------------------------------------------

  /** Frames of a question in progress, for every socket following it. */
  // --- Drive files (P7, the server's user_ingest_file_cache) --------------------------------

  async #nameKey(id: Identity, fileId: string): Promise<{ key: DataKey; aad: ReturnType<typeof placeAad> }> {
    await this.#history(id);
    const keys = await this.#keys;
    const key = keys?.get("user_ingest_file_cache.name");
    if (key === undefined) throw new CryptoError();
    return { key, aad: placeAad("user_ingest_file_cache.name", { scope: `org:${id.org_id}`, row: `${id.user_id}:${fileId}`, subject: id.user_id }) };
  }

  /** The person's synced Drive files, names opened (null where Drive gave none yet). */
  async driveFiles(orgId: string, userId: string): Promise<{ id: string; name: string | null; mimeType: string | null; modifiedTime: string | null }[]> {
    const id = this.#identity(orgId, userId);
    if (id === null) throw new RangeError("not this person");
    const rows = this.sql.exec<{ drive_file_id: string; name_enc: string | null; mime_type: string | null; modified_time: string | null }>(
      "SELECT drive_file_id, name_enc, mime_type, modified_time FROM drive_files ORDER BY added_at, drive_file_id",
    ).toArray();
    const out = [];
    for (const r of rows) {
      let name: string | null = null;
      if (r.name_enc !== null) {
        const { key, aad } = await this.#nameKey(id, r.drive_file_id);
        name = await openWith(key, r.name_enc, aad);
      }
      out.push({ id: r.drive_file_id, name, mimeType: r.mime_type, modifiedTime: r.modified_time });
    }
    return out;
  }

  /** Register (or describe again) a Drive file for the person's node to sync. */
  async putDriveFile(orgId: string, userId: string, file: { id: string; name: string | null; mimeType: string | null; modifiedTime: string | null }): Promise<void> {
    const id = this.#identity(orgId, userId);
    if (id === null) throw new RangeError("not this person");
    let nameEnc: string | null = null;
    if (file.name) {
      const { key, aad } = await this.#nameKey(id, file.id);
      nameEnc = await sealWith(key, file.name, aad);
    }
    this.sql.exec(
      "INSERT INTO drive_files (drive_file_id, name_enc, mime_type, modified_time, added_at) VALUES (?, ?, ?, ?, ?)"
      + " ON CONFLICT (drive_file_id) DO UPDATE SET name_enc = excluded.name_enc, mime_type = excluded.mime_type, modified_time = excluded.modified_time",
      file.id, nameEnc, file.mimeType, file.modifiedTime, Date.now(),
    );
  }

  /** Stop syncing one Drive file, or (no id) every one: the Drive link was revoked. */
  removeDriveFiles(orgId: string, userId: string, fileId?: string): number {
    if (this.#identity(orgId, userId) === null) throw new RangeError("not this person");
    return fileId === undefined
      ? this.sql.exec("DELETE FROM drive_files").rowsWritten
      : this.sql.exec("DELETE FROM drive_files WHERE drive_file_id = ?", fileId).rowsWritten;
  }

  /** A synced file's MIME type, for its export; null if it is not one of the person's. */
  driveFileType(orgId: string, userId: string, fileId: string): string | null {
    if (this.#identity(orgId, userId) === null) throw new RangeError("not this person");
    const row = this.sql.exec<{ mime_type: string | null }>("SELECT mime_type FROM drive_files WHERE drive_file_id = ?", fileId).toArray()[0];
    return row === undefined ? null : row.mime_type ?? "application/octet-stream";
  }

  /**
   * The account's epoch moved (a sign-out everywhere, a password reset, a deletion): every
   * socket closes now with 4001, rather than when its token runs out (RFC 0001 §9.1). A
   * question running is left to the socket-close rules.
   */
  revoke(orgId: string, userId: string): number {
    if (this.#identity(orgId, userId) === null) return 0;
    const sockets = this.ctx.getWebSockets();
    for (const ws of sockets) ws.close(4001, "Token has been revoked");
    if (sockets.length > 0) log("user_sockets_revoked", { count: sockets.length });
    return sockets.length;
  }

  /** The person's account was purged (P7.4): their sockets close, and their history goes with everything else here. */
  async purge(orgId: string, userId: string): Promise<void> {
    if (this.#identity(orgId, userId) === null) return;
    for (const ws of this.ctx.getWebSockets()) ws.close(4001, "Account deleted");
    this.#keys = null;
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
    log("user_purged", {});
    migrate(this.sql, STEPS);
  }

  frames(orgId: string, userId: string, sid: string, frames: readonly QueryFrame[]): void {
    if (this.#identity(orgId, userId) === null) throw new Error("not this person");
    const q = this.#question(sid);
    if (q?.state !== "running" || frames.length === 0) return;
    const last = frames.reduce((n, f) => Math.max(n, f.seq), q.last_seq);
    this.sql.exec("UPDATE questions SET last_seq = ? WHERE sid = ?", last, sid);
    // The answer is streaming: the deadline becomes "IDLE_GRACE_MS after the last token", at most HARD_CEILING_MS
    // after the question started. Written only when it moves by EXTEND_EVERY_MS or more, not on every batch.
    if (frames.some((f) => f.type === "token")) {
      const to = Math.min(q.started_at + HARD_CEILING_MS, Date.now() + IDLE_GRACE_MS);
      if (to >= q.deadline_at + EXTEND_EVERY_MS) this.sql.exec("UPDATE questions SET deadline_at = ? WHERE sid = ?", to, sid);
    }
    const sockets = this.#following(sid);
    for (const f of frames) for (const ws of sockets) this.#send(ws, { type: f.type, sid, seq: f.seq, content: f.content });
  }

  /** How the question ended, once: the answer stored, the event recorded, the last frame sent. */
  async finish(orgId: string, userId: string, sid: string, end: QueryEnd, lastSeq: number): Promise<void> {
    const id = this.#identity(orgId, userId);
    if (id === null) throw new Error("not this person");
    await this.#end(id, sid, end, lastSeq, { record: true });
  }

  async #end(id: Identity, sid: string, end: QueryEnd, lastSeq: number, options: { record: boolean }): Promise<void> {
    const q = this.#question(sid);
    if (q?.state !== "running") return;
    const started = Date.now();
    // Claimed first: a finish racing a cancel or the watchdog ends it once.
    this.sql.exec("UPDATE questions SET state = 'ended', ended_at = ?, cancel_at = NULL WHERE sid = ?", Date.now(), sid);
    const names = JSON.parse(q.names) as Record<string, string>;
    const seq = Math.max(lastSeq, q.last_seq) + 1;
    let final: BrowserFrame;
    let event: QueryEvent;
    const base = { session_id: sid, duration_ms: Date.now() - q.started_at, denials: JSON.parse(q.denials) as QueryEvent["denials"] };
    if (end.kind === "done") {
      const t = end.telemetry;
      event = {
        ...base, outcome: t.outcome, error_code: null, intent: t.intent, verticals: [...t.verticals], node_ids: [...t.node_ids],
        chunks_returned: t.chunks_returned, stage_ms: { ...t.stage_ms },
      };
      if (end.answer) {
        try {
          const history = await this.#history(id);
          await history.append(q.conversation_id, "assistant", end.answer, {
            sources: end.sources.map((s) => ({ ...s, snippet: null })), sourceLevels: end.sourceLevels, contextNote: end.contextNote,
          });
        } catch (err) {
          // Deleted while the answer was written: only the event is kept. Anything else: the person still sees the answer.
          if (!(err instanceof ConversationNotFoundError)) {
            log("user_answer_unstored", { org_id: id.org_id, sid, error_type: err instanceof Error ? err.name : typeof err });
          }
        }
      }
      final = {
        type: "done", sid, seq, sources: end.sources.map((s) => browserSource(s, names)),
        nodes_queried: [...new Set(t.node_ids.map((n) => names[n]).filter((n): n is string => n !== undefined))].sort(),
        intent: t.intent, verticals: [...t.verticals], conversation_id: q.conversation_id,
      };
    } else {
      event = {
        ...base, outcome: end.outcome, error_code: end.code, intent: null, verticals: [], node_ids: [], chunks_returned: 0,
        stage_ms: { ...(end.stageMs ?? {}) },
      };
      final = errorFrame(end.code, { sid, seq });
    }
    // Kept for a browser that resumes late, with the whole answer: it may have missed tokens. An
    // answer and its sources are sealed under the person's own key, as their history is; an
    // error frame carries a code and a fixed message only.
    let kept: string | null = JSON.stringify(final);
    if (final.type === "done" && end.kind === "done") {
      try {
        const history = await this.#history(id);
        kept = await history.sealFinal(sid, JSON.stringify({ ...final, answer: end.answer }));
        // Checked with no await before the write: a conversation deleted meanwhile keeps nothing of its answer.
        if (!history.exists(q.conversation_id)) kept = null;
      } catch (err) {
        log("user_final_unkept", { org_id: id.org_id, sid, error_type: err instanceof Error ? err.name : typeof err });
        kept = null;
      }
    }
    this.sql.exec("UPDATE questions SET final = ? WHERE sid = ?", kept, sid);
    const stored = Date.now();
    for (const ws of this.#following(sid)) {
      this.#send(ws, final);
      ws.serializeAttachment({ ...attachment(ws), sid: null } satisfies Attachment);
    }
    if (options.record) await recordQueryEvent(this.env, id.org_id, id.user_id, event);
    const recorded = Date.now();
    await this.#schedule();
    log("user_question_ended", {
      org_id: id.org_id, sid, kind: end.kind, store_ms: stored - started, record_ms: recorded - stored, schedule_ms: Date.now() - recorded,
    });
  }

  // --- The browser's control frames ---------------------------------------------------------

  async #reauth(ws: WebSocket, id: Identity, token: string): Promise<void> {
    let claims;
    try {
      claims = await verifyAccess(token, this.env);
    } catch (err) {
      if (err instanceof AccessTokenError) {
        ws.close(4001, "Invalid token");
        return;
      }
      throw err;
    }
    if (claims.sub !== id.user_id || claims.org !== id.org_id || claims.node_name) {
      ws.close(4003, "Not this account");
      return;
    }
    ws.serializeAttachment({ ...attachment(ws), exp: claims.exp } satisfies Attachment);
    this.#send(ws, { type: "reauthed", reauth_by: claims.exp });
    await this.#schedule();
  }

  /** Follow `sid` on this socket again: every frame after `after`, then the rest as it comes. */
  async #resume(ws: WebSocket, id: Identity, sid: string, after: number): Promise<void> {
    const q = this.#question(sid);
    if (q === undefined) {
      this.#send(ws, errorFrame("invalid_request"));
      return;
    }
    if (q.state === "ended") {
      if (q.final !== null) {
        const frame = q.final.startsWith("{") ? q.final : await (await this.#history(id)).openFinal(sid, q.final);
        this.#send(ws, JSON.parse(frame) as BrowserFrame);
      }
      return;
    }
    ws.serializeAttachment({ ...attachment(ws), sid } satisfies Attachment);
    this.sql.exec("UPDATE questions SET cancel_at = NULL WHERE sid = ?", sid);
    let missed: QueryFrame[] | null = null;
    try {
      missed = await this.#query(id.org_id, sid).resume(id.org_id, id.user_id, sid, after);
    } catch (err) {
      log("user_resume_failed", { org_id: id.org_id, sid, error_type: err instanceof Error ? err.name : typeof err });
    }
    // Frames pushed while this waited reach the socket too; the browser keeps each seq once.
    for (const f of missed ?? []) this.#send(ws, { type: f.type, sid, seq: f.seq, content: f.content });
    log("user_resumed", { org_id: id.org_id, sid, frames: missed?.length ?? -1 });
  }

  async #cancelFrom(ws: WebSocket, id: Identity, sid: string | undefined): Promise<void> {
    const target = sid ?? attachment(ws).sid;
    const q = target === null ? undefined : this.#question(target);
    if (q?.state !== "running") return;
    await this.#cancel(id, q, "cancelled by the user");
  }

  /** End `q` as cancelled, here and in its QueryDO; a socket still following it is told. */
  async #cancel(id: Identity, q: QuestionRow, reason: string): Promise<void> {
    await this.#end(id, q.sid, { kind: "failed", outcome: "cancelled", code: "cancelled" }, q.last_seq, { record: true });
    try {
      await this.#query(id.org_id, q.sid).cancel(id.org_id, id.user_id, q.sid, reason);
    } catch (err) {
      log("user_cancel_undelivered", { org_id: id.org_id, sid: q.sid, error_type: err instanceof Error ? err.name : typeof err });
    }
  }

  // --- The alarm: expired tokens, abandoned questions, the watchdog, pruning ---------------

  async #schedule(): Promise<void> {
    const due: number[] = [];
    for (const ws of this.ctx.getWebSockets()) due.push(attachment(ws).exp * 1000 + REAUTH_LEEWAY_MS);
    const q = this.sql.exec<{ cancel_at: number | null; watchdog: number | null; prune: number | null }>(
      `SELECT min(cancel_at) AS cancel_at,
              min(CASE WHEN state = 'running' THEN deadline_at END) + ${String(WATCHDOG_MS)} AS watchdog,
              min(CASE WHEN state = 'ended' THEN ended_at END) + ${String(FINISHED_KEPT_MS)} AS prune
       FROM questions`,
    ).one();
    for (const at of [q.cancel_at, q.watchdog, q.prune]) if (at !== null) due.push(at);
    if (due.length === 0) {
      await this.ctx.storage.deleteAlarm();
      return;
    }
    await this.ctx.storage.setAlarm(Math.max(Date.now() + 1, Math.min(...due)));
  }

  override async alarm(): Promise<void> {
    try {
      await this.#alarm();
    } catch (err) {
      await report(targetOf(this.env, "control"), err, { where: "user_alarm" });
      throw err;
    }
  }

  async #alarm(): Promise<void> {
    const now = Date.now();
    for (const ws of this.ctx.getWebSockets()) {
      if (attachment(ws).exp * 1000 + REAUTH_LEEWAY_MS <= now) ws.close(4001, "Token expired");
    }
    const id = this.#stored();
    if (id !== undefined) {
      for (const q of this.sql.exec<QuestionRow>("SELECT * FROM questions WHERE state = 'running' AND cancel_at <= ?", now).toArray()) {
        await this.#cancel(id, q, "client disconnected");
      }
      for (const q of this.sql.exec<QuestionRow>("SELECT * FROM questions WHERE state = 'running' AND deadline_at + ? <= ?", WATCHDOG_MS, now).toArray()) {
        log("user_question_orphaned", { org_id: id.org_id, sid: q.sid });
        await this.#end(id, q.sid, { kind: "failed", outcome: "timeout", code: "deadline_exceeded" }, q.last_seq, { record: true });
      }
    }
    this.sql.exec("DELETE FROM questions WHERE state = 'ended' AND ended_at + ? <= ?", FINISHED_KEPT_MS, now);
    await this.#schedule();
  }

  // --- History over HTTP (/relay/history/*) ---------------------------------------------

  async #historyRoute(id: Identity, request: Request): Promise<Response> {
    const url = new URL(request.url);
    const parts = url.pathname.split("/").filter((p) => p !== "");
    // ["relay", "history", "conversations" | "messages", id?]
    if (parts[0] !== "relay" || parts[1] !== "history") return Response.json({ detail: "Not Found" }, { status: 404 });
    let history: History;
    try {
      history = await this.#history(id);
    } catch (err) {
      if (err instanceof CryptoError) throw err;
      return Response.json({ detail: "No workspace for this account" }, { status: 404 });
    }
    const notFound = () => Response.json({ detail: "Conversation not found" }, { status: 404 });
    const [, , resource, conversationId, extra] = parts;
    if (extra !== undefined) return Response.json({ detail: "Not Found" }, { status: 404 });

    if (resource === "conversations" && conversationId === undefined) {
      if (request.method === "GET") return Response.json({ conversations: await history.list() });
      if (request.method === "POST") {
        const body = await bodyOf(request, { title: { min: 1, max: 200, default: "New conversation" }, preview: { min: 0, max: 200, default: "" } });
        if (body instanceof Response) return body;
        return Response.json({ conversation: await history.create(body["title"] ?? "", body["preview"] ?? "") });
      }
    }
    if (resource === "conversations" && conversationId !== undefined) {
      if (request.method === "PATCH") {
        const body = await bodyOf(request, { title: { min: 1, max: 200 } });
        if (body instanceof Response) return body;
        try {
          return Response.json({ conversation: await history.rename(conversationId, body["title"] ?? "") });
        } catch (err) {
          if (err instanceof ConversationNotFoundError) return notFound();
          throw err;
        }
      }
      if (request.method === "DELETE") {
        return history.delete(conversationId) ? Response.json({ deleted: true, conversation_id: conversationId }) : notFound();
      }
    }
    if (resource === "messages" && conversationId === undefined && request.method === "GET") {
      const conversation = url.searchParams.get("conversation_id");
      if (conversation === null) return unprocessable([{ type: "missing", loc: ["query", "conversation_id"], msg: "Field required" }]);
      const messages = await history.messages(conversation);
      const names = messages.some((m) => m.sources !== null) ? await this.#org(id.org_id).nodeNames(id.org_id) : {};
      return Response.json({
        messages: messages.map((m) => ({
          id: m.id, conversation_id: m.conversation_id, seq: m.seq, role: m.role, content: m.content,
          metadata: m.sources === null ? {} : { sources: m.sources.map((s) => browserSource(s, names)) }, created_at: m.created_at,
        })),
      });
    }
    return Response.json({ detail: "Method Not Allowed" }, { status: 405 });
  }
}

type Field = { min: number; max: number; default?: string };

/** FastAPI's 422, by status: the server's body is pydantic's, and only its shape is kept. */
function unprocessable(detail: unknown[]): Response {
  return Response.json({ detail }, { status: 422 });
}

/** A body of string fields within bounds and nothing else (extra="forbid"), or the 422 the server sends. */
async function bodyOf(request: Request, fields: Record<string, Field>): Promise<Record<string, string> | Response> {
  const value = json(await request.text());
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return unprocessable([{ type: "model_attributes_type", loc: ["body"], msg: "Input should be a valid dictionary or object" }]);
  }
  const out: Record<string, string> = {};
  const errors: unknown[] = [];
  for (const key of Object.keys(value)) if (!(key in fields)) errors.push({ type: "extra_forbidden", loc: ["body", key], msg: "Extra inputs are not permitted" });
  for (const [key, field] of Object.entries(fields)) {
    const raw = (value as Record<string, unknown>)[key];
    if (raw === undefined && field.default !== undefined) {
      out[key] = field.default;
      continue;
    }
    if (typeof raw !== "string") {
      errors.push({ type: raw === undefined ? "missing" : "string_type", loc: ["body", key], msg: raw === undefined ? "Field required" : "Input should be a valid string" });
      continue;
    }
    const length = Array.from(raw).length;
    if (length < field.min || length > field.max) {
      errors.push({ type: length < field.min ? "string_too_short" : "string_too_long", loc: ["body", key], msg: "String length out of range" });
      continue;
    }
    out[key] = raw;
  }
  return errors.length > 0 ? unprocessable(errors) : out;
}
