// PlatformDO (implementation plan P7): the one object behind the platform's access tokens.
// It holds the auth signing keys, the server's auth_signing_keys with the four-state
// lifecycle of grant-keys.ts on its own alarm, and publishes them at
// /.well-known/swarm-auth-keys. It signs nothing itself: each isolate of control fetches the
// active key from it at most once a minute and signs there (tokens.ts), so a sign-in never
// waits behind every other sign-in.
//
// The private keys are sealed at auth_signing_keys.private_key in the platform scope, under a
// DEK in this object wrapped by the platform KEK (D1 platform_keys).

import { report, targetOf } from "@swarm/telemetry";
import { DurableObject } from "cloudflare:workers";
import { ACCESS_LEEWAY_SECONDS, PLATFORM } from "@swarm/crypto";
import { type Jwk, type KeySetConfig, SigningKeys } from "./grant-keys.ts";
import { d1KekStore, OrgKeys, PLATFORM_KEKS, rootFromEnv } from "./keys.ts";
import { log } from "./log.ts";
import { migrate } from "./schema.ts";

/** A person's access token lives this long (the server's ACCESS_TOKEN_TTL_SECONDS). */
export const ACCESS_TOKEN_TTL_SECONDS = 10 * 60;
/** How long an isolate signs with the key it fetched before asking again. */
export const SIGNER_TTL_SECONDS = 60;

export const AUTH_KEYS: KeySetConfig = {
  table: "auth_keys", place: "auth_signing_keys.private_key", kidPrefix: "ak-",
  // The gateway and UserDO re-fetch the set at least this often (authn.ts KEYS_TTL_MS).
  refreshSeconds: 300,
  // A key stops being promoted-to at retiring_at, but an isolate may sign with it for one
  // more SIGNER_TTL; the token then lives its TTL, verified with the leeway.
  maxLifetimeSeconds: SIGNER_TTL_SECONDS + ACCESS_TOKEN_TTL_SECONDS + ACCESS_LEEWAY_SECONDS,
  rotateAfterSeconds: 30 * 24 * 3600,
};

export const PLATFORM_NAME = "platform";

const STEPS = [
  `CREATE TABLE data_keys (
     id TEXT PRIMARY KEY,
     subject TEXT NOT NULL DEFAULT '',
     purpose TEXT NOT NULL CHECK (length(purpose) BETWEEN 1 AND 200),
     kek_version INTEGER NOT NULL,
     wrapped TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     UNIQUE (subject, purpose)
   );
   CREATE TABLE auth_keys (
     kid TEXT PRIMARY KEY CHECK (length(kid) BETWEEN 1 AND 64),
     state TEXT NOT NULL CHECK (state IN ('next', 'active', 'retiring', 'retired')),
     private_key_enc TEXT NOT NULL,
     public_key TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     activated_at INTEGER,
     retiring_at INTEGER,
     retired_at INTEGER
   );
   CREATE UNIQUE INDEX auth_keys_one_active ON auth_keys (state) WHERE state = 'active';`,
  // How far the CloudTrail check (kms-audit.ts) has read.
  `CREATE TABLE kms_audit (one INTEGER PRIMARY KEY CHECK (one = 1), checked_until INTEGER NOT NULL);`,
];

export class PlatformDO extends DurableObject<Env> {
  readonly #sql: SqlStorage;
  #signing: SigningKeys | null = null;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.#sql = ctx.storage.sql;
    migrate(this.#sql, STEPS);
  }

  #keys(): SigningKeys {
    const name = this.ctx.id.name;
    if (name !== undefined && name !== PLATFORM_NAME) throw new Error("not the platform object");
    this.#signing ??= new SigningKeys(
      this.#sql,
      new OrgKeys(this.#sql, () => rootFromEnv(this.env), PLATFORM, { keks: d1KekStore(this.env.DIRECTORY), cache: PLATFORM_KEKS }),
      AUTH_KEYS,
    );
    return this.#signing;
  }

  /** The published set: every key a valid access token may be signed with. */
  async jwks(): Promise<{ keys: Jwk[] }> {
    const keys = this.#keys();
    const published = await keys.published();
    await this.#schedule(keys);
    return published;
  }

  /** The active key's seed, for an isolate of this script to sign with (tokens.ts). */
  async signingSeed(): Promise<{ kid: string; seed: string; publicKey: string }> {
    const keys = this.#keys();
    const active = await keys.activeSeed();
    await this.#schedule(keys);
    return active;
  }

  /** How far the CloudTrail check has read, or null before its first run. */
  kmsCheckedUntil(): number | null {
    this.#keys();
    return this.#sql.exec<{ checked_until: number }>("SELECT checked_until FROM kms_audit").toArray()[0]?.checked_until ?? null;
  }

  setKmsCheckedUntil(at: number): void {
    this.#keys();
    this.#sql.exec("INSERT INTO kms_audit (one, checked_until) VALUES (1, ?) ON CONFLICT (one) DO UPDATE SET checked_until = excluded.checked_until", at);
  }

  /** The admin plane's view of the keys: ids, states and times, never a private half. */
  keys(): ReturnType<SigningKeys["listing"]> {
    return this.#keys().listing();
  }

  /** The admin plane's early rotation: a successor staged now, promoted by the alarm after the refresh window. */
  async rotate(): Promise<boolean> {
    const keys = this.#keys();
    const staged = await keys.stageNow();
    await this.#schedule(keys, true);
    return staged;
  }

  override async alarm(): Promise<void> {
    try {
      await this.#alarm();
    } catch (err) {
      await report(targetOf(this.env, "control"), err, { where: "platform_alarm" });
      throw err;
    }
  }

  async #alarm(): Promise<void> {
    await this.#schedule(this.#keys(), true);
  }

  async #schedule(keys: SigningKeys, run = false): Promise<void> {
    const now = Date.now();
    if (!run && await this.ctx.storage.getAlarm() !== null) return;
    const due = await keys.maintain(now);
    if (due === null) return;
    await this.ctx.storage.setAlarm(Math.max(due, now + 1_000));
    if (run) log("auth_keys_maintained", { next_in_s: Math.round((due - now) / 1000) });
  }
}
