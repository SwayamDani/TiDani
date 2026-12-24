// Updates, with electron-updater: checked at start and every six hours, downloaded in the
// background, installed on the next quit. Only an installed build checks, and only when it was
// built with a feed (electron-builder.yml's publish, set in Phase 9 with signed releases).

import { app } from "electron";
import electronUpdater from "electron-updater";

const EVERY = 6 * 60 * 60 * 1000;

export function checkForUpdates(): void {
  if (!app.isPackaged || process.env["TIDANI_NO_UPDATES"] === "1") return;
  const { autoUpdater } = electronUpdater;
  autoUpdater.autoDownload = true;
  autoUpdater.autoInstallOnAppQuit = true;
  autoUpdater.on("error", (err) => {
    console.error("updates:", err.message);
  });
  const check = () => {
    autoUpdater.checkForUpdates().catch((err: unknown) => {
      console.error("updates:", err instanceof Error ? err.message : err);
    });
  };
  check();
  setInterval(check, EVERY).unref();
}
