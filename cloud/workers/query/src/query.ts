// QueryDO (RFC 0001 §6, implementation plan P5.2, P6.1): one question, `query:{org}:{sid}`.
//
// UserDO starts it with everything the question may use: the grants OrgDO minted (one per
// node, at that node's level), the earlier turns, the deadline. It decides nothing about
// access: a node it holds no grant for can't be retrieved from, whatever the pipeline asks.
//
// The pipeline is @swarm/context's, run here (P6.1; until then it was the Python orchestrator's,
// over one relay-v2 link per question). Each retrieval goes to its node's NodeDO with the very
// grant minted for it, and of each answer this keeps only what the grant allows; every model
// call goes to the GPU pool behind the Tunnel, under the content ceiling when an endpoint is
// external. The stream goes to UserDO, coalesced every 50 ms. Frames are kept, in memory only,
// so a browser that lost its socket can resume; when the question ends they go with the
// object (deleteAll).
//
// The alarm beats every 20 s while the question runs, so the object is never idle long enough
// to be evicted mid-answer, and its last beat is the deadline: it ends the question even if a
// stage hangs. An end UserDO could not take (control deploying) is retried for a minute, then
// dropped: UserDO's own watchdog ends the question there.

import { alert, report, targetOf } from "@swarm/telemetry";
import {
  clearanceScore, HARD_CEILING_MS, IDLE_GRACE_MS, MAX_RESULTS_PER_NODE, nodeProtocolV2, parseClearance, type QueryEnd, type QueryFrame, type QueryNode, type QueryStart,
  relayProtocolV2, type NodeRetrievalResult, type RouteAnswer, type RouteAsk, type RouteOutcome, type RoutingMode, type UserQueryRpc,
} from "@swarm/contracts";
import {
  type Answered, Cancelled, citedPerNode, contentCeiling, type ContextOptions, contextOptions, endpoints, LLMClient, misconfigured, QueryPipeline, type RetrieveAnswer, ServerTokens, Session,
  SessionFailure, type SessionNode, type Transport,
} from "@swarm/context";
import { DurableObject } from "cloudflare:workers";
import type { AdmissionRpc } from "./admission.ts";

type ErrorCode = relayProtocolV2.ErrorCode;

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** How long past its deadline a question waits for its own stage timeouts to report. */
export const DEADLINE_GRACE_MS = 5_000;
/** How often the alarm beats while a question runs: well inside a Durable Object's idle eviction. */
export const HEARTBEAT_MS = 20_000;
/** The longest one node may take to answer one retrieval (the server's RETRIEVE_TIMEOUT_SECONDS). */
export const RETRIEVE_TIMEOUT_MS = 30_000;
/** A streaming question's deadline is renewed at most this often. */
export const EXTEND_EVERY_MS = 2_000;
/** Token frames are batched this long before they go to UserDO (RFC 0001 §6: 20 Hz). */
export const COALESCE_MS = 50;
/** A question producing more frames than this is too much for one browser: it ends with backpressure. */
export const MAX_FRAMES = 20_000;
/** A merged token frame stops growing at this size. */
const MAX_MERGED_CHARS = 16_000;
/** How long an end UserDO refused is offered again, and how often. */
const FINISH_RETRY_MS = [1_000, 2_000, 4_000, 8_000, 15_000, 30_000];

/** The longest a question waits to be embedded for routing: past it, it is asked of every node. */
const ROUTE_TIMEOUT_MS = 4_000;
/** A node that answers later than this was late, for the router's latency signal. */
const SOFT_DEADLINE_MS = 5_000;
/** How long a node that just went offline gets to reconnect, once per question: an aligner takes 1 to 3 s. */
export const RECONNECT_WAIT_MS = 3_000;

type Identity = { org_id: string; user_id: string; sid: string; deadline_at: number };

