// Runs the real router over the lab's virtual nodes: replay.ts in.json out.json
// in: { questions: number[][], nodes: { centroids: number[][] }[] }  out: { order: number[][], ms: number }
// With "mode": "curve" it instead replays a stream of questions through a faithful RouterDO
// (clusters, evidence, audits, the gate) and reports the cold-start curve at checkpoints:
// in: { mode: "curve", questions, holders: number[][], nodes, seed, checkpoints, options?, citeRate?, citeMax?, forceWarmth?, perQuestion? }
// With "perQuestion": true the out also has, in stream order, the arrays asked, nodeRecall (null with no holder),
// hit (0/1), chosenAsked, chosenNodeRecall, chosenHit, audited, narrowed, live, so a caller can bucket the results by question.
//
// The gate is measured as the shipped one is (gate.ts / RouterDO.outcome), per QUESTION and on hits: a measured
// question adds cited = 1 if the answer cited any computer (else 0) and kept = 1 if the route held at least one
// cited computer. Routing live: the route is the one served, at warmth(tally), and an audit asks everyone and
// judges it. Not live (switched off by itself): everyone is asked and the route judged is the SETTLED route
// (warmth 1), so re-opening is decided on what routing would do once settled, not on the wide warm-up.

import { readFileSync, writeFileSync } from "node:fs";
import { assign, type Cluster } from "../../cloud/packages/router/src/clusters.ts";
import { auditShare, mayTurnOn, mustTurnOff, type Tally, warmth } from "../../cloud/packages/router/src/gate.ts";
import { type Candidate, DEFAULTS, route, type RouteOptions, settledBudget } from "../../cloud/packages/router/src/route.ts";
import type { Lane } from "../../cloud/packages/router/src/bloom-lane.ts";

/** The sessions the gate looks back over (RouterDO's GATE_WINDOW). */
const GATE_WINDOW = 1000;

type Weights = RouteOptions["weights"];
interface CurveInput {
  mode: "curve";
  questions: number[][];
  holders: number[][];
  nodes: { centroids: number[][] }[];
  seed: number;
  checkpoints: number[];
  options?: Partial<Omit<RouteOptions, "weights">> & { weights?: Partial<Weights> };
  citeRate?: number;
  /** An answer cites at most this many of the asked holders (random ones); 0 or absent: all of them. */
  citeMax?: number;
  /** Diagnostic: route at this warmth always and never switch off, to measure the settled route without the gate. */
  forceWarmth?: number;
  perQuestion?: boolean;
  /** C6 (lab-only routes, the shipped router is untouched): "A" today's route (default), "A+" A with the shipped Bloom lane,
   *  "B" centroid top-k at the settled budget, "C" Bloom alone, "D" Bloom + centroids, "E" D, and everyone when N <= probeFactor * budget. */
  arm?: Arm;
  /** Per stream question: the question's gate terms and, per term, the computers whose Bloom filter matches (bloom-export). */
  lane?: LaneQuestion[];
  armOptions?: ArmOptions;
}
type Arm = "A" | "A+" | "B" | "C" | "D" | "E";
interface LaneQuestion { gate: string[]; terms: { t: string; m: number; n: number[]; r: number[] }[] }
interface ArmOptions {
  budgetK?: number; maxBudget?: number;
  /** A term counts only when at most this share of the computers match it (its IDF is then at least ln(1 / idfCut)). */
  idfCut?: number;
  /** D and E: at most this share of the budget goes to Bloom matches, the rest to the centroid ranking. */
  bloomShare?: number;
  /** E asks everyone when N <= probeFactor * budget. */
  probeFactor?: number;
}

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function candidatesOf(nodes: { centroids: number[][] }[]): Candidate[] {
  return nodes.map((n, i): Candidate => ({
    nodeId: String(i).padStart(6, "0"), level: "A" as Candidate["level"], teams: [], profile: [{ hi: "A" as Candidate["level"], centroids: n.centroids }],
    written: null, bands: [], cited: 0, missed: 0, onTime: null,
  }));
}

