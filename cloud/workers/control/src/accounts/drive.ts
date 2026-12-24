// Google Drive, Path A (OAuth My Drive), on the Workers (implementation plan P7): what
// server/src/routers/connectors.py served. The refresh token is the person's, sealed in their
// AccountDO; which Swarm account a Google account is linked to is D1's (drive_links, by blind
// index: one Google account, one Swarm account); the files their node syncs are in their
// UserDO, names sealed. Google's APIs are called over fetch, as google_drive.py called them.
//
// A person calls these with their access token (named by the gateway in X-Swarm-*), except
// two the node calls with its own signed token: the synced list (the app may ask too) and a
// file's export.

import type { AccountDO } from "../account.ts";
import { type AccountRow, accountById, emailIndex, normalizeEmail, ns } from "../directory.ts";
import type { HandoffDO } from "../handoff.ts";
import { log } from "../log.ts";
import { detail, dictBody, unprocessable, UUID } from "./common.ts";
import { STATE_COOKIE } from "./oauth.ts";

const SCOPES = "openid email profile https://www.googleapis.com/auth/drive.readonly";
const AUTHORIZE = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN = "https://oauth2.googleapis.com/token";
const REVOKE = "https://oauth2.googleapis.com/revoke";
const DRIVE = "https://www.googleapis.com/drive/v3/files";
const CALLBACK = "/connectors/gdrive/oauth/callback";
const SESSION_ID = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
const CANCELLED = "The sign-in was cancelled or has expired. Start it again.";
const UNREACHABLE = "The sign-in provider could not be reached. Try again.";

/** Google's own formats, and what they are exported as (google_drive._EXPORT_MIME). */
const EXPORT_MIME: Readonly<Record<string, string>> = {
  "application/vnd.google-apps.document": "text/plain",
  "application/vnd.google-apps.spreadsheet": "text/csv",
  "application/vnd.google-apps.presentation": "text/plain",
};

const PAGE = (title: string, mark: string, heading: string, text: string, closeMs: number) => `
<!DOCTYPE html><html><head><title>${title}</title>
<style>body{font-family:sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#0f0f0f;color:#fff;}
.box{text-align:center;}.check{font-size:48px;margin-bottom:16px;}p{color:#aaa;margin:8px 0;}</style></head>
<body><div class="box"><div class="check">${mark}</div>
<h2>${heading}</h2>
<p>${text}</p>
<script>setTimeout(()=>window.close(),${String(closeMs)})</script>
</div></body></html>
`;
const html = (body: string): Response => new Response(body, { headers: { "Content-Type": "text/html; charset=utf-8" } });

class Refused extends Error {
  constructor(readonly status: number, readonly detail: string) {
    super(detail);
  }
}

const accountOf = (env: Env, row: Pick<AccountRow, "user_id" | "jurisdiction">): DurableObjectStub<AccountDO> =>
  ns(env.ACCOUNT, row.jurisdiction).getByName(`acct:${row.user_id}`);
const handoff = (env: Env, name: string): DurableObjectStub<HandoffDO> => env.HANDOFF.getByName(name);
const userDO = (env: Env, orgId: string, userId: string) => env.USER.getByName(`user:${orgId}:${userId}`);

function credentials(env: Env): { id: string; secret: string } {
  const id = env.GOOGLE_CLIENT_ID ?? "";
  const secret = env.GOOGLE_CLIENT_SECRET ?? "";
  if (id === "" || secret === "") throw new Refused(404, "Google Drive is not enabled on this deployment");
  return { id, secret };
}

function random(bytes = 32): string {
  return btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(bytes)))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

