// A node's classification rules in its NodeDO (implementation plan P4.8): the storage half of
// server/src/services/classification.py. Paths are sealed at their logical places
// (node_classifications.path, node_classification_history.path) and found by a blind index,
// under keys of the org's scope that OrgDO hands over for each call: this object never holds
// a KEK or calls KMS (RFC 0001 §8.1). Every change bumps the manifest version and appends
// history in the same transaction, as the server does, and tells a connected node the new
// version so it pulls.
//
// The crypto is asynchronous and SQLite here is not, so a write reads what it changes, does
// its sealing, then commits only if what it read is still there; otherwise it starts again.

import { blindIndex, type DataKey, openWith, placeAad, pythonJson, sealWith } from "@swarm/crypto";
import { type Entry, isoPy } from "./admin/entries.ts";

export interface PathKeys {
  /** node_classifications.path */
  readonly current: DataKey;
  /** node_classification_history.path */
  readonly history: DataKey;
  /** node_manifest_state.unmatched */
  readonly unmatched: DataKey;
  /** The HMAC key of the classification.path blind index. */
  readonly index: Uint8Array<ArrayBuffer>;
}

export interface RuleView {
  path: string; path_kind: string; line_start: number; line_end: number; level: string; updated_by: string; updated_at: string | null;
}
/** A node's re-tagging of its chunks after a rules change, as it last reported it. */
export interface RetagReport {
  readonly in_progress: boolean;
  readonly done: number;
  readonly total: number;
  readonly target_version: number;
  /** Whether the retag ended in an error. The error's text is not kept: it can name paths. */
  readonly failed: boolean;
}
/** What the node last said it has applied: null fields if it never reported. */
export interface AppliedView {
  version: number | null;
  reported_at: number | null;
  /** Only a retag towards the current version: one towards an older version is over. */
  retag: RetagReport | null;
}
export interface RulesView { version: number; entries: RuleView[]; unmatched: string[]; applied: AppliedView }
export interface HistoryView {
  id: number; orchestrator_id: string; node_id: string; line_start: number; line_end: number; action: string;
  old_level: string | null; new_level: string | null; version: number; actor: string; created_at: string | null; path: string;
}

type Row = { path_enc: string; path_bidx: string; path_kind: string; line_start: number; line_end: number; level: string; updated_by: string; updated_at: number };
type AppliedRow = {
  applied_version: number | null; applied_reported_at: number | null; retag_in_progress: number | null; retag_done: number | null;
  retag_total: number | null; retag_target_version: number | null; retag_failed: number | null;
};
type HistoryRow = Omit<HistoryView, "orchestrator_id" | "node_id" | "path" | "created_at"> & { created_at: number; path_enc: string; path_bidx: string };

const RETRIES = 3;

export class NodeRules {
  constructor(
    private readonly storage: DurableObjectStorage,
    private readonly orgId: string,
    private readonly nodeId: string,
    private readonly keys: PathKeys,
  ) {}

  private get sql(): SqlStorage {
    return this.storage.sql;
  }

  private get scope(): string {
    return `org:${this.orgId}`;
  }

  bidx(path: string): Promise<string> {
    return blindIndex(this.keys.index, path);
  }

  private seal(where: "current" | "history", path: string, bidx: string): Promise<string> {
    const place = where === "current" ? "node_classifications.path" : "node_classification_history.path";
    return sealWith(this.keys[where], path, placeAad(place, { scope: this.scope, row: `${this.nodeId}:${bidx}` }));
  }

  private open(where: "current" | "history", row: { path_enc: string; path_bidx: string }): Promise<string> {
    const place = where === "current" ? "node_classifications.path" : "node_classification_history.path";
    return openWith(this.keys[where], row.path_enc, placeAad(place, { scope: this.scope, row: `${this.nodeId}:${row.path_bidx}` }));
  }

  version(): number {
    return this.sql.exec<{ version: number }>("SELECT version FROM manifest_state").toArray()[0]?.version ?? 0;
  }

  private bump(now: number): number {
    return this.sql.exec<{ version: number }>(
      "INSERT INTO manifest_state (one, version, updated_at) VALUES (1, 1, ?) ON CONFLICT (one) DO UPDATE SET version = version + 1, updated_at = excluded.updated_at RETURNING version",
      now,
    ).one().version;
  }

  private rows(): Row[] {
    return this.sql.exec<Row>("SELECT path_enc, path_bidx, path_kind, line_start, line_end, level, updated_by, updated_at FROM classifications").toArray();
  }

