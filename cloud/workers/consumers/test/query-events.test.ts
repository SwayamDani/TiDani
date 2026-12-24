// P5.5: the query-events queue to R2 as Parquet, and to each org's rollups.

import { createExecutionContext, createMessageBatch, getQueueResult } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { parquetReadObjects } from "hyparquet";
import { describe, expect, it } from "vitest";
import worker from "../src/index.ts";
import { objectKey, parseEvent, type QueuedQueryEvent, toParquet } from "../src/query-events.ts";
import type { FakeOrgDO } from "./entry.ts";

function event(overrides: Partial<QueuedQueryEvent> = {}): QueuedQueryEvent {
  return {
    org_id: crypto.randomUUID(), user_id: crypto.randomUUID(), session_id: crypto.randomUUID(), ts: Date.UTC(2026, 9, 24, 13, 30),
    outcome: "ok", error_code: null, intent: "lookup", verticals: ["text"], node_ids: [crypto.randomUUID()], chunks_returned: 3,
    duration_ms: 1_234, stage_ms: { retrieve: 400 }, denials: [], ...overrides,
  };
}

const orgOf = (orgId: string) => env.ORG.getByName(`org:${orgId}`) as unknown as DurableObjectStub<FakeOrgDO>;
const rollupsOf = async (orgId: string) => JSON.parse(await orgOf(orgId).rollups()) as { org_id: string; events: Record<string, unknown>[] }[];

async function deliver(bodies: unknown[]) {
  const batch = createMessageBatch("swarm-query-events", bodies.map((body, i) => ({ id: `m${String(i)}`, timestamp: new Date(), attempts: 1, body })));
  const ctx = createExecutionContext();
  await worker.queue(batch, env);
  return getQueueResult(batch, ctx);
}

describe("an event", () => {
  it("is taken only in its own shape", () => {
    expect(parseEvent(event())).not.toBeNull();
    expect(parseEvent({ ...event(), org_id: "not-an-id" })).toBeNull();
    expect(parseEvent({ ...event(), outcome: "maybe" })).toBeNull();
    expect(parseEvent({ ...event(), duration_ms: -1 })).toBeNull();
    expect(parseEvent("text")).toBeNull();
  });

  it("is written as Parquet a reader takes back", async () => {
    const e = event({ intent: null, error_code: "llm_unavailable", outcome: "error" });
    const rows = await parquetReadObjects({ file: toParquet([e]) });
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ org_id: e.org_id, user_id: e.user_id, session_id: e.session_id, outcome: "error", error_code: "llm_unavailable", intent: null, chunks_returned: 3, duration_ms: 1_234 });
    expect((rows[0] as { ts: Date }).ts.getTime()).toBe(e.ts);
    expect(JSON.parse(rows[0]?.["node_ids"] as string)).toEqual(e.node_ids);
  });

  it("has a key made of its sessions: the same events, the same object", async () => {
    const a = event();
    const b = event({ org_id: a.org_id });
    expect(await objectKey(a.org_id, "2026-10-24", [a, b])).toBe(await objectKey(a.org_id, "2026-10-24", [b, a]));
    expect(await objectKey(a.org_id, "2026-10-24", [a])).not.toBe(await objectKey(a.org_id, "2026-10-24", [a, b]));
    expect(await objectKey(a.org_id, "2026-10-24", [a])).toMatch(new RegExp(`^${a.org_id}/2026-10-24/[0-9a-f]{32}\\.parquet$`));
  });
});

describe("a batch", () => {
  it("goes to R2 per org and day, and to each org's rollups; every message is acknowledged", async () => {
    const one = event();
    const sameDay = event({ org_id: one.org_id, ts: one.ts + 60_000 });
    const nextDay = event({ org_id: one.org_id, ts: one.ts + 24 * 3_600_000 });
    const other = event();
    const result = await deliver([one, sameDay, nextDay, other]);
    expect(result.explicitAcks.sort()).toEqual(["m0", "m1", "m2", "m3"]);
    const listed = await env.QUERY_EVENTS_BUCKET.list({ prefix: `${one.org_id}/` });
    expect(listed.objects.map((o) => o.key.split("/")[1]).sort()).toEqual(["2026-10-24", "2026-10-25"]);
    const first = await env.QUERY_EVENTS_BUCKET.get(listed.objects.find((o) => o.key.includes("2026-10-24"))?.key ?? "");
    const rows = await parquetReadObjects({ file: await first?.arrayBuffer() ?? new ArrayBuffer(0) });
    expect(rows.map((r) => r["session_id"] as string).sort()).toEqual([one.session_id, sameDay.session_id].sort());
    const rollups = await rollupsOf(one.org_id);
    expect(rollups.flatMap((r) => r.events.map((e) => e["session_id"])).sort()).toEqual([one.session_id, sameDay.session_id, nextDay.session_id].sort());
    expect(rollups[0]?.events[0]).not.toHaveProperty("stage_ms");
    expect(await rollupsOf(other.org_id)).toHaveLength(1);
  });

  it("drops what can't be read, and retries an org whose rollup failed, the others acknowledged", async () => {
    const good = event();
    const failing = event();
    await orgOf(failing.org_id).refuse(true);
    const result = await deliver([{ nonsense: true }, good, failing]);
    expect(result.explicitAcks.sort()).toEqual(["m0", "m1"]);
    expect(result.retryMessages.map((m) => m.msgId)).toEqual(["m2"]);
  });
});
