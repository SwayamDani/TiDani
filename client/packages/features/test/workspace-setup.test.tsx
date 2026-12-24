// First-time workspace setup (Welcome), against a stubbed cloud.

import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory } from "@tanstack/react-router";

import { App, createAppRouter, createClient } from "../src";
import { suggestName } from "../src/pages/welcome";
import { expectAccessible } from "./setup";

const NEWCOMER = { email: "priya@acme-health.example", name: null, orchestrator_id: null, role: "user", clearance: "A", is_owner: false, memberships: [] };
const OWNER = { ...NEWCOMER, orchestrator_id: "org-1", role: "admin", is_owner: true };

async function start(confirm: () => Response) {
  const calls: { path: string; body: unknown }[] = [];
  let made = false;
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const path = new URL(request.url).pathname;
    const body: unknown = request.method === "GET" ? null : await request.json().catch(() => null);
    calls.push({ path, body });
    if (path === "/auth/refresh") return Response.json({ token: "access", subject: "x", role: "member", account_restored: false });
    if (path === "/auth/me") return Response.json(made ? OWNER : NEWCOMER);
    if (path === "/billing/subscribe") return Response.json({ subscription_id: "sub-1", token: "t1" });
    if (path === "/billing/confirm") {
      const r = confirm();
      made = r.ok;
      return r;
    }
    return Response.json({ detail: "Not Found" }, { status: 404 });
  }));
  const platform: Platform = { kind: "web", apiUrl: "https://api.example", session: webSession({ baseUrl: "https://api.example" }), node: null, linkHosts: [], openExternal: vi.fn() };
  await platform.session.restore();
  const client = createClient(platform);
  client.queries.setDefaultOptions({ queries: { retry: false } });
  const router = createAppRouter(client, createMemoryHistory({ initialEntries: ["/welcome"] }));
  render(<App client={client} router={router} />);
  return { calls, router, user: userEvent.setup() };
}

afterEach(() => { vi.unstubAllGlobals(); });

describe("suggestName", () => {
  it("uses a company domain and skips personal mail", () => {
    expect(suggestName("priya@acme-health.example")).toBe("Acme Health");
    expect(suggestName("ana@gmail.com")).toBe("");
  });
});

describe("workspace setup", () => {
  it("walks name, plan, payment, then opens the new workspace", async () => {
    const { calls, router, user } = await start(() => Response.json({ token: "t2", plan: "starter" }));
    const name = await screen.findByRole("textbox", { name: /Workspace name/ });
    expect(name).toHaveValue("Acme Health");
    await expectAccessible();
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await user.click(screen.getByRole("radio", { name: /Starter/ }));
    await user.click(screen.getByRole("button", { name: "Continue to payment" }));
    await user.click(screen.getByRole("button", { name: "Create my workspace" }));
    expect(await screen.findByRole("heading", { name: "Your workspace is ready" })).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/billing/subscribe")?.body).toEqual({ plan: "starter" });
    expect(calls.find((c) => c.path === "/billing/confirm")?.body).toEqual({ subscription_id: "sub-1", company_name: "Acme Health" });
    await user.click(screen.getByRole("button", { name: "Go to Ask" }));
    await vi.waitFor(() => { expect(router.state.location.pathname).toBe("/ask"); });
  });

  it("asks for a name, and says when the workspace is still being created", async () => {
    const { user } = await start(() => Response.json({ detail: "The workspace is still being created; try again in a moment." }, { status: 503 }));
    const name = await screen.findByRole("textbox", { name: /Workspace name/ });
    await user.clear(name);
    await user.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByText("Give your workspace a name.")).toBeInTheDocument();
    await user.type(screen.getByRole("textbox", { name: /Workspace name/ }), "Acme");
    await user.click(screen.getByRole("button", { name: "Continue" }));
    await user.click(screen.getByRole("button", { name: "Continue to payment" }));
    await user.click(screen.getByRole("button", { name: "Create my workspace" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("still being created");
  });

  it("keeps the invite guidance", async () => {
    const { user } = await start(() => Response.json({}));
    await user.click(await screen.findByRole("button", { name: "I have an invite link" }));
    expect(screen.getByText(/Open the link from your invite/)).toBeInTheDocument();
  });
});
