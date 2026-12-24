// Pinned to shared/src/swarm_contracts/data/clearance_vectors.json, as
// shared/tests/test_clearance.py pins the Python Clearance.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { clearanceScore, InvalidClearanceError, MAX_CLEARANCE, MIN_CLEARANCE, parseClearance } from "../src/index.ts";
import { SCHEMA_DIR } from "../scripts/generate.ts";

interface Vectors {
  scores: Record<string, number>;
  ordering: [string, string][];
  normalises: Record<string, number>;
  rejects: string[];
  min_level: string;
  max_level: string;
}

const PATH = join(SCHEMA_DIR, "..", "src", "swarm_contracts", "data", "clearance_vectors.json");
const V = JSON.parse(readFileSync(PATH, "utf-8")) as Vectors;
const score = (raw: string): number => clearanceScore(parseClearance(raw));

describe("clearance", () => {
  it.each(Object.entries(V.scores))("%s scores %i", (level, expected) => {
    expect(score(level)).toBe(expected);
  });

  it.each(V.ordering)("%s < %s", (lower, higher) => {
    expect(score(lower)).toBeLessThan(score(higher));
  });

  it.each(Object.entries(V.normalises).filter(([raw]) => raw.trim() !== ""))("%j normalises to %i", (raw, expected) => {
    expect(score(raw)).toBe(expected);
  });

  it("has the vectors' bounds", () => {
    expect(MIN_CLEARANCE).toBe(V.min_level);
    expect(MAX_CLEARANCE).toBe(V.max_level);
    expect(clearanceScore(MAX_CLEARANCE)).toBe(701);
  });

  it.each(["", "   ", "AAA", ...V.rejects])("rejects %j", (bad) => {
    expect(() => parseClearance(bad)).toThrow(InvalidClearanceError);
  });
});
