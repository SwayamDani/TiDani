// Access levels, ported from app/src/lib/clearance.ts. The ladder is A…Z with an optional
// sub-level (AA…ZZ): score = tier*27 + sub. Not alphabetical: "AC" (3) is far below "B" (27).
// Never compare levels as strings. Pinned to shared/src/swarm_contracts/data/clearance_vectors.json.

const LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".split("");

/** Every level up to `max`, lowest first (702 in all). */
export function clearanceLevels(max = "ZZ"): string[] {
  const levels = LETTERS.flatMap((tier) => [tier, ...LETTERS.map((sub) => tier + sub)]);
  const end = levels.indexOf(max.toUpperCase().trim());
  return end >= 0 ? levels.slice(0, end + 1) : levels;
}

// ASCII letters with optional ASCII whitespace, matched before upper-casing:
// toUpperCase() turns "ß" into "SS" and "ı" into "I".
const LEVEL = /^[\t\n\v\f\r ]*([A-Za-z]{1,2})[\t\n\v\f\r ]*$/;

/** A level's rank. Anything malformed ranks 0, the lowest: fail closed. */
export function clearanceScore(level: string): number {
  const letters = LEVEL.exec(level)?.[1]?.toUpperCase();
  if (letters === undefined) return 0;
  const tier = (letters.charCodeAt(0) - 65) * 27;
  return letters.length === 1 ? tier : tier + letters.charCodeAt(1) - 65 + 1;
}

/** Whether someone at `held` may read what is at `required`. */
export function canRead(held: string, required: string): boolean {
  return clearanceScore(held) >= clearanceScore(required);
}

/** The highest of `levels`, or "A" when there are none. */
export function highestClearance(levels: readonly string[]): string {
  return levels.reduce((best, l) => (clearanceScore(l) > clearanceScore(best) ? l : best), "A");
}
