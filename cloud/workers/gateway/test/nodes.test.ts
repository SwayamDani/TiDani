// A node's own traffic: its connect token (on /relay/aligner) and its device-signed HTTP calls
// go to control naming the node, unverified here; an access token on the same path is checked.

import { CONNECT_TYPE, toBase64Url } from "@swarm/crypto";
import { beforeEach, describe, expect, it } from "vitest";
import worker from "../src/index.ts";
import { account, type Control, fakeControl, testEnv } from "./helpers.ts";

const ORG = "0b9f5a2e-6c1d-4a8e-9f3b-2d7c4e1a5b60";
const NODE = "c3d4e5f6-a7b8-4c9d-8e0f-1a2b3c4d5e6f";

/** A node's token as the aligner sends it. Its signature is never checked here, so none is made. */
function nodeToken(claims: Record<string, unknown> = {}): string {
  const part = (value: unknown) => toBase64Url(new TextEncoder().encode(JSON.stringify(value)));
  return `${part({ alg: "EdDSA", typ: CONNECT_TYPE })}.${part({ sub: NODE, org: ORG, ...claims })}.c2ln`;
}

let control: Control;
beforeEach(async () => {
  control = await fakeControl();
  await account();
});

describe("a node's socket", () => {
  it("goes to control with the ids its connect token names, in headers only the gateway sets", async () => {
    const token = nodeToken();
    await worker.fetch(new Request("https://api.swarm.test/relay/aligner", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": token, "X-Swarm-Node": "someone-else" },
    }), testEnv(control));
    const headers = control.seen[0]?.headers;
    expect(headers?.get("X-Swarm-Org")).toBe(ORG);
    expect(headers?.get("X-Swarm-Node")).toBe(NODE);
    expect(headers?.get("Sec-WebSocket-Protocol")).toBe(token);
  });

  it("still checks an access token on the same path", async () => {
    const response = await worker.fetch(new Request("https://api.swarm.test/relay/aligner", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": "garbage" },
    }), testEnv(control));
    expect(response.status).toBe(403);
    expect(control.seen).toEqual([]);
  });
});

describe("a node's own HTTP call", () => {
  it("goes to control with the ids its device-signed token names, its body kept, never checked here", async () => {
    const token = nodeToken({ aud: "swarm-node-api" });
    const response = await worker.fetch(new Request("https://api.swarm.test/aligner/verify", {
      method: "POST", headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", "X-Swarm-Node": "spoofed" },
      body: JSON.stringify({ orchestrator_id: ORG }),
    }), testEnv(control));
    expect(response.status).toBe(200);
    const seen = control.seen[0];
    expect(seen?.headers.get("X-Swarm-Org")).toBe(ORG);
    expect(seen?.headers.get("X-Swarm-Node")).toBe(NODE);
    expect(seen?.headers.get("Authorization")).toBe(`Bearer ${token}`);
    expect(seen?.body).toBe(JSON.stringify({ orchestrator_id: ORG }));
    for (const path of ["/relay/classifications/version", "/aligner/classifications", "/connectors/gdrive/oauth/synced", "/connectors/gdrive/oauth/files/f1/export"]) {
      await worker.fetch(new Request(`https://api.swarm.test${path}`, { headers: { Authorization: `Bearer ${token}` } }), testEnv(control));
    }
    expect(control.seen.map((s) => s.headers.get("X-Swarm-Node"))).toEqual(Array(5).fill(NODE));
  });
});
