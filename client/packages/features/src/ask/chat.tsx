// One conversation: its turns, then the composer. Each answer shows how far it has got (the
// latest progress step, then the text as it streams), then its sources and which computers
// answered, or why it didn't finish (the server's message, as is). The sources are a line under
// the answer that opens into chips, and a drawer the layout holds (sources.tsx).

import { ApiError } from "@tidani/api";
import { Button, EmptyState, Skeleton, Status } from "@tidani/ui";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { CalendarClock, Check, FileSearch, ListChecks, type LucideIcon } from "lucide-react";
import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type MouseEvent } from "react";

import { useApi, usePlatform } from "../client";
import { Composer } from "./composer";
import { useAsk, useComputers, useConversations, useLiveTurns } from "./context";
import { Illustration } from "./illustration";
import { SourcesRow } from "./sources";
import { historyKeys, NEW, turnsOf, type Turn } from "./store";

// Markdown and maths are most of the app's code, and only answers need them.
const AnswerText = lazy(() => import("./answer").then((m) => ({ default: m.AnswerText })));

const SUGGESTIONS: readonly { readonly text: string; readonly icon: LucideIcon }[] = [
  { text: "What changed in our latest plan?", icon: FileSearch },
  { text: "Summarize the key points from my recent documents", icon: ListChecks },
  { text: "When are our vendor contracts up for renewal?", icon: CalendarClock },
];

function useOnline(): boolean {
  return useSyncExternalStore(
    (changed) => {
      window.addEventListener("online", changed);
      window.addEventListener("offline", changed);
      return () => {
        window.removeEventListener("online", changed);
        window.removeEventListener("offline", changed);
      };
    },
    () => navigator.onLine,
  );
}

function Answered({ computers }: { computers: readonly string[] }) {
  if (computers.length === 0) return null;
  const n = computers.length;
  return (
    <p className="flex items-center gap-2 px-3 text-sm text-muted">
      <span aria-hidden="true" className="size-1.5 rounded-full bg-ok" />
      {`${String(n)} ${n === 1 ? "computer" : "computers"} answered`}
    </p>
  );
}

/** The person's question, set on the right in a tinted bubble. */
function Question({ children }: { children: string }) {
  return (
    <div className="max-w-[85%] self-end rounded-2xl rounded-ee-md bg-accent/12 px-4 py-3 leading-relaxed wrap-break-word whitespace-pre-wrap sm:max-w-[75%]">
      {children}
    </div>
  );
}

/** Three dots that rise in turn while the answer is on its way (still when motion is reduced). */
function Dots() {
  return (
    <span aria-hidden="true" className="inline-flex items-center gap-1">
      <span className="size-2 rounded-full bg-accent motion-safe:animate-pulse" />
      <span className="size-2 rounded-full bg-accent motion-safe:animate-pulse motion-safe:[animation-delay:200ms]" />
      <span className="size-2 rounded-full bg-accent motion-safe:animate-pulse motion-safe:[animation-delay:400ms]" />
    </span>
  );
}

const FIRST_STEP = "Reading your question";

/** The stage the answer is at, with the earlier stages above it as a short done-list. */
function Progress({ steps }: { steps: readonly string[] }) {
  const all = [FIRST_STEP, ...steps].filter((s, i, a) => s !== a[i - 1]);
  const current = all[all.length - 1] ?? FIRST_STEP;
  const done = all.slice(0, -1).slice(-4);
  return (
    <div className="flex flex-col gap-2">
      {done.length > 0 && (
        <ul aria-label="Done so far" className="flex flex-col gap-1.5">
          {done.map((d, i) => (
            <li key={`${String(i)}-${d}`} className="flex items-center gap-3 text-sm text-muted">
              <Check aria-hidden="true" className="size-4 shrink-0 text-ok" strokeWidth={2} />
              <span className="min-w-0 wrap-break-word">{d}</span>
            </li>
          ))}
        </ul>
      )}
      <div className="flex items-center gap-3">
        <Dots />
        <p aria-live="polite" className="min-w-0 font-bold wrap-break-word">{current}</p>
      </div>
    </div>
  );
}

interface TurnViewProps {
  readonly turn: Turn;
  readonly index: number;
  readonly answeredBy: readonly string[];
  readonly onRetry: (turn: Turn) => void;
  readonly onCite: (index: number, n: number, event: MouseEvent) => void;
  readonly onOpenPanel: (index: number, opener: HTMLElement) => void;
  readonly selected: number | null;
  /** Changes with each citation followed, so the same one opens the row again. */
  readonly selectedAt: number;
}

