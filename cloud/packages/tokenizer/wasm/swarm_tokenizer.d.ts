/* tslint:disable */
/* eslint-disable */
/**
 * [`crate::TOKENIZER_VERSION`].
 */
export function tokenizer_version(): number;
/**
 * Terms of a query, each once, in order.
 */
export function tokenize_query(text: string): string[];
/**
 * The identifier-like terms of a query, each once, in order.
 */
export function rare_query_terms(text: string): string[];
/**
 * [`crate::is_identifier_like`].
 */
export function classify_term(term: string): boolean;
/**
 * [`crate::keyed_hash`]: 16 bytes.
 */
export function keyed_hash(key: Uint8Array, term: string): Uint8Array;
/**
 * [`crate::term_hash64`] (a BigInt in JavaScript).
 */
export function stable_hash64(term: string): bigint;
/**
 * Whether a serialised filter contains a term (hashed with `key`). Throws if
 * the filter is malformed.
 */
export function bloom_contains(filter: Uint8Array, key: Uint8Array, term: string): boolean;
/**
 * [`crate::filter_key`]: the 32-byte key of one band's filter. `kind` is
 * `terms` or `names`; throws on anything else.
 */
export function routing_filter_key(routing_key: Uint8Array, kind: string, lo: string, hi: string): Uint8Array;
/**
 * [`crate::gate_terms`]: the terms a question is gated on, each once, in order.
 */
export function gate_terms(text: string): string[];
/**
 * [`crate::name_entries`]: what a file name puts in a names filter.
 */
export function name_entries(name: string): string[];

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
  readonly memory: WebAssembly.Memory;
  readonly bloom_contains: (a: number, b: number, c: number, d: number, e: number, f: number, g: number) => void;
  readonly classify_term: (a: number, b: number) => number;
  readonly gate_terms: (a: number, b: number, c: number) => void;
  readonly keyed_hash: (a: number, b: number, c: number, d: number, e: number) => void;
  readonly name_entries: (a: number, b: number, c: number) => void;
  readonly rare_query_terms: (a: number, b: number, c: number) => void;
  readonly routing_filter_key: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number) => void;
  readonly stable_hash64: (a: number, b: number) => bigint;
  readonly tokenize_query: (a: number, b: number, c: number) => void;
  readonly tokenizer_version: () => number;
  readonly __wbindgen_add_to_stack_pointer: (a: number) => number;
  readonly __wbindgen_export_0: (a: number, b: number) => number;
  readonly __wbindgen_export_1: (a: number, b: number, c: number, d: number) => number;
  readonly __wbindgen_export_2: (a: number, b: number, c: number) => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;
/**
* Instantiates the given `module`, which can either be bytes or
* a precompiled `WebAssembly.Module`.
*
* @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
*
* @returns {InitOutput}
*/
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
* If `module_or_path` is {RequestInfo} or {URL}, makes a request and
* for everything else, calls `WebAssembly.instantiate` directly.
*
* @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
*
* @returns {Promise<InitOutput>}
*/
export default function __wbg_init (module_or_path: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
