// The transactional outbox (RFC 0001 §7.2, implementation plan P4.4): how an object's
// state changes take effect elsewhere without cross-object transactions.
//
// An effect is a row written in the same synchronous pass, so the same SQLite transaction,
// as the change that causes it: it exists exactly when the change committed. The owner's
// alarm drains it: at least once, in seq order per target, so a receiver that keeps the
// highest (source, seq) it has applied drops every redelivery. A target that fails waits
// with exponential backoff, and holds back its later effects meanwhile, so order survives
// retries; other targets carry on. After MAX_ATTEMPTS an effect goes to outbox_dead, which
// is alerted on, and the target's later effects proceed.

import { log } from "./log.ts";

export const MAX_ATTEMPTS = 10;
/** Effects delivered per drain; the alarm comes straight back for the rest. */
export const DRAIN_BATCH = 100;
const BACKOFF_BASE_MS = 1_000;
const BACKOFF_MAX_MS = 15 * 60 * 1000;

/** What a receiver is handed. `source` and `seq` are its deduplication key. */
export interface Effect {
  readonly source: string;
  readonly seq: number;
  readonly kind: string;
  readonly payload: Record<string, unknown>;
}

/** Delivers one effect; throws (or rejects) if it was not applied. */
export type Deliver = (target: string, effect: Effect) => Promise<void> | void;

type Row = { seq: number; target: string; kind: string; payload: string; attempts: number };

/** The wait before attempt `attempts + 1`: doubling from 1 s to 15 min, with the upper half jittered. */
export function backoffMs(attempts: number, random = Math.random): number {
  const ceiling = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** Math.min(attempts, 30));
  return Math.round(ceiling / 2 + random() * (ceiling / 2));
}

export class Outbox {
  constructor(private readonly sql: SqlStorage, private readonly source: string) {}

  /** Record an effect for `target`. Call it inside the change's transaction. */
  enqueue(target: string, kind: string, payload: Record<string, unknown>, now = Date.now()): number {
    return this.sql.exec<{ seq: number }>(
      "INSERT INTO outbox (target, kind, payload, attempts, next_at, created_at) VALUES (?, ?, ?, 0, ?, ?) RETURNING seq",
      target, kind, JSON.stringify(payload), now, now,
    ).one().seq;
  }

  /** When the next effect is due (only a target's oldest can be), or null if none is waiting. */
  nextDue(): number | null {
    return this.sql.exec<{ at: number | null }>(
      "SELECT min(next_at) AS at FROM outbox o WHERE seq = (SELECT min(seq) FROM outbox WHERE target = o.target)",
    ).one().at;
  }

  /**
   * Deliver what is due at `now`, oldest first, at most DRAIN_BATCH. Returns how many were
   * delivered, retried and given up on.
   */
  async drain(deliver: Deliver, now = Date.now()): Promise<{ delivered: number; retried: number; dead: number }> {
    const rows = this.sql.exec<Row>(
      "SELECT seq, target, kind, payload, attempts FROM outbox ORDER BY seq LIMIT ?", DRAIN_BATCH,
    ).toArray();
    const held = new Set<string>();
    const counts = { delivered: 0, retried: 0, dead: 0 };
    for (const row of rows) {
      if (held.has(row.target)) continue;
      const head = this.sql.exec<{ seq: number; next_at: number }>(
        "SELECT seq, next_at FROM outbox WHERE target = ? ORDER BY seq LIMIT 1", row.target,
      ).toArray()[0];
      // Only a target's oldest effect may go, and only once it is due: its later effects never
      // overtake one that is waiting out a backoff.
      if (head?.seq !== row.seq || head.next_at > now) {
        held.add(row.target);
        continue;
      }
      const effect: Effect = { source: this.source, seq: row.seq, kind: row.kind, payload: JSON.parse(row.payload) as Record<string, unknown> };
      try {
        await deliver(row.target, effect);
        this.sql.exec("DELETE FROM outbox WHERE seq = ?", row.seq);
        counts.delivered++;
      } catch (err) {
        const attempts = row.attempts + 1;
        const error = err instanceof Error ? err.name : typeof err;
        if (attempts >= MAX_ATTEMPTS) {
          this.sql.exec(
            "INSERT INTO outbox_dead (seq, target, kind, payload, attempts, error, dead_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            row.seq, row.target, row.kind, row.payload, attempts, error, now,
          );
          this.sql.exec("DELETE FROM outbox WHERE seq = ?", row.seq);
          log("outbox_dead", { source: this.source, seq: row.seq, target_kind: row.target.split(":")[0] ?? "", kind: row.kind, error_type: error });
          counts.dead++;
        } else {
          this.sql.exec("UPDATE outbox SET attempts = ?, next_at = ? WHERE seq = ?", attempts, now + backoffMs(attempts), row.seq);
          counts.retried++;
        }
        held.add(row.target);
      }
    }
    return counts;
  }

  /** For operators and alerts: what is waiting, how long the oldest has waited, and how many gave up. */
  stats(now = Date.now()): { pending: number; oldestMs: number | null; dead: number } {
    const p = this.sql.exec<{ n: number; oldest: number | null }>("SELECT count(*) AS n, min(created_at) AS oldest FROM outbox").one();
    const dead = this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM outbox_dead").one().n;
    return { pending: p.n, oldestMs: p.oldest === null ? null : now - p.oldest, dead };
  }
}

/**
 * The receiving side: whether (`source`, `seq`) is new, recording it if so. A receiver
 * calls it in the same synchronous pass as applying the effect, so the two commit together.
 * Needs `CREATE TABLE inbox (source TEXT PRIMARY KEY, seq INTEGER NOT NULL)`.
 */
export function firstDelivery(sql: SqlStorage, effect: Pick<Effect, "source" | "seq">): boolean {
  const last = sql.exec<{ seq: number }>("SELECT seq FROM inbox WHERE source = ?", effect.source).toArray()[0]?.seq ?? 0;
  if (effect.seq <= last) return false;
  sql.exec(
    "INSERT INTO inbox (source, seq) VALUES (?, ?) ON CONFLICT (source) DO UPDATE SET seq = excluded.seq",
    effect.source, effect.seq,
  );
  return true;
}
