// Building what a node sends for routing (RFC 0002 §9.3) in TypeScript, from the wire format in
// node/crates/tokenizer/README.md and with node:crypto, so a test needs no tokenizer to make a
// filter, and the Worker's tokenizer (wasm) is checked against an independent writer.

import { createHmac } from "node:crypto";
import { decodeBase64Url, nodeRoutingV3 } from "@swarm/contracts";
import { toBase64Url } from "@swarm/crypto";
import { loadTokenizer, type Tokenizer } from "@swarm/tokenizer";
import tokenizerWasm from "@swarm/tokenizer/swarm_tokenizer_bg.wasm";

export type Kind = "terms" | "names";

/** The tokenizer as RouterDO loads it. */
export const tokenizer = (): Tokenizer => loadTokenizer(tokenizerWasm);

export const hex = (bytes: Uint8Array): string => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
export const unhex = (text: string): Uint8Array => Uint8Array.from(text.match(/../g) ?? [], (b) => parseInt(b, 16));
export const b64url = (bytes: Uint8Array): string => toBase64Url(bytes);
export const bytesOf = (text: string): Uint8Array => {
  const raw = decodeBase64Url(text);
  if (raw === undefined) throw new Error("not base64url");
  return raw;
};

/** HMAC-SHA-256(routing_key, "swarm-routing-filter/v1" 0 kind 0 lo 0 hi). */
export function filterKey(routingKey: Uint8Array, kind: Kind, lo: string, hi: string): Uint8Array {
  const message = Buffer.concat([Buffer.from("swarm-routing-filter/v1"), Buffer.from([0]), Buffer.from(kind), Buffer.from([0]), Buffer.from(lo), Buffer.from([0]), Buffer.from(hi)]);
  return new Uint8Array(createHmac("sha256", routingKey).update(message).digest());
}

const MASK = (1n << 64n) - 1n;

/** Probe i of a term: (h1 + i*h2) mod 2^64 mod m, from the first 16 bytes of HMAC-SHA-256(filter key, term). */
function probes(key: Uint8Array, term: string, m: number, k: number): number[] {
  const digest = createHmac("sha256", key).update(term, "utf8").digest();
  const h1 = digest.readBigUInt64BE(0);
  const h2 = digest.readBigUInt64BE(8) | 1n;
  return Array.from({ length: k }, (_, i) => Number(((h1 + BigInt(i) * h2) & MASK) % BigInt(m)));
}

/** A Bloom filter in the wire format: version 1, k, m (u32 LE), then ceil(m/8) bytes. */
export function bloom(key: Uint8Array, terms: readonly string[], m: number, k: number): Uint8Array {
  const out = new Uint8Array(6 + Math.ceil(m / 8));
  out[0] = 1;
  out[1] = k;
  new DataView(out.buffer).setUint32(2, m, true);
  for (const term of terms) {
    for (const bit of probes(key, term, m, k)) out[6 + (bit >> 3)] = (out[6 + (bit >> 3)] ?? 0) | (1 << (bit & 7));
  }
  return out;
}

export interface FilterOptions {
  /** The key id the frame carries (default: `keyId`). */
  readonly keyId?: string;
  readonly tokenizerVersion?: number;
  readonly m?: number;
  readonly k?: number;
}

export interface BandSpec {
  readonly lo: string;
  readonly hi: string;
  /** Centroids as unit vectors along these axes of a 4-dimensional space; at least one unless there is a filter. */
  readonly axes?: readonly number[];
  readonly terms?: readonly string[];
  readonly names?: readonly string[];
}

export interface ProfileOptions extends FilterOptions {
  readonly model?: string;
}

/** An int8 unit vector along `axis` of 4, in base64url as the aligner sends it. */
export const along = (axis: number): string => b64url(Uint8Array.from([0, 1, 2, 3], (i) => (i === axis ? 127 : 0)));

/**
 * A valid node_profile v3 frame built under routing key `key` (id `keyId`): each band's filters
 * are keyed as the Rust node keys them. Parsed by the contract's own schema, so a test never
 * sends what a node could not.
 */
export function profileV3(key: Uint8Array, keyId: string, bands: readonly BandSpec[], tokenizerVersion: number, options: ProfileOptions = {}): nodeRoutingV3.NodeProfileV3 {
  const filter = (kind: Kind, band: BandSpec, terms: readonly string[]) => {
    const m = options.m ?? 2048, k = options.k ?? 7;
    return {
      key_id: options.keyId ?? keyId, tokenizer_version: options.tokenizerVersion ?? tokenizerVersion, m, k,
      bits: b64url(bloom(filterKey(key, kind, band.lo, band.hi), terms, m, k)),
    };
  };
  return nodeRoutingV3.NodeProfileV3Schema.parse({
    v: 3, type: "node_profile", model: options.model ?? "m", dimension: 4,
    bands: bands.map((b) => ({
      lo: b.lo, hi: b.hi, centroids: (b.axes ?? []).map((axis) => ({ c: along(axis), n: 20 })),
      terms: b.terms === undefined ? null : filter("terms", b, b.terms),
      names: b.names === undefined ? null : filter("names", b, b.names),
    })),
  });
}
