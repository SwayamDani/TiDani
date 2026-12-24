// Workspace's tabs are links, so each has its own address and Back works.

import { PageHeader, tabStyles } from "@tidani/ui";
import { Link, Outlet } from "@tanstack/react-router";

const TABS = [
  { to: "/workspace/people", label: "People" },
  { to: "/workspace/computers", label: "Computers" },
  { to: "/workspace/activity", label: "Activity" },
  { to: "/workspace/analytics", label: "Analytics" },
  { to: "/workspace/billing", label: "Billing" },
] as const;

export function WorkspaceLayout() {
  return (
    <div className="mx-auto flex w-full max-w-300 min-w-0 flex-col gap-6 px-4 py-5 md:px-8 md:py-8 xl:px-10">
      {/* On a phone the top bar shows the name; the heading stays for screen readers. */}
      <PageHeader className="max-md:sr-only" title="Workspace" description="Your people, computers and usage, in one place." />
      {/* Scrolls sideways on a phone rather than wrapping into rows. */}
      <nav aria-label="Workspace" className="-mx-4 flex gap-1 overflow-x-auto border-b border-line px-4 md:mx-0 md:px-0">
        {TABS.map((t) => (
          <Link key={t.to} to={t.to} className={`${tabStyles} -mb-px px-3 whitespace-nowrap`} activeProps={{ "aria-current": "page" }}>
            {t.label}
          </Link>
        ))}
      </nav>
      <Outlet />
    </div>
  );
}
