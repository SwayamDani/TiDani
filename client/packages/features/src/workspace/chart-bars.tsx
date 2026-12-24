// The Analytics charts, built by hand: bars are CSS, and the numbers beside them are the
// text alternative, so nothing is told by colour or length alone. One hue for one measure;
// the answered/failed split also spells out both counts.

import { cn } from "@tidani/ui";
import type { ReactNode } from "react";

/** Bar widths in steps of five percent, spelled out so Tailwind can find every class. */
const WIDTHS = [
  "w-0", "w-[5%]", "w-[10%]", "w-[15%]", "w-[20%]", "w-[25%]", "w-[30%]", "w-[35%]", "w-[40%]", "w-[45%]", "w-[50%]",
  "w-[55%]", "w-[60%]", "w-[65%]", "w-[70%]", "w-[75%]", "w-[80%]", "w-[85%]", "w-[90%]", "w-[95%]", "w-full",
] as const;

/** A width class for `value` out of `of`; anything above zero gets a visible sliver. */
export function barWidth(value: number, of: number): string {
  if (of <= 0 || value <= 0) return "w-0";
  return WIDTHS[Math.min(20, Math.max(1, Math.round((value / of) * 20)))] ?? "w-full";
}

export interface BarRow {
  label: string;
  value: number;
  /** Shown instead of the number when it needs more words, such as "12 (3 failed)". */
  text?: string;
}

/** Horizontal bars, largest first as given. The list of labels and numbers is the table view. */
export function BarList({ title, rows, unit, note, meta }: { title: string; rows: readonly BarRow[]; unit: string; note?: ReactNode; meta?: ReactNode }) {
  const most = rows.reduce((m, r) => Math.max(m, r.value), 0);
  return (
    <figure className="m-0 flex min-w-0 flex-col gap-3">
      <div className="flex flex-wrap items-baseline justify-between gap-x-3">
        <figcaption className="text-base font-bold">{title}</figcaption>
        {meta !== undefined && <span className="text-sm text-muted">{meta}</span>}
      </div>
      {rows.length === 0 ? (
        <p className="text-muted">Nothing to show for this period.</p>
      ) : (
        <ul aria-label={`${title}, ${unit}`} className="flex flex-col gap-1.5">
          {rows.map((row) => (
            <li key={row.label} className="grid min-h-9 grid-cols-[minmax(0,7.5rem)_minmax(0,1fr)_auto] items-center gap-3 sm:grid-cols-[minmax(0,9rem)_minmax(0,1fr)_auto]">
              <span className="truncate text-sm font-medium" title={row.label}>{row.label}</span>
              <span aria-hidden="true" className="h-2.5 overflow-hidden rounded-full bg-raised/80">
                <span className={cn("block h-full rounded-full bg-accent shadow-[inset_0_-1px_0_color-mix(in_srgb,var(--color-fg)_12%,transparent)]", barWidth(row.value, most))} />
              </span>
              <span className="min-w-8 text-end text-sm font-semibold tabular-nums text-fg" data-figures>{row.text ?? row.value.toLocaleString()}</span>
            </li>
          ))}
        </ul>
      )}
      {note !== undefined && <figcaption className="text-sm text-muted">{note}</figcaption>}
    </figure>
  );
}

/** One bar split into answered and failed, with both counts written out under it. */
export function OutcomeBar({ answered, failed, meta }: { answered: number; failed: number; meta?: ReactNode }) {
  const total = answered + failed;
  const answeredWidth = barWidth(answered, total);
  return (
    <figure className="m-0 flex min-w-0 flex-col gap-3">
      <div className="flex flex-wrap items-baseline justify-between gap-x-3">
        <figcaption className="text-base font-bold">How questions ended</figcaption>
        {meta !== undefined && <span className="text-sm text-muted">{meta}</span>}
      </div>
      <div aria-hidden="true" className="flex h-3.5 gap-0.5 overflow-hidden rounded-full bg-raised">
        <span className={cn("h-full rounded-full bg-ok", answeredWidth)} />
        <span className={cn("h-full grow rounded-full bg-err", failed === 0 && "hidden")} />
      </div>
      <ul className="flex flex-wrap gap-x-6 gap-y-1 text-sm">
        <li className="flex items-center gap-2"><span aria-hidden="true" className="size-2.5 rounded-full bg-ok" />Answered: {answered.toLocaleString()}</li>
        <li className="flex items-center gap-2"><span aria-hidden="true" className="size-2.5 rounded-full bg-err" />Failed or cancelled: {failed.toLocaleString()}</li>
      </ul>
    </figure>
  );
}
