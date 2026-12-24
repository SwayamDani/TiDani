import { z } from "zod";

import { ApiError, Http, memoryStore, selfRefreshingSession, type Session } from "../src";

type Handler = (request: Request) => Response | Promise<Response>;

/** A fetch that answers from `handler` and keeps every request it saw. */
function fakeFetch(handler: Handler) {
  const seen: Request[] = [];
  const fn = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    seen.push(request.clone());
    return handler(request);
  });
  return { fetch: fn as unknown as typeof fetch, seen };
}

const json = (body: unknown, status = 200) => Response.json(body, { status });

function fixedSession(token: string | null, renewed: string | null = null) {
  const renew = vi.fn<Session["renew"]>(() => Promise.resolve(renewed));
  const session: Session = { access: () => Promise.resolve(token), renew };
  return Object.assign(session, { renewed: renew });
}

const Thing = z.object({ name: z.string() });

describe("Http", () => {
  it("sends the token, the client's name and JSON, and checks the answer", async () => {
    const { fetch, seen } = fakeFetch(() => json({ name: "finance-laptop", extra: 1 }));
    const http = new Http({ baseUrl: "https://api.example/", client: "web", fetch });
    http.useSession(fixedSession("access-1"));
    const got = await http.json({ method: "POST", path: "/relay/x", json: { a: 1 }, query: { q: "a b", none: undefined } }, Thing);
    expect(got).toEqual({ name: "finance-laptop" });
    const request = seen[0];
    expect(request?.url).toBe("https://api.example/relay/x?q=a+b");
    expect(request?.headers.get("Authorization")).toBe("Bearer access-1");
    expect(request?.headers.get("X-Swarm-Client")).toBe("web");
    expect(request?.headers.get("Content-Type")).toBe("application/json");
    expect(await request?.text()).toBe('{"a":1}');
    expect(request?.credentials).toBe("omit");
  });

  it("renews the token once on a 401 and retries", async () => {
    const { fetch, seen } = fakeFetch((r) => (r.headers.get("Authorization") === "Bearer new" ? json({ name: "ok" }) : json({ detail: "expired" }, 401)));
    const http = new Http({ baseUrl: "https://api.example", client: "web", fetch });
    const session = fixedSession("old", "new");
    http.useSession(session);
    await expect(http.json({ method: "GET", path: "/relay/x" }, Thing)).resolves.toEqual({ name: "ok" });
    expect(session.renewed).toHaveBeenCalledExactlyOnceWith("old");
    expect(seen).toHaveLength(2);
  });

  it("reports a signed-out session when renewing fails, without a third request", async () => {
    const { fetch, seen } = fakeFetch(() => json({ detail: "expired" }, 401));
    const http = new Http({ baseUrl: "https://api.example", client: "web", fetch });
    http.useSession(fixedSession("old", null));
    const err = await http.json({ method: "GET", path: "/relay/x" }, Thing).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).signedOut).toBe(true);
    expect(seen).toHaveLength(1);
  });

  it("refuses an authenticated call with no session before reaching the network", async () => {
    const { fetch, seen } = fakeFetch(() => json({}));
    const http = new Http({ baseUrl: "https://api.example", client: "web", fetch });
    http.useSession(fixedSession(null));
    await expect(http.empty({ method: "POST", path: "/auth/sign-out" })).rejects.toMatchObject({ status: 401 });
    expect(seen).toHaveLength(0);
  });

  it("shows the server's detail, a 422's fields, and a generic line for anything else", async () => {
    const answers = [
      json({ detail: "Team not found" }, 404),
      json({ detail: [{ loc: ["body", "title"], msg: "too long", type: "string_too_long" }] }, 422),
      new Response("<html>bad gateway</html>", { status: 502 }),
      json({ error: "Rate limit exceeded: 5 per minute" }, 429),
    ];
    const { fetch } = fakeFetch(() => answers.shift() ?? json({}));
    const http = new Http({ baseUrl: "https://api.example", client: "web", fetch });
    const call = async (): Promise<ApiError> => {
      try {
        await http.json({ method: "GET", path: "/x", auth: false }, Thing);
      } catch (err) {
        if (err instanceof ApiError) return err;
      }
      throw new Error("expected an ApiError");
    };

    expect((await call()).message).toBe("Team not found");
    const invalid = await call();
    expect(invalid.fields).toEqual([{ loc: ["body", "title"], msg: "too long", type: "string_too_long" }]);
    const down = await call();
    expect([down.status, down.retryable, down.message.includes("<html>")]).toEqual([502, true, false]);
    const limited = await call();
    expect([limited.status, limited.retryable, limited.message.includes("5 per minute")]).toEqual([429, true, false]);
  });

  it("fails a body that does not match, naming the fields but never their values", async () => {
    const { fetch } = fakeFetch(() => json({ name: 42 }));
    const onContractError = vi.fn();
    const http = new Http({ baseUrl: "https://api.example", client: "desktop", fetch, onContractError });
    await expect(http.json({ method: "GET", path: "/x", auth: false }, Thing)).rejects.toMatchObject({ kind: "contract" });
    expect(onContractError).toHaveBeenCalledExactlyOnceWith({ method: "GET", path: "/x", auth: false }, ["name"]);
  });

  it("turns a failed connection into a network error", async () => {
    const fetch = vi.fn(() => Promise.reject(new TypeError("Failed to fetch"))) as unknown as typeof globalThis.fetch;
    const http = new Http({ baseUrl: "https://api.example", client: "web", fetch });
    await expect(http.empty({ method: "GET", path: "/x", auth: false })).rejects.toMatchObject({ kind: "network", retryable: true });
  });
});

