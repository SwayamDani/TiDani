import { readFileSync, statSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { sourceHash } from "../scripts/source-hash.mjs";
import { loadTokenizer } from "../src/index.ts";

const wasmDir = fileURLToPath(new URL("../wasm/", import.meta.url));
const crateDir = fileURLToPath(new URL("../../../../node/crates/tokenizer", import.meta.url));
const source = JSON.parse(readFileSync(`${wasmDir}SOURCE.json`, "utf8")) as { tokenizer_version: number; sources_sha256: string };

describe("committed wasm artifact", () => {
  it("was built from the current crate sources", () => {
    expect(
      source,
      "the crate changed: run cloud/packages/tokenizer/scripts/build-wasm.sh",
    ).toEqual(sourceHash(crateDir));
  });

  it("reports the version of SOURCE.json and of the shared vectors", () => {
    const vectors = JSON.parse(readFileSync(`${crateDir}/tests/vectors.json`, "utf8")) as { tokenizer_version: number };
    const tokenizer = loadTokenizer(new WebAssembly.Module(readFileSync(`${wasmDir}swarm_tokenizer_bg.wasm`)));
    expect(tokenizer.version).toBe(source.tokenizer_version);
    expect(tokenizer.version).toBe(vectors.tokenizer_version);
  });

  it("stays under 1 MiB so growth is noticed", () => {
    expect(statSync(`${wasmDir}swarm_tokenizer_bg.wasm`).size).toBeLessThan(1024 * 1024);
  });
});
