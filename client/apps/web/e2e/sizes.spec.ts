// Every screen at every size (the plan's rule: phone to large monitor, and 200% zoom):
// nothing scrolls sideways, nothing to tap is under 44px, the navigation never covers the
// page, and axe finds nothing.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

const WIDTHS = [
  { width: 360, height: 780, name: "phone" },
  // A 1280px window at 200% zoom lays out like a 640px one.
  { width: 640, height: 400, name: "1280 at 200%" },
  { width: 768, height: 1024, name: "tablet" },
  { width: 1024, height: 768, name: "small laptop" },
  { width: 1440, height: 900, name: "laptop" },
  { width: 1920, height: 1080, name: "monitor" },
] as const;

const SIGNED_OUT = [
  ["/sign-in", "Sign in"],
  ["/sign-in?error=unavailable", "Sign in"],
  ["/sign-up", "Create an account"],
  ["/reset", "Reset your password"],
  ["/join/org-1?token=t", "Join Acme Health on TiDani"],
  ["/signed-in?app=desktop", "You're signed in"],
] as const;

/** Each signed-in screen, and something on it that says it has loaded. */
const SCREENS = [
  ["/ask", "Ask your first question"],
  ["/ask/c-1", "What changed in the Q3 plan?"],
  ["/knowledge/computers", "finance-laptop"],
  ["/knowledge/rules", "Choose who may read a file"],
  ["/knowledge/drive", "Connected"],
  ["/settings", "Appearance"],
  ["/workspace/people", "Marcus Webb"],
  ["/workspace/computers", "finance-laptop"],
  ["/workspace/activity", "Access rule changed on finance-laptop"],
  ["/workspace/analytics", "Questions asked"],
  ["/workspace/billing", "Change plan"],
] as const;

const ME = { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] };

const AT = "2026-11-02T09:12:00.000000Z";
const CONVERSATIONS = [
  { id: "c-1", title: "Q3 plan changes", preview: "What changed in the Q3 plan?", created_at: AT, updated_at: AT },
  { id: "c-2", title: "Denver launch timeline, and who is on the launch team for the October opening", preview: "When does Denver open?", created_at: AT, updated_at: AT },
];
const SOURCES = [
  { text: "", score: 0.03, source: "/Users/ana/Reports/q3-plan.pdf", node_id: "finance-laptop" },
  { text: "", score: 0.02, source: "/Users/ops/Projects/denver/a-rather-long-file-name-for-the-launch-notes.docx", node_id: "ops-desktop" },
];
const MESSAGES = [
  { id: "m1", conversation_id: "c-1", seq: 1, role: "user", content: "What changed in the Q3 plan?", metadata: { sources: [] }, created_at: AT },
  {
    id: "m2", conversation_id: "c-1", seq: 2, role: "assistant", created_at: AT, metadata: { sources: SOURCES },
    content: "## The Q3 revenue target went up 12%\n\nThe plan raises the revenue target by 12% [1] and moves the Denver launch to October [2].\n\n| Quarter | Target |\n|---|---|\n| Q2 | $4.1M |\n| Q3 | $4.6M |\n\nGrowth is $\\frac{4.6}{4.1} - 1 \\approx 12\\%$, from `targets[q3]`.",
  },
];

