// What the website's static assets don't answer themselves (wrangler.jsonc). Browsers opening a
// screen's address already get index.html from the assets; this answers everything else that
// matched no file. A missing file (anything with an extension, or under /.well-known/) is a real
// 404, so crawlers and scanners asking for robots.txt or security.txt aren't handed the app's
// page, and any other path, a screen asked for without a browser's navigation headers, is the app.

interface Env {
  ASSETS: { fetch(request: Request | URL): Promise<Response> };
}

const FILE = /(^\/\.well-known\/)|(\.[a-z0-9]+$)/i;

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (FILE.test(url.pathname)) {
      return new Response("Not found\n", {
        status: 404,
        headers: { "Content-Type": "text/plain; charset=utf-8", "X-Content-Type-Options": "nosniff", "Cache-Control": "no-cache" },
      });
    }
    return env.ASSETS.fetch(new URL("/", url));
  },
};
