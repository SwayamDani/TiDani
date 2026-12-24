// Settings, Account: who is signed in, your name, and changing the password with a code sent by email.
// The cloud has no call to change a password by typing the old one, so it is not offered here.

import { Button, Skeleton, TextField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState, type SubmitEvent } from "react";

import { meQuery } from "../account";
import { useClient } from "../client";
import { adopt } from "../session-flow";
import { FormError, MIN_PASSWORD, fieldError, formError } from "../pages/auth-frame";
import { LoadFailed } from "../knowledge/states";
import { Notice, RowText, Section, row } from "./section";

export function AccountSettings() {
  const client = useClient();
  const me = useQuery(meQuery(client.api));
  return (
    <Section title="Account" description="Who you are in TiDani and how you sign in.">
      {me.isPending ? (
        <div role="status" className="flex flex-col gap-2.5 py-5">
          <span className="sr-only">Loading your account</span>
          <Skeleton className="w-1/3" />
          <Skeleton className="w-2/3" />
        </div>
      ) : me.isError ? (
        <div className="py-4">
          <LoadFailed what="Your account" error={me.error} retry={() => { void me.refetch(); }} />
        </div>
      ) : (
        <>
          <div className={row}>
            <RowText title="Email"><span className="break-all">{me.data.email}</span></RowText>
          </div>
          <NameForm current={me.data.name ?? ""} />
          <Password email={me.data.email} />
        </>
      )}
    </Section>
  );
}

function NameForm({ current }: { current: string }) {
  const client = useClient();
  const queries = useQueryClient();
  const [name, setName] = useState(current);
  const [missing, setMissing] = useState<string | undefined>();
  const [saved, setSaved] = useState(false);
  const save = useMutation({
    mutationFn: (next: string) => client.api.auth.updateName(next),
    onSuccess: (me) => {
      queries.setQueryData(["me"], me);
      void queries.invalidateQueries({ queryKey: ["me"] });
      setName(me.name ?? "");
      setSaved(true);
    },
  });
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSaved(false);
    const next = name.trim();
    if (next === "") { setMissing("Enter the name people should see."); return; }
    if (next.length > 80) { setMissing("Use 80 characters or fewer."); return; }
    setMissing(undefined);
    save.mutate(next);
  };
  return (
    <form className="flex flex-col gap-3 py-4" onSubmit={submit} noValidate>
      <TextField
        label="Your name"
        autoComplete="name"
        hint="Shown to your teammates instead of your email."
        value={name}
        onChange={(e) => { setName(e.target.value); setSaved(false); }}
        error={missing ?? fieldError(save.error, "name")}
      />
      <FormError message={formError(save.error)} />
      <div className="flex flex-wrap items-center justify-end gap-2">
        <span role="status" aria-live="polite" className="text-sm text-ok">{saved ? "Name saved." : ""}</span>
        <Button type="submit" variant="primary" disabled={save.isPending}>{save.isPending ? "Saving…" : "Save name"}</Button>
      </div>
    </form>
  );
}

function Password({ email }: { email: string }) {
  const client = useClient();
  const [open, setOpen] = useState(false);
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [missing, setMissing] = useState<{ code?: string; password?: string }>({});
  const [done, setDone] = useState(false);

  const send = useMutation({ mutationFn: () => client.api.auth.requestCode(email), onSuccess: () => { setOpen(true); setDone(false); } });
  const set = useMutation({
    mutationFn: () => client.api.auth.setPassword(email, code.trim(), password),
    onSuccess: async (signedIn) => {
      // Setting a password signs in again; keep this device signed in on the new session.
      await adopt(client, signedIn);
      setOpen(false);
      setCode("");
      setPassword("");
      setDone(true);
    },
  });

  if (!open) {
    return (
      <div className={row}>
        <div className="flex min-w-0 flex-col gap-1">
          <RowText title="Password">We email you a code to confirm it's you, then you choose a new password. This also works if you signed in with Google.</RowText>
          {done && <Notice>Your password was changed.</Notice>}
          <FormError message={formError(send.error)} />
        </div>
        <Button disabled={send.isPending} onClick={() => { send.mutate(); }}>
          {send.isPending ? "Sending…" : "Send me a code"}
        </Button>
      </div>
    );
  }
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const next = {
      ...(code.trim() === "" ? { code: "Enter the code from the email." } : {}),
      ...(password.length < MIN_PASSWORD ? { password: `Use at least ${String(MIN_PASSWORD)} characters.` } : {}),
    };
    setMissing(next);
    if (Object.keys(next).length === 0) set.mutate();
  };
  return (
    <form className="flex flex-col gap-3 py-4" onSubmit={submit} noValidate>
      <Notice>We sent a code to {email}.</Notice>
      <TextField
        label="Code from the email"
        autoComplete="one-time-code"
        inputMode="numeric"
        value={code}
        onChange={(e) => { setCode(e.target.value); }}
        error={missing.code}
      />
      <TextField
        label="New password"
        type="password"
        autoComplete="new-password"
        hint={`At least ${String(MIN_PASSWORD)} characters.`}
        value={password}
        onChange={(e) => { setPassword(e.target.value); }}
        error={missing.password ?? fieldError(set.error, "new_password")}
      />
      <FormError message={formError(set.error) ?? formError(send.error)} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="ghost" disabled={send.isPending} onClick={() => { send.mutate(); }}>
          {send.isPending ? "Sending…" : "Send a new code"}
        </Button>
        <Button type="button" variant="ghost" onClick={() => { setOpen(false); set.reset(); }}>Cancel</Button>
        <Button type="submit" variant="primary" disabled={set.isPending}>{set.isPending ? "Changing…" : "Change password"}</Button>
      </div>
    </form>
  );
}
