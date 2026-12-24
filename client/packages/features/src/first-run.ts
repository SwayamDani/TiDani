// What the first run after signing in has already shown a person, kept on this device per
// account: the computer setup (done by setting up, or skipped) and the tutorial (finished or
// skipped). Either way it is shown once; Settings and Knowledge still reach everything later.

import { readSetting, writeSetting } from "./ui-state";

type Part = "setup-skipped" | "tour-seen";

const key = (email: string, part: Part): string => `tidani.first-run.${part}.${email.toLowerCase()}`;

export const setupSkipped = (email: string): boolean => readSetting(key(email, "setup-skipped")) === "1";
export const skipSetup = (email: string): void => { writeSetting(key(email, "setup-skipped"), "1"); };

export const tourSeen = (email: string): boolean => readSetting(key(email, "tour-seen")) === "1";
export const markTourSeen = (email: string): void => { writeSetting(key(email, "tour-seen"), "1"); };
