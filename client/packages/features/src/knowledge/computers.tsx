// Knowledge, Computers: the workspace's computers, who may use each, and what each holds
// as counts by file type. The browser never sees a file tree here, only counts.

import { ApiError, canRead, type Computer, type Holdings } from "@tidani/api";
import { Button, Card, Dialog, DialogClose, DialogContent, EmptyState, TextAreaField, cn } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Laptop, Lock, Users } from "lucide-react";
import { useState, type SubmitEvent } from "react";

import { isAdmin, useMe } from "../account";
import { useApi } from "../client";
import { useThisComputer } from "../computer/context";
import { LoadFailed, Loading, Pill, SectionHead, errorMessage, knowledgeFrame } from "./states";

const MAX_DESCRIPTION = 500;

export const knowledgeKeys = {
  nodes: ["knowledge", "nodes"] as const,
  summary: (name: string) => ["knowledge", "nodes", name, "summary"] as const,
};

/** Bar widths in steps of five percent, spelled out so Tailwind can find every class. */
const WIDTHS = [
  "w-0", "w-[5%]", "w-[10%]", "w-[15%]", "w-[20%]", "w-[25%]", "w-[30%]", "w-[35%]", "w-[40%]", "w-[45%]", "w-[50%]",
  "w-[55%]", "w-[60%]", "w-[65%]", "w-[70%]", "w-[75%]", "w-[80%]", "w-[85%]", "w-[90%]", "w-[95%]", "w-full",
] as const;

const barWidth = (count: number, most: number): string => {
  if (most <= 0 || count <= 0) return "w-0";
  return WIDTHS[Math.max(1, Math.round((count / most) * 20))] ?? "w-full";
};

const plural = (n: number, one: string, many: string) => `${n.toLocaleString()} ${n === 1 ? one : many}`;

/** Who may use a computer, in a sentence. */
export function whoMayUse(computer: Pick<Computer, "scope" | "min_clearance">): string {
  const who = computer.scope === "team" ? "Members of its teams" : "Everyone in the workspace";
  return computer.min_clearance.trim().toUpperCase() === "A" || computer.min_clearance.trim() === ""
    ? who
    : `${who}, at level ${computer.min_clearance.toUpperCase()} or higher`;
}

export function ComputersPage() {
  const api = useApi();
  const nodes = useQuery({ queryKey: knowledgeKeys.nodes, queryFn: () => api.knowledge.nodes() });
  const [picked, setPicked] = useState<string | null>(null);
  const list = nodes.data ?? [];
  const selected = list.find((c) => c.name === picked) ?? null;

  return (
    <div className={knowledgeFrame}>
      <SectionHead title="Computers" description="The computers that share files with your workspace, and what each one holds." />
      {nodes.isPending ? (
        <Loading what="your computers" />
      ) : nodes.isError ? (
        <LoadFailed what="Your computers" error={nodes.error} retry={() => { void nodes.refetch(); }} />
      ) : list.length === 0 ? (
        <EmptyState title="No computers yet">
          A computer shows up here once someone sets it up in the TiDani desktop app and starts sharing.
        </EmptyState>
      ) : (
        <div className="grid min-w-0 items-start gap-5 lg:grid-cols-[minmax(0,21rem)_minmax(0,1fr)]">
          <ul aria-label="Computers" className="flex min-w-0 flex-col gap-2.5">
            {list.map((computer) => (
              <li key={computer.name}>
                <ComputerRow computer={computer} selected={computer.name === selected?.name} onPick={() => { setPicked(computer.name); }} />
              </li>
            ))}
          </ul>
          <div aria-live="polite" className="min-w-0">
            {selected === null ? (
              <p className="rounded-lg border border-dashed border-line bg-surface/50 p-8 text-center text-muted">Pick a computer to see what it holds.</p>
            ) : (
              <Holding key={selected.name} computer={selected} onRemoved={() => { setPicked(null); }} />
            )}
          </div>
        </div>
      )}
    </div>
  );
}

