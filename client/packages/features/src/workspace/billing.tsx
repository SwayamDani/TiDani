// Workspace, Billing: the current plan and the other two. Changing plan takes effect at once;
// the cloud refuses when it can't (and says why), and that is shown in its own words.

import { ApiError, Plan, type Billing } from "@tidani/api";
import type { Platform } from "@tidani/platform";
import { Badge, Button, Card, EmptyState, Status, cn } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check } from "lucide-react";
import { useState } from "react";

import { isAdmin, useMe } from "../account";
import { useApi, useClient } from "../client";
import { LoadFailed, Loading, errorMessage, when } from "../knowledge/states";
import { SectionHeader, tabFrame } from "./section";
import { PLANS, PLAN_ORDER, SALES_URL, limitBullets, usageLine } from "./plans";
import { billingStatusKey as statusKey } from "./billing-status";

/** How long, and how often, to look again for a payment that Stripe is still confirming. */
const CONFIRM_EVERY_MS = 2000;
const CONFIRM_FOR_MS = 20000;

/** Stripe pages open in the browser: the system browser on desktop, this tab on the web. */
function openPage(platform: Platform, url: string): void {
  if (platform.kind === "desktop") platform.openExternal(url);
  else window.location.assign(url);
}

/** What Stripe sent the person back with: ?payment=success or ?payment=cancelled. */
function returnedFrom(): "success" | "cancelled" | null {
  const value = new URLSearchParams(window.location.search).get("payment");
  return value === "success" || value === "cancelled" ? value : null;
}

export function BillingPage() {
  const me = useMe();
  const api = useApi();
  const [returned] = useState(returnedFrom);
  const [since] = useState(() => Date.now());
  const status = useQuery({
    queryKey: statusKey,
    queryFn: () => api.billing.status(),
    enabled: isAdmin(me),
    // After a payment, look again until Stripe's word has reached us (or we give up).
    refetchInterval: (query) =>
      returned === "success" && query.state.data?.payment.state !== "active" && Date.now() - since < CONFIRM_FOR_MS ? CONFIRM_EVERY_MS : false,
  });
  return (
    <div className={tabFrame}>
      <SectionHeader title="Billing" description="Payments are handled by our payment provider; we never see card details." />
      {!isAdmin(me) ? (
        <EmptyState title="Billing is for admins">Ask an admin of your workspace about the plan.</EmptyState>
      ) : status.isPending ? (
        <Loading what="your plan" rows={2} />
      ) : status.isError ? (
        <LoadFailed what="Your plan" error={status.error} retry={() => void status.refetch()} />
      ) : status.data.plan === null ? (
        <EmptyState title="No subscription">This workspace has no active plan.</EmptyState>
      ) : (
        <Plans billing={status.data} current={status.data.plan} state={status.data.status} returned={returned} />
      )}
    </div>
  );
}

function Plans({ billing, current, state, returned }: { billing: Billing; current: Plan; state: string; returned: "success" | "cancelled" | null }) {
  const api = useApi();
  const client = useClient();
  const queries = useQueryClient();
  const [asking, setAsking] = useState<Plan | null>(null);
  const [done, setDone] = useState<Plan | null>(null);
  const change = useMutation({
    mutationFn: async (plan: Plan) => {
      const result = await api.billing.changePlan(plan);
      // The answer carries a token for the new plan: hold it.
      await client.platform.session.signIn({ access: result.token });
      return result.plan;
    },
    onSuccess: async (plan) => {
      setAsking(null);
      setDone(plan);
      await queries.invalidateQueries({ queryKey: statusKey });
    },
  });
  const now = PLANS[current];
  const usage = usageLine(billing);
  const locked = billing.payment.state === "active" || billing.payment.state === "past_due";
  return (
    <>
      <Card className="gap-1.5 bg-linear-to-br from-accent/8 to-surface p-5 md:p-6">
        <span className="text-sm font-medium text-muted">Your plan</span>
        <h2 className="flex flex-wrap items-center gap-3 text-3xl font-bold">
          {now.name}
          <Status tone={state === "active" ? "ok" : "warn"}>{state === "active" ? "Active" : state}</Status>
        </h2>
        {usage !== "" && <p className="text-muted">Using {usage}</p>}
        <p className="text-muted">{limitBullets(now, billing.limits).filter((l) => /per person|server/.test(l)).join(". ")}</p>
      </Card>
      <PaymentCard billing={billing} current={current} returned={returned} />
      <div role="status" aria-live="polite">
        {done !== null && <p className="rounded-xl border border-ok/40 bg-ok/10 p-4 font-medium">Your plan is now {PLANS[done].name}.</p>}
      </div>
      <h2 className="mt-2 text-xl font-bold">Change plan</h2>
      {locked && (
        <div className="flex flex-wrap items-center gap-3">
          <p className="text-sm text-muted">Change your plan in the payment portal.</p>
          {billing.payment.can_manage && <ManagePayment />}
        </div>
      )}
      <div className="grid gap-5 md:grid-cols-3">
        {PLAN_ORDER.map((plan) => {
          const info = PLANS[plan];
          const isCurrent = plan === current;
          const confirming = asking === plan;
          return (
            <Card key={plan} role="group" className={cn("gap-5 p-6", isCurrent && "border-accent ring-2 ring-accent/30")} aria-label={isCurrent ? `${info.name}, your current plan` : undefined}>
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-lg font-bold">{info.name}</h3>
                {isCurrent && <Badge tone="accent">Current</Badge>}
              </div>
              <div className="flex flex-wrap items-baseline gap-x-2">
                <span className="text-4xl leading-none font-bold tracking-tight">{info.price}</span>
                {info.priceNote !== "" && <span className="text-sm font-medium text-muted">{info.priceNote}</span>}
              </div>
              <ul className="flex flex-col gap-2.5 border-t border-line/70 pt-5">
                {[...limitBullets(info, isCurrent ? billing.limits : undefined), ...info.features].map((f) => (
                  <li key={f} className="flex items-start gap-2.5">
                    <Check aria-hidden="true" size={18} className="mt-0.5 shrink-0 text-accent" />
                    <span>{f}</span>
                  </li>
                ))}
              </ul>
              <div className="mt-auto flex flex-col gap-2">
                {isCurrent ? (
                  <Button disabled>Your current plan</Button>
                ) : !info.selfServe ? (
                  <a
                    href={SALES_URL}
                    className="inline-flex min-h-11 items-center justify-center rounded-md border border-line bg-surface px-5 text-sm font-bold text-fg no-underline shadow-raised hover:bg-raised focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"
                  >
                    Contact us
                  </a>
                ) : confirming ? (
                  <>
                    <p className="text-sm">Switch to {info.name}? It takes effect straight away.</p>
                    {change.isError && <p role="alert" className="text-sm text-err">{errorMessage(change.error)}</p>}
                    <div className="flex flex-wrap gap-2">
                      <Button variant="primary" disabled={change.isPending} onClick={() => { change.mutate(plan); }}>
                        {change.isPending ? "Switching…" : `Yes, switch to ${info.name}`}
                      </Button>
                      <Button disabled={change.isPending} onClick={() => { setAsking(null); change.reset(); }}>Cancel</Button>
                    </div>
                  </>
                ) : (
                  <Button
                    disabled={locked}
                    variant={PLAN_ORDER.indexOf(plan) > PLAN_ORDER.indexOf(current) ? "primary" : "secondary"}
                    onClick={() => { setDone(null); change.reset(); setAsking(plan); }}
                  >
                    Switch to {info.name}
                  </Button>
                )}
              </div>
            </Card>
          );
        })}
      </div>
      <p className="text-sm text-muted">
        Prices are in US dollars per workspace per month and shown before tax. TiDani is in beta: creating a workspace needs no payment yet. Changing plan takes effect straight away; if it can't be changed (for example you are over the smaller plan's limits), you'll be told what to remove.
      </p>
    </>
  );
}

