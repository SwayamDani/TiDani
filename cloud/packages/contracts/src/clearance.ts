// Clearance levels, the TypeScript twin of swarm_contracts.clearance. Pinned to
// shared/src/swarm_contracts/data/clearance_vectors.json by test/clearance.test.ts.

import { z } from "zod";

/** A canonical (upper-case) level, "A" to "ZZ". Compare by {@link clearanceScore}, never as strings. */
export type Clearance = string & { readonly __brand: "Clearance" };

const TIER_WIDTH = 27; // a bare tier letter plus 26 sub-levels

// Python strips every `str.isspace()` character; this strips only ASCII
// whitespace, a subset, and takes only ASCII letters before upper-casing
// (Python would read "ß" as "SS"). Stricter, never looser.
const RAW = /^[\t\n\v\f\r ]*([A-Za-z]{1,2})[\t\n\v\f\r ]*$/;

export class InvalidClearanceError extends Error {
  override name = "InvalidClearanceError";
}

/** Parse a level, normalising case and surrounding whitespace, or throw {@link InvalidClearanceError}. */
export function parseClearance(raw: string): Clearance {
  const match = RAW.exec(raw);
  if (match?.[1] === undefined) throw new InvalidClearanceError(`not a clearance level: ${JSON.stringify(raw)}`);
  return match[1].toUpperCase() as Clearance;
}

/** Position on the ladder: "A" is 0, "ZZ" is 701. */
export function clearanceScore(level: Clearance): number {
  const tier = level.charCodeAt(0) - 65;
  const sub = level.length === 2 ? level.charCodeAt(1) - 64 : 0;
  return tier * TIER_WIDTH + sub;
}

export const MIN_CLEARANCE = parseClearance("A");
export const MAX_CLEARANCE = parseClearance("ZZ");

export const clearance = z.string().transform((raw, ctx): Clearance => {
  try {
    return parseClearance(raw);
  } catch {
    ctx.addIssue({ code: "custom", message: "not a clearance level" });
    return z.NEVER;
  }
});
