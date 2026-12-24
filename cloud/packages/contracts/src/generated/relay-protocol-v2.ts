// Generated from shared/schema/relay-protocol-v2.json by scripts/generate.ts. Do not edit.

import { z } from "zod";
import { clearance } from "../clearance.ts";
import { text, uuid } from "../runtime.ts";
import * as refine from "../refinements.ts";

/**
 * One earlier turn. ``level`` is the highest level of what it drew on.
 *
 * An assistant turn's level is the highest level among its sources (the server
 * records them with the answer); a person's own words are the lowest level.
 * The orchestrator uses it to keep a turn away from an LLM endpoint that may
 * not see that level (REMEDIATION_PLAN.md P6.5).
 */
export const TurnSchema = z.strictObject({
  content: text({ max: 32000 }),
  /**
   * Clearance level, A to ZZ
   */
  level: clearance.prefault("A"),
  role: z.enum(["user","assistant"]),
});
export type Turn = z.output<typeof TurnSchema>;

/**
 * Earlier turns of the conversation, already filtered by the server to what the user may still see.
 */
export const ContextSchema = z.strictObject({
  turns: z.array(TurnSchema).max(50).default([]),
});
export type Context = z.output<typeof ContextSchema>;

/**
 * Why a session or call failed. Clients see the code, never exception text.
 */
export const ErrorCodeSchema = z.enum(["backpressure","cancelled","deadline_exceeded","internal","invalid_request","llm_unavailable","no_nodes","node_offline","node_error","grant_rejected","relay_disconnected","too_large"]);
export type ErrorCode = z.output<typeof ErrorCodeSchema>;

export const HelloSchema = z.strictObject({
  instance_id: text({ min: 1, max: 100 }),
  type: z.literal("hello").default("hello"),
  v: z.literal(2).default(2),
});
export type Hello = z.output<typeof HelloSchema>;

export const HelloAckSchema = z.strictObject({
  accepted: z.boolean(),
  reason: text({ max: 200 }).nullable().default(null),
  type: z.literal("hello_ack").default("hello_ack"),
  v: z.literal(2).default(2),
});
export type HelloAck = z.output<typeof HelloAckSchema>;

export const OutcomeSchema = z.enum(["ok","no_results"]);
export type Outcome = z.output<typeof OutcomeSchema>;

export const PingSchema = z.strictObject({
  type: z.literal("ping").default("ping"),
  v: z.literal(2).default(2),
});
export type Ping = z.output<typeof PingSchema>;

export const PongSchema = z.strictObject({
  type: z.literal("pong").default("pong"),
  v: z.literal(2).default(2),
});
export type Pong = z.output<typeof PongSchema>;

/**
 * Who a session or call is on behalf of. Identified by account id only — never by email.
 */
export const PrincipalSchema = z.strictObject({
  role: z.enum(["admin","member"]),
  user_id: uuid,
});
export type Principal = z.output<typeof PrincipalSchema>;

export const QuerySchema = z.strictObject({
  mode: z.enum(["normal","deep"]).default("normal"),
  prompt: text({ min: 1, max: 16000 }),
});
export type Query = z.output<typeof QuerySchema>;

/**
 * How much of a node's tabular schema to return.
 */
export const SchemaOptionsSchema = z.strictObject({
  full: z.boolean().default(false),
  sample_values: z.boolean().default(false),
});
export type SchemaOptions = z.output<typeof SchemaOptionsSchema>;

/**
 * One retrieval against one node.
 *
 * ``mode``:
 *
 * * ``search`` — chunks matching ``query``, narrowed to ``source_mentions``
 *   when given.
 * * ``schema`` — the node's tabular schema, as one chunk.
 * * ``sql`` — run ``sql`` against the node's tables.
 * * ``sources`` — the names of the ``top_k`` documents a search for ``query``
 *   at the grant's level ranks highest (``RetrieveResult.source_names``), so
 *   never one the caller cannot read. A query is required: there is no
 *   listing of every name.
 *
 * ``source_mentions`` are file names found in the prompt; the node resolves
 * them against its own documents (an exact name pins, a close one boosts).
 */
