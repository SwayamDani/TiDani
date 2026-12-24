// RouterDO (RFC 0001 §5.2, implementation plan P8.1): one per org, what a question's route is
// chosen from. A copy of the routing metadata, kept current by OrgDO's and NodeDO's outboxes,
// so it is rebuildable and staleness costs recall, never access: QueryDO hands it the
// session's eligible nodes, and a route is always a subset of them.
//
// Written descriptions are stored as text until QueryDO embeds them: the LLM's credentials
// are the query Worker's alone, so control has no way to, and shouldn't.

import { DurableObject } from "cloudflare:workers";
import {
  type Clearance, decodeBase64Url, MAX_NODES_PER_SESSION, type nodeProtocolV2, type nodeRoutingV3, parseClearance, type RouteAnswer, type RouteAsk, type RouteOutcome, type RoutingMode,
} from "@swarm/contracts";
import {
  assign, auditShare, bloomLane, type Candidate, type Cluster, decodeCentroid, type FilterRef, impliedFileTypes, type Lane, type LaneCandidate, laneProbes,
  mayTurnOn, mentionsFile, mustTurnOff, type Probe, route, type Tally, warmth,
} from "@swarm/router";
import { loadTokenizer, type Tokenizer } from "@swarm/tokenizer";
// A WebAssembly.Module under wrangler (CompiledWasm), as password.ts takes argon2.
import tokenizerWasm from "@swarm/tokenizer/swarm_tokenizer_bg.wasm";
import { log } from "./log.ts";
import { WrongOrgError } from "./org.ts";
import type { Effect } from "./outbox.ts";
import { migrate } from "./schema.ts";

/** Effects' kinds, from OrgDO (the snapshot) and each NodeDO (its own frames). */
export const ROUTING_METADATA = "routing_metadata";
export const NODE_PROFILE = "node_profile";
export const NODE_STATS = "node_stats";

/** The sessions the gate looks back over (RFC 0001 §10.5). */
export const GATE_WINDOW = 1000;
/** How many descriptions one question embeds along the way, at most. */
export const MAX_PENDING_DESCRIPTIONS = 32;

/** What OrgDO knows: the nodes with their teams and descriptions, and the teams'. */
export interface RoutingMetadata {
  readonly mode: RoutingMode;
  readonly nodes: readonly { readonly id: string; readonly teams: readonly string[]; readonly description: string }[];
  readonly teams: readonly { readonly id: string; readonly description: string }[];
  /** The workspace's active routing key's id (never the key), or null if it has none yet. Absent from an older OrgDO. */
  readonly routingKeyId?: string | null;
}

