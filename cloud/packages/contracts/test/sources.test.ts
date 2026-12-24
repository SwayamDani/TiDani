// displaySource and resultMatch judge every shared vector as the Python reference does
// (shared/tests/test_sources.py).

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { displaySource, resultMatch } from "../src/index.ts";
import { SCHEMA_DIR } from "../scripts/generate.ts";

interface Case {
  name: string;
  source: string;
  rel_path: string | null;
  expected: string;
}

const VECTORS = join(SCHEMA_DIR, "..", "src", "swarm_contracts", "data", "vectors", "sources.json");
const { cases } = JSON.parse(readFileSync(VECTORS, "utf-8")) as { cases: Case[] };

describe("display source vectors", () => {
  it.each(cases.map((c) => [c.name, c] as const))("%s", (_, c) => {
    expect(displaySource(c.source, c.rel_path)).toBe(c.expected);
  });

  it("treats an omitted rel path as none", () => {
    expect(displaySource("/home/alice/a/b.txt")).toBe("b.txt");
  });
});

describe("resultMatch", () => {
  it("reads match and weak, and nothing else", () => {
    expect(resultMatch({ match: "match" })).toBe("match");
    expect(resultMatch({ match: "weak" })).toBe("weak");
    expect(resultMatch({ match: "no_match" })).toBeNull();
    expect(resultMatch({})).toBeNull();
    expect(resultMatch({ match: 1 })).toBeNull();
  });
});
