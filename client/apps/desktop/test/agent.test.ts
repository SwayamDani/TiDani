import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { Agent } from "../electron/agent";

interface Call { method: string; path: string; body: unknown }

let calls: Call[];
let answers: Record<string, unknown>;

/** An agent whose files are in place and whose HTTP is a fake that records what it is asked. */
function agent(): Agent {
  const home = mkdtempSync(join(tmpdir(), "tidani-agent-"));
  process.env["SWARM_AGENT_HOME"] = home;
  mkdirSync(join(home, "agent"), { recursive: true });
  writeFileSync(join(home, "agent", "agent.json"), JSON.stringify({ port: 4242, token: "t0k", pid: 1, version: "1" }));
  const exe = process.platform === "win32" ? "tidani-node-agent.exe" : "tidani-node-agent";
  const bundled = join(home, "bundled");
  const installDir = join(home, "bin");
  mkdirSync(installDir, { recursive: true });
  writeFileSync(bundled, "same");
  writeFileSync(join(installDir, exe), "same");
  return new Agent({ bundled, installDir });
}

beforeEach(() => {
  calls = [];
  answers = {};
  vi.stubGlobal("fetch", vi.fn((url: string, init?: RequestInit) => {
    const path = new URL(url).pathname;
    const body: unknown = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
    calls.push({ method: init?.method ?? "GET", path, body });
    expect((init?.headers as Record<string, string>)["Authorization"]).toBe("Bearer t0k");
    if (path === "/health") return Promise.resolve(Response.json({}));
    const answer = answers[`${init?.method ?? "GET"} ${path}`];
    return Promise.resolve(answer instanceof Response ? answer : Response.json(answer ?? {}));
  }));
});

afterEach(() => {
  vi.unstubAllGlobals();
  delete process.env["SWARM_AGENT_HOME"];
});

const asked = () => calls.filter((c) => c.path !== "/health");

describe("the agent's status", () => {
  it("carries the new fields", async () => {
    answers["GET /status"] = {
      state: "sharing", phase: "indexing", problem: null, name: "ana-laptop", sharing: true, keep_sharing: false,
      start_with_app: true, aligner_path: "/home/ana/.swarm/bin/aligner", aligner_built: "2026-11-01T00:00:00Z",
    };
    expect(await agent().status()).toEqual({
      state: "sharing", indexing: true, problem: null, name: "ana-laptop", wanted: true, keepSharing: false,
      startWithApp: true, alignerPath: "/home/ana/.swarm/bin/aligner", alignerBuilt: "2026-11-01T00:00:00Z",
    });
  });

  it("defaults them for an agent that doesn't send them yet", async () => {
    answers["GET /status"] = { state: "stopped", name: null, sharing: false, keep_sharing: true };
    expect(await agent().status()).toMatchObject({ startWithApp: false, alignerPath: null, alignerBuilt: null });
  });
});

describe("the agent's settings", () => {
  it("sets start with the app", async () => {
    await agent().setStartWithApp(true);
    expect(asked()).toEqual([{ method: "PUT", path: "/settings", body: { start_with_app: true } }]);
  });

  it("keeps keep_sharing as it was", async () => {
    await agent().setKeepSharing(false);
    expect(asked()).toEqual([{ method: "PUT", path: "/settings", body: { keep_sharing: false } }]);
  });

  it("reads and sets the start at login", async () => {
    answers["GET /autostart"] = { enabled: true };
    const a = agent();
    expect(await a.autostart()).toBe(true);
    await a.setAutostart(false);
    expect(asked()).toEqual([
      { method: "GET", path: "/autostart", body: undefined },
      { method: "POST", path: "/autostart", body: { enabled: false } },
    ]);
  });

  it("tells the agent the app opened", async () => {
    await agent().appOpened();
    expect(asked()).toEqual([{ method: "POST", path: "/app-opened", body: undefined }]);
  });

  it("says the agent's refusal in its own words", async () => {
    answers["POST /autostart"] = Response.json({ detail: "Can't write the login entry." }, { status: 500 });
    await expect(agent().setAutostart(true)).rejects.toThrow("Can't write the login entry.");
  });

  it("puts the log where the agent writes it", () => {
    const a = agent();
    expect(a.logPath).toBe(join(process.env["SWARM_AGENT_HOME"] as string, "logs", "aligner.log"));
  });
});