function TurnView({ turn, index, answeredBy, onRetry, onCite, onOpenPanel, selected, selectedAt }: TurnViewProps) {
  // The chips open when the person says so, or when a citation is followed after that.
  const [chosen, choose] = useState({ open: false, at: 0 });
  const expanded = selected !== null && selectedAt > chosen.at ? true : chosen.open;
  const setExpanded = (open: boolean) => { choose({ open, at: Date.now() }); };
  const { linkHosts } = usePlatform();
  const sourceHref = useCallback((n: number) => `#source-${String(index)}-${String(n)}`, [index]);
  const cite = useCallback((n: number, event: MouseEvent) => { onCite(index, n, event); }, [index, onCite]);
  const sources = turn.sources;

  return (
    <article aria-label={`Question ${String(index + 1)}`} className="flex flex-col gap-4">
      <Question>{turn.question}</Question>

      {turn.status === "asking" && (
        <div className="flex flex-col gap-3 py-1">
          <Progress steps={turn.steps ?? (turn.step === null ? [] : [turn.step])} />
          <div aria-hidden="true" className="flex max-w-md flex-col gap-2.5 pt-1">
            <Skeleton className="w-full" />
            <Skeleton className="w-5/6" />
            <Skeleton className="w-3/5" />
          </div>
        </div>
      )}

      {turn.answer !== "" && (
        <Suspense fallback={<p className="whitespace-pre-wrap">{turn.answer}</p>}>
          <AnswerText text={turn.answer} sources={sources === null ? null : sources.length} sourceHref={sourceHref} linkHosts={linkHosts} onCite={cite} />
        </Suspense>
      )}

      {turn.status === "done" && sources !== null && sources.length > 0 && (
        <SourcesRow
          turn={index}
          sources={sources}
          selected={selected}
          expanded={expanded}
          onExpandedChange={setExpanded}
          onOpenPanel={(event) => { onOpenPanel(index, event.currentTarget); }}
        />
      )}
      {turn.status === "done" && <Answered computers={answeredBy} />}

      {turn.status === "stopped" && <p className="text-sm text-muted">{turn.answer === "" ? "You stopped this question." : "You stopped this answer."}</p>}

      {turn.status === "failed" && (
        <div role="alert" className="flex flex-col items-start gap-2.5 rounded-xl glass-strong border-s-4 border-s-err p-5">
          <p className="font-bold text-err">That answer didn't finish</p>
          <p className="text-muted">{turn.problem}</p>
          {turn.retry !== null && (
            <Button variant="primary" onClick={() => { onRetry(turn); }}>
              Try again
            </Button>
          )}
        </div>
      )}
    </article>
  );
}

