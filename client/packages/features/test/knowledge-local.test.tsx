// The Knowledge "This computer" screen and its reader calls, against a fake NodeControls.

import { webSession } from "@tidani/api";
import type { AlignerAnswer, NodeControls, NodeStatus, Platform } from "@tidani/platform";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { ClientProvider, createClient } from "../src";
import { ComputerProvider } from "../src/computer/context";
import { ThisComputerPage } from "../src/knowledge/this-computer";
import { AlignerError, classifications, levelOf, listFolder, pendingChanges, reindexStatus, saveIgnore, syncDrive } from "../src/knowledge/local-aligner";
import { buildTree } from "../src/knowledge/tree-model";
import { expectAccessible } from "./setup";

type Handler = (method: string, path: string, body: unknown) => AlignerAnswer | Promise<AlignerAnswer>;

const sharing: NodeStatus = { state: "sharing", indexing: false, problem: null, name: "ana-laptop", wanted: true, keepSharing: true, startWithApp: false, alignerPath: null, alignerBuilt: null };

function fakeNode(opts: { status?: NodeStatus; shared?: string[]; handler?: Handler } = {}) {
  let shared = opts.shared ?? [];
  let picked: string[] = [];
  let refuse: Record<string, string> = {};
  const calls: string[] = [];
  const node = {
    status: vi.fn(() => Promise.resolve(opts.status ?? sharing)),
    onStatus: vi.fn(() => () => undefined),
    identity: vi.fn(() => Promise.resolve({ publicKey: "pk", hostname: "h" })),
    adopt: vi.fn(() => Promise.resolve()),
    start: vi.fn(() => Promise.resolve()),
    stop: vi.fn(() => Promise.resolve()),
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
    autostart: vi.fn(() => Promise.resolve(false)),
    setAutostart: vi.fn(() => Promise.resolve()),
    openLog: vi.fn(() => Promise.resolve()),
    aligner: vi.fn((method: string, path: string, body?: unknown) => {
      calls.push(`${method} ${path}`);
      return Promise.resolve(opts.handler?.(method, path, body) ?? { status: 404, body: null });
    }),
  } satisfies NodeControls;
  return { node, calls, picks: (...p: string[]) => { picked = p; }, refusing: (p: string, why: string) => { refuse = { ...refuse, [p]: why }; } };
}

const ok = (body: unknown): AlignerAnswer => ({ status: 200, body });

describe("local-aligner", () => {
  it("reads reindex progress, and tolerates missing fields", async () => {
    const { node } = fakeNode({ handler: () => ok({ in_progress: true, progress: { pct: 41.6, total_chunks: 10, done_chunks: 4, phase: "text" } }) });
    expect(await reindexStatus(node)).toMatchObject({ running: true, percent: 42, phase: "text", lastCompleted: null });
    const odd = fakeNode({ handler: () => ok({ in_progress: "yes", last_completed: "2026-01-02T03:04:05Z" }) });
    const s = await reindexStatus(odd.node);
    expect(s.running).toBe(false);
    expect(s.lastCompleted).toBeInstanceOf(Date);
  });

  it("turns a refusal into the reader's own words, and an odd body into an error", async () => {
    const { node } = fakeNode({ handler: () => ({ status: 409, body: { detail: "A re-index is already in progress" } }) });
    await expect(saveIgnore(node, "x")).rejects.toThrow("A re-index is already in progress");
    const bad = fakeNode({ handler: () => ok(["nope"]) });
    await expect(reindexStatus(bad.node)).rejects.toBeInstanceOf(AlignerError);
  });

  it("lists a folder, and says null for a single file", async () => {
    const { node, calls } = fakeNode({
      handler: (_m, path) => (path.includes("file.txt") ? { status: 400, body: { detail: "Not a directory" } } : ok({ files: [{ key: "/a/b.txt", rel: "b.txt", size: 3 }], total: 1, truncated: false })),
    });
    expect((await listFolder(node, "/a"))?.files).toHaveLength(1);
    expect(calls[0]).toBe("GET /security/tree?path=%2Fa");
    expect(await listFolder(node, "/a/file.txt")).toBeNull();
  });

  it("finds a file's level from its own rule or its nearest folder", async () => {
    const { node } = fakeNode({ handler: () => ok({ version: 3, manifest: { "/a": "B", "/a/x": "C", "/a/y.txt": { "1-3": "D" }, "/a/z.txt": "ZZ" } }) });
    const { rules, version } = await classifications(node);
    expect(version).toBe(3);
    expect(levelOf(rules, "/a/z.txt")).toBe("ZZ");
    expect(levelOf(rules, "/a/x/deep/f.txt")).toBe("C");
    expect(levelOf(rules, "/a/other.txt")).toBe("B");
    expect(levelOf(rules, "/a/y.txt")).toBe("partly");
    expect(levelOf(rules, "/elsewhere/f")).toBeNull();
  });

  it("reads the Drive sync answer", async () => {
    expect(await syncDrive(fakeNode({ handler: () => ok({ status: "sync_started" }) }).node)).toBe("started");
    expect(await syncDrive(fakeNode({ handler: () => ok({ status: "not_configured" }) }).node)).toBe("not_connected");
  });

  it("nests files under their folders", () => {
    const tree = buildTree([
      { key: "/r/a/b.txt", rel: "a/b.txt", size: 1 },
      { key: "/r/c.txt", rel: "c.txt", size: 1 },
    ]);
    expect(tree.files.map((f) => f.name)).toEqual(["c.txt"]);
    expect(tree.folders[0]?.name).toBe("a");
    expect(tree.folders[0]?.files[0]?.name).toBe("b.txt");
  });
});