/** The API, as far as these screens reach it. */
async function stubApi(page: Page): Promise<void> {
  await page.route("**/api/**", (route) => {
    const path = new URL(route.request().url()).pathname.replace(/^\/api/, "");
    if (path === "/relay/history/conversations") return route.fulfill({ json: { conversations: CONVERSATIONS } });
    if (path === "/relay/history/messages") return route.fulfill({ json: { messages: MESSAGES } });
    if (path === "/relay/transcribe") {
      // What a real recording sends: a webm/opus file in the audio field.
      const body = route.request().postDataBuffer()?.toString("latin1") ?? "";
      const ok = /name="audio"; filename="question\.(webm|m4a|ogg)"/.test(body) && body.length > 1000;
      return route.fulfill(ok ? { json: { text: "what changed in the Q3 plan" } } : { status: 400, json: { detail: "Empty recording" } });
    }
    if (path === "/relay/nodes/finance-laptop/summary") {
      return route.fulfill({ json: { node_name: "finance-laptop", description: "Finance team reports and models", files: { ".pdf": 42, ".xlsx": 17, ".docx": 9 } } });
    }
    if (path === "/relay/nodes/finance-laptop/classifications") {
      const entries = [{ path: "/Users/ana/Reports/q3-plan.pdf", path_kind: "file", line_start: 0, line_end: 0, level: "C", updated_by: "owner@acme.example", updated_at: AT }];
      return route.fulfill({ json: { version: 3, applied: { version: 3, reported_at: 1_793_000_000_000, retag: null }, entries, unmatched: [] } });
    }
    if (path === "/connectors/gdrive/oauth/me") return route.fulfill({ json: { connected: true, google_email: "ana@acme.example", token_id: "t1" } });
    if (path === "/connectors/gdrive/oauth/synced") return route.fulfill({ json: [{ id: "f1", name: "Q3 budget.xlsx", mimeType: "application/vnd.ms-excel" }] });
    if (path === "/relay/workspace-users") {
      return route.fulfill({ json: [
        { email: "owner@acme.example", role: "admin", clearance: "ZZ", status: "active" },
        { email: "marcus@acme.example", name: "Marcus Webb", role: "admin", clearance: "M", status: "active" },
        { email: "ana@acme.example", role: "user", clearance: "C", status: "active" },
        { email: "lena@acme.example", role: "user", clearance: "A", status: "pending" },
      ] });
    }
    if (path === "/relay/workspace-users/pending-deletions") return route.fulfill({ json: [] });
    if (path === "/relay/teams/tree") {
      const members = [{ email: "ana@acme.example", role: "member", clearance: "C" }];
      const team = (id: string, name: string, parent: string | null, children: unknown[]) => ({ id, name, description: "", parent_team_id: parent, level: "C", members, collaborates_with: [], children });
      return route.fulfill({ json: [team("t1", "Finance", null, [team("t2", "Payroll", "t1", [])])] });
    }
    if (path === "/relay/teams") return route.fulfill({ json: [] });
    if (path === "/relay/logs") {
      return route.fulfill({ json: [{ id: 1, category: "security", action: "rule.change", detail: "Access rule changed on finance-laptop", actor: "marcus@acme.example", created_at: AT }] });
    }
    if (path === "/relay/metrics") {
      const per_user = { "ana@acme.example": { total: 12, successful: 11, failed: 1 } };
      return route.fulfill({ json: { total_queries: 12, successful: 11, failed: 1, avg_duration_ms: 6200, per_user, recent: [] } });
    }
    if (path === "/relay/metrics/breakdown") return route.fulfill({ json: { topics: [{ topic: "finance", count: 7 }], per_node: [{ node: "finance-laptop", queries: 12 }] } });
    if (path === "/relay/metrics/daily") {
      const days = Array.from({ length: 31 }, (_, i) => ({ day: `2026-10-${String(i + 1).padStart(2, "0")}`, total: 10 + (i % 7) * 6, successful: 9 + (i % 7) * 6, failed: i % 5 === 0 ? 2 : 0 }));
      return route.fulfill({ json: days });
    }
    if (path === "/relay/metrics/by-team") return route.fulfill({ json: [{ name: "Finance", queries: 12 }] });
    if (path === "/relay/routing") return route.fulfill({ json: { mode: "off", live: false, profiled: 1, sessions: 0, recall: null } });
    if (path === "/billing/status") {
      return route.fulfill({ json: { status: "active", plan: "growth", limits: { people: 25, computers: 15, per_person: 3, servers: 1 }, usage: { people: 4, computers: 3, servers: 1 } } });
    }
    if (path === "/relay/nodes") {
      return route.fulfill({ json: [
        { name: "finance-laptop", status: "online", scope: "company", min_clearance: "A", owned_by_caller: true, kind: "computer", owner: "owner@acme.example", node_id: "n1" },
        { name: "ops-desktop", status: "offline", scope: "company", min_clearance: "A", owned_by_caller: false, kind: "computer", owner: "marcus@acme.example", node_id: "n2" },
        { name: "office-server", status: "online", scope: "company", min_clearance: "A", owned_by_caller: false, kind: "server", owner: null, node_id: "n3" },
      ] });
    }
    if (path === "/relay/server-nodes/enroll-key") return route.fulfill({ json: { key: "tdk_9f2c41ab77d0e6c3", expires_at: new Date(Date.now() + 3_600_000).toISOString() } });
    if (path === "/auth/login") {
      return route.fulfill({ json: { token: "access", subject: ME.email, role: "member", account_restored: false } });
    }
    if (path === "/auth/invite-info") return route.fulfill({ json: { email: "lena@acme.example", orchestrator_name: "Acme Health" } });
    if (path === "/auth/me") return route.fulfill({ json: ME });
    return route.fulfill({ status: 404, json: { detail: "Not Found" } });
  });
}

