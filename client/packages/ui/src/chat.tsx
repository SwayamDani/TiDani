import type { ReactNode } from "react";

import { cn } from "./cn";

/** `[n]` in an answer, pointing at its source card once the answer is done. */
export function Citation({ n, href }: { n: number; href?: string }) {
  const text = `[${String(n)}]`;
  const look = "font-mono text-xs font-medium text-accent";
  // While the answer streams its sources aren't known yet, so the number is plain text.
  if (href === undefined) return <span className={look}>{text}</span>;
  return (
    <a href={href} className={cn(look, "no-underline hover:underline")} aria-label={`Source ${String(n)}`}>
      {text}
    </a>
  );
}

export interface SourceCardProps {
  n: number;
  /** The document's path on its computer. */
  path: string;
  /** The computer's name. */
  computer: string;
  /** The anchor citations link to: `source-${n}`. */
  id?: string;
  className?: string;
}

/** One document an answer used. Paths can be long, so they wrap anywhere. */
export function SourceCard({ n, path, computer, id, className }: SourceCardProps) {
  return (
    <div id={id} className={cn("flex min-w-0 flex-col gap-0.5 rounded-lg border border-line bg-surface px-3.5 py-3", className)}>
      <span className="font-mono text-xs font-medium text-accent">[{n}]</span>
      <span className="font-mono text-sm wrap-anywhere">{path}</span>
      <span className="text-sm text-muted">{computer}</span>
    </div>
  );
}

/** The person's question, set on the right. */
export function QuestionBubble({ children }: { children: ReactNode }) {
  return <div className="max-w-[80%] self-end rounded-lg bg-raised px-4 py-2.5 wrap-break-word">{children}</div>;
}
