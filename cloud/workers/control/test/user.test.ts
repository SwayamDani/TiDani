// UserDO (P5.1, P5.6): a person's question socket and history. QueryDO is the stand-in in
// test/fake-query.js; the test plays its part by calling frames() and finish() as it would.

import { HARD_CEILING_MS, IDLE_GRACE_MS, type QueryEnd } from "@swarm/contracts";
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { forgetAuthKeys } from "../src/auth-keys.ts";
import { forgetSigner, issueAccess } from "../src/tokens.ts";
import type { OrgDO } from "../src/org.ts";
import { CANCEL_GRACE_MS, REAUTH_LEEWAY_MS, type UserDO, WATCHDOG_MS } from "../src/user.ts";
import { account, until } from "./helpers.ts";

afterEach(() => {
  vi.restoreAllMocks();
  forgetAuthKeys();
  forgetSigner();
});

type Frame = Record<string, unknown>;
type Call = { kind: string; body: string };
interface FakeQuery { calls(): Promise<Call[]>; set(name: string, value: string): Promise<void> }
interface Events { events(): Promise<Record<string, unknown>[]>; set(name: string, value: string): Promise<void> }


function sql<T>(org: DurableObjectStub<OrgDO>, body: (sql: SqlStorage) => T): Promise<T> {
  return runInDurableObject(org, (_i: OrgDO, state) => body(state.storage.sql));
}

/** An org with a member (`user`), two company nodes they reach at C (one online), and its owner. */
async function workspace() {
  const orgId = crypto.randomUUID();
  const owner = crypto.randomUUID();
  const user = crypto.randomUUID();
  const online = crypto.randomUUID();
  const offline = crypto.randomUUID();
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "chat", ownerUserId: owner });
  await sql(org, (q) => {
    q.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'user', 'C', 0)", user);
    q.exec("INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, created_at) VALUES (?, 'laptop', ?, 'company', 'A', 'active', 0)", online, owner);
    q.exec("INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, created_at) VALUES (?, 'desktop', ?, 'company', 'A', 'active', 0)", offline, user);
  });
  await org.presence(orgId, online, true, Date.now());
  await account(user);
  return { orgId, owner, user, online, offline, org };
}

type Space = Awaited<ReturnType<typeof workspace>>;

const userDO = (s: Space) => env.USER.getByName(`user:${s.orgId}:${s.user}`);
const queryOf = (s: Space, sid: string) => env.QUERY.getByName(`query:${s.orgId}:${sid}`) as unknown as FakeQuery;
const events = () => (env as unknown as { EVENTS: DurableObjectNamespace }).EVENTS.getByName("events") as unknown as Events;

/** A browser's socket to its UserDO, as the gateway forwards it. */
async function browser(s: Space, opts: { exp?: number; user?: string } = {}) {
  const exp = opts.exp ?? Math.floor(Date.now() / 1000) + 600;
  const response = await exports.default.fetch("https://control.internal/relay/ws", {
    headers: {
      Upgrade: "websocket", "Sec-WebSocket-Protocol": "access-token", "X-Swarm-Org": s.orgId, "X-Swarm-User": opts.user ?? s.user,
      "X-Swarm-Token-Exp": String(exp), "X-Swarm-Epoch": "0",
    },
  });
  const ws = response.webSocket;
  if (ws === null) throw new Error(`not upgraded: ${String(response.status)}`);
  const end = { ws, received: [] as Frame[], closed: null as { code: number; reason: string } | null, protocol: response.headers.get("Sec-WebSocket-Protocol") };
  ws.accept();
  ws.addEventListener("message", (e) => end.received.push(JSON.parse(e.data as string) as Frame));
  ws.addEventListener("close", (e) => (end.closed = { code: e.code, reason: e.reason }));
  await until(() => end.received.length > 0);
  return end;
}

type Browser = Awaited<ReturnType<typeof browser>>;

/** How a refused socket closed: it is opened, then closed at once with a code and reason. */
async function closeOf(response: Response): Promise<{ code: number; reason: string }> {
  const ws = response.webSocket;
  if (ws === null) throw new Error(`not upgraded: ${String(response.status)}`);
  const closed = new Promise<{ code: number; reason: string }>((resolve) => {
    ws.addEventListener("close", (e) => { resolve({ code: e.code, reason: e.reason }); });
  });
  ws.accept();
  return closed;
}

