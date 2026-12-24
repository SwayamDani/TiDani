import { ApiError, type Api } from "@tidani/api";

import { desktopGoogle, GoogleRefused } from "../src/pages/google";

type Status = { token: string | null; refresh_token: string | null; error: string | null; account_restored: boolean };
const pending: Status = { token: null, refresh_token: null, error: null, account_restored: false };

function fake(answers: (Status | ApiError)[]) {
  const oauthStatus = vi.fn(() => {
    const next = answers.shift() ?? pending;
    return next instanceof ApiError ? Promise.reject(next) : Promise.resolve(next);
  });
  const googleUrl = vi.fn(() => "https://api.example/auth/google?x=1");
  return { api: { auth: { googleUrl, oauthStatus } } as unknown as Api, oauthStatus, googleUrl };
}

/** The PKCE hash is real async crypto, which fake timers don't wait for: wait until the browser is opened. */
const opened = (open: ReturnType<typeof vi.fn>) => vi.waitFor(() => { expect(open).toHaveBeenCalled(); });

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); });

describe("desktopGoogle", () => {
  it("opens the browser, then polls every two seconds until the tokens arrive", async () => {
    const { api, oauthStatus, googleUrl } = fake([pending, { ...pending, token: "acc", refresh_token: "ref", account_restored: true }]);
    const open = vi.fn();
    const done = desktopGoogle(api, open, new AbortController().signal);
    await opened(open);
    expect(open).toHaveBeenCalledWith("https://api.example/auth/google?x=1");
    expect(googleUrl).toHaveBeenCalledWith({ sessionId: expect.any(String) as string, verifierHash: expect.stringMatching(/^[0-9a-f]{64}$/) as string });
    expect(oauthStatus).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(2000);
    expect(oauthStatus).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(2000);
    expect(await done).toEqual({ tokens: { access: "acc", refresh: "ref" }, accountRestored: true });
  });

  it("returns no refresh token when there is none", async () => {
    const { api } = fake([{ ...pending, token: "acc" }]);
    const open = vi.fn();
    const done = desktopGoogle(api, open, new AbortController().signal);
    await opened(open);
    await vi.advanceTimersByTimeAsync(2000);
    expect(await done).toEqual({ tokens: { access: "acc" }, accountRestored: false });
  });

  it("throws what Google refused with", async () => {
    const { api } = fake([{ ...pending, error: "access_denied" }]);
    const open = vi.fn();
    const caught = desktopGoogle(api, open, new AbortController().signal).catch((e: unknown) => e);
    await opened(open);
    await vi.advanceTimersByTimeAsync(2000);
    const err = await caught;
    expect(err).toBeInstanceOf(GoogleRefused);
    expect((err as GoogleRefused).code).toBe("access_denied");
  });

  it("knows the closed beta's refusal by its message", async () => {
    const { api } = fake([{ ...pending, error: "TiDani is still in beta and is not taking any new signups right now." }]);
    const open = vi.fn();
    const caught = desktopGoogle(api, open, new AbortController().signal).catch((e: unknown) => e);
    await opened(open);
    await vi.advanceTimersByTimeAsync(2000);
    const err = await caught;
    expect(err).toBeInstanceOf(GoogleRefused);
    expect((err as GoogleRefused).code).toBe("beta_closed");
    expect((err as GoogleRefused).message).toBe("TiDani is still in beta and is not taking any new signups right now.");
  });

  it("returns null when cancelled", async () => {
    const { api, oauthStatus } = fake([]);
    const abort = new AbortController();
    const open = vi.fn();
    const done = desktopGoogle(api, open, abort.signal);
    await opened(open);
    await vi.advanceTimersByTimeAsync(1000);
    abort.abort();
    await vi.advanceTimersByTimeAsync(5000);
    expect(await done).toBeNull();
    expect(oauthStatus).not.toHaveBeenCalled();
  });

  it("keeps asking past a rate limit, but stops at any other error", async () => {
    const { api, oauthStatus } = fake([new ApiError("http", 429, "Slow down"), { ...pending, token: "acc" }]);
    const open = vi.fn();
    const done = desktopGoogle(api, open, new AbortController().signal);
    await opened(open);
    await vi.advanceTimersByTimeAsync(4000);
    expect((await done)?.tokens.access).toBe("acc");
    expect(oauthStatus).toHaveBeenCalledTimes(2);

    const bad = fake([new ApiError("http", 400, "Bad")]);
    const open2 = vi.fn();
    const failed = desktopGoogle(bad.api, open2, new AbortController().signal).catch((e: unknown) => e);
    await opened(open2);
    await vi.advanceTimersByTimeAsync(2000);
    expect(await failed).toBeInstanceOf(ApiError);
  });
});
