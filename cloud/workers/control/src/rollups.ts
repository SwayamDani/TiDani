// The org's query events, rolled up by the hour in OrgDO (implementation plan P5.5, §9:
// "query_events → hourly rollups only"). The raw events go to R2 as Parquet from the
// consumers Worker, which folds each batch in here, once per session (the queue delivers at
// least once). The admin dashboards read these: queries per topic and per node
// (/relay/metrics/breakdown), per team (/relay/metrics/by-team), and from P7 the summary
// that names people (/relay/metrics, by their sealed emails in `people`) with the latest
// events (query_recent, the last RECENT_KEPT). Nothing here holds a prompt or an answer.

/** The hour an event falls in: ms since the epoch, floored to the hour. */
export const HOUR_MS = 3_600_000;
/** How long a session id is remembered against a redelivery. */
const SEEN_MS = 7 * 24 * HOUR_MS;

export const ROLLUP_SCHEMA = `
  CREATE TABLE query_hours (
    hour INTEGER NOT NULL,
    user_id TEXT NOT NULL,
    intent TEXT NOT NULL,
    outcome TEXT NOT NULL,
    n INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    PRIMARY KEY (hour, user_id, intent, outcome)
  );
  CREATE TABLE query_node_hours (hour INTEGER NOT NULL, node_id TEXT NOT NULL, n INTEGER NOT NULL, PRIMARY KEY (hour, node_id));
  CREATE TABLE query_seen (session_id TEXT PRIMARY KEY, at INTEGER NOT NULL);
  CREATE INDEX query_seen_at ON query_seen (at);`;

/** P7: the latest events one by one, for the summary's and the activity log's recent lists. */
export const RECENT_SCHEMA = `
  CREATE TABLE query_recent (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    ts INTEGER NOT NULL,
    intent TEXT,
    verticals TEXT NOT NULL,
    nodes_queried INTEGER NOT NULL,
    chunks_returned INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    error_code TEXT,
    duration_ms INTEGER NOT NULL
  );
  CREATE INDEX query_recent_ts ON query_recent (ts);`;

/** How many events query_recent keeps; the server listed at most 500 (/relay/logs's limit). */
export const RECENT_KEPT = 500;

/** What a rollup takes of one event (the consumers Worker sends these). */
export interface RollupEvent {
  readonly session_id: string;
  readonly user_id: string;
  readonly ts: number;
  readonly outcome: string;
  readonly intent: string | null;
  readonly node_ids: readonly string[];
  readonly duration_ms: number;
  /** P7, for the recent list; absent from a sender before it. */
  readonly error_code?: string | null;
  readonly verticals?: readonly string[];
  readonly chunks_returned?: number;
}

/** Fold `events` in, skipping any session already counted. Returns how many were new. Call inside a transaction. */
export function addEvents(sql: SqlStorage, events: readonly RollupEvent[], now = Date.now()): number {
  sql.exec("DELETE FROM query_seen WHERE at < ?", now - SEEN_MS);
  let added = 0;
  for (const e of events) {
    if (sql.exec("INSERT INTO query_seen (session_id, at) VALUES (?, ?) ON CONFLICT DO NOTHING RETURNING 1", e.session_id, now).toArray().length === 0) continue;
    const hour = Math.floor(e.ts / HOUR_MS) * HOUR_MS;
    sql.exec(
      `INSERT INTO query_hours (hour, user_id, intent, outcome, n, duration_ms) VALUES (?, ?, ?, ?, 1, ?)
       ON CONFLICT (hour, user_id, intent, outcome) DO UPDATE SET n = n + 1, duration_ms = duration_ms + excluded.duration_ms`,
      hour, e.user_id, e.intent ?? "", e.outcome, Math.max(0, Math.trunc(e.duration_ms)),
    );
    for (const nodeId of new Set(e.node_ids)) {
      sql.exec(
        "INSERT INTO query_node_hours (hour, node_id, n) VALUES (?, ?, 1) ON CONFLICT (hour, node_id) DO UPDATE SET n = n + 1",
        hour, nodeId,
      );
    }
    sql.exec(
      "INSERT INTO query_recent (session_id, user_id, ts, intent, verticals, nodes_queried, chunks_returned, outcome, error_code, duration_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
      e.session_id, e.user_id, e.ts, e.intent, JSON.stringify(e.verticals ?? []), new Set(e.node_ids).size, Math.max(0, Math.trunc(e.chunks_returned ?? 0)),
      e.outcome, e.error_code ?? null, Math.max(0, Math.trunc(e.duration_ms)),
    );
    added += 1;
  }
  if (added > 0) sql.exec("DELETE FROM query_recent WHERE id <= (SELECT max(id) FROM query_recent) - ?", RECENT_KEPT);
  return added;
}

export interface RecentEvent {
  readonly id: number; readonly user_id: string; readonly intent: string | null; readonly verticals: string[]; readonly nodes_queried: number;
  readonly chunks_returned: number; readonly outcome: string; readonly error_code: string | null; readonly duration_ms: number; readonly ts: number;
}

/** The latest events since `since` (ms), newest first. */
export function recentEvents(sql: SqlStorage, since: number, limit: number): RecentEvent[] {
  return sql.exec<Omit<RecentEvent, "verticals"> & { verticals: string }>(
    "SELECT id, user_id, intent, verticals, nodes_queried, chunks_returned, outcome, error_code, duration_ms, ts FROM query_recent WHERE ts >= ? ORDER BY ts DESC, id DESC LIMIT ?",
    since, limit,
  ).toArray().map((r) => ({ ...r, verticals: JSON.parse(r.verticals) as string[] }));
}

