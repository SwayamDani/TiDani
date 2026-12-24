// What the committed wasm/ was built from: the crate's TOKENIZER_VERSION and a SHA-256 over its
// sources (src/*.rs, Cargo.toml) and the Cargo.lock entries of its direct dependencies, whose
// Unicode tables change the output too. Printed as JSON; test/artifact.test.ts recomputes it, so
// a change to the crate without a rebuild of wasm/ fails the cloud's tests.
//
//   node source-hash.mjs <crate dir>

/* global Buffer, process */

import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

export function sourceHash(crateDir) {
  const hash = createHash("sha256");
  const add = (name, text) => hash.update(`${name}\0${String(Buffer.byteLength(text))}\0${text}`);
  const manifest = readFileSync(join(crateDir, "Cargo.toml"), "utf8");
  add("Cargo.toml", manifest);
  for (const file of readdirSync(join(crateDir, "src")).filter((f) => f.endsWith(".rs")).sort()) {
    add(`src/${file}`, readFileSync(join(crateDir, "src", file), "utf8"));
  }
  const deps = [...(manifest.split(/^\[dependencies\]$/m)[1] ?? "").split(/^\[/m)[0].matchAll(/^([A-Za-z0-9_-]+)\s*=/gm)].map((m) => m[1]).sort();
  const lock = readFileSync(join(crateDir, "..", "..", "Cargo.lock"), "utf8");
  for (const block of lock.split(/\n(?=\[\[package\]\])/)) {
    const name = /^name = "([^"]+)"$/m.exec(block)?.[1];
    const version = /^version = "([^"]+)"$/m.exec(block)?.[1];
    if (name !== undefined && deps.includes(name)) add(`lock/${name}`, version ?? "");
  }
  const version = Number(/pub const TOKENIZER_VERSION: u32 = (\d+);/.exec(readFileSync(join(crateDir, "src", "lib.rs"), "utf8"))?.[1]);
  return { tokenizer_version: version, sources_sha256: hash.digest("hex") };
}

if (process.argv[2] !== undefined) {
  process.stdout.write(`${JSON.stringify(sourceHash(process.argv[2]), null, 2)}\n`);
}
