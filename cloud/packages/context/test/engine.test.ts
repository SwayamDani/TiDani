// The context engine's stages (P6.5): each a pure function of chunks and the question.

import { parseClearance } from "@swarm/contracts";
import { describe, expect, it } from "vitest";
import {
  checkCitations, compress, contextOptions, coverage, cover, cutBelow, dedupe, edges, MIN_KEPT, mmr, segments, terms,
} from "../src/engine.ts";
import type { Ranked } from "../src/retrieve.ts";
import type { Chunk } from "../src/session.ts";
import { NODES } from "./fakes.ts";

const NODE = { nodeId: NODES.a, name: "node-a" };

function chunk(text: string, o: { source?: string; id?: string; score?: number; vertical?: Chunk["vertical"]; node?: string } = {}): Chunk {
  return {
    text, score: o.score ?? 0.5, source: o.source ?? "doc.md", nodeId: o.node ?? NODES.a, nodeName: "node-a",
    chunkId: o.id ?? `${o.source ?? "doc.md"}#${text.slice(0, 12)}`, level: parseClearance("A"), vertical: o.vertical ?? "text", metadata: {}, match: null,
  };
}

describe("the flags", () => {
  it("are off unless named, with the default τ and budget", () => {
    const o = contextOptions({});
    expect(o.stages.size).toBe(0);
    expect(o.cutTau).toBe(0.3);
    expect(o.evidenceTokens).toBeNull();
    expect([o.weakMinScore, o.weakUnjudged]).toEqual([0.5, "drop"]);
  });

  it("take the weak-result minimum score and what to do with unjudged ones", () => {
    expect(contextOptions({ CONTEXT_WEAK_MIN_SCORE: " 0.8 ", CONTEXT_WEAK_UNJUDGED: "keep" })).toMatchObject({ weakMinScore: 0.8, weakUnjudged: "keep" });
    expect(contextOptions({ CONTEXT_WEAK_MIN_SCORE: "-2" }).weakMinScore).toBe(-2); // any finite number
    expect(contextOptions({ CONTEXT_WEAK_MIN_SCORE: "", CONTEXT_WEAK_UNJUDGED: "" })).toMatchObject({ weakMinScore: 0.5, weakUnjudged: "drop" });
  });

  it("take a list of stages and the two numbers", () => {
    const o = contextOptions({ CONTEXT_STAGES: " dedupe, cover ,mmr", CONTEXT_CUT_TAU: "0.5", CONTEXT_EVIDENCE_TOKENS: "2000" });
    expect([...o.stages]).toEqual(["dedupe", "cover", "mmr"]);
    expect([o.cutTau, o.evidenceTokens]).toEqual([0.5, 2000]);
  });

  it.each([
    [{ CONTEXT_STAGES: "dedupe,rerankk" }], [{ CONTEXT_CUT_TAU: "2" }], [{ CONTEXT_CUT_TAU: "x" }], [{ CONTEXT_EVIDENCE_TOKENS: "0" }],
    [{ CONTEXT_EVIDENCE_TOKENS: "10.5" }], [{ CONTEXT_WEAK_MIN_SCORE: "high" }], [{ CONTEXT_WEAK_MIN_SCORE: "Infinity" }],
    [{ CONTEXT_WEAK_UNJUDGED: "maybe" }], [{ CONTEXT_WEAK_UNJUDGED: "KEEP" }],
  ])("refuse a misconfiguration: %j", (vars) => {
    expect(() => contextOptions(vars)).toThrow(RangeError);
  });
});

describe("terms and sentences", () => {
  it("drop stopwords and short words, stem endings, and keep numbers and versions whole", () => {
    expect([...terms("How many days are carried over? Firmware 3.2.1 fixed it in 2025.")].sort())
      .toEqual(["2025", "3.2.1", "carri", "days", "firmwa", "fixed"].map((t) => t).sort());
    expect(terms("passwords") ).toEqual(terms("password"));
  });

  it("split into sentences and lines whose concatenation is the text", () => {
    const text = "# Title\n\nOne sentence. Another one!  And a third?\n- a bullet";
    expect(segments(text).map((p) => p.text + p.sep).join("")).toBe(text);
    expect(segments(text).map((p) => p.text)).toEqual(["# Title", "One sentence.", "Another one!", "And a third?", "- a bullet"]);
  });
});

describe("dedupe", () => {
  const policy = "Passwords are at least 14 characters long. Every account uses a hardware security key.";

  it("drops a sentence a better chunk already gave, and a chunk with nothing new", () => {
    const out = dedupe([
      chunk(`${policy} Laptops are replaced every four years.`, { source: "policy.md" }),
      chunk(`Can I use a short password? No. ${policy} Install software only from the catalogue.`, { source: "faq.md" }),
      chunk(policy, { source: "copy.md" }),
    ]);
    expect(out.map((c) => c.source)).toEqual(["policy.md", "faq.md"]);
    expect(out[1]?.text).toBe("Can I use a short password? No. Install software only from the catalogue.");
  });

  it("leaves short sentences, and tables, alone", () => {
    const rows = chunk("customer=Rotterdam, contract=240000", { vertical: "tabular" });
    const out = dedupe([chunk("## Holidays\nUp to 5 days carry over."), chunk("## Holidays\nThe rest lapse on 31 March."), rows, rows]);
    expect(out).toHaveLength(4);
    expect(out[1]?.text).toContain("## Holidays");
  });
});

