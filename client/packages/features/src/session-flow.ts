// What a sign-in carries across a redirect to Google and back, and what follows any sign-in.
// sessionStorage holds only where to go next and a "welcome back" flag: never a token.

import type { SignedIn } from "@tidani/api";

import type { Client } from "./client";

const NEXT = "tidani.next";
const RESTORED = "tidani.restored";

function read(key: string): string | null {
  try {
    return sessionStorage.getItem(key);
  } catch {
    return null;
  }
}

function write(key: string, value: string | null): void {
  try {
    if (value === null) sessionStorage.removeItem(key);
    else sessionStorage.setItem(key, value);
  } catch {
    // Storage off: the person lands on Ask, without the notice.
  }
}

/** Off to Google's sign-in, coming back to `next`. */
export function startGoogle(client: Client, next: string | undefined): void {
  write(NEXT, next ?? null);
  window.location.assign(client.api.auth.googleUrl());
}

/** Where a sign-in that went through Google wanted to go, once. */
export function takeNext(): string | undefined {
  const next = read(NEXT);
  write(NEXT, null);
  return next ?? undefined;
}

export function noteRestored(restored: boolean): void {
  write(RESTORED, restored ? "1" : null);
}

export function wasRestored(): boolean {
  return read(RESTORED) === "1";
}

export function dismissRestored(): void {
  write(RESTORED, null);
}

/** After any sign-in: hold the token, forget what was loaded for anyone before. */
export async function adopt(client: Client, signedIn: SignedIn): Promise<void> {
  await client.platform.session.signIn(signedIn.tokens);
  noteRestored(signedIn.accountRestored);
  client.queries.removeQueries();
}

/** The closed beta's answer (frontend.md, Signing in): code `beta_closed`. */
export const BETA_CLOSED = "TiDani is still in beta and is not taking any new signups right now.";
export const BETA_CLOSED_CODE = "beta_closed";

/** Google's refusals, as the cloud names them (frontend.md, Signing in). */
export const GOOGLE_ERRORS: Readonly<Record<string, string>> = {
  cancelled: "The Google sign-in was cancelled or took too long. Try again.",
  unavailable: "Google couldn't be reached. Try again in a moment.",
  account_gone: "This account was deleted and can no longer be restored.",
  deleted_by_admin: "A workspace admin deleted this account. Ask them to restore it.",
  workspace_deleted: "This workspace was deleted. Only its owner can restore it, by signing in.",
  no_verified_email: "Google didn't confirm an email address for this account.",
  conflict: "That email is being set up already. Try signing in again.",
  beta_closed: BETA_CLOSED,
  failed: "Something went wrong signing in. Try again.",
};

export const googleError = (code: string | undefined): string | undefined =>
  code === undefined ? undefined : GOOGLE_ERRORS[code] ?? GOOGLE_ERRORS["failed"];
