// What the control Worker is handed: the client's request, with the caller named in headers
// only the gateway sets. Any X-Swarm-* header the client sent is dropped first, so control can
// trust the ones it finds: the account a verified access token names, its epoch, the token's
// expiry for a socket, and the one workspace the directory says the account is in (the
// server's workspace_of, read fresh: a token's own `org` claim is as old as the token).

import type { AccessClaims } from "@swarm/crypto";
import type { ConnectIdentity } from "@swarm/crypto";
import { clientAddress } from "./abuse.ts";
import { isWebSocket } from "./authn.ts";

export interface Caller {
  readonly claims: AccessClaims;
  /** The live workspace the account is in, or null. */
  readonly orgId: string | null;
  /** Whether the account is live (not in a deletion's grace period). */
  readonly active: boolean;
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** The caller a verified token names, as the directory knows them now; null if it knows no such account. */
export async function callerOf(directory: D1Database, claims: AccessClaims): Promise<Caller | null> {
  if (!UUID.test(claims.sub)) return null;
  const row = await directory.prepare(
    "SELECT a.status, CASE WHEN o.status = 'active' THEN a.org_id END AS org_id"
    + " FROM account_index a LEFT JOIN org_index o ON o.org_id = a.org_id WHERE a.user_id = ?",
  ).bind(claims.sub).first<{ status: string; org_id: string | null }>();
  if (row === null) return null;
  return { claims, orgId: row.org_id, active: row.status === "active" };
}

/** `request` for control: the caller (or the node) in X-Swarm-*, the client's address, and no body on a GET. */
export function toControl(request: Request, url: URL, who: { caller?: Caller; node?: ConnectIdentity } = {}): Request {
  const headers = new Headers();
  for (const [name, value] of request.headers) {
    const lower = name.toLowerCase();
    if (lower.startsWith("x-swarm-") || lower.startsWith("x-forwarded-") || lower === "x-real-ip") continue;
    headers.set(name, value);
  }
  headers.set("X-Forwarded-For", clientAddress(request));
  // Which client this is: the one X-Swarm-* a client may say, and only as one of these. For
  // "web", control keeps the refresh token in a cookie instead of the body.
  const client = request.headers.get("X-Swarm-Client");
  if (client === "web" || client === "desktop") headers.set("X-Swarm-Client", client);
  if (who.caller !== undefined) {
    const { claims, orgId } = who.caller;
    headers.set("X-Swarm-User", claims.sub);
    headers.set("X-Swarm-Email", claims.email);
    headers.set("X-Swarm-Epoch", String(claims.epoch));
    if (orgId !== null) headers.set("X-Swarm-Org", orgId);
    if (isWebSocket(request)) headers.set("X-Swarm-Token-Exp", String(claims.exp));
  }
  if (who.node !== undefined) {
    headers.set("X-Swarm-Org", who.node.orgId);
    headers.set("X-Swarm-Node", who.node.nodeId);
  }
  const bodiless = request.method === "GET" || request.method === "HEAD";
  if (bodiless) {
    headers.delete("Content-Length");
    headers.delete("Transfer-Encoding");
  }
  return new Request(`https://control.internal${url.pathname}${url.search}`, {
    method: request.method, headers, body: bodiless ? null : request.body, redirect: "manual",
  });
}
