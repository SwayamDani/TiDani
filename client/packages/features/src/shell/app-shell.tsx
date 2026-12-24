// The frame around every signed-in screen, by the width there is (the canvas's Screen sizes):
//   narrow (< 768px): a floating glass top bar with the menu, the page's name and a "+" for a new
//   conversation; the menu is a sheet holding everything the sidebar does;
//   medium and wide: ONE floating glass sidebar: the logo with a "+" beside it, the pages, then the
//   person's conversations (scrolling on their own), then the account. A button folds it into a
//   rail of icons (names in tooltips; no conversations) and back. It starts as the full sidebar
//   from 1280px and as the rail below that; what the person chooses is kept on this device.
// The desktop window resizes through the same.

import { Avatar, Button, Dialog, DialogTrigger, IconButton, Logo, Mark, SheetContent, Status, buttonStyles, cn } from "@tidani/ui";
import { Link, Outlet, useMatches, useNavigate } from "@tanstack/react-router";
import { FolderClosed, Menu, MessageSquare, PanelLeftClose, PanelLeftOpen, Plus, SlidersHorizontal, Users, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";

import { isAdmin, useMe } from "../account";
import { ReadingNotice, useThisComputer } from "../computer/context";
import { ConversationList } from "../ask/conversations";
import { setupSkipped, tourSeen } from "../first-run";
import { dismissRestored, wasRestored } from "../session-flow";
import { readSetting, useMediaQuery, useStoredChoice, writeSetting } from "../ui-state";
import { SignOutButton } from "./sign-out";

interface Place {
  readonly to: "/ask" | "/knowledge" | "/workspace" | "/settings";
  readonly label: string;
  readonly icon: LucideIcon;
}

const PLACES: readonly Place[] = [
  { to: "/ask", label: "Ask", icon: MessageSquare },
  { to: "/knowledge", label: "Knowledge", icon: FolderClosed },
  { to: "/workspace", label: "Workspace", icon: Users },
  { to: "/settings", label: "Settings", icon: SlidersHorizontal },
];

function usePlaces(): readonly Place[] {
  const me = useMe();
  return isAdmin(me) ? PLACES : PLACES.filter((p) => p.to !== "/workspace");
}

/** The deepest matched route's title. */
function usePageTitle(): string {
  const matches = useMatches();
  for (let i = matches.length - 1; i >= 0; i--) {
    const title = matches[i]?.staticData.title;
    if (title !== undefined) return title;
  }
  return "TiDani";
}

const linkBase = "no-underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent";

function SidebarLink({ place, onNavigate }: { place: Place; onNavigate?: () => void }) {
  const Icon = place.icon;
  return (
    <Link
      to={place.to}
      {...(onNavigate === undefined ? {} : { onClick: onNavigate })}
      className={cn(linkBase, "flex min-h-11 items-center gap-3 rounded-lg px-3 font-medium text-muted transition-colors duration-(--ti-motion-fast) hover:bg-accent/10 hover:text-fg active:scale-[0.98] aria-[current=page]:bg-accent/12 aria-[current=page]:font-bold aria-[current=page]:text-accent")}
      activeProps={{ "aria-current": "page" }}
    >
      <Icon aria-hidden="true" className="size-5" strokeWidth={1.75} />
      {place.label}
    </Link>
  );
}

/** One link of the sidebar; folded into the rail it is the icon alone, named by a tooltip. */
function SideLink({ place, collapsed }: { place: Place; collapsed: boolean }) {
  const Icon = place.icon;
  return (
    <Link
      to={place.to}
      {...(collapsed ? { "data-tip": place.label } : {})}
      className={cn(
        linkBase,
        "tip group flex min-h-11 items-center gap-3 rounded-lg font-medium text-muted transition-[color,background-color,transform] duration-(--ti-motion-fast) hover:bg-accent/10 hover:text-fg motion-safe:active:scale-[0.97] aria-[current=page]:bg-accent/12 aria-[current=page]:font-bold aria-[current=page]:text-accent",
        collapsed ? "w-11 justify-center" : "px-3",
      )}
      activeProps={{ "aria-current": "page" }}
    >
      <Icon aria-hidden="true" className="size-5 shrink-0 transition-transform duration-(--ti-motion-fast) motion-safe:group-hover:scale-110" strokeWidth={1.75} />
      <span className={cn("whitespace-nowrap", collapsed && "sr-only")}>{place.label}</span>
    </Link>
  );
}

/** This computer's sharing, on the desktop only; it leads to the setup until there is one. */
function ThisComputer({ compact = false }: { compact?: boolean }) {
  const computer = useThisComputer();
  if (computer === null) return null;
  const about = computer.described;
  const to = computer.status?.state === "not_set_up" ? "/set-up-computer" : "/knowledge/this-computer";
  return (
    <Link to={to} className={cn(linkBase, "flex min-h-11 items-center rounded-lg transition-colors duration-(--ti-motion-fast) hover:bg-accent/10", compact ? "justify-center px-1 text-center text-xs" : "px-3")}>
      <Status tone={about.tone}>{about.short}</Status>
    </Link>
  );
}

function Account() {
  const me = useMe();
  return (
    <div className="flex min-w-0 flex-col gap-2 rounded-lg border border-line/50 bg-surface/50 p-3">
      <div className="flex min-w-0 flex-col">
        <span className="truncate text-sm font-bold">{me.name ?? me.email}</span>
        <span className="truncate text-sm text-muted">{me.name === null ? (me.role === "admin" ? "Admin" : "Member") : me.email}</span>
      </div>
      <SignOutButton />
    </div>
  );
}

/** After a sign-in cancelled this account's pending deletion. */
function RestoredNotice() {
  const [shown, setShown] = useState(wasRestored);
  if (!shown) return null;
  return (
    <div role="status" className="m-4 flex flex-wrap items-center justify-between gap-3 rounded-xl glass px-4 py-3 md:mx-8">
      <p>Welcome back. Signing in cancelled this account's deletion, so everything is as you left it.</p>
      <Button variant="ghost" onClick={() => { dismissRestored(); setShown(false); }}>
        Dismiss
      </Button>
    </div>
  );
}

/** The workspace turned this computer away, and registering it again was refused too. */
function RevokedNotice() {
  const computer = useThisComputer();
  if (computer?.refused == null) return null;
  return (
    <div role="alert" className="m-4 flex flex-wrap items-center justify-between gap-3 rounded-xl glass px-4 py-3 md:mx-8">
      <p>Your workspace no longer accepts this computer, so its folders aren't shared. {computer.refused}</p>
      <Button onClick={() => { void computer.retry(); }}>Try again</Button>
    </div>
  );
}

function SkipLink() {
  return (
    <a href="#main" className="sr-only rounded-md bg-accent px-4 font-bold text-on-accent focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50 focus:flex focus:min-h-11 focus:items-center">
      Skip to content
    </a>
  );
}

/** The small round "+" that starts a new conversation. */
function NewConversation({ onNavigate, tip = true }: { onNavigate?: () => void; tip?: boolean }) {
  const navigate = useNavigate();
  // A plain link to /ask, not the router's: that marks itself "current page" on Ask, and the
  // current place there is the highlighted conversation.
  return (
    <a
      href="/ask"
      aria-label="New conversation"
      {...(tip ? { "data-tip": "New conversation" } : { title: "New conversation" })}
      onClick={(event) => {
        if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
        event.preventDefault();
        onNavigate?.();
        void navigate({ to: "/ask" });
      }}
      className={cn(buttonStyles({ variant: "secondary" }), tip && "tip", "size-11 shrink-0 rounded-full px-0")}
    >
      <Plus aria-hidden="true" className="size-5" strokeWidth={2} />
    </a>
  );
}

function Frame({ children }: { children: ReactNode }) {
  return (
    <div className="relative flex min-h-dvh flex-col text-fg md:flex-row">
      {/* Soft colour for the glass to blur, behind everything. */}
      <div aria-hidden="true" className="ti-orbs">
        <span />
        <span />
        <span />
      </div>
      {children}
    </div>
  );
}

/** Whether the sidebar is folded to the rail: the person's choice, else by the window's width. */
function useSidebarFolded(): readonly [boolean, () => void] {
  const wide = useMediaQuery("(min-width: 1280px)");
  const [chosen, choose] = useStoredChoice("tidani.sidebar");
  const folded = chosen === null ? !wide : chosen === "collapsed";
  return [folded, () => { choose(folded ? "expanded" : "collapsed"); }];
}

const MIN_WIDTH = 224;
const MAX_WIDTH = 480;
const DEFAULT_WIDTH = 256;
/** Dragged narrower than this, the sidebar folds into the rail. */
const FOLD_BELOW = 168;
/** Dragged wider than this from the rail, the sidebar opens. */
const OPEN_ABOVE = 200;
const RAIL_WIDTH = 72;
const WIDTH_KEY = "tidani.sidebar-width";

function clampWidth(px: number): number {
  return Math.min(MAX_WIDTH, Math.max(MIN_WIDTH, Math.round(px)));
}

/** The expanded sidebar's width in px, kept on this device, and what the drag handle needs. */
function useSidebarWidth(folded: boolean, toggle: () => void) {
  const [width, setWidth] = useState(() => {
    const kept = Number(readSetting(WIDTH_KEY));
    return Number.isFinite(kept) && kept > 0 ? clampWidth(kept) : DEFAULT_WIDTH;
  });
  const [dragging, setDragging] = useState(false);
  const start = useRef({ x: 0, width: DEFAULT_WIDTH });
  const latest = useRef(width);

  const onPointerDown = (event: PointerEvent<HTMLElement>) => {
    if (event.button !== 0) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    start.current = { x: event.clientX, width: folded ? RAIL_WIDTH : width };
    setDragging(true);
  };
  const onPointerMove = (event: PointerEvent<HTMLElement>) => {
    if (!dragging) return;
    // Logical direction: the sidebar's edge is on the right in left-to-right pages.
    const sign = getComputedStyle(document.documentElement).direction === "rtl" ? -1 : 1;
    const raw = start.current.width + sign * (event.clientX - start.current.x);
    if (folded) {
      // From the rail: once pulled out far enough it opens, and the same drag carries on sizing it.
      if (raw < OPEN_ABOVE) return;
      const opened = clampWidth(raw);
      start.current = { x: event.clientX, width: opened };
      latest.current = opened;
      setWidth(opened);
      toggle();
      return;
    }
    if (raw < FOLD_BELOW) {
      // Too short to be a sidebar: fold it, and keep the width it had for when it opens again.
      setDragging(false);
      setWidth(start.current.width);
      latest.current = start.current.width;
      toggle();
      return;
    }
    const next = clampWidth(raw);
    latest.current = next;
    setWidth(next);
  };
  const onPointerEnd = () => {
    if (!dragging) return;
    setDragging(false);
    writeSetting(WIDTH_KEY, String(latest.current));
  };
  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (folded) {
      if (event.key === "ArrowRight" || event.key === "End") { event.preventDefault(); toggle(); }
      return;
    }
    const step = event.shiftKey ? 48 : 16;
    const rtl = getComputedStyle(document.documentElement).direction === "rtl";
    let next: number | null = null;
    if (event.key === "ArrowRight") next = width + (rtl ? -step : step);
    else if (event.key === "ArrowLeft") next = width + (rtl ? step : -step);
    else if (event.key === "Home") next = MIN_WIDTH;
    else if (event.key === "End") next = MAX_WIDTH;
    if (next === null) return;
    event.preventDefault();
    const clamped = clampWidth(next);
    latest.current = clamped;
    setWidth(clamped);
    writeSetting(WIDTH_KEY, String(clamped));
  };
  const reset = () => {
    latest.current = DEFAULT_WIDTH;
    setWidth(DEFAULT_WIDTH);
    writeSetting(WIDTH_KEY, String(DEFAULT_WIDTH));
  };
  return { width, dragging, handle: { onPointerDown, onPointerMove, onPointerUp: onPointerEnd, onPointerCancel: onPointerEnd, onKeyDown, onDoubleClick: reset } };
}