function ComputerRow({ computer, selected, onPick }: { computer: Computer; selected: boolean; onPick: () => void }) {
  const me = useMe();
  const allowed = canRead(me.clearance, computer.min_clearance);
  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={onPick}
      className={cn(
        "group flex min-h-11 w-full min-w-0 cursor-pointer items-start gap-3 rounded-lg border p-4 text-left shadow-raised transition-[background-color,border-color,box-shadow] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent",
        selected
          ? "border-accent bg-[color-mix(in_srgb,var(--color-accent)_7%,var(--color-surface))] ring-1 ring-accent"
          : "border-line/70 bg-surface hover:border-line hover:bg-raised",
      )}
    >
      <span aria-hidden="true" className={cn("grid size-10 shrink-0 place-items-center rounded-md", selected ? "bg-accent text-on-accent" : "bg-raised text-accent")}>
        <Laptop className="size-5" />
      </span>
      <span className="flex min-w-0 grow flex-col gap-1.5">
        <strong className="min-w-0 break-all">{computer.name}</strong>
        <span className="flex flex-wrap items-center gap-1.5">
          <Pill tone={computer.status === "online" ? "ok" : "off"}>{computer.status === "online" ? "Online" : "Offline"}</Pill>
          {computer.owned_by_caller && <Pill tone="accent" dot={false}>Yours</Pill>}
        </span>
        <span className="flex items-start gap-1.5 text-sm text-muted">
          <Users aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
          {whoMayUse(computer)}
        </span>
        {!allowed && (
          <span className="flex items-start gap-1.5 text-sm text-warn">
            <Lock aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
            Above your level, so you can't use it
          </span>
        )}
      </span>
    </button>
  );
}

function Holding({ computer, onRemoved }: { computer: Computer; onRemoved: () => void }) {
  const api = useApi();
  const me = useMe();
  const allowed = canRead(me.clearance, computer.min_clearance);
  const summary = useQuery({
    queryKey: knowledgeKeys.summary(computer.name),
    queryFn: () => api.knowledge.nodeSummary(computer.name),
    enabled: allowed,
    retry: (failures, err) => !(err instanceof ApiError && err.status === 403) && failures < 2 && err instanceof ApiError && err.retryable,
  });
  const canEdit = isAdmin(me) || computer.owned_by_caller;

  return (
    <Card className="gap-5 p-5 md:p-7">
      <h2 className="text-xl font-bold break-all">{computer.name}</h2>
      {!allowed || (summary.isError && summary.error instanceof ApiError && summary.error.status === 403) ? (
        <p className="text-muted">You don't have access to see what this computer holds.</p>
      ) : summary.isPending ? (
        <Loading what="what this computer holds" rows={2} />
      ) : summary.isError ? (
        <LoadFailed what="This computer's files" error={summary.error} retry={() => { void summary.refetch(); }} />
      ) : (
        <>
          <Description computer={computer} summary={summary.data} canEdit={canEdit} />
          <Counts files={summary.data.files} />
        </>
      )}
      {computer.owned_by_caller && computer.kind !== "server" && <RemoveOwn computer={computer} onRemoved={onRemoved} />}
    </Card>
  );
}

export function Counts({ files }: { files: Readonly<Record<string, number>> }) {
  const rows = Object.entries(files).filter(([, n]) => n > 0).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  const most = rows[0]?.[1] ?? 0;
  const total = rows.reduce((sum, [, n]) => sum + n, 0);
  return (
    <section aria-labelledby="holds" className="flex flex-col gap-3 border-t border-line pt-5">
      <h3 id="holds" className="font-bold">What it holds</h3>
      {rows.length === 0 ? (
        <p className="text-muted">Nothing you can read yet. Files appear here once the computer has looked through what it shares.</p>
      ) : (
        <>
          <p className="text-sm text-muted">{plural(total, "file", "files")} you can read, by type.</p>
          <ul className="flex flex-col gap-3">
            {rows.map(([type, count]) => (
              <li key={type} className="grid grid-cols-[4.5rem_minmax(0,1fr)_auto] items-center gap-3">
                <span className="truncate font-mono text-sm font-medium">{type === "" ? "No type" : type}</span>
                <span aria-hidden="true" className="h-2 overflow-hidden rounded-full bg-raised">
                  <span className={cn("block h-full rounded-full bg-linear-to-r from-accent to-second", barWidth(count, most))} />
                </span>
                <span className="text-sm tabular-nums">{count.toLocaleString()}</span>
              </li>
            ))}
          </ul>
        </>
      )}
      <p className="text-sm text-muted">You see counts only. File names and folders stay on the computer.</p>
    </section>
  );
}

