// The person's conversations, newest first: in the panel the Ask page opens (layout.tsx). Search
// looks in each one's title and first message, here in the page (cloud/api/frontend.md, History:
// a person's own conversations only).

import type { Conversation } from "@tidani/api";
import { Button, Dialog, DialogClose, DialogContent, IconButton, SearchField, Skeleton, TextField, cn } from "@tidani/ui";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import { Ellipsis } from "lucide-react";
import { useState, type ReactNode } from "react";

import { useApi } from "../client";
import { useConversations } from "./context";
import { historyKeys } from "./store";

const MAX_TITLE = 200;
const DAY = 24 * 60 * 60 * 1000;

/** `text` with each match of `query` marked. */
function Marked({ text, query }: { text: string; query: string }): ReactNode {
  if (query === "") return text;
  const parts: ReactNode[] = [];
  const lower = text.toLowerCase();
  const q = query.toLowerCase();
  let at = 0;
  for (let found = lower.indexOf(q); found !== -1; found = lower.indexOf(q, at)) {
    if (found > at) parts.push(text.slice(at, found));
    parts.push(<mark key={found} className="rounded-xs bg-second/35 px-0.5 text-fg">{text.slice(found, found + q.length)}</mark>);
    at = found + q.length;
  }
  parts.push(text.slice(at));
  return parts;
}

function group(updated: string, now: number): "Today" | "Previous 7 days" | "Earlier" {
  const age = now - Date.parse(updated);
  if (age < DAY && new Date(updated).toDateString() === new Date(now).toDateString()) return "Today";
  return age < 7 * DAY ? "Previous 7 days" : "Earlier";
}