const SUCCESS = "outcome IN ('ok', 'no_results')";

/** query_events.summary's counts: totals, and per person (by user id; the caller names them). */
export function summaryCounts(sql: SqlStorage, since: number): {
  total: number; ok: number; avgMs: number; perUser: { user_id: string; t: number; s: number }[];
} {
  const agg = sql.exec<{ total: number | null; ok: number | null; ms: number | null }>(
    `SELECT sum(n) AS total, sum(CASE WHEN ${SUCCESS} THEN n ELSE 0 END) AS ok, sum(duration_ms) AS ms FROM query_hours WHERE hour >= ?`, since,
  ).one();
  const total = agg.total ?? 0;
  const perUser = sql.exec<{ user_id: string; t: number; s: number }>(
    `SELECT user_id, sum(n) AS t, sum(CASE WHEN ${SUCCESS} THEN n ELSE 0 END) AS s FROM query_hours WHERE hour >= ? GROUP BY user_id`, since,
  ).toArray();
  return { total, ok: agg.ok ?? 0, avgMs: total === 0 ? 0 : Math.trunc((agg.ms ?? 0) / total), perUser };
}

/** The server's _RANGE_HOURS: a known range, or all time. */
const RANGE_HOURS: Readonly<Record<string, number>> = { "1h": 1, "24h": 24, "7d": 168, "30d": 720, "90d": 2160 };

/** The first hour a range covers; the hour the cut falls in is counted whole. */
export function sinceHour(range: string | null, now = Date.now()): number {
  const hours = range === null ? undefined : RANGE_HOURS[range];
  return hours === undefined ? 0 : Math.floor((now - hours * HOUR_MS) / HOUR_MS) * HOUR_MS;
}

/** query_events.breakdown: queries per intent (the top 10) and per node, by its current name. */
export function breakdown(sql: SqlStorage, since: number): { topics: { topic: string; count: number }[]; per_node: { node: string; queries: number }[] } {
  const topics = sql.exec<{ topic: string; count: number }>(
    `SELECT CASE WHEN intent = '' THEN 'general query' ELSE intent END AS topic, sum(n) AS count
     FROM query_hours WHERE hour >= ? GROUP BY 1 ORDER BY count DESC, topic LIMIT 10`, since,
  ).toArray();
  const perNode = sql.exec<{ node: string; queries: number }>(
    `SELECT coalesce(nodes.name, 'removed node') AS node, sum(q.n) AS queries
     FROM query_node_hours q LEFT JOIN nodes ON nodes.id = q.node_id WHERE q.hour >= ? GROUP BY 1 ORDER BY queries DESC, node`, since,
  ).toArray();
  return { topics, per_node: perNode };
}

/** relay_metrics_by_team: each member's queries counted toward every team they are in, teams by name. */
export function byTeam(sql: SqlStorage, since: number): { name: string; queries: number }[] {
  return sql.exec<{ name: string; queries: number }>(
    `WITH per AS (SELECT user_id, sum(n) AS n FROM query_hours WHERE hour >= ? GROUP BY user_id)
     SELECT t.name AS name, coalesce(sum(per.n), 0) AS queries
     FROM teams t LEFT JOIN team_members tm ON tm.team_id = t.id LEFT JOIN per ON per.user_id = tm.user_id
     GROUP BY t.id, t.name ORDER BY t.name`, since,
  ).toArray();
}

/** The ranges the daily chart takes (GET /relay/metrics/daily). */
export const DAILY_RANGES = ["24h", "7d", "30d"] as const;
export type DailyRange = (typeof DAILY_RANGES)[number];
const DAY_MS = 24 * HOUR_MS;

/**
 * Questions per UTC day over `range`: every day the window touches, oldest first, a day with
 * none listed as zeros so a chart has no gaps (24h is yesterday and today). The window starts
 * where {@link sinceHour} puts it; counts only, from the hourly rollups.
 */
export function dailyCounts(sql: SqlStorage, range: string, now = Date.now()): { day: string; total: number; successful: number; failed: number }[] {
  const since = sinceHour(range, now);
  const counted = new Map<number, { t: number; s: number }>();
  for (const r of sql.exec<{ d: number; t: number; s: number }>(
    `SELECT hour / ${String(DAY_MS)} AS d, sum(n) AS t, sum(CASE WHEN ${SUCCESS} THEN n ELSE 0 END) AS s FROM query_hours WHERE hour >= ? GROUP BY d`, since,
  )) counted.set(r.d, { t: r.t, s: r.s });
  const out: { day: string; total: number; successful: number; failed: number }[] = [];
  for (let d = Math.floor(since / DAY_MS); d <= Math.floor(now / DAY_MS); d++) {
    const c = counted.get(d) ?? { t: 0, s: 0 };
    out.push({ day: new Date(d * DAY_MS).toISOString().slice(0, 10), total: c.t, successful: c.s, failed: c.t - c.s });
  }
  return out;
}

/** The admin's "clear metrics": every rollup goes; how many events they counted. */
export function clearRollups(sql: SqlStorage): number {
  const deleted = sql.exec<{ n: number | null }>("SELECT sum(n) AS n FROM query_hours").one().n ?? 0;
  sql.exec("DELETE FROM query_hours; DELETE FROM query_node_hours; DELETE FROM query_recent");
  return deleted;
}