/** Open Stripe in the browser with an address the cloud gives for this call. */
function useStripeTrip(get: () => Promise<string>) {
  const client = useClient();
  return useMutation({ mutationFn: get, onSuccess: (url) => { openPage(client.platform, url); } });
}

function Problem({ error }: { error: unknown }) {
  // The cloud's own words: 409 already paid / nothing to manage, 502 Stripe down, 409 not set up.
  const text = errorMessage(error);
  const hint = error instanceof ApiError && error.status === 502 ? " Try again in a moment." : "";
  return <p role="alert" className="text-sm text-err">{text}{hint}</p>;
}

function ManagePayment() {
  const api = useApi();
  const trip = useStripeTrip(() => api.billing.stripePortal());
  return (
    <div className="flex flex-col gap-2">
      <div>
        <Button disabled={trip.isPending} onClick={() => { trip.mutate(); }}>{trip.isPending ? "Opening…" : "Manage payment"}</Button>
      </div>
      {trip.isError && <Problem error={trip.error} />}
    </div>
  );
}

function stateWords(billing: Billing): string {
  const { state, renews_at } = billing.payment;
  if (state === "active") {
    const date = renews_at === null ? "" : when(new Date(renews_at).toISOString());
    return date === "" ? "Payment active" : `Payment active, renews ${date}`;
  }
  if (state === "past_due") return "Payment failed: update your card";
  if (state === "canceled") return "Cancelled";
  if (state === "incomplete") return "Payment not finished yet";
  return "No payment yet; the beta needs none";
}

function PaymentCard({ billing, current, returned }: { billing: Billing; current: Plan; returned: "success" | "cancelled" | null }) {
  const me = useMe();
  const api = useApi();
  const trip = useStripeTrip(() => api.billing.stripeCheckout(current));
  const { state, configured, can_manage } = billing.payment;
  const paid = state === "active" || state === "past_due";
  return (
    <Card className="gap-3 p-5 md:p-6">
      <div className="flex flex-wrap items-center gap-3">
        <h2 className="text-lg font-bold">Payment</h2>
        <Badge tone="accent">TEST MODE</Badge>
      </div>
      <p className="text-sm text-muted">Payments run in Stripe test mode: use card 4242 4242 4242 4242, any future date, any code. No real money moves.</p>
      <div role="status" aria-live="polite">
        {returned === "success" && (
          <p className="rounded-lg bg-raised p-3">
            {state === "active" ? "Thanks! Your payment is active." : "Thanks! Your payment is being confirmed."}
          </p>
        )}
        {returned === "cancelled" && <p className="rounded-lg bg-raised p-3">Payment cancelled. Nothing was charged.</p>}
      </div>
      {!isAdmin(me) ? null : !configured ? (
        <p className="text-sm text-muted">TiDani is in beta, so there is no billing for now. Nothing is needed.</p>
      ) : (
        <>
          <p className="font-semibold">{stateWords(billing)}</p>
          <div className="flex flex-wrap gap-3">
            {!paid && PLANS[current].selfServe && (
              <Button variant="primary" disabled={trip.isPending} onClick={() => { trip.mutate(); }}>
                {trip.isPending ? "Opening…" : "Add payment"}
              </Button>
            )}
            {can_manage && !paid && <ManagePayment />}
          </div>
          {trip.isError && <Problem error={trip.error} />}
        </>
      )}
    </Card>
  );
}
