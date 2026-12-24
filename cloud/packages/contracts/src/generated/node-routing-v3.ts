// Generated from shared/schema/node-routing-v3.json by scripts/generate.ts. Do not edit.

import { z } from "zod";
import { clearance } from "../clearance.ts";
import { bloomBits, centroid, keyId, routingKey, text } from "../runtime.ts";
import * as refine from "../refinements.ts";

/**
 * A Bloom filter of keyed term hashes (swarm_tokenizer's wire format, base64url).
 */
export const BloomFilterSchema = refine.BloomFilter(z.strictObject({
  bits: bloomBits,
  k: z.int().gte(1).lte(32),
  key_id: keyId,
  m: z.int().gte(64).lte(262144),
  tokenizer_version: z.int().gte(1),
}));
export type BloomFilter = z.output<typeof BloomFilterSchema>;

/**
 * An averaged embedding (int8, base64url) and how many chunks it averages.
 */
export const CentroidV3Schema = z.strictObject({
  c: centroid,
  n: z.int().gte(20),
});
export type CentroidV3 = z.output<typeof CentroidV3Schema>;

/**
 * What the chunks whose level is between ``lo`` and ``hi`` are about.
 */
export const ProfileBandV3Schema = refine.ProfileBandV3(z.strictObject({
  centroids: z.array(CentroidV3Schema).max(16),
  /**
   * Clearance level, A to ZZ
   */
  hi: clearance,
  /**
   * Clearance level, A to ZZ
   */
  lo: clearance,
  names: BloomFilterSchema.nullable().default(null),
  terms: BloomFilterSchema.nullable().default(null),
}));
export type ProfileBandV3 = z.output<typeof ProfileBandV3Schema>;

/**
 * Node -> server: what a node's chunks are about, per band, with keyed term and name filters.
 *
 * Each frame replaces the last; no bands means nothing to say. ``model`` names the embedding
 * model: a question must be embedded with the same one.
 */
export const NodeProfileV3Schema = refine.NodeProfileV3(z.strictObject({
  bands: z.array(ProfileBandV3Schema).max(8),
  dimension: z.int().gte(1).lte(1024),
  model: text({ min: 1, max: 200 }),
  type: z.literal("node_profile").default("node_profile"),
  v: z.literal(3).default(3),
}));
export type NodeProfileV3 = z.output<typeof NodeProfileV3Schema>;

/**
 * Server -> node: the workspace's routing key, and the newest node_profile version the cloud reads.
 */
export const RoutingKeySchema = z.strictObject({
  key: routingKey,
  key_id: keyId,
  profile_version: z.int().gte(3),
  type: z.literal("routing_key").default("routing_key"),
  v: z.literal(2).default(2),
});
export type RoutingKey = z.output<typeof RoutingKeySchema>;
