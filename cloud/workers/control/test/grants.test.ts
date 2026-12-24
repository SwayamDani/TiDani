// OrgDO's keys and grants (P4.2): the KEK under the root, the org's own grant keys and their
// lifecycle on the alarm, and grants an aligner of this org (and only this org) accepts.

import { parseClearance } from "@swarm/contracts";
import { CryptoError, keysFromJwks, verifyGrant } from "@swarm/crypto";
import { KmsRoot, MasterKeyRoot } from "@swarm/kms";
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { JWKS_REFRESH_SECONDS, MAX_GRANT_LIFETIME_SECONDS, ROTATE_AFTER_SECONDS } from "../src/grant-keys.ts";
import { OrgKeys, rootFromEnv } from "../src/keys.ts";
import type { OrgDO } from "../src/org.ts";
import { seed, V } from "./worlds.ts";

const call = <T>(p: PromiseLike<T>): Promise<T> => Promise.resolve(p);
const DEADLINE_MS = 120_000;

function sql<T>(org: DurableObjectStub<OrgDO>, body: (sql: SqlStorage) => T): Promise<T> {
  return runInDurableObject(org, (_instance: OrgDO, state) => body(state.storage.sql));
}

type KeyState = { kid: string; state: string };
const states = (org: DurableObjectStub<OrgDO>) =>
  sql(org, (s) => s.exec<KeyState>("SELECT kid, state FROM grant_keys ORDER BY created_at, kid").toArray());

/** Move a timestamp column of every row in `state` back by `seconds`, as if that long had passed. */
const age = (org: DurableObjectStub<OrgDO>, state: string, column: string, seconds: number) =>
  sql(org, (s) => s.exec(`UPDATE grant_keys SET ${column} = ${column} - ? WHERE state = ?`, seconds * 1000 + 1000, state));

async function newOrg() {
  const orgId = crypto.randomUUID();
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "keys", ownerUserId: crypto.randomUUID() });
  return { orgId, org };
}

describe("keys", () => {
  it("creates the org's KEK under the root, and a grant key sealed under it, on first use", async () => {
    const { orgId, org } = await newOrg();
    const jwks = await org.jwks(orgId);
    expect(jwks.keys).toHaveLength(1);
    expect(jwks.keys[0]).toMatchObject({ kty: "OKP", crv: "Ed25519", alg: "EdDSA", use: "sig" });
    const rows = await sql(org, (s) => ({
      kek: s.exec<{ version: number; state: string }>("SELECT version, state FROM kek").toArray(),
      deks: s.exec<{ purpose: string; subject: string }>("SELECT purpose, subject FROM data_keys").toArray(),
      sealed: s.exec<{ private_key_enc: string }>("SELECT private_key_enc FROM grant_keys").one().private_key_enc,
    }));
    expect(rows.kek).toEqual([{ version: 1, state: "active" }]);
    expect(rows.deks).toEqual([{ purpose: "grant_signing_keys.private_key", subject: "" }]);
    expect(rows.sealed).toMatch(/^v2:[0-9a-f-]{36}:/);
    expect(await org.jwks(orgId)).toEqual(jwks);
  });

  it("opens what it sealed from a fresh start, and nothing under another root", async () => {
    const { orgId, org } = await newOrg();
    await org.jwks(orgId);
    await runInDurableObject(org, async (_instance: OrgDO, state) => {
      const row = state.storage.sql.exec<{ kid: string; private_key_enc: string }>("SELECT kid, private_key_enc FROM grant_keys").one();
      const at = { row: row.kid };
      const fresh = new OrgKeys(state.storage.sql, () => new MasterKeyRoot("ab".repeat(32)), `org:${orgId}`);
      expect(await fresh.open(row.private_key_enc, "grant_signing_keys.private_key", at)).toMatch(/^[A-Za-z0-9+/]{43}=$/);
      const wrongRoot = new OrgKeys(state.storage.sql, () => new MasterKeyRoot("cd".repeat(32)), `org:${orgId}`);
      await expect(wrongRoot.open(row.private_key_enc, "grant_signing_keys.private_key", at)).rejects.toThrow();
      const wrongRow = new OrgKeys(state.storage.sql, () => new MasterKeyRoot("ab".repeat(32)), `org:${orgId}`);
      await expect(wrongRow.open(row.private_key_enc, "grant_signing_keys.private_key", { row: "gk-other" })).rejects.toBeInstanceOf(CryptoError);
    });
  });

  it("takes its root from the environment: KMS when configured, else MASTER_KEY, else none", () => {
    const base = { ...env, KMS_KEY_ARNS: "", MASTER_KEY: "" } as Env;
    const arn = "arn:aws:kms:us-east-1:111122223333:key/mrk-1234abcd12ab34cd56ef1234567890ab";
    expect(rootFromEnv({ ...base, KMS_KEY_ARNS: arn, AWS_ACCESS_KEY_ID: "AKID", AWS_SECRET_ACCESS_KEY: "s", MASTER_KEY: "ab".repeat(32) })).toBeInstanceOf(KmsRoot);
    expect(() => rootFromEnv({ ...base, KMS_KEY_ARNS: arn })).toThrow("credentials");
    expect(rootFromEnv({ ...base, MASTER_KEY: "ab".repeat(32) })).toBeInstanceOf(MasterKeyRoot);
    expect(() => rootFromEnv(base)).toThrow("no key root");
  });
});

