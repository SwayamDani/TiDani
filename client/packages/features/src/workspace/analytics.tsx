// Workspace, Analytics: how TiDani is being used, as counts. The cloud keeps no prompt and
// no answer here, only outcomes and times. A chart shows the questions for each day.

import type { Range } from "@tidani/api";
import { Button, Card, EmptyState, cn } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, CheckCircle2, Clock, MessageSquare } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";

import { useApi } from "../client";
import { LoadFailed, Loading, errorMessage } from "../knowledge/states";
import { QuestionsPerDay } from "./chart-days";
import { BarList, OutcomeBar, type BarRow } from "./chart-bars";
import { SectionHeader, Segmented, tabFrame } from "./section";

export const analyticsKeys = {
  all: ["workspace", "analytics"] as const,
  summary: (range: Range) => ["workspace", "analytics", "summary", range] as const,
  breakdown: (range: Range) => ["workspace", "analytics", "breakdown", range] as const,
  daily: (range: Range) => ["workspace", "analytics", "daily", range] as const,
  byTeam: (range: Range) => ["workspace", "analytics", "by-team", range] as const,
};

const RANGES: readonly { value: Range; label: string; words: string }[] = [
  { value: "24h", label: "Last 24 hours", words: "the last 24 hours" },
  { value: "7d", label: "7 days", words: "the last 7 days" },
  { value: "30d", label: "30 days", words: "the last 30 days" },
];

const OUTCOMES: Readonly<Record<string, string>> = {
  ok: "Answered",
  no_results: "No matching files",
  error: "Something went wrong",
  cancelled: "Cancelled",
  timeout: "Took too long",
};

const outcomeLabel = (outcome: string) => OUTCOMES[outcome] ?? outcome;

/** "6.2 s", or "—" when no question has been timed. */
export function duration(ms: number | null): string {
  if (ms === null) return "—";
  return ms < 1000 ? `${String(Math.round(ms))} ms` : `${(ms / 1000).toFixed(1)} s`;
}

function percent(part: number, whole: number): string {
  return whole <= 0 ? "—" : `${(Math.round((part / whole) * 1000) / 10).toLocaleString(undefined, { maximumFractionDigits: 1 })}%`;
}

const WIDE = "lg:col-span-2";
const chartCard = "gap-4 p-5 md:p-6";

export function AnalyticsPage() {
  const [range, setRange] = useState<Range>("24h");
  const words = RANGES.find((r) => r.value === range)?.words ?? "";
  return (
    <div className={tabFrame}>
      <SectionHeader
        title="How TiDani is being used"
        description="Counts only: no question or answer is ever recorded here."
        actions={<Segmented label="Time range" options={RANGES} value={range} onChange={setRange} />}
      />
      <div aria-live="polite" className="grid min-w-0 gap-5 lg:grid-cols-2">
        <Headline range={range} words={words} />
        <PerDay range={range} words={words} />
        <Split range={range} words={words} />
      </div>
      <ClearAnalytics />
    </div>
  );
}

function Tile({ value, label, icon, bad = false }: { value: string; label: string; icon: ReactNode; bad?: boolean }) {
  return (
    <div className="flex min-w-0 flex-col gap-3 rounded-xl border border-line/70 bg-surface p-4 shadow-raised md:p-5">
      <span aria-hidden="true" className={cn("grid size-9 place-items-center rounded-lg", bad ? "bg-err/12 text-err" : "bg-accent/10 text-accent")}>{icon}</span>
      <dl className="m-0 flex min-w-0 flex-col gap-0.5">
        <dt className="mb-1.5 text-sm text-muted">{label}</dt>
        <dd className="m-0 text-3xl leading-none font-bold tracking-tight md:text-4xl [font-variant-numeric:lining-nums_proportional-nums]">{value}</dd>
      </dl>
    </div>
  );
}

function Headline({ range, words }: { range: Range; words: string }) {
  const api = useApi();
  const summary = useQuery({ queryKey: analyticsKeys.summary(range), queryFn: () => api.workspace.summary(range) });
  if (summary.isPending) return <div className={WIDE}><Loading what="the numbers" rows={2} /></div>;
  if (summary.isError) return <div className={WIDE}><LoadFailed what="The numbers" error={summary.error} retry={() => { void summary.refetch(); }} /></div>;
  const s = summary.data;
  if (s.total_queries === 0) {
    return <Card className={cn(WIDE, "items-center")}><EmptyState title="No questions in this period">Nobody asked TiDani anything in {words}. Try a longer range.</EmptyState></Card>;
  }
  const people: BarRow[] = Object.entries(s.per_user)
    .sort((a, b) => b[1].total - a[1].total || a[0].localeCompare(b[0]))
    .slice(0, 10)
    .map(([who, u]) => ({ label: who, value: u.total, text: u.failed > 0 ? `${u.total.toLocaleString()} (${u.failed.toLocaleString()} failed)` : u.total.toLocaleString() }));
  const reasons = new Map<string, number>();
  for (const q of s.recent) if (!q.successful) reasons.set(outcomeLabel(q.outcome), (reasons.get(outcomeLabel(q.outcome)) ?? 0) + 1);
  const why: BarRow[] = [...reasons].map(([label, value]) => ({ label, value })).sort((a, b) => b.value - a.value);
  return (
    <>
      <div className={cn(WIDE, "grid grid-cols-2 gap-3 md:gap-4 lg:grid-cols-4")}>
        <Tile value={s.total_queries.toLocaleString()} label="Questions asked" icon={<MessageSquare size={18} />} />
        <Tile value={percent(s.successful, s.total_queries)} label={`Answered (${s.successful.toLocaleString()})`} icon={<CheckCircle2 size={18} />} />
        <Tile value={s.failed.toLocaleString()} label="Failed or cancelled" icon={<AlertTriangle size={18} />} bad={s.failed > 0} />
        <Tile value={duration(s.avg_duration_ms)} label="Average time to answer" icon={<Clock size={18} />} />
      </div>
      <Card className={cn(WIDE, chartCard)}>
        <OutcomeBar answered={s.successful} failed={s.failed} meta={`Totals for ${words}.`} />
      </Card>
      <Card className={chartCard}>
        <BarList title="By person" rows={people} unit="questions asked" note={Object.keys(s.per_user).length > 10 ? "The ten who asked most." : undefined} />
      </Card>
      {why.length > 0 && (
        <Card className={chartCard}>
          <BarList title="Why recent questions failed" rows={why} unit="failed questions" note={`Among the latest ${String(s.recent.length)} questions.`} />
        </Card>
      )}
    </>
  );
}

