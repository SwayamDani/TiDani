// /auth/* in the control Worker (implementation plan P7.2): what server/src/routers/auth.py
// served, over the directory and AccountDO, answering as it answered. The gateway forwards
// these paths; for the ones that take an access token it has verified it and names the caller
// in X-Swarm-* headers it alone sets (X-Swarm-Epoch with them, for the routes that check it
// against AccountDO, as the server checked token_version on every request).
//
// Bodies are judged as FastAPI judges them: a missing or mistyped field is a 422 with
// pydantic's `{detail: [{loc, msg, type}]}`.

import { refreshTokenAccount } from "../account.ts";
import {
  type AccountRow, accountById, accountByIndex, emailIndex, indexAccount, type Jurisdiction, normalizeEmail,
} from "../directory.ts";
import { Refusal, restoreOnLogin } from "../lifecycle.ts";
import { log } from "../log.ts";
import { send } from "../mail.ts";
import { issueAccess } from "../tokens.ts";
import { betaAllows, betaRefusal } from "./beta.ts";
import { accountOf, current, detail, noteActivated, tokens, unprocessable } from "./common.ts";
import { asWebSession, clearedCookie, clearingCookie, cookieValue, fromWebsite, isWeb, REFRESH_COOKIE } from "./web-session.ts";

export const MAX_PASSWORD_LENGTH = 128;
const MIN_PASSWORD_LENGTH = 8;
const INVALID_CREDENTIALS = "Invalid credentials";
const OTP_GENERIC = { success: true, detail: "If that email is registered, a code has been sent." };
// What email-validator takes, near enough: one @, a dotted domain, no spaces, 254 at most.
const EMAIL = /^[^\s@"(),:;<>[\\\]]+@[^\s@"(),:;<>[\\\]]+\.[^\s@"(),:;<>[\\\].]+$/;

/** New accounts are made in the default jurisdiction until provisioning chooses one (G4). */
const NEW_ACCOUNT_JURISDICTION: Jurisdiction = "default";

type Body = Record<string, unknown>;

/** The routes served here, by method and path. */
const ROUTES: Readonly<Record<string, (request: Request, env: Env) => Promise<Response>>> = {
  "POST /auth/register": register,
  "POST /auth/login": login,
  "POST /auth/refresh": refresh,
  "POST /auth/sign-out": signOut,
  "POST /auth/request-otp": requestOtp,
  "POST /auth/set-password": setPassword,
};

export function isAccountRoute(method: string, path: string): boolean {
  return Object.hasOwn(ROUTES, `${method} ${path}`);
}

/** The routes that sign someone in: for the website, their refresh token goes in its cookie. */
const SIGN_INS: ReadonlySet<string> = new Set(["POST /auth/register", "POST /auth/login", "POST /auth/refresh", "POST /auth/set-password"]);

export async function handleAccount(request: Request, env: Env): Promise<Response> {
  const key = `${request.method} ${new URL(request.url).pathname}`;
  const route = ROUTES[key];
  if (route === undefined) return detail(404, "Not Found");
  let response: Response;
  try {
    response = await route(request, env);
  } catch (err) {
    if (!(err instanceof Refusal)) throw err;
    response = detail(err.status, err.detail);
  }
  // Signing out ends the website's cookie whatever the answer: even a stale token's.
  if (key === "POST /auth/sign-out") return clearingCookie(request, response);
  return SIGN_INS.has(key) ? asWebSession(request, response) : response;
}

// --- Bodies -----------------------------------------------------------------------------

async function jsonBody(request: Request): Promise<Body | Response> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(await request.text());
  } catch {
    return unprocessable(["body", 0], "JSON decode error", "json_invalid");
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return unprocessable(["body"], "Input should be a valid dictionary or object to extract fields from", "model_attributes_type");
  }
  return parsed as Body;
}

type Field = { readonly name: string; readonly kind: "string" | "email"; readonly min?: number; readonly max?: number };

