import { describe, expect, it } from "vitest";
import { parse } from "../src/rewrite.ts";

const as = (queryType: string): string => JSON.stringify({ queries: ["q"], query_type: queryType });

describe("broad needs a coverage cue", () => {
  it("a fact question the model calls broad is a search", () => {
    for (const q of [
      "What was Q3 revenue?",
      "How many chain-of-thought exemplars were enough to prompt PaLM 540B?",
      "In the payroll ledger, what is the total amount for the East region?",
      "Who reviews departures from that figure, and where are they recorded?",
    ]) expect(parse(as("broad"), q)).toMatchObject({ queryType: "search", forcedBroad: false });
  });

  it("a coverage question is broad whatever the model says", () => {
    const q = "Summarize all the documents in the folder";
    expect(parse(as("broad"), q)).toMatchObject({ queryType: "broad", forcedBroad: false });
    expect(parse(as("search"), q)).toMatchObject({ queryType: "broad", forcedBroad: true });
    expect(parse("not json", "Give me a cheat sheet for every lecture")).toMatchObject({ queryType: "broad" });
  });

  it("aggregate and keyword labels stand", () => {
    expect(parse(as("aggregate"), "total sales per region")).toMatchObject({ queryType: "aggregate" });
    expect(parse(as("keyword"), "retry limit")).toMatchObject({ queryType: "keyword" });
  });
});
