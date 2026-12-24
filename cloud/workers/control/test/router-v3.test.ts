// RouterDO and node_profile v3 (RFC 0002 §9): several centroids per band, keyed Bloom filters
// kept apart from the frames, and the lane that force-adds the nodes holding a question's
// identifiers, at levels the asker may read (RFC 0001 §10.4).
//
// Determinism: routes here run in shadow mode with Math.random stubbed to 0. Scores of nodes
// nobody has asked are fixed (no draw), so the order is score then node id; ids are sorted, so a
// "late" node (high id) is last among ties and only merit or the lane can put it in `chosen`.
// With random 0 the explored picks are the best of what is left, never the last.

import { nodeRoutingV3, type RouteOutcome } from "@swarm/contracts";
import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import V from "../../../../shared/src/swarm_contracts/data/vectors/routing.json";
import type { RouterDO } from "../src/router.ts";
import { opened, registeredNode, until } from "./helpers.ts";
import { along, bloom, type BandSpec, bytesOf, filterKey, type Kind, profileV3, tokenizer, unhex, hex } from "./routing-lab.ts";

const tok = tokenizer();

beforeEach(() => {
  vi.spyOn(Math, "random").mockReturnValue(0);
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe("the tokenizer in the Worker", () => {
  it.each(V.filter_keys.map((v) => [`${v.kind} ${v.lo}-${v.hi} ${v.routing_key_hex.slice(0, 4)}`, v] as const))("derives the filter key of vector %s", (_, v) => {
    expect(hex(tok.filterKey(unhex(v.routing_key_hex), v.kind as Kind, v.lo, v.hi))).toBe(v.filter_key_hex);
    expect(hex(filterKey(unhex(v.routing_key_hex), v.kind as Kind, v.lo, v.hi))).toBe(v.filter_key_hex);
  });

  it.each(V.filters.map((v) => [`${v.kind} m=${String(v.m)} k=${String(v.k)}`, v] as const))("reads the filter of vector %s as the Rust node built it, and the test's builder writes the same bits", (_, v) => {
    const key = tok.filterKey(unhex(v.routing_key_hex), v.kind as Kind, v.lo, v.hi);
    const bits = bytesOf(v.bits);
    expect(hex(bloom(key, v.terms, v.m, v.k))).toBe(hex(bits));
    for (const term of v.terms) expect(tok.contains(bits, key, term), term).toBe(true);
    for (const term of v.absent) expect(tok.contains(bits, key, term), term).toBe(false);
    // Another key reads none of it.
    const other = tok.filterKey(new Uint8Array(32).fill(0x5a), v.kind as Kind, v.lo, v.hi);
    expect(v.terms.some((term) => tok.contains(bits, other, term))).toBe(false);
  });

  it("finds the gate terms of an identifier-bearing question, and none in plain words", () => {
    expect(tok.gateTerms("Where is invoice INV-2030-00417 filed?")).toContain("inv-2030-00417");
    expect(tok.gateTerms("what does get_user_by_id return")).toContain("get_user_by_id");
    expect(tok.gateTerms("What is the weather in Paris this week?")).toEqual([]);
  });
});

const INV = "inv-2030-00417";
const ASK_INV = "Where is invoice INV-2030-00417 filed?";
const ASK_BOTH = "Does INV-2030-00417 call get_user_by_id?";
const ASK_NONE = "What is the weather in Paris this week?";

/** `n` node ids in ascending order: the last is the last among equal scores. */
const ids = (n: number): string[] => Array.from({ length: n }, () => crypto.randomUUID()).sort((a, b) => a.localeCompare(b));

type Frame = Record<string, unknown>;
const v2 = (axis: number, hi = "A"): Frame => ({ type: "node_profile", v: 2, model: "m", dimension: 4, bands: [{ lo: "A", hi, centroids: [along(axis)] }] });

/** An org with its routing key and a router told of it, as OrgDO's snapshot tells it. */
async function lab() {
  const orgId = crypto.randomUUID();
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "Acme", ownerUserId: crypto.randomUUID() });
  const router = env.ROUTER.getByName(`router:${orgId}`);
  const found = await org.routingKey(orgId, null);
  if (found === null) throw new Error("no key");
  const state = { keyId: found.keyId, key: bytesOf(found.key), seq: 1_000_000, frames: new Map<string, number>() };
  const self = {
    orgId, org, router, state,
    /** Metadata under OrgDO's own source with a higher seq than any it will send: what the alarm sends later is the older. */
    async meta(nodes: readonly string[], mode = "shadow", routingKeyId: string | null = state.keyId) {
      await router.apply(orgId, {
        source: `org:${orgId}`, seq: ++state.seq, kind: "routing_metadata",
        payload: { mode, routingKeyId, nodes: nodes.map((id) => ({ id, teams: [], description: "" })), teams: [] },
      });
    },
    async profile(nodeId: string, frame: Frame | nodeRoutingV3.NodeProfileV3) {
      const seq = (state.frames.get(nodeId) ?? 0) + 1;
      state.frames.set(nodeId, seq);
      await router.apply(orgId, { source: `node:${orgId}:${nodeId}`, seq, kind: "node_profile", payload: { nodeId, frame } });
    },
    /** A v3 profile under the org's current key. */
    v3: (bands: readonly BandSpec[], options: Parameters<typeof profileV3>[4] = {}) => profileV3(state.key, state.keyId, bands, tok.version, options),
    ask: (nodes: readonly string[], levels: Record<string, string> = {}, question: number[] | null = [1, 0, 0, 0]) =>
      ({ model: "m", question, nodes: nodes.map((nodeId) => ({ nodeId, level: levels[nodeId] ?? "C" })), teams: ["t"], mentionsSource: false, fileTypes: [] }),
    sql: <T>(statement: string, ...args: (string | number)[]) =>
      runInDurableObject(router, (_i: RouterDO, s) => s.storage.sql.exec<Record<string, SqlStorageValue>>(statement, ...args).toArray() as unknown as T[]),
  };
  return self;
}

