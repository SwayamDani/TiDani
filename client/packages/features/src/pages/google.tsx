// "Continue with Google". The website goes to Google and comes back to /signed-in. The desktop
// app can't be redirected to, so it opens the system browser with a sign-in of its own (a
// session id and a PKCE pair, frontend.md) and asks the cloud until that sign-in finishes.

import { ApiError, pkcePair, type Api, type SignedIn } from "@tidani/api";
import { Button } from "@tidani/ui";
import { useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useRef } from "react";

import { useClient } from "../client";
import { adopt, BETA_CLOSED, BETA_CLOSED_CODE, googleError, startGoogle } from "../session-flow";
import { BetaNotice, FormError } from "./auth-frame";

/** How long the browser has to finish, and how often to ask (the status is rate limited). */
const GIVE_UP_MS = 10 * 60 * 1000;
const EVERY_MS = 2000;

export class GoogleRefused extends Error {
  constructor(readonly code: string) {
    super(googleError(code));
  }
}

const wait = (ms: number, signal: AbortSignal) =>
  new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, ms);
    signal.addEventListener("abort", () => {
      clearTimeout(timer);
      resolve();
    }, { once: true });
  });

/** A desktop Google sign-in, from opening the browser to the tokens. Null when cancelled. */
export async function desktopGoogle(api: Api, open: (url: string) => void, signal: AbortSignal): Promise<SignedIn | null> {
  const sessionId = crypto.randomUUID();
  const { verifier, verifierHash } = await pkcePair();
  open(api.auth.googleUrl({ sessionId, verifierHash }));
  const until = Date.now() + GIVE_UP_MS;
  // A function, so the compiler doesn't assume it can't change while waiting.
  const cancelled = () => signal.aborted;
  while (!cancelled() && Date.now() < until) {
    await wait(EVERY_MS, signal);
    if (cancelled()) break;
    let status;
    try {
      status = await api.auth.oauthStatus(sessionId, verifier);
    } catch (err) {
      // Offline for a moment, or asked too often: ask again.
      if (err instanceof ApiError && err.retryable) continue;
      throw err;
    }
    // The desktop's poll carries the cloud's message, not a code: the closed beta's is known.
    if (status.error !== null) throw new GoogleRefused(status.error === BETA_CLOSED ? BETA_CLOSED_CODE : status.error);
    if (status.token !== null) {
      return {
        tokens: { access: status.token, ...(status.refresh_token === null ? {} : { refresh: status.refresh_token }) },
        accountRestored: status.account_restored,
      };
    }
  }
  if (cancelled()) return null;
  throw new GoogleRefused("cancelled");
}

export function GoogleButton({ next, label = "Continue with Google" }: { next: string | undefined; label?: string }) {
  const client = useClient();
  const navigate = useNavigate();
  const abort = useRef<AbortController | null>(null);

  const desktop = useMutation({
    mutationFn: async () => {
      abort.current = new AbortController();
      return desktopGoogle(client.api, (url) => { client.platform.openExternal(url); }, abort.current.signal);
    },
    onSuccess: async (signedIn) => {
      if (signedIn === null) return;
      await adopt(client, signedIn);
      await navigate({ to: next ?? "/ask" });
    },
  });

  if (client.platform.kind === "web") {
    return (
      <Button variant="secondary" onClick={() => { startGoogle(client, next); }}>
        {label}
      </Button>
    );
  }

  if (desktop.isPending) {
    return (
      <div role="status" className="flex flex-col gap-3 rounded-md border border-line bg-surface p-4">
        <p>Finish signing in with Google in your browser. This window carries on once you have.</p>
        <Button variant="ghost" onClick={() => { abort.current?.abort(); }}>
          Cancel
        </Button>
      </div>
    );
  }

  const err = desktop.error;
  if (err instanceof GoogleRefused && err.code === BETA_CLOSED_CODE) {
    return (
      <>
        <BetaNotice />
        <Button variant="secondary" onClick={() => { desktop.mutate(); }}>
          {label}
        </Button>
      </>
    );
  }
  return (
    <>
      <FormError message={err === null ? undefined : err instanceof GoogleRefused || err instanceof ApiError ? err.message : googleError("failed")} />
      <Button variant="secondary" onClick={() => { desktop.mutate(); }}>
        {label}
      </Button>
    </>
  );
}
