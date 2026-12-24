// The one place the client reaches the cloud over HTTP. Every call names the schema its
// answer must match, so a changed or broken response fails here, with a message safe to
// show, instead of somewhere in a screen.

import type { z } from "zod";

import { ApiError, contractError, httpError, networkError } from "./errors";

/** Where the access token comes from. The web holds it in memory; the desktop renderer asks Electron's main process. */
export interface Session {
  /** The token to send now, or null when signed out. */
  access(): Promise<string | null>;
  /**
   * `stale` was refused with a 401: a fresh token, or null when the session has ended.
   * Refresh tokens work once, so an implementation runs one refresh at a time.
   */
  renew(stale: string): Promise<string | null>;
}

export type Query = Readonly<Record<string, string | number | boolean | null | undefined>>;

export interface Call {
  readonly method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  readonly path: string;
  readonly query?: Query;
  readonly json?: unknown;
  readonly form?: FormData;
  /** Send the access token, and renew it once on a 401. On by default. */
  readonly auth?: boolean;
  /** Send cookies (the web's refresh cookie, from Phase 3). */
  readonly cookies?: boolean;
  readonly signal?: AbortSignal;
}

export interface HttpOptions {
  /** The API's origin, such as https://api-staging.example.com. */
  readonly baseUrl: string;
  /** Which client this is: the cloud sets the web's refresh token as a cookie only for "web". */
  readonly client: "web" | "desktop";
  readonly fetch?: typeof fetch;
  /**
   * A 2xx body did not match its schema. Gets the call and the paths of the fields that
   * failed, never their values: a body can hold someone's documents.
   */
  readonly onContractError?: (call: Pick<Call, "method" | "path">, fields: readonly string[]) => void;
}

/** A path segment from a value: a node's name or a person's email can hold anything. */
export function seg(value: string): string {
  return encodeURIComponent(value);
}

const signedOut = (): ApiError => new ApiError("http", 401, "Your session has ended. Sign in again.");

export class Http {
  readonly baseUrl: string;
  #session: Session | null = null;
  readonly #fetch: typeof fetch;

  constructor(private readonly options: HttpOptions) {
    this.baseUrl = options.baseUrl.replace(/\/+$/, "");
    this.#fetch = options.fetch ?? globalThis.fetch.bind(globalThis);
  }

  /** The session authenticated calls use. Set once the session exists, since refreshing needs this client. */
  useSession(session: Session): void {
    this.#session = session;
  }

  url(path: string, query?: Query): string {
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(query ?? {})) {
      if (value !== undefined && value !== null) params.set(key, String(value));
    }
    const search = params.toString();
    return `${this.baseUrl}${path}${search === "" ? "" : `?${search}`}`;
  }

  /** A call whose answer is checked against `schema`. */
  async json<S extends z.ZodType>(call: Call, schema: S): Promise<z.output<S>> {
    const response = await this.send(call);
    let body: unknown;
    try {
      body = await response.json();
    } catch {
      this.options.onContractError?.(call, ["(body is not JSON)"]);
      throw contractError(response.status);
    }
    const parsed = schema.safeParse(body);
    if (!parsed.success) {
      this.options.onContractError?.(call, parsed.error.issues.map((i) => i.path.join(".") || "(root)"));
      throw contractError(response.status);
    }
    return parsed.data;
  }

  /** A call whose answer carries nothing the client needs (204, or a body it ignores). */
  async empty(call: Call): Promise<void> {
    const response = await this.send(call);
    await response.body?.cancel();
  }

  /** The response to `call`, once it is 2xx. Throws {@link ApiError}. */
  async send(call: Call): Promise<Response> {
    const auth = call.auth ?? true;
    const token = auth ? await this.#session?.access() ?? null : null;
    if (auth && token === null) throw signedOut();
    let response = await this.#once(call, token);
    if (response.status === 401 && token !== null && this.#session !== null) {
      await response.body?.cancel();
      const fresh = await this.#session.renew(token);
      if (fresh === null) throw signedOut();
      response = await this.#once(call, fresh);
    }
    if (!response.ok) throw await httpError(response);
    return response;
  }

  async #once(call: Call, token: string | null): Promise<Response> {
    const headers = new Headers({ Accept: "application/json", "X-Swarm-Client": this.options.client });
    if (token !== null) headers.set("Authorization", `Bearer ${token}`);
    let body: BodyInit | undefined;
    if (call.form !== undefined) {
      body = call.form;
    } else if (call.json !== undefined) {
      headers.set("Content-Type", "application/json");
      body = JSON.stringify(call.json);
    }
    try {
      return await this.#fetch(this.url(call.path, call.query), {
        method: call.method,
        headers,
        ...(body === undefined ? {} : { body }),
        // The website's refresh cookie lives on /auth: those calls carry it, and set it.
        credentials: (call.cookies ?? (this.options.client === "web" && call.path.startsWith("/auth/"))) ? "include" : "omit",
        ...(call.signal === undefined ? {} : { signal: call.signal }),
      });
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") throw err;
      throw networkError();
    }
  }
}