type Lab = Awaited<ReturnType<typeof lab>>;

/** A fleet of `all`: each node's profile from `profiles` (by id), else a v2 one about axis 1. */
async function fleet(l: Lab, all: readonly string[], profiles: Record<string, Frame | nodeRoutingV3.NodeProfileV3> = {}, mode = "shadow") {
  await l.meta(all, mode);
  for (const id of all) await l.profile(id, profiles[id] ?? v2(1));
}

const last = <T>(list: readonly T[], from = 1): T => list[list.length - from] as T;

describe("v2 and v3 profiles side by side", () => {
  it("routes both: a v3 node's second centroid in a band can be the one that matches", async () => {
    const l = await lab();
    const all = ids(40);
    const [good2, good3, control] = [last(all), last(all, 2), last(all, 3)];
    await fleet(l, all, {
      [good2]: v2(0),
      [good3]: l.v3([{ lo: "A", hi: "A", axes: [1, 0] }]),
      [control]: l.v3([{ lo: "A", hi: "A", axes: [1, 2] }]),
    });
    const answer = await l.router.route(l.orgId, ASK_NONE, l.ask(all));
    expect(answer.nodeIds).toEqual(all);
    expect(answer.chosen.length).toBeLessThan(all.length);
    expect(answer.chosen).toContain(good2);
    expect(answer.chosen).toContain(good3);
    expect(answer.chosen).not.toContain(control);
    expect(answer.gated).toEqual({});
    // The best-matching node is first of the route.
    expect([good2, good3]).toContain(answer.chosen[0]);
  });

  it("keeps a v3 frame without its filters, and the filters apart", async () => {
    const l = await lab();
    const [a] = ids(1);
    const frame = l.v3([{ lo: "A", hi: "B", axes: [0, 1], terms: [INV], names: ["report.pdf"] }, { lo: "C", hi: "C", terms: ["x-1234-abcd"] }]);
    await l.meta([a ?? ""]);
    await l.profile(a ?? "", frame);
    const kept = (await l.router.node(l.orgId, a ?? ""))?.profile as unknown as { v: number; bands: Record<string, unknown>[] };
    expect(kept.v).toBe(3);
    expect(kept.bands).toEqual([
      { lo: "A", hi: "B", centroids: frame.bands[0]?.centroids },
      { lo: "C", hi: "C", centroids: [] },
    ]);
    const stored = await l.sql<{ kind: string; lo: string; hi: string; key_id: string; tokenizer_version: number; bits: ArrayBuffer }>(
      "SELECT kind, lo, hi, key_id, tokenizer_version, bits FROM filters ORDER BY lo, kind",
    );
    expect(stored.map((r) => [r.kind, r.lo, r.hi, r.key_id, r.tokenizer_version])).toEqual([
      ["names", "A", "B", l.state.keyId, tok.version], ["terms", "A", "B", l.state.keyId, tok.version], ["terms", "C", "C", l.state.keyId, tok.version],
    ]);
    // The bits are stored as bytes, not as the frame's text.
    expect(hex(new Uint8Array(stored[1]?.bits ?? new ArrayBuffer(0)))).toBe(hex(bytesOf(frame.bands[0]?.terms?.bits ?? "")));
  });
});

