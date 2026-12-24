// Knowledge, Access rules: who may read which files on a computer, set by path and level.
// Admins only. Every change names the version of the rules on screen; if someone else changed
// them first, the cloud refuses (409) and sends the current rules, which replace the list here.
// Every change lands in the history.

import { clearanceLevels, clearanceScore, isUnmatched, staleRules, type Rule, type RuleChange, type Rules } from "@tidani/api";
import { Button, EmptyState, SearchField, SelectField, TextField, cn } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, FileText, Folder, Laptop, Search } from "lucide-react";
import { useId, useMemo, useState, type SubmitEvent } from "react";

import { isAdmin, useMe } from "../account";
import { useApi } from "../client";
import { knowledgeKeys } from "./computers";
import { LevelPill, LoadFailed, Loading, SectionHead, errorMessage, knowledgeFrame, panel, when } from "./states";

const keys = {
  rules: (name: string) => ["knowledge", "nodes", name, "rules"] as const,
  history: (name: string) => ["knowledge", "nodes", name, "history"] as const,
};

type Kind = "file" | "prefix";

const STALE_NOTICE = "Someone else changed these rules just now. Here are the current ones; your change wasn't saved — look it over and try again.";

/** How often to look again while the computer is still putting changes into effect. */
const APPLY_POLL_MS = 2000;

/** Whether the computer has yet to put the latest rules into effect (nothing to apply before the first rule). */
function isPending(rules: Rules | undefined): boolean {
  if (rules === undefined) return false;
  return rules.version > 0 && (rules.applied.version === null || rules.applied.version < rules.version);
}
const isRetagging = (rules: Rules | undefined): boolean => rules?.applied.retag?.in_progress === true;

const kindLabel = (kind: string): string => (kind === "prefix" ? "This folder and everything in it" : "This file");
const lines = (rule: Pick<Rule, "line_start" | "line_end">): string =>
  rule.line_start === 0 ? "Whole file" : `Lines ${String(rule.line_start)}–${String(rule.line_end)}`;
/** A path, in one piece so it reads and copies whole. */
function PathText({ path }: { path: string }) {
  return <strong className="min-w-0 font-mono text-sm break-all">{path}</strong>;
}

const ruleKey = (r: Pick<Rule, "path" | "line_start" | "line_end">) => `${r.path}|${String(r.line_start)}|${String(r.line_end)}`;

export function RulesPage() {
  const me = useMe();
  return (
    <div className={knowledgeFrame}>
      <SectionHead title="Access rules" description="Choose who may read a file, a folder, or part of a file. Anything without a rule follows the computer's own setting." />
      {isAdmin(me) ? (
        <Computers />
      ) : (
        <EmptyState title="Access rules are for admins">
          Ask an admin of your workspace if a file should be more or less private.
        </EmptyState>
      )}
    </div>
  );
}

