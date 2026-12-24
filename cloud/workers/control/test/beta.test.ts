// The closed beta (ALLOWED_EMAILS): only listed people may have or use an account. Off when
// the secret is unset or empty. Addresses here are fake.

import { env, exports } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BETA_CLOSED, betaAllows } from "../src/accounts/beta.ts";
import { STATE_COOKIE } from "../src/accounts/oauth.ts";
import { accountByIndex, emailIndex } from "../src/directory.ts";
import type { Mail } from "../src/mail.ts";
import { forgetSigner } from "../src/tokens.ts";

type Json = Record<string, unknown>;
const mutable = env as { ALLOWED_EMAILS?: string };
const REFUSED = { status: 403, json: { detail: BETA_CLOSED, code: "beta_closed" } };
const WEBSITE = "http://127.0.0.1:3000";

let mails: Mail[] = [];
beforeEach(() => {
  mails = [];
  vi.spyOn(env.EMAIL, "send").mockImplementation((m: unknown) => {
    mails.push(m as Mail);
    return Promise.resolve({} as QueueSendResponse);
  });
});
afterEach(() => {
  delete mutable.ALLOWED_EMAILS;
  vi.restoreAllMocks();
  forgetSigner();
});

const tag = () => crypto.randomUUID().slice(0, 8);
const listed = () => `a-${tag()}@allowed.example`;
const outsider = () => `x-${tag()}@other.example`;
/** The gate on: one domain, plus `extra`. */
const gate = (extra = "") => { mutable.ALLOWED_EMAILS = `@allowed.example ${extra}`; };

async function http(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<{ status: number; json: Json; response: Response }> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers }, redirect: "manual" };
  if (body !== undefined) init.body = JSON.stringify(body);
  const response = await exports.default.fetch(`https://control.internal${path}`, init);
  const text = await response.clone().text();
  return { status: response.status, json: text === "" ? {} : JSON.parse(text) as Json, response };
}
const post = async (path: string, body: unknown, headers: Record<string, string> = {}) => {
  const { status, json } = await http("POST", path, body, headers);
  return { status, json };
};

const hasAccount = async (email: string) => (await accountByIndex(env.DIRECTORY, await emailIndex(env, email))) !== null;

/** A workspace with a listed owner, seated as Provision seats them; `as`: the owner's headers. */
async function workspace() {
  const orgId = crypto.randomUUID();
  const owner = listed();
  expect((await post("/auth/register", { email: owner, password: "correct horse" })).status).toBe(200);
  const ownerId = (await accountByIndex(env.DIRECTORY, await emailIndex(env, owner)))?.user_id ?? "";
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "Acme", ownerUserId: ownerId });
  await env.DIRECTORY.prepare("INSERT INTO org_index (org_id, flags, owner_user_id, plan) VALUES (?, '{\"org\":\"orgdo\"}', ?, 'starter')").bind(orgId, ownerId).run();
  await env.DIRECTORY.prepare("UPDATE account_index SET org_id = ? WHERE user_id = ?").bind(orgId, ownerId).run();
  expect((await org.people(orgId, { userId: ownerId, email: owner }, { op: "add", person: { userId: ownerId, email: owner, role: "admin", clearance: "ZZ", activated: true } })).status).toBe(200);
  return { orgId, as: { "X-Swarm-User": ownerId, "X-Swarm-Org": orgId, "X-Swarm-Email": owner, "X-Swarm-Epoch": "0" } };
}

describe("betaAllows", () => {
  it("is open while the list is unset or empty", () => {
    expect(betaAllows({}, "anyone@x.example")).toBe(true);
    expect(betaAllows({ ALLOWED_EMAILS: "" }, "anyone@x.example")).toBe(true);
    expect(betaAllows({ ALLOWED_EMAILS: " ,\n " }, "anyone@x.example")).toBe(true);
  });

  it("takes exact addresses and @domains, any case, separated by commas, spaces or newlines", () => {
    const e = { ALLOWED_EMAILS: " A@Allowed.Example,\nb@two.example  @Team.Example\n\tc@three.example," };
    for (const ok of ["a@allowed.example", " A@ALLOWED.example ", "b@two.example", "anyone@team.example", "C@Three.Example"]) {
      expect(betaAllows(e, ok)).toBe(true);
    }
    for (const no of ["z@allowed.example", "b@two.example.org", "x@sub.team.example", "team.example", "", "@team.example"]) {
      expect(betaAllows(e, no)).toBe(false);
    }
  });
});

describe("with the gate off", () => {
  it("anyone registers and signs in, as before", async () => {
    const email = outsider();
    expect((await post("/auth/register", { email, password: "correct horse" })).status).toBe(200);
    expect((await post("/auth/login", { email, password: "correct horse" })).status).toBe(200);
  });
});

