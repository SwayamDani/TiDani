// Where a question is written (cloud/api/frontend.md, Sending a question, and Limits). Enter
// sends and Shift+Enter starts a new line; a counter shows from 80% of the limit and Send is off
// past it. While an answer streams and the box is empty, Send becomes Stop. A question can be
// spoken (voice.tsx). Deep search and which computers to ask stay set from one question to the
// next.

import { MAX_NODES_PER_QUESTION, MAX_PROMPT_CHARS } from "@tidani/api";
import { Button, CheckboxField, Dialog, DialogClose, DialogContent, IconButton, Status, cn } from "@tidani/ui";
import { ArrowUp, Monitor, Sparkles, Square } from "lucide-react";
import { useEffect, useId, useRef, useState, type KeyboardEvent, type RefObject } from "react";

import { useAsk, useComputers } from "./context";
import { VoiceButton } from "./voice";

/** Show the counter from here (web-ui/lib/limits.ts: PROMPT_COUNTER_FROM). */
export const PROMPT_COUNTER_FROM = Math.floor(MAX_PROMPT_CHARS * 0.8);
const MAX_HEIGHT_PX = 200;

/** The small toggles under the box: a pill that is quiet until it is on. */
const PILL = "gap-1.5 rounded-full border border-line/60 px-3 font-medium sm:px-3.5";

