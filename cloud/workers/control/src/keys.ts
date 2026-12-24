// One scope's keys (RFC 0001 §8.1), the twin of server/src/services/keys.py for a single
// scope: an org's inside its OrgDO, or the platform's inside an AccountDO or PlatformDO (P7). the KEK, wrapped by the root (KMS, or MASTER_KEY in development), and
// DEKs per (subject, purpose), wrapped by the KEK with dekAad. Rows are the ones Postgres
// holds, so an imported org's keys unwrap here unchanged.
//
// The KEK is held in memory for at most an hour, then unwrapped again: about one KMS call
// per org per active hour, and CloudTrail sees the org at least that often. DEKs are held
// for as long as the object stays in memory. Nothing unwrapped is ever stored.

import {
  CryptoError, type DataKey, dekAad, KeyUnavailableError, openWith, PLATFORM, type PlaceName, placeAad, sealWith, unwrap, wrap,
} from "@swarm/crypto";
import { KmsRoot, MasterKeyRoot, type RootKey } from "@swarm/kms";
import { log } from "./log.ts";

const KEK_TTL_MS = 60 * 60 * 1000;

/** The root this deployment is configured with: KMS when KMS_KEY_ARNS is set, else MASTER_KEY. Throws if neither. */
export function rootFromEnv(env: Env): RootKey {
  const arns = env.KMS_KEY_ARNS.trim();
  if (arns !== "") {
    const accessKeyId = env.AWS_ACCESS_KEY_ID ?? "";
    const secretAccessKey = env.AWS_SECRET_ACCESS_KEY ?? "";
    if (accessKeyId === "" || secretAccessKey === "") throw new Error("KMS_KEY_ARNS is set but the AWS credentials are not");
    return new KmsRoot(arns, { accessKeyId, secretAccessKey }, {
      onFailure: (e) => { log("kms_call_failed", e); },
    });
  }
  const master = env.MASTER_KEY ?? "";
  if (master !== "") return new MasterKeyRoot(master);
  throw new Error("no key root: set KMS_KEY_ARNS (and the AWS credentials) or, in development, MASTER_KEY");
}

type KekRow = { version: number; wrapped: string };
type DekRow = { id: string; subject: string; purpose: string; kek_version: number; wrapped: string };

/**
 * Where a scope's wrapped KEKs live: an org's in its OrgDO's own `kek` table; the platform
 * scope's in D1 `platform_keys` (implementation plan §9), so every account's object can
 * reach it without a singleton in the way.
 */
export interface KekStore {
  byVersion(version: number): Promise<KekRow | undefined>;
  active(): Promise<KekRow | undefined>;
  /** Store `row` as the active KEK unless one is active already; returns the one that is. */
  insertActive(row: KekRow): Promise<KekRow>;
  maxVersion(): Promise<number>;
}

/** An org's KEKs, in its own SQLite. */
export function sqlKekStore(sql: SqlStorage): KekStore {
  const active = () => sql.exec<KekRow>("SELECT version, wrapped FROM kek WHERE state = 'active'").toArray()[0];
  return {
    byVersion: (version) => Promise.resolve(sql.exec<KekRow>("SELECT version, wrapped FROM kek WHERE version = ?", version).toArray()[0]),
    active: () => Promise.resolve(active()),
    insertActive: (row) => {
      // The object is the only writer, and nothing awaits between the check and the insert.
      const found = active();
      if (found !== undefined) return Promise.resolve(found);
      sql.exec("INSERT INTO kek (version, wrapped, state, created_at) VALUES (?, ?, 'active', ?)", row.version, row.wrapped, Date.now());
      return Promise.resolve(row);
    },
    maxVersion: () => Promise.resolve(sql.exec<{ v: number | null }>("SELECT max(version) AS v FROM kek").one().v ?? 0),
  };
}

/** The platform scope's KEKs, in D1 `platform_keys`. Two isolates may race to make the first; the unique index keeps one. */
export function d1KekStore(db: D1Database): KekStore {
  const active = () => db.prepare("SELECT version, wrapped FROM platform_keys WHERE state = 'active'").first<KekRow>();
  return {
    byVersion: async (version) => (await db.prepare("SELECT version, wrapped FROM platform_keys WHERE version = ?").bind(version).first<KekRow>()) ?? undefined,
    active: async () => (await active()) ?? undefined,
    insertActive: async (row) => {
      await db.prepare("INSERT INTO platform_keys (version, wrapped, state, created_at) VALUES (?, ?, 'active', ?) ON CONFLICT DO NOTHING")
        .bind(row.version, row.wrapped, Date.now()).run();
      const found = await active();
      if (found === null) throw new KeyUnavailableError();
      return found;
    },
    maxVersion: async () => (await db.prepare("SELECT max(version) AS v FROM platform_keys").first<{ v: number | null }>())?.v ?? 0,
  };
}

/** Unwrapped KEKs, by scope and version, for an hour. An org's lives in its OrgDO; the platform's is shared per isolate. */
export class KekCache {
  readonly held = new Map<number, { key: Uint8Array<ArrayBuffer>; until: number }>();
  readonly pending = new Map<number, Promise<Uint8Array<ArrayBuffer>>>();
}

/** The platform KEK, unwrapped at most once an hour per isolate however many objects use it. */
export const PLATFORM_KEKS = new KekCache();

export class OrgKeys {
  private readonly deks = new Map<string, Promise<DataKey>>();
  private creatingKek: Promise<KekRow> | null = null;
  private readonly keks: KekStore;
  private readonly cache: KekCache;

