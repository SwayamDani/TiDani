// The RFC's non-negotiable rules first (§10.4), then the algorithm (§10.3).

import { MAX_NODES_PER_SESSION, parseClearance } from "@swarm/contracts";
import { describe, expect, it } from "vitest";
import {
  assign, auditShare, betaSample, budgetFor, type Candidate, type Cluster, type Lane, DEFAULTS, fileTypeMatch, impliedFileTypes, mayTurnOn, mentionsFile,
  MAX_CLUSTERS, mustTurnOff, type ProfileBand, recall, type Random, readableCentroids, route, type RouteInput, settledBudget, shouldExpand,
  type Tally, warmth, wilsonLower,
} from "../src/index.ts";

/** A seeded uniform source (mulberry32): the same route every run. */
function seeded(seed: number): Random {
  let s = seed;
  return () => {
    s = (s + 0x6d2b79f5) | 0;
    let t = Math.imul(s ^ (s >>> 15), 1 | s);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const QUESTION = [1, 0];

/** A band at the bottom of the ladder about `vector`: any asker may read it. */
const about = (vector: number[], hi = "A"): ProfileBand[] => [{ hi: parseClearance(hi), centroids: [vector] }];

const node = (nodeId: string, overrides: Partial<Candidate> = {}): Candidate => ({
  nodeId, level: parseClearance("C"), teams: [], profile: about([0, 1]), written: null, bands: [], cited: 0, missed: 0, onTime: null, ...overrides,
});

const nodes = (n: number, overrides: Partial<Candidate> = {}) => Array.from({ length: n }, (_, i) => node(`n${String(i)}`, overrides));

const input = (candidates: Candidate[], overrides: Partial<RouteInput> = {}): RouteInput => ({
  question: QUESTION, askerTeams: [], teamDescriptions: new Map(), mentionsSource: false, fileTypes: [], candidates, ...overrides,
});

describe("§10.4: routing only narrows", () => {
  it("never returns a node it wasn't given, however the draws fall", () => {
    const candidates = nodes(50);
    const eligible = new Set(candidates.map((c) => c.nodeId));
    for (let seed = 0; seed < 200; seed++) {
      for (const id of route(input(candidates), DEFAULTS, seeded(seed)).nodeIds) expect(eligible.has(id)).toBe(true);
    }
  });

  it("reads no band above the asker's level on that node, in the score or the choice", () => {
    const secret = { lo: parseClearance("M"), hi: parseClearance("ZZ"), files: { ".csv": 100 } };
    const open = { lo: parseClearance("A"), hi: parseClearance("C"), files: { ".csv": 1, ".md": 3 } };
    expect(fileTypeMatch(node("n", { bands: [secret] }), [".csv"])).toBe(0);
    expect(fileTypeMatch(node("n", { bands: [open, secret] }), [".csv"])).toBe(0.25);
    // Read at the node's own grant, not the asker's highest anywhere.
    expect(fileTypeMatch(node("n", { level: parseClearance("ZZ"), bands: [open, secret] }), [".csv"])).toBeGreaterThan(0.9);
  });

  it("scores a node with a band above the asker's level as if the band weren't there", () => {
    const secret = { lo: parseClearance("M"), hi: parseClearance("ZZ"), files: { ".csv": 100 } };
    const asked = (bands: Candidate["bands"]) => {
      const held = route(input([node("a", { bands }), ...nodes(20)], { fileTypes: [".csv"] }), DEFAULTS, seeded(7));
      return held.scores.get("a");
    };
    expect(asked([secret])).toBe(asked([]));
  });
});

describe("§10.4: a profile above the asker's level", () => {
  const candidates = (profile: ProfileBand[], overrides: Partial<Candidate> = {}) => [node("target", { profile, ...overrides }), ...nodes(20)];
  const scoreOf = (profile: ProfileBand[], overrides: Partial<Candidate> = {}) =>
    route(input(candidates(profile, overrides)), DEFAULTS, seeded(7)).scores.get("target");

  it("reads a band only if all of it is at or below the level on that node", () => {
    const level = parseClearance("C");
    expect(readableCentroids(node("n", { level, profile: about([1, 0], "C") }))).toHaveLength(1);
    expect(readableCentroids(node("n", { level, profile: about([1, 0], "D") }))).toHaveLength(0);
    expect(readableCentroids(node("n", { level, profile: about([1, 0], "ZZ") }))).toHaveLength(0);
  });

  it("changes neither score nor choice when a matching band sits above the level", () => {
    const secret = about(QUESTION, "ZZ");
    const open = about([0, 1]);
    expect(scoreOf([...open, ...secret])).toBe(scoreOf(open));
    const route_ = (profile: ProfileBand[]) => route(input(candidates(profile)), DEFAULTS, seeded(7)).nodeIds;
    expect(route_([...open, ...secret])).toEqual(route_(open));
  });

  it("doesn't reach an asker through a teammate's node either", () => {
    const team = (profile: ProfileBand[]) => route(input([
      node("mine", { teams: ["t"] }), node("teammate", { teams: ["t"], profile }), ...nodes(20),
    ]), DEFAULTS, seeded(7)).scores.get("mine");
    expect(team([...about([0, 1]), ...about(QUESTION, "ZZ")])).toBe(team(about([0, 1])));
  });

  it("counts a node whose only band is above the level as cold, so it isn't judged on it", () => {
    const hidden = nodes(20, { profile: about(QUESTION, "ZZ") });
    expect(route(input(hidden), DEFAULTS, seeded(1)).full).toBe("too_cold");
  });
});

describe("descriptions", () => {
  const scored = (candidate: Candidate, overrides: Partial<RouteInput> = {}) =>
    route(input([candidate, ...nodes(20)], overrides), DEFAULTS, seeded(7)).scores.get(candidate.nodeId) ?? 0;

  it("needs nobody to write one: the profile alone matches", () => {
    expect(scored(node("a", { profile: about(QUESTION) }))).toBeGreaterThan(scored(node("a", { profile: about([0, 1]) })));
  });

  it("builds on a written description rather than replacing the profile", () => {
    const weak = node("a", { profile: about([0, 1]) });
    expect(scored({ ...weak, written: QUESTION })).toBeGreaterThan(scored(weak));
    // Stale words can't hide what the node really holds.
    expect(scored(node("a", { profile: about(QUESTION), written: [0, 1] }))).toBe(scored(node("a", { profile: about(QUESTION) })));
  });

  it("uses a team's written description, and describes a team without one by its nodes", () => {
    const member = node("a", { teams: ["t"], profile: about([0, 1]) });
    expect(scored(member, { teamDescriptions: new Map([["t", QUESTION]]) })).toBeGreaterThan(scored(member));
    const teammate = node("b", { teams: ["t"], profile: about(QUESTION) });
    const withTeammate = route(input([member, teammate, ...nodes(20)]), DEFAULTS, seeded(7)).scores.get("a") ?? 0;
    expect(withTeammate).toBeGreaterThan(scored(member));
  });
});

describe("the algorithm", () => {
  it("asks everyone when the prompt names a file", () => {
    const r = route(input(nodes(20), { mentionsSource: true }), DEFAULTS, seeded(1));
    expect(r.full).toBe("source_mention");
    expect(r.nodeIds).toHaveLength(20);
  });

  it("fails open with no embedding, too many cold nodes, or no more nodes than the budget", () => {
    expect(route(input(nodes(20), { question: null }), DEFAULTS, seeded(1)).full).toBe("no_embedding");
    expect(route(input(nodes(20, { profile: [] })), DEFAULTS, seeded(1))).toMatchObject({ full: "too_cold" });
    const few = route(input(nodes(settledBudget(5))), DEFAULTS, seeded(1));
    expect(few.full).toBe("within_budget");
    expect(few.nodeIds).toHaveLength(settledBudget(5));
  });

  it("caps a full fan-out at the session's limit, best first", () => {
    const candidates = [...nodes(MAX_NODES_PER_SESSION + 44), node("best", { profile: about(QUESTION), cited: 500 })];
    const r = route(input(candidates, { mentionsSource: true }), DEFAULTS, seeded(1));
    expect(r.nodeIds).toHaveLength(MAX_NODES_PER_SESSION);
    expect(r.nodeIds).toContain("best");
  });

  it("narrows to the budget plus exploration, and keeps a well described node", () => {
    const candidates = [...nodes(40), node("match", { profile: about(QUESTION) })];
    // 41 nodes: the settled budget is 20, and exploration adds at most a quarter of it.
    const most = settledBudget(41) + Math.ceil(settledBudget(41) * DEFAULTS.exploreShare);
    for (let seed = 0; seed < 50; seed++) {
      const r = route(input(candidates), DEFAULTS, seeded(seed));
      expect(r.full).toBeNull();
      expect(r.nodeIds).toContain("match");
      expect(r.nodeIds.length).toBeLessThanOrEqual(most);
    }
  });

  it("explores a few nodes however large the org", () => {
    // The settled budget caps at 32, and exploration adds a quarter of that: 8.
    expect(route(input(nodes(1000)), DEFAULTS, seeded(2)).nodeIds).toHaveLength(32 + 8);
  });

  it("isn't drowned by the sampler when nobody has history: the closest nodes win", () => {
    // Close together, as real cosines are: the order is all the signal there is.
    const candidates = Array.from({ length: 30 }, (_, i) => node(`n${String(i)}`, { profile: about([1, (i + 10) * 0.02]) }));
    for (let seed = 0; seed < 50; seed++) {
      const { nodeIds } = route(input(candidates), DEFAULTS, seeded(seed));
      for (let i = 0; i < settledBudget(30); i++) expect(nodeIds).toContain(`n${String(i)}`);
    }
  });

  it("lets evidence outweigh closeness once there is enough of it", () => {
    const candidates = [...nodes(30, { profile: about(QUESTION), missed: 40 }), node("far", { missed: 40 }), node("cited", { profile: about([1, 1]), cited: 40 })];
    for (let seed = 0; seed < 20; seed++) expect(route(input(candidates), DEFAULTS, seeded(seed)).nodeIds).toContain("cited");
  });

  it("prefers a node that was cited for this cluster, and still tries the others", () => {
    const candidates = [...nodes(40, { missed: 20 }), node("cited", { cited: 40 })];
    expect(route(input(candidates), DEFAULTS, seeded(3)).nodeIds).toContain("cited");
    const seen = new Set<string>();
    for (let seed = 0; seed < 300; seed++) for (const id of route(input(candidates), DEFAULTS, seeded(seed)).nodeIds) seen.add(id);
    expect(seen.size).toBe(candidates.length);
  });

  it("treats the asker's team as a prior, not a filter", () => {
    const other = nodes(40, { teams: ["other"], profile: about(QUESTION) });
    const mine = node("mine", { teams: ["mine"], profile: about([0, 1]) });
    const r = route(input([...other, mine], { askerTeams: ["mine"] }), DEFAULTS, seeded(5));
    expect(r.nodeIds.some((id) => id !== "mine")).toBe(true);
  });

  it("forces a few cold nodes in, so a new one earns evidence", () => {
    const candidates = [...nodes(40), node("new", { profile: [] })];
    for (let seed = 0; seed < 50; seed++) expect(route(input(candidates), DEFAULTS, seeded(seed)).nodeIds).toContain("new");
  });

  it("replays exactly from the same draws", () => {
    const candidates = nodes(40);
    expect(route(input(candidates), DEFAULTS, seeded(9)).nodeIds).toEqual(route(input(candidates), DEFAULTS, seeded(9)).nodeIds);
  });

  it("expands on a weak best answer or flat scores, not on a clear winner", () => {
    const clear = new Map([["a", 0.9], ["b", 0.01], ["c", 0.01]]);
    expect(shouldExpand(0.9, clear)).toBe(false);
    expect(shouldExpand(0.1, clear)).toBe(true);
    expect(shouldExpand(0.9, new Map([["a", 0.5], ["b", 0.5], ["c", 0.5]]))).toBe(true);
    expect(shouldExpand(null, new Map())).toBe(false);
  });

  it("spots a file named in the prompt", () => {
    expect(mentionsFile("what does q3-report.pdf say?")).toBe(true);
    expect(mentionsFile("who runs sales?")).toBe(false);
  });

  it("reads the file types a question implies", () => {
    expect(impliedFileTypes("Q3 revenue in the spreadsheet")).toEqual([".xlsx", ".xls", ".csv"]);
    expect(impliedFileTypes("the onboarding PDF")).toEqual([".pdf"]);
    expect(impliedFileTypes("who runs sales?")).toEqual([]);
  });
});

describe("the sampler", () => {
  it("stays in [0, 1] and centres on the mean", () => {
    const random = seeded(11);
    const draws = Array.from({ length: 4000 }, () => betaSample(8, 2, random));
    expect(Math.min(...draws)).toBeGreaterThanOrEqual(0);
    expect(Math.max(...draws)).toBeLessThanOrEqual(1);
    expect(draws.reduce((a, b) => a + b, 0) / draws.length).toBeCloseTo(0.8, 1);
  });
});

describe("question clusters", () => {
  it("joins a close question, opens a cluster for a far one, and stops at the limit", () => {
    const first = assign([], [1, 0]);
    expect(first.cluster).toBe(0);
    const near = assign(first.clusters, [0.99, 0.01]);
    expect(near.cluster).toBe(0);
    expect(near.clusters[0]?.size).toBe(2);
    expect(assign(near.clusters, [0, 1]).cluster).toBe(1);
    const full: Cluster[] = Array.from({ length: MAX_CLUSTERS }, (_, i) => ({ centroid: [Math.cos(i), Math.sin(i)], size: 1 }));
    const last = assign(full, [0.5, 0.5]);
    expect(last.clusters).toHaveLength(MAX_CLUSTERS);
    expect(last.cluster).toBeLessThan(MAX_CLUSTERS);
  });
});

describe("unseen nodes", () => {
  it("score higher the closer they are to the question, before anyone has cited them", () => {
    const candidates = [[1, 0], [1, 0.5], [1, 1], [0, 1]].map((v, i) => node(`a${String(i)}`, { profile: about(v) }));
    const { scores } = route(input(candidates), DEFAULTS, seeded(1));
    expect(scores.size).toBe(candidates.length);
    const values = candidates.map((c) => scores.get(c.nodeId) ?? 0);
    for (let i = 1; i < values.length; i++) expect(values[i - 1]).toBeGreaterThan(values[i] ?? 0);
    // Closest (closeness 1): 0.35 * 0.75 + 0.35 + 0.1 * 0.5 + 0.1 * 0.5. Farthest (closeness 0): 0.35 * 0.25 + 0.1 * 0.5 + 0.1 * 0.5.
    expect(scores.get("a0")).toBeCloseTo(0.7125);
    expect(scores.get("a3")).toBeCloseTo(0.1875);
  });
});

describe("budget", () => {
  it("settles at 3 times the square root of the nodes online, between 3 and 32", () => {
    expect([3, 9, 15, 30, 100, 300].map((n) => settledBudget(n))).toEqual([3, 9, 12, 17, 30, 32]);
  });

  it("widens while warmth is low: half the org at 0, the settled budget at 1", () => {
    expect([0, 0.25, 0.5, 0.75, 1].map((w) => budgetFor(100, w))).toEqual([50, 45, 40, 35, 30]);
  });

  it("is within budget exactly when there are no more nodes than the settled budget", () => {
    // settledBudget(5) is 5, so five nodes are within budget; settledBudget(11) is 10, so eleven are narrowed.
    expect(route(input(nodes(5)), DEFAULTS, seeded(1)).full).toBe("within_budget");
    expect(route(input(nodes(11)), DEFAULTS, seeded(1)).full).toBeNull();
    for (let n = 3; n <= 60; n++) {
      const r = route(input(nodes(n)), DEFAULTS, seeded(n));
      expect(r.full === "within_budget").toBe(n <= settledBudget(n));
    }
  });

  it("asks more nodes while warmth is 0 than once it is 1", () => {
    const candidates = nodes(200);
    const wide = route(input(candidates, { warmth: 0 }), DEFAULTS, seeded(4)).nodeIds.length;
    const settled = route(input(candidates, { warmth: 1 }), DEFAULTS, seeded(4)).nodeIds.length;
    // 100 at warmth 0 and 32 at warmth 1, plus the same exploration of at most a quarter of the settled budget (8).
    expect(wide).toBe(budgetFor(200, 0) + Math.ceil(settledBudget(200) * DEFAULTS.exploreShare));
    expect(settled).toBe(budgetFor(200, 1) + Math.ceil(settledBudget(200) * DEFAULTS.exploreShare));
    expect(wide).toBeGreaterThan(settled);
  });
});

describe("warm-up", () => {
  const COLD = Array.from({ length: 8 }, (_, i) => `c${String(i)}`);
  /** 40 nodes: eight cold ones (no profile, no history) and 32 that match the question. */
  const withCold = () => [
    ...COLD.map((id) => node(id, { profile: [] })),
    ...Array.from({ length: 32 }, (_, i) => node(`w${String(i)}`, { profile: about(QUESTION) })),
  ];

  it("asks every cold node while warmth is 0", () => {
    for (let seed = 0; seed < 10; seed++) {
      const { nodeIds } = route(input(withCold(), { warmth: 0 }), DEFAULTS, seeded(seed));
      for (const id of COLD) expect(nodeIds).toContain(id);
    }
  });

  it("guarantees only maxForcedCold cold nodes at full warmth, the rest by chance", () => {
    const draws = Array.from({ length: 50 }, (_, seed) => route(input(withCold()), DEFAULTS, seeded(seed)).nodeIds);
    for (const nodeIds of draws) for (const id of COLD.slice(0, DEFAULTS.maxForcedCold)) expect(nodeIds).toContain(id);
    expect(draws.some((nodeIds) => COLD.some((id) => !nodeIds.includes(id)))).toBe(true);
  });
});

describe("the gate", () => {
  const tally = (cited: number, kept: number): Tally => ({ sessions: 1, cited, kept });

  it("has nothing to judge before any citation", () => {
    expect(recall(tally(0, 0))).toBe(1);
    expect(wilsonLower(0, 0)).toBe(0);
  });

  it("turns on at 50 cited only when the Wilson lower bound clears 0.95", () => {
    expect(mayTurnOn(tally(0, 0))).toBe(false);
    expect(mayTurnOn(tally(49, 49))).toBe(false);
    // Every answer kept, but 50 is too few to vouch for 0.95: the lower bound is 0.929.
    expect(mayTurnOn(tally(50, 50))).toBe(false);
    expect(mayTurnOn(tally(100, 100))).toBe(true); // 0.963
    // 94% of 1,000 is not enough: the lower bound is 0.924.
    expect(mayTurnOn(tally(1000, 940))).toBe(false);
  });

  it("turns off only with 30 cited and recall under 0.95", () => {
    expect(mustTurnOff(tally(29, 0))).toBe(false);
    expect(mustTurnOff(tally(30, 28))).toBe(true); // 0.933
    expect(mustTurnOff(tally(100, 95))).toBe(false); // exactly 0.95 is not under it
    expect(mustTurnOff(tally(100, 94))).toBe(true);
  });

  it("warms from 0 at unproven recall to 1 at 200 cited", () => {
    expect(warmth(tally(0, 0))).toBe(0);
    expect(warmth(tally(100, 97))).toBe(0); // 0.97 is below the 0.98 open bar
    expect(warmth(tally(100, 98))).toBe(0.5); // exactly 0.98 opens it
    expect(warmth(tally(100, 100))).toBe(0.5);
    expect(warmth(tally(200, 200))).toBe(1);
    expect(warmth(tally(1000, 1000))).toBe(1);
  });

  it("audits 20% of questions to every node at first, 5% once proven", () => {
    expect(auditShare(tally(0, 0))).toBeCloseTo(0.2);
    expect(auditShare(tally(100, 100))).toBeCloseTo(0.1);
    expect(auditShare(tally(200, 200))).toBeCloseTo(0.05);
    expect(auditShare(tally(1000, 1000))).toBeCloseTo(0.05);
  });
});

describe("several centroids per band", () => {
  const scoreOf = (profile: ProfileBand[], id = "target") => route(input([node(id, { profile }), ...nodes(20)]), DEFAULTS, seeded(7)).scores.get(id) ?? 0;
  const bandOf = (...centroids: (number[] | Int8Array)[]): ProfileBand[] => [{ hi: parseClearance("A"), lo: parseClearance("A"), centroids }];

  it("scores a node by its best centroid, so a niche cluster is not averaged away", () => {
    // Closeness is normalised across the candidates, so compare with the best centroid alone.
    expect(scoreOf(bandOf([0, 1], [0.1, 0], [1, 0.05]))).toBe(scoreOf(bandOf([1, 0.05])));
  });

  it("ranks the node whose second centroid matches above one with a single mediocre centroid", () => {
    const candidates = [node("mediocre", { profile: bandOf([0.6, 0.8]) }), node("second", { profile: bandOf([0, 1], [1, 0]) }), ...nodes(20)];
    const { scores } = route(input(candidates), DEFAULTS, seeded(7));
    expect(scores.get("second")).toBeGreaterThan(scores.get("mediocre") ?? 1);
  });

  it("takes centroids as Int8Array, scoring as the same numbers do", () => {
    const typed = scoreOf(bandOf(new Int8Array([100, 5]), new Int8Array([0, 127])));
    expect(typed).toBe(scoreOf(bandOf([100, 5], [0, 127])));
    expect(typed).toBeGreaterThan(scoreOf(bandOf([0, 1])));
  });

  it("still reads nothing above the level, whatever the band's lo", () => {
    const high: ProfileBand[] = [{ lo: parseClearance("A"), hi: parseClearance("ZZ"), centroids: [QUESTION] }];
    expect(readableCentroids(node("n", { profile: high }))).toHaveLength(0);
  });
});

describe("gated nodes", () => {
  const gate = (...ids: string[]): ReadonlyMap<string, Lane> => new Map(ids.map((id) => [id, "terms" as const]));
  // Nodes far from the question, and one near it that is not gated.
  const world = () => [node("near", { profile: about(QUESTION) }), ...nodes(30)];

  it("forces a gated node in even with the lowest score", () => {
    const candidates = [node("low", { profile: about([-1, 0]), onTime: 0 }), ...nodes(30, { profile: about([0.5, 0.5]) })];
    const without = route(input(candidates), DEFAULTS, seeded(3));
    expect(without.nodeIds).not.toContain("low");
    const withGate = route(input(candidates, { gated: gate("low") }), DEFAULTS, seeded(3));
    expect(withGate.nodeIds).toContain("low");
    expect(withGate.gated).toEqual(["low"]);
    expect(withGate.full).toBeNull();
  });

  it("counts the budget on top of the gated nodes", () => {
    const candidates = world();
    const plain = route(input(candidates), DEFAULTS, seeded(3));
    const gated = route(input(candidates, { gated: gate("n1", "n2") }), DEFAULTS, seeded(3));
    expect(gated.nodeIds.length).toBeGreaterThanOrEqual(plain.nodeIds.length);
    for (const id of plain.nodeIds.slice(0, 3)) expect(gated.nodeIds).toContain(id);
  });

  it("caps the gated at maxGated, keeping the best-scored", () => {
    const candidates = world();
    const ids = candidates.map((x) => x.nodeId);
    const r = route(input(candidates, { gated: gate(...ids) }), { ...DEFAULTS, maxGated: 3 }, seeded(3));
    expect(r.gated).toHaveLength(3);
    const best = [...r.scores].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).slice(0, 3).map(([id]) => id);
    expect(r.gated).toEqual(best);
    for (const id of r.gated) expect(r.nodeIds).toContain(id);
  });

  it("ignores gated ids that are not candidates", () => {
    const r = route(input(world(), { gated: gate("ghost", "n4") }), DEFAULTS, seeded(3));
    expect(r.gated).toEqual(["n4"]);
    expect(r.nodeIds).not.toContain("ghost");
  });

  it("reports gated on full routes too", () => {
    const small = nodes(3);
    expect(route(input(small, { gated: gate("n1") }), DEFAULTS, seeded(1)).gated).toEqual(["n1"]);
    expect(route(input(small, { gated: gate("n1"), mentionsSource: true }), DEFAULTS, seeded(1)).gated).toEqual(["n1"]);
    expect(route(input(small, { gated: gate("n1"), question: null }), DEFAULTS, seeded(1)).gated).toEqual(["n1"]);
    expect(route(input(nodes(40, { profile: [] }), { gated: gate("n1") }), DEFAULTS, seeded(1)).full).toBe("too_cold");
    expect(route(input(nodes(40, { profile: [] }), { gated: gate("n1") }), DEFAULTS, seeded(1)).gated).toEqual(["n1"]);
  });

  it("changes nothing without gated nodes, with an empty map or none", () => {
    const scenarios: RouteInput[] = [
      input(world()), input(nodes(3)), input(nodes(40, { profile: [] })), input(world(), { mentionsSource: true }),
      input(world(), { question: null }), input(world(), { warmth: 0.3 }),
      input([node("c", { profile: [] }), ...world()]),
    ];
    for (const [i, scenario] of scenarios.entries()) {
      const a = route(scenario, DEFAULTS, seeded(i + 1));
      const b = route({ ...scenario, gated: new Map() }, DEFAULTS, seeded(i + 1));
      expect(b.nodeIds).toEqual(a.nodeIds);
      expect(b.full).toBe(a.full);
      expect([...b.scores]).toEqual([...a.scores]);
      expect(a.gated).toEqual([]);
      expect(b.gated).toEqual([]);
    }
  });
});
