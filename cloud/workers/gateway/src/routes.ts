// Where the gateway checks a credential: the operations that read one (routes.generated.ts,
// from the server's OpenAPI snapshot) and the WebSockets, which OpenAPI doesn't describe.

import { ROUTES } from "./routes.generated.ts";
import type { Route } from "./openapi-routes.ts";

/** WebSocket endpoints and how they authenticate (the server's `_extract_ws_token`). */
const WEBSOCKETS_WITH_ACCESS_TOKENS: readonly string[] = ["/relay/ws", "/relay/aligner", "/relay/nodes/{node_name}/logs"];

function segments(path: string): string[] {
  return path.split("/");
}

function matches(template: string, path: string): boolean {
  const want = segments(template);
  const got = segments(path);
  if (want.length !== got.length) return false;
  return want.every((w, i) => {
    const g = got[i] ?? "";
    return w.startsWith("{") && w.endsWith("}") ? g !== "" : w === g;
  });
}

function index(routes: readonly Route[]): Map<string, string[]> {
  const out = new Map<string, string[]>();
  for (const [method, template] of routes) out.set(method, [...(out.get(method) ?? []), template]);
  return out;
}

const AUTHENTICATED = index(ROUTES.authenticated);
const PUBLIC = new Set(ROUTES.public.map(([method, template]) => `${method} ${template}`));

/** Whether this HTTP operation's handler verifies a bearer token. Public paths are all static. */
export function readsBearer(method: string, path: string): boolean {
  if (PUBLIC.has(`${method} ${path}`)) return false;
  return (AUTHENTICATED.get(method) ?? []).some((t) => matches(t, path));
}

export function isAccessTokenWebSocket(path: string): boolean {
  return WEBSOCKETS_WITH_ACCESS_TOKENS.some((t) => matches(t, path));
}
