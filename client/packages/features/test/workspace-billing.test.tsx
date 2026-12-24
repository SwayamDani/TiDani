// Workspace, Billing, against a stubbed cloud.

import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Suspense } from "react";

import { ClientProvider, createClient } from "../src/client";
import { BillingPage } from "../src/workspace/billing";
import { expectAccessible } from "./setup";

const ADMIN = { email: "owner@acme.example", name: "Priya", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };
const MEMBER = { ...ADMIN, role: "user", is_owner: false };

type Handler = (path: string, body: unknown) => Response | undefined;

async function start(handler: Handler, me = ADMIN, kind: Platform["kind"] = "desktop") {
  const calls: { path: string; body: unknown }[] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const path = new URL(request.url).pathname;
    const body: unknown = request.method === "GET" ? null : await request.json().catch(() => null);
    calls.push({ path, body });
    if (path === "/auth/refresh") return Response.json({ token: "access", subject: "x", role: "member", account_restored: false });
    if (path === "/auth/me") return Response.json(me);
    return handler(path, body) ?? Response.json({ detail: "Not Found" }, { status: 404 });
  }));
  const openExternal = vi.fn<(url: string) => void>();
  const platform: Platform = { kind, apiUrl: "https://api.example", session: webSession({ baseUrl: "https://api.example" }), node: null, linkHosts: [], openExternal };
  await platform.session.restore();
  const client = createClient(platform);
  client.queries.setDefaultOptions({ queries: { retry: false, staleTime: 0 } });
  render(<ClientProvider client={client}><Suspense fallback={<p>Starting</p>}><BillingPage /></Suspense></ClientProvider>);
  return { calls, user: userEvent.setup(), platform, openExternal };
}

afterEach(() => { vi.unstubAllGlobals(); });

const active = (p: string) => (p === "/billing/status" ? Response.json({ status: "active", plan: "growth" }) : undefined);

