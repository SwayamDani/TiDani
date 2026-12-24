// Pinned to envelope.json, key_wrap.json and blind_index.json, as
// server/tests/test_crypto_vectors.py pins the Python side.

import { vectors } from "@swarm/testing";
import { describe, expect, it } from "vitest";
import {
  AAD, type AADFields, blindIndex, CryptoError, type DataKey, dekAad, deriveIndexKey, fromHex, kekAad,
  KeyUnavailableError, openWith, sealWith, toHex, unwrap, wrap,
} from "../src/index.ts";

interface RawDek { id: string; scope: string; subject: string; purpose: string; key: string }
interface Envelope {
  seal: { name: string; dek: RawDek; aad: Required<AADFields>; aad_bytes: string; nonce: string; plaintext: string; ciphertext: string }[];
  open_rejects: { name: string; dek: RawDek; aad: Required<AADFields>; ciphertext: string }[];
  aad_rejects: { name: string; aad: Required<AADFields> }[];
}
interface DekFields { dek_id: string; scope: string; subject: string; purpose: string; kek_version: number }
interface KeyWrap {
  kek_aad: { scope: string; version: number; aad: string }[];
  dek_aad: (DekFields & { aad: string })[];
  dek_aad_rejects: (DekFields & { name: string })[];
  kek_wraps: { root_key: string; scope: string; version: number; nonce: string; kek: string; wrapped: string }[];
  dek_wraps: (DekFields & { kek: string; nonce: string; dek: string; wrapped: string })[];
  unwrap_rejects: (
    | { name: string; kind: "kek"; root_key: string; scope: string; version: number; wrapped: string }
    | (DekFields & { name: string; kind: "dek"; kek: string; wrapped: string })
  )[];
}
interface BlindIndex { info: string; cases: { dek: string; index_key: string; values: { value: string; digest: string }[] }[] }

const E = vectors("envelope") as Envelope;
const W = vectors("key_wrap") as KeyWrap;
const B = vectors("blind_index") as BlindIndex;

const dek = (raw: RawDek): DataKey => ({ ...raw, key: fromHex(raw.key) });
const text = (bytes: Uint8Array): string => new TextDecoder().decode(bytes);
const dekAadOf = (c: DekFields): Uint8Array<ArrayBuffer> => dekAad(c.dek_id, c.scope, c.subject, c.purpose, c.kek_version);

describe("envelope", () => {
  it.each(E.seal)("seals $name", async (c) => {
    const aad = new AAD(c.aad);
    expect(text(aad.encode(c.dek.id))).toBe(c.aad_bytes);
    expect(await sealWith(dek(c.dek), c.plaintext, aad, fromHex(c.nonce))).toBe(c.ciphertext);
  });

  it.each(E.seal)("opens $name", async (c) => {
    expect(await openWith(dek(c.dek), c.ciphertext, new AAD(c.aad))).toBe(c.plaintext);
  });

  it.each(E.open_rejects)("refuses to open: $name", async (c) => {
    await expect(openWith(dek(c.dek), c.ciphertext, new AAD(c.aad))).rejects.toBeInstanceOf(CryptoError);
  });

  it.each(E.aad_rejects)("refuses an AAD: $name", (c) => {
    expect(() => new AAD(c.aad)).toThrow();
  });

  it("seals with a fresh nonce when none is given", async () => {
    const c = E.seal[0];
    if (c === undefined) throw new Error("no seal vectors");
    const [a, b] = [await sealWith(dek(c.dek), c.plaintext, new AAD(c.aad)), await sealWith(dek(c.dek), c.plaintext, new AAD(c.aad))];
    expect(a).not.toBe(b);
    expect(await openWith(dek(c.dek), a, new AAD(c.aad))).toBe(c.plaintext);
  });
});

describe("key wrap", () => {
  it.each(W.kek_aad)("KEK AAD of $scope v$version", (c) => {
    expect(text(kekAad(c.scope, c.version))).toBe(c.aad);
  });

  it.each(W.dek_aad)("DEK AAD of $purpose", (c) => {
    expect(text(dekAadOf(c))).toBe(c.aad);
  });

  it.each(W.dek_aad_rejects)("refuses a DEK AAD: $name", (c) => {
    expect(() => dekAadOf(c)).toThrow();
  });

  it.each(W.kek_wraps)("wraps the KEK of $scope v$version", async (c) => {
    const aad = kekAad(c.scope, c.version);
    expect(await wrap(fromHex(c.root_key), fromHex(c.kek), aad, fromHex(c.nonce))).toBe(c.wrapped);
    expect(toHex(await unwrap(fromHex(c.root_key), c.wrapped, aad))).toBe(c.kek);
  });

  it.each(W.dek_wraps)("wraps the DEK of $purpose", async (c) => {
    expect(await wrap(fromHex(c.kek), fromHex(c.dek), dekAadOf(c), fromHex(c.nonce))).toBe(c.wrapped);
    expect(toHex(await unwrap(fromHex(c.kek), c.wrapped, dekAadOf(c)))).toBe(c.dek);
  });

  it.each(W.unwrap_rejects)("refuses to unwrap: $name", async (c) => {
    const [key, aad] = c.kind === "kek" ? [c.root_key, kekAad(c.scope, c.version)] : [c.kek, dekAadOf(c)];
    await expect(unwrap(fromHex(key), c.wrapped, aad)).rejects.toBeInstanceOf(KeyUnavailableError);
  });
});

describe("blind index", () => {
  it.each(B.cases)("index key $index_key", async (c) => {
    const indexKey = await deriveIndexKey(fromHex(c.dek));
    expect(toHex(indexKey)).toBe(c.index_key);
    for (const v of c.values) expect(await blindIndex(indexKey, v.value), JSON.stringify(v.value)).toBe(v.digest);
  });
});
