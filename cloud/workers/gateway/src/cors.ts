// Strict CORS at the edge, answering as the server's CORSMiddleware (Starlette) does with
// allow_credentials, every method and every header, for the same allowlist. The server's
// own CORS headers are replaced, so the gateway's allowlist is the one that counts.

const ALLOWED_METHODS = "DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT";
const MAX_AGE_SECONDS = "600";

export function isPreflight(request: Request): boolean {
  return request.method === "OPTIONS"
    && request.headers.has("Origin")
    && request.headers.has("Access-Control-Request-Method");
}

export function preflight(request: Request, allowed: ReadonlySet<string>): Response {
  const origin = request.headers.get("Origin") ?? "";
  if (!allowed.has(origin)) {
    return new Response("Disallowed CORS origin", { status: 400, headers: { "Content-Type": "text/plain; charset=utf-8", Vary: "Origin" } });
  }
  const headers = new Headers({
    "Access-Control-Allow-Origin": origin,
    "Access-Control-Allow-Credentials": "true",
    "Access-Control-Allow-Methods": ALLOWED_METHODS,
    "Access-Control-Max-Age": MAX_AGE_SECONDS,
    "Content-Type": "text/plain; charset=utf-8",
    Vary: "Origin",
  });
  const requested = request.headers.get("Access-Control-Request-Headers");
  if (requested !== null) headers.set("Access-Control-Allow-Headers", requested);
  return new Response("OK", { status: 200, headers });
}

/** The response with the gateway's CORS headers in place of whatever the server sent. */
export function withCors(request: Request, response: Response, allowed: ReadonlySet<string>): Response {
  if (response.status === 101) return response; // a WebSocket: the handshake carries no CORS
  const out = new Response(response.body, response);
  for (const name of [...out.headers.keys()]) {
    if (name.startsWith("access-control-")) out.headers.delete(name);
  }
  const origin = request.headers.get("Origin");
  if (origin !== null && allowed.has(origin)) {
    out.headers.set("Access-Control-Allow-Origin", origin);
    out.headers.set("Access-Control-Allow-Credentials", "true");
  }
  out.headers.append("Vary", "Origin");
  return out;
}
