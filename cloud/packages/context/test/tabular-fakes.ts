// A fake node for the tabular path: schema cards in the README's format, and a minimal
// emulation of the real node's SQL validator (node/crates/tabular README, "SQL validation and
// execution"). It records every statement it is sent, so a test can say exactly what reached
// the node, and it never returns a table above its grant's level, as the real node does.

import { clearanceScore, parseClearance } from "@swarm/contracts";
import type { Rendered } from "../src/prompts.ts";
import { QueryPipeline } from "../src/pipeline.ts";
import type { Answered } from "../src/pipeline.ts";
import { type RetrievedChunk, type RetrieveRequest, type Session, type SessionNode } from "../src/session.ts";
import type { Cell } from "../src/tabular.ts";
import { FakeLLM, FakeTokens, FakeTransport, NODES } from "./fakes.ts";

export interface TableSpec {
  /** A plain identifier, as SQL names the table. */
  readonly table: string;
  readonly path: string;
  readonly sheet: string;
  /** Clearance letter of the table. */
  readonly level: string;
  /** Column lines of the card. */
  readonly columns: readonly string[];
  readonly warnings?: readonly string[];
  /** Extra card text (a title, sample values). */
  readonly extra?: string;
  readonly rows?: number;
}

export interface ResultFixture {
  readonly columns: readonly string[];
  readonly rows: readonly (readonly Cell[])[];
  /** The tables the statement read, by name (provenance and the result's level come from them). */
  readonly tables: readonly string[];
  /** Overrides the result chunk's level (the max level of the tables by default). */
  readonly level?: string;
}

export type SqlMode = "normal" | "timeout" | "never" | "empty" | "stale";

export interface FakeNodeOptions {
  /** The grant's level. */
  readonly grant: string;
  readonly tables: readonly TableSpec[];
  /** A node from before warnings and provenance were data: cards without warnings, results without tables, errors without error_kind. */
  readonly legacy?: boolean;
  /** Result per statement, keyed by the SQL (compared whitespace-squashed and lower-cased). */
  readonly results?: Readonly<Record<string, ResultFixture>>;
  readonly sqlMode?: SqlMode;
  /** What a search over other verticals returns. */
  readonly textChunks?: readonly RetrievedChunk[];
}

export type Outcome = "refused" | "ran" | "failed" | "timeout" | "hung" | "empty" | "stale";

/** A statement as the fixture map keys it. */
export function squash(sql: string): string {
  return sql.replace(/\s+/g, " ").trim().toLowerCase();
}

export class FakeTabularNode {
  /** Every statement this node was sent, in order, exactly as received. */
  readonly statements: string[] = [];
  readonly outcomes: Outcome[] = [];
  readonly #o: FakeNodeOptions;
  readonly #results: Map<string, ResultFixture>;

  constructor(o: FakeNodeOptions) {
    this.#o = o;
    this.#results = new Map(Object.entries(o.results ?? {}).map(([sql, r]) => [squash(sql), r]));
  }

  get sqlMode(): SqlMode {
    return this.#o.sqlMode ?? "normal";
  }

  #readable(t: TableSpec): boolean {
    return clearanceScore(parseClearance(t.level)) <= clearanceScore(parseClearance(this.#o.grant));
  }

  #find(name: string): TableSpec | undefined {
    return this.#o.tables.find((t) => t.table.toLowerCase() === name.toLowerCase() && this.#readable(t));
  }

  /** The card, in the README's format. */
  static render(t: TableSpec): string {
    const lines = [`table ${t.table} -- ${t.path}, sheet '${t.sheet}', ${String(t.rows ?? 10)} rows`];
    if (t.extra !== undefined) lines.push(`  ${t.extra}`);
    lines.push(...t.columns, ...(t.warnings ?? []).map((w) => `warning: ${w}`));
    return lines.join("\n");
  }

