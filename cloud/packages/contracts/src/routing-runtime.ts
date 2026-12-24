// Hand-written building blocks for the routing frames (shared/src/swarm_contracts/routing.py),
// re-exported from runtime.ts for the generated schemas. As there: never accept anything
// pydantic refuses.

import { z } from "zod";

const B64URL = /^[A-Za-z0-9_-]*$/;

/**
 * Strict base64url without padding, as `routing._b64url_decode`: no `=`, no other character,
 * canonical trailing bits. Returns undefined when `text` is not that.
 */
export function decodeBase64Url(text: string): Uint8Array | undefined {
  if (!B64URL.test(text) || text.length % 4 === 1) return undefined;
  const standard = text.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (text.length % 4)) % 4);
  let binary: string;
  try {
    binary = atob(standard);
  } catch {
    return undefined;
  }
  if (btoa(binary).replace(/=+$/, "").replace(/\+/g, "-").replace(/\//g, "_") !== text) return undefined;
  return Uint8Array.from(binary, (c) => c.charCodeAt(0));
}

/** Which routing key built a filter, or the key a frame carries (`routing.KeyId`). */
export const keyId = z.string().regex(/^[A-Za-z0-9_-]{1,64}$/, { message: "not a key id" });

/** A workspace routing key (`routing.RoutingKeyText`): 32 bytes in base64url, no padding. */
export const routingKey = z
  .string()
  .regex(/^[A-Za-z0-9_-]{43}$/, { message: "not a routing key" })
  .refine((s) => decodeBase64Url(s)?.length === 32, { message: "a routing key is 32 bytes" });

/** A Bloom filter's wire bytes (`routing.BloomBits`); the header is checked against m and k by the BloomFilter refinement. */
export const bloomBits = z
  .string()
  .max(43_699)
  .regex(/^[A-Za-z0-9_-]+$/, { message: "not base64url" });
