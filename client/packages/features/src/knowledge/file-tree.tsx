// What this computer has indexed, folder by folder, with each file's level as a badge.
// Folders open on demand; each shared folder is only listed once it is opened.

import type { NodeControls } from "@tidani/platform";
import { Skeleton } from "@tidani/ui";
import { useQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronRight, File, Folder, FolderOpen } from "lucide-react";
import { useMemo, useState } from "react";

import { FormError } from "../pages/auth-frame";
import { classifications, levelOf, listFolder, PARTLY, type Level } from "./local-aligner";
import { LevelPill, Pill, SectionHead, panel } from "./states";
import { buildTree, type FolderNode } from "./tree-model";

const message = (err: unknown): string | undefined => (err instanceof Error ? err.message : undefined);

const rowStyle = "flex min-h-11 w-full cursor-pointer items-center gap-2 rounded-md px-2 py-1 text-left transition-colors hover:bg-raised focus-visible:outline-2 focus-visible:outline-accent";
/** Each open folder's children hang off a thin guide line. */
const guide = "ml-4 border-l border-line pl-2";

function size(bytes: number): string {
  if (bytes < 1024) return `${String(bytes)} B`;
  if (bytes < 1024 * 1024) return `${String(Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function LevelBadge({ level }: { level: Level | null }) {
  if (level === null) return <Pill tone="off" dot={false}>Not marked</Pill>;
  if (level === PARTLY) return <Pill tone="warn" dot={false}>Partly marked</Pill>;
  return <LevelPill level={level} />;
}

export function FileTree({ node, sources }: { node: NodeControls; sources: readonly string[] }) {
  const levels = useQuery({ queryKey: ["computer", "levels"], queryFn: () => classifications(node), staleTime: 10_000 });
  return (
    <section aria-labelledby="tree-heading" className="flex flex-col gap-4">
      <SectionHead id="tree-heading" title="What's been read" description="Each file shows the level that decides who can see it." />
      {sources.length === 0 && <p className="rounded-lg border border-dashed border-line bg-surface/50 p-6 text-center text-muted">Nothing to show yet. Share a folder first.</p>}
      {levels.isError && <FormError message={`Levels aren't available right now. ${message(levels.error) ?? ""}`.trim()} />}
      {sources.length > 0 && (
        <ul aria-label="Shared folders" className={`${panel} flex max-h-112 flex-col gap-0.5 overflow-auto p-1.5`}>
          {sources.map((root) => (
            <SourceRoot key={root} node={node} root={root} rules={levels.data?.rules ?? null} />
          ))}
        </ul>
      )}
    </section>
  );
}

function SourceRoot({ node, root, rules }: { node: NodeControls; root: string; rules: ReadonlyMap<string, Level> | null }) {
  const [open, setOpen] = useState(false);
  const listing = useQuery({ queryKey: ["computer", "tree", root], queryFn: () => listFolder(node, root), enabled: open, staleTime: 10_000 });
  const tree = useMemo(() => (listing.data ? buildTree(listing.data.files) : null), [listing.data]);
  const Chevron = open ? ChevronDown : ChevronRight;
  const Icon = open ? FolderOpen : Folder;
  return (
    <li>
      <button type="button" className={rowStyle} aria-expanded={open} onClick={() => { setOpen(!open); }}>
        <Chevron aria-hidden="true" className="size-4 shrink-0 text-muted" />
        <Icon aria-hidden="true" className="size-5 shrink-0 text-accent" />
        <span className="min-w-0 grow font-mono text-sm break-all">{root}</span>
      </button>
      {open && (
        <div className={guide}>
          {listing.isPending && (
            <div role="status" className="flex flex-col gap-2 px-2 py-1">
              <span className="text-sm text-muted">Loading files…</span>
              <Skeleton className="w-2/3" />
            </div>
          )}
          {listing.isError && <div className="px-2"><FormError message={message(listing.error) ?? "Couldn't list these files."} /></div>}
          {listing.isSuccess && listing.data === null && (
            <p className="px-2 py-2 text-sm text-muted">This is a single file, so there's nothing inside to browse.</p>
          )}
          {tree !== null && listing.data !== null && listing.data !== undefined && (
            <>
              {listing.data.files.length === 0 && <p className="px-2 py-2 text-sm text-muted">No files here yet, or all of them are skipped by your ignore list.</p>}
              <FolderContents folder={tree} rules={rules} />
              {listing.data.truncated && (
                <p className="px-2 py-2 text-sm text-muted">Showing the first {listing.data.files.length} of {listing.data.total} files.</p>
              )}
            </>
          )}
        </div>
      )}
    </li>
  );
}

function FolderContents({ folder, rules }: { folder: FolderNode; rules: ReadonlyMap<string, Level> | null }) {
  return (
    <ul>
      {folder.folders.map((sub) => (
        <SubFolder key={sub.path} folder={sub} rules={rules} />
      ))}
      {folder.files.map((file) => (
        <li key={file.key} className="flex min-h-11 flex-wrap items-center gap-x-3 gap-y-1 rounded-md py-1 pr-2 pl-8 hover:bg-raised/60">
          <File aria-hidden="true" className="-ml-6 size-4 shrink-0 text-muted" />
          <span className="min-w-0 grow text-sm break-all">{file.name}</span>
          <span className="text-sm text-muted tabular-nums">{size(file.size)}</span>
          {rules !== null && <LevelBadge level={levelOf(rules, file.key)} />}
        </li>
      ))}
    </ul>
  );
}

function SubFolder({ folder, rules }: { folder: FolderNode; rules: ReadonlyMap<string, Level> | null }) {
  const [open, setOpen] = useState(false);
  const Chevron = open ? ChevronDown : ChevronRight;
  const Icon = open ? FolderOpen : Folder;
  return (
    <li>
      <button type="button" className={rowStyle} aria-expanded={open} onClick={() => { setOpen(!open); }}>
        <Chevron aria-hidden="true" className="size-4 shrink-0 text-muted" />
        <Icon aria-hidden="true" className="size-5 shrink-0 text-accent" />
        <span className="min-w-0 grow text-sm font-medium break-all">{folder.name}</span>
      </button>
      {open && <div className={guide}><FolderContents folder={folder} rules={rules} /></div>}
    </li>
  );
}