async function s256(verifier: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier)));
  return btoa(String.fromCharCode(...digest)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

const ROUTE = /^\/connectors\/gdrive\/oauth\/(link|start|callback|status|me|files|add|synced|files\/([^/]+)\/export|files\/([^/]+)|([^/]+))$/;

export function isDriveRoute(method: string, path: string): boolean {
  return ROUTE.test(path) && ["GET", "POST", "DELETE"].includes(method);
}

/** The person a call is for: the gateway's named caller, or (for the node's calls) the node's owner. */
async function personOf(request: Request, env: Env): Promise<{ row: AccountRow; orgId: string | null }> {
  const nodeId = request.headers.get("X-Swarm-Node");
  let userId: string;
  if (nodeId !== null) {
    const orgId = request.headers.get("X-Swarm-Org") ?? "";
    const authorization = request.headers.get("Authorization") ?? "";
    const token = authorization.startsWith("Bearer ") ? authorization.slice("Bearer ".length) : "";
    if (!UUID.test(orgId) || !UUID.test(nodeId)) throw new Refused(403, "Node token required");
    const checked = await env.NODE.getByName(`node:${orgId}:${nodeId}`).verifyApi(orgId, nodeId, token) as unknown as { ok: boolean };
    if (!checked.ok) throw new Refused(403, "Node token required");
    const owner = await env.ORG.getByName(`org:${orgId}`).nodeOwner(orgId, nodeId);
    if (owner === null) throw new Refused(403, "Node token required");
    userId = owner;
  } else {
    userId = request.headers.get("X-Swarm-User") ?? "";
    if (!UUID.test(userId)) throw new Refused(401, "Authorization header missing");
  }
  const row = await accountById(env.DIRECTORY, userId);
  if (row === null) throw new Refused(404, "Account not found");
  const org = row.org_id === null ? null : await env.DIRECTORY.prepare("SELECT status FROM org_index WHERE org_id = ?").bind(row.org_id).first<{ status: string }>();
  return { row, orgId: org?.status === "active" ? row.org_id : null };
}

/** The caller's workspace, as connectors._orchestrator_id_for refused its absence. */
function workspace(orgId: string | null): string {
  if (orgId === null) throw new Refused(403, "No orchestrator found for user");
  return orgId;
}

/** A fresh access token for the person's Drive link (connectors._refresh_access_token). */
async function accessToken(env: Env, row: AccountRow): Promise<string> {
  const link = await accountOf(env, row).driveLink(row.user_id);
  if (link === null) throw new Refused(404, "No Google Drive connection found");
  const { id, secret } = credentials(env);
  const response = await fetch(TOKEN, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: link.refreshToken, client_id: id, client_secret: secret }),
  });
  if (response.status !== 200) {
    const error = await response.json<{ error?: unknown }>().catch(() => ({ error: undefined }));
    if (error.error === "invalid_grant") throw new Refused(401, "reauth_required");
    throw new Refused(502, "Failed to refresh Google token");
  }
  return (await response.json<{ access_token: string }>()).access_token;
}

async function revoke(token: string): Promise<void> {
  try {
    await fetch(`${REVOKE}?${new URLSearchParams({ token }).toString()}`, { method: "POST" });
  } catch (err) {
    log("drive_revoke_failed", { error_type: err instanceof Error ? err.name : typeof err });
  }
}

async function metadata(access: string, fileId: string): Promise<{ name: string | null; mimeType: string | null; modifiedTime: string | null }> {
  try {
    const r = await fetch(`${DRIVE}/${encodeURIComponent(fileId)}?fields=id,name,mimeType,modifiedTime`, { headers: { Authorization: `Bearer ${access}` } });
    if (!r.ok) throw new Error(String(r.status));
    const m = await r.json<{ name?: string; mimeType?: string; modifiedTime?: string }>();
    return { name: m.name ?? null, mimeType: m.mimeType ?? null, modifiedTime: m.modifiedTime ?? null };
  } catch {
    // Metadata is decoration: a file Drive won't describe is still listed.
    return { name: null, mimeType: null, modifiedTime: null };
  }
}

