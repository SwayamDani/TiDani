// The loading and error states the Knowledge screens share.

import { ApiError, clearanceScore } from "@tidani/api";
import { Button, Skeleton, cn } from "@tidani/ui";
import { ShieldCheck } from "lucide-react";
import type { ReactNode } from "react";

/** What to tell the person about a failed call: the cloud's own words when it sent safe ones. */
export function errorMessage(err: unknown): string {
  return err instanceof ApiError ? err.message : "Something went wrong. Try again.";
}

/** Placeholder rows while a list loads; the words are for screen readers. */
export function Loading({ what, rows = 3 }: { what: string; rows?: number }) {
  return (
    <div role="status" className="flex flex-col gap-3">
      <span className="sr-only">Loading {what}</span>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="flex flex-col gap-2.5 rounded-lg border border-line/70 bg-surface p-4 shadow-raised">
          <Skeleton className="w-1/3" />
          <Skeleton className="w-2/3" />
        </div>
      ))}
    </div>
  );
}

/** A failed load, with a way to try again. */
export function LoadFailed({ what, error, retry }: { what: string; error: unknown; retry: () => void }) {
  return (
    <div role="alert" className="flex flex-col items-start gap-3 rounded-lg border border-err/40 bg-[color-mix(in_srgb,var(--color-err)_6%,var(--color-surface))] p-4">
      <div className="flex flex-col gap-1">
        <strong>{what} didn't load</strong>
        <span className="text-sm text-muted">{errorMessage(error)}</span>
      </div>
      <Button onClick={retry}>Try again</Button>
    </div>
  );
}

/** A section's name, one muted line about it, and its main actions. */
export function SectionHead({ title, description, actions, id, className }: { title: ReactNode; description?: ReactNode; actions?: ReactNode; id?: string; className?: string }) {
  return (
    <div className={cn("flex flex-wrap items-center justify-between gap-x-4 gap-y-2", className)}>
      <div className="flex min-w-0 flex-col gap-0.5">
        <h2 id={id} className="text-xl font-bold break-words">{title}</h2>
        {description !== undefined && <p className="max-w-[64ch] text-sm text-muted">{description}</p>}
      </div>
      {actions !== undefined && <div className="flex flex-wrap items-center gap-2">{actions}</div>}
    </div>
  );
}

const pillTint = {
  ok: "bg-[color-mix(in_srgb,var(--color-ok)_14%,var(--color-surface))] border-[color-mix(in_srgb,var(--color-ok)_35%,transparent)]",
  warn: "bg-[color-mix(in_srgb,var(--color-warn)_14%,var(--color-surface))] border-[color-mix(in_srgb,var(--color-warn)_40%,transparent)]",
  err: "bg-[color-mix(in_srgb,var(--color-err)_12%,var(--color-surface))] border-[color-mix(in_srgb,var(--color-err)_35%,transparent)]",
  accent: "bg-[color-mix(in_srgb,var(--color-accent)_12%,var(--color-surface))] border-[color-mix(in_srgb,var(--color-accent)_35%,transparent)]",
  off: "bg-raised border-line",
} as const;
const pillDot = { ok: "bg-ok", warn: "bg-warn", err: "bg-err", accent: "bg-accent", off: "bg-muted" } as const;

/** A state in a tinted capsule: a dot for scanning, always words for meaning. Text stays the foreground colour for contrast. */
export function Pill({ tone = "off", dot = true, children, className }: { tone?: keyof typeof pillTint; dot?: boolean; children: ReactNode; className?: string }) {
  return (
    <span className={cn("inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-sm font-medium text-fg", pillTint[tone], className)}>
      {dot && <span aria-hidden="true" className={cn("size-2 rounded-full", pillDot[tone])} />}
      {children}
    </span>
  );
}

/** How strict a level is, as a colour: the words always say which. */
export function levelTone(level: string): "ok" | "accent" | "warn" | "err" {
  const tier = Math.floor(clearanceScore(level) / 27);
  return tier === 0 ? "ok" : tier <= 2 ? "accent" : tier <= 12 ? "warn" : "err";
}

export function LevelPill({ level, className }: { level: string; className?: string }) {
  return (
    <Pill tone={levelTone(level)} dot={false} {...(className !== undefined ? { className } : {})}>
      <ShieldCheck aria-hidden="true" className="size-4" />
      Level {level}
    </Pill>
  );
}

/** A framed list or panel with a shadow, no inner padding: rows bring their own. */
export const panel = "min-w-0 overflow-hidden rounded-lg border border-line/70 bg-surface shadow-raised";

/** The frame under Knowledge's tabs: the layout already sets the page's width. */
export const knowledgeFrame = "flex w-full min-w-0 flex-col gap-6";

/** Used by the Workspace screens. */
export const pageFrame = "mx-auto flex w-full max-w-190 min-w-0 flex-col gap-5 px-4 py-6 md:px-8 md:py-9";

/** Sentence for a date from the cloud, or nothing when it sent none. */
export function when(iso: string | null | undefined): string {
  if (iso === null || iso === undefined) return "";
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}
