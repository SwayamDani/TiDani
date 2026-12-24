// A computer's live log, as a dark mono panel: the last 300 lines, with plain words when
// the computer is offline or the watch is refused.

import { Button, Status } from "@tidani/ui";
import { useCallback, useEffect, useRef, useState } from "react";

import { useApi } from "../client";

/** Lines kept; older ones fall off the top. */
export const MAX_LINES = 300;

const REASONS: Readonly<Record<string, string>> = {
  node_offline: "This computer is offline, so there is no log to show. Lines appear once it is back online.",
  signed_out: "Your session has ended. Sign in again, then reconnect.",
  not_allowed: "You can't watch this computer's log. Only its owner and admins can.",
  no_workspace: "You aren't in a workspace that holds this computer.",
};

interface LogState {
  readonly lines: readonly string[];
  /** Why the watch stopped, or null while it is running. */
  readonly stopped: string | null;
}

/** A fresh view each time the computer changes or Reconnect is pressed, so the lines start empty. */
export function LiveLog({ computer }: { computer: string }) {
  const [attempt, setAttempt] = useState(0);
  const reconnect = useCallback(() => { setAttempt((n) => n + 1); }, []);
  return <LogView key={`${computer}:${String(attempt)}`} computer={computer} reconnect={reconnect} />;
}

function LogView({ computer, reconnect }: { computer: string; reconnect: () => void }) {
  const api = useApi();
  const [state, setState] = useState<LogState>({ lines: [], stopped: null });
  const panel = useRef<HTMLPreElement>(null);

  useEffect(() => {
    const stop = api.watchLog(computer, {
      onLine: (line) => { setState((s) => ({ ...s, lines: [...s.lines, line].slice(-MAX_LINES) })); },
      onError: (code, message) => { setState((s) => ({ ...s, stopped: REASONS[code] ?? (message !== "" ? message : "The log stopped.") })); },
    });
    return stop;
  }, [api, computer]);

  useEffect(() => {
    const el = panel.current;
    if (el !== null) el.scrollTop = el.scrollHeight;
  }, [state.lines]);

  return (
    <section aria-labelledby="log-title" className="flex min-w-0 flex-col gap-3 rounded-xl border border-line/70 bg-surface p-5 shadow-raised">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 id="log-title" className="font-bold">Live log</h3>
        {state.stopped === null ? <Status tone="ok">Connected</Status> : <Status tone="off">Not connected</Status>}
      </div>
      <pre
        ref={panel}
        role="log"
        aria-label={`Log of ${computer}`}
        // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrolling log must be reachable by keyboard
        tabIndex={0}
        className="max-h-72 min-h-28 overflow-auto rounded-lg border border-line bg-fg p-4 font-mono text-sm leading-relaxed whitespace-pre-wrap break-all text-bg dark:bg-bg dark:text-fg focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"
      >
        {state.lines.length === 0 ? <span className="opacity-70">{state.stopped === null ? "Waiting for the computer to report something." : "Nothing to show."}</span> : state.lines.join("\n")}
      </pre>
      {state.stopped !== null && (
        <div role="alert" className="flex flex-wrap items-center gap-3">
          <span className="min-w-0 flex-1 text-sm text-muted">{state.stopped}</span>
          <Button onClick={reconnect}>Reconnect</Button>
        </div>
      )}
      <p className="text-sm text-muted">Shows what the computer reports, newest last, up to the last {String(MAX_LINES)} lines. File names are shown only to this computer's owner and admins.</p>
    </section>
  );
}
