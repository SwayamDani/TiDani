// The only Worker that parses external HTTP (implementation plan §2). It answers what it can
// alone (health, CORS, abuse controls on the sign-in endpoints, the grant and auth keys),
// verifies an access token at the edge, and hands everything else to the control Worker,
// naming the caller (forward.ts). A node's own traffic, signed by its device key, goes to its
// NodeDO there unverified here. A voice prompt goes straight to speech-to-text (P5.4).

import { guarded, report, targetOf } from "@swarm/telemetry";
import { isLimited, isProtected, rateLimited, turnstileRefusal } from "./abuse.ts";
import { authenticate, credentialOf, refusal } from "./authn.ts";
import { type Config, configFrom } from "./config.ts";
import { isPreflight, preflight, withCors } from "./cors.ts";
import { callerOf, toControl } from "./forward.ts";
import { grantKeysOrg, orgGrantKeys, PLATFORM_SET, platformGrantKeys } from "./grant-keys.ts";
import { nodeApiCall, nodeConnect } from "./nodes.ts";
import { sttConfigured, transcribe } from "./transcribe.ts";

let config: { env: Env; value: Config } | null = null;

function configOf(env: Env): Config {
  if (config?.env !== env) config = { env, value: configFrom(env) };
  return config.value;
}

const AUTH_KEYS = "/.well-known/swarm-auth-keys";

async function handle(request: Request, env: Env, cfg: Config, url: URL): Promise<Response> {
  if (isLimited(request, url)) {
    const limited = await rateLimited(request, url, env.AUTH_RATE_LIMIT);
    if (limited !== null) return limited;
  }
  if (isProtected(request, url)) {
    const refused = await turnstileRefusal(request, cfg);
    if (refused !== null) return refused;
  }

  // Not ours, or anyone's: the server's internal API went with it.
  if (url.pathname === "/internal" || url.pathname.startsWith("/internal/")) {
    return Response.json({ detail: "Not Found" }, { status: 404 });
  }

  // Public: the keys aligners verify grants with, and the gateway access tokens.
  const keysOf = grantKeysOrg(request, url);
  if (keysOf !== null) return orgGrantKeys(env, keysOf);
  if (request.method === "GET" && url.pathname === PLATFORM_SET) return platformGrantKeys();
  if (request.method === "GET" && url.pathname === AUTH_KEYS) {
    const keys = await env.CONTROL.fetch(`https://control.internal${AUTH_KEYS}`);
    return new Response(keys.body, { status: keys.status, headers: { "Content-Type": "application/json", "Cache-Control": "public, max-age=300" } });
  }

  // A node's own traffic: its token is NodeDO's to verify, never the access-token check's.
  const node = nodeConnect(request, url) ?? nodeApiCall(request, url);
  if (node !== null) return env.CONTROL.fetch(toControl(request, url, { node }));

  const verdict = await authenticate(credentialOf(request, url), cfg, env.CONTROL);
  if (verdict.kind === "refused") return refusal(request, verdict.detail);
  if (verdict.kind === "none") return env.CONTROL.fetch(toControl(request, url));

  const caller = await callerOf(env.DIRECTORY, verdict.claims);
  // A token for an account that is gone, or deleted and waiting for its purge, opens nothing.
  if (caller === null) return refusal(request, "Token has been revoked");
  if (!caller.active) return refusal(request, "Account has been deleted");

  // P5.4: a voice prompt, straight to the speech-to-text server.
  if (request.method === "POST" && url.pathname === "/relay/transcribe") {
    if (caller.orgId === null) return Response.json({ detail: "No workspace for this account" }, { status: 404 });
    if (!sttConfigured(env)) return Response.json({ detail: "Transcription is not available on this deployment" }, { status: 503 });
    return transcribe(request, env);
  }
  return env.CONTROL.fetch(toControl(request, url, { caller }));
}

export default guarded("gateway", {
  async fetch(request: Request, env: Env, ctx?: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/healthz") {
      return Response.json({ status: "ok" });
    }
    const cfg = configOf(env);
    if (isPreflight(request)) return preflight(request, cfg.corsOrigins);
    let response: Response;
    try {
      response = await handle(request, env, cfg, url);
    } catch (err) {
      // control (or the directory) is unreachable. Never the error itself: it may hold a URL.
      console.error(JSON.stringify({ event: "control_unreachable", error_type: err instanceof Error ? err.name : typeof err }));
      ctx?.waitUntil(report(targetOf(env, "gateway"), err, { where: "control_unreachable" }));
      response = Response.json({ detail: "Service unavailable" }, { status: 502 });
    }
    return withCors(request, response, cfg.corsOrigins);
  },
} satisfies ExportedHandler<Env>);
