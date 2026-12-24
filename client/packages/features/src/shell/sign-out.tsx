// Signing out. The cloud ends every session of the account (its only sign-out) and clears the
// website's cookie; this then forgets everything loaded for them.

import { Button, IconButton } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { LogOut } from "lucide-react";

import { useClient } from "../client";
import { dismissRestored } from "../session-flow";

/** `compact` is the icon alone, for the folded sidebar. */
export function SignOutButton({ className, compact = false }: { className?: string; compact?: boolean }) {
  const client = useClient();
  const navigate = useNavigate();
  const signOut = useMutation({
    // Signed out here whatever the cloud says: a stale session is over either way.
    mutationFn: () => client.api.auth.signOutEverywhere().catch(() => undefined),
    onSettled: async () => {
      await client.platform.session.signOut();
      dismissRestored();
      client.queries.clear();
      await navigate({ to: "/sign-in" });
    },
  });
  if (compact) {
    return <IconButton label="Sign out" icon={<LogOut aria-hidden="true" strokeWidth={1.75} />} data-tip="Sign out" className={`tip ${className ?? ""}`} disabled={signOut.isPending} onClick={() => { signOut.mutate(); }} />;
  }
  return (
    <Button variant="secondary" className={className} disabled={signOut.isPending} onClick={() => { signOut.mutate(); }}>
      {signOut.isPending ? "Signing out…" : "Sign out"}
    </Button>
  );
}
