// Runs the shared conformance vectors against the WebAssembly build, so the
// cloud and the PC are proven to agree. Run via scripts/wasm-test.sh.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const here = path.dirname(fileURLToPath(import.meta.url));
const pkgDir = process.env.WASM_PKG_DIR;
assert.ok(pkgDir, "WASM_PKG_DIR must point at the wasm-bindgen output (use scripts/wasm-test.sh)");

const wasm = createRequire(import.meta.url)(path.join(pkgDir, "swarm_tokenizer.js"));
const vectors = JSON.parse(readFileSync(path.join(here, "..", "vectors.json"), "utf8"));

const hex = (bytes) => Buffer.from(bytes).toString("hex");
const unhex = (s) => new Uint8Array(Buffer.from(s, "hex"));

test("version", () => {
  assert.equal(wasm.tokenizer_version(), vectors.tokenizer_version);
});

test("only the router-facing API is exported", () => {
  const names = Object.keys(wasm).filter((k) => typeof wasm[k] === "function" && !k.startsWith("__wbindgen")).sort();
  assert.deepEqual(names, [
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

test("query tokenisation matches the vectors", () => {
  assert.ok(vectors.tokenize.length >= 250);
  for (const c of vectors.tokenize) {
    assert.deepEqual(wasm.tokenize_query(c.input), c.query_terms, `terms for ${JSON.stringify(c.input)}`);
    assert.deepEqual(wasm.rare_query_terms(c.input), c.query_rare, `rare for ${JSON.stringify(c.input)}`);
  }
});

test("classifier matches the vectors", () => {
  for (const c of vectors.classify) {
    assert.equal(wasm.classify_term(c.term), c.rare, `classify ${JSON.stringify(c.term)}`);
  }
});

test("stable hash matches the vectors", () => {
  for (const c of vectors.stable_hash64) {
    assert.equal(wasm.stable_hash64(c.input).toString(16).padStart(16, "0"), c.hash, JSON.stringify(c.input));
  }
});

test("keyed hash matches the vectors", () => {
  assert.ok(vectors.keyed_hash.length >= 40);
  for (const c of vectors.keyed_hash) {
    assert.equal(hex(wasm.keyed_hash(unhex(c.key_hex), c.term)), c.hash, JSON.stringify(c.term));
  }
});

test("bloom membership over serialised filters matches the vectors", () => {
  for (const c of vectors.bloom) {
    const key = unhex(c.key_hex);
    const filter = unhex(c.serialized_hex);
    for (const t of c.present) assert.equal(wasm.bloom_contains(filter, key, t), true, `${c.name}: ${t}`);
    for (const t of c.absent) assert.equal(wasm.bloom_contains(filter, key, t), false, `${c.name}: ${t}`);
    for (const t of c.false_positives_in_probes) {
      assert.equal(wasm.bloom_contains(filter, key, t), true, `${c.name}: expected false positive ${t}`);
    }
  }
});

test("malformed filters throw", () => {
  for (const c of vectors.bloom_invalid) {
    assert.throws(() => wasm.bloom_contains(unhex(c.hex), new Uint8Array([1]), "t"), undefined, c.name);
  }
});

// The routing vectors of the shared contract (shared/src/swarm_contracts/data/vectors/routing.json):
// the per-band filter key and membership in filters built by the independent Python generator.
const routing = JSON.parse(
  readFileSync(path.join(here, "..", "..", "..", "..", "..", "shared", "src", "swarm_contracts", "data", "vectors", "routing.json"), "utf8"),
);
const unb64url = (s) => new Uint8Array(Buffer.from(s, "base64url"));

test("routing filter keys match the shared vectors", () => {
  assert.ok(routing.filter_keys.length >= 4);
  for (const c of routing.filter_keys) {
    assert.equal(hex(wasm.routing_filter_key(unhex(c.routing_key_hex), c.kind, c.lo, c.hi)), c.filter_key_hex, JSON.stringify(c));
  }
  assert.throws(() => wasm.routing_filter_key(new Uint8Array(32), "other", "A", "A"));
});

test("routing filters built in Python answer alike here", () => {
  for (const c of routing.filters) {
    const key = wasm.routing_filter_key(unhex(c.routing_key_hex), c.kind, c.lo, c.hi);
    const bits = unb64url(c.bits);
    for (const t of c.terms) assert.equal(wasm.bloom_contains(bits, key, t), true, t);
    for (const t of c.absent) assert.equal(wasm.bloom_contains(bits, key, t), false, t);
  }
});

test("gate terms and name entries", () => {
  assert.deepEqual(wasm.gate_terms("Which customer was invoice INV-2030-00417 issued to?"), ["inv-2030-00417"]);
  assert.deepEqual(wasm.gate_terms("flushNumbatCache"), []);
  assert.deepEqual(wasm.name_entries("Makefile"), ["makefile"]);
});
