// The isolation suite (implementation plan P4.9, the successor of test_row_level_security.py):
// every RPC on every Durable Object class, called with another org's ids, is refused, and
// changes nothing. The methods are read off each class's prototype, so a new one without a
// case here fails the suite until it gets one.

import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { AccountDO } from "../src/account.ts";
import { HandoffDO } from "../src/handoff.ts";
import { NodeDO } from "../src/node.ts";
import { OrgDO } from "../src/org.ts";
import { PlatformDO } from "../src/platform.ts";
import { RouterDO } from "../src/router.ts";
import { UserDO } from "../src/user.ts";

/** What the runtime calls, never a caller: not part of the RPC surface. */
const LIFECYCLE = new Set(["constructor", "fetch", "alarm", "webSocketMessage", "webSocketClose", "webSocketError"]);

function rpcMethods(cls: { prototype: object }): string[] {
  return Object.getOwnPropertyNames(cls.prototype)
    .filter((n) => !LIFECYCLE.has(n) && typeof (cls.prototype as Record<string, unknown>)[n] === "function")
    .sort();
}

const refused = async (p: PromiseLike<unknown>): Promise<void> => {
  await expect(Promise.resolve(p)).rejects.toThrow();
};

const key = () => ({ id: crypto.randomUUID(), scope: "platform", subject: "", purpose: "x.y", key: crypto.getRandomValues(new Uint8Array(32)) });
const KEYS = { current: key(), history: key(), unmatched: key(), index: crypto.getRandomValues(new Uint8Array(32)) };

async function orgOfA() {
  const A = crypto.randomUUID();
  const B = crypto.randomUUID();
  const owner = crypto.randomUUID();
  const org = env.ORG.getByName(`org:${A}`);
  await org.create(A, { name: "A", ownerUserId: owner });
  await runInDurableObject(org, (_i: OrgDO, s) => {
    s.storage.sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'admin', 'ZZ', 0)", owner);
  });
  return { A, B, owner, org };
}

describe("OrgDO", () => {
  type Ctx = Awaited<ReturnType<typeof orgOfA>>;
  const CASES: Record<string, (c: Ctx) => Promise<void>> = {
    create: ({ B, org }) => refused(org.create(B, { name: "B", ownerUserId: crypto.randomUUID() })),
    nodeKey: ({ B, org }) => refused(org.nodeKey(B, crypto.randomUUID())),
    admin: ({ B, org, owner }) => refused(org.admin(B, { userId: owner, email: "o@x.test" }, { op: "positions.list" })),
    nodeRules: ({ B, org }) => refused(org.nodeRules(B, "laptop", { op: "list" })),
    epoch: ({ B, org }) => refused(org.epoch(B)),
    jwks: ({ B, org }) => refused(org.jwks(B)),
    outboxStats: ({ B, org }) => refused(org.outboxStats(B)),
    access: ({ B, org, owner }) => refused(org.access(B, owner)),
    authorize: ({ B, org, owner }) => refused(org.authorize(B, { userId: owner, sessionId: crypto.randomUUID(), deadlineMs: 60_000 })),
    verifyAudit: ({ B, org }) => refused(org.verifyAudit(B)),
    archiveStats: ({ B, org }) => refused(org.archiveStats(B)),
    presence: ({ B, org }) => refused(org.presence(B, crypto.randomUUID(), true, Date.now())),
    historyKeys: ({ B, org, owner }) => refused(org.historyKeys(B, owner)),
    nodeNames: ({ B, org }) => refused(org.nodeNames(B)),
    seedPresence: ({ B, org }) => refused(org.seedPresence(B)),
    rollup: ({ B, org, owner }) => refused(org.rollup(B, [{ session_id: crypto.randomUUID(), user_id: owner, ts: Date.now(), outcome: "ok", intent: null, node_ids: [], duration_ms: 1 }])),
    people: ({ B, org, owner }) => refused(org.people(B, { userId: owner, email: "o@x.test" }, { op: "checkAdd", body: { email: "x@y.test" } })),
    membership: ({ B, org, owner }) => refused(org.membership(B, owner)),
    usageFor: ({ B, org, owner }) => refused(org.usageFor(B, owner)),
    about: ({ B, org }) => refused(org.about(B)),
    activated: ({ B, org, owner }) => refused(org.activated(B, owner)),
    invite: ({ B, org }) => refused(org.invite(B, "0".repeat(64))),
    useInvite: ({ B, org }) => refused(org.useInvite(B, "0".repeat(64))),
    newInvite: ({ B, org, owner }) => refused(org.newInvite(B, owner)),
    setName: ({ B, org, owner }) => refused(org.setName(B, owner, "Mallory")),
    seatOwner: ({ B, org, owner }) => refused(org.seatOwner(B, { userId: owner, email: "o@x.test" })),
    suspendedAt: ({ B, org }) => refused(org.suspendedAt(B)),
    suspend: ({ B, org }) => refused(org.suspend(B, Date.now(), "o@x.test", 30)),
    resume: ({ B, org }) => refused(org.resume(B, "o@x.test")),
    roster: ({ B, org }) => refused(org.roster(B)),
    forget: ({ B, org, owner }) => refused(org.forget(B, owner)),
    destroy: ({ B, org }) => refused(org.destroy(B)),
    nodeOwner: ({ B, org }) => refused(org.nodeOwner(B, crypto.randomUUID())),
    watchNode: ({ B, org, owner }) => refused(org.watchNode(B, { userId: owner, email: "o@x.test" }, "n")),
    createServerKey: ({ B, org, owner }) => refused(org.createServerKey(B, { userId: owner, email: "o@x.test" }, null)),
    enrollServer: ({ B, org }) => refused(org.enrollServer(B, { secret: "s".repeat(43), nodeName: "n", devicePublicKey: "A".repeat(43) }, null)),
    registerNode: ({ B, org, owner }) => refused(org.registerNode(B, { userId: owner, email: "o@x.test" }, { nodeName: "n", devicePublicKey: null })),
    routingKey: ({ B, org }) => refused(org.routingKey(B, null)),
    rotateRoutingKey: ({ B, org }) => refused(org.rotateRoutingKey(B, "o@x.test")),
    routingKeyIds: ({ B, org }) => refused(org.routingKeyIds(B)),
  };

  it("has a case for every RPC method", () => {
    expect(Object.keys(CASES).sort()).toEqual(rpcMethods(OrgDO));
  });

  it.each(Object.keys(CASES))("refuses %s with another org's id, and is unchanged", async (method) => {
    const ctx = await orgOfA();
    const before = await ctx.org.verifyAudit(ctx.A);
    await CASES[method]?.(ctx);
    expect(await ctx.org.epoch(ctx.A)).toBe(0);
    expect(await ctx.org.verifyAudit(ctx.A)).toEqual(before);
  });

  it("can't be made another org's: an object named for one org refuses to become another", async () => {
    const A = crypto.randomUUID();
    const fresh = env.ORG.getByName(`org:${A}`);
    await refused(fresh.create(crypto.randomUUID(), { name: "B", ownerUserId: crypto.randomUUID() }));
    await refused(fresh.epoch(A));
  });
});