/** The fields, as pydantic checks a model of `str`/`EmailStr` fields: the first refusal, or the values. */
function fields(body: Body, spec: readonly Field[]): Record<string, string> | Response {
  const out: Record<string, string> = {};
  for (const f of spec) {
    const v = body[f.name];
    if (v === undefined) return unprocessable(["body", f.name], "Field required", "missing");
    if (typeof v !== "string") return unprocessable(["body", f.name], "Input should be a valid string", "string_type");
    if (f.kind === "email" && (v.length > 254 || !EMAIL.test(v))) {
      return unprocessable(["body", f.name], "value is not a valid email address", "value_error");
    }
    if (f.min !== undefined && v.length < f.min) {
      return unprocessable(["body", f.name], `String should have at least ${String(f.min)} characters`, "string_too_short");
    }
    if (f.max !== undefined && v.length > f.max) {
      return unprocessable(["body", f.name], `String should have at most ${String(f.max)} characters`, "string_too_long");
    }
    out[f.name] = v;
  }
  return out;
}

async function parse(request: Request, spec: readonly Field[]): Promise<Record<string, string> | Response> {
  const body = await jsonBody(request);
  return body instanceof Response ? body : fields(body, spec);
}

// --- Helpers ----------------------------------------------------------------------------

// --- Email and password ------------------------------------------------------------------

async function register(request: Request, env: Env): Promise<Response> {
  const body = await parse(request, [
    { name: "email", kind: "email" }, { name: "password", kind: "string", min: MIN_PASSWORD_LENGTH, max: MAX_PASSWORD_LENGTH },
  ]);
  if (body instanceof Response) return body;
  const email = normalizeEmail(body["email"] ?? "");
  // The closed beta: refused before anything is looked up, created or hashed.
  if (!betaAllows(env, email)) return betaRefusal();
  const bidx = await emailIndex(env, email);
  if (await accountByIndex(env.DIRECTORY, bidx) !== null) {
    log("auth_register_taken", {});
    return detail(409, "Email already registered");
  }
  // The object first, then the index: a lost race leaves an object nothing names, never an
  // index row naming nothing.
  const row: AccountRow = { user_id: crypto.randomUUID(), jurisdiction: NEW_ACCOUNT_JURISDICTION, org_id: null, status: "active" };
  const stub = accountOf(env, row);
  await stub.create(row.user_id, { email, emailBidx: bidx, password: body["password"] ?? "", provider: "password" });
  if (!await indexAccount(env.DIRECTORY, { bidx, userId: row.user_id, jurisdiction: row.jurisdiction })) {
    await stub.purge(row.user_id);
    return detail(409, "Email already registered");
  }
  log("auth_registered", {});
  return tokens(env, row, email, 0);
}

async function login(request: Request, env: Env): Promise<Response> {
  const body = await parse(request, [{ name: "email", kind: "email" }, { name: "password", kind: "string", max: MAX_PASSWORD_LENGTH }]);
  if (body instanceof Response) return body;
  const email = normalizeEmail(body["email"] ?? "");
  // The closed beta: refused before the password is checked.
  if (!betaAllows(env, email)) return betaRefusal();
  const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
  if (row === null) return detail(401, INVALID_CREDENTIALS);
  const stub = accountOf(env, row);
  const checked = await stub.login(row.user_id, body["password"] ?? "");
  if (!checked.ok) {
    if (checked.reason === "throttled") {
      return Response.json({ detail: "Too many attempts — try again later" }, { status: 429, headers: { "Retry-After": "900" } });
    }
    return detail(401, INVALID_CREDENTIALS);
  }
  const profile = await stub.profile(row.user_id);
  if (profile === null) return detail(401, INVALID_CREDENTIALS);
  const restored = await restoreOnLogin(env, row, profile);
  log("auth_login", { method: "email" });
  return tokens(env, { ...row, status: "active" }, profile.email, checked.epoch, restored);
}

