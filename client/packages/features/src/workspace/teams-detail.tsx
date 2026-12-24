// One team: its people and its computers, with everything an admin can change.

import type { Me, Member, Person, Team, TeamRole } from "@tidani/api";
import { Badge, Button, Card, SelectField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState } from "react";

import { useApi } from "../client";
import { LoadFailed, Loading } from "../knowledge/states";
import { Problem } from "./people-forms";
import { TEAM_ROLE_LABEL, displayName, levelOptions, peopleKeys, teamRoleOptions } from "./people-model";
import { RenameTeamForm } from "./teams-forms";
import { TeamSharing } from "./teams-sharing";

const TEAM_DEFAULT = "default";

export function TeamDetail({ id, me, people, onGone, onNotice }: {
  id: string;
  me: Me;
  people: readonly Person[];
  onGone: () => void;
  onNotice: (message: string) => void;
}) {
  const api = useApi();
  const team = useQuery({ queryKey: peopleKeys.team(id), queryFn: () => api.teams.get(id) });
  if (team.isPending) return <Loading what="the team" rows={2} />;
  if (team.isError) return <LoadFailed what="The team" error={team.error} retry={() => { void team.refetch(); }} />;
  return <Loaded team={team.data} me={me} people={people} onGone={onGone} onNotice={onNotice} />;
}