export function AppShell() {
  const places = usePlaces();
  const title = usePageTitle();
  const me = useMe();
  const [menuOpen, setMenuOpen] = useState(false);
  const [folded, toggleSidebar] = useSidebarFolded();
  const sidebar = useSidebarWidth(folded, toggleSidebar);
  const FoldIcon = folded ? PanelLeftOpen : PanelLeftClose;
  const foldLabel = folded ? "Expand sidebar" : "Collapse sidebar";

  // The first run after signing in: set this computer up (skippable), then the tutorial (skippable).
  const computer = useThisComputer();
  const state = computer?.status?.state;
  const navigate = useNavigate();
  useEffect(() => {
    if (computer === null || state === undefined) return;
    if (state === "not_set_up" && !setupSkipped(me.email)) void navigate({ to: "/set-up-computer", replace: true });
    else if (!tourSeen(me.email)) void navigate({ to: "/tour", replace: true });
  }, [computer, state, me.email, navigate]);

  useEffect(() => {
    document.title = title === "TiDani" ? "TiDani" : `${title} · TiDani`;
  }, [title]);

  return (
    <Frame>
      <SkipLink />

      {/* Narrow: a top bar. */}
      <header className="glass sticky top-2 z-30 mx-2 mt-2 flex items-center gap-1 rounded-xl px-2 py-1.5 md:hidden">
        <Dialog open={menuOpen} onOpenChange={setMenuOpen}>
          <DialogTrigger asChild>
            <IconButton label="Menu" icon={<Menu aria-hidden="true" strokeWidth={1.75} />} />
          </DialogTrigger>
          <SheetContent title="Menu">
            <div className="flex shrink-0 items-center justify-between gap-2 px-2 pt-1 pb-3">
              <Logo />
              <NewConversation tip={false} onNavigate={() => { setMenuOpen(false); }} />
            </div>
            <nav aria-label="Main" className="flex shrink-0 flex-col gap-1">
              {places.map((p) => (
                <SidebarLink key={p.to} place={p} onNavigate={() => { setMenuOpen(false); }} />
              ))}
            </nav>
            <div className="mt-2 min-h-0 grow overflow-y-auto">
              <ConversationList onNavigate={() => { setMenuOpen(false); }} />
            </div>
            <div className="shrink-0">
              <ThisComputer />
            </div>
            <div className="shrink-0">
              <Account />
            </div>
          </SheetContent>
        </Dialog>
        <span className="grow text-lg font-bold">{title}</span>
        <NewConversation tip={false} />
      </header>

      {/* Medium and wide: a floating sidebar that folds into a rail. One navigation, two shapes. */}
      <nav
        id="main-nav"
        aria-label="Main"
        data-folded={folded}
        // eslint-disable-next-line no-restricted-syntax -- the width is the person's, dragged; no class can say it.
        style={folded ? undefined : { width: sidebar.width }}
        className={cn(
          "glass sticky top-3 z-20 m-3 me-0 hidden h-[calc(100dvh-1.5rem)] shrink-0 flex-col gap-1 rounded-xl p-3 md:flex",
          !sidebar.dragging && "transition-[width] duration-(--ti-motion-base) ease-(--ti-motion-ease)",
          folded && "w-[4.5rem] items-center",
        )}
      >
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize sidebar"
          aria-controls="main-nav"
          aria-valuemin={RAIL_WIDTH}
          aria-valuemax={MAX_WIDTH}
          aria-valuenow={folded ? RAIL_WIDTH : sidebar.width}
          // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a focusable separator is the keyboard way to resize.
          tabIndex={0}
          title={folded ? "Drag to open the sidebar" : "Drag to resize; double-click to reset"}
          {...sidebar.handle}
          className="group absolute inset-y-3 -inset-e-1.5 z-30 flex w-3 cursor-col-resize touch-none justify-center focus-visible:outline-none"
        >
          <span className={cn("h-full w-0.5 rounded-full bg-accent/0 transition-colors duration-(--ti-motion-fast) group-hover:bg-accent/50 group-focus-visible:bg-accent", sidebar.dragging && "bg-accent/70")} />
        </div>
        {folded ? (
          <div className="flex flex-col items-center gap-3 pb-3">
            <Mark size={28} label="TiDani" />
            <NewConversation />
          </div>
        ) : (
          <div className="flex items-center justify-between gap-2 pb-3 ps-3">
            <Logo />
            <NewConversation />
          </div>
        )}
        {places.map((p) => (
          <SideLink key={p.to} place={p} collapsed={folded} />
        ))}
        {folded ? (
          <div className="grow" />
        ) : (
          <div className="-mx-1 mt-2 min-h-0 grow overflow-y-auto px-1">
            <ConversationList />
          </div>
        )}
        {folded ? (
          <>
            <ThisComputer compact />
            <span title={me.name ?? me.email} className="grid place-items-center py-1">
              <Avatar name={me.name ?? me.email} />
              <span className="sr-only">{me.name ?? me.email}</span>
            </span>
            <SignOutButton compact />
          </>
        ) : (
          <div className="flex flex-col gap-2">
            <ThisComputer />
            <Account />
          </div>
        )}
        <button
          type="button"
          aria-expanded={!folded}
          aria-controls="main-nav"
          aria-label={foldLabel}
          data-tip={foldLabel}
          onClick={toggleSidebar}
          className={cn(
            linkBase,
            "tip lift mt-1 flex min-h-11 cursor-pointer items-center gap-3 rounded-lg text-muted hover:bg-accent/10 hover:text-fg",
            folded ? "w-11 justify-center" : "px-3",
          )}
        >
          <FoldIcon aria-hidden="true" className="size-5 shrink-0" strokeWidth={1.75} />
          <span className={cn("whitespace-nowrap", folded && "sr-only")}>Collapse</span>
        </button>
      </nav>

      <main id="main" tabIndex={-1} className="relative z-10 flex min-w-0 grow flex-col focus-visible:outline-none">
        <RestoredNotice />
        <RevokedNotice />
        <ReadingNotice />
        <Outlet />
      </main>
    </Frame>
  );
}
