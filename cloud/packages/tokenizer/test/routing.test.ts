// The shared routing vectors (Python generator) against the wasm build and its wrapper.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { beforeAll, describe, expect, it } from "vitest";
import { loadTokenizer, type FilterKind, type Tokenizer } from "../src/index.ts";

const repo = fileURLToPath(new URL("../../../../", import.meta.url));
const wasmPath = fileURLToPath(new URL("../wasm/swarm_tokenizer_bg.wasm", import.meta.url));

interface Routing {
  filter_keys: { routing_key_hex: string; kind: FilterKind; lo: string; hi: string; filter_key_hex: string }[];
  filters: { routing_key_hex: string; kind: FilterKind; lo: string; hi: string; bits: string; terms: string[]; absent: string[] }[];
}
const routing = JSON.parse(readFileSync(`${repo}shared/src/swarm_contracts/data/vectors/routing.json`, "utf8")) as Routing;

const hex = (bytes: Uint8Array) => Buffer.from(bytes).toString("hex");
const unhex = (s: string) => new Uint8Array(Buffer.from(s, "hex"));

let tokenizer: Tokenizer;
beforeAll(() => {
  tokenizer = loadTokenizer(new WebAssembly.Module(readFileSync(wasmPath)));
});

describe("routing vectors", () => {
  it("loadTokenizer returns the same instance", () => {
    expect(loadTokenizer(new WebAssembly.Module(readFileSync(wasmPath)))).toBe(tokenizer);
  });

  it("filter keys match", () => {
    expect(routing.filter_keys.length).toBeGreaterThanOrEqual(4);
    for (const c of routing.filter_keys) {
      expect(hex(tokenizer.filterKey(unhex(c.routing_key_hex), c.kind, c.lo, c.hi)), JSON.stringify(c)).toBe(c.filter_key_hex);
    }
  });

  it("filters built in Python answer alike here", () => {
    expect(routing.filters.length).toBeGreaterThan(0);
    for (const c of routing.filters) {
      const key = tokenizer.filterKey(unhex(c.routing_key_hex), c.kind, c.lo, c.hi);
      const bits = new Uint8Array(Buffer.from(c.bits, "base64url"));
      for (const t of c.terms) expect(tokenizer.contains(bits, key, t), t).toBe(true);
      for (const t of c.absent) expect(tokenizer.contains(bits, key, t), t).toBe(false);
    }
  });

  it("malformed filters are false, not a throw", () => {
    const c = routing.filters[0];
    if (!c) throw new Error("no filter vectors");
    const key = tokenizer.filterKey(unhex(c.routing_key_hex), c.kind, c.lo, c.hi);
    const bits = new Uint8Array(Buffer.from(c.bits, "base64url"));
    const wrongFormat = bits.slice();
    wrongFormat[0] = (wrongFormat[0] ?? 0) ^ 0xff;
    const term = c.terms[0] ?? "t";
    expect(tokenizer.contains(new Uint8Array(3), key, term)).toBe(false);
    expect(tokenizer.contains(new Uint8Array(0), key, term)).toBe(false);
    expect(tokenizer.contains(wrongFormat, key, term)).toBe(false);
  });

  it("rejects an unknown filter kind", () => {
    expect(() => tokenizer.filterKey(new Uint8Array(32), "other" as FilterKind, "A", "A")).toThrow();
  });

  it("gate terms keep identifiers in snake and kebab case, not camel case", () => {
    expect(tokenizer.gateTerms("where is getUserById defined")).not.toContain("getuserbyid");
    expect(tokenizer.gateTerms("where is get_user_by_id defined")).toContain("get_user_by_id");
  });
});
