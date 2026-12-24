// Collaborations: a team shares its computers with another team, up to a highest level.
// The cloud lets only an admin of the sharing team do this (403 otherwise), refuses sharing with
// itself (422) or with a missing team (404). Sharing again at a new level replaces the old one.

import type { Me, Sharing, Team, TeamNode } from "@tidani/api";
import { Badge, Button, SelectField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo, useState } from "react";

import { useApi } from "../client";
import { LoadFailed, Loading } from "../knowledge/states";
import { Problem } from "./people-forms";
import { findTeam, flatten, levelOptions, peopleKeys } from "./people-model";

function sharedWithYou(tree: readonly TeamNode[], id: string): { id: string; name: string; max: string }[] {
  const out: { id: string; name: string; max: string }[] = [];
  const walk = (nodes: readonly TeamNode[]) => {
    for (const t of nodes) {
      for (const c of t.collaborates_with) if (c.team_id === id) out.push({ id: t.id, name: t.name, max: c.max_clearance });
      walk(t.children);
    }
  };
  walk(tree);
  return out;
}

export function TeamSharing({ team, me, onNotice }: { team: Team; me: Me; onNotice: (message: string) => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const tree = useQuery({ queryKey: peopleKeys.tree, queryFn: () => api.teams.tree() });
  const [changing, setChanging] = useState<string | null>(null);
  const [stopping, setStopping] = useState<string | null>(null);
  const done = () => { void queries.invalidateQueries({ queryKey: peopleKeys.tree }); };
  const unshare = useMutation({
    mutationFn: (other: Sharing) => api.teams.unshare(team.id, other.team_id),
    onSuccess: (_none, other) => { done(); setStopping(null); onNotice(`${team.name} no longer shares with ${other.name}.`); },
  });

  let body;
  if (tree.isPending) body = <Loading what="sharing" rows={1} />;
  else if (tree.isError) body = <LoadFailed what="Sharing" error={tree.error} retry={() => { void tree.refetch(); }} />;
  else {
    const node = findTeam(tree.data, team.id);
    const sharing = node?.collaborates_with ?? [];
    const by = sharedWithYou(tree.data, team.id);
    body = (
      <>
        <p className="text-sm text-muted">Sharing lets people in another team ask questions that use this team's computers, up to the level you choose. Only an admin of {team.name} can change it.</p>
        {sharing.length === 0 ? (
          <p className="text-muted">{team.name} does not share its computers with any team yet.</p>
        ) : (
          <ul className="flex flex-col divide-y divide-line">
            {sharing.map((s) => (
              <li key={s.team_id} className="flex min-w-0 flex-col gap-2 py-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <strong className="min-w-0 break-words">{s.name}</strong>
                  <Badge>Up to level {s.max_clearance}</Badge>
                </div>
                <p className="text-sm text-muted">People in {s.name} can ask questions that use {team.name}'s computers, up to level {s.max_clearance}.</p>
                {changing === s.team_id ? (
                  <ChangeLevel team={team} me={me} sharing={s} onDone={(message) => { setChanging(null); if (message !== null) { done(); onNotice(message); } }} />
                ) : stopping === s.team_id ? (
                  <div role="group" aria-label={`Stop sharing with ${s.name}`} className="flex flex-col gap-2 rounded-lg bg-raised/50 p-3">
                    <p>Stop sharing {team.name}'s computers with {s.name}? Their people can no longer use them through this team.</p>
                    <Problem error={unshare.error} />
                    <div className="flex flex-wrap gap-2">
                      <Button variant="danger" disabled={unshare.isPending} onClick={() => { unshare.mutate(s); }}>{unshare.isPending ? "Stopping…" : "Stop sharing"}</Button>
                      <Button variant="ghost" onClick={() => { setStopping(null); unshare.reset(); }}>Keep sharing</Button>
                    </div>
                  </div>
                ) : (
                  <div className="flex flex-wrap gap-2">
                    <Button aria-label={`Change level for ${s.name}`} onClick={() => { setChanging(s.team_id); }}>Change level</Button>
                    <Button variant="ghost" aria-label={`Stop sharing with ${s.name}`} onClick={() => { setStopping(s.team_id); }}>Stop sharing</Button>
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
        <ShareForm team={team} me={me} tree={tree.data} sharing={sharing} onDone={(message) => { done(); onNotice(message); }} />
        {by.length > 0 && (
          <div className="flex flex-col gap-1">
            <h5 className="font-bold">Shared with you by</h5>
            <ul className="flex flex-col gap-1">
              {by.map((b) => (
                <li key={b.id} className="flex flex-wrap items-center justify-between gap-2">
                  <span className="min-w-0 break-words">{b.name}</span>
                  <Badge>Up to level {b.max}</Badge>
                </li>
              ))}
            </ul>
            <p className="text-sm text-muted">Only their admins can change this.</p>
          </div>
        )}
      </>
    );
  }
  return (
    <section aria-label="Sharing" className="flex min-w-0 flex-col gap-2">
      <h4 className="font-bold">Sharing</h4>
      {body}
    </section>
  );
}

function ChangeLevel({ team, me, sharing, onDone }: { team: Team; me: Me; sharing: Sharing; onDone: (message: string | null) => void }) {
  const api = useApi();
  const levels = useMemo(() => levelOptions(me, sharing.max_clearance), [me, sharing.max_clearance]);
  const [level, setLevel] = useState(sharing.max_clearance);
  const save = useMutation({
    mutationFn: () => api.teams.share(team.id, sharing.team_id, level),
    onSuccess: () => { onDone(`${team.name} now shares with ${sharing.name} up to level ${level}.`); },
  });
  return (
    <form aria-label={`Change level for ${sharing.name}`} onSubmit={(event) => { event.preventDefault(); save.mutate(); }} className="flex min-w-0 flex-col gap-3 rounded-lg bg-raised/50 p-3">
      <SelectField label="Highest level they reach" options={levels} value={level} onValueChange={setLevel} />
      <Problem error={save.error} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(null); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={save.isPending}>{save.isPending ? "Saving…" : "Save level"}</Button>
      </div>
    </form>
  );
}

function ShareForm({ team, me, tree, sharing, onDone }: {
  team: Team;
  me: Me;
  tree: readonly TeamNode[];
  sharing: readonly Sharing[];
  onDone: (message: string) => void;
}) {
  const api = useApi();
  const levels = useMemo(() => levelOptions(me), [me]);
  const options = flatten(tree)
    .filter((t) => t.id !== team.id && !sharing.some((s) => s.team_id === t.id))
    .map((t) => ({ value: t.id, label: t.name }));
  const [other, setOther] = useState("");
  const [level, setLevel] = useState(levels[0]?.value ?? "A");
  const [problem, setProblem] = useState<string | undefined>();
  const share = useMutation({
    mutationFn: () => api.teams.share(team.id, other, level),
    onSuccess: () => {
      const name = options.find((o) => o.value === other)?.label ?? "that team";
      setOther("");
      onDone(`${team.name} now shares with ${name} up to level ${level}.`);
    },
  });
  if (options.length === 0) return <p className="text-sm text-muted">There is no other team to share with.</p>;
  return (
    <form
      aria-label={`Share ${team.name} with another team`}
      noValidate
      onSubmit={(event) => { event.preventDefault(); if (other === "") setProblem("Choose a team to share with."); else { setProblem(undefined); share.mutate(); } }}
      className="flex min-w-0 flex-col gap-3 rounded-lg bg-raised/50 p-3"
    >
      <h5 className="font-bold">Share with another team</h5>
      <div className="grid gap-3 sm:grid-cols-2">
        <SelectField label="Team to share with" placeholder="Choose a team" options={options} value={other} onValueChange={setOther} error={problem} />
        <SelectField label="Highest level they reach" hint="Up to your own level." options={levels} value={level} onValueChange={setLevel} />
      </div>
      <Problem error={share.error} />
      <div><Button type="submit" variant="primary" disabled={share.isPending}>{share.isPending ? "Sharing…" : "Share"}</Button></div>
    </form>
  );
}