function Computers() {
  const api = useApi();
  const nodes = useQuery({ queryKey: knowledgeKeys.nodes, queryFn: () => api.knowledge.nodes() });
  const [picked, setPicked] = useState<string | null>(null);
  if (nodes.isPending) return <Loading what="your computers" />;
  if (nodes.isError) return <LoadFailed what="Your computers" error={nodes.error} retry={() => { void nodes.refetch(); }} />;
  if (nodes.data.length === 0) {
    return <EmptyState title="No computers yet">Rules apply to a computer's files. Set one up first, then come back.</EmptyState>;
  }
  // With one computer there is nothing to choose between.
  const shown = picked ?? (nodes.data.length === 1 ? (nodes.data[0]?.name ?? null) : null);
  return (
    <div className="flex min-w-0 flex-col gap-5">
      <ul aria-label="Computers" className="flex flex-wrap gap-2">
        {nodes.data.map((c) => (
          <li key={c.name} className="max-w-full">
            <button
              type="button"
              aria-pressed={c.name === shown}
              onClick={() => { setPicked(c.name); }}
              className={cn(
                "flex min-h-11 max-w-full cursor-pointer items-center gap-2.5 rounded-full border px-4 text-sm font-medium shadow-raised transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent",
                c.name === shown
                  ? "border-accent bg-[color-mix(in_srgb,var(--color-accent)_9%,var(--color-surface))] ring-1 ring-accent"
                  : "border-line/70 bg-surface hover:bg-raised",
              )}
            >
              <Laptop aria-hidden="true" className="size-4 shrink-0 text-accent" />
              <span className="truncate">{c.name}</span>
              <span className="flex items-center gap-1.5 text-muted">
                <span aria-hidden="true" className={cn("size-2 rounded-full", c.status === "online" ? "bg-ok" : "bg-muted")} />
                {c.status === "online" ? "Online" : "Offline"}
              </span>
            </button>
          </li>
        ))}
      </ul>
      {shown === null ? (
        <p className="rounded-lg border border-dashed border-line bg-surface/50 p-8 text-center text-muted">Pick a computer to see its rules.</p>
      ) : (
        <RuleList key={shown} computer={shown} />
      )}
    </div>
  );
}