function PerDay({ range, words }: { range: Range; words: string }) {
  const api = useApi();
  const daily = useQuery({ queryKey: analyticsKeys.daily(range), queryFn: () => api.workspace.daily(range) });
  return (
    <Card className={cn(WIDE, chartCard)}>
      {daily.isPending ? (
        <Loading what="questions per day" rows={1} />
      ) : daily.isError ? (
        <LoadFailed what="Questions per day" error={daily.error} retry={() => { void daily.refetch(); }} />
      ) : daily.data.every((d) => d.total === 0) ? (
        <p className="text-muted">No questions in this period.</p>
      ) : (
        <QuestionsPerDay days={daily.data} words={words} />
      )}
    </Card>
  );
}

function Split({ range, words }: { range: Range; words: string }) {
  const api = useApi();
  const teams = useQuery({ queryKey: analyticsKeys.byTeam(range), queryFn: () => api.workspace.byTeam(range) });
  const breakdown = useQuery({ queryKey: analyticsKeys.breakdown(range), queryFn: () => api.workspace.breakdown(range) });
  return (
    <>
      <Card className={chartCard}>
        {teams.isPending ? (
          <Loading what="questions by team" rows={1} />
        ) : teams.isError ? (
          <LoadFailed what="Questions by team" error={teams.error} retry={() => { void teams.refetch(); }} />
        ) : (
          <BarList
            title="By team"
            unit="questions asked"
            rows={[...teams.data].sort((a, b) => b.queries - a.queries || a.name.localeCompare(b.name)).map((t) => ({ label: t.name, value: t.queries }))}
            note={`Questions in ${words}.`}
          />
        )}
      </Card>
      {breakdown.isSuccess && breakdown.data.topics.length > 0 && (
        <Card className={chartCard}>
          <BarList title="What people asked about" unit="questions" rows={breakdown.data.topics.map((t) => ({ label: t.topic, value: t.count }))} />
        </Card>
      )}
      {breakdown.isSuccess && breakdown.data.per_node.length > 0 && (
        <Card className={chartCard}>
          <BarList title="By computer" unit="questions answered" rows={breakdown.data.per_node.map((n) => ({ label: n.node, value: n.queries }))} />
        </Card>
      )}
    </>
  );
}

function ClearAnalytics() {
  const api = useApi();
  const queries = useQueryClient();
  const [asking, setAsking] = useState(false);
  const confirm = useRef<HTMLDivElement>(null);
  const clear = useMutation({
    mutationFn: () => api.workspace.clearAnalytics(),
    onSuccess: () => {
      setAsking(false);
      void queries.invalidateQueries({ queryKey: analyticsKeys.all });
    },
  });
  useEffect(() => {
    if (asking) confirm.current?.focus();
  }, [asking]);

  return (
    <section aria-labelledby="clear-title" className="flex flex-col gap-3 border-t border-line pt-6">
      <h2 id="clear-title" className="sr-only">Clear analytics</h2>
      <p className="text-sm text-muted">Clearing deletes this workspace's counts for good. It cannot be undone.</p>
      {asking ? (
        <div ref={confirm} tabIndex={-1} role="group" aria-labelledby="clear-ask" className="flex flex-col gap-3 rounded-xl border border-err/40 bg-err/5 p-5 focus-visible:outline-2 focus-visible:outline-accent">
          <strong id="clear-ask">Delete all of this workspace's analytics?</strong>
          <span className="text-sm text-muted">Every count, time and chart on this page starts again from zero. Activity is not affected.</span>
          <div className="flex flex-wrap gap-2">
            <Button variant="danger" disabled={clear.isPending} onClick={() => { clear.mutate(); }}>
              {clear.isPending ? "Deleting…" : "Delete analytics"}
            </Button>
            <Button variant="ghost" disabled={clear.isPending} onClick={() => { setAsking(false); }}>Keep them</Button>
          </div>
        </div>
      ) : (
        <div>
          <Button onClick={() => { clear.reset(); setAsking(true); }}>Clear analytics…</Button>
        </div>
      )}
      <p role="status" className="text-sm">{clear.isSuccess && !asking ? "Analytics cleared. Counts start again from now." : ""}</p>
      {clear.isError && <p role="alert" className="text-sm text-err">{errorMessage(clear.error)}</p>}
    </section>
  );
}
