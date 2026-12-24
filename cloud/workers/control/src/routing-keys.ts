// One workspace's routing key (RFC 0002 §9.3, contract swarm_contracts.routing): 32 random bytes
// every node of the org keys its Bloom filters with, and RouterDO tests a question's terms with.
// The scope is the org, which is what this codebase calls a workspace (OrgDO is its single
// writer): its nodes are the ones whose filters the router compares, and a key shared wider
// would let one org's key test another's filters.
//
// Sealed at routing_keys.key under the org's DEK, like the grant keys' private halves; the row
// is the key's id. One key is active. Rotation makes a new one and retires the old, whose sealed
// value is dropped: filters under it match nothing once the router stops reading them, so
// nothing needs it again. The key is handed only to NodeDO (to send to the node in
// `routing_key`) and RouterDO, by RPC, never logged, never in an outbox or an API answer.

import { toBase64 } from "@swarm/crypto";
import { log } from "./log.ts";
import type { OrgKeys } from "./keys.ts";

export const ROUTING_KEY_PLACE = "routing_keys.key";
/** The newest node_profile version this cloud reads, sent with the key. */
export const PROFILE_VERSION = 3;
/** OrgDO to NodeDO: the key rotated, send the node the new one. Carries the id only, never the key. */
export const ROUTING_KEY_EFFECT = "routing_key";

export interface RoutingKey {
  readonly keyId: string;
  /** 32 bytes, base64url without padding, as the `routing_key` frame carries it. */
  readonly key: string;
}

type Row = { key_id: string; state: string; key_enc: string | null; created_at: number; retired_at: number | null };

const b64url = (standard: string): string => standard.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

function newKeyId(): string {
  return `rk-${Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, "0")).join("")}`;
}

/** The OrgDO step that adds the table. */
export const ROUTING_KEYS_STEP = `CREATE TABLE routing_keys (
     key_id TEXT PRIMARY KEY,
     state TEXT NOT NULL CHECK (state IN ('active', 'retired')),
     key_enc TEXT,
     created_at INTEGER NOT NULL,
     retired_at INTEGER,
     CHECK ((state = 'active') = (key_enc IS NOT NULL))
   );
   CREATE UNIQUE INDEX routing_keys_one_active ON routing_keys (state) WHERE state = 'active';`;

export class RoutingKeys {
  private creating: Promise<void> | null = null;

  constructor(private readonly sql: SqlStorage, private readonly keys: OrgKeys) {}

  #active(): Row | undefined {
    return this.sql.exec<Row>("SELECT key_id, state, key_enc, created_at, retired_at FROM routing_keys WHERE state = 'active'").toArray()[0];
  }

  /** The active key's id without unwrapping anything, or null if the org has none yet. */
  activeId(): string | null {
    return this.#active()?.key_id ?? null;
  }

  /** A fresh key, sealed: generated from the CSPRNG, never in the clear outside this call's memory. */
  async #mint(): Promise<{ keyId: string; sealed: string }> {
    const keyId = newKeyId();
    const key = b64url(toBase64(crypto.getRandomValues(new Uint8Array(32))));
    return { keyId, sealed: await this.keys.seal(key, ROUTING_KEY_PLACE, { row: keyId }) };
  }

  /** The active key, made on first use. Concurrent first uses make one. */
  async active(): Promise<RoutingKey> {
    if (this.#active() === undefined) {
      this.creating ??= (async () => {
        try {
          const { keyId, sealed } = await this.#mint();
          // Checked again after the await: another call (or a rotation) may have made one meanwhile.
          if (this.#active() !== undefined) return;
          this.sql.exec("INSERT INTO routing_keys (key_id, state, key_enc, created_at) VALUES (?, 'active', ?, ?)", keyId, sealed, Date.now());
          log("routing_key_created", { key_id: keyId });
        } finally {
          this.creating = null;
        }
      })();
      await this.creating;
    }
    const row = this.#active();
    if (row?.key_enc == null) throw new Error("no active routing key");
    return { keyId: row.key_id, key: await this.keys.open(row.key_enc, ROUTING_KEY_PLACE, { row: row.key_id }) };
  }

  /**
   * A new key replaces the active one; the old is retired and its value dropped. `commit` runs
   * in the same synchronous transaction as the swap (OrgDO's effects to the router and nodes),
   * so no node or router can miss a rotation that happened. Returns the new id.
   */
  async rotate(transaction: (fn: () => void) => void, commit: (keyId: string) => void, now = Date.now()): Promise<string> {
    const { keyId, sealed } = await this.#mint();
    transaction(() => {
      this.sql.exec("UPDATE routing_keys SET state = 'retired', key_enc = NULL, retired_at = ? WHERE state = 'active'", now);
      this.sql.exec("INSERT INTO routing_keys (key_id, state, key_enc, created_at) VALUES (?, 'active', ?, ?)", keyId, sealed, now);
      commit(keyId);
    });
    log("routing_key_rotated", { key_id: keyId });
    return keyId;
  }

  /** Every key's id, state and times, newest first: never a value. */
  listing(): { key_id: string; state: string; created_at: number; retired_at: number | null }[] {
    return this.sql.exec<Row>("SELECT key_id, state, created_at, retired_at FROM routing_keys ORDER BY created_at DESC, key_id").toArray()
      .map((r) => ({ key_id: r.key_id, state: r.state, created_at: r.created_at, retired_at: r.retired_at }));
  }
}