/** RouterDO's side, in the control script. */
interface Router {
  mode(orgId: string): Promise<RoutingMode>;
  pendingDescriptions(orgId: string): Promise<{ owner: string; text: string }[]>;
  saveDescriptions(orgId: string, embedded: { owner: string; text: string; vector: number[] }[]): Promise<void>;
  route(orgId: string, prompt: string, ask: RouteAsk): Promise<RouteAnswer>;
  outcome(orgId: string, outcome: RouteOutcome): Promise<void>;
}

/** The question while it runs: in memory only, never stored. */
interface Running {
  readonly q: QueryStart;
  readonly nodes: ReadonlyMap<string, QueryNode>;
  /** The deadline; from the first answer token it moves to the last token plus IDLE_GRACE_MS (extend()), never past `ceilingAt`. */
  deadlineAt: number;
  /** The most the question may live, whatever it streams: HARD_CEILING_MS after it started. */
  readonly ceilingAt: number;
  /** When the deadline was last moved by a token (0: no token yet). */
  extendedAt: number;
  /** Aborted to stop the pipeline: a cancel, the deadline, or the end. */
  readonly stop: AbortController;
  /** The GPU backend's AdmissionDO, which holds this question's slot (P6.6). */
  readonly admission: AdmissionRpc;
  frames: QueryFrame[];
  /** Frames not yet given to UserDO. */
  unsent: QueryFrame[];
  flushTimer: ReturnType<typeof setTimeout> | null;
  pushing: Promise<void>;
  ended: boolean;
  /** Each node asked: whether all it was asked came back in time. */
  readonly timing: Map<string, boolean>;
  /** Nodes already waited for: an offline node delays a question once, not on every retrieval. */
  readonly reconnecting: Set<string>;
  /** Retrievals a node did not answer: the answer lacks them, however well it reads. */
  refused: number;
  /** Per node, the match states of its ok search answers: only kept in memory, never the question's text. */
  readonly searched: Map<string, string[]>;
}

function log(event: string, fields: Record<string, string | number | boolean> = {}): void {
  console.log(JSON.stringify({ event, ...fields }));
}

