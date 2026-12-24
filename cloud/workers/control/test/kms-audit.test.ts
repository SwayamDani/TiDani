// The KMS root's CloudTrail check: every decrypt must be control's own, and must succeed.

import { env } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { CLOUDTRAIL_LAG_MS, checkKmsDecrypts, judge, MAX_SPAN_MS, parseEvent } from "../src/kms-audit.ts";
import { PLATFORM_NAME } from "../src/platform.ts";

const ARN = "arn:aws:kms:us-east-1:123456789012:key/mrk-1";
const CONTROL = "arn:aws:iam::123456789012:user/swarm-control-dev";

const event = (detail: Record<string, unknown>, id = crypto.randomUUID()) => ({
  EventId: id,
  CloudTrailEvent: JSON.stringify({ eventName: "Decrypt", eventID: id, requestParameters: { keyId: ARN }, userIdentity: { arn: CONTROL }, ...detail }),
});

describe("reading an event", () => {
  it("takes a decrypt of this key, and nothing else", () => {
    expect(parseEvent(event({}, "e1"), ARN)).toEqual({ eventId: "e1", principal: CONTROL, error: null });
    expect(parseEvent(event({ eventName: "Encrypt" }), ARN)).toBeNull();
    expect(parseEvent(event({ requestParameters: { keyId: "another" } }), ARN)).toBeNull();
    expect(parseEvent(event({ requestParameters: null, resources: [{ ARN }] }), ARN)).not.toBeNull();
  });
});

describe("judging a decrypt", () => {
  const d = (principal: string, error: string | null = null) => ({ eventId: "e", principal, error });

  it("passes control's own", () => {
    expect(judge(d(CONTROL), CONTROL)).toBeNull();
  });

  it("flags anyone else, and any refusal, but not a transient failure", () => {
    expect(judge(d("arn:aws:iam::123456789012:user/stolen"), CONTROL)).toBe("kms_decrypt_unexpected_principal");
    expect(judge(d(CONTROL, "AccessDeniedException"), CONTROL)).toBe("kms_decrypt_refused");
    expect(judge(d(CONTROL, "InvalidCiphertextException"), CONTROL)).toBe("kms_decrypt_refused");
    expect(judge(d(CONTROL, "ThrottlingException"), CONTROL)).toBeNull();
  });

  it("can't judge a principal it wasn't told", () => {
    expect(judge(d("anyone"), "")).toBeNull();
  });
});

describe("a run", () => {
  const configured = { ...env, KMS_KEY_ARNS: ARN, KMS_PRINCIPAL_ARN: CONTROL, AWS_ACCESS_KEY_ID: "a", AWS_SECRET_ACCESS_KEY: "s", SENTRY_DSN: "https://k@sentry.test/1" };
  const reset = () => env.PLATFORM.getByName(PLATFORM_NAME).setKmsCheckedUntil(0);

  function aws(pages: unknown[][]) {
    const sentry: string[] = [];
    const asked: { StartTime: number; EndTime: number; NextToken?: string }[] = [];
    let page = 0;
    const fetcher = ((url: string, init: RequestInit) => {
      if (url.startsWith("https://sentry.test")) {
        sentry.push(init.body as string);
        return Promise.resolve(new Response(null));
      }
      asked.push(JSON.parse(init.body as string) as (typeof asked)[number]);
      const events = pages[page++] ?? [];
      return Promise.resolve(Response.json({ Events: events, ...(page < pages.length ? { NextToken: "more" } : {}) }));
    }) as unknown as typeof fetch;
    return { fetcher, sentry, asked };
  }

  it("does nothing without KMS", async () => {
    expect(await checkKmsDecrypts(env, Date.now(), () => { throw new Error("called"); })).toBe(0);
  });

  it("reads a window ending the lag ago, through every page, alerts, and moves on", async () => {
    await reset();
    const now = 10 * 60 * 60 * 1000;
    const a = aws([[event({})], [event({ userIdentity: { arn: "arn:aws:iam::1:user/stolen" } }, "bad")]]);
    expect(await checkKmsDecrypts(configured, now, a.fetcher)).toBe(1);
    expect(a.asked[0]).toMatchObject({ StartTime: 0, EndTime: MAX_SPAN_MS / 1000 });
    expect(a.asked[1]?.NextToken).toBe("more");
    expect(a.sentry[0]).toContain("kms_decrypt_unexpected_principal");
    expect(await env.PLATFORM.getByName(PLATFORM_NAME).kmsCheckedUntil()).toBe(MAX_SPAN_MS);
  });

  it("reads the same window again if CloudTrail fails", async () => {
    await reset();
    const failing = (() => Promise.resolve(new Response(null, { status: 503 }))) as unknown as typeof fetch;
    await expect(checkKmsDecrypts(configured, 10 * MAX_SPAN_MS, failing)).rejects.toThrow("cloudtrail 503");
    expect(await env.PLATFORM.getByName(PLATFORM_NAME).kmsCheckedUntil()).toBe(0);
  });

  it("waits for CloudTrail to catch up", async () => {
    const until = Date.now();
    await env.PLATFORM.getByName(PLATFORM_NAME).setKmsCheckedUntil(until);
    const a = aws([]);
    expect(await checkKmsDecrypts(configured, until + CLOUDTRAIL_LAG_MS, a.fetcher)).toBe(0);
    expect(a.asked).toEqual([]);
  });
});
