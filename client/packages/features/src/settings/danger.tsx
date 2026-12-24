// Settings, signing out and deleting the account.
//
// The cloud ends sessions in one way only: POST /auth/sign-out, for every device. The website
// keeps its session in a cookie that only that call clears, so there signing out is always
// "everywhere". The desktop keeps its tokens in the keychain, so it can also forget just this
// computer's.

import { Button, Dialog, DialogClose, DialogContent, DialogTrigger } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";

import { useClient } from "../client";
import { dismissRestored } from "../session-flow";
import { FormError, formError } from "../pages/auth-frame";
import { RowText, Section, row } from "./section";

export function SignOutSettings() {
  const client = useClient();
  const navigate = useNavigate();
  const desktop = client.platform.node !== null;

  const leave = async () => {
    await client.platform.session.signOut();
    dismissRestored();
    client.queries.clear();
    await navigate({ to: "/sign-in" });
  };
  const here = useMutation({ mutationFn: leave });
  const everywhere = useMutation({
    mutationFn: () => client.api.auth.signOutEverywhere(),
    onSuccess: leave,
  });
  const busy = here.isPending || everywhere.isPending;
  return (
    <Section title="Signing out" description="End your session here, or on every device.">
      {desktop && (
        <div className={row}>
          <RowText title="Sign out of this computer">Other devices stay signed in.</RowText>
          <Button disabled={busy} onClick={() => { here.mutate(); }}>{here.isPending ? "Signing out…" : "Sign out"}</Button>
        </div>
      )}
      <div className={row}>
        <div className="flex min-w-0 flex-col gap-1">
          <RowText title="Sign out everywhere">Ends every session on every device, including this one.</RowText>
          <FormError message={formError(everywhere.error)} />
        </div>
        <Button disabled={busy} onClick={() => { everywhere.mutate(); }}>
          {everywhere.isPending ? "Signing out…" : "Sign out everywhere"}
        </Button>
      </div>
    </Section>
  );
}

export function DangerSettings() {
  const client = useClient();
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  const remove = useMutation({
    mutationFn: () => client.api.auth.deleteAccount(),
    onSuccess: async () => {
      await client.platform.session.signOut();
      dismissRestored();
      client.queries.clear();
      await navigate({ to: "/sign-in" });
    },
  });
  return (
    <Section title="Delete account" description="Close your account and everything tied to it." tone="danger">
      <div className={row}>
        <RowText title="Delete my account">
          Your account is closed straight away and removed for good after 30 days. Sign in again within those 30 days and it comes back.
          If you own a workspace, deleting your account takes the workspace down too.
        </RowText>
        <Dialog open={open} onOpenChange={(next) => { setOpen(next); if (!next) remove.reset(); }}>
          <DialogTrigger asChild>
            <Button variant="danger">Delete account…</Button>
          </DialogTrigger>
          <DialogContent
            title="Delete your account?"
            description="You'll be signed out everywhere. Sign in again within 30 days to get it back; after that it is gone for good."
            footer={
              <>
                <DialogClose asChild>
                  <Button variant="ghost">Keep my account</Button>
                </DialogClose>
                <Button variant="danger" disabled={remove.isPending} onClick={() => { remove.mutate(); }}>
                  {remove.isPending ? "Deleting…" : "Yes, delete my account"}
                </Button>
              </>
            }
          >
            <FormError message={formError(remove.error)} />
          </DialogContent>
        </Dialog>
      </div>
    </Section>
  );
}