/** The schema, one step per version; exported so a test can replay the last one on old state. */
export const STEPS = [
  `CREATE TABLE identity (one INTEGER PRIMARY KEY CHECK (one = 1), org_id TEXT NOT NULL);
   CREATE TABLE inbox (source TEXT PRIMARY KEY, seq INTEGER NOT NULL);
   CREATE TABLE nodes (
     node_id TEXT PRIMARY KEY,
     teams TEXT NOT NULL DEFAULT '[]',
     profile TEXT,
     stats TEXT
   );
   -- A person's words, by what they describe ('node:<id>', 'team:<id>'), and their embedding once QueryDO has made it.
   CREATE TABLE descriptions (owner TEXT PRIMARY KEY, text TEXT NOT NULL, vector TEXT);`,
  `CREATE TABLE state (one INTEGER PRIMARY KEY CHECK (one = 1), mode TEXT NOT NULL DEFAULT 'off', live INTEGER NOT NULL DEFAULT 0);
   INSERT INTO state (one) VALUES (1);
   CREATE TABLE clusters (id INTEGER PRIMARY KEY, centroid TEXT NOT NULL, size INTEGER NOT NULL);
   -- Sessions a node did and didn't contribute a cited source to, per question cluster and asker's team.
   CREATE TABLE evidence (
     node_id TEXT NOT NULL, cluster INTEGER NOT NULL, team TEXT NOT NULL,
     cited INTEGER NOT NULL DEFAULT 0, missed INTEGER NOT NULL DEFAULT 0,
     PRIMARY KEY (node_id, cluster, team)
   );
   CREATE TABLE timing (node_id TEXT PRIMARY KEY, on_time INTEGER NOT NULL DEFAULT 0, late INTEGER NOT NULL DEFAULT 0);
   -- The last GATE_WINDOW measured sessions: whether the answer cited a computer, and whether the route held one.
   CREATE TABLE measured (seq INTEGER PRIMARY KEY AUTOINCREMENT, cited INTEGER NOT NULL, kept INTEGER NOT NULL);`,
  // Nodes gone from OrgDO's picture: a frame still on its way from one must not bring it back.
  `CREATE TABLE removed (node_id TEXT PRIMARY KEY);`,
  // Everything learned so far counted the documents an answer was given, not the ones it
  // cited: nearly every node, every time. It measured nothing, so it goes.
  `DELETE FROM evidence;
   DELETE FROM measured;
   UPDATE state SET live = 0;`,
  // Routing is live from the first question now (wide while unproven), so an org that set it on
  // under the old gate and is still waiting for it is live too.
  `UPDATE state SET live = 1 WHERE mode = 'on';`,
  // A measured row now means a question (the answer cited some computer; the route held one of
  // them), not a count of computers: the old rows mean something else, and routing that was
  // switched off on them gets another chance.
  `DELETE FROM measured;
   UPDATE state SET live = 1 WHERE mode = 'on';`,
  // Questions a node answered no_match to every search of: it held nothing on their topic.
  // They count as misses too (a node that can't be cited misses), so this tells the two apart.
  `ALTER TABLE evidence ADD COLUMN no_match INTEGER NOT NULL DEFAULT 0;`,
  // node_profile v3 (RFC 0002 §9): the routing key's id the filters must carry, the filters
  // apart from the frames (a route parses every frame; a filter is read only when a question
  // has gate terms), and the Bloom lane's own record: how often a node it added was cited, or
  // answered no_match, so its precision can be measured.
  `ALTER TABLE state ADD COLUMN routing_key_id TEXT;
   CREATE TABLE filters (
     node_id TEXT NOT NULL,
     kind TEXT NOT NULL CHECK (kind IN ('terms', 'names')),
     lo TEXT NOT NULL, hi TEXT NOT NULL,
     key_id TEXT NOT NULL, tokenizer_version INTEGER NOT NULL,
     bits BLOB NOT NULL,
     PRIMARY KEY (node_id, kind, lo, hi)
   );
   CREATE TABLE lane_evidence (
     node_id TEXT NOT NULL, lane TEXT NOT NULL CHECK (lane IN ('terms', 'names')),
     routed INTEGER NOT NULL DEFAULT 0, cited INTEGER NOT NULL DEFAULT 0, no_match INTEGER NOT NULL DEFAULT 0,
     PRIMARY KEY (node_id, lane)
   );`,
];

/** Filters held in memory at most, in bytes; past it they are read from storage per question. */
const FILTER_CACHE_BYTES = 32 * 1024 * 1024;
/** How long the routing key stays in memory before it is asked for again. */
const KEY_TTL_MS = 10 * 60 * 1000;

let tokenizer: Tokenizer | null = null;
/** The tokenizer, once per isolate; null (the lane is off) if the module would not load. */
function theTokenizer(): Tokenizer | null {
  try {
    tokenizer ??= loadTokenizer(tokenizerWasm);
  } catch (err) {
    log("tokenizer_unavailable", { error_type: err instanceof Error ? err.name : typeof err });
  }
  return tokenizer;
}

/** A v3 band as stored: the frame's band without its filters (they are in `filters`). */
type StoredBand = { lo?: string; hi: string; centroids: (string | { c: string; n: number })[] };

/** A stored setting: anything unset or unknown is off. */
export function routingMode(value: string | undefined): RoutingMode {
  return value === "shadow" || value === "on" ? value : "off";
}

interface Frames {
  readonly teams: readonly string[];
  readonly model: string | null;
  readonly bands: Candidate["profile"];
  readonly stats: Candidate["bands"];
}

const teamOf = (teams: readonly string[]): string => [...teams].sort()[0] ?? "";