describe("NodeDO", () => {
  async function nodeOfA() {
    const A = crypto.randomUUID();
    const B = crypto.randomUUID();
    const n = crypto.randomUUID();
    const node = env.NODE.getByName(`node:${A}:${n}`);
    // Its identity, by a legitimate call, and a rule to keep.
    expect(await node.stats(A, n)).toBeNull();
    await runInDurableObject(node, (_i: NodeDO, s) => {
      s.storage.sql.exec("INSERT INTO classifications (id, path_enc, path_bidx, level, updated_by, updated_at) VALUES ('r', 'v2:x', 'b', 'C', 'a', 0)");
    });
    return { A, B, n, node };
  }
  type Ctx = Awaited<ReturnType<typeof nodeOfA>>;
  const rules = (c: Ctx) => runInDurableObject(c.node, (_i: NodeDO, s) => s.storage.sql.exec("SELECT id FROM classifications").toArray().length);
  const effect = (org: string) => ({ source: `org:${org}`, seq: 1, kind: "revoke", payload: {} });

  // Each with another org's id (B), and with this org's id but another node's.
  const CASES: Record<string, (c: Ctx, org: string, node: string) => Promise<void>> = {
    command: async (c, org, node) => { expect(await c.node.command(org, node, { type: "full_restart" })).toBe(false); },
    rules: (c, org, node) => refused(c.node.rules(org, node, KEYS, { op: "list" })),
    rulesAt: async (c, org, node) => { expect(await c.node.rulesAt(org, node, "C")).toBe(0); },
    close: async (c, org, node) => { await c.node.close(org, node, 4003, "no"); },
    apply: (c, org, node) => refused(c.node.apply(org, node, effect(org))),
    stats: async (c, org, node) => { expect(await c.node.stats(org, node)).toBeNull(); },
    inFlight: async (c, org, node) => { expect(await c.node.inFlight(org, node)).toBe(0); },
    connected: async (c, org, node) => { expect(await c.node.connected(org, node)).toBe(false); },
    retrieve: (c, org, node) => refused(c.node.retrieve(org, node, { requestId: crypto.randomUUID(), grant: "g", payload: { query: "q" }, timeoutMs: 10 })),
    purge: async (c, org, node) => { await c.node.purge(org, node); },
    verifyApi: async (c, org, node) => { expect((await c.node.verifyApi(org, node, "x")).ok).toBe(false); },
  };

  it("has a case for every RPC method", () => {
    expect(Object.keys(CASES).sort()).toEqual(rpcMethods(NodeDO));
  });

  it.each(Object.keys(CASES))("refuses %s for another org's node, and for another node of its own org", async (method) => {
    const c = await nodeOfA();
    await CASES[method]?.(c, c.B, c.n);
    await CASES[method]?.(c, c.A, crypto.randomUUID());
    expect(await rules(c)).toBe(1);
    expect(await c.node.rulesAt(c.A, c.n, "C")).toBe(1);
  });

  it("can't be made another node: an object named for one node refuses another's first call", async () => {
    const A = crypto.randomUUID();
    const n = crypto.randomUUID();
    const fresh = env.NODE.getByName(`node:${A}:${n}`);
    expect(await fresh.stats(crypto.randomUUID(), n)).toBeNull();
    await refused(fresh.rules(A, crypto.randomUUID(), KEYS, { op: "list" }));
    // Nothing bound it: its own node is still welcome.
    expect(await fresh.stats(A, n)).toBeNull();
    await runInDurableObject(fresh, (_i: NodeDO, s) => {
      expect(s.storage.sql.exec("SELECT org_id, node_id FROM identity").toArray()).toEqual([{ org_id: A, node_id: n }]);
    });
  });
});

