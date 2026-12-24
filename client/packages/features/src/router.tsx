// Every screen has its own address, the same on the web and in the desktop app. The
// signed-in routes pick up a kept session first (the website's cookie) and load the account;
// an account with no workspace goes to /welcome; Workspace is for admins.

import { ApiError } from "@tidani/api";
import type { ReactNode } from "react";
import { createRootRouteWithContext, createRoute, createRouter, Outlet, redirect, type RouterHistory } from "@tanstack/react-router";

import { isAdmin, meQuery } from "./account";
import { ChatPage } from "./ask/chat";
import { AskLayout } from "./ask/layout";
import type { Client } from "./client";
import { ComputerProvider } from "./computer/context";
import { SetupPage } from "./computer/setup";
import { ComputersPage } from "./knowledge/computers";
import { DrivePage } from "./knowledge/drive";
import { KnowledgeLayout } from "./knowledge/layout";
import { RulesPage } from "./knowledge/rules";
import { ThisComputerPage } from "./knowledge/this-computer";
import { JoinPage } from "./pages/join";
import { NotFoundPage } from "./pages/placeholder";
import { ResetPage } from "./pages/reset";
import { SettingsPage } from "./pages/settings";
import { SignInPage } from "./pages/sign-in";
import { SignUpPage } from "./pages/sign-up";
import { SignedInPage } from "./pages/signed-in";
import { TourPage } from "./pages/tour";
import { WelcomePage } from "./pages/welcome";
import { AppShell } from "./shell/app-shell";
import { ActivityPage } from "./workspace/activity";
import { AnalyticsPage } from "./workspace/analytics";
import { BillingPage } from "./workspace/billing";
import { ComputersAdminPage } from "./workspace/computers";
import { PeoplePage } from "./workspace/people";
import { WorkspaceLayout } from "./shell/workspace-layout";

declare module "@tanstack/react-router" {
  interface StaticDataRouteOption {
    /** The page's name: the top bar on narrow screens, and the document title. */
    title?: string;
  }
}

export interface RouterContext {
  readonly client: Client;
}

/** Where to go after signing in: a path on this site only, never another origin. */
export function safeNext(next: unknown): string | undefined {
  if (typeof next !== "string" || !next.startsWith("/") || next.startsWith("//") || next.startsWith("/\\")) return undefined;
  return next;
}

const root = createRootRouteWithContext<RouterContext>()({
  component: Outlet,
  notFoundComponent: NotFoundPage,
});

const text = (value: unknown): string | undefined => (typeof value === "string" && value !== "" ? value : undefined);
const nextOnly = (search: Record<string, unknown>): { next?: string } => {
  const next = safeNext(search["next"]);
  return next === undefined ? {} : { next };
};

const signIn = createRoute({
  getParentRoute: () => root,
  path: "/sign-in",
  staticData: { title: "Sign in" },
  validateSearch: (search: Record<string, unknown>): { next?: string; error?: string } => {
    const error = text(search["error"]);
    return { ...nextOnly(search), ...(error === undefined ? {} : { error }) };
  },
  component: SignInPage,
});

const signUp = createRoute({
  getParentRoute: () => root,
  path: "/sign-up",
  staticData: { title: "Create an account" },
  validateSearch: nextOnly,
  component: SignUpPage,
});

const reset = createRoute({
  getParentRoute: () => root,
  path: "/reset",
  staticData: { title: "Reset your password" },
  validateSearch: (search: Record<string, unknown>): { email?: string } => {
    const email = text(search["email"]);
    return email === undefined ? {} : { email };
  },
  component: ResetPage,
});

/** The invite link's address (control's accounts/people.ts): /join/{org}?token=… */
const join = createRoute({
  getParentRoute: () => root,
  path: "/join/$workspace",
  staticData: { title: "Join a workspace" },
  validateSearch: (search: Record<string, unknown>): { token?: string } => {
    const token = text(search["token"]);
    return token === undefined ? {} : { token };
  },
  component: JoinPage,
});

/** Where Google's sign-in comes back to. */
const googleReturn = createRoute({
  getParentRoute: () => root,
  path: "/signed-in",
  staticData: { title: "Signing in" },
  validateSearch: (search: Record<string, unknown>): { app?: "desktop"; error?: string; restored?: string } => {
    const error = text(search["error"]);
    const restored = text(search["restored"]);
    return {
      ...(search["app"] === "desktop" ? { app: "desktop" as const } : {}),
      ...(error === undefined ? {} : { error }),
      ...(restored === undefined ? {} : { restored }),
    };
  },
  component: SignedInPage,
});

/** Signed in, workspace or not: the session picked up, the account loaded. */
const session = createRoute({
  getParentRoute: () => root,
  id: "session",
  beforeLoad: async ({ context, location }) => {
    const toSignIn = () => redirect({ to: "/sign-in", search: { next: location.href } });
    const { platform } = context.client;
    // A reload: the website's cookie (or the desktop's keychain) may still hold a session.
    if ((await platform.session.access()) === null && !(await platform.session.restore().catch(() => false))) throw toSignIn();
    try {
      const me = await context.client.queries.query(meQuery(context.client.api));
      return { me };
    } catch (err) {
      if (err instanceof ApiError && err.signedOut) throw toSignIn();
      throw err;
    }
  },
  // Both the shell and the setup page read this computer's state from it.
  component: () => (
    <ComputerProvider>
      <Outlet />
    </ComputerProvider>
  ),
});