export async function handleDrive(request: Request, env: Env): Promise<Response> {
  const url = new URL(request.url);
  const m = ROUTE.exec(url.pathname);
  const [, what, exportId, fileId, tokenId] = m ?? [];
  try {
    if (what === "link" && request.method === "POST") return await link(request, env);
    if (what === "start" && request.method === "GET") return await start(request, url, env);
    if (what === "callback" && request.method === "GET") return await callback(request, url, env);
    if (what === "status" && request.method === "GET") return await status(url, env);
    if (what === "me" && request.method === "GET") return await me(request, env);
    if (what === "files" && request.method === "GET") return await list(request, env);
    if (what === "add" && request.method === "POST") return await add(request, env);
    if (what === "synced" && request.method === "GET") return await synced(request, env);
    if (exportId !== undefined && request.method === "GET") return await exportFile(request, env, decodeURIComponent(exportId));
    if (fileId !== undefined && request.method === "DELETE") return await removeFile(request, env, decodeURIComponent(fileId));
    if (tokenId !== undefined && request.method === "DELETE") return await unlink(request, env, decodeURIComponent(tokenId));
    return detail(405, "Method Not Allowed");
  } catch (err) {
    if (err instanceof Refused) return detail(err.status, err.detail);
    throw err;
  }
}

/**
 * POST /oauth/link {session_id?}: where to send the browser to connect the caller's Drive. The
 * link holds a one-time ticket, good for five minutes, not the caller's token: a URL ends up in
 * history and logs.
 */
async function link(request: Request, env: Env): Promise<Response> {
  credentials(env);
  const userId = request.headers.get("X-Swarm-User") ?? "";
  if (!UUID.test(userId)) throw new Refused(401, "Authorization header missing");
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const sessionId = body["session_id"] ?? null;
  if (sessionId !== null && (typeof sessionId !== "string" || !SESSION_ID.test(sessionId))) {
    return unprocessable(["body", "session_id"], "String should match pattern", "string_pattern_mismatch");
  }
  const ticket = random();
  // Flows are named by their state; a ticket's has a dot, which no state (base64url) has.
  await handoff(env, `oauth:ticket.${ticket}`).startFlow(`ticket.${ticket}`, { provider: "drive", userId, nonce: "", codeVerifier: "", sessionId });
  const url = `${env.PUBLIC_BASE_URL.replace(/\/+$/, "")}/connectors/gdrive/oauth/start?${new URLSearchParams({ ticket }).toString()}`;
  return Response.json({ url }, { headers: { "Cache-Control": "no-store" } });
}

/**
 * GET /oauth/start?ticket=…: to Google's consent screen, for the Drive of whoever asked for the
 * ticket. The ticket works once. (?token=…&session_id=…, the caller's own access token in the
 * URL, is the old apps' way in, until the cutover.)
 */
async function start(request: Request, url: URL, env: Env): Promise<Response> {
  const { id } = credentials(env);
  let userId: string;
  let sessionId: string;
  const ticket = url.searchParams.get("ticket");
  if (ticket !== null) {
    const asked = /^[A-Za-z0-9_-]{43}$/.test(ticket) ? await handoff(env, `oauth:ticket.${ticket}`).takeFlow(`ticket.${ticket}`) : null;
    if (asked?.provider !== "drive" || asked.userId === undefined) throw new Refused(400, "This link has expired or was already used. Start again.");
    userId = asked.userId;
    sessionId = asked.sessionId ?? "";
  } else {
    sessionId = url.searchParams.get("session_id") ?? "";
    if (sessionId !== "" && !SESSION_ID.test(sessionId)) return unprocessable(["query", "session_id"], "String should match pattern", "string_pattern_mismatch");
    // The gateway verified the token in the query; it named the caller only if there was one.
    userId = request.headers.get("X-Swarm-User") ?? "";
  }
  if (!UUID.test(userId)) throw new Refused(401, "Invalid Swarm token");
  const row = await accountById(env.DIRECTORY, userId);
  if (row === null) throw new Refused(401, "Invalid Swarm token");
  const profile = await accountOf(env, row).profile(userId);
  const state = random();
  const codeVerifier = random();
  await handoff(env, `oauth:${state}`).startFlow(state, { provider: "drive", userId, nonce: random(), codeVerifier, sessionId: sessionId || null });
  const params = new URLSearchParams({
    response_type: "code", client_id: id, redirect_uri: `${env.PUBLIC_BASE_URL.replace(/\/+$/, "")}${CALLBACK}`, scope: SCOPES,
    state, code_challenge: await s256(codeVerifier), code_challenge_method: "S256", access_type: "offline", prompt: "consent",
  });
  if (profile?.provider === "google") params.set("login_hint", profile.email);
  return new Response(null, {
    status: 302,
    headers: { Location: `${AUTHORIZE}?${params.toString()}`, "Set-Cookie": `${STATE_COOKIE}=${state}; Path=/connectors; Max-Age=300; HttpOnly; Secure; SameSite=Lax` },
  });
}

