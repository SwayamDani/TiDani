// The app's own pages, at app://tidani/ (plan section 6: not file://, which every local file
// shares as one origin). An address with a file extension is that file or a 404; any other
// address is a screen, so it gets index.html and the router takes it from there.

import { net, protocol } from "electron";
import { extname, join, normalize, sep } from "node:path";
import { pathToFileURL } from "node:url";

export const SCHEME = "app";
export const HOST = "tidani";
export const ORIGIN = `${SCHEME}://${HOST}`;

/** Whether `url` is one of the app's own pages. Not `URL.origin`, which is "null" for a custom scheme. */
export function isOurPage(url: string): boolean {
  try {
    const parsed = new URL(url);
    return parsed.protocol === `${SCHEME}:` && parsed.host === HOST;
  } catch {
    return false;
  }
}

/** Before the app is ready: app:// behaves like https (its own origin, fetch, storage). */
export function registerScheme(): void {
  protocol.registerSchemesAsPrivileged([
    { scheme: SCHEME, privileges: { standard: true, secure: true, supportFetchAPI: true, codeCache: true } },
  ]);
}

/** What the pages may load and reach: themselves and the API, nothing else. */
export function contentSecurityPolicy(apiUrl: string): string {
  const api = new URL(apiUrl).origin;
  return [
    "default-src 'self'",
    "script-src 'self'",
    "style-src 'self'",
    "img-src 'self' data: blob:",
    "font-src 'self'",
    "media-src 'self' blob:",
    `connect-src 'self' ${api} ${api.replace(/^http/, "ws")}`,
    "object-src 'none'",
    "base-uri 'none'",
    "form-action 'self'",
    "frame-ancestors 'none'",
  ].join("; ");
}

/** The file under `root` that `pathname` names, or null when it would be outside it. */
export function fileFor(root: string, pathname: string): string | null {
  let decoded: string;
  try {
    decoded = decodeURIComponent(pathname);
  } catch {
    return null;
  }
  const path = normalize(join(root, decoded));
  return path === root || path.startsWith(root.endsWith(sep) ? root : root + sep) ? path : null;
}

export function servePages(root: string, apiUrl: string): void {
  const headers = {
    "Content-Security-Policy": contentSecurityPolicy(apiUrl),
    "X-Content-Type-Options": "nosniff",
    "Cross-Origin-Opener-Policy": "same-origin",
  };
  protocol.handle(SCHEME, async (request) => {
    const url = new URL(request.url);
    if (url.host !== HOST) return new Response("Not found", { status: 404 });
    const isFile = extname(url.pathname) !== "";
    const file = fileFor(root, isFile ? url.pathname : "/index.html");
    if (file === null) return new Response("Not found", { status: 404 });
    const answer = await net.fetch(pathToFileURL(file).toString()).catch(() => null);
    if (answer === null || !answer.ok) return new Response("Not found", { status: 404 });
    const out = new Headers(answer.headers);
    for (const [k, v] of Object.entries(headers)) out.set(k, v);
    return new Response(answer.body, { status: 200, headers: out });
  });
}
