// A new account. It has no workspace until someone pays for one or invites it (Phase 7).

import { Button, TextField } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useState, type SubmitEvent } from "react";

import { useClient } from "../client";
import { adopt } from "../session-flow";
import { GoogleButton } from "./google";
import { AuthFrame, BetaNotice, fieldError, FormError, formError, isBetaClosed, MIN_PASSWORD } from "./auth-frame";

export function SignUpPage() {
  const client = useClient();
  const navigate = useNavigate();
  const { next } = useSearch({ from: "/sign-up" });
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [missing, setMissing] = useState<{ email?: string; password?: string }>({});

  const signUp = useMutation({
    mutationFn: () => client.api.auth.register(email.trim(), password),
    onSuccess: async (signedIn) => {
      await adopt(client, signedIn);
      await navigate({ to: next ?? "/ask" });
    },
  });

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const now = {
      ...(email.trim() === "" ? { email: "Enter your email." } : {}),
      ...(password.length < MIN_PASSWORD ? { password: `Use at least ${String(MIN_PASSWORD)} characters.` } : {}),
    };
    setMissing(now);
    if (now.email === undefined && now.password === undefined) signUp.mutate();
  };

  const err = signUp.error;

  return (
    <AuthFrame title="Create an account">
      <BetaNotice show={isBetaClosed(err)} />
      <GoogleButton next={next} />
      <form className="flex flex-col gap-4" onSubmit={submit} noValidate>
        <TextField
          label="Work email"
          type="email"
          autoComplete="email"
          required
          value={email}
          onChange={(e) => { setEmail(e.target.value); }}
          error={missing.email ?? fieldError(err, "email")}
        />
        <TextField
          label="Create a password"
          type="password"
          autoComplete="new-password"
          required
          hint={`At least ${String(MIN_PASSWORD)} characters.`}
          value={password}
          onChange={(e) => { setPassword(e.target.value); }}
          error={missing.password ?? fieldError(err, "password")}
        />
        <FormError message={formError(err)} />
        <Button type="submit" variant="primary" disabled={signUp.isPending}>
          {signUp.isPending ? "Creating your account…" : "Create account"}
        </Button>
      </form>
      <Link to="/sign-in" search={next === undefined ? {} : { next }} className="inline-flex min-h-11 items-center text-sm font-medium text-accent">
        I have an account
      </Link>
    </AuthFrame>
  );
}