const of = (b: Browser, type: string) => b.received.filter((f) => f["type"] === type);

async function ask(b: Browser, prompt: Frame = {}): Promise<{ sid: string; conversation: string }> {
  const before = of(b, "started").length;
  b.ws.send(JSON.stringify({ prompt: "what changed?", ...prompt }));
  await until(() => of(b, "started").length > before);
  const started = of(b, "started").at(-1) ?? {};
  return { sid: started["sid"] as string, conversation: started["conversation_id"] as string };
}

async function starts(s: Space, sid: string) {
  await until(async () => (await queryOf(s, sid).calls()).some((c) => c.kind === "start"));
  const call = (await queryOf(s, sid).calls()).find((c) => c.kind === "start");
  return JSON.parse(call?.body ?? "{}") as Record<string, unknown> & { nodes: { nodeId: string; grant: string; level: string }[]; turns: Frame[] };
}

const doneEnd = (s: Space, extra: Partial<Extract<QueryEnd, { kind: "done" }>> = {}): QueryEnd => ({
  kind: "done", answer: "It changed.", contextNote: null,
  sources: [{ chunk_id: "c1", level: "B" as never, node_id: s.online, score: 0.9, snippet: "the snippet", source: "notes.md" }],
  sourceLevels: { [s.online]: "B" }, telemetry: { outcome: "ok", intent: "lookup", verticals: ["text"], node_ids: [s.online], chunks_returned: 1, stage_ms: {}, prompt_version: null },
  ...extra,
});

async function history(s: Space, path: string, init: RequestInit = {}) {
  const response = await exports.default.fetch(`https://control.internal${path}`, {
    ...init, headers: { "X-Swarm-Org": s.orgId, "X-Swarm-User": s.user, "Content-Type": "application/json" },
  });
  return { status: response.status, body: await response.json<Record<string, unknown>>() };
}

describe("the socket", () => {
  it("says hello with the token's expiry, and echoes the token's subprotocol", async () => {
    const s = await workspace();
    const exp = Math.floor(Date.now() / 1000) + 300;
    const b = await browser(s, { exp });
    expect(b.received[0]).toEqual({ type: "hello", v: 1, reauth_by: exp });
    expect(b.protocol).toBe("access-token");
  });

  it("refuses a token that has already expired, with a close code the browser can read", async () => {
    const s = await workspace();
    const response = await exports.default.fetch("https://control.internal/relay/ws", {
      headers: {
        Upgrade: "websocket", "Sec-WebSocket-Protocol": "access-token", "X-Swarm-Org": s.orgId, "X-Swarm-User": s.user,
        "X-Swarm-Token-Exp": String(Math.floor(Date.now() / 1000) - 1), "X-Swarm-Epoch": "0",
      },
    });
    expect(response.status).toBe(101);
    expect(response.headers.get("Sec-WebSocket-Protocol")).toBe("access-token");
    expect(await closeOf(response)).toEqual({ code: 4003, reason: "Token has expired" });
  });
});

