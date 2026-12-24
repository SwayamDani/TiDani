// Ask, against a cloud stubbed over fetch and a question socket the test speaks for.

import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory } from "@tanstack/react-router";

import { App, createAppRouter, createClient } from "../src";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const ME = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };
const AT = "2026-11-02T09:12:00.000000Z";

interface Stored {
  id: string;
  title: string;
  preview: string;
  messages: { role: "user" | "assistant"; content: string }[];
}

/** A question socket: the test sends the server's frames with `say`. */
class FakeSocket {
  static all: FakeSocket[] = [];
  readyState = 0;
  sent: Record<string, unknown>[] = [];
  onopen: ((e: unknown) => void) | null = null;
  onmessage: ((e: { data: unknown }) => void) | null = null;
  onclose: ((e: { code: number }) => void) | null = null;
  constructor(readonly url: string, readonly protocols: string[]) {
    FakeSocket.all.push(this);
    setTimeout(() => {
      this.readyState = 1;
      this.onopen?.({});
    }, 0);
  }
  send(data: string) { this.sent.push(JSON.parse(data) as Record<string, unknown>); }
  close() { this.readyState = 3; }
  say(frame: Record<string, unknown>) {
    act(() => { this.onmessage?.({ data: JSON.stringify(frame) }); });
  }
}

let transcribe: { status: number; body: unknown } = { status: 200, body: { text: "what changed in the Q3 plan" } };

function serve(conversations: Stored[], computers = [{ name: "finance-laptop", status: "online", scope: "company", min_clearance: "A", owned_by_caller: true }]) {
  const calls: { method: string; path: string; body: unknown }[] = [];
  const fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    const path = url.pathname;
    if (path === "/relay/transcribe") {
      // The form as the page built it: jsdom's Blob isn't one Node's Request can parse.
      const audio = (init?.body as FormData).get("audio");
      calls.push({ method: "POST", path, body: audio instanceof File ? { name: audio.name, type: audio.type, size: audio.size } : null });
      return Response.json(transcribe.body, { status: transcribe.status });
    }
    const body: unknown = request.method === "GET" || request.method === "DELETE" ? null : await request.json().catch(() => null);
    calls.push({ method: request.method, path, body });
    if (path === "/auth/refresh") return Response.json({ token: "access", subject: ME.email, role: "member", account_restored: false });
    if (path === "/auth/me") return Response.json(ME);
    if (path === "/relay/nodes") return Response.json(computers);
    if (path === "/relay/history/conversations") {
      return Response.json({ conversations: conversations.map((c) => ({ id: c.id, title: c.title, preview: c.preview, created_at: AT, updated_at: AT })) });
    }
    const one = /^\/relay\/history\/conversations\/(.+)$/.exec(path)?.[1];
    if (one !== undefined) {
      const c = conversations.find((x) => x.id === one);
      if (c === undefined) return Response.json({ detail: "Not found" }, { status: 404 });
      if (request.method === "DELETE") {
        conversations.splice(conversations.indexOf(c), 1);
        return Response.json({ deleted: true, conversation_id: one });
      }
      c.title = (body as { title: string }).title;
      return Response.json({ conversation: { id: c.id, title: c.title, preview: c.preview, created_at: AT, updated_at: AT } });
    }
    if (path === "/relay/history/messages") {
      const c = conversations.find((x) => x.id === url.searchParams.get("conversation_id"));
      if (c === undefined) return Response.json({ detail: "Not found" }, { status: 404 });
      return Response.json({ messages: c.messages.map((m, i) => ({ id: `${c.id}-${String(i)}`, conversation_id: c.id, seq: i + 1, role: m.role, content: m.content, metadata: { sources: [] }, created_at: AT })) });
    }
    return Response.json({ detail: "Not Found" }, { status: 404 });
  });
  vi.stubGlobal("fetch", fetch);
  return { calls, conversations };
}

async function start(path: string, conversations: Stored[] = [], computers?: Parameters<typeof serve>[1]) {
  const cloud = serve(conversations, computers);
  const platform: Platform = { kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: () => undefined };
  const client = createClient(platform);
  const router = createAppRouter(client, createMemoryHistory({ initialEntries: [path] }));
  await act(async () => {
    render(<App client={client} router={router} />);
    await router.load();
  });
  return { router, cloud, user: userEvent.setup() };
}

