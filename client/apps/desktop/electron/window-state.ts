// Where the window was, so it opens there again. The first launch fills the screen, as other
// desktop apps do. A saved position that is off every screen now (a monitor unplugged) is dropped.

import { screen, type BrowserWindow, type Rectangle } from "electron";
import { readFileSync, writeFileSync } from "node:fs";

export interface WindowState {
  readonly bounds: Rectangle | null;
  readonly maximized: boolean;
}

const FIRST_LAUNCH: WindowState = { bounds: null, maximized: true };

function onAScreen(b: Rectangle): boolean {
  return screen.getAllDisplays().some((d) => {
    const w = d.workArea;
    return b.x < w.x + w.width && b.x + b.width > w.x && b.y < w.y + w.height && b.y + b.height > w.y;
  });
}

export function loadWindowState(file: string): WindowState {
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as { bounds?: Partial<Rectangle>; maximized?: unknown };
    const b = raw.bounds;
    const valid = b !== undefined && [b.x, b.y, b.width, b.height].every((n) => typeof n === "number" && Number.isFinite(n));
    const bounds = valid ? (b as Rectangle) : null;
    return { bounds: bounds !== null && onAScreen(bounds) ? bounds : null, maximized: raw.maximized === true };
  } catch {
    return FIRST_LAUNCH;
  }
}

/** Save the window's size and place whenever it changes, and once more as it closes. */
export function keepWindowState(win: BrowserWindow, file: string): void {
  let timer: NodeJS.Timeout | undefined;
  const save = () => {
    clearTimeout(timer);
    if (win.isDestroyed() || win.isMinimized() || win.isFullScreen()) return;
    try {
      writeFileSync(file, JSON.stringify({ bounds: win.getNormalBounds(), maximized: win.isMaximized() }), { mode: 0o600 });
    } catch {
      // Nowhere to write: it opens at the default size next time.
    }
  };
  const later = () => {
    clearTimeout(timer);
    timer = setTimeout(save, 500);
  };
  win.on("resize", later);
  win.on("move", later);
  win.on("maximize", later);
  win.on("unmaximize", later);
  win.on("close", save);
}
