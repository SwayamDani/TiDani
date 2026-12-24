// "Question routing": whether TiDani asks every computer or only the likely ones.

import type { Routing, RoutingMode } from "@tidani/api";
import { Card, cn } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useApi } from "../client";
import { LoadFailed, Loading, errorMessage } from "../knowledge/states";

export const routingKey = ["workspace", "routing"] as const;

const MODES: readonly { mode: RoutingMode; label: string; about: string }[] = [
  { mode: "off", label: "Off", about: "Every question goes to every computer you may use." },
  { mode: "shadow", label: "Shadow", about: "Works out which computers it would ask and compares that with asking everyone. Changes nothing yet." },
  { mode: "on", label: "On", about: "Asks only the computers likely to have the answer. It starts wide and narrows as it checks itself, and switches itself off if it picks badly." },
];

const plural = (n: number, one: string, many: string) => `${n.toLocaleString()} ${n === 1 ? one : many}`;

/** The state of the shadow gate, in a sentence. */
export function routingSummary(routing: Routing): string {
  const picked = routing.recall === null ? null : `right computer picked in ${String(Math.round(routing.recall * 100))}% of ${plural(routing.sessions, "question", "questions")}`;
  let results: string;
  if (routing.mode === "on" && routing.live && routing.warmth < 1) {
    results = `Routing from the start: asking a wider set of computers while it checks itself (${String(Math.round(routing.warmth * 100))}% checked).`;
  } else if (routing.mode === "on" && routing.live) {
    results = picked === null ? "Routing is settled." : `Routing is settled: ${picked}.`;
  } else if (routing.mode === "on") {
    results = "Routing switched itself off because too few questions were answered by the right computers. It comes back when the results recover.";
  } else {
    results = picked === null ? "No shadow results yet." : `Shadow results so far: ${picked}.`;
  }
  return `${results} ${plural(routing.profiled, "computer", "computers")} profiled.`;
}

export function RoutingCard() {
  const api = useApi();
  const queries = useQueryClient();
  const routing = useQuery({ queryKey: routingKey, queryFn: () => api.computers.routing() });
  const set = useMutation({
    mutationFn: (mode: RoutingMode) => api.computers.setRouting(mode),
    onSuccess: (done) => { queries.setQueryData(routingKey, done); },
  });
  const data = routing.data;

  return (
    <Card className="gap-4 p-5">
      <h3 className="text-base font-bold">Question routing</h3>
      <p className="text-sm text-muted">With many computers, TiDani can ask only the ones likely to have the answer. Try it in shadow first: it compares its picks with asking everyone, and changes nothing.</p>
      {routing.isPending ? (
        <Loading what="question routing" rows={1} />
      ) : data === undefined ? (
        <LoadFailed what="Question routing" error={routing.error} retry={() => { void routing.refetch(); }} />
      ) : (
        <>
          <div role="group" aria-label="Question routing" className="inline-flex w-fit max-w-full flex-wrap gap-1 rounded-full border border-line/70 bg-raised p-1">
            {MODES.map(({ mode, label }) => (
              <button
                key={mode}
                type="button"
                aria-pressed={data.mode === mode}
                disabled={set.isPending}
                onClick={() => { if (data.mode !== mode) set.mutate(mode); }}
                className={cn(
                  "inline-flex min-h-11 min-w-16 cursor-pointer items-center justify-center rounded-full px-4 text-sm transition-colors focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent disabled:cursor-default disabled:opacity-60",
                  data.mode === mode ? "bg-accent font-bold text-on-accent shadow-raised" : "font-medium text-muted hover:text-fg",
                )}
              >
                {label}
              </button>
            ))}
          </div>
          <p className="text-sm">{MODES.find((m) => m.mode === data.mode)?.about}</p>
          <p role="status" className="text-sm">
            {data.mode === "off" ? "Routing is off." : data.live ? "Routing is live: questions go only to the likely computers." : data.mode === "on" ? "On, but switched itself off for now: every computer is asked until results recover." : "Shadow only: every computer is still asked."}
          </p>
          <p className="text-sm text-muted">{routingSummary(data)}</p>
          {set.isError && <p role="alert" className="text-sm text-err">{errorMessage(set.error)}</p>}
        </>
      )}
    </Card>
  );
}
