// Shared facts and placeholders for the trust pages (/privacy, /privacy-policy, /terms).
// Bracketed values are still to be decided by the owner or with legal advice.
import { COMPANY_LEGAL, SECURITY_EMAIL, SUPPORT_EMAIL } from "./site";

/** Shown as "Last updated" on the legal pages. Set when the texts are approved. */
export const LAST_UPDATED = "[DATE]";
/** The date of the current draft, shown next to LAST_UPDATED until then. */
export const DRAFT_DATE = "4 November 2026";

export const COMPANY = COMPANY_LEGAL;
export const PRIVACY_EMAIL = "[PRIVACY CONTACT EMAIL]";
export const LEGAL_EMAIL = "[LEGAL CONTACT EMAIL]";
export { SECURITY_EMAIL, SUPPORT_EMAIL };

export const DRAFT_NOTICE =
  "Draft for legal review. TiDani is not yet a registered company. Where this text says “TiDani”, “we” or “us”, it will name the registered company once there is one. Items in [brackets] are still to be filled in.";

/**
 * Tokens the Markdown legal pages may use in body text; Legal.astro swaps them for the values.
 * Write them as {{NAME}} (also inside link targets, e.g. mailto:{{SECURITY_EMAIL}}).
 */
export const LEGAL_TOKENS: Record<string, string> = {
  COMPANY,
  PRIVACY_EMAIL,
  LEGAL_EMAIL,
  SECURITY_EMAIL,
  SUPPORT_EMAIL,
  LAST_UPDATED,
};