  /** The rules, paths opened, in the server's order, and what the node reported unmatched at this version. */
  async list(): Promise<RulesView> {
    const entries: RuleView[] = [];
    for (const r of this.rows()) {
      entries.push({
        path: await this.open("current", r), path_kind: r.path_kind, line_start: r.line_start, line_end: r.line_end,
        level: r.level, updated_by: r.updated_by, updated_at: isoPy(r.updated_at),
      });
    }
    entries.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : a.line_start - b.line_start));
    const version = this.version();
    return { version, entries, unmatched: await this.unmatched(version), applied: this.applied(version) };
  }

  private applied(version: number): AppliedView {
    const row = this.sql.exec<AppliedRow>(
      "SELECT applied_version, applied_reported_at, retag_in_progress, retag_done, retag_total, retag_target_version, retag_failed FROM manifest_state",
    ).toArray()[0];
    if (row === undefined) return { version: null, reported_at: null, retag: null };
    const retag = row.retag_target_version === version
      ? {
        in_progress: row.retag_in_progress === 1, done: row.retag_done ?? 0, total: row.retag_total ?? 0,
        target_version: row.retag_target_version, failed: row.retag_failed === 1,
      }
      : null;
    return { version: row.applied_version, reported_at: row.applied_reported_at, retag };
  }

  private async unmatched(version: number): Promise<string[]> {
    const row = this.sql.exec<{ unmatched_enc: string | null; unmatched_version: number | null }>(
      "SELECT unmatched_enc, unmatched_version FROM manifest_state",
    ).toArray()[0];
    if (row === undefined || row.unmatched_version !== version || !row.unmatched_enc) return [];
    const opened = await openWith(this.keys.unmatched, row.unmatched_enc, placeAad("node_manifest_state.unmatched", { scope: this.scope, row: this.nodeId }));
    return (JSON.parse(opened) as unknown[]).map(String);
  }

  /**
   * The node's status report: the version it has applied and how its retag is going, kept
   * unless it claims a version the rules never had; and the rules matching no file, kept only
   * for the current version. Whether the unmatched list was kept.
   */
  async recordStatus(version: number, unmatched: readonly string[], retag: RetagReport | null): Promise<boolean> {
    this.storage.transactionSync(() => {
      if (version > this.version()) return;
      this.sql.exec(
        "INSERT INTO manifest_state (one, version, updated_at) VALUES (1, 0, ?) ON CONFLICT (one) DO NOTHING", Date.now(),
      );
      this.sql.exec(
        "UPDATE manifest_state SET applied_version = ?, applied_reported_at = ?, retag_in_progress = ?, retag_done = ?, retag_total = ?,"
        + " retag_target_version = ?, retag_failed = ?",
        version, Date.now(), retag === null ? null : Number(retag.in_progress), retag?.done ?? null, retag?.total ?? null,
        retag?.target_version ?? null, retag === null ? null : Number(retag.failed),
      );
    });
    return await this.recordUnmatched(version, unmatched);
  }

  private async recordUnmatched(version: number, unmatched: readonly string[]): Promise<boolean> {
    // json.dumps(sorted(set(…))): Python's default separators, a space after each comma.
    const text = `[${[...new Set(unmatched)].sort().map((p) => pythonJson(p)).join(", ")}]`;
    const sealed = await sealWith(this.keys.unmatched, text, placeAad("node_manifest_state.unmatched", { scope: this.scope, row: this.nodeId }));
    return this.sql.exec(
      "UPDATE manifest_state SET unmatched_enc = ?, unmatched_version = ?, unmatched_reported_at = ? WHERE version = ?",
      sealed, version, Date.now(), version,
    ).rowsWritten > 0;
  }

  private snapshot(): string {
    return JSON.stringify([this.version(), this.rows().map((r) => [r.path_bidx, r.line_start, r.line_end, r.level])]);
  }

  /** Replace every rule (replace_all), if the rules are still at `expected`: history records what changed, not churn. */
  async replace(entries: readonly Entry[], actor: string, expected: number): Promise<boolean> {
    for (let attempt = 0; attempt < RETRIES; attempt++) {
      const before = this.snapshot();
      const existing = new Map(this.rows().map((r) => [`${r.path_bidx}|${String(r.line_start)}|${String(r.line_end)}`, r]));
      const planned: { e: Entry; bidx: string; sealed: string; history?: { action: string; old: string | null; sealed: string } }[] = [];
      for (const e of entries) {
        const bidx = await this.bidx(e.path);
        const sealed = await this.seal("current", e.path, bidx);
        const old = existing.get(`${bidx}|${String(e.line_start)}|${String(e.line_end)}`);
        const action = old === undefined ? "create" : old.level !== e.level ? "update" : null;
        planned.push({ e, bidx, sealed, ...(action === null ? {} : { history: { action, old: old?.level ?? null, sealed: await this.seal("history", e.path, bidx) } }) });
      }
      const kept = new Set(planned.map((p) => `${p.bidx}|${String(p.e.line_start)}|${String(p.e.line_end)}`));
      const removed: { row: Row; sealed: string }[] = [];
      for (const [key, row] of existing) {
        if (!kept.has(key)) removed.push({ row, sealed: await this.seal("history", await this.open("current", row), row.path_bidx) });
      }
      let stale = false;
      const done = this.storage.transactionSync(() => {
        // The version check and the write share this synchronous step: nothing runs between them.
        if (this.version() !== expected) {
          stale = true;
          return true;
        }
        if (this.snapshot() !== before) return false;
        const now = Date.now();
        const version = this.bump(now);
        this.sql.exec("DELETE FROM classifications");
        for (const p of planned) {
          this.sql.exec(
            "INSERT INTO classifications (id, path_enc, path_bidx, path_kind, line_start, line_end, level, updated_by, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            crypto.randomUUID(), p.sealed, p.bidx, p.e.path_kind, p.e.line_start, p.e.line_end, p.e.level, actor, now,
          );
          if (p.history !== undefined) this.logHistory(p.bidx, p.history.sealed, p.e, p.history.action, p.history.old, p.e.level, version, actor, now);
        }
        for (const r of removed) this.logHistory(r.row.path_bidx, r.sealed, r.row, "delete", r.row.level, null, version, actor, now);
        return true;
      });
      if (done) return !stale;
    }
    throw new Error("the rules kept changing under the write");
  }

  /** Create, update or (`remove`) delete one rule (upsert_entry), if the rules are still at `expected`. No change, no version. */
  async upsert(e: Entry, remove: boolean, actor: string, expected: number): Promise<boolean> {
    const bidx = await this.bidx(e.path);
    const sealed = await this.seal("current", e.path, bidx);
    const historySealed = await this.seal("history", e.path, bidx);
    return this.storage.transactionSync(() => {
      // The version check and the write share this synchronous step: nothing runs between them.
      if (this.version() !== expected) return false;
      const old = this.sql.exec<{ level: string }>(
        "SELECT level FROM classifications WHERE path_bidx = ? AND line_start = ? AND line_end = ?", bidx, e.line_start, e.line_end,
      ).toArray()[0]?.level ?? null;
      if ((remove && old === null) || (!remove && old === e.level)) return true;
      const now = Date.now();
      const version = this.bump(now);
      if (remove) {
        this.sql.exec("DELETE FROM classifications WHERE path_bidx = ? AND line_start = ? AND line_end = ?", bidx, e.line_start, e.line_end);
        this.logHistory(bidx, historySealed, e, "delete", old, null, version, actor, now);
        return true;
      }
      this.sql.exec(
        "INSERT INTO classifications (id, path_enc, path_bidx, path_kind, line_start, line_end, level, updated_by, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        + " ON CONFLICT (path_bidx, line_start, line_end) DO UPDATE SET level = excluded.level, path_kind = excluded.path_kind,"
        + " path_enc = excluded.path_enc, updated_by = excluded.updated_by, updated_at = excluded.updated_at",
        crypto.randomUUID(), sealed, bidx, e.path_kind, e.line_start, e.line_end, e.level, actor, now,
      );
      this.logHistory(bidx, historySealed, e, old === null ? "create" : "update", old, e.level, version, actor, now);
      return true;
    });
  }

  private logHistory(
    bidx: string, sealed: string, at: { line_start: number; line_end: number }, action: string,
    oldLevel: string | null, newLevel: string | null, version: number, actor: string, now: number,
  ): void {
    this.sql.exec(
      "INSERT INTO classification_history (line_start, line_end, action, old_level, new_level, version, actor, created_at, path_enc, path_bidx) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
      at.line_start, at.line_end, action, oldLevel, newLevel, version, actor, now, sealed, bidx,
    );
  }

  /** The change timeline, newest first, paths opened (list_history). */
  async history(path: string | null, limit: number): Promise<HistoryView[]> {
    const columns = "id, line_start, line_end, action, old_level, new_level, version, actor, created_at, path_enc, path_bidx";
    const rows = path
      ? this.sql.exec<HistoryRow>(`SELECT ${columns} FROM classification_history WHERE path_bidx = ? ORDER BY created_at DESC, id DESC LIMIT ?`,
        await this.bidx(path.trim().replace(/\\/g, "/")), limit).toArray()
      : this.sql.exec<HistoryRow>(`SELECT ${columns} FROM classification_history ORDER BY created_at DESC, id DESC LIMIT ?`, limit).toArray();
    const out: HistoryView[] = [];
    for (const r of rows) {
      out.push({
        id: r.id, orchestrator_id: this.orgId, node_id: this.nodeId, line_start: r.line_start, line_end: r.line_end, action: r.action,
        old_level: r.old_level, new_level: r.new_level, version: r.version, actor: r.actor, created_at: isoPy(r.created_at),
        path: await this.open("history", r),
      });
    }
    return out;
  }
}