  /**
   * `root` is called only when a KEK must be wrapped or unwrapped, so a misconfigured root
   * fails then. The KEKs are in `sql`'s `kek` table unless `options.keks` says where; the
   * DEKs are always in `sql`'s `data_keys`.
   */
  constructor(
    private readonly sql: SqlStorage, private readonly root: () => RootKey, readonly scope: string,
    options: { keks?: KekStore; cache?: KekCache } = {},
  ) {
    this.keks = options.keks ?? sqlKekStore(sql);
    this.cache = options.cache ?? new KekCache();
  }

  /** The KEK at `version`, unwrapped by the root (cached for an hour). */
  private async kekAt(version: number, wrapped: string): Promise<Uint8Array<ArrayBuffer>> {
    const held = this.cache.held.get(version);
    if (held !== undefined && Date.now() < held.until) return held.key;
    let pending = this.cache.pending.get(version);
    if (pending === undefined) {
      pending = this.root().unwrap(wrapped, { scope: this.scope, version });
      this.cache.pending.set(version, pending);
      // A failure is not cached; a success is, until its hour is up.
      pending.then(
        (key) => { this.cache.held.set(version, { key, until: Date.now() + KEK_TTL_MS }); },
        () => undefined,
      ).finally(() => this.cache.pending.delete(version));
    }
    return pending;
  }

  private async kekByVersion(version: number): Promise<Uint8Array<ArrayBuffer>> {
    const row = await this.keks.byVersion(version);
    if (row === undefined) throw new KeyUnavailableError();
    return this.kekAt(row.version, row.wrapped);
  }

  /** The active KEK's row, created (version 1) if this scope has none. One creation at a time. */
  private async activeKek(create: boolean): Promise<KekRow> {
    const row = await this.keks.active();
    if (row !== undefined) return row;
    if (!create) throw new KeyUnavailableError();
    this.creatingKek ??= (async () => {
      try {
        const version = 1 + await this.keks.maxVersion();
        const key = crypto.getRandomValues(new Uint8Array(32));
        const wrapped = await this.root().wrap(key, { scope: this.scope, version });
        const stored = await this.keks.insertActive({ version, wrapped });
        if (stored.version === version && stored.wrapped === wrapped) {
          this.cache.held.set(version, { key, until: Date.now() + KEK_TTL_MS });
          log(this.scope === PLATFORM ? "platform_kek_created" : "org_kek_created", { version });
        }
        return stored;
      } finally {
        this.creatingKek = null;
      }
    })();
    return this.creatingKek;
  }

  /** The DEK for (`subject`, `purpose`), created under the active KEK if there is none. */
  dataKey(purpose: string, subject = ""): Promise<DataKey> {
    const cacheKey = `${subject}\u0000${purpose}`;
    let pending = this.deks.get(cacheKey);
    if (pending === undefined) {
      pending = this.loadDataKey(purpose, subject);
      this.deks.set(cacheKey, pending);
      pending.catch(() => this.deks.delete(cacheKey));
    }
    return pending;
  }

  private async loadDataKey(purpose: string, subject: string): Promise<DataKey> {
    const find = () => this.sql.exec<DekRow>(
      "SELECT id, subject, purpose, kek_version, wrapped FROM data_keys WHERE subject = ? AND purpose = ?", subject, purpose,
    ).toArray()[0];
    const found = find();
    if (found !== undefined) return this.unwrapRow(found);
    const kek = await this.activeKek(true);
    const id = crypto.randomUUID();
    const key = crypto.getRandomValues(new Uint8Array(32));
    const wrapped = await wrap(await this.kekAt(kek.version, kek.wrapped), key, dekAad(id, this.scope, subject, purpose, kek.version));
    // Another call may have created it while this one awaited the root: keep the first.
    const raced = find();
    if (raced !== undefined) return this.unwrapRow(raced);
    this.sql.exec(
      "INSERT INTO data_keys (id, subject, purpose, kek_version, wrapped, created_at) VALUES (?, ?, ?, ?, ?, ?)",
      id, subject, purpose, kek.version, wrapped, Date.now(),
    );
    return { id, scope: this.scope, subject, purpose, key };
  }

  /** The DEK a ciphertext names. Throws {@link KeyUnavailableError}. */
  async dataKeyById(id: string): Promise<DataKey> {
    const row = this.sql.exec<DekRow>("SELECT id, subject, purpose, kek_version, wrapped FROM data_keys WHERE id = ?", id).toArray()[0];
    if (row === undefined) throw new KeyUnavailableError();
    return this.unwrapRow(row);
  }

  private async unwrapRow(row: DekRow): Promise<DataKey> {
    const kek = await this.kekByVersion(row.kek_version);
    const key = await unwrap(kek, row.wrapped, dekAad(row.id, this.scope, row.subject, row.purpose, row.kek_version));
    return { id: row.id, scope: this.scope, subject: row.subject, purpose: row.purpose, key };
  }

  /** Seal `plaintext` at a place in this org's scope (sealed_places.json). */
  async seal(plaintext: string, place: PlaceName, at: { row: string; subject?: string }): Promise<string> {
    const aad = placeAad(place, { scope: this.scope, ...at });
    return sealWith(await this.dataKey(aad.purpose, aad.subject), plaintext, aad);
  }

  /** Open what {@link seal} sealed there. Throws CryptoError. */
  async open(ciphertext: string, place: PlaceName, at: { row: string; subject?: string }): Promise<string> {
    const aad = placeAad(place, { scope: this.scope, ...at });
    let dek: DataKey;
    try {
      dek = await this.dataKeyById(ciphertext.split(":")[1] ?? "");
    } catch (err) {
      if (err instanceof KeyUnavailableError) throw new CryptoError();
      throw err;
    }
    return openWith(dek, ciphertext, aad);
  }
}
