// Signing in, the account, and invitations (cloud/api/frontend.md, Signing in; auth.md).

import { z } from "zod";

import type { Http } from "./http";
import type { SignInTokens } from "./session";

/** A sign-in's answer (control's TokenResponse). */
export const TokenResponse = z.object({
  token: z.string().min(1),
  /** Absent for the website, whose refresh token is its HttpOnly cookie. */
  refresh_token: z.string().min(1).nullish(),
  subject: z.string(),
  account_restored: z.boolean().default(false),
});
export type TokenResponse = z.output<typeof TokenResponse>;

export interface SignedIn {
  /** No refresh token on the website: the cloud keeps it in the cookie. */
  readonly tokens: SignInTokens;
  /** Signing in cancelled this account's pending deletion: welcome them back. */
  readonly accountRestored: boolean;
}

const signedIn = (r: TokenResponse): SignedIn => ({
  tokens: { access: r.token, ...(typeof r.refresh_token === "string" ? { refresh: r.refresh_token } : {}) },
  accountRestored: r.account_restored,
});

export const WorkspaceRole = z.enum(["admin", "user"]);
export type WorkspaceRole = z.output<typeof WorkspaceRole>;

export const Me = z.object({
  email: z.string(),
  name: z.string().nullable().default(null),
  /** The workspace, or null before one exists (onboarding, billing). */
  orchestrator_id: z.string().nullable(),
  role: WorkspaceRole,
  clearance: z.string(),
  is_owner: z.boolean(),
});
export type Me = z.output<typeof Me>;

export const InviteInfo = z.object({ email: z.string(), orchestrator_name: z.string() });
export type InviteInfo = z.output<typeof InviteInfo>;

/** The answer to a desktop Google sign-in's poll: pending until it holds tokens or a refusal. */
export const OAuthStatus = z.object({
  token: z.string().nullable().default(null),
  refresh_token: z.string().nullable().default(null),
  account_restored: z.boolean().default(false),
  error: z.string().nullable().default(null),
});
export type OAuthStatus = z.output<typeof OAuthStatus>;

const Generic = z.object({ detail: z.string().optional() }).loose();

export function authApi(http: Http) {
  return {
    register: async (email: string, password: string) =>
      signedIn(await http.json({ method: "POST", path: "/auth/register", json: { email, password }, auth: false }, TokenResponse)),

    login: async (email: string, password: string) =>
      signedIn(await http.json({ method: "POST", path: "/auth/login", json: { email, password }, auth: false }, TokenResponse)),

    /** Trade a refresh token for new tokens; the one sent is spent. With none, the website's cookie is. */
    refresh: async (refreshToken?: string) =>
      signedIn(await http.json(
        { method: "POST", path: "/auth/refresh", ...(refreshToken === undefined ? {} : { json: { refresh_token: refreshToken } }), auth: false },
        TokenResponse,
      )),

    me: () => http.json({ method: "GET", path: "/auth/me" }, Me),

    /** Rename yourself; the name is trimmed and 1 to 80 characters. */
    updateName: (name: string) => http.json({ method: "PATCH", path: "/auth/me", json: { name } }, Me),

    /** Every token issued before now stops working, on every device. */
    signOutEverywhere: () => http.empty({ method: "POST", path: "/auth/sign-out" }),

    /** Scheduled; signing in again within the grace period cancels it. */
    deleteAccount: () => http.empty({ method: "DELETE", path: "/auth/account" }),

    /** Answers the same whether or not the email is registered. */
    requestCode: (email: string) =>
      http.json({ method: "POST", path: "/auth/request-otp", json: { email }, auth: false }, Generic).then(() => undefined),

    setPassword: async (email: string, code: string, newPassword: string) =>
      signedIn(await http.json({ method: "POST", path: "/auth/set-password", json: { email, otp: code, new_password: newPassword }, auth: false }, TokenResponse)),

    inviteInfo: (token: string) => http.json({ method: "GET", path: "/auth/invite-info", query: { token }, auth: false }, InviteInfo),

    acceptInvite: async (token: string, password: string) =>
      signedIn(await http.json({ method: "POST", path: "/auth/accept-invite", json: { token, password }, auth: false }, TokenResponse)),

    /** Answers the same whether or not there was a pending invite. */
    resendInvite: (email: string) =>
      http.json({ method: "POST", path: "/auth/resend-invite", json: { email }, auth: false }, Generic).then(() => undefined),

    /** Where to send the browser for Google sign-in. With a session (desktop), poll {@link oauthStatus} after. */
    googleUrl: (desktop?: { sessionId: string; verifierHash: string }) =>
      http.url("/auth/google", desktop === undefined ? {} : { session_id: desktop.sessionId, verifier_hash: desktop.verifierHash }),

    /** A desktop Google sign-in, once the browser is done with it. Rate limited: poll every couple of seconds. */
    oauthStatus: (sessionId: string, verifier: string) =>
      http.json({ method: "GET", path: "/auth/oauth/status", query: { session_id: sessionId, verifier }, auth: false }, OAuthStatus),
  };
}

/** A desktop Google sign-in's PKCE pair: 32 random bytes as hex, and that hex's SHA-256 as hex. */
export async function pkcePair(): Promise<{ verifier: string; verifierHash: string }> {
  const hex = (bytes: Uint8Array) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  const verifier = hex(crypto.getRandomValues(new Uint8Array(32)));
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier));
  return { verifier, verifierHash: hex(new Uint8Array(digest)) };
}
