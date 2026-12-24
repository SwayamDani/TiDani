// Site-wide constants. Every page reads these; change them here only.
export const SITE_NAME = "TiDani";
export const TAGLINE = "AI which stays private";
export const SITE_URL = "https://example.com";
export const APP_URL = "https://app.example.com";
export const SIGN_IN_URL = `${APP_URL}/sign-in`;
export const SUPPORT_EMAIL = "support@example.com";
export const SECURITY_EMAIL = "security@example.com";
export const SECURITY_TXT_PATH = "/.well-known/security.txt";
export const COMPANY_LEGAL = "[REGISTERED COMPANY NAME AND ADDRESS]";
export const COPYRIGHT = `© ${SITE_NAME}. All rights reserved.`;
export const DEFAULT_DESCRIPTION =
  "Ask questions about your team's documents in plain words and get answers with the sources shown. Your files stay on your own computers.";
export const SOCIAL_IMAGE = "/og-1200x630.png";

/** Primary navigation; Sign in and Download are rendered as buttons. */
export const NAV = [
  { label: "Home", href: "/" },
  { label: "How it works", href: "/#how" },
  { label: "Privacy", href: "/privacy" },
  { label: "Pricing", href: "/pricing" },
  { label: "Docs", href: "/docs" },
] as const;

export const FOOTER = {
  Product: [
    { label: "Download", href: "/download" },
    { label: "Pricing", href: "/pricing" },
    { label: "Docs", href: "/docs" },
  ],
  Trust: [
    { label: "Privacy", href: "/privacy" },
    { label: "Privacy policy", href: "/privacy-policy" },
    { label: "Terms", href: "/terms" },
    { label: "Report a security issue", href: SECURITY_TXT_PATH },
  ],
  Contact: [
    { label: SUPPORT_EMAIL, href: `mailto:${SUPPORT_EMAIL}` },
    { label: SECURITY_EMAIL, href: `mailto:${SECURITY_EMAIL}` },
  ],
} as const;
