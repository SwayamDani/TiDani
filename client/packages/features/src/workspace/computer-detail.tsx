// One computer, for whoever manages it: access, description, what it holds, its live log,
// restart and remove. Admins see all of it; an owner sees the description, the log and restart.

import { ApiError, canRead, clearanceLevels, type Computer, type Scope } from "@tidani/api";
import { Button, cn, Dialog, DialogClose, DialogContent, SelectField, Status } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";

import { isAdmin, useMe } from "../account";
import { useApi } from "../client";
import { Counts, Description, knowledgeKeys } from "../knowledge/computers";
import { LoadFailed, Loading, errorMessage } from "../knowledge/states";
import { LiveLog } from "./computer-log";
import { panel } from "./section";

const SCOPES = [
  { value: "company", label: "Whole company" },
  { value: "team", label: "Only teams that hold it" },
] as const;

export function ComputerDetail({ computer, onRemoved }: { computer: Computer; onRemoved: () => void }) {
  const me = useMe();
  const admin = isAdmin(me);
  const canManage = admin || computer.owned_by_caller;
  return (
    <div className="flex min-w-0 flex-col gap-5">
      <header className={cn(panel, "flex flex-wrap items-center justify-between gap-3 p-5")}>
        <div className="flex min-w-0 flex-col">
          <h2 className="text-xl font-bold break-all">{computer.name}</h2>
          <span className="text-sm text-muted">
            {computer.kind === "server" ? "Server, belongs to the workspace" : computer.owned_by_caller ? "Your computer" : computer.owner !== null ? `Computer of ${computer.owner}` : "Shared with the workspace"}
          </span>
        </div>
        <Status tone={computer.status === "online" ? "ok" : "off"}>{computer.status === "online" ? "Online" : "Offline"}</Status>
      </header>
      {admin && <AccessForm key={`${computer.name}:${computer.scope}:${computer.min_clearance}`} computer={computer} />}
      <Holdings computer={computer} canEdit={canManage} admin={admin} />
      {canManage && (computer.status === "online" ? <LiveLog key={computer.name} computer={computer.name} /> : (
        <p className="rounded-xl border border-dashed border-line p-5 text-sm text-muted">This computer is offline, so there is no live log. It appears here once the computer is back.</p>
      ))}
      {canManage && <Actions computer={computer} admin={admin} onRemoved={onRemoved} />}
    </div>
  );
}

function AccessForm({ computer }: { computer: Computer }) {
  const api = useApi();
  const me = useMe();
  const queries = useQueryClient();
  const [scope, setScope] = useState<Scope>(computer.scope);
  const [level, setLevel] = useState(computer.min_clearance);
  const dirty = scope !== computer.scope || level !== computer.min_clearance;
  // Nothing above the admin's own level can be set; keep the current one so it still shows.
  const levels = clearanceLevels(me.clearance);
  if (!levels.includes(computer.min_clearance)) levels.push(computer.min_clearance);
  const save = useMutation({
    mutationFn: () => api.computers.setAccess(computer.name, {
      ...(scope !== computer.scope ? { scope } : {}),
      ...(level !== computer.min_clearance ? { min_clearance: level } : {}),
    }),
    onSuccess: () => queries.invalidateQueries({ queryKey: knowledgeKeys.nodes }),
  });

  return (
    <form
      aria-label="Who can use it"
      className={cn(panel, "flex flex-col gap-4 p-5")}
      onSubmit={(e) => { e.preventDefault(); if (dirty) save.mutate(); }}
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <SelectField label="Who can use it" options={SCOPES} value={scope} onValueChange={(v) => { save.reset(); setScope(v === "team" ? "team" : "company"); }} />
        <SelectField
          label="Lowest clearance that can read it"
          options={levels.map((l) => ({ value: l, label: l }))}
          value={level}
          onValueChange={(v) => { save.reset(); setLevel(v); }}
        />
      </div>
      {save.isError && <p role="alert" className="text-sm text-err">{errorMessage(save.error)}</p>}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <span role="status" className="text-sm text-muted">{save.isSuccess && !dirty ? "Saved." : dirty ? "You have changes that are not saved." : ""}</span>
        <Button type="submit" variant="primary" disabled={!dirty || save.isPending}>{save.isPending ? "Saving…" : "Save changes"}</Button>
      </div>
    </form>
  );
}

function Holdings({ computer, canEdit, admin }: { computer: Computer; canEdit: boolean; admin: boolean }) {
  const api = useApi();
  const me = useMe();
  const allowed = canRead(me.clearance, computer.min_clearance);
  const summary = useQuery({
    queryKey: knowledgeKeys.summary(computer.name),
    queryFn: () => api.knowledge.nodeSummary(computer.name),
    enabled: allowed,
    retry: false,
  });
  const forbidden = summary.isError && summary.error instanceof ApiError && summary.error.status === 403;
  return (
    <div className={cn(panel, "flex flex-col gap-5 p-5")}>
      {!allowed || forbidden ? (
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
      {admin && <Link to="/knowledge/rules" className="text-sm font-medium text-accent underline">Access rules for this computer</Link>}
    </div>
  );
}

function Actions({ computer, admin, onRemoved }: { computer: Computer; admin: boolean; onRemoved: () => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const [confirming, setConfirming] = useState(false);
  const restart = useMutation({ mutationFn: () => api.computers.restart(computer.name) });
  const remove = useMutation({
    mutationFn: () => api.computers.remove(computer.name),
    onSuccess: async () => {
      setConfirming(false);
      await queries.invalidateQueries({ queryKey: knowledgeKeys.nodes });
      onRemoved();
    },
  });
  return (
    <section aria-labelledby="actions" className={cn(panel, "flex flex-col gap-3 p-5")}>
      <h3 id="actions" className="font-bold">{admin ? "Restart or remove" : "Restart"}</h3>
      <p className="text-sm text-muted">
        Restart reconnects it to the workspace.{admin ? ` Removing it stops it answering; its files stay on the ${computer.kind === "server" ? "server" : "computer"}.` : ""}
      </p>
      {restart.isError && <p role="alert" className="text-sm text-err">{errorMessage(restart.error)}</p>}
      <p role="status" className="text-sm text-muted">{restart.isSuccess ? "Restart requested. It will reconnect in a moment." : ""}</p>
      <div className="flex flex-wrap gap-2">
        <Button disabled={computer.status !== "online" || restart.isPending} onClick={() => { restart.reset(); restart.mutate(); }}>
          {restart.isPending ? "Restarting…" : "Restart"}
        </Button>
        {admin && (
          <Dialog open={confirming} onOpenChange={(open) => { setConfirming(open); remove.reset(); }}>
            <Button variant="danger" onClick={() => { setConfirming(true); }}>Remove…</Button>
            <DialogContent
              title={`Remove ${computer.kind === "server" ? "server" : "computer"} ${computer.name}?`}
              description={`It stops answering questions and can no longer connect to the workspace. Its files stay on the ${computer.kind === "server" ? "server" : "computer"}; nothing is deleted there.`}
              footer={
                <>
                  <DialogClose asChild><Button>Keep it</Button></DialogClose>
                  <Button variant="danger" disabled={remove.isPending} onClick={() => { remove.mutate(); }}>{remove.isPending ? "Removing…" : computer.kind === "server" ? "Remove server" : "Remove computer"}</Button>
                </>
              }
            >
              {remove.isError && <p role="alert" className="text-err">{errorMessage(remove.error)}</p>}
            </DialogContent>
          </Dialog>
        )}
      </div>
    </section>
  );
}