describe("with the gate on", () => {
  it("lets a listed email register, sign in and refresh, in any case", async () => {
    const email = listed();
    gate();
    const reg = await post("/auth/register", { email: email.toUpperCase(), password: "correct horse" });
    expect(reg.status).toBe(200);
    expect((await post("/auth/login", { email, password: "correct horse" })).status).toBe(200);
    expect((await post("/auth/refresh", { refresh_token: reg.json["refresh_token"] })).status).toBe(200);
  });

  it("lets an exact address in from another domain", async () => {
    const email = `solo-${tag()}@elsewhere.example`;
    gate(`\n${email.toUpperCase()},`);
    expect((await post("/auth/register", { email, password: "correct horse" })).status).toBe(200);
  });

  it("refuses an outsider's register, login and checkout before any account exists", async () => {
    gate();
    const email = outsider();
    expect(await post("/auth/register", { email, password: "correct horse" })).toEqual(REFUSED);
    expect(await post("/auth/login", { email, password: "whatever pass" })).toEqual(REFUSED);
    expect(await post("/billing/checkout", { email, password: "correct horse", plan: "starter" })).toEqual(REFUSED);
    expect(await hasAccount(email)).toBe(false);
    expect(mails).toHaveLength(0);
  });

  it("refuses an existing account taken off the list: login, checkout and refresh (the cookie goes too)", async () => {
    const email = outsider();
    const reg = await post("/auth/register", { email, password: "correct horse" });
    expect(reg.status).toBe(200);
    gate();
    expect(await post("/auth/login", { email, password: "correct horse" })).toEqual(REFUSED);
    expect(await post("/billing/checkout", { email, password: "correct horse", plan: "starter" })).toEqual(REFUSED);
    expect(await post("/auth/refresh", { refresh_token: reg.json["refresh_token"] })).toEqual(REFUSED);

    // The website's session: refused, and its cookie cleared.
    delete mutable.ALLOWED_EMAILS;
    const web = { "X-Swarm-Client": "web", Origin: WEBSITE };
    const signIn = await http("POST", "/auth/login", { email, password: "correct horse" }, web);
    const cookie = signIn.response.headers.getSetCookie().find((c) => c.startsWith("__Secure-swarm_refresh="))?.split(";")[0] ?? "";
    expect(cookie).not.toBe("");
    gate();
    const r = await http("POST", "/auth/refresh", undefined, { ...web, Cookie: cookie });
    expect({ status: r.status, json: r.json }).toEqual(REFUSED);
    expect(r.response.headers.getSetCookie().some((c) => c.startsWith("__Secure-swarm_refresh=;") && c.includes("Max-Age=0"))).toBe(true);
  });

  it("keeps the reset request generic, mails only listed accounts, and refuses an outsider's set-password", async () => {
    const inside = listed();
    const out = outsider();
    await post("/auth/register", { email: inside, password: "correct horse" });
    await post("/auth/register", { email: out, password: "correct horse" });
    // A code issued before the gate went on.
    await post("/auth/request-otp", { email: out });
    const earlier = mails.at(-1);
    if (earlier?.kind !== "otp") throw new Error("no otp mailed");
    mails = [];
    gate();
    const a = await post("/auth/request-otp", { email: inside });
    const b = await post("/auth/request-otp", { email: out });
    const c = await post("/auth/request-otp", { email: outsider() });
    expect(a).toEqual(b);
    expect(b).toEqual(c);
    expect(mails.map((m) => m.to)).toEqual([inside]);
    // A wrong code answers as before: the list is not shown to someone without the code.
    const wrong = earlier.otp === "000000" ? "000001" : "000000";
    expect(await post("/auth/set-password", { email: out, otp: wrong, new_password: "brand new pass" })).toEqual({ status: 400, json: { detail: "Invalid OTP" } });
    expect(await post("/auth/set-password", { email: out, otp: earlier.otp, new_password: "brand new pass" })).toEqual(REFUSED);
  });

  it("refuses an outsider's invite (unspent) and sends no new link for it, with the generic answer", async () => {
    const { as } = await workspace();

    const invitee = outsider();
    const teammate = listed();
    for (const email of [invitee, teammate]) {
      expect((await post("/relay/workspace-users/add", { email, role: "user", clearance: "C" }, as)).status).toBe(200);
    }
    const tokenOf = (email: string) => {
      const m = mails.filter((x) => x.kind === "invite" && x.to === email).at(-1);
      if (m?.kind !== "invite") throw new Error("no invite mailed");
      return new URL(m.joinUrl).searchParams.get("token") ?? "";
    };
    const token = tokenOf(invitee);
    gate();
    mails = [];
    expect(await post("/auth/accept-invite", { token, password: "correct horse" })).toEqual(REFUSED);
    const generic = await post("/auth/resend-invite", { email: invitee });
    expect(generic).toEqual(await post("/auth/resend-invite", { email: teammate }));
    expect(mails.map((m) => m.to)).toEqual([teammate]);
    expect((await post("/auth/accept-invite", { token: tokenOf(teammate), password: "correct horse" })).status).toBe(200);
    // Once the gate lifts, the outsider's invite still works: it was never spent.
    delete mutable.ALLOWED_EMAILS;
    expect((await post("/auth/accept-invite", { token, password: "correct horse" })).status).toBe(200);
  });
});

