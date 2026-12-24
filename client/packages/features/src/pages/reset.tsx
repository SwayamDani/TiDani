// Forgotten password: a code by email, then a new password, which signs them in. The cloud
// answers the same whether or not the email has an account. The approved screen (canvas: Reset).

import { Button, TextField } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useState, type SubmitEvent } from "react";

import { useClient } from "../client";
import { adopt } from "../session-flow";
import { AuthFrame, BetaNotice, fieldError, FormError, formError, isBetaClosed, MIN_PASSWORD } from "./auth-frame";

export function ResetPage() {
  const client = useClient();
  const navigate = useNavigate();
  const search = useSearch({ from: "/reset" });
  const [email, setEmail] = useState(search.email ?? "");
  const [sentTo, setSentTo] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [missing, setMissing] = useState<{ email?: string; code?: string; password?: string }>({});

  const send = useMutation({
    mutationFn: (to: string) => client.api.auth.requestCode(to),
    onSuccess: (_done, to) => { setSentTo(to); },
  });
  const set = useMutation({
    mutationFn: () => client.api.auth.setPassword(sentTo ?? "", code.trim(), password),
    onSuccess: async (signedIn) => {
      await adopt(client, signedIn);
      await navigate({ to: "/ask" });
    },
  });

  const ask = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const to = email.trim();
    setMissing(to === "" ? { email: "Enter your email." } : {});
    if (to !== "") send.mutate(to);
  };

  const finish = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const now = {
      ...(code.trim() === "" ? { code: "Enter the code from the email." } : {}),
      ...(password.length < MIN_PASSWORD ? { password: `Use at least ${String(MIN_PASSWORD)} characters.` } : {}),
    };
    setMissing(now);
    if (now.code === undefined && now.password === undefined) set.mutate();
  };

  const back = (
    <Link to="/sign-in" className="inline-flex min-h-11 items-center text-sm font-medium text-accent">
      Back to sign in
    </Link>
  );

  if (sentTo === null) {
    return (
      <AuthFrame title="Reset your password" intro="We'll email you a code to set a new one.">
        <form className="flex flex-col gap-4" onSubmit={ask} noValidate>
          <TextField
            label="Work email"
            type="email"
            autoComplete="email"
            required
            value={email}
            onChange={(e) => { setEmail(e.target.value); }}
            error={missing.email ?? fieldError(send.error, "email")}
          />
          <FormError message={formError(send.error)} />
          <Button type="submit" variant="primary" disabled={send.isPending}>
            {send.isPending ? "Sending…" : "Send a code"}
          </Button>
        </form>
        {back}
      </AuthFrame>
    );
  }

  return (
    <AuthFrame title="Reset your password" intro={`If ${sentTo} has an account, a 6-digit code is on its way.`}>
      <form className="flex flex-col gap-4" onSubmit={finish} noValidate>
        <TextField
          label="Code from the email"
          inputMode="numeric"
          autoComplete="one-time-code"
          required
          value={code}
          onChange={(e) => { setCode(e.target.value); }}
          error={missing.code ?? fieldError(set.error, "otp")}
        />
        <TextField
          label="New password"
          type="password"
          autoComplete="new-password"
          required
          hint={`At least ${String(MIN_PASSWORD)} characters.`}
          value={password}
          onChange={(e) => { setPassword(e.target.value); }}
          error={missing.password ?? fieldError(set.error, "new_password")}
        />
        <BetaNotice show={isBetaClosed(set.error)} />
        <FormError message={formError(set.error)} />
        <Button type="submit" variant="primary" disabled={set.isPending}>
          {set.isPending ? "Setting your password…" : "Set password and sign in"}
        </Button>
      </form>
      <div className="flex flex-wrap justify-between gap-2">
        <Button variant="ghost" disabled={send.isPending} onClick={() => { send.mutate(sentTo); }}>
          {send.isPending ? "Sending…" : "Send a new code"}
        </Button>
        {back}
      </div>
    </AuthFrame>
  );
}
