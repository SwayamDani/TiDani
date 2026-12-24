// The generated files match the snapshots in shared/schema/, as the Python
// snapshot test pins those to the pydantic models. Together: no drift.

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { generateAll } from "../scripts/generate.ts";

describe("generated contracts", () => {
  it.each([...generateAll()])("%s is current", (path, text) => {
    expect(readFileSync(path, "utf-8"), "run `pnpm --filter @swarm/contracts generate` and commit").toBe(text);
  });
});
