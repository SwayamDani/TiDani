// The gate (implementation plan P8.4, revised): routing is live from the first question when an
// org sets it on, starts wide and tightens as audited questions confirm it keeps what answers
// cite, and switches itself off if it stops. Recall is judged on hits, per question: did the
// route hold at least one computer the answer cited? A narrow route cannot hold every cited one.

export const OPEN_RECALL = 0.98;
export const CLOSE_RECALL = 0.95;
/** Questions whose answer cited something, needed before one bad stretch can turn routing off. */
export const MIN_JUDGED_CITED = 30;
/** Questions whose answer cited something, before routing that turned itself off may come back. */
export const MIN_REOPEN_CITED = 50;
/** Questions whose answer cited something, at which routing has proven itself: fully narrowed, audited least. */
export const WARM_CITED = 200;

export interface Tally {
  readonly sessions: number;
  /** Questions whose answer cited some computer, and how many of those the route held at least one cited computer for. */
  readonly cited: number;
  readonly kept: number;
}

export const recall = (t: Tally): number => (t.cited === 0 ? 1 : t.kept / t.cited);

/** The lower end of the 95% Wilson interval for `kept` of `cited`: what a small sample can vouch for. */
export function wilsonLower(kept: number, cited: number, z = 1.96): number {
  if (cited <= 0) return 0;
  const p = Math.min(1, Math.max(0, kept / cited));
  const z2 = z * z;
  const centre = p + z2 / (2 * cited);
  const margin = z * Math.sqrt((p * (1 - p) + z2 / (4 * cited)) / cited);
  return Math.max(0, (centre - margin) / (1 + z2 / cited));
}

/** Coming back after an automatic off: enough judged questions that recall is at least 0.95 with confidence. */
export const mayTurnOn = (t: Tally): boolean => t.cited >= MIN_REOPEN_CITED && wilsonLower(t.kept, t.cited) >= CLOSE_RECALL;

/** Only with enough to judge: one bad early answer must not kill routing. */
export const mustTurnOff = (t: Tally): boolean => t.cited >= MIN_JUDGED_CITED && recall(t) < CLOSE_RECALL;

/** 0 while recall is unproven or below the open bar (stay wide), rising to 1 at WARM_CITED judged questions. */
export const warmth = (t: Tally): number => (t.cited === 0 || recall(t) < OPEN_RECALL ? 0 : Math.min(1, t.cited / WARM_CITED));

/**
 * The share of questions that still go to every node: otherwise every citation comes from a
 * routed node, recall reads 1, and the gate could never close. High while little is proven.
 */
export const auditShare = (t: Tally): number => Math.max(0.05, 0.2 * (1 - t.cited / WARM_CITED));
