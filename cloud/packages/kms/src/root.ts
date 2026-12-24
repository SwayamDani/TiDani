// The root of the key hierarchy, the twin of server/src/services/kms.py and keys.py's
// MasterKeyRoot: what wraps each scope's KEK. Pinned to kms.json and key_wrap.json.
//
// KmsRoot: AWS KMS Encrypt/Decrypt (a KEK is 32 bytes, so no data-key envelope) under an
// encryption context, `{scope, kek_version, org_id?}`; the key policy refuses an org: scope
// without org_id, so CloudTrail names the workspace of every decrypt. KMS_KEY_ARNS lists one
// multi-region key and its replicas, primary first: a transient failure (network,
// throttling, KMS internal) moves to the next region, a definite refusal fails closed at
// once. Wrapped values are "kms1:" + base64 of the CiphertextBlob.
//
// MasterKeyRoot: MASTER_KEY, for development and the e2e stack only, so an org exported
// from a MASTER_KEY server opens here too.

import { checkScope, fromBase64, fromHex, kekAad, KeyUnavailableError, PLATFORM, toBase64, unwrap, wrap } from "@swarm/crypto";
import { type Credentials, signKmsRequest } from "./sigv4.ts";

export interface RootKey {
  wrap(key: Uint8Array<ArrayBuffer>, at: { scope: string; version: number }): Promise<string>;
  /** Throws {@link KeyUnavailableError}. */
  unwrap(wrapped: string, at: { scope: string; version: number }): Promise<Uint8Array<ArrayBuffer>>;
}

const PREFIX = "kms1:";
const ARN = /^arn:aws[a-z-]*:kms:(?<region>[a-z0-9-]+):\d{12}:key\/(?<keyId>[A-Za-z0-9-]+)$/;
/** Worth trying the next region for; anything else is a definite answer. */
const TRANSIENT = new Set([
  "ThrottlingException", "KMSInternalException", "DependencyTimeoutException", "KeyUnavailableException",
  "ServiceUnavailableException", "InternalFailure",
]);

/** The context a KEK of `scope` at `version` is wrapped under. */
export function encryptionContext(scope: string, version: number): Record<string, string> {
  checkScope(scope);
  const context: Record<string, string> = { scope, kek_version: String(version) };
  if (scope !== PLATFORM) context["org_id"] = scope.slice("org:".length);
  return context;
}

/** KMS_KEY_ARNS as `[region, arn]` pairs, primary first. Throws on anything else. */
export function parseKeyArns(value: string): [region: string, arn: string][] {
  const arns = value.split(",").map((a) => a.trim()).filter((a) => a !== "");
  if (arns.length === 0) throw new Error("KMS_KEY_ARNS is empty");
  const parsed = arns.map((arn) => {
    const m = ARN.exec(arn);
    if (m?.groups === undefined) throw new Error(`KMS_KEY_ARNS: not a KMS key ARN: ${JSON.stringify(arn)}`);
    return { region: m.groups["region"] ?? "", keyId: m.groups["keyId"] ?? "", arn };
  });
  if (parsed.length > 1) {
    const keyIds = new Set(parsed.map((p) => p.keyId));
    if (keyIds.size !== 1 || !(parsed[0]?.keyId ?? "").startsWith("mrk-")) {
      throw new Error("KMS_KEY_ARNS: several ARNs must be replicas of one multi-region key (mrk-…)");
    }
    if (new Set(parsed.map((p) => p.region)).size !== parsed.length) throw new Error("KMS_KEY_ARNS: one ARN per region");
  }
  return parsed.map((p) => [p.region, p.arn]);
}

/** A KMS call that failed: `code` is KMS's error type, or the kind of network failure. */
class KmsCallError extends Error {
  constructor(readonly code: string, readonly transient: boolean) {
    super(code);
  }
}

export interface KmsOptions {
  /** Defaults to the global fetch; tests pass a fake KMS. */
  readonly fetch?: typeof fetch;
  /** Per call, per region. */
  readonly timeoutMs?: number;
  /** Told of every failed call, never of key material. */
  readonly onFailure?: (event: { op: string; region: string; code: string; reason: "failover" | "refused" | "exhausted" }) => void;
}

export class KmsRoot implements RootKey {
  private readonly keys: [string, string][];
  private readonly fetch: typeof fetch;
  private readonly timeoutMs: number;

