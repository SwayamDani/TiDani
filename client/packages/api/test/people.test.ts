import { ApiError, Http, authApi, peopleApi, teamsApi, type Session } from "../src";

function setup(handler: (r: Request) => Response) {
  const seen: Request[] = [];
  const fake = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    seen.push(request.clone());
    return Promise.resolve(handler(request));
  });
  const http = new Http({ baseUrl: "https://api.example", client: "web", fetch: fake });
  const session: Session = { access: () => Promise.resolve("t"), renew: () => Promise.resolve(null) };
  http.useSession(session);
  return { seen, people: peopleApi(http), teams: teamsApi(http), auth: authApi(http) };
}
const json = (body: unknown, status = 200) => Response.json(body, { status });
const path = (r: Request | undefined) => new URL(r?.url ?? "").pathname;

describe("people names and invite links", () => {
  it("reads names, null when there is none", async () => {
    const { people } = setup(() => json([
      { email: "a@x.io", name: "Ana", role: "user", clearance: "A", status: "active" },
      { email: "b@x.io", name: null, role: "user", clearance: "A", status: "pending" },
      { email: "c@x.io", role: "user", clearance: "A", status: "active" },
    ]));
    expect((await people.list()).map((p) => p.name)).toEqual(["Ana", null, null]);
  });

  it("reads names on team members", async () => {
    const { teams } = setup(() => json([{ id: "t", name: "T", parent_team_id: null, level: null, nodes: [], members: [{ email: "a@x.io", name: "Ana", role: "member", clearance: "A" }] }]));
    expect((await teams.list())[0]?.members[0]?.name).toBe("Ana");
  });

  it("adds a pending person and returns the link", async () => {
    const { people, seen } = setup(() => json({ success: true, email: "n@x.io", invite_url: "https://app/invite?token=abc", expires_at: "2026-12-03T00:00:00Z" }));
    expect(await people.add("n@x.io", "user", "A", "Nina")).toEqual({ email: "n@x.io", inviteUrl: "https://app/invite?token=abc", expiresAt: "2026-12-03T00:00:00Z" });
    expect(path(seen[0])).toBe("/relay/workspace-users/add");
    expect(await seen[0]?.json()).toEqual({ email: "n@x.io", role: "user", clearance: "A", name: "Nina" });
  });

  it("leaves the name out when none is given, and has no link for someone already in", async () => {
    const { people, seen } = setup(() => json({ success: true, email: "n@x.io" }));
    expect(await people.add("n@x.io", "user", "A")).toEqual({ email: "n@x.io", inviteUrl: null, expiresAt: null });
    expect(await seen[0]?.json()).toEqual({ email: "n@x.io", role: "user", clearance: "A" });
  });

  it("gets a link without an email, and resends with one", async () => {
    const { people, seen } = setup(() => json({ invite_url: "https://app/i?t=1", expires_at: "2026-12-03T00:00:00Z" }));
    const want = { inviteUrl: "https://app/i?t=1", expiresAt: "2026-12-03T00:00:00Z" };
    expect(await people.inviteLink("n@x.io")).toEqual(want);
    expect(await people.resendInvite("n@x.io")).toEqual(want);
    expect(seen.map(path)).toEqual(["/relay/workspace-users/invite-link", "/relay/workspace-users/resend-invite"]);
    expect(await seen[1]?.json()).toEqual({ email: "n@x.io" });
  });

  it("renames the signed-in person", async () => {
    const me = { email: "a@x.io", name: "Ana R", orchestrator_id: "o", role: "user", clearance: "A", is_owner: false, memberships: [] };
    const { auth, seen } = setup(() => json(me));
    expect((await auth.updateName("Ana R")).name).toBe("Ana R");
    expect(seen[0]?.method).toBe("PATCH");
    expect(path(seen[0])).toBe("/auth/me");
    expect(await seen[0]?.json()).toEqual({ name: "Ana R" });
  });

  it("surfaces a refused name", async () => {
    const { auth } = setup(() => json({ detail: [{ loc: ["body", "name"], msg: "String should have at least 1 character", type: "x" }] }, 422));
    const err = await auth.updateName("").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).fields[0]?.loc).toEqual(["body", "name"]);
  });
});
