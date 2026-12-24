// Fixtures shared by the cloud packages' tests.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

/** shared/src/swarm_contracts/data/vectors: the files the Python and TypeScript tests both pass. */
export const VECTORS_DIR = fileURLToPath(
  new URL("../../../../shared/src/swarm_contracts/data/vectors/", import.meta.url),
);

/** One vector file, as parsed JSON. The caller states its shape. */
export function vectors(name: string): unknown {
  return JSON.parse(readFileSync(`${VECTORS_DIR}${name}.json`, "utf-8"));
}