async function show(node: NodeControls | null) {
  const platform: Platform = {
    kind: node === null ? "web" : "desktop",
    apiUrl: "https://api.example",
    session: webSession({ baseUrl: "https://api.example" }),
    node,
    linkHosts: [],
    openExternal: () => undefined,
  };
  const client = createClient(platform);
  client.queries.setDefaultOptions({ queries: { retry: false } });
  await act(async () => {
    render(
      <ClientProvider client={client}>
        <ComputerProvider>
          <ThisComputerPage />
        </ComputerProvider>
      </ClientProvider>,
    );
    await Promise.resolve();
  });
  return userEvent.setup();
}

const idle = { in_progress: false, last_completed: null, progress: null };

function reader(extra: Record<string, AlignerAnswer> = {}): Handler {
  return (method, path, body) => {
    const key = `${method} ${path.split("?")[0] ?? path}`;
    if (extra[key] !== undefined) return extra[key];
    switch (key) {
      case "GET /reindex/status": return ok(idle);
      case "GET /swarmignore": return ok({ content: "*.tmp\n" });
      case "PUT /swarmignore": return ok({ content: (body as { content: string }).content });
      case "GET /security/manifest": return ok({ version: 1, manifest: { "/home/ana/docs": "B" } });
      case "GET /security/tree": return ok({ root: "/home/ana/docs", total: 2, truncated: false, files: [{ key: "/home/ana/docs/notes/a.md", rel: "notes/a.md", size: 2048 }, { key: "/home/ana/docs/b.txt", rel: "b.txt", size: 10 }] });
      case "POST /gdrive/sync": return { status: 202, body: { status: "sync_started" } };
      case "POST /reindex": return ok({ queued: true, full: false });
      default: return { status: 404, body: null };
    }
  };
}

