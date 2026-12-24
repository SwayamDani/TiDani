// The key hierarchy's wire formats, the twin of server/src/services/keys.py:
// key scopes, the wraps of KEKs and DEKs, and blind indexes. Pinned to
// key_wrap.json and blind_index.json in swarm_contracts/data/vectors.

import { fromBase64, toBase64, toHex, utf8Bytes } from "./encoding.ts";

export const PLATFORM = "platform";
const ORG_SCOPE = /^org:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
export const NONCE_LENGTH = 12;

/** A WebCrypto key, typed the same under Node's and workerd's globals. */
export type WebCryptoKey = Awaited<ReturnType<typeof crypto.subtle.importKey>>;

/** A key does not exist, was destroyed, or failed to unwrap. Never says which. */
export class KeyUnavailableError extends Error {
  override name = "KeyUnavailableError";
  constructor() {
    super("key unavailable");
  }
}

/** `platform`, or `org:<lower-case uuid>`. */
export function checkScope(scope: string): string {
  if (scope !== PLATFORM && !ORG_SCOPE.test(scope)) throw new Error(`not a key scope: ${JSON.stringify(scope)}`);
  return scope;
}

/** An unwrapped DEK. `id` goes into every ciphertext sealed with it. */
export interface DataKey {
  readonly id: string;
  readonly scope: string;
  readonly subject: string;
  readonly purpose: string;
  readonly key: Uint8Array<ArrayBuffer>;
}

/** What a KEK's wrap under the root is bound to. */
export function kekAad(scope: string, version: number): Uint8Array<ArrayBuffer> {
  return utf8Bytes(`swarm/kek/1|${scope}|${String(version)}`);
}

/**
 * What a DEK's wrap under its KEK is bound to. The fields are joined with an
 * unescaped "|", so subject and purpose may not hold one (REMEDIATION_PLAN.md
 * N26): subject "a|b" with purpose "c" would bind as subject "a" with "b|c".
 */
export function dekAad(
  dekId: string, scope: string, subject: string, purpose: string, kekVersion: number,
): Uint8Array<ArrayBuffer> {
  if (subject.includes("|") || purpose.includes("|")) throw new Error("a DEK's subject and purpose may not contain '|'");
  return utf8Bytes(`swarm/dek/1|${dekId}|${scope}|${subject}|${purpose}|${String(kekVersion)}`);
}

function aesKey(raw: Uint8Array<ArrayBuffer>, use: "encrypt" | "decrypt"): Promise<WebCryptoKey> {
  return crypto.subtle.importKey("raw", raw, "AES-GCM", false, [use]);
}

/**
 * AES-256-GCM under `key`: base64(nonce || ciphertext || tag). `nonce` is
 * fixed only by the test vectors; never pass one otherwise.
 */
export async function wrap(
  key: Uint8Array<ArrayBuffer>, plaintext: Uint8Array<ArrayBuffer>, aad: Uint8Array<ArrayBuffer>,
  nonce: Uint8Array<ArrayBuffer> = crypto.getRandomValues(new Uint8Array(NONCE_LENGTH)),
): Promise<string> {
  if (nonce.length !== NONCE_LENGTH) throw new Error("nonce must be 12 bytes");
  const body = new Uint8Array(
    await crypto.subtle.encrypt({ name: "AES-GCM", iv: nonce, additionalData: aad }, await aesKey(key, "encrypt"), plaintext),
  );
  const out = new Uint8Array(nonce.length + body.length);
  out.set(nonce);
  out.set(body, nonce.length);
  return toBase64(out);
}

/** The inverse of {@link wrap}. Throws {@link KeyUnavailableError}. */
export async function unwrap(
  key: Uint8Array<ArrayBuffer>, wrapped: string, aad: Uint8Array<ArrayBuffer>,
): Promise<Uint8Array<ArrayBuffer>> {
  const raw = fromBase64(wrapped);
  if (raw === null || raw.length <= NONCE_LENGTH) throw new KeyUnavailableError();
  try {
    return new Uint8Array(
      await crypto.subtle.decrypt(
        { name: "AES-GCM", iv: raw.subarray(0, NONCE_LENGTH), additionalData: aad },
        await aesKey(key, "decrypt"),
        raw.subarray(NONCE_LENGTH),
      ),
    );
  } catch {
    throw new KeyUnavailableError();
  }
}

/** A blind index's HMAC key, from the DEK of purpose `index:<purpose>`. */
export async function deriveIndexKey(dek: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
  const ikm = await crypto.subtle.importKey("raw", dek, "HKDF", false, ["deriveBits"]);
  // No salt: HKDF then uses HashLen zero bytes, which as an HMAC key is the same as none.
  const bits = await crypto.subtle.deriveBits(
    { name: "HKDF", hash: "SHA-256", salt: new Uint8Array(0), info: utf8Bytes("swarm/blind-index/1") }, ikm, 256,
  );
  return new Uint8Array(bits);
}

/** `HMAC-SHA256(indexKey, value)`, hex: an equality-searchable stand-in for `value`. */
export async function blindIndex(indexKey: Uint8Array<ArrayBuffer>, value: string): Promise<string> {
  const key = await crypto.subtle.importKey("raw", indexKey, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return toHex(new Uint8Array(await crypto.subtle.sign("HMAC", key, utf8Bytes(value))));
}
