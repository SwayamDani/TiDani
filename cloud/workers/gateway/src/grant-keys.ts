// Grant keys (RFC 0001 §8.3). Each OrgDO signs its org's grants with keys of its own,
// published at GET /.well-known/swarm-grant-keys/{org_id}, public and unauthenticated. Only an
// org the directory has is asked: any other id is a 404 here, so a stranger can't make the
// control Worker wake an object per id they invent. Answers are edge-cached for 60 s; a key is
// published for 300 s before it signs, so that is safe.
//
// The platform set (/.well-known/swarm-grant-keys) is retired with the server, which signed
// with it: it is published empty, for an aligner that still fetches it beside its org's.

const PATH = /^\/\.well-known\/swarm-grant-keys\/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/;
export const PLATFORM_SET = "/.well-known/swarm-grant-keys";
const MAX_AGE_SECONDS = 60;

/** The org whose grant keys `request` asks for, or null if it asks for something else. */
export function grantKeysOrg(request: Request, url: URL): string | null {
  if (request.method !== "GET" && request.method !== "HEAD") return null;
  return PATH.exec(url.pathname)?.[1] ?? null;
}

const notFound = () => Response.json({ detail: "Not Found" }, { status: 404 });

export function platformGrantKeys(): Response {
  return Response.json({ keys: [] }, { headers: { "Cache-Control": `public, max-age=${String(MAX_AGE_SECONDS)}` } });
}

export async function orgGrantKeys(env: Env, orgId: string): Promise<Response> {
  const known = await env.DIRECTORY.prepare("SELECT 1 FROM org_index WHERE org_id = ?").bind(orgId).first();
  if (known === null) return notFound();
  const key = new Request(`https://grant-keys.swarm.internal/${orgId}`);
  const cached = await caches.default.match(key);
  if (cached !== undefined) return cached;
  const answer = await env.CONTROL.fetch(`https://control.internal/.well-known/swarm-grant-keys/${orgId}`);
  if (answer.status === 404) return notFound();
  if (!answer.ok) throw new Error(`control answered ${String(answer.status)}`);
  const response = new Response(await answer.text(), {
    headers: { "Content-Type": "application/json", "Cache-Control": `public, max-age=${String(MAX_AGE_SECONDS)}` },
  });
  await caches.default.put(key, response.clone());
  return response;
}
