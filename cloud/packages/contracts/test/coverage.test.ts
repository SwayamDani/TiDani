import { describe, expect, it } from "vitest";
import { COVERAGE_CUES, coverageCueOf, DEADLINE_MS, HARD_CEILING_MS, IDLE_GRACE_MS } from "../src/index.ts";

describe("coverage cues", () => {
  it.each([
    "give me a detailed cheat sheet covering each and every topic",
    "a study guide of every lecture",
    "summarize everything we covered",
  ])("recognises %s", (q) => { expect(coverageCueOf(q)).not.toBeNull(); });

  it.each(["What is the refund policy?", "every member listed in the Q3 footnote", "all new hires in March"])("ignores %s", (q) => {
    expect(coverageCueOf(q)).toBeNull();
  });

  it("judges a long prompt by its end", () => {
    const pasted = `${"every lecture and all the chapters. ".repeat(60)}${"Please answer plainly. ".repeat(20)}`;
    expect(coverageCueOf(`${pasted}What is the refund policy?`)).toBeNull();
    expect(coverageCueOf(`${pasted}Now write a study guide.`)).not.toBeNull();
    expect(COVERAGE_CUES.length).toBeGreaterThan(5);
  });

  it("streaming limits sit above the deadlines", () => {
    expect(IDLE_GRACE_MS).toBe(90_000);
    expect(HARD_CEILING_MS).toBe(900_000);
    expect(HARD_CEILING_MS).toBeGreaterThan(DEADLINE_MS.deep);
  });
});
