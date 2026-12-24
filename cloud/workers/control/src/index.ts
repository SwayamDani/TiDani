// The control Worker (RFC 0001 §5.1): Durable Objects behind the gateway, reached only over
// its service binding. It serves a node's socket: the gateway has peeked the ids in the
// node's connect token and names the NodeDO by them. NodeDO then verifies the token itself,
// so naming the wrong object only gets the connect refused. And from P4, an org's grant keys.

import { isUserDORoute, SOCKET_REFUSED } from "@swarm/contracts";
import { guarded } from "@swarm/telemetry";
import { handleBilling, isBillingRoute } from "./accounts/billing.ts";
import { handleDrive, isDriveRoute } from "./accounts/drive.ts";
import { handleOAuth, isOAuthRoute } from "./accounts/oauth.ts";
import { handleInvite, handlePeople, isInviteRoute, isPeopleRoute } from "./accounts/people.ts";
import { handleAccount, isAccountRoute } from "./accounts/routes.ts";
import { stale } from "./accounts/common.ts";
import { betaAllows, betaRefusal } from "./accounts/beta.ts";
import { isAdminRoute, parseAdmin } from "./admin/routes.ts";
import { PLATFORM_NAME } from "./platform.ts";
import { unrouted } from "./unrouted.ts";
import { checkKmsDecrypts } from "./kms-audit.ts";
import { refusedSocket } from "./socket-refusal.ts";
import { enroll, enrollKey, isEnrollKeyRoute, isEnrollRoute, isNodeApiRoute, isNodeLogsRoute, isRegisterRoute, nodeApi, nodeLogs, register } from "./node-api.ts";

export { AccountDO } from "./account.ts";
// P7: the superadmin plane's entrypoint, bound by the admin Worker only.
export { AdminApi } from "./admin-api.ts";
export { HandoffDO } from "./handoff.ts";
export { DeleteAccount, DeleteWorkspace, Reconcile } from "./lifecycle.ts";
export { NodeDO } from "./node.ts";
export { OrgDO } from "./org.ts";
export { PlatformDO } from "./platform.ts";
export { Provision } from "./provision.ts";
export { RouterDO } from "./router.ts";
export { UserDO } from "./user.ts";

/** wrangler.jsonc's second cron. */
const KMS_AUDIT_CRON = "*/10 * * * *";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

const GRANT_KEYS = /^\/\.well-known\/swarm-grant-keys\/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/;

