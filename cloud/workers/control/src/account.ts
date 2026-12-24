// AccountDO (RFC 0001 §5.1, implementation plan P7.2): one person's account, `acct:{user_id}`
// in their jurisdiction. It holds what oauth_accounts, otps and refresh_tokens held for them:
// the email and name (sealed at oauth_accounts.email / .name in the platform scope, under a
// DEK of their own), the provider link, the Argon2id password hash, the epoch (the server's
// token_version), the deletion state, the one live OTP, and the refresh-token families.
//
// The directory (D1 account_index) maps the email's blind index to this object; this object
// knows nothing of orgs. Lifecycle rules that span the directory and OrgDO (restore on login,
// who may delete whom) live in lifecycle.ts, over the primitives here.
//
// Refresh tokens are `rt2.{user_id}.{token_id}.{secret}`, so a refresh names its object; only
// SHA-256 of the secret is kept. The family rules are services/refresh_tokens.py's: spend and
// mint a child; a spent token presented again after REUSE_GRACE_SECONDS revokes the family;
// an older epoch, an expired token or a deleted account is refused.

import { DurableObject } from "cloudflare:workers";
import { PLATFORM, toHex, utf8Bytes } from "@swarm/crypto";
import { d1KekStore, OrgKeys, PLATFORM_KEKS, rootFromEnv } from "./keys.ts";
import { log } from "./log.ts";
import { hashPassword, needsRehash, verifyPassword } from "./password.ts";
import { migrate } from "./schema.ts";

export const REFRESH_TOKEN_TTL_MS = 30 * 24 * 3600 * 1000;
export const REUSE_GRACE_MS = 30 * 1000;
export const OTP_TTL_MS = 10 * 60 * 1000;
/** An OTP is burned after this many wrong guesses (the server's _MAX_OTP_ATTEMPTS). */
export const MAX_OTP_ATTEMPTS = 5;
/** Exact per-account sign-in throttling (RFC 0001 §9.1): this many wrong passwords in the window lock it for the window. */
export const MAX_LOGIN_FAILURES = 10;
export const LOGIN_WINDOW_MS = 15 * 60 * 1000;

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const REFRESH = /^rt2\.([0-9a-f-]{36})\.([0-9a-f-]{36})\.([A-Za-z0-9_-]{43})$/;

export class WrongAccountError extends Error {
  override name = "WrongAccountError";
}

type AccountRecord = {
  email_bidx: string; email_enc: string; name_enc: string | null; provider: string; provider_id: string | null;
  password_hash: string | null; epoch: number; deleted_at: number | null; deleted_by_user_id: string | null;
  deleted_via_org_id: string | null; deletion_warning_sent_at: number | null; created_at: number;
};
type TokenRow = { family_id: string; secret_hash: string; epoch: number; expires_at: number; spent_at: number | null; revoked_at: number | null };

/** Where a deletion stands (account_lifecycle.py's columns). */
export interface Deletion {
  readonly at: number;
  /** An administrator deleted the account: only someone with authority may cancel it. */
  readonly byUserId: string | null;
  /** Taken down with this workspace: only its owner's sign-in brings it back. */
  readonly viaOrgId: string | null;
  readonly warnedAt: number | null;
}

export interface Profile {
  readonly userId: string;
  readonly email: string;
  readonly name: string | null;
  readonly provider: string;
  readonly hasPassword: boolean;
  /** A password set or a provider linked: the account is no longer an invite's placeholder. */
  readonly activated: boolean;
  readonly epoch: number;
  readonly deletion: Deletion | null;
}

export type OtpCheck = "ok" | "none" | "used" | "too_many" | "expired" | "invalid";

