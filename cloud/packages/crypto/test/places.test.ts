// Pinned to sealed_places.json, as shared/tests/test_sealed_places.py pins the Python side.

import { vectors } from "@swarm/testing";
import { describe, expect, it } from "vitest";
import {
  type AADFields, checkPlace, fromHex, openWith, PLACES, placeAad, type PlaceName, sealWith, UnknownPlaceError,
} from "../src/index.ts";

interface RawDek { id: string; scope: string; subject: string; purpose: string; key: string }
interface SealedPlaces {
  places: { table: string; column: string; scopes: string[]; subject: string }[];
  seal: { name: string; dek: RawDek; aad: Required<AADFields>; aad_bytes: string; nonce: string; plaintext: string; ciphertext: string }[];
  refuse: { name: string; table: string; column: string }[];
  wrong_shape: { name: string; table: string; column: string; scope: string; subject: string }[];
}

const V = vectors("sealed_places") as SealedPlaces;
const text = (bytes: Uint8Array): string => new TextDecoder().decode(bytes);

describe("sealed places", () => {
  it("lists exactly the places in the vectors", () => {
    expect(Object.values(PLACES).map((p) => ({ ...p, scopes: [...p.scopes] }))).toEqual(
      V.places.map(({ table, column, scopes, subject }) => ({ table, column, scopes, subject })),
    );
  });

  it.each(V.seal)("seals and opens $name at its place", async (c) => {
    const aad = placeAad(`${c.aad.table}.${c.aad.column}` as PlaceName, c.aad);
    expect(text(aad.encode(c.dek.id))).toBe(c.aad_bytes);
    const key = { ...c.dek, key: fromHex(c.dek.key) };
    expect(await sealWith(key, c.plaintext, aad, fromHex(c.nonce))).toBe(c.ciphertext);
    expect(await openWith(key, c.ciphertext, aad)).toBe(c.plaintext);
  });

  it.each(V.refuse)("refuses $name", (c) => {
    expect(() => checkPlace("platform", c.table, c.column, "")).toThrow(UnknownPlaceError);
  });

  it.each(V.wrong_shape)("refuses $name", (c) => {
    expect(() => checkPlace(c.scope, c.table, c.column, c.subject)).toThrow(UnknownPlaceError);
  });

  it("refuses a name inherited from Object", () => {
    expect(() => checkPlace("platform", "constructor", "", "")).toThrow(UnknownPlaceError);
  });
});
