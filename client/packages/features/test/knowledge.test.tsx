// The Knowledge screens: Computers, Access rules and Google Drive, against a stubbed cloud.

import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Suspense, type ReactElement } from "react";

import { ClientProvider, createClient } from "../src/client";
import { ComputersPage } from "../src/knowledge/computers";
import { DrivePage } from "../src/knowledge/drive";
import { RulesPage } from "../src/knowledge/rules";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const ADMIN = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };
const MEMBER = { ...ADMIN, email: "ana@acme.example", role: "user", clearance: "C", is_owner: false };

const NODES = [
  { name: "ana-laptop", status: "online", scope: "company", min_clearance: "A", owned_by_caller: true, description: "Ana's work files" },
  { name: "finance-box", status: "offline", scope: "team", min_clearance: "F", owned_by_caller: false, description: "" },
];

type Body = Record<string, unknown> & { description: string; level: string | null };
type Handler = (request: { method: string; path: string; query: URLSearchParams; body: Body }) => Response | undefined;
interface Setup { me?: typeof ADMIN; handler: Handler; platform?: Partial<Platform> }

async function start(page: ReactElement, setup: Setup) {
  const calls: { method: string; path: string; body: unknown }[] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    const body: unknown = request.method === "GET" ? null : await request.json().catch(() => null);
    calls.push({ method: request.method, path: url.pathname, body });
    if (url.pathname === "/auth/refresh") return Response.json({ token: "access", subject: "x", role: "member", account_restored: false });
    if (url.pathname === "/auth/me") return Response.json(setup.me ?? ADMIN);
    return setup.handler({ method: request.method, path: url.pathname, query: url.searchParams, body: body as Body }) ?? Response.json({ detail: "Not Found" }, { status: 404 });
  }));
  const open = vi.fn<(url: string) => void>();
  const platform: Platform = {
    kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: open, ...setup.platform,
  };
  await platform.session.restore();
  const client = createClient(platform);
  // No retries, so an error shows at once.
  client.queries.setDefaultOptions({ queries: { retry: false, staleTime: 0 } });
  render(<ClientProvider client={client}><Suspense fallback={<p>Starting</p>}>{page}</Suspense></ClientProvider>);
  return { calls, platform, open, user: userEvent.setup(), client };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("ComputersPage", () => {
  const serve = (summary?: () => Response): Handler => ({ path, method, body }) => {
    if (path === "/relay/nodes") return Response.json(NODES);
    if (path === "/relay/nodes/ana-laptop/summary") return summary?.() ?? Response.json({ node_name: "ana-laptop", description: "Ana's work files", files: { ".pdf": 40, ".docx": 10, ".md": 0 } });
    if (path === "/relay/nodes/ana-laptop/description" && method === "PUT") return Response.json({ node_name: "ana-laptop", description: body.description });
    return undefined;
  };

  it("shows a loading state, then each computer with its status, who may use it and whether it is yours", async () => {
    await start(<ComputersPage />, { handler: serve() });
    expect(await screen.findByText("Loading your computers")).toBeInTheDocument();
    const mine = await screen.findByRole("button", { name: /ana-laptop/ });
    expect(within(mine).getByText("Yours")).toBeInTheDocument();
    expect(within(mine).getByText("Online")).toBeInTheDocument();
    expect(within(mine).getByText("Everyone in the workspace")).toBeInTheDocument();
    const other = screen.getByRole("button", { name: /finance-box/ });
    expect(within(other).getByText("Offline")).toBeInTheDocument();
    expect(within(other).getByText("Members of its teams, at level F or higher")).toBeInTheDocument();
    await expectAccessible();
  });

  it("explains an empty workspace", async () => {
    await start(<ComputersPage />, { handler: ({ path }) => (path === "/relay/nodes" ? Response.json([]) : undefined) });
    expect(await screen.findByRole("heading", { name: "No computers yet" })).toBeInTheDocument();
  });

  it("says when the computers didn't load, and tries again", async () => {
    let fail = true;
    const { user } = await start(<ComputersPage />, { handler: ({ path }) => (path === "/relay/nodes" ? (fail ? Response.json({ detail: "Nope" }, { status: 400 }) : Response.json(NODES)) : undefined) });
    expect(await screen.findByRole("alert")).toHaveTextContent("Your computers didn't load");
    fail = false;
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("button", { name: /ana-laptop/ })).toBeInTheDocument();
  });

  it("shows counts by file type, largest first, and says it shows counts only", async () => {
    const { user } = await start(<ComputersPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    const items = await screen.findAllByRole("listitem");
    const rows = items.filter((li) => /^\.(pdf|docx|md)/.test(li.textContent));
    expect(rows.map((r) => r.textContent)).toEqual([".pdf40", ".docx10"]);
    expect(screen.getByText("50 files you can read, by type.")).toBeInTheDocument();
    expect(screen.getByText(/You see counts only/)).toBeInTheDocument();
    expect(screen.getByText("Ana's work files")).toBeInTheDocument();
  });

  it("lets an admin edit the description, with a counter and a limit of 500", async () => {
    const { user, calls } = await start(<ComputersPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Edit description" }));
    const box = screen.getByRole("textbox", { name: "Description" });
    expect(screen.getByText(/16 of 500 characters/)).toBeInTheDocument();
    await user.clear(box);
    await user.type(box, "Shared drive");
    expect(screen.getByText(/12 of 500 characters/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => { expect(calls.find((c) => c.method === "PUT")?.body).toEqual({ description: "Shared drive" }); });
    expect(await screen.findByText("Description saved.")).toBeInTheDocument();
  });

  it("stops a description over 500 characters", async () => {
    const { user } = await start(<ComputersPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Edit description" }));
    const box = screen.getByRole("textbox", { name: "Description" });
    await user.clear(box);
    await user.click(box);
    await user.paste("x".repeat(501));
    expect(screen.getByText(/501 of 500 characters. Shorten it to save./)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("gives a member no edit button on a computer that isn't theirs, and no summary above their level", async () => {
    const { user } = await start(<ComputersPage />, {
      me: MEMBER,
      handler: serve(() => Response.json({ node_name: "ana-laptop", description: "Hi", files: { ".pdf": 1 } })),
    });
    await user.click(await screen.findByRole("button", { name: /finance-box/ }));
    expect(await screen.findByText("You don't have access to see what this computer holds.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /description/i })).not.toBeInTheDocument();
  });

  it("lets a member edit the description of their own computer only when they own it", async () => {
    const { user } = await start(<ComputersPage />, { me: MEMBER, handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    expect(await screen.findByRole("button", { name: "Edit description" })).toBeInTheDocument();
  });

  it("lets a person remove their own computer, after asking, and not someone else's", async () => {
    const { user, calls } = await start(<ComputersPage />, { handler: ({ path, method }) => {
      if (path === "/relay/nodes/ana-laptop/remove" && method === "POST") return Response.json({ success: true, notified: true });
      return serve()({ path, method } as never);
    } });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Remove…" }));
    expect(calls.some((c) => c.path.endsWith("/remove"))).toBe(false);
    await user.click(screen.getByRole("button", { name: "Remove computer" }));
    await waitFor(() => { expect(calls.some((c) => c.path === "/relay/nodes/ana-laptop/remove" && c.method === "POST")).toBe(true); });
    await waitFor(() => { expect(screen.queryByRole("dialog")).toBeNull(); });
    await user.click(await screen.findByRole("button", { name: /finance-box/ }));
    expect(screen.queryByRole("button", { name: "Remove…" })).toBeNull();
  });

  it("reports a summary that didn't load", async () => {
    const { user } = await start(<ComputersPage />, { handler: serve(() => Response.json({ detail: "Down" }, { status: 400 })) });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("This computer's files didn't load");
  });
});

describe("RulesPage", () => {
  const RULES = {
    version: 4,
    applied: { version: 4, reported_at: 1_700_000_000_000, retag: null },
    entries: [
      { path: "Finance/budget.xlsx", path_kind: "file", line_start: 0, line_end: 0, level: "D", updated_by: "owner@acme.example", updated_at: "2026-10-01T10:00:00Z" },
      { path: "Old/plans", path_kind: "prefix", line_start: 0, line_end: 0, level: "C", updated_by: "owner@acme.example", updated_at: null },
      { path: "notes.txt", path_kind: "file", line_start: 5, line_end: 9, level: "B", updated_by: "deleted account", updated_at: null },
    ],
    unmatched: ["Old/plans/"],
  };
  const serve = (): Handler => ({ path, method, body }) => {
    if (path === "/relay/nodes") return Response.json(NODES);
    if (path === "/relay/nodes/ana-laptop/classifications" && method === "GET") return Response.json(RULES);
    if (path === "/relay/nodes/ana-laptop/classifications" && method === "POST") return Response.json({ ...RULES, version: 5, entries: RULES.entries.slice(body.level === null ? 1 : 0) });
    if (path === "/relay/nodes/ana-laptop/classifications/history") {
      return Response.json({ history: [{ id: 1, path: "Finance/budget.xlsx", line_start: 0, line_end: 0, action: "update", old_level: "C", new_level: "D", version: 4, actor: "owner@acme.example", created_at: "2026-10-01T10:00:00Z" }] });
    }
    return undefined;
  };

  it("tells a member this isn't for them, without asking the cloud for rules", async () => {
    const { calls } = await start(<RulesPage />, { me: MEMBER, handler: serve() });
    expect(await screen.findByRole("heading", { name: "Access rules are for admins" })).toBeInTheDocument();
    expect(calls.some((c) => c.path.includes("classifications"))).toBe(false);
  });

  it("lists an admin's rules, and warns about a rule that matches no file", async () => {
    const { user } = await start(<RulesPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    expect(await screen.findByText("Finance/budget.xlsx")).toBeInTheDocument();
    expect(screen.getByText("Level D")).toBeInTheDocument();
    expect(screen.getByText("This file · Lines 5–9")).toBeInTheDocument();
    expect(screen.getByText("This folder and everything in it · Whole file")).toBeInTheDocument();
    const warnings = screen.getAllByText(/The file is still readable by everyone/);
    expect(warnings).toHaveLength(1);
    expect(warnings[0]?.closest("li")).toHaveTextContent("Old/plans");
    await expectAccessible();
  });

  it("explains a computer with no rules yet", async () => {
    const { user } = await start(<RulesPage />, {
      handler: ({ path }) => (path === "/relay/nodes" ? Response.json(NODES) : path.endsWith("/classifications") ? Response.json({ version: 0, entries: [], unmatched: [] }) : undefined),
    });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    expect(await screen.findByRole("heading", { name: "No rules on this computer" })).toBeInTheDocument();
  });

  it("says when the rules didn't load", async () => {
    const { user } = await start(<RulesPage />, {
      handler: ({ path }) => (path === "/relay/nodes" ? Response.json(NODES) : Response.json({ detail: "Admin role required" }, { status: 403 })),
    });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The rules didn't load");
    expect(screen.getByRole("alert")).toHaveTextContent("Admin role required");
  });

  it("adds a rule for a line range", async () => {
    const { user, calls } = await start(<RulesPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Add a rule" }));
    await user.type(screen.getByRole("textbox", { name: "Path" }), " HR/pay.csv ");
    await user.type(screen.getByRole("textbox", { name: "First line (optional)" }), "2");
    await user.type(screen.getByRole("textbox", { name: "Last line (optional)" }), "30");
    await user.click(screen.getByRole("button", { name: "Save rule" }));
    await waitFor(() => { expect(calls.filter((c) => c.method === "POST" && c.path.includes("/classifications"))).toHaveLength(1); });
    expect(calls.find((c) => c.method === "POST" && c.path.includes("/classifications"))?.body).toEqual({ path: "HR/pay.csv", path_kind: "file", line_start: 2, line_end: 30, level: "B", expected_version: 4 });
    expect(await screen.findByText("Rule saved.")).toBeInTheDocument();
  });

  it("checks the form before sending anything", async () => {
    const { user, calls } = await start(<RulesPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Add a rule" }));
    await user.click(screen.getByRole("button", { name: "Save rule" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Enter the path");
    await user.type(screen.getByRole("textbox", { name: "Path" }), "a.txt");
    await user.type(screen.getByRole("textbox", { name: "First line (optional)" }), "4");
    await user.click(screen.getByRole("button", { name: "Save rule" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("both the first and last line");
    expect(calls.some((c) => c.method === "POST" && c.path.includes("/classifications"))).toBe(false);
  });

  it("shows the cloud's refusal when a rule is rejected", async () => {
    const handler = serve();
    const { user } = await start(<RulesPage />, {
      handler: (r) => (r.method === "POST" ? Response.json({ detail: ".xlsx files are classified as a whole file." }, { status: 400 }) : handler(r)),
    });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Add a rule" }));
    await user.type(screen.getByRole("textbox", { name: "Path" }), "a.xlsx");
    await user.click(screen.getByRole("button", { name: "Save rule" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(".xlsx files are classified as a whole file.");
  });

  it("asks before removing a rule, then removes it", async () => {
    const { user, calls } = await start(<RulesPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Remove the rule for Finance/budget.xlsx" }));
    expect(calls.some((c) => c.method === "POST" && c.path.includes("/classifications"))).toBe(false);
    await user.click(screen.getByRole("button", { name: "Keep it" }));
    await user.click(screen.getByRole("button", { name: "Remove the rule for Finance/budget.xlsx" }));
    await user.click(screen.getByRole("button", { name: "Remove rule" }));
    await waitFor(() => { expect(calls.find((c) => c.method === "POST" && c.path.includes("/classifications"))?.body).toEqual({ path: "Finance/budget.xlsx", path_kind: "file", line_start: 0, line_end: 0, level: null, expected_version: 4 }); });
    expect(await screen.findByText("Rule removed.")).toBeInTheDocument();
    expect(screen.queryByText("Finance/budget.xlsx")).not.toBeInTheDocument();
  });

  it("changes a rule's level in place, keeping its path and lines", async () => {
    const { user, calls } = await start(<RulesPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await user.click(await screen.findByRole("button", { name: "Change level of notes.txt" }));
    expect(screen.getByRole("textbox", { name: "Path" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Save rule" }));
    await waitFor(() => { expect(calls.find((c) => c.method === "POST" && c.path.includes("/classifications"))?.body).toEqual({ path: "notes.txt", path_kind: "file", line_start: 5, line_end: 9, level: "B", expected_version: 4 }); });
  });

  describe("whether the computer has put the rules into effect", () => {
    const WARNING = /Your latest change isn't in effect on ana-laptop yet/;
    const retag = (over: Record<string, unknown> = {}) => ({ in_progress: true, done: 5, total: 20, target_version: 4, failed: false, ...over });
    /** Serves the rules as `now()` says, counting how often they were asked for. */
    const applying = (now: () => Record<string, unknown>, extra?: Handler, nodes: unknown = NODES) => {
      const gets = { count: 0 };
      const handler: Handler = (r) => {
        if (r.path === "/relay/nodes") return Response.json(nodes);
        if (r.path === "/relay/nodes/ana-laptop/classifications" && r.method === "GET") { gets.count += 1; return Response.json({ ...RULES, ...now() }); }
        return extra?.(r);
      };
      return { gets, handler };
    };
    const open = async (handler: Handler) => {
      const started = await start(<RulesPage />, { handler });
      await started.user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
      await screen.findByText("Finance/budget.xlsx");
      return started;
    };

    it("shows nothing at rest when the computer is caught up, and does not poll", async () => {
      const { handler, gets } = applying(() => ({}));
      await open(handler);
      expect(screen.queryByRole("note")).not.toBeInTheDocument();
      expect(screen.queryByText(/Applying your changes/)).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Apply now" })).not.toBeInTheDocument();
      await new Promise((r) => setTimeout(r, 2600));
      expect(gets.count).toBe(1);
    }, 10_000);

    it("shows no warning for a computer with no rules at version 0", async () => {
      const { handler } = applying(() => ({ version: 0, entries: [], unmatched: [], applied: { version: null, reported_at: null, retag: null } }));
      const { user } = await start(<RulesPage />, { handler });
      await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
      await screen.findByRole("heading", { name: "No rules on this computer" });
      expect(screen.queryByRole("note")).not.toBeInTheDocument();
    });

    it("shows the progress while the computer re-tags its files", async () => {
      const { handler } = applying(() => ({ applied: { version: 3, reported_at: 1, retag: retag() } }));
      await open(handler);
      expect(screen.getByText("Applying your changes: 25%").closest("[role=status]")).not.toBeNull();
      expect(screen.getByRole("progressbar", { name: "Applying your changes" })).toHaveAttribute("value", "25");
      expect(screen.queryByRole("note")).not.toBeInTheDocument();
      await expectAccessible();
    });

    it("says it is applying, without a percent, when the total is not known yet", async () => {
      const { handler } = applying(() => ({ applied: { version: 3, reported_at: 1, retag: retag({ done: 0, total: 0 }) } }));
      await open(handler);
      expect(screen.getByText("Applying your changes…")).toBeInTheDocument();
      expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
    });

    it("reports a retag that ran into a problem", async () => {
      const { handler } = applying(() => ({ applied: { version: 3, reported_at: 1, retag: retag({ in_progress: false, failed: true }) } }));
      await open(handler);
      expect(screen.getByRole("alert")).toHaveTextContent("Applying your changes ran into a problem on this computer. It will try again.");
    });

    it("warns that the latest change is not in effect yet on a computer that is online", async () => {
      const { handler } = applying(() => ({ applied: { version: 3, reported_at: 1, retag: null } }));
      await open(handler);
      const note = screen.getByRole("note");
      expect(note).toHaveTextContent("Your latest change isn't in effect on ana-laptop yet. It applies on its own within moments; if the computer is offline it applies when it is back online. To do it now, press the button.");
      expect(within(note).getByRole("button", { name: "Apply now" })).toBeInTheDocument();
      await expectAccessible();
    });

    it("warns the same when the computer never reported a version", async () => {
      const { handler } = applying(() => ({ applied: { version: null, reported_at: null, retag: null } }));
      await open(handler);
      expect(screen.getByRole("note")).toHaveTextContent(WARNING);
    });

    it("says the change waits for the computer when it is offline", async () => {
      const offline = NODES.map((n) => (n.name === "ana-laptop" ? { ...n, status: "offline" } : n));
      const { handler } = applying(() => ({ applied: { version: 3, reported_at: 1, retag: null } }), undefined, offline);
      await open(handler);
      const note = screen.getByRole("note");
      expect(note).toHaveTextContent("ana-laptop is offline, so it applies when it is back online.");
      expect(note).not.toHaveTextContent("within moments");
    });

    it("apply now: tells the person the computer is offline when nothing was sent", async () => {
      const { handler } = applying(() => ({ applied: { version: 3, reported_at: 1, retag: null } }), ({ path, method }) =>
        path.endsWith("/classifications/apply") && method === "POST" ? Response.json({ pushed: false, reason: "offline" }) : undefined);
      const { user, calls } = await open(handler);
      await user.click(screen.getByRole("button", { name: "Apply now" }));
      expect(await screen.findByText("ana-laptop is offline. The change applies as soon as it reconnects.")).toBeInTheDocument();
      expect(screen.getByText(/is offline\. The change applies as soon/).closest("[role=status]")).not.toBeNull();
      expect(calls.filter((c) => c.method === "POST" && c.path === "/relay/nodes/ana-laptop/classifications/apply")).toHaveLength(1);
    });

    it("apply now: says it was sent and keeps polling until the computer has caught up", async () => {
      let applied = 3;
      const { handler, gets } = applying(() => ({ applied: { version: applied, reported_at: 1, retag: null } }), ({ path, method }) => {
        if (path.endsWith("/classifications/apply") && method === "POST") { applied = 4; return Response.json({ pushed: true }); }
        return undefined;
      });
      const { user } = await open(handler);
      await user.click(screen.getByRole("button", { name: "Apply now" }));
      expect(await screen.findByText("Sent. This can take a minute.")).toBeInTheDocument();
      // The next look finds it applied: the warning goes away and polling stops.
      await waitFor(() => { expect(screen.queryByRole("note")).not.toBeInTheDocument(); }, { timeout: 4000 });
      expect(screen.queryByText("Sent. This can take a minute.")).not.toBeInTheDocument();
      const seen = gets.count;
      await new Promise((r) => setTimeout(r, 2600));
      expect(gets.count).toBe(seen);
    }, 15_000);

    it("shows the cloud's refusal when apply now is not allowed", async () => {
      const { handler } = applying(() => ({ applied: { version: 3, reported_at: 1, retag: null } }), ({ path, method }) =>
        path.endsWith("/classifications/apply") && method === "POST" ? Response.json({ detail: "Admin role required" }, { status: 403 }) : undefined);
      const { user } = await open(handler);
      await user.click(screen.getByRole("button", { name: "Apply now" }));
      expect(await screen.findByRole("alert")).toHaveTextContent("Admin role required");
    });

    it("looks again every couple of seconds while changes are being applied, and stops once done", async () => {
      const { handler, gets } = applying(() => (gets.count < 3
        ? { applied: { version: 3, reported_at: 1, retag: retag() } }
        : { applied: { version: 4, reported_at: 2, retag: null } }));
      await open(handler);
      await waitFor(() => { expect(gets.count).toBe(3); }, { timeout: 6000 });
      await waitFor(() => { expect(screen.queryByText(/Applying your changes/)).not.toBeInTheDocument(); });
      await new Promise((r) => setTimeout(r, 2600));
      expect(gets.count).toBe(3);
    }, 20_000);
  });

  describe("when someone else changed the rules first", () => {
    const THEIRS = { version: 6, entries: [{ path: "Their/new.txt", path_kind: "file", line_start: 0, line_end: 0, level: "E", updated_by: "dan@acme.example", updated_at: null }], unmatched: [] };
    const conflict = (): Handler => {
      const base = serve();
      return (r) => (r.method === "POST" && r.path.endsWith("/classifications")
        ? Response.json({ detail: "The rules changed since you loaded them; nothing was saved.", current: THEIRS }, { status: 409 })
        : base(r));
    };
    const NOTICE = /Someone else changed these rules just now\. Here are the current ones; your change wasn't saved/;

    it("replaces the list with the current rules, says so, and closes the form", async () => {
      const { user } = await start(<RulesPage />, { handler: conflict() });
      await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
      await user.click(await screen.findByRole("button", { name: "Add a rule" }));
      await user.type(screen.getByRole("textbox", { name: "Path" }), "mine.txt");
      await user.click(screen.getByRole("button", { name: "Save rule" }));
      expect(await screen.findByText("Their/new.txt")).toBeInTheDocument();
      expect(screen.getByRole("status")).toHaveTextContent(NOTICE);
      expect(screen.queryByText("Finance/budget.xlsx")).not.toBeInTheDocument();
      expect(screen.queryByRole("form", { name: "Add a rule" })).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Add a rule" })).toBeInTheDocument();
    });

    it("does the same for a change of level and for a removal", async () => {
      const { user } = await start(<RulesPage />, { handler: conflict() });
      await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
      await user.click(await screen.findByRole("button", { name: "Change level of notes.txt" }));
      await user.click(screen.getByRole("button", { name: "Save rule" }));
      expect(await screen.findByText("Their/new.txt")).toBeInTheDocument();
      expect(screen.getByRole("status")).toHaveTextContent(NOTICE);
      expect(screen.queryByRole("form")).not.toBeInTheDocument();
    });

    it("sends the current version on the next try", async () => {
      const base = conflict();
      let first = true;
      const { user, calls } = await start(<RulesPage />, {
        handler: (r) => {
          if (r.method === "POST" && r.path.endsWith("/classifications") && !first) return Response.json({ ...THEIRS, version: 7 });
          if (r.method === "POST") first = false;
          return base(r);
        },
      });
      await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
      await user.click(await screen.findByRole("button", { name: "Remove the rule for Finance/budget.xlsx" }));
      await user.click(screen.getByRole("button", { name: "Remove rule" }));
      await screen.findByText("Their/new.txt");
      await user.click(screen.getByRole("button", { name: "Remove the rule for Their/new.txt" }));
      await user.click(screen.getByRole("button", { name: "Remove rule" }));
      await waitFor(() => { expect(calls.filter((c) => c.method === "POST" && c.path.endsWith("/classifications"))).toHaveLength(2); });
      const posts = calls.filter((c) => c.method === "POST" && c.path.endsWith("/classifications"));
      expect((posts[0]?.body as { expected_version: number }).expected_version).toBe(4);
      expect((posts[1]?.body as { expected_version: number }).expected_version).toBe(6);
    });
  });

  it("shows recent changes in a collapsible list", async () => {
    const { user, calls } = await start(<RulesPage />, { handler: serve() });
    await user.click(await screen.findByRole("button", { name: /ana-laptop/ }));
    await screen.findByText("Finance/budget.xlsx");
    expect(calls.some((c) => c.path.endsWith("/history"))).toBe(false);
    await user.click(screen.getByText("Recent changes"));
    expect(await screen.findByText("Changed Finance/budget.xlsx: level C to D")).toBeInTheDocument();
  });
});

describe("DrivePage", () => {
  const FILES = [
    { id: "f1", name: "Plan.docx", mimeType: "application/vnd.google-apps.document", parents: [] },
    { id: "f2", name: "Budget", mimeType: "application/vnd.google-apps.spreadsheet", parents: [] },
    { id: "f3", name: "Shared folder", mimeType: "application/vnd.google-apps.folder", parents: [] },
  ];
  const connected = { connected: true, google_email: "ana@gmail.example", token_id: "tok-1" };

  it("shows a loading state, then explains how to connect", async () => {
    await start(<DrivePage />, { handler: ({ path }) => (path.endsWith("/me") ? Response.json({ connected: false }) : undefined) });
    expect(await screen.findByText("Loading your Google Drive connection")).toBeInTheDocument();
    expect(await screen.findByRole("heading", { name: "Not connected" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect Google Drive" })).toBeInTheDocument();
  });

  it("says when the connection could not be read", async () => {
    await start(<DrivePage />, { handler: ({ path }) => (path.endsWith("/me") ? Response.json({ detail: "Down" }, { status: 400 }) : undefined) });
    expect(await screen.findByRole("alert")).toHaveTextContent("Your Google Drive connection didn't load");
  });

  it("opens the one-time link, then polls until it is connected", async () => {
    let done = false;
    const { user, open } = await start(<DrivePage pollMs={20} />, {
      handler: ({ path, method }) => {
        if (path.endsWith("/me")) return Response.json(done ? connected : { connected: false });
        if (path.endsWith("/link") && method === "POST") return Response.json({ url: "https://api.example/connectors/gdrive/oauth/start?code=one" });
        if (path.endsWith("/synced")) return Response.json([]);
        return undefined;
      },
    });
    await user.click(await screen.findByRole("button", { name: "Connect Google Drive" }));
    await waitFor(() => { expect(open).toHaveBeenCalledWith("https://api.example/connectors/gdrive/oauth/start?code=one"); });
    expect(await screen.findByText("Waiting for you to finish in your browser…")).toBeInTheDocument();
    done = true;
    expect(await screen.findByText("ana@gmail.example")).toBeInTheDocument();
    expect(screen.queryByText(/Waiting for you/)).not.toBeInTheDocument();
    expect(await screen.findByRole("heading", { name: "No files shared yet" })).toBeInTheDocument();
  });

  it("stops polling when the page is left", async () => {
    let asked = 0;
    const view = await start(<DrivePage pollMs={20} />, {
      handler: ({ path, method }) => {
        if (path.endsWith("/me")) { asked++; return Response.json({ connected: false }); }
        if (path.endsWith("/link") && method === "POST") return Response.json({ url: "https://api.example/x" });
        return undefined;
      },
    });
    await view.user.click(await screen.findByRole("button", { name: "Connect Google Drive" }));
    await screen.findByText("Waiting for you to finish in your browser…");
    cleanup();
    const after = asked;
    await new Promise((r) => setTimeout(r, 120));
    expect(asked).toBe(after);
  });

  it("lists synced files, and on the desktop mentions Sync now", async () => {
    await start(<DrivePage />, {
      platform: { kind: "desktop" },
      handler: ({ path }) => {
        if (path.endsWith("/me")) return Response.json(connected);
        if (path.endsWith("/synced")) return Response.json([{ id: "f1", name: "Plan.docx", mimeType: "application/vnd.google-apps.document" }]);
        return undefined;
      },
    });
    expect(await screen.findByText("Plan.docx")).toBeInTheDocument();
    expect(screen.getByText("Google Doc")).toBeInTheDocument();
    expect(screen.getByText(/Sync now/)).toBeInTheDocument();
  });

  it("leaves the Sync now line out on the web", async () => {
    await start(<DrivePage />, { handler: ({ path }) => (path.endsWith("/me") ? Response.json(connected) : path.endsWith("/synced") ? Response.json([]) : undefined) });
    await screen.findByText("ana@gmail.example");
    expect(screen.queryByText(/Sync now/)).not.toBeInTheDocument();
  });

  it("adds chosen files, hiding folders and files already synced", async () => {
    const { user, calls } = await start(<DrivePage />, {
      handler: ({ path, method }) => {
        if (path.endsWith("/me")) return Response.json(connected);
        if (path.endsWith("/synced")) return Response.json([{ id: "f2", name: "Budget", mimeType: "application/vnd.google-apps.spreadsheet" }]);
        if (path.endsWith("/files")) return Response.json(FILES);
        if (path.endsWith("/add") && method === "POST") return Response.json({ added: 1 });
        return undefined;
      },
    });
    await user.click(await screen.findByRole("button", { name: "Add files" }));
    await screen.findByRole("checkbox", { name: "Plan.docx" });
    expect(screen.queryByRole("checkbox", { name: "Shared folder" })).not.toBeInTheDocument();
    expect(screen.queryByRole("checkbox", { name: "Budget" })).not.toBeInTheDocument();
    await user.type(screen.getByRole("searchbox", { name: "Search your Drive files" }), "zzz");
    expect(await screen.findByText("No files match that search.")).toBeInTheDocument();
    await user.clear(screen.getByRole("searchbox", { name: "Search your Drive files" }));
    await user.click(await screen.findByRole("checkbox", { name: "Plan.docx" }));
    await user.click(screen.getByRole("button", { name: "Add 1 file" }));
    await waitFor(() => { expect(calls.find((c) => c.path.endsWith("/add"))?.body).toEqual({ file_ids: ["f1"] }); });
    expect(await screen.findByText("1 file added.")).toBeInTheDocument();
  });

  it("removes a synced file", async () => {
    const { user, calls } = await start(<DrivePage />, {
      handler: ({ path, method }) => {
        if (path.endsWith("/me")) return Response.json(connected);
        if (path.endsWith("/synced")) return Response.json([{ id: "f2", name: "Budget", mimeType: "application/pdf" }]);
        if (method === "DELETE") return new Response(null, { status: 204 });
        return undefined;
      },
    });
    await user.click(await screen.findByRole("button", { name: "Remove Budget from the shared files" }));
    await waitFor(() => { expect(calls.some((c) => c.method === "DELETE" && c.path.endsWith("/files/f2"))).toBe(true); });
    expect(await screen.findByText("File removed.")).toBeInTheDocument();
  });

  it("asks before disconnecting", async () => {
    let on = true;
    const { user, calls } = await start(<DrivePage />, {
      handler: ({ path, method }) => {
        if (path.endsWith("/me")) return Response.json(on ? connected : { connected: false });
        if (path.endsWith("/synced")) return Response.json([]);
        if (method === "DELETE") { on = false; return new Response(null, { status: 204 }); }
        return undefined;
      },
    });
    await user.click(await screen.findByRole("button", { name: "Disconnect" }));
    expect(calls.some((c) => c.method === "DELETE")).toBe(false);
    await user.click(screen.getByRole("button", { name: "Keep it connected" }));
    await user.click(screen.getByRole("button", { name: "Disconnect" }));
    await user.click(within(screen.getByRole("group", { name: "Disconnect Google Drive" })).getByRole("button", { name: "Disconnect" }));
    await waitFor(() => { expect(calls.some((c) => c.method === "DELETE" && c.path.endsWith("/tok-1"))).toBe(true); });
    expect(await screen.findByRole("heading", { name: "Not connected" })).toBeInTheDocument();
  });
});
