// A node's own traffic: its socket, and its HTTP calls. Neither carries an access token: a
// connect token (P3.2), or one of the same form for the API audience (P7), signed by the
// node's device key, which the gateway holds no copy of and doesn't try to verify. The ids
// the token names are read unverified, only to pick which NodeDO is asked: NodeDO verifies the
// token against its own node's key, so a token naming another node is refused there.

import { isOrgDONodeRoute } from "@swarm/contracts";
import { type ConnectIdentity, peekConnect } from "@swarm/crypto";
import { isWebSocket } from "./authn.ts";

export const NODE_SOCKET = "/relay/aligner";

/** The node a connect to /relay/aligner names, if it carries a connect token; null otherwise. */
export function nodeConnect(request: Request, url: URL): ConnectIdentity | null {
  if (!isWebSocket(request) || url.pathname !== NODE_SOCKET) return null;
  const offered = request.headers.get("Sec-WebSocket-Protocol")?.split(",")[0]?.trim();
  return offered ? peekConnect(offered) : null;
}

/**
 * The node a call of its own names (its rules, its Drive files, the app's check of its
 * registration), if it carries a token signed by its device key; null otherwise.
 */
export function nodeApiCall(request: Request, url: URL): ConnectIdentity | null {
  const nodeRoute = isOrgDONodeRoute(request.method, url.pathname) || (request.method === "POST" && url.pathname === "/aligner/verify")
    || (request.method === "GET" && /^\/connectors\/gdrive\/oauth\/(synced|files\/[^/]+\/export)$/.test(url.pathname));
  if (!nodeRoute) return null;
  const authorization = request.headers.get("Authorization");
  return authorization?.startsWith("Bearer ") ? peekConnect(authorization.slice("Bearer ".length)) : null;
}
