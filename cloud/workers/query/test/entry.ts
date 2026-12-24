// The query Worker under test: QueryDO as it ships, and stand-ins for control's UserDO and
// NodeDO that keep what they were called with in their own storage.

import type { NodeRetrieval, NodeRetrievalResult, QueryEnd, QueryFrame } from "@swarm/contracts";
import { DurableObject } from "cloudflare:workers";

export { AdmissionDO } from "../src/admission.ts";
export { QueryDO } from "../src/query.ts";

export default {
  fetch(): Response {
    return new Response(null, { status: 404 });
  },
} satisfies ExportedHandler<Env>;

type Call = { kind: string; body: string };

function table(sql: SqlStorage): void {
  sql.exec("CREATE TABLE IF NOT EXISTS calls (n INTEGER PRIMARY KEY, kind TEXT NOT NULL, body TEXT NOT NULL)");
  sql.exec("CREATE TABLE IF NOT EXISTS knobs (name TEXT PRIMARY KEY, value TEXT NOT NULL)");
}

function knob(sql: SqlStorage, name: string): string | undefined {
  return sql.exec<{ value: string }>("SELECT value FROM knobs WHERE name = ?", name).toArray()[0]?.value;
}

/** UserDO's side of a question: frames and the end, recorded. `fail_finish` = n refuses the first n ends. */
export class FakeUserDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    table(ctx.storage.sql);
  }

  frames(orgId: string, userId: string, sid: string, frames: readonly QueryFrame[]): void {
    this.ctx.storage.sql.exec("INSERT INTO calls (kind, body) VALUES ('frames', ?)", JSON.stringify({ orgId, userId, sid, frames }));
  }

  finish(orgId: string, userId: string, sid: string, end: QueryEnd, lastSeq: number): void {
    const sql = this.ctx.storage.sql;
    const failing = Number(knob(sql, "fail_finish") ?? "0");
    if (failing > 0) {
      sql.exec("UPDATE knobs SET value = ? WHERE name = 'fail_finish'", String(failing - 1));
      throw new Error("control is deploying");
    }
    sql.exec("INSERT INTO calls (kind, body) VALUES ('finish', ?)", JSON.stringify({ orgId, userId, sid, end, lastSeq }));
  }

  calls(): Call[] {
    return this.ctx.storage.sql.exec<Call>("SELECT kind, body FROM calls ORDER BY n").toArray();
  }

  set(name: string, value: string): void {
    this.ctx.storage.sql.exec("INSERT OR REPLACE INTO knobs (name, value) VALUES (?, ?)", name, value);
  }
}

/** RouterDO's side: `mode` and `route` are knobs (the route a JSON list of node ids, `gated` a JSON object of node id to lane, `throw` a failure), and calls are kept. */
export class FakeRouterDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    table(ctx.storage.sql);
  }

  #called(kind: string, body: unknown): void {
    this.ctx.storage.sql.exec("INSERT INTO calls (kind, body) VALUES (?, ?)", kind, JSON.stringify(body));
  }

  mode(): string {
    if (knob(this.ctx.storage.sql, "throw") === "1") throw new Error("the router is deploying");
    return knob(this.ctx.storage.sql, "mode") ?? "off";
  }

  pendingDescriptions(): { owner: string; text: string }[] {
    return JSON.parse(knob(this.ctx.storage.sql, "pending") ?? "[]") as { owner: string; text: string }[];
  }

  saveDescriptions(_orgId: string, embedded: unknown): void {
    this.#called("save", embedded);
  }

  route(_orgId: string, prompt: string, ask: { nodes: { nodeId: string }[] }): { nodeIds: string[]; chosen: string[]; measured: boolean; cluster: number; gated?: Record<string, string>; ranking: [string, number][] } {
    this.#called("route", { prompt, ask });
    const chosen = JSON.parse(knob(this.ctx.storage.sql, "route") ?? "null") as string[] | null;
    const all = ask.nodes.map((n) => n.nodeId);
    const live = knob(this.ctx.storage.sql, "mode") === "on";
    // The Bloom lane's nodes, by lane, when the `gated` knob is set (an older RouterDO says nothing).
    const gated = JSON.parse(knob(this.ctx.storage.sql, "gated") ?? "null") as Record<string, string> | null;
    return { nodeIds: live ? chosen ?? all : all, chosen: chosen ?? all, measured: !live, cluster: 3, ranking: all.map((id, i): [string, number] => [id, 1 - i / 10]), ...(gated === null ? {} : { gated }) };
  }

  outcome(_orgId: string, outcome: unknown): void {
    this.#called("outcome", outcome);
  }

  calls(): Call[] {
    return this.ctx.storage.sql.exec<Call>("SELECT kind, body FROM calls ORDER BY n").toArray();
  }

  set(name: string, value: string): void {
    this.ctx.storage.sql.exec("INSERT INTO knobs (name, value) VALUES (?, ?) ON CONFLICT (name) DO UPDATE SET value = excluded.value", name, value);
  }
}