function cookie(request: Request, name: string): string | null {
  for (const part of (request.headers.get("Cookie") ?? "").split(";")) {
    const [k, ...v] = part.trim().split("=");
    if (k === name) return v.join("=");
  }
  return null;
}

/** GET /oauth/callback: the code for Google's tokens, the refresh token sealed in the account. */
async function callback(request: Request, url: URL, env: Env): Promise<Response> {
  const { id, secret } = credentials(env);
  const state = url.searchParams.get("state") ?? "";
  const flow = state !== "" && cookie(request, STATE_COOKIE) === state ? await handoff(env, `oauth:${state}`).takeFlow(state) : null;
  if (flow?.provider !== "drive" || flow.userId === undefined) throw new Refused(400, CANCELLED);
  const sessionId = flow.sessionId;
  const fail = async (status: number, text: string, kind: string) => {
    if (sessionId !== null) await handoff(env, `drive:${sessionId}`).driveDone(sessionId, { status: "error", detail: kind });
    return detail(status, text);
  };
  const code = url.searchParams.get("code");
  if (code === null) return fail(400, CANCELLED, "cancelled");
  let grant: { id_token?: string; refresh_token?: string };
  try {
    const r = await fetch(TOKEN, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({
        grant_type: "authorization_code", code, redirect_uri: `${env.PUBLIC_BASE_URL.replace(/\/+$/, "")}${CALLBACK}`,
        client_id: id, client_secret: secret, code_verifier: flow.codeVerifier,
      }),
    });
    if (r.status >= 500) return await fail(502, UNREACHABLE, "cancelled");
    if (!r.ok) return await fail(400, CANCELLED, "cancelled");
    grant = await r.json();
  } catch {
    return fail(502, UNREACHABLE, "cancelled");
  }
  const claims = claimsOf(grant.id_token);
  if (claims === null || claims["aud"] !== id) return fail(400, CANCELLED, "cancelled");
  const googleEmail = typeof claims["email"] === "string" ? normalizeEmail(claims["email"]) : "";
  const refreshToken = grant.refresh_token ?? "";
  if (refreshToken === "") throw new Refused(400, "No refresh token returned — re-authorize with prompt=consent");
  const row = await accountById(env.DIRECTORY, flow.userId);
  if (row === null) throw new Refused(404, "Account not found");

  // One Google account, one Swarm account: someone else's link stands, and this grant is given back.
  const bidx = await emailIndex(env, googleEmail);
  const owner = await env.DIRECTORY.prepare("SELECT user_id FROM drive_links WHERE google_bidx = ?").bind(bidx).first<{ user_id: string }>();
  if (owner !== null && owner.user_id !== row.user_id) {
    await revoke(refreshToken);
    if (sessionId !== null) await handoff(env, `drive:${sessionId}`).driveDone(sessionId, { status: "error", detail: "already_linked" });
    return html(PAGE("Google Drive Already Connected", "⚠", "Already connected elsewhere", "This Google Drive account is already connected to a different Swarm account.", 4000));
  }
  const tokenId = crypto.randomUUID();
  await accountOf(env, row).setDriveLink(row.user_id, { tokenId, refreshToken, googleEmail });
  await env.DIRECTORY.batch([
    env.DIRECTORY.prepare("DELETE FROM drive_links WHERE user_id = ?").bind(row.user_id),
    env.DIRECTORY.prepare("INSERT INTO drive_links (google_bidx, user_id, created_at) VALUES (?, ?, ?)").bind(bidx, row.user_id, Date.now()),
  ]);
  if (sessionId !== null) await handoff(env, `drive:${sessionId}`).driveDone(sessionId, { token_id: tokenId, google_email: googleEmail });
  log("drive_linked", {});
  return html(PAGE("Google Drive Connected", "✓", "Google Drive connected", "You can close this window and return to Swarm.", 2000));
}

