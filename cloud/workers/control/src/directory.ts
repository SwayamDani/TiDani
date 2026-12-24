// The directory (RFC 0001 §5.2, implementation plan P7.1): D1 account_index and org_index,
// global and free of plaintext PII. An email is found by its blind index, HMAC-SHA256 under
// EMAIL_INDEX_KEY (a secret of control's, 32 bytes in hex) of the normalised address; the
// row names the account's object and its jurisdiction, and the one org it is in.

import { blindIndex, fromHex } from "@swarm/crypto";

export type Jurisdiction = "default" | "eu" | "fedramp";

export interface AccountRow {
  readonly user_id: string;
  readonly jurisdiction: Jurisdiction;
  readonly org_id: string | null;
  readonly status: "active" | "deleted_grace";
}

export interface OrgRow {
  readonly org_id: string;
  readonly owner_user_id: string | null;
  readonly jurisdiction: Jurisdiction;
  readonly status: "active" | "suspended";
  readonly plan: string | null;
}

/** An object namespace in `jur` (§5.3): the default one, or its jurisdictional subnamespace. */
export function ns<T extends Rpc.DurableObjectBranded | undefined>(b: DurableObjectNamespace<T>, jur: Jurisdiction): DurableObjectNamespace<T> {
  return jur === "default" ? b : b.jurisdiction(jur);
}

/** The address as the server compared it: lower-cased (pydantic's EmailStr, then `.lower()`). */
export function normalizeEmail(email: string): string {
  return email.trim().toLowerCase();
}

let indexKey: { hex: string; key: Uint8Array<ArrayBuffer> } | null = null;

/** The blind index of `email`. Throws if EMAIL_INDEX_KEY is not 32 bytes of hex: nothing can be found without it. */
export async function emailIndex(env: Pick<Env, "EMAIL_INDEX_KEY">, email: string): Promise<string> {
  const hex = env.EMAIL_INDEX_KEY ?? "";
  if (indexKey?.hex !== hex) {
    const key = /^[0-9a-f]{64}$/i.test(hex) ? fromHex(hex) : null;
    if (key === null) throw new Error("EMAIL_INDEX_KEY must be 32 bytes in hex");
    indexKey = { hex, key };
  }
  return blindIndex(indexKey.key, normalizeEmail(email));
}

const ACCOUNT_COLUMNS = "user_id, jurisdiction, org_id, status";

export async function accountByIndex(db: D1Database, bidx: string): Promise<AccountRow | null> {
  return db.prepare(`SELECT ${ACCOUNT_COLUMNS} FROM account_index WHERE email_bidx = ?`).bind(bidx).first<AccountRow>();
}

export async function accountById(db: D1Database, userId: string): Promise<AccountRow | null> {
  return db.prepare(`SELECT ${ACCOUNT_COLUMNS} FROM account_index WHERE user_id = ?`).bind(userId).first<AccountRow>();
}

/** Index a new account. False if the email (or the id) is already indexed: one email, one account (§7.1). */
export async function indexAccount(db: D1Database, row: { bidx: string; userId: string; jurisdiction: Jurisdiction }): Promise<boolean> {
  const result = await db.prepare(
    "INSERT INTO account_index (email_bidx, user_id, jurisdiction, created_at) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
  ).bind(row.bidx, row.userId, row.jurisdiction, Date.now()).run();
  return result.meta.changes === 1;
}

export async function orgById(db: D1Database, orgId: string): Promise<OrgRow | null> {
  return db.prepare("SELECT org_id, owner_user_id, jurisdiction, status, plan FROM org_index WHERE org_id = ?").bind(orgId).first<OrgRow>();
}