function Loaded({ team, me, people, onGone, onNotice }: {
  team: Team;
  me: Me;
  people: readonly Person[];
  onGone: () => void;
  onNotice: (message: string) => void;
}) {
  const api = useApi();
  const queries = useQueryClient();
  const [renaming, setRenaming] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const saved = (next: Team) => {
    queries.setQueryData(peopleKeys.team(team.id), next);
    void queries.invalidateQueries({ queryKey: peopleKeys.tree });
  };
  const removeTeam = useMutation({
    mutationFn: () => api.teams.remove(team.id),
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: peopleKeys.tree });
      queries.removeQueries({ queryKey: peopleKeys.team(team.id) });
      onNotice(`Deleted ${team.name}.`);
      onGone();
    },
  });
  const removeMember = useMutation({
    mutationFn: (email: string) => api.teams.removeMember(team.id, email),
    onSuccess: (next, email) => { saved(next); onNotice(`Removed ${email} from ${team.name}.`); },
  });
  const removeComputer = useMutation({
    mutationFn: (name: string) => api.teams.removeComputer(team.id, name),
    onSuccess: (next, name) => { saved(next); onNotice(`Removed ${name} from ${team.name}.`); },
  });

  return (
    <Card>
      <div className="flex flex-col gap-1">
        <h3 className="text-lg font-bold break-words">{team.name}</h3>
        {team.description !== "" && <p className="text-muted">{team.description}</p>}
      </div>
      {renaming ? (
        <RenameTeamForm team={team} onDone={(message) => { setRenaming(false); if (message !== null) onNotice(message); }} />
      ) : deleting ? (
        <div role="group" aria-label={`Delete ${team.name}`} className="flex flex-col gap-2 rounded-lg bg-raised/50 p-3">
          <p>Delete {team.name}? Its sub-teams go with it. People stay in the workspace, but lose any access they had through the team.</p>
          <Problem error={removeTeam.error} />
          <div className="flex flex-wrap gap-2">
            <Button variant="danger" disabled={removeTeam.isPending} onClick={() => { removeTeam.mutate(); }}>{removeTeam.isPending ? "Deleting…" : "Delete team"}</Button>
            <Button variant="ghost" onClick={() => { setDeleting(false); }}>Keep it</Button>
          </div>
        </div>
      ) : (
        <div className="flex flex-wrap gap-2">
          <Button onClick={() => { setRenaming(true); }}>Rename</Button>
          <Button variant="ghost" aria-label={`Delete ${team.name}`} onClick={() => { setDeleting(true); }}>Delete</Button>
        </div>
      )}

      <section aria-label="People in this team" className="flex min-w-0 flex-col gap-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h4 className="font-bold">People ({team.members.length})</h4>
          {!adding && <Button onClick={() => { setAdding(true); }}>Add people</Button>}
        </div>
        {adding && <AddMember team={team} me={me} people={people} onSaved={saved} onDone={(message) => { setAdding(false); if (message !== null) onNotice(message); }} />}
        {team.members.length === 0 ? (
          <p className="text-muted">Nobody is in this team yet.</p>
        ) : (
          <ul className="flex flex-col divide-y divide-line">
            {team.members.map((m) => (
              <li key={m.email} className="flex min-w-0 flex-col gap-2 py-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="flex min-w-0 flex-col">
                    <strong className="break-words">{displayName(m)}</strong>
                    <span className="text-sm break-all text-muted">{m.email}</span>
                  </span>
                  <span className="flex flex-wrap gap-2"><Badge>{TEAM_ROLE_LABEL[m.role]}</Badge><Badge>Level {m.clearance}</Badge></span>
                </div>
                {editing === m.email ? (
                  <EditMember team={team} me={me} member={m} onSaved={saved} onDone={(message) => { setEditing(null); if (message !== null) onNotice(message); }} />
                ) : (
                  <div className="flex flex-wrap gap-2">
                    <Button aria-label={`Edit ${m.email} in ${team.name}`} onClick={() => { setEditing(m.email); }}>Edit</Button>
                    <Button variant="ghost" aria-label={`Remove ${m.email} from ${team.name}`} disabled={removeMember.isPending} onClick={() => { removeMember.mutate(m.email); }}>Remove</Button>
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
        <Problem error={removeMember.error} />
      </section>

      <section aria-label="Computers in this team" className="flex min-w-0 flex-col gap-2">
        <h4 className="font-bold">Computers ({team.nodes.length})</h4>
        {team.nodes.length === 0 ? (
          <p className="text-muted">No computers yet. Add one to let this team's people use it.</p>
        ) : (
          <ul className="flex flex-col divide-y divide-line">
            {team.nodes.map((n) => (
              <li key={n} className="flex flex-wrap items-center justify-between gap-2 py-2">
                <span className="min-w-0 break-all">{n}</span>
                <Button variant="ghost" aria-label={`Remove ${n} from ${team.name}`} disabled={removeComputer.isPending} onClick={() => { removeComputer.mutate(n); }}>Remove</Button>
              </li>
            ))}
          </ul>
        )}
        <Problem error={removeComputer.error} />
        <AddComputer team={team} onSaved={saved} onNotice={onNotice} />
      </section>

      <TeamSharing team={team} me={me} onNotice={onNotice} />
    </Card>
  );
}

function AddMember({ team, me, people, onSaved, onDone }: {
  team: Team;
  me: Me;
  people: readonly Person[];
  onSaved: (team: Team) => void;
  onDone: (message: string | null) => void;
}) {
  const api = useApi();
  const levels = useMemo(() => [{ value: TEAM_DEFAULT, label: "The team's own level" }, ...levelOptions(me)], [me]);
  const candidates = people.filter((p) => !team.members.some((m) => m.email === p.email));
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<TeamRole>("member");
  const [level, setLevel] = useState(TEAM_DEFAULT);
  const [problem, setProblem] = useState<string | undefined>();
  const add = useMutation({
    mutationFn: () => api.teams.addMember(team.id, email, role, level === TEAM_DEFAULT ? undefined : level),
    onSuccess: (next) => { onSaved(next); onDone(`Added ${email} to ${team.name}.`); },
  });
  if (candidates.length === 0) {
    return (
      <div className="flex flex-col gap-2 rounded-lg bg-raised/50 p-3">
        <p className="text-muted">Everyone in the workspace is already in this team. Invite someone first.</p>
        <div><Button variant="ghost" onClick={() => { onDone(null); }}>Close</Button></div>
      </div>
    );
  }
  return (
    <form
      aria-label={`Add people to ${team.name}`}
      noValidate
      onSubmit={(event) => { event.preventDefault(); if (email === "") setProblem("Choose who to add."); else { setProblem(undefined); add.mutate(); } }}
      className="flex min-w-0 flex-col gap-3 rounded-lg bg-raised/50 p-3"
    >
      <SelectField label="Person" placeholder="Choose someone" options={candidates.map((p) => ({ value: p.email, label: p.name === null ? p.email : `${p.name} (${p.email})` }))} value={email} onValueChange={setEmail} error={problem} />
      <div className="grid gap-3 sm:grid-cols-2">
        <SelectField label="Role in the team" hint="Members and leads may only ask; managers add and remove people." options={teamRoleOptions} value={role} onValueChange={(v) => { setRole(teamRoleOf(v)); }} />
        <SelectField label="Level in the team" options={levels} value={level} onValueChange={setLevel} />
      </div>
      <Problem error={add.error} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(null); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={add.isPending}>{add.isPending ? "Adding…" : "Add to team"}</Button>
      </div>
    </form>
  );
}

function teamRoleOf(value: string): TeamRole {
  return value === "lead" || value === "manager" || value === "admin" ? value : "member";
}

function EditMember({ team, me, member, onSaved, onDone }: {
  team: Team;
  me: Me;
  member: Member;
  onSaved: (team: Team) => void;
  onDone: (message: string | null) => void;
}) {
  const api = useApi();
  const levels = useMemo(() => levelOptions(me, member.clearance), [me, member.clearance]);
  const [role, setRole] = useState<TeamRole>(member.role);
  const [level, setLevel] = useState(member.clearance);
  const save = useMutation({
    mutationFn: () => api.teams.updateMember(team.id, member.email, { clearance: level, ...(role === member.role ? {} : { role }) }),
    onSuccess: (next) => { onSaved(next); onDone(`Saved ${member.email} in ${team.name}.`); },
  });
  return (
    <form
      aria-label={`Change ${member.email} in ${team.name}`}
      onSubmit={(event) => { event.preventDefault(); save.mutate(); }}
      className="flex min-w-0 flex-col gap-3 rounded-lg bg-raised/50 p-3"
    >
      <div className="grid gap-3 sm:grid-cols-2">
        <SelectField label="Role in the team" options={teamRoleOptions} value={role} onValueChange={(v) => { setRole(teamRoleOf(v)); }} />
        <SelectField label="Level in the team" options={levels} value={level} onValueChange={setLevel} />
      </div>
      <Problem error={save.error} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(null); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={save.isPending}>{save.isPending ? "Saving…" : "Save changes"}</Button>
      </div>
    </form>
  );
}

function AddComputer({ team, onSaved, onNotice }: { team: Team; onSaved: (team: Team) => void; onNotice: (message: string) => void }) {
  const api = useApi();
  const computers = useQuery({ queryKey: peopleKeys.computers, queryFn: () => api.knowledge.nodes() });
  const [name, setName] = useState("");
  const add = useMutation({
    mutationFn: () => api.teams.addComputer(team.id, name),
    onSuccess: (next) => { onSaved(next); onNotice(`Added ${name} to ${team.name}.`); setName(""); },
  });
  const free = (computers.data ?? []).filter((c) => !team.nodes.includes(c.name));
  if (computers.isError) return <LoadFailed what="The computers" error={computers.error} retry={() => { void computers.refetch(); }} />;
  if (computers.isSuccess && free.length === 0) return <p className="text-sm text-muted">Every computer in the workspace is already in this team.</p>;
  return (
    <form
      aria-label={`Add a computer to ${team.name}`}
      onSubmit={(event) => { event.preventDefault(); if (name !== "") add.mutate(); }}
      className="flex min-w-0 flex-col gap-2"
    >
      <SelectField label="Add a computer" placeholder="Choose a computer" options={free.map((c) => ({ value: c.name, label: c.name }))} value={name} onValueChange={setName} />
      <Problem error={add.error} />
      <div><Button type="submit" disabled={add.isPending || name === ""}>{add.isPending ? "Adding…" : "Add computer"}</Button></div>
    </form>
  );
}
