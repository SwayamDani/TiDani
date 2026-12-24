// NodeDO (RFC 0001 §5.2, implementation plan P3.1): where one aligner's socket ends.
//
// One object per node, `node:{org_id}:{node_id}`. It verifies the node's connect token
// against the device key its org's OrgDO holds (P3.2), refuses a jti it has seen, accepts
// the socket hibernatably and answers pings without waking. It tells the node its identity,
// floor and rules' version (from OrgDO) on connect, carries QueryDO's retrievals to it, holds
// its classification rules (P4.8), verifies its own HTTP calls (P7), and fans its log out to
// whoever watches.
//
// What it enforces on its own: at most MAX_IN_FLIGHT retrievals outstanding, and no result
// above the level of the grant its retrieval carried. It keeps the node's latest node_stats
// (P3.5) and never forwards them. It holds no index data and decides no policy: a grant it
// is handed is OrgDO's decision.

import { alert, report, targetOf } from "@swarm/telemetry";
import {
  clearanceScore, type NodeRetrieval, type NodeRetrievalResult, nodeProtocolV2, nodeRoutingV3, parseClearance, type Clearance,
} from "@swarm/contracts";
import {
  CLOCK_SKEW_STATUS, ClockSkewError, clockSkewRefusal, CONNECT_LEEWAY_SECONDS, ConnectError, importPublicKey, NODE_API_AUDIENCE, verifyConnect,
} from "@swarm/crypto";
import { DurableObject } from "cloudflare:workers";
import { log } from "./log.ts";
import { type Effect, firstDelivery, Outbox } from "./outbox.ts";
import { NODE_PROFILE, NODE_STATS } from "./router.ts";
import { PROFILE_VERSION, ROUTING_KEY_EFFECT } from "./routing-keys.ts";
import { NodeRules, type PathKeys, type RetagReport } from "./rules.ts";
import type { Entry } from "./admin/entries.ts";
import { migrate } from "./schema.ts";

export type RulesOp =
  | { readonly op: "list" }
  | { readonly op: "version" }
  | { readonly op: "history"; readonly path: string | null; readonly limit: number }
  | { readonly op: "unmatched"; readonly version: number; readonly unmatched: readonly string[]; readonly retag: RetagReport | null }
  | { readonly op: "push" }
  | { readonly op: "replace"; readonly entries: readonly Entry[]; readonly actor: string; readonly expected: number }
  | { readonly op: "upsert"; readonly entry: Entry; readonly remove: boolean; readonly actor: string; readonly expected: number };

/** The tags a socket is accepted with: the node's own, and the browsers watching its log (P7). */
const NODE_TAG = "node";
const WATCH_TAG = "watch";

/** Retrievals one node may have outstanding (the server's NODE_IN_FLIGHT_CAP). */
export const MAX_IN_FLIGHT = 16;
/** How long a retrieval is counted against the cap: the server's 30 s limit, and some. */
const IN_FLIGHT_SECONDS = 35;
/** What the aligner sends every 30 s (`json.dumps({"type": "ping"})`), answered without waking. */
const PING = '{"type": "ping"}';
const PONG = '{"type": "pong"}';

/**
 * Why a node's socket was refused, as the aligner reads it: 403 means register again, 503
 * retry, 400 with a body (clockSkewRefusal) that the device's clock is off.
 */
export type Refusal = { status: 403; reason: string } | { status: 400; reason: string; body: unknown };

// A type, not an interface: SqlStorage rows need an index signature.
type Identity = { org_id: string; node_id: string };

