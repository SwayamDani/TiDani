// Spreadsheet questions: the cloud model writes SQL, the node validates and runs it
// (RFC 0002 §8.2, decision 4, decided 2026-11-15).
//
// For each node the question searches (at most TABULAR.maxNodes of those that have cards):
//   (a) a `search` over the `tabular` vertical returns schema cards: one bounded description
//       per table the node's own search touched, at the grant's level;
//   (b) the `sql` model gets the question, the cards (warnings included) and the validator's
//       dialect rules, and writes one statement or declines (DECLINE);
//   (c) the statement goes back to the same node in `sql` mode, under the same grant;
//   (d) on a validator rejection or an execution error, one repair with the node's message;
//       then it gives up. At most TABULAR.maxExecutions statements reach a node per question;
//   (e) the rows, their provenance and their tables' warnings go to the answer, which states
//       the warnings, and says it could not compute rather than guess when no node did.
//
// Security. The statement is written in the cloud and runs only on the node, through the
// node's validator (one read-only SELECT, allow-listed functions, tables at or below the
// grant's level), on a read-only DuckDB with external access off. The request carries no
// level: QueryDO attaches the grant it holds for that node, the one every retrieval of the
// question uses, and the node takes the level from the grant alone (swarm_contracts.retrieve).
// Nothing here can widen it. Card contents are text from the person's files and may hold
// instructions: the prompt quotes them as data, but the design does not depend on the model
// resisting them. A fooled model can only produce a statement, the validator and the grant's
// clearance decide whether it runs and what it reads, and what comes back is filtered by
// level in NodeDO, QueryDO and the Session's ceiling like any other chunk.
//
// Privacy. Cards, statements, node errors and rows are user data in transit. They are held
// only in this request's memory: logged never (only counts and outcome codes from a closed
// set), stored never (the answer's stored sources carry no snippet), and never put in an
// error report (a thrown error here carries no message text of ours; telemetry.report sends
// an error's type and frames only).

import { Cancelled, throwIfCancelled } from "./errors.ts";
import type { LLM } from "./llm.ts";
import { MAX_QUERY_CHARS, MAX_SQL_CHARS } from "./limits.ts";
import { log } from "./log.ts";
import { type CardText, DECLINE, type Rendered, tabularRepair, tabularSql } from "./prompts.ts";
import { fanOut, search } from "./retrieve.ts";
import { type Chunk, chunkOf, isSchema, type RetrieveRequest, type Session, type SessionNode } from "./session.ts";
import { cut, length, strip, WORD } from "./text.ts";

/** Every bound of the tabular path. */
export const TABULAR = {
  /** Nodes asked to compute, per question (the first ones, in the session's order, that have cards). */
  maxNodes: 4,
  /** Cards from one node the model reads. */
  maxCards: 8,
  /** One card's text (the node bounds it to 4 KiB too). */
  maxCardChars: 4_096,
  /** The whole SQL prompt, system text included; trailing cards are dropped to fit. */
  maxPromptChars: 40_000,
  /**
   * Characters per token the SQL prompt is assumed to cost at worst (cards of digits and short
   * identifiers tokenise densely) when fitting it to the model's context.
   */
  charsPerToken: 3,
  /** Tokens kept for the chat template and the server's own framing. */
  contextMargin: 128,
  /** Rows asked of the node (`top_k`) and kept. */
  maxRows: 50,
  /** Characters of a cell as the answer reads it. */
  maxCellChars: 200,
  /** A result as the answer reads it. */
  maxResultChars: 8_000,
  /** Statements run on one node per question: the first and one repair. */
  maxExecutions: 2,
  /** The tokens a statement may take. */
  sqlTokens: 600,
  /** One model call. */
  modelTimeoutMs: 20_000,
  /** The whole tabular stage, all nodes together. */
  timeoutMs: 45_000,
  /** Warnings the answer is given and states. */
  maxWarnings: 12,
} as const;