/**
 * A node with one table, as the knob `tabular` = the level its results are labelled with: a
 * schema card for a search over `tabular` alone, a row for an `sql` statement that reads
 * `budget_s1t1`, the validator's refusal for any other, a text chunk for any other search.
 */
function tabularAnswer(r: NodeRetrieval, levels: string): NodeRetrievalResult {
  const payload = r.payload as { mode?: string; verticals?: string[]; sql?: string };
  // "B" labels everything B; "B,D" labels the rows D (a node claiming more than its grant).
  const [level = "A", rowsLevel = level] = levels.split(",");
  const chunk = (text: string, chunkId: string, metadata: Record<string, unknown>, vertical = "tabular") => ({
    chunk_id: chunkId, level: chunkId === "sql:result" ? rowsLevel : level, score: 1, source: "budget.xlsx", text, vertical, metadata,
  });
  let results;
  if (payload.mode === "sql") {
    results = (payload.sql ?? "").includes("budget_s1t1")
      ? [chunk("Rows (1)", "sql:result", {
        kind: "sql_result", columns: ["total"], rows: [[254321]], total_rows: 1, truncated: null, sql_executed: payload.sql,
        tables: [{ table: "budget_s1t1", rel_path: "budget.xlsx", sheet: "Budget", warnings: [] }],
      })]
      : [chunk("SQL not run", "sql:error", { kind: "sql_error", error: "refused: unknown table 'payroll'", error_kind: "rejected" })];
  } else if (payload.mode === "search" && payload.verticals?.join() === "tabular") {
    results = [chunk("table budget_s1t1 -- budget.xlsx, sheet 'Budget', 4 rows\n  total BIGINT range 1 .. 255000", "table:budget_s1t1", {
      kind: "schema_card", path: "budget.xlsx", table: "budget_s1t1", sheet: "Budget", warnings: [],
    })];
  } else {
    results = [chunk(`at ${level}`, "c0", {}, "text")];
  }
  return { ok: true, json: JSON.stringify({ type: "retrieve_response", v: 2, request_id: r.requestId, ok: true, results, source_names: [] }) };
}

/** A node's object: answers with the knob `answer` (a NodeRetrievalResult), `tabular` (above), or a chunk at each level in `levels`. */
export class FakeNodeDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    table(ctx.storage.sql);
  }

  async retrieve(orgId: string, nodeId: string, r: NodeRetrieval): Promise<NodeRetrievalResult> {
    const sql = this.ctx.storage.sql;
    sql.exec("INSERT INTO calls (kind, body) VALUES ('retrieve', ?)", JSON.stringify({ orgId, nodeId, ...r }));
    const throws = Number(knob(sql, "throws") ?? "0");
    if (throws > 0) {
      sql.exec("UPDATE knobs SET value = ? WHERE name = 'throws'", String(throws - 1));
      throw new Error("control is deploying");
    }
    const offline = Number(knob(sql, "offline") ?? "0");
    if (offline > 0) {
      sql.exec("UPDATE knobs SET value = ? WHERE name = 'offline'", String(offline - 1));
      return { ok: false, error: "node_offline" };
    }
    const delay = Number(knob(sql, "delay_ms") ?? "0");
    if (delay > 0) await new Promise((resolve) => setTimeout(resolve, delay));
    const answer = knob(sql, "answer");
    if (answer !== undefined) return JSON.parse(answer) as NodeRetrievalResult;
    const tabular = knob(sql, "tabular");
    if (tabular !== undefined) return tabularAnswer(r, tabular);
    // `match` = the match_state the node reports (no_match: nothing found, as the real node says it); unset: an older node, no field.
    const match = knob(sql, "match");
    if (match === "no_match") {
      return { ok: true, json: JSON.stringify({ type: "retrieve_response", v: 2, request_id: r.requestId, ok: true, results: [], source_names: [], match_state: match }) };
    }
    const levels = (knob(sql, "levels") ?? "A").split(",");
    const results = levels.map((level, i) => ({ chunk_id: `c${String(i)}`, level, score: 1, source: "a.md", text: `at ${level}`, vertical: "text", metadata: {} }));
    const matchState = match === undefined ? {} : { match_state: match };
    return { ok: true, json: JSON.stringify({ type: "retrieve_response", v: 2, request_id: r.requestId, ok: true, results, source_names: ["a.md"], ...matchState }) };
  }

  calls(): Call[] {
    return this.ctx.storage.sql.exec<Call>("SELECT kind, body FROM calls ORDER BY n").toArray();
  }

  set(name: string, value: string): void {
    this.ctx.storage.sql.exec("INSERT OR REPLACE INTO knobs (name, value) VALUES (?, ?)", name, value);
  }
}
