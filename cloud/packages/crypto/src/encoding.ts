// Byte encodings exactly as the Python services produce and accept them.

const utf8 = new TextEncoder();

export function utf8Bytes(text: string): Uint8Array<ArrayBuffer> {
  // A copy: Node's types give encode() an ArrayBuffer, the Workers' an ArrayBufferLike.
  return new Uint8Array(utf8.encode(text));
}

/** UTF-8 to text, refusing malformed input (Python's `bytes.decode("utf-8")`). */
export function utf8Text(bytes: Uint8Array): string {
  return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
}

export function toBase64(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

// What Python's base64.b64decode(..., validate=True) accepts: the standard
// alphabet, padding only at the end, and a length padding makes a multiple of 4.
// atob alone would also skip whitespace.
const BASE64 = /^[A-Za-z0-9+/]*={0,2}$/;

/** Standard base64 with padding, or null. */
export function fromBase64(text: string): Uint8Array<ArrayBuffer> | null {
  if (!BASE64.test(text) || text.length % 4 !== 0) return null;
  let binary: string;
  try {
    binary = atob(text);
  } catch {
    return null;
  }
  return Uint8Array.from(binary, (c) => c.charCodeAt(0));
}

export function toBase64Url(bytes: Uint8Array): string {
  return toBase64(bytes).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export function fromHex(hex: string): Uint8Array<ArrayBuffer> {
  if (!/^(?:[0-9a-fA-F]{2})*$/.test(hex)) throw new Error("not hex");
  return Uint8Array.from(hex.match(/../g) ?? [], (pair) => parseInt(pair, 16));
}

/**
 * `json.dumps(value, separators=(",", ":"))` with Python's default
 * `ensure_ascii=True`: everything outside printable ASCII is `\uXXXX`
 * (lower-case hex, astral characters as surrogate pairs), DEL included.
 * Keys keep the order given; pass them sorted where Python sorts them.
 */
export function pythonJson(value: unknown): string {
  return JSON.stringify(value).replace(
    /[^\x20-\x7e]/g,
    (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
}
