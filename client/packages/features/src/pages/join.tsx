// Accepting an invite: the link in the email, /join/{workspace}?token=…. The approved screen
// (canvas: Accept invite), with what the cloud knows of an invite: the email and workspace.

import { ApiError } from "@tidani/api";
import { Button, Skeleton, TextField } from "@tidani/ui";
import { useMutation, useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useState, type SubmitEvent } from "react";

import { useClient } from "../client";
import { adopt } from "../session-flow";
import { GoogleButton } from "./google";
import { AuthFrame, BetaNotice, fieldError, FormError, formError, isBetaClosed, MIN_PASSWORD } from "./auth-frame";

export function JoinPage() {
  const client = useClient();
  const navigate = useNavigate();
  const { token } = useSearch({ from: "/join/$workspace" });
  const [password, setPassword] = useState("");
  const [missing, setMissing] = useState<string | undefined>();

  const invite = useQuery({
    queryKey: ["invite", token],
    queryFn: () => client.api.auth.inviteInfo(token ?? ""),
    enabled: token !== undefined,
    retry: false,
  });
  const accept = useMutation({
    mutationFn: () => client.api.auth.acceptInvite(token ?? "", password),
    onSuccess: async (signedIn) => {
      await adopt(client, signedIn);
      await navigate({ to: "/ask" });
    },
  });

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    const short = password.length < MIN_PASSWORD ? `Use at least ${String(MIN_PASSWORD)} characters.` : undefined;
    setMissing(short);
    if (short === undefined) accept.mutate();
  };

  if (token === undefined || invite.isError) {
    const gone = invite.error instanceof ApiError && invite.error.status === 404;
    return (
      <AuthFrame
        title={gone || token === undefined ? "This invite can't be used" : "Couldn't open this invite"}
        intro={gone || token === undefined ? "It may have been used already, or replaced by a newer one. Ask whoever invited you to send it again." : formError(invite.error)}
      >
        <Link to="/sign-in" className="inline-flex min-h-11 items-center text-sm font-medium text-accent">
          Go to sign in
        </Link>
      </AuthFrame>
    );
  }

  if (invite.data === undefined) {
    return (
      <AuthFrame title="Opening your invite…">
        <Skeleton className="h-11 w-full" />
        <Skeleton className="h-11 w-full" />
      </AuthFrame>
    );
  }

  const { email, orchestrator_name: workspace } = invite.data;
  return (
    <AuthFrame title={`Join ${workspace} on TiDani`} intro={`You were invited as ${email}.`}>
      <BetaNotice show={isBetaClosed(accept.error)} />
      <form className="flex flex-col gap-4" onSubmit={submit} noValidate>
        {/* For password managers: the account this password is for. */}
        <input type="email" name="email" autoComplete="username" value={email} readOnly hidden />
        <TextField
          label="Create a password"
          type="password"
          autoComplete="new-password"
          required
          hint={`At least ${String(MIN_PASSWORD)} characters.`}
          value={password}
          onChange={(e) => { setPassword(e.target.value); }}
          error={missing ?? fieldError(accept.error, "password")}
        />
        <FormError message={formError(accept.error)} />
        <Button type="submit" variant="primary" disabled={accept.isPending}>
          {accept.isPending ? "Joining…" : "Join workspace"}
        </Button>
      </form>
      <GoogleButton next="/ask" label="Join with Google" />
    </AuthFrame>
  );
}
