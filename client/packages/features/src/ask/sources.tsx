// An answer's sources. Every citation [n] points at sources[n - 1], but one document can be cited
// several times, so the sources show as one chip per document ("1, 3, 4"), and each number still
// has an anchor on its chip. Under an answer they are one line that opens into the chips; a
// citation (or "Open in panel") shows them in the drawer beside the conversation.

import type { Source } from "@tidani/api";
import { IconButton, cn } from "@tidani/ui";
import { ChevronDown, FileText, Monitor, PanelRightOpen, X } from "lucide-react";
import { useEffect, useId, useMemo, type ReactNode } from "react";

/** A document's file name. */
export function nameOf(path: string): string {
  return path.split(/[/\\]/).filter((p) => p !== "").at(-1) ?? path;
}

/** One document an answer used, with every citation number that points at it. */
export interface Document {
  readonly source: string;
  readonly computer: string;
  readonly numbers: readonly number[];
}

/** The sources grouped by (computer, path), in order of first appearance: [n] is sources[n - 1]. */
export function documentsOf(sources: readonly Source[]): Document[] {
  const found = new Map<string, { source: string; computer: string; numbers: number[] }>();
  sources.forEach((s, i) => {
    const key = JSON.stringify([s.node_id, s.source]);
    const have = found.get(key);
    if (have === undefined) found.set(key, { source: s.source, computer: s.node_id, numbers: [i + 1] });
    else have.numbers.push(i + 1);
  });
  return [...found.values()];
}

/** "1, 2, 5", or the first three and "+2". */
function numbersLabel(numbers: readonly number[]): string {
  const shown = numbers.slice(0, 3).join(", ");
  return numbers.length > 3 ? `${shown} +${String(numbers.length - 3)}` : shown;
}

function citedAs(numbers: readonly number[]): string {
  if (numbers.length === 1) return `Cited as ${String(numbers[0])}`;
  return `Cited as ${numbers.slice(0, -1).join(", ")} and ${String(numbers.at(-1))}`;
}

/** "q3-plan.pdf, notes.docx +3 more": what the collapsed row says. */
export function summaryOf(docs: readonly Document[]): string {
  const names = docs.slice(0, 2).map((d) => nameOf(d.source)).join(", ");
  return docs.length > 2 ? `${names} +${String(docs.length - 2)} more` : names;
}

/** What the drawer shows: one answer's sources, and the citation that was followed. */
export interface SourcesView {
  readonly turn: number;
  readonly sources: readonly Source[];
  readonly selected: number | null;
}

/** One document an answer used: the numbers citing it, its name (the whole path on hover), its computer. */
export function SourceChip({ doc, idOf, selected }: { doc: Document; idOf: (n: number) => string; selected: boolean }) {
  const name = nameOf(doc.source);
  const [first, ...others] = doc.numbers;
  return (
    <div
      id={idOf(first ?? 0)}
      title={doc.source}
      data-selected={selected ? "true" : undefined}
      className={cn(
        "flex min-w-0 items-center gap-3 rounded-xl border border-line/60 bg-surface/60 px-3 py-2.5 transition-[transform,box-shadow,border-color,background-color] duration-(--ti-motion-fast) hover:border-accent/50 hover:bg-surface/90 hover:shadow-raised target:border-accent motion-safe:hover:-translate-y-px",
        selected && "border-accent bg-surface/90 ring-2 ring-accent/30",
      )}
    >
      {/* The other citations of this document land here too. */}
      {others.map((n) => <span key={n} id={idOf(n)} />)}
      <span aria-hidden="true" className="grid size-9 shrink-0 place-items-center rounded-lg bg-accent/12 text-accent">
        <FileText className="size-4.5" strokeWidth={1.75} />
      </span>
      <span className="flex min-w-0 flex-col">
        <span className="truncate text-sm font-bold">
          <span title={citedAs(doc.numbers)} className="me-1.5 font-mono text-xs font-bold text-accent">
            <span aria-hidden="true">{numbersLabel(doc.numbers)}</span>
            <span className="sr-only">{citedAs(doc.numbers)}. </span>
          </span>
          {name}
        </span>
        <span className="flex items-center gap-1.5 text-xs text-muted">
          <Monitor aria-hidden="true" className="size-3 shrink-0" strokeWidth={1.75} />
          <span className="truncate">{doc.computer}</span>
        </span>
      </span>
    </div>
  );
}

/** Under an answer: "Sources (3)" and the first names, opening into the chips. */
export function SourcesRow({
  turn,
  sources,
  selected,
  expanded,
  onExpandedChange,
  onOpenPanel,
}: {
  turn: number;
  sources: readonly Source[];
  selected: number | null;
  expanded: boolean;
  onExpandedChange: (expanded: boolean) => void;
  onOpenPanel: (event: { currentTarget: HTMLElement }) => void;
}) {
  const docs = useMemo(() => documentsOf(sources), [sources]);
  const listId = useId();
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-1">
        <button
          type="button"
          aria-expanded={expanded}
          aria-controls={listId}
          onClick={() => { onExpandedChange(!expanded); }}
          className="lift group flex min-h-11 min-w-0 grow cursor-pointer items-center gap-2.5 rounded-xl px-3 text-start text-sm hover:bg-accent/10 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"
        >
          <FileText aria-hidden="true" className="size-4 shrink-0 text-accent" strokeWidth={1.75} />
          <span className="shrink-0 font-bold">Sources ({docs.length})</span>
          <span className="min-w-0 truncate text-muted">{summaryOf(docs)}</span>
          <ChevronDown aria-hidden="true" className={cn("ms-auto size-4 shrink-0 text-muted transition-transform duration-(--ti-motion-fast)", expanded && "rotate-180")} strokeWidth={1.75} />
        </button>
        <IconButton label="Open in panel" aria-haspopup="dialog" className="shrink-0" icon={<PanelRightOpen aria-hidden="true" strokeWidth={1.75} />} onClick={onOpenPanel} />
      </div>
      <ol id={listId} aria-label="Sources" hidden={!expanded} className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
        {docs.map((d) => (
          <li key={d.numbers[0]} className="min-w-0">
            <SourceChip doc={d} idOf={(n) => `source-${String(turn)}-${String(n)}`} selected={selected != null && d.numbers.includes(selected)} />
          </li>
        ))}
      </ol>
    </div>
  );
}

/** The drawer's content: every document of one answer, the cited one marked and in view. */
export function SourcesBody({ view, onClose, headingId }: { view: SourcesView | null; onClose: () => void; headingId: string }): ReactNode {
  const docs = useMemo(() => (view === null ? [] : documentsOf(view.sources)), [view]);
  const selected = view?.selected ?? null;
  useEffect(() => {
    if (selected !== null) document.getElementById(`side-source-${String(selected)}`)?.scrollIntoView({ block: "nearest" });
  }, [selected, view]);
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center gap-2">
        <h2 id={headingId} className="grow ps-1 text-xs font-bold tracking-wider text-muted uppercase">
          Sources{view === null ? "" : ` for question ${String(view.turn + 1)}`}
        </h2>
        <IconButton label="Close sources" icon={<X aria-hidden="true" strokeWidth={1.75} />} onClick={onClose} />
      </div>
      {docs.length === 0 ? (
        <p className="px-1 text-sm text-muted">The documents an answer used show here.</p>
      ) : (
        <ol aria-label="Documents used" className="flex flex-col gap-2.5">
          {docs.map((d) => (
            <li key={d.numbers[0]} className="min-w-0">
              <SourceChip doc={d} idOf={(n) => `side-source-${String(n)}`} selected={selected !== null && d.numbers.includes(selected)} />
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}