export default guarded("control", {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    // P7.2: sign-up, sign-in, refresh, sign-out and password resets, on the directory and AccountDO.
    if (isAccountRoute(request.method, url.pathname)) return handleAccount(request, env);
    // P7.3: Google sign-in, and the desktop app's poll for it.
    if (isOAuthRoute(request.method, url.pathname)) return handleOAuth(request, env);
    // P7: invite links, and adding, deleting and restoring people across OrgDO, AccountDO and D1.
    if (isInviteRoute(request.method, url.pathname)) return handleInvite(request, env);
    if (isPeopleRoute(request.method, url.pathname)) return (await stale(request, env)) ?? handlePeople(request, env);
    // P7.4: billing and Provision, /auth/me, and deleting one's own account.
    if (isBillingRoute(request.method, url.pathname)) return handleBilling(request, env);
    // P7: Google Drive (Path A): the link in AccountDO, the synced files in UserDO.
    if (isDriveRoute(request.method, url.pathname)) return handleDrive(request, env);
    // P4: an org's grant keys, for the gateway to publish. Only orgs D1 flags get this far.
    // P7: the access tokens' keys, from PlatformDO, for the gateway to verify with and publish.
    if (url.pathname === "/.well-known/swarm-auth-keys" && request.method === "GET") {
      return Response.json(await env.PLATFORM.getByName(PLATFORM_NAME).jwks());
    }
    const keysOf = GRANT_KEYS.exec(url.pathname)?.[1];
    if (keysOf !== undefined && request.method === "GET") {
      try {
        return Response.json(await env.ORG.getByName(`org:${keysOf}`).jwks(keysOf));
      } catch (err) {
        if (err instanceof Error && err.name === "WrongOrgError") return new Response(null, { status: 404 });
        throw err;
      }
    }
    // P4.8: the admin routes of an org on OrgDO, forwarded by the gateway with the caller named.
    if (isAdminRoute(request.method, url.pathname)) {
      const parsed = await parseAdmin(request);
      if (parsed instanceof Response) return parsed;
      // A write needs a token from the account's current epoch; a read does not (RFC 0001 §9.1).
      const refused = request.method === "GET" ? null : await stale(request, env);
      if (refused !== null) return refused;
      // The closed beta: a team's invite mail goes to nobody off the list.
      const invitee = parsed.admin.op === "members.add" ? parsed.admin.body["email"] : undefined;
      if (typeof invitee === "string" && invitee.trim() !== "" && !betaAllows(env, invitee)) return betaRefusal();
      try {
        const result = await env.ORG.getByName(`org:${parsed.orgId}`).admin(parsed.orgId, parsed.caller, parsed.admin);
        return new Response(result.json, { status: result.status, headers: { "Content-Type": "application/json" } });
      } catch (err) {
        if (err instanceof Error && err.message === "not this org") return Response.json({ detail: "No workspace for this account" }, { status: 404 });
        throw err;
      }
    }
    // P7: a node's registration, and its own calls, signed by its device key (node-api.ts).
    if (isRegisterRoute(request.method, url.pathname)) return register(request, env);
    // A server's enrollment: an admin's key, and the server's own call with it (no sign-in).
    if (isEnrollKeyRoute(request.method, url.pathname)) return enrollKey(request, env);
    if (isEnrollRoute(request.method, url.pathname)) return enroll(request, env);
    if (isNodeApiRoute(request.method, url.pathname)) return nodeApi(request, env);
    if (isNodeLogsRoute(request, url.pathname)) return nodeLogs(request, env);
    // P5: a person's question socket and history, on their UserDO, for the caller the gateway named.
    if (isUserDORoute(request.method, url.pathname)) {
      const org = request.headers.get("X-Swarm-Org") ?? "";
      const user = request.headers.get("X-Swarm-User") ?? "";
      // A question socket is refused with its reason, as a close code the browser can read: no
      // token (4001), a revoked one (4003), no workspace (4004). A call gets 401 or 404.
      const socket = request.headers.get("Upgrade")?.toLowerCase() === "websocket";
      if (!UUID.test(user)) {
        return socket ? refusedSocket(request, SOCKET_REFUSED.noToken, "Missing token") : Response.json({ detail: "Authorization header missing" }, { status: 401 });
      }
      if (socket && (await stale(request, env)) !== null) return refusedSocket(request, SOCKET_REFUSED.badToken, "Token has been revoked");
      if (!UUID.test(org)) {
        return socket ? refusedSocket(request, SOCKET_REFUSED.noWorkspace, "No workspace for this account") : Response.json({ detail: "No workspace for this account" }, { status: 404 });
      }
      // The orchestrator is reached per question, so there is no link to report on.
      if (url.pathname === "/relay/health") return Response.json({ connected: true, orchestrator_id: org, plan: "cloud" });
      return env.USER.getByName(`user:${org}:${user}`).fetch(request);
    }
    if (url.pathname !== "/relay/aligner") return unrouted();
    const org = request.headers.get("X-Swarm-Org") ?? "";
    const node = request.headers.get("X-Swarm-Node") ?? "";
    // Canonical ids only: one node, one object.
    if (!UUID.test(org) || !UUID.test(node)) return new Response(null, { status: 403 });
    return env.NODE.getByName(`node:${org}:${node}`).fetch(request);
  },
  /** P7.4: the nightly reconciler (wrangler.jsonc triggers), one instance a night. */
  async scheduled(controller: ScheduledController, env: Env): Promise<void> {
    if (controller.cron === KMS_AUDIT_CRON) {
      await checkKmsDecrypts(env);
      return;
    }
    const day = new Date(controller.scheduledTime).toISOString().slice(0, 10);
    try {
      await env.RECONCILE.create({ id: `reconcile-${day}`, params: {} });
    } catch (err) {
      if (!(err instanceof Error && /already exists/i.test(err.message))) throw err;
    }
  },
} satisfies ExportedHandler<Env>);
