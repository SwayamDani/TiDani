// Making and renaming a team.

import type { Team } from "@tidani/api";
import { Button, SelectField, TextAreaField, TextField } from "@tidani/ui";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState, type SubmitEvent } from "react";

import { useApi } from "../client";
import { Problem } from "./people-forms";
import { peopleKeys, type FlatTeam } from "./people-model";

const TOP = "top";

export function NewTeamForm({ teams, parent, onDone }: {
  teams: readonly FlatTeam[];
  /** Preselected parent. */
  parent: string | null;
  onDone: (created: Team | null) => void;
}) {
  const api = useApi();
  const queries = useQueryClient();
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [under, setUnder] = useState(parent ?? TOP);
  const [problem, setProblem] = useState<string | undefined>();
  const create = useMutation({
    mutationFn: () => api.teams.create(name.trim(), description.trim(), under === TOP ? null : under),
    onSuccess: (team) => {
      void queries.invalidateQueries({ queryKey: peopleKeys.tree });
      onDone(team);
    },
  });
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (name.trim() === "") { setProblem("Give the team a name."); return; }
    setProblem(undefined);
    create.mutate();
  };
  return (
    <form onSubmit={submit} noValidate aria-label="New team" className="flex min-w-0 flex-col gap-3 rounded-xl border border-line/70 bg-surface p-5 shadow-raised">
      <h3 className="text-lg font-bold">New team</h3>
      <TextField label="Team name" value={name} onChange={(e) => { setName(e.target.value); }} error={problem} />
      <TextAreaField label="What the team works on" hint="Questions are routed to teams by this." value={description} onChange={(e) => { setDescription(e.target.value); }} />
      <SelectField
        label="Inside"
        hint="Fixed once the team exists."
        options={[{ value: TOP, label: "Nothing (top level)" }, ...teams.map((t) => ({ value: t.id, label: `${"– ".repeat(t.depth)}${t.name}` }))]}
        value={under}
        onValueChange={setUnder}
      />
      <Problem error={create.error} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(null); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={create.isPending}>{create.isPending ? "Creating…" : "Create team"}</Button>
      </div>
    </form>
  );
}

export function RenameTeamForm({ team, onDone }: { team: Team; onDone: (message: string | null) => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const [name, setName] = useState(team.name);
  const [description, setDescription] = useState(team.description);
  const [problem, setProblem] = useState<string | undefined>();
  const save = useMutation({
    mutationFn: () => api.teams.update(team.id, {
      ...(name.trim() === team.name ? {} : { name: name.trim() }),
      ...(description.trim() === team.description ? {} : { description: description.trim() }),
    }),
    onSuccess: (saved) => {
      queries.setQueryData(peopleKeys.team(team.id), saved);
      void queries.invalidateQueries({ queryKey: peopleKeys.tree });
      onDone(`Saved ${saved.name}.`);
    },
  });
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (name.trim() === "") { setProblem("A team needs a name."); return; }
    setProblem(undefined);
    save.mutate();
  };
  return (
    <form onSubmit={submit} noValidate aria-label={`Rename ${team.name}`} className="flex min-w-0 flex-col gap-3 rounded-lg bg-raised/50 p-4">
      <TextField label="Team name" value={name} onChange={(e) => { setName(e.target.value); }} error={problem} />
      <TextAreaField label="What the team works on" value={description} onChange={(e) => { setDescription(e.target.value); }} />
      <Problem error={save.error} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(null); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={save.isPending}>{save.isPending ? "Saving…" : "Save team"}</Button>
      </div>
    </form>
  );
}
