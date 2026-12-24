// Deep mode: the same stages, in a bounded loop of follow-up searches (orchestrator/src/pipeline/deep.py).
//
// Each hop asks the deep model for the next search, given the question, what earlier hops
// found, and the documents most relevant to the question. The loop ends when the model says
// DONE, after MAX_HOPS, or when what is left of the question's deadline is needed for the answer.
//
// - The document list is the nodes' **ranked** `sources` mode: at most MAX_SOURCES names, each
//   one a search at the grant's level found. The full listing is never sent to a model.
// - Findings are capped by tokens (FINDINGS_TOKENS), newest kept.

import { Cancelled } from "./errors.ts";
import type { LLM, TokenCounter } from "./llm.ts";
import { MAX_QUERY_CHARS } from "./limits.ts";
import { DONE, nextQuery } from "./prompts.ts";
import { everywhere, fanOut, type Ranked, search } from "./retrieve.ts";
import { mainQuery, type Rewrite } from "./rewrite.ts";
import type { StageRunner } from "./runner.ts";
import type { Chunk, RetrieveRequest, Session } from "./session.ts";
import { listDocuments, shortName, SURVEY_MAX_SOURCES, SURVEY_READ_QUERY, SURVEY_TOP_K, type SourceDoc } from "./survey.ts";
import { cut, squash, strip, stripChars } from "./text.ts";

export const MAX_HOPS = 4;
export const MAX_SOURCES = 20;
/** A broad question walks unseen documents instead: this many hops of HOP_DOCUMENTS each (survey.ts lists them). */
export const MAX_BROAD_HOPS = 8;
export const HOP_DOCUMENTS = 3;
export const FINDINGS_TOKENS = 1500;
export const CHUNKS_PER_FINDING = 3;
export const FINDING_CHARS = 300;
/** Stop hopping when less than this share of the question's time remains: the answer needs it. */
export const ANSWER_SHARE = 0.4;
export const HOP_TIMEOUT_MS = 45_000;
/** Only hints for the next query: a slow node isn't worth waiting for here. */
export const SOURCES_TIMEOUT_MS = 10_000;
const THINK = /<think>[\s\S]*?<\/think>/g;

export interface Deep {
  readonly lists: Ranked[];
  findings: string[];
}

export async function rankedSources(session: Session, query: string, signal: AbortSignal): Promise<string[]> {
  const request: RetrieveRequest = {
    mode: "sources", query: cut(query, MAX_QUERY_CHARS), top_k: MAX_SOURCES, query_type: "search",
    verticals: ["text", "code", "tabular"], intent: null, entities: {}, source_mentions: [], schema_opts: null, sql: null,
  };
  const results = await Promise.allSettled(session.nodes.map((node) => session.retrieve(node, request, signal)));
  const names = new Set<string>();
  for (const result of results) {
    if (result.status === "rejected") {
      if (result.reason instanceof Cancelled) throw result.reason;
      continue;
    }
    if (result.value.ok) for (const name of result.value.sourceNames) names.add(name);
  }
  return Array.from(names).slice(0, MAX_SOURCES);
}

export function finding(query: string, chunks: readonly Chunk[]): string {
  if (chunks.length === 0) return `Search: ${query}\nFound nothing.`;
  const quotes = chunks.slice(0, CHUNKS_PER_FINDING).map((c) => `- ${c.source}: ${cut(squash(c.text), FINDING_CHARS)}`).join("\n");
  return `Search: ${query}\n${quotes}`;
}

/** The newest findings that fit in FINDINGS_TOKENS. */
export async function cap(counter: TokenCounter, findings: readonly string[], signal: AbortSignal): Promise<string[]> {
  const costs = await counter.count(findings, signal);
  const kept: string[] = [];
  let used = 0;
  for (let i = findings.length - 1; i >= 0; i--) {
    const cost = costs[i] ?? 0;
    if (used + cost > FINDINGS_TOKENS) break;
    kept.push(findings[i] ?? "");
    used += cost;
  }
  return kept.reverse();
}

/** What the survey already did, for a broad question's deep hops: the documents listed and the ones read. */
export interface Surveyed {
  readonly docs: readonly SourceDoc[];
  readonly attempted: ReadonlySet<string>;
}

