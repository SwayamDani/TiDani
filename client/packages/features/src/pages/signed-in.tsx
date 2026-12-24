// Where Google sends the browser back (the cloud's redirect, frontend.md). The website picks up
// the session the cloud set in its cookie and goes on; a desktop sign-in only says so.

import { Button, Skeleton } from "@tidani/ui";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useEffect, useState } from "react";

import { useClient } from "../client";
import { BETA_CLOSED_CODE, googleError, noteRestored, takeNext } from "../session-flow";
import { AuthFrame, BetaNotice } from "./auth-frame";

export function SignedInPage() {
  const { app, error, restored } = useSearch({ from: "/signed-in" });
  if (app === "desktop") return <DesktopDone error={error} />;
  return <WebArrival restored={restored === "1"} />;
}

function DesktopDone({ error }: { error: string | undefined }) {
  if (error === BETA_CLOSED_CODE) {
    return (
      <AuthFrame title="TiDani is in beta">
        <BetaNotice />
      </AuthFrame>
    );
  }
  const problem = googleError(error);
  return (
    <AuthFrame
      title={problem === undefined ? "You're signed in" : "Sign-in didn't finish"}
      intro={problem ?? "Go back to the TiDani app to carry on. You can close this tab."}
    >
      {problem !== undefined && <p className="text-muted">Go back to the TiDani app and try again.</p>}
    </AuthFrame>
  );
}

function WebArrival({ restored }: { restored: boolean }) {
  const client = useClient();
  const navigate = useNavigate();
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    // Left before the cookie answered: do nothing more (a property, so the await is seen).
    const run = { live: true };
    void (async () => {
      const ok = await client.platform.session.restore().catch(() => false);
      if (!run.live) return;
      if (!ok) {
        setFailed(true);
        return;
      }
      noteRestored(restored);
      client.queries.removeQueries();
      await navigate({ to: takeNext() ?? "/ask", replace: true });
    })();
    return () => { run.live = false; };
  }, [client, navigate, restored]);

  if (failed) {
    return (
      <AuthFrame title="Sign-in didn't finish" intro="Your browser may be blocking the sign-in cookie. Try again, or sign in with your email.">
        <Button asChild variant="primary">
          <Link to="/sign-in">Back to sign in</Link>
        </Button>
      </AuthFrame>
    );
  }
  return (
    <AuthFrame title="Signing you in…">
      <Skeleton className="h-11 w-full" />
    </AuthFrame>
  );
}