describe("selfRefreshingSession", () => {
  const tokens = (n: number) => ({ token: `access-${String(n)}`, refresh_token: `refresh-${String(n)}`, subject: "a@b.c", account_restored: false });

  it("spends a refresh token once however many calls are refused together", async () => {
    let issued = 1;
    const { fetch, seen } = fakeFetch(() => json(tokens(++issued)));
    const store = memoryStore();
    await store.save({ access: "access-1", refresh: "refresh-1" });
    const session = selfRefreshingSession({ baseUrl: "https://api.example", client: "web", fetch, store });

    const fresh = await Promise.all([session.renew("access-1"), session.renew("access-1"), session.renew("access-1")]);
    expect(fresh).toEqual(["access-2", "access-2", "access-2"]);
    expect(seen).toHaveLength(1);
    expect(await seen[0]?.json()).toEqual({ refresh_token: "refresh-1" });
    expect(await store.load()).toEqual({ access: "access-2", refresh: "refresh-2" });

    // A caller still holding the old token after the refresh gets the new one, with no second refresh.
    expect(await session.renew("access-1")).toBe("access-2");
    expect(seen).toHaveLength(1);
  });

  it("serialises refreshes through the lock, so a second tab uses the first one's tokens", async () => {
    const order: string[] = [];
    let queue = Promise.resolve();
    const lock = <T>(task: () => Promise<T>) => {
      const run = queue.then(task);
      queue = run.then(() => undefined, () => undefined);
      return run;
    };
    const shared = memoryStore();
    await shared.save({ access: "access-1", refresh: "refresh-1" });
    let issued = 1;
    const { fetch, seen } = fakeFetch(() => {
      order.push("refresh");
      return json(tokens(++issued));
    });
    const tabA = selfRefreshingSession({ baseUrl: "https://api.example", client: "web", fetch, store: shared, lock });
    const tabB = selfRefreshingSession({ baseUrl: "https://api.example", client: "web", fetch, store: shared, lock });
    expect(await Promise.all([tabA.renew("access-1"), tabB.renew("access-1")])).toEqual(["access-2", "access-2"]);
    expect(seen).toHaveLength(1);
    expect(order).toEqual(["refresh"]);
  });

  it("ends the session when the refresh is refused, but not when the network fails", async () => {
    const onSignedOut = vi.fn();
    const store = memoryStore();
    await store.save({ access: "a", refresh: "r" });
    const refused = selfRefreshingSession({ baseUrl: "https://api.example", client: "web", fetch: fakeFetch(() => json({ detail: "Invalid refresh token" }, 401)).fetch, store, onSignedOut });
    expect(await refused.renew("a")).toBeNull();
    expect(await store.load()).toBeNull();
    expect(onSignedOut).toHaveBeenCalledOnce();

    await store.save({ access: "a", refresh: "r" });
    const offline = selfRefreshingSession({
      baseUrl: "https://api.example", client: "web", store,
      fetch: () => Promise.reject(new TypeError("offline")),
    });
    await expect(offline.renew("a")).rejects.toMatchObject({ kind: "network" });
    expect(await store.load()).toEqual({ access: "a", refresh: "r" });
  });

  it("ends the session when the closed beta refuses the refresh, keeping the code", async () => {
    const onSignedOut = vi.fn();
    const store = memoryStore();
    await store.save({ access: "a", refresh: "r" });
    const beta = () => json({ detail: "TiDani is still in beta and is not taking any new signups right now.", code: "beta_closed" }, 403);
    const session = selfRefreshingSession({ baseUrl: "https://api.example", client: "desktop", fetch: fakeFetch(beta).fetch, store, onSignedOut });
    expect(await session.renew("a")).toBeNull();
    expect(await store.load()).toBeNull();
    expect(onSignedOut).toHaveBeenCalledOnce();

    const http = new Http({ baseUrl: "https://api.example", client: "web", fetch: fakeFetch(beta).fetch });
    const err = await http.json({ method: "POST", path: "/auth/login", auth: false }, Thing).catch((e: unknown) => e);
    expect(err).toMatchObject({ status: 403, code: "beta_closed", betaClosed: true, message: "TiDani is still in beta and is not taking any new signups right now." });
    const plain = await new Http({ baseUrl: "https://api.example", client: "web", fetch: fakeFetch(() => json({ detail: "No" }, 403)).fetch })
      .json({ method: "GET", path: "/x", auth: false }, Thing).catch((e: unknown) => e);
    expect(plain).toMatchObject({ code: undefined, betaClosed: false });
  });
});