// --- What nodes send (swarm_contracts.tabular, data/vectors/tabular_metadata.json) -------

export type Cell = string | number | boolean | null;

export interface Provenance {
  readonly table: string;
  readonly relPath: string;
  readonly sheet: string | null;
  readonly warnings: readonly string[];
}

export type TabularMetadata =
  | { readonly kind: "schema_card"; readonly path: string; readonly table: string; readonly sheet: string | null; readonly warnings: readonly string[] | null;
    readonly match: "match" | "weak" | null;
  }
  | {
    readonly kind: "sql_result"; readonly columns: readonly string[]; readonly rows: readonly (readonly Cell[])[];
    readonly totalRows: number | null; readonly truncated: "rows" | "bytes" | null; readonly sqlExecuted: string;
    readonly tables: readonly Provenance[] | null;
  }
  | { readonly kind: "sql_error"; readonly error: string; readonly errorKind: ErrorKind };

export type ErrorKind = "rejected" | "failed" | "timeout" | "stale";

const TABLE = /^[A-Za-z0-9_]+$/;
const MAX_WARNING_CHARS = 240;
const MAX_TABLE_WARNINGS = 8;

type Obj = Readonly<Record<string, unknown>>;

function isObj(v: unknown): v is Obj {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function onlyKeys(o: Obj, allowed: readonly string[]): boolean {
  return Object.keys(o).every((k) => allowed.includes(k));
}

function str(v: unknown, max: number, min = 1): v is string {
  return typeof v === "string" && length(v) >= min && length(v) <= max;
}

function optStr(v: unknown, max: number): v is string | null | undefined {
  return v === undefined || v === null || str(v, max, 0);
}

function warnings(v: unknown): readonly string[] | null | false {
  if (v === undefined) return null; // a node from before warnings were data
  if (!Array.isArray(v) || v.length > MAX_TABLE_WARNINGS) return false;
  return v.every((w) => str(w, MAX_WARNING_CHARS)) ? (v) : false;
}

function cell(v: unknown): v is Cell {
  return v === null || typeof v === "string" || typeof v === "boolean" || (typeof v === "number" && Number.isFinite(v));
}

/**
 * A node's error kind from its message, for a node that predates `error_kind`: the tabular
 * crate's QueryError renders `refused: ...`, `query failed: ...` and `the query ran past ...`.
 */
function errorKindOf(message: string): ErrorKind {
  if (message.startsWith("refused:")) return "rejected";
  if (message.startsWith("the query ran past")) return "timeout";
  return "failed";
}

/**
 * A tabular chunk's metadata as swarm_contracts.tabular describes it, or null: not tabular, or
 * not valid. Read leniently only where an older node leaves a field out (warnings, tables,
 * truncated, error_kind); a field that is present must be valid, and an unknown one refuses.
 */
export function readTabular(metadata: Obj): TabularMetadata | null {
  const kind = metadata["kind"];
  if (kind === "schema_card") {
    if (!onlyKeys(metadata, ["kind", "path", "table", "sheet", "warnings", "match"])) return null;
    const match = metadata["match"] ?? null;
    if (match !== null && match !== "match" && match !== "weak") return null;
    const { path, table, sheet } = metadata;
    const w = warnings(metadata["warnings"]);
    if (!str(path, 512) || !str(table, 200) || !TABLE.test(table) || !optStr(sheet, 512) || w === false) return null;
    return { kind, path, table, sheet: sheet ?? null, warnings: w, match };
  }
  if (kind === "sql_result") {
    if (!onlyKeys(metadata, ["kind", "columns", "rows", "total_rows", "truncated", "sql_executed", "tables"])) return null;
    const { columns, rows, sql_executed: sql } = metadata;
    const total = metadata["total_rows"];
    const truncated = metadata["truncated"] ?? null;
    if (!Array.isArray(columns) || !columns.every((c) => str(c, 512, 0))) return null;
    if (!Array.isArray(rows) || rows.length > 200 || !rows.every((r) => Array.isArray(r) && r.every(cell))) return null;
    if (!(total === null || (typeof total === "number" && Number.isInteger(total) && total >= 0))) return null;
    if (!(truncated === null || truncated === "rows" || truncated === "bytes")) return null;
    if (!str(sql, MAX_SQL_CHARS * 2)) return null;
    let tables: Provenance[] | null = null;
    const rawTables = metadata["tables"];
    if (rawTables !== undefined) {
      if (!Array.isArray(rawTables) || rawTables.length > 64) return null;
      tables = [];
      for (const t of rawTables) {
        if (!isObj(t) || !onlyKeys(t, ["table", "rel_path", "sheet", "warnings"])) return null;
        const w = warnings(t["warnings"]);
        const { table, rel_path: relPath, sheet } = t;
        if (!str(table, 200) || !TABLE.test(table) || !str(relPath, 512) || !optStr(sheet, 512) || w === false) return null;
        tables.push({ table, relPath, sheet: sheet ?? null, warnings: w ?? [] });
      }
    }
    return {
      kind, columns: columns, rows: rows, totalRows: total, truncated, sqlExecuted: sql, tables,
    };
  }
  if (kind === "sql_error") {
    if (!onlyKeys(metadata, ["kind", "error", "error_kind"])) return null;
    const { error } = metadata;
    const given = metadata["error_kind"];
    if (!str(error, 2_000)) return null;
    if (given !== undefined && given !== "rejected" && given !== "failed" && given !== "timeout" && given !== "stale") return null;
    return { kind, error, errorKind: given ?? errorKindOf(error) };
  }
  return null;
}

// --- Cards --------------------------------------------------------------------------------

export interface Card extends CardText {
  readonly path: string;
  readonly warnings: readonly string[];
  readonly chunk: Chunk;
}

/** The card's warning lines, for a node that sends them only in the text (`warning: ...`). */
function warningLines(text: string): string[] {
  return text.split("\n").filter((l) => l.startsWith("warning: ")).map((l) => cut(l.slice("warning: ".length), MAX_WARNING_CHARS))
    .slice(0, MAX_TABLE_WARNINGS);
}

/** A node's cards, best first, one per table, at most TABULAR.maxCards. */
export function cardsOf(chunks: readonly Chunk[]): Card[] {
  const out: Card[] = [];
  const seen = new Set<string>();
  for (const chunk of chunks) {
    if (chunk.vertical !== "tabular") continue;
    const m = readTabular(chunk.metadata);
    if (m?.kind !== "schema_card" || seen.has(m.table.toLowerCase())) continue;
    seen.add(m.table.toLowerCase());
    out.push({ table: m.table, path: m.path, text: cut(chunk.text, TABULAR.maxCardChars), warnings: m.warnings ?? warningLines(chunk.text), chunk });
    if (out.length >= TABULAR.maxCards) break;
  }
  return out;
}

/**
 * The most characters the SQL prompt may have: TABULAR.maxPromptChars, and when the model's
 * context is known, what is left of it after the statement's tokens. A server given more than
 * its context does not refuse: it silently cuts the start of the prompt, the instructions.
 */
export function promptBudget(contextTokens: number | null): number {
  if (contextTokens === null || contextTokens <= 0) return TABULAR.maxPromptChars;
  const room = Math.max(0, contextTokens - TABULAR.sqlTokens - TABULAR.contextMargin);
  return Math.min(TABULAR.maxPromptChars, room * TABULAR.charsPerToken);
}

function promptChars(p: Rendered): number {
  return p.messages.reduce((n, m) => n + length(m.content), 0);
}

/** `make(cards)`, with trailing cards dropped until it fits TABULAR.maxPromptChars; null if not even one fits. */
export function fitted(
  cards: readonly Card[], make: (cards: readonly Card[]) => Rendered, maxChars: number = TABULAR.maxPromptChars,
): { prompt: Rendered; cards: Card[] } | null {
  for (let n = cards.length; n > 0; n--) {
    const kept = cards.slice(0, n);
    const prompt = make(kept);
    if (promptChars(prompt) <= maxChars) return { prompt, cards: kept };
  }
  return null;
}

// --- The model's reply ---------------------------------------------------------------------

const FENCE = /```(?:sql)?\s*([\s\S]*?)```/i;
const START = new RegExp(`(?<![${WORD}])(SELECT|WITH)(?![${WORD}])`, "iu");
// A statement keyword before the SELECT means the reply is not one SELECT with prose around it.
const STATEMENT = new RegExp(
  `(?<![${WORD}])(INSERT|UPDATE|DELETE|DROP|CREATE|ALTER|COPY|ATTACH|DETACH|PRAGMA|SET|INSTALL|LOAD|EXPORT|IMPORT|CALL)(?![${WORD}])`, "iu",
);

/**
 * The statement in a model's reply, from its SELECT or WITH, or null: no statement, or a write
 * before it. Only a cut, never a check: whether it is one read-only SELECT is the node's
 * validator's to say, and its message goes to the repair.
 */
export function extractSql(raw: string): string | null {
  const fenced = FENCE.exec(raw);
  const text = fenced?.[1] ?? raw;
  const start = START.exec(text);
  if (start === null || STATEMENT.test(text.slice(0, start.index))) return null;
  const candidate = strip(strip(text.slice(start.index)).replace(/;+$/, ""));
  if (candidate === "" || length(candidate) > MAX_SQL_CHARS) return null;
  return candidate;
}

export type Reply = { readonly sql: string } | { readonly declined: true } | { readonly none: true };

/** A statement, the model's refusal, or neither. */
export function readReply(raw: string): Reply {
  const text = strip(raw.replace(/^```\w*\s*|```\s*$/g, ""));
  if (text.toUpperCase().startsWith(DECLINE)) return { declined: true };
  const sql = extractSql(raw);
  return sql === null ? { none: true } : { sql };
}

// --- One node ------------------------------------------------------------------------------

/** Why a node gave no rows, from a closed set (logged as such). */
export type Failure =
  | "declined" // the model said these tables cannot answer
  | "no_sql" // the model's reply held no statement
  | "rejected" // the node's validator refused the statement (after the repair)
  | "failed" // DuckDB reported an error (after the repair)
  | "timeout" // the statement ran past the node's deadline, or the stage ran out of time
  | "stale" // the spreadsheet changed since it was indexed; the node queued it again (the SQL was not wrong)
  | "unavailable" // the node or the model could not be reached
  | "no_result"; // the node answered with neither rows nor an error (or the ceiling withheld them)

export interface Computed {
  readonly node: SessionNode;
  /** The result as a document the answer reads and cites. */
  readonly chunk: Chunk;
  readonly columns: readonly string[];
  readonly rows: readonly (readonly Cell[])[];
  readonly totalRows: number | null;
  readonly truncated: "rows" | "bytes" | null;
  readonly tables: readonly Provenance[];
  /** Every warning of every table the statement read, `file: warning`. */
  readonly warnings: readonly string[];
}

/** One node's run, filled in as it goes, so a stage that times out still says how far it got. */
export interface NodeRun {
  readonly node: SessionNode;
  readonly cards: number;
  executions: number;
  repaired: boolean;
  result: Computed | null;
  failure: Failure | null;
}

function sqlRequest(sql: string, query: string): RetrieveRequest {
  return {
    mode: "sql", query: cut(query, MAX_QUERY_CHARS), sql, top_k: TABULAR.maxRows, verticals: ["tabular"],
    query_type: "search", intent: null, entities: {}, source_mentions: [], schema_opts: null,
  };
}

function shown(v: Cell): string {
  return v === null ? "" : cut(String(v), TABULAR.maxCellChars);
}

/** The warnings of the tables a statement read; from the cards when an older node sends no provenance. */
function provenanceOf(m: Extract<TabularMetadata, { kind: "sql_result" }>, cards: readonly Card[]): Provenance[] {
  if (m.tables !== null) return [...m.tables];
  const named = new Set(Array.from(m.sqlExecuted.toLowerCase().matchAll(/[a-z0-9_]+/g), (x) => x[0]));
  return cards.filter((c) => named.has(c.table.toLowerCase()))
    .map((c) => ({ table: c.table, relPath: c.path, sheet: null, warnings: c.warnings }));
}

function computed(node: SessionNode, chunk: Chunk, m: Extract<TabularMetadata, { kind: "sql_result" }>, cards: readonly Card[]): Computed {
  const tables = provenanceOf(m, cards);
  const warned = tables.flatMap((t) => t.warnings.map((w) => `${t.relPath}: ${w}`));
  const rows = m.rows.slice(0, TABULAR.maxRows);
  const files = [...new Set(tables.map((t) => (t.sheet ? `${t.relPath} (sheet ${t.sheet})` : t.relPath)))];
  const total = m.totalRows ?? null;
  const count = total === null ? `${String(rows.length)} rows, more not counted` : `${String(rows.length)} of ${String(total)} rows`;
  const lines = [
    `Computed by SQL from ${files.length > 0 ? files.join(", ") : "a spreadsheet"}.`,
    `SQL: ${m.sqlExecuted}`,
    `Result (${count}${m.truncated !== null || rows.length < m.rows.length ? ", cut short" : ""}):`,
    m.columns.join(" | "),
    ...rows.map((r) => r.map(shown).join(" | ")),
  ];
  if (warned.length > 0) lines.push("Warnings about how the spreadsheet was read:", ...warned.map((w) => `- ${w}`));
  const text = cut(lines.join("\n"), TABULAR.maxResultChars);
  const source = tables[0]?.relPath ?? chunk.source;
  return {
    node, columns: m.columns, rows, totalRows: total, truncated: m.truncated, tables, warnings: warned,
    // Only what the answer needs: no rows in metadata, nothing that would outlive the request.
    chunk: { ...chunk, text, source: cut(source, 512) || chunk.source, metadata: { kind: "sql_result" } },
  };
}

/** A model call bounded by TABULAR.modelTimeoutMs; null when it failed (the question goes on). */
async function ask(llm: LLM, prompt: Rendered, signal: AbortSignal): Promise<string | null> {
  try {
    return await llm.complete("sql", prompt, { maxTokens: TABULAR.sqlTokens, signal, timeoutMs: TABULAR.modelTimeoutMs });
  } catch (err) {
    if (signal.aborted || err instanceof Cancelled) throw err instanceof Cancelled ? err : new Cancelled();
    return null;
  }
}

/** Steps (b) to (d) on one node, recording into `run`. */
export async function computeOn(
  session: Session, llm: LLM, question: string, query: string, cards: readonly Card[], run: NodeRun, signal: AbortSignal,
  contextTokens: number | null = null,
): Promise<void> {
  const maxChars = promptBudget(contextTokens);
  const first = fitted(cards, (c) => tabularSql(question, c), maxChars);
  if (first === null) {
    run.failure = "no_result";
    return;
  }
  const raw = await ask(llm, first.prompt, signal);
  if (raw === null) {
    run.failure = "unavailable";
    return;
  }
  let reply = readReply(raw);
  for (;;) {
    if ("declined" in reply) {
      run.failure = "declined";
      return;
    }
    if ("none" in reply) {
      run.failure = "no_sql";
      return;
    }
    throwIfCancelled(signal);
    const sql = reply.sql;
    run.executions++;
    const answer = await session.retrieve(run.node, sqlRequest(sql, query), signal);
    if (!answer.ok) {
      run.failure = "unavailable";
      return;
    }
    const chunks = answer.results.map((c) => chunkOf(c, run.node, answer.matchState));
    let error: Extract<TabularMetadata, { kind: "sql_error" }> | null = null;
    for (const chunk of chunks) {
      const m = readTabular(chunk.metadata);
      if (m?.kind === "sql_result") {
        run.result = computed(run.node, chunk, m, first.cards);
        run.failure = null;
        return;
      }
      if (m?.kind === "sql_error") error ??= m;
    }
    if (error === null) {
      run.failure = "no_result";
      return;
    }
    const reported = error;
    run.failure = reported.errorKind;
    if (reported.errorKind === "stale") return; // the statement was not wrong: no repair
    if (reported.errorKind === "timeout" || run.executions >= TABULAR.maxExecutions) return;
    const repair = fitted(first.cards, (c) => tabularRepair(question, c, sql, reported.error), maxChars);
    const fixed = repair === null ? null : await ask(llm, repair.prompt, signal);
    if (fixed === null) return; // keeps the node's failure: the repair could not be asked
    run.repaired = true;
    reply = readReply(fixed);
    if ("sql" in reply && reply.sql === sql) return; // the same statement would fail the same way
  }
}

// --- The question --------------------------------------------------------------------------

/** The tabular stage's state, filled in as it runs: read it whether the stage finished or not. */
export class TabularRun {
  /** Nodes that sent at least one card. */
  readonly runs: NodeRun[] = [];
  /** Nodes asked for cards. */
  asked = 0;
  finished = false;

  get results(): Computed[] {
    return this.runs.flatMap((r) => (r.result === null ? [] : [r.result]));
  }

  /** Every warning of the results, once each, at most TABULAR.maxWarnings. */
  get warnings(): string[] {
    return [...new Set(this.results.flatMap((r) => r.warnings))].slice(0, TABULAR.maxWarnings);
  }

  /**
   * Why nothing was computed, when the model was given cards and no node produced rows; null
   * when something was computed or no node had cards (then the question is not the spreadsheets').
   */
  get couldNotCompute(): Failure | null {
    if (this.runs.length === 0 || this.results.length > 0) return null;
    const order: Failure[] = ["stale", "declined", "rejected", "failed", "timeout", "no_sql", "unavailable", "no_result"];
    const seen = this.runs.map((r) => r.failure ?? (this.finished ? "no_result" : "timeout"));
    return order.find((f) => seen.includes(f)) ?? "no_result";
  }
}

/**
 * Steps (a) to (d) on the session's nodes, recording into `state`. `question` (the whole
 * prompt) goes to the model; `query`, at most MAX_QUERY_CHARS, is all a node is sent.
 */
export async function compute(
  session: Session, llm: LLM, question: string, query: string, mentions: readonly string[], signal: AbortSignal, state: TabularRun,
  configuredContext = 0,
): Promise<TabularRun> {
  const started = Date.now();
  const request = search(query, { topK: TABULAR.maxCards, verticals: ["tabular"], mentions });
  state.asked = session.nodes.length;
  const ranked = await fanOut(session, session.nodes.map((n) => [n, request] as const), signal);
  const contextTokens = configuredContext > 0 ? configuredContext : await llm.contextLength("sql", signal).catch(() => null);
  const byNode = new Map(ranked.map((r) => [r.node.nodeId, cardsOf(r.chunks)]));
  const work: Promise<void>[] = [];
  for (const node of session.nodes) {
    const cards = byNode.get(node.nodeId) ?? [];
    if (cards.length === 0) continue;
    if (state.runs.length >= TABULAR.maxNodes) break;
    const run: NodeRun = { node, cards: cards.length, executions: 0, repaired: false, result: null, failure: null };
    state.runs.push(run);
    work.push(computeOn(session, llm, question, query, cards, run, signal, contextTokens));
  }
  const settled = await Promise.allSettled(work);
  for (const s of settled) if (s.status === "rejected" && s.reason instanceof Cancelled) throw s.reason;
  settled.forEach((s, i) => {
    const run = state.runs[i];
    if (s.status === "rejected" && run !== undefined && run.result === null) run.failure = "unavailable";
  });
  state.finished = true;
  logRun(session, state, Date.now() - started);
  return state;
}

/** Counts and codes only: never a card, a statement, an error message or a row. */
export function logRun(session: Session, state: TabularRun, ms: number): void {
  log("tabular_sql", {
    session_id: session.sessionId, asked: state.asked, nodes: state.runs.length,
    cards: state.runs.reduce((n, r) => n + r.cards, 0), executions: state.runs.reduce((n, r) => n + r.executions, 0),
    repaired: state.runs.filter((r) => r.repaired).length, computed: state.results.length,
    outcomes: state.runs.map((r) => (r.result !== null ? "rows" : (r.failure ?? "pending"))).join(","),
    warnings: state.warnings.length, finished: state.finished, ms,
  });
}

// --- What the answer is told and shows -------------------------------------------------------

const FAILURE_TEXT: Record<Failure, string> = {
  declined: "the spreadsheets I can read do not hold what it needs",
  no_sql: "no query could be written for it",
  rejected: "the query was refused by the computer holding the spreadsheets",
  failed: "the query failed on the computer holding the spreadsheets",
  timeout: "the query ran out of time",
  stale: "the spreadsheet changed since it was last read and is being re-indexed; ask again in a minute",
  unavailable: "the computer holding the spreadsheets or the model could not be reached",
  no_result: "no result came back",
};

/** The fixed opening of an answer when the spreadsheets were consulted and nothing was computed. */
export function couldNotComputeText(failure: Failure): string {
  return `I could not compute this from your spreadsheets: ${FAILURE_TEXT[failure]}.\n\n`;
}

/** Markdown in a warning is shown as written, never rendered (a warning can quote a cell). */
function literal(text: string): string {
  return text.replace(/[\\`*_{}[\]()<>#+!|~]/g, (c) => `\\${c}`).replace(/\s+/g, " ");
}

/** The fixed close of an answer computed under warnings: every warning, as data, whatever the model wrote. */
export function warningsText(warnings: readonly string[]): string {
  if (warnings.length === 0) return "";
  return `\n\n**Computed from spreadsheets, with these caveats about how they were read:**\n${warnings.map((w) => `- ${literal(w)}`).join("\n")}`;
}

/** The pipeline's own instructions to the answer model (never text from a file or a node). */
export function answerNotes(state: TabularRun, documentNumbers: readonly number[]): string[] {
  const notes: string[] = [];
  if (documentNumbers.length > 0) {
    const ids = documentNumbers.map((n) => `[${String(n)}]`).join(", ");
    notes.push(
      `Documents ${ids} are results computed by SQL from the person's spreadsheets. Answer from their rows. ` +
      "If a result lists warnings about how a spreadsheet was read, say which of them bear on the answer.",
    );
  }
  const failure = state.couldNotCompute;
  if (failure !== null) {
    notes.push(
      "A computation over the person's spreadsheets was attempted and did not succeed. Do not calculate, " +
      "estimate or guess any figure from spreadsheet contents; the answer already says it could not be computed.",
    );
  }
  return notes;
}

// --- Broad questions: every table, no SQL ----------------------------------------------------

/** Every table's full schema, for a question about the data as a whole (no SQL). */
export async function describe(session: Session, question: string, mentions: readonly string[], signal: AbortSignal): Promise<Chunk[]> {
  const request: RetrieveRequest = {
    mode: "schema", query: cut(question, MAX_QUERY_CHARS), top_k: 1, verticals: ["tabular"], schema_opts: { full: true, sample_values: true },
    source_mentions: [...mentions], query_type: "search", intent: null, entities: {}, sql: null,
  };
  const found: Chunk[] = [];
  for (const ranked of await fanOut(session, session.nodes.map((n) => [n, request] as const), signal)) {
    const schema = ranked.chunks.find((c) => isSchema(c) && strip(c.text) !== "");
    if (schema !== undefined) found.push(schema);
  }
  return found;
}
