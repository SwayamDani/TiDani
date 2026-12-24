// Workspace, Computers: the admin's list, access form, log, restart, remove and routing.

import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from "@tanstack/react-router";
import { Suspense } from "react";

import { ClientProvider, createClient } from "../src/client";
import { ComputersAdminPage } from "../src/workspace/computers";
import { MAX_LINES } from "../src/workspace/computer-log";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const ADMIN = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };
const MEMBER = { ...ADMIN, email: "ana@acme.example", role: "user", clearance: "C", is_owner: false };

const NODES = [
  { name: "ana-laptop", status: "online", scope: "company", min_clearance: "A", owned_by_caller: true, description: "Ana's work files" },
  { name: "finance-box", status: "offline", scope: "team", min_clearance: "F", owned_by_caller: false, description: "" },
];

type Body = Record<string, unknown>;
type Handler = (request: { method: string; path: string; body: Body }) => Response | undefined;

class FakeSocket {
  static all: FakeSocket[] = [];
  readyState = 1;
  onopen: ((e: unknown) => void) | null = null;
  onmessage: ((e: { data: unknown }) => void) | null = null;
  onclose: ((e: { code: number; reason?: string }) => void) | null = null;
  closed: number | undefined;
  constructor(readonly url: string) { FakeSocket.all.push(this); }
  send() {}
  close(code?: number) { this.closed = code; }
  line(line: string) { act(() => { this.onmessage?.({ data: JSON.stringify({ type: "log_line", line }) }); }); }
  fail(code: string, message = "") { act(() => { this.onmessage?.({ data: JSON.stringify({ type: "error", code, message }) }); }); }
  end(code: number, reason?: string) { act(() => { this.onclose?.({ code, ...(reason === undefined ? {} : { reason }) }); }); }
}

const ROUTING = { mode: "shadow", live: false, profiled: 3, sessions: 214, recall: 0.96, warmth: 0, auditShare: 0.2 };

const serve = (extra: Handler = () => undefined): Handler => (r) => {
  const { path, method, body } = r;
  if (path === "/relay/nodes") return Response.json(NODES);
  if (path === "/relay/routing") return Response.json(method === "PUT" ? { ...ROUTING, mode: body["mode"], live: body["mode"] === "on", recall: null, sessions: 0 } : ROUTING);
  if (path === "/relay/nodes/ana-laptop/summary") return Response.json({ node_name: "ana-laptop", description: "Ana's work files", files: { ".pdf": 40, ".docx": 10 } });
  if (path === "/relay/nodes/finance-box/summary") return Response.json({ node_name: "finance-box", description: "", files: {} });
  return extra(r);
};

/** The page in a bare router, so its links have somewhere to point. */
function pageRouter() {
  const root = createRootRoute();
  const stub = (path: string) => createRoute({ getParentRoute: () => root, path, component: () => null });
  const index = createRoute({ getParentRoute: () => root, path: "/", component: ComputersAdminPage });
  return createRouter({
    routeTree: root.addChildren([index, stub("/knowledge/rules"), stub("/knowledge/this-computer"), stub("/workspace/billing")]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
}

async function start(handler: Handler, me: typeof ADMIN = ADMIN) {
  const calls: { method: string; path: string; body: unknown }[] = [];
  vi.stubGlobal("WebSocket", FakeSocket);
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    const body: unknown = request.method === "GET" ? null : await request.json().catch(() => null);
    calls.push({ method: request.method, path: url.pathname, body });
    if (url.pathname === "/auth/refresh") return Response.json({ token: "access", subject: "x", role: "member", account_restored: false });
    if (url.pathname === "/auth/me") return Response.json(me);
    return handler({ method: request.method, path: url.pathname, body: body as Body }) ?? Response.json({ detail: "Not Found" }, { status: 404 });
  }));
  const platform: Platform = { kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: vi.fn(), };
  await platform.session.restore();
  const client = createClient(platform);
  client.queries.setDefaultOptions({ queries: { retry: false, staleTime: 0 } });
  const view = render(<ClientProvider client={client}><Suspense fallback={<p>Starting</p>}><RouterProvider router={pageRouter()} /></Suspense></ClientProvider>);
  return { calls, user: userEvent.setup(), view };
}