async function refresh(request: Request, env: Env): Promise<Response> {
  // The website's token is its cookie, spent only from the website's own pages.
  const cookie = isWeb(request) ? cookieValue(request, REFRESH_COOKIE) : null;
  if (cookie !== null && !fromWebsite(request, env)) return detail(403, "Not allowed from this origin");
  // The website never sends its token in the body: without the cookie it isn't signed in.
  if (cookie === null && isWeb(request)) return detail(401, "Not signed in");
  let token: string;
  if (cookie !== null) {
    token = cookie;
  } else {
    const body = await parse(request, [{ name: "refresh_token", kind: "string" }]);
    if (body instanceof Response) return body;
    token = body["refresh_token"] ?? "";
  }
  const refused = (): Response => {
    const r = detail(401, "Invalid refresh token");
    // A spent or revoked cookie is no use to keep.
    if (cookie !== null) r.headers.append("Set-Cookie", clearedCookie);
    return r;
  };
  const userId = refreshTokenAccount(token);
  const row = userId === null ? null : await accountById(env.DIRECTORY, userId);
  if (row === null) return refused();
  const stub = accountOf(env, row);
  const rotated = await stub.rotate(row.user_id, token);
  if (!rotated.ok) {
    log("auth_refresh_refused", { reason: rotated.reason });
    return refused();
  }
  const profile = await stub.profile(row.user_id);
  if (profile === null) return refused();
  // Someone no longer in the closed beta loses the session: no new access token, and the
  // website's cookie goes. (Access tokens already issued live out their ten minutes.)
  if (!betaAllows(env, profile.email)) {
    log("auth_refresh_refused", { reason: "beta_closed" });
    const r = betaRefusal();
    if (cookie !== null) r.headers.append("Set-Cookie", clearedCookie);
    return r;
  }
  const access = await issueAccess(env, { userId: row.user_id, email: profile.email, orgId: row.org_id, jurisdiction: row.jurisdiction, epoch: rotated.epoch });
  return Response.json({ token: access, subject: profile.email, role: "member", refresh_token: rotated.refreshToken, account_restored: false });
}

async function signOut(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  await accountOf(env, row).signOut(row.user_id);
  log("auth_signed_out", {});
  return new Response(null, { status: 204 });
}

// --- One-time codes ----------------------------------------------------------------------

async function requestOtp(request: Request, env: Env): Promise<Response> {
  const body = await parse(request, [{ name: "email", kind: "email" }]);
  if (body instanceof Response) return body;
  const email = normalizeEmail(body["email"] ?? "");
  // The same answer whether or not the email is registered, or in the closed beta: no enumeration.
  if (!betaAllows(env, email)) return Response.json(OTP_GENERIC);
  const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
  if (row === null) return Response.json(OTP_GENERIC);
  const otp = await accountOf(env, row).requestOtp(row.user_id);
  if (otp !== null) await send(env, { kind: "otp", to: email, otp });
  return Response.json(OTP_GENERIC);
}

const OTP_REFUSALS = {
  none: [400, "No OTP found"], used: [400, "OTP already used"], too_many: [429, "Too many attempts — request a new code"],
  expired: [400, "OTP expired"], invalid: [400, "Invalid OTP"],
} as const;

async function setPassword(request: Request, env: Env): Promise<Response> {
  const body = await parse(request, [
    { name: "email", kind: "email" }, { name: "otp", kind: "string" }, { name: "new_password", kind: "string", max: MAX_PASSWORD_LENGTH },
  ]);
  if (body instanceof Response) return body;
  const email = normalizeEmail(body["email"] ?? "");
  const otp = body["otp"] ?? "";
  const password = body["new_password"] ?? "";
  const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
  if (row === null) return detail(400, "No OTP found");
  const stub = accountOf(env, row);
  const check = await stub.checkOtp(row.user_id, otp);
  if (check !== "ok") {
    const [status, text] = OTP_REFUSALS[check];
    return detail(status, text);
  }
  // The closed beta, once the code has proven the email: nobody else learns who is listed.
  if (!betaAllows(env, email)) return betaRefusal();
  if (password.length < MIN_PASSWORD_LENGTH) return detail(422, "Password too short");
  const profile = await stub.profile(row.user_id);
  if (profile === null) return detail(400, "No OTP found");
  // An OTP proves the email as a sign-in does: restore first, so a refused restore (403)
  // never changes the password of an account the caller may not reopen.
  const restored = await restoreOnLogin(env, row, profile);
  const set = await stub.setPassword(row.user_id, password, otp);
  if (!set.ok) {
    const [status, text] = OTP_REFUSALS[set.otp];
    return detail(status, text);
  }
  log("auth_password_set", {});
  await noteActivated(env, row, profile.activated);
  return tokens(env, { ...row, status: "active" }, profile.email, set.epoch, restored);
}