  #cards(): RetrievedChunk[] {
    return this.#o.tables.filter((t) => this.#readable(t)).map((t, i) => ({
      text: FakeTabularNode.render(t), score: 1 - i / 100, source: t.path, chunk_id: `card:${t.table}`, level: parseClearance(t.level),
      vertical: "tabular" as const,
      metadata: this.#o.legacy === true
        ? { kind: "schema_card", path: t.path, table: t.table, sheet: t.sheet }
        : { kind: "schema_card", path: t.path, table: t.table, sheet: t.sheet, warnings: [...(t.warnings ?? [])] },
    }));
  }

  #error(message: string, kind: "rejected" | "failed" | "timeout" | "stale"): RetrievedChunk[] {
    return [{
      text: `SQL not run: ${message}`, score: 0, source: "sql", chunk_id: "sql:error", level: parseClearance("A"), vertical: "tabular",
      metadata: this.#o.legacy === true ? { kind: "sql_error", error: message } : { kind: "sql_error", error: message, error_kind: kind },
    }];
  }

  /** The validator's verdict: a refusal message, or null. */
  #refusal(sql: string): string | null {
    if (sql.includes("--") || sql.includes("/*")) return "refused: comments are not allowed";
    if (/;\s*\S/.test(sql)) return "refused: only one statement is allowed";
    if (!/^\s*(select|with)\b/i.test(sql)) return "refused: only SELECT is allowed";
    for (const m of sql.matchAll(/\b(?:from|join)\s+"?([A-Za-z0-9_]+)"?/gi)) {
      const name = m[1] ?? "";
      if (this.#find(name) === undefined) return `refused: unknown table '${name}'`; // the same for a missing and an above-level table
    }
    return null;
  }

  #sql(sql: string): RetrievedChunk[] {
    this.statements.push(sql);
    const refusal = this.#refusal(sql);
    if (refusal !== null) {
      this.outcomes.push("refused");
      return this.#error(refusal, "rejected");
    }
    if (this.sqlMode === "never") {
      this.outcomes.push("hung");
      return [];
    }
    if (this.sqlMode === "empty") {
      this.outcomes.push("empty");
      return [];
    }
    if (this.sqlMode === "stale") {
      this.outcomes.push("stale");
      return this.#error("the spreadsheet changed since it was indexed; it is being indexed again", "stale");
    }
    if (this.sqlMode === "timeout") {
      this.outcomes.push("timeout");
      return this.#error("the query ran past its 10s limit", "timeout");
    }
    const fixture = this.#results.get(squash(sql));
    if (fixture === undefined) {
      this.outcomes.push("failed");
      return this.#error('query failed: Binder Error: column "x" not found in the statement', "failed");
    }
    this.outcomes.push("ran");
    const read = fixture.tables.map((name) => this.#find(name)).filter((t): t is TableSpec => t !== undefined);
    const top = read.reduce((n, t) => Math.max(n, clearanceScore(parseClearance(t.level))), 0);
    const level = fixture.level ?? read.find((t) => clearanceScore(parseClearance(t.level)) === top)?.level ?? "A";
    const base = { kind: "sql_result", columns: [...fixture.columns], rows: fixture.rows.map((r) => [...r]), total_rows: fixture.rows.length, sql_executed: sql };
    const metadata = this.#o.legacy === true ? base : {
      ...base, truncated: null,
      tables: read.map((t) => ({ table: t.table, rel_path: t.path, sheet: t.sheet, warnings: [...(t.warnings ?? [])] })),
    };
    return [{
      text: `${fixture.columns.join(" | ")}\n${fixture.rows.map((r) => r.join(" | ")).join("\n")}`, score: 1,
      source: read[0]?.path ?? "sql", chunk_id: "sql:result", level: parseClearance(level), vertical: "tabular", metadata,
    }];
  }

  answer(request: RetrieveRequest): RetrievedChunk[] {
    if (request.mode === "search") return request.verticals.join() === "tabular" ? this.#cards() : [...(this.#o.textChunks ?? [])];
    if (request.mode === "sql") return this.#sql(request.sql ?? "");
    return [];
  }
}

/** A transport over fake nodes by node id; a node in `never` mode leaves its SQL unanswered. */
export class TabularTransport extends FakeTransport {
  readonly nodes: ReadonlyMap<string, FakeTabularNode>;

  constructor(nodes: ReadonlyMap<string, FakeTabularNode>) {
    super((node, request) => nodes.get(node.nodeId)?.answer(request) ?? []);
    this.nodes = nodes;
  }

  override retrieve(node: SessionNode, request: RetrieveRequest) {
    const fake = this.nodes.get(node.nodeId);
    if (request.mode === "sql" && fake?.sqlMode === "never") {
      this.requests.push([node, request]);
      fake.statements.push(request.sql ?? "");
      fake.outcomes.push("hung");
      return new Promise<never>(() => undefined);
    }
    return super.retrieve(node, request);
  }

  /** The sql-mode requests, with the node each went to. */
  sqlRequests(): [SessionNode, RetrieveRequest][] {
    return this.requests.filter(([, r]) => r.mode === "sql");
  }
}