describe("ThisComputerPage", () => {
  it("explains itself on the web", async () => {
    await show(null);
    expect(screen.getByText(/part of the TiDani desktop app/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add folders" })).not.toBeInTheDocument();
  });

  it("shows the empty state, and adds a folder; overlaps are refused in words", async () => {
    const agent = fakeNode({ handler: reader() });
    const user = await show(agent.node);
    expect(await screen.findByText(/Nothing shared yet/)).toBeInTheDocument();
    agent.picks("/home/ana/docs", "/home/ana");
    agent.refusing("/home/ana", "It contains a folder you already share.");
    await user.click(screen.getByRole("button", { name: "Add folders" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("/home/ana wasn't added. It contains a folder you already share.");
    const list = await screen.findByRole("list", { name: "Shared" });
    expect(within(list).getByText("/home/ana/docs")).toBeInTheDocument();
  });

  it("asks before removing", async () => {
    const agent = fakeNode({ shared: ["/home/ana/docs"], handler: reader() });
    const user = await show(agent.node);
    await user.click(await screen.findByRole("button", { name: "Stop sharing /home/ana/docs" }));
    expect(agent.node.removeSource).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Keep sharing" }));
    expect(agent.node.removeSource).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Stop sharing /home/ana/docs" }));
    await user.click(within(screen.getByRole("group", { name: "Stop sharing /home/ana/docs?" })).getByRole("button", { name: "Stop sharing" }));
    await waitFor(() => { expect(agent.node.removeSource).toHaveBeenCalledWith("/home/ana/docs"); });
    expect(await screen.findByText(/Nothing shared yet/)).toBeInTheDocument();
  });

  it("shows an error when the list of shared folders can't be read", async () => {
    const agent = fakeNode({ handler: reader() });
    agent.node.sources.mockRejectedValue(new Error("The sharing service isn't answering."));
    await show(agent.node);
    expect(await screen.findByText("The sharing service isn't answering.")).toBeInTheDocument();
  });

  it("holds the reader's tools back until it is sharing", async () => {
    const agent = fakeNode({ status: { state: "stopped", name: "x", wanted: false, keepSharing: true, startWithApp: false, alignerPath: null, alignerBuilt: null }, handler: reader() });
    await show(agent.node);
    expect(await screen.findByText(/Start sharing to read your files again/)).toBeInTheDocument();
    expect(agent.calls).toEqual([]);
  });

  it("starts reading again, and shows progress", async () => {
    let running = false;
    const agent = fakeNode({
      handler: (m, p, b) => {
        if (m === "GET" && p === "/reindex/status") return ok({ in_progress: running, progress: { phase: "text", pct: 40, done_chunks: 4, total_chunks: 10 } });
        if (m === "POST" && p.startsWith("/reindex")) { running = true; return ok({ queued: true }); }
        return reader()(m, p, b);
      },
    });
    const user = await show(agent.node);
    await user.click(await screen.findByRole("button", { name: "Something missing?" }));
    await user.click(screen.getByRole("button", { name: "Read everything again" }));
    expect(agent.calls).toContain("POST /reindex?full=true");
    expect(await screen.findByText("Reading your files: 40%")).toBeInTheDocument();
    expect(screen.getByRole("progressbar", { name: "Reading your files" })).toHaveValue(40);
    expect(screen.getByText("4 of 10 pieces of text read")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Read everything again" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Something missing?" })).not.toBeInTheDocument();
  });

  it("reads the pending count, and tolerates odd fields", async () => {
    const { node, calls } = fakeNode({ handler: () => ok({ count: 3, created: 1, changed: "x", deleted: 1, in_progress: false }) });
    expect(await pendingChanges(node)).toEqual({ count: 3, created: 1, changed: 0, deleted: 1, running: false });
    expect(calls).toEqual(["GET /reindex/pending"]);
  });

  it("warns about changed files, reads them on request and asks again", async () => {
    let count = 2;
    const agent = fakeNode({
      handler: (m, p, b) => {
        if (m === "GET" && p === "/reindex/pending") return ok({ count, created: 1, changed: 1, deleted: 0, in_progress: false });
        if (m === "POST" && p === "/reindex?full=false") { count = 0; return ok({ queued: true }); }
        return reader()(m, p, b);
      },
    });
    const user = await show(agent.node);
    const note = await screen.findByRole("note");
    expect(note).toHaveTextContent("2 files you changed aren't searchable yet. Press the button to read them now.");
    expect(screen.queryByRole("button", { name: "Read everything again" })).not.toBeInTheDocument();
    expect(within(note).getByText(/aren't searchable/)).toHaveAttribute("title", "1 new, 1 edited");
    await user.click(within(note).getByRole("button", { name: "Read changed files now" }));
    expect(agent.calls).toContain("POST /reindex?full=false");
    await waitFor(() => { expect(screen.queryByRole("note")).not.toBeInTheDocument(); });
    expect(agent.calls.filter((c) => c === "GET /reindex/pending").length).toBeGreaterThan(1);
  });

  it("says '1 file' for one", async () => {
    const agent = fakeNode({ handler: reader({ "GET /reindex/pending": ok({ count: 1, created: 0, changed: 1, deleted: 0, in_progress: false }) }) });
    await show(agent.node);
    expect(await screen.findByRole("note")).toHaveTextContent("1 file you changed isn't searchable yet.");
  });

  it("shows no warning with nothing pending, while reading, or when the route is missing", async () => {
    const none = fakeNode({ handler: reader({ "GET /reindex/pending": ok({ count: 0, created: 0, changed: 0, deleted: 0, in_progress: false }) }) });
    await show(none.node);
    await waitFor(() => { expect(none.calls).toContain("GET /reindex/pending"); });
    expect(screen.queryByRole("note")).not.toBeInTheDocument();
  });

  it("with nothing to read, says so, offers no read buttons, and keeps Read everything behind a disclosure", async () => {
    const none = fakeNode({ handler: reader({
      "GET /reindex/status": ok({ in_progress: false, last_completed: "2026-11-05T10:30:00Z", progress: null }),
      "GET /reindex/pending": ok({ count: 0, created: 0, changed: 0, deleted: 0, in_progress: false }),
    }) });
    const user = await show(none.node);
    expect(await screen.findByText("Everything is up to date")).toBeInTheDocument();
    expect(screen.getByText(/Last read .*2026/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Read changed files" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Read changed files now" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Read everything again" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Something missing?" }));
    await user.click(screen.getByRole("button", { name: "Read everything again" }));
    expect(none.calls).toContain("POST /reindex?full=true");
  });

  it("has no Open log button when the platform doesn't provide one, and has it when it does", async () => {
    const withLog = fakeNode({ handler: reader() });
    await show(withLog.node);
    expect(await screen.findByRole("button", { name: "Open log" })).toBeInTheDocument();
    cleanup();
    const bare = fakeNode({ handler: reader() });
    const production: NodeControls = { ...bare.node };
    delete production.openLog;
    await show(production);
    await screen.findByRole("heading", { name: "This computer" });
    expect(screen.queryByRole("button", { name: "Open log" })).not.toBeInTheDocument();
  });

  it("shows indeterminate progress in the hero when the percent isn't known", async () => {
    const busy = fakeNode({ handler: reader({ "GET /reindex/status": ok({ in_progress: true, progress: null }) }) });
    await show(busy.node);
    expect(await screen.findByText("Reading your files…")).toBeInTheDocument();
    expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
    expect(screen.queryByText(/pieces of text/)).not.toBeInTheDocument();
  });

  it("shows no warning while reading is running", async () => {
    const busy = fakeNode({ handler: reader({ "GET /reindex/status": ok({ in_progress: true, progress: null }), "GET /reindex/pending": ok({ count: 5, created: 5, changed: 0, deleted: 0, in_progress: false }) }) });
    await show(busy.node);
    expect((await screen.findAllByText(/Reading your files/)).length).toBeGreaterThan(0);
    expect(screen.queryByRole("note")).not.toBeInTheDocument();
    expect(busy.calls).not.toContain("GET /reindex/pending");
  });

  it("shows nothing when the pending route is missing or fails", async () => {
    const missing = fakeNode({ handler: reader() });
    await show(missing.node);
    await waitFor(() => { expect(missing.calls).toContain("GET /reindex/pending"); });
    expect(screen.queryByRole("note")).not.toBeInTheDocument();
    expect(screen.queryByText(/couldn't do that/i)).not.toBeInTheDocument();
  });

  it("shows the reader's refusal to start", async () => {
    const agent = fakeNode({ handler: reader({ "POST /reindex": { status: 409, body: { detail: "A re-index is already in progress" } } }) });
    const user = await show(agent.node);
    await user.click(await screen.findByRole("button", { name: "Something missing?" }));
    await user.click(screen.getByRole("button", { name: "Read everything again" }));
    expect(await screen.findByText("A re-index is already in progress")).toBeInTheDocument();
  });

  it("edits and saves the skip list, and shows a failed save", async () => {
    const agent = fakeNode({ handler: reader() });
    const user = await show(agent.node);
    const box = await screen.findByRole("textbox", { name: "Skip list" });
    expect(box).toHaveValue("*.tmp\n");
    const save = screen.getByRole("button", { name: "Save" });
    expect(save).toBeDisabled();
    await user.type(box, "*.log");
    expect(screen.getByText("Not saved yet")).toBeInTheDocument();
    await user.click(save);
    expect(await screen.findByText(/Saved\./)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("shows a failed skip-list save", async () => {
    const agent = fakeNode({ handler: reader({ "PUT /swarmignore": { status: 500, body: { detail: "Couldn't write the file." } } }) });
    const user = await show(agent.node);
    await user.type(await screen.findByRole("textbox", { name: "Skip list" }), "x");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Couldn't write the file.")).toBeInTheDocument();
    expect(screen.getByText("Not saved yet")).toBeInTheDocument();
  });

  it("browses folders with level badges", async () => {
    const agent = fakeNode({ shared: ["/home/ana/docs"], handler: reader() });
    const user = await show(agent.node);
    const root = await screen.findByRole("button", { name: "/home/ana/docs" });
    expect(root).toHaveAttribute("aria-expanded", "false");
    await user.click(root);
    expect(await screen.findByText("b.txt")).toBeInTheDocument();
    expect(await screen.findAllByText("Level B")).toHaveLength(1);
    expect(screen.queryByText("a.md")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "notes" }));
    expect(screen.getByText("a.md")).toBeInTheDocument();
    expect(screen.getAllByText("Level B")).toHaveLength(2);
    await expectAccessible();
  });

  it("says so when a folder can't be listed", async () => {
    const agent = fakeNode({ shared: ["/home/ana/docs"], handler: reader({ "GET /security/tree": { status: 404, body: { detail: "Not a registered source" } } }) });
    const user = await show(agent.node);
    await user.click(await screen.findByRole("button", { name: "/home/ana/docs" }));
    expect(await screen.findByText("Not a registered source")).toBeInTheDocument();
  });

  it("syncs Google Drive and shows the result", async () => {
    const agent = fakeNode({ handler: reader() });
    const user = await show(agent.node);
    await user.click(await screen.findByRole("button", { name: "Sync Google Drive files now" }));
    expect(await screen.findByText(/Sync started/)).toBeInTheDocument();
  });

  it("shows a Drive sync failure", async () => {
    const agent = fakeNode({ handler: reader({ "POST /gdrive/sync": { status: 500, body: null } }) });
    const user = await show(agent.node);
    await user.click(await screen.findByRole("button", { name: "Sync Google Drive files now" }));
    expect(await screen.findByText(/couldn't do that/)).toBeInTheDocument();
  });
});
