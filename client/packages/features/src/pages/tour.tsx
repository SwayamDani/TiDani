// A short tutorial after the first computer setup (or after skipping it): how to ask, where the
// answers come from, where the files are managed, and how this computer's sharing is controlled.
// Shown once per account on this device, and skippable at every step.

import { Button, Card, Logo, cn } from "@tidani/ui";
import { useNavigate } from "@tanstack/react-router";
import { FolderClosed, MessageSquare, Monitor, Quote, type LucideIcon } from "lucide-react";
import { useState } from "react";

import { useMe } from "../account";
import { useThisComputer } from "../computer/context";
import { markTourSeen } from "../first-run";

interface Stop {
  readonly icon: LucideIcon;
  readonly title: string;
  readonly body: readonly string[];
}

const STOPS: readonly Stop[] = [
  {
    icon: MessageSquare,
    title: "Ask in plain words",
    body: [
      "Type a question in Ask, the way you would ask a colleague. TiDani answers from the files your workspace shares, and shows where each answer came from.",
      "Turn on Deep search for harder questions: it follows up on what it finds, so it is slower (up to five minutes) and more thorough.",
    ],
  },
  {
    icon: Quote,
    title: "Check the sources",
    body: [
      "Numbers like [1] in an answer point to the file it used. Press one to open the Sources panel beside the answer.",
      "Under every answer, the Sources row lists the files and which computer they are on.",
    ],
  },
  {
    icon: FolderClosed,
    title: "Manage what is shared",
    body: [
      "Knowledge is where the workspace's computers and folders live, and where you set who may read what.",
      "Files stay on the computer that shares them. TiDani reads them there and only sends the parts an answer needs, to people allowed to see them.",
    ],
  },
  {
    icon: Monitor,
    title: "Choose when this computer shares",
    body: [
      "In Settings, under This computer, pick when sharing starts: with the computer, when you open TiDani, or only when you start it. You can start and stop it yourself at any time.",
      "The sidebar shows whether this computer is online. Your conversations are kept in the sidebar too, and the + starts a new one.",
    ],
  },
];

export function TourPage() {
  const me = useMe();
  const navigate = useNavigate();
  const computer = useThisComputer();
  const [at, setAt] = useState(0);
  const stops = computer === null ? STOPS.filter((s) => s.icon !== Monitor) : STOPS;
  const stop = stops[at] ?? stops[0];
  if (stop === undefined) return null;
  const Icon = stop.icon;
  const last = at === stops.length - 1;

  const finish = () => {
    markTourSeen(me.email);
    void navigate({ to: "/ask" });
  };

  return (
    <div className="flex min-h-dvh justify-center bg-bg px-4 py-10 text-fg md:px-6 md:py-14">
      <main id="main" className="flex w-full max-w-[720px] flex-col gap-7">
        <div className="flex items-center justify-between gap-3">
          <Logo />
          <Button variant="ghost" onClick={finish}>Skip tutorial</Button>
        </div>
        <ol aria-label="Tutorial steps" className="flex gap-2">
          {stops.map((s, i) => (
            <li
              key={s.title}
              {...(i === at ? { "aria-current": "step" as const } : {})}
              className={cn("h-1.5 grow rounded-full transition-colors duration-(--ti-motion-fast)", i <= at ? "bg-accent" : "bg-line")}
            >
              <span className="sr-only">{`Step ${String(i + 1)}: ${s.title}${i === at ? " (current)" : ""}`}</span>
            </li>
          ))}
        </ol>
        <Card className="gap-5 p-6 md:p-8">
          <span aria-hidden="true" className="grid size-12 place-items-center rounded-xl bg-accent/12 text-accent">
            <Icon className="size-6" strokeWidth={1.75} />
          </span>
          <div className="flex flex-col gap-3">
            <p className="text-sm font-bold tracking-wider text-muted uppercase">{`Step ${String(at + 1)} of ${String(stops.length)}`}</p>
            <h1 className="text-2xl font-bold text-balance">{stop.title}</h1>
            {stop.body.map((text) => <p key={text} className="text-muted">{text}</p>)}
          </div>
        </Card>
        <div className="flex flex-wrap justify-between gap-3">
          <Button disabled={at === 0} onClick={() => { setAt(at - 1); }}>Back</Button>
          <Button variant="primary" onClick={last ? finish : () => { setAt(at + 1); }}>{last ? "Start asking" : "Next"}</Button>
        </div>
      </main>
    </div>
  );
}
