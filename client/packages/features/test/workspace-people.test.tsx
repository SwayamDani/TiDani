// Workspace, People and teams, against a stubbed cloud.

import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Suspense, type ReactElement } from "react";

import { ClientProvider, createClient } from "../src/client";
import { PeoplePage } from "../src/workspace/people";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const ADMIN = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "M", is_owner: true, memberships: [] };
const MEMBER = { ...ADMIN, email: "ana@acme.example", role: "user", clearance: "C", is_owner: false };

type Json = Record<string, unknown>;
const member = (email: string, role = "member", clearance = "B") => ({ email, role, clearance });
const node = (id: string, name: string, members: ReturnType<typeof member>[], children: Json[] = []) => ({
  id, name, description: "", parent_team_id: null, level: "B", members, collaborates_with: [], children,
});

interface World { people: Json[]; removed: Json[]; tree: Json[]; team: Json }
function world(): World {
  return {
    people: [
      { email: "owner@acme.example", role: "admin", clearance: "M", status: "active" },
      { email: "ana@acme.example", name: "Ana Reyes", role: "user", clearance: "C", status: "active" },
      { email: "lena@acme.example", role: "user", clearance: "A", status: "pending" },
    ],
    removed: [{ email: "old@acme.example", deleted_at: "2026-10-30T00:00:00Z", purge_at: "2026-11-29T00:00:00Z", deleted_by: "owner@acme.example" }],
    tree: [node("t1", "Finance", [member("ana@acme.example")])],
    team: { id: "t1", name: "Finance", description: "Budgets", parent_team_id: null, level: "B", members: [member("ana@acme.example")], nodes: ["ana-laptop"] },
  };
}

const findNode = (tree: Json[], id: string) => String((tree.find((t) => t["id"] === id) ?? {})["name"]);

type Handler = (r: { method: string; path: string; body: Json }) => Response | undefined;

async function start(setup: { me?: typeof ADMIN; w?: World; handler?: Handler }, page: ReactElement = <PeoplePage />) {
  const w = setup.w ?? world();
  const calls: { method: string; path: string; body: Json }[] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    const body = (request.method === "GET" ? {} : await request.json().catch(() => ({}))) as Json;
    const path = url.pathname;
    const method = request.method;
    calls.push({ method, path, body });
    if (path === "/auth/refresh") return Response.json({ token: "access", subject: "x", role: "member", account_restored: false });
    if (path === "/auth/me") return Response.json(setup.me ?? ADMIN);
    const custom = setup.handler?.({ method, path, body });
    if (custom) return custom;
    if (path === "/relay/workspace-users" && method === "GET") return Response.json(w.people);
    if (path === "/relay/workspace-users/pending-deletions") return Response.json(w.removed);
    if (path === "/relay/workspace-users/add") { w.people.push({ email: body["email"], name: body["name"] ?? null, role: body["role"], clearance: body["clearance"], status: "pending" }); return Response.json({ success: true, email: body["email"], invite_url: "https://app.example/invite?token=secret1", expires_at: "2026-12-03T00:00:00Z" }); }
    if (path === "/relay/workspace-users/clearance") return Response.json({ success: true });
    if (path === "/relay/workspace-users/remove") {
      w.people = w.people.filter((p) => p["email"] !== body["email"]);
      w.removed.push({ email: body["email"], deleted_at: "2026-11-03T00:00:00Z", purge_at: "2026-12-03T00:00:00Z", deleted_by: null });
      return Response.json({ success: true });
    }
    if (path === "/relay/workspace-users/restore") {
      w.removed = w.removed.filter((p) => p["email"] !== body["email"]);
      w.people.push({ email: body["email"], role: "user", clearance: "A", status: "active" });
      return Response.json({ success: true });
    }
    if (path === "/relay/workspace-users/resend-invite" || path === "/relay/workspace-users/invite-link") return Response.json({ invite_url: "https://app.example/invite?token=secret2", expires_at: "2026-12-03T00:00:00Z" });
    if (path === "/relay/teams/tree") return Response.json(w.tree);
    if (path === "/relay/teams" && method === "POST") {
      const created = { id: "t2", name: body["name"], description: body["description"], parent_team_id: null, level: "B", members: [], nodes: [] };
      w.tree.push(node("t2", String(body["name"]), []));
      return Response.json(created);
    }
    if (path === "/relay/teams/t1" && method === "GET") return Response.json(w.team);
    if (path === "/relay/teams/t1" && method === "DELETE") { w.tree = []; return Response.json({ deleted: "t1" }); }
    if (path === "/relay/teams/t1/members" && method === "POST") {
      w.team = { ...w.team, members: [...(w.team["members"] as unknown[]), member(String(body["email"]), String(body["role"]))] };
      return Response.json(w.team);
    }
    if (path === "/relay/teams/t1/collaborations" && method === "POST") {
      const other = findNode(w.tree, String(body["shared_with_team_id"]));
      const t1 = w.tree[0] as { collaborates_with: Json[] };
      t1.collaborates_with = [...t1.collaborates_with.filter((c) => c["team_id"] !== body["shared_with_team_id"]), { team_id: body["shared_with_team_id"], name: other, max_clearance: body["max_clearance"] }];
      return Response.json({ team_id: "t1", shared_with_team_id: body["shared_with_team_id"], max_clearance: body["max_clearance"] });
    }
    if (path.startsWith("/relay/teams/t1/collaborations/") && method === "DELETE") {
      const t1 = w.tree[0] as { collaborates_with: Json[] };
      t1.collaborates_with = t1.collaborates_with.filter((c) => c["team_id"] !== path.split("/").pop());
      return Response.json({ deleted: true });
    }
    if (path === "/relay/nodes") return Response.json([{ name: "ana-laptop", status: "online", scope: "company", min_clearance: "A", owned_by_caller: false, description: "" }]);
    return Response.json({ detail: "Not Found" }, { status: 404 });
  }));
  const platform: Platform = { kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: vi.fn() };
  await platform.session.restore();
  const client = createClient(platform);
  client.queries.setDefaultOptions({ queries: { retry: false, staleTime: 0 } });
  render(<ClientProvider client={client}><Suspense fallback={<p>Starting</p>}>{page}</Suspense></ClientProvider>);
  return { calls, user: userEvent.setup(), w };
}

