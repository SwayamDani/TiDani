// HandoffDO (RFC 0001 §9.1, implementation plan P7.3): what the oauth_sessions table and
// Authlib's session cookie held, as objects whose lifetime is their TTL. Each deletes itself
// by its own alarm five minutes after it was made, so nothing sweeps.
//
//   handoff:{session_id}  a desktop sign-in: the hash of the app's verifier, then how the
//                         sign-in ended. The tokens are sealed at oauth_sessions.token and
//                         .refresh_token (the platform scope, as the server sealed them).
//   oauth:{state}         one redirect to a provider: which provider, the nonce and the PKCE
//                         verifier, and the desktop session it serves, if any. Taken once.

import { DurableObject } from "cloudflare:workers";
import { PLATFORM, toHex, utf8Bytes } from "@swarm/crypto";
import { d1KekStore, OrgKeys, PLATFORM_KEKS, rootFromEnv } from "./keys.ts";
import { migrate } from "./schema.ts";

export const HANDOFF_TTL_MS = 5 * 60 * 1000;

export interface Flow {
  /** A sign-in's provider, or "drive": linking a signed-in person's Google Drive (P7). */
  readonly provider: "google" | "drive";
  /** For "drive": whose Drive is being linked. */
  readonly userId?: string;
  readonly nonce: string;
  readonly codeVerifier: string;
  /** The desktop sign-in this redirect serves, if it serves one. */
  readonly sessionId: string | null;
}

/** How a desktop sign-in ended, as GET /auth/oauth/status reports it; all empty while pending. */
export interface Outcome {
  readonly token: string | null;
  readonly refresh_token: string | null;
  readonly account_restored: boolean;
  readonly error: string | null;
}

const PENDING: Outcome = { token: null, refresh_token: null, account_restored: false, error: null };

const STEPS = [
  `CREATE TABLE handoff (
     one INTEGER PRIMARY KEY CHECK (one = 1),
     name TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     verifier_hash TEXT,
     flow TEXT,
     token_enc TEXT,
     refresh_token_enc TEXT,
     account_restored INTEGER NOT NULL DEFAULT 0,
     error TEXT
   );
   -- P7: how a Drive link that a desktop app polls for ended (the server's in-memory
   -- _gdrive_oauth_sessions): no token in it, only the link's id and Google address.
   CREATE TABLE drive_result (one INTEGER PRIMARY KEY CHECK (one = 1), result TEXT NOT NULL);
   CREATE TABLE data_keys (
     id TEXT PRIMARY KEY,
     subject TEXT NOT NULL DEFAULT '',
     purpose TEXT NOT NULL CHECK (length(purpose) BETWEEN 1 AND 200),
     kek_version INTEGER NOT NULL,
     wrapped TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     UNIQUE (subject, purpose)
   );`,
];

type Row = {
  name: string; created_at: number; verifier_hash: string | null; flow: string | null;
  token_enc: string | null; refresh_token_enc: string | null; account_restored: number; error: string | null;
};

export async function sha256Hex(text: string): Promise<string> {
  return toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", utf8Bytes(text))));
}

export class HandoffDO extends DurableObject<Env> {
  readonly #sql: SqlStorage;
  #keys: OrgKeys | null = null;
  #dropped = false;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.#sql = ctx.storage.sql;
    migrate(this.#sql, STEPS);
  }

  #named(name: string): void {
    const actual = this.ctx.id.name;
    if (actual !== undefined && actual !== name) throw new Error("not this handoff");
    // After the alarm dropped everything, the tables come back only if the object is used again.
    if (this.#dropped) {
      migrate(this.#sql, STEPS);
      this.#dropped = false;
    }
  }