describe("a question", () => {
  it("is stored, authorized for the connected nodes only, and started on its QueryDO", async () => {
    const s = await workspace();
    const b = await browser(s);
    const { sid, conversation } = await ask(b, { deep_mode: true });
    const start = await starts(s, sid);
    expect(start).toMatchObject({ orgId: s.orgId, userId: s.user, sid, role: "member", prompt: "what changed?", mode: "deep", turns: [], deadlineMs: 300_000 });
    expect(start.nodes.map((n) => [n.nodeId, n.level])).toEqual([[s.online, "C"]]);
    expect(start.nodes[0]?.grant).toMatch(/^ey/);
    const messages = await history(s, `/relay/history/messages?conversation_id=${conversation}`);
    expect((messages.body["messages"] as Frame[]).map((m) => [m["role"], m["content"]])).toEqual([["user", "what changed?"]]);
  });

  it.each([
    ["an ordinary question", "what changed?", {}, "normal", 120_000],
    ["a coverage question (a cue) in normal mode keeps normal mode but gets the long deadline", "give me a cheat sheet for each and every topic", {}, "normal", 300_000],
    ["a deep question", "what changed?", { deep_mode: true }, "deep", 300_000],
    ["a deep coverage question", "a study guide of every lecture", { deep_mode: true }, "deep", 300_000],
  ])("%s: mode %s, deadline %s", async (_name, prompt, extra, mode, deadlineMs) => {
    const s = await workspace();
    const b = await browser(s);
    const { sid } = await ask(b, { prompt, ...extra });
    const start = await starts(s, sid);
    expect(start).toMatchObject({ mode, deadlineMs });
    const row = await runInDurableObject(userDO(s), (_i: UserDO, st) =>
      st.storage.sql.exec<{ started_at: number; deadline_at: number }>("SELECT started_at, deadline_at FROM questions WHERE sid = ?", sid).toArray()[0]);
    expect(row?.deadline_at).toBe((row?.started_at ?? 0) + deadlineMs);
  });

  describe("once the answer streams, the deadline moves to the last token plus IDLE_GRACE_MS", () => {
    const row = (s: Space, sid: string) => runInDurableObject(userDO(s), (_i: UserDO, st) =>
      st.storage.sql.exec<{ started_at: number; deadline_at: number; state: string }>("SELECT started_at, deadline_at, state FROM questions WHERE sid = ?", sid).toArray()[0]);
    const set = (s: Space, sid: string, startedAt: number, deadlineAt: number) => runInDurableObject(userDO(s), (_i: UserDO, st) =>
      st.storage.sql.exec("UPDATE questions SET started_at = ?, deadline_at = ? WHERE sid = ?", startedAt, deadlineAt, sid));

    it("extends a deadline that is about to pass when a token arrives, and not for a thinking step", async () => {
      const s = await workspace();
      const { sid } = await ask(await browser(s));
      await starts(s, sid);
      const soon = Date.now() + 10_000;
      await set(s, sid, Date.now() - 100_000, soon);
      await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 1, type: "thinking_step", content: "Searching" }]);
      expect((await row(s, sid))?.deadline_at).toBe(soon);
      const before = Date.now();
      await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 2, type: "token", content: "It " }]);
      const moved = (await row(s, sid))?.deadline_at ?? 0;
      expect(moved).toBeGreaterThanOrEqual(before + IDLE_GRACE_MS);
      expect(moved).toBeLessThanOrEqual(Date.now() + IDLE_GRACE_MS);
    });

    it("never moves it back, and never past the hard ceiling", async () => {
      const s = await workspace();
      const { sid } = await ask(await browser(s));
      await starts(s, sid);
      const far = Date.now() + 200_000;
      await set(s, sid, Date.now() - 1_000, far);
      await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 1, type: "token", content: "a" }]);
      expect((await row(s, sid))?.deadline_at).toBe(far);
      const startedAt = Date.now() - HARD_CEILING_MS + 20_000;
      await set(s, sid, startedAt, Date.now() + 1_000);
      await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 2, type: "token", content: "b" }]);
      expect((await row(s, sid))?.deadline_at).toBe(startedAt + HARD_CEILING_MS);
    });

    it("the watchdog leaves a streaming question alone past its original deadline, and ends one that went quiet", async () => {
      const s = await workspace();
      const b = await browser(s);
      const { sid } = await ask(b);
      await starts(s, sid);
      // Its original deadline passed long ago; a token has just arrived.
      await set(s, sid, Date.now() - 400_000, Date.now() - WATCHDOG_MS - 1);
      await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 1, type: "token", content: "a" }]);
      await runDurableObjectAlarm(userDO(s));
      expect((await row(s, sid))?.state).toBe("running");
      // No token since: past the extended deadline and the watchdog it ends.
      await set(s, sid, Date.now() - 400_000, Date.now() - WATCHDOG_MS - 1);
      await runDurableObjectAlarm(userDO(s));
      await until(() => of(b, "error").length === 1);
      expect(of(b, "error")[0]).toMatchObject({ sid, code: "deadline_exceeded" });
    });
  });

  it("streams frames with its sid and seq, then ends with the answer stored and the event recorded", async () => {
    const s = await workspace();
    const b = await browser(s);
    const { sid, conversation } = await ask(b);
    await starts(s, sid);
    await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 1, type: "thinking_step", content: "Searching" }, { seq: 2, type: "token", content: "It " }]);
    await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 3, type: "token", content: "changed." }]);
    await userDO(s).finish(s.orgId, s.user, sid, doneEnd(s), 3);
    await until(() => of(b, "done").length === 1);
    expect(b.received.slice(2).map((f) => [f["type"], f["seq"]])).toEqual([["thinking_step", 1], ["token", 2], ["token", 3], ["done", 4]]);
    expect(of(b, "done")[0]).toEqual({
      type: "done", sid, seq: 4, conversation_id: conversation, intent: "lookup", verticals: ["text"], nodes_queried: ["laptop"],
      sources: [{ text: "the snippet", score: 0.9, source: "notes.md", node_id: "laptop", node_role: "shared", metadata: {} }],
    });
    // Stored without the snippet; rendered with the node's name now.
    const messages = (await history(s, `/relay/history/messages?conversation_id=${conversation}`)).body["messages"] as Frame[];
    expect(messages.map((m) => m["role"])).toEqual(["user", "assistant"]);
    expect(messages[1]?.["metadata"]).toEqual({ sources: [{ text: "", score: 0.9, source: "notes.md", node_id: "laptop", node_role: "shared", metadata: {} }] });
    await until(async () => (await events().events()).some((e) => e["session_id"] === sid));
    const event = (await events().events()).find((e) => e["session_id"] === sid);
    expect(event).toMatchObject({ org_id: s.orgId, user_id: s.user, outcome: "ok", intent: "lookup", node_ids: [s.online], chunks_returned: 1 });
    expect(JSON.stringify(event)).not.toContain("changed");
    // A second end is ignored.
    await userDO(s).finish(s.orgId, s.user, sid, { kind: "failed", outcome: "error", code: "internal" }, 3);
    expect(of(b, "error")).toEqual([]);
  });

  it("is told apart from the next: one at a time per socket", async () => {
    const s = await workspace();
    const b = await browser(s);
    await ask(b);
    b.ws.send(JSON.stringify({ prompt: "and then?" }));
    await until(() => of(b, "error").length === 1);
    expect(of(b, "error")[0]).toEqual({ type: "error", code: "busy", message: "Wait for the current answer to finish." });
  });

  it("is busy for a prompt sent right behind one still being started", async () => {
    const s = await workspace();
    const b = await browser(s);
    b.ws.send(JSON.stringify({ prompt: "what changed?" }));
    b.ws.send(JSON.stringify({ prompt: "and then?" }));
    await until(() => of(b, "started").length === 1 && of(b, "error").length === 1);
    expect(of(b, "error")[0]?.["code"]).toBe("busy");
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(of(b, "started")).toHaveLength(1);
  });

  it.each([
    [JSON.stringify({ prompt: "x".repeat(16_001) }), "too_large"],
    [JSON.stringify({ prompt: "" }), "invalid_request"],
    ["not json", "invalid_request"],
    [JSON.stringify({ type: "shutdown" }), "invalid_request"],
  ])("answers an unreadable frame with a code: %s", async (frame, code) => {
    const s = await workspace();
    const b = await browser(s);
    b.ws.send(frame);
    await until(() => of(b, "error").length === 1);
    expect(of(b, "error")[0]?.["code"]).toBe(code);
  });

  it("carries the earlier turns, without an answer drawn from above the person's level now", async () => {
    const s = await workspace();
    const b = await browser(s);
    const first = await ask(b);
    await starts(s, first.sid);
    await userDO(s).finish(s.orgId, s.user, first.sid, doneEnd(s), 0);
    await until(() => of(b, "done").length === 1);
    const second = await ask(b, { prompt: "more?", conversation_id: first.conversation });
    expect(second.conversation).toBe(first.conversation);
    expect((await starts(s, second.sid)).turns).toEqual([
      { role: "user", content: "what changed?", level: "A" }, { role: "assistant", content: "It changed.", level: "B" },
    ]);
    await userDO(s).finish(s.orgId, s.user, second.sid, { kind: "failed", outcome: "error", code: "llm_unavailable" }, 0);
    await until(() => of(b, "error").length === 1);
    // Down to A on the node the answer drew on at B: that answer leaves the context.
    await sql(s.org, (q) => q.exec("UPDATE members SET clearance = 'A' WHERE user_id = ?", s.user));
    const third = await ask(b, { prompt: "again?", conversation_id: first.conversation });
    expect((await starts(s, third.sid)).turns.map((t) => t["content"])).toEqual(["what changed?", "more?"]);
  });

  it.each([["relay_disconnected", "relay_disconnected"], ["throw", "relay_disconnected"]])(
    "says so when its QueryDO couldn't start (%s), records no event, and takes the next question",
    async (knob, code) => {
      const s = await workspace();
      await events().set(`start:${s.orgId}`, knob);
      const b = await browser(s);
      const { sid } = await ask(b);
      await until(() => of(b, "error").length === 1);
      expect(of(b, "error")[0]).toMatchObject({ sid, code, message: "The assistant disconnected. Try again." });
      expect((await events().events()).some((e) => e["session_id"] === sid)).toBe(false);
      await events().set(`start:${s.orgId}`, "");
      await ask(b, { prompt: "again" });
    },
  );

  it("is refused to someone no longer in the workspace", async () => {
    const s = await workspace();
    const stranger = crypto.randomUUID();
    await account(stranger);
    const b = await browser(s, { user: stranger });
    b.ws.send(JSON.stringify({ prompt: "hello?" }));
    await until(() => b.closed !== null);
    expect(b.closed?.code).toBe(4004);
  });
});

