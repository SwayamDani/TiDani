// Signing in: Google, or email and password. The approved screen (canvas: Sign in).

import { Button, TextField } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useState, type SubmitEvent } from "react";

import { useClient } from "../client";
import { adopt, BETA_CLOSED_CODE, googleError } from "../session-flow";
import { GoogleButton } from "./google";
import { AuthFrame, BetaNotice, fieldError, FormError, formError, isBetaClosed } from "./auth-frame";

export function SignInPage() {
  const client = useClient();
  const navigate = useNavigate();
  const { next, error } = useSearch({ from: "/sign-in" });
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  // Checked here rather than by disabling the button, which would leave no reason on screen.
  const [missing, setMissing] = useState<{ email?: string; password?: string }>({});

  const signIn = useMutation({
    mutationFn: () => client.api.auth.login(email.trim(), password),
    onSuccess: async (signedIn) => {
      await adopt(client, signedIn);
      await navigate({ to: next ?? "/ask" });
    },
  });

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const now = {
      ...(email.trim() === "" ? { email: "Enter your email." } : {}),
      ...(password === "" ? { password: "Enter your password." } : {}),
    };
    setMissing(now);
    if (now.email === undefined && now.password === undefined) signIn.mutate();
  };

  const err = signIn.error;

  return (
    <AuthFrame title="Sign in">
      <BetaNotice show={signIn.isIdle ? error === BETA_CLOSED_CODE : isBetaClosed(err)} />
      <FormError message={signIn.isIdle && error !== BETA_CLOSED_CODE ? googleError(error) : undefined} />
      <GoogleButton next={next} />
      <div className="flex items-center gap-3 text-sm text-muted" aria-hidden="true">
        <span className="h-px grow bg-line" />
        or
        <span className="h-px grow bg-line" />
      </div>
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
          label="Password"
          type="password"
          autoComplete="current-password"
          required
          value={password}
          onChange={(e) => { setPassword(e.target.value); }}
          error={missing.password ?? fieldError(err, "password")}
        />
        <FormError message={formError(err)} />
        <Button type="submit" variant="primary" disabled={signIn.isPending}>
          {signIn.isPending ? "Signing in…" : "Sign in"}
        </Button>
      </form>
      <div className="flex flex-wrap justify-between gap-2 text-sm">
        <Link to="/reset" search={email.trim() === "" ? {} : { email: email.trim() }} className="inline-flex min-h-11 items-center font-medium text-accent">
          Forgot password?
        </Link>
        <Link to="/sign-up" search={next === undefined ? {} : { next }} className="inline-flex min-h-11 items-center font-medium text-accent">
          Create an account
        </Link>
      </div>
    </AuthFrame>
  );
}
