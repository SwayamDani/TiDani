// Pinned to node_connect.json, as shared/tests/test_node_connect_vectors.py pins the Python verifier.

import { vectors } from "@swarm/testing";
import { describe, expect, it } from "vitest";
import {
  ClockSkewError, clockSkewRefusal, CONNECT_AUDIENCE, type ConnectClaims, ConnectError, importPublicKey, NODE_API_AUDIENCE, peekConnect, ReplayCache, verifyConnect,
} from "../src/index.ts";

interface NodeConnect {
  keys: Record<string, { seed: string; public: string }>;
  verify: {
    context: { now: number; node_id: string; org_id: string; leeway_seconds: number };
    key: string;
    cases: {
      name: string;
      token: string;
      outcome: "ok" | "clock_skew" | "refused";
      peek: { node_id: string; org_id: string } | null;
      claims?: ConnectClaims;
      skew_seconds?: number;
    }[];
  };
  replay: { key: string; leeway_seconds: number; steps: { name: string; token: string; now: number; first_use: boolean }[] };
  public_keys_invalid: { name: string; public: string }[];
  clock_skew_refusals: { skew_seconds: number; server_time: number; body: unknown }[];
}

const V = vectors("node_connect") as NodeConnect;
const CTX = V.verify.context;
const at = (seconds: number): Date => new Date(seconds * 1000);

function publicOf(name: string): string {
  const entry = V.keys[name];
  if (entry === undefined) throw new Error(`no key ${name}`);
  return entry.public;
}

async function outcome(token: string): Promise<[string, ConnectClaims | number | undefined]> {
  try {
    const claims = await verifyConnect(token, {
      publicKey: await importPublicKey(publicOf(V.verify.key)), nodeId: CTX.node_id, orgId: CTX.org_id,
      leewaySeconds: CTX.leeway_seconds, now: at(CTX.now),
    });
    return ["ok", claims];
  } catch (err) {
    if (err instanceof ClockSkewError) return ["clock_skew", err.skewSeconds];
    if (err instanceof ConnectError) return ["refused", undefined];
    throw err;
  }
}

describe("connect tokens", () => {
  it.each(Object.keys(V.keys))("imports the %s public key", async (name) => {
    await expect(importPublicKey(publicOf(name))).resolves.toBeDefined();
  });

  it.each(V.public_keys_invalid)("refuses a public key: $name", async (c) => {
    await expect(importPublicKey(c.public)).rejects.toBeInstanceOf(ConnectError);
  });

  it.each(V.verify.cases)("verifies $name", async (c) => {
    expect(await outcome(c.token)).toEqual([c.outcome, c.claims ?? c.skew_seconds]);
  });

  it.each(V.verify.cases)("peeks $name", (c) => {
    const found = peekConnect(c.token);
    expect(found === null ? null : { node_id: found.nodeId, org_id: found.orgId }).toEqual(c.peek);
  });

  it.each(V.clock_skew_refusals)("tells a person their clock is $skew_seconds s off", (c) => {
    expect(clockSkewRefusal(c.skew_seconds, c.server_time)).toEqual(c.body);
  });

  it("refuses a replayed jti until its token could not pass anyway", async () => {
    const cache = new ReplayCache(V.replay.leeway_seconds);
    const publicKey = await importPublicKey(publicOf(V.replay.key));
    for (const step of V.replay.steps) {
      const claims = await verifyConnect(step.token, {
        publicKey, nodeId: CTX.node_id, orgId: CTX.org_id, leewaySeconds: V.replay.leeway_seconds, now: at(step.now),
      });
      expect(cache.firstUse(claims, at(step.now)), step.name).toBe(step.first_use);
    }
  });

  it("forgets an expired jti, and refuses when full", () => {
    const base = { aud: "swarm-relay-aligner", sub: CTX.node_id, org: CTX.org_id, jti: "a".repeat(32), iat: 0, exp: 60 };
    const cache = new ReplayCache(10, 2);
    expect(cache.firstUse(base, at(0))).toBe(true);
    expect(cache.firstUse(base, at(69))).toBe(false);
    const later = { ...base, iat: 70, exp: 130 };
    expect(cache.firstUse({ ...later, jti: "b".repeat(32) }, at(70))).toBe(true);
    expect(cache.size).toBe(1);
    expect(cache.firstUse({ ...later, jti: "c".repeat(32) }, at(70))).toBe(true);
    expect(cache.firstUse({ ...later, jti: "d".repeat(32) }, at(70))).toBe(false);
  });
});

describe("audiences (vectors)", () => {
  const api = (V as unknown as { api: { audience: string; cases: { name: string; token: string; api: string; connect: string }[] } }).api;

  it("is the API audience the vectors name", () => {
    expect(api.audience).toBe(NODE_API_AUDIENCE);
  });

  for (const c of api.cases) {
    it(`honours ${c.name} for its own audience only`, async () => {
      for (const [audience, expected] of [[NODE_API_AUDIENCE, c.api], [CONNECT_AUDIENCE, c.connect]] as const) {
        let got = "ok";
        try {
          await verifyConnect(c.token, {
            audience, publicKey: await importPublicKey(publicOf(V.verify.key)), nodeId: CTX.node_id, orgId: CTX.org_id,
            leewaySeconds: CTX.leeway_seconds, now: at(CTX.now),
          });
        } catch (err) {
          if (!(err instanceof ConnectError)) throw err;
          got = "refused";
        }
        expect(got, audience).toBe(expected);
      }
    });
  }
});
