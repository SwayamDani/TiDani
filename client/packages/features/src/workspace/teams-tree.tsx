// The team tree. On a phone it folds away behind a button so the list stays first.

import type { TeamNode } from "@tidani/api";
import { Button, cn } from "@tidani/ui";
import { useState } from "react";

import { panel } from "./section";

export function TeamsTree({ tree, selected, onSelect, onNew, total }: {
  tree: readonly TeamNode[];
  selected: string | null;
  onSelect: (id: string) => void;
  onNew: () => void;
  total: number;
}) {
  const [open, setOpen] = useState(false);
  return (
    <nav aria-label="Teams" className={cn(panel, "flex flex-col gap-3 p-4")}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-lg font-bold">Teams</h2>
        <Button onClick={onNew}>New team</Button>
      </div>
      <Button className="xl:hidden" aria-expanded={open} aria-controls="team-tree" onClick={() => { setOpen(!open); }}>
        {open ? "Hide teams" : `Show teams (${String(total)})`}
      </Button>
      <div id="team-tree" className={cn(open ? "block" : "hidden xl:block")}>
        {tree.length === 0 ? (
          <p className="rounded-lg border border-dashed border-line p-4 text-muted">No teams yet. A team groups people and the computers they share.</p>
        ) : (
          <Branch nodes={tree} selected={selected} onSelect={(id) => { onSelect(id); setOpen(false); }} root />
        )}
      </div>
    </nav>
  );
}

function Branch({ nodes, selected, onSelect, root = false }: {
  nodes: readonly TeamNode[];
  selected: string | null;
  onSelect: (id: string) => void;
  root?: boolean;
}) {
  return (
    <ul className={cn("flex flex-col gap-0.5", !root && "ms-5 border-s border-line ps-2")}>
      {nodes.map((t) => (
        <li key={t.id} className="min-w-0">
          <button
            type="button"
            aria-pressed={t.id === selected}
            onClick={() => { onSelect(t.id); }}
            className={cn(
              "flex min-h-11 w-full cursor-pointer items-center justify-between gap-2 rounded-lg px-3 text-left transition-colors hover:bg-raised focus-visible:outline-2 focus-visible:outline-accent",
              t.id === selected ? "bg-accent/10 font-bold text-accent" : "font-medium",
            )}
          >
            <span className="min-w-0 truncate">{t.name}</span>
            <span className="min-w-6 shrink-0 rounded-full bg-raised px-2 text-center text-xs font-semibold text-muted tabular-nums">{t.members.length}</span>
          </button>
          {t.children.length > 0 && <Branch nodes={t.children} selected={selected} onSelect={onSelect} />}
        </li>
      ))}
    </ul>
  );
}
