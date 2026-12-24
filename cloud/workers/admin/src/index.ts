// The admin Worker (see wrangler.jsonc): Cloudflare Access in front, its JWT verified here,
// then control's AdminApi. JSON in and out; no HTML, no cookies of its own.

import { guarded } from "@swarm/telemetry";
import { createRemoteJWKSet, errors, type JWTVerifyGetKey, jwtVerify } from "jose";

/** What control's AdminApi offers (cloud/workers/control/src/admin-api.ts). */
export interface AdminApi {
  orgs(operator: string, after?: string): Promise<unknown>;
  org(operator: string, orgId: string): Promise<unknown>;
  account(operator: string, email: string): Promise<unknown>;
  authKeys(operator: string): Promise<unknown>;
  rotateAuthKeys(operator: string): Promise<unknown>;
  reconcile(operator: string): Promise<unknown>;
  rotateRoutingKey(operator: string, orgId: string): Promise<unknown>;
}

let keys: { team: string; set: JWTVerifyGetKey } | null = null;

/** For tests: the team's key set, instead of fetching it. */
export function useAccessKeys(team: string, set: JWTVerifyGetKey): void {
  keys = { team, set };
}

/** The operator Access let through: the email in its verified JWT, or null. */
export async function operatorOf(request: Request, env: Pick<Env, "ACCESS_TEAM_DOMAIN" | "ACCESS_AUD">): Promise<string | null> {
  const team = env.ACCESS_TEAM_DOMAIN.trim();
  const aud = env.ACCESS_AUD.trim();
  const token = request.headers.get("Cf-Access-Jwt-Assertion") ?? "";
  if (team === "" || aud === "" || token === "") return null;
  if (keys?.team !== team) keys = { team, set: createRemoteJWKSet(new URL(`https://${team}/cdn-cgi/access/certs`)) };
  try {
    const { payload } = await jwtVerify(token, keys.set, { issuer: `https://${team}`, audience: aud });
    return typeof payload["email"] === "string" && payload["email"] !== "" ? payload["email"] : null;
  } catch (err) {
    if (err instanceof errors.JOSEError) return null;
    throw err;
  }
}

const json = (body: unknown, status = 200): Response => Response.json(body, { status });

export default guarded("admin", {
  async fetch(request: Request, env: Env): Promise<Response> {
    const operator = await operatorOf(request, env);
    if (operator === null) return json({ detail: "Forbidden" }, 403);
    const api = env.CONTROL as unknown as AdminApi;
    const url = new URL(request.url);
    const route = `${request.method} ${url.pathname.replace(/\/+$/, "")}`;
    const org = /^GET \/orgs\/([0-9a-f-]{36})$/.exec(route)?.[1];
    if (route === "GET /orgs") return json(await api.orgs(operator, url.searchParams.get("after") ?? ""));
    if (org !== undefined) {
      const found = await api.org(operator, org);
      return found === null ? json({ detail: "Not Found" }, 404) : json(found);
    }
    if (route === "GET /accounts") {
      const email = url.searchParams.get("email") ?? "";
      if (email === "") return json({ detail: "email is required" }, 422);
      const found = await api.account(operator, email);
      return found === null ? json({ detail: "Not Found" }, 404) : json(found);
    }
    if (route === "GET /auth-keys") return json(await api.authKeys(operator));
    if (route === "POST /auth-keys/rotate") return json(await api.rotateAuthKeys(operator));
    const rotating = /^POST \/orgs\/([0-9a-f-]{36})\/routing-key\/rotate$/.exec(route)?.[1];
    if (rotating !== undefined) {
      const rotated = await api.rotateRoutingKey(operator, rotating);
      return rotated === null ? json({ detail: "Not Found" }, 404) : json(rotated);
    }
    if (route === "POST /reconcile") return json(await api.reconcile(operator), 202);
    return json({ detail: "Not Found" }, 404);
  },
} satisfies ExportedHandler<Env>);
