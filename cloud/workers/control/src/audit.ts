// OrgDO's audit log beyond the hot window (RFC 0001 §13.3, implementation plan §9): the hash
// chain, shipped every hour to the jurisdiction's write-once R2 bucket; the window pruned to
// 90 days of what the archive holds; and the archive verified against the chain.
//
// Bucket layout (the audit bucket, under its bucket lock):
//   chain/{org_id}/{from:016}.json   rows from..to of OrgDO's chain, the hash they chain from
//                                    (prev) and the one they end at (head): FORMAT below
//
// An object is keyed by its first row only, so a retry after a crash finds the object it
// wrote and takes it, instead of writing one that overlaps it; the lock refuses an overwrite
// anyway. The state is audit_archive's one row: archived_seq and head (what the bucket holds,
// so what the window may drop), pruned_seq and pruned_head (where the window now starts), and
// verified_seq and verified_head (how far the verifier has recomputed the bucket's chain).

import { createHash } from "node:crypto";
import { log } from "./log.ts";

/** The audit chain's first `prev`: 64 zeros. */
export const GENESIS = "0".repeat(64);
export const FORMAT = "swarm-audit-archive/1";
export const ARCHIVE_EVERY_MS = 60 * 60 * 1000;
export const VERIFY_EVERY_MS = 24 * 60 * 60 * 1000;
/** The hot window (plan §9): a row older than this goes from OrgDO once the archive has it. */
export const WINDOW_MS = 90 * 24 * 60 * 60 * 1000;
/** Rows per object, and objects per alarm: the alarm comes back for the rest. */
export const BATCH_ROWS = 5_000;
export const BATCHES_PER_RUN = 10;
export const VERIFY_OBJECTS_PER_RUN = 50;

export const COLUMNS = ["seq", "category", "action", "detail", "actor", "at", "prev", "hash", "source"] as const;

// Types, not interfaces: SqlStorage rows need an index signature.
export type AuditRow = {
  seq: number; category: string; action: string; detail: string; actor: string | null; at: number; prev: string; hash: string;
};
type Stored = AuditRow & { source: string };
type State = {
  archived_seq: number; head: string; pruned_seq: number; pruned_head: string; verified_seq: number; verified_head: string;
};

/** One object of the chain. */
export interface Batch {
  readonly format: string;
  readonly org_id: string;
  readonly from: number;
  readonly to: number;
  readonly prev: string;
  readonly head: string;
  readonly columns: readonly string[];
  readonly rows: readonly (readonly unknown[])[];
}

/** The hash of one audit row, chained to the one before it. Canonical JSON: an array, so no key order. */
export function auditHash(prev: string, row: Omit<AuditRow, "prev" | "hash">): string {
  const body = JSON.stringify([row.seq, row.category, row.action, row.detail, row.actor, row.at]);
  return createHash("sha256").update(`${prev}\n${body}`).digest("hex");
}

const pad = (n: number) => String(n).padStart(16, "0");
export const chainKey = (orgId: string, from: number) => `chain/${orgId}/${pad(from)}.json`;
const sha256 = (text: string) => createHash("sha256").update(text).digest("hex");

/** The archive or the window does not chain where it must: alerted on, and nothing moves past it. */
export class ArchiveBrokenError extends Error {
  override name = "ArchiveBrokenError";
}

/**
 * Where `rows` break the chain that starts at (`seq`, `prev`): the first row out of sequence,
 * not linked to the one before, or whose hash is not its own; null if none does.
 */
export function breakIn(rows: Iterable<AuditRow>, seq: number, prev: string): number | null {
  for (const row of rows) {
    if (row.seq !== seq + 1 || row.prev !== prev || auditHash(row.prev, row) !== row.hash) return row.seq;
    seq = row.seq;
    prev = row.hash;
  }
  return null;
}

const asRow = (r: readonly unknown[]): AuditRow => ({
  seq: r[0] as number, category: r[1] as string, action: r[2] as string, detail: r[3] as string,
  actor: r[4] as string | null, at: r[5] as number, prev: r[6] as string, hash: r[7] as string,
});

export class AuditArchive {
  constructor(
    private readonly sql: SqlStorage,
    private readonly storage: DurableObjectStorage,
    private readonly bucket: R2Bucket,
    private readonly orgId: string,
  ) {}

  state(): State {
    return this.sql.exec<State>(
      "SELECT archived_seq, head, pruned_seq, pruned_head, verified_seq, verified_head FROM audit_archive",
    ).one();
  }