describe("the lane", () => {
  it("adds a node whose terms filter holds the question's gate term even if its centroids are poor, and says by which lane", async () => {
    const l = await lab();
    const all = ids(40);
    const target = last(all);
    await fleet(l, all, { [target]: l.v3([{ lo: "A", hi: "B", axes: [1], terms: [INV] }]) });
    const answer = await l.router.route(l.orgId, ASK_INV, l.ask(all));
    expect(answer.gated).toEqual({ [target]: "terms" });
    expect(answer.chosen).toContain(target);
    expect(answer.chosen.length).toBeLessThan(all.length);
    // Without the filter the same node is nowhere near the route.
    const bare = await lab();
    await fleet(bare, all);
    const without = await bare.router.route(bare.orgId, ASK_INV, bare.ask(all));
    expect(without.gated).toEqual({});
    expect(without.chosen).not.toContain(target);
  });

  it("reaches the nodes asked when routing is live", async () => {
    const l = await lab();
    const all = ids(40);
    const target = last(all);
    await fleet(l, all, { [target]: l.v3([{ lo: "A", hi: "B", axes: [1], terms: [INV] }]) }, "on");
    vi.mocked(Math.random).mockReturnValue(0.99); // not an audited question
    const answer = await l.router.route(l.orgId, ASK_INV, l.ask(all));
    expect(answer.measured).toBe(false);
    expect(answer.nodeIds).toEqual(answer.chosen);
    expect(answer.nodeIds).toContain(target);
    expect(answer.nodeIds.length).toBeLessThan(all.length);
    expect(answer.gated).toEqual({ [target]: "terms" });
  });

  it("needs every gate term: a node holding one of two is not added, one holding both (even in two bands) is", async () => {
    const l = await lab();
    expect(tok.gateTerms(ASK_BOTH)).toEqual(expect.arrayContaining([INV, "get_user_by_id"]));
    const all = ids(40);
    const [both, split, one] = [last(all), last(all, 2), last(all, 3)];
    await fleet(l, all, {
      [both]: l.v3([{ lo: "A", hi: "B", axes: [1], terms: [INV, "get_user_by_id"] }]),
      [split]: l.v3([{ lo: "A", hi: "A", axes: [1], terms: [INV] }, { lo: "B", hi: "B", terms: ["get_user_by_id"] }]),
      [one]: l.v3([{ lo: "A", hi: "B", axes: [1], terms: [INV] }]),
    });
    const answer = await l.router.route(l.orgId, ASK_BOTH, l.ask(all));
    expect(answer.gated).toEqual({ [both]: "terms", [split]: "terms" });
    expect(answer.chosen).toEqual(expect.arrayContaining([both, split]));
    expect(answer.chosen).not.toContain(one);
  });

  it("adds by the names lane when a names filter holds a file name's entries, and by terms where both would", async () => {
    const l = await lab();
    const question = "Summarize report.pdf please";
    const entries = tok.nameEntries("report.pdf");
    expect(entries.length).toBeGreaterThan(0);
    const all = ids(5);
    const [named, termed] = [all[0] ?? "", all[1] ?? ""];
    await fleet(l, all, {
      [named]: l.v3([{ lo: "A", hi: "A", axes: [1], names: entries }]),
      [termed]: l.v3([{ lo: "A", hi: "A", axes: [1], terms: tok.gateTerms(question) }]),
    });
    expect(tok.gateTerms(question)).toContain("report.pdf");
    const answer = await l.router.route(l.orgId, question, l.ask(all));
    expect(answer.gated).toEqual({ [named]: "names", [termed]: "terms" });
    // A name in the prompt asks every node anyway: resolving it is local.
    expect(answer.chosen).toEqual(expect.arrayContaining(all));
  });

  it("holds at most 4 gated nodes (best-scored first), all in the route, the rest left to the budget", async () => {
    const l = await lab();
    const all = ids(40);
    const six = all.slice(-6);
    await fleet(l, all, Object.fromEntries(six.map((id) => [id, l.v3([{ lo: "A", hi: "A", axes: [1], terms: [INV] }])])));
    const answer = await l.router.route(l.orgId, ASK_INV, l.ask(all));
    // Equal scores rank by id: the first four of the six.
    expect(Object.keys(answer.gated ?? {}).sort()).toEqual(six.slice(0, 4));
    expect(Object.values(answer.gated ?? {})).toEqual(["terms", "terms", "terms", "terms"]);
    for (const id of six.slice(0, 4)) expect(answer.chosen).toContain(id);
    for (const id of six.slice(4)) expect(answer.chosen).not.toContain(id);
  });

  it("routes a question without gate terms exactly as the same org without filters", async () => {
    const all = ids(40);
    const six = all.slice(-6);
    const withFilters = await lab();
    await fleet(withFilters, all, Object.fromEntries(six.map((id) => [id, withFilters.v3([{ lo: "A", hi: "A", axes: [1], terms: [INV], names: ["report.pdf"] }])])));
    const plain = await lab();
    await fleet(plain, all);
    // Same candidates, same scores (every node about axis 1, none asked yet); Math.random is 0 in both.
    const a = await withFilters.router.route(withFilters.orgId, ASK_NONE, withFilters.ask(all));
    const b = await plain.router.route(plain.orgId, ASK_NONE, plain.ask(all));
    expect(a.gated).toEqual({});
    expect(a.chosen).toEqual(b.chosen);
    expect(a.nodeIds).toEqual(b.nodeIds);
    expect(a.chosen.length).toBeLessThan(all.length);
    for (const id of six) expect(a.chosen).not.toContain(id);
  });
});

