// Workspace, Activity, against a stubbed cloud.

import { webSession } from "@tidani/api";
import type { Platform } from "@tidani/platform";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Suspense } from "react";

import { ClientProvider, createClient } from "../src/client";
import { ActivityPage } from "../src/workspace/activity";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const ADMIN = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };

const event = (n: number, category = "security") => ({
  id: n, category, action: "a", detail: `Event number ${String(n)}`, actor: n % 2 ? "Priya Nair" : null, created_at: "2026-11-03T10:44:00Z",
});

type Handler = (query: URLSearchParams) => Response;

async function start(handler: Handler) {
  const queries: URLSearchParams[] = [];
  vi.stubGlobal("fetch", vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(new Request(input, init).url);
    if (url.pathname === "/auth/refresh") return Promise.resolve(Response.json({ token: "access", subject: "x", role: "member", account_restored: false }));
    if (url.pathname === "/auth/me") return Promise.resolve(Response.json(ADMIN));
    if (url.pathname === "/relay/logs") { queries.push(url.searchParams); return Promise.resolve(handler(url.searchParams)); }
    return Promise.resolve(Response.json({ detail: "Not Found" }, { status: 404 }));
  }));
  const platform: Platform = { kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: vi.fn(), };
  await platform.session.restore();
  const client = createClient(platform);
  client.queries.setDefaultOptions({ queries: { retry: false, staleTime: 0 } });
  render(<ClientProvider client={client}><Suspense fallback={<p>Starting</p>}><ActivityPage /></Suspense></ClientProvider>);
  return { queries, user: userEvent.setup() };
}

afterEach(() => { cleanup(); vi.useRealTimers(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });

describe("ActivityPage", () => {
  it("loads, then lists events with their kind and who, and says prompts are never shown", async () => {
    await start(() => Response.json([event(1), event(2, "query")]));
    expect(await screen.findByText("Loading activity")).toBeInTheDocument();
    expect((await screen.findAllByText("Event number 1")).length).toBeGreaterThan(0);
    expect(screen.getAllByText("Question").length).toBeGreaterThan(0);
    expect(screen.getAllByText("Priya Nair").length).toBeGreaterThan(0);
    expect(screen.getByText(/never the question or the answer/)).toBeInTheDocument();
    await expectAccessible();
  });

  it("filters by kind and searches after a pause", async () => {
    const { queries, user } = await start(() => Response.json([event(1)]));
    await screen.findAllByText("Event number 1");
    await user.click(screen.getByRole("button", { name: "Questions" }));
    await waitFor(() => { expect(queries.some((q) => q.get("category") === "query")).toBe(true); });
    await user.type(screen.getByRole("searchbox", { name: "Search events" }), "denver");
    await waitFor(() => { expect(queries.some((q) => q.get("search") === "denver")).toBe(true); });
    expect(queries.filter((q) => q.get("search") !== null)).toHaveLength(1);
  });

  it("shows more up to the cap, then says that is all it can list", async () => {
    const { queries, user } = await start((q) => Response.json(Array.from({ length: Number(q.get("limit")) }, (_, i) => event(i + 1))));
    await screen.findAllByText("Event number 1");
    await user.click(screen.getByRole("button", { name: "Show more" }));
    await waitFor(() => { expect(queries.some((q) => q.get("limit") === "150")).toBe(true); });
    await user.click(await screen.findByRole("button", { name: "Show more" }));
    await waitFor(() => { expect(queries.some((q) => q.get("limit") === "500")).toBe(true); });
    expect(await screen.findByText(/the most that can be listed/, undefined, { timeout: 5000 })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Show more" })).toBeNull();
  });

  it("keeps a \"Show more\" made before the search pause ends", async () => {
    // The clock stands still (zero-delay timeouts still run), so the click lands inside the
    // search pause that started on mount, as it can for a quick user or a busy machine.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const settle = async (done: () => boolean) => {
      for (let i = 0; i < 500 && !done(); i++) {
        await new Promise<void>((resolve) => { setImmediate(resolve); });
        await vi.advanceTimersByTimeAsync(0);
      }
    };
    const { queries } = await start((q) => Response.json(Array.from({ length: Number(q.get("limit")) }, (_, i) => event(i + 1))));
    await settle(() => screen.queryByRole("button", { name: "Show more" }) !== null);
    screen.getByRole("button", { name: "Show more" }).click();
    await settle(() => screen.queryByText(/Showing the latest 150 events/) !== null);
    await vi.advanceTimersByTimeAsync(1000);
    await settle(() => false);
    expect(screen.getByText(/Showing the latest 150 events/)).toBeInTheDocument();
    expect(queries.at(-1)?.get("limit")).toBe("150");
  });

  it("explains an empty list, and a failed load can be retried", async () => {
    let fail = true;
    await start(() => (fail ? Response.json({ detail: "boom" }, { status: 500 }) : Response.json([])));
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("Activity didn't load")).toBeInTheDocument();
    fail = false;
    await userEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("heading", { name: "Nothing has happened yet" })).toBeInTheDocument();
  });
});
