// One org's grant signing keys (RFC 0001 §8.3, implementation plan P4.2): the four-state
// lifecycle of server/src/services/signing_keys.py, driven by OrgDO's alarm instead of an
// operator. A leaked key forges grants for this org only.
//
//   next      published, not yet signing; staged ROTATE_AFTER after the active key began
//   active    signs; promoted from next once next has been published JWKS_REFRESH long,
//             so every aligner has fetched it before a grant names it
//   retiring  published until the last grant it signed has expired (MAX_GRANT_LIFETIME)
//   retired   no longer published; the row stays, as Postgres keeps it
//
// The first key is created on first use, directly active: nothing can hold a grant yet.
// Private keys are the 32-byte seed in base64, sealed at grant_signing_keys.private_key in
// the org's scope; public keys are the raw 32 bytes in base64. Both as the server stores them.
//
// From P7 the same lifecycle rotates the access tokens' keys in PlatformDO (SigningKeys with
// AUTH_KEYS): another table, place, kid prefix and lifetime.

import { fromBase64, toBase64, type WebCryptoKey } from "@swarm/crypto";
import { log } from "./log.ts";
import type { OrgKeys } from "./keys.ts";

/** Aligners re-fetch the JWKS at least this often (aligner/src/relay/grants.py JWKS_MAX_AGE_SECONDS). */
export const JWKS_REFRESH_SECONDS = 300;
/** The longest a grant lives: the longest session deadline plus the verifier's skew. */
export const MAX_GRANT_LIFETIME_SECONDS = 300 + 10;
/** How long a key signs before its successor is staged. */
export const ROTATE_AFTER_SECONDS = 30 * 24 * 3600;

export interface Jwk { kty: "OKP"; crv: "Ed25519"; x: string; kid: string; alg: "EdDSA"; use: "sig" }

type KeyRow = {
  kid: string; state: string; private_key_enc: string; public_key: string;
  created_at: number; activated_at: number | null; retiring_at: number | null;
};

const b64url = (standard: string): string => standard.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const unb64url = (url: string): string => url.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(url.length / 4) * 4, "=");

/** What a key set is for: its table (with grant_keys' columns), sealed place, kid prefix and timings. */
export interface KeySetConfig {
  readonly table: "grant_keys" | "auth_keys";
  readonly place: "grant_signing_keys.private_key" | "auth_signing_keys.private_key";
  readonly kidPrefix: string;
  /** Verifiers re-fetch the JWKS at least this often: a staged key is promoted no sooner. */
  readonly refreshSeconds: number;
  /** The longest anything it signed stays valid, after which a retiring key is retired. */
  readonly maxLifetimeSeconds: number;
  readonly rotateAfterSeconds: number;
}

export const GRANT_KEYS: KeySetConfig = {
  table: "grant_keys", place: "grant_signing_keys.private_key", kidPrefix: "gk-",
  refreshSeconds: JWKS_REFRESH_SECONDS, maxLifetimeSeconds: MAX_GRANT_LIFETIME_SECONDS, rotateAfterSeconds: ROTATE_AFTER_SECONDS,
};

function randomKid(prefix: string): string {
  return `${prefix}${Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, "0")).join("")}`;
}

export class SigningKeys {
  private signing: { kid: string; key: WebCryptoKey } | null = null;
  private creating: Promise<void> | null = null;

  constructor(private readonly sql: SqlStorage, private readonly keys: OrgKeys, private readonly config: KeySetConfig = GRANT_KEYS) {}

  private rows(states: string[]): KeyRow[] {
    return this.sql.exec<KeyRow>(
      `SELECT kid, state, private_key_enc, public_key, created_at, activated_at, retiring_at FROM ${this.config.table} WHERE state IN (SELECT value FROM json_each(?)) ORDER BY created_at, kid`,
      JSON.stringify(states),
    ).toArray();
  }

  /** Generate a key and store it in `state`. One at a time: concurrent first uses make one key. */
  private create(state: "next" | "active", now: number): Promise<void> {
    this.creating ??= (async () => {
      try {
        const pair = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
        const jwk = (await crypto.subtle.exportKey("jwk", pair.privateKey)) as { d: string; x: string };
        const seed = fromBase64(unb64url(jwk.d));
        const raw = fromBase64(unb64url(jwk.x));
        if (seed === null || raw === null) throw new Error("Ed25519 export");
        const kid = randomKid(this.config.kidPrefix);
        const sealed = await this.keys.seal(toBase64(seed), this.config.place, { row: kid });
        // Checked again after the awaits: another path may have created the key meanwhile.
        if (this.rows([state]).length > 0) return;
        this.sql.exec(
          `INSERT INTO ${this.config.table} (kid, state, private_key_enc, public_key, created_at, activated_at) VALUES (?, ?, ?, ?, ?, ?)`,
          kid, state, sealed, toBase64(raw), now, state === "active" ? now : null,
        );
        log(`${this.config.table.replace(/s$/, "")}_created`, { kid, state });
      } finally {
        this.creating = null;
      }
    })();
    return this.creating;
  }