const METRICS = ["asked", "nodeRecall", "hit", "chosenAsked", "chosenNodeRecall", "chosenHit", "audited", "narrowed", "live", "bloomMatched", "bloomCover", "bloomFalse", "chosenFull"] as const;
type Metric = (typeof METRICS)[number];

/** The mean of the defined values (questions with no holder have no recall), or null. */
function mean(values: number[], from: number, to: number): number | null {
  let sum = 0, n = 0;
  for (let i = from; i < to; i++) {
    const v = values[i];
    if (v === undefined || Number.isNaN(v)) continue;
    sum += v;
    n++;
  }
  return n === 0 ? null : sum / n;
}

/** Per computer, the Bloom evidence of one question: IDF-weighted matched-term score (a term counts if few computers match it), and the computers with a real match. */
function laneScores(lane: LaneQuestion | undefined, n: number, idfCut: number): { score: Map<number, number>; real: Set<number> } {
  const score = new Map<number, number>(), real = new Set<number>();
  for (const term of lane?.terms ?? []) {
    if (term.n.length === 0 || term.m > n * idfCut) continue;
    const weight = Math.log(n / term.m);
    term.n.forEach((node, i) => {
      score.set(node, (score.get(node) ?? 0) + weight);
      if (term.r[i] === 1) real.add(node);
    });
  }
  return { score, real };
}

/** The shipped lane's semantics (bloomLane): computers whose filters hold every gate term of the question. */
function shippedGated(lane: LaneQuestion | undefined, ids: string[]): Map<string, Lane> {
  const out = new Map<string, Lane>();
  const gate = lane?.gate ?? [];
  if (gate.length === 0) return out;
  let holding: Set<number> | null = null;
  for (const g of gate) {
    const row = lane?.terms.find((t) => t.t === g);
    if (row === undefined) return out; // no computer matches this term
    // bloom-export keeps every gate term's full list; an empty one with matches means an older export that dropped it as "too common".
    if (row.n.length === 0 && row.m > 0) throw new Error(`lane gate term "${g}" has ${String(row.m)} matches but no list: re-export with the current bloom-export`);
    const here = new Set(row.n);
    holding = holding === null ? here : new Set([...holding].filter((x) => here.has(x)));
  }
  for (const i of holding ?? []) out.set(ids[i] as string, "terms");
  return out;
}

/** The lab-only routes B..E (all at the settled budget from the first question: no wide phase). */
function armRoute(arm: Arm, request: Parameters<typeof route>[0], options: RouteOptions, ao: ArmOptions, score: Map<number, number>, ids: string[], random: () => number): Set<string> {
  const n = ids.length;
  const budget = settledBudget(n, options);
  const everyone = () => new Set(ids);
  // Exploration as route(): a share of the rest, at most exploreShare of the budget.
  const explore = (chosen: Set<string>): Set<string> => {
    const rest = ids.filter((id) => !chosen.has(id));
    for (let k = Math.min(Math.ceil(rest.length * options.explore), Math.ceil(budget * options.exploreShare)); k > 0 && rest.length > 0; k--) {
      const [picked] = rest.splice(Math.floor(random() * rest.length), 1);
      if (picked !== undefined) chosen.add(picked);
    }
    return chosen;
  };
  const bloomOrder = [...score.entries()].sort((a, b) => b[1] - a[1] || a[0] - b[0]).map(([i]) => ids[i] as string);
  if (arm === "B") return new Set(route({ ...request, warmth: 1 }, options, random).nodeIds);
  if (arm === "C") return bloomOrder.length === 0 ? everyone() : explore(new Set(bloomOrder.slice(0, budget)));
  if (arm === "E" && n <= Math.ceil((ao.probeFactor ?? 1.5) * budget)) return everyone();
  // D (and E above the probe size): Bloom matches take at most bloomShare of the budget, the centroid ranking the rest.
  const routed = route({ ...request, warmth: 1 }, options, random);
  if (routed.full !== null) return new Set(routed.nodeIds);
  const ranking = [...routed.scores.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).map(([id]) => id);
  const chosen = new Set(bloomOrder.slice(0, Math.floor(budget * (ao.bloomShare ?? 0.5))));
  for (const id of ranking) {
    if (chosen.size >= budget) break;
    chosen.add(id);
  }
  return explore(chosen);
}

