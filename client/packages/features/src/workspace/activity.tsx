// Workspace, Activity: what happened in the workspace, newest first. Questions appear by
// who asked, a topic word and how it ended; the cloud never sends a prompt or an answer.

import type { LogCategory, LogEvent } from "@tidani/api";
import { Button, Card, EmptyState, SearchField, Table, Td, Th, cn } from "@tidani/ui";
import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";

import { useApi } from "../client";
import { LoadFailed, Loading } from "../knowledge/states";
import { SectionHeader, Segmented, tabFrame } from "./section";

type Filter = LogCategory | "all";

const FILTERS: readonly { value: Filter; label: string }[] = [
  { value: "all", label: "Everything" },
  { value: "security", label: "Security" },
  { value: "query", label: "Questions" },
  { value: "system", label: "System" },
];

const KINDS: Readonly<Record<LogCategory, string>> = { security: "Security", query: "Question", system: "System" };

/** How many events to ask for: each "Show more" goes up a step, to the most the cloud returns. */
export const LIMITS = [50, 150, 500] as const;

export const activityKeys = {
  list: (category: Filter, search: string, limit: number) => ["workspace", "activity", category, search, limit] as const,
};

const SEARCH_DELAY_MS = 300;

function stamp(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

export function ActivityPage() {
  const api = useApi();
  const [category, setCategory] = useState<Filter>("all");
  const [text, setText] = useState("");
  const [search, setSearch] = useState("");
  const [step, setStep] = useState(0);
  const limit = LIMITS[step] ?? 500;

  // Search waits for a pause in typing, and a new filter starts again from the first page. Only
  // a changed search does: otherwise the timer set on mount would undo an early "Show more".
  useEffect(() => {
    const next = text.trim();
    if (next === search) return;
    const timer = setTimeout(() => { setSearch(next); setStep(0); }, SEARCH_DELAY_MS);
    return () => { clearTimeout(timer); };
  }, [text, search]);

  const events = useQuery({
    queryKey: activityKeys.list(category, search, limit),
    queryFn: () => api.workspace.activity({ category, ...(search === "" ? {} : { search }), limit }),
    placeholderData: keepPreviousData,
  });
  const list = events.data ?? [];
  const mayHaveMore = list.length >= limit && step < LIMITS.length - 1;
  const atCap = list.length >= limit && step === LIMITS.length - 1;
  const filtered = category !== "all" || search !== "";

  return (
    <div className={tabFrame}>
      <SectionHeader title="Activity" description="What happened in your workspace, newest first." />
      <div className="flex flex-col gap-3 md:flex-row md:items-end md:justify-between">
        <Segmented label="Kind of event" options={FILTERS} value={category} onChange={(v) => { setCategory(v); setStep(0); }} />
        <div className="md:w-80">
          <SearchField label="Search events" placeholder="Search events" value={text} onValueChange={setText} />
        </div>
      </div>
      <div aria-live="polite" aria-busy={events.isFetching} className="flex min-w-0 flex-col gap-4">
        {events.isPending ? (
          <Loading what="activity" />
        ) : events.isError ? (
          <LoadFailed what="Activity" error={events.error} retry={() => { void events.refetch(); }} />
        ) : list.length === 0 ? (
          <EmptyState className="rounded-xl border border-dashed border-line py-12" title={filtered ? "No matching events" : "Nothing has happened yet"}>
            {filtered ? "Try a different kind of event or another search." : "Sign-ins, changes to people and rules, and questions show up here."}
          </EmptyState>
        ) : (
          <>
            <EventTable events={list} />
            <EventCards events={list} />
            <p className="text-sm text-muted">
              {atCap ? `Showing the latest ${String(list.length)}, the most that can be listed.` : `Showing the latest ${String(list.length)} events.`}{" "}
              Questions are listed by time and outcome only: never the question or the answer.
            </p>
            {mayHaveMore && (
              <div>
                <Button disabled={events.isFetching} onClick={() => { setStep((s) => s + 1); }}>{events.isFetching ? "Loading…" : "Show more"}</Button>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}

const DOT: Readonly<Record<LogCategory, string>> = { security: "bg-err", query: "bg-accent", system: "bg-muted" };

/** The kind of event: its name always spelled out; the dot only adds to it. */
function Kind({ category }: { category: LogCategory }) {
  return (
    <span className="inline-flex items-center gap-1.5 rounded-full bg-raised px-2.5 py-0.5 text-sm font-medium text-fg">
      <span aria-hidden="true" className={cn("size-1.5 rounded-full", DOT[category])} />
      {KINDS[category]}
    </span>
  );
}

function EventTable({ events }: { events: readonly LogEvent[] }) {
  return (
    <div className="hidden md:block">
      <Table>
        <thead>
          <tr><Th>When</Th><Th>Kind</Th><Th>What happened</Th><Th>Who</Th></tr>
        </thead>
        <tbody>
          {events.map((e) => (
            <tr key={e.id} className="transition-colors hover:bg-raised/40">
              <Td className="whitespace-nowrap text-sm text-muted">{stamp(e.created_at)}</Td>
              <Td><Kind category={e.category} /></Td>
              <Td className="break-words">{e.detail}</Td>
              <Td className="text-sm break-all text-muted">{e.actor ?? ""}</Td>
            </tr>
          ))}
        </tbody>
      </Table>
    </div>
  );
}

function EventCards({ events }: { events: readonly LogEvent[] }) {
  return (
    <ul aria-label="Events" className="flex flex-col gap-2 md:hidden">
      {events.map((e) => (
        <li key={e.id}>
          <Card className="gap-2 p-4">
            <span className="flex flex-wrap items-center justify-between gap-2">
              <Kind category={e.category} />
              <span className="text-sm text-muted">{stamp(e.created_at)}</span>
            </span>
            <span className="break-words">{e.detail}</span>
            {e.actor !== null && <span className="text-sm break-all text-muted">{e.actor}</span>}
          </Card>
        </li>
      ))}
    </ul>
  );
}
