import { ApiError, Http, computersApi, type Session } from "../src";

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
  return { seen, api: computersApi(http) };
}
const json = (body: unknown, status = 200) => Response.json(body, { status });
const path = (r: Request | undefined) => new URL(r?.url ?? "").pathname;

describe("computer admin calls", () => {
  it("restarts a computer by name", async () => {
    const { api, seen } = setup(() => json({ success: true }));
    await expect(api.restart("a b")).resolves.toBeUndefined();
    expect(seen[0]?.method).toBe("POST");
    expect(path(seen[0])).toBe("/relay/nodes/a%20b/restart");
  });

  it("reports a computer that is not connected as an error", async () => {
    const { api } = setup(() => json({ detail: "Node 'a' is not currently connected" }, 503));
    await expect(api.restart("a")).rejects.toBeInstanceOf(ApiError);
  });

  it("reads the routing setting and the shadow gate", async () => {
    const { api, seen } = setup(() => json({ mode: "shadow", live: false, profiled: 3, sessions: 214, recall: 0.96, warmth: 0.5, auditShare: 0.1, extra: 1 }));
    expect(await api.routing()).toEqual({ mode: "shadow", live: false, profiled: 3, sessions: 214, recall: 0.96, warmth: 0.5, auditShare: 0.1 });
    expect(seen[0]?.method).toBe("GET");
    expect(path(seen[0])).toBe("/relay/routing");
  });

  it("accepts no recall before any answer", async () => {
    const { api } = setup(() => json({ mode: "off", live: false, profiled: 0, sessions: 0, recall: null, warmth: 0, auditShare: 0.2 }));
    expect((await api.routing()).recall).toBeNull();
  });

  it("sets the routing mode and returns the new state", async () => {
    const { api, seen } = setup(() => json({ mode: "on", live: false, profiled: 3, sessions: 10, recall: null, warmth: 0, auditShare: 0.2 }));
    const got = await api.setRouting("on");
    expect(seen[0]?.method).toBe("PUT");
    expect(path(seen[0])).toBe("/relay/routing");
    expect(await seen[0]?.json()).toEqual({ mode: "on" });
    expect(got.live).toBe(false);
  });

  it("rejects a mode the cloud does not know", async () => {
    const { api } = setup(() => json({ mode: "maybe", live: false, profiled: 0, sessions: 0, recall: null, warmth: 0, auditShare: 0.2 }));
    await expect(api.routing()).rejects.toThrow();
  });
});

describe("workspace servers", () => {
  it("reads kind and owner, and defaults them for an older cloud", async () => {
    const base = { status: "online", scope: "company", min_clearance: "A", owned_by_caller: false };
    const { api } = setup(() => json([
      { ...base, name: "a", node_id: "n1", kind: "computer", owner: "ana@acme.example" },
      { ...base, name: "srv", node_id: "n2", kind: "server", owner: null },
      { ...base, name: "old" },
    ]));
    const list = await api.list();
    expect(list.map((c) => [c.kind, c.owner])).toEqual([["computer", "ana@acme.example"], ["server", null], ["computer", null]]);
    expect(list[2]?.node_id).toBeNull();
  });

  it("creates a server key with an empty body", async () => {
    const { api, seen } = setup(() => json({ key: "k-123", expires_at: "2026-11-07T10:00:00Z" }));
    expect(await api.createServerKey()).toEqual({ key: "k-123", expires_at: "2026-11-07T10:00:00Z" });
    expect(seen[0]?.method).toBe("POST");
    expect(path(seen[0])).toBe("/relay/server-nodes/enroll-key");
    expect(await seen[0]?.json()).toEqual({});
  });

  it("surfaces a plan_limit refusal with its code", async () => {
    const { api } = setup(() => json({ detail: "Your plan allows 1 server", code: "plan_limit" }, 409));
    await expect(api.createServerKey()).rejects.toMatchObject({ status: 409, code: "plan_limit", message: "Your plan allows 1 server" });
  });
});