describe("UserDO", () => {
  const end = { kind: "failed", outcome: "error", code: "internal" } as const;
  // Each with another org's id, and with this org's id but another person's.
  const CASES: Record<string, (u: DurableObjectStub<UserDO>, org: string, user: string, sid: string) => Promise<void>> = {
    frames: (u, org, user, sid) => refused(u.frames(org, user, sid, [{ seq: 1, type: "token", content: "x" }])),
    finish: (u, org, user, sid) => refused(u.finish(org, user, sid, end, 0)),
    revoke: async (u, org, user) => { expect(await u.revoke(org, user)).toBe(0); },
    purge: async (u, org, user) => { await u.purge(org, user); },
    driveFiles: (u, org, user) => refused(u.driveFiles(org, user)),
    putDriveFile: (u, org, user) => refused(u.putDriveFile(org, user, { id: "f", name: null, mimeType: null, modifiedTime: null })),
    removeDriveFiles: (u, org, user) => refused(u.removeDriveFiles(org, user)),
    driveFileType: (u, org, user) => refused(u.driveFileType(org, user, "f")),
  };

  it("has a case for every RPC method", () => {
    expect(Object.keys(CASES).sort()).toEqual(rpcMethods(UserDO));
  });

  it.each(Object.keys(CASES))("refuses %s for another org's person, and for another person of its own org", async (method) => {
    const A = crypto.randomUUID();
    const u = crypto.randomUUID();
    const user = env.USER.getByName(`user:${A}:${u}`);
    // Its identity, by a legitimate call: an end for a question it never started changes nothing.
    await user.finish(A, u, crypto.randomUUID(), end, 0);
    await CASES[method]?.(user, crypto.randomUUID(), u, crypto.randomUUID());
    await CASES[method]?.(user, A, crypto.randomUUID(), crypto.randomUUID());
    await runInDurableObject(user, (_i: UserDO, s) => {
      expect(s.storage.sql.exec("SELECT org_id, user_id FROM identity").toArray()).toEqual([{ org_id: A, user_id: u }]);
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM questions").one()).toEqual({ n: 0 });
    });
  });
});

describe("AccountDO", () => {
  const B = () => crypto.randomUUID();
  const CASES: Record<string, (a: DurableObjectStub<AccountDO>, other: string) => Promise<void>> = {
    create: (a, o) => refused(a.create(o, { email: "b@x.test", emailBidx: "b".repeat(64), provider: "password" })),
    purge: (a, o) => refused(a.purge(o)),
    profile: (a, o) => refused(a.profile(o)),
    epoch: (a, o) => refused(a.epoch(o)),
    login: (a, o) => refused(a.login(o, "correct horse")),
    setPassword: (a, o) => refused(a.setPassword(o, "another one")),
    requestOtp: (a, o) => refused(a.requestOtp(o)),
    checkOtp: (a, o) => refused(a.checkOtp(o, "123456")),
    startFamily: (a, o) => refused(a.startFamily(o)),
    rotate: (a, o) => refused(a.rotate(o, `rt2.${o}.${crypto.randomUUID()}.${"A".repeat(43)}`)),
    signOut: (a, o) => refused(a.signOut(o)),
    linkProvider: (a, o) => refused(a.linkProvider(o, "google", "g")),
    setName: (a, o) => refused(a.setName(o, "Mallory")),
    markDeleted: (a, o) => refused(a.markDeleted(o, { at: Date.now() })),
    restore: (a, o) => refused(a.restore(o)),
    markWarned: (a, o) => refused(a.markWarned(o, Date.now())),
    setDriveLink: (a, o) => refused(a.setDriveLink(o, { tokenId: "t", refreshToken: "r", googleEmail: "g@x.test" })),
    driveLink: (a, o) => refused(a.driveLink(o)),
    dropDriveLink: (a, o) => refused(a.dropDriveLink(o, "t")),
  };

  it("has a case for every RPC method", () => {
    expect(Object.keys(CASES).sort()).toEqual(rpcMethods(AccountDO));
  });

  it.each(Object.keys(CASES))("refuses %s for another account, and is unchanged", async (method) => {
    const A = crypto.randomUUID();
    const account = env.ACCOUNT.getByName(`acct:${A}`);
    await account.create(A, { email: "a@x.test", emailBidx: "a".repeat(64), password: "correct horse", provider: "password" });
    await CASES[method]?.(account, B());
    expect(await account.profile(A)).toMatchObject({ email: "a@x.test", epoch: 0, deletion: null });
    expect((await account.login(A, "correct horse")).ok).toBe(true);
  });
});

