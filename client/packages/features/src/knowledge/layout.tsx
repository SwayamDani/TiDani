// Knowledge's tabs are links, so each has its own address and Back works. "This computer" is
// the desktop app's; access rules are an admin's.

import { PageHeader, tabStyles } from "@tidani/ui";
import { Link, Outlet } from "@tanstack/react-router";

import { isAdmin, useMe } from "../account";
import { useThisComputer } from "../computer/context";

export function KnowledgeLayout() {
  const admin = isAdmin(useMe());
  const desktop = useThisComputer() !== null;
  const tabs = [
    { to: "/knowledge/computers", label: "Computers" },
    ...(admin ? [{ to: "/knowledge/rules", label: "Access rules" }] : []),
    { to: "/knowledge/drive", label: "Google Drive" },
    ...(desktop ? [{ to: "/knowledge/this-computer", label: "This computer" }] : []),
  ] as const;
  return (
    <div className="mx-auto flex w-full max-w-240 flex-col gap-6 px-4 py-6 md:px-8 md:py-9 xl:px-10">
      {/* On a phone the top bar shows the name; the heading stays for screen readers. */}
      <PageHeader
        title="Knowledge"
        description="What TiDani can read when it answers, and who may see it."
        className="max-md:sr-only"
      />
      <nav aria-label="Knowledge" className="-mx-4 flex gap-6 overflow-x-auto border-b border-line px-4 md:mx-0 md:flex-wrap md:px-0">
        {tabs.map((t) => (
          <Link key={t.to} to={t.to} className={`${tabStyles} whitespace-nowrap`} activeProps={{ "aria-current": "page" }}>
            {t.label}
          </Link>
        ))}
      </nav>
      <Outlet />
    </div>
  );
}
