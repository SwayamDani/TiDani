// The server's level arithmetic, as its admin endpoints use it (server/src/services/clearance.py):
// lenient where the server is lenient, and with its messages, so the admin API answers alike.

/** The server's clearance_score: anything malformed scores 0, as does a missing level. */
export function lenientScore(level: string | null | undefined): number {
  const m = /^[\t\n\v\f\r ]*([A-Za-z]{1,2})[\t\n\v\f\r ]*$/.exec(level ?? "A");
  if (m?.[1] === undefined) return 0;
  const l = m[1].toUpperCase();
  const tier = l.charCodeAt(0) - 65;
  return l.length === 1 ? tier * 27 : tier * 27 + (l.charCodeAt(1) - 64);
}

export function scoreToLevel(score: number): string {
  if (!Number.isInteger(score) || score < 0 || score > 701) throw new RangeError(`score ${String(score)} is outside the clearance range 0–701`);
  const tier = Math.floor(score / 27);
  const sub = score % 27;
  return String.fromCharCode(65 + tier) + (sub === 0 ? "" : String.fromCharCode(64 + sub));
}

/** No level is left between two adjacent ones: the server's LadderExhaustedError (a 409). */
export class LadderExhaustedError extends Error {
  override name = "LadderExhaustedError";
}

/** Python's repr() of a string, or None: how the server quotes values in its messages. */
export function pyRepr(value: string | null | undefined): string {
  if (value === null || value === undefined) return "None";
  const quote = value.includes("'") && !value.includes('"') ? '"' : "'";
  let out = "";
  for (const ch of value) {
    const code = ch.codePointAt(0) ?? 0;
    if (ch === "\\") out += "\\\\";
    else if (ch === quote) out += `\\${quote}`;
    else if (ch === "\n") out += "\\n";
    else if (ch === "\r") out += "\\r";
    else if (ch === "\t") out += "\\t";
    else if (code < 0x20 || code === 0x7f) out += `\\x${code.toString(16).padStart(2, "0")}`;
    else out += ch;
  }
  return `${quote}${out}${quote}`;
}

/** A level strictly between two others, at the midpoint (the server's allocate_level_between). */
export function allocateBetween(lower: string | null, upper: string | null): string {
  const low = lower ? lenientScore(lower) : -1;
  const high = upper ? lenientScore(upper) : 702;
  if (high - low < 2) {
    throw new LadderExhaustedError(
      `No clearance level available between ${pyRepr(lower)} and ${pyRepr(upper)}. Remove or re-space an adjacent position first.`,
    );
  }
  return scoreToLevel(Math.floor((low + high) / 2));
}
