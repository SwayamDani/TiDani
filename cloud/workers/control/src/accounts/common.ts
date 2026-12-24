// What the account routes share: the server's answers, an account's object, a sign-in's
// TokenResponse, and the caller the gateway named.

import { parsePersonName } from "@swarm/contracts";
import type { AccountDO } from "../account.ts";
import { type AccountRow, accountById, ns } from "../directory.ts";
import { Refusal } from "../lifecycle.ts";
import { issueAccess } from "../tokens.ts";

export const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export const detail = (status: number, text: string): Response => Response.json({ detail: text }, { status });

export const unprocessable = (loc: (string | number)[], msg: string, type: string): Response =>
  Response.json({ detail: [{ loc, msg, type }] }, { status: 422 });

export const accountOf = (env: Env, row: Pick<AccountRow, "user_id" | "jurisdiction">): DurableObjectStub<AccountDO> =>
  ns(env.ACCOUNT, row.jurisdiction).getByName(`acct:${row.user_id}`);

/** A sign-in's TokenResponse: an access token and a new refresh family. */
export async function tokens(env: Env, row: AccountRow, email: string, epoch: number, restored = false): Promise<Response> {
  const refreshToken = await accountOf(env, row).startFamily(row.user_id);
  if (refreshToken === null) return detail(401, "Account has been deleted");
  const token = await issueAccess(env, { userId: row.user_id, email, orgId: row.org_id, jurisdiction: row.jurisdiction, epoch });
  return Response.json({ token, subject: email, role: "member", refresh_token: refreshToken, account_restored: restored });
}

/** `body.name` as a person's name (trimmed, 1..80, no control characters), or pydantic's 422. Optional: absent or null is null. */
export function nameField(body: Record<string, unknown>, required: boolean): string | null | Response {
  const raw = body["name"];
  if (raw === undefined || (raw === null && !required)) {
    return required ? unprocessable(["body", "name"], "Field required", "missing") : null;
  }
  const parsed = parsePersonName(raw);
  return parsed.ok ? parsed.name : unprocessable(["body", "name"], parsed.msg, parsed.type);
}

/** The person's name changed in their account: their workspace's copy follows (members.name). */
export async function nameChanged(env: Env, row: AccountRow, name: string | null): Promise<void> {
  if (row.org_id === null) return;
  try {
    await env.ORG.getByName(`org:${row.org_id}`).setName(row.org_id, row.user_id, name);
  } catch (err) {
    // A workspace already gone (purged) keeps no copy to update.
    if (!(err instanceof Error && err.message === "not this org")) throw err;
  }
}

/** A JSON object body, or FastAPI's 422 for anything else. */
export async function dictBody(request: Request): Promise<Record<string, unknown> | Response> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(await request.text());
  } catch {
    return unprocessable(["body"], "JSON decode error", "json_invalid");
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return unprocessable(["body"], "Input should be a valid dictionary", "dict_type");
  }
  return parsed as Record<string, unknown>;
}

/** The account's org is told once it is activated: an invite's placeholder no longer. */
export async function noteActivated(env: Env, row: AccountRow, wasActivated: boolean): Promise<void> {
  if (wasActivated || row.org_id === null) return;
  await env.ORG.getByName(`org:${row.org_id}`).activated(row.org_id, row.user_id);
}

/** The caller the gateway named, with the epoch their token carries; null if it named none. */
function caller(request: Request): { userId: string; epoch: number } | null {
  const userId = request.headers.get("X-Swarm-User") ?? "";
  const epoch = Number(request.headers.get("X-Swarm-Epoch") ?? "");
  if (!UUID.test(userId) || !Number.isInteger(epoch)) return null;
  return { userId, epoch };
}

/** The caller's directory row, if their token is still current (its epoch is the account's). Throws a Refusal. */
export async function current(request: Request, env: Env): Promise<AccountRow> {
  const who = caller(request);
  if (who === null) throw new Refusal(401, "Authorization header missing");
  const row = await accountById(env.DIRECTORY, who.userId);
  if (row === null) throw new Refusal(401, "Token has been revoked");
  const epoch = await accountOf(env, row).epoch(row.user_id);
  if (epoch !== who.epoch) throw new Refusal(401, "Token has been revoked");
  if (row.status !== "active") throw new Refusal(401, "Account has been deleted");
  return row;
}

/** RFC 0001 §9.1: an admin write is refused for a token from before the account's epoch moved. */
export async function stale(request: Request, env: Env): Promise<Response | null> {
  try {
    await current(request, env);
    return null;
  } catch (err) {
    if (err instanceof Refusal) return detail(err.status, err.detail);
    throw err;
  }
}