/** The socket the page opened last, once its question is sent. */
async function opened(): Promise<FakeSocket> {
  let socket: FakeSocket | undefined;
  await waitFor(() => {
    socket = FakeSocket.all.at(-1);
    expect(socket?.sent.length).toBeGreaterThan(0);
  });
  if (socket === undefined) throw new Error("no socket");
  return socket;
}

const box = () => screen.getByRole("textbox", { name: "Your question" });

/** A microphone and recorder, as a browser that can record has them. */
class FakeRecorder {
  static isTypeSupported = (type: string) => type === "audio/webm;codecs=opus";
  state = "inactive";
  mimeType: string;
  ondataavailable: ((e: { data: Blob }) => void) | null = null;
  onstop: (() => void) | null = null;
  constructor(_stream: unknown, options: { mimeType?: string }) { this.mimeType = options.mimeType ?? ""; }
  start() { this.state = "recording"; }
  stop() {
    this.state = "inactive";
    this.ondataavailable?.({ data: new Blob(["sound"], { type: this.mimeType }) });
    this.onstop?.();
  }
}
const track = { stop: vi.fn() };
let microphone: () => Promise<unknown> = () => Promise.resolve({ getTracks: () => [track] });

beforeEach(() => {
  window.localStorage.clear();
  transcribe = { status: 200, body: { text: "what changed in the Q3 plan" } };
  microphone = () => Promise.resolve({ getTracks: () => [track] });
  vi.stubGlobal("MediaRecorder", FakeRecorder);
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: { getUserMedia: () => microphone() } });
  FakeSocket.all = [];
  vi.stubGlobal("WebSocket", FakeSocket);
  vi.stubGlobal("scrollTo", vi.fn());
  Element.prototype.scrollIntoView = vi.fn();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Ask", () => {
  it("asks a first question, streams its answer, and moves to the new conversation", async () => {
    window.localStorage.setItem("tidani.sidebar", "expanded");
    const stored: Stored[] = [];
    const { router, user } = await start("/ask", stored);
    expect(await screen.findByRole("heading", { name: "Ask your first question" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "What changed in our latest plan?" }));
    expect(box()).toHaveValue("What changed in our latest plan?");
    await user.click(screen.getAllByRole("button", { name: "Send" })[0] as HTMLElement);
    expect(box()).toHaveValue("");

    const socket = await opened();
    expect(socket.url).toBe("wss://api.example/relay/ws");
    expect(socket.protocols).toEqual(["access"]);
    expect(socket.sent[0]).toEqual({ prompt: "What changed in our latest plan?", deep_mode: false, scope: "all" });
    expect(screen.getByText("Reading your question")).toBeInTheDocument();

    socket.say({ type: "thinking_step", content: "Searching: latest plan" });
    // The heading is now the current stage; "Reading your question" is done.
    expect(screen.getByText("Searching: latest plan")).toHaveAttribute("aria-live", "polite");
    expect(within(screen.getByRole("list", { name: "Done so far" })).getByText("Reading your question")).toBeInTheDocument();
    socket.say({ type: "token", content: "The revenue target went up 12% [1]." });
    expect(screen.getByText(/The revenue target went up 12%/)).toBeInTheDocument();
    // Still streaming: [1] isn't a link yet.
    expect(screen.queryByRole("link", { name: "Source 1" })).toBeNull();
    expect(screen.getByRole("button", { name: "Stop the answer" })).toBeInTheDocument();

    stored.push({ id: "c-1", title: "What changed in our latest plan?", preview: "The revenue target…", messages: [] });
    socket.say({ type: "done", sources: [{ text: "Q3 revenue grew 12%", score: 0.03, source: "/Users/ana/Reports/q3-plan.pdf", node_id: "finance-laptop" }], nodes_queried: ["finance-laptop"], conversation_id: "c-1" });

    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask/c-1"); });
    expect(await screen.findByRole("link", { name: "Source 1" })).toHaveAttribute("href", "#source-0-1");
    // Under the answer the sources are one line, which opens into the chips.
    const row = screen.getByRole("button", { name: /^Sources \(1\)/ });
    expect(row).toHaveAttribute("aria-expanded", "false");
    expect(row).toHaveTextContent("q3-plan.pdf");
    await user.click(row);
    expect(row).toHaveAttribute("aria-expanded", "true");
    const sources = screen.getAllByRole("list", { name: "Sources" })[0] as HTMLElement;
    expect(within(sources).getByText("q3-plan.pdf")).toBeInTheDocument();
    expect(screen.getByText("1 computer answered")).toBeInTheDocument();
    // The sidebar's history now has it.
    expect((await screen.findAllByRole("link", { name: /What changed in our latest plan\?/ })).length).toBeGreaterThan(0);
    await expectAccessible();
  });

  it("shows one chip per document, with every number citing it", async () => {
    const { user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.click(screen.getByRole("button", { name: "What changed in our latest plan?" }));
    await user.click(screen.getAllByRole("button", { name: "Send" })[0] as HTMLElement);
    const socket = await opened();
    socket.say({ type: "token", content: "A [1], B [2], again A [3]." });
    const src = (source: string, node_id: string) => ({ text: "t", score: 0.1, source, node_id });
    socket.say({ type: "done", sources: [src("/a/globals.css", "pc"), src("/a/next.svg", "pc"), src("/a/globals.css", "pc"), src("/a/globals.css", "pc")], nodes_queried: ["pc"], conversation_id: "c-9" });
    await user.click(await screen.findByRole("button", { name: /^Sources \(2\)/ }));
    const list = (await screen.findAllByRole("list", { name: "Sources" }))[0] as HTMLElement;
    const chips = within(list).getAllByRole("listitem");
    expect(chips).toHaveLength(2);
    expect(within(chips[0] as HTMLElement).getByText("1, 3, 4")).toBeInTheDocument();
    expect(within(chips[0] as HTMLElement).getByText("globals.css")).toBeInTheDocument();
    expect(within(chips[1] as HTMLElement).getByText("2")).toBeInTheDocument();
    // [3] lands on the shared chip.
    expect(screen.getByRole("link", { name: "Source 3" })).toHaveAttribute("href", "#source-0-3");
    const target = document.getElementById("source-0-3");
    expect(chips[0]?.contains(target)).toBe(true);
    expect(document.getElementById("source-0-1")).toBe(chips[0]?.firstElementChild);
    expect(document.getElementById("source-0-4")).not.toBeNull();
  });

  it("opens a conversation where it was left, and continues it", async () => {
    const { user } = await start("/ask/c-7", [
      { id: "c-7", title: "Denver launch", preview: "When does Denver open?", messages: [{ role: "user", content: "When does Denver open?" }, { role: "assistant", content: "In **October**." }] },
    ]);
    expect(await screen.findByText("When does Denver open?")).toBeInTheDocument();
    expect(screen.getByText("October").tagName).toBe("STRONG");

    await user.type(box(), "Who is on the launch team?{Enter}");
    const socket = await opened();
    expect(socket.sent[0]).toMatchObject({ prompt: "Who is on the launch team?", conversation_id: "c-7" });
  });

  it("starts a new line with Shift+Enter, and sends nothing empty", async () => {
    const { user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.type(box(), "   {Enter}");
    await user.type(box(), "first line{Shift>}{Enter}{/Shift}second");
    expect(box()).toHaveValue("   first line\nsecond");
    expect(FakeSocket.all).toEqual([]);
  });

  it("stops an answer, keeping what had come", async () => {
    const { user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.type(box(), "Long question{Enter}");
    const socket = await opened();
    socket.say({ hello: true, type: "hello", v: 1, reauth_by: Math.floor(Date.now() / 1000) + 600 });
    socket.say({ type: "started", sid: "s-1", seq: 0 });
    socket.say({ type: "token", content: "Part of it", sid: "s-1", seq: 1 });
    await user.click(screen.getByRole("button", { name: "Stop the answer" }));
    expect(socket.sent.at(-1)).toEqual({ type: "cancel", sid: "s-1" });
    expect(screen.getByText("Part of it")).toBeInTheDocument();
    expect(screen.getByText("You stopped this answer.")).toBeInTheDocument();
  });

  it("shows why an answer failed, and tries again", async () => {
    const { user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.type(box(), "Anything?{Enter}");
    const first = await opened();
    first.say({ type: "error", code: "llm_unavailable", message: "The language model is unavailable right now. Try again shortly." });
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("That answer didn't finish");
    expect(alert).toHaveTextContent("The language model is unavailable right now. Try again shortly.");
    await user.click(within(alert).getByRole("button", { name: "Try again" }));
    await waitFor(() => { expect(FakeSocket.all).toHaveLength(2); });
    const second = await opened();
    expect(second.sent[0]).toMatchObject({ prompt: "Anything?" });
  });

  it("asks with Deep search and only the computers chosen", async () => {
    const { user } = await start("/ask", [], [
      { name: "finance-laptop", status: "online", scope: "company", min_clearance: "A", owned_by_caller: true },
      { name: "ops-desktop", status: "offline", scope: "team", min_clearance: "A", owned_by_caller: false },
    ]);
    await screen.findByRole("heading", { name: "Ask your first question" });
    const deep = screen.getByRole("button", { name: "Deep search" });
    await user.click(deep);
    expect(deep).toHaveAttribute("aria-pressed", "true");

    await user.click(screen.getByRole("button", { name: "All computers" }));
    const dialog = await screen.findByRole("dialog", { name: "Which computers to ask" });
    await user.click(within(dialog).getByRole("checkbox", { name: /ops-desktop/ }));
    await user.click(within(dialog).getByRole("button", { name: "Ask these" }));
    expect(screen.getByRole("button", { name: "1 computer" })).toBeInTheDocument();

    await user.type(box(), "Q{Enter}");
    const socket = await opened();
    expect(socket.sent[0]).toEqual({ prompt: "Q", deep_mode: true, scope: "all", node_filter: ["ops-desktop"] });
  });

  it("counts characters near the limit, and won't send past it", async () => {
    const { user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.click(box());
    await user.paste("x".repeat(12_800));
    expect(screen.getByText("12,800 of 16,000 characters")).toBeInTheDocument();
    await user.paste("x".repeat(3_201));
    expect(screen.getByText("Too long: 16,001 of 16,000 characters")).toBeInTheDocument();
    for (const send of screen.getAllByRole("button", { name: "Send" })) expect(send).toBeDisabled();
  });

  it("finds, renames and deletes conversations", async () => {
    window.localStorage.setItem("tidani.sidebar", "expanded");
    const { router, cloud, user } = await start("/ask/c-2", [
      { id: "c-1", title: "Q3 plan changes", preview: "What changed in the Q3 plan?", messages: [] },
      { id: "c-2", title: "Denver launch timeline", preview: "When does Denver open?", messages: [{ role: "user", content: "When does Denver open?" }] },
    ]);
    const list = await screen.findByRole("navigation", { name: "Main" });
    await within(list).findByRole("link", { name: /Q3 plan changes/ });

    await user.type(within(list).getByRole("searchbox", { name: "Search conversations" }), "denver");
    expect(within(list).getByText('1 conversation matches "denver"')).toBeInTheDocument();
    expect(within(list).queryByRole("link", { name: /Q3 plan changes/ })).toBeNull();
    expect(within(list).getAllByText("Denver", { selector: "mark" }).length).toBeGreaterThan(0);
    await user.click(within(list).getByRole("button", { name: "Clear search" }));

    await user.click(within(list).getByRole("button", { name: "Options for Q3 plan changes" }));
    let dialog = await screen.findByRole("dialog", { name: "Conversation" });
    const title = within(dialog).getByRole("textbox", { name: "Title" });
    await user.clear(title);
    await user.type(title, "Q3 plan");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await within(list).findByRole("link", { name: /^Q3 plan,/ });
    expect(cloud.calls).toContainEqual({ method: "PATCH", path: "/relay/history/conversations/c-1", body: { title: "Q3 plan" } });

    // Deleting the open one goes back to a new question.
    await user.click(within(list).getByRole("button", { name: "Options for Denver launch timeline" }));
    dialog = await screen.findByRole("dialog", { name: "Conversation" });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    dialog = await screen.findByRole("dialog", { name: "Delete this conversation?" });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });
    expect(cloud.calls).toContainEqual({ method: "DELETE", path: "/relay/history/conversations/c-2", body: null });
    await waitFor(() => { expect(within(list).queryByRole("link", { name: /Denver launch timeline/ })).toBeNull(); });
  });

  it("says when a conversation isn't there", async () => {
    await start("/ask/gone");
    expect(await screen.findByRole("heading", { name: "This conversation isn't here" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Ask a new question" })).toHaveAttribute("href", "/ask");
  });

  it("asks someone with no computers to connect one first", async () => {
    await start("/ask", [], []);
    expect(await screen.findByRole("heading", { name: "Connect your first computer" })).toBeInTheDocument();
  });
});

/** A window of the given media queries: what matches is what is listed. */
function windowMatching(...queries: string[]) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: queries.includes(query), media: query, addEventListener: () => undefined, removeEventListener: () => undefined }));
}
const WIDE_SIDEBAR = "(min-width: 1280px)";
const SOURCES_DOCKED = WIDE_SIDEBAR;
const PLAN: Stored = { id: "c-1", title: "Q3 plan changes", preview: "What changed?", messages: [] };