describe("rotation", () => {
  it("stages, promotes and retires on the alarm, publishing every key a live grant may name", async () => {
    const { orgId, org } = await newOrg();
    await org.jwks(orgId);
    const [first] = await states(org);
    expect(await runInDurableObject(org, (_i: OrgDO, state) => state.storage.getAlarm())).not.toBeNull();

    // Not yet due: nothing moves.
    await runDurableObjectAlarm(org);
    expect(await states(org)).toEqual([{ kid: first?.kid, state: "active" }]);

    await age(org, "active", "activated_at", ROTATE_AFTER_SECONDS);
    await runDurableObjectAlarm(org);
    const staged = await states(org);
    expect(staged.map((k) => k.state)).toEqual(["active", "next"]);
    expect((await org.jwks(orgId)).keys.map((k) => k.kid)).toEqual(staged.map((k) => k.kid));

    // Published less than an aligner's refresh: still not signing.
    await runDurableObjectAlarm(org);
    expect((await states(org)).map((k) => k.state)).toEqual(["active", "next"]);
    await age(org, "next", "created_at", JWKS_REFRESH_SECONDS);
    await runDurableObjectAlarm(org);
    const byKid = async () => Object.fromEntries((await states(org)).map((k) => [k.kid, k.state]));
    expect(await byKid()).toEqual({ [first?.kid ?? ""]: "retiring", [staged[1]?.kid ?? ""]: "active" });
    expect((await org.jwks(orgId)).keys).toHaveLength(2);

    await age(org, "retiring", "retiring_at", MAX_GRANT_LIFETIME_SECONDS);
    await runDurableObjectAlarm(org);
    expect(await byKid()).toEqual({ [first?.kid ?? ""]: "retired", [staged[1]?.kid ?? ""]: "active" });
    expect((await org.jwks(orgId)).keys.map((k) => k.kid)).toEqual([staged[1]?.kid]);
  });
});

