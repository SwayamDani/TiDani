// P7.1–P7.2: PlatformDO's auth keys, tokens signed in control, and AccountDO.

import { keysFromJwks, verifyAccessToken } from "@swarm/crypto";
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it } from "vitest";
import { type AccountDO, LOGIN_WINDOW_MS, MAX_LOGIN_FAILURES, MAX_OTP_ATTEMPTS, OTP_TTL_MS, REUSE_GRACE_MS, refreshTokenAccount } from "../src/account.ts";
import { accountByIndex, emailIndex, indexAccount, normalizeEmail } from "../src/directory.ts";
import { AUTH_KEYS, PLATFORM_NAME, type PlatformDO } from "../src/platform.ts";
import { forgetSigner, issueAccess } from "../src/tokens.ts";

afterEach(() => {
  forgetSigner();
});

const platform = () => env.PLATFORM.getByName(PLATFORM_NAME);

async function account(password: string | null = "correct horse") {
  const userId = crypto.randomUUID();
  const email = `${userId.slice(0, 8)}@Example.com`;
  const bidx = await emailIndex(env, email);
  const stub = env.ACCOUNT.getByName(`acct:${userId}`);
  await stub.create(userId, { email: normalizeEmail(email), emailBidx: bidx, password, provider: password === null ? "google" : "password" });
  return { userId, email: normalizeEmail(email), bidx, stub };
}

describe("the directory", () => {
  it("indexes an email once, case-insensitively", async () => {
    const userId = crypto.randomUUID();
    const bidx = await emailIndex(env, " Ada@Example.COM ");
    expect(bidx).toBe(await emailIndex(env, "ada@example.com"));
    expect(bidx).toMatch(/^[0-9a-f]{64}$/);
    expect(await indexAccount(env.DIRECTORY, { bidx, userId, jurisdiction: "default" })).toBe(true);
    expect(await indexAccount(env.DIRECTORY, { bidx, userId: crypto.randomUUID(), jurisdiction: "default" })).toBe(false);
    expect(await accountByIndex(env.DIRECTORY, bidx)).toEqual({ user_id: userId, jurisdiction: "default", org_id: null, status: "active" });
  });
});