const welcome = createRoute({
  getParentRoute: () => session,
  path: "/welcome",
  staticData: { title: "Welcome" },
  beforeLoad: ({ context }) => {
    if (context.me.orchestrator_id !== null) throw redirect({ to: "/ask" });
  },
  component: WelcomePage,
});

const signedIn = createRoute({
  getParentRoute: () => session,
  id: "workspace-member",
  beforeLoad: ({ context }) => {
    if (context.me.orchestrator_id === null) throw redirect({ to: "/welcome" });
  },
  component: AppShell,
});

/** Standalone, not inside the shell: the first computer's setup is a full page of its own. */
const setUpComputer = createRoute({
  getParentRoute: () => session,
  path: "/set-up-computer",
  staticData: { title: "Set up this computer" },
  beforeLoad: ({ context }) => {
    if (context.me.orchestrator_id === null) throw redirect({ to: "/welcome" });
  },
  component: SetupPage,
});

/** Standalone too: the tutorial after the first setup, shown once. */
const tour = createRoute({
  getParentRoute: () => session,
  path: "/tour",
  staticData: { title: "Tutorial" },
  beforeLoad: ({ context }) => {
    if (context.me.orchestrator_id === null) throw redirect({ to: "/welcome" });
  },
  component: TourPage,
});

const home = createRoute({
  getParentRoute: () => signedIn,
  path: "/",
  beforeLoad: () => {
    throw redirect({ to: "/ask" });
  },
});

const ask = createRoute({
  getParentRoute: () => signedIn,
  path: "/ask",
  staticData: { title: "Ask" },
  component: AskLayout,
});

const newQuestion = createRoute({
  getParentRoute: () => ask,
  path: "/",
  component: () => <ChatPage />,
});

const conversation = createRoute({
  getParentRoute: () => ask,
  path: "$conversationId",
  component: function Conversation() {
    const { conversationId } = conversation.useParams();
    // Keyed, so moving to another conversation starts its page afresh.
    return <ChatPage key={conversationId} conversationId={conversationId} />;
  },
});

const knowledge = createRoute({
  getParentRoute: () => signedIn,
  path: "/knowledge",
  staticData: { title: "Knowledge" },
  component: KnowledgeLayout,
});

const knowledgeHome = createRoute({
  getParentRoute: () => knowledge,
  path: "/",
  beforeLoad: () => {
    throw redirect({ to: "/knowledge/computers" });
  },
});

const knowledgeTab = <P extends string>(path: P, component: () => ReactNode) =>
  createRoute({ getParentRoute: () => knowledge, path, staticData: { title: "Knowledge" }, component });

const settings = createRoute({
  getParentRoute: () => signedIn,
  path: "/settings",
  staticData: { title: "Settings" },
  component: SettingsPage,
});

const workspace = createRoute({
  getParentRoute: () => signedIn,
  path: "/workspace",
  staticData: { title: "Workspace" },
  beforeLoad: ({ context }) => {
    if (!isAdmin(context.me)) throw redirect({ to: "/ask" });
  },
  component: WorkspaceLayout,
});

const workspaceHome = createRoute({
  getParentRoute: () => workspace,
  path: "/",
  beforeLoad: () => {
    throw redirect({ to: "/workspace/people" });
  },
});

const workspaceTab = <P extends string>(path: P, component: () => ReactNode) =>
  createRoute({ getParentRoute: () => workspace, path, staticData: { title: "Workspace" }, component });

const routes = root.addChildren([
  signIn,
  signUp,
  reset,
  join,
  googleReturn,
  session.addChildren([welcome, setUpComputer, tour, signedIn.addChildren([
    home,
    ask.addChildren([newQuestion, conversation]),
    knowledge.addChildren([
      knowledgeHome,
      knowledgeTab("computers", ComputersPage),
      knowledgeTab("rules", RulesPage),
      knowledgeTab("drive", DrivePage),
      knowledgeTab("this-computer", ThisComputerPage),
    ]),
    settings,
    workspace.addChildren([
      workspaceHome,
      workspaceTab("people", PeoplePage),
      workspaceTab("computers", ComputersAdminPage),
      workspaceTab("activity", ActivityPage),
      workspaceTab("analytics", AnalyticsPage),
      workspaceTab("billing", BillingPage),
    ]),
  ])]),
]);

/** The app's router; `history` is the browser's unless given (the desktop's own, or a test's). */
export function createAppRouter(client: Client, history?: RouterHistory) {
  return createRouter({
    routeTree: routes,
    context: { client },
    ...(history === undefined ? {} : { history }),
    defaultPreload: "intent",
    scrollRestoration: true,
  });
}

export type AppRouter = ReturnType<typeof createAppRouter>;

declare module "@tanstack/react-router" {
  interface Register {
    router: AppRouter;
  }
}
