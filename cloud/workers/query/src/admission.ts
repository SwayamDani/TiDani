// AdmissionDO (RFC 0001 implementation plan P6.6): one per GPU backend, `admission:{host}`.
//
// Every question asks for a slot before its pipeline starts, and gives it back at its end.
// The limits are the orchestrator's: ADMISSION_MAX_SESSIONS in all (SWARM_MAX_SESSIONS, 64)
// and ADMISSION_MAX_SESSIONS_PER_ORG for one org (SWARM_MAX_SESSIONS_PER_ORG, 8), so one
// workspace's burst waits for its own slots and cannot starve the others. When a slot frees,
// the waiter whose org has the fewest questions running goes next, the longest waiting first
// among equals: fair queuing with every org weighted alike (the plan's "weighted" needs a
// weight per plan, which nothing defines yet). Waiting counts against the question's deadline: one not admitted by
// then is told so, and its QueryDO ends it with deadline_exceeded.
//
// A slot is a lease in SQLite that expires at its question's deadline (plus grace), so a
// restart keeps the counts and a QueryDO that died without giving its slot back holds it no
// longer than its question could have run. Waiters are live calls, in memory: a restart fails
// them, and each QueryDO asks again.

import { DurableObject } from "cloudflare:workers";

/** A lease outlives its question's deadline by this much, for the question's own end to give it back. */
export const LEASE_GRACE_MS = 10_000;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export type Admission = "admitted" | "deadline";

/** AdmissionDO's RPC surface, called only by QueryDO. */
export interface AdmissionRpc {
  /** A slot for `sid`, waiting for one at most until `deadlineAt`. Idempotent for a question holding one. */
  admit(orgId: string, sid: string, deadlineAt: number): Promise<Admission>;
  /** The question's slot back, or its wait given up. Idempotent. */
  release(orgId: string, sid: string): Promise<void>;
}

interface Waiter {
  readonly orgId: string;
  readonly sid: string;
  readonly deadlineAt: number;
  readonly since: number;
  readonly settle: (a: Admission) => void;
  readonly timer: ReturnType<typeof setTimeout>;
}

function limit(value: string | undefined, fallback: number): number {
  const n = Number(value);
  return Number.isInteger(n) && n > 0 ? n : fallback;
}

export class AdmissionDO extends DurableObject<Env> implements AdmissionRpc {
  readonly #waiting = new Map<string, Waiter>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.storage.sql.exec(
      "CREATE TABLE IF NOT EXISTS leases (sid TEXT PRIMARY KEY, org_id TEXT NOT NULL, expires_at INTEGER NOT NULL)",
    );
    ctx.storage.sql.exec("CREATE INDEX IF NOT EXISTS leases_org ON leases (org_id)");
  }

  get #maxTotal(): number {
    return limit(this.env.ADMISSION_MAX_SESSIONS, 64);
  }

  get #maxPerOrg(): number {
    return limit(this.env.ADMISSION_MAX_SESSIONS_PER_ORG, 8);
  }

  /** The leases still live, by org; expired ones are dropped on the way. */
  #running(): Map<string, number> {
    const sql = this.ctx.storage.sql;
    sql.exec("DELETE FROM leases WHERE expires_at <= ?", Date.now());
    const byOrg = new Map<string, number>();
    for (const row of sql.exec<{ org_id: string; n: number }>("SELECT org_id, count(*) AS n FROM leases GROUP BY org_id")) {
      byOrg.set(row.org_id, row.n);
    }
    return byOrg;
  }

  #fits(running: Map<string, number>, orgId: string): boolean {
    const total = Array.from(running.values()).reduce((a, b) => a + b, 0);
    return total < this.#maxTotal && (running.get(orgId) ?? 0) < this.#maxPerOrg;
  }

  #lease(orgId: string, sid: string, deadlineAt: number): void {
    this.ctx.storage.sql.exec(
      "INSERT INTO leases (sid, org_id, expires_at) VALUES (?, ?, ?) ON CONFLICT (sid) DO NOTHING", sid, orgId, deadlineAt + LEASE_GRACE_MS,
    );
  }

  async admit(orgId: string, sid: string, deadlineAt: number): Promise<Admission> {
    if (!UUID.test(orgId) || !UUID.test(sid)) throw new RangeError("not a canonical id");
    const key = `${orgId}:${sid}`;
    const held = this.ctx.storage.sql.exec<{ org_id: string }>("SELECT org_id FROM leases WHERE sid = ?", sid).toArray()[0];
    if (held !== undefined) {
      if (held.org_id !== orgId) throw new Error("not this question");
      return "admitted";
    }
    if (Date.now() >= deadlineAt) return "deadline";
    this.#settle(key, "deadline"); // a repeated ask replaces the earlier wait
    // Every ask joins the queue, and the queue fills what is free at once: one rule for who goes first.
    const admitted = new Promise<Admission>((resolve) => {
      const timer = setTimeout(() => { this.#settle(key, "deadline"); }, Math.max(0, deadlineAt - Date.now()));
      this.#waiting.set(key, { orgId, sid, deadlineAt, since: Date.now(), settle: resolve, timer });
    });
    this.#admitWaiting();
    await this.#wake();
    return admitted;
  }

  async release(orgId: string, sid: string): Promise<void> {
    if (!UUID.test(orgId) || !UUID.test(sid)) throw new RangeError("not a canonical id");
    this.ctx.storage.sql.exec("DELETE FROM leases WHERE sid = ? AND org_id = ?", sid, orgId);
    this.#settle(`${orgId}:${sid}`, "deadline");
    this.#admitWaiting();
    await this.#wake();
  }

  #settle(key: string, a: Admission): void {
    const w = this.#waiting.get(key);
    if (w === undefined) return;
    clearTimeout(w.timer);
    this.#waiting.delete(key);
    w.settle(a);
  }

  /** Fill every free slot, fairest first: the org with the fewest running, then the longest waiting. */
  #admitWaiting(): void {
    for (;;) {
      const running = this.#running();
      const next = Array.from(this.#waiting.values())
        .filter((w) => this.#fits(running, w.orgId))
        .sort((a, b) => (running.get(a.orgId) ?? 0) - (running.get(b.orgId) ?? 0) || a.since - b.since)[0];
      if (next === undefined) return;
      this.#lease(next.orgId, next.sid, next.deadlineAt);
      this.#settle(`${next.orgId}:${next.sid}`, "admitted");
    }
  }

  /** While anyone waits, an alarm at the earliest lease expiry frees what a dead QueryDO held. */
  async #wake(): Promise<void> {
    if (this.#waiting.size === 0) return;
    const earliest = this.ctx.storage.sql.exec<{ at: number | null }>("SELECT min(expires_at) AS at FROM leases").toArray()[0]?.at;
    if (earliest !== null && earliest !== undefined) await this.ctx.storage.setAlarm(earliest);
  }

  override async alarm(): Promise<void> {
    this.#admitWaiting();
    await this.#wake();
  }
}
