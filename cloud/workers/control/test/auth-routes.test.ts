// P7.2: /auth/* on the control Worker, answering as server/src/routers/auth.py did.

import { keysFromJwks, verifyAccessToken } from "@swarm/crypto";
import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { accountByIndex, emailIndex } from "../src/directory.ts";
import type { Mail } from "../src/mail.ts";
import { PLATFORM_NAME } from "../src/platform.ts";
import { forgetSigner } from "../src/tokens.ts";

afterEach(() => {
  vi.restoreAllMocks();
  forgetSigner();
});

type Json = Record<string, unknown>;

async function call(path: string, body?: unknown, headers: Record<string, string> = {}): Promise<{ status: number; json: Json }> {
  const init: RequestInit = { method: "POST", headers: { "Content-Type": "application/json", ...headers } };
  if (body !== undefined) init.body = typeof body === "string" ? body : JSON.stringify(body);
  const response = await exports.default.fetch(`https://control.internal${path}`, init);
  const text = await response.text();
  return { status: response.status, json: text === "" ? {} : JSON.parse(text) as Json };
}

const fresh = () => `p7-${crypto.randomUUID().slice(0, 8)}@example.com`;

async function claimsOf(token: unknown) {
  const jwks = await env.PLATFORM.getByName(PLATFORM_NAME).jwks();
  return verifyAccessToken(String(token), { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
}

/** The caller as the gateway names it, from a token it verified. */
async function as(token: unknown): Promise<Record<string, string>> {
  const c = await claimsOf(token);
  return { "X-Swarm-User": c.sub, "X-Swarm-Org": c.org ?? "", "X-Swarm-Email": c.email, "X-Swarm-Epoch": String(c.epoch) };
}

describe("register and login", () => {
  it("registers, signs in with any case, and issues the server's TokenResponse", async () => {
    const email = fresh();
    const reg = await call("/auth/register", { email: email.toUpperCase(), password: "correct horse" });
    expect(reg.status).toBe(200);
    expect(reg.json).toMatchObject({ subject: email, role: "member", account_restored: false });
    expect(String(reg.json["refresh_token"])).toMatch(/^rt2\./);
    const claims = await claimsOf(reg.json["token"]);
    expect(claims).toMatchObject({ email, role: "member", org: null, jur: "default", epoch: 0 });
    const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
    expect(row?.user_id).toBe(claims.sub);

    const login = await call("/auth/login", { email, password: "correct horse" });
    expect(login.status).toBe(200);
    expect((await claimsOf(login.json["token"])).sub).toBe(claims.sub);
  });

  it("refuses a taken email, and answers an unknown account as a wrong password", async () => {
    const email = fresh();
    await call("/auth/register", { email, password: "correct horse" });
    expect(await call("/auth/register", { email, password: "another one" })).toEqual({ status: 409, json: { detail: "Email already registered" } });
    expect(await call("/auth/login", { email, password: "wrong password" })).toEqual({ status: 401, json: { detail: "Invalid credentials" } });
    expect(await call("/auth/login", { email: fresh(), password: "whatever" })).toEqual({ status: 401, json: { detail: "Invalid credentials" } });
  });

  it("judges bodies as pydantic does", async () => {
    const short = await call("/auth/register", { email: fresh(), password: "short" });
    expect(short.status).toBe(422);
    expect(short.json).toEqual({ detail: [{ loc: ["body", "password"], msg: "String should have at least 8 characters", type: "string_too_short" }] });
    expect((await call("/auth/register", { email: "not an email", password: "long enough" })).json).toMatchObject({ detail: [{ loc: ["body", "email"] }] });
    expect((await call("/auth/login", { email: fresh() })).json).toEqual({ detail: [{ loc: ["body", "password"], msg: "Field required", type: "missing" }] });
    expect((await call("/auth/login", "{not json")).status).toBe(422);
    expect((await call("/auth/login", [1])).status).toBe(422);
    expect((await call("/auth/login", { email: fresh(), password: "x".repeat(129) })).status).toBe(422);
  });

  it("locks an account after too many wrong passwords", async () => {
    const email = fresh();
    await call("/auth/register", { email, password: "correct horse" });
    for (let i = 0; i < 10; i++) await call("/auth/login", { email, password: "wrong password" });
    const locked = await call("/auth/login", { email, password: "correct horse" });
    expect(locked.status).toBe(429);
  });
});

describe("refresh and sign-out", () => {
  it("rotates, refuses the spent token later, and dies with a sign-out", async () => {
    const reg = await call("/auth/register", { email: fresh(), password: "correct horse" });
    const first = reg.json["refresh_token"];
    const next = await call("/auth/refresh", { refresh_token: first });
    expect(next.status).toBe(200);
    expect(next.json["refresh_token"]).not.toBe(first);
    expect((await claimsOf(next.json["token"])).sub).toBe((await claimsOf(reg.json["token"])).sub);

    const out = await call("/auth/sign-out", undefined, await as(next.json["token"]));
    expect(out.status).toBe(204);
    expect(await call("/auth/refresh", { refresh_token: next.json["refresh_token"] })).toEqual({ status: 401, json: { detail: "Invalid refresh token" } });
    // The token from before the sign-out names an old epoch: refused where the epoch is checked.
    expect(await call("/auth/sign-out", undefined, await as(next.json["token"]))).toEqual({ status: 401, json: { detail: "Token has been revoked" } });
  });

  it("refuses garbage and a token of the server's old format", async () => {
    expect((await call("/auth/refresh", { refresh_token: "rt1.x.y" })).status).toBe(401);
    expect((await call("/auth/refresh", { refresh_token: `rt2.${crypto.randomUUID()}.${crypto.randomUUID()}.${"A".repeat(43)}` })).status).toBe(401);
    expect((await call("/auth/sign-out")).status).toBe(401);
  });
});

describe("password reset by OTP", () => {
  it("answers alike for unknown emails, mails the code, and resets with it", async () => {
    const mails: Mail[] = [];
    vi.spyOn(env.EMAIL, "send").mockImplementation((m: unknown) => {
      mails.push(m as Mail);
      return Promise.resolve({} as QueueSendResponse);
    });
    const email = fresh();
    const reg = await call("/auth/register", { email, password: "correct horse" });
    const unknown = await call("/auth/request-otp", { email: fresh() });
    const known = await call("/auth/request-otp", { email });
    expect(known).toEqual(unknown);
    expect(mails).toHaveLength(1);
    const mail = mails[0];
    if (mail?.kind !== "otp") throw new Error("no otp mailed");
    expect(mail.to).toBe(email);

    expect(await call("/auth/set-password", { email, otp: mail.otp === "000000" ? "000001" : "000000", new_password: "brand new pass" }))
      .toEqual({ status: 400, json: { detail: "Invalid OTP" } });
    expect(await call("/auth/set-password", { email, otp: mail.otp, new_password: "short" })).toEqual({ status: 422, json: { detail: "Password too short" } });
    const set = await call("/auth/set-password", { email, otp: mail.otp, new_password: "brand new pass" });
    expect(set.status).toBe(200);
    expect((await claimsOf(set.json["token"])).epoch).toBe(1);
    expect(await call("/auth/set-password", { email, otp: mail.otp, new_password: "brand new pass" })).toEqual({ status: 400, json: { detail: "OTP already used" } });
    // The old session is over; the new password works.
    expect((await call("/auth/refresh", { refresh_token: reg.json["refresh_token"] })).status).toBe(401);
    expect((await call("/auth/login", { email, password: "brand new pass" })).status).toBe(200);
    expect(await call("/auth/set-password", { email: fresh(), otp: "123456", new_password: "brand new pass" })).toEqual({ status: 400, json: { detail: "No OTP found" } });
  });
});