  /**
   * Write the rows past archived_seq to the bucket, BATCH_ROWS to an object, and move
   * archived_seq past each once the bucket has it. Returns how many objects it took or wrote,
   * and whether rows remain. Throws {@link ArchiveBrokenError} if the window's chain is broken
   * or the bucket holds another object where the next must go.
   */
  async ship(): Promise<{ objects: number; more: boolean }> {
    let objects = 0;
    while (objects < BATCHES_PER_RUN) {
      const { archived_seq: from, head } = this.state();
      const rows = this.sql.exec<Stored>(
        `SELECT ${COLUMNS.join(", ")} FROM audit WHERE seq > ? ORDER BY seq LIMIT ?`, from, BATCH_ROWS,
      ).toArray();
      const last = rows.at(-1);
      if (last === undefined) return { objects, more: false };
      const key = chainKey(this.orgId, from + 1);
      const found = await this.bucket.get(key);
      let to = last.seq;
      let end = last.hash;
      if (found !== null) {
        // Written by a run that stopped before it moved archived_seq: take it if it is ours.
        const batch = await found.json<Batch>();
        const ours = this.sql.exec<Stored>(
          `SELECT ${COLUMNS.join(", ")} FROM audit WHERE seq BETWEEN ? AND ? ORDER BY seq`, from + 1, batch.to,
        ).toArray();
        const same = batch.from === from + 1 && batch.prev === head && batch.rows.length === ours.length
          && batch.rows.every((r, i) => JSON.stringify(r) === JSON.stringify(COLUMNS.map((c) => ours[i]?.[c])));
        if (!same) {
          log("audit_archive_conflict", { org_id: this.orgId, seq: from + 1 });
          throw new ArchiveBrokenError(`the bucket holds another object at ${String(from + 1)}`);
        }
        to = batch.to;
        end = batch.head;
      } else {
        // Never archive a broken chain: the archive is the evidence it was not changed.
        const broken = breakIn(rows, from, head);
        if (broken !== null) {
          log("audit_chain_broken", { org_id: this.orgId, seq: broken });
          throw new ArchiveBrokenError(`the chain breaks at ${String(broken)}`);
        }
        const batch: Batch = {
          format: FORMAT, org_id: this.orgId, from: from + 1, to, prev: head, head: end,
          columns: COLUMNS, rows: rows.map((r) => COLUMNS.map((c) => r[c])),
        };
        const body = JSON.stringify(batch);
        await this.bucket.put(key, body, { sha256: sha256(body), httpMetadata: { contentType: "application/json" } });
      }
      this.sql.exec("UPDATE audit_archive SET archived_seq = ?, head = ?", to, end);
      objects++;
    }
    return { objects, more: this.sql.exec("SELECT 1 FROM audit WHERE seq > ? LIMIT 1", this.state().archived_seq).toArray().length > 0 };
  }

  /**
   * Drop the window's oldest rows: the unbroken run from its start of rows the archive holds
   * and older than WINDOW_MS. A run, so the window always starts right after pruned_seq.
   */
  prune(now: number): number {
    const { archived_seq: archived, pruned_seq: pruned } = this.state();
    const kept = this.sql.exec<{ seq: number | null }>("SELECT min(seq) AS seq FROM audit WHERE at >= ?", now - WINDOW_MS).one().seq;
    const upTo = Math.min(archived, kept === null ? Number.POSITIVE_INFINITY : kept - 1);
    if (upTo <= pruned) return 0;
    const last = this.sql.exec<{ hash: string }>("SELECT hash FROM audit WHERE seq = ?", upTo).one();
    this.storage.transactionSync(() => {
      this.sql.exec("DELETE FROM audit WHERE seq <= ?", upTo);
      this.sql.exec("UPDATE audit_archive SET pruned_seq = ?, pruned_head = ?", upTo, last.hash);
    });
    return upTo - pruned;
  }

  /**
   * Recompute the bucket's chain from where the last run stopped, at most
   * VERIFY_OBJECTS_PER_RUN objects: each object's rows, and its link to the one before.
   * Returns whether it holds, how far it has got, and whether objects remain.
   */
  async verify(): Promise<{ ok: boolean; verifiedSeq: number; more: boolean }> {
    const state = this.state();
    let seq = state.verified_seq;
    let prev = state.verified_head;
    const listed = await this.bucket.list({
      prefix: `chain/${this.orgId}/`, startAfter: chainKey(this.orgId, seq), limit: VERIFY_OBJECTS_PER_RUN,
    });
    for (const object of listed.objects) {
      const body = await this.bucket.get(object.key);
      const batch = body === null ? null : await body.json<Batch>();
      const rows = batch?.rows.map(asRow) ?? [];
      const sound = batch !== null && object.key === chainKey(this.orgId, seq + 1) && batch.format === FORMAT
        && batch.org_id === this.orgId && batch.from === seq + 1 && batch.prev === prev
        && breakIn(rows, seq, prev) === null && rows.at(-1)?.seq === batch.to && rows.at(-1)?.hash === batch.head;
      if (!sound) {
        log("audit_archive_broken", { org_id: this.orgId, seq: seq + 1 });
        return { ok: false, verifiedSeq: seq, more: false };
      }
      seq = batch.to;
      prev = batch.head;
      this.sql.exec("UPDATE audit_archive SET verified_seq = ?, verified_head = ?", seq, prev);
    }
    // Where it has caught up, the bucket must reach where OrgDO says it does: archived_seq
    // moves only once the bucket has the object, so nothing short of it is missing by chance.
    if (!listed.truncated && (seq < state.archived_seq || (seq === state.archived_seq && prev !== state.head))) {
      log("audit_archive_broken", { org_id: this.orgId, seq });
      return { ok: false, verifiedSeq: seq, more: false };
    }
    return { ok: true, verifiedSeq: seq, more: listed.truncated };
  }
}
