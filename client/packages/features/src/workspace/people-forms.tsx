// Inviting and editing a person, and the list of people removed in the last 30 days.

import type { Me, Person, WorkspaceRole } from "@tidani/api";
import { Button, SelectField, TextField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState, type SubmitEvent } from "react";

import { useApi } from "../client";
import { LoadFailed, Loading, errorMessage, when } from "../knowledge/states";
import { InviteLinkPanel } from "./people-invite";
import { levelOptions, peopleKeys, roleOptions } from "./people-model";

export function Problem({ error }: { error: unknown }) {
  return error === null || error === undefined ? null : <p role="alert" className="text-sm text-err">{errorMessage(error)}</p>;
}

/** Invite someone by email at a role and level; they get an email with a link. */
export function InviteForm({ me, onDone }: { me: Me; onDone: (message: string | null) => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const levels = useMemo(() => levelOptions(me), [me]);
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [role, setRole] = useState<WorkspaceRole>("user");
  const [level, setLevel] = useState("A");
  const [problem, setProblem] = useState<string | undefined>();
  /** The link for the person just invited; component state only. */
  const [sent, setSent] = useState<{ to: string; url: string; expiresAt: string | null } | null>(null);
  const invite = useMutation({
    mutationFn: (to: string) => api.people.add(to, role, level, name.trim()),
    onSuccess: (added, to) => {
      void queries.invalidateQueries({ queryKey: peopleKeys.people });
      if (added.inviteUrl === null) onDone(`Invite sent to ${to}.`);
      else setSent({ to, url: added.inviteUrl, expiresAt: added.expiresAt });
    },
  });
  if (sent !== null) {
    return (
      <div className="flex min-w-0 flex-col gap-3 rounded-xl border border-line/70 bg-surface p-5 shadow-raised">
        <h2 className="text-lg font-bold">Invite sent to {sent.to}</h2>
        <p role="status" className="text-sm text-ok">They have an email. You can also send them this link yourself.</p>
        <InviteLinkPanel who={sent.to} url={sent.url} expiresAt={sent.expiresAt} onClose={() => { const to = sent.to; setSent(null); onDone(`Invite sent to ${to}.`); }} />
      </div>
    );
  }
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const to = email.trim().toLowerCase();
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(to)) { setProblem("Enter their email address, like ana@company.com."); return; }
    setProblem(undefined);
    invite.mutate(to);
  };
  return (
    <form onSubmit={submit} noValidate aria-label="Invite someone" className="flex min-w-0 flex-col gap-4 rounded-xl border border-line/70 bg-surface p-5 shadow-raised">
      <h2 className="text-lg font-bold">Invite someone</h2>
      <TextField label="Email" type="email" autoComplete="off" value={email} onChange={(e) => { setEmail(e.target.value); }} error={problem} />
      <TextField label="Name (optional)" autoComplete="off" maxLength={80} value={name} onChange={(e) => { setName(e.target.value); }} />
      <div className="grid gap-3 sm:grid-cols-2">
        <SelectField label="Role" options={roleOptions} value={role} onValueChange={(v) => { setRole(v === "admin" ? "admin" : "user"); }} />
        <SelectField label="Clearance" hint={`Up to your own, ${me.clearance.toUpperCase()}.`} options={levels} value={level} onValueChange={setLevel} />
      </div>
      <Problem error={invite.error} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(null); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={invite.isPending}>{invite.isPending ? "Sending…" : "Send invite"}</Button>
      </div>
    </form>
  );
}

/** Change a person's role and baseline level; only what changed is sent. */
export function EditPersonForm({ me, person, onDone }: { me: Me; person: Person; onDone: (message: string | null) => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const levels = useMemo(() => levelOptions(me, person.clearance), [me, person.clearance]);
  const [role, setRole] = useState<WorkspaceRole>(person.role);
  const [level, setLevel] = useState(person.clearance);
  const save = useMutation({
    mutationFn: () => api.people.update(person.email, {
      ...(role === person.role ? {} : { role }),
      ...(level === person.clearance ? {} : { clearance: level }),
    }),
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: peopleKeys.people });
      onDone(`Saved changes for ${person.email}.`);
    },
  });
  const unchanged = role === person.role && level === person.clearance;
  return (
    <form
      aria-label={`Edit ${person.email}`}
      onSubmit={(event) => { event.preventDefault(); if (unchanged) onDone(null); else save.mutate(); }}
      className="flex min-w-0 flex-col gap-3 rounded-lg bg-raised/50 p-4 md:ms-14"
    >
      <div className="grid gap-3 sm:grid-cols-2">
        <SelectField label="Role" options={roleOptions} value={role} onValueChange={(v) => { setRole(v === "admin" ? "admin" : "user"); }} />
        <SelectField label="Clearance" hint={`You can set up to ${me.clearance.toUpperCase()}.`} options={levels} value={level} onValueChange={setLevel} />
      </div>
      <Problem error={save.error} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(null); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={save.isPending}>{save.isPending ? "Saving…" : "Save changes"}</Button>
      </div>
    </form>
  );
}

/** People removed in the last 30 days, each with a way back. */
export function RemovedPeople({ onDone }: { onDone: (message: string) => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const [open, setOpen] = useState(false);
  const removed = useQuery({ queryKey: peopleKeys.removed, queryFn: () => api.people.pendingRemovals() });
  const restore = useMutation({
    mutationFn: (email: string) => api.people.restore(email),
    onSuccess: (_none, email) => {
      void queries.invalidateQueries({ queryKey: peopleKeys.removed });
      void queries.invalidateQueries({ queryKey: peopleKeys.people });
      onDone(`${email} is back.`);
    },
  });
  const count = removed.data?.length ?? 0;
  if (removed.isSuccess && count === 0) return null;
  return (
    <section aria-label="Recently removed" className="flex min-w-0 flex-col gap-3">
      <p className="text-sm text-muted">
        Removed someone by mistake?{" "}
        <button
          type="button"
          aria-expanded={open}
          onClick={() => { setOpen(!open); }}
          className="inline-flex min-h-11 cursor-pointer items-center font-medium text-accent underline focus-visible:outline-2 focus-visible:outline-accent"
        >
          {open ? "Hide recently removed people" : "See recently removed people"}
        </button>{" "}
        They can be restored for 30 days.
      </p>
      {open && (removed.isPending ? (
        <Loading what="removed people" rows={1} />
      ) : removed.isError ? (
        <LoadFailed what="The removed people" error={removed.error} retry={() => { void removed.refetch(); }} />
      ) : (
        <ul className="flex flex-col divide-y divide-line/70 overflow-hidden rounded-xl border border-line/70 bg-surface shadow-raised">
          {removed.data.map((r) => (
            <li key={r.email} className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
              <div className="flex min-w-0 flex-col">
                <strong className="break-all">{r.email}</strong>
                <span className="text-sm text-muted">
                  {when(r.deleted_at) === "" ? "Removed" : `Removed ${when(r.deleted_at)}`}
                  {when(r.purge_at) === "" ? "" : `. Gone for good on ${when(r.purge_at)}.`}
                </span>
              </div>
              <Button disabled={restore.isPending} aria-label={`Restore ${r.email}`} onClick={() => { restore.mutate(r.email); }}>Restore</Button>
            </li>
          ))}
        </ul>
      ))}
      <Problem error={restore.error} />
    </section>
  );
}