  private async bootstrap(): Promise<void> {
    if (this.rows(["active"]).length === 0) await this.create("active", Date.now());
  }

  /** The active key's kid and its seed (base64) and public key (base64): for an isolate to sign with. */
  async activeSeed(): Promise<{ kid: string; seed: string; publicKey: string }> {
    await this.bootstrap();
    const row = this.rows(["active"])[0];
    if (row === undefined) throw new Error(`no active key in ${this.config.table}`);
    return { kid: row.kid, seed: await this.keys.open(row.private_key_enc, this.config.place, { row: row.kid }), publicKey: row.public_key };
  }

  /** The active key, to sign with: its kid and the private key, imported once per activation. */
  async signingKey(): Promise<{ kid: string; key: WebCryptoKey }> {
    await this.bootstrap();
    const row = this.rows(["active"])[0];
    if (row === undefined) throw new Error(`no active key in ${this.config.table}`);
    if (this.signing?.kid === row.kid) return this.signing;
    const seed = await this.keys.open(row.private_key_enc, this.config.place, { row: row.kid });
    const key = await crypto.subtle.importKey(
      "jwk", { kty: "OKP", crv: "Ed25519", d: b64url(seed), x: b64url(row.public_key) }, "Ed25519", false, ["sign"],
    );
    this.signing = { kid: row.kid, key };
    return this.signing;
  }

  /** Every key, newest first, without its private half: what an operator sees. */
  listing(): { kid: string; state: string; created_at: number; activated_at: number | null; retiring_at: number | null }[] {
    return this.rows(["next", "active", "retiring", "retired"]).reverse()
      .map((r) => ({ kid: r.kid, state: r.state, created_at: r.created_at, activated_at: r.activated_at, retiring_at: r.retiring_at }));
  }

  /** Stage a successor now (an operator's early rotation); the alarm promotes it once published long enough. False if one is staged already. */
  async stageNow(now = Date.now()): Promise<boolean> {
    await this.bootstrap();
    if (this.rows(["next"]).length > 0) return false;
    await this.create("next", now);
    return true;
  }

  /** The JWKS: every key a valid grant may be signed with (next, active, retiring). */
  async published(): Promise<{ keys: Jwk[] }> {
    await this.bootstrap();
    return {
      keys: this.rows(["next", "active", "retiring"]).map((r) => ({
        kty: "OKP", crv: "Ed25519", x: b64url(r.public_key), kid: r.kid, alg: "EdDSA", use: "sig",
      })),
    };
  }

  /**
   * One pass of the lifecycle at `now` (ms): retire, promote, stage, each when due. Returns
   * when the next step is due, or null if no key exists yet (nothing to rotate).
   */
  async maintain(now: number): Promise<number | null> {
    const { table } = this.config;
    const refresh = this.config.refreshSeconds * 1000;
    const lifetime = this.config.maxLifetimeSeconds * 1000;
    const rotate = this.config.rotateAfterSeconds * 1000;

    const retired = this.sql.exec(
      `UPDATE ${table} SET state = 'retired', retired_at = ? WHERE state = 'retiring' AND retiring_at <= ?`, now, now - lifetime,
    ).rowsWritten;
    if (retired > 0) log(`${table}_retired`, { count: retired });

    const staged = this.rows(["next"])[0];
    if (staged !== undefined && staged.created_at <= now - refresh) {
      this.sql.exec(`UPDATE ${table} SET state = 'retiring', retiring_at = ? WHERE state = 'active'`, now);
      this.sql.exec(`UPDATE ${table} SET state = 'active', activated_at = ? WHERE kid = ?`, now, staged.kid);
      this.signing = null;
      log(`${table.replace(/s$/, "")}_promoted`, { kid: staged.kid });
    }

    const active = this.rows(["active"])[0];
    if (active === undefined) return null;
    if (this.rows(["next"]).length === 0 && (active.activated_at ?? active.created_at) <= now - rotate) {
      await this.create("next", now);
    }

    const due: number[] = this.rows(["retiring"]).map((r) => (r.retiring_at ?? now) + lifetime);
    const next = this.rows(["next"])[0];
    if (next !== undefined) due.push(next.created_at + refresh);
    else due.push((active.activated_at ?? active.created_at) + rotate);
    return Math.min(...due);
  }
}

/** An org's grant keys (P4.2). */
export class OrgGrantKeys extends SigningKeys {
  constructor(sql: SqlStorage, keys: OrgKeys) {
    super(sql, keys, GRANT_KEYS);
  }
}
