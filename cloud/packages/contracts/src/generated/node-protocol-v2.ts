// Generated from shared/schema/node-protocol-v2.json by scripts/generate.ts. Do not edit.

import { z } from "zod";
import { clearance } from "../clearance.ts";
import { centroid, fileType, text, uuid } from "../runtime.ts";
import * as refine from "../refinements.ts";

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

/**
 * Server → node: one retrieval, authorised by ``grant``.
 */
export const AlignerRetrieveSchema = z.strictObject({
  grant: text({ min: 1, max: 4096 }),
  payload: RetrieveRequestSchema,
  request_id: uuid,
  type: z.literal("retrieve").default("retrieve"),
  v: z.literal(2).default(2),
});
export type AlignerRetrieve = z.output<typeof AlignerRetrieveSchema>;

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

/**
 * Node → server: the answer to one :class:`AlignerRetrieve`.
 *
 * ``match_state`` is the node's verdict on a ``search`` (:data:`~swarm_contracts.retrieve.MatchState`,
 * RFC 0002 §7 and decision 11). Absent or null: unknown (a node that predates it, or a mode
 * other than ``search``), and the cloud treats the answer as it always has. It is only on a
 * served answer, and ``no_match`` carries no results. An additive, optional field: the frame
 * stays ``v: 2``, as the P3 additions did; the cloud, which refuses unknown fields, is deployed
 * before any node sends it.
 */
export const AlignerRetrieveResponseSchema = refine.AlignerRetrieveResponse(z.strictObject({
  error: z.enum(["grant_rejected","not_configured","bad_request","busy","node_error"]).nullable().default(null),
  match_state: z.enum(["match","weak","no_match"]).nullable().default(null),
  ok: z.boolean(),
  request_id: uuid,
  results: z.array(RetrievedChunkSchema).max(50).default([]),
  source_names: z.array(text({ min: 1, max: 512 })).max(2000).default([]),
  type: z.literal("retrieve_response").default("retrieve_response"),
  v: z.literal(2).default(2),
}));
export type AlignerRetrieveResponse = z.output<typeof AlignerRetrieveResponseSchema>;

/**
 * The claims inside a grant.
 */
export const GrantClaimsSchema = z.strictObject({
  aud: uuid,
  exp: z.int(),
  iat: z.int(),
  iss: z.string(),
  jti: z.string(),
  /**
   * Clearance level, A to ZZ
   */
  lvl: clearance,
  nbf: z.int(),
  org: uuid,
  sid: uuid,
  sub: uuid,
});
export type GrantClaims = z.output<typeof GrantClaimsSchema>;

/**
 * Server → node: the current version of this node's classifications.
 *
 * A version, not the rules: the rules for a large tree exceed what one
 * WebSocket frame may carry, and a node already holding this version has
 * nothing to fetch.
 */
export const ManifestVersionSchema = z.strictObject({
  type: z.literal("manifest_version").default("manifest_version"),
  v: z.literal(2).default(2),
  version: z.int().gte(0),
});
export type ManifestVersion = z.output<typeof ManifestVersionSchema>;

/**
 * Server → node: who the server says this node is, and its floor.
 */
export const NodeConfigSchema = z.strictObject({
  /**
   * Clearance level, A to ZZ
   */
  floor: clearance,
  issuer: text({ min: 1, max: 200 }),
  node_id: uuid,
  org_id: uuid,
  type: z.literal("node_config").default("node_config"),
  v: z.literal(2).default(2),
});
export type NodeConfig = z.output<typeof NodeConfigSchema>;

/**
 * Averaged embeddings of the chunks whose level is between ``lo`` and ``hi``.
 */
export const ProfileBandSchema = z.strictObject({
  centroids: z.array(centroid).min(1).max(4),
  /**
   * Clearance level, A to ZZ
   */
  hi: clearance,
  /**
   * Clearance level, A to ZZ
   */
  lo: clearance,
});
export type ProfileBand = z.output<typeof ProfileBandSchema>;

/**
 * Node → server: what a node's chunks are about, per band (RFC 0001 §10.2, tier 0).
 *
 * Averages only: each centroid is the mean of at least 20 chunks' embeddings,
 * int8 in base64url, and there is no text, chunk id or file name. The bands are
 * of the levels chunks carry, so a band's ``hi`` is never below what it
 * summarises, and the router reads only bands at or below the asker's level.
 * ``model`` names the embedding model: a question must be embedded with the
 * same one. Each frame replaces the last; no bands means nothing to say.
 */
export const NodeProfileSchema = refine.NodeProfile(z.strictObject({
  bands: z.array(ProfileBandSchema).max(8),
  dimension: z.int().gte(1).lte(1024),
  model: text({ min: 1, max: 200 }),
  type: z.literal("node_profile").default("node_profile"),
  v: z.literal(2).default(2),
}));
export type NodeProfile = z.output<typeof NodeProfileSchema>;

/**
 * The files a node holds whose lowest level is between ``lo`` and ``hi``, counted by type.
 */
export const StatsBandSchema = z.strictObject({
  files: z.record(fileType, z.int().gte(0)).refine((o) => Object.keys(o).length <= 64, { message: "at most 64 entries" }),
  /**
   * Clearance level, A to ZZ
   */
  hi: clearance,
  /**
   * Clearance level, A to ZZ
   */
  lo: clearance,
});
export type StatsBand = z.output<typeof StatsBandSchema>;

/**
 * Node → server: file-type counts per band of the node's own levels (RFC 0001 §10.2, tier 0).
 *
 * Counts only: no file names, paths or content. The bands are quantiles of
 * the levels the node's files carry, so their edges say little more than a
 * node's floor already does. A file is counted at its lowest level, the one
 * that decides who can see any of it. Sent on connect and on change,
 * debounced; the owner can turn it off per node.
 */
export const NodeStatsSchema = refine.NodeStats(z.strictObject({
  bands: z.array(StatsBandSchema).max(8),
  type: z.literal("node_stats").default("node_stats"),
  v: z.literal(2).default(2),
}));
export type NodeStats = z.output<typeof NodeStatsSchema>;

export const NodeToServerSchema = AlignerRetrieveResponseSchema;
export type NodeToServer = z.output<typeof NodeToServerSchema>;

export const ServerToNodeSchema = z.discriminatedUnion("type", [NodeConfigSchema, ManifestVersionSchema, AlignerRetrieveSchema]);
export type ServerToNode = z.output<typeof ServerToNodeSchema>;
