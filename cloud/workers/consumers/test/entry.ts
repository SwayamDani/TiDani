// The consumers Worker as it ships, and a stand-in OrgDO that keeps the rollups it is sent
// (and refuses them while its knob says so).

import { DurableObject } from "cloudflare:workers";
import worker from "../src/index.ts";

export default worker;

export class FakeOrgDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS rollups (n INTEGER PRIMARY KEY, org_id TEXT NOT NULL, body TEXT NOT NULL)");
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS knobs (name TEXT PRIMARY KEY, value TEXT NOT NULL)");
  }

  rollup(orgId: string, events: unknown[]): { added: number } {
    const refuse = this.ctx.storage.sql.exec<{ value: string }>("SELECT value FROM knobs WHERE name = 'refuse'").toArray()[0];
    if (refuse !== undefined) throw new Error("control is deploying");
    this.ctx.storage.sql.exec("INSERT INTO rollups (org_id, body) VALUES (?, ?)", orgId, JSON.stringify(events));
    return { added: events.length };
  }

  /** As JSON text: the rows are looser than an RPC type allows. */
  rollups(): string {
    return JSON.stringify(this.ctx.storage.sql.exec<{ org_id: string; body: string }>("SELECT org_id, body FROM rollups ORDER BY n").toArray()
      .map((r) => ({ org_id: r.org_id, events: JSON.parse(r.body) as unknown })));
  }

  refuse(on: boolean): void {
    if (on) this.ctx.storage.sql.exec("INSERT OR REPLACE INTO knobs (name, value) VALUES ('refuse', '1')");
    else this.ctx.storage.sql.exec("DELETE FROM knobs");
  }
}
