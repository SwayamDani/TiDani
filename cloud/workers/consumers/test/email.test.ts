// P7.5: the email queue, rendered as the server rendered it and delivered through Resend.

import type { Mail } from "@swarm/contracts";
import { createExecutionContext, createMessageBatch, getQueueResult } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { escape, render } from "../src/email.ts";
import worker from "../src/index.ts";

afterEach(() => {
  vi.restoreAllMocks();
});

async function deliver(bodies: unknown[], attempts = 1) {
  const batch = createMessageBatch("swarm-email", bodies.map((body, i) => ({ id: `m${String(i)}`, timestamp: new Date(), attempts, body })));
  const ctx = createExecutionContext();
  await worker.queue(batch, env);
  return getQueueResult(batch, ctx);
}

type Sent = { url: string; headers: Headers; body: Record<string, unknown> };

function resend(status: number | "down"): Sent[] {
  const sent: Sent[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    sent.push({ url: request.url, headers: request.headers, body: await request.json() });
    if (status === "down") throw new TypeError("network");
    return new Response("{}", { status });
  });
  return sent;
}

const ALL: Mail[] = [
  { kind: "otp", to: "a@x.test", otp: "123456" },
  { kind: "invite", to: "a@x.test", workspace: "Acme", joinUrl: "https://app.test/join/o?token=t" },
  { kind: "team_invite", to: "a@x.test", team: "Eng", workspace: "Acme", role: "lead", description: "Builds" },
  { kind: "member_removed", to: "a@x.test", workspace: "Acme" },
  { kind: "workspace_deleted", to: "a@x.test", workspace: "Acme", by: "o@x.test", days: 30 },
  { kind: "workspace_restored", to: "a@x.test", workspace: "Acme" },
  { kind: "workspace_deletion_warning", to: "a@x.test", workspace: "Acme", purgeDate: "November 25, 2026", daysLeft: 7 },
  { kind: "account_deletion_warning", to: "a@x.test", purgeDate: "November 25, 2026", daysLeft: 7 },
  { kind: "member_deletion_warning", to: "a@x.test", member: "m@x.test", workspace: "Acme", purgeDate: "November 25, 2026", daysLeft: 7 },
];

describe("rendering", () => {
  it("uses the server's subjects and plain text", () => {
    expect(render(ALL[0] as Mail)).toMatchObject({
      subject: "Your TiDani verification code",
      text: "Your TiDani verification code is: 123456\n\nThis code expires in 10 minutes.\nDo not share this code with anyone.",
    });
    expect(render(ALL[1] as Mail).subject).toBe("You've been added to a TiDani workspace");
    expect(render(ALL[2] as Mail).subject).toBe("You've been added to Eng on TiDani");
    expect(render(ALL[3] as Mail).subject).toBe("You have been removed from the Acme TiDani workspace");
    expect(render(ALL[6] as Mail).subject).toBe("Your Acme TiDani workspace will be permanently deleted in 7 days");
    expect(render(ALL[8] as Mail).subject).toBe("m@x.test's account will be permanently deleted in 7 days");
    for (const m of ALL) expect(render(m).html).toMatch(/^<!DOCTYPE html>[\s\S]*TiDani[\s\S]*<\/html>$/);
    expect(render(ALL[0] as Mail).html).toContain("123&nbsp;&nbsp;456");
  });

  it("says what deletion keeps: the 7-year security log (never 'the audit logs are deleted'), and when backups expire", () => {
    for (const i of [4, 6, 7, 8]) {
      const { text, html } = render(ALL[i] as Mail);
      for (const body of [text, html]) {
        expect(body).toContain("security log");
        expect(body).toContain("7 years");
        expect(body).toMatch(/no questions or answers|holds no questions or answers|neither holds|Neither holds|neither of which holds/);
        expect(body).not.toMatch(/including the audit logs|all of its data/);
      }
    }
    for (const i of [6, 7]) {
      const { text, html } = render(ALL[i] as Mail);
      for (const body of [text, html]) expect(body).toContain("within about 30 days");
    }
    expect(render(ALL[6] as Mail).text).toBe(
      "The workspace 'Acme' will be permanently deleted on November 25, 2026 (in 7 days), together with every member's account and the workspace's data, chat history included. This cannot be undone.\n\n"
      + "One thing is kept: a security log of account and admin actions, which holds no questions or answers, is kept for 7 years. Backups of the deleted data expire within about 30 days after.\n\n"
      + "To keep it, sign in to TiDani before then: signing in as the owner restores the workspace and everyone in it.",
    );
    expect(render(ALL[7] as Mail).text).toBe(
      "Your TiDani account will be permanently deleted on November 25, 2026 (in 7 days), together with your chat history and everything else stored for it. This cannot be undone.\n\n"
      + "If you belong to a workspace, two kinds of records stay with it: its security log of account and admin actions, kept for 7 years, and its usage records (when questions were asked and how they went), kept for up to 400 days. Neither holds your questions or answers. Backups of the deleted data expire within about 30 days after.\n\n"
      + "To keep your account, sign in before then.",
    );
  });

  it("escapes every value it puts in the HTML", () => {
    const evil = "<script>x</script>";
    const html = render({ kind: "team_invite", to: "a@x.test", team: evil, workspace: evil, role: evil, description: evil }).html;
    expect(html).not.toContain("<script>");
    expect(html).toContain(escape(evil));
    expect(render({ kind: "invite", to: "a@x.test", workspace: "A", joinUrl: "https://a.test/?a=1&b=\"2\"" }).html).toContain("a=1&amp;b=&quot;2&quot;");
  });
});

describe("delivery", () => {
  it("posts each message to Resend once, and acknowledges it", async () => {
    const sent = resend(200);
    const result = await deliver(ALL);
    expect(result.explicitAcks).toHaveLength(ALL.length);
    expect(result.retryMessages).toEqual([]);
    expect(sent).toHaveLength(ALL.length);
    expect(sent[0]?.url).toBe("https://resend.test/emails");
    expect(sent[0]?.headers.get("Authorization")).toBe("Bearer re_test");
    expect(sent[0]?.headers.get("Idempotency-Key")).toBe("m0");
    expect(sent[0]?.body).toMatchObject({ from: "Swarm <noreply@swarm.test>", to: ["a@x.test"], subject: "Your TiDani verification code" });
  });

  it("retries a 429, a 5xx and an unreachable Resend", async () => {
    for (const status of [429, 503, "down"] as const) {
      vi.restoreAllMocks();
      resend(status);
      const result = await deliver([ALL[0]]);
      expect(result.retryMessages.map((m) => m.msgId)).toEqual(["m0"]);
      expect(result.explicitAcks).toEqual([]);
    }
  });

  it("drops what can't be sent: a refusal, and a message not in its shape", async () => {
    const sent = resend(422);
    const result = await deliver([ALL[0], { kind: "otp", to: "a@x.test", otp: "12" }, { kind: "nope" }, "text"]);
    expect(result.explicitAcks).toEqual(["m0", "m1", "m2", "m3"]);
    expect(result.retryMessages).toEqual([]);
    expect(sent).toHaveLength(1);
  });
});
