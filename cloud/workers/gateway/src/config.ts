// The gateway's settings, from wrangler vars (and one secret), parsed once per isolate.

export type TurnstileMode = "off" | "shadow" | "enforce";

export interface Config {
  /** Exact origins allowed to make credentialed cross-origin calls (the server's CORS_ORIGINS). */
  readonly corsOrigins: ReadonlySet<string>;
  /** `iss` on every access token (control's AUTH_ISSUER). */
  readonly issuer: string;
  readonly turnstile: TurnstileMode;
  readonly turnstileSecret: string | undefined;
}

const TURNSTILE_MODES: readonly TurnstileMode[] = ["off", "shadow", "enforce"];

export function configFrom(env: Env): Config {
  const turnstile = env.TURNSTILE_MODE as TurnstileMode;
  if (!TURNSTILE_MODES.includes(turnstile)) throw new Error(`TURNSTILE_MODE must be one of ${TURNSTILE_MODES.join(", ")}`);
  const turnstileSecret = env.TURNSTILE_SECRET === "" ? undefined : env.TURNSTILE_SECRET;
  if (turnstile !== "off" && turnstileSecret === undefined) throw new Error("TURNSTILE_SECRET is required unless TURNSTILE_MODE is off");
  return {
    corsOrigins: new Set(env.CORS_ORIGINS.split(",").map((o) => o.trim()).filter((o) => o !== "")),
    issuer: env.AUTH_ISSUER,
    turnstile,
    turnstileSecret,
  };
}
