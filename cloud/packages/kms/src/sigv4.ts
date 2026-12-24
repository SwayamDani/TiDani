// AWS Signature Version 4 for KMS's JSON API, on WebCrypto. Only what a KMS call needs: a
// POST to "/" with no query string. Pinned to the sigv4 cases in kms.json, which botocore
// signed.

import { toHex, utf8Bytes as bytes } from "@swarm/crypto";

export interface Credentials {
  readonly accessKeyId: string;
  readonly secretAccessKey: string;
  /** Present for temporary credentials. */
  readonly sessionToken?: string;
}

async function sha256Hex(data: Uint8Array<ArrayBuffer>): Promise<string> {
  return toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", data)));
}

async function hmac(key: Uint8Array<ArrayBuffer>, data: string): Promise<Uint8Array<ArrayBuffer>> {
  const k = await crypto.subtle.importKey("raw", key, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return new Uint8Array(await crypto.subtle.sign("HMAC", k, bytes(data)));
}

/** `20261020T123456Z`: the form x-amz-date takes. */
export function amzDate(at: Date): string {
  return at.toISOString().replace(/[-:]/g, "").replace(/\.\d{3}/, "");
}

/**
 * The headers a JSON request to an AWS `service` in `region` needs: its own, plus x-amz-date,
 * the session token if any, and Authorization. `amzDateValue` is fixed only by the test vectors.
 */
export async function signAwsRequest(
  credentials: Credentials, service: string, region: string, target: string, body: string, amzDateValue = amzDate(new Date()),
): Promise<Record<string, string>> {
  const headers: Record<string, string> = {
    "content-type": "application/x-amz-json-1.1",
    host: `${service}.${region}.amazonaws.com`,
    "x-amz-date": amzDateValue,
    "x-amz-target": target,
  };
  if (credentials.sessionToken !== undefined) headers["x-amz-security-token"] = credentials.sessionToken;
  const names = Object.keys(headers).sort();
  const signed = names.join(";");
  const canonical = [
    "POST", "/", "",
    ...names.map((n) => `${n}:${(headers[n] ?? "").trim()}`), "",
    signed, await sha256Hex(bytes(body)),
  ].join("\n");
  const day = amzDateValue.slice(0, 8);
  const scope = `${day}/${region}/${service}/aws4_request`;
  const toSign = ["AWS4-HMAC-SHA256", amzDateValue, scope, await sha256Hex(bytes(canonical))].join("\n");
  let key = await hmac(bytes(`AWS4${credentials.secretAccessKey}`), day);
  for (const part of [region, service, "aws4_request"]) key = await hmac(key, part);
  const signature = toHex(await hmac(key, toSign));
  headers["authorization"] =
    `AWS4-HMAC-SHA256 Credential=${credentials.accessKeyId}/${scope}, SignedHeaders=${signed}, Signature=${signature}`;
  return headers;
}

/** A KMS request: the form the test vectors pin. */
export function signKmsRequest(
  credentials: Credentials, region: string, target: string, body: string, amzDateValue = amzDate(new Date()),
): Promise<Record<string, string>> {
  return signAwsRequest(credentials, "kms", region, target, body, amzDateValue);
}
