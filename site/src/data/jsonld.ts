import { SITE_NAME, SITE_URL, SUPPORT_EMAIL, TAGLINE } from "./site";

export const organizationLd = {
  "@context": "https://schema.org",
  "@type": "Organization",
  name: SITE_NAME,
  url: SITE_URL,
  logo: `${SITE_URL}/icon-512.png`,
  email: SUPPORT_EMAIL,
  slogan: TAGLINE,
};

export const softwareLd = {
  "@context": "https://schema.org",
  "@type": "SoftwareApplication",
  name: SITE_NAME,
  applicationCategory: "BusinessApplication",
  operatingSystem: "Windows, macOS, Linux, Web",
  description: "Ask questions about your team's documents and get answers with sources. Files stay on your own computers.",
  url: SITE_URL,
};
