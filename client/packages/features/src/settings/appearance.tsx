// Settings, Appearance: light, dark, or follow the device. The choice is kept in this browser
// only (a convenience for whoever is looking, not part of the account) and applied as
// data-theme on the page's root, which the UI package's dark variant reads. No attribute
// means the device decides.

import { cn } from "@tidani/ui";
import { Check } from "lucide-react";
import { useState } from "react";

import { Section } from "./section";

export type Theme = "system" | "light" | "dark";
const KEY = "tidani.theme";

export function storedTheme(): Theme {
  try {
    const value = localStorage.getItem(KEY);
    return value === "light" || value === "dark" ? value : "system";
  } catch {
    return "system";
  }
}

export function applyTheme(theme: Theme): void {
  if (theme === "system") document.documentElement.removeAttribute("data-theme");
  else document.documentElement.setAttribute("data-theme", theme);
}

function remember(theme: Theme): void {
  try {
    if (theme === "system") localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, theme);
  } catch {
    // Storage off: the choice holds until the page is closed.
  }
}

// Loading Settings at all brings back a saved choice.
applyTheme(storedTheme());

const CHOICES: readonly { value: Theme; label: string; hint: string }[] = [
  { value: "system", label: "Match my device", hint: "Follows your system setting" },
  { value: "light", label: "Light", hint: "Soft plum on white" },
  { value: "dark", label: "Dark", hint: "Warm marigold on night plum" },
];

// The page only carries one theme's tokens at a time, so each preview mixes its own
// surface from the brand accent and black or white.
const PALETTE = {
  light: { bg: "bg-[color-mix(in_srgb,white_96%,var(--color-accent))]", bar: "bg-[color-mix(in_srgb,black_28%,white)]", side: "bg-[color-mix(in_srgb,black_12%,white)]" },
  dark: { bg: "bg-[color-mix(in_srgb,black_78%,var(--color-accent))]", bar: "bg-[color-mix(in_srgb,white_22%,black)]", side: "bg-[color-mix(in_srgb,white_8%,black)]" },
} as const;

function Mini({ mode, className }: { mode: "light" | "dark"; className?: string }) {
  const c = PALETTE[mode];
  return (
    <div className={cn("absolute inset-0 flex gap-2 p-2.5", c.bg, className)}>
      <div className={cn("w-1/4 rounded-sm", c.side)} />
      <div className="flex grow flex-col gap-1.5 pt-1">
        <div className={cn("h-2 w-1/2 rounded-full", c.bar)} />
        <div className={cn("h-1.5 w-5/6 rounded-full", c.side)} />
        <div className={cn("h-1.5 w-2/3 rounded-full", c.side)} />
        <div className="mt-auto h-3.5 w-1/3 rounded-sm bg-accent" />
      </div>
    </div>
  );
}

function Preview({ value }: { value: Theme }) {
  return (
    <span aria-hidden="true" className="relative block h-24 w-full overflow-hidden rounded-md border border-line">
      {value === "dark" ? <Mini mode="dark" /> : <Mini mode="light" />}
      {value === "system" && <Mini mode="dark" className="[clip-path:polygon(100%_0,100%_100%,0_100%)]" />}
    </span>
  );
}

export function AppearanceSettings() {
  const [theme, setTheme] = useState<Theme>(storedTheme);
  const choose = (next: Theme) => {
    setTheme(next);
    remember(next);
    applyTheme(next);
  };
  return (
    <Section title="Appearance" description="Kept in this browser only, so each device can look different.">
      <div className="flex flex-col gap-3 py-5">
        <span id="theme-label" className="font-bold">Theme</span>
        <div role="radiogroup" aria-labelledby="theme-label" className="grid gap-3 sm:grid-cols-3">
          {CHOICES.map((c) => {
            const on = theme === c.value;
            return (
              <button
                key={c.value}
                type="button"
                role="radio"
                aria-checked={on}
                aria-label={c.label}
                onClick={() => { choose(c.value); }}
                className={cn(
                  "flex min-h-11 cursor-pointer flex-col gap-3 rounded-lg border p-3 text-left transition-[border-color,box-shadow,background-color] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent",
                  on ? "border-accent bg-[color-mix(in_srgb,var(--color-accent)_7%,var(--color-surface))] ring-2 ring-accent" : "border-line bg-surface hover:border-muted hover:bg-raised/50",
                )}
              >
                <Preview value={c.value} />
                <span className="flex items-start justify-between gap-2">
                  <span className="flex min-w-0 flex-col">
                    <span className="font-bold">{c.label}</span>
                    <span className="text-sm text-muted">{c.hint}</span>
                  </span>
                  <span aria-hidden="true" className={cn("grid size-5 shrink-0 place-items-center rounded-full border", on ? "border-accent bg-accent text-on-accent" : "border-line")}>
                    {on && <Check size={12} strokeWidth={3} />}
                  </span>
                </span>
              </button>
            );
          })}
        </div>
      </div>
    </Section>
  );
}