function claimsOf(token: unknown): Record<string, unknown> | null {
  if (typeof token !== "string") return null;
  const payload = token.split(".")[1];
  if (payload === undefined) return null;
  try {
    const text = atob(payload.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(payload.length / 4) * 4, "="));
    const parsed: unknown = JSON.parse(new TextDecoder().decode(Uint8Array.from(text, (c) => c.charCodeAt(0))));
    return typeof parsed === "object" && parsed !== null ? parsed as Record<string, unknown> : null;
  } catch {
    return null;
  }
}

/** GET /oauth/status?session_id=…: how a desktop Drive link ended, once; pending until then. */
async function status(url: URL, env: Env): Promise<Response> {
  const sessionId = url.searchParams.get("session_id");
  if (sessionId === null) return unprocessable(["query", "session_id"], "Field required", "missing");
  if (!SESSION_ID.test(sessionId)) return unprocessable(["query", "session_id"], "String should match pattern", "string_pattern_mismatch");
  // An RPC result is wrapped, which hides its null from TypeScript.
  const result = await handoff(env, `drive:${sessionId}`).takeDriveResult(sessionId) as unknown as Record<string, unknown> | null;
  return Response.json(result === null ? { status: "pending" } : { status: "complete", ...result });
}

/** GET /oauth/me: the caller's connected Google account, if any. */
async function me(request: Request, env: Env): Promise<Response> {
  let row: AccountRow;
  try {
    ({ row } = await personOf(request, env));
  } catch (err) {
    if (err instanceof Refused && err.status === 404) return Response.json({ connected: false });
    throw err;
  }
  const link = await accountOf(env, row).driveLink(row.user_id);
  if (link === null) return Response.json({ connected: false });
  return Response.json({ connected: true, google_email: link.googleEmail, token_id: link.tokenId });
}

/** DELETE /oauth/{token_id}: revoke the link at Google and forget it, with the files it synced. */
async function unlink(request: Request, env: Env, tokenId: string): Promise<Response> {
  const { row, orgId } = await personOf(request, env);
  const dropped = await accountOf(env, row).dropDriveLink(row.user_id, tokenId);
  if (dropped === null) throw new Refused(404, "Token not found");
  await revoke(dropped.refreshToken);
  await env.DIRECTORY.prepare("DELETE FROM drive_links WHERE user_id = ?").bind(row.user_id).run();
  if (orgId !== null) await userDO(env, orgId, row.user_id).removeDriveFiles(orgId, row.user_id);
  return new Response(null, { status: 204 });
}

/** GET /oauth/files: the caller's My Drive, every page. */
async function list(request: Request, env: Env): Promise<Response> {
  const { row } = await personOf(request, env);
  const access = await accessToken(env, row);
  const files: Record<string, unknown>[] = [];
  let pageToken: string | null = null;
  do {
    const params = new URLSearchParams({ q: "trashed=false", fields: "nextPageToken, files(id, name, mimeType, modifiedTime, parents)", pageSize: "200" });
    if (pageToken !== null) params.set("pageToken", pageToken);
    const r = await fetch(`${DRIVE}?${params.toString()}`, { headers: { Authorization: `Bearer ${access}` } });
    if (!r.ok) {
      log("drive_list_failed", { status: r.status });
      throw new Refused(502, "Drive API error");
    }
    const page = await r.json<{ files?: Record<string, unknown>[]; nextPageToken?: string }>();
    files.push(...(page.files ?? []));
    pageToken = page.nextPageToken ?? null;
  } while (pageToken !== null);
  return Response.json(files.map((f) => ({ id: f["id"], name: f["name"], mimeType: f["mimeType"], modifiedTime: f["modifiedTime"], parents: f["parents"] ?? [] })));
}

