// The bloom lane (RFC 0002 §9.3): nodes that hold an identifier the question names, found from
// keyed Bloom filters in their profiles. It adds candidates beside the embedding score and never
// removes one. A filter above the asker's level on a node is never read (RFC 0001 §10.4): which
// nodes match is visible in `nodes_queried`, and must reveal nothing the asker couldn't learn
// by querying. (Not `gate.ts`, which is the §10.5 routing gate.)

import { type Clearance, clearanceScore } from "@swarm/contracts";

export type Lane = "terms" | "names";

export interface FilterRef {
  readonly kind: Lane;
  readonly lo: Clearance;
  readonly hi: Clearance;
  readonly keyId: string;
  readonly tokenizerVersion: number;
  readonly bits: Uint8Array;
}

export interface Probe {
  /** The current routing key's id, and the tokenizer version the cloud runs: a filter with another of either is ignored. */
  readonly keyId: string;
  readonly tokenizerVersion: number;
  /** The key of one band's filter (the caller caches it per key, kind, lo, hi). */
  filterKey(kind: Lane, lo: Clearance, hi: Clearance): Uint8Array;
  /** Whether the filter may hold the term; false for a malformed filter. */
  contains(bits: Uint8Array, key: Uint8Array, term: string): boolean;
}

export interface LaneCandidate {
  readonly nodeId: string;
  readonly level: Clearance;
  readonly filters: readonly FilterRef[];
}

/** What the lane needs of the tokenizer (`@swarm/tokenizer`) to read a question. */
export interface QuestionTokenizer {
  gateTerms(question: string): string[];
  nameEntries(baseName: string): string[];
}

/** A file name a question mentions: its name entries are probed against the names filters. */
const FILE_NAME = /[\p{L}\p{N}_.-]+\.[\p{L}\p{N}]{1,5}(?![\p{L}\p{N}])/gu;

/**
 * What a question is probed for: its gate terms (every one must be in a node's terms filters),
 * and as names (any one in a names filter) those terms with the name entries of every file
 * name it mentions. Neither is logged: they are the question's words.
 */
export function laneProbes(tokenizer: QuestionTokenizer, prompt: string): { gateTerms: string[]; nameProbes: string[] } {
  const gateTerms = tokenizer.gateTerms(prompt);
  const nameProbes = [...new Set([...gateTerms, ...[...prompt.matchAll(FILE_NAME)].flatMap((m) => tokenizer.nameEntries(m[0]))])];
  return { gateTerms, nameProbes };
}

/** Which candidates the lane adds, and by which lane. */
export function bloomLane(candidates: readonly LaneCandidate[], gateTerms: readonly string[], nameProbes: readonly string[], probe: Probe): Map<string, Lane> {
  const out = new Map<string, Lane>();
  if (gateTerms.length === 0 && nameProbes.length === 0) return out;
  for (const c of candidates) {
    const level = clearanceScore(c.level);
    // The only filters ever handed to the probe: wholly at or below the level, of the current key and tokenizer.
    const readable = c.filters.filter((f) => clearanceScore(f.hi) <= level && f.keyId === probe.keyId && f.tokenizerVersion === probe.tokenizerVersion);
    const holds = (kind: Lane, term: string): boolean =>
      readable.some((f) => f.kind === kind && probe.contains(f.bits, probe.filterKey(kind, f.lo, f.hi), term));
    // Terms may sit in different readable bands: the node holds all of them at levels the asker may read.
    if (gateTerms.length > 0 && gateTerms.every((term) => holds("terms", term))) out.set(c.nodeId, "terms");
    else if (nameProbes.some((term) => holds("names", term))) out.set(c.nodeId, "names");
  }
  return out;
}
