// Setting this computer up to share (canvas: First computer setup, desktop): name it, choose
// what it shares, start. Desktop only. Who may read each folder is set in Knowledge (Phase 6).

import { ApiError } from "@tidani/api";
import { Button, Card, Logo, TextField, cn } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { Check, Folder } from "lucide-react";
import { useState, type SubmitEvent } from "react";

import { isAdmin, meQuery, useMe } from "../account";
import { skipSetup, tourSeen } from "../first-run";
import { useApi } from "../client";
import { FormError } from "../pages/auth-frame";
import { useThisComputer, type ThisComputer } from "./context";

const STEPS = ["Name this computer", "Choose folders", "Start sharing"] as const;

const sourcesKey = ["computer", "sources"] as const;

const message = (err: unknown): string | undefined =>
  err === null || err === undefined ? undefined : err instanceof ApiError || err instanceof Error ? err.message : "Something went wrong.";

export function SetupPage() {
  const computer = useThisComputer();
  const [step, setStep] = useState(0);
  if (computer === null) {
    return (
      <Frame step={-1}>
        <Card>
          <h1 className="text-2xl font-bold text-balance">Set up a computer</h1>
          <p className="text-muted">Sharing a computer's folders needs the TiDani desktop app on that computer.</p>
          <Button asChild variant="secondary">
            <Link to="/ask">Back to Ask</Link>
          </Button>
        </Card>
      </Frame>
    );
  }
  return (
    <Frame step={step}>
      {step === 0 && <NameStep computer={computer} onDone={() => { setStep(1); }} />}
      {step === 1 && <FoldersStep computer={computer} onBack={() => { setStep(0); }} onDone={() => { setStep(2); }} />}
      {step === 2 && <StartStep computer={computer} onBack={() => { setStep(1); }} />}
    </Frame>
  );
}

/** Where the first run goes on from setup: the tutorial if it hasn't been seen, else Ask. */
function useLeaveSetup(): () => void {
  const me = useMe();
  const navigate = useNavigate();
  return () => { void navigate({ to: tourSeen(me.email) ? "/ask" : "/tour" }); };
}

function Frame({ step, children }: { step: number; children: React.ReactNode }) {
  const me = useMe();
  const leave = useLeaveSetup();
  return (
    <div className="flex min-h-dvh justify-center bg-bg px-4 py-10 text-fg md:px-6 md:py-14">
      <main id="main" className="flex w-full max-w-[720px] flex-col gap-7">
        <div className="flex items-center justify-between gap-3">
          <Logo />
          {step >= 0 && (
            <Button variant="ghost" onClick={() => { skipSetup(me.email); leave(); }}>
              Skip for now
            </Button>
          )}
        </div>
        {step >= 0 && (
          <ol aria-label="Setup steps" className="flex flex-wrap gap-x-5 gap-y-3 rounded-lg border border-line/70 bg-surface px-5 py-4 shadow-raised">
            {STEPS.map((label, i) => (
              <li key={label} {...(i === step ? { "aria-current": "step" as const } : {})} className={cn("flex items-center gap-2.5 text-sm", i === step ? "font-bold text-fg" : "text-muted")}>
                <span
                  aria-hidden="true"
                  className={cn("grid size-7 shrink-0 place-items-center rounded-full text-sm", i < step ? "bg-ok text-on-accent" : i === step ? "bg-accent text-on-accent ring-4 ring-accent/20" : "bg-raised text-fg")}
                >
                  {i < step ? <Check size={15} strokeWidth={3} /> : i + 1}
                </span>
                {label}
                {i < step && <span className="sr-only">(done)</span>}
              </li>
            ))}
          </ol>
        )}
        {children}
      </main>
    </div>
  );
}

function NameStep({ computer, onDone }: { computer: ThisComputer; onDone: () => void }) {
  const identity = useQuery({ queryKey: ["computer", "identity"], queryFn: () => computer.node.identity() });
  const suggested = computer.status?.name ?? identity.data?.hostname ?? "";
  const [name, setName] = useState<string | null>(null);
  const value = name ?? suggested;
  const save = useMutation({ mutationFn: () => computer.register(value.trim()), onSuccess: onDone });
  const [missing, setMissing] = useState<string | undefined>();

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (value.trim() === "") {
      setMissing("Give this computer a name.");
      return;
    }
    setMissing(undefined);
    save.mutate();
  };

  return (
    <Card className="gap-5 p-6 md:p-8">
      <div>
        <h1 className="text-2xl font-bold text-balance">What should your workspace call this computer?</h1>
        <p className="mt-1.5 text-sm text-muted">People see this name beside answers that come from its files. Each person has one computer in a workspace.</p>
      </div>
      <form className="flex flex-col gap-4" onSubmit={submit} noValidate>
        <TextField
          label="Computer name"
          autoComplete="off"
          spellCheck={false}
          value={value}
          onChange={(e) => { setName(e.target.value); }}
          error={missing}
        />
        <FormError message={message(save.error) ?? message(identity.error)} />
        {isPlanLimit(save.error) && <PlanLimitHelp />}
        <div className="flex justify-end">
          <Button type="submit" variant="primary" disabled={save.isPending || identity.isPending}>
            {save.isPending ? "Saving…" : "Continue"}
          </Button>
        </div>
      </form>
    </Card>
  );
}

