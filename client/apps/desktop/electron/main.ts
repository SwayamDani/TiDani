// The desktop app's main process (plan section 6): one window onto the same screens as the
// website, served from app://tidani, sandboxed, with no Node in the page. Main holds the
// sign-in and talks to the node agent; the page reaches both only through ipc.ts.

import { app, BrowserWindow, Menu, session as sessions, shell, type WebContents } from "electron";
import { existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import tokens from "../../../../brand/tokens.json";
import { Agent } from "./agent";
import { devFlag, externalUrl, registerIpc } from "./ipc";
import { isOurPage, ORIGIN, registerScheme, servePages } from "./protocol";
import { desktopSession } from "./session";
import { keepWindowState, loadWindowState } from "./window-state";
import { checkForUpdates } from "./updates";

declare const __API_URL__: string;
declare const __LINK_HOSTS__: string;

const API_URL = process.env["TIDANI_API_URL"] ?? __API_URL__;
const AGENT_EXE = process.platform === "win32" ? "tidani-node-agent.exe" : "tidani-node-agent";
/** The packaged app's copy of the agent, or a dev checkout's build. */
const BUNDLED_AGENT = app.isPackaged
  ? join(process.resourcesPath, "bin", AGENT_EXE)
  : join(__dirname, "..", "..", "..", "..", "node", "target", "debug", AGENT_EXE);

registerScheme();

if (!app.requestSingleInstanceLock()) {
  // Already open: that one comes to the front (second-instance, below).
  app.quit();
}

let window: BrowserWindow | null = null;

/** Links leave the app for the system browser, https only; the page never navigates away. */
function contain(contents: WebContents): void {
  contents.on("will-navigate", (event, url) => {
    if (isOurPage(url)) return;
    event.preventDefault();
    const safe = externalUrl(url);
    if (safe !== null) void shell.openExternal(safe);
  });
  contents.on("will-redirect", (event, url) => {
    if (!isOurPage(url)) event.preventDefault();
  });
  contents.setWindowOpenHandler(({ url }) => {
    const safe = externalUrl(url);
    if (safe !== null) void shell.openExternal(safe);
    return { action: "deny" };
  });
  contents.on("will-attach-webview", (event) => {
    event.preventDefault();
  });
}

/** The page may use the microphone (voice questions) and write to the clipboard; nothing else. */
function limitPermissions(): void {
  const allowed = (permission: string, origin: string, mediaTypes?: readonly string[]) =>
    isOurPage(origin) &&
    ((permission === "media" && (mediaTypes ?? []).every((t) => t === "audio")) || permission === "clipboard-sanitized-write");
  sessions.defaultSession.setPermissionRequestHandler((contents, permission, callback, details) => {
    const mediaTypes = "mediaTypes" in details ? details.mediaTypes : undefined;
    callback(allowed(permission, details.requestingUrl || contents.getURL(), mediaTypes));
  });
  sessions.defaultSession.setPermissionCheckHandler((_contents, permission, origin) => allowed(permission, origin, ["audio"]));
}

function createWindow(): BrowserWindow {
  const stateFile = join(app.getPath("userData"), "window.json");
  const saved = loadWindowState(stateFile);
  const win = new BrowserWindow({
    title: "TiDani",
    width: saved.bounds?.width ?? 1280,
    height: saved.bounds?.height ?? 832,
    ...(saved.bounds === null ? {} : { x: saved.bounds.x, y: saved.bounds.y }),
    minWidth: 360,
    minHeight: 560,
    show: false,
    backgroundColor: tokens.color.light.bg,
    ...(app.isPackaged && process.platform === "linux" ? { icon: join(process.resourcesPath, "icon.png") } : {}),
    webPreferences: {
      preload: join(__dirname, "preload.cjs"),
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
      webviewTag: false,
      spellcheck: true,
      devTools: !app.isPackaged,
      additionalArguments: [`--tidani-api-url=${API_URL}`, `--tidani-link-hosts=${__LINK_HOSTS__}`, `--tidani-dev=${devFlag(app.isPackaged)}`],
    },
  });
  contain(win.webContents);
  if (saved.maximized) win.maximize();
  keepWindowState(win, stateFile);
  win.once("ready-to-show", () => {
    win.show();
  });
  void win.loadURL(`${ORIGIN}/`);
  return win;
}

app.on("second-instance", () => {
  if (window === null) return;
  if (window.isMinimized()) window.restore();
  window.show();
  window.focus();
});

app.on("web-contents-created", (_event, contents) => {
  contain(contents);
});

let quitting = false;

void app.whenReady().then(async () => {
  // The system's title bar is enough: no File, Edit, View menu bar (macOS keeps its menu bar).
  if (process.platform !== "darwin") Menu.setApplicationMenu(null);
  servePages(join(__dirname, "..", "dist"), API_URL);
  limitPermissions();

  const agent = new Agent({ bundled: BUNDLED_AGENT });
  const session = desktopSession(API_URL, join(app.getPath("userData"), "session.bin"), () => {
    for (const w of BrowserWindow.getAllWindows()) w.webContents.send("session:signed-out");
  });
  registerIpc({ apiUrl: API_URL, session, agent, dev: !app.isPackaged });
  window = createWindow();
  window.on("closed", () => {
    window = null;
  });
  checkForUpdates();

  // Sharing before the app last closed with "Keep sharing" off: carry on now it's open again.
  const status = await agent.status();
  if (status.wanted && status.state === "stopped") await agent.start().catch(() => undefined);
  // "Start sharing when I open TiDani": the agent decides (it knows the setting and whether it's registered).
  if (status.state !== "unavailable") await agent.appOpened().catch(() => undefined);
  // Starting at login is on for a new install, once; after that it is the person's toggle (Settings
  // and Knowledge), so a launch must not switch it back on. Only an installed app: a dev build's
  // agent lives in a checkout that may not be there tomorrow.
  const marker = join(app.getPath("userData"), "autostart-defaulted");
  if (app.isPackaged && status.state !== "unavailable" && !existsSync(marker)) {
    await agent.registerAtLogin().then(
      () => { writeFileSync(marker, "1"); },
      (err: unknown) => { console.error("node agent: not started at login:", err instanceof Error ? err.message : err); },
    );
  }

  app.on("before-quit", (event) => {
    if (quitting) return;
    event.preventDefault();
    quitting = true;
    void (async () => {
      const now = await agent.status();
      // "Keep sharing when TiDani closes" off: stop now, and share again when it opens.
      if (!now.keepSharing && now.state !== "unavailable") await agent.pause().catch(() => undefined);
      app.quit();
    })();
  });
});

app.on("activate", () => {
  if (window === null && app.isReady()) window = createWindow();
});

app.on("window-all-closed", () => {
  if (process.platform !== "darwin") app.quit();
});
