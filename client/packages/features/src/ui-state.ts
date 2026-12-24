// Small bits of local, per-device UI state: panels the person opened or closed, and the width of
// the window. Storage can be blocked (private windows, policies), so every access is guarded and
// the screen works the same without it.

import { useCallback, useEffect, useState, useSyncExternalStore } from "react";

export function readSetting(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function writeSetting(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // Not kept; the choice still holds until the page is closed.
  }
}

/** Whether the window matches a media query, kept current. False where there is no matchMedia. */
export function useMediaQuery(query: string): boolean {
  return useSyncExternalStore(
    (changed) => {
      if (typeof window.matchMedia !== "function") return () => undefined;
      const list = window.matchMedia(query);
      list.addEventListener("change", changed);
      return () => { list.removeEventListener("change", changed); };
    },
    () => typeof window.matchMedia === "function" && window.matchMedia(query).matches,
  );
}

/** A stored choice (null until the person makes one) and how to change it. */
export function useStoredChoice(key: string): readonly [string | null, (value: string) => void] {
  const [value, setValue] = useState(() => readSetting(key));
  const set = useCallback((next: string) => {
    setValue(next);
    writeSetting(key, next);
  }, [key]);
  return [value, set];
}

/** `open`, kept true for `ms` after it turns false, so a panel can finish sliding away before it unmounts. */
export function useLingering(open: boolean, ms = 220): boolean {
  const [shown, setShown] = useState(open);
  if (open && !shown) setShown(true);
  useEffect(() => {
    if (open || !shown) return;
    const timer = window.setTimeout(() => { setShown(false); }, ms);
    return () => { window.clearTimeout(timer); };
  }, [open, shown, ms]);
  return open || shown;
}
