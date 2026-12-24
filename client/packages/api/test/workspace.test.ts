import { ApiError, Http, billingApi, workspaceApi, type Session } from "../src";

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
  return { seen, api: { ...workspaceApi(http), billing: billingApi(http) } };
}

describe("workspace daily counts", () => {
  it("reads one entry per day for a range", async () => {
    const { api, seen } = setup(() => Response.json([{ day: "2026-11-02", total: 5, successful: 4, failed: 1, extra: 1 }]));
    expect(await api.daily("7d")).toEqual([{ day: "2026-11-02", total: 5, successful: 4, failed: 1 }]);
    const url = new URL(seen[0]?.url ?? "");
    expect([seen[0]?.method, url.pathname, url.searchParams.get("range")]).toEqual(["GET", "/relay/metrics/daily", "7d"]);
  });

  it("rejects a member (403)", async () => {
    const { api } = setup(() => Response.json({ detail: "Forbidden" }, { status: 403 }));
    await expect(api.daily("24h")).rejects.toBeInstanceOf(ApiError);
  });
});

describe("workspace billing payment", () => {
  it("reads payment state, and defaults it when the cloud sends none", async () => {
    const full = setup(() => Response.json({ status: "active", plan: "growth", payment: { state: "active", plan: "growth", renews_at: 1790000000000, can_manage: true, configured: true } }));
    expect((await full.api.billing.status()).payment).toEqual({ state: "active", plan: "growth", renews_at: 1790000000000, can_manage: true, configured: true });
    const bare = setup(() => Response.json({ status: "active", plan: "growth" }));
    expect((await bare.api.billing.status()).payment).toEqual({ state: "none", plan: null, renews_at: null, can_manage: false, configured: false });
    const other = setup(() => Response.json({ status: "active", plan: "growth", payment: { state: "past_due", plan: "growth" } }));
    expect((await other.api.billing.status()).payment).toMatchObject({ state: "past_due", can_manage: false, configured: false });
  });

  it("reads the per-person and server limits, and leaves them undefined for an older cloud", async () => {
    const full = setup(() => Response.json({ status: "active", plan: "growth", limits: { people: 25, computers: 15, per_person: 3, servers: 1 }, usage: { people: 3, computers: 4, servers: 1 } }));
    const got = await full.api.billing.status();
    expect(got.limits).toMatchObject({ per_person: 3, servers: 1 });
    expect(got.usage?.servers).toBe(1);
    const old = setup(() => Response.json({ status: "active", plan: "growth", limits: { people: 25, computers: 15 }, usage: { people: 3, computers: 4 } }));
    const older = await old.api.billing.status();
    expect(older.limits?.per_person).toBeUndefined();
    expect(older.usage?.servers).toBe(0);
  });

  it("reads limits and usage when sent, and leaves them out when not", async () => {
    const full = setup(() => Response.json({ status: "active", plan: "starter", limits: { people: 5, computers: null }, usage: { people: 3, computers: 1 } }));
    expect(await full.api.billing.status()).toMatchObject({ limits: { people: 5, computers: null }, usage: { people: 3, computers: 1 } });
    const bare = setup(() => Response.json({ status: "active", plan: "starter", limits: null }));
    const status = await bare.api.billing.status();
    expect(status.limits).toBeUndefined();
    expect(status.usage).toBeUndefined();
  });

  it("asks for a checkout and a portal and returns the url", async () => {
    const { api, seen } = setup(() => Response.json({ url: "https://stripe.example/pay" }));
    expect(await api.billing.stripeCheckout("starter")).toBe("https://stripe.example/pay");
    expect(await api.billing.stripePortal()).toBe("https://stripe.example/pay");
    expect(seen.map((r) => [r.method, new URL(r.url).pathname])).toEqual([["POST", "/billing/stripe/checkout"], ["POST", "/billing/stripe/portal"]]);
    expect(await seen[0]?.json()).toEqual({ plan: "starter", return_path: "/workspace/billing" });
  });

  it("passes on the cloud's refusal", async () => {
    const { api } = setup(() => Response.json({ detail: "Payments are not set up yet." }, { status: 503 }));
    await expect(api.billing.stripePortal()).rejects.toMatchObject({ status: 503, message: "Payments are not set up yet." });
  });
});
