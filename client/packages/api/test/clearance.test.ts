import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import { canRead, clearanceLevels, clearanceScore, highestClearance } from "../src/clearance";

// The vectors every implementation is pinned to.
const vectors = JSON.parse(readFileSync(fileURLToPath(new URL("../../../../shared/src/swarm_contracts/data/clearance_vectors.json", import.meta.url)), "utf8")) as {
  scores: Record<string, number>;
  ordering: [string, string][];
  normalises: Record<string, number>;
  rejects: string[];
  max_level: string;
};

describe("clearance", () => {
  it("scores each level as the shared vectors do", () => {
    for (const [level, score] of Object.entries(vectors.scores)) expect(clearanceScore(level)).toBe(score);
    for (const [level, score] of Object.entries(vectors.normalises)) expect(clearanceScore(level)).toBe(score);
  });

  it("orders levels by rank, not alphabetically", () => {
    for (const [low, high] of vectors.ordering) {
      expect(canRead(high, low)).toBe(true);
      expect(canRead(low, high)).toBe(false);
    }
  });

  it("scores anything that is not a level as the lowest", () => {
    for (const bad of vectors.rejects) expect(clearanceScore(bad)).toBe(0);
  });

  it("lists the whole ladder, lowest first", () => {
    const all = clearanceLevels();
    expect(all).toHaveLength(702);
    expect(all.at(-1)).toBe(vectors.max_level);
    expect(clearanceLevels("B")).toEqual(["A", ...clearanceLevels("AZ").slice(1), "B"]);
    expect(highestClearance(["B", "AC", "Z"])).toBe("Z");
    expect(highestClearance([])).toBe("A");
  });
});
