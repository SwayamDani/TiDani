// Errors to Sentry, from anywhere a Worker runs. Not the SDK: it wraps Durable Objects in a
// Proxy, which `#private` fields refuse, and collects requests and breadcrumbs that could hold
// a person's content. This posts an envelope itself, and what goes is an allowlist: an error's
// type, its stack frames, and tags the caller names. Never its message, which can quote a
// prompt, a document or a model's reply. With no DSN nothing is sent.

export interface Target {
  readonly dsn: string;
  readonly environment: string;
  /** Which Worker this is. */
  readonly worker: string;
}

/** Ids and codes only, as in the logs. */
export type Tags = Readonly<Record<string, string | number | boolean>>;

interface Frame {
  readonly function: string;
  readonly filename: string;
  readonly lineno: number;
  readonly colno: number;
}

const STACK_LINE = /^\s*at (?:(.+?) \()?(.+?):(\d+):(\d+)\)?$/;

/** Sentry wants the oldest call first. The stack's first line is the message, so it is never read. */
export function frames(stack: string | undefined): Frame[] {
  const out: Frame[] = [];
  for (const line of (stack ?? "").split("\n").slice(1)) {
    const m = STACK_LINE.exec(line);
    if (m !== null) out.push({ function: m[1] ?? "?", filename: m[2] ?? "?", lineno: Number(m[3]), colno: Number(m[4]) });
  }
  return out.reverse();
}

function endpoint(dsn: string): { url: string; key: string } | null {
  try {
    const url = new URL(dsn);
    const project = url.pathname.replace(/^\/+/, "");
    if (url.username === "" || project === "") return null;
    return { url: `${url.protocol}//${url.host}/api/${project}/envelope/`, key: url.username };
  } catch {
    return null;
  }
}

async function send(target: Target, event: Record<string, unknown>, fetcher: typeof fetch): Promise<void> {
  const to = endpoint(target.dsn);
  if (to === null) return;
  const id = crypto.randomUUID().replace(/-/g, "");
  const body = {
    event_id: id, timestamp: Date.now() / 1000, platform: "javascript", environment: target.environment,
    server_name: target.worker, ...event,
  };
  const envelope = [JSON.stringify({ event_id: id }), JSON.stringify({ type: "event" }), JSON.stringify(body)].join("\n");
  try {
    await fetcher(to.url, {
      method: "POST",
      headers: { "Content-Type": "application/x-sentry-envelope", "X-Sentry-Auth": `Sentry sentry_version=7, sentry_key=${to.key}` },
      body: envelope,
    });
  } catch {
    // Reporting an error must never become one.
  }
}

/** An exception: its type and where, never what it said. */
export function report(target: Target, err: unknown, tags: Tags = {}, fetcher: typeof fetch = fetch): Promise<void> {
  const type = err instanceof Error ? err.name : typeof err;
  const stack = err instanceof Error ? err.stack : undefined;
  return send(target, { level: "error", tags, exception: { values: [{ type, value: "(not sent)", stacktrace: { frames: frames(stack) } }] } }, fetcher);
}

/** Something that must be looked at, by a name of ours. */
export function alert(target: Target, name: string, tags: Tags = {}, fetcher: typeof fetch = fetch): Promise<void> {
  return send(target, { level: "error", message: { formatted: name }, tags }, fetcher);
}

interface Reporting {
  readonly SENTRY_DSN?: string;
  readonly SENTRY_ENVIRONMENT?: string;
}

export const targetOf = (env: Reporting, worker: string): Target =>
  ({ dsn: env.SENTRY_DSN ?? "", environment: env.SENTRY_ENVIRONMENT ?? "local", worker });

type Entry = (first: unknown, env: Reporting, ctx?: { waitUntil(promise: Promise<unknown>): void }) => unknown;

/** A Worker's entry with whatever escapes it reported, and rethrown. */
export function guarded<H extends object>(worker: string, handler: H): H {
  const wrapped = { ...handler } as Record<string, unknown>;
  for (const name of ["fetch", "queue", "scheduled"]) {
    const entry = (handler as Record<string, unknown>)[name] as Entry | undefined;
    if (entry === undefined) continue;
    const guardedEntry: Entry = async (first, env, ctx) => {
      try {
        return await entry.call(handler, first, env, ctx);
      } catch (err) {
        // A test calls a handler with no context.
        ctx?.waitUntil(report(targetOf(env, worker), err));
        throw err;
      }
    };
    wrapped[name] = guardedEntry;
  }
  return wrapped as H;
}
