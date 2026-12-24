// Workspace, Computers: the admin's view of every computer, to change who may use it, watch
// its log, restart or remove it, and to set question routing. Knowledge, Computers is the
// read-only view of the same list.

import { type Computer } from "@tidani/api";
import { Badge, Button, EmptyState, Status, cn } from "@tidani/ui";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { ChevronLeft } from "lucide-react";
import { useState } from "react";

import { isAdmin, useMe } from "../account";
import { useApi } from "../client";
import { knowledgeKeys, whoMayUse } from "../knowledge/computers";
import { LoadFailed, Loading } from "../knowledge/states";
import { ComputerDetail } from "./computer-detail";
import { RoutingCard } from "./computer-routing";
import { AddServerButton } from "./server-setup";
import { SectionHeader, tabFrame } from "./section";

export function ComputersAdminPage() {
  const api = useApi();
  const me = useMe();
  const nodes = useQuery({ queryKey: knowledgeKeys.nodes, queryFn: () => api.computers.list() });
  // Local state, not a search param: the route table is not this page's to edit.
  const [picked, setPicked] = useState<string | null>(null);
  const list = nodes.data ?? [];
  const selected = list.find((c) => c.name === picked) ?? null;

  return (
    <div className={tabFrame}>
      {selected !== null && (
        <Button variant="ghost" className="self-start lg:hidden" onClick={() => { setPicked(null); }}>
          <ChevronLeft aria-hidden="true" size={18} />
          Back to computers
        </Button>
      )}
      <SectionHeader
        className={cn(selected !== null && "max-lg:hidden")}
        title={<>Computers{nodes.isSuccess && <span className="ms-2 font-normal text-muted">{list.length}</span>}</>}
        description="Who may use each computer, what it reports, and how questions are routed."
        {...(isAdmin(me) ? { actions: <AddServerButton /> } : {})}
      />
      {nodes.isPending ? (
        <Loading what="your computers" />
      ) : nodes.isError ? (
        <LoadFailed what="Your computers" error={nodes.error} retry={() => { void nodes.refetch(); }} />
      ) : list.length === 0 ? (
        <>
          <EmptyState title="No computers yet">
            A computer shows up here once someone sets it up in the TiDani desktop app and starts sharing. Have the desktop app?{" "}
            <Link to="/knowledge/this-computer" className="font-medium text-accent underline">Share this computer</Link>.
          </EmptyState>
          {isAdmin(me) && <RoutingCard />}
        </>
      ) : (
        <div className="grid min-w-0 gap-6 lg:grid-cols-[minmax(0,22rem)_minmax(0,1fr)] lg:items-start">
          <div className={cn("flex min-w-0 flex-col gap-4", selected !== null && "max-lg:hidden")}>
            <ul aria-label="Computers" className="flex flex-col gap-3">
              {list.map((computer) => (
                <li key={computer.name}>
                  <Row computer={computer} selected={computer.name === selected?.name} onPick={() => { setPicked(computer.name); }} />
                </li>
              ))}
            </ul>
            {isAdmin(me) && <RoutingCard />}
          </div>
          <div className={cn("min-w-0", selected === null && "max-lg:hidden")}>
            {selected === null ? (
              <p className="rounded-xl border border-dashed border-line p-8 text-center text-muted">Pick a computer to manage it.</p>
            ) : (
              <ComputerDetail key={selected.name} computer={selected} onRemoved={() => { setPicked(null); }} />
            )}
          </div>
        </div>
      )}
    </div>
  );
}

function Row({ computer, selected, onPick }: { computer: Computer; selected: boolean; onPick: () => void }) {
  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={onPick}
      className={cn(
        "flex min-h-11 w-full min-w-0 cursor-pointer flex-col gap-2 rounded-xl border bg-surface p-4 text-left shadow-raised transition-[background-color,border-color,box-shadow] hover:bg-raised/60 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent",
        selected ? "border-accent ring-2 ring-accent/25" : "border-line/70",
      )}
    >
      <span className="flex flex-wrap items-center justify-between gap-2">
        <span className="flex min-w-0 flex-wrap items-center gap-2">
          <strong className="min-w-0 break-all">{computer.name}</strong>
          <Badge tone={computer.kind === "server" ? "accent" : "neutral"}>{computer.kind === "server" ? "Server" : "Computer"}</Badge>
        </span>
        <Status tone={computer.status === "online" ? "ok" : "off"}>{computer.status === "online" ? "Online" : "Offline"}</Status>
      </span>
      {ownerWords(computer) !== "" && <span className="min-w-0 text-sm break-all text-muted">{ownerWords(computer)}</span>}
      <span className="flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-muted">
        {whoMayUse(computer)}
        {computer.owned_by_caller && <Badge className="bg-accent/12 font-semibold text-accent">Yours</Badge>}
      </span>
    </button>
  );
}

/** Whose it is: the owner's email, or the workspace for a server. */
export function ownerWords(computer: Pick<Computer, "kind" | "owner">): string {
  if (computer.kind === "server") return "Workspace";
  return computer.owner ?? "";
}