describe("BillingPage", () => {
  it("shows the plan, prices and limits, and marks the current plan", async () => {
    await start(active);
    expect(await screen.findByRole("heading", { name: /Growth.*Active/ })).toBeInTheDocument();
    const current = screen.getByRole("group", { name: "Growth, your current plan" });
    expect(within(current).getByRole("button", { name: "Your current plan" })).toBeDisabled();
    expect(screen.getByText("$20")).toBeInTheDocument();
    expect(screen.getByText("$50")).toBeInTheDocument();
    expect(screen.getByText("Up to 25 people")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Contact us" })).toHaveAttribute("href", "mailto:support@example.com?subject=TiDani%20Enterprise");
    expect(screen.queryByRole("button", { name: "Switch to Enterprise" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Switch to Starter" })).toBeInTheDocument();
    await expectAccessible();
  });

  it("shows usage against the limits when the cloud sends them", async () => {
    await start((p) => (p === "/billing/status" ? Response.json({ status: "active", plan: "starter", limits: { people: 5, computers: 3 }, usage: { people: 3, computers: 1 } }) : undefined));
    expect(await screen.findByText("Using 3 of 5 people, 1 of 3 computers")).toBeInTheDocument();
  });

  it("states the per-person and server limits on the cards and the hero, from the cloud's numbers", async () => {
    await start((p) => (p === "/billing/status" ? Response.json({ status: "active", plan: "growth", limits: { people: 25, computers: 15, per_person: 3, servers: 1 }, usage: { people: 4, computers: 6, servers: 0 } }) : undefined));
    expect(await screen.findByText("Using 4 of 25 people, 6 of 15 computers, 0 of 1 server")).toBeInTheDocument();
    const growth = screen.getByRole("group", { name: "Growth, your current plan" });
    expect(within(growth).getByText("Up to 3 computers per person")).toBeInTheDocument();
    expect(within(growth).getByText("1 always-on server")).toBeInTheDocument();
    const starter = screen.getByRole("heading", { name: "Starter", level: 3 }).closest("[role=group]") as HTMLElement;
    expect(within(starter).getByText("1 computer per person")).toBeInTheDocument();
    expect(within(starter).queryByText(/server/)).not.toBeInTheDocument();
    await expectAccessible();
  });

  it("says in words why a plan change was refused", async () => {
    const refusal = Response.json({ detail: "Your plan allows up to 5 people. Remove someone or change your plan.", code: "plan_limit" }, { status: 409 });
    await start((p) => (p === "/billing/status" ? Response.json({ status: "active", plan: "growth" }) : p === "/billing/change-plan" ? refusal : undefined));
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Switch to Starter" }));
    await user.click(screen.getByRole("button", { name: "Yes, switch to Starter" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Your plan allows up to 5 people. Remove someone or change your plan.");
  });

  it("shows loading, then an error with retry", async () => {
    let fail = true;
    await start((p) => (p === "/billing/status" ? (fail ? Response.json({ detail: "Down" }, { status: 500 }) : Response.json({ status: "active", plan: "starter" })) : undefined));
    expect(await screen.findByRole("alert")).toHaveTextContent("Your plan didn't load");
    fail = false;
    await userEvent.setup().click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("heading", { name: /Starter.*Active/ })).toBeInTheDocument();
  });

  it("explains an account with no subscription", async () => {
    await start((p) => (p === "/billing/status" ? Response.json({ status: "none", plan: null }) : undefined));
    expect(await screen.findByRole("heading", { name: "No subscription" })).toBeInTheDocument();
  });

  it("keeps members out", async () => {
    await start(() => undefined, MEMBER);
    expect(await screen.findByRole("heading", { name: "Billing is for admins" })).toBeInTheDocument();
  });

  it("asks first, changes the plan, and says so", async () => {
    const { calls, user } = await start((p) => (p === "/billing/change-plan" ? Response.json({ token: "t2", plan: "starter" }) : active(p)));
    await user.click(await screen.findByRole("button", { name: "Switch to Starter" }));
    expect(calls.some((c) => c.path === "/billing/change-plan")).toBe(false);
    await user.click(screen.getByRole("button", { name: "Yes, switch to Starter" }));
    expect(await screen.findByText("Your plan is now Starter.")).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/billing/change-plan")?.body).toEqual({ plan: "starter" });
  });

  it("shows the cloud's refusal in its words and can be cancelled", async () => {
    const { user } = await start((p) => (p === "/billing/change-plan" ? Response.json({ detail: "No active subscription found." }, { status: 404 }) : active(p)));
    await user.click(await screen.findByRole("button", { name: "Switch to Starter" }));
    await user.click(screen.getByRole("button", { name: "Yes, switch to Starter" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("No active subscription found.");
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => { expect(screen.queryByRole("alert")).not.toBeInTheDocument(); });
  });

  describe("payment (Stripe test mode)", () => {
    const withPayment = (payment: object, extra: (p: string) => Response | undefined = () => undefined) => (p: string) =>
      p === "/billing/status" ? Response.json({ status: "active", plan: "growth", payment }) : extra(p);
    const configured = { state: "none", plan: null, renews_at: null, can_manage: false, configured: true };

    it("says it is test mode and that none is needed, and opens Checkout in the browser", async () => {
      const { calls, user, openExternal } = await start(withPayment(configured, (p) => (p === "/billing/stripe/checkout" ? Response.json({ url: "https://stripe.example/c" }) : undefined)));
      expect(await screen.findByText("TEST MODE")).toBeInTheDocument();
      expect(screen.getByText(/card 4242 4242 4242 4242, any future date, any code. No real money moves./)).toBeInTheDocument();
      expect(screen.getByText("No payment yet; the beta needs none")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Manage payment" })).not.toBeInTheDocument();
      await expectAccessible();
      await user.click(screen.getByRole("button", { name: "Add payment" }));
      await waitFor(() => { expect(openExternal).toHaveBeenCalledWith("https://stripe.example/c"); });
      expect(calls.find((c) => c.path === "/billing/stripe/checkout")?.body).toMatchObject({ plan: "growth" });
    });

    it("shows an active payment, opens the portal and locks plan changes", async () => {
      const { user, openExternal } = await start(
        withPayment({ state: "active", plan: "growth", renews_at: Date.UTC(2027, 0, 15, 12), can_manage: true, configured: true }, (p) => (p === "/billing/stripe/portal" ? Response.json({ url: "https://stripe.example/p" }) : undefined)),
      );
      expect(await screen.findByText(/Payment active, renews .*2027/)).toBeInTheDocument();
      expect(screen.getByText("Change your plan in the payment portal.")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Switch to Starter" })).toBeDisabled();
      expect(screen.queryByRole("button", { name: "Add payment" })).not.toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: "Manage payment" }));
      await waitFor(() => { expect(openExternal).toHaveBeenCalledWith("https://stripe.example/p"); });
    });

    it("says a failed card, and shows the cloud's words when Stripe can't be reached", async () => {
      const { user } = await start(
        withPayment({ state: "past_due", plan: "growth", renews_at: null, can_manage: true, configured: true }, (p) => (p === "/billing/stripe/portal" ? Response.json({ detail: "Payments are not set up yet." }, { status: 503 }) : undefined)),
      );
      expect(await screen.findByText("Payment failed: update your card")).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: "Manage payment" }));
      expect(await screen.findByRole("alert")).toHaveTextContent("Payments are not set up yet.");
    });

    it("hides the controls when payments are not configured", async () => {
      await start(withPayment({ ...configured, configured: false }));
      expect(await screen.findByText(/no billing for now/)).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Add payment" })).not.toBeInTheDocument();
    });

    it("says so after a cancelled return", async () => {
      window.history.pushState({}, "", "/workspace/billing?payment=cancelled");
      try {
        await start(withPayment(configured));
        expect(await screen.findByText("Payment cancelled. Nothing was charged.")).toBeInTheDocument();
      } finally { window.history.pushState({}, "", "/"); }
    });

    it("confirms after a successful return, looking again until the payment is active", async () => {
      window.history.pushState({}, "", "/workspace/billing?payment=success");
      let seen = 0;
      try {
        await start((p) => {
          if (p !== "/billing/status") return undefined;
          seen += 1;
          return Response.json({ status: "active", plan: "growth", payment: seen < 2 ? configured : { state: "active", plan: "growth", renews_at: null, can_manage: true, configured: true } });
        });
        expect(await screen.findByText("Thanks! Your payment is being confirmed.")).toBeInTheDocument();
        expect(await screen.findByText("Thanks! Your payment is active.", undefined, { timeout: 4000 })).toBeInTheDocument();
      } finally { window.history.pushState({}, "", "/"); }
    }, 10000);
  });
});
