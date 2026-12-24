// Analytics, questions per day: one bar per UTC day, built by hand from CSS. Colours are the
// theme tokens (bg-accent answered, bg-err failed), so both themes follow. Weekend bars are
// lighter, failures sit on top of each day's bar, and the peak day is written out. The bars
// are hidden from assistive tech; the sentence above and the table below carry the numbers.

import type { DayCount } from "@tidani/api";
import { cn } from "@tidani/ui";

const parse = (day: string) => new Date(`${day}T00:00:00Z`);
const isWeekend = (day: string) => [0, 6].includes(parse(day).getUTCDay());
const fmt = (day: string, opts: Intl.DateTimeFormatOptions) => parse(day).toLocaleDateString(undefined, { timeZone: "UTC", ...opts });
const short = (day: string) => fmt(day, { day: "numeric", month: "short" });
const long = (day: string) => fmt(day, { weekday: "short", day: "numeric", month: "short" });

/** The busiest day (the earliest on a tie), or null when no day has a question. */
/** Bar heights in steps of two percent, spelled out so Tailwind can find every class. */
const HEIGHTS = ["h-0", "h-[2%]", "h-[4%]", "h-[6%]", "h-[8%]", "h-[10%]", "h-[12%]", "h-[14%]", "h-[16%]", "h-[18%]", "h-[20%]", "h-[22%]", "h-[24%]", "h-[26%]", "h-[28%]", "h-[30%]", "h-[32%]", "h-[34%]", "h-[36%]", "h-[38%]", "h-[40%]", "h-[42%]", "h-[44%]", "h-[46%]", "h-[48%]", "h-[50%]", "h-[52%]", "h-[54%]", "h-[56%]", "h-[58%]", "h-[60%]", "h-[62%]", "h-[64%]", "h-[66%]", "h-[68%]", "h-[70%]", "h-[72%]", "h-[74%]", "h-[76%]", "h-[78%]", "h-[80%]", "h-[82%]", "h-[84%]", "h-[86%]", "h-[88%]", "h-[90%]", "h-[92%]", "h-[94%]", "h-[96%]", "h-[98%]", "h-full"] as const;

/** A height class for `value` out of `of`; anything above zero gets a visible sliver. */
function heightClass(value: number, of: number): string {
  if (value <= 0 || of <= 0) return "h-0";
  const step = Math.min(50, Math.max(1, Math.round((value / of) * 50)));
  return HEIGHTS[step] ?? "h-full";
}

export function peakDay(days: readonly DayCount[]): DayCount | null {
  let best: DayCount | null = null;
  for (const d of days) if (d.total > (best?.total ?? 0)) best = d;
  return best;
}

export function QuestionsPerDay({ days, words }: { days: readonly DayCount[]; words: string }) {
  const peak = peakDay(days);
  const most = peak?.total ?? 0;
  const middle = days[Math.floor((days.length - 1) / 2)];
  const first = days[0];
  const last = days[days.length - 1];
  const failedTotal = days.reduce((n, d) => n + d.failed, 0);
  return (
    <figure className="m-0 flex min-w-0 flex-col gap-3">
      <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
        <figcaption className="text-base font-bold">Questions per day</figcaption>
        {peak !== null && <span className="text-sm text-muted">Peak: {peak.total.toLocaleString()} on {long(peak.day)}</span>}
      </div>
      <div className="flex min-w-0 gap-2">
        <span aria-hidden="true" className="flex h-40 shrink-0 flex-col justify-between sm:h-48 text-xs text-muted tabular-nums">
          <span>{most.toLocaleString()}</span>
          <span>0</span>
        </span>
        <div aria-hidden="true" className="relative flex h-40 min-w-0 flex-1 items-end gap-px border-b border-line sm:h-48 sm:gap-1">
          <span className="pointer-events-none absolute inset-x-0 top-0 border-t border-dashed border-line/70" />
          <span className="pointer-events-none absolute inset-x-0 top-1/2 border-t border-dashed border-line/70" />
          {days.map((d) => (
            <div key={d.day} title={`${long(d.day)}: ${d.total.toLocaleString()} (${d.failed.toLocaleString()} failed)`} className="flex h-full min-w-0 flex-1 flex-col justify-end gap-0.5">
              <div className="flex h-full min-h-0 flex-col justify-end">
                {d.failed > 0 && <span className={cn("block w-full rounded-t-md bg-err", heightClass(d.failed, most))} />}
                {d.total - d.failed > 0 && <span className={cn("block w-full rounded-t-md bg-accent", heightClass(d.total - d.failed, most), isWeekend(d.day) && "opacity-50", d.failed > 0 && "rounded-t-none")} />}
              </div>
            </div>
          ))}
        </div>
      </div>
      {first !== undefined && middle !== undefined && last !== undefined && (
        <div aria-hidden="true" className="flex justify-between ps-8 text-xs text-muted">
          <span>{short(first.day)}</span>
          {days.length > 2 && <span>{short(middle.day)}</span>}
          {days.length > 1 && <span>{short(last.day)}</span>}
        </div>
      )}
      <ul className="flex flex-wrap gap-x-6 gap-y-1 text-sm">
        <li className="flex items-center gap-2"><span aria-hidden="true" className="size-2.5 rounded-full bg-accent" />Answered</li>
        <li className="flex items-center gap-2"><span aria-hidden="true" className="size-2.5 rounded-full bg-err" />Failed or cancelled: {failedTotal.toLocaleString()}</li>
      </ul>
      <p className="text-sm text-muted">Each bar is one day (UTC) in {words}. Lighter bars are weekends.</p>
      <details className="text-sm">
        <summary className="flex min-h-11 w-fit cursor-pointer items-center font-medium text-accent focus-visible:outline-2 focus-visible:outline-accent">View as table</summary>
        <div className="max-h-72 overflow-auto">
          <table className="w-full text-left tabular-nums">
            <caption className="sr-only">Questions per day</caption>
            <thead>
              <tr><th scope="col" className="py-1.5 pr-3 text-muted">Day</th><th scope="col" className="py-1.5 pr-3 text-muted">Questions</th><th scope="col" className="py-1.5 text-muted">Failed</th></tr>
            </thead>
            <tbody>
              {days.map((d) => (
                <tr key={d.day} className="border-t border-line">
                  <th scope="row" className="py-1 pr-3 font-normal">{long(d.day)}</th>
                  <td className="py-1 pr-3">{d.total.toLocaleString()}</td>
                  <td className="py-1">{d.failed.toLocaleString()}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>
    </figure>
  );
}