const STEPS = [
  `CREATE TABLE identity (one INTEGER PRIMARY KEY CHECK (one = 1), user_id TEXT NOT NULL, created_at INTEGER NOT NULL);
   CREATE TABLE account (
     one INTEGER PRIMARY KEY CHECK (one = 1),
     email_bidx TEXT NOT NULL,
     email_enc TEXT NOT NULL,
     name_enc TEXT,
     provider TEXT NOT NULL,
     provider_id TEXT,
     password_hash TEXT,
     epoch INTEGER NOT NULL DEFAULT 0 CHECK (epoch >= 0),
     deleted_at INTEGER,
     deleted_by_user_id TEXT,
     deleted_via_org_id TEXT,
     deletion_warning_sent_at INTEGER,
     created_at INTEGER NOT NULL
   );
   -- The person's platform-scope DEKs, wrapped by the platform KEK (D1 platform_keys).
   CREATE TABLE data_keys (
     id TEXT PRIMARY KEY,
     subject TEXT NOT NULL DEFAULT '',
     purpose TEXT NOT NULL CHECK (length(purpose) BETWEEN 1 AND 200),
     kek_version INTEGER NOT NULL,
     wrapped TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     UNIQUE (subject, purpose)
   );
   CREATE TABLE refresh_tokens (
     id TEXT PRIMARY KEY,
     family_id TEXT NOT NULL,
     secret_hash TEXT NOT NULL,
     epoch INTEGER NOT NULL,
     created_at INTEGER NOT NULL,
     expires_at INTEGER NOT NULL,
     spent_at INTEGER,
     revoked_at INTEGER
   );
   CREATE INDEX refresh_tokens_family ON refresh_tokens (family_id);
   CREATE INDEX refresh_tokens_expires ON refresh_tokens (expires_at);
   CREATE TABLE otp (
     one INTEGER PRIMARY KEY CHECK (one = 1),
     otp_hash TEXT NOT NULL,
     expires_at INTEGER NOT NULL,
     used INTEGER NOT NULL DEFAULT 0 CHECK (used IN (0, 1)),
     attempts INTEGER NOT NULL DEFAULT 0,
     created_at INTEGER NOT NULL
   );
   CREATE TABLE throttle (one INTEGER PRIMARY KEY CHECK (one = 1), failures INTEGER NOT NULL, window_start INTEGER NOT NULL);`,
  // P7: gdrive_oauth_tokens, the person's Google Drive link (Path A): its refresh token sealed
  // at gdrive_oauth_tokens.refresh_token (the platform scope, the person's own DEK).
  `CREATE TABLE drive_link (
     one INTEGER PRIMARY KEY CHECK (one = 1),
     token_id TEXT NOT NULL,
     refresh_enc TEXT NOT NULL,
     google_email TEXT NOT NULL,
     created_at INTEGER NOT NULL
   );`,
];

async function sha256(text: string): Promise<string> {
  return toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", utf8Bytes(text))));
}