function json(text: string): Record<string, unknown> | null {
  try {
    const value: unknown = JSON.parse(text);
    return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

/** The level a grant allows, read unverified: the server signed it, and the node verifies it. The lowest if unreadable. */
export function grantLevel(grant: unknown): Clearance {
  const payload = typeof grant === "string" ? grant.split(".")[1] : undefined;
  if (payload !== undefined) {
    try {
      const claims = json(atob(payload.replace(/-/g, "+").replace(/_/g, "/")));
      if (typeof claims?.["lvl"] === "string") return parseClearance(claims["lvl"]);
    } catch {
      // fall through to the lowest level
    }
  }
  return parseClearance("A");
}

export class NodeDO extends DurableObject<Env> {
  private readonly sql: SqlStorage;
  /** The node_config OrgDO gave at this connect, sent once the socket is up. */
  private config: Record<string, unknown> | null = null;
  /** QueryDO's retrievals waiting for the node's answer (P5), by request id. */
  readonly #waiting = new Map<string, (result: NodeRetrievalResult) => void>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    // Synchronous SQL in the constructor: it finishes before the object takes any event.
    this.#migrate();
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair(PING, PONG));
  }

  #migrate(): void {
    migrate(this.sql, [
      `CREATE TABLE identity (one INTEGER PRIMARY KEY CHECK (one = 1), org_id TEXT NOT NULL, node_id TEXT NOT NULL);
       CREATE TABLE seen_jti (jti TEXT PRIMARY KEY, until INTEGER NOT NULL);
       CREATE TABLE in_flight (request_id TEXT PRIMARY KEY, level TEXT NOT NULL, until INTEGER NOT NULL);
       CREATE TABLE stats (one INTEGER PRIMARY KEY CHECK (one = 1), frame TEXT NOT NULL, at INTEGER NOT NULL);`,
      // P4.4: effects from the org's OrgDO, deduplicated by (source, seq); the config it last set.
      `CREATE TABLE inbox (source TEXT PRIMARY KEY, seq INTEGER NOT NULL);
       CREATE TABLE config (one INTEGER PRIMARY KEY CHECK (one = 1), epoch INTEGER NOT NULL, frame TEXT NOT NULL);`,
      // P4.6: the node's classification rules (plan §9). Paths stay sealed at their logical
      // places (node_classifications.path, …): the table names here are this object's own.
      `CREATE TABLE classifications (
         id TEXT PRIMARY KEY,
         path_enc TEXT NOT NULL, path_bidx TEXT NOT NULL,
         path_kind TEXT NOT NULL DEFAULT 'file' CHECK (path_kind IN ('file', 'prefix')),
         line_start INTEGER NOT NULL DEFAULT 0, line_end INTEGER NOT NULL DEFAULT 0,
         level TEXT NOT NULL DEFAULT 'A', updated_by TEXT NOT NULL, updated_at INTEGER NOT NULL,
         UNIQUE (path_bidx, line_start, line_end)
       );
       CREATE TABLE manifest_state (
         one INTEGER PRIMARY KEY CHECK (one = 1),
         version INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL,
         unmatched_enc TEXT, unmatched_version INTEGER, unmatched_reported_at INTEGER
       );
       CREATE TABLE classification_history (
         id INTEGER PRIMARY KEY,
         line_start INTEGER NOT NULL DEFAULT 0, line_end INTEGER NOT NULL DEFAULT 0,
         action TEXT NOT NULL CHECK (action IN ('create', 'update', 'delete')),
         old_level TEXT, new_level TEXT, version INTEGER NOT NULL, actor TEXT NOT NULL, created_at INTEGER NOT NULL,
         path_enc TEXT NOT NULL, path_bidx TEXT NOT NULL
       );
       CREATE TRIGGER classification_history_no_update BEFORE UPDATE ON classification_history
         BEGIN SELECT RAISE(ABORT, 'classification_history is append-only'); END;
       CREATE TRIGGER classification_history_no_delete BEFORE DELETE ON classification_history
         BEGIN SELECT RAISE(ABORT, 'classification_history is append-only'); END;`,
      // P8: the routing profile, and an outbox to the router for it and node_stats.
      `CREATE TABLE profile (one INTEGER PRIMARY KEY CHECK (one = 1), frame TEXT NOT NULL, at INTEGER NOT NULL);
       CREATE TABLE outbox (
         seq INTEGER PRIMARY KEY AUTOINCREMENT,
         target TEXT NOT NULL,
         kind TEXT NOT NULL,
         payload TEXT NOT NULL,
         attempts INTEGER NOT NULL DEFAULT 0,
         next_at INTEGER NOT NULL,
         created_at INTEGER NOT NULL
       );
       CREATE TABLE outbox_dead (
         seq INTEGER PRIMARY KEY,
         target TEXT NOT NULL,
         kind TEXT NOT NULL,
         payload TEXT NOT NULL,
         attempts INTEGER NOT NULL,
         error TEXT NOT NULL,
         dead_at INTEGER NOT NULL
       );`,
      // What the node last reported applying, and its retag towards a version. A retag's
      // error text is not kept (it can name paths): only that it failed.
      `ALTER TABLE manifest_state ADD COLUMN applied_version INTEGER;
       ALTER TABLE manifest_state ADD COLUMN applied_reported_at INTEGER;
       ALTER TABLE manifest_state ADD COLUMN retag_in_progress INTEGER;
       ALTER TABLE manifest_state ADD COLUMN retag_done INTEGER;
       ALTER TABLE manifest_state ADD COLUMN retag_total INTEGER;
       ALTER TABLE manifest_state ADD COLUMN retag_target_version INTEGER;
       ALTER TABLE manifest_state ADD COLUMN retag_failed INTEGER;`,
    ]);
  }

  /**
   * This object's node: the one its name names (node:{org}:{node}), stored on first use. Any
   * other is refused, so a caller can't bind a fresh object to the wrong node either.
   */
  #identity(orgId: string, nodeId: string): Identity | null {
    const name = this.ctx.id.name;
    if (name !== undefined && name !== `node:${orgId}:${nodeId}`) return null;
    const row = this.sql.exec<Identity>("SELECT org_id, node_id FROM identity").toArray()[0];
    if (row === undefined) {
      this.sql.exec("INSERT INTO identity (one, org_id, node_id) VALUES (1, ?, ?)", orgId, nodeId);
      return { org_id: orgId, node_id: nodeId };
    }
    return row.org_id === orgId && row.node_id === nodeId ? row : null;
  }

  // --- The node's socket -----------------------------------------------------------------

  /** A connect from the node: the control Worker's entry names it by the ids in its token. */
  override async fetch(request: Request): Promise<Response> {
    const orgId = request.headers.get("X-Swarm-Org") ?? "";
    const nodeId = request.headers.get("X-Swarm-Node") ?? "";
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") return new Response(null, { status: 426 });
    // P7: an admin's browser watching the node's log (WS /relay/nodes/{node}/logs), authorized by OrgDO.
    if (request.headers.get("X-Swarm-Watch") === "1") return this.#watch(orgId, nodeId);
    if (this.#identity(orgId, nodeId) === null) {
      log("node_wrong_object", { org_id: orgId, node_id: nodeId });
      return new Response(null, { status: 403 });
    }
    const token = request.headers.get("Sec-WebSocket-Protocol")?.split(",")[0]?.trim() ?? "";
    const refused = await this.#admit(orgId, nodeId, token);
    if (refused !== null) {
      log("node_refused", { org_id: orgId, node_id: nodeId, status: refused.status, reason: refused.reason });
      return refused.status === CLOCK_SKEW_STATUS
        ? Response.json(refused.body, { status: refused.status })
        : new Response(null, { status: refused.status });
    }

    // A reconnect (or a second copy of the app) replaces the socket before it.
    for (const old of this.#nodeSockets()) old.close(1000, "Superseded by a newer connection");
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server, [NODE_TAG]);
    this.sql.exec("DELETE FROM in_flight");
    // The connect sequence: the node's identity and floor, then its rules' version, which it
    // pulls if newer than what it has.
    if (this.config !== null) server.send(JSON.stringify(this.config));
    // Then the workspace's routing key, on which the node sends node_profile v3; without it
    // (the key root unreachable) it sends v2 as before, and routing loses only its filters.
    await this.#sendRoutingKey(orgId, nodeId, [server]);
    const version = this.sql.exec<{ version: number }>("SELECT version FROM manifest_state").toArray()[0]?.version ?? 0;
    server.send(JSON.stringify({ type: "manifest_version", v: 2, version }));
    // P5: grants go only to connected nodes, and OrgDO learns which from here.
    this.ctx.waitUntil(this.env.ORG.getByName(`org:${orgId}`).presence(orgId, nodeId, true, Date.now()));
    log("node_connected", { org_id: orgId, node_id: nodeId });
    return new Response(null, { status: 101, webSocket: client, headers: { "Sec-WebSocket-Protocol": token } });
  }

  /**
   * The `routing_key` frame to `sockets`: the key OrgDO holds for this org, if this node may
   * have it. The key passes through this object's memory only: never stored, never logged.
   */
  async #sendRoutingKey(orgId: string, nodeId: string, sockets: readonly WebSocket[]): Promise<void> {
    let key;
    try {
      key = await this.env.ORG.getByName(`org:${orgId}`).routingKey(orgId, nodeId);
    } catch (err) {
      log("routing_key_unavailable", { org_id: orgId, node_id: nodeId, error_type: err instanceof Error ? err.name : typeof err });
      return;
    }
    if (key === null) return;
    const frame = JSON.stringify(nodeRoutingV3.RoutingKeySchema.parse({ v: 2, type: "routing_key", key_id: key.keyId, key: key.key, profile_version: PROFILE_VERSION }));
    for (const ws of sockets) {
      try {
        ws.send(frame);
      } catch {
        // A socket can die before its close reaches this object: it gets the key on its next connect.
      }
    }
  }

  #nodeSockets(): WebSocket[] {
    return this.ctx.getWebSockets(NODE_TAG);
  }

  /** Tell the node its rules' version (it pulls if it has an older one): whether a socket took it. */
  #pushVersion(version: number): boolean {
    let sent = false;
    for (const ws of this.#nodeSockets()) {
      try {
        ws.send(JSON.stringify({ type: "manifest_version", v: 2, version }));
        sent = true;
      } catch {
        // A socket can die before its close reaches this object: it is not connected.
      }
    }
    return sent;
  }

  /**
   * A watcher of the node's log: told the node is offline and closed if it is, else kept,
   * hibernated, until it leaves. The node streams log_line frames while anyone watches: it is
   * sent watch_start on the first watcher and watch_stop when the last leaves (relay_broker's
   * add_log_watcher).
   */
  #watch(orgId: string, nodeId: string): Response {
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    if (this.#identity(orgId, nodeId) === null) return new Response(null, { status: 403 });
    const [node] = this.#nodeSockets();
    if (node === undefined) {
      server.accept();
      server.send(JSON.stringify({ type: "error", code: "node_offline", message: "That node is not connected right now." }));
      server.close(1000, "Node offline");
      return new Response(null, { status: 101, webSocket: client });
    }
    const first = this.ctx.getWebSockets(WATCH_TAG).length === 0;
    this.ctx.acceptWebSocket(server, [WATCH_TAG]);
    if (first) node.send(JSON.stringify({ type: "watch_start" }));
    return new Response(null, { status: 101, webSocket: client });
  }

  async #watcherGone(ws: WebSocket): Promise<void> {
    if (this.ctx.getWebSockets(WATCH_TAG).some((other) => other !== ws)) return;
    for (const node of this.#nodeSockets()) node.send(JSON.stringify({ type: "watch_stop" }));
    await Promise.resolve();
  }

  /** The node's registration in OrgDO: its key, its name and its config; null if it may not connect. */
  async #lookup(orgId: string, nodeId: string): Promise<{ nodeName: string; devicePublicKey: string; config: { floor: string; issuer: string } } | null> {
    return this.env.ORG.getByName(`org:${orgId}`).nodeKey(orgId, nodeId);
  }

  /** Whether `token` lets this node connect now: its key, its liveness, and a jti not seen before. */
  async #admit(orgId: string, nodeId: string, token: string): Promise<Refusal | null> {
    const found = await this.#lookup(orgId, nodeId);
    if (found === null) return { status: 403, reason: "not allowed" };
    let claims;
    try {
      claims = await verifyConnect(token, { publicKey: await importPublicKey(found.devicePublicKey), nodeId, orgId });
    } catch (err) {
      if (err instanceof ClockSkewError) {
        const body = clockSkewRefusal(err.skewSeconds, Math.floor(Date.now() / 1000));
        return { status: CLOCK_SKEW_STATUS, reason: "clock skew", body };
      }
      if (err instanceof ConnectError) return { status: 403, reason: "invalid token" };
      throw err;
    }
    const now = Math.floor(Date.now() / 1000);
    this.sql.exec("DELETE FROM seen_jti WHERE until <= ?", now);
    if (this.sql.exec("SELECT 1 FROM seen_jti WHERE jti = ?", claims.jti).toArray().length > 0) {
      return { status: 403, reason: "token used twice" };
    }
    // The same window ReplayCache keeps, in storage so it survives hibernation and eviction.
    const until = claims.exp + CONNECT_LEEWAY_SECONDS;
    this.sql.exec("INSERT INTO seen_jti (jti, until) VALUES (?, ?)", claims.jti, until);
    this.config = { type: "node_config", v: 2, node_id: nodeId, org_id: orgId, floor: found.config.floor, issuer: found.config.issuer };
    return null;
  }

  /**
   * A call from the node over HTTP (its rules, its Drive files, the app's check of its
   * registration): `token` signed by its device key for the API audience, once. Its name,
   * or why not. No bearer token stands in for it any more (P7, plan §7).
   */
  async verifyApi(orgId: string, nodeId: string, token: string): Promise<{ ok: true; nodeName: string } | { ok: false; status: number; body?: unknown }> {
    if (this.#identity(orgId, nodeId) === null) return { ok: false, status: 403 };
    const found = await this.#lookup(orgId, nodeId);
    if (found === null) return { ok: false, status: 403 };
    let claims;
    try {
      claims = await verifyConnect(token, { audience: NODE_API_AUDIENCE, publicKey: await importPublicKey(found.devicePublicKey), nodeId, orgId });
    } catch (err) {
      if (err instanceof ClockSkewError) return { ok: false, status: CLOCK_SKEW_STATUS, body: clockSkewRefusal(err.skewSeconds, Math.floor(Date.now() / 1000)) };
      if (err instanceof ConnectError) return { ok: false, status: 403 };
      throw err;
    }
    const now = Math.floor(Date.now() / 1000);
    this.sql.exec("DELETE FROM seen_jti WHERE until <= ?", now);
    if (this.sql.exec("INSERT INTO seen_jti (jti, until) VALUES (?, ?) ON CONFLICT DO NOTHING RETURNING 1", claims.jti, claims.exp + CONNECT_LEEWAY_SECONDS).toArray().length === 0) {
      return { ok: false, status: 403 };
    }
    return { ok: true, nodeName: found.nodeName };
  }

  override webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): void {
    // A watcher's socket is one-way: whatever it sends is ignored.
    if (typeof message !== "string" || this.ctx.getTags(ws).includes(WATCH_TAG)) return;
    const frame = json(message);
    if (frame === null) return;
    switch (frame["type"]) {
      case "ping":
        // Spelled differently from the auto-response; the server tracks presence by attachment.
        ws.send(PONG);
        return;
      case "log_line":
        // A line of the node's log, sent while someone watches: to every watcher.
        for (const watcher of this.ctx.getWebSockets(WATCH_TAG)) watcher.send(message);
        return;
      case "node_stats": {
        const parsed = nodeProtocolV2.NodeStatsSchema.safeParse(frame);
        if (parsed.success) {
          this.#keep("stats", NODE_STATS, parsed.data);
        }
        return;
      }
      case "node_profile": {
        // v3 (centroids with sizes, keyed filters) from a node this cloud sent a routing_key;
        // v2 from every other. Bounded by the contract's caps either way, and kept as sent.
        const parsed = frame["v"] === 3 ? nodeRoutingV3.NodeProfileV3Schema.safeParse(frame) : nodeProtocolV2.NodeProfileSchema.safeParse(frame);
        if (parsed.success) {
          this.#keep("profile", NODE_PROFILE, parsed.data);
        } else {
          log("node_profile_refused", { v: typeof frame["v"] === "number" ? frame["v"] : -1 });
        }
        return;
      }
      case "retrieve_response": {
        const answer = this.#recheck(frame);
        if (answer === null) return;
        this.#waiting.get(typeof answer["request_id"] === "string" ? answer["request_id"] : "")?.({ ok: true, json: JSON.stringify(answer) });
        return;
      }
      default:
        // Nothing else a node sends is for anyone: logged by type, never by content.
        log("node_frame_ignored", { type: typeof frame["type"] === "string" ? frame["type"].slice(0, 40) : typeof frame["type"] });
    }
  }

  /**
   * A retrieval's answer, with every result above its grant's level dropped; null if this
   * object sent no such retrieval (late, or not one it was asked for).
   */
  #recheck(frame: Record<string, unknown>): Record<string, unknown> | null {
    const requestId = typeof frame["request_id"] === "string" ? frame["request_id"] : "";
    const row = this.sql.exec<{ level: string }>("SELECT level FROM in_flight WHERE request_id = ?", requestId).toArray()[0];
    if (row === undefined) return null;
    this.sql.exec("DELETE FROM in_flight WHERE request_id = ?", requestId);
    const parsed = nodeProtocolV2.NodeToServerSchema.safeParse(frame);
    // Unreadable: QueryDO's parse refuses it, as a malformed answer.
    if (!parsed.success) return frame;
    const allowed = clearanceScore(parseClearance(row.level));
    const results = parsed.data.results.filter((chunk) => clearanceScore(chunk.level) <= allowed);
    if (results.length !== parsed.data.results.length) {
      log("node_result_above_level", { count: parsed.data.results.length - results.length });
    }
    return { ...parsed.data, results };
  }

  /** The frame, kept here and on its way to the router in one transaction: a raised level can't get lost between. */
  #keep(table: "stats" | "profile", kind: string, frame: nodeProtocolV2.NodeStats | nodeProtocolV2.NodeProfile | nodeRoutingV3.NodeProfileV3): void {
    const identity = this.sql.exec<Identity>("SELECT org_id, node_id FROM identity").toArray()[0];
    if (identity === undefined) return;
    this.ctx.storage.transactionSync(() => {
      this.sql.exec(
        `INSERT INTO ${table} (one, frame, at) VALUES (1, ?, ?) ON CONFLICT (one) DO UPDATE SET frame = excluded.frame, at = excluded.at`,
        JSON.stringify(frame), Date.now(),
      );
      new Outbox(this.sql, `node:${identity.org_id}:${identity.node_id}`)
        .enqueue(`router:${identity.org_id}`, kind, { nodeId: identity.node_id, frame });
    });
    void this.ctx.storage.setAlarm(Date.now());
  }

  /** Only the outbox wakes this object: to the router, in order, retried with a backoff. */
  override async alarm(): Promise<void> {
    try {
      await this.#alarm();
    } catch (err) {
      await report(targetOf(this.env, "control"), err, { where: "node_alarm" });
      throw err;
    }
  }

  async #alarm(): Promise<void> {
    const identity = this.sql.exec<Identity>("SELECT org_id, node_id FROM identity").toArray()[0];
    if (identity === undefined) return;
    const outbox = new Outbox(this.sql, `node:${identity.org_id}:${identity.node_id}`);
    await outbox.drain((target, effect) => this.env.ROUTER.getByName(target).apply(identity.org_id, effect));
    const due = outbox.nextDue();
    if (due !== null) await this.ctx.storage.setAlarm(due);
  }

  override async webSocketClose(ws: WebSocket, code: number, _reason: string, wasClean: boolean): Promise<void> {
    await this.#closed(ws, code, wasClean);
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    await this.#closed(ws, 1006, false);
  }

  async #closed(ws: WebSocket, code: number, wasClean: boolean): Promise<void> {
    // A socket replaced by a newer one leaves the node connected.
    if (this.ctx.getTags(ws).includes(WATCH_TAG)) {
      await this.#watcherGone(ws);
      return;
    }
    if (this.#nodeSockets().some((other) => other !== ws)) return;
    this.sql.exec("DELETE FROM in_flight");
    for (const waiting of this.#waiting.values()) waiting({ ok: false, error: "node_offline" });
    this.#waiting.clear();
    const identity = this.sql.exec<Identity>("SELECT org_id, node_id FROM identity").toArray()[0];
    if (identity === undefined) return;
    log("node_disconnected", { org_id: identity.org_id, node_id: identity.node_id, code, was_clean: wasClean });
    // Nobody sent a close: nothing else records that the link was cut.
    if (!wasClean) this.ctx.waitUntil(alert(targetOf(this.env, "control"), "node_socket_unclean", { code, org_id: identity.org_id, node_id: identity.node_id }));
    await this.env.ORG.getByName(`org:${identity.org_id}`).presence(identity.org_id, identity.node_id, false, Date.now());
  }

  /**
   * One retrieval from a QueryDO (P5): sent to the node with its grant, answered with the
   * node's frame once it comes, every result above the grant's level dropped. A node that
   * isn't connected, is at its cap, or doesn't answer within `timeoutMs` gets no frame.
   * The grant is QueryDO's to have checked against its question; the node verifies it.
   */
  async retrieve(orgId: string, nodeId: string, r: NodeRetrieval): Promise<NodeRetrievalResult> {
    if (this.#identity(orgId, nodeId) === null) throw new Error("not this node");
    const parsed = nodeProtocolV2.AlignerRetrieveSchema.safeParse({ type: "retrieve", v: 2, request_id: r.requestId, grant: r.grant, payload: r.payload });
    if (!parsed.success) throw new RangeError("not a retrieval");
    const [ws] = this.#nodeSockets();
    if (ws === undefined) return { ok: false, error: "node_offline" };
    const now = Math.floor(Date.now() / 1000);
    this.sql.exec("DELETE FROM in_flight WHERE until <= ?", now);
    const outstanding = this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM in_flight").one().n;
    if (outstanding >= MAX_IN_FLIGHT) return { ok: false, error: "backpressure" };
    if (this.#waiting.has(r.requestId)) throw new RangeError("a retrieval with this id is in flight");
    this.sql.exec(
      "INSERT OR REPLACE INTO in_flight (request_id, level, until) VALUES (?, ?, ?)",
      r.requestId, grantLevel(r.grant), now + IN_FLIGHT_SECONDS,
    );
    let timer: ReturnType<typeof setTimeout> | undefined;
    const answered = new Promise<NodeRetrievalResult>((resolve) => {
      this.#waiting.set(r.requestId, resolve);
      timer = setTimeout(() => { resolve({ ok: false, error: "deadline_exceeded" }); }, Math.max(0, Math.min(r.timeoutMs, IN_FLIGHT_SECONDS * 1000)));
    });
    try {
      // A socket can die before its close reaches this object. Inside the try, so the id is freed.
      try {
        ws.send(JSON.stringify(parsed.data));
      } catch {
        return { ok: false, error: "node_offline" };
      }
      return await answered;
    } finally {
      clearTimeout(timer);
      this.#waiting.delete(r.requestId);
      this.sql.exec("DELETE FROM in_flight WHERE request_id = ?", r.requestId);
    }
  }

  /** A frame for the node now (full_restart, deregister): whether it was connected to take it. */
  command(orgId: string, nodeId: string, frame: Record<string, unknown>): boolean {
    if (this.#identity(orgId, nodeId) === null) return false;
    const [ws] = this.#nodeSockets();
    if (ws === undefined) return false;
    ws.send(JSON.stringify(frame));
    return true;
  }

  /**
   * The node's classification rules (P4.8), under keys OrgDO hands over for this call. A
   * change that moves the manifest version tells a connected node, which then pulls. The
   * answer is JSON text: the server's shape, too deep for an RPC type.
   */
  async rules(orgId: string, nodeId: string, keys: PathKeys, op: RulesOp): Promise<string> {
    if (this.#identity(orgId, nodeId) === null) throw new Error("not this node");
    const rules = new NodeRules(this.ctx.storage, orgId, nodeId, keys);
    const before = rules.version();
    switch (op.op) {
      case "list": return JSON.stringify(await rules.list());
      case "version": return JSON.stringify({ version: before });
      case "history": return JSON.stringify(await rules.history(op.path, op.limit));
      case "unmatched": return JSON.stringify({ stored: await rules.recordStatus(op.version, op.unmatched, op.retag) });
      // Apply now: the version again, which the node pulls if it is behind.
      case "push": return JSON.stringify({ pushed: this.#pushVersion(before) });
      // A stale `expected` version changed nothing: answer with the rules as they stand.
      case "replace":
        if (!(await rules.replace(op.entries, op.actor, op.expected))) return JSON.stringify({ stale: await rules.list() });
        break;
      case "upsert":
        if (!(await rules.upsert(op.entry, op.remove, op.actor, op.expected))) return JSON.stringify({ stale: await rules.list() });
        break;
    }
    const after = rules.version();
    if (after !== before) this.#pushVersion(after);
    return JSON.stringify(await rules.list());
  }

  /** How many of the node's rules are at `level` (a position may not go while any are). */
  rulesAt(orgId: string, nodeId: string, level: string): number {
    if (this.#identity(orgId, nodeId) === null) return 0;
    return this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM classifications WHERE level = ?", level).one().n;
  }

  /** The node, or its owner's account, was purged (P7.4): its socket closes, and everything here goes. */
  async purge(orgId: string, nodeId: string): Promise<void> {
    if (this.#identity(orgId, nodeId) === null) return;
    for (const ws of this.ctx.getWebSockets()) ws.close(4003, "Node removed");
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
    log("node_purged", { org_id: orgId, node_id: nodeId });
    this.#migrate();
  }

  /** Close the node's socket, e.g. with 4003 when its access was revoked (and any watchers'). */
  close(orgId: string, nodeId: string, code: number, reason: string): void {
    if (this.#identity(orgId, nodeId) === null) return;
    for (const ws of this.ctx.getWebSockets()) ws.close(code, reason);
  }

  // --- From the org's OrgDO, through its outbox (P4.4) -------------------------------------

  /**
   * Apply one effect from this org's OrgDO, once: a redelivery is acknowledged and ignored.
   * Throws for an effect it does not know, so the outbox retries it and, in the end, alerts.
   *
   * - `node_config` {epoch, floor, issuer}: the node's identity and floor, sent to the node
   *   now if it is connected; one older than the epoch already applied is ignored.
   * - `revoke`: the node was removed; its socket closes with 4003 and the aligner exits 77.
   * - `routing_key` {key_id}: the workspace's routing key rotated; the connected node is sent
   *   the current one (fetched from OrgDO, never carried in the effect) and rebuilds its filters.
   */
  async apply(orgId: string, nodeId: string, effect: Effect): Promise<void> {
    if (this.#identity(orgId, nodeId) === null || effect.source !== `org:${orgId}`) {
      throw new Error("not this node's org");
    }
    if (effect.kind === ROUTING_KEY_EFFECT) {
      // Idempotent: a redelivery sends the current key again, which the node takes as a no-op
      // if it already has it. Not connected: it gets the key on its next connect.
      const sockets = this.#nodeSockets();
      if (sockets.length > 0) await this.#sendRoutingKey(orgId, nodeId, sockets);
      return;
    }
    if (effect.kind !== "node_config" && effect.kind !== "revoke") throw new Error(`unknown effect: ${effect.kind}`);
    this.ctx.storage.transactionSync(() => {
      if (!firstDelivery(this.sql, effect)) return;
      if (effect.kind === "revoke") {
        for (const ws of this.ctx.getWebSockets()) ws.close(4003, "Node removed");
        // Content-derived, and of no use to anyone now: the node sends them again if it ever returns.
        this.sql.exec("DELETE FROM profile");
        this.sql.exec("DELETE FROM stats");
        log("node_revoked", { org_id: orgId, node_id: nodeId });
        return;
      }
      const epoch = typeof effect.payload["epoch"] === "number" ? effect.payload["epoch"] : -1;
      const applied = this.sql.exec<{ epoch: number }>("SELECT epoch FROM config").toArray()[0]?.epoch ?? -1;
      if (epoch < applied) return;
      const frame = nodeProtocolV2.NodeConfigSchema.parse({
        type: "node_config", v: 2, node_id: nodeId, org_id: orgId, floor: effect.payload["floor"], issuer: effect.payload["issuer"],
      });
      this.sql.exec(
        "INSERT INTO config (one, epoch, frame) VALUES (1, ?, ?) ON CONFLICT (one) DO UPDATE SET epoch = excluded.epoch, frame = excluded.frame",
        epoch, JSON.stringify(frame),
      );
      for (const ws of this.#nodeSockets()) ws.send(JSON.stringify(frame));
    });
  }

  /** The node's latest node_stats, or null if it sent none (or its owner turned them off). */
  stats(orgId: string, nodeId: string): nodeProtocolV2.NodeStats | null {
    if (this.#identity(orgId, nodeId) === null) return null;
    const row = this.sql.exec<{ frame: string }>("SELECT frame FROM stats").toArray()[0];
    return row === undefined ? null : nodeProtocolV2.NodeStatsSchema.parse(JSON.parse(row.frame));
  }

  /** Whether the node's socket is up (OrgDO.seedPresence). */
  connected(orgId: string, nodeId: string): boolean {
    if (this.#identity(orgId, nodeId) === null) return false;
    return this.#nodeSockets().length > 0;
  }

  /** Retrievals outstanding (for tests and the load harness). */
  inFlight(orgId: string, nodeId: string): number {
    if (this.#identity(orgId, nodeId) === null) return 0;
    return this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM in_flight").one().n;
  }
}
