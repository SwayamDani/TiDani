// Query events (implementation plan P5.5): what happened to each question, never what was
// asked, the twin of server/src/services/query_events.py's Event. UserDO sends one per
// question that ends to the query-events Queue; the consumers Worker writes them to R2 as
// Parquet (org_id/date) and folds them into the org's hourly rollups in OrgDO.

export const OUTCOMES = ["ok", "no_results", "error", "cancelled", "timeout"] as const;

export interface QueryEvent {
  readonly session_id: string;
  readonly outcome: (typeof OUTCOMES)[number];
  readonly error_code: string | null;
  readonly intent: string | null;
  readonly verticals: readonly string[];
  readonly node_ids: readonly string[];
  readonly chunks_returned: number;
  readonly duration_ms: number;
  readonly stage_ms: Readonly<Record<string, number>>;
  readonly denials: readonly { node_id: string; reason: string }[];
}

/** One event as it travels: the event, whose it was, and when (ms). */
export interface QueuedQueryEvent extends QueryEvent {
  readonly org_id: string;
  readonly user_id: string;
  readonly ts: number;
}

/** Send `event` to the queue. A lost metric must never fail a question: a refusal is logged. */
export async function recordQueryEvent(env: Pick<Env, "QUERY_EVENTS">, orgId: string, userId: string, event: QueryEvent): Promise<void> {
  try {
    await env.QUERY_EVENTS.send({ ...event, org_id: orgId, user_id: userId, ts: Date.now() } satisfies QueuedQueryEvent, { contentType: "json" });
  } catch (err) {
    console.log(JSON.stringify({ event: "query_event_unsent", org_id: orgId, error_type: err instanceof Error ? err.name : typeof err }));
  }
}