describe("cut", () => {
  const scored = [0.9, 0.8, 0.5, 0.3, 0.2, 0.05].map((score, i) => chunk(`chunk ${String(i)}`, { score, id: String(i) }));

  it("keeps reranked chunks at τ × the best or above, and always the first few", () => {
    expect(cutBelow(scored, 0.3, true).map((c) => c.chunkId)).toEqual(["0", "1", "2", "3"]);
    expect(cutBelow(scored, 0.99, true)).toHaveLength(MIN_KEPT);
  });

  it("cuts nothing that a cross-encoder did not score", () => {
    expect(cutBelow(scored, 0.3, false)).toHaveLength(scored.length);
  });
});

describe("cover", () => {
  it("puts each sub-question's best chunk first, even one the cut dropped", () => {
    const lens = chunk("Ostrava Optics supplies the lens.", { id: "lens" });
    const terms_ = chunk("Payment terms are net 45 days.", { id: "terms" });
    const other = chunk("The camera weighs 210 g.", { id: "other" });
    const lists: Ranked[] = [
      { node: NODE, chunks: [other, lens], query: "who supplies the lens", matchState: null },
      { node: NODE, chunks: [terms_], query: "payment terms", matchState: null },
    ];
    const pool = [other, lens, terms_];
    const { chunks, pinned } = cover([other], pool, lists);
    expect(chunks.map((c) => c.chunkId)).toEqual(["other", "terms"]);
    expect(pinned).toBe(2);
    // "other" is the first query's best (it led that list), so it is pinned too, in rank order.
    const second = cover([lens], pool, lists);
    expect(second.chunks.map((c) => c.chunkId)).toEqual(["other", "terms", "lens"]);
  });
});

describe("mmr", () => {
  it("lets a different document in before the same one's second chunk", () => {
    const a1 = chunk("The Tern 3 weighs 210 g and lasts 4.5 hours.", { source: "tern3.md", id: "a1" });
    const a2 = chunk("The Tern 3 sensor is 640 by 512 pixels.", { source: "tern3.md", id: "a2" });
    const b1 = chunk("Kraków Lens Works made the chalcogenide glass.", { source: "tern2.md", id: "b1" });
    expect(mmr([a1, a2, b1]).map((c) => c.chunkId)).toEqual(["a1", "b1", "a2"]);
  });

  it("leaves the pinned chunks first", () => {
    const xs = ["x", "y", "z"].map((id) => chunk(`same words ${id}`, { id }));
    expect(mmr(xs, 2).slice(0, 2).map((c) => c.chunkId)).toEqual(["x", "y"]);
  });
});

describe("compress", () => {
  const notes = [
    "# Operations meeting notes", "", "## 9 October",
    "The stock count in Riga found 14 units without labels. They were relabelled the same day.",
    "Sales wants demo units for three visits. Discussion about how long customers may keep a demo unit.",
    "Decision: a customer may borrow a demo unit for 14 days. Longer loans need the head of sales.",
    "## 16 October", "The finance team moves to the third floor. Facilities will label boxes. Platform asked for two monitors.",
    "Support raised that customers wait too long for a first reply on Friday evenings. The fire drill is on 12 November.",
  ].join("\n");

  it("keeps a long chunk's matching sentences, their neighbours and its headings", () => {
    const [out] = compress([chunk(notes)], terms("How long may a customer borrow a demo unit?"));
    expect(out?.text).toContain("borrow a demo unit for 14 days");
    expect(out?.text).toContain("## 9 October");
    expect(out?.text).not.toContain("third floor");
    expect((out?.text.length ?? 0) < notes.length).toBe(true);
  });

  it("keeps whole a chunk with nothing matching, a short one, and a table", () => {
    const rows = chunk(`${"row ".repeat(200)}demo`, { vertical: "tabular" });
    const out = compress([chunk(notes), chunk("A demo unit."), rows], terms("parking policy"));
    expect(out[0]?.text).toBe(notes);
    expect(out.slice(1)).toEqual([chunk("A demo unit."), rows]);
  });
});

describe("order", () => {
  it("puts the best at both ends", () => {
    expect(edges([1, 2, 3, 4, 5, 6])).toEqual([1, 3, 5, 6, 4, 2]);
    expect(edges([1])).toEqual([1]);
  });
});

describe("gate", () => {
  it("measures how much of the question the evidence holds", () => {
    const evidence = [chunk("Expenses above an amount of 500 euros need approval from finance.")];
    expect(coverage("Above what amount does an expense need approval from finance?", evidence)).toBe(1);
    expect(coverage("What is the company's parking policy?", evidence)).toBe(0);
    expect(coverage("What?", evidence)).toBe(1); // nothing to look for
  });
});

describe("citecheck", () => {
  const docs = [chunk("The Tern 3 weighs 210 g."), chunk("Payment terms are net 45 days.")];

  it("keeps a citation its sentence shares a term with, and drops one past the documents or unrelated", () => {
    const { text, removed } = checkCitations("It weighs 210 g [1]. Terms are net 45 days [2][1]. Also [3].", docs);
    expect(text).toBe("It weighs 210 g [1]. Terms are net 45 days [2]. Also.");
    expect(removed).toBe(2);
  });
});
