// Twins of the pydantic model validators that JSON Schema can't carry. A model
// marks its validator with `x-refine: <name>`, and the generated schema wraps
// itself in the function of that name here, so a missing twin fails to compile.

import type { z } from "zod";
import { type Clearance, clearanceScore } from "./clearance.ts";

// Empty after Python's `str.strip()`. JavaScript's `\s` misses \x1c-\x1f and \x85, which
// Python strips, so they're added: anything Python calls blank is blank here too.
// eslint-disable-next-line no-control-regex -- the control characters are the point
const PYTHON_BLANK = /^[\s\x1c-\x1f\x85]*$/;

interface RetrieveRequestFields {
  mode: string;
  query: string;
  sql?: string | null | undefined;
  schema_opts?: unknown;
}

/** `RetrieveRequest._mode_matches_fields` in swarm_contracts/retrieve.py. */
export function RetrieveRequest<T extends z.ZodType<RetrieveRequestFields>>(schema: T): T {
  return schema.superRefine((r, ctx) => {
    if ((r.mode === "sql") !== (r.sql !== null && r.sql !== undefined)) {
      ctx.addIssue({ code: "custom", message: "sql is required in sql mode and forbidden otherwise" });
    }
    if (r.schema_opts !== null && r.schema_opts !== undefined && r.mode !== "schema") {
      ctx.addIssue({ code: "custom", message: "schema_opts is only valid in schema mode" });
    }
    if (r.mode === "sources" && PYTHON_BLANK.test(r.query)) {
      ctx.addIssue({ code: "custom", message: "sources mode needs a query" });
    }
  });
}

interface NodeProfileFields {
  dimension: number;
  bands: { lo: Clearance; hi: Clearance; centroids: string[] }[];
}

/** `NodeProfile._well_formed` in swarm_contracts/aligner.py. */
export function NodeProfile<T extends z.ZodType<NodeProfileFields>>(schema: T): T {
  return schema.superRefine((r, ctx) => {
    const chars = Math.floor((r.dimension * 4 + 2) / 3);
    let previous: Clearance | undefined;
    for (const band of r.bands) {
      if (clearanceScore(band.hi) < clearanceScore(band.lo)) {
        ctx.addIssue({ code: "custom", message: "a band's hi is below its lo" });
      }
      if (previous !== undefined && clearanceScore(band.lo) <= clearanceScore(previous)) {
        ctx.addIssue({ code: "custom", message: "bands must ascend without overlapping" });
      }
      previous = band.hi;
      if (band.centroids.some((c) => c.length !== chars)) {
        ctx.addIssue({ code: "custom", message: "a centroid is not of the frame's dimension" });
      }
    }
  });
}

interface AlignerRetrieveResponseFields {
  ok: boolean;
  results: readonly unknown[];
  source_names: readonly string[];
  match_state?: string | null | undefined;
}

/** `AlignerRetrieveResponse._match_state_fits` in swarm_contracts/aligner.py. */
export function AlignerRetrieveResponse<T extends z.ZodType<AlignerRetrieveResponseFields>>(schema: T): T {
  return schema.superRefine((r, ctx) => {
    if (r.match_state !== null && r.match_state !== undefined && !r.ok) {
      ctx.addIssue({ code: "custom", message: "match_state is only on a served answer" });
    }
    if (r.match_state === "no_match" && (r.results.length > 0 || r.source_names.length > 0)) {
      ctx.addIssue({ code: "custom", message: "a no_match answer carries no results" });
    }
  });
}

interface NodeStatsFields {
  bands: { lo: Clearance; hi: Clearance }[];
}

/** `NodeStats._bands_ascend` in swarm_contracts/aligner.py. */
export function NodeStats<T extends z.ZodType<NodeStatsFields>>(schema: T): T {
  return schema.superRefine((r, ctx) => {
    let previous: Clearance | undefined;
    for (const band of r.bands) {
      if (clearanceScore(band.hi) < clearanceScore(band.lo)) {
        ctx.addIssue({ code: "custom", message: "a band's hi is below its lo" });
      }
      if (previous !== undefined && clearanceScore(band.lo) <= clearanceScore(previous)) {
        ctx.addIssue({ code: "custom", message: "bands must ascend without overlapping" });
      }
      previous = band.hi;
    }
  });
}
export * from "./routing-refinements.ts";