export const RetrieveRequestSchema = refine.RetrieveRequest(z.strictObject({
  entities: z.record(text({ max: 100 }), text({ max: 200 })).refine((o) => Object.keys(o).length <= 10, { message: "at most 10 entries" }).default({}),
  intent: text({ max: 200 }).nullable().default(null),
  mode: z.enum(["search","schema","sql","sources"]).default("search"),
  query: text({ max: 1000 }),
  query_type: z.enum(["search","broad","keyword","aggregate"]).default("search"),
  schema_opts: SchemaOptionsSchema.nullable().default(null),
  source_mentions: z.array(text({ min: 1, max: 512 })).max(20).default([]),
  sql: text({ min: 1, max: 8000 }).nullable().default(null),
  top_k: z.int().gte(1).lte(50).default(5),
  verticals: z.array(z.enum(["text","code","tabular"])).min(1).max(3).default(["text","code","tabular"]),
}));
export type RetrieveRequest = z.output<typeof RetrieveRequestSchema>;

export const RetrieveRequestMessageSchema = z.strictObject({
  grant: text({ min: 1, max: 4096 }),
  node_id: uuid,
  org_id: uuid,
  payload: RetrieveRequestSchema,
  request_id: uuid,
  session_id: uuid,
  type: z.literal("retrieve.request").default("retrieve.request"),
  v: z.literal(2).default(2),
});
export type RetrieveRequestMessage = z.output<typeof RetrieveRequestMessageSchema>;

/**
 * One result from a node.
 *
 * It says nothing about which node produced it: the server stamps the node
 * id on the enclosing ``retrieve.result`` from the channel the answer came
 * in on, so a node cannot claim to be another node.
 *
 * ``source`` names the document **relative to the folder the owner shared**, never
 * absolutely (RFC 0002 §10): ``<folder label>/<path under it>``, ``/``-separated, where the
 * label is the shared folder's own name, or ``~`` when the shared folder is the home
 * directory or above it (an absolute path such as ``/home/<user>/...`` names the user).
 * Older nodes sent absolute paths: :func:`display_source` is what the cloud keeps of one.
 *
 * ``metadata["match"]``, when present, is the node's verdict on this one result
 * (:data:`ResultMatch`, read with :func:`result_match`). It stays in the open metadata rather
 * than a typed field: schema cards carry it in their own closed metadata
 * (``swarm_contracts.tabular``), and a node that predates it simply leaves it out.
 */
export const RetrievedChunkSchema = z.strictObject({
  chunk_id: text({ min: 1, max: 200 }),
  /**
   * Clearance level, A to ZZ
   */
  level: clearance,
  metadata: z.record(z.string(), z.unknown()).default({}),
  score: z.number(),
  source: text({ min: 1, max: 512 }),
  text: text({ max: 20000 }),
  vertical: z.enum(["text","code","tabular"]),
});
export type RetrievedChunk = z.output<typeof RetrievedChunkSchema>;

export const RetrieveResultSchema = z.strictObject({
  error_code: ErrorCodeSchema.nullable().default(null),
  node_id: uuid,
  ok: z.boolean(),
  org_id: uuid,
  request_id: uuid,
  results: z.array(RetrievedChunkSchema).max(50).default([]),
  session_id: uuid,
  source_names: z.array(text({ min: 1, max: 512 })).max(2000).default([]),
  type: z.literal("retrieve.result").default("retrieve.result"),
  v: z.literal(2).default(2),
});
export type RetrieveResult = z.output<typeof RetrieveResultSchema>;

export const TranscribeArgsSchema = z.strictObject({
  audio_b64: text({ min: 1, max: 34952537 }),
  content_type: text({ min: 1, max: 100 }).default("audio/webm"),
  filename: text({ min: 1, max: 255 }).default("audio.webm"),
});
export type TranscribeArgs = z.output<typeof TranscribeArgsSchema>;

export const RpcRequestSchema = z.strictObject({
  args: TranscribeArgsSchema,
  method: z.literal("transcribe"),
  org_id: uuid,
  principal: PrincipalSchema,
  request_id: uuid,
  type: z.literal("rpc.request").default("rpc.request"),
  v: z.literal(2).default(2),
});
export type RpcRequest = z.output<typeof RpcRequestSchema>;

export const TranscribeResultSchema = z.strictObject({
  text: text({ max: 64000 }),
});
export type TranscribeResult = z.output<typeof TranscribeResultSchema>;

export const RpcResponseSchema = z.strictObject({
  error_code: ErrorCodeSchema.nullable().default(null),
  ok: z.boolean(),
  org_id: uuid,
  request_id: uuid,
  result: TranscribeResultSchema.nullable().default(null),
  type: z.literal("rpc.response").default("rpc.response"),
  v: z.literal(2).default(2),
});
export type RpcResponse = z.output<typeof RpcResponseSchema>;