const open = async (user: ReturnType<typeof userEvent.setup>, name: RegExp) => { await user.click(await screen.findByRole("button", { name })); };
const socket = async () => { await waitFor(() => { expect(FakeSocket.all.length).toBeGreaterThan(0); }); return FakeSocket.all[FakeSocket.all.length - 1] as FakeSocket; };

beforeAll(() => {
  // Radix's select needs these, which jsdom lacks.
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.setPointerCapture = () => undefined;
  Element.prototype.releasePointerCapture = () => undefined;
  Element.prototype.scrollIntoView = () => undefined;
});

afterEach(() => {
  cleanup();
  FakeSocket.all = [];
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const FLEET = [
  { name: "ana-laptop", status: "online", scope: "company", min_clearance: "A", owned_by_caller: false, kind: "computer", owner: "ana@acme.example", node_id: "n1" },
  { name: "ana-desktop", status: "offline", scope: "company", min_clearance: "A", owned_by_caller: false, kind: "computer", owner: "ana@acme.example", node_id: "n2" },
  { name: "office-server", status: "online", scope: "company", min_clearance: "A", owned_by_caller: false, kind: "server", owner: null, node_id: "n3" },
];
const fleetOnly: Handler = (r) => (r.path === "/relay/nodes" ? Response.json(FLEET) : serve()(r));

describe("servers and several computers", () => {
  it("badges each row, shows the owner or the workspace, and lists one person's several computers", async () => {
    await start(fleetOnly);
    const laptop = await screen.findByRole("button", { name: /ana-laptop/ });
    expect(within(laptop).getByText("Computer")).toBeInTheDocument();
    expect(within(laptop).getByText("ana@acme.example")).toBeInTheDocument();
    const desktop = screen.getByRole("button", { name: /ana-desktop/ });
    expect(within(desktop).getByText("ana@acme.example")).toBeInTheDocument();
    expect(within(desktop).getByText("Offline")).toBeInTheDocument();
    const server = screen.getByRole("button", { name: /office-server/ });
    expect(within(server).getByText("Server")).toBeInTheDocument();
    expect(within(server).getByText("Workspace")).toBeInTheDocument();
    await expectAccessible();
  });

  it("offers Add a server to admins only", async () => {
    const { view } = await start(fleetOnly);
    expect(await screen.findByRole("button", { name: "Add a server" })).toBeInTheDocument();
    view.unmount();
    cleanup();
    await start(fleetOnly, MEMBER);
    await screen.findByRole("button", { name: /ana-laptop/ });
    expect(screen.queryByRole("button", { name: "Add a server" })).not.toBeInTheDocument();
  });

  it("makes a key and shows the real commands once, each with a Copy button", async () => {
    const written: string[] = [];
    const { calls, user } = await start((r) =>
      r.path === "/relay/server-nodes/enroll-key" ? Response.json({ key: "KEY-123", expires_at: new Date(Date.now() + 15 * 60000 + 5000).toISOString() }) : fleetOnly(r));
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: (t: string) => { written.push(t); return Promise.resolve(); } } });
    await user.click(await screen.findByRole("button", { name: "Add a server" }));
    const dialog = await screen.findByRole("dialog", { name: "Add a server" });
    expect(within(dialog).getByText(/always-on computer that belongs to the workspace/)).toBeInTheDocument();
    await user.clear(within(dialog).getByLabelText("Server name"));
    await user.type(within(dialog).getByLabelText("Server name"), "office-box");
    await user.click(within(dialog).getByRole("button", { name: "Create setup key" }));
    expect(await within(dialog).findByLabelText("Command 1")).toHaveTextContent(`tidani-node-agent enroll --server-url ${API} --key KEY-123 --name office-box`);
    expect(within(dialog).getByLabelText("Command 2")).toHaveTextContent("tidani-node-agent sources add /path/to/folder");
    expect(within(dialog).getByLabelText("Command 3")).toHaveTextContent("tidani-node-agent install --system");
    expect(within(dialog).getByText(/works once and expires in about 15 minutes/)).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/relay/server-nodes/enroll-key")?.method).toBe("POST");
    await user.click(within(dialog).getByRole("button", { name: "Copy command 3" }));
    expect(written).toEqual(["tidani-node-agent install --system"]);
    await expectAccessible();
    await user.click(within(dialog).getByRole("button", { name: "Done" }));
    await user.click(await screen.findByRole("button", { name: "Add a server" }));
    expect(screen.queryByText(/KEY-123/)).not.toBeInTheDocument();
  });

  it("says in words when the plan has no servers, with a link to Billing", async () => {
    const { user } = await start((r) =>
      r.path === "/relay/server-nodes/enroll-key" ? Response.json({ detail: "Servers need Growth", code: "plan_limit" }, { status: 409 })
        : r.path === "/billing/status" ? Response.json({ status: "active", plan: "starter", limits: { people: 5, computers: 3, per_person: 1, servers: 0 }, usage: { people: 1, computers: 1, servers: 0 } })
        : fleetOnly(r));
    await user.click(await screen.findByRole("button", { name: "Add a server" }));
    const dialog = await screen.findByRole("dialog", { name: "Add a server" });
    await waitFor(() => { expect(within(dialog).getByRole("button", { name: "Create setup key" })).toBeEnabled(); });
    await user.click(within(dialog).getByRole("button", { name: "Create setup key" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("Servers are part of the Growth plan.");
    expect(within(dialog).getByRole("link", { name: "See plans in Billing" })).toBeInTheDocument();
  });

  it("names the plan's server count when it is used up", async () => {
    const { user } = await start((r) =>
      r.path === "/relay/server-nodes/enroll-key" ? Response.json({ detail: "x", code: "plan_limit" }, { status: 409 })
        : r.path === "/billing/status" ? Response.json({ status: "active", plan: "growth", limits: { people: 25, computers: 15, per_person: 3, servers: 1 }, usage: { people: 1, computers: 1, servers: 1 } })
        : fleetOnly(r));
    await user.click(await screen.findByRole("button", { name: "Add a server" }));
    const dialog = await screen.findByRole("dialog", { name: "Add a server" });
    await user.click(within(dialog).getByRole("button", { name: "Create setup key" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("Your plan allows 1 server");
  });

  it("lets an admin remove a server, naming it a server", async () => {
    const { user, calls } = await start((r) => (r.path === "/relay/nodes/office-server/remove" ? Response.json({ success: true, notified: false }) : fleetOnly(r)));
    await user.click(await screen.findByRole("button", { name: /office-server/ }));
    await user.click(await screen.findByRole("button", { name: "Remove…" }));
    expect(await screen.findByRole("dialog", { name: "Remove server office-server?" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Remove server" }));
    await waitFor(() => { expect(calls.some((c) => c.path === "/relay/nodes/office-server/remove")).toBe(true); });
  });
});

describe("ComputersAdminPage", () => {
  it("loads, then lists each computer with status, scope and owner", async () => {
    await start(serve());
    expect(await screen.findByText("Loading your computers")).toBeInTheDocument();
    const mine = await screen.findByRole("button", { name: /ana-laptop/ });
    expect(within(mine).getByText("Yours")).toBeInTheDocument();
    expect(within(mine).getByText("Online")).toBeInTheDocument();
    const other = screen.getByRole("button", { name: /finance-box/ });
    expect(within(other).getByText("Members of its teams, at level F or higher")).toBeInTheDocument();
    await expectAccessible();
  });

  it("explains an empty workspace and points to the desktop app", async () => {
    await start((r) => (r.path === "/relay/nodes" ? Response.json([]) : serve()(r)));
    expect(await screen.findByRole("heading", { name: "No computers yet" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Share this computer" })).toBeInTheDocument();
  });

  it("offers a retry when the list fails", async () => {
    let fail = true;
    const { user } = await start((r) => (r.path === "/relay/nodes" && fail ? Response.json({ detail: "Boom" }, { status: 500 }) : serve()(r)));
    expect(await screen.findByRole("alert")).toHaveTextContent("didn't load");
    fail = false;
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("button", { name: /ana-laptop/ })).toBeInTheDocument();
  });

  it("opens a detail with Back on a narrow screen", async () => {
    const { user } = await start(serve());
    await open(user, /ana-laptop/);
    expect(await screen.findByRole("heading", { name: "ana-laptop" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Back to computers" }));
    expect(screen.queryByRole("heading", { name: "ana-laptop" })).not.toBeInTheDocument();
  });

  it("shows what it holds and the description", async () => {
    const { user } = await start(serve());
    await open(user, /ana-laptop/);
    expect(await screen.findByText("Ana's work files")).toBeInTheDocument();
    expect(await screen.findByText("50 files you can read, by type.")).toBeInTheDocument();
  });

  it("saves only what changed in the access form and keeps Save off until it is dirty", async () => {
    const { user, calls } = await start(serve(({ path, method, body }) =>
      path === "/relay/nodes/ana-laptop/access" && method === "PUT" ? Response.json({ node_name: "ana-laptop", scope: body["scope"], min_clearance: "A" }) : undefined));
    await open(user, /ana-laptop/);
    const save = await screen.findByRole("button", { name: "Save changes" });
    expect(save).toBeDisabled();
    await user.click(screen.getByRole("combobox", { name: "Who can use it" }));
    await user.click(await screen.findByRole("option", { name: "Only teams that hold it" }));
    expect(screen.getByText("You have changes that are not saved.")).toBeInTheDocument();
    await user.click(save);
    await waitFor(() => { expect(calls.find((c) => c.path.endsWith("/access"))?.body).toEqual({ scope: "team" }); });
  });

  it("says in words when the cloud refuses an access change", async () => {
    const { user } = await start(serve(({ path }) =>
      path.endsWith("/access") ? Response.json({ detail: "You cannot set a node's floor above your own position" }, { status: 403 }) : undefined));
    await open(user, /ana-laptop/);
    await user.click(await screen.findByRole("combobox", { name: "Who can use it" }));
    await user.click(await screen.findByRole("option", { name: "Only teams that hold it" }));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("above your own position");
  });

  it("streams the log, keeping the last lines only", async () => {
    const { user } = await start(serve());
    await open(user, /ana-laptop/);
    const ws = await socket();
    expect(ws.url).toBe("wss://api.example/relay/nodes/ana-laptop/logs");
    for (let i = 0; i < MAX_LINES + 5; i++) ws.line(`line ${String(i)}`);
    const log = screen.getByRole("log");
    expect(log.textContent.split("\n")).toHaveLength(MAX_LINES);
    expect(log).toHaveTextContent(`line ${String(MAX_LINES + 4)}`);
    expect(log).not.toHaveTextContent(/line 4\b/);
  });

  it("explains an offline computer's log and lets the person reconnect", async () => {
    const { user } = await start(serve());
    await open(user, /ana-laptop/);
    const ws = await socket();
    ws.fail("node_offline", "Node is offline");
    expect(await screen.findByText(/This computer is offline, so there is no log/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Reconnect" }));
    await waitFor(() => { expect(FakeSocket.all).toHaveLength(2); });
    expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  });

  it("says a refused watch in words", async () => {
    const { user } = await start(serve());
    await open(user, /ana-laptop/);
    const ws = await socket();
    ws.end(4003);
    expect(await screen.findByText(/You can't watch this computer's log/)).toBeInTheDocument();
  });

  it("closes the log when the page goes away, and has no log for an offline computer", async () => {
    const { user, view } = await start(serve());
    await open(user, /finance-box/);
    expect(await screen.findByText(/so there is no live log/)).toBeInTheDocument();
    expect(FakeSocket.all).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Back to computers" }));
    await open(user, /ana-laptop/);
    const ws = await socket();
    view.unmount();
    expect(ws.closed).toBe(1000);
  });

  it("restarts a computer", async () => {
    const { user, calls } = await start(serve(({ path }) => (path.endsWith("/restart") ? Response.json({ success: true }) : undefined)));
    await open(user, /ana-laptop/);
    await user.click(await screen.findByRole("button", { name: "Restart" }));
    expect(await screen.findByText(/Restart requested/)).toBeInTheDocument();
    expect(calls.some((c) => c.method === "POST" && c.path === "/relay/nodes/ana-laptop/restart")).toBe(true);
  });

  it("confirms before removing, says the files stay, and drops it from the list", async () => {
    let removed = false;
    const { user, calls } = await start((r) => {
      if (r.path === "/relay/nodes") return Response.json(removed ? NODES.slice(1) : NODES);
      if (r.path.endsWith("/remove")) { removed = true; return Response.json({ success: true, notified: true }); }
      return serve()(r);
    });
    await open(user, /ana-laptop/);
    await user.click(await screen.findByRole("button", { name: "Remove…" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("Its files stay on the computer");
    expect(calls.some((c) => c.path.endsWith("/remove"))).toBe(false);
    await user.click(within(dialog).getByRole("button", { name: "Remove computer" }));
    await waitFor(() => { expect(screen.queryByRole("button", { name: /ana-laptop/ })).not.toBeInTheDocument(); });
    expect(calls.some((c) => c.method === "POST" && c.path === "/relay/nodes/ana-laptop/remove")).toBe(true);
  });

  it("shows routing, with the shadow results, and switches it on", async () => {
    const { user, calls } = await start(serve());
    expect(await screen.findByText("Shadow results so far: right computer picked in 96% of 214 questions. 3 computers profiled.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Shadow" })).toHaveAttribute("aria-pressed", "true");
    await user.click(screen.getByRole("button", { name: "On" }));
    expect(await screen.findByText(/Routing is live/)).toBeInTheDocument();
    expect(screen.getByText(/Routing from the start: asking a wider set of computers while it checks itself \(0% checked\)\./)).toBeInTheDocument();
    expect(screen.queryByText(/No shadow results yet/)).not.toBeInTheDocument();
    expect(calls.find((c) => c.method === "PUT" && c.path === "/relay/routing")?.body).toEqual({ mode: "on" });
  });

  it("shows how far the warm-up has got, then the recall once settled", async () => {
    const { routingSummary } = await import("../src/workspace/computer-routing");
    const on = { mode: "on" as const, live: true, profiled: 3, sessions: 214, recall: 0.97, auditShare: 0.1 };
    expect(routingSummary({ ...on, warmth: 0.42 })).toContain("(42% checked)");
    expect(routingSummary({ ...on, warmth: 1 })).toBe("Routing is settled: right computer picked in 97% of 214 questions. 3 computers profiled.");
    expect(routingSummary({ ...on, live: false, warmth: 0 })).toContain("switched itself off");
  });

  it("gives a member only their own computer's parts, with no routing, access or remove", async () => {
    const { user } = await start(serve(), MEMBER);
    await screen.findByRole("button", { name: /ana-laptop/ });
    expect(screen.queryByText("Question routing")).not.toBeInTheDocument();
    await open(user, /ana-laptop/);
    expect(await screen.findByRole("button", { name: "Restart" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Remove…" })).not.toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "Who can use it" })).not.toBeInTheDocument();
  });
});