beforeAll(() => {
  // Radix Select expects these from a real browser.
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.releasePointerCapture = () => undefined;
  Element.prototype.scrollIntoView = () => undefined;
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const refuse = (status: number, detail: string) => Response.json({ detail }, { status });

describe("PeoplePage", () => {
  it("shows loading, then each person with role, level, teams and a pending invite", async () => {
    await start({});
    expect(await screen.findByText("Loading your people")).toBeInTheDocument();
    const ana = (await screen.findByText("Ana Reyes")).closest("li");
    expect(ana).not.toBeNull();
    const row = within(ana as HTMLElement);
    expect(row.getByText("Member")).toBeInTheDocument();
    expect(row.getByText("Level C")).toBeInTheDocument();
    expect(row.getByText("Finance")).toBeInTheDocument();
    expect(row.getByText("ana@acme.example")).toBeInTheDocument();
    const lena = within(screen.getByText("lena@acme.example").closest("li") as HTMLElement);
    expect(lena.getByText("lena")).toBeInTheDocument();
    expect(lena.getByText("Invite pending")).toBeInTheDocument();
    expect(lena.getByText("No teams yet")).toBeInTheDocument();
    expect(within(screen.getByText(/owner@acme.example/).closest("li") as HTMLElement).getByText("Owner")).toBeInTheDocument();
    await expectAccessible();
  });

  it("is for admins only", async () => {
    const { calls } = await start({ me: MEMBER });
    expect(await screen.findByRole("heading", { name: "People and teams are for admins" })).toBeInTheDocument();
    expect(calls.some((c) => c.path === "/relay/workspace-users")).toBe(false);
  });

  it("invites the first teammate from the empty state", async () => {
    const w = world();
    w.people = [w.people[0] as Json];
    w.removed = [];
    const { user, calls } = await start({ w });
    expect(await screen.findByRole("heading", { name: "No teammates yet" })).toBeInTheDocument();
    await user.click(screen.getAllByRole("button", { name: "Invite someone" })[0] as HTMLElement);
    await user.type(screen.getByLabelText("Email"), "new@acme.example");
    await user.type(screen.getByLabelText("Name (optional)"), "Nina Park");
    await user.click(screen.getByRole("button", { name: "Send invite" }));
    expect(await screen.findByLabelText("Invite link")).toHaveValue("https://app.example/invite?token=secret1");
    expect(screen.getByText("Anyone with this link can join as new@acme.example, so share it privately.")).toBeInTheDocument();
    expect(screen.getByText(/Works until/)).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/relay/workspace-users/add")?.body).toEqual({ email: "new@acme.example", role: "user", clearance: "A", name: "Nina Park" });
    await user.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByText("Invite sent to new@acme.example.")).toBeInTheDocument();
    expect(screen.queryByLabelText("Invite link")).toBeNull();
    expect(await screen.findByText("Nina Park")).toBeInTheDocument();
    expect(localStorage.length).toBe(0);
  });

  it("copies the invite link, and says so", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    const { user } = await start({});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    await user.click(await screen.findByRole("button", { name: "Copy invite link for lena@acme.example" }));
    expect(await screen.findByLabelText("Invite link")).toHaveValue("https://app.example/invite?token=secret2");
    await user.click(screen.getByRole("button", { name: "Copy link" }));
    expect(writeText).toHaveBeenCalledWith("https://app.example/invite?token=secret2");
    expect(await screen.findByText("Copied")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Done" }));
    expect(screen.queryByLabelText("Invite link")).toBeNull();
  });

  it("selects the link when copying is not allowed", async () => {
    const { user } = await start({});
    Object.defineProperty(navigator, "clipboard", { value: { writeText: () => Promise.reject(new Error("denied")) }, configurable: true });
    await user.click(await screen.findByRole("button", { name: "Copy invite link for lena@acme.example" }));
    await user.click(await screen.findByRole("button", { name: "Copy link" }));
    await waitFor(() => { expect(screen.getByLabelText("Invite link")).toHaveFocus(); });
    expect(screen.queryByText("Copied")).toBeNull();
  });

  it("asks for a real address before inviting", async () => {
    const { user, calls } = await start({});
    await user.click(await screen.findByRole("button", { name: "Invite someone" }));
    await user.type(screen.getByLabelText("Email"), "nope");
    await user.click(screen.getByRole("button", { name: "Send invite" }));
    expect(await screen.findByText(/Enter their email address/)).toBeInTheDocument();
    expect(calls.some((c) => c.path.endsWith("/add"))).toBe(false);
  });

  it("shows the cloud's refusal in words when a level is too high", async () => {
    const { user } = await start({ handler: ({ path }) => (path === "/relay/workspace-users/add" ? refuse(403, "You cannot grant M — it is above your own position") : undefined) });
    await user.click(await screen.findByRole("button", { name: "Invite someone" }));
    await user.type(screen.getByLabelText("Email"), "x@acme.example");
    await user.click(screen.getByRole("button", { name: "Send invite" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("above your own position");
  });

  it("resends a pending invite", async () => {
    const { user, calls } = await start({});
    await user.click(await screen.findByRole("button", { name: "Resend email to lena@acme.example" }));
    expect(await screen.findByText("Invite email sent again to lena@acme.example.")).toBeInTheDocument();
    expect(await screen.findByLabelText("Invite link")).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/relay/workspace-users/resend-invite")?.body).toEqual({ email: "lena@acme.example" });
  });

  it("edits a person's role, sending only what changed", async () => {
    const { user, calls } = await start({});
    await user.click(await screen.findByRole("button", { name: "Edit ana@acme.example" }));
    const form = within(screen.getByRole("form", { name: "Edit ana@acme.example" }));
    await user.click(form.getByRole("combobox", { name: "Role" }));
    await user.click(await screen.findByRole("option", { name: "Admin" }));
    await user.click(form.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByText("Saved changes for ana@acme.example.")).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/relay/workspace-users/clearance")?.body).toEqual({ email: "ana@acme.example", role: "admin" });
  });

  it("does not offer to edit or remove yourself", async () => {
    await start({});
    await screen.findByText("ana@acme.example");
    expect(screen.queryByRole("button", { name: "Edit owner@acme.example" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Remove owner@acme.example" })).toBeNull();
  });

  it("removes after confirming, then restores from recently removed", async () => {
    const { user, calls } = await start({});
    await user.click(await screen.findByRole("button", { name: "Remove ana@acme.example" }));
    expect(screen.getByText(/can restore them for 30 days/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Remove person" }));
    expect(await screen.findByText(/ana@acme.example was removed/)).toBeInTheDocument();
    expect(calls.some((c) => c.path === "/relay/workspace-users/remove")).toBe(true);
    await waitFor(() => { expect(screen.queryByRole("list", { name: "People" })?.textContent).not.toContain("ana@acme.example"); });
    await user.click(screen.getByRole("button", { name: "See recently removed people" }));
    await user.click(await screen.findByRole("button", { name: "Restore ana@acme.example" }));
    expect(await screen.findByText("ana@acme.example is back.")).toBeInTheDocument();
    expect(await within(screen.getByRole("list", { name: "People" })).findByText("ana@acme.example")).toBeInTheDocument();
  });

  it("shows a refused removal in words", async () => {
    const { user } = await start({ handler: ({ path }) => (path === "/relay/workspace-users/remove" ? refuse(403, "You can only delete accounts of people below you in the workspace hierarchy.") : undefined) });
    await user.click(await screen.findByRole("button", { name: "Remove ana@acme.example" }));
    await user.click(screen.getByRole("button", { name: "Remove person" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("below you in the workspace hierarchy");
    expect(screen.getByText("ana@acme.example")).toBeInTheDocument();
  });

  it("finds people by name as well as email", async () => {
    const { user } = await start({});
    await screen.findByText("Ana Reyes");
    await user.type(screen.getByRole("searchbox", { name: "Search people" }), "reyes");
    const list = screen.getByRole("list", { name: "People" });
    expect(within(list).getByText("Ana Reyes")).toBeInTheDocument();
    expect(within(list).queryByText("lena@acme.example")).toBeNull();
  });

  it("searches by email and filters by team", async () => {
    const { user } = await start({});
    await screen.findByText("ana@acme.example");
    await user.type(screen.getByRole("searchbox", { name: "Search people" }), "lena");
    const list = screen.getByRole("list", { name: "People" });
    expect(within(list).queryByText("ana@acme.example")).toBeNull();
    expect(within(list).getByText("lena@acme.example")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Clear search" }));
    await user.click(screen.getByRole("combobox", { name: "Team" }));
    await user.click(await screen.findByRole("option", { name: "Finance" }));
    expect(within(screen.getByRole("list", { name: "People" })).queryByText("lena@acme.example")).toBeNull();
    expect(within(screen.getByRole("list", { name: "People" })).getByText("ana@acme.example")).toBeInTheDocument();
  });

  it("says so, with a retry, when the people don't load", async () => {
    let fail = true;
    const { user } = await start({ handler: ({ path }) => (fail && path === "/relay/workspace-users" ? refuse(500, "Database unavailable") : undefined) });
    expect(await screen.findByText("Your people didn't load")).toBeInTheDocument();
    fail = false;
    await user.click(screen.getAllByRole("button", { name: "Try again" })[0] as HTMLElement);
    expect(await screen.findByText("ana@acme.example")).toBeInTheDocument();
  });

  it("creates a team, which then appears in the tree", async () => {
    const { user, calls } = await start({});
    await user.click(await screen.findByRole("button", { name: "New team" }));
    await user.type(screen.getByLabelText("Team name"), "Payroll");
    await user.click(screen.getByRole("button", { name: "Create team" }));
    expect(await screen.findByText("Created Payroll.")).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/relay/teams" && c.method === "POST")?.body).toEqual({ name: "Payroll", description: "", parent_team_id: null });
    expect(await within(screen.getByRole("navigation", { name: "Teams" })).findByRole("button", { name: /Payroll/ })).toBeInTheDocument();
  });

  it("shows a refused team in words", async () => {
    const { user } = await start({ handler: ({ path, method }) => (path === "/relay/teams" && method === "POST" ? refuse(409, "No more levels are free") : undefined) });
    await user.click(await screen.findByRole("button", { name: "New team" }));
    await user.type(screen.getByLabelText("Team name"), "Payroll");
    await user.click(screen.getByRole("button", { name: "Create team" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("No more levels are free");
  });

  it("adds a member to a team", async () => {
    const { user, calls } = await start({});
    await user.click(await screen.findByRole("button", { name: /Finance/ }));
    expect(await screen.findByText("Budgets")).toBeInTheDocument();
    expect(screen.getByText("ana-laptop")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Add people" }));
    const form = within(await screen.findByRole("form", { name: "Add people to Finance" }));
    await user.click(form.getByRole("combobox", { name: "Person" }));
    await user.click(await screen.findByRole("option", { name: "lena@acme.example" }));
    await user.click(form.getByRole("button", { name: "Add to team" }));
    expect(await screen.findByText("Added lena@acme.example to Finance.")).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/relay/teams/t1/members")?.body).toEqual({ email: "lena@acme.example", role: "member" });
  });

  it("deletes a team after confirming", async () => {
    const { user, calls } = await start({});
    await user.click(await screen.findByRole("button", { name: /Finance/ }));
    await user.click(await screen.findByRole("button", { name: "Delete Finance" }));
    expect(screen.getByText(/Its sub-teams go with it/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Delete team" }));
    expect(await screen.findByText("Deleted Finance.")).toBeInTheDocument();
    expect(calls.some((c) => c.method === "DELETE" && c.path === "/relay/teams/t1")).toBe(true);
    expect(await screen.findByText(/A team groups people/)).toBeInTheDocument();
  });

  describe("sharing", () => {
    const withTeams = (): World => {
      const w = world();
      w.tree = [
        { ...node("t1", "Finance", [member("ana@acme.example")]), collaborates_with: [{ team_id: "t3", name: "Legal", max_clearance: "B" }] },
        node("t2", "Payroll", []),
        { ...node("t3", "Legal", []), collaborates_with: [{ team_id: "t1", name: "Finance", max_clearance: "A" }] },
      ];
      return w;
    };
    const open = async (w: World, handler?: Handler) => {
      const s = await start({ w, ...(handler ? { handler } : {}) });
      await s.user.click(await screen.findByRole("button", { name: /Finance/ }));
      await screen.findByRole("region", { name: "Sharing" });
      return s;
    };

    it("lists who this team shares with, and who shares with it", async () => {
      await open(withTeams());
      const sec = within(await screen.findByRole("region", { name: "Sharing" }));
      expect(await sec.findByText("Up to level B")).toBeInTheDocument();
      expect(sec.getByText(/People in Legal can ask questions that use Finance's computers, up to level B/)).toBeInTheDocument();
      expect(sec.getByText("Shared with you by")).toBeInTheDocument();
      expect(sec.getByText("Up to level A")).toBeInTheDocument();
    });

    it("says so when nothing is shared, and does not offer an already shared team", async () => {
      const { user } = await open(withTeams());
      const sec = within(await screen.findByRole("region", { name: "Sharing" }));
      await user.click(await sec.findByRole("combobox", { name: "Team to share with" }));
      expect(await screen.findByRole("option", { name: "Payroll" })).toBeInTheDocument();
      expect(screen.queryByRole("option", { name: "Legal" })).not.toBeInTheDocument();
      expect(screen.queryByRole("option", { name: "Finance" })).not.toBeInTheDocument();
    });

    it("shows the empty state", async () => {
      await open(world());
      expect(await screen.findByText(/does not share its computers with any team yet/)).toBeInTheDocument();
    });

    it("shares with another team", async () => {
      const { user, calls } = await open(withTeams());
      const form = within(await screen.findByRole("form", { name: "Share Finance with another team" }));
      await user.click(form.getByRole("combobox", { name: "Team to share with" }));
      await user.click(await screen.findByRole("option", { name: "Payroll" }));
      await user.click(form.getByRole("button", { name: "Share" }));
      expect(await screen.findByText("Finance now shares with Payroll up to level A.")).toBeInTheDocument();
      expect(calls.find((c) => c.path === "/relay/teams/t1/collaborations")?.body).toEqual({ shared_with_team_id: "t2", max_clearance: "A" });
      expect(await screen.findByRole("button", { name: "Stop sharing with Payroll" })).toBeInTheDocument();
    });

    it("changes the level", async () => {
      const { user, calls } = await open(withTeams());
      await user.click(await screen.findByRole("button", { name: "Change level for Legal" }));
      const form = within(await screen.findByRole("form", { name: "Change level for Legal" }));
      await user.click(form.getByRole("combobox", { name: "Highest level they reach" }));
      await user.click(await screen.findByRole("option", { name: "Level C" }));
      await user.click(form.getByRole("button", { name: "Save level" }));
      expect(await screen.findByText("Finance now shares with Legal up to level C.")).toBeInTheDocument();
      expect(calls.find((c) => c.path === "/relay/teams/t1/collaborations")?.body).toEqual({ shared_with_team_id: "t3", max_clearance: "C" });
    });

    it("stops sharing after confirming", async () => {
      const { user, calls } = await open(withTeams());
      await user.click(await screen.findByRole("button", { name: "Stop sharing with Legal" }));
      expect(screen.getByText(/Their people can no longer use them/)).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: "Stop sharing" }));
      expect(await screen.findByText("Finance no longer shares with Legal.")).toBeInTheDocument();
      expect(calls.some((c) => c.method === "DELETE" && c.path === "/relay/teams/t1/collaborations/t3")).toBe(true);
      expect(await screen.findByText(/does not share its computers with any team yet/)).toBeInTheDocument();
    });

    it("shows a refusal in words", async () => {
      const { user } = await open(withTeams(), ({ path, method }) => (path.endsWith("/collaborations") && method === "POST" ? refuse(403, "Admin or team-admin role required") : undefined));
      const form = within(await screen.findByRole("form", { name: "Share Finance with another team" }));
      await user.click(form.getByRole("combobox", { name: "Team to share with" }));
      await user.click(await screen.findByRole("option", { name: "Payroll" }));
      await user.click(form.getByRole("button", { name: "Share" }));
      expect(await screen.findByRole("alert")).toHaveTextContent("Admin or team-admin role required");
    });
  });
});
