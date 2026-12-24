// The node agent, from the main process: found through ~/.swarm/agent/agent.json, started
// when it isn't running, and asked over 127.0.0.1 with the token that file holds. The renderer
// never sees that token; it reaches the agent only through the calls in ipc.ts.

import { execFile, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { constants, copyFile, mkdir, readFile, rename, stat, chmod } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { promisify } from "node:util";

import type { AlignerAnswer, NodeStatus } from "@tidani/platform";

const EXE = process.platform === "win32" ? "tidani-node-agent.exe" : "tidani-node-agent";

interface Handshake {
  readonly port: number;
  readonly token: string;
  readonly pid: number;
  readonly version: string;
}

export class AgentError extends Error {
  constructor(readonly status: number, message: string) {
    super(message);
  }
}

/** `~/.swarm`, or the agent's SWARM_AGENT_HOME when set. */
function swarmDir(): string {
  return process.env["SWARM_AGENT_HOME"] ?? join(homedir(), ".swarm");
}

async function handshake(): Promise<Handshake | null> {
  try {
    const parsed = JSON.parse(await readFile(join(swarmDir(), "agent", "agent.json"), "utf8")) as Partial<Handshake>;
    if (typeof parsed.port !== "number" || typeof parsed.token !== "string") return null;
    return parsed as Handshake;
  } catch {
    return null;
  }
}

/** Everything the agent answers that isn't a status, as the renderer gets it. */
interface RawStatus {
  state: string;
  phase?: string;
  problem?: string | null;
  message?: string;
  name: string | null;
  sharing: boolean;
  keep_sharing: boolean;
  start_with_app?: boolean;
  aligner_path?: string | null;
  aligner_built?: string | null;
}

function toStatus(raw: RawStatus): NodeStatus {
  const common = {
    name: raw.name,
    wanted: raw.sharing,
    keepSharing: raw.keep_sharing,
    startWithApp: raw.start_with_app ?? false,
    alignerPath: raw.aligner_path ?? null,
    alignerBuilt: raw.aligner_built ?? null,
  };
  switch (raw.state) {
    case "not_set_up":
    case "stopped":
    case "starting":
    case "revoked":
      return { state: raw.state, ...common };
    case "sharing":
      return { state: "sharing", indexing: raw.phase === "indexing", problem: raw.problem ?? null, ...common };
    case "failed":
      return { state: "failed", message: raw.message ?? "The aligner stopped.", ...common };
    default:
      return { state: "failed", message: `The node agent said "${raw.state}".`, ...common };
  }
}

export interface AgentOptions {
  /** The agent binary this app ships. */
  readonly bundled: string;
  /** Where it's copied to run from, since the app's own files can move (an AppImage's mount). */
  readonly installDir?: string;
}

export class Agent {
  readonly #options: AgentOptions;
  #starting: Promise<Handshake> | null = null;

  constructor(options: AgentOptions) {
    this.#options = options;
  }

  get #installed(): string {
    return join(this.#options.installDir ?? join(swarmDir(), "bin"), EXE);
  }

  /** The bundled agent, copied into place when it differs from the one there. */
  async #install(): Promise<boolean> {
    const digest = async (path: string) => createHash("sha256").update(await readFile(path)).digest("hex");
    const target = this.#installed;
    const same = await stat(target).then(async () => (await digest(target)) === (await digest(this.#options.bundled)), () => false);
    if (same) return false;
    await mkdir(join(target, ".."), { recursive: true });
    // Beside it, then over it: a running agent keeps its own file.
    const tmp = `${target}.new`;
    await copyFile(this.#options.bundled, tmp, constants.COPYFILE_FICLONE);
    if (process.platform !== "win32") await chmod(tmp, 0o755);
    await rename(tmp, target);
    return true;
  }

  async #healthy(h: Handshake): Promise<boolean> {
    try {
      const r = await fetch(`http://127.0.0.1:${String(h.port)}/health`, {
        headers: { Authorization: `Bearer ${h.token}` },
        signal: AbortSignal.timeout(2000),
      });
      return r.ok;
    } catch {
      return false;
    }
  }

  /**
   * The running agent. The first call in each launch puts this app's agent in place, and one
   * running from an older copy is asked to quit; after that, it is started only if it isn't
   * running.
   */
  async #ready(): Promise<Handshake> {
    this.#starting ??= this.#begin();
    try {
      const h = await this.#starting;
      if (await this.#healthy(h)) return h;
    } catch {
      // Didn't start last time; try again.
    }
    this.#starting = this.#launch();
    return this.#starting;
  }

  async #begin(): Promise<Handshake> {
    const updated = await this.#install();
    const held = await handshake();
    if (held !== null && (await this.#healthy(held))) {
      if (!updated) return held;
      await this.#call(held, "POST", "/quit").catch(() => undefined);
      // It removes agent.json on the way out.
      for (let i = 0; i < 50 && (await handshake()) !== null; i++) await sleep(100);
    }
    return this.#launch();
  }

  async #launch(): Promise<Handshake> {
    const child = spawn(this.#installed, ["serve"], { detached: true, stdio: "ignore", windowsHide: true });
    child.unref();
    for (let i = 0; i < 50; i++) {
      await sleep(100);
      // Ours, or one that started first (at login): either serves.
      const h = await handshake();
      if (h !== null && (await this.#healthy(h))) return h;
    }
    throw new AgentError(503, "The node agent didn't start.");
  }

  /** Start the agent at login from now on. Safe to call every launch. */
  async registerAtLogin(): Promise<void> {
    await this.#ready();
    await promisify(execFile)(this.#installed, ["install"], { windowsHide: true });
  }

  async #call(h: Handshake, method: string, path: string, body?: unknown): Promise<Response> {
    return fetch(`http://127.0.0.1:${String(h.port)}${path}`, {
      method,
      headers: { Authorization: `Bearer ${h.token}`, ...(body === undefined ? {} : { "Content-Type": "application/json" }) },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      signal: AbortSignal.timeout(60_000),
    });
  }

  async #request(method: string, path: string, body?: unknown): Promise<Response> {
    const h = await this.#ready();
    const r = await this.#call(h, method, path, body);
    if (r.ok) return r;
    const detail = await r.json().then((b: unknown) => (b as { detail?: unknown }).detail, () => undefined);
    throw new AgentError(r.status, typeof detail === "string" ? detail : `The node agent answered ${String(r.status)}.`);
  }

  async status(): Promise<NodeStatus> {
    try {
      return toStatus((await (await this.#request("GET", "/status")).json()) as RawStatus);
    } catch (err) {
      const message = err instanceof Error ? err.message : "The node agent isn't running.";
      return { state: "unavailable", message, name: null, wanted: false, keepSharing: true, startWithApp: false, alignerPath: null, alignerBuilt: null };
    }
  }

  async identity(): Promise<{ publicKey: string; hostname: string | null }> {
    const body = (await (await this.#request("GET", "/identity")).json()) as { device_public_key: string; hostname?: string | null };
    return { publicKey: body.device_public_key, hostname: body.hostname ?? null };
  }

  async adopt(registration: unknown, serverUrl: string): Promise<void> {
    await this.#request("PUT", "/identity", { registration, server_url: serverUrl });
  }

  async start(): Promise<void> {
    await this.#request("POST", "/start");
  }

  async stop(): Promise<void> {
    await this.#request("POST", "/stop");
  }

  /** Stop for now; the next start shares again. */
  async pause(): Promise<void> {
    await this.#request("POST", "/pause");
  }

  async sources(): Promise<readonly string[]> {
    return (await (await this.#request("GET", "/sources")).json()) as string[];
  }

  async addSource(path: string): Promise<string> {
    return ((await (await this.#request("POST", "/sources", { path })).json()) as { path: string }).path;
  }

  async removeSource(path: string): Promise<void> {
    await this.#request("DELETE", "/sources", { path });
  }

  async setKeepSharing(on: boolean): Promise<void> {
    await this.#request("PUT", "/settings", { keep_sharing: on });
  }

  async setStartWithApp(on: boolean): Promise<void> {
    await this.#request("PUT", "/settings", { start_with_app: on });
  }

  async autostart(): Promise<boolean> {
    return ((await (await this.#request("GET", "/autostart")).json()) as { enabled: boolean }).enabled;
  }

  async setAutostart(on: boolean): Promise<void> {
    await this.#request("POST", "/autostart", { enabled: on });
  }

  /** TiDani just opened: the agent starts sharing if the person asked for that. Best effort. */
  async appOpened(): Promise<void> {
    await this.#request("POST", "/app-opened");
  }

  /** The sharing program's log file. */
  get logPath(): string {
    return join(swarmDir(), "logs", "aligner.log");
  }

  /** One of the aligner's routes, through the agent, answered as it answered. */
  async aligner(method: string, path: string, body?: unknown): Promise<AlignerAnswer> {
    const h = await this.#ready();
    const r = await this.#call(h, method, `/aligner${path}`, body);
    return { status: r.status, body: await r.json().catch(() => null) };
  }
}

/** Calls `listener` with each new status while anyone listens, every couple of seconds. */
export function watchStatus(agent: Agent, listener: (status: NodeStatus) => void): () => void {
  const watch = { on: true, last: "" };
  // Read afresh after each wait: it may have been stopped meanwhile.
  const on = () => watch.on;
  void (async () => {
    while (on()) {
      const status = await agent.status();
      const key = JSON.stringify(status);
      if (key !== watch.last && on()) {
        watch.last = key;
        listener(status);
      }
      await sleep(2000);
    }
  })();
  return () => {
    watch.on = false;
  };
}