function RuleList({ computer }: { computer: string }) {
  const api = useApi();
  const rules = useQuery({
    queryKey: keys.rules(computer),
    queryFn: () => api.knowledge.classifications(computer),
    // Look again only while the computer is catching up; stop once it has.
    refetchInterval: (query) => (isPending(query.state.data) || isRetagging(query.state.data) ? APPLY_POLL_MS : false),
  });
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const [search, setSearch] = useState("");
  const [only, setOnly] = useState<string | null>(null);
  const queries = useQueryClient();
  // Someone else got there first: show what is there now, close everything half-done.
  const onStale = (current: Rules) => {
    queries.setQueryData(keys.rules(computer), current);
    void queries.invalidateQueries({ queryKey: keys.history(computer) });
    setAdding(false);
    setEditing(null);
    setRemoving(null);
    setNotice(STALE_NOTICE);
  };

  const entries = rules.data?.entries ?? [];
  const present = [...new Set(entries.map((e) => e.level))].sort((x, y) => clearanceScore(x) - clearanceScore(y));
  const needle = search.trim().toLowerCase();
  const shown = entries.filter((e) => (only === null || e.level === only) && (needle === "" || e.path.toLowerCase().includes(needle)));

  return (
    <section aria-labelledby={`rules-${computer}`} className="flex min-w-0 flex-col gap-4">
      <SectionHead
        id={`rules-${computer}`}
        title={`Rules on ${computer}`}
        description="The most specific rule wins. Everything else follows the computer."
        actions={!adding && rules.isSuccess && (
          <Button variant="primary" onClick={() => { setAdding(true); setEditing(null); setRemoving(null); }}>Add a rule</Button>
        )}
      />
      <p role="status" className="text-sm text-muted empty:hidden">{notice}</p>
      {rules.isSuccess && <Applying computer={computer} rules={rules.data} />}
      {adding && rules.isSuccess && (
        <RuleForm
          computer={computer}
          existing={rules.data.entries}
          version={rules.data.version}
          onStale={onStale}
          onDone={(done) => { setAdding(false); if (done) setNotice("Rule saved."); }}
        />
      )}
      {rules.isPending ? (
        <Loading what="the rules" rows={2} />
      ) : rules.isError ? (
        <LoadFailed what="The rules" error={rules.error} retry={() => { void rules.refetch(); }} />
      ) : rules.data.entries.length === 0 ? (
        !adding && (
          <div className={panel}>
            <EmptyState title="No rules on this computer">
              Everyone with access to the computer can read all of its files. Add a rule to keep a file or folder to people at a higher level.
            </EmptyState>
          </div>
        )
      ) : (
        <div className={panel}>
          <div className="flex flex-col gap-3 border-b border-line/70 bg-raised/40 p-3 md:flex-row md:items-center">
            <SearchField label="Filter rules by path" placeholder="Filter by path" value={search} onValueChange={setSearch} className="md:max-w-sm md:grow" />
            {present.length > 1 && (
              <div role="group" aria-label="Filter by level" className="flex flex-wrap items-center gap-1.5">
                {[null, ...present].map((l) => (
                  <button
                    key={l ?? "all"}
                    type="button"
                    aria-pressed={only === l}
                    aria-label={l === null ? "All levels" : `Only level ${l}`}
                    onClick={() => { setOnly(l); }}
                    className={cn(
                      "min-h-11 min-w-11 cursor-pointer rounded-full border px-3.5 text-sm font-medium transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent",
                      only === l ? "border-accent bg-accent text-on-accent" : "border-line bg-surface text-fg hover:bg-raised",
                    )}
                  >
                    {l === null ? "All levels" : l}
                  </button>
                ))}
              </div>
            )}
            <span aria-live="polite" className="text-sm text-muted md:ml-auto">{shown.length} of {entries.length} {entries.length === 1 ? "rule" : "rules"}</span>
          </div>
          {shown.length === 0 && (
            <p className="flex items-center justify-center gap-2 p-8 text-muted"><Search aria-hidden="true" className="size-4" />No rules match.</p>
          )}
          <ul className="flex flex-col divide-y divide-line/70">
            {shown.map((rule) => {
              const key = ruleKey(rule);
              return (
                <li key={key} className={cn("px-4 py-3.5 md:px-5", editing === key ? "bg-raised/40" : "hover:bg-raised/40")}>
                  {editing === key ? (
                    <RuleForm
                      computer={computer}
                      existing={rules.data.entries}
                      rule={rule}
                      version={rules.data.version}
                      onStale={onStale}
                      onDone={(done) => { setEditing(null); if (done) setNotice("Rule saved."); }}
                    />
                  ) : (
                    <RuleRow
                      computer={computer}
                      rule={rule}
                      version={rules.data.version}
                      onStale={onStale}
                      unmatched={isUnmatched(rule, rules.data.unmatched)}
                      confirming={removing === key}
                      onEdit={() => { setEditing(key); setAdding(false); setRemoving(null); }}
                      onAskRemove={() => { setRemoving(key); setEditing(null); }}
                      onCancelRemove={() => { setRemoving(null); }}
                      onRemoved={() => { setRemoving(null); setNotice("Rule removed."); }}
                    />
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      )}
      <History computer={computer} />
    </section>
  );
}

/** Whether the computer has put the latest rules into effect, with a way to hurry it along. */
function Applying({ computer, rules }: { computer: string; rules: Rules }) {
  const api = useApi();
  const nodes = useQuery({ queryKey: knowledgeKeys.nodes, queryFn: () => api.knowledge.nodes() });
  const apply = useMutation({ mutationFn: () => api.knowledge.applyClassifications(computer) });
  const offline = nodes.data?.find((n) => n.name === computer)?.status === "offline";
  const retag = rules.applied.retag;
  const working = retag?.in_progress === true;
  const percent = retag !== null && retag.total > 0 ? Math.min(100, Math.max(0, Math.round((retag.done / retag.total) * 100))) : null;

  return (
    <>
      {working && (
        <div role="status" className="flex flex-col gap-1 text-sm">
          <span>{percent === null ? "Applying your changes…" : `Applying your changes: ${String(percent)}%`}</span>
          {percent !== null && <progress aria-label="Applying your changes" max={100} value={percent} className="w-full" />}
        </div>
      )}
      {retag?.failed === true && (
        <p role="alert" className="text-sm text-err">Applying your changes ran into a problem on this computer. It will try again.</p>
      )}
      {!working && isPending(rules) && (
        <div role="note" className="flex flex-col gap-3 rounded-lg border border-warn/50 bg-[color-mix(in_srgb,var(--color-warn)_9%,var(--color-surface))] px-4 py-3 text-sm text-fg">
          <p>
            {offline
              ? `Your latest change isn't in effect on ${computer} yet. ${computer} is offline, so it applies when it is back online.`
              : `Your latest change isn't in effect on ${computer} yet. It applies on its own within moments; if the computer is offline it applies when it is back online. To do it now, press the button.`}
          </p>
          <div>
            <Button disabled={apply.isPending} onClick={() => { apply.mutate(); }}>Apply now</Button>
          </div>
        </div>
      )}
      {!working && isPending(rules) && apply.isSuccess && (
        <p role="status" className="text-sm text-muted">
          {apply.data.pushed ? "Sent. This can take a minute." : `${computer} is offline. The change applies as soon as it reconnects.`}
        </p>
      )}
      {apply.isError && <p role="alert" className="text-sm text-err">{errorMessage(apply.error)}</p>}
    </>
  );
}

function RuleRow(props: {
  computer: string;
  rule: Rule;
  /** The version of the rules on screen: the save is refused if they have changed since. */
  version: number;
  onStale: (current: Rules) => void;
  unmatched: boolean;
  confirming: boolean;
  onEdit: () => void;
  onAskRemove: () => void;
  onCancelRemove: () => void;
  onRemoved: () => void;
}) {
  const { rule, computer } = props;
  const api = useApi();
  const queries = useQueryClient();
  const remove = useMutation({
    mutationFn: () =>
      api.knowledge.setClassification(computer, {
        path: rule.path,
        path_kind: rule.path_kind === "prefix" ? "prefix" : "file",
        line_start: rule.line_start,
        line_end: rule.line_end,
        level: null,
        expected_version: props.version,
      }),
    onSuccess: (rules) => {
      queries.setQueryData(keys.rules(computer), rules);
      void queries.invalidateQueries({ queryKey: keys.history(computer) });
      props.onRemoved();
    },
    onError: (error) => {
      const current = staleRules(error);
      if (current !== null) props.onStale(current);
    },
  });
  const by = rule.updated_by === "" ? "" : `Set by ${rule.updated_by}${rule.updated_at === null ? "" : ` on ${when(rule.updated_at)}`}`;

  const Icon = rule.path_kind === "prefix" ? Folder : FileText;

  return (
    <div className="flex min-w-0 flex-col gap-3">
      <div className="flex min-w-0 items-start gap-3">
        <span aria-hidden="true" className="mt-0.5 grid size-9 shrink-0 place-items-center rounded-md bg-raised text-accent"><Icon className="size-5" /></span>
        <div className="flex min-w-0 grow flex-col gap-1">
          <div className="flex flex-wrap items-start justify-between gap-x-3 gap-y-1.5">
            <PathText path={rule.path} />
            <LevelPill level={rule.level} />
          </div>
          <p className="text-sm text-muted">{kindLabel(rule.path_kind)} · {lines(rule)}</p>
          {by !== "" && <p className="text-sm text-muted">{by}</p>}
        </div>
      </div>
      {props.unmatched && (
        <p className="flex items-start gap-2 rounded-md border border-warn/50 bg-[color-mix(in_srgb,var(--color-warn)_9%,var(--color-surface))] px-3 py-2 text-sm">
          <AlertTriangle aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-warn" />
          No file on this computer matches this path, so the rule protects nothing. The file is still readable by everyone.
        </p>
      )}
      {props.confirming ? (
        <div role="group" aria-label={`Remove the rule for ${rule.path}`} className="flex flex-col gap-3 rounded-md border border-err/40 bg-[color-mix(in_srgb,var(--color-err)_6%,var(--color-surface))] p-3">
          <p>Remove this rule? Anyone with access to the computer will be able to read {rule.path_kind === "prefix" ? "everything in this folder" : rule.line_start === 0 ? "this file" : "these lines"}.</p>
          {remove.isError && <p role="alert" className="text-sm text-err">{errorMessage(remove.error)}</p>}
          <div className="flex flex-wrap gap-2">
            <Button variant="danger" disabled={remove.isPending} onClick={() => { remove.mutate(); }}>{remove.isPending ? "Removing…" : "Remove rule"}</Button>
            <Button variant="ghost" onClick={props.onCancelRemove}>Keep it</Button>
          </div>
        </div>
      ) : (
        <div className="flex flex-wrap gap-2 pl-12">
          <Button onClick={props.onEdit} aria-label={`Change level of ${rule.path}`}>Change level</Button>
          <Button variant="ghost" onClick={props.onAskRemove} aria-label={`Remove the rule for ${rule.path}`}>Remove</Button>
        </div>
      )}
    </div>
  );
}

/** Adds a rule, or (with `rule`) changes the level of one. A rule's path and lines are its identity. */
function RuleForm({ computer, existing, rule, version, onStale, onDone }: {
  computer: string;
  existing: readonly Rule[];
  rule?: Rule;
  version: number;
  onStale: (current: Rules) => void;
  onDone: (saved: boolean) => void;
}) {
  const api = useApi();
  const me = useMe();
  const queries = useQueryClient();
  const kindName = useId();
  // The cloud refuses a level above your own.
  const levels = useMemo(() => {
    const tiers = clearanceLevels(me.clearance).filter((l) => l.length === 1);
    const have = rule?.level;
    return have !== undefined && !tiers.includes(have) ? [...tiers, have].sort((a, b) => clearanceScore(a) - clearanceScore(b)) : tiers;
  }, [me.clearance, rule?.level]);
  const [path, setPath] = useState(rule?.path ?? "");
  const [kind, setKind] = useState<Kind>(rule?.path_kind === "prefix" ? "prefix" : "file");
  const [level, setLevel] = useState(rule?.level ?? levels.find((l) => l !== "A") ?? "A");
  const [from, setFrom] = useState(rule !== undefined && rule.line_start > 0 ? String(rule.line_start) : "");
  const [to, setTo] = useState(rule !== undefined && rule.line_end > 0 ? String(rule.line_end) : "");
  const [problem, setProblem] = useState<string | undefined>();

  const save = useMutation({
    mutationFn: (input: { path: string; kind: Kind; start: number; end: number }) =>
      api.knowledge.setClassification(computer, {
        path: input.path,
        path_kind: input.kind,
        ...(input.start > 0 ? { line_start: input.start, line_end: input.end } : {}),
        level,
        expected_version: version,
      }),
    onSuccess: (rules) => {
      queries.setQueryData(keys.rules(computer), rules);
      void queries.invalidateQueries({ queryKey: keys.history(computer) });
      onDone(true);
    },
    onError: (error) => {
      const current = staleRules(error);
      if (current !== null) onStale(current);
    },
  });

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = path.trim();
    const fail = (message: string) => { setProblem(message); };
    if (trimmed === "") { fail("Enter the path of the file or folder."); return; }
    const start = from.trim() === "" ? 0 : Number(from);
    const end = to.trim() === "" ? 0 : Number(to);
    if (kind === "file" && (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end < 0)) { fail("Line numbers are whole numbers, starting at 1."); return; }
    if (kind === "file" && (start === 0) !== (end === 0)) { fail("Fill in both the first and last line, or leave both empty."); return; }
    if (kind === "file" && end < start) { fail("The last line can't come before the first."); return; }
    setProblem(undefined);
    save.mutate({ path: trimmed, kind, start: kind === "file" ? start : 0, end: kind === "file" ? end : 0 });
  };

  const sameAs = rule === undefined && existing.some((r) => r.path === path.trim().replace(/\\/g, "/") && r.path_kind === kind && String(r.line_start || "") === from.trim() && String(r.line_end || "") === to.trim());
  const identity = rule !== undefined;

  return (
    <form onSubmit={submit} noValidate aria-label={identity ? `Change the level of ${rule.path}` : "Add a rule"} className={`${panel} flex flex-col gap-4 p-5`}>
      <TextField
        label="Path"
        hint="Where the file or folder is on the computer, such as Finance/budget.xlsx"
        autoComplete="off"
        spellCheck={false}
        disabled={identity}
        value={path}
        onChange={(e) => { setPath(e.target.value); }}
      />
      <fieldset disabled={identity} className="flex min-w-0 flex-col gap-1">
        <legend className="mb-1 text-sm font-medium">Applies to</legend>
        {(["file", "prefix"] as const).map((k) => (
          <label key={k} className="flex min-h-11 cursor-pointer items-center gap-3">
            <input type="radio" name={kindName} checked={kind === k} onChange={() => { setKind(k); }} className="size-5 accent-accent" />
            {kindLabel(k)}
          </label>
        ))}
      </fieldset>
      <SelectField
        label="Who may read it"
        hint={`People at this level or higher. You can set up to ${me.clearance.toUpperCase()}.`}
        options={levels.map((l) => ({ value: l, label: `Level ${l}` }))}
        value={level}
        onValueChange={setLevel}
      />
      {kind === "file" && (
        <div className="grid gap-3 sm:grid-cols-2">
          <TextField label="First line (optional)" inputMode="numeric" disabled={identity} value={from} onChange={(e) => { setFrom(e.target.value); }} hint="Leave both empty for the whole file" />
          <TextField label="Last line (optional)" inputMode="numeric" disabled={identity} value={to} onChange={(e) => { setTo(e.target.value); }} />
        </div>
      )}
      {sameAs && <p className="text-sm text-muted">There is already a rule for this. Saving changes its level.</p>}
      {(problem ?? (save.isError ? errorMessage(save.error) : undefined)) !== undefined && (
        <p role="alert" className="text-sm text-err">{problem ?? errorMessage(save.error)}</p>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="ghost" onClick={() => { onDone(false); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={save.isPending}>{save.isPending ? "Saving…" : "Save rule"}</Button>
      </div>
    </form>
  );
}

const ACTION: Record<string, string> = { create: "Added", update: "Changed", delete: "Removed" };

function describeChange(c: RuleChange): string {
  const what = ACTION[c.action] ?? c.action;
  const part = c.line_start === 0 ? "" : ` (lines ${String(c.line_start)}–${String(c.line_end)})`;
  const level =
    c.action === "delete" ? ` (was level ${c.old_level ?? "?"})`
    : c.action === "update" ? `: level ${c.old_level ?? "?"} to ${c.new_level ?? "?"}`
    : `: level ${c.new_level ?? "?"}`;
  return `${what} ${c.path}${part}${level}`;
}

function History({ computer }: { computer: string }) {
  const api = useApi();
  const [open, setOpen] = useState(false);
  const history = useQuery({
    queryKey: keys.history(computer),
    queryFn: () => api.knowledge.classificationHistory(computer, { limit: 50 }),
    enabled: open,
  });
  return (
    <details onToggle={(e) => { setOpen(e.currentTarget.open); }} className={`${panel} px-4`}>
      <summary className="flex min-h-11 cursor-pointer items-center font-medium focus-visible:outline-2 focus-visible:outline-accent">Recent changes</summary>
      <div aria-live="polite" className="border-t border-line/70 py-3">
        {history.isPending ? (
          open && <Loading what="recent changes" rows={2} />
        ) : history.isError ? (
          <LoadFailed what="The history" error={history.error} retry={() => { void history.refetch(); }} />
        ) : history.data.length === 0 ? (
          <p className="text-muted">No changes yet.</p>
        ) : (
          <ul className="flex flex-col gap-3">
            {history.data.map((c) => (
              <li key={c.id} className="flex min-w-0 flex-col">
                <span className="text-sm break-all">{describeChange(c)}</span>
                <span className="text-sm text-muted">{c.actor}{c.created_at === null ? "" : `, ${when(c.created_at)}`}</span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </details>
  );
}
