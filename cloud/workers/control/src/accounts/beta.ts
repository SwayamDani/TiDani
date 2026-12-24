// The closed beta: while ALLOWED_EMAILS (a secret) lists anyone, only they may have or use an
// account. Entries are exact addresses or `@domain.tld` for a whole domain, separated by
// commas and/or whitespace, case-insensitive. Unset or empty: the gate is off (local dev, e2e).
// The list is personal data: it, and the addresses of the people refused, are never logged.

import { normalizeEmail } from "../directory.ts";

export const BETA_CLOSED = "TiDani is still in beta and is not taking any new signups right now.";
export const BETA_CLOSED_CODE = "beta_closed";

let parsed: { raw: string; entries: ReadonlySet<string> } | null = null;

function entries(raw: string): ReadonlySet<string> {
  if (parsed?.raw !== raw) {
    parsed = { raw, entries: new Set(raw.split(/[\s,]+/).map(normalizeEmail).filter((e) => e !== "")) };
  }
  return parsed.entries;
}

/** Whether `email` may have an account: always while the gate is off. */
export function betaAllows(env: Pick<Env, "ALLOWED_EMAILS">, email: string): boolean {
  const list = entries(env.ALLOWED_EMAILS ?? "");
  if (list.size === 0) return true;
  const address = normalizeEmail(email);
  const at = address.lastIndexOf("@");
  if (address === "" || at <= 0) return false;
  return list.has(address) || list.has(address.slice(at));
}

/** The refusal: 403 `{detail, code: "beta_closed"}`. */
export function betaRefusal(): Response {
  return Response.json({ detail: BETA_CLOSED, code: BETA_CLOSED_CODE }, { status: 403 });
}