function ComputersPicker() {
  const { options, setOptions } = useAsk();
  const computers = useComputers();
  const [shown, setShown] = useState(false);
  const [picked, setPicked] = useState<readonly string[]>([]);
  const chosen = options.computers;
  const label = chosen === undefined ? "All computers" : `${String(chosen.length)} ${chosen.length === 1 ? "computer" : "computers"}`;
  const list = computers.data ?? [];

  return (
    <Dialog
      open={shown}
      onOpenChange={(next) => {
        setShown(next);
        if (next) setPicked(chosen ?? []);
      }}
    >
      <Button variant="ghost" aria-haspopup="dialog" onClick={() => { setShown(true); }} className={PILL}>
        <Monitor aria-hidden="true" className="size-4 max-sm:hidden" strokeWidth={1.75} />
        {label}
      </Button>
      <DialogContent
        title="Which computers to ask"
        description="Ask every computer you can use, or only some of them."
        footer={
          <>
            <Button onClick={() => { setOptions({ deep: options.deep }); setShown(false); }}>Ask all of them</Button>
            <DialogClose asChild>
              <Button>Cancel</Button>
            </DialogClose>
            <Button
              variant="primary"
              disabled={picked.length === 0 || picked.length > MAX_NODES_PER_QUESTION}
              onClick={() => {
                setOptions({ ...options, computers: picked });
                setShown(false);
              }}
            >
              Ask these
            </Button>
          </>
        }
      >
        {computers.isPending && <p role="status" className="text-muted">Loading your computers</p>}
        {computers.isError && <p role="alert" className="text-err">Your computers didn't load. Close this and try again.</p>}
        {computers.isSuccess && list.length === 0 && <p className="text-muted">There are no computers you can ask yet.</p>}
        <ul className="flex flex-col gap-1">
          {list.map((c) => (
            <li key={c.name}>
              <CheckboxField
                label={c.name}
                description={<Status tone={c.status === "online" ? "ok" : "off"}>{c.status === "online" ? "Online" : "Offline"}</Status>}
                checked={picked.includes(c.name)}
                onCheckedChange={(on) => { setPicked(on ? [...picked, c.name] : picked.filter((n) => n !== c.name)); }}
              />
            </li>
          ))}
        </ul>
      </DialogContent>
    </Dialog>
  );
}

export interface ComposerProps {
  readonly draft: string;
  readonly setDraft: (draft: string) => void;
  /** Send the question; the composer empties itself. */
  readonly onSend: (prompt: string) => void;
  readonly onStop: () => void;
  readonly answering: boolean;
  readonly inputRef: RefObject<HTMLTextAreaElement | null>;
}

export function Composer({ draft, setDraft, onSend, onStop, answering, inputRef }: ComposerProps) {
  const { options, setOptions } = useAsk();
  const counterId = useId();
  const composing = useRef(false);
  const length = draft.length;
  const tooLong = length > MAX_PROMPT_CHARS;
  const empty = draft.trim() === "";
  const stop = answering && empty;

  // The box grows with what is written, up to a point.
  useEffect(() => {
    const box = inputRef.current;
    if (box === null) return;
    box.style.height = "auto";
    box.style.height = `${String(Math.min(box.scrollHeight, MAX_HEIGHT_PX))}px`;
  }, [draft, inputRef]);

  const send = () => {
    if (empty || tooLong) return;
    onSend(draft.trim());
    setDraft("");
  };
  const submit = (event: { preventDefault(): void }) => {
    event.preventDefault();
    if (stop) onStop();
    else send();
  };
  const keys = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.shiftKey && !composing.current && !event.nativeEvent.isComposing) {
      event.preventDefault();
      send();
    }
  };

  const off = "disabled:bg-raised disabled:text-muted disabled:opacity-100 disabled:shadow-none";

  return (
    <form onSubmit={submit} className="pointer-events-none sticky bottom-0 z-10 px-3 pt-4 pb-3 md:px-8 md:pb-5">
      <div className="mx-auto w-full max-w-184">
        <div className="pointer-events-auto flex flex-col rounded-3xl glass-strong transition-[border-color,box-shadow] duration-(--ti-motion-fast) hover:border-accent/40 focus-within:border-accent focus-within:ring-4 focus-within:ring-accent/15">
          <label htmlFor={`${counterId}-q`} className="sr-only">Your question</label>
          <textarea
            id={`${counterId}-q`}
            ref={inputRef}
            rows={1}
            value={draft}
            placeholder="Ask about your company's files"
            aria-describedby={length >= PROMPT_COUNTER_FROM ? counterId : undefined}
            aria-invalid={tooLong ? true : undefined}
            onChange={(e) => { setDraft(e.target.value); }}
            onKeyDown={keys}
            onCompositionStart={() => { composing.current = true; }}
            onCompositionEnd={() => { composing.current = false; }}
            className="mt-1.5 min-h-12 min-w-0 resize-none bg-transparent px-4 py-3 text-base leading-6 text-fg outline-none placeholder:text-muted"
          />
          <div className="flex flex-wrap items-center gap-x-1 gap-y-1 px-2 pb-2 sm:gap-x-1.5">
            <Button
              variant="ghost"
              aria-pressed={options.deep}
              onClick={() => { setOptions({ ...options, deep: !options.deep }); }}
              className={cn(PILL, options.deep && "border-accent/40 bg-accent/12 text-accent hover:bg-accent/20 hover:text-accent")}
            >
              <Sparkles aria-hidden="true" className="size-4 max-sm:hidden" strokeWidth={1.75} />
              Deep search
            </Button>
            <ComputersPicker />
            <span className="grow" />
            {length >= PROMPT_COUNTER_FROM && (
              <span id={counterId} className={cn("px-2 text-sm", tooLong ? "font-medium text-err" : "text-muted")}>
                {tooLong ? `Too long: ${length.toLocaleString()} of ${MAX_PROMPT_CHARS.toLocaleString()} characters` : `${length.toLocaleString()} of ${MAX_PROMPT_CHARS.toLocaleString()} characters`}
              </span>
            )}
            <VoiceButton
              onText={(text) => {
                setDraft(draft.trim() === "" ? text : `${draft.trimEnd()} ${text}`);
                inputRef.current?.focus();
              }}
            />
            {stop ? (
              <IconButton type="submit" variant="primary" label="Stop the answer" className="rounded-xl" icon={<Square aria-hidden="true" className="size-4 fill-current" strokeWidth={1.75} />} />
            ) : (
              <>
                <IconButton type="submit" variant="primary" label="Send" disabled={empty || tooLong} className={cn("rounded-xl md:hidden", off)} icon={<ArrowUp aria-hidden="true" strokeWidth={2.25} />} />
                <Button type="submit" variant="primary" disabled={empty || tooLong} className={cn("hidden rounded-xl md:inline-flex", off)}>
                  Send
                  <ArrowUp aria-hidden="true" className="size-4" strokeWidth={2.25} />
                </Button>
              </>
            )}
          </div>
        </div>
        {options.deep && <p className="pointer-events-auto px-3 pt-2 text-xs text-muted">Deep search follows up on what it finds: slower, up to five minutes, and more thorough.</p>}
      </div>
    </form>
  );
}
