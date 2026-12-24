// The audit archive (audit.ts) in workerd, against a local R2 bucket: OrgDO's chain shipped
// a batch to an object, a crashed run's object taken rather than overwritten, the window
// pruned to what is archived and older than 90 days, and the bucket's chain verified.

import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { beforeEach, describe, expect, it } from "vitest";
import {
  ARCHIVE_EVERY_MS, ArchiveBrokenError, AuditArchive, type Batch, BATCH_ROWS, BATCHES_PER_RUN, chainKey, GENESIS, WINDOW_MS,
} from "../src/audit.ts";
import { auditHash, type OrgDO } from "../src/org.ts";

let ORG: string;
let OWNER: string;
let org: DurableObjectStub<OrgDO>;

beforeEach(async () => {
  // Each test an org of its own, so a prefix of its own in the bucket.
  ORG = crypto.randomUUID();
  OWNER = crypto.randomUUID();
  org = env.ORG.getByName(`org:${ORG}`);
  await org.create(ORG, { name: "Acme", ownerUserId: OWNER });
});

/** One audited change through OrgDO's own code (a team made): one row on its chain. */
async function audited(): Promise<void> {
  const r = await org.admin(ORG, { userId: OWNER, email: "owner@x.test" }, { op: "teams.create", body: { name: `t-${crypto.randomUUID()}` } });
  expect(r.status).toBe(200);
}

const DAY = 24 * 60 * 60 * 1000;

/** Run `body` with the object's storage and an archive over it, as only its own code could. */
function inside<T>(body: (a: AuditArchive, s: DurableObjectStorage) => T | Promise<T>): Promise<T> {
  return runInDurableObject(org, (_i: OrgDO, state) => body(new AuditArchive(state.storage.sql, state.storage, env.AUDIT, ORG), state.storage));
}

