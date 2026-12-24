// How a call failed, in one shape. The cloud's `detail` strings are safe to show
// (cloud/api/frontend.md, HTTP errors); nothing else from a response is shown.

/** A field the server named in a 422: where, and why. Never the value that was sent. */
export interface FieldProblem {
  readonly loc: readonly (string | number)[];
  readonly msg: string;
  readonly type: string;
}

export type ApiErrorKind =
  /** The server answered with a 4xx or 5xx. */
  | "http"
  /** The server could not be reached: offline, DNS, CORS, a dropped connection. */
  | "network"
  /** The server answered 2xx with a body this client does not understand. */
  | "contract";

export class ApiError extends Error {
  override name = "ApiError";

  constructor(
    readonly kind: ApiErrorKind,
    /** The HTTP status; 0 when there was no response. */
    readonly status: number,
    /** Text safe to show the person. */
    message: string,
    readonly fields: readonly FieldProblem[] = [],
    /** A 409's JSON body, kept so the caller can read what the conflict carries; undefined otherwise. */
    readonly body?: unknown,
    /** The cloud's machine code for this refusal, when it sends one (e.g. `beta_closed`). */
    readonly code?: string,
  ) {
    super(message);
  }

  /** The session has ended: sign in again. */
  get signedOut(): boolean {
    return this.kind === "http" && this.status === 401;
  }

  /** The closed beta refused this email (403 `beta_closed`): not a mistake to correct. */
  get betaClosed(): boolean {
    return this.kind === "http" && this.code === BETA_CLOSED_CODE;
  }

  /** Worth trying again later without changing anything. */
  get retryable(): boolean {
    return this.kind === "network" || this.status === 429 || this.status >= 500;
  }
}

const GENERIC = "Something went wrong. Try again.";
export const BETA_CLOSED_CODE = "beta_closed";
const OFFLINE = "Can't reach TiDani. Check your connection and try again.";

export function networkError(): ApiError {
  return new ApiError("network", 0, OFFLINE);
}

export function contractError(status: number): ApiError {
  return new ApiError("contract", status, GENERIC);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function fieldProblems(value: unknown): FieldProblem[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((item): FieldProblem[] => {
    if (!isRecord(item)) return [];
    const loc = Array.isArray(item["loc"]) ? item["loc"].filter((p): p is string | number => typeof p === "string" || typeof p === "number") : [];
    return [{ loc, msg: typeof item["msg"] === "string" ? item["msg"] : "", type: typeof item["type"] === "string" ? item["type"] : "" }];
  });
}

/** The error a non-2xx response stands for, from its body: `{detail}`, a 422's list, or a 429's `{error}`. */
export async function httpError(response: Response): Promise<ApiError> {
  let body: unknown = null;
  try {
    body = await response.json();
  } catch {
    // Not JSON (a proxy's error page): the status alone.
  }
  const status = response.status;
  if (status === 429) return new ApiError("http", status, "Too many attempts. Wait a moment and try again.");
  if (isRecord(body)) {
    const detail = body["detail"];
    const code = typeof body["code"] === "string" && body["code"] !== "" ? body["code"] : undefined;
    if (typeof detail === "string" && detail !== "") return new ApiError("http", status, detail, [], status === 409 ? body : undefined, code);
    const fields = fieldProblems(detail);
    if (fields.length > 0) return new ApiError("http", status, "Check the highlighted fields.", fields);
  }
  return new ApiError("http", status, status >= 500 ? "TiDani is having trouble right now. Try again shortly." : GENERIC);
}