/** The stub keeps no cookie, so each page load signs in through the form. */
async function signInTo(page: Page, path: string, ready = "Ask your first question"): Promise<void> {
  await page.goto(path);
  await page.getByLabel("Work email").fill(ME.email);
  await page.getByLabel("Password").fill("correct horse battery");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.waitForURL(`**${path}`);
  await page.getByText(ready).locator("visible=true").first().waitFor();
}

interface Layout {
  readonly sideways: number;
  readonly small: string[];
  readonly overlap: boolean;
}

/** What the page looks like to someone using it: visible things only. */
async function layout(page: Page): Promise<Layout> {
  return page.evaluate(() => {
    // At rest: a sticky bar over a scrolled page isn't covering it.
    window.scrollTo(0, 0);
    const visible = (el: Element) => {
      const b = el.getBoundingClientRect();
      const style = getComputedStyle(el);
      // Visually hidden (sr-only) things clip to nothing.
      return b.width > 2 && b.height > 2 && style.visibility !== "hidden" && style.clipPath !== "inset(50%)";
    };
    const small = [...document.querySelectorAll("a[href], button, input, select, textarea, [role=button], [role=tab]")]
      .filter(visible)
      // A link inside running text (an answer's citations) is exempt, as in WCAG 2.5.8.
      .filter((el) => !(el.tagName === "A" && getComputedStyle(el).display === "inline"))
      .filter((el) => {
        const b = el.getBoundingClientRect();
        return b.height < 44 || b.width < 44;
      })
      .map((el) => {
        const b = el.getBoundingClientRect();
        return `${el.tagName.toLowerCase()} "${(el.getAttribute("aria-label") ?? el.textContent).trim().slice(0, 30)}" ${String(Math.round(b.width))}x${String(Math.round(b.height))}`;
      });
    const main = document.querySelector("main")?.getBoundingClientRect();
    // The shell's navigation and top bar; a page's own header is part of the page.
    const nav = [...document.querySelectorAll("nav[aria-label=Main], header")].filter((el) => visible(el) && el.closest("main") === null).map((el) => el.getBoundingClientRect());
    const overlap = main === undefined ? false : nav.some((n) => n.left < main.right && main.left < n.right && n.top < main.bottom && main.top < n.bottom);
    return { sideways: document.documentElement.scrollWidth - window.innerWidth, small, overlap };
  });
}

