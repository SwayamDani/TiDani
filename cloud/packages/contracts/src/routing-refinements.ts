// Twins of the validators in shared/src/swarm_contracts/routing.py, re-exported from refinements.ts.

import type { z } from "zod";
import { type Clearance, clearanceScore } from "./clearance.ts";
import { decodeBase64Url } from "./routing-runtime.ts";

const BLOOM_FORMAT_VERSION = 1;
const BLOOM_HEADER_LEN = 6;
const MAX_NAME_FILTER_BITS = 65_536;

interface BloomFilterFields {
  m: number;
  k: number;
  bits: string;
}

/** `BloomFilter._bits_match`. */
export function BloomFilter<T extends z.ZodType<BloomFilterFields>>(schema: T): T {
  return schema.superRefine((f, ctx) => {
    const raw = decodeBase64Url(f.bits);
    if (raw === undefined) {
      ctx.addIssue({ code: "custom", message: "not base64url without padding" });
    } else if (raw.length !== BLOOM_HEADER_LEN + Math.ceil(f.m / 8)) {
      ctx.addIssue({ code: "custom", message: "bits is not the length m says" });
    } else {
      const header = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
      if (raw[0] !== BLOOM_FORMAT_VERSION) ctx.addIssue({ code: "custom", message: "unknown bloom format version" });
      if (raw[1] !== f.k) ctx.addIssue({ code: "custom", message: "bits header disagrees with k" });
      if (header.getUint32(2, true) !== f.m) ctx.addIssue({ code: "custom", message: "bits header disagrees with m" });
    }
  });
}

interface ProfileBandV3Fields {
  lo: Clearance;
  hi: Clearance;
  centroids: unknown[];
  terms?: unknown;
  names?: { m: number } | null | undefined;
}

/** `ProfileBandV3._well_formed`. */
export function ProfileBandV3<T extends z.ZodType<ProfileBandV3Fields>>(schema: T): T {
  return schema.superRefine((b, ctx) => {
    if (clearanceScore(b.hi) < clearanceScore(b.lo)) {
      ctx.addIssue({ code: "custom", message: "a band's hi is below its lo" });
    }
    const none = (v: unknown): boolean => v === null || v === undefined;
    if (b.centroids.length === 0 && none(b.terms) && none(b.names)) {
      ctx.addIssue({ code: "custom", message: "a band says nothing: no centroids, terms or names" });
    }
    if (b.names !== null && b.names !== undefined && b.names.m > MAX_NAME_FILTER_BITS) {
      ctx.addIssue({ code: "custom", message: "the names filter is above its size cap" });
    }
  });
}

interface NodeProfileV3Fields {
  dimension: number;
  bands: { lo: Clearance; hi: Clearance; centroids: { c: string }[] }[];
}

/** `NodeProfileV3._well_formed`. */
export function NodeProfileV3<T extends z.ZodType<NodeProfileV3Fields>>(schema: T): T {
  return schema.superRefine((r, ctx) => {
    const chars = Math.floor((r.dimension * 4 + 2) / 3);
    let previous: Clearance | undefined;
    for (const band of r.bands) {
      if (previous !== undefined && clearanceScore(band.lo) <= clearanceScore(previous)) {
        ctx.addIssue({ code: "custom", message: "bands must ascend without overlapping" });
      }
      previous = band.hi;
      if (band.centroids.some((centroid) => centroid.c.length !== chars)) {
        ctx.addIssue({ code: "custom", message: "a centroid is not of the frame's dimension" });
      }
    }
  });
}