describe("an admin with the gate on", () => {
  const add = (as: Record<string, string>, email: string) => post("/relay/workspace-users/add", { email, role: "user", clearance: "C" }, as);

  it("can't add, invite or mail an outsider: no account, no invite, no mail", async () => {
    const { as } = await workspace();
    gate();
    mails = [];
    const email = outsider();
    expect(await add(as, email.toUpperCase())).toEqual(REFUSED);
    expect(await hasAccount(email)).toBe(false);
    expect(mails).toHaveLength(0);
  });

  it("adds a listed person as before", async () => {
    const { as } = await workspace();
    gate();
    mails = [];
    const email = listed();
    const added = await add(as, email);
    expect(added.status).toBe(200);
    expect(added.json).toMatchObject({ success: true, email });
    expect(await hasAccount(email)).toBe(true);
    expect(mails.map((m) => [m.kind, m.to])).toEqual([["invite", email]]);
  });

  it("mints and mails no new link for a pending outsider, nor adds them to a team", async () => {
    const { as } = await workspace();
    const email = outsider();
    expect((await add(as, email)).status).toBe(200);
    const team = (await post("/relay/teams", { name: "Engineering" }, as)).json;
    gate();
    mails = [];
    expect(await post("/relay/workspace-users/invite-link", { email }, as)).toEqual(REFUSED);
    expect(await post("/relay/workspace-users/resend-invite", { email }, as)).toEqual(REFUSED);
    expect(await post(`/relay/teams/${String(team["id"])}/members`, { email }, as)).toEqual(REFUSED);
    expect(mails).toHaveLength(0);
    // The gate off: as before.
    delete mutable.ALLOWED_EMAILS;
    expect((await post("/relay/workspace-users/invite-link", { email }, as)).status).toBe(200);
  });

  it("puts a listed member in a team, mailing them", async () => {
    const { as } = await workspace();
    gate();
    const email = listed();
    expect((await add(as, email)).status).toBe(200);
    const team = (await post("/relay/teams", { name: "Engineering" }, as)).json;
    mails = [];
    expect((await post(`/relay/teams/${String(team["id"])}/members`, { email }, as)).status).toBe(200);
    expect(mails.map((m) => [m.kind, m.to])).toEqual([["team_invite", email]]);
  });
});

describe("Google sign-in with the gate on", () => {
  const b64url = (text: string) => btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const idToken = (claims: Json) => `${b64url('{"alg":"RS256"}')}.${b64url(JSON.stringify(claims))}.sig`;

  async function signIn(email: string, query = "") {
    const start = await exports.default.fetch(`https://control.internal/auth/google${query}`, { redirect: "manual" });
    const to = new URL(start.headers.get("Location") ?? "");
    const state = to.searchParams.get("state") ?? "";
    const nonce = to.searchParams.get("nonce") ?? "";
    vi.spyOn(globalThis, "fetch").mockImplementation(() => Promise.resolve(Response.json({
      id_token: idToken({ iss: "https://accounts.google.com", aud: "google-client", nonce, exp: Math.floor(Date.now() / 1000) + 300, sub: "g-1", email, email_verified: true }),
    })));
    return exports.default.fetch(`https://control.internal/auth/google/callback?state=${state}&code=abc`, {
      headers: { Cookie: `${STATE_COOKIE}=${state}` }, redirect: "manual",
    });
  }

  it("sends an outsider back to sign-in with beta_closed, no token and no account", async () => {
    gate();
    const email = outsider();
    const r = await signIn(email.toUpperCase());
    expect(r.status).toBe(302);
    expect(r.headers.get("Location")).toBe(`${WEBSITE}/sign-in?error=beta_closed`);
    expect(r.headers.getSetCookie().some((c) => c.includes("swarm_refresh"))).toBe(false);
    expect(await hasAccount(email)).toBe(false);
  });

  it("reports an outsider's desktop sign-in as a failure for the app", async () => {
    gate();
    const email = outsider();
    const sessionId = crypto.randomUUID();
    const r = await signIn(email, `?session_id=${sessionId}`);
    expect(r.headers.get("Location")).toBe(`${WEBSITE}/signed-in?app=desktop&error=beta_closed`);
    expect(await (await exports.default.fetch(`https://control.internal/auth/oauth/status?session_id=${sessionId}`)).json())
      .toEqual({ token: null, refresh_token: null, account_restored: false, error: BETA_CLOSED });
    expect(await hasAccount(email)).toBe(false);
  });

  it("signs a listed person in", async () => {
    gate();
    const r = await signIn(listed());
    expect(r.headers.get("Location")).toBe(`${WEBSITE}/signed-in`);
  });
});
