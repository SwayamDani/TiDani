// The desktop's sign-in, held by the main process only (plan section 6). The refresh token is
// encrypted with safeStorage (the system keychain) in the app's data folder. On Linux without a
// keychain, safeStorage would fall back to a fixed key, which protects nothing: then nothing is
// kept, and the person signs in on each launch.

import { selfRefreshingSession, type RefreshingSession, type Tokens, type TokenStore } from "@tidani/api";
import { safeStorage } from "electron";
import { readFile, rm, writeFile } from "node:fs/promises";

/** Whether this computer can keep a secret for the app. */
async function keychainAvailable(): Promise<boolean> {
  if (!(await safeStorage.isAsyncEncryptionAvailable())) return false;
  return process.platform !== "linux" || safeStorage.getSelectedStorageBackend() !== "basic_text";
}

/** Tokens in memory, and encrypted in `file` when the keychain allows. */
export function keychainStore(file: string): TokenStore {
  let held: Tokens | null | undefined;
  return {
    async load() {
      if (held !== undefined) return held;
      held = null;
      if (!(await keychainAvailable())) return held;
      try {
        const { result } = await safeStorage.decryptStringAsync(await readFile(file));
        const parsed = JSON.parse(result) as Partial<Tokens>;
        if (typeof parsed.access === "string" && typeof parsed.refresh === "string") held = { access: parsed.access, refresh: parsed.refresh };
      } catch {
        // None kept, or not readable with this keychain: signed out.
      }
      return held;
    },
    async save(tokens) {
      held = tokens;
      if (tokens === null) {
        await rm(file, { force: true });
        return;
      }
      if (!(await keychainAvailable())) return;
      await writeFile(file, await safeStorage.encryptStringAsync(JSON.stringify(tokens)), { mode: 0o600 });
    },
  };
}

export function desktopSession(apiUrl: string, file: string, onSignedOut: () => void): RefreshingSession {
  // One process holds the tokens, so no lock across processes is needed; the session runs
  // one refresh at a time within it.
  return selfRefreshingSession({ baseUrl: apiUrl, client: "desktop", store: keychainStore(file), onSignedOut });
}
