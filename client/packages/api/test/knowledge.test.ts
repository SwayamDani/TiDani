import { ApiError, Http, isUnmatched, staleRules, knowledgeApi, driveApi, type Session } from "../src";

function setup(handler: (r: Request) => Response) {
  const seen: Request[] = [];
  const fake = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    seen.push(request.clone());
    return Promise.resolve(handler(request));
  });
  const fetch = fake as unknown as typeof globalThis.fetch;
  const http = new Http({ baseUrl: "https://api.example", client: "web", fetch });
  const session: Session = { access: () => Promise.resolve("t"), renew: () => Promise.resolve(null) };
  http.useSession(session);
  return { http, seen, api: knowledgeApi(http) };
}
const json = (body: unknown, status = 200) => Response.json(body, { status });

describe("knowledge calls", () => {
  it("lists computers, tolerating extra fields", async () => {
    const { api, seen } = setup(() => json([{ name: "a b", status: "online", min_clearance: "A", scope: "team", owned_by_caller: true, sources: [], compute_score: 0, description: "", more: 1 }]));
    const got = await api.nodes();
    expect(got[0]?.name).toBe("a b");
    expect(seen[0]?.method).toBe("GET");
    expect(new URL(seen[0]?.url ?? "").pathname).toBe("/relay/nodes");
  });

  it("reads a summary", async () => {
    const { api, seen } = setup(() => json({ node_name: "a b", files: { ".pdf": 2 } }));
    const got = await api.nodeSummary("a b");
    expect(got).toEqual({ node_name: "a b", description: "", files: { ".pdf": 2 } });
    expect(new URL(seen[0]?.url ?? "").pathname).toBe("/relay/nodes/a%20b/summary");
  });

  it("sets a description", async () => {
    const { api, seen } = setup(() => json({ node_name: "n", description: "hi" }));
    await api.setNodeDescription("n", "hi");
    expect(seen[0]?.method).toBe("PUT");
    expect(new URL(seen[0]?.url ?? "").pathname).toBe("/relay/nodes/n/description");
    expect(await seen[0]?.json()).toEqual({ description: "hi" });
  });

  const rules = { version: 3, entries: [{ path: "docs/", path_kind: "prefix", line_start: 0, line_end: 0, level: "C", updated_by: "a@b.c", updated_at: null }], unmatched: ["docs/"] };

  it("reads rules and flags the unmatched ones", async () => {
    const { api, seen } = setup(() => json(rules));
    const got = await api.classifications("n");
    expect(new URL(seen[0]?.url ?? "").pathname).toBe("/relay/nodes/n/classifications");
    const entry = got.entries[0];
    expect(entry && isUnmatched(entry, got.unmatched)).toBe(true);
    expect(isUnmatched({ path: "a\\b", path_kind: "file" }, ["a/b"])).toBe(true);
    expect(isUnmatched({ path: "a", path_kind: "file" }, undefined)).toBe(false);
  });

  it("posts one rule, null clearing it", async () => {
    const { api, seen } = setup(() => json({ ...rules, entries: [] }));
    await api.setClassification("n", { path: "x.md", level: null, expected_version: 3 });
    expect(seen[0]?.method).toBe("POST");
    expect(await seen[0]?.json()).toEqual({ path: "x.md", level: null, expected_version: 3 });
  });

  it("sends expected_version on one rule and on a replace", async () => {
    const { api, seen } = setup(() => json(rules));
    await api.setClassification("n", { path: "x.md", level: "B", expected_version: 3 });
    await api.replaceClassifications("n", [{ path: "x.md", level: "B" }], 3);
    await api.replaceClassifications("n", [], 4);
    expect(await seen[0]?.json()).toEqual({ path: "x.md", level: "B", expected_version: 3 });
    expect(seen[1]?.method).toBe("PUT");
    expect(await seen[1]?.json()).toEqual({ entries: [{ path: "x.md", level: "B" }], expected_version: 3 });
    expect(await seen[2]?.json()).toEqual({ entries: [], expected_version: 4 });
  });

  it("defaults what the computer applied when the cloud sends none, and reads it when it does", async () => {
    const { api } = setup(() => json(rules));
    expect((await api.classifications("n")).applied).toEqual({ version: null, reported_at: null, retag: null });
    const applied = { version: 2, reported_at: 1_700_000_000_000, retag: { in_progress: true, done: 5, total: 20, target_version: 3, failed: false } };
    const withApplied = setup(() => json({ ...rules, applied }));
    expect((await withApplied.api.classifications("n")).applied).toEqual(applied);
  });

  it("asks a computer to apply its rules now, and reads both answers", async () => {
    const online = setup(() => json({ pushed: true }));
    expect(await online.api.applyClassifications("n")).toEqual({ pushed: true });
    expect(online.seen[0]?.method).toBe("POST");
    expect(new URL(online.seen[0]?.url ?? "").pathname).toBe("/relay/nodes/n/classifications/apply");
    const offline = setup(() => json({ pushed: false, reason: "offline" }));
    expect(await offline.api.applyClassifications("n")).toEqual({ pushed: false, reason: "offline" });
  });

  it("surfaces a 403 on apply", async () => {
    const { api } = setup(() => json({ detail: "Admin role required" }, 403));
    const err = await api.applyClassifications("n").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(403);
  });

  it("reads the current rules out of a 409", async () => {
    const { api } = setup(() => json({ detail: "The rules changed since you loaded them; nothing was saved.", current: rules }, 409));
    const err = await api.setClassification("n", { path: "x.md", level: "B", expected_version: 1 }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(409);
    expect(staleRules(err)?.version).toBe(3);
    expect(staleRules(err)?.entries[0]?.path).toBe("docs/");
  });

  it("reads no rules from other errors", () => {
    expect(staleRules(new ApiError("http", 409, "Email already registered", [], { detail: "x" }))).toBeNull();
    expect(staleRules(new ApiError("http", 403, "no", [], { current: rules }))).toBeNull();
    expect(staleRules(new Error("x"))).toBeNull();
  });

  it("reads history with a path filter", async () => {
    const row = { id: 1, path: "x", line_start: 0, line_end: 0, action: "create", old_level: null, new_level: "B", version: 1, actor: "a", created_at: null };
    const { api, seen } = setup(() => json({ history: [row] }));
    expect(await api.classificationHistory("n", { path: "x" })).toHaveLength(1);
    expect(new URL(seen[0]?.url ?? "").search).toBe("?path=x");
  });

  it("surfaces 403 and 404 as ApiError", async () => {
    for (const status of [403, 404]) {
      const { api } = setup(() => json({ detail: "no" }, status));
      const err = await api.classifications("n").catch((e: unknown) => e);
      expect(err).toBeInstanceOf(ApiError);
      expect((err as ApiError).status).toBe(status);
    }
  });

  it("rejects a malformed body", async () => {
    const { api } = setup(() => json({ version: "x", entries: [] }));
    await expect(api.classifications("n")).rejects.toBeInstanceOf(ApiError);
  });
});

describe("drive connect link", () => {
  it("posts for a one-time url", async () => {
    const { http, seen } = setup(() => json({ url: "https://x/start?ticket=t" }));
    expect(await driveApi(http).connectLink("s1")).toBe("https://x/start?ticket=t");
    expect(seen[0]?.method).toBe("POST");
    expect(new URL(seen[0]?.url ?? "").pathname).toBe("/connectors/gdrive/oauth/link");
    expect(await seen[0]?.json()).toEqual({ session_id: "s1" });
  });
});
