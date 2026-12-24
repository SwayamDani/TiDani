// P7: Google Drive, Path A, on the Workers: the link (AccountDO, D1), the files (UserDO), and
// the node's own calls for them.

import { CONNECT_TYPE, encodePublicKey, keysFromJwks, NODE_API_AUDIENCE, toBase64Url, verifyAccessToken } from "@swarm/crypto";
import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { accountById } from "../src/directory.ts";
import { PLATFORM_NAME } from "../src/platform.ts";
import { forgetSigner } from "../src/tokens.ts";

afterEach(() => {
  vi.restoreAllMocks();
  forgetSigner();
});

type Json = Record<string, unknown>;
const utf8 = (text: string) => new TextEncoder().encode(text);
const b64url = (text: string) => btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const fresh = (tag: string) => `${tag}-${crypto.randomUUID().slice(0, 8)}@example.com`;

async function http(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<Response> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers }, redirect: "manual" };
  if (body !== undefined) init.body = JSON.stringify(body);
  return exports.default.fetch(`https://control.internal${path}`, init);
}
const json = async (r: Response): Promise<unknown> => JSON.parse(await r.text()) as unknown;

async function as(token: unknown): Promise<Record<string, string>> {
  const jwks = await env.PLATFORM.getByName(PLATFORM_NAME).jwks();
  const c = await verifyAccessToken(String(token), { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
  const row = await accountById(env.DIRECTORY, c.sub);
  return { "X-Swarm-User": c.sub, "X-Swarm-Org": row?.org_id ?? "", "X-Swarm-Email": c.email, "X-Swarm-Epoch": String(c.epoch) };
}

async function owner() {
  const email = fresh("owner");
  const checkout = await json(await http("POST", "/billing/checkout", { email, password: "correct horse", plan: "starter" })) as Json;
  const confirm = await json(await http("POST", "/billing/confirm", { subscription_id: checkout["subscription_id"] }, await as(checkout["token"]))) as Json;
  return { email, headers: await as(confirm["token"]) };
}

interface Google { refresh?: number | "invalid_grant"; files?: Json[][]; content?: string; revoked: string[] }

/** Google: its token endpoint (codes and refreshes), Drive (list, metadata, media, export), and revoke. */
function google(g: Google, linking: { email: string; refreshToken?: string | null }) {
  const seen: string[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    seen.push(`${request.method} ${url.origin}${url.pathname}`);
    if (url.href.startsWith("https://oauth2.googleapis.com/token")) {
      const form = new URLSearchParams(await request.text());
      if (form.get("grant_type") === "authorization_code") {
        const id = `${b64url("{}")}.${b64url(JSON.stringify({ aud: "google-client", email: linking.email }))}.x`;
        return Response.json({ id_token: id, access_token: "at", ...(linking.refreshToken === null ? {} : { refresh_token: linking.refreshToken ?? "rt-1" }) });
      }
      if (g.refresh === "invalid_grant") return Response.json({ error: "invalid_grant" }, { status: 400 });
      if (g.refresh !== undefined) return new Response("{}", { status: g.refresh });
      return Response.json({ access_token: "fresh-at" });
    }
    if (url.href.startsWith("https://oauth2.googleapis.com/revoke")) {
      g.revoked.push(url.searchParams.get("token") ?? "");
      return new Response("{}");
    }
    if (url.pathname === "/drive/v3/files") {
      const pages = g.files ?? [[]];
      const at = Number(url.searchParams.get("pageToken") ?? "0");
      return Response.json({ files: pages[at] ?? [], ...(at + 1 < pages.length ? { nextPageToken: String(at + 1) } : {}) });
    }
    const m = /^\/drive\/v3\/files\/([^/]+)(\/export)?$/.exec(url.pathname);
    if (m !== null) {
      if (url.searchParams.get("alt") === "media" || m[2] !== undefined) return new Response(g.content ?? "bytes");
      return Response.json({ id: m[1], name: `name of ${m[1] ?? ""}`, mimeType: m[1] === "doc" ? "application/vnd.google-apps.document" : "application/pdf", modifiedTime: "2026-10-26T00:00:00Z" });
    }
    throw new Error(`unexpected fetch ${request.url}`);
  });
  return seen;
}

/** Start and finish a link for `headers`: the callback's page and the session it reports to. */
async function link(headers: Record<string, string>, googleEmail: string, g: Google = { revoked: [] }, refreshToken: string | null = "rt-1") {
  const sessionId = crypto.randomUUID();
  const start = await http("GET", `/connectors/gdrive/oauth/start?token=t&session_id=${sessionId}`, undefined, headers);
  expect(start.status).toBe(302);
  const to = new URL(start.headers.get("Location") ?? "");
  const state = to.searchParams.get("state") ?? "";
  const cookie = (start.headers.get("Set-Cookie") ?? "").split(";")[0] ?? "";
  google(g, { email: googleEmail, refreshToken });
  const page = await http("GET", `/connectors/gdrive/oauth/callback?state=${state}&code=c`, undefined, { Cookie: cookie });
  return { to, page, sessionId };
}

describe("linking a Drive", () => {
  it("asks Google for offline Drive access, seals the refresh token, and reports to the app once", async () => {
    const o = await owner();
    const { to, page, sessionId } = await link(o.headers, "me@gmail.com");
    expect(to.searchParams.get("scope")).toContain("https://www.googleapis.com/auth/drive.readonly");
    expect(to.searchParams.get("access_type")).toBe("offline");
    expect(to.searchParams.get("prompt")).toBe("consent");
    expect(await page.text()).toContain("Google Drive connected");
    const done = await json(await http("GET", `/connectors/gdrive/oauth/status?session_id=${sessionId}`)) as Json;
    expect(done).toMatchObject({ status: "complete", google_email: "me@gmail.com" });
    expect(await json(await http("GET", `/connectors/gdrive/oauth/status?session_id=${sessionId}`))).toEqual({ status: "pending" });
    expect(await json(await http("GET", "/connectors/gdrive/oauth/me", undefined, o.headers))).toEqual({ connected: true, google_email: "me@gmail.com", token_id: done["token_id"] });
  });

  it("refuses a Google account linked to someone else, and gives the grant back", async () => {
    const a = await owner();
    const b = await owner();
    await link(a.headers, "shared@gmail.com");
    const g: Google = { revoked: [] };
    const { page, sessionId } = await link(b.headers, "shared@gmail.com", g, "rt-b");
    expect(await page.text()).toContain("Already connected elsewhere");
    expect(g.revoked).toEqual(["rt-b"]);
    expect(await json(await http("GET", `/connectors/gdrive/oauth/status?session_id=${sessionId}`))).toEqual({ status: "error", detail: "already_linked" });
  });

  it("needs a refresh token and a signed-in caller", async () => {
    const o = await owner();
    const { page } = await link(o.headers, "nort@gmail.com", { revoked: [] }, null);
    expect(page.status).toBe(400);
    expect((await http("GET", "/connectors/gdrive/oauth/start?token=t")).status).toBe(401);
  });

  it("starts from a one-time ticket, so no token is ever in the link", async () => {
    const o = await owner();
    const sessionId = crypto.randomUUID();
    const asked = await http("POST", "/connectors/gdrive/oauth/link", { session_id: sessionId }, o.headers);
    expect(asked.status).toBe(200);
    expect(asked.headers.get("Cache-Control")).toBe("no-store");
    const { url } = await json(asked) as { url: string };
    const ticketed = new URL(url);
    expect(ticketed.origin + ticketed.pathname).toBe("https://api.test/connectors/gdrive/oauth/start");
    expect([...ticketed.searchParams.keys()]).toEqual(["ticket"]);

    // The browser opens it with no credential of its own.
    const start = await http("GET", ticketed.pathname + ticketed.search);
    expect(start.status).toBe(302);
    const to = new URL(start.headers.get("Location") ?? "");
    const cookie = (start.headers.get("Set-Cookie") ?? "").split(";")[0] ?? "";
    google({ revoked: [] }, { email: "ticket@gmail.com" });
    await http("GET", `/connectors/gdrive/oauth/callback?state=${to.searchParams.get("state") ?? ""}&code=c`, undefined, { Cookie: cookie });
    // The link was the asker's, and the desktop session hears how it ended.
    expect(await json(await http("GET", "/connectors/gdrive/oauth/me", undefined, o.headers))).toMatchObject({ connected: true, google_email: "ticket@gmail.com" });
    expect(await json(await http("GET", `/connectors/gdrive/oauth/status?session_id=${sessionId}`))).toMatchObject({ status: "complete" });

    // Once only, and nothing a ticket isn't.
    expect((await http("GET", ticketed.pathname + ticketed.search)).status).toBe(400);
    expect((await http("GET", "/connectors/gdrive/oauth/start?ticket=made-up")).status).toBe(400);
    expect((await http("POST", "/connectors/gdrive/oauth/link", {})).status).toBe(401);
    expect((await http("POST", "/connectors/gdrive/oauth/link", { session_id: "nope" }, o.headers)).status).toBe(422);
  });
});

describe("files", () => {
  it("lists My Drive, registers files, syncs them to the node by its own token, and exports them", async () => {
    const o = await owner();
    await link(o.headers, "files@gmail.com");
    const g: Google = { revoked: [], files: [[{ id: "a", name: "A", mimeType: "application/pdf" }], [{ id: "b", name: "B", mimeType: "text/plain", parents: ["p"] }]], content: "hello" };
    google(g, { email: "files@gmail.com" });
    expect(await json(await http("GET", "/connectors/gdrive/oauth/files", undefined, o.headers))).toEqual([
      { id: "a", name: "A", mimeType: "application/pdf", parents: [] }, { id: "b", name: "B", mimeType: "text/plain", parents: ["p"] },
    ]);
    const added = await http("POST", "/connectors/gdrive/oauth/add", { file_ids: ["doc", "pdf"] }, o.headers);
    expect(added.status).toBe(201);
    expect(await json(added)).toEqual({ added: 2 });
    expect(await json(await http("GET", "/connectors/gdrive/oauth/synced", undefined, o.headers))).toEqual([
      { id: "doc", name: "name of doc", mimeType: "application/vnd.google-apps.document" }, { id: "pdf", name: "name of pdf", mimeType: "application/pdf" },
    ]);

    // The node, signing its own calls.
    const pair = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
    const publicKey = encodePublicKey(new Uint8Array((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer));
    const reg = await json(await http("POST", "/aligner/register", { node_name: "laptop", device_public_key: publicKey }, o.headers)) as Json;
    const nodeHeaders = async () => {
      const now = Math.floor(Date.now() / 1000);
      const h = toBase64Url(utf8(JSON.stringify({ alg: "EdDSA", typ: CONNECT_TYPE })));
      const p = toBase64Url(utf8(JSON.stringify({ aud: NODE_API_AUDIENCE, sub: reg["node_id"], org: reg["orchestrator_id"], jti: crypto.randomUUID().replace(/-/g, ""), iat: now, exp: now + 60 })));
      const token = `${h}.${p}.${toBase64Url(new Uint8Array(await crypto.subtle.sign("Ed25519", pair.privateKey, utf8(`${h}.${p}`))))}`;
      return { "X-Swarm-Org": String(reg["orchestrator_id"]), "X-Swarm-Node": String(reg["node_id"]), Authorization: `Bearer ${token}` };
    };
    expect((await json(await http("GET", "/connectors/gdrive/oauth/synced", undefined, await nodeHeaders())) as Json[])).toHaveLength(2);
    const doc = await http("GET", "/connectors/gdrive/oauth/files/doc/export", undefined, await nodeHeaders());
    expect(doc.headers.get("Content-Type")).toBe("text/plain");
    expect(doc.headers.get("Content-Disposition")).toBe('attachment; filename="doc"');
    expect(await doc.text()).toBe("hello");
    const pdf = await http("GET", "/connectors/gdrive/oauth/files/pdf/export", undefined, await nodeHeaders());
    expect(pdf.headers.get("Content-Type")).toBe("application/octet-stream");
    expect((await http("GET", "/connectors/gdrive/oauth/files/pdf/export", undefined, { "X-Swarm-Org": String(reg["orchestrator_id"]), "X-Swarm-Node": String(reg["node_id"]) })).status).toBe(403);

    expect((await http("DELETE", "/connectors/gdrive/oauth/files/doc", undefined, o.headers)).status).toBe(204);
    expect((await json(await http("GET", "/connectors/gdrive/oauth/synced", undefined, o.headers)) as Json[]).map((f) => f["id"])).toEqual(["pdf"]);
  });

  it("asks for a new consent when Google refuses the refresh token, and forgets everything on unlink", async () => {
    const o = await owner();
    await link(o.headers, "gone@gmail.com");
    const status = await json(await http("GET", "/connectors/gdrive/oauth/me", undefined, o.headers)) as Json;
    google({ revoked: [], refresh: "invalid_grant" }, { email: "gone@gmail.com" });
    const refused = await http("GET", "/connectors/gdrive/oauth/files", undefined, o.headers);
    expect(refused.status).toBe(401);
    expect(await json(refused)).toEqual({ detail: "reauth_required" });
    const g: Google = { revoked: [] };
    google(g, { email: "gone@gmail.com" });
    expect((await http("DELETE", `/connectors/gdrive/oauth/${String(status["token_id"])}`, undefined, o.headers)).status).toBe(204);
    expect(g.revoked).toEqual(["rt-1"]);
    expect(await json(await http("GET", "/connectors/gdrive/oauth/me", undefined, o.headers))).toEqual({ connected: false });
    expect((await http("DELETE", `/connectors/gdrive/oauth/${String(status["token_id"])}`, undefined, o.headers)).status).toBe(404);
    expect(await env.DIRECTORY.prepare("SELECT count(*) AS n FROM drive_links WHERE user_id = ?").bind(o.headers["X-Swarm-User"]).first()).toEqual({ n: 0 });
  });
});
