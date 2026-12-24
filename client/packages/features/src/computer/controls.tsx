// The controls for this computer that Knowledge > This computer and Settings > This computer
// share: the one button that fits its state, the log, and the "start sharing" choice.

import { Button, SwitchField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useId, useState } from "react";

import { FormError } from "../pages/auth-frame";
import type { ThisComputer } from "./context";

const message = (err: unknown): string | undefined => (err instanceof Error ? err.message : undefined);

/**
 * The one button for what this computer needs now: set up, start, stop, or try again after
 * the workspace refused it. Nothing while the sharing service is missing. Errors show beside it.
 */
export function PrimaryAction({ computer, setUpLabel = "Set up this computer" }: { computer: ThisComputer; setUpLabel?: string }) {
  const { status, node } = computer;
  const toggle = useMutation({ mutationFn: (on: boolean) => (on ? node.start() : node.stop()) });
  const state = status?.state;
  if (state === undefined || state === "unavailable") return null;
  let button;
  if (state === "not_set_up") {
    button = (
      <Button asChild variant="primary" className="min-h-11">
        <Link to="/set-up-computer">{setUpLabel}</Link>
      </Button>
    );
  } else if (state === "revoked") {
    button = <Button variant="primary" className="min-h-11" onClick={() => { void computer.retry(); }}>Try again</Button>;
  } else {
    const running = state === "sharing" || state === "starting";
    button = (
      <Button variant={running ? "secondary" : "primary"} className="min-h-11" disabled={toggle.isPending} onClick={() => { toggle.mutate(!running); }}>
        {running ? "Stop sharing" : "Start sharing"}
      </Button>
    );
  }
  return (
    <>
      {button}
      {toggle.isError && <FormError message={message(toggle.error)} />}
    </>
  );
}

/** Show the sharing program's log: where to look when something is wrong. Development builds only. */
export function OpenLogButton({ computer }: { computer: ThisComputer }) {
  const openLog = computer.node.openLog;
  const open = useMutation({ mutationFn: () => openLog?.() ?? Promise.resolve() });
  if (openLog === undefined) return null;
  return (
    <>
      <Button className="min-h-11" disabled={open.isPending} onClick={() => { open.mutate(); }}>Open log</Button>
      {open.isError && <FormError message={message(open.error)} />}
    </>
  );
}

const autostartKey = ["computer", "autostart"] as const;

/** When this computer starts sharing: exactly one of these. */
export type StartMode = "computer" | "app" | "manual";

const MODES: readonly { readonly mode: StartMode; readonly title: string; readonly note: string }[] = [
  { mode: "computer", title: "When this computer starts", note: "TiDani shares in the background as soon as you sign in to this computer, with or without the app open." },
  { mode: "app", title: "When I open TiDani", note: "Opening the app starts sharing, if it isn't already." },
  { mode: "manual", title: "Only when I start it", note: "Sharing starts when you press Start sharing, and not before." },
];

/**
 * When this computer shares, as one choice. Each choice sets the agent's two start settings so
 * that only it is on (starting with the computer, starting with the app), and the reason shows
 * if the change is refused. "Keep sharing when TiDani closes" stays its own switch; starting with
 * the computer needs it, so it is on and fixed there.
 */
export function StartingUpSwitches({ computer }: { computer: ThisComputer }) {
  const { node, status } = computer;
  const queries = useQueryClient();
  const group = useId();

  const autostart = useQuery({ queryKey: autostartKey, queryFn: () => node.autostart(), staleTime: 30_000, retry: false });
  // What was just chosen, until the agent's status says the same: it reports a change a moment later.
  const current: StartMode = autostart.data === true ? "computer" : status?.startWithApp === true ? "app" : "manual";
  const [chosen, setChosen] = useState<{ readonly mode: StartMode; readonly from: StartMode } | null>(null);
  const choose = useMutation({
    mutationFn: async (mode: StartMode) => {
      // Turn the one on last, so a refusal never leaves two on.
      if (mode !== "computer") await node.setAutostart(false);
      if (mode !== "app") await node.setStartWithApp(false);
      if (mode === "computer") {
        await node.setKeepSharing(true);
        await node.setAutostart(true);
      } else if (mode === "app") {
        await node.setStartWithApp(true);
      }
    },
    onSuccess: (_done, mode) => { setChosen({ mode, from: current }); },
    onSettled: () => queries.invalidateQueries({ queryKey: autostartKey }),
  });
  const keep = useMutation({ mutationFn: (on: boolean) => node.setKeepSharing(on) });

  const shown = choose.isPending ? choose.variables : chosen !== null && chosen.from === current ? chosen.mode : current;
  const keepFixed = shown === "computer";

  return (
    <>
      <fieldset className="py-4" disabled={autostart.isPending}>
        <legend className="font-medium">Start sharing</legend>
        <p className="text-sm text-muted">Pick one. You can always start or stop it yourself.</p>
        <div className="mt-3 flex flex-col gap-2">
          {MODES.map(({ mode, title, note }) => (
            <label key={mode} className="grid cursor-pointer grid-cols-[auto_1fr] items-start gap-x-3 rounded-lg border border-line/70 bg-surface/50 p-3 transition-colors duration-(--ti-motion-fast) hover:bg-accent/10 has-checked:border-accent has-checked:bg-accent/10 has-focus-visible:outline-2 has-focus-visible:outline-offset-2 has-focus-visible:outline-accent has-disabled:cursor-default">
              <input
                type="radio"
                name={group}
                value={mode}
                checked={shown === mode}
                onChange={() => { choose.mutate(mode); }}
                className="mt-1 size-4 shrink-0 accent-accent"
              />
              <span className="font-medium">{title}</span>
              <span className="col-start-2 text-sm text-muted">{note}</span>
            </label>
          ))}
        </div>
        <FormError message={message(choose.error) ?? message(autostart.error)} />
      </fieldset>
      <div className="py-4">
        <SwitchField
          label="Keep sharing when TiDani closes"
          description={keepFixed ? "Always on while sharing starts with this computer" : "Your workspace can still use these files after you close the window"}
          checked={keepFixed ? true : keep.isPending ? keep.variables : (status?.keepSharing ?? true)}
          disabled={keepFixed}
          onCheckedChange={(on) => { keep.mutate(on); }}
        />
        <FormError message={message(keep.error)} />
      </div>
    </>
  );
}