function when(updated: string): string {
  return new Date(updated).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

/** Rename or delete one conversation. */
function Options({ conversation }: { conversation: Conversation }) {
  const api = useApi();
  const queries = useQueryClient();
  const navigate = useNavigate();
  const open = useParams({ strict: false }).conversationId;
  const [shown, setShown] = useState(false);
  const [title, setTitle] = useState(conversation.title);
  const [deleting, setDeleting] = useState(false);

  const rename = useMutation({
    mutationFn: () => api.history.rename(conversation.id, title.trim()),
    onSuccess: async () => {
      await queries.invalidateQueries({ queryKey: historyKeys.conversations });
      setShown(false);
    },
  });
  const remove = useMutation({
    mutationFn: () => api.history.remove(conversation.id),
    onSuccess: async () => {
      setShown(false);
      queries.removeQueries({ queryKey: historyKeys.messages(conversation.id) });
      await queries.invalidateQueries({ queryKey: historyKeys.conversations });
      if (open === conversation.id) await navigate({ to: "/ask" });
    },
  });
  const trimmed = title.trim();
  const titleError = trimmed === "" ? "Give it a title." : trimmed.length > MAX_TITLE ? `Keep it to ${String(MAX_TITLE)} characters.` : undefined;
  const failed = rename.isError || remove.isError ? "That didn't work. Try again." : undefined;

  return (
    <Dialog
      open={shown}
      onOpenChange={(next) => {
        setShown(next);
        if (next) {
          setTitle(conversation.title);
          setDeleting(false);
          rename.reset();
          remove.reset();
        }
      }}
    >
      <IconButton
        label={`Options for ${conversation.title}`}
        icon={<Ellipsis aria-hidden="true" strokeWidth={1.75} />}
        onClick={() => { setShown(true); }}
        className="absolute inset-e-1.5 top-1/2 size-7 min-h-0 w-7 -translate-y-1/2 rounded-md bg-surface hover:bg-surface opacity-0 [&_svg]:size-4 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:opacity-100"
      />
      {deleting ? (
        <DialogContent
          title="Delete this conversation?"
          description={`"${conversation.title}" and its answers go for good.`}
          footer={
            <>
              <Button onClick={() => { setDeleting(false); }}>Keep it</Button>
              <Button variant="danger" disabled={remove.isPending} onClick={() => { remove.mutate(); }}>
                Delete
              </Button>
            </>
          }
        >
          {failed !== undefined && <p role="alert" className="text-err">{failed}</p>}
        </DialogContent>
      ) : (
        <DialogContent
          title="Conversation"
          footer={
            <>
              <Button variant="danger" className="me-auto" onClick={() => { setDeleting(true); }}>
                Delete
              </Button>
              <DialogClose asChild>
                <Button>Cancel</Button>
              </DialogClose>
              <Button variant="primary" disabled={titleError !== undefined || rename.isPending} onClick={() => { rename.mutate(); }}>
                Save
              </Button>
            </>
          }
        >
          <TextField label="Title" value={title} maxLength={MAX_TITLE} onChange={(e) => { setTitle(e.target.value); }} {...(titleError === undefined ? {} : { error: titleError })} />
          {failed !== undefined && <p role="alert" className="text-err">{failed}</p>}
        </DialogContent>
      )}
    </Dialog>
  );
}

export function ConversationList({ onNavigate, className }: { onNavigate?: () => void; className?: string }) {
  const conversations = useConversations();
  const open = useParams({ strict: false }).conversationId;
  const [query, setQuery] = useState("");
  const q = query.trim();
  const close = onNavigate === undefined ? {} : { onClick: onNavigate };

  let body: ReactNode;
  if (conversations.isPending) {
    body = (
      <div role="status" className="flex flex-col gap-3 px-3 py-2">
        <span className="sr-only">Loading your conversations</span>
        <Skeleton className="w-4/5" />
        <Skeleton className="w-3/5" />
        <Skeleton className="w-2/3" />
      </div>
    );
  } else if (conversations.isError) {
    body = (
      <div role="alert" className="flex flex-col items-start gap-2 px-3 py-2 text-sm">
        <p className="text-muted">Your conversations didn't load.</p>
        <Button onClick={() => { void conversations.refetch(); }}>Try again</Button>
      </div>
    );
  } else {
    const all = conversations.data;
    const lower = q.toLowerCase();
    const shown = q === "" ? all : all.filter((c) => c.title.toLowerCase().includes(lower) || c.preview.toLowerCase().includes(lower));
    // "Today" as of when the list came.
    const now = conversations.dataUpdatedAt;
    const groups = new Map<string, Conversation[]>();
    for (const c of shown) {
      const name = group(c.updated_at, now);
      groups.set(name, [...(groups.get(name) ?? []), c]);
    }
    body = (
      <>
        {q !== "" && (
          <p role="status" className="px-3 text-sm text-muted">
            {shown.length === 0 ? `No conversations match "${q}"` : `${String(shown.length)} ${shown.length === 1 ? "conversation matches" : "conversations match"} "${q}"`}
          </p>
        )}
        {all.length === 0 && <p className="px-3 text-sm text-muted">Your questions and their answers will be kept here.</p>}
        {[...groups].map(([name, items]) => (
          <section key={name} aria-label={name} className="flex flex-col gap-0.5">
            <h3 className="px-3 pt-3 pb-1 text-xs font-bold tracking-wider text-muted uppercase">{name}</h3>
            <ul className="flex flex-col gap-0.5">
              {items.map((c) => (
                <li key={c.id} className="group relative">
                  <Link
                    to="/ask/$conversationId"
                    params={{ conversationId: c.id }}
                    {...close}
                    aria-current={open === c.id ? "page" : undefined}
                    className="relative flex min-h-11 min-w-0 flex-col justify-center rounded-lg px-3 py-1.5 text-sm text-muted no-underline transition-[color,background-color,transform] duration-(--ti-motion-fast) hover:bg-accent/10 hover:text-fg motion-safe:active:scale-[0.98] focus-visible:outline-2 focus-visible:outline-accent aria-[current=page]:bg-accent/12 aria-[current=page]:font-bold aria-[current=page]:text-fg aria-[current=page]:before:absolute aria-[current=page]:before:inset-y-2.5 aria-[current=page]:before:inset-s-0 aria-[current=page]:before:w-1 aria-[current=page]:before:rounded-full aria-[current=page]:before:bg-accent [@media(hover:none)]:pe-11"
                  >
                    <span className="truncate">
                      <Marked text={c.title} query={q} />
                    </span>
                    {q !== "" && c.preview !== "" && (
                      <span className="truncate text-xs text-muted">
                        <Marked text={c.preview} query={q} />
                      </span>
                    )}
                    <span className="sr-only">, {when(c.updated_at)}</span>
                  </Link>
                  <Options conversation={c} />
                </li>
              ))}
            </ul>
          </section>
        ))}
      </>
    );
  }

  return (
    <div className={cn("flex min-h-0 flex-col gap-1", className)}>
      <SearchField label="Search conversations" placeholder="Search conversations" value={query} onValueChange={setQuery} className="mb-2" />
      {body}
      {q !== "" && <p className="mt-2 border-t border-line px-3 pt-3 text-xs text-muted">Only you can search your conversations. To find something in your company's files, ask a question.</p>}
    </div>
  );
}
