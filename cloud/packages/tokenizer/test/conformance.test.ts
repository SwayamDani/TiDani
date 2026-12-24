// Ports node/crates/tokenizer/tests/wasm/conformance.test.mjs: the shared vectors against the
// committed build, so the cloud and the PC are proven to agree.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { beforeAll, describe, expect, it } from "vitest";
import * as glue from "../wasm/swarm_tokenizer.js";
import { loadTokenizer, type Tokenizer } from "../src/index.ts";

const crateDir = fileURLToPath(new URL("../../../../node/crates/tokenizer/", import.meta.url));
const wasmPath = fileURLToPath(new URL("../wasm/swarm_tokenizer_bg.wasm", import.meta.url));

interface Vectors {
  tokenizer_version: number;
  tokenize: { input: string; query_terms: string[]; query_rare: string[] }[];
  classify: { term: string; rare: boolean }[];
  stable_hash64: { input: string; hash: string }[];
  keyed_hash: { key_hex: string; term: string; hash: string }[];
  bloom: { name: string; key_hex: string; serialized_hex: string; present: string[]; absent: string[]; false_positives_in_probes: string[] }[];
  bloom_invalid: { name: string; hex: string }[];
}
const vectors = JSON.parse(readFileSync(`${crateDir}tests/vectors.json`, "utf8")) as Vectors;

const hex = (bytes: Uint8Array) => Buffer.from(bytes).toString("hex");
const unhex = (s: string) => new Uint8Array(Buffer.from(s, "hex"));

let tokenizer: Tokenizer;
beforeAll(() => {
  tokenizer = loadTokenizer(new WebAssembly.Module(readFileSync(wasmPath)));
});

describe("wasm conformance", () => {
  it("version", () => {
    expect(glue.tokenizer_version()).toBe(vectors.tokenizer_version);
    expect(tokenizer.version).toBe(vectors.tokenizer_version);
  });

  it("only the router-facing API is exported", () => {
    const names = Object.entries(glue)
      .filter(([k, v]) => typeof v === "function" && !k.startsWith("__wbindgen") && k !== "default" && k !== "initSync")
      .map(([k]) => k)
      .sort();
    expect(names).toEqual([
      "bloom_contains",
      "classify_term",
      "gate_terms",
      "keyed_hash",
      "name_entries",
      "rare_query_terms",
      "routing_filter_key",
      "stable_hash64",
      "tokenize_query",
      "tokenizer_version",
    ]);
  });

  it("query tokenisation matches the vectors", () => {
    expect(vectors.tokenize.length).toBeGreaterThanOrEqual(250);
    for (const c of vectors.tokenize) {
      expect(glue.tokenize_query(c.input), `terms for ${JSON.stringify(c.input)}`).toEqual(c.query_terms);
      expect(glue.rare_query_terms(c.input), `rare for ${JSON.stringify(c.input)}`).toEqual(c.query_rare);
    }
  });

  it("classifier matches the vectors", () => {
    for (const c of vectors.classify) expect(glue.classify_term(c.term), `classify ${JSON.stringify(c.term)}`).toBe(c.rare);
  });

  it("stable hash matches the vectors", () => {
    for (const c of vectors.stable_hash64) {
      expect(glue.stable_hash64(c.input).toString(16).padStart(16, "0"), JSON.stringify(c.input)).toBe(c.hash);
    }
  });

  it("keyed hash matches the vectors", () => {
    expect(vectors.keyed_hash.length).toBeGreaterThanOrEqual(40);
    for (const c of vectors.keyed_hash) expect(hex(glue.keyed_hash(unhex(c.key_hex), c.term)), JSON.stringify(c.term)).toBe(c.hash);
  });

  it("bloom membership over serialised filters matches the vectors", () => {
    for (const c of vectors.bloom) {
      const key = unhex(c.key_hex);
      const filter = unhex(c.serialized_hex);
      for (const t of c.present) expect(tokenizer.contains(filter, key, t), `${c.name}: ${t}`).toBe(true);
      for (const t of c.absent) expect(tokenizer.contains(filter, key, t), `${c.name}: ${t}`).toBe(false);
      for (const t of c.false_positives_in_probes) expect(tokenizer.contains(filter, key, t), `${c.name}: expected false positive ${t}`).toBe(true);
    }
  });

  it("malformed filters throw in the glue and read as false through the wrapper", () => {
    for (const c of vectors.bloom_invalid) {
      expect(() => glue.bloom_contains(unhex(c.hex), new Uint8Array([1]), "t"), c.name).toThrow();
      expect(tokenizer.contains(unhex(c.hex), new Uint8Array([1]), "t"), c.name).toBe(false);
    }
  });

  it("gate terms and name entries", () => {
    expect(tokenizer.gateTerms("Which customer was invoice INV-2030-00417 issued to?")).toEqual(["inv-2030-00417"]);
    expect(tokenizer.gateTerms("flushNumbatCache")).toEqual([]);
    expect(tokenizer.nameEntries("Makefile")).toEqual(["makefile"]);
  });
});