/** A conversation whose answer cites two documents. */
async function answered(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole("button", { name: "What changed in our latest plan?" }));
  await user.click(screen.getAllByRole("button", { name: "Send" })[0] as HTMLElement);
  const socket = await opened();
  socket.say({ type: "token", content: "A [1], B [2]." });
  const src = (source: string) => ({ text: "t", score: 0.1, source, node_id: "pc" });
  socket.say({ type: "done", sources: [src("/a/plan.pdf"), src("/a/notes.docx")], nodes_queried: ["pc"], conversation_id: "c-9" });
  await screen.findByRole("link", { name: "Source 2" });
}

describe("Ask panels", () => {
  afterEach(() => { vi.restoreAllMocks(); });

  it("folds the sidebar into a rail and back, and remembers it", async () => {
    windowMatching(WIDE_SIDEBAR);
    const { user } = await start("/ask");
    const toggle = await screen.findByRole("button", { name: "Collapse sidebar" });
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(toggle).toHaveAttribute("aria-controls", "main-nav");
    await user.click(toggle);
    expect(screen.getByRole("button", { name: "Expand sidebar" })).toHaveAttribute("aria-expanded", "false");
    // The page names stay for screen readers, and show in a tooltip.
    expect(screen.getAllByRole("link", { name: "Knowledge" })[0]).toHaveAttribute("data-tip", "Knowledge");
    expect(window.localStorage.getItem("tidani.sidebar")).toBe("collapsed");
    await user.click(screen.getByRole("button", { name: "Expand sidebar" }));
    expect(window.localStorage.getItem("tidani.sidebar")).toBe("expanded");
  });

  it("starts as a rail on a medium window, unless the person chose otherwise", async () => {
    window.localStorage.setItem("tidani.sidebar", "expanded");
    await start("/ask");
    expect(await screen.findByRole("button", { name: "Collapse sidebar" })).toHaveAttribute("aria-expanded", "true");
  });

  it("works with storage blocked", async () => {
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => { throw new Error("blocked"); });
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new Error("blocked"); });
    const { user } = await start("/ask", [PLAN]);
    await user.click(await screen.findByRole("button", { name: "Expand sidebar" }));
    expect(screen.getByRole("button", { name: "Collapse sidebar" })).toHaveAttribute("aria-expanded", "true");
    expect(await screen.findByRole("link", { name: /Q3 plan changes/ })).toBeInTheDocument();
  });

  it("is one sidebar: the plus, the pages and the history together; folded it keeps only the plus and the pages", async () => {
    windowMatching(WIDE_SIDEBAR);
    const { router, user } = await start("/ask", [PLAN]);
    const nav = await screen.findByRole("navigation", { name: "Main" });
    expect(within(nav).getByRole("link", { name: "New conversation" })).toHaveAttribute("href", "/ask");
    expect(within(nav).getByRole("link", { name: "Ask" })).toBeInTheDocument();
    expect(within(nav).getByRole("searchbox", { name: "Search conversations" })).toBeInTheDocument();
    // Clicking a conversation goes to it.
    await user.click(await within(nav).findByRole("link", { name: /Q3 plan changes/ }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask/c-1"); });
    expect(within(nav).getByRole("link", { name: /Q3 plan changes/ })).toHaveAttribute("aria-current", "page");

    await user.click(within(nav).getByRole("button", { name: "Collapse sidebar" }));
    expect(within(nav).queryByRole("searchbox", { name: "Search conversations" })).toBeNull();
    expect(within(nav).queryByRole("link", { name: /Q3 plan changes/ })).toBeNull();
    const plus = within(nav).getByRole("link", { name: "New conversation" });
    expect(plus).toHaveAttribute("data-tip", "New conversation");
    expect(within(nav).getByRole("link", { name: "Knowledge" })).toBeInTheDocument();
  });

  it("has no Conversations toggle and no title bar of its own on a computer", async () => {
    windowMatching(WIDE_SIDEBAR);
    await start("/ask", [PLAN]);
    await screen.findByRole("heading", { name: "Ask your first question" });
    expect(screen.queryByRole("button", { name: /conversations$/i })).toBeNull();
    // The only bar is the narrow-screen one, outside the page's own content.
    expect(screen.getByRole("main").querySelector("header")).toBeNull();
    expect(screen.getByRole("heading", { level: 1, name: "New conversation" })).toBeInTheDocument();
  });

  it("puts a plus in the narrow top bar, and the history in the menu", async () => {
    const { user } = await start("/ask", [PLAN]);
    const bar = (await screen.findAllByRole("link", { name: "New conversation" }))[0]?.closest("header");
    expect(bar).not.toBeNull();
    await user.click(within(bar as HTMLElement).getByRole("button", { name: "Menu" }));
    const menu = await screen.findByRole("dialog", { name: "Menu" });
    expect(within(menu).getByRole("link", { name: "New conversation" })).toBeInTheDocument();
    await user.click(await within(menu).findByRole("link", { name: /Q3 plan changes/ }));
    await waitFor(() => { expect(screen.queryByRole("dialog", { name: "Menu" })).toBeNull(); });
  });

  it("follows a citation into the sources drawer, marks the document, and closes with Escape", async () => {
    const { user } = await start("/ask");
    await answered(user);
    const row = screen.getByRole("button", { name: /^Sources \(2\)/ });
    expect(row).toHaveTextContent("plan.pdf, notes.docx");
    expect(row).toHaveAttribute("aria-expanded", "false");

    const citation = screen.getByRole("link", { name: "Source 2" });
    await user.click(citation);
    // The row under the answer opens, with the cited document marked...
    expect(row).toHaveAttribute("aria-expanded", "true");
    expect(document.getElementById("source-0-2")).toHaveAttribute("data-selected", "true");
    expect(document.getElementById("source-0-1")).not.toHaveAttribute("data-selected");
    // ...and so does the drawer, at the same one.
    const drawer = await screen.findByRole("dialog", { name: "Sources" });
    expect(document.getElementById("side-source-2")).toHaveAttribute("data-selected", "true");
    expect(within(drawer).getByText("notes.docx")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await waitFor(() => { expect(screen.queryByRole("dialog", { name: "Sources" })).toBeNull(); });
    await waitFor(() => { expect(screen.getByRole("link", { name: "Source 2" })).toHaveFocus(); });
  });

  it("opens the sources beside the conversation on a wide window, from the row only", async () => {
    windowMatching(SOURCES_DOCKED);
    const { user } = await start("/ask");
    await answered(user);
    expect(screen.queryByRole("region", { name: "Sources" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Open sources" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Open in panel" }));
    const drawer = await screen.findByRole("region", { name: "Sources" });
    await user.click(within(drawer).getByRole("button", { name: "Close sources" }));
    await waitFor(() => { expect(screen.queryByRole("region", { name: "Sources" })).toBeNull(); });
    await user.click(screen.getByRole("button", { name: "Open in panel" }));
    await screen.findByRole("region", { name: "Sources" });
    await user.keyboard("{Escape}");
    await waitFor(() => { expect(screen.queryByRole("region", { name: "Sources" })).toBeNull(); });
  });
});

describe("Voice", () => {
  it("records a question and puts its text in the box, to read before sending", async () => {
    const { cloud, user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.type(box(), "Also:");
    await user.click(screen.getByRole("button", { name: "Record a question" }));
    expect(await screen.findByText(/Recording/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Stop recording" }));
    await waitFor(() => { expect(box()).toHaveValue("Also: what changed in the Q3 plan"); });
    expect(cloud.calls).toContainEqual({ method: "POST", path: "/relay/transcribe", body: { name: "question.webm", type: "audio/webm;codecs=opus", size: 5 } });
    expect(track.stop).toHaveBeenCalled();
    // Nothing was asked.
    expect(FakeSocket.all).toEqual([]);
  });

  it("says when the microphone isn't allowed", async () => {
    microphone = () => Promise.reject(new DOMException("denied", "NotAllowedError"));
    const { user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.click(screen.getByRole("button", { name: "Record a question" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("TiDani can't use your microphone.");
  });

  it("says when voice is off on the server", async () => {
    transcribe = { status: 502, body: { detail: "Transcription failed" } };
    const { user } = await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    await user.click(screen.getByRole("button", { name: "Record a question" }));
    await user.click(await screen.findByRole("button", { name: "Stop recording" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Voice isn't available right now. Type your question instead.");
    expect(box()).toHaveValue("");
  });

  it("isn't offered where the browser can't record", async () => {
    vi.stubGlobal("MediaRecorder", undefined);
    await start("/ask");
    await screen.findByRole("heading", { name: "Ask your first question" });
    expect(screen.queryByRole("button", { name: "Record a question" })).toBeNull();
  });
});
