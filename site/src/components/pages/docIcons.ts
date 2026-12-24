import type { ComponentProps } from "astro/types";
import type Icon from "./Icon.astro";
export type IconName = ComponentProps<typeof Icon>["name"];
/** One icon per doc, by id. */
export const DOC_ICONS: Record<string, IconName> = {
  "install-and-sign-in": "download",
  "share-a-folder": "folder",
  "ask-your-first-question": "chat",
  "invite-your-team": "users",
  "access-levels": "key",
  "access-rules": "rules",
  "activity-and-analytics": "chart",
  "answers-and-sources": "file",
  "billing-and-plans": "card",
  "computer-is-off": "power",
  "computers": "laptop",
  "google-drive": "cloud",
  "how-we-handle-data": "shield",
  "people-and-teams": "users",
  "report-a-security-issue": "bug",
  "stop-sharing-a-folder": "stop",
  "voice-questions": "mic",
};
export const docIcon = (id: string): IconName => DOC_ICONS[id] ?? "book";
