// Workspace, Analytics, against a stubbed cloud.

import { webSession } from "@tidani/api";
import type { Platform } from "@tidani/platform";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Suspense } from "react";

import { ClientProvider, createClient } from "../src/client";
import { AnalyticsPage } from "../src/workspace/analytics";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const ADMIN = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };

const SUMMARY = {
  total_queries: 1284, successful: 1251, failed: 33, avg_duration_ms: 6200,
  per_user: { "ana@acme.example": { total: 900, successful: 880, failed: 20 }, "dev@acme.example": { total: 384, successful: 371, failed: 13 } },
  recent: [
    { id: 1, subject: "ana@acme.example", intent: null, outcome: "ok", successful: true, duration_ms: 900, ts: "2026-11-03T10:00:00Z" },
    { id: 2, subject: "dev@acme.example", intent: null, outcome: "timeout", successful: false, duration_ms: 30000, ts: "2026-11-03T10:01:00Z" },
  ],
};

const DAILY = [
  { day: "2026-11-01", total: 10, successful: 10, failed: 0 }, // Sunday
  { day: "2026-11-02", total: 71, successful: 66, failed: 5 },
  { day: "2026-11-03", total: 40, successful: 40, failed: 0 },
];

async function start(extra?: (method: string, path: string) => Response | undefined) {
  const calls: { method: string; path: string; range: string | null }[] = [];
  vi.stubGlobal("fetch", vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    const reply = (r: Response) => Promise.resolve(r);
    if (url.pathname === "/auth/refresh") return reply(Response.json({ token: "access", subject: "x", role: "member", account_restored: false }));
    if (url.pathname === "/auth/me") return reply(Response.json(ADMIN));
    calls.push({ method: request.method, path: url.pathname, range: url.searchParams.get("range") });
    const custom = extra?.(request.method, url.pathname);
    if (custom) return reply(custom);
    if (url.pathname === "/relay/metrics" && request.method === "GET") return reply(Response.json(SUMMARY));
    if (url.pathname === "/relay/metrics/daily") return reply(Response.json(DAILY));
    if (url.pathname === "/relay/metrics/by-team") return reply(Response.json([{ name: "Payroll", queries: 92 }, { name: "Finance", queries: 486 }]));
    if (url.pathname === "/relay/metrics/breakdown") return reply(Response.json({ topics: [{ topic: "invoices", count: 40 }], per_node: [] }));
    if (url.pathname === "/relay/metrics" && request.method === "DELETE") return reply(Response.json({ cleared: true }));
    return reply(Response.json({ detail: "Not Found" }, { status: 404 }));
  }));
  const platform: Platform = { kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: vi.fn() };
  await platform.session.restore();
  const client = createClient(platform);
  client.queries.setDefaultOptions({ queries: { retry: false, staleTime: 0 } });
  render(<ClientProvider client={client}><Suspense fallback={<p>Starting</p>}><AnalyticsPage /></Suspense></ClientProvider>);
  return { calls, user: userEvent.setup() };
}

afterEach(() => { cleanup(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });

describe("AnalyticsPage", () => {
  it("shows the headline numbers, teams, people and the reasons recent questions failed", async () => {
    await start();
    expect(await screen.findByText("Loading the numbers")).toBeInTheDocument();
    expect(await screen.findByText("1,284")).toBeInTheDocument();
    expect(screen.getByText("97.4%")).toBeInTheDocument();
    expect(screen.getByText("33")).toBeInTheDocument();
    expect(screen.getByText("6.2 s")).toBeInTheDocument();
    const teams = await screen.findByRole("list", { name: "By team, questions asked" });
    expect(within(teams).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["Finance486", "Payroll92"]);
    expect(screen.getByRole("list", { name: "By person, questions asked" })).toBeInTheDocument();
    expect(screen.getByText("Took too long")).toBeInTheDocument();
    expect(screen.getByText(/no question or answer is ever recorded/)).toBeInTheDocument();
    await expectAccessible();
  });

  it("charts questions per day, with the peak in words and a table", async () => {
    const { calls } = await start();
    expect(await screen.findByText(/^Peak: 71/)).toBeInTheDocument();
    expect(calls.some((c) => c.path === "/relay/metrics/daily" && c.range === "24h")).toBe(true);
    const table = screen.getByRole("table", { name: "Questions per day", hidden: true });
    expect(within(table).getAllByRole("row")).toHaveLength(4);
    expect(screen.getByText("View as table")).toBeInTheDocument();
  });

  it("says so when every day is zero, and retries a failed chart", async () => {
    let fail = true;
    const { user } = await start((_, p) => {
      if (p !== "/relay/metrics/daily") return undefined;
      if (fail) return Response.json({ detail: "boom" }, { status: 500 });
      return Response.json(DAILY.map((d) => ({ ...d, total: 0, successful: 0, failed: 0 })));
    });
    const retry = await screen.findByRole("button", { name: /try again|retry/i });
    fail = false;
    await user.click(retry);
    expect(await screen.findByText("No questions in this period.")).toBeInTheDocument();
  });

  it("asks again for another range", async () => {
    const { calls, user } = await start();
    await screen.findByText("1,284");
    await user.click(screen.getByRole("button", { name: "30 days" }));
    await waitFor(() => { expect(calls.some((c) => c.path === "/relay/metrics" && c.range === "30d")).toBe(true); });
    expect(screen.getByRole("button", { name: "30 days" })).toHaveAttribute("aria-pressed", "true");
  });

  it("says so when nobody asked anything", async () => {
    await start((m, p) => (p === "/relay/metrics" && m === "GET" ? Response.json({ ...SUMMARY, total_queries: 0, successful: 0, failed: 0, avg_duration_ms: null, per_user: {}, recent: [] }) : undefined));
    expect(await screen.findByRole("heading", { name: "No questions in this period" })).toBeInTheDocument();
  });

  it("offers a retry when the numbers fail", async () => {
    await start((m, p) => (p === "/relay/metrics" && m === "GET" ? Response.json({ detail: "x" }, { status: 500 }) : undefined));
    expect(await screen.findByText("The numbers didn't load")).toBeInTheDocument();
  });

  it("clears analytics only after confirming, then says so", async () => {
    const { calls, user } = await start();
    await screen.findByText("1,284");
    await user.click(screen.getByRole("button", { name: "Clear analytics…" }));
    expect(calls.some((c) => c.method === "DELETE")).toBe(false);
    await user.click(screen.getByRole("button", { name: "Keep them" }));
    expect(calls.some((c) => c.method === "DELETE")).toBe(false);
    await user.click(screen.getByRole("button", { name: "Clear analytics…" }));
    await user.click(screen.getByRole("button", { name: "Delete analytics" }));
    expect(await screen.findByText(/Analytics cleared/)).toBeInTheDocument();
    expect(calls.filter((c) => c.method === "DELETE")).toHaveLength(1);
  });

  it("shows why clearing failed", async () => {
    const { user } = await start((m) => (m === "DELETE" ? Response.json({ detail: "Only an admin can do that." }, { status: 403 }) : undefined));
    await screen.findByText("1,284");
    await user.click(screen.getByRole("button", { name: "Clear analytics…" }));
    await user.click(screen.getByRole("button", { name: "Delete analytics" }));
    expect(await screen.findByRole("alert")).toBeInTheDocument();
  });
});