describe("a level above the asker's is never read (RFC 0001 §10.4)", () => {
  const two = async (frame: (l: Lab) => nodeRoutingV3.NodeProfileV3, question: string) => {
    const l = await lab();
    const all = ids(3);
    const node = all[1] ?? "";
    await fleet(l, all, { [node]: frame(l) });
    const at = async (level: string) => (await l.router.route(l.orgId, question, l.ask(all, { [node]: level }))).gated;
    return { node, at };
  };

  it("does not gate on a terms band whose hi is above the level, and does at the level", async () => {
    const { node, at } = await two((l) => l.v3([{ lo: "A", hi: "A", axes: [1] }, { lo: "C", hi: "C", terms: [INV] }]), ASK_INV);
    expect(await at("A")).toEqual({});
    expect(await at("B")).toEqual({});
    expect(await at("C")).toEqual({ [node]: "terms" });
    expect(await at("ZZ")).toEqual({ [node]: "terms" });
  });

  it("goes by the band's hi, not its lo: a band B-C is not read by an asker at B", async () => {
    const { node, at } = await two((l) => l.v3([{ lo: "A", hi: "A", axes: [1] }, { lo: "B", hi: "C", terms: [INV] }]), ASK_INV);
    expect(await at("B")).toEqual({});
    expect(await at("C")).toEqual({ [node]: "terms" });
  });

  it("does not gate on a second term held only above the level", async () => {
    const { node, at } = await two((l) => l.v3([{ lo: "A", hi: "A", axes: [1], terms: [INV] }, { lo: "C", hi: "C", terms: ["get_user_by_id"] }]), ASK_BOTH);
    expect(await at("B")).toEqual({});
    expect(await at("C")).toEqual({ [node]: "terms" });
  });

  it("does not gate on a names band above the level, and does at the level", async () => {
    const entries = tok.nameEntries("report.pdf");
    const { node, at } = await two((l) => l.v3([{ lo: "A", hi: "A", axes: [1] }, { lo: "C", hi: "C", names: entries }]), "Summarize report.pdf please");
    expect(await at("A")).toEqual({});
    expect(await at("B")).toEqual({});
    expect(await at("C")).toEqual({ [node]: "names" });
  });

  it("leaves the score alone for centroids of a band above the level", async () => {
    const all = ids(40);
    const x = last(all);
    const withBand = await lab();
    await fleet(withBand, all, { [x]: withBand.v3([{ lo: "A", hi: "A", axes: [1] }, { lo: "D", hi: "ZZ", axes: [0] }]) });
    const without = await lab();
    await fleet(without, all, { [x]: without.v3([{ lo: "A", hi: "A", axes: [1] }]) });
    const at = (l: Lab, level: string) => l.router.route(l.orgId, ASK_NONE, l.ask(all, { [x]: level }));
    // At C the band D-ZZ is not read: the route is the one of a node that never sent it.
    const [seen, unseen] = [await at(withBand, "C"), await at(without, "C")];
    expect(seen.chosen).toEqual(unseen.chosen);
    expect(seen.chosen).not.toContain(x);
    // At ZZ it is, and its centroid (about the question) puts the node in the route.
    expect((await at(withBand, "ZZ")).chosen).toContain(x);
    expect((await at(without, "ZZ")).chosen).not.toContain(x);
  });
});

