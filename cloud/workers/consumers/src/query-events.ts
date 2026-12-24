// The query-events queue (P5.5): each batch of finished questions' events, as UserDO sent
// them (control/src/query-events.ts), goes to R2 as Parquet, one object per org and day,
// then into each org's hourly rollups in its OrgDO.
//
// Delivery is at least once. An object's key is made from its events' session ids, so a
// batch delivered again writes the same key over itself rather than a second copy; the
// rollups count each session once. A message that doesn't parse is acknowledged and
// dropped (logged), never retried: it can't get better. Anything else that fails is retried,
// and after max_retries goes to the dead-letter queue (an alert).

import { parquetWriteBuffer } from "hyparquet-writer";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const OUTCOMES = new Set(["ok", "no_results", "error", "cancelled", "timeout"]);

/** One event as it travels on the queue. */
export interface QueuedQueryEvent {
  readonly org_id: string;
  readonly user_id: string;
  readonly session_id: string;
  readonly ts: number;
  readonly outcome: string;
  readonly error_code: string | null;
  readonly intent: string | null;
  readonly verticals: readonly string[];
  readonly node_ids: readonly string[];
  readonly chunks_returned: number;
  readonly duration_ms: number;
  readonly stage_ms: Readonly<Record<string, number>>;
  readonly denials: readonly { node_id: string; reason: string }[];
}

interface OrgRollups {
  rollup(orgId: string, events: readonly {
    session_id: string; user_id: string; ts: number; outcome: string; intent: string | null; node_ids: readonly string[]; duration_ms: number;
    error_code: string | null; verticals: readonly string[]; chunks_returned: number;
  }[]): Promise<{ added: number }>;
}

function log(event: string, fields: Record<string, string | number> = {}): void {
  console.log(JSON.stringify({ event, ...fields }));
}

const strings = (v: unknown): v is string[] => Array.isArray(v) && v.every((s) => typeof s === "string");
const int = (v: unknown): v is number => typeof v === "number" && Number.isInteger(v) && v >= 0;

/** The event a message carries, or null: never trusted further than its shape. */
export function parseEvent(body: unknown): QueuedQueryEvent | null {
  if (typeof body !== "object" || body === null) return null;
  const e = body as Record<string, unknown>;
  if (typeof e["org_id"] !== "string" || !UUID.test(e["org_id"]) || typeof e["user_id"] !== "string" || !UUID.test(e["user_id"])) return null;
  if (typeof e["session_id"] !== "string" || !UUID.test(e["session_id"]) || !int(e["ts"])) return null;
  if (typeof e["outcome"] !== "string" || !OUTCOMES.has(e["outcome"])) return null;
  if (!(e["error_code"] === null || typeof e["error_code"] === "string") || !(e["intent"] === null || typeof e["intent"] === "string")) return null;
  if (!strings(e["verticals"]) || !strings(e["node_ids"]) || !int(e["chunks_returned"]) || !int(e["duration_ms"])) return null;
  if (typeof e["stage_ms"] !== "object" || e["stage_ms"] === null || !Array.isArray(e["denials"])) return null;
  return e as unknown as QueuedQueryEvent;
}

/** One day's events of one org, as Parquet. */
export function toParquet(events: readonly QueuedQueryEvent[]): ArrayBuffer {
  const column = <T>(pick: (e: QueuedQueryEvent) => T) => events.map(pick);
  return parquetWriteBuffer({
    columnData: [
      { name: "org_id", data: column((e) => e.org_id), type: "STRING" },
      { name: "user_id", data: column((e) => e.user_id), type: "STRING" },
      { name: "session_id", data: column((e) => e.session_id), type: "STRING" },
      { name: "ts", data: column((e) => new Date(e.ts)), type: "TIMESTAMP" },
      { name: "outcome", data: column((e) => e.outcome), type: "STRING" },
      { name: "error_code", data: column((e) => e.error_code), type: "STRING" },
      { name: "intent", data: column((e) => e.intent), type: "STRING" },
      { name: "verticals", data: column((e) => JSON.stringify(e.verticals)), type: "JSON" },
      { name: "node_ids", data: column((e) => JSON.stringify(e.node_ids)), type: "JSON" },
      { name: "chunks_returned", data: column((e) => e.chunks_returned), type: "INT32" },
      { name: "duration_ms", data: column((e) => e.duration_ms), type: "INT32" },
      { name: "stage_ms", data: column((e) => JSON.stringify(e.stage_ms)), type: "JSON" },
      { name: "denials", data: column((e) => JSON.stringify(e.denials)), type: "JSON" },
    ],
  });
}

/** `{org}/{yyyy-mm-dd}/{hash of the sorted session ids}.parquet`: the same events, the same key. */
export async function objectKey(orgId: string, day: string, events: readonly QueuedQueryEvent[]): Promise<string> {
  const ids = events.map((e) => e.session_id).sort().join(",");
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(ids)));
  const hex = Array.from(digest.slice(0, 16), (b) => b.toString(16).padStart(2, "0")).join("");
  return `${orgId}/${day}/${hex}.parquet`;
}

export async function queryEvents(batch: MessageBatch, env: Env): Promise<void> {
  const groups = new Map<string, { orgId: string; day: string; messages: Message[]; events: QueuedQueryEvent[] }>();
  for (const message of batch.messages) {
    const event = parseEvent(message.body);
    if (event === null) {
      log("query_event_unreadable", { id: message.id });
      message.ack();
      continue;
    }
    const day = new Date(event.ts).toISOString().slice(0, 10);
    const key = `${event.org_id}/${day}`;
    const group = groups.get(key) ?? { orgId: event.org_id, day, messages: [], events: [] };
    group.messages.push(message);
    group.events.push(event);
    groups.set(key, group);
  }
  for (const group of groups.values()) {
    try {
      const key = await objectKey(group.orgId, group.day, group.events);
      await env.QUERY_EVENTS_BUCKET.put(key, toParquet(group.events), { httpMetadata: { contentType: "application/vnd.apache.parquet" } });
      const org = env.ORG.getByName(`org:${group.orgId}`) as unknown as OrgRollups;
      await org.rollup(group.orgId, group.events.map((e) => ({
        session_id: e.session_id, user_id: e.user_id, ts: e.ts, outcome: e.outcome, intent: e.intent, node_ids: e.node_ids, duration_ms: e.duration_ms,
        // P7: what the recent list shows (/relay/metrics, /relay/logs); still never the prompt.
        error_code: e.error_code, verticals: e.verticals, chunks_returned: e.chunks_returned,
      })));
      for (const m of group.messages) m.ack();
    } catch (err) {
      log("query_events_failed", { org_id: group.orgId, count: group.messages.length, error_type: err instanceof Error ? err.name : typeof err });
      for (const m of group.messages) m.retry();
    }
  }
}
