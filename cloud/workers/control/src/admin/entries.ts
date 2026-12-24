// Classification rules as the server validates them (server/src/services/classification.py
// normalise_entry, services/file_classes.py), and the server's timestamp form.

import FILE_CLASSES from "../../../../../shared/src/swarm_contracts/data/file_classes.json";
import { pyRepr } from "./ladder.ts";

export interface Entry {
  readonly path: string;
  readonly level: string;
  readonly path_kind: "file" | "prefix";
  readonly line_start: number;
  readonly line_end: number;
}

/** A rule the server would refuse, with its message: a 400. */
export class EntryError extends Error {
  override name = "EntryError";
}

const WHOLE_FILE_ONLY: ReadonlyMap<string, string> = new Map(
  Object.entries(FILE_CLASSES.whole_file_only).flatMap(([group, extensions]) =>
    extensions.map((ext) => [ext.toLowerCase(), (FILE_CLASSES.reasons as Record<string, string>)[group] ?? ""] as const)),
);

/** Python's Path(path).suffix: the last component's last ".x", not a leading dot, not a trailing one. */
export function pySuffix(path: string): string {
  const name = path.split("/").pop() ?? "";
  const dot = name.lastIndexOf(".");
  if (dot <= 0 || dot === name.length - 1) return "";
  return name.slice(dot);
}

/** Python's int() of a JSON value, as `int(raw.get(k) or 0)` reads it. Throws for what int() refuses. */
function pyInt(v: unknown): number {
  if (v === undefined || v === null || v === false || v === 0 || v === "") return 0;
  if (v === true) return 1;
  if (typeof v === "number" && Number.isFinite(v)) return Math.trunc(v);
  if (typeof v === "string" && /^\s*[+-]?\d+\s*$/.test(v)) return Number.parseInt(v, 10);
  throw new EntryError(`invalid literal for int() with base 10: ${pyRepr(pyStr(v))}`);
}

/** Python's str() of a JSON value. */
function pyStr(v: unknown): string {
  if (v === null || v === undefined) return "None";
  if (typeof v === "string") return v;
  if (typeof v === "boolean") return v ? "True" : "False";
  if (typeof v === "number") return String(v);
  return JSON.stringify(v);
}

const str = (v: unknown, fallback: string): string => (v === undefined ? fallback : pyStr(v));

/** normalise_entry: the same checks in the same order, the same messages. */
export function normaliseEntry(raw: Record<string, unknown>): Entry {
  const path = str(raw["path"], "").trim().replace(/\\/g, "/");
  if (!path) throw new EntryError("path is required");
  const level = str(raw["level"], "A").trim().toUpperCase();
  if (level.length < 1 || level.length > 2 || !/^\p{L}+$/u.test(level)) throw new EntryError(`invalid clearance level: ${pyRepr(level)}`);
  const pathKind = str(raw["path_kind"], "file").trim().toLowerCase();
  if (pathKind !== "file" && pathKind !== "prefix") throw new EntryError(`invalid path_kind: ${pyRepr(pathKind)}`);
  const lineStart = pyInt(raw["line_start"]);
  const lineEnd = pyInt(raw["line_end"]);
  if ((lineStart === 0) !== (lineEnd === 0)) throw new EntryError("line_start and line_end must both be set, or both be 0");
  if (lineStart < 0 || lineEnd < 0 || lineEnd < lineStart) throw new EntryError(`invalid line range: ${String(lineStart)}-${String(lineEnd)}`);
  if (lineStart && pathKind === "prefix") throw new EntryError("line ranges are not meaningful on a prefix rule");
  if (lineStart) {
    const suffix = pySuffix(path).toLowerCase();
    const reason = WHOLE_FILE_ONLY.get(suffix);
    if (reason) throw new EntryError(`${suffix} files are classified as a whole file. ${reason}`);
  }
  return { path, level, path_kind: pathKind, line_start: lineStart, line_end: lineEnd };
}

/** The server's iso(): ISO 8601 in UTC with a Z, microseconds shown only when there are any. */
export function isoPy(ms: number | null): string | null {
  if (ms === null) return null;
  const base = new Date(ms).toISOString();
  const fraction = ms % 1000;
  return fraction === 0 ? base.replace(/\.\d{3}Z$/, "Z") : base.replace(/\.(\d{3})Z$/, ".$1000Z");
}
