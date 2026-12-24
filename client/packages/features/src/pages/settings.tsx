// Settings: this computer (desktop only), the account, appearance, signing out, deleting.

import { PageHeader } from "@tidani/ui";

import { ComputerSettings } from "../computer/settings";
import { AccountSettings } from "../settings/account";
import { AppearanceSettings } from "../settings/appearance";
import { DangerSettings, SignOutSettings } from "../settings/danger";

export function SettingsPage() {
  return (
    <div className="mx-auto flex w-full max-w-240 min-w-0 flex-col gap-6 px-4 py-6 md:px-8 md:py-9 xl:px-10">
      {/* On a phone the top bar already names the page. */}
      <PageHeader title="Settings" description="Your account, how TiDani looks, and this computer." className="max-md:sr-only" />
      <ComputerSettings />
      <AccountSettings />
      <AppearanceSettings />
      <SignOutSettings />
      <DangerSettings />
    </div>
  );
}