describe("PlatformDO", () => {
  it("publishes one key and hands its seed to the isolates; tokens verify against the set", async () => {
    const jwks = await platform().jwks();
    expect(jwks.keys).toHaveLength(1);
    expect(jwks.keys[0]?.kid).toMatch(/^ak-[0-9a-f]{16}$/);
    const token = await issueAccess(env, { userId: crypto.randomUUID(), email: "a@example.com", orgId: null, jurisdiction: "default", epoch: 3 });
    const claims = await verifyAccessToken(token, { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
    expect(claims).toMatchObject({ email: "a@example.com", role: "member", org: null, jur: "default", epoch: 3, type: "access" });
    expect(claims.exp - claims.iat).toBe(600);
  });

  it("keeps the platform KEK in D1, wrapped, and its private keys sealed", async () => {
    await platform().jwks();
    const kek = await env.DIRECTORY.prepare("SELECT version, state FROM platform_keys").all();
    expect(kek.results).toEqual([{ version: 1, state: "active" }]);
    await runInDurableObject(platform(), (_i: PlatformDO, state) => {
      const row = state.storage.sql.exec<{ private_key_enc: string }>("SELECT private_key_enc FROM auth_keys").one();
      expect(row.private_key_enc).toMatch(/^v2:/);
    });
  });

  it("rotates: stages, publishes, promotes, retires", async () => {
    const stub = platform();
    const before = (await stub.jwks()).keys.map((k) => k.kid);
    const day = 24 * 3600 * 1000;
    await runInDurableObject(stub, (_i: PlatformDO, state) => {
      // Thirty days on: the active key is due for a successor.
      state.storage.sql.exec("UPDATE auth_keys SET created_at = created_at - ?, activated_at = activated_at - ?", 31 * day, 31 * day);
      // Not now: an alarm due now fires by itself, and races runDurableObjectAlarm below.
      return state.storage.setAlarm(Date.now() + 60_000);
    });
    await runDurableObjectAlarm(stub);
    const staged = (await stub.jwks()).keys.map((k) => k.kid);
    expect(staged).toHaveLength(before.length + 1);
    await runInDurableObject(stub, (_i: PlatformDO, state) => {
      state.storage.sql.exec("UPDATE auth_keys SET created_at = created_at - ? WHERE state = 'next'", AUTH_KEYS.refreshSeconds * 1000 + 1);
      // Not now: an alarm due now fires by itself, and races runDurableObjectAlarm below.
      return state.storage.setAlarm(Date.now() + 60_000);
    });
    await runDurableObjectAlarm(stub);
    const states = await runInDurableObject(stub, (_i: PlatformDO, state) =>
      state.storage.sql.exec<{ state: string }>("SELECT state FROM auth_keys ORDER BY created_at").toArray().map((r) => r.state));
    expect(states.filter((s) => s === "active")).toHaveLength(1);
    expect(states).toContain("retiring");
  });
});

describe("AccountDO", () => {
  it("seals the email and name, and opens them for the profile", async () => {
    const a = await account();
    await runInDurableObject(a.stub, (_i: AccountDO, state) => {
      const row = state.storage.sql.exec<{ email_enc: string }>("SELECT email_enc FROM account").one();
      expect(row.email_enc).toMatch(/^v2:/);
      expect(row.email_enc).not.toContain(a.email);
    });
    expect(await a.stub.profile(a.userId)).toMatchObject({ userId: a.userId, email: a.email, name: null, provider: "password", hasPassword: true, epoch: 0, deletion: null });
  });

  it("refuses a second person, and another id", async () => {
    const a = await account();
    await expect(Promise.resolve(a.stub.create(a.userId, { email: "b@example.com", emailBidx: "f".repeat(64), provider: "password" }))).rejects.toThrow("not this account");
    await expect(Promise.resolve(a.stub.profile(crypto.randomUUID()))).rejects.toThrow("not this account");
    // The same create again is a no-op.
    await a.stub.create(a.userId, { email: a.email, emailBidx: a.bidx, password: "x", provider: "password" });
    expect((await a.stub.login(a.userId, "correct horse")).ok).toBe(true);
  });

  it("checks passwords, and locks after too many wrong ones for the window", async () => {
    const a = await account();
    expect(await a.stub.login(a.userId, "correct horse")).toEqual({ ok: true, epoch: 0 });
    const t0 = Date.now();
    for (let i = 0; i < MAX_LOGIN_FAILURES; i++) expect(await a.stub.login(a.userId, "wrong", t0)).toEqual({ ok: false, reason: "invalid" });
    expect(await a.stub.login(a.userId, "correct horse", t0)).toEqual({ ok: false, reason: "throttled" });
    expect(await a.stub.login(a.userId, "correct horse", t0 + LOGIN_WINDOW_MS)).toEqual({ ok: true, epoch: 0 });
    // A provider-only account has no password to match.
    const g = await account(null);
    expect(await g.stub.login(g.userId, "")).toEqual({ ok: false, reason: "invalid" });
  });

  it("rehashes a password hashed with other parameters", async () => {
    const a = await account();
    const cffi = "$argon2id$v=19$m=65536,t=3,p=4$c2FsdHNhbHRzYWx0c2FsdA$LeZbD3UAKvUcACx9il4XPtXtFiDX3/ScRE4eQjOYNyM";
    await runInDurableObject(a.stub, (_i: AccountDO, state) => { state.storage.sql.exec("UPDATE account SET password_hash = ?", cffi); });
    expect((await a.stub.login(a.userId, "correct horse")).ok).toBe(true);
    const hash = await runInDurableObject(a.stub, (_i: AccountDO, state) => state.storage.sql.exec<{ password_hash: string }>("SELECT password_hash FROM account").one().password_hash);
    expect(hash).toMatch(/^\$argon2id\$v=19\$m=19456,t=2,p=1\$/);
  });

  it("rotates refresh tokens, allows a concurrent refresh, and revokes the family on reuse", async () => {
    const a = await account();
    const first = await a.stub.startFamily(a.userId);
    if (first === null) throw new Error("no family");
    expect(refreshTokenAccount(first)).toBe(a.userId);
    const now = Date.now();
    const second = await a.stub.rotate(a.userId, first, now);
    if (!second.ok) throw new Error(second.reason);
    // Two tabs refreshing at once: the spent token, within the grace, gets another child.
    const twin = await a.stub.rotate(a.userId, first, now + REUSE_GRACE_MS - 1);
    expect(twin.ok).toBe(true);
    // Later, the spent one again: theft. The whole family dies, the live child with it.
    expect(await a.stub.rotate(a.userId, first, now + REUSE_GRACE_MS + 1)).toEqual({ ok: false, reason: "reused" });
    expect(await a.stub.rotate(a.userId, second.refreshToken, now + REUSE_GRACE_MS + 2)).toEqual({ ok: false, reason: "revoked" });
  });

  it("refuses a token for another account, a forged secret, and one from before a sign-out", async () => {
    const a = await account();
    const b = await account();
    const token = await a.stub.startFamily(a.userId);
    if (token === null) throw new Error("no family");
    expect(await b.stub.rotate(b.userId, token)).toEqual({ ok: false, reason: "malformed" });
    expect(await a.stub.rotate(a.userId, `${token.slice(0, -4)}AAAA`)).toEqual({ ok: false, reason: "unknown" });
    expect(await a.stub.signOut(a.userId)).toBe(1);
    expect(await a.stub.rotate(a.userId, token)).toEqual({ ok: false, reason: "revoked" });
    expect(await a.stub.epoch(a.userId)).toBe(1);
  });

  it("issues one live OTP, checks it in the server's order, and resets the password with it", async () => {
    const a = await account();
    const t0 = Date.now();
    expect(await a.stub.checkOtp(a.userId, "000000", t0)).toBe("none");
    const otp = await a.stub.requestOtp(a.userId, t0);
    expect(otp).toMatch(/^\d{6}$/);
    const wrong = otp === "123456" ? "654321" : "123456";
    expect(await a.stub.checkOtp(a.userId, wrong, t0)).toBe("invalid");
    expect(await a.stub.checkOtp(a.userId, otp ?? "", t0 + OTP_TTL_MS)).toBe("expired");
    const family = await a.stub.startFamily(a.userId);
    expect(await a.stub.setPassword(a.userId, "new password", otp ?? "", t0)).toEqual({ ok: true, epoch: 1 });
    expect(await a.stub.checkOtp(a.userId, otp ?? "", t0)).toBe("used");
    expect((await a.stub.login(a.userId, "new password")).ok).toBe(true);
    expect((await a.stub.rotate(a.userId, family ?? "")).ok).toBe(false);
  });

  it("burns an OTP after too many wrong guesses", async () => {
    const a = await account();
    const otp = await a.stub.requestOtp(a.userId) ?? "";
    const wrong = otp === "111111" ? "222222" : "111111";
    for (let i = 0; i < MAX_OTP_ATTEMPTS; i++) await a.stub.checkOtp(a.userId, wrong);
    expect(await a.stub.checkOtp(a.userId, otp)).toBe("too_many");
    expect(await a.stub.setPassword(a.userId, "new password", otp)).toEqual({ ok: false, otp: "too_many" });
  });

  it("marks a deletion once, revoking every token, and restores it", async () => {
    const a = await account();
    const token = await a.stub.startFamily(a.userId);
    const at = Date.now();
    expect(await a.stub.markDeleted(a.userId, { at, byUserId: null })).toEqual({ changed: true, epoch: 1 });
    expect(await a.stub.markDeleted(a.userId, { at: at + 1 })).toEqual({ changed: false, epoch: 1 });
    expect((await a.stub.profile(a.userId))?.deletion).toEqual({ at, byUserId: null, viaOrgId: null, warnedAt: null });
    expect(await a.stub.startFamily(a.userId)).toBeNull();
    expect((await a.stub.rotate(a.userId, token ?? "")).ok).toBe(false);
    expect(await a.stub.restore(a.userId)).toBe(true);
    expect((await a.stub.profile(a.userId))?.deletion).toBeNull();
    expect(await a.stub.startFamily(a.userId)).not.toBeNull();
  });

  it("purges itself", async () => {
    const a = await account();
    await a.stub.purge(a.userId);
    expect(await a.stub.profile(a.userId)).toBeNull();
  });
});
