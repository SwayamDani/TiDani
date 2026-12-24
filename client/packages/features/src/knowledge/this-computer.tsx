// Knowledge, "This computer" (desktop only): what this computer shares, reading it again, the
// ignore list, the files it has read and their levels, and Google Drive. The reader's answers
// come through ./local-aligner, so this file only lays them out.

import { Button, Skeleton, TextAreaField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { NodeControls } from "@tidani/platform";
import { CircleCheck, Laptop } from "lucide-react";
import { useState } from "react";

import { OpenLogButton, PrimaryAction, StartingUpSwitches } from "../computer/controls";
import { useThisComputer } from "../computer/context";
import { FormError } from "../pages/auth-frame";
import { FileTree } from "./file-tree";
import { getIgnore, pendingChanges, reindexStatus, saveIgnore, startReindex, syncDrive, type DriveSync } from "./local-aligner";
import { SharedSources, sourcesKey } from "./shared-sources";
import { Pill, SectionHead, knowledgeFrame, panel } from "./states";

const message = (err: unknown): string | undefined => (err instanceof Error ? err.message : undefined);

export function ThisComputerPage() {
  const computer = useThisComputer();
  if (computer === null) {
    return (
      <div className={knowledgeFrame}>
        <SectionHead title="This computer" description="Sharing files from a computer is part of the TiDani desktop app. Open the desktop app to choose folders and files." />
      </div>
    );
  }
  const { node, status } = computer;
  const about = computer.described;
  const sharing = status?.state === "sharing";
  const setUp = status !== null && status.state !== "not_set_up" && status.state !== "unavailable";
  return (
    <div className={`${knowledgeFrame} gap-8`}>
      <section aria-labelledby="this-computer-heading" className={`${panel} flex flex-col gap-5 p-6 sm:flex-row sm:items-center`}>
        <span aria-hidden="true" className="grid size-14 shrink-0 place-items-center rounded-lg bg-raised text-accent"><Laptop className="size-7" /></span>
        <div className="flex min-w-0 grow flex-col gap-2">
          <div className="flex flex-wrap items-center gap-3">
            <h2 id="this-computer-heading" className="text-xl font-bold">This computer</h2>
            <Pill tone={about.tone}>{about.short}</Pill>
          </div>
          {status?.name != null && <span className="font-bold break-all">{status.name}</span>}
          <p className="text-muted">{about.long}</p>
          <div className="flex flex-wrap items-center gap-2 pt-1">
            <PrimaryAction computer={computer} />
            {(setUp || status?.state === "unavailable") && node.openLog !== undefined && <OpenLogButton computer={computer} />}
          </div>
          {sharing && <HeroProgress node={node} indexing={status.indexing} />}
        </div>
      </section>
      {setUp && (
        <section aria-labelledby="starting-up-heading" className={`${panel} flex flex-col`}>
          <div className="border-b border-line/70 bg-raised/40 px-6 py-4">
            <SectionHead id="starting-up-heading" title="Starting up" description="When this computer starts sharing, and when it stops." />
          </div>
          <div className="flex flex-col divide-y divide-line/70 px-6">
            <StartingUpSwitches computer={computer} />
          </div>
        </section>
      )}
      <SharedSources node={node} />
      {sharing ? <WhileSharing node={node} /> : (
        <p className="rounded-lg border border-dashed border-line bg-surface/50 p-6 text-center text-muted">Start sharing to read your files again, edit the ignore list, browse what's been read or sync Google Drive.</p>
      )}
    </div>
  );
}

function WhileSharing({ node }: { node: NodeControls }) {
  const sources = useQuery({ queryKey: sourcesKey, queryFn: () => node.sources() });
  return (
    <>
      <Reindex node={node} />
      <Ignore node={node} />
      <FileTree node={node} sources={sources.data ?? []} />
      <Drive node={node} />
    </>
  );
}

const reindexKey = ["computer", "reindex"] as const;

/** Reading is going on: how far it has got, right under the sentence that says so. */
function HeroProgress({ node, indexing }: { node: NodeControls; indexing: boolean }) {
  const status = useQuery({
    queryKey: reindexKey,
    queryFn: () => reindexStatus(node),
    refetchInterval: (q) => (q.state.data?.running === true || indexing ? 1500 : false),
    staleTime: 0,
    retry: false,
  });
  const data = status.data;
  if (data?.running !== true && !indexing) return null;
  const percent = data?.running === true ? data.percent : null;
  return (
    <div className="flex flex-col gap-1.5 pt-1">
      <span className="text-sm font-bold">{percent !== null ? `Reading your files: ${String(percent)}%` : "Reading your files…"}</span>
      {percent !== null ? (
        <progress aria-label="Reading your files" className="h-2 w-full" max={100} value={percent} />
      ) : (
        <div aria-hidden="true" className="h-2 w-full overflow-hidden rounded-full bg-raised">
          <div className="h-full w-1/3 rounded-full bg-accent motion-safe:animate-pulse" />
        </div>
      )}
      {data?.running === true && data.doneChunks !== null && data.totalChunks !== null && (
        <span className="text-sm text-muted">{String(data.doneChunks)} of {String(data.totalChunks)} pieces of text read</span>
      )}
    </div>
  );
}

function Reindex({ node }: { node: NodeControls }) {
  const queries = useQueryClient();
  const [more, setMore] = useState(false);
  const status = useQuery({
    queryKey: reindexKey,
    queryFn: () => reindexStatus(node),
    refetchInterval: (q) => (q.state.data?.running === true ? 1500 : false),
    staleTime: 0,
  });
  const start = useMutation({
    mutationFn: (full: boolean) => startReindex(node, full),
    onSettled: () => queries.invalidateQueries({ queryKey: ["computer"] }),
  });
  const data = status.data;
  const running = data?.running === true;
  // Only asked once reading is known to be idle. A computer without the route (or any failure) shows nothing.
  const pending = useQuery({
    queryKey: ["computer", "pending"],
    queryFn: () => pendingChanges(node),
    enabled: data !== undefined && !running,
    refetchInterval: 15_000,
    retry: false,
    staleTime: 0,
  });
  const waiting = pending.data;
  const checked = !running && waiting !== undefined && !waiting.running;
  const unread = checked && waiting.count > 0 ? waiting : null;
  const upToDate = checked && waiting.count === 0;
  const checking = data !== undefined && !running && pending.isPending;
  return (
    <section aria-labelledby="reindex-heading" className={`${panel} flex flex-col gap-4 p-6`}>
      <SectionHead id="reindex-heading" title="Read files again" description="Edits are read as they happen. If answers seem to be missing something, read again." />
      {(status.isPending || checking) && (
        <div role="status" className="flex flex-col gap-2">
          <span className="text-sm text-muted">Checking…</span>
          <Skeleton className="w-1/2" />
        </div>
      )}
      {status.isError && <FormError message={message(status.error) ?? "Couldn't check on reading."} />}
      {running && (
        <p role="status" className="text-sm text-muted">Reading is under way. Its progress is at the top of this page.</p>
      )}
      {unread !== null && (
        <div role="note" className="flex flex-col gap-2 rounded-lg border border-accent/50 bg-[color-mix(in_srgb,var(--color-accent)_7%,var(--color-surface))] p-4">
          <p className="text-sm" title={breakdown(unread)}>
            {unread.count === 1 ? "1 file" : `${String(unread.count)} files`} you changed {unread.count === 1 ? "isn't" : "aren't"} searchable yet. Press the button to read {unread.count === 1 ? "it" : "them"} now.
          </p>
          <div>
            <Button className="min-h-11" variant="primary" disabled={start.isPending} onClick={() => { start.mutate(false); }}>
              {start.isPending ? "Starting…" : "Read changed files now"}
            </Button>
          </div>
        </div>
      )}
      {upToDate && (
        <div className="flex items-center gap-3">
          <CircleCheck aria-hidden="true" className="size-6 shrink-0 text-accent" />
          <div className="flex flex-col">
            <span className="font-bold">Everything is up to date</span>
            <span className="text-sm text-muted">
              {data?.lastCompleted ? `Last read ${data.lastCompleted.toLocaleString([], { dateStyle: "long", timeStyle: "short" })}.` : "Nothing has changed since this computer started."}
            </span>
          </div>
        </div>
      )}
      <FormError message={message(start.error)} />
      {!running && (
        <div className="flex flex-col items-start gap-2">
          <Button variant="ghost" className="min-h-11" aria-expanded={more} aria-controls="read-everything" onClick={() => { setMore((m) => !m); }}>
            Something missing?
          </Button>
          {more && (
            <div id="read-everything" className="flex flex-col items-start gap-2">
              <p className="text-sm text-muted">This reads every file again, which can take a while.</p>
              <Button className="min-h-11" disabled={start.isPending} onClick={() => { start.mutate(true); }}>Read everything again</Button>
            </div>
          )}
        </div>
      )}
    </section>
  );
}

function breakdown(p: { created: number; changed: number; deleted: number }): string {
  const parts = [
    p.created > 0 ? `${String(p.created)} new` : null,
    p.changed > 0 ? `${String(p.changed)} edited` : null,
    p.deleted > 0 ? `${String(p.deleted)} removed` : null,
  ].filter((x) => x !== null);
  return parts.join(", ");
}

function Ignore({ node }: { node: NodeControls }) {
  const queries = useQueryClient();
  const saved = useQuery({ queryKey: ["computer", "ignore"], queryFn: () => getIgnore(node), staleTime: Infinity });
  // null: not edited since it loaded.
  const [draft, setDraft] = useState<string | null>(null);
  const text = draft ?? saved.data ?? "";
  const dirty = draft !== null && draft !== saved.data;
  const save = useMutation({
    mutationFn: () => saveIgnore(node, text),
    onSuccess: (content) => {
      queries.setQueryData(["computer", "ignore"], content);
      setDraft(null);
    },
  });
  const justSaved = save.isSuccess && !dirty;
  return (
    <section aria-labelledby="ignore-heading" className={`${panel} flex flex-col gap-4 p-6`}>
      <SectionHead id="ignore-heading" title="Files to skip" description="Lists files and folders TiDani should never read, one pattern per line, like *.tmp or node_modules/." />
      {saved.isPending && (
        <div role="status" className="flex flex-col gap-2">
          <span className="text-sm text-muted">Loading the skip list…</span>
          <Skeleton className="h-11 w-full" />
        </div>
      )}
      {saved.isError && <FormError message={message(saved.error) ?? "Couldn't load the skip list."} />}
      {saved.isSuccess && (
        <>
          <TextAreaField
            label="Skip list"
            className="min-h-40 font-mono text-sm"
            spellCheck={false}
            value={text}
            onChange={(e) => { setDraft(e.target.value); }}
          />
          <FormError message={message(save.error)} />
          <div className="flex flex-wrap items-center gap-3">
            <Button className="min-h-11" variant="primary" disabled={!dirty || save.isPending} onClick={() => { save.mutate(); }}>
              {save.isPending ? "Saving…" : "Save"}
            </Button>
            {dirty && <span className="text-sm text-muted">Not saved yet</span>}
            {justSaved && <span role="status" className="text-sm text-muted">Saved. Read files again for it to apply to what's already been read.</span>}
          </div>
        </>
      )}
    </section>
  );
}

const driveWords: Record<DriveSync, string> = {
  started: "Sync started. New files from Google Drive show up as they're read.",
  not_connected: "Google Drive isn't connected on this computer.",
  unknown: "The sync request went through, but this computer didn't say whether it started.",
};

function Drive({ node }: { node: NodeControls }) {
  const sync = useMutation({ mutationFn: () => syncDrive(node) });
  return (
    <section aria-labelledby="drive-heading" className={`${panel} flex flex-col gap-4 p-6`}>
      <SectionHead id="drive-heading" title="Google Drive" description="Files you added from Google Drive are checked every few minutes. Sync now to pick up a change straight away." />
      {sync.isSuccess && <p role="status" className="text-sm">{driveWords[sync.data]}</p>}
      <FormError message={message(sync.error)} />
      <div>
        <Button className="min-h-11" disabled={sync.isPending} onClick={() => { sync.mutate(); }}>
          {sync.isPending ? "Syncing…" : "Sync Google Drive files now"}
        </Button>
      </div>
    </section>
  );
}