export const SessionCancelSchema = z.strictObject({
  org_id: uuid,
  reason: text({ max: 200 }),
  session_id: uuid,
  type: z.literal("session.cancel").default("session.cancel"),
  v: z.literal(2).default(2),
});
export type SessionCancel = z.output<typeof SessionCancelSchema>;

/**
 * A citation: which chunk on which node supported an answer.
 *
 * The snippet goes to the live client only. What the server stores is the
 * reference without it, so stored history never holds retrieved text.
 */
export const SourceRefSchema = z.strictObject({
  chunk_id: text({ min: 1, max: 200 }),
  /**
   * Clearance level, A to ZZ
   */
  level: clearance,
  node_id: uuid,
  score: z.number().default(0),
  snippet: text({ max: 1000 }).nullable().default(null),
  source: text({ min: 1, max: 512 }),
});
export type SourceRef = z.output<typeof SourceRefSchema>;

/**
 * What the server records about a finished query. Deliberately has no content fields.
 */
export const TelemetrySchema = z.strictObject({
  chunks_returned: z.int().gte(0).default(0),
  intent: text({ max: 200 }).nullable().default(null),
  node_ids: z.array(uuid).max(256).default([]),
  outcome: OutcomeSchema,
  prompt_version: text({ max: 200 }).nullable().default(null),
  stage_ms: z.record(text({ max: 200 }), z.int().gte(0)).default({}),
  verticals: z.array(z.enum(["text","code","tabular"])).default([]),
});
export type Telemetry = z.output<typeof TelemetrySchema>;

export const SessionDoneSchema = z.strictObject({
  answer: text({ max: 64000 }),
  context_note: text({ max: 32000 }).nullable().default(null),
  org_id: uuid,
  session_id: uuid,
  source_levels: z.record(uuid, clearance).default({}),
  sources: z.array(SourceRefSchema).max(200).default([]),
  telemetry: TelemetrySchema,
  type: z.literal("session.done").default("session.done"),
  v: z.literal(2).default(2),
});
export type SessionDone = z.output<typeof SessionDoneSchema>;

export const SessionErrorSchema = z.strictObject({
  code: ErrorCodeSchema,
  org_id: uuid,
  retryable: z.boolean().default(false),
  session_id: uuid,
  type: z.literal("session.error").default("session.error"),
  v: z.literal(2).default(2),
});
export type SessionError = z.output<typeof SessionErrorSchema>;

export const SessionEventSchema = z.strictObject({
  content: text({ max: 4000 }),
  kind: z.enum(["thinking","token"]),
  org_id: uuid,
  session_id: uuid,
  type: z.literal("session.event").default("session.event"),
  v: z.literal(2).default(2),
});
export type SessionEvent = z.output<typeof SessionEventSchema>;

/**
 * A node the user may query in this session, with the grant that proves it.
 *
 * ``grant`` is an Ed25519 JWT the server signed for this person, this node and
 * this session (REMEDIATION_PLAN.md §3.3). The orchestrator cannot read, widen
 * or forge it: it passes the grant through untouched and never decides access.
 */
export const SessionNodeSchema = z.strictObject({
  grant: text({ min: 1, max: 4096 }),
  name: text({ min: 1, max: 200 }),
  node_id: uuid,
  scope: z.enum(["company","team"]),
});
export type SessionNode = z.output<typeof SessionNodeSchema>;

export const SessionStartSchema = z.strictObject({
  context: ContextSchema.default({"turns":[]}),
  deadline_ms: z.int().lte(600000).gt(0),
  nodes: z.array(SessionNodeSchema).max(256),
  org_id: uuid,
  principal: PrincipalSchema,
  query: QuerySchema,
  session_id: uuid,
  type: z.literal("session.start").default("session.start"),
  v: z.literal(2).default(2),
});
export type SessionStart = z.output<typeof SessionStartSchema>;

export const OrchestratorToServerSchema = z.discriminatedUnion("type", [HelloSchema, RetrieveRequestMessageSchema, SessionEventSchema, SessionDoneSchema, SessionErrorSchema, RpcResponseSchema, PongSchema]);
export type OrchestratorToServer = z.output<typeof OrchestratorToServerSchema>;

export const ServerToOrchestratorSchema = z.discriminatedUnion("type", [HelloAckSchema, SessionStartSchema, SessionCancelSchema, RetrieveResultSchema, RpcRequestSchema, PingSchema]);
export type ServerToOrchestrator = z.output<typeof ServerToOrchestratorSchema>;