function randomSecret(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  return btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** Constant-time comparison of two hex digests. */
function same(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

/** The account a refresh token names, or null if it is not one of ours. */
export function refreshTokenAccount(token: string): string | null {
  return REFRESH.exec(token)?.[1] ?? null;
}

/**
 * Internals are `#private`: Workers RPC calls any prototype method, so the public methods are
 * exactly the RPC surface, and every one names the account it is for.
 */
export class AccountDO extends DurableObject<Env> {
  readonly #sql: SqlStorage;
  #keys: OrgKeys | null = null;
  #email: { enc: string; plain: string } | null = null;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.#sql = ctx.storage.sql;
    migrate(this.#sql, STEPS);
  }

  // --- Identity ---------------------------------------------------------------------------

  /** Whether this object is `userId`'s: by its name, and by what it stored. */
  #check(userId: string): void {
    const name = this.ctx.id.name;
    if (name !== undefined && name !== `acct:${userId}`) throw new WrongAccountError("not this account");
    const row = this.#sql.exec<{ user_id: string }>("SELECT user_id FROM identity").toArray()[0];
    if (row !== undefined && row.user_id !== userId) throw new WrongAccountError("not this account");
  }

  #record(userId: string): AccountRecord | null {
    this.#check(userId);
    return this.#sql.exec<AccountRecord>("SELECT * FROM account").toArray()[0] ?? null;
  }

  #keysOf(): OrgKeys {
    this.#keys ??= new OrgKeys(this.#sql, () => rootFromEnv(this.env), PLATFORM, { keks: d1KekStore(this.env.DIRECTORY), cache: PLATFORM_KEKS });
    return this.#keys;
  }

  async #open(enc: string, place: "oauth_accounts.email" | "oauth_accounts.name", userId: string): Promise<string> {
    return this.#keysOf().open(enc, place, { row: userId, subject: userId });
  }

  async #emailOf(userId: string, record: AccountRecord): Promise<string> {
    if (this.#email?.enc === record.email_enc) return this.#email.plain;
    const plain = await this.#open(record.email_enc, "oauth_accounts.email", userId);
    this.#email = { enc: record.email_enc, plain };
    return plain;
  }

  /**
   * Make this object `userId`'s account. Idempotent for the same id and email index; the
   * password (if any) is hashed here. Throws {@link WrongAccountError} for anything else, so
   * an object can never come to hold a second person.
   */
  async create(userId: string, account: {
    email: string; emailBidx: string; password?: string | null; name?: string | null; provider: string; providerId?: string | null;
  }): Promise<void> {
    if (!UUID.test(userId)) throw new WrongAccountError("not a canonical id");
    const existing = this.#record(userId);
    if (existing !== null) {
      if (existing.email_bidx !== account.emailBidx) throw new WrongAccountError("not this account");
      return;
    }
    const keys = this.#keysOf();
    const emailEnc = await keys.seal(account.email, "oauth_accounts.email", { row: userId, subject: userId });
    const nameEnc = account.name ? await keys.seal(account.name, "oauth_accounts.name", { row: userId, subject: userId }) : null;
    const hash = account.password ? hashPassword(account.password) : null;
    const now = Date.now();
    this.ctx.storage.transactionSync(() => {
      if (this.#sql.exec("SELECT 1 FROM identity").toArray().length > 0) return;
      this.#sql.exec("INSERT INTO identity (one, user_id, created_at) VALUES (1, ?, ?)", userId, now);
      this.#sql.exec(
        "INSERT INTO account (one, email_bidx, email_enc, name_enc, provider, provider_id, password_hash, created_at) VALUES (1, ?, ?, ?, ?, ?, ?, ?)",
        account.emailBidx, emailEnc, nameEnc, account.provider, account.providerId ?? null, hash, now,
      );
    });
    log("account_created", { provider: account.provider });
  }

  /** Forget everything: an account whose email was taken meanwhile, or a purge. */
  async purge(userId: string): Promise<void> {
    this.#check(userId);
    this.#email = null;
    this.#keys = null;
    await this.ctx.storage.deleteAll();
    // deleteAll takes the tables too: an empty account again, never one that throws.
    migrate(this.#sql, STEPS);
  }

  async profile(userId: string): Promise<Profile | null> {
    const r = this.#record(userId);
    if (r === null) return null;
    return {
      userId, email: await this.#emailOf(userId, r),
      name: r.name_enc === null ? null : await this.#open(r.name_enc, "oauth_accounts.name", userId),
      provider: r.provider, hasPassword: r.password_hash !== null, activated: r.password_hash !== null || r.provider_id !== null,
      epoch: r.epoch, deletion: deletionOf(r),
    };
  }

  /** The epoch tokens must carry: sensitive routes compare a token's against it (RFC 0001 §9.1). */
  epoch(userId: string): number | null {
    return this.#record(userId)?.epoch ?? null;
  }

  // --- Passwords --------------------------------------------------------------------------

  /**
   * Check a password. Wrong ones count towards the lock; a right one clears the count and
   * rehashes a hash made with other parameters. A locked account is `throttled` whatever the
   * password, and the caller answers it as the server answers too many requests.
   */
  login(userId: string, password: string, now = Date.now()): { ok: true; epoch: number } | { ok: false; reason: "invalid" | "throttled" } {
    const r = this.#record(userId);
    if (r === null || r.password_hash === null) return { ok: false, reason: "invalid" };
    const t = this.#sql.exec<{ failures: number; window_start: number }>("SELECT failures, window_start FROM throttle").toArray()[0];
    const live = t !== undefined && now - t.window_start < LOGIN_WINDOW_MS;
    if (live && t.failures >= MAX_LOGIN_FAILURES) return { ok: false, reason: "throttled" };
    if (!verifyPassword(r.password_hash, password)) {
      this.#sql.exec(
        "INSERT INTO throttle (one, failures, window_start) VALUES (1, 1, ?) ON CONFLICT (one) DO UPDATE SET failures = ?, window_start = ?",
        now, live ? t.failures + 1 : 1, live ? t.window_start : now,
      );
      if (live && t.failures + 1 === MAX_LOGIN_FAILURES) log("account_login_locked", {});
      return { ok: false, reason: "invalid" };
    }
    this.#sql.exec("DELETE FROM throttle");
    if (needsRehash(r.password_hash)) {
      this.#sql.exec("UPDATE account SET password_hash = ?", hashPassword(password));
      log("account_password_rehashed", {});
    }
    return { ok: true, epoch: r.epoch };
  }

  /**
   * Set a new password, bumping the epoch (every token issued before dies: a reset is when an
   * old session should stop). With `otp`, only if that code still checks, and it is spent in
   * the same transaction. Returns the new epoch, or the OTP's refusal.
   */
  setPassword(userId: string, password: string, otp?: string, now = Date.now()): { ok: true; epoch: number } | { ok: false; otp: Exclude<OtpCheck, "ok"> } {
    if (this.#record(userId) === null) return { ok: false, otp: "none" };
    if (otp !== undefined) {
      const check = this.checkOtp(userId, otp, now);
      if (check !== "ok") return { ok: false, otp: check };
    }
    const hash = hashPassword(password);
    return this.ctx.storage.transactionSync(() => {
      if (otp !== undefined) this.#sql.exec("UPDATE otp SET used = 1");
      this.#sql.exec("UPDATE account SET password_hash = ?, epoch = epoch + 1", hash);
      this.#revokeFamilies(now);
      return { ok: true as const, epoch: this.#sql.exec<{ epoch: number }>("SELECT epoch FROM account").one().epoch };
    });
  }

  // --- One-time codes ---------------------------------------------------------------------

  /** A fresh six-digit code, replacing any earlier one; null if there is no account. */
  requestOtp(userId: string, now = Date.now()): string | null {
    if (this.#record(userId) === null) return null;
    const n = crypto.getRandomValues(new Uint32Array(1))[0] ?? 0;
    // 2^32 is not a multiple of 10^6; the bias is under 0.03%, as secrets.randbelow's is none.
    const otp = String(n % 1_000_000).padStart(6, "0");
    this.#sql.exec(
      "INSERT INTO otp (one, otp_hash, expires_at, used, attempts, created_at) VALUES (1, ?, ?, 0, 0, ?)"
      + " ON CONFLICT (one) DO UPDATE SET otp_hash = excluded.otp_hash, expires_at = excluded.expires_at, used = 0, attempts = 0, created_at = excluded.created_at",
      hashPassword(otp), now + OTP_TTL_MS, now,
    );
    return otp;
  }

  /** Whether `otp` is the live code, in the server's order of refusals. A wrong guess counts. */
  checkOtp(userId: string, otp: string, now = Date.now()): OtpCheck {
    if (this.#record(userId) === null) return "none";
    const row = this.#sql.exec<{ otp_hash: string; expires_at: number; used: number; attempts: number }>(
      "SELECT otp_hash, expires_at, used, attempts FROM otp",
    ).toArray()[0];
    if (row === undefined) return "none";
    if (row.used) return "used";
    if (row.attempts >= MAX_OTP_ATTEMPTS) return "too_many";
    if (now >= row.expires_at) return "expired";
    if (!verifyPassword(row.otp_hash, otp)) {
      this.#sql.exec("UPDATE otp SET attempts = attempts + 1");
      return "invalid";
    }
    return "ok";
  }

  // --- Refresh tokens ---------------------------------------------------------------------

  async #mint(userId: string, familyId: string, epoch: number, now: number): Promise<string> {
    const id = crypto.randomUUID();
    const secret = randomSecret();
    this.#sql.exec(
      "INSERT INTO refresh_tokens (id, family_id, secret_hash, epoch, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?)",
      id, familyId, await sha256(secret), epoch, now, now + REFRESH_TOKEN_TTL_MS,
    );
    return `rt2.${userId}.${id}.${secret}`;
  }

  /** A new family's first token; null for no account or a deleted one. */
  async startFamily(userId: string, now = Date.now()): Promise<string | null> {
    const r = this.#record(userId);
    if (r === null || r.deleted_at !== null) return null;
    this.#purgeExpired(now);
    return this.#mint(userId, crypto.randomUUID(), r.epoch, now);
  }

  /** Spend `token` and mint its child; or why not. */
  async rotate(userId: string, token: string, now = Date.now()): Promise<
    { ok: true; refreshToken: string; epoch: number } | { ok: false; reason: "malformed" | "unknown" | "revoked" | "expired" | "epoch" | "reused" }
  > {
    const r = this.#record(userId);
    const m = REFRESH.exec(token);
    if (m === null || m[1] !== userId) return { ok: false, reason: "malformed" };
    const id = m[2] ?? "";
    const hash = await sha256(m[3] ?? "");
    const row = this.#sql.exec<TokenRow>(
      "SELECT family_id, secret_hash, epoch, expires_at, spent_at, revoked_at FROM refresh_tokens WHERE id = ?", id,
    ).toArray()[0];
    if (r === null || row === undefined || !same(row.secret_hash, hash)) return { ok: false, reason: "unknown" };
    if (row.revoked_at !== null) return { ok: false, reason: "revoked" };
    if (row.expires_at <= now) return { ok: false, reason: "expired" };
    if (r.deleted_at !== null || row.epoch !== r.epoch) return { ok: false, reason: "epoch" };
    if (row.spent_at !== null && now - row.spent_at > REUSE_GRACE_MS) {
      this.#sql.exec("UPDATE refresh_tokens SET revoked_at = ? WHERE family_id = ? AND revoked_at IS NULL", now, row.family_id);
      log("account_refresh_reused", {});
      return { ok: false, reason: "reused" };
    }
    if (row.spent_at === null) this.#sql.exec("UPDATE refresh_tokens SET spent_at = ? WHERE id = ?", now, id);
    return { ok: true, refreshToken: await this.#mint(userId, row.family_id, row.epoch, now), epoch: r.epoch };
  }

  #revokeFamilies(now: number): void {
    this.#sql.exec("UPDATE refresh_tokens SET revoked_at = ? WHERE revoked_at IS NULL", now);
  }

  #purgeExpired(now: number): void {
    this.#sql.exec("DELETE FROM refresh_tokens WHERE expires_at <= ?", now);
  }

  /** Sign out everywhere: the epoch moves, and every family is revoked. Returns the new epoch. */
  signOut(userId: string, now = Date.now()): number | null {
    if (this.#record(userId) === null) return null;
    return this.ctx.storage.transactionSync(() => {
      this.#sql.exec("UPDATE account SET epoch = epoch + 1");
      this.#revokeFamilies(now);
      return this.#sql.exec<{ epoch: number }>("SELECT epoch FROM account").one().epoch;
    });
  }

  // --- Providers --------------------------------------------------------------------------

  /**
   * Link an OAuth provider (the server's _upsert_oauth_account auto-links by email). A name
   * given fills an account that has none; it never replaces the one the person chose.
   */
  async linkProvider(userId: string, provider: string, providerId: string, name?: string | null): Promise<void> {
    const r = this.#record(userId);
    if (r === null) throw new WrongAccountError("no account");
    const nameEnc = name && r.name_enc === null ? await this.#keysOf().seal(name, "oauth_accounts.name", { row: userId, subject: userId }) : null;
    if (nameEnc === null) this.#sql.exec("UPDATE account SET provider = ?, provider_id = ?", provider, providerId);
    else this.#sql.exec("UPDATE account SET provider = ?, provider_id = ?, name_enc = ?", provider, providerId, nameEnc);
  }

  /** The person's name, already checked (PERSON_NAME_MAX, no control characters); sealed as their email is. */
  async setName(userId: string, name: string): Promise<void> {
    if (this.#record(userId) === null) throw new WrongAccountError("no account");
    const nameEnc = await this.#keysOf().seal(name, "oauth_accounts.name", { row: userId, subject: userId });
    this.#sql.exec("UPDATE account SET name_enc = ?", nameEnc);
  }

  // --- Google Drive (P7, the server's gdrive_oauth_tokens) -----------------------------------

  /** Link a Google Drive account, replacing any earlier link. */
  async setDriveLink(userId: string, link: { tokenId: string; refreshToken: string; googleEmail: string }): Promise<void> {
    if (this.#record(userId) === null) throw new WrongAccountError("no account");
    const sealed = await this.#keysOf().seal(link.refreshToken, "gdrive_oauth_tokens.refresh_token", { row: link.tokenId, subject: userId });
    this.#sql.exec(
      "INSERT INTO drive_link (one, token_id, refresh_enc, google_email, created_at) VALUES (1, ?, ?, ?, ?)"
      + " ON CONFLICT (one) DO UPDATE SET token_id = excluded.token_id, refresh_enc = excluded.refresh_enc, google_email = excluded.google_email, created_at = excluded.created_at",
      link.tokenId, sealed, link.googleEmail, Date.now(),
    );
  }

  /** The Drive link, its refresh token opened; null if there is none. */
  async driveLink(userId: string): Promise<{ tokenId: string; refreshToken: string; googleEmail: string } | null> {
    if (this.#record(userId) === null) return null;
    const row = this.#sql.exec<{ token_id: string; refresh_enc: string; google_email: string }>("SELECT token_id, refresh_enc, google_email FROM drive_link").toArray()[0];
    if (row === undefined) return null;
    const refreshToken = await this.#keysOf().open(row.refresh_enc, "gdrive_oauth_tokens.refresh_token", { row: row.token_id, subject: userId });
    return { tokenId: row.token_id, refreshToken, googleEmail: row.google_email };
  }

  /** Drop the link `tokenId` names; its refresh token (to revoke at Google), or null if it is not this account's. */
  async dropDriveLink(userId: string, tokenId: string): Promise<{ refreshToken: string; googleEmail: string } | null> {
    const link = await this.driveLink(userId);
    if (link?.tokenId !== tokenId) return null;
    this.#sql.exec("DELETE FROM drive_link");
    return { refreshToken: link.refreshToken, googleEmail: link.googleEmail };
  }

  // --- Deletion (lifecycle.ts) ------------------------------------------------------------

  /**
   * Mark the account deleted at `at`: by an administrator (`byUserId`), with a workspace
   * (`viaOrgId`), or by the person (neither). The epoch moves and every family is revoked.
   * False if it was already deleted: nothing changes then.
   */
  markDeleted(userId: string, how: { at: number; byUserId?: string | null; viaOrgId?: string | null }): { changed: boolean; epoch: number } {
    const r = this.#record(userId);
    if (r === null) throw new WrongAccountError("no account");
    if (r.deleted_at !== null) return { changed: false, epoch: r.epoch };
    return this.ctx.storage.transactionSync(() => {
      this.#sql.exec(
        "UPDATE account SET deleted_at = ?, deleted_by_user_id = ?, deleted_via_org_id = ?, deletion_warning_sent_at = NULL, epoch = epoch + 1",
        how.at, how.byUserId ?? null, how.viaOrgId ?? null,
      );
      this.#revokeFamilies(how.at);
      return { changed: true, epoch: this.#sql.exec<{ epoch: number }>("SELECT epoch FROM account").one().epoch };
    });
  }

  /** Cancel a pending deletion. False if there was none. */
  restore(userId: string): boolean {
    const r = this.#record(userId);
    if (r === null || r.deleted_at === null) return false;
    this.#sql.exec("UPDATE account SET deleted_at = NULL, deleted_by_user_id = NULL, deleted_via_org_id = NULL, deletion_warning_sent_at = NULL");
    return true;
  }

  /** Record that the warning before the purge went out (sent once, flagged only after it was). */
  markWarned(userId: string, at: number): void {
    if (this.#record(userId) === null) return;
    this.#sql.exec("UPDATE account SET deletion_warning_sent_at = ? WHERE deleted_at IS NOT NULL", at);
  }
}

function deletionOf(r: AccountRecord): Deletion | null {
  if (r.deleted_at === null) return null;
  return { at: r.deleted_at, byUserId: r.deleted_by_user_id, viaOrgId: r.deleted_via_org_id, warnedAt: r.deletion_warning_sent_at };
}