  /** The live row, if this object holds one younger than its TTL. */
  #row(name: string, now: number): Row | null {
    this.#named(name);
    const row = this.#sql.exec<Row>("SELECT * FROM handoff").toArray()[0];
    if (row === undefined || row.name !== name || now - row.created_at >= HANDOFF_TTL_MS) return null;
    return row;
  }

  #keysOf(): OrgKeys {
    this.#keys ??= new OrgKeys(this.#sql, () => rootFromEnv(this.env), PLATFORM, { keks: d1KekStore(this.env.DIRECTORY), cache: PLATFORM_KEKS });
    return this.#keys;
  }

  /** (Re)start the object as `name`: everything it held is dropped, and the clock starts again. */
  async #reset(name: string, now: number, columns: { verifier_hash?: string | null; flow?: string | null }): Promise<void> {
    this.#named(name);
    this.#sql.exec("DELETE FROM handoff");
    this.#sql.exec("DELETE FROM drive_result");
    this.#sql.exec(
      "INSERT INTO handoff (one, name, created_at, verifier_hash, flow) VALUES (1, ?, ?, ?, ?)",
      name, now, columns.verifier_hash ?? null, columns.flow ?? null,
    );
    await this.ctx.storage.setAlarm(now + HANDOFF_TTL_MS);
  }

  // --- A desktop sign-in --------------------------------------------------------------------

  /** Register desktop sign-in `sessionId` (the server's _register_session: an upsert that clears the outcome). */
  async begin(sessionId: string, verifierHash: string | null, now = Date.now()): Promise<void> {
    await this.#reset(`handoff:${sessionId}`, now, { verifier_hash: verifierHash });
  }

  async complete(sessionId: string, tokens: { token: string; refreshToken: string | null; restored: boolean }, now = Date.now()): Promise<boolean> {
    if (this.#row(`handoff:${sessionId}`, now) === null) return false;
    const keys = this.#keysOf();
    const tokenEnc = await keys.seal(tokens.token, "oauth_sessions.token", { row: sessionId });
    const refreshEnc = tokens.refreshToken === null ? null : await keys.seal(tokens.refreshToken, "oauth_sessions.refresh_token", { row: sessionId });
    this.#sql.exec("UPDATE handoff SET token_enc = ?, refresh_token_enc = ?, account_restored = ?", tokenEnc, refreshEnc, tokens.restored ? 1 : 0);
    return true;
  }

  fail(sessionId: string, error: string, now = Date.now()): void {
    if (this.#row(`handoff:${sessionId}`, now) === null) return;
    this.#sql.exec("UPDATE handoff SET error = ?", error);
  }

  /**
   * How the sign-in ended, or {@link PENDING}. A session begun with a verifier hash shows its
   * outcome only to whoever presents the verifier (`forbidden` otherwise): its id alone is
   * not enough to collect a live token.
   */
  async status(sessionId: string, verifier: string | null, now = Date.now()): Promise<Outcome | "forbidden"> {
    const row = this.#row(`handoff:${sessionId}`, now);
    if (row === null || (row.token_enc === null && row.error === null)) return PENDING;
    if (row.verifier_hash !== null && (verifier === null || await sha256Hex(verifier) !== row.verifier_hash)) return "forbidden";
    if (row.token_enc === null) return { ...PENDING, error: row.error };
    const keys = this.#keysOf();
    return {
      token: await keys.open(row.token_enc, "oauth_sessions.token", { row: sessionId }),
      refresh_token: row.refresh_token_enc === null ? null : await keys.open(row.refresh_token_enc, "oauth_sessions.refresh_token", { row: sessionId }),
      account_restored: row.account_restored === 1,
      error: null,
    };
  }

  // --- A Drive link's outcome (P7) ------------------------------------------------------------

  /** Record how desktop Drive link `sessionId` ended, for its poll to take once. */
  async driveDone(sessionId: string, result: Record<string, unknown>, now = Date.now()): Promise<void> {
    const name = `drive:${sessionId}`;
    if (this.#row(name, now) === null) await this.#reset(name, now, {});
    this.#sql.exec("INSERT OR REPLACE INTO drive_result (one, result) VALUES (1, ?)", JSON.stringify(result));
  }

  /** The outcome, once (the server popped it); null while pending. */
  takeDriveResult(sessionId: string, now = Date.now()): Record<string, unknown> | null {
    if (this.#row(`drive:${sessionId}`, now) === null) return null;
    const row = this.#sql.exec<{ result: string }>("SELECT result FROM drive_result").toArray()[0];
    if (row === undefined) return null;
    this.#sql.exec("DELETE FROM drive_result");
    return JSON.parse(row.result) as Record<string, unknown>;
  }

  // --- One redirect -------------------------------------------------------------------------

  async startFlow(state: string, flow: Flow, now = Date.now()): Promise<void> {
    await this.#reset(`oauth:${state}`, now, { flow: JSON.stringify(flow) });
  }

  /** The flow `state` began, once: a callback replayed finds nothing. */
  takeFlow(state: string, now = Date.now()): Flow | null {
    const row = this.#row(`oauth:${state}`, now);
    if (row?.flow == null) return null;
    this.#sql.exec("UPDATE handoff SET flow = NULL");
    return JSON.parse(row.flow) as Flow;
  }

  /** The TTL is up: nothing is left, not even the schema, so the object stops existing. */
  override async alarm(): Promise<void> {
    this.#keys = null;
    await this.ctx.storage.deleteAll();
    this.#dropped = true;
  }
}
