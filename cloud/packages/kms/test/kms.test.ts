// Pinned to kms.json and key_wrap.json, as server/tests/test_kms_vectors.py and
// test_crypto_vectors.py pin the Python side; failover against the fake KMS.

import { fromHex, KeyUnavailableError, toBase64, toHex } from "@swarm/crypto";
import { vectors } from "@swarm/testing";
import { FakeKms } from "@swarm/testing/kms";
import { describe, expect, it } from "vitest";
import { encryptionContext, KmsRoot, MasterKeyRoot, parseKeyArns, signKmsRequest } from "../src/index.ts";

interface Kms {
  encryption_context: { scope: string; version: number; context: Record<string, string> }[];
  arns: { valid: { value: string; keys: [string, string][] }[]; invalid: { name: string; value: string }[] };
  sigv4: {
    name: string; region: string; target: string; body: string; amz_date: string;
    credentials: { access_key_id: string; secret_access_key: string; session_token: string | null };
    expected: Record<string, string>;
  }[];
}
interface KeyWrap { kek_wraps: { root_key: string; scope: string; version: number; nonce: string; kek: string; wrapped: string }[] }

const V = vectors("kms") as Kms;
const W = vectors("key_wrap") as KeyWrap;
const ORG = "org:6f1c2a4e-8b3d-4c5e-9f70-1a2b3c4d5e6f";
const MRK = "mrk-1234abcd12ab34cd56ef1234567890ab";
const ARNS = `arn:aws:kms:us-east-1:111122223333:key/${MRK},arn:aws:kms:eu-west-1:111122223333:key/${MRK}`;
const CREDS = { accessKeyId: "AKIDEXAMPLE", secretAccessKey: "secret" };
const KEK = crypto.getRandomValues(new Uint8Array(32));

describe("vectors", () => {
  it.each(V.encryption_context)("context for $scope v$version", (c) => {
    expect(encryptionContext(c.scope, c.version)).toEqual(c.context);
  });

  it.each(V.arns.valid)("parses $value", (c) => {
    expect(parseKeyArns(c.value)).toEqual(c.keys);
  });

  it.each(V.arns.invalid)("refuses $name", (c) => {
    expect(() => parseKeyArns(c.value)).toThrow();
  });

  it.each(V.sigv4)("signs $name as botocore does", async (c) => {
    const creds = {
      accessKeyId: c.credentials.access_key_id, secretAccessKey: c.credentials.secret_access_key,
      ...(c.credentials.session_token === null ? {} : { sessionToken: c.credentials.session_token }),
    };
    const headers = await signKmsRequest(creds, c.region, c.target, c.body, c.amz_date);
    for (const [name, value] of Object.entries(c.expected)) expect(headers[name]).toBe(value);
  });

  it.each(W.kek_wraps)("MasterKeyRoot opens the server's wrap of $scope v$version", async (c) => {
    const root = new MasterKeyRoot(c.root_key);
    expect(toHex(await root.unwrap(c.wrapped, c))).toBe(c.kek);
    expect(toHex(await root.unwrap(await root.wrap(fromHex(c.kek), c), c))).toBe(c.kek);
    await expect(root.unwrap(c.wrapped, { scope: c.scope, version: c.version + 1 })).rejects.toBeInstanceOf(KeyUnavailableError);
  });
});

describe("KmsRoot", () => {
  const at = { scope: ORG, version: 3 };

  it("wraps and unwraps through KMS under the context, with the primary key", async () => {
    const kms = new FakeKms();
    const root = new KmsRoot(ARNS, CREDS, { fetch: kms.fetch() });
    const wrapped = await root.wrap(KEK, at);
    expect(wrapped.startsWith("kms1:")).toBe(true);
    expect(await root.unwrap(wrapped, at)).toEqual(KEK);
    expect(kms.calls.map((c) => [c.region, c.target])).toEqual([["us-east-1", "TrentService.Encrypt"], ["us-east-1", "TrentService.Decrypt"]]);
    expect(kms.calls[1]?.body["EncryptionContext"]).toEqual({ scope: ORG, kek_version: "3", org_id: ORG.slice(4) });
    expect(kms.calls[1]?.body["KeyId"]).toBe(`arn:aws:kms:us-east-1:111122223333:key/${MRK}`);
  });

  it("refuses a wrap moved to another version or scope", async () => {
    const kms = new FakeKms();
    const root = new KmsRoot(ARNS, CREDS, { fetch: kms.fetch() });
    const wrapped = await root.wrap(KEK, at);
    await expect(root.unwrap(wrapped, { ...at, version: 4 })).rejects.toBeInstanceOf(KeyUnavailableError);
    await expect(root.unwrap(wrapped, { scope: "platform", version: 3 })).rejects.toBeInstanceOf(KeyUnavailableError);
    // A definite refusal: the replica is not asked.
    expect(kms.calls.filter((c) => c.region === "eu-west-1")).toEqual([]);
  });

  it.each(["ThrottlingException", "KMSInternalException", "network"])("fails over to the replica on %s", async (failure) => {
    const kms = new FakeKms();
    const root = new KmsRoot(ARNS, CREDS, { fetch: kms.fetch() });
    const wrapped = await root.wrap(KEK, at);
    if (failure === "network") kms.unreachable.add("us-east-1");
    else kms.failing.set("us-east-1", failure);
    const events: string[] = [];
    const flaky = new KmsRoot(ARNS, CREDS, { fetch: kms.fetch(), onFailure: (e) => events.push(`${e.region} ${e.reason}`) });
    expect(await flaky.unwrap(wrapped, at)).toEqual(KEK);
    expect(events).toEqual(["us-east-1 failover"]);
  });

  it("fails closed on a refusal, and when every region is down", async () => {
    const kms = new FakeKms();
    const wrapped = await new KmsRoot(ARNS, CREDS, { fetch: kms.fetch() }).wrap(KEK, at);
    const events: string[] = [];
    const root = new KmsRoot(ARNS, CREDS, { fetch: kms.fetch(), onFailure: (e) => events.push(`${e.region} ${e.code} ${e.reason}`) });
    kms.failing.set("us-east-1", "AccessDeniedException");
    await expect(root.unwrap(wrapped, at)).rejects.toBeInstanceOf(KeyUnavailableError);
    kms.failing.set("us-east-1", "ThrottlingException");
    kms.unreachable.add("eu-west-1");
    await expect(root.unwrap(wrapped, at)).rejects.toBeInstanceOf(KeyUnavailableError);
    expect(events).toEqual([
      "us-east-1 AccessDeniedException refused",
      "us-east-1 ThrottlingException failover",
      "eu-west-1 TypeError exhausted",
    ]);
  });

  it("never sends a value the other root wrapped", async () => {
    const kms = new FakeKms();
    const root = new KmsRoot(ARNS, CREDS, { fetch: kms.fetch() });
    await expect(root.unwrap(toBase64(KEK), at)).rejects.toBeInstanceOf(KeyUnavailableError);
    await expect(root.unwrap("kms1:not base64!", at)).rejects.toBeInstanceOf(KeyUnavailableError);
    expect(kms.calls).toEqual([]);
  });
});