/** Append `n` rows to the chain at time `at`, as OrgDO's #audit would. */
function append(n: number, at = Date.now()): Promise<void> {
  return inside((_a, s) => {
    const last = s.sql.exec<{ seq: number; hash: string }>("SELECT seq, hash FROM audit ORDER BY seq DESC LIMIT 1").toArray()[0];
    const start = s.sql.exec<{ pruned_seq: number; pruned_head: string }>("SELECT pruned_seq, pruned_head FROM audit_archive").one();
    let seq = last?.seq ?? start.pruned_seq;
    let prev = last?.hash ?? start.pruned_head;
    for (let i = 0; i < n; i++) {
      const row = { seq: ++seq, category: "security", action: "x", detail: JSON.stringify({ i }), actor: null, at };
      const hash = auditHash(prev, row);
      s.sql.exec("INSERT INTO audit (seq, category, action, detail, actor, at, prev, hash) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        row.seq, row.category, row.action, row.detail, row.actor, row.at, prev, hash);
      prev = hash;
    }
  });
}

/** Make org_created, the only row, as old as the epoch: its hash recomputed, as if written then. */
function ageGenesis(): Promise<void> {
  return inside((_a, s) => {
    const row = s.sql.exec<{ seq: number; category: string; action: string; detail: string; actor: string | null }>(
      "SELECT seq, category, action, detail, actor FROM audit WHERE seq = 1").one();
    s.sql.exec("DROP TRIGGER audit_no_update");
    s.sql.exec("UPDATE audit SET at = 0, hash = ? WHERE seq = 1", auditHash(GENESIS, { ...row, at: 0 }));
  });
}

/** Have the alarm due now: the timers at 0, the alarm set. */
function due(...timers: string[]): Promise<void> {
  const at = Date.now() + 1_000;
  return runInDurableObject(org, async (_i: OrgDO, s) => {
    for (const name of timers) s.storage.sql.exec("INSERT INTO timers (name, at) VALUES (?, 0) ON CONFLICT (name) DO UPDATE SET at = 0", name);
    await s.storage.setAlarm(at);
  });
}

const keys = async () => (await env.AUDIT.list({ prefix: `chain/${ORG}/` })).objects.map((o) => o.key);
const batch = async (from: number) => (await env.AUDIT.get(chainKey(ORG, from)))?.json<Batch>();

describe("ship", () => {
  it("writes the rows past archived_seq to one object, chained, and moves archived_seq", async () => {
    await append(3);
    expect(await inside((a) => a.ship())).toEqual({ objects: 1, more: false });
    const b = await batch(1);
    expect(b).toMatchObject({ format: "swarm-audit-archive/1", org_id: ORG, from: 1, to: 4, prev: GENESIS });
    expect(b?.rows.map((r) => r[2])).toEqual(["org_created", "x", "x", "x"]);
    const state = await inside((a) => a.state());
    expect(state).toMatchObject({ archived_seq: 4, head: b?.head });

    await append(2);
    await inside((a) => a.ship());
    expect(await keys()).toEqual([chainKey(ORG, 1), chainKey(ORG, 5)]);
    expect(await batch(5)).toMatchObject({ from: 5, to: 6, prev: b?.head });
    expect(await inside((a) => a.ship())).toEqual({ objects: 0, more: false });
  });

  it("takes the object a crashed run wrote instead of writing another, even with rows added since", async () => {
    await append(2);
    await inside((a) => a.ship());
    // As if the run had stopped after the put: archived_seq back where it was.
    await inside((_a, s) => {
      s.sql.exec("DROP TRIGGER audit_archive_forward");
      s.sql.exec("UPDATE audit_archive SET archived_seq = 0, head = ?", GENESIS);
    });
    await append(4);
    const before = await batch(1);
    await inside((a) => a.ship());
    expect(await batch(1)).toEqual(before);
    expect(await keys()).toEqual([chainKey(ORG, 1), chainKey(ORG, 4)]);
    expect(await batch(4)).toMatchObject({ from: 4, to: 7, prev: before?.head });
  });

  it("refuses an object that is not its rows, and moves nothing", async () => {
    await append(1);
    await env.AUDIT.put(chainKey(ORG, 1), JSON.stringify({ from: 1, to: 2, prev: GENESIS, head: "x", rows: [] }));
    await expect(inside((a) => a.ship())).rejects.toThrow(ArchiveBrokenError);
    expect((await inside((a) => a.state())).archived_seq).toBe(0);
  });

  it("never archives a broken chain", async () => {
    await append(2);
    await inside((_a, s) => {
      s.sql.exec("DROP TRIGGER audit_no_update");
      s.sql.exec("UPDATE audit SET detail = 'changed' WHERE seq = 2");
    });
    await expect(inside((a) => a.ship())).rejects.toThrow("breaks at 2");
    expect(await keys()).toEqual([]);
  });

  it("takes BATCH_ROWS to an object, BATCHES_PER_RUN objects a run", async () => {
    await append(BATCH_ROWS * 2);
    expect(await inside((a) => a.ship())).toEqual({ objects: 3, more: false });
    expect(await keys()).toEqual([chainKey(ORG, 1), chainKey(ORG, BATCH_ROWS + 1), chainKey(ORG, BATCH_ROWS * 2 + 1)]);
    expect(BATCHES_PER_RUN).toBeGreaterThan(3);
  });
});

describe("prune", () => {
  it("drops only the run of archived rows older than the window, and the chain goes on from it", async () => {
    const now = Date.now();
    await ageGenesis();
    // seq 1 (org_created) and 2–4 old, 5 recent, 6 old again: 6 stays, behind 5.
    await inside((_a, s) => s.sql.exec("DELETE FROM audit WHERE seq > 1"));
    await append(3, now - WINDOW_MS - DAY);
    await append(1, now);
    await append(1, now - WINDOW_MS - DAY);
    expect(await inside((a) => a.prune(now))).toBe(0); // nothing archived yet
    await inside((a) => a.ship());
    // Archived but only partly: the window stops at archived_seq.
    await append(1, now - WINDOW_MS - DAY);
    expect(await inside((a) => a.prune(now))).toBe(4);
    const state = await inside((a) => a.state());
    expect(state.pruned_seq).toBe(4);
    expect(await inside((_a, s) => s.sql.exec<{ seq: number }>("SELECT seq FROM audit ORDER BY seq").toArray().map((r) => r.seq))).toEqual([5, 6, 7]);
    expect(await org.verifyAudit(ORG)).toMatchObject({ ok: true, rows: 3, brokenAt: null });
    // A new row chains on as before, and a row the archive lacks can't be dropped.
    await audited();
    expect((await org.verifyAudit(ORG)).ok).toBe(true);
    await expect(inside((_a, s) => s.sql.exec("DELETE FROM audit WHERE seq = 8"))).rejects.toThrow("until archived");
  });

  it("an emptied window chains the next row to the last one pruned", async () => {
    const now = Date.now();
    await ageGenesis();
    await inside((a) => a.ship());
    expect(await inside((a) => a.prune(now))).toBe(1);
    await audited();
    const rows = await inside((_a, s) => s.sql.exec<{ seq: number; prev: string }>("SELECT seq, prev FROM audit").toArray());
    expect(rows).toEqual([{ seq: 2, prev: (await inside((a) => a.state())).pruned_head }]);
    expect((await org.verifyAudit(ORG)).ok).toBe(true);
  });
});

describe("verify", () => {
  it("recomputes the bucket's chain from where it stopped, to OrgDO's head", async () => {
    await append(2);
    await inside((a) => a.ship());
    expect(await inside((a) => a.verify())).toEqual({ ok: true, verifiedSeq: 3, more: false });
    await append(2);
    await inside((a) => a.ship());
    expect(await inside((a) => a.verify())).toEqual({ ok: true, verifiedSeq: 5, more: false });
    expect(await inside((a) => a.verify())).toEqual({ ok: true, verifiedSeq: 5, more: false });
  });

  it("notices an object changed in the bucket", async () => {
    await append(2);
    await inside((a) => a.ship());
    const b = await batch(1);
    if (b === undefined) throw new Error("no object");
    await env.AUDIT.put(chainKey(ORG, 1), JSON.stringify({ ...b, rows: b.rows.map((r, i) => (i === 1 ? [...r.slice(0, 3), "{}", ...r.slice(4)] : r)) }));
    expect(await inside((a) => a.verify())).toEqual({ ok: false, verifiedSeq: 0, more: false });
  });

  it("notices a bucket that ends short of OrgDO's head", async () => {
    await append(2);
    await inside((a) => a.ship());
    await env.AUDIT.delete(chainKey(ORG, 1));
    expect((await inside((a) => a.verify())).ok).toBe(false);
  });
});

describe("OrgDO", () => {
  it("archives on its alarm from its creation: born on its object, it is the authority", async () => {
    await append(1);
    await due("audit_archive", "audit_verify");
    await runDurableObjectAlarm(org);
    expect(await keys()).toEqual([chainKey(ORG, 1)]);
    const stats = await org.archiveStats(ORG);
    expect(stats).toMatchObject({ archivedSeq: 2, verifiedSeq: 2, pending: 0, brokenAt: null });
    const next = await runInDurableObject(org, (_i: OrgDO, s) =>
      s.storage.sql.exec<{ at: number }>("SELECT at FROM timers WHERE name = 'audit_archive'").one().at);
    expect(next).toBeGreaterThan(Date.now() + ARCHIVE_EVERY_MS - 60_000);
  });

  it("records a broken archive for the alert, and waits an hour", async () => {
    await append(1);
    await env.AUDIT.put(chainKey(ORG, 1), "{}");
    await due("audit_archive");
    await runDurableObjectAlarm(org);
    expect((await org.archiveStats(ORG)).brokenAt).not.toBeNull();
  });

});
