// An account with no workspace: set one up in three steps (name, plan, payment), or find out
// how to join one that exists. The workspace is made by POST /billing/subscribe, then
// POST /billing/confirm, which answers with a token that carries it.

import { ApiError, type Plan } from "@tidani/api";
import { Button, Card, Logo, TextField, cn } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { Check } from "lucide-react";
import { useState, type SubmitEvent } from "react";

import { useMe } from "../account";
import { useApi, useClient } from "../client";
import { errorMessage } from "../knowledge/states";
import { PLANS, PLAN_ORDER, SALES_URL, limitsLine } from "../workspace/plans";
import { SignOutButton } from "../shell/sign-out";

const STEPS = ["Name", "Plan", "Payment"] as const;

/** Mail providers whose domain says nothing about a company. */
const PUBLIC_DOMAINS = new Set(["gmail", "googlemail", "outlook", "hotmail", "live", "yahoo", "icloud", "me", "proton", "protonmail", "aol", "msn", "gmx"]);

/** "priya@acme-health.example" -> "Acme Health"; nothing for a personal mail address. */
export function suggestName(email: string): string {
  const label = email.split("@")[1]?.split(".")[0] ?? "";
  if (label === "" || PUBLIC_DOMAINS.has(label.toLowerCase())) return "";
  return label.split(/[-_]+/).filter((w) => w !== "").map((w) => (w[0]?.toUpperCase() ?? "") + w.slice(1)).join(" ");
}

export function WelcomePage() {
  const me = useMe();
  const [step, setStep] = useState(0);
  const [name, setName] = useState<string | null>(null);
  const [plan, setPlan] = useState<Plan>("growth");
  const company = (name ?? suggestName(me.email)).trim();
  return (
    <div className="flex min-h-dvh justify-center px-4 py-10 text-fg md:px-6 md:py-16">
      <main id="main" className="flex w-full max-w-190 min-w-0 flex-col gap-8">
        <Logo />
        <div className="flex flex-col gap-3 rounded-2xl border border-line/70 bg-[linear-gradient(135deg,color-mix(in_srgb,var(--color-accent)_10%,var(--color-surface)),var(--color-surface))] p-6 shadow-raised md:p-10">
          <h1 className="text-4xl leading-tight font-bold text-balance">Set up your workspace</h1>
          <p className="max-w-xl text-lg text-muted">
            You're signed in as {me.email}. A workspace is where your people and their computers answer questions together.
          </p>
        </div>
        <ol aria-label="Steps" className="flex flex-wrap gap-2 rounded-full">
          {STEPS.map((label, i) => (
            <li
              key={label}
              {...(i === step ? { "aria-current": "step" as const } : {})}
              className={cn("flex min-h-11 items-center gap-2 rounded-full px-4 text-sm font-semibold", i === step ? "bg-accent text-on-accent shadow-raised" : i < step ? "bg-raised text-fg" : "bg-raised text-muted")}
            >
              {i < step && <Check aria-hidden="true" size={15} strokeWidth={3} />}
              {i + 1} {label}
              {i < step && <span className="sr-only">(done)</span>}
            </li>
          ))}
        </ol>
        {step === 0 && <NameStep value={name ?? suggestName(me.email)} onChange={setName} onDone={() => { setStep(1); }} />}
        {step === 1 && <PlanStep plan={plan} onChange={setPlan} onBack={() => { setStep(0); }} onDone={() => { setStep(2); }} />}
        {step === 2 && <PaymentStep plan={plan} company={company} onBack={() => { setStep(1); }} />}
        <JoiningATeam email={me.email} />
        <div>
          <SignOutButton />
        </div>
      </main>
    </div>
  );
}

function NameStep({ value, onChange, onDone }: { value: string; onChange: (v: string) => void; onDone: () => void }) {
  const [missing, setMissing] = useState<string | undefined>();
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (value.trim() === "") {
      setMissing("Give your workspace a name.");
      return;
    }
    onDone();
  };
  return (
    <Card className="gap-5 p-6 md:p-8">
      <h2 className="text-xl font-bold">Name your workspace</h2>
      <form className="flex flex-col gap-4" onSubmit={submit} noValidate>
        <TextField
          label="Workspace name"
          hint="Usually your company's name. People see it when they join."
          autoComplete="organization"
          value={value}
          onChange={(e) => { onChange(e.target.value); setMissing(undefined); }}
          error={missing}
        />
        <div className="flex justify-end">
          <Button type="submit" variant="primary">Continue</Button>
        </div>
      </form>
    </Card>
  );
}

