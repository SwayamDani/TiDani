// A node's own HTTP calls, and its registration (implementation plan P7, §7): what
// server/src/routers/aligner.py and the node half of routers/classification.py served.
//
// Registration is a person's call (their access token, verified by the gateway, names them
// in X-Swarm-*). Everything else is the node's: the gateway has peeked the org and node ids in
// its token (a connect token for the API audience, signed by its device key) and names its
// NodeDO by them; NodeDO verifies the token itself, once. The node's bearer token is gone.

import { isOrgDONodeRoute, SOCKET_REFUSED } from "@swarm/contracts";
import { importPublicKey } from "@swarm/crypto";
import { parseNodeRules } from "./admin/routes.ts";
import { detail, dictBody, UUID } from "./accounts/common.ts";
import { stale } from "./accounts/common.ts";
import { workspaceLimits } from "./accounts/plan-limits.ts";
import { log } from "./log.ts";
import { refusedSocket } from "./socket-refusal.ts";

export function isRegisterRoute(method: string, path: string): boolean {
  return method === "POST" && path === "/aligner/register";
}

/** The routes a node calls with its own token. */
export function isNodeApiRoute(method: string, path: string): boolean {
  return (method === "POST" && path === "/aligner/verify") || isOrgDONodeRoute(method, path);
}

/** POST /aligner/register: the caller's node, with its device key. */
export async function register(request: Request, env: Env): Promise<Response> {
  const userId = request.headers.get("X-Swarm-User") ?? "";
  const email = request.headers.get("X-Swarm-Email") ?? "";
  const orgId = (request.headers.get("X-Swarm-Org") ?? "").toLowerCase();
  if (!UUID.test(userId)) return detail(401, "Not authenticated");
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const name = body["node_name"] ?? "";
  const key = body["device_public_key"] ?? null;
  if (typeof name !== "string") return Response.json({ detail: [{ loc: ["body", "node_name"], msg: "Input should be a valid string", type: "string_type" }] }, { status: 422 });
  if (key !== null && typeof key !== "string") return Response.json({ detail: [{ loc: ["body", "device_public_key"], msg: "Input should be a valid string", type: "string_type" }] }, { status: 422 });
  if (key !== null) {
    try {
      if (key.length !== 43) throw new Error("length");
      await importPublicKey(key);
    } catch {
      return detail(422, "device_public_key is not an Ed25519 public key");
    }
  }
  if (!UUID.test(orgId)) return detail(403, "Not authorised for any swarm");
  // The plan's limits on computers, which OrgDO checks as it writes the node.
  const limits = await workspaceLimits(env, orgId);
  const result = await env.ORG.getByName(`org:${orgId}`).registerNode(orgId, { userId, email }, { nodeName: name, devicePublicKey: key }, limits);
  return new Response(result.json, { status: result.status, headers: { "Content-Type": "application/json" } });
}

export function isEnrollKeyRoute(method: string, path: string): boolean {
  return method === "POST" && path === "/relay/server-nodes/enroll-key";
}

export function isEnrollRoute(method: string, path: string): boolean {
  return method === "POST" && path === "/aligner/enroll";
}

/** POST /relay/server-nodes/enroll-key: an admin's single-use key (24 hours) to enroll a server. */
export async function enrollKey(request: Request, env: Env): Promise<Response> {
  const userId = request.headers.get("X-Swarm-User") ?? "";
  const email = request.headers.get("X-Swarm-Email") ?? "";
  const orgId = (request.headers.get("X-Swarm-Org") ?? "").toLowerCase();
  if (!UUID.test(userId)) return detail(401, "Not authenticated");
  const refused = await stale(request, env);
  if (refused !== null) return refused;
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  if (!UUID.test(orgId)) return detail(404, "No workspace for this account");
  const limit = (await workspaceLimits(env, orgId)).servers;
  const result = await env.ORG.getByName(`org:${orgId}`).createServerKey(orgId, { userId, email }, limit);
  return new Response(result.json, { status: result.status, headers: { "Content-Type": "application/json" } });
}

/** Every key that is not good is this one answer, so a guess learns nothing. */
const BAD_KEY = (): Response => detail(403, "This enrollment key is not valid. Ask an admin for a new one.");

/**
 * POST /aligner/enroll: a server joins with an enrollment key, no sign-in (the gateway rate-limits
 * it by address). The key names its workspace: `<org id>.<secret>`.
 */
export async function enroll(request: Request, env: Env): Promise<Response> {
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const { key, node_name: name = "", device_public_key: deviceKey } = body;
  if (typeof key !== "string") return Response.json({ detail: [{ loc: ["body", "key"], msg: "Input should be a valid string", type: "string_type" }] }, { status: 422 });
  if (typeof name !== "string") return Response.json({ detail: [{ loc: ["body", "node_name"], msg: "Input should be a valid string", type: "string_type" }] }, { status: 422 });
  if (typeof deviceKey !== "string") return Response.json({ detail: [{ loc: ["body", "device_public_key"], msg: "Input should be a valid string", type: "string_type" }] }, { status: 422 });
  try {
    if (deviceKey.length !== 43) throw new Error("length");
    await importPublicKey(deviceKey);
  } catch {
    return detail(422, "device_public_key is not an Ed25519 public key");
  }
  const dot = key.indexOf(".");
  const orgId = dot < 0 ? "" : key.slice(0, dot).toLowerCase();
  const secret = dot < 0 ? "" : key.slice(dot + 1);
  if (!UUID.test(orgId) || secret.length < 32 || secret.length > 128) return BAD_KEY();
  // Only a workspace that exists gets an object made for it.
  const known = await env.DIRECTORY.prepare("SELECT 1 AS one FROM org_index WHERE org_id = ? AND status = 'active'").bind(orgId).first();
  if (known === null) return BAD_KEY();
  const limits = await workspaceLimits(env, orgId);
  const result = await env.ORG.getByName(`org:${orgId}`).enrollServer(orgId, { secret, nodeName: name, devicePublicKey: deviceKey }, limits);
  return new Response(result.json, { status: result.status, headers: { "Content-Type": "application/json" } });
}