  constructor(keyArns: string, private readonly credentials: Credentials, private readonly options: KmsOptions = {}) {
    this.keys = parseKeyArns(keyArns);
    this.fetch = options.fetch ?? ((input, init) => fetch(input, init));
    this.timeoutMs = options.timeoutMs ?? 5_000;
  }

  async wrap(key: Uint8Array<ArrayBuffer>, at: { scope: string; version: number }): Promise<string> {
    const context = encryptionContext(at.scope, at.version);
    const out = await this.call("Encrypt", (arn) => ({ KeyId: arn, Plaintext: toBase64(key), EncryptionContext: context }));
    const blob = typeof out["CiphertextBlob"] === "string" ? out["CiphertextBlob"] : "";
    return PREFIX + blob;
  }

  async unwrap(wrapped: string, at: { scope: string; version: number }): Promise<Uint8Array<ArrayBuffer>> {
    const context = encryptionContext(at.scope, at.version);
    const blob = wrapped.startsWith(PREFIX) ? wrapped.slice(PREFIX.length) : null;
    if (blob === null || fromBase64(blob) === null) throw new KeyUnavailableError();
    // KeyId pins the key: a ciphertext under any other KMS key is refused.
    const out = await this.call("Decrypt", (arn) => ({ KeyId: arn, CiphertextBlob: blob, EncryptionContext: context }));
    const plaintext = typeof out["Plaintext"] === "string" ? fromBase64(out["Plaintext"]) : null;
    if (plaintext === null) throw new KeyUnavailableError();
    return plaintext;
  }

  private async call(op: "Encrypt" | "Decrypt", body: (arn: string) => object): Promise<Record<string, unknown>> {
    for (const [i, [region, arn]] of this.keys.entries()) {
      try {
        return await this.once(op, region, JSON.stringify(body(arn)));
      } catch (err) {
        const failure = err instanceof KmsCallError ? err : new KmsCallError(err instanceof Error ? err.name : "Error", true);
        const last = i === this.keys.length - 1;
        const reason = !failure.transient ? "refused" : last ? "exhausted" : "failover";
        this.options.onFailure?.({ op, region, code: failure.code, reason });
        if (reason !== "failover") throw new KeyUnavailableError();
      }
    }
    throw new KeyUnavailableError();
  }

  private async once(op: string, region: string, body: string): Promise<Record<string, unknown>> {
    const headers = await signKmsRequest(this.credentials, region, `TrentService.${op}`, body);
    let response: Response;
    try {
      response = await this.fetch(`https://kms.${region}.amazonaws.com/`, {
        method: "POST", headers, body, signal: AbortSignal.timeout(this.timeoutMs),
      });
    } catch (err) {
      throw new KmsCallError(err instanceof Error ? err.name : "NetworkError", true);
    }
    let parsed: unknown = null;
    try {
      parsed = await response.json();
    } catch {
      // an unreadable body: judged by the status below
    }
    const out = typeof parsed === "object" && parsed !== null ? (parsed as Record<string, unknown>) : {};
    if (response.ok) return out;
    // "__type" is the error's shape name, sometimes namespaced: "com.amazonaws.kms#AccessDeniedException".
    const type = typeof out["__type"] === "string" ? out["__type"] : response.headers.get("x-amzn-ErrorType") ?? "";
    const code = type.split("#").pop()?.split(":")[0] ?? "";
    throw new KmsCallError(code || `HTTP ${String(response.status)}`, TRANSIENT.has(code) || (code === "" && response.status >= 500));
  }
}

/** MASTER_KEY as the root: 64 hex characters. Development and the e2e stack only. */
export class MasterKeyRoot implements RootKey {
  private readonly key: Uint8Array<ArrayBuffer>;

  constructor(masterKeyHex: string) {
    const key = /^[0-9a-fA-F]{64}$/.test(masterKeyHex) ? fromHex(masterKeyHex) : null;
    if (key === null) throw new Error("MASTER_KEY must be 64 hex characters (32 bytes)");
    this.key = key;
  }

  wrap(key: Uint8Array<ArrayBuffer>, at: { scope: string; version: number }): Promise<string> {
    return wrap(this.key, key, kekAad(checkScope(at.scope), at.version));
  }

  unwrap(wrapped: string, at: { scope: string; version: number }): Promise<Uint8Array<ArrayBuffer>> {
    return unwrap(this.key, wrapped, kekAad(checkScope(at.scope), at.version));
  }
}