export function Description({ computer, summary, canEdit }: { computer: Computer; summary: Holdings; canEdit: boolean }) {
  const api = useApi();
  const queries = useQueryClient();
  const saved = summary.description !== "" ? summary.description : computer.description;
  const [value, setValue] = useState(saved);
  const [editing, setEditing] = useState(false);
  const save = useMutation({
    mutationFn: () => api.knowledge.setNodeDescription(computer.name, value.trim()),
    onSuccess: (done) => {
      queries.setQueryData(knowledgeKeys.summary(computer.name), { ...summary, description: done.description });
      void queries.invalidateQueries({ queryKey: knowledgeKeys.nodes });
      setValue(done.description);
      setEditing(false);
    },
  });
  const counter = `${String(value.length)} of ${String(MAX_DESCRIPTION)} characters`;
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (value.length <= MAX_DESCRIPTION) save.mutate();
  };

  if (!editing) {
    return (
      <section aria-labelledby="about" className="flex flex-col gap-2 border-t border-line pt-5 first:border-t-0 first:pt-0">
        <h3 id="about" className="font-bold">Description</h3>
        <p className={cn("break-words whitespace-pre-wrap", saved === "" && "text-muted")}>
          {saved === "" ? "No description yet." : saved}
        </p>
        <p role="status" className="text-sm text-muted">{save.isSuccess ? "Description saved." : ""}</p>
        {canEdit && (
          <div>
            <Button onClick={() => { setValue(saved); save.reset(); setEditing(true); }}>{saved === "" ? "Add a description" : "Edit description"}</Button>
          </div>
        )}
      </section>
    );
  }
  return (
    <form className="flex flex-col gap-3" onSubmit={submit} noValidate>
      <TextAreaField
        label="Description"
        hint={`${counter}. This helps TiDani decide when to look here.`}
        {...(value.length > MAX_DESCRIPTION ? { error: `${counter}. Shorten it to save.` } : {})}
        value={value}
        onChange={(e) => { setValue(e.target.value); }}
      />
      {save.isError && <p role="alert" className="text-sm text-err">{errorMessage(save.error)}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="ghost" onClick={() => { setEditing(false); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={save.isPending || value.length > MAX_DESCRIPTION}>
          {save.isPending ? "Saving…" : "Save"}
        </Button>
      </div>
    </form>
  );
}

/**
 * A person's own computer, removed from the workspace: what to do with an old machine when the
 * plan allows one computer each. Not offered for the computer this app runs on, which would only
 * register itself again: that one is stopped from This computer.
 */
function RemoveOwn({ computer, onRemoved }: { computer: Computer; onRemoved: () => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const here = useThisComputer()?.status?.name === computer.name;
  const [confirming, setConfirming] = useState(false);
  const remove = useMutation({
    mutationFn: () => api.computers.remove(computer.name),
    onSuccess: async () => {
      setConfirming(false);
      await queries.invalidateQueries({ queryKey: knowledgeKeys.nodes });
      onRemoved();
    },
  });
  return (
    <section aria-labelledby="remove-own" className="flex flex-col gap-2 border-t border-line pt-5">
      <h3 id="remove-own" className="font-bold">Remove this computer</h3>
      {here ? (
        <p className="text-sm text-muted">This is the computer you're using. To stop it sharing, use Stop sharing in This computer.</p>
      ) : (
        <>
          <p className="text-sm text-muted">It stops answering questions and frees a place on your plan. Its files stay on the computer; nothing is deleted there.</p>
          <div>
            <Dialog open={confirming} onOpenChange={(open) => { setConfirming(open); remove.reset(); }}>
              <Button variant="danger" onClick={() => { setConfirming(true); }}>Remove…</Button>
              <DialogContent
                title={`Remove computer ${computer.name}?`}
                description="It stops answering questions and can no longer connect to the workspace. Its files stay on the computer; nothing is deleted there."
                footer={
                  <>
                    <DialogClose asChild><Button>Keep it</Button></DialogClose>
                    <Button variant="danger" disabled={remove.isPending} onClick={() => { remove.mutate(); }}>{remove.isPending ? "Removing…" : "Remove computer"}</Button>
                  </>
                }
              >
                {remove.isError && <p role="alert" className="text-err">{errorMessage(remove.error)}</p>}
              </DialogContent>
            </Dialog>
          </div>
        </>
      )}
    </section>
  );
}
