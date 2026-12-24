// What the renderer may ask the main process for, and nothing more. Every call is checked to
// come from the app's own page in its top frame (never a frame or a page it navigated to), and
// every argument is checked before use. Answers go back as {ok, value} or {ok: false, message},
// so the renderer sees the message itself rather than Electron's wrapping of it.

import type { RefreshingSession } from "@tidani/api";
import { BrowserWindow, dialog, ipcMain, shell, type IpcMainInvokeEvent } from "electron";

import { Agent, watchStatus } from "./agent";
import { isOurPage } from "./protocol";

export type Answer<T> = { readonly ok: true; readonly value: T } | { readonly ok: false; readonly message: string };

export class Refused extends Error {}

function fromOurPage(event: IpcMainInvokeEvent): boolean {
  const frame = event.senderFrame;
  return frame !== null && frame === event.sender.mainFrame && isOurPage(frame.url);
}

const isString = (v: unknown): v is string => typeof v === "string";

function handle(channel: string, run: (event: IpcMainInvokeEvent, ...args: unknown[]) => Promise<unknown>): void {
  ipcMain.handle(channel, async (event, ...args: unknown[]): Promise<Answer<unknown>> => {
    if (!fromOurPage(event)) return { ok: false, message: "Not allowed" };
    try {
      return { ok: true, value: await run(event, ...args) };
    } catch (err) {
      return { ok: false, message: err instanceof Error ? err.message : "Something went wrong." };
    }
  });
}

function need<T>(value: unknown, check: (v: unknown) => v is T, what: string): T {
  if (!check(value)) throw new Refused(`Expected ${what}`);
  return value;
}

/** An https address, or none: the only kind the system browser is handed. */
export function externalUrl(value: unknown): string | null {
  if (!isString(value)) return null;
  try {
    const url = new URL(value);
    return url.protocol === "https:" ? url.toString() : null;
  } catch {
    return null;
  }
}

/** Open the log in the system's viewer; when nothing opens it, show the file in its folder. */
export async function openLog(path: string): Promise<void> {
  const failure = await shell.openPath(path);
  if (failure !== "") shell.showItemInFolder(path);
}

/** The value of the `--tidani-dev` argument main hands the preload: the log button is for development builds only. */
export const devFlag = (packaged: boolean): "0" | "1" => (packaged ? "0" : "1");

export interface IpcDeps {
  readonly apiUrl: string;
  readonly session: RefreshingSession;
  readonly agent: Agent;
  /** Development build: offers the log. A packaged app doesn't even answer for it. */
  readonly dev?: boolean;
}

export function registerIpc({ apiUrl, session, agent, dev = false }: IpcDeps): void {
  handle("session:access", () => session.access());
  handle("session:renew", (_e, stale) => session.renew(need(stale, isString, "a token")));
  handle("session:restore", async () => (await session.access()) !== null);
  handle("session:sign-in", async (_e, tokens) => {
    const t = tokens as { access?: unknown; refresh?: unknown } | null;
    if (t === null || typeof t !== "object" || !isString(t.access)) throw new Refused("Expected tokens");
    // The desktop is always given one; without it nothing could be kept or refreshed.
    if (!isString(t.refresh)) throw new Refused("This sign-in can't be kept: no refresh token.");
    await session.signIn({ access: t.access, refresh: t.refresh });
  });
  handle("session:sign-out", () => session.signOut());

  handle("node:status", () => agent.status());
  handle("node:identity", () => agent.identity());
  handle("node:adopt", (_e, registration) => {
    if (registration === null || typeof registration !== "object") throw new Refused("Expected a registration");
    return agent.adopt(registration, apiUrl);
  });
  handle("node:start", () => agent.start());
  handle("node:stop", () => agent.stop());
  handle("node:sources", () => agent.sources());
  handle("node:add-source", (_e, path) => agent.addSource(need(path, isString, "a path")));
  handle("node:remove-source", (_e, path) => agent.removeSource(need(path, isString, "a path")));
  handle("node:keep-sharing", (_e, on) => agent.setKeepSharing(need(on, (v): v is boolean => typeof v === "boolean", "true or false")));
  handle("node:start-with-app", (_e, on) => agent.setStartWithApp(need(on, (v): v is boolean => typeof v === "boolean", "true or false")));
  handle("node:autostart", () => agent.autostart());
  handle("node:set-autostart", (_e, on) => agent.setAutostart(need(on, (v): v is boolean => typeof v === "boolean", "true or false")));
  if (dev) handle("node:open-log", () => openLog(agent.logPath));
  handle("node:aligner", (_e, method, path, body) => {
    const m = need(method, (v): v is "GET" | "POST" | "PUT" => v === "GET" || v === "POST" || v === "PUT", "GET, POST or PUT");
    const p = need(path, (v): v is string => isString(v) && v.startsWith("/"), "a path");
    return agent.aligner(m, p, body);
  });
  handle("node:pick", async (event, kind) => {
    const k = need(kind, (v): v is "folders" | "files" => v === "folders" || v === "files", "folders or files");
    const window = BrowserWindow.fromWebContents(event.sender);
    const options = { properties: [k === "folders" ? "openDirectory" as const : "openFile" as const, "multiSelections" as const] };
    const picked = window === null ? await dialog.showOpenDialog(options) : await dialog.showOpenDialog(window, options);
    return picked.canceled ? [] : picked.filePaths;
  });

  // Status changes, pushed to each page that asked for them until it goes away.
  const watching = new Map<number, () => void>();
  handle("node:watch", (event) => {
    const contents = event.sender;
    if (!watching.has(contents.id)) {
      const stop = watchStatus(agent, (status) => {
        if (!contents.isDestroyed()) contents.send("node:status", status);
      });
      watching.set(contents.id, stop);
      contents.once("destroyed", () => {
        stop();
        watching.delete(contents.id);
      });
    }
    return Promise.resolve();
  });
  handle("node:unwatch", (event) => {
    watching.get(event.sender.id)?.();
    watching.delete(event.sender.id);
    return Promise.resolve();
  });

  handle("open-external", async (_e, url) => {
    const safe = externalUrl(url);
    if (safe === null) throw new Refused("Only https links open outside the app.");
    await shell.openExternal(safe);
  });
}
