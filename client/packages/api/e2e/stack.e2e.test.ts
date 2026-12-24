// @tidani/api against the real stack in e2e/ (docker compose: the Workers, two aligners,
// the stub LLM). Start it with `cd e2e && E2E_KEEP=1 uv run pytest <one test>`, then run
// `E2E_API=http://127.0.0.1:28787 pnpm test:e2e`. Every answer is checked by the same
// schemas the apps use, so a shape this client gets wrong fails here.

import { ApiError, createApi, memoryStore, selfRefreshingSession, webSession, type AnswerFrame, type LostReason, type SocketLike } from "../src";

const API = process.env["E2E_API"] ?? "";
// e2e/tests/conftest.py: the seeded people and their one password.
const PASSWORD = "e2e-Password-1234";
const OWNER = "owner-a@e2e.example";
const LOW = "low-a@e2e.example";
const QUESTION = "What does the company handbook say about quarterly planning?";

/** Signed in as the desktop app is: both tokens held here. (The website's cookie session has its own test.) */
async function signedIn(email: string, password = PASSWORD) {
  const store = memoryStore();
  const options = { baseUrl: API, client: "desktop" as const };
  const session = selfRefreshingSession({ ...options, store });
  const api = createApi(options, session);
  const { tokens } = await api.auth.login(email, password);
  if (tokens.refresh === undefined) throw new Error("no refresh token for the desktop");
  await session.signIn({ access: tokens.access, refresh: tokens.refresh });
  return { api, session, store };
}

function ask(api: ReturnType<typeof createApi>, prompt: string) {
  return new Promise<{ frames: AnswerFrame[]; lost: LostReason | null; conversation: string | null }>((resolve) => {
    const frames: AnswerFrame[] = [];
    let conversation: string | null = null;
    void api.question({
      onFrame: (f) => {
        frames.push(f);
        if (f.type === "done" || f.type === "error") resolve({ frames, lost: null, conversation });
      },
      onConversation: (c) => { conversation = c; },
      onLost: (lost) => { resolve({ frames, lost, conversation }); },
    }).ask({ prompt });
  });
}

type Person = Awaited<ReturnType<typeof signedIn>>;

// The stack's WEB_BASE_URL (control's wrangler.jsonc defaults): a browser on the website sends it as Origin.
const WEBSITE = "http://127.0.0.1:3000";

/** A browser on the website, as far as cookies go: one jar, the website's Origin on every call. */
function browser() {
  let jar = "";
  const fetchAsWebsite: typeof fetch = async (input, init) => {
    const request = new Request(input, init);
    const headers = new Headers(request.headers);
    headers.set("Origin", WEBSITE);
    if (request.credentials === "include" && jar !== "") headers.set("Cookie", jar);
    const response = await fetch(new Request(request, { headers }));
    for (const set of response.headers.getSetCookie()) {
      const [pair = ""] = set.split(";");
      if (!pair.startsWith("__Secure-swarm_refresh=")) continue;
      jar = /Max-Age=0/.test(set) ? "" : pair;
    }
    return response;
  };
  return { fetch: fetchAsWebsite, cookie: () => jar };
}

describe.skipIf(API === "")("the website's session, against the e2e stack", () => {
  it("signs in into a cookie, survives a reload, refreshes once across tabs, and signs out", async () => {
    const b = browser();
    const tab = () => {
      const session = webSession({ baseUrl: API, fetch: b.fetch, lock: sharedLock });
      return { session, api: createApi({ baseUrl: API, client: "web", fetch: b.fetch }, session) };
    };
    const first = tab();
    const { tokens, accountRestored } = await first.api.auth.login(LOW, PASSWORD);
    expect(tokens.refresh).toBeUndefined();
    expect(accountRestored).toBe(false);
    expect(b.cookie()).toMatch(/^__Secure-swarm_refresh=rt2\./);
    await first.session.signIn(tokens);
    expect((await first.api.auth.me()).email).toBe(LOW);

    // A reload: nothing in memory, the cookie alone.
    const reloaded = tab();
    expect(await reloaded.session.restore()).toBe(true);
    expect((await reloaded.api.auth.me()).email).toBe(LOW);

    // Two tabs refreshing at once take turns; both come out signed in, the cookie rotated twice.
    const before = b.cookie();
    const [a, c] = [tab(), tab()];
    expect(await Promise.all([a.session.restore(), c.session.restore()])).toEqual([true, true]);
    expect(b.cookie()).not.toBe(before);
    expect((await a.api.auth.me()).email).toBe(LOW);
    expect((await c.api.auth.me()).email).toBe(LOW);

    // Signing out clears the cookie; the next reload is signed out.
    await a.api.auth.signOutEverywhere();
    expect(b.cookie()).toBe("");
    expect(await tab().session.restore()).toBe(false);
  });
});

/** navigator.locks for these tabs: one queue. */
let lockQueue = Promise.resolve();
const sharedLock = <T,>(task: () => Promise<T>): Promise<T> => {
  const run = lockQueue.then(task);
  lockQueue = run.then(() => undefined, () => undefined);
  return run;
};