/** A node's call: its token verified by its NodeDO, then served as the node it names. */
export async function nodeApi(request: Request, env: Env): Promise<Response> {
  const url = new URL(request.url);
  const orgId = request.headers.get("X-Swarm-Org") ?? "";
  const nodeId = request.headers.get("X-Swarm-Node") ?? "";
  const authorization = request.headers.get("Authorization") ?? "";
  const token = authorization.startsWith("Bearer ") ? authorization.slice("Bearer ".length) : "";
  const verify = url.pathname === "/aligner/verify";
  const refuse = (status: number, body?: unknown): Response =>
    verify ? Response.json({ valid: false }) : body !== undefined ? Response.json(body, { status }) : detail(status, "Node token required");
  if (!UUID.test(orgId) || !UUID.test(nodeId) || token === "") return refuse(403);
  // An RPC result is wrapped (Disposable), which keeps TypeScript from narrowing its union.
  const checked = await env.NODE.getByName(`node:${orgId}:${nodeId}`).verifyApi(orgId, nodeId, token) as unknown as
    { ok: true; nodeName: string } | { ok: false; status: number; body?: unknown };
  if (!checked.ok) {
    log("node_api_refused", { status: checked.status });
    return refuse(checked.status, checked.body);
  }
  if (verify) {
    // The app's check on boot: the node it registered is still this workspace's.
    const body = await dictBody(request);
    const claimed = body instanceof Response ? null : body["orchestrator_id"];
    if (typeof claimed !== "string" || claimed.toLowerCase() !== orgId) return Response.json({ valid: false });
    return Response.json({ valid: true, node_id: nodeId, node_name: checked.nodeName });
  }
  // Its rules: as P4.8 served them, now by the name its verified registration has.
  const headers = new Headers(request.headers);
  headers.set("X-Swarm-Node-Name", checked.nodeName);
  const parsed = await parseNodeRules(new Request(request.url, { method: request.method, headers, body: request.body }));
  if (parsed instanceof Response) return parsed;
  const result = await env.ORG.getByName(`org:${parsed.orgId}`).nodeRules(parsed.orgId, parsed.nodeName, parsed.op);
  return new Response(result.status === 204 ? null : result.json, { status: result.status, headers: { "Content-Type": "application/json" } });
}

const NODE_LOGS = /^\/relay\/nodes\/([^/]+)\/logs$/;

/** WS /relay/nodes/{node}/logs: an admin's browser tailing a node's log, as the gateway forwards it. */
export function isNodeLogsRoute(request: Request, path: string): boolean {
  return request.headers.get("Upgrade")?.toLowerCase() === "websocket" && NODE_LOGS.test(path);
}

export async function nodeLogs(request: Request, env: Env): Promise<Response> {
  const caller = { userId: request.headers.get("X-Swarm-User") ?? "", email: request.headers.get("X-Swarm-Email") ?? "" };
  const orgId = (request.headers.get("X-Swarm-Org") ?? "").toLowerCase();
  let nodeName = "";
  try {
    nodeName = decodeURIComponent(NODE_LOGS.exec(new URL(request.url).pathname)?.[1] ?? "");
  } catch {
    // a malformed name is a node that doesn't exist
  }
  // Refused with its reason as a close code the browser can read; the reason goes to the log too.
  const refuse = (code: number, reason: string): Response => {
    log("node_logs_refused", { reason });
    return refusedSocket(request, code, reason);
  };
  if (!UUID.test(caller.userId)) return refuse(SOCKET_REFUSED.noToken, "Missing token");
  if (!UUID.test(orgId)) return refuse(SOCKET_REFUSED.noWorkspace, "Not a member of any workspace");
  const allowed = await env.ORG.getByName(`org:${orgId}`).watchNode(orgId, caller, nodeName) as unknown as
    { ok: true; nodeId: string } | { ok: false; status: number; detail: string };
  if (!allowed.ok) return refuse(SOCKET_REFUSED.badToken, allowed.detail);
  const headers = new Headers({ Upgrade: "websocket", "X-Swarm-Watch": "1", "X-Swarm-Org": orgId, "X-Swarm-Node": allowed.nodeId });
  const protocol = request.headers.get("Sec-WebSocket-Protocol");
  const response = await env.NODE.getByName(`node:${orgId}:${allowed.nodeId}`).fetch(new Request(request.url, { headers }));
  // The browser offered its token as the subprotocol; the handshake must name it back.
  if (protocol === null || response.webSocket === null) return response;
  return new Response(null, { status: 101, webSocket: response.webSocket, headers: { "Sec-WebSocket-Protocol": protocol.split(",")[0]?.trim() ?? "" } });
}