export class RouterDO extends DurableObject<Env> {
  private readonly sql: SqlStorage;
  /** Parsed frames: JSON of every node on every question would spend the whole budget. */
  #frames: Map<string, Frames> | null = null;
  /** The filters' bits read so far, by row, while within FILTER_CACHE_BYTES. */
  #bits = new Map<string, Uint8Array>();
  #bitsBytes = 0;
  /** The routing key (from OrgDO, in memory only) and the filter keys derived from it. */
  #key: { keyId: string; key: Uint8Array; until: number; derived: Map<string, Uint8Array> } | null = null;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    migrate(this.sql, STEPS);
  }

  /** Bind to `orgId` on first use; another org's id is refused. Throws {@link WrongOrgError}. */
  #identity(orgId: string): void {
    const name = this.ctx.id.name;
    if (name !== undefined && name !== `router:${orgId}`) throw new WrongOrgError("not this org");
    const row = this.sql.exec<{ org_id: string }>("SELECT org_id FROM identity").toArray()[0];
    if (row === undefined) this.sql.exec("INSERT INTO identity (one, org_id) VALUES (1, ?)", orgId);
    else if (row.org_id !== orgId) throw new WrongOrgError("not this org");
  }

  /** An effect from OrgDO or a NodeDO, at least once: a seq already applied from its source changes nothing. */
  apply(orgId: string, effect: Effect): void {
    this.#identity(orgId);
    this.#frames = null;
    this.#bits.clear();
    this.#bitsBytes = 0;
    this.ctx.storage.transactionSync(() => {
      const seen = this.sql.exec<{ seq: number }>("SELECT seq FROM inbox WHERE source = ?", effect.source).toArray()[0];
      if (seen !== undefined && seen.seq >= effect.seq) return;
      this.sql.exec(
        "INSERT INTO inbox (source, seq) VALUES (?, ?) ON CONFLICT (source) DO UPDATE SET seq = excluded.seq",
        effect.source, effect.seq,
      );
      switch (effect.kind) {
        case ROUTING_METADATA:
          this.#metadata(effect.payload as unknown as RoutingMetadata);
          return;
        case NODE_PROFILE:
          this.#nodeFrame("profile", effect.payload);
          return;
        case NODE_STATS:
          this.#nodeFrame("stats", effect.payload);
          return;
        default:
          log("router_effect_ignored", { kind: effect.kind.slice(0, 40) });
      }
    });
  }

  #nodeFrame(column: "profile" | "stats", payload: Record<string, unknown>): void {
    const nodeId = String(payload["nodeId"]);
    if (this.sql.exec("SELECT 1 FROM removed WHERE node_id = ?", nodeId).toArray().length > 0) return;
    let frame = payload["frame"];
    if (column === "profile") {
      // Each profile replaces the last, filters and all: a v2 one (or a v3 one without them) leaves none.
      this.sql.exec("DELETE FROM filters WHERE node_id = ?", nodeId);
      // As NodeDO parsed it: v2, or v3 with its filters.
      const v3 = frame as nodeRoutingV3.NodeProfileV3 | nodeProtocolV2.NodeProfile;
      if (v3.v === 3) {
        for (const band of v3.bands) {
          for (const [kind, f] of [["terms", band.terms], ["names", band.names]] as const) {
            const bits = f === null ? undefined : decodeBase64Url(f.bits);
            if (f === null || bits === undefined) continue;
            this.sql.exec(
              "INSERT INTO filters (node_id, kind, lo, hi, key_id, tokenizer_version, bits) VALUES (?, ?, ?, ?, ?, ?, ?)",
              nodeId, kind, band.lo, band.hi, f.key_id, f.tokenizer_version, bits,
            );
          }
        }
        frame = { ...v3, bands: v3.bands.map((b): StoredBand => ({ lo: b.lo, hi: b.hi, centroids: b.centroids })) };
      }
    }
    this.sql.exec(
      `INSERT INTO nodes (node_id, ${column}) VALUES (?, ?) ON CONFLICT (node_id) DO UPDATE SET ${column} = excluded.${column}`,
      nodeId, JSON.stringify(frame),
    );
  }

  /** OrgDO's whole picture replaces the last: a node or team gone from it goes from here, profile, history and all. */
  #metadata(metadata: RoutingMetadata): void {
    const before = this.sql.exec<{ mode: RoutingMode }>("SELECT mode FROM state").one().mode;
    this.sql.exec("UPDATE state SET mode = ?", metadata.mode);
    // A rotated key: filters under the old id are no longer read, and the key is asked for again.
    if (metadata.routingKeyId !== undefined) {
      this.sql.exec("UPDATE state SET routing_key_id = ?", metadata.routingKeyId);
      if (this.#key?.keyId !== metadata.routingKeyId) this.#key = null;
    }
    // Setting routing on starts it live, unless what was measured already says it shouldn't be.
    if (metadata.mode === "on" && before !== "on") {
      this.sql.exec("UPDATE state SET live = ?", mustTurnOff(this.#tally()) ? 0 : 1);
    }
    const nodes = new Set(metadata.nodes.map((n) => n.id));
    for (const { node_id: id } of this.sql.exec<{ node_id: string }>("SELECT node_id FROM nodes").toArray()) {
      if (nodes.has(id)) continue;
      this.sql.exec("DELETE FROM nodes WHERE node_id = ?", id);
      this.sql.exec("DELETE FROM evidence WHERE node_id = ?", id);
      this.sql.exec("DELETE FROM timing WHERE node_id = ?", id);
      this.sql.exec("DELETE FROM filters WHERE node_id = ?", id);
      this.sql.exec("DELETE FROM lane_evidence WHERE node_id = ?", id);
      this.sql.exec("INSERT OR IGNORE INTO removed (node_id) VALUES (?)", id);
    }
    const written = new Map<string, string>();
    for (const node of metadata.nodes) {
      this.sql.exec("DELETE FROM removed WHERE node_id = ?", node.id);
      this.sql.exec(
        "INSERT INTO nodes (node_id, teams) VALUES (?, ?) ON CONFLICT (node_id) DO UPDATE SET teams = excluded.teams",
        node.id, JSON.stringify(node.teams),
      );
      if (node.description !== "") written.set(`node:${node.id}`, node.description);
    }
    for (const team of metadata.teams) {
      if (team.description !== "") written.set(`team:${team.id}`, team.description);
    }
    for (const { owner } of this.sql.exec<{ owner: string }>("SELECT owner FROM descriptions").toArray()) {
      if (!written.has(owner)) this.sql.exec("DELETE FROM descriptions WHERE owner = ?", owner);
    }
    for (const [owner, text] of written) {
      // Embedded once per change: the same words keep their vector.
      this.sql.exec(
        `INSERT INTO descriptions (owner, text) VALUES (?, ?)
         ON CONFLICT (owner) DO UPDATE SET text = excluded.text, vector = CASE WHEN descriptions.text = excluded.text THEN vector END`,
        owner, text,
      );
    }
  }

  /** Descriptions still to embed, a few at a time: QueryDO embeds them with its question. */
  pendingDescriptions(orgId: string): { owner: string; text: string }[] {
    this.#identity(orgId);
    return this.sql.exec<{ owner: string; text: string }>(
      "SELECT owner, text FROM descriptions WHERE vector IS NULL ORDER BY owner LIMIT ?", MAX_PENDING_DESCRIPTIONS,
    ).toArray();
  }

  /** What QueryDO embedded. Text that changed meanwhile is not overwritten: it is embedded next time. */
  saveDescriptions(orgId: string, embedded: readonly { owner: string; text: string; vector: readonly number[] }[]): void {
    this.#identity(orgId);
    for (const { owner, text, vector } of embedded) {
      this.sql.exec("UPDATE descriptions SET vector = ? WHERE owner = ? AND text = ?", JSON.stringify(vector), owner, text);
    }
  }

  /** The org's setting: `off` costs a question nothing, so QueryDO asks before it embeds. */
  mode(orgId: string): RoutingMode {
    this.#identity(orgId);
    return this.sql.exec<{ mode: RoutingMode }>("SELECT mode FROM state").one().mode;
  }

  /** The last GATE_WINDOW measured sessions, in sum. */
  #tally(): Tally {
    return this.sql.exec<Tally & Record<string, number>>("SELECT count(*) AS sessions, coalesce(sum(cited), 0) AS cited, coalesce(sum(kept), 0) AS kept FROM measured").one();
  }

  #parsed(): Map<string, Frames> {
    if (this.#frames !== null) return this.#frames;
    const rows = this.sql.exec<{ node_id: string; teams: string; profile: string | null; stats: string | null }>("SELECT node_id, teams, profile, stats FROM nodes").toArray();
    this.#frames = new Map(rows.map((row) => {
      // v2 (one centroid per band, a string) or v3 as stored (several, each {c, n}).
      const profile = row.profile === null ? null : JSON.parse(row.profile) as { model: string; bands: StoredBand[] };
      const stats = row.stats === null ? null : JSON.parse(row.stats) as nodeProtocolV2.NodeStats;
      return [row.node_id, {
        teams: JSON.parse(row.teams) as string[], model: profile?.model ?? null,
        bands: (profile?.bands ?? []).map((b) => ({
          ...(b.lo === undefined ? {} : { lo: parseClearance(b.lo) }), hi: parseClearance(b.hi),
          centroids: b.centroids.map((c) => decodeCentroid(typeof c === "string" ? c : c.c)),
        })),
        stats: stats?.bands ?? [],
      }];
    }));
    return this.#frames;
  }

  /**
   * The nodes a question goes to, always a subset of `ask.nodes`. In shadow, and on the audited
   * questions when live, every node is asked and the choice is only recorded. Live routing is
   * wide while unproven (`warmth`) and audited often, then narrows and audits less as measured
   * questions confirm it keeps what answers cite. Whenever it is not live, the route chosen
   * (and recorded) is the settled one.
   */
  async route(orgId: string, prompt: string, ask: RouteAsk): Promise<RouteAnswer> {
    this.#identity(orgId);
    const all = ask.nodes.map((n) => n.nodeId);
    const { mode, live } = this.sql.exec<{ mode: RoutingMode; live: number }>("SELECT mode, live FROM state").one();
    if (mode === "off") return { nodeIds: all, chosen: all, measured: false, cluster: null };
    // Before anything is read for the route: the lane awaits the key, and the reads below don't.
    const gated = await this.#lane(orgId, prompt, ask);

    let cluster: number | null = null;
    if (ask.question !== null) {
      const clusters = this.sql.exec<{ centroid: string; size: number }>("SELECT centroid, size FROM clusters ORDER BY id").toArray()
        .map((c): Cluster => ({ centroid: JSON.parse(c.centroid) as number[], size: c.size }));
      const placed = assign(clusters, ask.question);
      cluster = placed.cluster;
      const moved = placed.clusters[cluster];
      if (moved !== undefined) {
        this.sql.exec(
          "INSERT INTO clusters (id, centroid, size) VALUES (?, ?, ?) ON CONFLICT (id) DO UPDATE SET centroid = excluded.centroid, size = excluded.size",
          cluster, JSON.stringify(moved.centroid), moved.size,
        );
      }
    }
    const written = new Map(this.sql.exec<{ owner: string; vector: string }>("SELECT owner, vector FROM descriptions WHERE vector IS NOT NULL").toArray()
      .map((d) => [d.owner, JSON.parse(d.vector) as number[]]));
    const team = teamOf(ask.teams);
    const evidence = new Map(this.sql.exec<{ node_id: string; cited: number; missed: number }>(
      "SELECT node_id, cited, missed FROM evidence WHERE cluster = ? AND team = ?", cluster ?? -1, team,
    ).toArray().map((e) => [e.node_id, e]));
    const timing = new Map(this.sql.exec<{ node_id: string; on_time: number; late: number }>("SELECT node_id, on_time, late FROM timing").toArray()
      .map((t) => [t.node_id, t]));
    const frames = this.#parsed();
    const candidates = ask.nodes.map((n): Candidate => {
      const f = frames.get(n.nodeId);
      const seen = evidence.get(n.nodeId);
      const times = timing.get(n.nodeId);
      const answered = (times?.on_time ?? 0) + (times?.late ?? 0);
      return {
        nodeId: n.nodeId, level: parseClearance(n.level), teams: f?.teams ?? [],
        // A profile in another model can't be compared with this question.
        profile: f?.model === ask.model ? f.bands : [],
        written: written.get(`node:${n.nodeId}`) ?? null, bands: f?.stats ?? [],
        cited: seen?.cited ?? 0, missed: seen?.missed ?? 0, onTime: answered === 0 ? null : (times?.on_time ?? 0) / answered,
      };
    });
    const teamDescriptions = new Map([...written].filter(([owner]) => owner.startsWith("team:")).map(([owner, v]) => [owner.slice("team:".length), v]));
    const tally = this.#tally();
    const chosen = route({
      // Not live (shadow, or switched off), what is recorded is the route that would serve once
      // settled: that is what re-opening has to be judged on. Live, it is the route as served.
      warmth: mode === "on" && live === 1 ? warmth(tally) : 1,
      question: ask.question, askerTeams: ask.teams, teamDescriptions, candidates,
      mentionsSource: ask.mentionsSource || mentionsFile(prompt), fileTypes: [...ask.fileTypes, ...impliedFileTypes(prompt)], gated,
    });
    const routing = mode === "on" && live === 1 && Math.random() >= auditShare(tally);
    const lanes = Object.fromEntries(chosen.gated.flatMap((id) => { const lane = gated.get(id); return lane === undefined ? [] : [[id, lane]]; }));
    const ranking = [...chosen.scores].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).slice(0, MAX_NODES_PER_SESSION)
      .map(([id, s]): [string, number] => [id, Math.round(s * 1000) / 1000]);
    return { nodeIds: routing ? chosen.nodeIds : all, chosen: chosen.nodeIds, measured: !routing, cluster, gated: lanes, ranking };
  }

  /**
   * The Bloom lane (RFC 0002 §9.3): the eligible nodes whose filters hold the question's gate
   * terms (all of them) or a name it mentions, at levels the asker may read there. Empty when
   * the question has none, the workspace has no key yet, or nothing could be loaded: the route
   * is then exactly the one without the lane. Neither the question, its terms nor the key is
   * logged here.
   */
  async #lane(orgId: string, prompt: string, ask: RouteAsk): Promise<Map<string, Lane>> {
    const none = new Map<string, Lane>();
    const keyId = this.sql.exec<{ routing_key_id: string | null }>("SELECT routing_key_id FROM state").one().routing_key_id;
    if (keyId === null) return none;
    const tok = theTokenizer();
    if (tok === null) return none;
    const { gateTerms, nameProbes } = laneProbes(tok, prompt);
    if (gateTerms.length === 0 && nameProbes.length === 0) return none;
    // Only the filters of eligible nodes under the current key and tokenizer, and of those only
    // the ones wholly at or below the asker's level on that node (§10.4), are ever read.
    const levels = new Map(ask.nodes.map((n) => [n.nodeId, parseClearance(n.level)]));
    const rows = this.sql.exec<{ node_id: string; kind: Lane; lo: string; hi: string }>(
      "SELECT node_id, kind, lo, hi FROM filters WHERE key_id = ? AND tokenizer_version = ? ORDER BY node_id", keyId, tok.version,
    ).toArray().filter((r) => levels.has(r.node_id));
    if (rows.length === 0) return none;
    const key = await this.#routingKey(orgId, keyId);
    if (key === null) return none;
    const candidates: LaneCandidate[] = ask.nodes.map((n) => {
      const level = levels.get(n.nodeId) as Clearance;
      return {
        nodeId: n.nodeId, level,
        filters: rows.filter((r) => r.node_id === n.nodeId).map((r): FilterRef => {
          const lo = parseClearance(r.lo), hi = parseClearance(r.hi);
          // Read lazily: bloomLane touches `bits` only of a filter it may read.
          const bits = (): Uint8Array => this.#filterBits(r.node_id, r.kind, r.lo, r.hi);
          return { kind: r.kind, lo, hi, keyId, tokenizerVersion: tok.version, get bits() { return bits(); } };
        }),
      };
    });
    const probe: Probe = {
      keyId, tokenizerVersion: tok.version,
      filterKey: (kind, lo, hi) => {
        const name = `${kind}\u0000${lo}\u0000${hi}`;
        let derived = key.derived.get(name);
        if (derived === undefined) {
          derived = tok.filterKey(key.key, kind, lo, hi);
          key.derived.set(name, derived);
        }
        return derived;
      },
      contains: (bits, filterKey, term) => tok.contains(bits, filterKey, term),
    };
    return bloomLane(candidates, gateTerms, nameProbes, probe);
  }

  /** One filter's bits, kept in memory while the cache is within its budget. */
  #filterBits(nodeId: string, kind: string, lo: string, hi: string): Uint8Array {
    const name = `${nodeId}\u0000${kind}\u0000${lo}\u0000${hi}`;
    const held = this.#bits.get(name);
    if (held !== undefined) return held;
    const row = this.sql.exec<{ bits: ArrayBuffer }>("SELECT bits FROM filters WHERE node_id = ? AND kind = ? AND lo = ? AND hi = ?", nodeId, kind, lo, hi).toArray()[0];
    const bits = new Uint8Array(row?.bits ?? new ArrayBuffer(0));
    if (this.#bitsBytes + bits.byteLength <= FILTER_CACHE_BYTES) {
      this.#bits.set(name, bits);
      this.#bitsBytes += bits.byteLength;
    }
    return bits;
  }

  /** The routing key with id `keyId`, from OrgDO, held in memory for KEY_TTL_MS; null if OrgDO's is another (a rotation on its way) or unreachable. */
  async #routingKey(orgId: string, keyId: string): Promise<{ key: Uint8Array; derived: Map<string, Uint8Array> } | null> {
    if (this.#key !== null && this.#key.keyId === keyId && Date.now() < this.#key.until) return this.#key;
    try {
      const found = await this.env.ORG.getByName(`org:${orgId}`).routingKey(orgId, null);
      const key = found === null ? undefined : decodeBase64Url(found.key);
      if (found === null || key === undefined || found.keyId !== keyId) return null;
      this.#key = { keyId, key, until: Date.now() + KEY_TTL_MS, derived: new Map() };
      return this.#key;
    } catch (err) {
      log("router_key_unavailable", { org_id: orgId, error_type: err instanceof Error ? err.name : typeof err });
      return null;
    }
  }

  /** What a finished question taught: evidence for the nodes it asked and, if it asked them all, the gate. */
  outcome(orgId: string, o: RouteOutcome): void {
    this.#identity(orgId);
    this.ctx.storage.transactionSync(() => {
      const team = teamOf(o.teams);
      const entries = Object.entries(o.cited).filter(([, n]) => n > 0);
      // An answer that cites nothing says nothing about any node.
      if (o.cluster !== null && entries.length > 0) {
        for (const nodeId of o.queried) {
          const hit = (o.cited[nodeId] ?? 0) > 0;
          this.sql.exec(
            `INSERT INTO evidence (node_id, cluster, team, cited, missed) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (node_id, cluster, team) DO UPDATE SET cited = cited + excluded.cited, missed = missed + excluded.missed`,
            nodeId, o.cluster, team, hit ? 1 : 0, hit ? 0 : 1,
          );
        }
      }
      // A node that held nothing on the topic: a miss in the cluster, and counted apart. It can't have been cited.
      if (o.cluster !== null) {
        const queried = new Set(o.queried);
        for (const nodeId of new Set(o.noMatch ?? [])) {
          if (!queried.has(nodeId) || (o.cited[nodeId] ?? 0) > 0) continue;
          if (entries.length > 0) {
            this.sql.exec("UPDATE evidence SET no_match = no_match + 1 WHERE node_id = ? AND cluster = ? AND team = ?", nodeId, o.cluster, team);
          } else {
            this.sql.exec(
              `INSERT INTO evidence (node_id, cluster, team, cited, missed, no_match) VALUES (?, ?, ?, 0, 1, 1)
               ON CONFLICT (node_id, cluster, team) DO UPDATE SET missed = missed + 1, no_match = no_match + 1`,
              nodeId, o.cluster, team,
            );
          }
        }
      }
      // The Bloom lane's own record, per node and lane, whatever the cluster: whether a node it
      // added was cited, or held nothing (no_match, a wasted route; counted above as a miss too).
      const queried = new Set(o.queried);
      const noMatch = new Set(o.noMatch ?? []);
      for (const [nodeId, lane] of Object.entries(o.gated ?? {})) {
        // An RPC payload: the type is QueryDO's word, the CHECK constraint would refuse anything else.
        if (!queried.has(nodeId) || !(["terms", "names"] as unknown[]).includes(lane)) continue;
        const cited = (o.cited[nodeId] ?? 0) > 0 ? 1 : 0;
        const wasted = cited === 0 && noMatch.has(nodeId) ? 1 : 0;
        this.sql.exec(
          `INSERT INTO lane_evidence (node_id, lane, routed, cited, no_match) VALUES (?, ?, 1, ?, ?)
           ON CONFLICT (node_id, lane) DO UPDATE SET routed = routed + 1, cited = cited + excluded.cited, no_match = no_match + excluded.no_match`,
          nodeId, lane, cited, wasted,
        );
      }
      for (const [nodes, column] of [[o.onTime, "on_time"], [o.late, "late"]] as const) {
        for (const nodeId of nodes) {
          this.sql.exec(`INSERT INTO timing (node_id, ${column}) VALUES (?, 1) ON CONFLICT (node_id) DO UPDATE SET ${column} = ${column} + 1`, nodeId);
        }
      }
      if (!o.measured) return;
      const chosen = new Set(o.chosen);
      // A route that held every computer asked proves nothing about routing: it cannot miss. It
      // is not a row, so it can neither close the gate nor open it (C5).
      if (o.queried.length > 0 && o.queried.every((id) => chosen.has(id))) return;
      // Per question, on hits: a route cannot hold every computer an answer cites, but it has to
      // hold one of them. An answer that cited nothing is a row, but judges nothing.
      this.sql.exec("INSERT INTO measured (cited, kept) VALUES (?, ?)", entries.length > 0 ? 1 : 0, entries.some(([id]) => chosen.has(id)) ? 1 : 0);
      this.sql.exec("DELETE FROM measured WHERE seq <= (SELECT max(seq) FROM measured) - ?", GATE_WINDOW);
      this.#gate(orgId);
    });
  }

  /**
   * §10.5: routing starts live with the setting, so this only watches it. It turns routing off
   * by itself when the route held a cited computer for under 0.95 of the last 1,000 sessions' questions
   * that cited anything (with enough of them to judge), and brings it back once the Wilson lower bound of that recall is 0.95 again.
   */
  #gate(orgId: string): void {
    const tally = this.#tally();
    const { mode, live } = this.sql.exec<{ mode: RoutingMode; live: number }>("SELECT mode, live FROM state").one();
    const next = mode === "on" && (live === 1 ? !mustTurnOff(tally) : mayTurnOn(tally));
    if (next === (live === 1)) return;
    this.sql.exec("UPDATE state SET live = ?", next ? 1 : 0);
    log(next ? "routing_live" : "routing_auto_off", { org_id: orgId, sessions: tally.sessions, cited: tally.cited, kept: tally.kept });
  }

  /** How routing is doing, for the admin UI. */
  status(orgId: string): { mode: RoutingMode; live: boolean; profiled: number; warmth: number; auditShare: number } & Tally {
    this.#identity(orgId);
    const { mode, live } = this.sql.exec<{ mode: RoutingMode; live: number }>("SELECT mode, live FROM state").one();
    const tally = this.#tally();
    const profiled = [...this.#parsed().values()].filter((f) => f.bands.length > 0).length;
    return { mode, live: live === 1, profiled, warmth: warmth(tally), auditShare: auditShare(tally), ...tally };
  }

  /** A node's latest frames, for the admin UI and tests: what the router has to go on. */
  node(orgId: string, nodeId: string): { teams: string[]; profile: nodeProtocolV2.NodeProfile | null; stats: nodeProtocolV2.NodeStats | null } | null {
    this.#identity(orgId);
    const row = this.sql.exec<{ teams: string; profile: string | null; stats: string | null }>(
      "SELECT teams, profile, stats FROM nodes WHERE node_id = ?", nodeId,
    ).toArray()[0];
    if (row === undefined) return null;
    return {
      teams: JSON.parse(row.teams) as string[],
      profile: row.profile === null ? null : JSON.parse(row.profile) as nodeProtocolV2.NodeProfile,
      stats: row.stats === null ? null : JSON.parse(row.stats) as nodeProtocolV2.NodeStats,
    };
  }

  /** The org's purge: it is a copy, and a copy of what is gone goes too (RFC 0001 §13.2). */
  async purge(orgId: string): Promise<void> {
    this.#identity(orgId);
    this.#frames = null;
    await this.ctx.storage.deleteAll();
    log("router_purged", { org_id: orgId });
    migrate(this.sql, STEPS);
  }
}
