// This computer on the desktop: the node agent's status as the shell and setup show it, and
// registering it with the workspace. The agent is a fake NodeControls; the cloud is stubbed.

import type { NodeControls, NodeStatus, Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory } from "@tanstack/react-router";

import { App, createAppRouter, createClient } from "../src";
import { describe as describeNode } from "../src/computer/context";
import { markTourSeen, setupSkipped, skipSetup, tourSeen } from "../src/first-run";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const ME = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };

const status = (state: NodeStatus["state"] | Partial<NodeStatus>, extra: Partial<NodeStatus> = {}): NodeStatus =>
  ({ name: null, wanted: false, keepSharing: true, startWithApp: false, alignerPath: null, alignerBuilt: new Date().toISOString(), ...(typeof state === "string" ? { state } : state), ...extra }) as NodeStatus;

/** A node agent that remembers what it was asked, in order. */
function fakeNode(first: NodeStatus) {
  const log: string[] = [];
  let current = first;
  const listeners = new Set<(s: NodeStatus) => void>();
  let shared: string[] = [];
  let picked: string[] = [];
  let refuse: Record<string, string> = {};
  const autostartOn = false;
  const node = {
    status: vi.fn(() => Promise.resolve(current)),
    onStatus: vi.fn((l: (s: NodeStatus) => void) => {
      listeners.add(l);
      return () => { listeners.delete(l); };
    }),
    identity: vi.fn(() => { log.push("identity"); return Promise.resolve({ publicKey: "pk-1", hostname: "ana-laptop" }); }),
    adopt: vi.fn((r: unknown) => { log.push(`adopt ${JSON.stringify(r)}`); return Promise.resolve(); }),
    start: vi.fn(() => { log.push("start"); return Promise.resolve(); }),
    stop: vi.fn(() => { log.push("stop"); return Promise.resolve(); }),
    pick: vi.fn(() => Promise.resolve(picked)),
    addSource: vi.fn((path: string) => {
      const why = refuse[path];
      if (why !== undefined) return Promise.reject(new Error(why));
      shared.push(path);
      return Promise.resolve(path);
    }),
    removeSource: vi.fn((path: string) => { shared = shared.filter((p) => p !== path); return Promise.resolve(); }),
    sources: vi.fn(() => Promise.resolve([...shared])),
    setKeepSharing: vi.fn(() => Promise.resolve()),
    setStartWithApp: vi.fn(() => Promise.resolve()),
    autostart: vi.fn(() => Promise.resolve(autostartOn)),
    setAutostart: vi.fn(() => Promise.resolve()),
    openLog: vi.fn(() => Promise.resolve()),
    aligner: vi.fn((): Promise<{ status: number; body: unknown }> => Promise.resolve({ status: 200, body: null })),
  } satisfies NodeControls;
  return {
    node,
    log,
    emit: (s: NodeStatus) => { current = s; act(() => { listeners.forEach((l) => { l(s); }); }); },
    picks: (...paths: string[]) => { picked = paths; },
    refusing: (path: string, why: string) => { refuse = { ...refuse, [path]: why }; },
  };
}

/** The workspace's list of computers, as /relay/nodes answers it. */
let workspaceNodes: unknown[] = [];
const seen = (status: "online" | "offline", name = "ana-laptop") =>
  ({ name, status, scope: "company", min_clearance: "A", owned_by_caller: true });

function serve(register: () => Response) {
  const calls: { method: string; path: string; body: unknown }[] = [];
  const fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const path = new URL(request.url).pathname;
    const body: unknown = request.method === "GET" ? null : await request.json().catch(() => null);
    calls.push({ method: request.method, path, body });
    if (path === "/auth/refresh") return Response.json({ token: "access", subject: ME.email, role: "member", account_restored: false });
    if (path === "/auth/me") return Response.json(ME);
    if (path === "/aligner/register") return register();
    if (path === "/relay/nodes") return Response.json(workspaceNodes);
    return Response.json({ detail: "Not Found" }, { status: 404 });
  });
  vi.stubGlobal("fetch", fetch);
  return calls;
}

const registered = () => Response.json({ node_id: "n-1", node_name: "ana-laptop", token: "secret" });

