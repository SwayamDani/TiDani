// The heading every Workspace tab starts with: an h2 (the layout owns the page's one h1), what the
// tab is for, and its main actions kept to the right.

import { cn } from "@tidani/ui";
import type { ReactNode } from "react";

export function SectionHeader({ title, description, actions, id, className }: {
  title: ReactNode;
  description?: ReactNode;
  actions?: ReactNode;
  id?: string;
  className?: string;
}) {
  return (
    <header className={cn("flex flex-wrap items-end justify-between gap-x-6 gap-y-3", className)}>
      <div className="flex min-w-0 flex-col gap-1">
        <h2 id={id} className="text-xl font-bold text-balance md:text-2xl">{title}</h2>
        {description !== undefined && <p className="max-w-[64ch] text-muted">{description}</p>}
      </div>
      {actions !== undefined && <div className="flex flex-wrap items-center gap-2">{actions}</div>}
    </header>
  );
}

/** The column every tab sits in, so the five tabs share one rhythm. */
export const tabFrame = "flex min-w-0 flex-col gap-6";

/** An elevated panel: the one surface used for lists, charts and plan cards. */
export const panel = "min-w-0 rounded-xl border border-line/70 bg-surface shadow-raised";

/** A pill group of choices, one pressed. Each target is at least 44px tall. */
export function Segmented<T extends string>({ label, options, value, onChange, className }: {
  label: string;
  options: readonly { value: T; label: string }[];
  value: T;
  onChange: (value: T) => void;
  className?: string;
}) {
  return (
    <div role="group" aria-label={label} className={cn("inline-flex w-fit max-w-full flex-wrap gap-1 rounded-full border border-line/70 bg-raised p-1", className)}>
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          aria-pressed={o.value === value}
          onClick={() => { onChange(o.value); }}
          className={cn(
            "inline-flex min-h-11 cursor-pointer items-center rounded-full px-4 text-sm font-medium transition-colors focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent",
            o.value === value ? "bg-surface font-bold text-fg shadow-raised ring-1 ring-line/70" : "text-muted hover:text-fg",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}
