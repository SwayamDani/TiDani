import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory } from "@tanstack/react-router";

import { App, createAppRouter, createClient, safeNext } from "../src";
import { expectAccessible } from "./setup";

const API = "https://api.example";

const ME = {
  admin: { email: "owner@acme.example", name: "Priya Nair", orchestrator_id: "org-1", role: "admin", clearance: "ZZ", is_owner: true, memberships: [] },
  member: { email: "low@acme.example", name: null, orchestrator_id: "org-1", role: "user", clearance: "A", is_owner: false, memberships: [] },
  newcomer: { email: "new@acme.example", name: null, orchestrator_id: null, role: "user", clearance: "A", is_owner: false, memberships: [] },
};

/** The cloud, as far as these screens reach it. `cookie`: the browser holds a refresh cookie. */
function serve(who: keyof typeof ME, cookie: boolean) {
  const state = { cookie, signedOut: false };
  const tokens = () => Response.json({ token: "access", subject: ME[who].email, role: "member", account_restored: false });
  const fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const path = new URL(request.url).pathname;
    if (path === "/auth/login") {
      state.cookie = true;
      return Promise.resolve(tokens());
    }
    if (path === "/auth/refresh") {
      return Promise.resolve(state.cookie ? tokens() : Response.json({ detail: [{ loc: ["body"], msg: "Field required", type: "missing" }] }, { status: 422 }));
    }
    if (path === "/auth/sign-out") {
      state.cookie = false;
      state.signedOut = true;
      return Promise.resolve(new Response(null, { status: 204 }));
    }
    if (path === "/auth/request-otp") return Promise.resolve(Response.json({ success: true, detail: "If that email is registered, a code has been sent." }));
    if (path === "/auth/set-password") {
      const body = request.json() as Promise<{ otp: string }>;
      return body.then((b) => (b.otp === "123456" ? (state.cookie = true, tokens()) : Response.json({ detail: "Invalid OTP" }, { status: 400 })));
    }
    if (path === "/auth/invite-info") {
      return Promise.resolve(new URL(request.url).searchParams.get("token") === "good"
        ? Response.json({ email: "lena@acme.example", orchestrator_name: "Acme Health" })
        : Response.json({ detail: "This invite is no longer valid" }, { status: 404 }));
    }
    if (path === "/auth/accept-invite") {
      state.cookie = true;
      return Promise.resolve(tokens());
    }
    if (path === "/auth/me") {
      return Promise.resolve(request.headers.get("Authorization") === "Bearer access" && !state.signedOut ? Response.json(ME[who]) : Response.json({ detail: "expired" }, { status: 401 }));
    }
    return Promise.resolve(Response.json({ detail: "Not Found" }, { status: 404 }));
  });
  vi.stubGlobal("fetch", fetch);
  return { fetch, state };
}

/** The website as it starts: nothing in memory, perhaps a cookie from before. */
async function start(path: string, who: keyof typeof ME = "admin", cookie = true) {
  const cloud = serve(who, cookie);
  const platform: Platform = {
    kind: "web",
    apiUrl: API,
    session: webSession({ baseUrl: API }),
    node: null,
    linkHosts: [],
    openExternal: () => undefined,
  };
  const client = createClient(platform);
  const router = createAppRouter(client, createMemoryHistory({ initialEntries: [path] }));
  await act(async () => {
    render(<App client={client} router={router} />);
    await router.load();
  });
  return { router, platform, cloud };
}

afterEach(() => {
  vi.unstubAllGlobals();
  sessionStorage.clear();
});

