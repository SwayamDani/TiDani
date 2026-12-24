// The people list: cards that sit in a row on wide screens, with search, a team filter and per-person actions.

import type { Me, Person } from "@tidani/api";
import { Avatar, Badge, Button, SearchField, SelectField, cn } from "@tidani/ui";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState } from "react";

import { useApi } from "../client";
import { EditPersonForm, Problem } from "./people-forms";
import { InviteLinkPanel } from "./people-invite";
import { ROLE_LABEL, displayName, peopleKeys, type FlatTeam } from "./people-model";
import { panel } from "./section";

const ALL = "all";

export function PeopleList({ me, people, teamNames, teams, onNotice }: {
  me: Me;
  people: readonly Person[];
  /** Team names per email. */
  teamNames: ReadonlyMap<string, readonly string[]>;
  teams: readonly FlatTeam[];
  onNotice: (message: string) => void;
}) {
  const [search, setSearch] = useState("");
  const [team, setTeam] = useState(ALL);
  const [editing, setEditing] = useState<string | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const teamName = teams.find((t) => t.id === team)?.name;
  const shown = useMemo(() => {
    const needle = search.trim().toLowerCase();
    return people.filter((p) =>
      (needle === "" || p.email.toLowerCase().includes(needle) || (p.name ?? "").toLowerCase().includes(needle)) &&
      (teamName === undefined || (teamNames.get(p.email) ?? []).includes(teamName)));
  }, [people, search, teamName, teamNames]);

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_14rem] sm:items-end">
        <SearchField label="Search people" placeholder="Search by name or email" value={search} onValueChange={setSearch} />
        <SelectField
          label="Team"
          options={[{ value: ALL, label: "All teams" }, ...teams.map((t) => ({ value: t.id, label: t.name }))]}
          value={team}
          onValueChange={setTeam}
        />
      </div>
      <p role="status" className="text-sm text-muted">
        {shown.length === people.length ? `${String(people.length)} ${people.length === 1 ? "person" : "people"}` : `${String(shown.length)} of ${String(people.length)} shown`}
      </p>
      {shown.length === 0 ? (
        <p className="rounded-xl border border-dashed border-line p-6 text-center text-muted">Nobody matches. Try a different name or team.</p>
      ) : (
        <ul aria-label="People" className={cn(panel, "flex flex-col divide-y divide-line/70 overflow-hidden")}>
          {shown.map((p) => (
            <li key={p.email} className="min-w-0 px-4 py-3.5 transition-colors hover:bg-raised/40 md:px-5">
              <PersonRow
                me={me}
                person={p}
                teams={teamNames.get(p.email) ?? []}
                editing={editing === p.email}
                removing={removing === p.email}
                onEdit={() => { setEditing(p.email); setRemoving(null); }}
                onRemove={() => { setRemoving(p.email); setEditing(null); }}
                onClose={() => { setEditing(null); setRemoving(null); }}
                onNotice={onNotice}
              />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function PersonRow({ me, person, teams, editing, removing, onEdit, onRemove, onClose, onNotice }: {
  me: Me;
  person: Person;
  teams: readonly string[];
  editing: boolean;
  removing: boolean;
  onEdit: () => void;
  onRemove: () => void;
  onClose: () => void;
  onNotice: (message: string) => void;
}) {
  const api = useApi();
  const queries = useQueryClient();
  const you = person.email === me.email;
  const owner = you && me.is_owner;
  const pending = person.status === "pending";
  const done = (message: string | null) => { onClose(); if (message !== null) onNotice(message); };
  /** A fresh invite link, in component state only; closing the panel drops it. */
  const [link, setLink] = useState<{ url: string; expiresAt: string } | null>(null);
  const resend = useMutation({
    mutationFn: () => api.people.resendInvite(person.email),
    onSuccess: (l) => { setLink({ url: l.inviteUrl, expiresAt: l.expiresAt }); onNotice(`Invite email sent again to ${person.email}.`); },
  });
  const getLink = useMutation({
    mutationFn: () => api.people.inviteLink(person.email),
    onSuccess: (l) => { setLink({ url: l.inviteUrl, expiresAt: l.expiresAt }); },
  });
  const closeLink = () => { setLink(null); resend.reset(); getLink.reset(); };
  const remove = useMutation({
    mutationFn: () => api.people.remove(person.email),
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: peopleKeys.people });
      void queries.invalidateQueries({ queryKey: peopleKeys.removed });
      void queries.invalidateQueries({ queryKey: peopleKeys.tree });
      done(`${person.email} was removed. You can restore them for 30 days.`);
    },
  });

  const showActions = !you && !editing && !removing;
  return (
    <div className="flex min-w-0 flex-col gap-3">
      <div className="flex min-w-0 flex-col gap-3 md:flex-row md:items-center md:justify-between md:gap-4">
        <div className="flex min-w-0 items-center gap-3.5">
          <Avatar name={displayName(person)} className="size-10" />
          <div className="flex min-w-0 flex-col">
            <strong className="leading-snug break-words">{displayName(person)}{you ? " (you)" : ""}</strong>
            <span className="text-sm break-all text-muted">{person.email}</span>
            <span className="text-sm text-muted">{teams.length === 0 ? "No teams yet" : teams.join(", ")}</span>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2 max-md:ps-14 md:justify-end">
          <Badge className={cn("font-semibold", person.role === "admin" || owner ? "bg-accent/12 text-accent" : "bg-raised text-fg")}>{owner ? "Owner" : ROLE_LABEL[person.role]}</Badge>
          <Badge className="bg-transparent text-muted ring-1 ring-line ring-inset">Level {person.clearance}</Badge>
          {pending && (
            <span className="inline-flex items-center gap-1.5 rounded-full bg-warn/15 px-2.5 py-0.5 text-sm font-medium text-fg">
              <span aria-hidden="true" className="size-1.5 rounded-full bg-warn" />
              Invite pending
            </span>
          )}
          {showActions && (
            <span className="flex items-center gap-1 md:ms-2">
              <Button variant="ghost" className="px-3" aria-label={`Edit ${person.email}`} onClick={onEdit}>Edit</Button>
              <Button variant="ghost" className="px-3 hover:text-err" aria-label={`Remove ${person.email}`} onClick={onRemove}>Remove</Button>
            </span>
          )}
        </div>
      </div>
      {pending && (
        <div className="flex flex-col gap-2 rounded-lg bg-warn/10 px-4 py-3 text-sm md:ms-14">
          <p>{person.email} hasn't joined yet. Their invite link works for 30 days.</p>
          <div className="flex flex-wrap gap-2">
            <Button disabled={getLink.isPending} aria-label={`Copy invite link for ${person.email}`} onClick={() => { getLink.mutate(); }}>{getLink.isPending ? "Getting link…" : "Copy invite link"}</Button>
            <Button variant="ghost" disabled={resend.isPending} aria-label={`Resend email to ${person.email}`} onClick={() => { resend.mutate(); }}>{resend.isPending ? "Sending…" : "Resend email"}</Button>
          </div>
          <Problem error={resend.error ?? getLink.error} />
          {link !== null && <InviteLinkPanel who={person.email} url={link.url} expiresAt={link.expiresAt} onClose={closeLink} />}
        </div>
      )}
      {editing && <EditPersonForm me={me} person={person} onDone={done} />}
      {removing && (
        <div role="group" aria-label={`Remove ${person.email}`} className="flex flex-col gap-2 rounded-lg border border-err/40 bg-err/5 p-4 md:ms-14">
          <p>Remove {person.email}? They are signed out at once and can't use the workspace. You can restore them for 30 days; after that their account is deleted.</p>
          <Problem error={remove.error} />
          <div className="flex flex-wrap gap-2">
            <Button variant="danger" disabled={remove.isPending} onClick={() => { remove.mutate(); }}>{remove.isPending ? "Removing…" : "Remove person"}</Button>
            <Button variant="ghost" onClick={onClose}>Keep them</Button>
          </div>
        </div>
      )}
    </div>
  );
}