function PlanStep({ plan, onChange, onBack, onDone }: { plan: Plan; onChange: (p: Plan) => void; onBack: () => void; onDone: () => void }) {
  return (
    <Card className="gap-5 p-6 md:p-8">
      <h2 id="pick" className="text-xl font-bold">Choose a plan</h2>
      <div role="radiogroup" aria-labelledby="pick" className="grid gap-3 md:grid-cols-3">
        {PLAN_ORDER.map((p) => {
          const info = PLANS[p];
          const on = p === plan;
          if (!info.selfServe) {
            return (
              <div key={p} className="flex min-h-11 min-w-0 flex-col gap-1 rounded-xl border-2 border-line bg-surface p-5">
                <span className="text-lg font-bold">{info.name}</span>
                <span className="text-sm text-muted">{info.price}</span>
                <span className="text-sm text-muted">{limitsLine(info)}</span>
                {info.features.map((f) => <span key={f} className="text-sm text-muted">{f}</span>)}
                <a href={SALES_URL} className="mt-2 inline-flex min-h-11 items-center font-medium text-accent underline focus-visible:outline-2 focus-visible:outline-accent">Contact us</a>
              </div>
            );
          }
          return (
            <button
              key={p}
              type="button"
              role="radio"
              aria-checked={on}
              onClick={() => { onChange(p); }}
              className={cn("flex min-h-11 min-w-0 flex-col gap-1 rounded-xl border-2 p-5 text-left transition-shadow hover:shadow-raised focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent", on ? "border-accent bg-raised shadow-raised" : "border-line bg-surface")}
            >
              <span className="text-lg font-bold">{info.name}</span>
              <span className="text-sm text-muted">{info.price} {info.priceNote}</span>
              <span className="text-sm text-muted">{limitsLine(info)}</span>
              {info.features.map((f) => <span key={f} className="text-sm text-muted">{f}</span>)}
            </button>
          );
        })}
      </div>
      <p className="text-sm text-muted">You can change plan any time from Workspace, Billing.</p>
      <div className="flex flex-wrap justify-between gap-3">
        <Button onClick={onBack}>Back</Button>
        <Button variant="primary" onClick={onDone}>Continue to payment</Button>
      </div>
    </Card>
  );
}

function PaymentStep({ plan, company, onBack }: { plan: Plan; company: string; onBack: () => void }) {
  const api = useApi();
  const client = useClient();
  const navigate = useNavigate();
  const [subscription, setSubscription] = useState<{ plan: Plan; id: string } | null>(null);
  const [ready, setReady] = useState(false);
  const create = useMutation({
    mutationFn: async () => {
      // One pending subscription per plan chosen; a retry reuses it.
      let sub = subscription?.plan === plan ? subscription : null;
      if (sub === null) {
        const made = await api.billing.subscribe(plan);
        sub = { plan, id: made.subscription_id };
        setSubscription(sub);
        await client.platform.session.signIn({ access: made.token });
      }
      const done = await api.billing.confirm(sub.id, company === "" ? null : company);
      await client.platform.session.signIn({ access: done.token });
    },
    onSuccess: () => { setReady(true); },
  });
  const finish = async (to: "/ask" | "/workspace" | "/set-up-computer") => {
    // Forget the account as it was, so the app loads it again with its workspace.
    client.queries.removeQueries();
    await navigate({ to });
  };
  const stillCreating = create.error instanceof ApiError && create.error.status === 503;

  if (ready) {
    return (
      <Card className="gap-5 p-6 md:p-8">
        <div role="status">
          <h2 className="text-xl font-bold">Your workspace is ready</h2>
          <p className="text-muted">{company === "" ? "Your workspace" : company} is on the {PLANS[plan].name} plan.</p>
        </div>
        <div className="flex flex-wrap gap-3">
          <Button variant="primary" onClick={() => { void finish("/workspace"); }}>Invite people</Button>
          <Button onClick={() => { void finish("/set-up-computer"); }}>Share this computer's folders</Button>
          <Button variant="ghost" onClick={() => { void finish("/ask"); }}>Go to Ask</Button>
        </div>
      </Card>
    );
  }
  return (
    <Card className="gap-5 p-6 md:p-8">
      <h2 className="text-xl font-bold">Payment</h2>
      <p className="text-muted">
        TiDani is in beta, so creating a workspace costs nothing and needs no card. You can add payment from Workspace, Billing at any time (test mode).
      </p>
      <p className="text-sm text-muted">
        {company === "" ? "Your workspace" : company}, {PLANS[plan].name} plan.
      </p>
      <div>
        <Button variant="primary" disabled={create.isPending} onClick={() => { create.mutate(); }}>
          {create.isPending ? "Creating your workspace…" : "Create my workspace"}
        </Button>
      </div>
      <div aria-live="polite">
        {create.isError && (
          <p role="alert" className="text-sm text-err">
            {stillCreating ? "Your workspace is still being created. Press the button again in a moment." : errorMessage(create.error)}
          </p>
        )}
      </div>
      <div>
        <Button disabled={create.isPending} onClick={onBack}>Back</Button>
      </div>
    </Card>
  );
}

function JoiningATeam({ email }: { email: string }) {
  const [shown, setShown] = useState(false);
  return (
    <Card className="gap-3 bg-bg p-6">
      <h2 className="text-base font-bold">Joining a team that already uses TiDani?</h2>
      <p className="text-sm text-muted">
        Ask an admin of that workspace to invite {email}, or open the invite link they send you. You don't need to set anything up.
      </p>
      <div>
        <Button aria-expanded={shown} onClick={() => { setShown((s) => !s); }}>I have an invite link</Button>
      </div>
      {shown && (
        <p role="status" className="text-sm">
          Open the link from your invite email or message in this browser. It will ask you to accept and take you straight into the workspace.
        </p>
      )}
    </Card>
  );
}
