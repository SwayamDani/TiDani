// Workspace, People and teams: who is in the workspace and what they may reach. Admins only.
// The cloud enforces the limits and says why in words: a level above your own is refused (403),
// the owner can't be removed, and you may only remove people below you.

import { Button, EmptyState } from "@tidani/ui";
import { useQuery } from "@tanstack/react-query";
import { useMemo, useState } from "react";

import { isAdmin, useMe } from "../account";
import { useApi } from "../client";
import { LoadFailed, Loading } from "../knowledge/states";
import { usePeopleUsage } from "./billing-status";
import { InviteForm, RemovedPeople } from "./people-forms";
import { findTeam, flatten, peopleKeys, teamsByEmail } from "./people-model";
import { PeopleList } from "./people-table";
import { TeamDetail } from "./teams-detail";
import { NewTeamForm } from "./teams-forms";
import { SectionHeader } from "./section";
import { TeamsTree } from "./teams-tree";

export function PeoplePage() {
  const me = useMe();
  if (!isAdmin(me)) {
    return (
      <EmptyState title="People and teams are for admins">Ask an admin of your workspace to add you to a team or change your level.</EmptyState>
    );
  }
  return <Admin />;
}

function Admin() {
  const api = useApi();
  const me = useMe();
  const people = useQuery({ queryKey: peopleKeys.people, queryFn: () => api.people.list() });
  const tree = useQuery({ queryKey: peopleKeys.tree, queryFn: () => api.teams.tree() });
  const [inviting, setInviting] = useState(false);
  const [creating, setCreating] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const used = usePeopleUsage();
  const treeData = tree.data;
  const flat = useMemo(() => (treeData === undefined ? [] : flatten(treeData)), [treeData]);
  const names = useMemo(() => (treeData === undefined ? new Map<string, string[]>() : teamsByEmail(treeData)), [treeData]);
  const chosen = selected !== null && treeData !== undefined && findTeam(treeData, selected) !== undefined ? selected : null;
  const list = people.data ?? [];

  return (
    <div className="grid min-w-0 gap-8 xl:grid-cols-[minmax(0,1fr)_23rem] xl:items-start">
      <section aria-label="People" className="flex min-w-0 flex-col gap-5">
        <SectionHeader
          title={`People${people.isSuccess ? ` · ${String(list.length)}` : ""}`}
          description="Who is in your workspace and what they may reach."
          actions={!inviting && (
            <>
              {used !== "" && <span className="rounded-full bg-raised px-3 py-1 text-sm text-muted">{used} used</span>}
              <Button variant="primary" onClick={() => { setInviting(true); }}>Invite someone</Button>
            </>
          )}
        />
        <p role="status" className="text-sm text-muted empty:hidden">{notice}</p>
        {inviting && <InviteForm me={me} onDone={(message) => { setInviting(false); if (message !== null) setNotice(message); }} />}
        {people.isPending ? (
          <Loading what="your people" />
        ) : people.isError ? (
          <LoadFailed what="Your people" error={people.error} retry={() => { void people.refetch(); }} />
        ) : list.length <= 1 && !inviting ? (
          <EmptyState
            title="No teammates yet"
            action={<Button variant="primary" onClick={() => { setInviting(true); }}>Invite someone</Button>}
          >
            You are the only one here. Invite someone by email and they can join.
          </EmptyState>
        ) : (
          <PeopleList me={me} people={list} teamNames={names} teams={flat} onNotice={setNotice} />
        )}
        <RemovedPeople onDone={setNotice} />
      </section>

      <aside aria-label="Teams" className="flex min-w-0 flex-col gap-4">
        {tree.isPending ? (
          <Loading what="your teams" rows={2} />
        ) : tree.isError ? (
          <LoadFailed what="Your teams" error={tree.error} retry={() => { void tree.refetch(); }} />
        ) : (
          <>
            <TeamsTree tree={tree.data} selected={chosen} total={flat.length} onSelect={(id) => { setSelected(id); setCreating(false); }} onNew={() => { setCreating(true); }} />
            {creating && (
              <NewTeamForm
                teams={flat}
                parent={chosen}
                onDone={(team) => {
                  setCreating(false);
                  if (team !== null) { setSelected(team.id); setNotice(`Created ${team.name}.`); }
                }}
              />
            )}
            {chosen !== null && !creating && (
              <TeamDetail key={chosen} id={chosen} me={me} people={list} onGone={() => { setSelected(null); }} onNotice={setNotice} />
            )}
          </>
        )}
      </aside>
    </div>
  );
}