for (const size of WIDTHS) {
  test.describe(`${size.name} (${String(size.width)}px)`, () => {
    test.use({ viewport: { width: size.width, height: size.height } });

    for (const [path, heading] of SIGNED_OUT) {
      test(`${path} fits and is accessible`, async ({ page }) => {
        await stubApi(page);
        await page.goto(path);
        await page.getByRole("heading", { name: heading }).waitFor();
        const got = await layout(page);
        expect(got.sideways, "scrolls sideways").toBeLessThanOrEqual(0);
        expect(got.small, "targets under 44px").toEqual([]);
        expect((await new AxeBuilder({ page }).analyze()).violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
      });
    }

    for (const [path, ready] of SCREENS) {
      test(`${path} fits and is accessible`, async ({ page }) => {
        await stubApi(page);
        await signInTo(page, path, ready);
        // With several computers nothing is chosen for you: pick one, as a person would.
        if (path === "/knowledge/rules") {
          await page.getByRole("button", { name: /finance-laptop/ }).click();
          await page.getByText("Rules on finance-laptop").locator("visible=true").first().waitFor();
        }
        const got = await layout(page);
        expect(got.sideways, "scrolls sideways").toBeLessThanOrEqual(0);
        expect(got.small, "targets under 44px").toEqual([]);
        expect(got.overlap, "navigation covers the page").toBe(false);
        expect((await new AxeBuilder({ page }).analyze()).violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
      });
    }
  });
}

test.describe("narrow menu", () => {
  test.use({ viewport: { width: 360, height: 780 } });

  test("opens, moves, and closes by itself", async ({ page }) => {
    await stubApi(page);
    await signInTo(page, "/ask");
    await page.getByRole("button", { name: "Menu" }).click();
    const sheet = page.getByRole("dialog", { name: "Menu" });
    await expect(sheet).toBeVisible();
    expect((await new AxeBuilder({ page }).include('[role="dialog"]').analyze()).violations.map((v) => v.id)).toEqual([]);
    await sheet.getByRole("link", { name: "Workspace" }).click();
    await page.waitForURL("**/workspace/people");
    await expect(sheet).toBeHidden();
    await expect(page.getByRole("banner")).toContainText("Workspace");
  });

  test("Escape closes it and gives focus back to the button", async ({ page }) => {
    await stubApi(page);
    await signInTo(page, "/ask");
    const button = page.getByRole("button", { name: "Menu" });
    await button.click();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog", { name: "Menu" })).toBeHidden();
    await expect(button).toBeFocused();
  });
});

test("the skip link is the first stop, and lands on the page", async ({ page }) => {
  await stubApi(page);
  await signInTo(page, "/ask");
  await page.keyboard.press("Tab");
  const skip = page.getByRole("link", { name: "Skip to content" });
  await expect(skip).toBeFocused();
  const box = await skip.boundingBox();
  expect(box?.height ?? 0).toBeGreaterThanOrEqual(44);
  await page.keyboard.press("Enter");
  await expect(page.locator("main")).toBeFocused();
});

test("runs under the website's own security headers, with nothing refused", async ({ page }) => {
  // dist/_headers as the website's Worker serves it: its first block applies to every path.
  const block = readFileSync(fileURLToPath(new URL("../dist/_headers", import.meta.url)), "utf8").split("\n\n")[0] ?? "";
  const headers = Object.fromEntries(block.split("\n").slice(1).map((line) => {
    const at = line.indexOf(":");
    return [line.slice(0, at).trim(), line.slice(at + 1).trim()];
  }));
  expect(headers["Content-Security-Policy"]).toContain("frame-ancestors 'none'");
  await page.route((url) => url.port === "4173" && !url.pathname.startsWith("/api/"), async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, headers: { ...response.headers(), ...headers } });
  });
  const refused: string[] = [];
  page.on("console", (m) => { if (/Content Security Policy|Refused to/.test(m.text())) refused.push(m.text()); });
  await stubApi(page);
  await signInTo(page, "/workspace/people", "Marcus Webb");
  await page.getByRole("link", { name: "Computers" }).click();
  await page.getByRole("heading", { name: "Computers" }).waitFor();
  // An answer with maths: KaTeX's fonts load from the site itself.
  await page.goto("/ask/c-1");
  await page.getByLabel("Work email").fill(ME.email);
  await page.getByLabel("Password").fill("correct horse battery");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.locator(".katex").first().waitFor();
  await page.waitForLoadState("networkidle");
  expect(refused).toEqual([]);
});

