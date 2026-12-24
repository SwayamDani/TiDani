// Connect tokens, the twin of swarm_contracts.node_connect (RFC 0001 §9.2): a node
// signs one with its device key on every connect, and NodeDO verifies it with the
// public key it stores. Pinned to node_connect.json in swarm_contracts/data/vectors,
// which the server passes too.
//
// Verified by hand rather than through jose, so that exactly the Python checks apply:
// the header's `typ`, a strict claim set, ids compared as written.

import { z } from "zod";
import { toBase64Url, utf8Bytes, utf8Text } from "./encoding.ts";
import type { WebCryptoKey } from "./keys.ts";

export const CONNECT_ALGORITHM = "EdDSA";
export const CONNECT_TYPE = "swarm-node-connect+jwt";
export const CONNECT_AUDIENCE = "swarm-relay-aligner";
/** A node's HTTP calls: the same token, signed the same way, for this audience (node_connect.API_AUDIENCE). */
export const NODE_API_AUDIENCE = "swarm-node-api";
export const CONNECT_MAX_LIFETIME_SECONDS = 60;
export const CONNECT_LEEWAY_SECONDS = 10;

/** A connect token was refused. The message is safe to log; never send it to a client. */
export class ConnectError extends Error {
  override name = "ConnectError";
}

/**
 * A correctly signed connect token whose times are outside the leeway: the device's clock is
 * off. Thrown only once the signature has passed. `skewSeconds` is the device's clock minus
 * ours, as the token's `iat` shows it: positive when the device is ahead.
 */