const isPlanLimit = (err: unknown): boolean => err instanceof ApiError && err.code === "plan_limit";

/** What to do about a plan's computer limit: admins can act on it, everyone else asks one. */
function PlanLimitHelp() {
  const api = useApi();
  const me = useQuery(meQuery(api)).data;
  return me !== undefined && isAdmin(me) ? (
    <p className="text-sm text-muted">
      You can <Link to="/workspace/computers" className="font-bold text-accent underline">remove your other computer</Link> or{" "}
      <Link to="/workspace/billing" className="font-bold text-accent underline">change your plan</Link>.
    </p>
  ) : (
    <p className="text-sm text-muted">Ask your workspace admin to change the plan or remove the other computer.</p>
  );
}

function FoldersStep({ computer, onBack, onDone }: { computer: ThisComputer; onBack: () => void; onDone: () => void }) {
  const queries = useQueryClient();
  const sources = useQuery({ queryKey: sourcesKey, queryFn: () => computer.node.sources() });
  const [problems, setProblems] = useState<readonly string[]>([]);
  const refresh = () => queries.invalidateQueries({ queryKey: sourcesKey });

  const add = useMutation({
    mutationFn: async (kind: "folders" | "files") => {
      const picked = await computer.node.pick(kind);
      const refused: string[] = [];
      for (const path of picked) {
        await computer.node.addSource(path).catch((err: unknown) => { refused.push(message(err) ?? path); });
      }
      return refused;
    },
    onSuccess: (refused) => { setProblems(refused); },
    onSettled: refresh,
  });
  const remove = useMutation({ mutationFn: (path: string) => computer.node.removeSource(path), onSettled: refresh });

  const name = computer.status?.name ?? "this computer";
  const list = sources.data ?? [];
  return (
    <>
      <Card className="gap-5 p-6 md:p-8">
        <div>
          <h1 className="text-2xl font-bold text-balance">Which folders should {name} share?</h1>
          <p className="mt-1.5 text-sm text-muted">
            Files stay on this computer. TiDani reads them here and only sends the parts an answer needs, to people allowed to see them.
          </p>
        </div>
        {list.length === 0 && !sources.isPending && <p className="rounded-lg border border-dashed border-line p-6 text-center text-muted">Nothing shared yet.</p>}
        {list.length > 0 && (
          <ul aria-label="Shared" className="flex flex-col gap-2">
            {list.map((path) => (
              <li key={path} className="flex flex-wrap items-center gap-3 rounded-lg border border-line/70 bg-raised/40 px-4 py-3">
                <Folder aria-hidden="true" className="size-5 shrink-0 text-accent" />
                <span className="min-w-40 grow font-mono text-sm break-all">{path}</span>
                <Button onClick={() => { remove.mutate(path); }} disabled={remove.isPending} aria-label={`Stop sharing ${path}`}>
                  Remove
                </Button>
              </li>
            ))}
          </ul>
        )}
        {problems.length > 0 && (
          <div role="alert" className="flex flex-col gap-1 text-err">
            {problems.map((p) => <p key={p}>{p}</p>)}
          </div>
        )}
        <FormError message={message(sources.error) ?? message(add.error) ?? message(remove.error)} />
        <div className="flex flex-wrap gap-2">
          <Button onClick={() => { add.mutate("folders"); }} disabled={add.isPending}>Add folders</Button>
          <Button onClick={() => { add.mutate("files"); }} disabled={add.isPending}>Add files</Button>
        </div>
      </Card>
      <div className="flex flex-wrap justify-between gap-3">
        <Button onClick={onBack}>Back</Button>
        <Button variant="primary" onClick={onDone} disabled={list.length === 0}>Continue</Button>
      </div>
    </>
  );
}

function StartStep({ computer, onBack }: { computer: ThisComputer; onBack: () => void }) {
  const leave = useLeaveSetup();
  const start = useMutation({ mutationFn: () => computer.node.start() });
  const state = computer.status?.state;
  const started = start.isSuccess && state !== "stopped" && state !== "not_set_up";
  const about = computer.described;
  return (
    <>
      <Card className="gap-5 p-6 md:p-8">
        <div>
          <h1 className="text-2xl font-bold text-balance">{started ? about.short : "Ready to share"}</h1>
          <p className="mt-1.5 text-sm text-muted">
            {started
              ? about.long
              : "This computer shares while it's on, even after you close TiDani. You can change that in Settings."}
          </p>
        </div>
        <FormError message={message(start.error) ?? (state === "failed" || state === "revoked" ? about.long : undefined)} />
        {!started && (
          <div>
            <Button variant="primary" onClick={() => { start.mutate(); }} disabled={start.isPending}>
              {start.isPending ? "Starting…" : "Start sharing"}
            </Button>
          </div>
        )}
      </Card>
      <div className="flex flex-wrap justify-between gap-3">
        <Button onClick={onBack}>Back</Button>
        {started && <Button variant="primary" onClick={leave}>Done</Button>}
      </div>
    </>
  );
}
