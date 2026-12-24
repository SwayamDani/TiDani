// What a person may be called (PATCH /auth/me, and an invite's optional name): trimmed, 1 to
// PERSON_NAME_MAX code points, no control characters. A name is personal data: it is sealed
// where it is kept, and never logged.

import { z } from "zod";
import { codePoints } from "./runtime.ts";

export const PERSON_NAME_MAX = 80;

/** A control character (C0, DEL, C1), or a lone surrogate, which Unicode text cannot hold. */
const UNFIT = /[\p{Cc}]|[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/u;

/** A person's name as given: trimmed, then judged. */
export const PersonNameSchema = z.string()
  .transform((s) => s.trim())
  .refine((s) => codePoints(s) >= 1, { message: "String should have at least 1 character", params: { type: "string_too_short" } })
  .refine((s) => codePoints(s) <= PERSON_NAME_MAX, {
    message: `String should have at most ${String(PERSON_NAME_MAX)} characters`, params: { type: "string_too_long" },
  })
  .refine((s) => !UNFIT.test(s), { message: "Value error, name must not contain control characters", params: { type: "value_error" } });

/** Why a name is refused, as pydantic words it; or the name, trimmed. */
export function parsePersonName(raw: unknown): { ok: true; name: string } | { ok: false; msg: string; type: string } {
  if (typeof raw !== "string") return { ok: false, msg: "Input should be a valid string", type: "string_type" };
  const parsed = PersonNameSchema.safeParse(raw);
  if (parsed.success) return { ok: true, name: parsed.data };
  const issue = parsed.error.issues[0];
  const type = issue?.code === "custom" ? (issue.params?.["type"] as string | undefined) : undefined;
  return { ok: false, msg: issue?.message ?? "Invalid name", type: type ?? "value_error" };
}