describe("the app", () => {
  it("sends someone signed out to sign-in, and back where they were after", async () => {
    const { router, platform } = await start("/workspace/computers", "admin", false);
    await waitFor(() => { expect(router.state.location.pathname).toBe("/sign-in"); });
    expect(router.state.location.search).toEqual({ next: "/workspace/computers" });
    await expectAccessible();

    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    expect(screen.getByText("Enter your email.")).toBeInTheDocument();
    await user.type(screen.getByLabelText("Work email"), "owner@acme.example");
    await user.type(screen.getByLabelText("Password"), "correct horse");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/workspace/computers"); });
    expect(await platform.session.access()).toBe("access");
  });

  it("stays signed in across a reload, from the cookie alone", async () => {
    const { router, cloud } = await start("/knowledge");
    await waitFor(() => { expect(router.state.location.pathname).toBe("/knowledge/computers"); });
    const refresh = cloud.fetch.mock.calls.map(([input, init]) => new Request(input, init)).find((r) => r.url.endsWith("/auth/refresh"));
    expect(refresh?.credentials).toBe("include");
  });

  it("explains a refused Google sign-in", async () => {
    await start("/sign-in?error=deleted_by_admin", "admin", false);
    expect(await screen.findByRole("alert")).toHaveTextContent("A workspace admin deleted this account. Ask them to restore it.");
  });

  it("sends an account with no workspace to Welcome, and signs out from there", async () => {
    const { router, platform } = await start("/ask", "newcomer");
    await waitFor(() => { expect(router.state.location.pathname).toBe("/welcome"); });
    expect(screen.getByRole("heading", { name: "Set up your workspace" })).toBeInTheDocument();
    await userEvent.setup().click(screen.getByRole("button", { name: "Sign out" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/sign-in"); });
    expect(await platform.session.access()).toBeNull();
  });

  it("shows an admin every place, with the current one marked", async () => {
    const { router } = await start("/ask");
    expect(router.state.location.pathname).toBe("/ask");
    // The rail and the sidebar are one navigation; the narrow menu's sheet exists only while open.
    const navs = await screen.findAllByRole("navigation", { name: "Main" });
    expect(navs.length).toBe(1);
    for (const nav of navs) {
      expect(nav).toHaveTextContent("Workspace");
      expect(nav.querySelector('[aria-current="page"]')).toHaveTextContent("Ask");
    }
    expect(screen.getByRole("link", { name: "Skip to content" })).toHaveAttribute("href", "#main");
    await expectAccessible();
  });

  it("keeps a member out of Workspace", async () => {
    const { router } = await start("/workspace/people", "member");
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });
    for (const nav of await screen.findAllByRole("navigation", { name: "Main" })) expect(nav).not.toHaveTextContent("Workspace");
  });

  it("gives each Workspace tab its own address", async () => {
    const { router } = await start("/workspace");
    await waitFor(() => { expect(router.state.location.pathname).toBe("/workspace/people"); });
    const tabs = screen.getByRole("navigation", { name: "Workspace" });
    expect(tabs.querySelector('[aria-current="page"]')).toHaveTextContent("People");
    await userEvent.setup().click(screen.getByRole("link", { name: "Billing" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/workspace/billing"); });
  });

  it("says plainly when there's nothing at an address", async () => {
    await start("/no-such-page");
    expect(await screen.findByText("There's nothing here")).toBeInTheDocument();
  });
});

describe("the signed-out pages", () => {
  it("resets a password with the emailed code, saying the cloud's words when the code is wrong", async () => {
    const { router } = await start("/reset?email=owner@acme.example", "admin", false);
    const user = userEvent.setup();
    expect(screen.getByLabelText("Work email")).toHaveValue("owner@acme.example");
    await user.click(screen.getByRole("button", { name: "Send a code" }));
    expect(await screen.findByText("If owner@acme.example has an account, a 6-digit code is on its way.")).toBeInTheDocument();
    await user.type(screen.getByLabelText("Code from the email"), "000000");
    await user.type(screen.getByLabelText("New password"), "short");
    await user.click(screen.getByRole("button", { name: "Set password and sign in" }));
    expect(screen.getByText("Use at least 8 characters.")).toBeInTheDocument();
    await user.type(screen.getByLabelText("New password"), " but longer");
    await user.click(screen.getByRole("button", { name: "Set password and sign in" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Invalid OTP");
    await user.clear(screen.getByLabelText("Code from the email"));
    await user.type(screen.getByLabelText("Code from the email"), "123456");
    await user.click(screen.getByRole("button", { name: "Set password and sign in" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });
    await expectAccessible();
  });

  it("accepts an invite into its workspace, and says plainly when one is gone", async () => {
    const { router } = await start("/join/org-1?token=good", "member", false);
    expect(await screen.findByRole("heading", { name: "Join Acme Health on TiDani" })).toBeInTheDocument();
    expect(screen.getByText("You were invited as lena@acme.example.")).toBeInTheDocument();
    await expectAccessible();
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Create a password"), "correct horse");
    await user.click(screen.getByRole("button", { name: "Join workspace" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });

    vi.unstubAllGlobals();
    document.body.innerHTML = "";
    await start("/join/org-1?token=spent", "member", false);
    expect(await screen.findByRole("heading", { name: "This invite can't be used" })).toBeInTheDocument();
  });

  it("tells a desktop sign-in to go back to the app", async () => {
    await start("/signed-in?app=desktop", "admin", false);
    expect(screen.getByRole("heading", { name: "You're signed in" })).toBeInTheDocument();
    expect(screen.getByText("Go back to the TiDani app to carry on. You can close this tab.")).toBeInTheDocument();
  });
});

describe("safeNext", () => {
  it("allows a path on this site and nothing else", () => {
    expect(safeNext("/ask/123?x=1")).toBe("/ask/123?x=1");
    for (const bad of ["https://evil.example", "//evil.example", "/\\evil.example", "ask", 42, undefined]) expect(safeNext(bad)).toBeUndefined();
  });
});