/**
 * A broad question's hops: not a model's free-form follow-ups (which stopped early and repeated
 * the chunks already found) but the listed documents not seen yet, HOP_DOCUMENTS a hop, each
 * searched inside by name. Ends when none is left, after MAX_BROAD_HOPS, or at the answer's share of time.
 */
async function broadHops(
  session: Session, runner: StageRunner, rewrite: Rewrite, docs: readonly SourceDoc[], seen: Set<string>, deep: Deep,
): Promise<void> {
  const query = mainQuery(rewrite);
  for (let hop = 0; hop < MAX_BROAD_HOPS; hop++) {
    if (runner.remaining() < session.deadlineMs * ANSWER_SHARE) break;
    const group = docs.filter((d) => !seen.has(d.name)).slice(0, HOP_DOCUMENTS);
    if (group.length === 0) break;
    for (const d of group) seen.add(d.name);
    session.thinking(`Reading ${group.map((d) => shortName(d.name)).join(", ")}...`);
    const calls = group.flatMap((d) => {
      const request = search(SURVEY_READ_QUERY, { topK: SURVEY_TOP_K, queryType: "search", entities: rewrite.entities, mentions: [d.name] });
      return d.nodes.map((node) => [node, request] as const);
    });
    const found = await runner.optional(`deep_${String(hop)}_retrieve`, (s) => fanOut(session, calls, s), HOP_TIMEOUT_MS, [] as Ranked[]);
    deep.lists.push(...found);
    deep.findings.push(finding(`${query} (${group.map((d) => shortName(d.name)).join(", ")})`, found.flatMap((r) => r.chunks)));
  }
}

export async function hops(
  session: Session, llm: LLM, counter: TokenCounter, runner: StageRunner, question: string, rewrite: Rewrite, signal: AbortSignal,
  surveyed: Surveyed | null = null, found: readonly Ranked[] = [],
): Promise<Deep> {
  const deep: Deep = { lists: [], findings: [] };
  session.thinking("Starting deep search...");
  if (rewrite.queryType === "broad") {
    const docs = surveyed?.docs ?? await runner.optional("deep_sources", (s) =>
      listDocuments(session, mainQuery(rewrite), s, SURVEY_MAX_SOURCES), SOURCES_TIMEOUT_MS, [] as SourceDoc[]);
    if (docs.length > 0) {
      // Seen: read by the survey, or already in a result list.
      const seen = new Set<string>([...(surveyed?.attempted ?? []), ...found.flatMap((r) => r.chunks.map((c) => c.source))]);
      await broadHops(session, runner, rewrite, docs, seen, deep);
      deep.findings = await cap(counter, deep.findings, signal);
      return deep;
    }
  }
  const sources = await runner.optional("deep_sources", (s) => rankedSources(session, mainQuery(rewrite), s), SOURCES_TIMEOUT_MS, [] as string[]);
  const asked = new Set<string>();
  for (let hop = 0; hop < MAX_HOPS; hop++) {
    if (runner.remaining() < session.deadlineMs * ANSWER_SHARE) break;
    const findings = await cap(counter, deep.findings, signal);
    const raw = await runner.optional(`deep_${String(hop)}`, (s) =>
      llm.complete("deep", nextQuery(question, findings, sources), { maxTokens: 60, signal: s }), HOP_TIMEOUT_MS, DONE);
    const query = strip(stripChars(strip(raw.replace(THINK, "")), '"'));
    if (query === "" || query.toUpperCase().startsWith(DONE) || asked.has(query.toLowerCase())) break;
    asked.add(query.toLowerCase());
    session.thinking(`Searching: ${cut(query, 200)}`);
    const request = search(query, { topK: 8, verticals: rewrite.verticals, queryType: rewrite.queryType, entities: rewrite.entities });
    const found = await runner.optional(`deep_${String(hop)}_retrieve`, (s) => everywhere(session, request, s), HOP_TIMEOUT_MS, [] as Ranked[]);
    deep.lists.push(...found);
    deep.findings.push(finding(query, found.flatMap((r) => r.chunks)));
  }
  deep.findings = await cap(counter, deep.findings, signal);
  return deep;
}