export class ClockSkewError extends ConnectError {
  override name = "ClockSkewError";
  constructor(readonly skewSeconds: number) {
    super(`the device's clock is ${String(Math.abs(skewSeconds))} s ${skewSeconds > 0 ? "ahead of" : "behind"} ours`);
  }
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

const ConnectClaimsSchema = z.strictObject({
  aud: z.string(),
  sub: z.string().regex(UUID),
  org: z.string().regex(UUID),
  jti: z.string().min(16).max(128),
  iat: z.int(),
  exp: z.int(),
});
export type ConnectClaims = z.output<typeof ConnectClaimsSchema>;

/** Who a connect token claims to be, before anything about it is verified. */
export interface ConnectIdentity {
  readonly nodeId: string;
  readonly orgId: string;
}

const BASE64URL = /^[A-Za-z0-9_-]*$/;

function fromBase64Url(text: string): Uint8Array<ArrayBuffer> | null {
  if (!BASE64URL.test(text) || text.length % 4 === 1) return null;
  const standard = text.replace(/-/g, "+").replace(/_/g, "/");
  let binary: string;
  try {
    binary = atob(standard + "=".repeat((4 - (standard.length % 4)) % 4));
  } catch {
    return null;
  }
  return Uint8Array.from(binary, (c) => c.charCodeAt(0));
}

function jsonObject(segment: string): Record<string, unknown> | null {
  const bytes = fromBase64Url(segment);
  if (bytes === null) return null;
  try {
    const value: unknown = JSON.parse(utf8Text(bytes));
    return typeof value === "object" && value !== null && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

interface Parsed {
  readonly header: Record<string, unknown>;
  readonly payload: Record<string, unknown>;
  readonly signed: string;
  readonly signature: Uint8Array<ArrayBuffer>;
}

function parse(token: string): Parsed | null {
  const parts = token.split(".");
  if (parts.length !== 3) return null;
  const [h, p, s] = parts as [string, string, string];
  const header = jsonObject(h);
  const payload = jsonObject(p);
  const signature = fromBase64Url(s);
  if (header === null || payload === null || signature === null) return null;
  return { header, payload, signed: `${h}.${p}`, signature };
}

/** The wire form of a device public key: its 32 raw bytes, base64url without padding (a JWK's `x`). */
export function encodePublicKey(raw: Uint8Array): string {
  return toBase64Url(raw);
}

/** Import a device public key from its wire form. Throws {@link ConnectError} for anything else. */
export async function importPublicKey(text: string): Promise<WebCryptoKey> {
  const raw = text.length === 43 ? fromBase64Url(text) : null;
  if (raw?.length !== 32 || encodePublicKey(raw) !== text) {
    throw new ConnectError("a device public key is 32 bytes, base64url without padding");
  }
  return crypto.subtle.importKey("raw", raw, "Ed25519", false, ["verify"]);
}

/** The node a connect token names, unverified; null if `token` is not a connect token. */
export function peekConnect(token: string): ConnectIdentity | null {
  const parsed = parse(token);
  if (parsed?.header["typ"] !== CONNECT_TYPE) return null;
  const { sub, org } = parsed.payload;
  if (typeof sub !== "string" || typeof org !== "string" || sub === "" || org === "") return null;
  return { nodeId: sub, orgId: org };
}

export interface ConnectVerifyOptions {
  /** CONNECT_AUDIENCE unless said otherwise (NODE_API_AUDIENCE for a node's HTTP call). */
  readonly audience?: string;
  readonly publicKey: WebCryptoKey;
  readonly nodeId: string;
  readonly orgId: string;
  readonly leewaySeconds?: number;
  readonly now?: Date;
}

/**
 * Verify a connect token from `nodeId` in `orgId`, signed by its device key.
 * Does not check the `jti` for reuse; that needs state ({@link ReplayCache}).
 * Throws {@link ClockSkewError} when the token is good but for its times, and
 * {@link ConnectError} for any other reason it must not be honoured.
 */
export async function verifyConnect(token: string, options: ConnectVerifyOptions): Promise<ConnectClaims> {
  const parsed = parse(token);
  if (parsed === null) throw new ConnectError("malformed connect token");
  const { header, payload } = parsed;
  if (header["alg"] !== CONNECT_ALGORITHM) throw new ConnectError(`refused algorithm ${JSON.stringify(header["alg"])}`);
  if (header["typ"] !== CONNECT_TYPE) throw new ConnectError("not a connect token");
  const valid = await crypto.subtle.verify("Ed25519", options.publicKey, parsed.signature, utf8Bytes(parsed.signed));
  if (!valid) throw new ConnectError("invalid connect token: bad signature");
  if (payload["aud"] !== (options.audience ?? CONNECT_AUDIENCE)) throw new ConnectError("invalid connect token: wrong audience");
  if (payload["sub"] !== options.nodeId || payload["org"] !== options.orgId) {
    throw new ConnectError("connect token names another node");
  }
  const claims = ConnectClaimsSchema.safeParse(payload);
  if (!claims.success) {
    throw new ConnectError(`connect token claims are malformed: ${String(claims.error.issues.length)} error(s)`);
  }
  const { iat, exp } = claims.data;
  const now = Math.floor((options.now ?? new Date()).getTime() / 1000);
  const leeway = options.leewaySeconds ?? CONNECT_LEEWAY_SECONDS;
  if (!(exp - iat > 0 && exp - iat <= CONNECT_MAX_LIFETIME_SECONDS)) {
    throw new ConnectError(`connect token lifetime must be 1 to ${String(CONNECT_MAX_LIFETIME_SECONDS)} s`);
  }
  // The device made this token just now, so its iat is the device's clock.
  if (iat > now + leeway || exp <= now - leeway) throw new ClockSkewError(iat - now);
  return claims.data;
}

export const CLOCK_SKEW = "clock_skew";
/** A connect refused for the device's clock gets this status and {@link clockSkewRefusal}'s body, not 403. */
export const CLOCK_SKEW_STATUS = 400;

/** Seconds as a person reads them, rounded half up in integers, exactly as the Python twin does. */
function duration(seconds: number): string {
  const s = Math.abs(seconds);
  if (s < 120) return `${String(s)} seconds`;
  if (s < 2 * 3600) return `${String(Math.floor((s + 30) / 60))} minutes`;
  if (s < 2 * 86400) return `${String(Math.floor((s + 1800) / 3600))} hours`;
  return `${String(Math.floor((s + 43200) / 86400))} days`;
}

/** The twin of `swarm_contracts.node_connect.clock_skew_refusal`: what a client shows when the device's clock is off. */
export function clockSkewRefusal(skewSeconds: number, serverTime: number): {
  code: typeof CLOCK_SKEW; detail: string; skew_seconds: number; server_time: number;
} {
  const direction = skewSeconds > 0 ? "ahead" : "behind";
  return {
    code: CLOCK_SKEW,
    detail: `This computer's clock is ${duration(skewSeconds)} ${direction}. Set the date and time to update automatically, and Swarm will reconnect on its own.`,
    skew_seconds: skewSeconds,
    server_time: serverTime,
  };
}

/**
 * The `jti` of every connect token honoured within its lifetime, until its
 * `exp` plus the leeway. Past `capacity` it refuses rather than forgets.
 * Pruned from the front: insertion order is nearly expiry order.
 */
export class ReplayCache {
  private readonly seen = new Map<string, number>();

  constructor(
    private readonly leewaySeconds = CONNECT_LEEWAY_SECONDS,
    private readonly capacity = 100_000,
  ) {}

  /** Record `claims.jti`; false if it was already used, or the cache is full. */
  firstUse(claims: ConnectClaims, now: Date = new Date()): boolean {
    const current = Math.floor(now.getTime() / 1000);
    for (const [jti, until] of this.seen) {
      if (until > current) break;
      this.seen.delete(jti);
    }
    if (this.seen.has(claims.jti) || this.seen.size >= this.capacity) return false;
    this.seen.set(claims.jti, claims.exp + this.leewaySeconds);
    return true;
  }

  get size(): number {
    return this.seen.size;
  }
}
