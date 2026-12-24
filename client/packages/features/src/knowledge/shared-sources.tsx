// The folders and files this computer shares: list, add with the system's picker, and remove
// after a confirmation in the page. Desktop only.

import type { NodeControls } from "@tidani/platform";
import { Button, Skeleton } from "@tidani/ui";
import { Folder } from "lucide-react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";

import { FormError } from "../pages/auth-frame";
import { SectionHead, panel } from "./states";

/** Shared with the setup, which lists the same sources. */
export const sourcesKey = ["computer", "sources"] as const;

const message = (err: unknown): string | undefined => (err instanceof Error ? err.message : undefined);

export function SharedSources({ node }: { node: NodeControls }) {
  const queries = useQueryClient();
  const sources = useQuery({ queryKey: sourcesKey, queryFn: () => node.sources() });
  const [problems, setProblems] = useState<readonly string[]>([]);
  const [confirming, setConfirming] = useState<string | null>(null);
  const refresh = () => queries.invalidateQueries({ queryKey: ["computer"] });

  const add = useMutation({
    mutationFn: async (kind: "folders" | "files") => {
      const picked = await node.pick(kind);
      const refused: string[] = [];
      for (const path of picked) {
        await node.addSource(path).catch((err: unknown) => {
          refused.push(`${path} wasn't added. ${message(err) ?? "It overlaps something already shared."}`);
        });
      }
      return refused;
    },
    onSuccess: (refused) => { setProblems(refused); },
    onSettled: refresh,
  });
  const remove = useMutation({
    mutationFn: (path: string) => node.removeSource(path),
    onSuccess: () => { setConfirming(null); },
    onSettled: refresh,
  });

  const list = sources.data ?? [];
  return (
    <section aria-labelledby="shared-heading" className="flex flex-col gap-4">
      <SectionHead
        id="shared-heading"
        title="Shared folders and files"
        description="Files stay on this computer. Your workspace only gets the parts an answer needs, for people allowed to see them."
        actions={
          <>
            <Button className="min-h-11" onClick={() => { add.mutate("folders"); }} disabled={add.isPending}>Add folders</Button>
            <Button className="min-h-11" onClick={() => { add.mutate("files"); }} disabled={add.isPending}>Add files</Button>
          </>
        }
      />
      {sources.isPending && (
        <div role="status" className="flex flex-col gap-2">
          <span className="text-sm text-muted">Loading what's shared…</span>
          <Skeleton className="h-11 w-full" />
        </div>
      )}
      {sources.isError && <FormError message={message(sources.error) ?? "Couldn't list what's shared."} />}
      {sources.isSuccess && list.length === 0 && <p className="rounded-lg border border-dashed border-line bg-surface/50 p-6 text-center text-muted">Nothing shared yet. Add a folder or some files to get started.</p>}
      {list.length > 0 && (
        <ul aria-label="Shared" className={`${panel} flex flex-col divide-y divide-line/70`}>
          {list.map((path) => (
            <li key={path} className="flex flex-col gap-3 px-4 py-3 hover:bg-raised/40">
              <div className="flex flex-wrap items-center gap-3">
                <Folder aria-hidden="true" className="size-5 shrink-0 text-accent" />
                <span className="min-w-0 grow font-mono text-sm break-all">{path}</span>
                {confirming !== path && (
                  <Button className="min-h-11" onClick={() => { setConfirming(path); }} aria-label={`Stop sharing ${path}`}>
                    Remove
                  </Button>
                )}
              </div>
              {confirming === path && (
                <div role="group" aria-label={`Stop sharing ${path}?`} className="flex flex-col gap-3 rounded-md border border-err/40 bg-[color-mix(in_srgb,var(--color-err)_6%,var(--color-surface))] p-3">
                  <p className="text-sm">Stop sharing this? Nothing is deleted from your computer, but answers will no longer use these files.</p>
                  <div className="flex flex-wrap gap-2">
                    <Button className="min-h-11" variant="ghost" onClick={() => { setConfirming(null); }}>Keep sharing</Button>
                    <Button className="min-h-11" variant="primary" disabled={remove.isPending} onClick={() => { remove.mutate(path); }}>
                      {remove.isPending ? "Removing…" : "Stop sharing"}
                    </Button>
                  </div>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
      {problems.length > 0 && (
        <div role="alert" className="flex flex-col gap-1 text-sm text-err">
          {problems.map((p) => <p key={p}>{p}</p>)}
        </div>
      )}
      <FormError message={message(add.error) ?? message(remove.error)} />
    </section>
  );
}
