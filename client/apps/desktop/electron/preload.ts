// The renderer's only way out of its sandbox: the calls in ipc.ts, as `window.tidani`
// (DesktopBridge in @tidani/platform). No Electron or Node API is handed over itself.

import type { SignInTokens } from "@tidani/api";
import type { NodeStatus } from "@tidani/platform";
import type { DesktopBridge } from "@tidani/platform/desktop";
import { contextBridge, ipcRenderer } from "electron";

import type { Answer } from "./ipc";

/** Build-time settings main passes on the command line (main.ts, additionalArguments). */
function argument(name: string): string {
  const prefix = `--tidani-${name}=`;
  return process.argv.find((a) => a.startsWith(prefix))?.slice(prefix.length) ?? "";
}

async function call<T>(channel: string, ...args: unknown[]): Promise<T> {
  const answer = (await ipcRenderer.invoke(channel, ...args)) as Answer<T>;
  if (!answer.ok) throw new Error(answer.message);
  return answer.value;
}

const statusListeners = new Set<(status: NodeStatus) => void>();
ipcRenderer.on("node:status", (_event, status: NodeStatus) => {
  for (const listener of statusListeners) listener(status);
});

const signedOutListeners = new Set<() => void>();
ipcRenderer.on("session:signed-out", () => {
  for (const listener of signedOutListeners) listener();
});

const bridge: DesktopBridge = {
  apiUrl: argument("api-url"),
  dev: argument("dev") === "1",
  linkHosts: argument("link-hosts").split(",").filter((h) => h !== ""),
  session: {
    access: () => call("session:access"),
    renew: (stale) => call("session:renew", stale),
    restore: () => call("session:restore"),
    signIn: (tokens: SignInTokens) => call("session:sign-in", { access: tokens.access, refresh: tokens.refresh }),
    signOut: () => call("session:sign-out"),
    onSignedOut: (listener) => {
      signedOutListeners.add(listener);
      return () => {
        signedOutListeners.delete(listener);
      };
    },
  },
  node: {
    status: () => call("node:status"),
    onStatus: (listener) => {
      statusListeners.add(listener);
      if (statusListeners.size === 1) void call("node:watch");
      return () => {
        statusListeners.delete(listener);
        if (statusListeners.size === 0) void call("node:unwatch");
      };
    },
    identity: () => call("node:identity"),
    adopt: (registration) => call("node:adopt", registration),
    start: () => call("node:start"),
    stop: () => call("node:stop"),
    pick: (kind) => call("node:pick", kind),
    addSource: (path) => call("node:add-source", path),
    removeSource: (path) => call("node:remove-source", path),
    sources: () => call("node:sources"),
    setKeepSharing: (on) => call("node:keep-sharing", on),
    setStartWithApp: (on) => call("node:start-with-app", on),
    autostart: () => call("node:autostart"),
    setAutostart: (on) => call("node:set-autostart", on),
    openLog: () => call("node:open-log"),
    aligner: (method, path, body) => call("node:aligner", method, path, body),
  },
  openExternal: (url) => {
    void call("open-external", url);
  },
};

contextBridge.exposeInMainWorld("tidani", bridge);
