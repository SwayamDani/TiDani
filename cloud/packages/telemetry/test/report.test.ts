// What reaches Sentry: an allowlist, and never an error's message.

import { describe, expect, it, vi } from "vitest";
import { alert, frames, guarded, report, type Target } from "../src/index.ts";

const TARGET: Target = { dsn: "https://key@o1.ingest.sentry.io/42", environment: "test", worker: "control" };
const SECRET = "patient Jane Doe asked about her diagnosis";

function capture() {
  const calls: { url: string; init: RequestInit }[] = [];
  const fetcher = ((url: string, init: RequestInit) => {
    calls.push({ url, init });
    return Promise.resolve(new Response(null));
  }) as unknown as typeof fetch;
  return { calls, fetcher };
}

const payload = (init: RequestInit | undefined) => JSON.parse((init?.body as string).split("\n")[2] ?? "{}") as Record<string, unknown>;

describe("report", () => {
  it("posts an envelope to the DSN's project", async () => {
    const { calls, fetcher } = capture();
    await report(TARGET, new TypeError("x"), { org_id: "o" }, fetcher);
    expect(calls[0]?.url).toBe("https://o1.ingest.sentry.io/api/42/envelope/");
    expect(new Headers(calls[0]?.init.headers).get("X-Sentry-Auth")).toContain("sentry_key=key");
    expect(payload(calls[0]?.init)).toMatchObject({ environment: "test", server_name: "control", tags: { org_id: "o" } });
  });

  it("never sends the message, in the value or the stack", async () => {
    const { calls, fetcher } = capture();
    await report(TARGET, new Error(SECRET), {}, fetcher);
    expect((calls[0]?.init.body as string)).not.toContain("Jane");
    expect((calls[0]?.init.body as string)).toContain('"type":"Error"');
  });

  it("doesn't send what wasn't an Error, however it was thrown", async () => {
    const { calls, fetcher } = capture();
    await report(TARGET, SECRET, {}, fetcher);
    expect((calls[0]?.init.body as string)).not.toContain("Jane");
  });

  it("does nothing without a DSN, or with a bad one", async () => {
    const { calls, fetcher } = capture();
    await report({ ...TARGET, dsn: "" }, new Error("x"), {}, fetcher);
    await report({ ...TARGET, dsn: "not a dsn" }, new Error("x"), {}, fetcher);
    expect(calls).toEqual([]);
  });

  it("never throws, however Sentry fails", async () => {
    await expect(report(TARGET, new Error("x"), {}, () => Promise.reject(new Error("down")))).resolves.toBeUndefined();
  });
});

describe("frames", () => {
  it("reads V8's stack oldest first, and never the first line", () => {
    const stack = `Error: ${SECRET}\n    at inner (file.js:1:2)\n    at file.js:3:4`;
    expect(frames(stack)).toEqual([
      { function: "?", filename: "file.js", lineno: 3, colno: 4 },
      { function: "inner", filename: "file.js", lineno: 1, colno: 2 },
    ]);
  });
});

describe("alert", () => {
  it("sends the name it is given", async () => {
    const { calls, fetcher } = capture();
    await alert(TARGET, "kms_decrypt_unexpected", { n: 1 }, fetcher);
    expect(payload(calls[0]?.init)).toMatchObject({ message: { formatted: "kms_decrypt_unexpected" }, tags: { n: 1 } });
  });
});

describe("guarded", () => {
  it("reports what escapes a handler, and still throws it", async () => {
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(null));
    const waited: Promise<unknown>[] = [];
    const worker = guarded("gateway", { fetch: () => Promise.reject(new Error(SECRET)) }) as unknown as {
      fetch(request: Request, env: { SENTRY_DSN: string }, ctx: { waitUntil(p: Promise<unknown>): void }): Promise<Response>;
    };
    await expect(worker.fetch(new Request("https://x"), { SENTRY_DSN: TARGET.dsn }, { waitUntil: (p) => { waited.push(p); } })).rejects.toThrow();
    await Promise.all(waited);
    expect(spy).toHaveBeenCalledOnce();
    vi.restoreAllMocks();
  });
});
