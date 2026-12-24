import { bloom_contains, gate_terms, initSync, name_entries, routing_filter_key, tokenizer_version } from "../wasm/swarm_tokenizer.js";

export type FilterKind = "terms" | "names";

export interface Tokenizer {
  /** TOKENIZER_VERSION of the loaded build. */
  readonly version: number;
  gateTerms(question: string): string[];
  nameEntries(baseName: string): string[];
  /** HMAC-SHA-256(routingKey, "swarm-routing-filter/v1" 0 kind 0 lo 0 hi), 32 bytes. */
  filterKey(routingKey: Uint8Array, kind: FilterKind, lo: string, hi: string): Uint8Array;
  /** Whether a serialised Bloom filter (wire bytes, header included) may hold `term` under `key`; false if the filter is malformed (never throws). */
  contains(filter: Uint8Array, key: Uint8Array, term: string): boolean;
}

let instance: Tokenizer | undefined;

/**
 * Instantiate once per isolate from a compiled module (in a Worker: `import wasm from ".../swarm_tokenizer_bg.wasm"`).
 * Later calls return the same instance. Nothing here logs: questions, terms and keys are sensitive.
 */
export function loadTokenizer(module: WebAssembly.Module): Tokenizer {
  if (instance) return instance;
  initSync({ module });
  instance = {
    version: tokenizer_version(),
    gateTerms: gate_terms,
    nameEntries: name_entries,
    filterKey: routing_filter_key,
    contains(filter, key, term) {
      try {
        return bloom_contains(filter, key, term);
      } catch {
        // A malformed filter from a node simply cannot match; the router must not fail on it.
        return false;
      }
    },
  };
  return instance;
}