describe("filters that are ignored", () => {
  it("skips a filter of another key id and one of another tokenizer version, and reads the right one", async () => {
    const l = await lab();
    const all = ids(4);
    const [good, wrongKey, wrongTokenizer] = all;
    const bands: BandSpec[] = [{ lo: "A", hi: "B", axes: [1], terms: [INV] }];
    await fleet(l, all, {
      [good ?? ""]: l.v3(bands),
      [wrongKey ?? ""]: l.v3(bands, { keyId: "rk-0000000000000000" }),
      [wrongTokenizer ?? ""]: l.v3(bands, { tokenizerVersion: tok.version + 1 }),
    });
    expect((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated).toEqual({ [good ?? ""]: "terms" });
  });

  it("stops reading the old filters after a rotation, and reads a node's new ones", async () => {
    const l = await lab();
    const all = ids(4);
    const node = all[2] ?? "";
    await fleet(l, all, { [node]: l.v3([{ lo: "A", hi: "B", axes: [1], terms: [INV] }]) });
    expect((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated).toEqual({ [node]: "terms" });

    const { keyId } = await l.org.rotateRoutingKey(l.orgId, "ops");
    const rotated = await l.org.routingKey(l.orgId, null);
    expect(rotated?.keyId).toBe(keyId);
    await l.meta(all, "shadow", keyId);
    // Filters under the old id match nothing now.
    expect((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated).toEqual({});
    // The node rebuilds them under the new key and sends its profile again.
    await l.profile(node, profileV3(bytesOf(rotated?.key ?? ""), keyId, [{ lo: "A", hi: "B", axes: [1], terms: [INV] }], tok.version));
    expect((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated).toEqual({ [node]: "terms" });
    // A filter claiming the new id but keyed with the old key is just not a match.
    await l.profile(node, profileV3(l.state.key, keyId, [{ lo: "A", hi: "B", axes: [1], terms: [INV] }], tok.version));
    expect((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated).toEqual({});
  });

  it("has no lane before the workspace has a key: the metadata names none", async () => {
    const l = await lab();
    const all = ids(3);
    await l.meta(all, "shadow", null);
    for (const id of all) await l.profile(id, l.v3([{ lo: "A", hi: "A", axes: [1], terms: [INV] }]));
    expect((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated).toEqual({});
  });

  it("keeps nothing of a node's filters once it sends a v2 profile, or a v3 one without filters, and nothing of a removed node", async () => {
    const l = await lab();
    const all = ids(3);
    const [a, b, c] = all as [string, string, string];
    const filtered = (): nodeRoutingV3.NodeProfileV3 => l.v3([{ lo: "A", hi: "A", axes: [1], terms: [INV], names: ["report.pdf"] }]);
    await fleet(l, all, { [a]: filtered(), [b]: filtered(), [c]: filtered() });
    const held = async () => (await l.sql<{ node_id: string }>("SELECT DISTINCT node_id FROM filters ORDER BY node_id")).map((r) => r.node_id);
    expect(await held()).toEqual(all);
    expect(Object.keys((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated ?? {}).sort()).toEqual(all);

    await l.profile(a, v2(1));
    await l.profile(b, l.v3([{ lo: "A", hi: "A", axes: [1] }]));
    expect(await held()).toEqual([c]);
    expect((await l.router.route(l.orgId, ASK_INV, l.ask(all))).gated).toEqual({ [c]: "terms" });

    // Its record of the lane goes with it.
    await l.router.outcome(l.orgId, { cluster: null, teams: [], queried: [c], chosen: [c], measured: true, cited: { [c]: 1 }, gated: { [c]: "terms" }, onTime: [], late: [] });
    expect(await l.sql("SELECT node_id FROM lane_evidence")).toHaveLength(1);
    await l.meta([a, b]);
    expect(await held()).toEqual([]);
    expect(await l.sql("SELECT node_id FROM lane_evidence")).toEqual([]);
  });
});

describe("what a question taught about the lane", () => {
  const outcome = (l: Lab, o: Partial<RouteOutcome>) =>
    l.router.outcome(l.orgId, { cluster: 1, teams: ["t"], queried: [], chosen: [], measured: false, cited: {}, onTime: [], late: [], ...o });
  const lanes = (l: Lab) => l.sql<{ node_id: string; lane: string; routed: number; cited: number; no_match: number }>(
    "SELECT node_id, lane, routed, cited, no_match FROM lane_evidence ORDER BY node_id, lane",
  );
  const evidence = (l: Lab) => l.sql<{ node_id: string; cited: number; missed: number; no_match: number }>("SELECT node_id, cited, missed, no_match FROM evidence ORDER BY node_id");

  it("counts a gated node that answered no_match as routed and no_match in the lane, and as a miss and no_match in the evidence", async () => {
    const l = await lab();
    const [cited, gated] = ["a", "b"];
    await outcome(l, { queried: [cited, gated], cited: { a: 2 }, noMatch: [gated], gated: { b: "terms" } });
    expect(await lanes(l)).toEqual([{ node_id: "b", lane: "terms", routed: 1, cited: 0, no_match: 1 }]);
    expect(await evidence(l)).toEqual([{ node_id: "a", cited: 1, missed: 0, no_match: 0 }, { node_id: "b", cited: 0, missed: 1, no_match: 1 }]);
  });

  it("counts a gated node that was cited as cited, in each lane apart, and adds up", async () => {
    const l = await lab();
    await outcome(l, { queried: ["a", "n"], cited: { a: 3 }, gated: { a: "terms", n: "names" } });
    await outcome(l, { queried: ["a", "n"], cited: { a: 1 }, noMatch: ["n"], gated: { a: "terms", n: "names" } });
    expect(await lanes(l)).toEqual([
      { node_id: "a", lane: "terms", routed: 2, cited: 2, no_match: 0 },
      { node_id: "n", lane: "names", routed: 2, cited: 0, no_match: 1 },
    ]);
    expect(await evidence(l)).toEqual([{ node_id: "a", cited: 2, missed: 0, no_match: 0 }, { node_id: "n", cited: 0, missed: 2, no_match: 1 }]);
  });

  it("adds nothing to the lane for a node it did not add, or one it added and did not ask", async () => {
    const l = await lab();
    await outcome(l, { queried: ["a", "b"], cited: { a: 1 }, noMatch: ["b"], gated: { z: "terms" } });
    expect(await lanes(l)).toEqual([]);
    await outcome(l, { queried: ["a", "b"], cited: { a: 1 }, noMatch: ["b"] });
    expect(await lanes(l)).toEqual([]);
    expect(await evidence(l)).toEqual([{ node_id: "a", cited: 2, missed: 0, no_match: 0 }, { node_id: "b", cited: 0, missed: 2, no_match: 2 }]);
  });

  it("counts the lane even when the question had no cluster", async () => {
    const l = await lab();
    await outcome(l, { cluster: null, queried: ["g"], cited: { g: 1 }, gated: { g: "names" } });
    expect(await lanes(l)).toEqual([{ node_id: "g", lane: "names", routed: 1, cited: 1, no_match: 0 }]);
    expect(await evidence(l)).toEqual([]);
  });
});

describe("size bounds, at NodeDO", () => {
  it("refuses a v3 frame with 17 centroids in a band, or a filter whose bits disagree with m, and the node stays connected", async () => {
    const orgId = crypto.randomUUID();
    const org = env.ORG.getByName(`org:${orgId}`);
    await org.create(orgId, { name: "Acme", ownerUserId: crypto.randomUUID() });
    const node = await registeredNode(orgId);
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.length === 3);
    const key = await org.routingKey(orgId, null);
    const router = env.ROUTER.getByName(`router:${orgId}`);
    const good = profileV3(bytesOf(key?.key ?? ""), key?.keyId ?? "", [{ lo: "A", hi: "B", axes: [0], terms: [INV] }], tok.version);
    const band = good.bands[0];
    if (band === undefined) throw new Error("no band");
    const crowded = { ...good, bands: [{ ...band, centroids: Array.from({ length: 17 }, () => ({ c: along(0), n: 20 })) }] };
    const shortBits = { ...good, bands: [{ ...band, terms: { ...band.terms, m: (band.terms?.m ?? 0) + 8 } }] };
    const wrongHeader = { ...good, bands: [{ ...band, terms: { ...band.terms, k: (band.terms?.k ?? 0) + 1 } }] };
    for (const frame of [crowded, shortBits, wrongHeader]) {
      expect(nodeRoutingV3.NodeProfileV3Schema.safeParse(frame).success).toBe(false);
      end.ws.send(JSON.stringify(frame));
    }
    end.ws.send(JSON.stringify({ type: "ping" }));
    await until(() => end.received.length === 4);
    expect(end.received[3]).toEqual({ type: "pong" });
    expect(end.closed).toBeNull();
    // Nothing reached the router (OrgDO's snapshot may have made a row for the node: with no profile).
    expect((await router.node(orgId, node.id))?.profile ?? null).toBeNull();
    expect(await runInDurableObject(router, (_i: RouterDO, s) => s.storage.sql.exec("SELECT count(*) AS n FROM filters").one())).toEqual({ n: 0 });
    // The same connection takes a valid one after.
    end.ws.send(JSON.stringify(good));
    await until(async () => (await router.node(orgId, node.id))?.profile !== null && (await router.node(orgId, node.id))?.profile !== undefined);
    expect(await runInDurableObject(router, (_i: RouterDO, s) => s.storage.sql.exec("SELECT count(*) AS n FROM filters").one())).toEqual({ n: 1 });
  });
});
