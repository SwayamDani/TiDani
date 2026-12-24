/* global Response */
// A stand-in for the query Worker in control's tests (the real one is tested in its own
// package): a QueryDO that records what UserDO asks of it and answers from knobs, and a
// consumer of the query-events queue that keeps what it is sent.

import { DurableObject } from "cloudflare:workers";

function tables(sql) {
  sql.exec("CREATE TABLE IF NOT EXISTS calls (n INTEGER PRIMARY KEY, kind TEXT NOT NULL, body TEXT NOT NULL)");
  sql.exec("CREATE TABLE IF NOT EXISTS knobs (name TEXT PRIMARY KEY, value TEXT NOT NULL)");
}

function knob(sql, name) {
  return sql.exec("SELECT value FROM knobs WHERE name = ?", name).toArray()[0]?.value;
}

export class QueryDO extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    tables(ctx.storage.sql);
  }

  /** Null, or what the org's knob `start:{org}` (on the events object) says, or a throw for "throw". */
  async start(q) {
    this.ctx.storage.sql.exec("INSERT INTO calls (kind, body) VALUES ('start', ?)", JSON.stringify(q));
    const result = await this.env.EVENTS.getByName("events").knob(`start:${q.orgId}`);
    if (result === "throw") throw new Error("query script unavailable");
    return result ?? null;
  }

  cancel(orgId, userId, sid, reason) {
    this.ctx.storage.sql.exec("INSERT INTO calls (kind, body) VALUES ('cancel', ?)", JSON.stringify({ orgId, userId, sid, reason }));
  }

  resume(orgId, userId, sid, after) {
    const sql = this.ctx.storage.sql;
    sql.exec("INSERT INTO calls (kind, body) VALUES ('resume', ?)", JSON.stringify({ orgId, userId, sid, after }));
    const frames = knob(sql, "frames");
    return frames === undefined ? null : JSON.parse(frames).filter((f) => f.seq > after);
  }

  calls() {
    return this.ctx.storage.sql.exec("SELECT kind, body FROM calls ORDER BY n").toArray();
  }

  set(name, value) {
    this.ctx.storage.sql.exec("INSERT OR REPLACE INTO knobs (name, value) VALUES (?, ?)", name, value);
  }
}

/** Every query event the queue delivered, kept in one object. */
export class EventsDO extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS events (n INTEGER PRIMARY KEY, body TEXT NOT NULL)");
    tables(ctx.storage.sql);
  }

  knob(name) {
    return knob(this.ctx.storage.sql, name) ?? null;
  }

  set(name, value) {
    this.ctx.storage.sql.exec("INSERT OR REPLACE INTO knobs (name, value) VALUES (?, ?)", name, value);
  }

  take(bodies) {
    for (const b of bodies) this.ctx.storage.sql.exec("INSERT INTO events (body) VALUES (?)", JSON.stringify(b));
  }

  events() {
    return this.ctx.storage.sql.exec("SELECT body FROM events ORDER BY n").toArray().map((r) => JSON.parse(r.body));
  }
}

export default {
  fetch() {
    return new Response(null, { status: 404 });
  },
  async queue(batch, env) {
    await env.EVENTS.getByName("events").take(batch.messages.map((m) => m.body));
    batch.ackAll();
  },
};
