// Sealing values at rest, the twin of server/src/services/crypto.py:
//
//   ciphertext = "v2:" + dek_id + ":" + base64(nonce[12] || ct || tag)
//
// The AAD names where the value lives and is authenticated, not stored, so a
// value copied anywhere else fails to open. Pinned to envelope.json in
// swarm_contracts/data/vectors: data moves between the two byte for byte.

import { pythonJson, utf8Bytes, utf8Text } from "./encoding.ts";
import { checkScope, type DataKey, KeyUnavailableError, unwrap, wrap } from "./keys.ts";

const PREFIX = "v2";

/** A value could not be opened. Deliberately opaque: never forward it to a client. */
export class CryptoError extends Error {
  override name = "CryptoError";
  constructor() {
    super("cannot open value");
  }
}

export interface AADFields {
  readonly scope: string;
  readonly table: string;
  readonly column: string;
  readonly row: string;
  readonly subject?: string;
}

/** Where a sealed value lives. All of it is authenticated with the value. */
export class AAD {
  readonly scope: string;
  readonly table: string;
  readonly column: string;
  readonly row: string;
  readonly subject: string;

  constructor({ scope, table, column, row, subject = "" }: AADFields) {
    checkScope(scope);
    for (const [name, value] of [["table", table], ["column", column], ["row", row]] as const) {
      if (!value) throw new Error(`AAD.${name} is required`);
    }
    this.scope = scope;
    this.table = table;
    this.column = column;
    this.row = row;
    this.subject = subject;
  }

  /** What the DEK protects: one per (scope, subject, purpose). */
  get purpose(): string {
    return `${this.table}.${this.column}`;
  }

  encode(keyId: string): Uint8Array<ArrayBuffer> {
    // Python's json.dumps(sort_keys=True): the keys below are in sorted order.
    return utf8Bytes(pythonJson({
      column: this.column, key: keyId, row: this.row, scope: this.scope,
      subject: this.subject, table: this.table, v: 2,
    }));
  }
}

/** Seal under `dek`. `nonce` is fixed only by the test vectors; never pass one otherwise. */
export async function sealWith(
  dek: DataKey, plaintext: string, aad: AAD, nonce?: Uint8Array<ArrayBuffer>,
): Promise<string> {
  return `${PREFIX}:${dek.id}:${await wrap(dek.key, utf8Bytes(plaintext), aad.encode(dek.id), nonce)}`;
}

/** The DEK id a ciphertext names, to look the key up by. Throws {@link CryptoError}. */
export function keyIdOf(ciphertext: string): string {
  return split(ciphertext)[0];
}

/** Open a value sealed under `dek` at `aad`. Throws {@link CryptoError}. */
export async function openWith(dek: DataKey, ciphertext: string, aad: AAD): Promise<string> {
  const [keyId, blob] = split(ciphertext);
  // The key must be the one this place would have been sealed with: a value
  // moved from another scope or person fails here even before the tag check.
  if (keyId !== dek.id || dek.scope !== aad.scope || dek.subject !== aad.subject || dek.purpose !== aad.purpose) {
    throw new CryptoError();
  }
  try {
    return utf8Text(await unwrap(dek.key, blob, aad.encode(dek.id)));
  } catch (err) {
    if (err instanceof KeyUnavailableError || err instanceof TypeError) throw new CryptoError();
    throw err;
  }
}

function split(ciphertext: string): [keyId: string, blob: string] {
  // Python's split(":", 2): the blob keeps any further colons (and then fails as base64).
  const first = ciphertext.indexOf(":");
  const second = first < 0 ? -1 : ciphertext.indexOf(":", first + 1);
  if (second < 0 || ciphertext.slice(0, first) !== PREFIX) throw new CryptoError();
  return [ciphertext.slice(first + 1, second), ciphertext.slice(second + 1)];
}