describe("RouterDO", () => {
  const effect = { source: "org:x", seq: 99, kind: "routing_metadata", payload: { mode: "off", nodes: [], teams: [] } };
  const CASES: Record<string, (r: DurableObjectStub<RouterDO>, other: string) => Promise<void>> = {
    apply: (r, o) => refused(r.apply(o, effect)),
    pendingDescriptions: (r, o) => refused(r.pendingDescriptions(o)),
    saveDescriptions: (r, o) => refused(r.saveDescriptions(o, [])),
    node: (r, o) => refused(r.node(o, crypto.randomUUID())),
    purge: (r, o) => refused(r.purge(o)),
    mode: (r, o) => refused(r.mode(o)),
    status: (r, o) => refused(r.status(o)),
    route: (r, o) => refused(r.route(o, "q", { model: "m", question: null, nodes: [], teams: [], mentionsSource: false, fileTypes: [] })),
    outcome: (r, o) => refused(r.outcome(o, { cluster: null, teams: [], queried: [], chosen: [], measured: true, cited: {}, onTime: [], late: [] })),
  };

  it("has a case for every RPC method", () => {
    expect(Object.keys(CASES).sort()).toEqual(rpcMethods(RouterDO));
  });

  it.each(Object.keys(CASES))("refuses %s for another org, and is unchanged", async (method) => {
    const A = crypto.randomUUID();
    const node = crypto.randomUUID();
    const router = env.ROUTER.getByName(`router:${A}`);
    await router.apply(A, { source: "org:a", seq: 1, kind: "routing_metadata", payload: { mode: "off", nodes: [{ id: node, teams: [], description: "mine" }], teams: [] } });
    await CASES[method]?.(router, crypto.randomUUID());
    expect(await router.pendingDescriptions(A)).toEqual([{ owner: `node:${node}`, text: "mine" }]);
  });
});

describe("HandoffDO", () => {
  const CASES: Record<string, (h: DurableObjectStub<HandoffDO>, other: string) => Promise<void>> = {
    begin: (h, o) => refused(h.begin(o, null)),
    complete: (h, o) => refused(h.complete(o, { token: "t", refreshToken: null, restored: false })),
    fail: (h, o) => refused(h.fail(o, "no")),
    status: (h, o) => refused(h.status(o, null)),
    startFlow: (h, o) => refused(h.startFlow(o, { provider: "google", nonce: "n", codeVerifier: "v", sessionId: null })),
    takeFlow: (h, o) => refused(h.takeFlow(o)),
    driveDone: (h, o) => refused(h.driveDone(o, { status: "x" })),
    takeDriveResult: (h, o) => refused(h.takeDriveResult(o)),
  };

  it("has a case for every RPC method", () => {
    expect(Object.keys(CASES).sort()).toEqual(rpcMethods(HandoffDO));
  });

  it.each(Object.keys(CASES))("refuses %s for another handoff, and is unchanged", async (method) => {
    const A = crypto.randomUUID();
    const handoff = env.HANDOFF.getByName(`handoff:${A}`);
    await handoff.begin(A, null);
    await CASES[method]?.(handoff, crypto.randomUUID());
    expect(await handoff.status(A, null)).toEqual({ token: null, refresh_token: null, account_restored: false, error: null });
  });
});

describe("PlatformDO", () => {
  it("is one object: any other name refuses every method", async () => {
    expect(rpcMethods(PlatformDO)).toEqual(["jwks", "keys", "kmsCheckedUntil", "rotate", "setKmsCheckedUntil", "signingSeed"]);
    const other = env.PLATFORM.getByName("platform:other");
    await refused(other.jwks());
    await refused(other.signingSeed());
    await refused(other.keys());
    await refused(other.rotate());
    await refused(other.kmsCheckedUntil());
    await refused(other.setKmsCheckedUntil(1));
  });
});