describe.skipIf(API === "")("against the e2e stack", () => {
  // Signed in once each: the gateway allows 10 sign-ins a minute from one address.
  let owner: Person;
  let low: Person;
  beforeAll(async () => {
    owner = await signedIn(OWNER);
    low = await signedIn(LOW);
  });

  it("says who is signed in, and spends a refresh token once", async () => {
    const { api, session, store } = owner;
    const me = await api.auth.me();
    expect(me).toMatchObject({ email: OWNER, role: "admin", is_owner: true });
    expect(me.orchestrator_id).not.toBeNull();

    const before = await store.load();
    if (before === null) throw new Error("no tokens");
    const fresh = await Promise.all([session.renew(before.access), session.renew(before.access)]);
    expect(fresh[0]).toBe(fresh[1]);
    expect(fresh[0]).not.toBeNull();
    // The refresh token rotated. (The access token can come out identical within one second.)
    expect((await store.load())?.refresh).not.toBe(before.refresh);
    // Not re-sent to check it's spent: a spent one reused signs that whole sign-in out.
    expect((await api.auth.me()).email).toBe(OWNER);
  });

  it("refuses a wrong password with the server's words", async () => {
    // A throwaway account: failed attempts count against the account they name.
    const email = `client-wrong-${String(Date.now())}@e2e.example`;
    await createApi({ baseUrl: API, client: "desktop" }, { access: () => Promise.resolve(null), renew: () => Promise.resolve(null) }).auth.register(email, PASSWORD);
    const err = await signedIn(email, "not-the-password").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(401);
    expect((err as ApiError).message).toBe("Invalid credentials");
  });

  it("reads the workspace: health, company, computers and what they hold", async () => {
    const { api } = owner;
    expect(await api.computers.health()).toMatchObject({ connected: true });
    expect(await api.computers.company()).toBe("E2E Org A");
    const computers = await api.computers.list();
    expect(computers.map((c) => c.name)).toContain("laptop");
    // A computer reports what it holds a little after it connects: wait for the first report.
    let held = 0;
    for (let i = 0; i < 60 && held === 0; i++) {
      held = Object.values((await api.computers.holdings("laptop")).files).reduce((a, b) => a + b, 0);
      if (held === 0) await new Promise((resolve) => setTimeout(resolve, 2_000));
    }
    expect(held).toBeGreaterThan(0);
    const rules = await api.computers.rules("laptop");
    expect(rules.entries.map((r) => r.path).join(" ")).toContain("secret.md");
    expect(rules.entries.every((r) => !/^[0-9a-f-]{36}$/.test(r.updated_by))).toBe(true);
    expect(Array.isArray(await api.computers.ruleHistory("laptop", { limit: 5 }))).toBe(true);
  });

  it("keeps a member out of the admin calls", async () => {
    const { api } = low;
    expect((await api.auth.me()).role).toBe("user");
    await expect(api.computers.rules("laptop")).rejects.toMatchObject({ status: 403 });
    await expect(api.workspace.summary()).rejects.toMatchObject({ status: 403 });
  });

  it("lists people, and runs a team from creation to deletion", async () => {
    const { api } = owner;
    const people = await api.people.list();
    expect(people.map((p) => p.email)).toEqual(expect.arrayContaining([OWNER, LOW]));
    expect(Array.isArray(await api.people.pendingRemovals())).toBe(true);
    expect((await api.people.reach(LOW)).email).toBe(LOW);

    const name = `Client e2e ${String(Date.now())}`;
    const team = await api.teams.create(name, "Checks the client's calls", null);
    try {
      const other = await api.teams.create(`${name} partner`, "", null);
      expect((await api.teams.get(team.id)).name).toBe(name);
      expect((await api.teams.update(team.id, { description: "Renamed by the e2e suite" })).description).toBe("Renamed by the e2e suite");
      expect((await api.teams.addMember(team.id, LOW, "member", "A")).members.map((m) => m.email)).toContain(LOW);
      expect((await api.teams.updateMember(team.id, LOW, { clearance: "B", role: "lead" })).members.find((m) => m.email === LOW))
        .toMatchObject({ clearance: "B", role: "lead" });
      expect((await api.people.teamsOf(LOW)).map((t) => t.id)).toContain(team.id);
      expect((await api.teams.addComputer(team.id, "laptop")).nodes).toContain("laptop");
      await api.teams.share(team.id, other.id, "B");
      const tree = await api.teams.tree();
      expect(tree.find((t) => t.id === team.id)?.collaborates_with.map((c) => c.team_id)).toContain(other.id);
      await api.teams.unshare(team.id, other.id);
      expect((await api.teams.removeComputer(team.id, "laptop")).nodes).not.toContain("laptop");
      expect((await api.teams.removeMember(team.id, LOW)).members.map((m) => m.email)).not.toContain(LOW);
      await api.teams.remove(other.id);
    } finally {
      await api.teams.remove(team.id);
    }
    expect((await api.teams.list()).map((t) => t.id)).not.toContain(team.id);
  });

  it("reads activity, analytics, billing and Drive", async () => {
    const { api } = owner;
    expect(Array.isArray(await api.workspace.activity({ limit: 20 }))).toBe(true);
    expect((await api.workspace.summary("24h")).total_queries).toBeGreaterThanOrEqual(0);
    const breakdown = await api.workspace.breakdown("30d");
    expect([Array.isArray(breakdown.topics), Array.isArray(breakdown.per_node)]).toEqual([true, true]);
    expect(Array.isArray(await api.workspace.byTeam("30d"))).toBe(true);
    expect((await api.billing.status()).status).toBe("active");
    expect(await api.drive.link()).toEqual({ connected: false });
    expect(await api.drive.synced()).toEqual([]);
  });

  it("asks a question and keeps it in history", async () => {
    const { api } = owner;
    const { frames, lost, conversation } = await ask(api, QUESTION);
    expect(lost).toBeNull();
    const done = frames.at(-1);
    expect(done?.type).toBe("done");
    if (done?.type !== "done") return;
    expect(done.sources.map((s) => s.source).join(" ")).toContain("public.md");
    expect(conversation).toBe(done.conversation_id);

    const messages = await api.history.messages(done.conversation_id);
    expect(messages.map((m) => m.role)).toEqual(["user", "assistant"]);
    expect(messages[1]?.metadata.sources.length).toBeGreaterThan(0);
    // History never holds the retrieved text.
    expect(messages[1]?.metadata.sources.every((s) => s.text === "")).toBe(true);
    const renamed = await api.history.rename(done.conversation_id, "Quarterly planning");
    expect(renamed.title).toBe("Quarterly planning");
    expect((await api.history.list()).map((c) => c.id)).toContain(done.conversation_id);
    await api.history.remove(done.conversation_id);
    expect((await api.history.list()).map((c) => c.id)).not.toContain(done.conversation_id);
  });

  it("resumes an answer after the socket drops mid-stream", async () => {
    const { session } = owner;
    let dropped = false;
    const open = (url: string, protocols: string[]): SocketLike => {
      const ws = new WebSocket(url, protocols);
      // Cut the first socket as soon as the answer starts streaming.
      ws.addEventListener("message", (event: MessageEvent) => {
        if (dropped || typeof event.data !== "string") return;
        if ((JSON.parse(event.data) as { type?: string }).type === "token") {
          dropped = true;
          ws.close(4000);
        }
      });
      return ws as unknown as SocketLike;
    };
    const resumable = createApi({ baseUrl: API, client: "desktop", openSocket: open }, session);
    const result = await new Promise<{ frames: AnswerFrame[]; lost: LostReason | null }>((resolve) => {
      const frames: AnswerFrame[] = [];
      void resumable.question({
        onFrame: (f) => {
          frames.push(f);
          if (f.type === "done" || f.type === "error") resolve({ frames, lost: null });
        },
        onLost: (lost) => { resolve({ frames, lost }); },
      }).ask({ prompt: QUESTION });
    });
    expect(dropped).toBe(true);
    expect(result.lost).toBeNull();
    expect(result.frames.at(-1)?.type).toBe("done");
  });

  it("says why a socket was refused: an account with no workspace", async () => {
    const options = { baseUrl: API, client: "desktop" as const };
    const store = memoryStore();
    const session = selfRefreshingSession({ ...options, store });
    const api = createApi(options, session);
    const { tokens: fresh } = await api.auth.register(`client-loner-${String(Date.now())}@e2e.example`, PASSWORD);
    if (fresh.refresh === undefined) throw new Error("no refresh token for the desktop");
    await session.signIn({ access: fresh.access, refresh: fresh.refresh });
    const { lost } = await ask(api, "hello");
    expect(lost).toBe("no_workspace");
  });

  it("refuses a question that is too long, with its code", async () => {
    const { api } = owner;
    const { frames } = await ask(api, "x".repeat(16_001));
    expect(frames.at(-1)).toMatchObject({ type: "error", code: "too_large" });
  });

  it("watches a computer's live log, and refuses a member", async () => {
    const { api } = owner;
    // A quiet node sends nothing; whatever it does send must be a line or a coded error.
    const heard: string[] = [];
    await new Promise<void>((resolve) => {
      const stop = api.watchLog("laptop", {
        onLine: () => heard.push("line"),
        onError: (code) => heard.push(code),
      });
      setTimeout(() => { stop(); resolve(); }, 5_000);
    });
    expect(heard.every((h) => h === "line" || h === "node_offline")).toBe(true);

    // A member is no admin of the node: told so, not just disconnected.
    const refused = await new Promise<string>((resolve) => {
      const stop = low.api.watchLog("laptop", { onLine: () => undefined, onError: (code) => { stop(); resolve(code); } });
    });
    expect(refused).toBe("not_allowed");
  });
});