describe("authorize", () => {
  async function world() {
    const s = await seed(V.worlds.acme, []);
    const id = (label: string) => s.ids.get(label) ?? "";
    return { ...s, id, verifyKeys: await keysFromJwks(await s.org.jwks(s.orgId)) };
  }

  it("mints one grant per node the person may reach, each verifiable by that node", async () => {
    const { orgId, org, id, verifyKeys } = await world();
    const sessionId = crypto.randomUUID();
    const out = await org.authorize(orgId, { userId: id("bob"), sessionId, deadlineMs: DEADLINE_MS });
    expect(Object.fromEntries(out.eligible.map((e) => [e.name, e.level]))).toEqual(V.cases.find((c) => c.user === "bob")?.grants);
    expect(out.epoch).toBe(0);
    for (const e of out.eligible) {
      const claims = await verifyGrant(e.grant, { keys: verifyKeys, issuer: "swarm-server", orgId, nodeId: e.nodeId, floor: parseClearance("A") });
      expect(claims).toMatchObject({ aud: e.nodeId, org: orgId, sub: id("bob"), lvl: e.level, sid: sessionId });
      expect(claims.exp - claims.iat).toBe(DEADLINE_MS / 1000 + 10);
    }
    // A grant is for its own node only.
    const [a, b] = out.eligible;
    if (a === undefined || b === undefined) throw new Error("expected two grants");
    await expect(verifyGrant(a.grant, { keys: verifyKeys, issuer: "swarm-server", orgId, nodeId: b.nodeId, floor: parseClearance("A") })).rejects.toThrow();
  });

  it("narrows by scope and by node name, never widens", async () => {
    const { orgId, org, id } = await world();
    const base = { userId: id("bob"), sessionId: crypto.randomUUID(), deadlineMs: DEADLINE_MS };
    const company = await org.authorize(orgId, { ...base, scope: "company" });
    expect(company.eligible.map((e) => e.name)).toEqual(["wiki"]);
    const named = await org.authorize(orgId, { ...base, nodes: ["sales-deals", "eng-docs", "nonexistent"] });
    expect(named.eligible.map((e) => e.name)).toEqual(["sales-deals"]);
  });

  it("mints nothing for someone outside the workspace", async () => {
    const { orgId, org } = await world();
    const out = await org.authorize(orgId, { userId: crypto.randomUUID(), sessionId: crypto.randomUUID(), deadlineMs: DEADLINE_MS });
    expect(out).toEqual({ eligible: [], belowFloor: [], epoch: 0, role: "member", levels: {} , teams: [] });
  });

  it("refuses a deadline past the grant lifetime, and ids that are not canonical", async () => {
    const { orgId, org, id } = await world();
    const ok = { userId: id("bob"), sessionId: crypto.randomUUID(), deadlineMs: DEADLINE_MS };
    await expect(call(org.authorize(orgId, { ...ok, deadlineMs: 301_000 }))).rejects.toThrow("deadline");
    await expect(call(org.authorize(orgId, { ...ok, deadlineMs: 0 }))).rejects.toThrow("deadline");
    await expect(call(org.authorize(orgId, { ...ok, sessionId: "s-1" }))).rejects.toThrow("canonical");
    await expect(call(org.authorize(crypto.randomUUID(), ok))).rejects.toThrow("not this org");
  });

  it("signs with keys another org's aligners do not accept", async () => {
    const one = await world();
    const other = await newOrg();
    const otherKeys = await keysFromJwks(await other.org.jwks(other.orgId));
    const out = await one.org.authorize(one.orgId, { userId: one.id("carol"), sessionId: crypto.randomUUID(), deadlineMs: DEADLINE_MS });
    const [grant] = out.eligible;
    if (grant === undefined) throw new Error("expected a grant");
    await expect(verifyGrant(grant.grant, { keys: otherKeys, issuer: "swarm-server", orgId: one.orgId, nodeId: grant.nodeId, floor: parseClearance("A") })).rejects.toThrow();
  });
});

describe("the control Worker's grant-key route", () => {
  it("serves an org's JWKS, and a 404 for an org that is not on OrgDO", async () => {
    const { orgId, org } = await newOrg();
    const response = await exports.default.fetch(`https://control.internal/.well-known/swarm-grant-keys/${orgId}`);
    expect(response.status).toBe(200);
    expect(await response.json()).toEqual(await org.jwks(orgId));
    const missing = await exports.default.fetch(`https://control.internal/.well-known/swarm-grant-keys/${crypto.randomUUID()}`);
    expect(missing.status).toBe(404);
  });
});
