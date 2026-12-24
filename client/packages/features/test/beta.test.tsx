// The closed beta: the cloud's 403 `beta_closed`, or Google's ?error=beta_closed, shown as a
// notice with the way back to the website, never as a mistake in the form.

import type { Platform } from "@tidani/platform";
import { webSession } from "@tidani/api";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory } from "@tanstack/react-router";

import { App, createAppRouter, createClient } from "../src";
import { expectAccessible } from "./setup";

const API = "https://api.example";
const MESSAGE = "TiDani is still in beta and is not taking any new signups right now.";
const beta = () => Response.json({ detail: MESSAGE, code: "beta_closed" }, { status: 403 });

function serve() {
  const fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const path = new URL(new Request(input, init).url).pathname;
    if (path === "/auth/refresh") return Promise.resolve(Response.json({ detail: [{ loc: ["body"], msg: "Field required", type: "missing" }] }, { status: 422 }));
    if (path === "/auth/login" || path === "/auth/register" || path === "/auth/accept-invite") return Promise.resolve(beta());
    if (path === "/auth/invite-info") return Promise.resolve(Response.json({ email: "x@other.example", orchestrator_name: "Acme Health" }));
    return Promise.resolve(Response.json({ detail: "Not Found" }, { status: 404 }));
  });
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

async function start(path: string) {
  serve();
  const platform: Platform = { kind: "web", apiUrl: API, session: webSession({ baseUrl: API }), node: null, linkHosts: [], openExternal: () => undefined };
  const client = createClient(platform);
  const router = createAppRouter(client, createMemoryHistory({ initialEntries: [path] }));
  await act(async () => {
    render(<App client={client} router={router} />);
    await router.load();
  });
  return router;
}

async function expectNotice() {
  const notice = await screen.findByRole("status");
  expect(notice).toHaveTextContent(MESSAGE);
  expect(screen.getByRole("link", { name: "Back to the website" })).toHaveAttribute("href", "https://example.com");
  expect(screen.queryByRole("alert")).toBeNull();
}

afterEach(() => {
  vi.unstubAllGlobals();
  sessionStorage.clear();
});

describe("the closed beta", () => {
  it("explains a Google sign-in refused for the beta", async () => {
    await start("/sign-in?error=beta_closed");
    await expectNotice();
    await expectAccessible();
  });

  it("explains a refused email sign-in", async () => {
    await start("/sign-in");
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText("Work email"), "x@other.example");
    await user.type(screen.getByLabelText("Password"), "correct horse");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await expectNotice();
  });

  it("explains a refused sign-up", async () => {
    await start("/sign-up");
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText("Work email"), "x@other.example");
    await user.type(screen.getByLabelText("Create a password"), "correct horse");
    await user.click(screen.getByRole("button", { name: "Create account" }));
    await expectNotice();
  });

  it("explains a refused invite", async () => {
    await start("/join/org-1?token=good");
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText("Create a password"), "correct horse");
    await user.click(screen.getByRole("button", { name: "Join workspace" }));
    await expectNotice();
  });

  it("explains a desktop Google sign-in refused for the beta, in the browser", async () => {
    const router = await start("/signed-in?app=desktop&error=beta_closed");
    await waitFor(() => { expect(router.state.location.pathname).toBe("/signed-in"); });
    expect(await screen.findByRole("heading", { name: "TiDani is in beta" })).toBeInTheDocument();
    await expectNotice();
  });
});
