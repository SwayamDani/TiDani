import { webSession } from "@tidani/api";
import type { Platform } from "@tidani/platform";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory } from "@tanstack/react-router";
import { afterEach, describe, expect, it, vi } from "vitest";

import { App } from "../src/app";
import { createClient } from "../src/client";
import { createAppRouter } from "../src/router";
import { expectAccessible } from "./setup";

const API = "https://api.test";
const ME = { email: "ana@acme.example", name: "Ana Reyes", orchestrator_id: "org-1", role: "user", clearance: "A", is_owner: false, memberships: [] };

type Reply = (call: { method: string; path: string; body: unknown }) => Response | undefined;

async function start(reply: Reply = () => undefined) {
  const calls: { method: string; path: string; body: unknown }[] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const path = new URL(request.url).pathname;
    const body: unknown = request.method === "GET" ? null : await request.json().catch(() => null);
    const call = { method: request.method, path, body };
    calls.push(call);
    const custom = reply(call);
    if (custom !== undefined) return custom;
    if (path === "/auth/refresh") return Response.json({ token: "access", subject: ME.email, account_restored: false });
    if (path === "/auth/me") return Response.json(ME);
    if (path === "/auth/request-otp") return Response.json({ detail: "ok" });
    if (path === "/auth/sign-out" || path === "/auth/account") return new Response(null, { status: 204 });
    return Response.json({ detail: "Not Found" }, { status: 404 });
  }));
  const platform: Platform = { kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: () => undefined };
  const client = createClient(platform);
  const router = createAppRouter(client, createMemoryHistory({ initialEntries: ["/settings"] }));
  await act(async () => {
    render(<App client={client} router={router} />);
    await router.load();
  });
  return { calls, router, user: userEvent.setup() };
}

afterEach(() => {
  vi.unstubAllGlobals();
  sessionStorage.clear();
  localStorage.clear();
  document.documentElement.removeAttribute("data-theme");
});

describe("Settings", () => {
  it("shows the account and is accessible", async () => {
    await start();
    expect((await screen.findAllByText("ana@acme.example")).length).toBeGreaterThan(0);
    expect(screen.getAllByText("Ana Reyes").length).toBeGreaterThan(0);
    expect(screen.getByRole("heading", { name: "Appearance" })).toBeInTheDocument();
    await expectAccessible();
  });

  it("changes the theme, remembers it, and goes back to the device's", async () => {
    const { user } = await start();
    await user.click(await screen.findByRole("radio", { name: "Dark" }));
    expect(document.documentElement).toHaveAttribute("data-theme", "dark");
    expect(localStorage.getItem("tidani.theme")).toBe("dark");
    await user.click(screen.getByRole("radio", { name: "Match my device" }));
    expect(document.documentElement).not.toHaveAttribute("data-theme");
    expect(localStorage.getItem("tidani.theme")).toBeNull();
  });

  it("saves a new name and shows it everywhere", async () => {
    let name = "Ana Reyes";
    const { calls, user } = await start((c) => {
      if (c.path === "/auth/me" && c.method === "PATCH") { name = (c.body as { name: string }).name; return Response.json({ ...ME, name }); }
      if (c.path === "/auth/me") return Response.json({ ...ME, name });
      return undefined;
    });
    const field = await screen.findByLabelText("Your name");
    expect(screen.getByText("ana@acme.example", { selector: "span.break-all" })).toBeInTheDocument();
    await user.clear(field);
    await user.type(field, "  Ana R  ");
    await user.click(screen.getByRole("button", { name: "Save name" }));
    expect(await screen.findByText("Name saved.")).toBeInTheDocument();
    expect(calls.find((c) => c.method === "PATCH")?.body).toEqual({ name: "Ana R" });
    expect((await screen.findAllByText("Ana R")).length).toBeGreaterThan(0);
  });

  it("asks for a name, and shows the cloud's refusal in words", async () => {
    const { calls, user } = await start((c) =>
      c.method === "PATCH" ? Response.json({ detail: [{ loc: ["body", "name"], msg: "String should have at most 80 characters", type: "x" }] }, { status: 422 }) : undefined);
    const field = await screen.findByLabelText("Your name");
    await user.clear(field);
    await user.click(screen.getByRole("button", { name: "Save name" }));
    expect(await screen.findByText("Enter the name people should see.")).toBeInTheDocument();
    expect(calls.some((c) => c.method === "PATCH")).toBe(false);
    await user.type(field, "x");
    await user.click(screen.getByRole("button", { name: "Save name" }));
    expect(await screen.findByText("String should have at most 80 characters")).toBeInTheDocument();
  });

  it("changes the password with an emailed code", async () => {
    const { calls, user } = await start((c) =>
      c.path === "/auth/set-password" ? Response.json({ token: "new", subject: ME.email, account_restored: false }) : undefined,
    );
    await user.click(await screen.findByRole("button", { name: "Send me a code" }));
    expect(calls.find((c) => c.path === "/auth/request-otp")?.body).toEqual({ email: ME.email });
    await user.type(await screen.findByLabelText("Code from the email"), "123456");
    await user.type(screen.getByLabelText("New password"), "a long new password");
    await user.click(screen.getByRole("button", { name: "Change password" }));
    expect(await screen.findByText("Your password was changed.")).toBeInTheDocument();
    expect(calls.find((c) => c.path === "/auth/set-password")?.body).toEqual({ email: ME.email, otp: "123456", new_password: "a long new password" });
  });

  it("shows the cloud's refusal of a wrong code", async () => {
    const { user } = await start((c) => (c.path === "/auth/set-password" ? Response.json({ detail: "Invalid OTP" }, { status: 400 }) : undefined));
    await user.click(await screen.findByRole("button", { name: "Send me a code" }));
    await user.type(await screen.findByLabelText("Code from the email"), "000000");
    await user.type(screen.getByLabelText("New password"), "a long new password");
    await user.click(screen.getByRole("button", { name: "Change password" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Invalid OTP");
  });

  it("signs out everywhere", async () => {
    const { calls, router, user } = await start();
    await user.click(await screen.findByRole("button", { name: "Sign out everywhere" }));
    await waitFor(() => { expect(router.state.location.pathname).toBe("/sign-in"); });
    expect(calls.some((c) => c.path === "/auth/sign-out")).toBe(true);
  });

  it("asks before deleting, and shows why the cloud refused", async () => {
    const { calls, user } = await start((c) =>
      c.path === "/auth/account" ? Response.json({ detail: "Hand the workspace over first." }, { status: 403 }) : undefined,
    );
    await user.click(await screen.findByRole("button", { name: "Delete account…" }));
    expect(calls.some((c) => c.path === "/auth/account")).toBe(false);
    await user.click(await screen.findByRole("button", { name: "Yes, delete my account" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Hand the workspace over first.");
  });
});