export function ChatPage({ conversationId }: { conversationId?: string }) {
  const api = useApi();
  const { store, options, sources: panel } = useAsk();
  const key = conversationId ?? NEW;
  const live = useLiveTurns(key);
  const online = useOnline();
  const computers = useComputers();
  const conversations = useConversations();
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const [draft, setDraft] = useState("");
  const [focus, setFocus] = useState<{ turn: number; n: number; at: number } | null>(null);

  const history = useQuery({
    queryKey: historyKeys.messages(conversationId ?? ""),
    queryFn: () => api.history.messages(conversationId ?? ""),
    enabled: conversationId !== undefined,
  });
  const kept = useMemo(() => (conversationId === undefined ? [] : turnsOf(history.data ?? [])), [conversationId, history.data]);
  const turns = useMemo(() => [...kept, ...live], [kept, live]);
  const answering = store.busy(key);
  const title = conversations.data?.find((c) => c.id === conversationId)?.title;

  // A new question's turn comes into view; a streaming answer is followed while the reader is
  // at the bottom.
  const last = turns.at(-1);
  const lastKey = last?.key;
  useEffect(() => {
    if (lastKey === undefined || !lastKey.startsWith("live-")) return;
    document.querySelector(`[data-turn="${lastKey}"]`)?.scrollIntoView({ block: "start" });
  }, [lastKey]);
  // Only an answer streaming in now: opening a conversation leaves the page where it starts.
  const lastAnswer = lastKey?.startsWith("live-") === true ? last?.answer : undefined;
  useEffect(() => {
    if (lastAnswer === undefined) return;
    const atBottom = window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 160;
    if (atBottom) window.scrollTo({ top: document.documentElement.scrollHeight });
  }, [lastAnswer]);

  const send = (prompt: string) => {
    store.ask(key, prompt, options);
  };
  const retry = (turn: Turn) => {
    if (turn.retry !== null) store.ask(key, turn.question, turn.retry);
  };
  const viewOf = useCallback(
    (turn: number, selected: number | null) => {
      const found = turns[turn]?.sources;
      return found === null || found === undefined || found.length === 0 ? null : { turn, sources: found, selected };
    },
    [turns],
  );
  // Citations keep one handler for good, or their links would be remade (and lose focus) each
  // time the drawer or the turns change.
  const current = useRef({ panel, viewOf });
  useEffect(() => { current.current = { panel, viewOf }; });
  // A citation opens the drawer at its document and marks it; the row under the answer opens too.
  const cite = useCallback((turn: number, n: number, event: MouseEvent) => {
    event.preventDefault();
    setFocus({ turn, n, at: Date.now() });
    const { panel: drawer, viewOf: view } = current.current;
    const found = view(turn, n);
    const target = event.target;
    if (found !== null) drawer.open(found, target instanceof Element ? target.closest<HTMLElement>("a") : null);
  }, []);
  const openPanel = useCallback((turn: number, opener: HTMLElement) => {
    const { panel: drawer, viewOf: view } = current.current;
    const found = view(turn, null);
    if (found !== null) drawer.open(found, opener);
  }, []);

  // Another conversation, or leaving Ask: its drawer goes with it.
  const { close: closePanel } = panel;
  useEffect(() => closePanel, [conversationId, closePanel]);

  let body;
  if (conversationId !== undefined && history.isPending) {
    body = (
      <div role="status" className="flex flex-col gap-4">
        <span className="sr-only">Loading this conversation</span>
        <Skeleton className="ms-auto w-1/2" />
        <Skeleton className="w-full" />
        <Skeleton className="w-5/6" />
      </div>
    );
  } else if (conversationId !== undefined && history.isError) {
    const gone = history.error instanceof ApiError && history.error.status === 404;
    body = (
      <EmptyState
        title={gone ? "This conversation isn't here" : "This conversation didn't load"}
        action={
          gone ? (
            <Button asChild variant="primary">
              <Link to="/ask">Ask a new question</Link>
            </Button>
          ) : (
            <Button variant="primary" onClick={() => { void history.refetch(); }}>Try again</Button>
          )
        }
      >
        {gone ? "It may have been deleted." : "Check your connection, then try again."}
      </EmptyState>
    );
  } else if (turns.length === 0) {
    const none = computers.isSuccess && computers.data.length === 0;
    body = none ? (
      <EmptyState illustration={<Illustration name="no-nodes" />} title="Connect your first computer">
        Install TiDani on a computer that holds your files, and it can start answering.
      </EmptyState>
    ) : (
      <section className="flex flex-col items-center gap-3 pt-2 text-center">
        <Illustration name="no-chats" />
        <h2 className="text-3xl font-bold tracking-tight text-balance sm:text-4xl">Ask your first question</h2>
        <p className="max-w-[44ch] text-lg text-balance text-muted">
          Ask about anything in your company's files. TiDani answers from the computers you can use, and shows where each answer came from.
        </p>
      </section>
    );
    if (!none) {
      body = (
        <div className="my-auto flex flex-col gap-10">
          {body}
          <div className="flex flex-col gap-3">
            <p aria-hidden="true" className="text-center text-xs font-bold tracking-wider text-muted uppercase">Try asking</p>
            <ul aria-label="Questions to try" className="grid grid-cols-1 gap-3 sm:grid-cols-3">
              {SUGGESTIONS.map(({ text, icon: Icon }) => (
                <li key={text} className="min-w-0">
                  <button
                    type="button"
                    className="group glass lift flex h-full min-h-11 w-full cursor-pointer flex-col items-start gap-3 rounded-xl p-4 text-start hover:border-accent/50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"
                    onClick={() => {
                      setDraft(text);
                      inputRef.current?.focus();
                    }}
                  >
                    <span aria-hidden="true" className="grid size-9 place-items-center rounded-lg bg-accent/12 text-accent transition-colors group-hover:bg-accent group-hover:text-on-accent">
                      <Icon className="size-4.5" strokeWidth={1.75} />
                    </span>
                    <span className="font-medium text-balance">{text}</span>
                  </button>
                </li>
              ))}
            </ul>
          </div>
        </div>
      );
    }
  } else {
    body = turns.map((turn, i) => (
      <div key={turn.key} data-turn={turn.key} className="scroll-mt-20">
        <TurnView
          turn={turn}
          index={i}
          answeredBy={store.answeredBy(turn.key)}
          onRetry={retry}
          onCite={cite}
          selected={focus?.turn === i ? focus.n : null}
          selectedAt={focus?.turn === i ? focus.at : 0}
          onOpenPanel={openPanel}
        />
      </div>
    ));
  }

  return (
    <div className="flex min-w-0 grow flex-col">
      <h1 className="sr-only">{title ?? (conversationId === undefined ? "New conversation" : "Conversation")}</h1>
      <section aria-label="Conversation" className="mx-auto flex w-full max-w-184 grow flex-col gap-10 px-4 py-6 md:px-8 md:py-10">
        {body}
      </section>
      {!online && (
        <div role="status" className="mx-auto flex w-full max-w-184 items-center gap-3 px-4 md:px-8">
          <Status tone="warn">You're offline. TiDani will reconnect when your internet is back.</Status>
        </div>
      )}
      <Composer
        draft={draft}
        setDraft={setDraft}
        onSend={send}
        onStop={() => { store.stop(key); }}
        answering={answering}
        inputRef={inputRef}
      />
    </div>
  );
}