function curve(input: CurveInput): { checkpoints: unknown[]; ms: number; n: number; autoOffs: number; reOpens: number; events: string[]; narrowed200: number | null } & Partial<Record<Metric, (number | null)[]>> {
  const { questions, holders, nodes, seed, citeRate = 1, citeMax = 0, forceWarmth } = input;
  const arm: Arm = input.arm ?? "A";
  const ao = input.armOptions ?? {};
  const options: RouteOptions = { ...DEFAULTS, ...(ao.budgetK === undefined ? {} : { budgetK: ao.budgetK }), ...(ao.maxBudget === undefined ? {} : { maxBudget: ao.maxBudget }), ...input.options, weights: { ...DEFAULTS.weights, ...input.options?.weights } };
  const base = candidatesOf(nodes);
  const ids = base.map((c) => c.nodeId);
  const random = mulberry32(seed), citing = mulberry32(seed ^ 0x9e3779b9);

  let clusters: Cluster[] = [];
  const evidence = new Map<string, { cited: number; missed: number }>(); // `${node}:${cluster}`, no teams
  let live = true; // mode is on from the first question
  let measured: { cited: number; kept: number }[] = [];
  let autoOffs = 0, reOpens = 0;
  const events: string[] = []; // "off@q" / "on@q": the question (1-based) at which routing switched itself off / came back
  const series: Record<Metric, number[]> = Object.fromEntries(METRICS.map((m) => [m, [] as number[]])) as Record<Metric, number[]>;
  const after: { live: boolean; warmth: number; auditShare: number; autoOffs: number; reOpens: number }[] = [];
  const tallyOf = (): Tally => ({ sessions: measured.length, cited: measured.reduce((s, m) => s + m.cited, 0), kept: measured.reduce((s, m) => s + m.kept, 0) });

  let routeMs = 0;
  questions.forEach((question, qi) => {
    const t0 = performance.now();
    const placed = assign(clusters, question);
    clusters = placed.clusters;
    const cluster = placed.cluster;
    const candidates = base.map((c, i): Candidate => {
      const e = evidence.get(`${i}:${cluster}`);
      return e === undefined ? c : { ...c, cited: e.cited, missed: e.missed };
    });
    // As RouterDO.route: live, the route is the one served, at the tally's warmth; not live, what is recorded is the settled route.
    const tally = tallyOf();
    const lane = input.lane?.[qi];
    const bloom = laneScores(lane, ids.length, ao.idfCut ?? 0.25);
    const request = { question, askerTeams: [], mentionsSource: false, teamDescriptions: new Map(), fileTypes: [], candidates };
    let chosen: Set<string>;
    if (arm === "A" || arm === "A+") {
      chosen = new Set(route({ ...request, warmth: forceWarmth ?? (live ? warmth(tally) : 1), ...(arm === "A+" ? { gated: shippedGated(lane, ids) } : {}) }, options, random).nodeIds);
    } else {
      chosen = armRoute(arm, request, options, ao, bloom.score, ids, random);
    }
    const audited = !live || random() < auditShare(tally);
    routeMs += performance.now() - t0;
    const served = audited ? new Set(ids) : chosen;

    const held = new Set((holders[qi] ?? []).map((n) => ids[n] as string));
    const hits = [...served].filter((id) => held.has(id));
    const chosenHits = [...chosen].filter((id) => held.has(id));
    const record = (m: Metric, v: number) => series[m].push(v);
    record("asked", served.size);
    record("nodeRecall", held.size === 0 ? Number.NaN : hits.length / held.size);
    record("hit", held.size === 0 ? Number.NaN : hits.length > 0 ? 1 : 0);
    record("chosenAsked", chosen.size);
    record("chosenNodeRecall", held.size === 0 ? Number.NaN : chosenHits.length / held.size);
    record("chosenHit", held.size === 0 ? Number.NaN : chosenHits.length > 0 ? 1 : 0);
    record("audited", audited ? 1 : 0);
    record("narrowed", served.size < ids.length ? 1 : 0);
    record("live", live ? 1 : 0);
    record("bloomMatched", bloom.score.size);
    record("bloomCover", bloom.score.size > 0 ? 1 : 0);
    record("bloomFalse", [...bloom.score.keys()].filter((i) => !bloom.real.has(i)).length);
    record("chosenFull", chosen.size === ids.length ? 1 : 0);

    // As RouterDO.outcome: the nodes the answer cited, among those asked.
    const cited = hits.filter(() => citeRate >= 1 || citing() < citeRate);
    while (citeMax > 0 && cited.length > citeMax) cited.splice(Math.floor(citing() * cited.length), 1);
    if (cited.length > 0) {
      const citedSet = new Set(cited);
      for (const id of served) {
        const key = `${Number(id)}:${cluster}`;
        const e = evidence.get(key) ?? { cited: 0, missed: 0 };
        if (citedSet.has(id)) e.cited++;
        else e.missed++;
        evidence.set(key, e);
      }
    }
    // As RouterDO.outcome: a route that held every computer asked proves nothing, so it is no row.
    if (audited && !ids.every((id) => chosen.has(id))) {
      // Per question, on hits: did the answer cite any computer, and did the route hold one of those?
      measured.push({ cited: cited.length > 0 ? 1 : 0, kept: cited.some((id) => chosen.has(id)) ? 1 : 0 });
      if (measured.length > GATE_WINDOW) measured = measured.slice(-GATE_WINDOW);
      const next = live ? !mustTurnOff(tallyOf()) : mayTurnOn(tallyOf());
      if (live && !next && forceWarmth == null) { autoOffs++; events.push(`off@${qi + 1}`); }
      if (!live && next && forceWarmth == null) { reOpens++; events.push(`on@${qi + 1}`); }
      live = forceWarmth == null ? next : true;
    }
    const post = tallyOf();
    after.push({ live, warmth: warmth(post), auditShare: auditShare(post), autoOffs, reOpens });
  });

  const out = input.checkpoints.filter((c) => c >= 1 && c <= questions.length).map((c) => {
    const cum: Record<string, number | null> = {}, trail: Record<string, number | null> = {};
    for (const m of METRICS) {
      cum[m] = mean(series[m], 0, c);
      trail[m] = mean(series[m], Math.max(0, c - 50), c);
    }
    const state = after[c - 1] as (typeof after)[number];
    return { c, cum, trail, ...state };
  });
  const result = { checkpoints: out, ms: routeMs / Math.max(1, questions.length), n: questions.length, autoOffs, reOpens, events, narrowed200: mean(series.narrowed, 199, questions.length) };
  if (input.perQuestion !== true) return result;
  const per = Object.fromEntries(METRICS.map((m) => [m, series[m].map((v) => (Number.isNaN(v) ? null : v))]));
  return { ...result, ...per };
}

function main(): void {
  const [input, output] = process.argv.slice(2) as [string, string];
  const parsed = JSON.parse(readFileSync(input, "utf-8")) as { mode?: string; questions: number[][]; nodes: { centroids: number[][] }[] };
  if (parsed.mode === "curve") {
    writeFileSync(output, JSON.stringify(curve(parsed as CurveInput)));
    return;
  }
  const { questions, nodes } = parsed;
  const candidates = candidatesOf(nodes);
  const order: number[][] = [];
  const start = performance.now();
  for (const question of questions) {
    const routed = route({ question, askerTeams: [], mentionsSource: false, teamDescriptions: new Map(), fileTypes: [], candidates }, DEFAULTS, () => 0.5);
    order.push(candidates.map((c, i) => [routed.scores.get(c.nodeId) ?? 0, i] as const).sort((a, b) => b[0] - a[0]).map(([, i]) => i));
  }
  writeFileSync(output, JSON.stringify({ order, ms: (performance.now() - start) / questions.length }));
}

main();
