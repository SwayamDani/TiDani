// Plans, features and comparison rows. Prices and limits are per workspace.
export const TAX_AND_BILLING = "[TAX AND BILLING TERMS]";

export const SIGN_UP_URL = "https://app.example.com/sign-up";
export const ENTERPRISE_URL = "mailto:support@example.com?subject=TiDani%20Enterprise";

export interface Plan {
  id: "starter" | "growth" | "enterprise";
  name: string;
  blurb: string;
  price: string;
  priceNote: string;
  /** One line shown on the home page pricing teaser. */
  teaser: string;
  features: string[];
  cta: { label: string; href: string };
  highlight?: boolean;
}

export const PLANS: Plan[] = [
  {
    id: "starter",
    name: "Starter",
    blurb: "For a small team getting started.",
    price: "$20",
    priceNote: "per workspace, per month",
    teaser: "5 people · 3 computers",
    features: ["Up to 5 people", "Up to 3 computers in all", "1 computer per person", "Ask by typing or voice", "Answers with sources", "Google Drive connection"],
    cta: { label: "Start with Starter", href: SIGN_UP_URL },
  },
  {
    id: "growth",
    name: "Growth",
    blurb: "For teams that share knowledge across departments.",
    price: "$50",
    priceNote: "per workspace, per month",
    teaser: "25 people · 15 computers",
    features: [
      "Up to 25 people",
      "Up to 15 computers in all",
      "Up to 3 computers per person",
      "1 always-on server",
      "Teams and shared computers",
      "Access levels for files",
      "Activity and usage insight",
    ],
    cta: { label: "Start with Growth", href: SIGN_UP_URL },
    highlight: true,
  },
  {
    id: "enterprise",
    name: "Enterprise",
    blurb: "For larger organisations with extra needs.",
    price: "Contact us",
    priceNote: "",
    teaser: "Custom limits and onboarding",
    features: ["Custom people and computer limits", "Everything in Growth", "Custom limits and onboarding"],
    cta: { label: "Contact us", href: ENTERPRISE_URL },
  },
];

/** Values per plan in the order Starter, Growth, Enterprise. true = Yes, false = not included. */
export const COMPARISON: { label: string; values: [string | boolean, string | boolean, string | boolean] }[] = [
  { label: "People", values: ["5", "25", "Custom"] },
  { label: "Computers sharing files", values: ["3", "15", "Custom"] },
  { label: "Computers per person", values: ["1", "3", "Custom"] },
  { label: "Always-on server for the workspace", values: ["None", "1", "Custom"] },
  { label: "Answers with sources, voice questions", values: [true, true, true] },
  { label: "Teams and sharing between teams", values: [false, true, true] },
  { label: "Access levels for people and files", values: [false, true, true] },
  { label: "Google Drive connection", values: [true, true, true] },
  { label: "Usage insight for admins", values: [false, true, true] },
  { label: "Custom limits and onboarding", values: [false, false, true] },
];

export const PRICING_NOTE = `Prices are in US dollars per workspace per month and shown before tax. TiDani is in beta: creating a workspace needs no payment yet. ${TAX_AND_BILLING}`;