/** POST /oauth/add {file_ids}: register files for the caller's node to sync. */
async function add(request: Request, env: Env): Promise<Response> {
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const ids = body["file_ids"];
  if (ids === undefined) return unprocessable(["body", "file_ids"], "Field required", "missing");
  if (!Array.isArray(ids) || ids.some((i) => typeof i !== "string")) return unprocessable(["body", "file_ids"], "Input should be a valid list", "list_type");
  const { row, orgId } = await personOf(request, env);
  const org = workspace(orgId);
  const access = await accessToken(env, row);
  let added = 0;
  for (const id of ids as string[]) {
    const meta = await metadata(access, id);
    await userDO(env, org, row.user_id).putDriveFile(org, row.user_id, { id, ...meta });
    added += 1;
  }
  return Response.json({ added }, { status: 201 });
}

/** DELETE /oauth/files/{file_id}: stop syncing one. */
async function removeFile(request: Request, env: Env, fileId: string): Promise<Response> {
  const { row, orgId } = await personOf(request, env);
  const org = workspace(orgId);
  await userDO(env, org, row.user_id).removeDriveFiles(org, row.user_id, fileId);
  return new Response(null, { status: 204 });
}

/** GET /oauth/synced: the files registered for sync (the node asks, and the app); names Drive gave none are filled in. */
async function synced(request: Request, env: Env): Promise<Response> {
  let person;
  try {
    person = await personOf(request, env);
  } catch (err) {
    if (err instanceof Refused && err.status === 404) return Response.json([]);
    throw err;
  }
  const org = workspace(person.orgId);
  const user = userDO(env, org, person.row.user_id);
  let files = await user.driveFiles(org, person.row.user_id);
  if (files.some((f) => f.name === null)) {
    try {
      const access = await accessToken(env, person.row);
      for (const f of files.filter((x) => x.name === null)) {
        const meta = await metadata(access, f.id);
        if (meta.name !== null) await user.putDriveFile(org, person.row.user_id, { id: f.id, ...meta });
      }
      files = await user.driveFiles(org, person.row.user_id);
    } catch {
      // A backfill that fails leaves the names empty, as the server's did.
    }
  }
  return Response.json(files.map((f) => ({ id: f.id, name: f.name, mimeType: f.mimeType })));
}

/** GET /oauth/files/{file_id}/export: the file's content, for the node, streamed from Google. */
async function exportFile(request: Request, env: Env, fileId: string): Promise<Response> {
  const { row, orgId } = await personOf(request, env);
  const link = await accountOf(env, row).driveLink(row.user_id);
  if (link === null) throw new Refused(404, "No Google Drive connection found");
  const org = workspace(orgId);
  const mime = (await userDO(env, org, row.user_id).driveFileType(org, row.user_id, fileId)) ?? "application/octet-stream";
  const access = await accessToken(env, row);
  const native = EXPORT_MIME[mime];
  const source = native === undefined
    ? `${DRIVE}/${encodeURIComponent(fileId)}?alt=media`
    : `${DRIVE}/${encodeURIComponent(fileId)}/export?${new URLSearchParams({ mimeType: native }).toString()}`;
  const r = await fetch(source, { headers: { Authorization: `Bearer ${access}` } });
  if (!r.ok || r.body === null) throw new Refused(502, "Drive export failed");
  return new Response(r.body, {
    headers: { "Content-Type": native ?? "application/octet-stream", "Content-Disposition": `attachment; filename="${fileId.replace(/["\\\r\n]/g, "")}"` },
  });
}