function json(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

function positive(value: string | undefined, fallback: number): number {
  const n = Number(value);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

/** LLM_TEMPERATURE: empty for the server's own default, else 0 to 2. Anything else is thrown. */
function sampling(value: string | undefined): number | null {
  if (value === undefined || value.trim() === "") return null;
  const n = Number(value);
  if (!Number.isFinite(n) || n < 0 || n > 2) throw new RangeError(`LLM_TEMPERATURE: ${value}`);
  return n;
}

/** How many of the router's top-ranked nodes route_measured lists; the rank of every cited node is logged besides. */
const RANKING_LOGGED = 16;

export class QueryDO extends DurableObject<Env> {
  #run: Running | null = null;
  /** Once a question has ended here, it stays ended for this object's life. */
  #ended = false;

  /** The one table, made again after deleteAll() took it. */
  #table(): SqlStorage {
    const sql = this.ctx.storage.sql;
    sql.exec(
      "CREATE TABLE IF NOT EXISTS identity (one INTEGER PRIMARY KEY CHECK (one = 1), org_id TEXT NOT NULL, user_id TEXT NOT NULL, sid TEXT NOT NULL, deadline_at INTEGER NOT NULL)",
    );
    return sql;
  }

  /** Whether this object's name is the question's, so a call naming another is refused. */
  #named(orgId: string, sid: string): boolean {
    const name = this.ctx.id.name;
    return name === undefined || name === `query:${orgId}:${sid}`;
  }

  /** The question's identity; reading it makes no table, so an ended question leaves storage empty. */
  #identity(): Identity | undefined {
    const sql = this.ctx.storage.sql;
    if (sql.exec("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'identity'").toArray().length === 0) return undefined;
    return sql.exec<Identity>("SELECT org_id, user_id, sid, deadline_at FROM identity").toArray()[0];
  }

  /** This question, if it is `orgId`'s `sid` asked by `userId`. */
  #mine(orgId: string, userId: string, sid: string): Identity | null {
    if (!this.#named(orgId, sid)) return null;
    const id = this.#identity();
    return id !== undefined && id.org_id === orgId && id.user_id === userId && id.sid === sid ? id : null;
  }

  #user(q: { orgId: string; userId: string }): UserQueryRpc {
    return this.env.USER.getByName(`user:${q.orgId}:${q.userId}`) as unknown as UserQueryRpc;
  }

  // --- RPC (UserDO only) -------------------------------------------------------------------

  /** Start the question, once. Null when it runs; an error code when it could not start. */
  async start(q: QueryStart): Promise<ErrorCode | null> {
    if (!UUID.test(q.orgId) || !UUID.test(q.userId) || !UUID.test(q.sid)) throw new RangeError("not a canonical id");
    if (!this.#named(q.orgId, q.sid)) throw new Error("not this question");
    if (this.#identity() !== undefined || this.#ended) throw new Error("this question has started already");
    const llmEndpoints = endpoints(this.env);
    let context: ContextOptions;
    let temperature: number | null;
    try {
      context = contextOptions(this.env);
      temperature = sampling(this.env.LLM_TEMPERATURE);
    } catch (err) {
      log("query_context_misconfigured", { reason: err instanceof Error ? err.message : "unknown" });
      await this.#cleanUp();
      return "llm_unavailable";
    }
    const wrong = misconfigured(llmEndpoints);
    if (wrong !== null) {
      log("query_llm_misconfigured", { reason: wrong });
      await this.#cleanUp();
      return "llm_unavailable";
    }
    const startedAt = Date.now();
    const deadlineAt = startedAt + q.deadlineMs;
    this.#table().exec(
      "INSERT INTO identity (one, org_id, user_id, sid, deadline_at) VALUES (1, ?, ?, ?, ?)", q.orgId, q.userId, q.sid, deadlineAt,
    );
    await this.#beat(deadlineAt);
    const run: Running = {
      q, nodes: new Map(q.nodes.map((n) => [n.nodeId, n])), deadlineAt, ceilingAt: startedAt + HARD_CEILING_MS, extendedAt: 0, stop: new AbortController(),
      admission: this.env.ADMISSION.getByName(`admission:${new URL(llmEndpoints.synthesis.url).host}`),
      frames: [], unsent: [], flushTimer: null, pushing: Promise.resolve(), ended: false, timing: new Map(), reconnecting: new Set(), refused: 0, searched: new Map(),
    };
    this.#run = run;

    const llm = new LLMClient(llmEndpoints, {
      timeoutMs: positive(this.env.LLM_TIMEOUT_SECONDS, 60) * 1000,
      access: this.env.LLM_ACCESS_CLIENT_ID && this.env.LLM_ACCESS_CLIENT_SECRET
        ? { clientId: this.env.LLM_ACCESS_CLIENT_ID, clientSecret: this.env.LLM_ACCESS_CLIENT_SECRET } : null,
      temperature,
    });
    const pipeline = new QueryPipeline(llm, new ServerTokens(llm), {
      contextTokens: positive(this.env.LLM_CONTEXT_TOKENS, 0) | 0,
      answerTokens: positive(this.env.ANSWER_RESERVE_TOKENS, 0) | 0, // 0: a share of the context, per question (budgets.ts)
      retrieveTimeoutMs: RETRIEVE_TIMEOUT_MS,
    }, context);
    const open = (nodes: readonly QueryNode[]) => new Session({
      sessionId: q.sid, orgId: q.orgId, prompt: q.prompt, mode: q.mode, turns: q.turns,
      nodes: nodes.map((n): SessionNode => ({ nodeId: n.nodeId, name: n.name })), deadlineMs: q.deadlineMs,
      ceiling: contentCeiling(llmEndpoints, this.env.EXTERNAL_MAX_LEVEL), signal: run.stop.signal,
    }, this.#transport(run));
    log("query_started", { org_id: q.orgId, sid: q.sid, nodes: q.nodes.length });
    this.ctx.waitUntil(this.#answer(run, pipeline, llm, llmEndpoints.embed.model, open, startedAt));
    return null;
  }

  /** The browser left, or a revocation: stop and end here, silently (UserDO records it). */
  async cancel(orgId: string, userId: string, sid: string, reason: string): Promise<void> {
    if (this.#mine(orgId, userId, sid) === null) return;
    const run = this.#run;
    if (run !== null && !run.ended) {
      run.ended = true;
      run.stop.abort();
      log("query_cancelled", { sid, reason: reason.slice(0, 64) });
    }
    await this.#cleanUp();
  }

  /** Every frame after `after`, while the question runs; null once it has ended. */
  resume(orgId: string, userId: string, sid: string, after: number): QueryFrame[] | null {
    if (this.#mine(orgId, userId, sid) === null) return null;
    const run = this.#run;
    if (run === null || run.ended) return null;
    this.#flushNow(run);
    return run.frames.filter((f) => f.seq > after);
  }

  // --- The pipeline -------------------------------------------------------------------------

  async #answer(
    run: Running, pipeline: QueryPipeline, llm: LLMClient, embedModel: string, open: (nodes: readonly QueryNode[]) => Session, startedAt: number,
  ): Promise<void> {
    let end: QueryEnd;
    if (!(await this.#admitted(run))) {
      if (run.ended) return;
      log("query_not_admitted", { sid: run.q.sid });
      await this.#end(run, { kind: "failed", outcome: "timeout", code: "deadline_exceeded" });
      return;
    }
    const routed = await this.#route(run, llm, embedModel);
    const chosen = new Set(routed?.nodeIds ?? []);
    const narrowed = run.q.nodes.filter((n) => chosen.has(n.nodeId));
    // Never less than something to ask: an empty route is no route.
    const asked = narrowed.length > 0 ? narrowed : run.q.nodes;
    const session = open(asked);
    try {
      const answered = await pipeline.run(session, startedAt);
      end = this.#done(run, answered);
      if (routed !== null && end.kind === "done") this.ctx.waitUntil(this.#learn(run, routed, asked, answered));
    } catch (err) {
      if (err instanceof Cancelled || run.ended) return; // cancel() or the deadline ended it already
      if (err instanceof SessionFailure) {
        end = { kind: "failed", outcome: err.code === "deadline_exceeded" ? "timeout" : "error", code: err.code };
      } else {
        log("query_pipeline_failed", { sid: run.q.sid, error_type: err instanceof Error ? err.name : typeof err });
        this.ctx.waitUntil(report(targetOf(this.env, "query"), err, { where: "query_pipeline", org_id: run.q.orgId, sid: run.q.sid }));
        end = { kind: "failed", outcome: "error", code: "internal" };
      }
    }
    if (run.refused > 0) this.ctx.waitUntil(alert(targetOf(this.env, "query"), "query_retrievals_refused", { count: run.refused, org_id: run.q.orgId, sid: run.q.sid }));
    await this.#end(run, end);
  }

  /**
   * Which nodes to ask, or null for all of them. Fails open at every step, inside
   * ROUTE_TIMEOUT_MS: access is already decided, so losing the router costs only fan-out.
   */
  async #route(run: Running, llm: LLMClient, model: string): Promise<RouteAnswer | null> {
    const { q } = run;
    try {
      const router = this.#router(q.orgId);
      if ((await router.mode(q.orgId)) === "off") return null;
      const pending = await router.pendingDescriptions(q.orgId);
      let question: number[] | null = null;
      if (llm.enabled("embed")) {
        try {
          const signal = AbortSignal.any([run.stop.signal, AbortSignal.timeout(ROUTE_TIMEOUT_MS)]);
          const [asked, ...described] = await llm.embed([q.prompt, ...pending.map((p) => p.text)], signal);
          question = asked ?? null;
          await router.saveDescriptions(q.orgId, pending.flatMap((p, i) => {
            const vector = described[i];
            return vector === undefined ? [] : [{ ...p, vector }];
          }));
        } catch (err) {
          log("query_route_unembedded", { sid: q.sid, error_type: err instanceof Error ? err.name : typeof err });
        }
      }
      const answer = await router.route(q.orgId, q.prompt, {
        model, question, nodes: q.nodes.map((n) => ({ nodeId: n.nodeId, level: n.level })), teams: q.teams, mentionsSource: false, fileTypes: [],
      });
      log("query_routed", { sid: q.sid, eligible: q.nodes.length, asked: answer.nodeIds.length, chosen: answer.chosen.join(",") });
      return answer;
    } catch (err) {
      log("query_route_failed", { sid: q.sid, error_type: err instanceof Error ? err.name : typeof err });
      return null;
    }
  }

  #router(orgId: string): Router {
    return this.env.ROUTER.getByName(`router:${orgId}`) as unknown as Router;
  }

  /** What the answer cited, for the router's evidence and its gate. Losing it loses one sample. */
  async #learn(run: Running, routed: RouteAnswer, asked: readonly QueryNode[], answered: Answered): Promise<void> {
    const cited = Object.fromEntries(Object.entries(citedPerNode(answered.answer, answered.sources)).filter(([id]) => run.nodes.has(id)));
    const seen = [...run.timing];
    const noMatch = [...run.searched].filter(([id, states]) => run.nodes.has(id) && states.every((m) => m === "no_match")).map(([id]) => id);
    // The router's own ranking: node ids and numbers only. The top of it, bounded, and the rank
    // (1 = best) of every cited node wherever it fell, so a fleet run shows where the right computer ranked.
    const ranking = routed.ranking ?? [];
    const rankOf = new Map(ranking.map(([id], i) => [id, i + 1]));
    log("route_measured", {
      sid: run.q.sid, measured: routed.measured, chosen: routed.chosen.join(","), cited: JSON.stringify(cited), no_match: JSON.stringify(noMatch), scores: JSON.stringify(answered.nodeScores),
      eligible: ranking.length, ranking: ranking.slice(0, RANKING_LOGGED).map(([id, s]) => `${id}:${String(s)}`).join(","),
      cited_rank: JSON.stringify(Object.fromEntries(Object.keys(cited).flatMap((id) => { const r = rankOf.get(id); return r === undefined ? [] : [[id, r]]; }))),
    });
    try {
      await this.#router(run.q.orgId).outcome(run.q.orgId, {
        cluster: routed.cluster, teams: run.q.teams, queried: asked.map((n) => n.nodeId), chosen: routed.chosen,
        measured: routed.measured, cited, noMatch, ...(routed.gated === undefined ? {} : { gated: routed.gated }),
        onTime: seen.filter(([, ok]) => ok).map(([id]) => id), late: seen.filter(([, ok]) => !ok).map(([id]) => id),
      });
    } catch (err) {
      log("query_outcome_lost", { sid: run.q.sid, error_type: err instanceof Error ? err.name : typeof err });
    }
  }

  /**
   * A slot on the GPU backend before any work, waiting at most until the deadline (the wait
   * counts against it, as the orchestrator's did). An AdmissionDO that failed to take the call
   * (a deploy of this script) is asked again.
   */
  async #admitted(run: Running): Promise<boolean> {
    for (let attempt = 0; !run.ended && Date.now() < run.deadlineAt; attempt++) {
      try {
        return (await run.admission.admit(run.q.orgId, run.q.sid, run.deadlineAt)) === "admitted";
      } catch (err) {
        log("query_admission_unreachable", { sid: run.q.sid, attempt, error_type: err instanceof Error ? err.name : typeof err });
        await new Promise((resolve) => setTimeout(resolve, Math.min(2_000, 100 * 2 ** attempt)));
      }
    }
    return false;
  }

  /** How the pipeline reaches the nodes and the person: through this object's checks. */
  #transport(run: Running): Transport {
    return {
      retrieve: (node, request, signal) => this.#retrieve(run, node, request, signal),
      emit: (kind, content) => this.#event(run, kind === "thinking" ? "thinking_step" : "token", content),
    };
  }

  // --- The stream to UserDO -----------------------------------------------------------------

  /** A frame for the person; false when the question has produced too many (backpressure). */
  #event(run: Running, type: QueryFrame["type"], content: string): boolean {
    if (run.ended) return true;
    const last = run.frames.at(-1);
    // A token after an unsent token is the same frame, grown: fewer RPCs, fewer browser frames.
    if (type === "token" && last !== undefined && last.type === "token" && run.unsent.at(-1) === last && last.content.length + content.length <= MAX_MERGED_CHARS) {
      const merged = { ...last, content: last.content + content };
      run.frames[run.frames.length - 1] = merged;
      run.unsent[run.unsent.length - 1] = merged;
    } else {
      if (run.frames.length >= MAX_FRAMES) return false;
      const frame = { seq: run.frames.length + 1, type, content };
      run.frames.push(frame);
      run.unsent.push(frame);
    }
    if (type === "token") this.#extend(run);
    run.flushTimer ??= setTimeout(() => { this.#flushNow(run); }, COALESCE_MS);
    return true;
  }

  /**
   * A token is the answer streaming: the deadline stops being a cap and becomes "IDLE_GRACE_MS after
   * the last token". Renewed at most every EXTEND_EVERY_MS (the grace is far longer), and never past the ceiling.
   */
  #extend(run: Running): void {
    const now = Date.now();
    if (run.extendedAt !== 0 && now - run.extendedAt < EXTEND_EVERY_MS) return;
    run.extendedAt = now;
    run.deadlineAt = Math.max(run.deadlineAt, Math.min(run.ceilingAt, now + IDLE_GRACE_MS));
  }

  /** Give UserDO what it hasn't had yet, in order. A push UserDO can't take is dropped: resume has it. */
  #flushNow(run: Running): void {
    if (run.flushTimer !== null) clearTimeout(run.flushTimer);
    run.flushTimer = null;
    if (run.unsent.length === 0) return;
    const batch = run.unsent;
    run.unsent = [];
    run.pushing = run.pushing.then(async () => {
      try {
        await this.#user(run.q).frames(run.q.orgId, run.q.userId, run.q.sid, batch);
      } catch (err) {
        log("query_push_failed", { sid: run.q.sid, error_type: err instanceof Error ? err.name : typeof err });
      }
    });
    this.ctx.waitUntil(run.pushing);
  }

  // --- Retrieval ---------------------------------------------------------------------------

  async #retrieve(run: Running, asked: SessionNode, request: relayProtocolV2.RetrieveRequest, signal: AbortSignal): Promise<RetrieveAnswer> {
    const refuse = (code: ErrorCode): RetrieveAnswer => ({ ok: false, errorCode: code, results: [], sourceNames: [], matchState: null });
    const node = run.nodes.get(asked.nodeId);
    if (node === undefined) {
      log("query_dropped", { reason: "node_outside_session", sid: run.q.sid });
      return refuse("grant_rejected");
    }
    const payload = relayProtocolV2.RetrieveRequestSchema.safeParse(request);
    if (!payload.success) {
      log("query_request_invalid", { sid: run.q.sid, mode: request.mode });
      return refuse("invalid_request");
    }
    const remaining = run.deadlineAt - Date.now();
    if (remaining <= 0 || signal.aborted) return refuse("deadline_exceeded");
    const sentAt = Date.now();
    const { requestId, answer } = await this.#ask(run, node, payload.data, Math.min(RETRIEVE_TIMEOUT_MS, remaining));
    // Any slow or failed retrieval makes the node late for this question.
    run.timing.set(node.nodeId, (run.timing.get(node.nodeId) ?? true) && answer.ok && Date.now() - sentAt <= SOFT_DEADLINE_MS);
    if (!answer.ok) {
      run.refused += 1;
      return refuse(answer.error);
    }
    const parsed = nodeProtocolV2.AlignerRetrieveResponseSchema.safeParse(json(answer.json));
    if (!parsed.success || parsed.data.request_id !== requestId) {
      log("query_node_unreadable", { sid: run.q.sid });
      return refuse("node_error");
    }
    if (!parsed.data.ok) {
      const refused = parsed.data.error === "grant_rejected" || parsed.data.error === "not_configured";
      return refuse(refused ? "grant_rejected" : "node_error");
    }
    // NodeDO dropped results above the grant's level; so does this, whatever it was handed.
    const allowed = clearanceScore(parseClearance(node.level));
    const results = parsed.data.results.filter((c) => clearanceScore(c.level) <= allowed).slice(0, MAX_RESULTS_PER_NODE);
    if (results.length !== parsed.data.results.length) log("query_result_above_level", { count: parsed.data.results.length - results.length });
    const matchState = parsed.data.match_state ?? null;
    if (payload.data.mode === "search") run.searched.set(node.nodeId, [...(run.searched.get(node.nodeId) ?? []), matchState ?? "unknown"]);
    return { ok: true, errorCode: null, results, sourceNames: parsed.data.source_names, matchState };
  }

  /**
   * The node's answer. Once more, under a new id, if NodeDO failed to take the call (a control
   * deploy) or the node was offline: its socket may be back in a moment, so the first time in
   * a question it gets that moment. Retrievals only read, so asking twice is safe.
   */
  async #ask(run: Running, node: QueryNode, payload: relayProtocolV2.RetrieveRequest, timeoutMs: number): Promise<{ requestId: string; answer: NodeRetrievalResult }> {
    const startedAt = Date.now();
    const call = async (): Promise<{ requestId: string; answer: NodeRetrievalResult }> => {
      const requestId = crypto.randomUUID();
      const stub = this.env.NODE.getByName(`node:${run.q.orgId}:${node.nodeId}`) as unknown as {
        retrieve(orgId: string, nodeId: string, r: { requestId: string; grant: string; payload: unknown; timeoutMs: number }): Promise<NodeRetrievalResult>;
      };
      return { requestId, answer: await stub.retrieve(run.q.orgId, node.nodeId, { requestId, grant: node.grant, payload, timeoutMs: timeoutMs - (Date.now() - startedAt) }) };
    };
    const failed = (err: unknown, attempt: number): void => {
      log("query_node_call_failed", { sid: run.q.sid, attempt, error_type: err instanceof Error ? err.name : typeof err, error: err instanceof Error ? err.message.slice(0, 160) : "" });
      this.ctx.waitUntil(report(targetOf(this.env, "query"), err, { where: "query_node_call", attempt, org_id: run.q.orgId, sid: run.q.sid }));
    };
    let thrown = false;
    try {
      const first = await call();
      if (first.answer.ok || first.answer.error !== "node_offline" || run.reconnecting.has(node.nodeId)) return first;
    } catch (err) {
      thrown = true;
      failed(err, 1);
    }
    if (!thrown) {
      run.reconnecting.add(node.nodeId);
      await new Promise((resolve) => setTimeout(resolve, Math.min(RECONNECT_WAIT_MS, timeoutMs)));
      if (Date.now() - startedAt >= timeoutMs) return { requestId: "", answer: { ok: false, error: "node_offline" } };
    }
    try {
      return await call();
    } catch (err) {
      failed(err, 2);
      return { requestId: "", answer: { ok: false, error: "node_offline" } };
    }
  }

  // --- The end ------------------------------------------------------------------------------

  /** Keep only what the question could have produced: its own nodes, each at or below its grant. */
  #done(run: Running, answered: Answered): QueryEnd {
    const within = (nodeId: string, level: string) => {
      const node = run.nodes.get(nodeId);
      return node !== undefined && clearanceScore(parseClearance(level)) <= clearanceScore(parseClearance(node.level));
    };
    const sources = answered.sources.filter((s) => within(s.node_id, s.level));
    if (sources.length !== answered.sources.length) log("query_dropped", { reason: "source_outside_session", sid: run.q.sid });
    const sourceLevels: Record<string, string> = {};
    for (const [nodeId, level] of Object.entries(answered.sourceLevels)) {
      const node = run.nodes.get(nodeId);
      if (node === undefined) continue;
      sourceLevels[nodeId] = clearanceScore(parseClearance(level)) <= clearanceScore(parseClearance(node.level)) ? level : node.level;
    }
    const telemetry = { ...answered.telemetry, node_ids: answered.telemetry.node_ids.filter((n) => run.nodes.has(n)) };
    return { kind: "done", answer: answered.answer, sources, sourceLevels, contextNote: answered.contextNote, telemetry };
  }

  /** End the question once: the stream's last frames, then the end, to UserDO; then nothing is left here. */
  async #end(run: Running, end: QueryEnd): Promise<void> {
    if (run.ended) return;
    run.ended = true;
    run.stop.abort();
    const started = Date.now();
    this.#flushNow(run);
    await run.pushing;
    const pushed = Date.now();
    const lastSeq = run.frames.length;
    for (let attempt = 0; ; attempt++) {
      try {
        await this.#user(run.q).finish(run.q.orgId, run.q.userId, run.q.sid, end, lastSeq);
        break;
      } catch (err) {
        const wait = FINISH_RETRY_MS[attempt];
        if (wait === undefined) {
          log("query_end_undelivered", { sid: run.q.sid, error_type: err instanceof Error ? err.name : typeof err });
          break;
        }
        await new Promise((resolve) => setTimeout(resolve, wait));
      }
    }
    log("query_ended", {
      sid: run.q.sid, kind: end.kind, ...(end.kind === "failed" ? { code: end.code } : {}), push_ms: pushed - started, finish_ms: Date.now() - pushed,
    });
    await this.#cleanUp();
  }

  async #cleanUp(): Promise<void> {
    this.#ended = true;
    const run = this.#run;
    if (run !== null) {
      run.ended = true;
      run.stop.abort();
      if (run.flushTimer !== null) clearTimeout(run.flushTimer);
      // The slot back, or the wait given up; a lost release expires with its lease.
      this.ctx.waitUntil(run.admission.release(run.q.orgId, run.q.sid).catch((err: unknown) => {
        log("query_release_failed", { sid: run.q.sid, error_type: err instanceof Error ? err.name : typeof err });
      }));
    }
    this.#run = null;
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
  }

  /** The next beat: in HEARTBEAT_MS, or the deadline's, whichever comes first. */
  async #beat(deadlineAt: number): Promise<void> {
    await this.ctx.storage.setAlarm(Math.min(Date.now() + HEARTBEAT_MS, deadlineAt + DEADLINE_GRACE_MS));
  }

  /** A beat while the question runs; at the deadline it ends now, whatever a stage is doing. Or an orphan's cleanup. */
  override async alarm(): Promise<void> {
    try {
      await this.#alarm();
    } catch (err) {
      await report(targetOf(this.env, "query"), err, { where: "query_alarm" });
      throw err;
    }
  }

  async #alarm(): Promise<void> {
    const run = this.#run;
    if (run === null || run.ended) {
      await this.#cleanUp();
      return;
    }
    if (Date.now() < run.deadlineAt + DEADLINE_GRACE_MS) {
      await this.#beat(run.deadlineAt);
      return;
    }
    log("query_deadline", { sid: run.q.sid });
    await this.#end(run, { kind: "failed", outcome: "timeout", code: "deadline_exceeded" });
  }
}