describe("resume, cancel and the alarm", () => {
  it("lets another socket pick the question up after a frame, and gives the last frame to one that comes back late", async () => {
    const s = await workspace();
    const a = await browser(s);
    const { sid } = await ask(a);
    await starts(s, sid);
    await queryOf(s, sid).set("frames", JSON.stringify([{ seq: 1, type: "token", content: "It " }, { seq: 2, type: "token", content: "changed." }]));
    a.ws.close(4000, "network");
    const b = await browser(s);
    b.ws.send(JSON.stringify({ type: "resume", sid, after: 1 }));
    await until(() => of(b, "token").length === 1);
    expect(of(b, "token")[0]).toEqual({ type: "token", sid, seq: 2, content: "changed." });
    await userDO(s).frames(s.orgId, s.user, sid, [{ seq: 3, type: "token", content: "!" }]);
    await until(() => of(b, "token").length === 2);
    await userDO(s).finish(s.orgId, s.user, sid, doneEnd(s), 3);
    await until(() => of(b, "done").length === 1);
    // Resumed after the end: the stored last frame, with the whole answer.
    const c = await browser(s);
    c.ws.send(JSON.stringify({ type: "resume", sid, after: 0 }));
    await until(() => of(c, "done").length === 1);
    expect(of(c, "done")[0]).toMatchObject({ sid, seq: 4, answer: "It changed." });
    // Kept sealed under the person's own key, as their history is.
    const [kept] = await runInDurableObject(userDO(s), (_i: UserDO, st) => st.storage.sql.exec<{ final: string }>(
      "SELECT final FROM questions WHERE sid = ?", sid).toArray());
    expect(kept?.final).toMatch(/^v2:[0-9a-f-]{36}:/);
    expect(kept?.final).not.toContain("changed");
  });

  it("cancels on the browser's word: QueryDO is told, and the browser gets the code", async () => {
    const s = await workspace();
    const b = await browser(s);
    const { sid } = await ask(b);
    await starts(s, sid);
    b.ws.send(JSON.stringify({ type: "cancel" }));
    await until(() => of(b, "error").length === 1);
    expect(of(b, "error")[0]).toMatchObject({ sid, code: "cancelled", message: "The answer was cancelled." });
    await until(async () => (await queryOf(s, sid).calls()).some((c) => c.kind === "cancel"));
    await until(async () => (await events().events()).some((e) => e["session_id"] === sid));
    expect((await events().events()).find((e) => e["session_id"] === sid)).toMatchObject({ outcome: "cancelled", error_code: "cancelled" });
  });

  it("cancels at once when the browser closes on purpose, after a grace when the socket just drops", async () => {
    const s = await workspace();
    const a = await browser(s);
    const first = await ask(a);
    await starts(s, first.sid);
    a.ws.close(1000, "done here");
    await until(async () => (await queryOf(s, first.sid).calls()).some((c) => c.kind === "cancel"));

    const b = await browser(s);
    const second = await ask(b);
    await starts(s, second.sid);
    b.ws.close(1001, "going away");
    const due = async () => runInDurableObject(userDO(s), (_i: UserDO, st) => st.storage.sql.exec<{ cancel_at: number | null }>("SELECT cancel_at FROM questions WHERE sid = ?", second.sid).one().cancel_at);
    await until(async () => (await due()) !== null);
    expect((await due()) ?? 0).toBeGreaterThan(Date.now() + CANCEL_GRACE_MS - 5_000);
    expect((await queryOf(s, second.sid).calls()).some((c) => c.kind === "cancel")).toBe(false);
    await runInDurableObject(userDO(s), (_i: UserDO, st) => st.storage.sql.exec("UPDATE questions SET cancel_at = ? WHERE sid = ?", Date.now() - 1, second.sid));
    await runDurableObjectAlarm(userDO(s));
    expect((await queryOf(s, second.sid).calls()).some((c) => c.kind === "cancel")).toBe(true);
  });

  it("ends a question its QueryDO never reported on, past the deadline", async () => {
    const s = await workspace();
    const b = await browser(s);
    const { sid } = await ask(b);
    await starts(s, sid);
    await runInDurableObject(userDO(s), (_i: UserDO, st) => st.storage.sql.exec("UPDATE questions SET deadline_at = ? WHERE sid = ?", Date.now() - WATCHDOG_MS - 1, sid));
    await runDurableObjectAlarm(userDO(s));
    await until(() => of(b, "error").length === 1);
    expect(of(b, "error")[0]).toMatchObject({ sid, code: "deadline_exceeded" });
  });

  it("closes a socket whose token ran out with 4001", async () => {
    const s = await workspace();
    const b = await browser(s, { exp: Math.floor(Date.now() / 1000) + 2 });
    await runInDurableObject(userDO(s), (_i: UserDO, st) => {
      for (const ws of st.getWebSockets()) ws.serializeAttachment({ exp: Math.floor((Date.now() - REAUTH_LEEWAY_MS) / 1000) - 1, sid: null });
    });
    await runDurableObjectAlarm(userDO(s));
    await until(() => b.closed !== null);
    expect(b.closed?.code).toBe(4001);
  });
});

