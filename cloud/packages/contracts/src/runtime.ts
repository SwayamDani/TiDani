// Hand-written building blocks the generated schemas call for what JSON Schema
// alone would get wrong. The rule for each: never accept anything pydantic
// refuses. Stricter is safe (Python only ever emits canonical frames); looser
// is a hole at the boundary.

import { z } from "zod";

/** Length in code points, as Python's `len(str)` counts, not UTF-16 units as `.length` does. */
export function codePoints(value: string): number {
  return Array.from(value).length;
}

/** A UTF-16 surrogate without its other half: JSON can spell one (`"\ud800"`), Unicode text cannot hold it. */
const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/;

/**
 * A string bounded like a pydantic `str` with `min_length`/`max_length`, and refused, as
 * pydantic's JSON parser refuses it, when it holds a lone surrogate.
 */
export function text(bounds: { min?: number; max?: number }): z.ZodString {
  const { min, max } = bounds;
  let schema = z.string().refine((s) => !LONE_SURROGATE.test(s), { message: "not valid Unicode text" });
  if (min !== undefined) {
    schema = schema.refine((s) => codePoints(s) >= min, { message: `at least ${String(min)} characters` });
  }
  if (max !== undefined) {
    schema = schema.refine((s) => codePoints(s) <= max, { message: `at most ${String(max)} characters` });
  }
  return schema;
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * An identifier (`swarm_contracts.ids`), canonicalised to lower case.
 *
 * Python's `uuid.UUID` also takes braces, `urn:uuid:` and no hyphens; only
 * the hyphenated form is accepted here, in either case.
 */
export const uuid = z
  .string()
  .regex(UUID, { message: "not a UUID" })
  .transform((s) => s.toLowerCase());

/** A file's type in node_stats (`swarm_contracts.aligner.FileType`): an extension, lower case with the dot, or "other". */
export const fileType = z.string().regex(/^(\.[a-z0-9]{1,10}|other)$/, { message: "not a file type" });

/** An averaged embedding in node_profile (`swarm_contracts.aligner.Centroid`): int8s in base64url with no padding. */
export const centroid = z.string().max(1366).regex(/^[A-Za-z0-9_-]+$/, { message: "not a centroid" });
export * from "./routing-runtime.ts";
