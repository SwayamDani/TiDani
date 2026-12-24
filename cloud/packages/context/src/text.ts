// Strings as the Python pipeline saw them. Every limit in swarm_contracts counts code points
// (Python's len), and the Python stages split on Python's idea of whitespace; the port keeps
// both, so a prompt is cut, searched and quoted exactly as before (pipeline.json pins it).

import { codePoints } from "@swarm/contracts";

/** `str.isspace()`'s characters, as a regex class body: JS's `\s` adds U+FEFF and lacks U+001C–U+001F and U+0085. */
export const SPACE = "\\t\\n\\v\\f\\r\\x1c-\\x1f \\x85\\xa0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";
const SPACES = new RegExp(`[${SPACE}]+`, "u");
const EDGES = new RegExp(`^[${SPACE}]+|[${SPACE}]+$`, "gu");

/** Python's `len(text)`. */
export const length = codePoints;

/** Python's `text[start:end]`, in code points, negative indices included. */
export function slice(text: string, start: number, end?: number): string {
  if (!/[\ud800-\udfff]/.test(text)) return text.slice(start, end); // no surrogate pairs: units are code points
  return Array.from(text).slice(start, end).join("");
}

/** Python's `text[:limit]`. */
export function cut(text: string, limit: number): string {
  return slice(text, 0, limit);
}

/** Python's `text.split()`. */
export function words(text: string): string[] {
  return text.split(SPACES).filter((w) => w !== "");
}

/** Python's `" ".join(text.split())`: runs of whitespace become one space, none at either end. */
export function squash(text: string): string {
  return words(text).join(" ");
}

/** Python's `text.strip()`. */
export function strip(text: string): string {
  return text.replace(EDGES, "");
}

/** Python's `text.strip(chars)`, for a set of characters. */
export function stripChars(text: string, chars: string): string {
  const set = new Set(chars);
  const cps = Array.from(text);
  let start = 0;
  let end = cps.length;
  while (start < end && set.has(cps[start] ?? "")) start++;
  while (end > start && set.has(cps[end - 1] ?? "")) end--;
  return cps.slice(start, end).join("");
}

/** Python's `html.escape(text, quote)`. */
export function escape(text: string, quote: boolean): string {
  const out = text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  return quote ? out.replaceAll('"', "&quot;").replaceAll("'", "&#x27;") : out;
}

/** Python's `\w` in a Unicode pattern, as a regex class body (with the `u` flag). */
export const WORD = "\\p{L}\\p{N}_";
