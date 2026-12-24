// The generated zod schemas judge every routing vector as pydantic does
// (shared/tests/test_routing_vectors.py), and filter keying and Bloom probing
// match the pinned bytes, with an implementation written here from the spec.

import { createHmac } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import type { z } from "zod";
import { nodeRoutingV3 } from "../src/index.ts";
import { SCHEMA_DIR } from "../scripts/generate.ts";

interface Case {
  name: string;
  schema: string;
  frame: unknown;
  valid: boolean;
  parsed?: unknown;
}

interface FilterKeyVector {
  routing_key_hex: string;
  kind: string;
  lo: string;
  hi: string;
  filter_key_hex: string;
}

interface FilterVector {
  routing_key_hex: string;
  kind: string;
  lo: string;
  hi: string;
  m: number;
  k: number;
  terms: string[];
  absent: string[];
  bits: string;
}

const SCHEMAS: Record<string, z.ZodType> = {
  "node-routing-v3/node_profile_v3": nodeRoutingV3.NodeProfileV3Schema,
  "node-routing-v3/routing_key": nodeRoutingV3.RoutingKeySchema,
};

const VECTORS = join(SCHEMA_DIR, "..", "src", "swarm_contracts", "data", "vectors", "routing.json");
const vectors = JSON.parse(readFileSync(VECTORS, "utf-8")) as {
  filter_keys: FilterKeyVector[];
  filters: FilterVector[];
  cases: Case[];
};

function filterKey(routingKey: Buffer, kind: string, lo: string, hi: string): Buffer {
  const message = Buffer.concat([
    Buffer.from("swarm-routing-filter/v1"),
    Buffer.from([0]),
    Buffer.from(kind),
    Buffer.from([0]),
    Buffer.from(lo),
    Buffer.from([0]),
    Buffer.from(hi),
  ]);
  return createHmac("sha256", routingKey).update(message).digest();
}

const MASK = (1n << 64n) - 1n;

function probes(key: Buffer, term: string, m: number, k: number): number[] {
  const digest = createHmac("sha256", key).update(term, "utf8").digest();
  const h1 = digest.readBigUInt64BE(0);
  const h2 = digest.readBigUInt64BE(8) | 1n;
  return Array.from({ length: k }, (_, i) => Number(((h1 + BigInt(i) * h2) & MASK) % BigInt(m)));
}

function byteAt(bytes: Buffer, i: number): number {
  return bytes.readUInt8(i);
}

function build(key: Buffer, terms: string[], m: number, k: number): Buffer {
  const out = Buffer.alloc(6 + Math.ceil(m / 8));
  out.writeUInt8(1, 0);
  out.writeUInt8(k, 1);
  out.writeUInt32LE(m, 2);
  for (const term of terms) {
    for (const bit of probes(key, term, m, k)) out.writeUInt8(byteAt(out, 6 + (bit >> 3)) | (1 << (bit & 7)), 6 + (bit >> 3));
  }
  return out;
}

function contains(bits: Buffer, key: Buffer, term: string): boolean {
  const k = byteAt(bits, 1);
  const m = bits.readUInt32LE(2);
  return probes(key, term, m, k).every((bit) => (byteAt(bits, 6 + (bit >> 3)) & (1 << (bit & 7))) !== 0);
}

describe("routing frame vectors", () => {
  it.each(vectors.cases.map((c) => [c.name, c] as const))("%s", (_, c) => {
    const schema = SCHEMAS[c.schema];
    if (schema === undefined) throw new Error(`no schema for ${c.schema}`);
    const result = schema.safeParse(JSON.parse(JSON.stringify(c.frame)));
    if (c.valid) {
      expect(result.error).toBeUndefined();
      expect(result.data).toStrictEqual(c.parsed);
    } else {
      expect(result.success).toBe(false);
    }
  });
});

describe("filter keys", () => {
  it("has the pinned vectors", () => {
    expect(vectors.filter_keys.length).toBeGreaterThanOrEqual(4);
  });
  it.each(vectors.filter_keys.map((v) => [`${v.kind} ${v.lo}-${v.hi} ${v.routing_key_hex.slice(0, 4)}`, v] as const))(
    "%s",
    (_, v) => {
      expect(filterKey(Buffer.from(v.routing_key_hex, "hex"), v.kind, v.lo, v.hi).toString("hex")).toBe(v.filter_key_hex);
    },
  );
});

describe("bloom filters", () => {
  it.each(vectors.filters.map((v) => [`${v.kind} m=${String(v.m)} k=${String(v.k)}`, v] as const))("%s", (_, v) => {
    const key = filterKey(Buffer.from(v.routing_key_hex, "hex"), v.kind, v.lo, v.hi);
    const bits = Buffer.from(v.bits, "base64url");
    expect(build(key, v.terms, v.m, v.k).equals(bits)).toBe(true);
    for (const term of v.terms) expect(contains(bits, key, term)).toBe(true);
    for (const term of v.absent) expect(contains(bits, key, term)).toBe(false);
    const other = filterKey(Buffer.alloc(32, 0x5a), v.kind, v.lo, v.hi);
    expect(build(other, v.terms, v.m, v.k).equals(bits)).toBe(false);
  });
});
