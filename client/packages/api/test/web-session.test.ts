import { Http, webSession, type Lock } from "../src";

type Handler = (request: Request) => Response | Promise<Response>;

function fakeFetch(handler: Handler) {
  const seen: Request[] = [];
  const fn = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    seen.push(request.clone());
    return handler(request);
  });
  return { fetch: fn as unknown as typeof fetch, seen };
}

const tokens = (n: number) => Response.json({ token: `access-${String(n)}`, subject: "a@b.c", role: "member", account_restored: false });

/** One queue, as navigator.locks gives every tab of the site. */
function sharedLock(): Lock {
  let queue = Promise.resolve();
  return <T>(task: () => Promise<T>) => {
    const run = queue.then(task);
    queue = run.then(() => undefined, () => undefined);
    return run;
  };
}

describe("the website's cookie session", () => {
  it("picks the session up from the cookie on load, sending no token of its own", async () => {
    const { fetch, seen } = fakeFetch(() => tokens(1));
    const session = webSession({ baseUrl: "https://api.example", fetch });
    expect(await session.access()).toBeNull();
    expect(await session.restore()).toBe(true);
    expect(await session.access()).toBe("access-1");
    const request = seen[0];
    expect(request?.url).toBe("https://api.example/auth/refresh");
    expect(request?.credentials).toBe("include");
    expect(request?.headers.get("X-Swarm-Client")).toBe("web");
    expect(await request?.text()).toBe("");
  });

  it("says signed out when there's no cookie, or the cloud refuses it", async () => {
    for (const answer of [Response.json({ detail: [{ loc: ["body"], msg: "Field required", type: "missing" }] }, { status: 422 }), Response.json({ detail: "Invalid refresh token" }, { status: 401 })]) {
      const session = webSession({ baseUrl: "https://api.example", fetch: fakeFetch(() => answer.clone()).fetch });
      expect(await session.restore()).toBe(false);
    }
  });

  it("says signed out when the closed beta refuses the refresh, but not for another 403", async () => {
    const beta = Response.json({ detail: "TiDani is still in beta and is not taking any new signups right now.", code: "beta_closed" }, { status: 403 });
    expect(await webSession({ baseUrl: "https://api.example", fetch: fakeFetch(() => beta.clone()).fetch }).restore()).toBe(false);
    const other = Response.json({ detail: "Not allowed from this origin" }, { status: 403 });
    await expect(webSession({ baseUrl: "https://api.example", fetch: fakeFetch(() => other.clone()).fetch }).restore()).rejects.toThrow("Not allowed from this origin");
  });

  it("refreshes once however many calls are refused together, and one tab at a time", async () => {
    let issued = 0;
    const { fetch, seen } = fakeFetch(() => tokens(++issued));
    const lock = sharedLock();
    const tabA = webSession({ baseUrl: "https://api.example", fetch, lock });
    const tabB = webSession({ baseUrl: "https://api.example", fetch, lock });
    await Promise.all([tabA.renew("x"), tabA.renew("x"), tabA.renew("x"), tabB.renew("y")]);
    // Tab A's three share one; tab B's waits for it, then spends the newer cookie.
    expect(seen).toHaveLength(2);
    expect([await tabA.access(), await tabB.access()]).toEqual(["access-1", "access-2"]);
  });

  it("tells the app when a session it had ends, but not when the cloud can't be reached", async () => {
    const onSignedOut = vi.fn();
    let answer: () => Response | Promise<Response> = () => tokens(1);
    const session = webSession({ baseUrl: "https://api.example", fetch: fakeFetch(() => answer()).fetch, onSignedOut });
    await session.restore();
    answer = () => Promise.reject(new TypeError("offline"));
    await expect(session.renew("access-1")).rejects.toMatchObject({ kind: "network" });
    expect(onSignedOut).not.toHaveBeenCalled();
    answer = () => Response.json({ detail: "Invalid refresh token" }, { status: 401 });
    expect(await session.renew("access-1")).toBeNull();
    expect(onSignedOut).toHaveBeenCalledOnce();
  });
});

describe("cookies", () => {
  it("go with the website's /auth calls only", async () => {
    const { fetch, seen } = fakeFetch(() => Response.json({}));
    const web = new Http({ baseUrl: "https://api.example", client: "web", fetch });
    const desktop = new Http({ baseUrl: "https://api.example", client: "desktop", fetch });
    await web.empty({ method: "POST", path: "/auth/login", auth: false });
    await web.empty({ method: "GET", path: "/relay/company", auth: false });
    await desktop.empty({ method: "POST", path: "/auth/login", auth: false });
    expect(seen.map((r) => r.credentials)).toEqual(["include", "omit", "omit"]);
  });
});
