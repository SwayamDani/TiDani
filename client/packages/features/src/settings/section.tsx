// The frame the Settings sections share: a card with a header, then rows of
// "label and description on the left, the control on the right" split by dividers.

import { cn } from "@tidani/ui";
import { useId, type ReactNode } from "react";

export function Section({ title, description, tone = "default", children }: { title: string; description?: string; tone?: "default" | "danger"; children: ReactNode }) {
  const id = useId();
  const danger = tone === "danger";
  return (
    <section
      aria-labelledby={id}
      className={cn(
        "min-w-0 overflow-hidden rounded-lg border bg-surface shadow-raised",
        danger ? "border-err/40" : "border-line/70",
      )}
    >
      <header className={cn("flex flex-col gap-0.5 border-b px-5 py-4 md:px-6", danger ? "border-err/30 bg-[color-mix(in_srgb,var(--color-err)_6%,var(--color-surface))]" : "border-line/70 bg-raised/40")}>
        <h2 id={id} className={cn("text-lg font-bold", danger && "text-err")}>{title}</h2>
        {description !== undefined && <p className="text-sm text-muted">{description}</p>}
      </header>
      <div className="flex flex-col divide-y divide-line/70 px-5 md:px-6">{children}</div>
    </section>
  );
}

export const row = "flex flex-wrap items-center justify-between gap-x-6 gap-y-3 py-4";

/** A row's label and its one-line explanation. */
export function RowText({ title, children }: { title: ReactNode; children?: ReactNode }) {
  return (
    <div className="flex min-w-0 max-w-[60ch] flex-col gap-0.5">
      <strong>{title}</strong>
      {children !== undefined && <span className="text-sm text-muted">{children}</span>}
    </div>
  );
}

/** A success notice, read out when it appears. */
export function Notice({ children }: { children: ReactNode }) {
  return <p role="status" className="text-sm text-ok">{children}</p>;
}