async function start(path: string, agent: { node: NodeControls } | null, register: () => Response = registered) {
  const calls = serve(register);
  const platform: Platform = {
    kind: agent === null ? "web" : "desktop",
    apiUrl: API,
    session: webSession({ baseUrl: API }),
    node: agent?.node ?? null,
    linkHosts: [],
    openExternal: () => undefined,
  };
  const client = createClient(platform);
  const router = createAppRouter(client, createMemoryHistory({ initialEntries: [path] }));
  await act(async () => {
    render(<App client={client} router={router} />);
    await router.load();
  });
  return { router, calls, user: userEvent.setup() };
}

const registrations = (calls: { path: string; body: unknown }[]) => calls.filter((c) => c.path === "/aligner/register");

// The first run shows the setup and the tutorial once; these tests are past it unless they say so.
beforeEach(() => {
  localStorage.clear();
  skipSetup(ME.email);
  markTourSeen(ME.email);
});

afterEach(() => {
  workspaceNodes = [];
  vi.unstubAllGlobals();
  sessionStorage.clear();
});

describe("the first run on the desktop", () => {
  beforeEach(() => { localStorage.clear(); });

  it("leads a new sign-in to setting the computer up, which can be skipped, then to a tutorial that can be skipped", async () => {
    const agent = fakeNode(status("not_set_up"));
    const { router, user } = await start("/ask", agent);
    expect(await screen.findByRole("heading", { name: "What should your workspace call this computer?" })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/set-up-computer");

    await user.click(screen.getByRole("button", { name: "Skip for now" }));
    expect(await screen.findByRole("heading", { name: "Ask in plain words" })).toBeInTheDocument();
    expect(setupSkipped(ME.email)).toBe(true);
    await expectAccessible();

    await user.click(screen.getByRole("button", { name: "Next" }));
    expect(await screen.findByRole("heading", { name: "Check the sources" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Skip tutorial" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });
    expect(tourSeen(ME.email)).toBe(true);
  });

  it("shows neither again once seen", async () => {
    skipSetup(ME.email);
    markTourSeen(ME.email);
    const { router } = await start("/ask", fakeNode(status("not_set_up")));
    await screen.findAllByRole("link", { name: "Not set up" });
    expect(router.state.location.pathname).toBe("/ask");
  });

  it("shows only the tutorial to a computer that is already set up, and ends it at the last step", async () => {
    const agent = fakeNode(status("stopped", { name: "ana-laptop" }));
    const { router, user } = await start("/ask", agent);
    expect(await screen.findByRole("heading", { name: "Ask in plain words" })).toBeInTheDocument();
    for (let i = 0; i < 3; i++) await user.click(screen.getByRole("button", { name: "Next" }));
    expect(await screen.findByRole("heading", { name: "Choose when this computer shares" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Start asking" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });
    expect(tourSeen(ME.email)).toBe(true);
  });

  it("is not shown on the website", async () => {
    const { router } = await start("/ask", null);
    await screen.findAllByRole("link", { name: "Ask" });
    expect(router.state.location.pathname).toBe("/ask");
  });
});

describe("the shell on the desktop", () => {
  it("shows a computer that isn't set up, and leads to its setup", async () => {
    const agent = fakeNode(status("not_set_up"));
    const { router, user } = await start("/settings", agent);
    const link = (await screen.findAllByRole("link", { name: "Not set up" }))[0];
    expect(link).toHaveAttribute("href", "/set-up-computer");
    await user.click(link as HTMLElement);
    await waitFor(() => { expect(router.state.location.pathname).toBe("/set-up-computer"); });
    expect(await screen.findByRole("heading", { name: "What should your workspace call this computer?" })).toBeInTheDocument();
  });

  it("leads to This computer in Knowledge once it is set up, and says Online only when the workspace sees it", async () => {
    workspaceNodes = [seen("online")];
    const agent = fakeNode(status({ state: "sharing", indexing: false, problem: null }, { name: "ana-laptop", wanted: true }));
    await start("/ask", agent);
    const link = (await screen.findAllByRole("link", { name: "Online" }))[0];
    expect(link).toHaveAttribute("href", "/knowledge/this-computer");
  });

  it("shows nothing about a computer on the web", async () => {
    await start("/settings", null);
    await screen.findByRole("heading", { name: "Settings" });
    expect(screen.queryByText("Not set up")).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "This computer" })).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Appearance" })).toBeInTheDocument();
  });

  it("puts this computer in Settings on the desktop", async () => {
    const agent = fakeNode(status("stopped", { name: "ana-laptop" }));
    await start("/settings", agent);
    expect(await screen.findByRole("heading", { name: "This computer" })).toBeInTheDocument();
    expect(screen.getByText("ana-laptop")).toBeInTheDocument();
    await expectAccessible();
  });

  it("sends a member with no workspace away from the setup", async () => {
    const agent = fakeNode(status("not_set_up"));
    vi.stubGlobal("fetch", vi.fn());
    ME.orchestrator_id = null as unknown as string;
    try {
      const { router } = await start("/set-up-computer", agent);
      await waitFor(() => { expect(router.state.location.pathname).toBe("/welcome"); });
    } finally {
      ME.orchestrator_id = "org-1";
    }
  });
});

describe("a computer the workspace refused", () => {
  it("registers itself again, once, and starts", async () => {
    const agent = fakeNode(status("revoked", { name: "ana-laptop", wanted: true }));
    const { calls } = await start("/settings", agent);
    await waitFor(() => { expect(agent.log).toEqual(["identity", expect.stringMatching(/^adopt /) as string, "start"]); });
    expect(registrations(calls)).toHaveLength(1);
    expect(registrations(calls)[0]?.body).toEqual({ node_name: "ana-laptop", device_public_key: "pk-1" });
    expect(agent.log[1]).toContain("secret");

    // Refused again straight after: not another try.
    agent.emit(status("revoked", { name: "ana-laptop", wanted: true }));
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(registrations(calls)).toHaveLength(1);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("says so when registering is refused too, and tries again on request", async () => {
    const agent = fakeNode(status("revoked", { name: "ana-laptop", wanted: true }));
    let allowed = false;
    const { calls, user } = await start("/settings", agent, () =>
      allowed ? registered() : Response.json({ detail: "This computer was removed by an admin." }, { status: 403 }),
    );
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Your workspace no longer accepts this computer, so its folders aren't shared.");
    expect(alert).toHaveTextContent("This computer was removed by an admin.");
    expect(agent.node.adopt).not.toHaveBeenCalled();
    await expectAccessible();

    allowed = true;
    await user.click(within(alert).getByRole("button", { name: "Try again" }));
    await waitFor(() => { expect(agent.node.start).toHaveBeenCalledOnce(); });
    expect(registrations(calls)).toHaveLength(2);
    // The agent answers with its new state, and the notice goes.
    agent.emit(status("starting", { name: "ana-laptop", wanted: true }));
    await waitFor(() => { expect(screen.queryByRole("alert")).not.toBeInTheDocument(); });
  });

  it("registers a never-named computer under its hostname", async () => {
    const agent = fakeNode(status("revoked"));
    const { calls } = await start("/settings", agent);
    await waitFor(() => { expect(registrations(calls)).toHaveLength(1); });
    expect(registrations(calls)[0]?.body).toEqual({ node_name: "ana-laptop", device_public_key: "pk-1" });
  });

  it("shows nothing on the web", async () => {
    await start("/settings", null);
    await screen.findAllByRole("link", { name: "Knowledge" });
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});

describe("setting up this computer", () => {
  it("names it, shares what is picked, and starts", async () => {
    workspaceNodes = [seen("online", "Ana's desk")];
    const agent = fakeNode(status("not_set_up"));
    const { calls, user, router } = await start("/set-up-computer", agent);

    // Name: suggested from the hostname, and registered as typed.
    const name = await screen.findByLabelText("Computer name");
    await waitFor(() => { expect(name).toHaveValue("ana-laptop"); });
    await user.clear(name);
    await user.type(name, "Ana's desk");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByRole("heading", { name: /Which folders should/ })).toBeInTheDocument();
    expect(registrations(calls)[0]?.body).toEqual({ node_name: "Ana's desk", device_public_key: "pk-1" });
    expect(agent.node.adopt).toHaveBeenCalledOnce();

    // Folders: one is taken, one is refused with the agent's reason.
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    agent.picks("/home/ana/Reports", "/home/ana/Reports/2026");
    agent.refusing("/home/ana/Reports/2026", "Already shared as part of /home/ana/Reports.");
    await user.click(screen.getByRole("button", { name: "Add folders" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Already shared as part of /home/ana/Reports.");
    expect(within(screen.getByRole("list", { name: "Shared" })).getByText("/home/ana/Reports")).toBeInTheDocument();
    await expectAccessible();
    await user.click(screen.getByRole("button", { name: "Continue" }));

    // Start.
    await user.click(await screen.findByRole("button", { name: "Start sharing" }));
    await waitFor(() => { expect(agent.node.start).toHaveBeenCalledOnce(); });
    agent.emit(status({ state: "sharing", indexing: true, problem: null }, { name: "Ana's desk", wanted: true }));
    expect(await screen.findByRole("heading", { name: "Reading files…" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Done" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });
  });

  it("says when the name is missing, and when registering is refused", async () => {
    const agent = fakeNode(status("not_set_up"));
    const { user } = await start("/set-up-computer", agent, () => Response.json({ detail: "You already have a computer here." }, { status: 409 }));
    const name = await screen.findByLabelText("Computer name");
    await waitFor(() => { expect(name).toHaveValue("ana-laptop"); });
    await user.clear(name);
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByText("Give this computer a name.")).toBeInTheDocument();
    await user.type(name, "Desk");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByText("You already have a computer here.")).toBeInTheDocument();
    expect(agent.node.adopt).not.toHaveBeenCalled();
  });
});

describe("describe", () => {
  const sharing = (extra: Partial<NodeStatus> = {}) => status({ state: "sharing", indexing: false, problem: null }, { name: "ana-laptop", wanted: true, ...extra });

  it("is Online only when the workspace sees the computer", () => {
    expect(describeNode(sharing(), "online")).toMatchObject({ tone: "ok", short: "Online" });
    expect(describeNode(sharing(), "unknown", 60_000).tone).toBe("warn");
  });

  it("gives a computer a moment to be seen, then says the workspace can't see it", () => {
    expect(describeNode(sharing(), "offline", 5_000)).toMatchObject({ tone: "warn", short: "Connecting…" });
    const late = describeNode(sharing(), "offline", 25_000);
    expect(late).toMatchObject({ tone: "warn", short: "Not visible" });
    expect(late.long).toContain("Running, but your workspace can't see it.");
    expect(late.long).toContain("Still connecting…");
  });

  it("blames an old or unknown sharing program, and a reported problem first", () => {
    const old = new Date(Date.now() - 90 * 86_400_000).toISOString();
    expect(describeNode(sharing({ alignerBuilt: old }), "offline", 25_000).long).toContain("Update TiDani, then try again.");
    expect(describeNode(sharing({ alignerBuilt: null }), "offline", 25_000).long).toContain("Update TiDani, then try again.");
    const problem = status({ state: "sharing", indexing: false, problem: "The relay refused the key." }, { name: "ana-laptop" });
    const now = describeNode(problem, "offline", 0);
    expect(now).toMatchObject({ tone: "warn" });
    expect(now.long).toContain("The relay refused the key.");
    expect(describeNode(problem, "online", 0).tone).toBe("warn");
  });

  it("covers the other states", () => {
    expect(describeNode(status("not_set_up")).short).toBe("Not set up");
    expect(describeNode(status("stopped")).short).toBe("Stopped");
    expect(describeNode(status("starting")).short).toBe("Starting…");
    expect(describeNode(status("revoked")).tone).toBe("err");
    expect(describeNode(status({ state: "failed", message: "Boom" })).long).toBe("Boom");
    expect(describeNode(status({ state: "unavailable", message: "no agent" })).tone).toBe("err");
  });
});

describe("the reading banner", () => {
  const reading = (running: boolean) => ({ status: 200, body: { in_progress: running, last_completed: null, progress: running ? { phase: "text", pct: 10, done_chunks: 1, total_chunks: 10 } : null } });

  it("says when reading starts and finishes, and the finished one can be dismissed", async () => {
    workspaceNodes = [seen("online")];
    const agent = fakeNode(status({ state: "sharing", indexing: false, problem: null }, { name: "ana-laptop", wanted: true }));
    let running = false;
    agent.node.aligner.mockImplementation(() => Promise.resolve(reading(running)));
    const { user } = await start("/settings", agent);
    await screen.findAllByRole("link", { name: "Online" });
    expect(screen.queryByText(/Reading your files/)).not.toBeInTheDocument();
    running = true;
    expect(await screen.findByText("Reading your files… Answers will include them as they're read.", {}, { timeout: 4000 })).toBeInTheDocument();
    running = false;
    expect(await screen.findByText("Done reading your files.", {}, { timeout: 4000 })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByText("Done reading your files.")).not.toBeInTheDocument();
  });

  it("says nothing when it is already idle at the first look", async () => {
    workspaceNodes = [seen("online")];
    const agent = fakeNode(status({ state: "sharing", indexing: false, problem: null }, { name: "ana-laptop", wanted: true }));
    agent.node.aligner.mockImplementation(() => Promise.resolve(reading(false)));
    await start("/settings", agent);
    await waitFor(() => { expect(agent.node.aligner).toHaveBeenCalled(); });
    expect(screen.queryByText(/Reading your files|Done reading/)).not.toBeInTheDocument();
  });
});

describe("Knowledge > This computer", () => {
  const sharingOn = (extra: Partial<NodeStatus> = {}) => status({ state: "sharing", indexing: false, problem: null }, { name: "ana-laptop", wanted: true, ...extra });

  it("leads with Set up this computer when there is none", async () => {
    const agent = fakeNode(status("not_set_up"));
    await start("/knowledge/this-computer", agent);
    const link = await screen.findByRole("link", { name: "Set up this computer" });
    expect(link).toHaveAttribute("href", "/set-up-computer");
    expect(screen.queryByRole("heading", { name: "Starting up" })).not.toBeInTheDocument();
  });

  it("starts a stopped computer from the card, and offers the log", async () => {
    const agent = fakeNode(status("stopped", { name: "ana-laptop" }));
    const { user } = await start("/knowledge/this-computer", agent);
    expect(await screen.findByText("ana-laptop")).toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "Start sharing" }));
    expect(agent.node.start).toHaveBeenCalledOnce();
    await user.click(screen.getByRole("button", { name: "Open log" }));
    expect(agent.node.openLog).toHaveBeenCalledOnce();
    await expectAccessible();
  });

  it("has no Open log button in a production build", async () => {
    const agent = fakeNode(status("stopped", { name: "ana-laptop" }));
    const production: NodeControls = { ...agent.node };
    delete production.openLog;
    const bare = { ...agent, node: production };
    await start("/knowledge/this-computer", bare);
    expect(await screen.findByText("ana-laptop")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open log" })).not.toBeInTheDocument();
  });

  it("stops a computer that is sharing", async () => {
    workspaceNodes = [seen("online")];
    const agent = fakeNode(sharingOn());
    const { user } = await start("/knowledge/this-computer", agent);
    await user.click(await screen.findByRole("button", { name: "Stop sharing" }));
    expect(agent.node.stop).toHaveBeenCalledOnce();
    expect((await screen.findAllByText("Online")).length).toBeGreaterThan(0);
  });

  it("says the workspace can't see a computer that reports a problem", async () => {
    workspaceNodes = [seen("offline")];
    const agent = fakeNode(status({ state: "sharing", indexing: false, problem: "The relay refused the key." }, { name: "ana-laptop", wanted: true }));
    await start("/knowledge/this-computer", agent);
    expect(await screen.findByText(/Running, but your workspace can't see it\. The relay refused the key\./)).toBeInTheDocument();
    expect(screen.getAllByText("Not visible").length).toBeGreaterThan(0);
    expect(screen.queryByText("Online")).not.toBeInTheDocument();
  });

  it("offers Try again to a refused computer", async () => {
    const agent = fakeNode(status("revoked", { name: "ana-laptop", wanted: true }));
    const { user } = await start("/knowledge/this-computer", agent);
    const buttons = await screen.findAllByRole("button", { name: "Try again" });
    await user.click(buttons[0] as HTMLElement);
    await waitFor(() => { expect(agent.node.start).toHaveBeenCalled(); });
  });

  it("offers one way to start, and each choice sets the agent so only it is on", async () => {
    workspaceNodes = [seen("online")];
    const agent = fakeNode(sharingOn());
    const { user } = await start("/knowledge/this-computer", agent);
    const heading = await screen.findByRole("heading", { name: "Starting up" });
    const card = heading.closest("section") as HTMLElement;
    const boot = within(card).getByRole("radio", { name: /When this computer starts/ });
    const opening = within(card).getByRole("radio", { name: /When I open TiDani/ });
    const manual = within(card).getByRole("radio", { name: /Only when I start it/ });
    const keep = within(card).getByRole("switch", { name: /Keep sharing when TiDani closes/ });
    await waitFor(() => { expect(boot).toBeEnabled(); });
    expect(manual).toBeChecked();
    expect(keep).toBeChecked();
    await user.click(opening);
    expect(agent.node.setStartWithApp).toHaveBeenLastCalledWith(true);
    expect(agent.node.setAutostart).toHaveBeenCalledWith(false);
    await waitFor(() => { expect(opening).toBeChecked(); });
    await user.click(boot);
    await waitFor(() => { expect(agent.node.setAutostart).toHaveBeenLastCalledWith(true); });
    expect(agent.node.setStartWithApp).toHaveBeenLastCalledWith(false);
    expect(agent.node.setKeepSharing).toHaveBeenCalledWith(true);
    await waitFor(() => { expect(boot).toBeChecked(); });
    expect(keep).toBeDisabled();
    await expectAccessible();
  });

  it("keeps sharing after close as its own switch", async () => {
    workspaceNodes = [seen("online")];
    const agent = fakeNode(sharingOn());
    const { user } = await start("/knowledge/this-computer", agent);
    const keep = await screen.findByRole("switch", { name: /Keep sharing when TiDani closes/ });
    await user.click(keep);
    expect(agent.node.setKeepSharing).toHaveBeenCalledWith(false);
  });

  it("shows why a choice could not change", async () => {
    workspaceNodes = [seen("online")];
    const agent = fakeNode(sharingOn());
    agent.node.setStartWithApp.mockRejectedValueOnce(new Error("The sharing service didn't answer."));
    const { user } = await start("/knowledge/this-computer", agent);
    await user.click(await screen.findByRole("radio", { name: /When I open TiDani/ }));
    expect(await screen.findByText("The sharing service didn't answer.")).toBeInTheDocument();
  });

  it("mirrors the choice in Settings", async () => {
    const agent = fakeNode(status("stopped", { name: "ana-laptop", startWithApp: true }));
    await start("/settings", agent);
    expect(await screen.findByRole("radio", { name: /When this computer starts/ })).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /When I open TiDani/ })).toBeChecked();
    expect(screen.getByRole("switch", { name: /Keep sharing when TiDani closes/ })).toBeInTheDocument();
  });
});

describe("a plan that allows one computer", () => {
  const limit = () => Response.json({ code: "plan_limit", detail: "Your plan allows 1 computer per person. Remove your other computer or change your plan." }, { status: 409 });

  it("says so in words when setting up, with links for an admin", async () => {
    const agent = fakeNode(status("not_set_up"));
    const { user } = await start("/set-up-computer", agent, limit);
    await user.click(await screen.findByRole("button", { name: "Continue" }));
    expect(await screen.findByText(/Your plan allows 1 computer per person/)).toBeInTheDocument();
    expect(await screen.findByRole("link", { name: "remove your other computer" })).toHaveAttribute("href", "/workspace/computers");
    expect(screen.getByRole("link", { name: "change your plan" })).toHaveAttribute("href", "/workspace/billing");
  });

  it("tells a member to ask an admin", async () => {
    const agent = fakeNode(status("not_set_up"));
    const mine = { ...ME };
    ME.role = "user";
    ME.is_owner = false;
    try {
      const { user } = await start("/set-up-computer", agent, limit);
      await user.click(await screen.findByRole("button", { name: "Continue" }));
      expect(await screen.findByText(/Ask your workspace admin/)).toBeInTheDocument();
      expect(screen.queryByRole("link", { name: "change your plan" })).not.toBeInTheDocument();
    } finally {
      Object.assign(ME, mine);
    }
  });

  it("shows it when a refused computer tries again", async () => {
    const agent = fakeNode(status("revoked", { name: "ana-laptop", wanted: true }));
    await start("/settings", agent, limit);
    expect(await screen.findByRole("alert")).toHaveTextContent("Your plan allows 1 computer per person.");
  });
});