for (const width of [390, 1920]) {
  test(`asks a question and streams its answer at ${String(width)}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await stubApi(page);
    await page.routeWebSocket(/\/relay\/ws$/, (ws) => {
      ws.onMessage((message) => {
        const frame = JSON.parse(String(message)) as { prompt?: string };
        if (frame.prompt === undefined) return;
        ws.send(JSON.stringify({ type: "thinking_step", content: "Searching: Q3 plan" }));
        setTimeout(() => {
          ws.send(JSON.stringify({ type: "token", content: "The Q3 target went up 12% [1]" }));
          ws.send(JSON.stringify({ type: "token", content: " and Denver moved to October [2]." }));
          ws.send(JSON.stringify({ type: "done", sources: SOURCES, nodes_queried: ["finance-laptop", "ops-desktop"], conversation_id: "c-1" }));
        }, 300);
      });
    });
    await signInTo(page, "/ask");
    await page.getByRole("textbox", { name: "Your question" }).fill("What changed in the Q3 plan?");
    await page.keyboard.press("Enter");
    await page.getByText("Searching: Q3 plan").waitFor();
    await page.waitForURL("**/ask/c-1");
    await page.getByText("2 computers answered").waitFor();
    await expect(page.getByRole("link", { name: "Source 2" }).first()).toBeVisible();
    const got = await layout(page);
    expect(got.sideways, "scrolls sideways").toBeLessThanOrEqual(0);
    expect(got.small, "targets under 44px").toEqual([]);
    expect((await new AxeBuilder({ page }).analyze()).violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
  });
}

const built = (name: string) => readFileSync(fileURLToPath(new URL(`../dist/${name}`, import.meta.url)), "utf8");

test("tells crawlers, scanners and browsers what they ask for by name", async ({ request }) => {
  // The test build is a production one: only the screens anyone can open may be indexed.
  expect(built("robots.txt")).toBe("User-agent: *\nAllow: /sign-in\nAllow: /sign-up\nDisallow: /\n");
  expect(built("_headers")).not.toContain("X-Robots-Tag");
  const security = built(".well-known/security.txt");
  expect(security).toMatch(/^Contact: mailto:\S+@tidani\.tech$/m);
  const expires = Date.parse(/^Expires: (.+)$/m.exec(security)?.[1] ?? "");
  expect(expires - Date.now()).toBeGreaterThan(300 * 24 * 60 * 60 * 1000);
  expect(expires - Date.now()).toBeLessThan(365 * 24 * 60 * 60 * 1000);
  const manifest = JSON.parse(built("manifest.webmanifest")) as { icons: { src: string }[] };
  for (const icon of manifest.icons) expect((await request.get(icon.src)).ok()).toBe(true);
});

test("a missing file is a 404, and any other address is the app", async () => {
  const { default: worker } = await import("../worker/index");
  const asked: string[] = [];
  const env = { ASSETS: { fetch: (r: Request | URL) => { asked.push(new URL(r instanceof URL ? r : r.url).pathname); return Promise.resolve(new Response("app")); } } };
  for (const path of ["/sitemap.xml", "/.well-known/nothing", "/wp-login.php", "/assets/gone.js"]) {
    const response = await worker.fetch(new Request(`https://app.example.com${path}`), env);
    expect(response.status, path).toBe(404);
  }
  const screen = await worker.fetch(new Request("https://app.example.com/workspace/people"), env);
  expect(await screen.text()).toBe("app");
  expect(asked).toEqual(["/"]);
});

test.describe("voice", () => {
  // The browser's fake microphone (playwright.config.ts), allowed.
  test.use({ permissions: ["microphone"] });

  test("records with the browser's own recorder and puts the text in the box", async ({ page }) => {
    await stubApi(page);
    await signInTo(page, "/ask");
    await page.getByRole("button", { name: "Record a question" }).click();
    await page.getByRole("status").filter({ hasText: "Recording" }).waitFor();
    await page.waitForTimeout(1500);
    await page.getByRole("button", { name: "Stop recording" }).click();
    await expect(page.getByRole("textbox", { name: "Your question" })).toHaveValue("what changed in the Q3 plan");
    await expect(page.getByRole("button", { name: "Record a question" })).toBeEnabled();
  });
});