/** `n` session nodes: the two of fakes.ts, then more. */
export function sessionNodes(n: number): SessionNode[] {
  return Array.from({ length: n }, (_, i) => ({
    nodeId: i === 0 ? NODES.a : i === 1 ? NODES.b : `00000000-0000-4000-8000-0000000001${String(i).padStart(2, "0")}`, name: `node-${String(i)}`,
  }));
}

// --- Fixtures and a pipeline over them -------------------------------------------------------

export const QUESTION = "What is the total cost by department?";
export const BUDGET: TableSpec = {
  table: "budget_xlsx_00aa11bb_s1t1", path: "seed/budget.xlsx", sheet: "Budget", level: "A",
  columns: ["  department VARCHAR values 'Engineering', 'Sales'", "  cost BIGINT range 1 .. 9000"],
};
export const PAYROLL_VALUE = "PAYROLL-SECRET-VALUE-90210";
export const PAYROLL: TableSpec = {
  table: "payroll_secret_s1t1", path: "hr/payroll.xlsx", sheet: "Pay", level: "C",
  columns: ["  employee VARCHAR shape Aa Aa", "  salary BIGINT range 1 .. 9"],
};
export const GOOD_SQL = "SELECT department, sum(cost) AS total FROM budget_xlsx_00aa11bb_s1t1 GROUP BY department";
export const GOOD_RESULT: ResultFixture = { columns: ["department", "total"], rows: [["Engineering", 255000], ["Sales", 12.5]], tables: [BUDGET.table] };
export const PAYROLL_RESULT: ResultFixture = { columns: ["employee", "salary"], rows: [[PAYROLL_VALUE, 1]], tables: [PAYROLL.table] };

/** A node at grant B with the budget table (A), the payroll table (C, above the grant) and the good statement's result. */
export function budgetNode(o: Partial<FakeNodeOptions> = {}): FakeTabularNode {
  return new FakeTabularNode({
    grant: "B", tables: [BUDGET, PAYROLL],
    results: { [GOOD_SQL]: GOOD_RESULT, "SELECT * FROM payroll_secret_s1t1": PAYROLL_RESULT }, ...o,
  });
}

export function rewriteReply(verticals: readonly string[] = ["tabular"], query = "total cost by department"): string {
  return JSON.stringify({ query, verticals, query_type: "search", intent: "finance", entities: {} });
}

export function pipelineOver(llm: FakeLLM): QueryPipeline {
  return new QueryPipeline(llm, new FakeTokens(), { contextTokens: 0, answerTokens: 256, retrieveTimeoutMs: 5_000 });
}

type Script = string | Error | ((prompt: Rendered) => string);

export interface Run {
  readonly done: Answered;
  readonly transport: TabularTransport;
  readonly llm: FakeLLM;
  readonly session: Session;
  readonly nodes: readonly FakeTabularNode[];
}

export interface Scenario {
  readonly nodes: readonly FakeTabularNode[];
  /** The sql model's replies, in order (the last repeats). */
  readonly sql?: Script | Script[];
  readonly verticals?: readonly string[];
  readonly prompt?: string;
  readonly ceiling?: string | null;
  readonly synthesis?: string;
  readonly llm?: FakeLLM;
  /** The models' context length the server reports (default 16384). */
  readonly context?: number;
}

export function setup(o: Scenario): { llm: FakeLLM; transport: TabularTransport; session: Session } {
  const llm = o.llm ?? new FakeLLM({
    rewrite: rewriteReply(o.verticals ?? ["tabular"]), sql: o.sql ?? GOOD_SQL, synthesis: o.synthesis ?? "Engineering costs the most [1].",
  }, { context: o.context ?? 16_384 });
  const nodes = sessionNodes(o.nodes.length);
  const transport = new TabularTransport(new Map(nodes.map((n, i) => [n.nodeId, o.nodes[i] as FakeTabularNode])));
  return { llm, transport, session: transport.session(nodes, { prompt: o.prompt ?? QUESTION, ceiling: o.ceiling ?? null }) };
}

export async function ask(o: Scenario): Promise<Run> {
  const { llm, transport, session } = setup(o);
  const done = await pipelineOver(llm).run(session);
  return { done, transport, llm, session, nodes: o.nodes };
}

/** The user message of the nth sql-stage prompt (0 = the first statement's, 1 = the repair's). */
export function sqlUser(llm: FakeLLM, n = 0): string {
  return llm.stagePrompts("sql")[n]?.messages.at(-1)?.content ?? "";
}

export function synthesisUser(llm: FakeLLM): string {
  return llm.stagePrompts("synthesis")[0]?.messages.at(-1)?.content ?? "";
}