describe("re-authentication", () => {
  /** Access tokens as control signs them, with PlatformDO's key; `exp` in the past makes an expired one. */
  function server() {
    return async (claims: { sub: string; org: string; exp?: number }) => {
      const now = claims.exp === undefined ? Date.now() : (claims.exp - 600) * 1000;
      return issueAccess(env, { userId: claims.sub, email: "a@x.test", orgId: claims.org, jurisdiction: "default", epoch: 0 }, now);
    };
  }

  it("takes a fresh token for this person, and moves the socket's deadline", async () => {
    const s = await workspace();
    const sign = server();
    const b = await browser(s, { exp: Math.floor(Date.now() / 1000) + 60 });
    const token = await sign({ sub: s.user, org: s.orgId });
    b.ws.send(JSON.stringify({ type: "auth", token }));
    await until(() => of(b, "reauthed").length === 1);
    expect(of(b, "reauthed")[0]?.["reauth_by"]).toBeGreaterThan(Math.floor(Date.now() / 1000) + 500);
  });

  it.each([
    ["another person's", (s: Space) => ({ sub: crypto.randomUUID(), org: s.orgId }), 4003],
    ["another org's", (s: Space) => ({ sub: s.user, org: crypto.randomUUID() }), 4003],
    ["an expired", (s: Space) => ({ sub: s.user, org: s.orgId, exp: Math.floor(Date.now() / 1000) - 120 }), 4001],
  ])("closes the socket on %s token", async (_label, claims, code) => {
    const s = await workspace();
    const sign = server();
    const b = await browser(s);
    b.ws.send(JSON.stringify({ type: "auth", token: await sign(claims(s)) }));
    await until(() => b.closed !== null);
    expect(b.closed?.code).toBe(code);
  });
});

