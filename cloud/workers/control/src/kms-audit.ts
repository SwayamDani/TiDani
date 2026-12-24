// The KMS root's CloudTrail check (RFC 0001 P1.3), on a cron in control. Every decrypt of the
// root key must be control's own, and must succeed: KMS refusing one, or another principal
// making one, means a credential or a key policy isn't what it should be, and nothing else
// would see it. The server also compared each decrypt with the workspace's activity, which
// took a row per workspace per minute; the principal says more for less.
//
// CloudTrail's event history needs no trail configured, and arrives up to 15 minutes late, so
// each run reads a window ending CLOUDTRAIL_LAG_MS ago, from where the last one stopped
// (PlatformDO keeps the cursor). A failed read doesn't move it, so the window is read again.

import { type Credentials, parseKeyArns, signAwsRequest } from "@swarm/kms";
import { alert, targetOf } from "@swarm/telemetry";
import { log } from "./log.ts";
import { PLATFORM_NAME } from "./platform.ts";

export const CLOUDTRAIL_LAG_MS = 30 * 60 * 1000;
export const MAX_SPAN_MS = 60 * 60 * 1000;
const TARGET = "com.amazonaws.cloudtrail.v20131101.CloudTrail_20131101.LookupEvents";

/** Codes that say nothing about the caller: the call is retried, or fails over. */
const TRANSIENT = new Set([
  "ThrottlingException", "KMSInternalException", "DependencyTimeoutException", "KeyUnavailableException",
  "ServiceUnavailableException", "InternalFailure",
]);

export interface Decrypt {
  readonly eventId: string;
  readonly principal: string;
  readonly error: string | null;
}

/** A LookupEvents entry as a decrypt of `arn`, or null if it is anything else. */
export function parseEvent(event: { EventId?: unknown; CloudTrailEvent?: unknown }, arn: string): Decrypt | null {
  if (typeof event.CloudTrailEvent !== "string") return null;
  const detail = JSON.parse(event.CloudTrailEvent) as {
    eventName?: string; eventID?: string; errorCode?: string;
    userIdentity?: { arn?: string; type?: string; invokedBy?: string };
    requestParameters?: { keyId?: string } | null; resources?: { ARN?: string }[] | null;
  };
  if (detail.eventName !== "Decrypt") return null;
  const onThisKey = detail.requestParameters?.keyId === arn || (detail.resources ?? []).some((r) => r.ARN === arn);
  if (!onThisKey) return null;
  return {
    eventId: detail.eventID ?? (typeof event.EventId === "string" ? event.EventId : ""),
    principal: detail.userIdentity?.arn ?? detail.userIdentity?.invokedBy ?? detail.userIdentity?.type ?? "unknown",
    error: detail.errorCode ?? null,
  };
}

/** Why `d` calls for someone to look, or null. */
export function judge(d: Decrypt, expected: string): "kms_decrypt_refused" | "kms_decrypt_unexpected_principal" | null {
  if (d.error !== null) return TRANSIENT.has(d.error) ? null : "kms_decrypt_refused";
  return expected !== "" && d.principal !== expected ? "kms_decrypt_unexpected_principal" : null;
}

async function lookup(credentials: Credentials, region: string, start: number, end: number, fetcher: typeof fetch): Promise<{ EventId?: unknown; CloudTrailEvent?: unknown }[]> {
  const events: { EventId?: unknown; CloudTrailEvent?: unknown }[] = [];
  let next: string | undefined;
  do {
    const body = JSON.stringify({
      LookupAttributes: [{ AttributeKey: "EventName", AttributeValue: "Decrypt" }],
      StartTime: start / 1000, EndTime: end / 1000, MaxResults: 50, ...(next === undefined ? {} : { NextToken: next }),
    });
    const headers = await signAwsRequest(credentials, "cloudtrail", region, TARGET, body);
    const response = await fetcher(`https://cloudtrail.${region}.amazonaws.com/`, { method: "POST", headers, body });
    if (!response.ok) throw new Error(`cloudtrail ${String(response.status)}`);
    const page = await response.json<{ Events?: typeof events; NextToken?: string }>();
    events.push(...(page.Events ?? []));
    next = page.NextToken;
  } while (next !== undefined);
  return events;
}

/** Read the next window and alert on what calls for it. Returns how many alerts it raised. */
export async function checkKmsDecrypts(env: Env, now = Date.now(), fetcher: typeof fetch = fetch): Promise<number> {
  const arns = env.KMS_KEY_ARNS.trim();
  if (arns === "") return 0;
  const accessKeyId = env.AWS_ACCESS_KEY_ID ?? "";
  const secretAccessKey = env.AWS_SECRET_ACCESS_KEY ?? "";
  const platform = env.PLATFORM.getByName(PLATFORM_NAME);
  const checked = await platform.kmsCheckedUntil();
  if (checked === null) {
    // First run: from here on, no backfill.
    await platform.setKmsCheckedUntil(now - CLOUDTRAIL_LAG_MS);
    return 0;
  }
  const end = Math.min(now - CLOUDTRAIL_LAG_MS, checked + MAX_SPAN_MS);
  if (end <= checked) return 0;
  const target = targetOf(env, "control");
  const expected = env.KMS_PRINCIPAL_ARN.trim();
  let alerts = 0;
  for (const [region, arn] of parseKeyArns(arns)) {
    for (const event of await lookup({ accessKeyId, secretAccessKey }, region, checked, end, fetcher)) {
      const decrypt = parseEvent(event, arn);
      if (decrypt === null) continue;
      const verdict = judge(decrypt, expected);
      if (verdict === null) continue;
      alerts++;
      log(verdict, { region, event_id: decrypt.eventId, principal: decrypt.principal.slice(0, 200), code: decrypt.error ?? "" });
      await alert(target, verdict, { region, event_id: decrypt.eventId, principal: decrypt.principal.slice(0, 200) }, fetcher);
    }
  }
  await platform.setKmsCheckedUntil(end);
  log("kms_decrypts_checked", { alerts });
  return alerts;
}