describe("history over HTTP", () => {
  it("creates, lists, renames and deletes the person's own conversations", async () => {
    const s = await workspace();
    const created = await history(s, "/relay/history/conversations", { method: "POST", body: JSON.stringify({ title: "Q3 planning", preview: "p" }) });
    expect(created.status).toBe(200);
    const conversation = created.body["conversation"] as Frame;
    expect(conversation).toMatchObject({ title: "Q3 planning", preview: "p" });
    const id = conversation["id"] as string;
    expect(((await history(s, "/relay/history/conversations")).body["conversations"] as Frame[]).map((c) => c["id"])).toEqual([id]);
    expect((await history(s, `/relay/history/conversations/${id}`, { method: "PATCH", body: JSON.stringify({ title: "Q4" }) })).body["conversation"]).toMatchObject({ id, title: "Q4" });
    expect((await history(s, `/relay/history/conversations/${id}`, { method: "DELETE" })).body).toEqual({ deleted: true, conversation_id: id });
    expect((await history(s, `/relay/history/conversations/${id}`, { method: "DELETE" })).status).toBe(404);
    expect((await history(s, "/relay/history/conversations")).body).toEqual({ conversations: [] });
  });

  it("deletes a conversation for real: its messages, sources, notes and kept last frame leave storage", async () => {
    const s = await workspace();
    const b = await browser(s);
    const first = await ask(b, { prompt: "the secret question" });
    await starts(s, first.sid);
    await userDO(s).finish(s.orgId, s.user, first.sid, doneEnd(s, { answer: "The secret answer.", contextNote: "deep excerpt" }), 0);
    await until(() => of(b, "done").length === 1);
    const other = await ask(b, { prompt: "keep me" });
    await starts(s, other.sid);
    await userDO(s).finish(s.orgId, s.user, other.sid, doneEnd(s), 0);
    await until(() => of(b, "done").length === 2);

    const del = await history(s, `/relay/history/conversations/${first.conversation}`, { method: "DELETE" });
    expect(del).toEqual({ status: 200, body: { deleted: true, conversation_id: first.conversation } });
    expect((await history(s, `/relay/history/conversations/${first.conversation}`, { method: "DELETE" })).status).toBe(404);
    expect((await history(s, `/relay/history/conversations/${first.conversation}`, { method: "PATCH", body: JSON.stringify({ title: "back" }) })).status).toBe(404);
    expect(((await history(s, "/relay/history/conversations")).body["conversations"] as Frame[]).map((c) => c["id"])).toEqual([other.conversation]);
    expect((await history(s, `/relay/history/messages?conversation_id=${first.conversation}`)).body).toEqual({ messages: [] });
    expect(((await history(s, `/relay/history/messages?conversation_id=${other.conversation}`)).body["messages"] as Frame[])).toHaveLength(2);

    const stored = await runInDurableObject(userDO(s), (_i: UserDO, st) => ({
      conversations: st.storage.sql.exec<{ id: string }>("SELECT id FROM conversations").toArray().map((r) => r.id),
      messages: st.storage.sql.exec<{ conversation_id: string }>("SELECT conversation_id FROM messages").toArray().map((r) => r.conversation_id),
      final: st.storage.sql.exec<{ final: string | null }>("SELECT final FROM questions WHERE sid = ?", first.sid).one().final,
      otherFinal: st.storage.sql.exec<{ final: string | null }>("SELECT final FROM questions WHERE sid = ?", other.sid).one().final,
    }));
    expect(stored.conversations).toEqual([other.conversation]);
    expect(stored.messages).toEqual([other.conversation, other.conversation]);
    expect(stored.final).toBeNull();
    expect(stored.otherFinal).not.toBeNull();
    // A late resume gets nothing of it back.
    const c = await browser(s);
    c.ws.send(JSON.stringify({ type: "resume", sid: first.sid, after: 0 }));
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(of(c, "done")).toEqual([]);

    // Continuing it starts a new conversation, with none of the old turns.
    const next = await ask(b, { prompt: "continue?", conversation_id: first.conversation });
    expect(next.conversation).not.toBe(first.conversation);
    expect((await starts(s, next.sid)).turns).toEqual([]);
  });

  it("stores no answer, and keeps no last frame, for a conversation deleted while it was being answered", async () => {
    const s = await workspace();
    const b = await browser(s);
    const { sid, conversation } = await ask(b);
    await starts(s, sid);
    expect((await history(s, `/relay/history/conversations/${conversation}`, { method: "DELETE" })).status).toBe(200);
    await userDO(s).finish(s.orgId, s.user, sid, doneEnd(s), 0);
    await until(() => of(b, "done").length === 1);
    const stored = await runInDurableObject(userDO(s), (_i: UserDO, st) => ({
      rows: st.storage.sql.exec("SELECT 1 FROM conversations UNION ALL SELECT 1 FROM messages").toArray().length,
      final: st.storage.sql.exec<{ final: string | null }>("SELECT final FROM questions WHERE sid = ?", sid).one().final,
    }));
    expect(stored).toEqual({ rows: 0, final: null });
  });

  it("leaves another person's conversations alone", async () => {
    const s = await workspace();
    const mine = (await history(s, "/relay/history/conversations", { method: "POST", body: JSON.stringify({ title: "mine" }) })).body["conversation"] as Frame;
    const t = await workspace();
    const theirs = (await history(t, "/relay/history/conversations", { method: "POST", body: JSON.stringify({ title: "theirs" }) })).body["conversation"] as Frame;
    expect((await history(s, `/relay/history/conversations/${theirs["id"] as string}`, { method: "DELETE" })).status).toBe(404);
    expect(((await history(t, "/relay/history/conversations")).body["conversations"] as Frame[]).map((c) => c["id"])).toEqual([theirs["id"]]);
    expect((await history(s, `/relay/history/conversations/${mine["id"] as string}`, { method: "DELETE" })).status).toBe(200);
    expect(((await history(t, "/relay/history/conversations")).body["conversations"] as Frame[]).map((c) => c["id"])).toEqual([theirs["id"]]);
  });

  it.each([
    ["POST", "/relay/history/conversations", { title: "t", extra: 1 }, 422],
    ["POST", "/relay/history/conversations", { title: "" }, 422],
    ["PATCH", `/relay/history/conversations/${crypto.randomUUID()}`, { title: "t" }, 404],
    ["PATCH", `/relay/history/conversations/${crypto.randomUUID()}`, {}, 422],
    ["GET", "/relay/history/messages", undefined, 422],
  ])("%s %s %j is %i, as on the server", async (method, path, body, status) => {
    const s = await workspace();
    expect((await history(s, path, { method, ...(body === undefined ? {} : { body: JSON.stringify(body) }) })).status).toBe(status);
  });

  it("is sealed under the person's own keys: the stored rows hold no plaintext", async () => {
    const s = await workspace();
    await history(s, "/relay/history/conversations", { method: "POST", body: JSON.stringify({ title: "Secret plan", preview: "Secret preview" }) });
    const rows = await runInDurableObject(userDO(s), (_i: UserDO, st) => st.storage.sql.exec("SELECT title_enc, preview_enc FROM conversations").toArray());
    expect(JSON.stringify(rows)).not.toContain("Secret");
    expect(JSON.stringify(rows)).toMatch(/v2:[0-9a-f-]{36}:/);
  });
});

describe("isolation", () => {
  it("refuses frames and an end naming anyone else", async () => {
    const s = await workspace();
    const b = await browser(s);
    const { sid } = await ask(b);
    await expect(Promise.resolve(userDO(s).frames(s.orgId, crypto.randomUUID(), sid, [{ seq: 1, type: "token", content: "x" }]))).rejects.toThrow();
    await expect(Promise.resolve(userDO(s).finish(crypto.randomUUID(), s.user, sid, doneEnd(s), 0))).rejects.toThrow();
    expect(of(b, "token")).toEqual([]);
  });

  it("serves no one but its person over HTTP", async () => {
    const s = await workspace();
    await history(s, "/relay/history/conversations", { method: "POST", body: JSON.stringify({ title: "mine" }) });
    const response = await userDO(s).fetch("https://control.internal/relay/history/conversations", {
      headers: { "X-Swarm-Org": s.orgId, "X-Swarm-User": crypto.randomUUID() },
    });
    expect(response.status).toBe(404);
  });
});
