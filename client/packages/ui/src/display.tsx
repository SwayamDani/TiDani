import { cva, type VariantProps } from "class-variance-authority";
import type { HTMLAttributes, ReactNode, TableHTMLAttributes, TdHTMLAttributes, ThHTMLAttributes } from "react";

import { cn } from "./cn";

/** A panel set apart from the page. */
export function Card({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
  return <div className={cn("flex min-w-0 flex-col gap-3 rounded-lg border border-line/70 bg-surface p-6 shadow-raised", className)} {...props} />;
}

const badgeStyles = cva("inline-flex items-center rounded-full px-2.5 py-0.5 text-sm", {
  variants: {
    tone: {
      neutral: "bg-raised text-fg",
      accent: "bg-accent font-bold text-on-accent",
    },
  },
  defaultVariants: { tone: "neutral" },
});

export interface BadgeProps extends HTMLAttributes<HTMLSpanElement>, VariantProps<typeof badgeStyles> {}

export function Badge({ tone, className, ...props }: BadgeProps) {
  return <span className={cn(badgeStyles({ tone }), className)} {...props} />;
}

const dotTone = { ok: "bg-ok", warn: "bg-warn", err: "bg-err", off: "bg-muted" } as const;
const textTone = { ok: "text-fg", warn: "text-warn", err: "text-err", off: "text-muted" } as const;

export interface StatusProps {
  tone: keyof typeof dotTone;
  /** Always spelled out: colour alone never carries the state. */
  children: ReactNode;
  className?: string;
}

export function Status({ tone, children, className }: StatusProps) {
  return (
    <span className={cn("inline-flex items-center gap-2 text-sm font-medium", textTone[tone], className)}>
      <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", dotTone[tone])} />
      {children}
    </span>
  );
}

/** The first letters of a person's first and last names. */
export function initials(name: string): string {
  const parts = name.trim().split(/\s+/).filter((part) => part !== "");
  const first = parts[0]?.[0] ?? "";
  const last = parts.length > 1 ? (parts[parts.length - 1]?.[0] ?? "") : "";
  return (first + last).toUpperCase();
}

export function Avatar({ name, className }: { name: string; className?: string }) {
  return (
    <span aria-hidden="true" className={cn("grid size-9 shrink-0 place-items-center rounded-full bg-linear-to-br from-raised to-line text-sm font-bold text-accent", className)}>
      {initials(name)}
    </span>
  );
}

/** Loading placeholder. Hidden from screen readers: announce loading with text beside it. */
export function Skeleton({ className }: { className?: string }) {
  return <span aria-hidden="true" className={cn("block h-3 rounded-full bg-raised motion-safe:animate-pulse", className)} />;
}

export interface EmptyStateProps {
  /** A state illustration from brand/illustrations, already sized. */
  illustration?: ReactNode;
  title: ReactNode;
  children?: ReactNode;
  action?: ReactNode;
  className?: string;
}

export function EmptyState({ illustration, title, children, action, className }: EmptyStateProps) {
  return (
    <section className={cn("flex flex-col items-center gap-2.5 px-6 py-8 text-center", className)}>
      {illustration}
      <h2 className="text-lg font-bold text-balance">{title}</h2>
      {children !== undefined && <p className="max-w-[34ch] text-muted">{children}</p>}
      {action !== undefined && <div className="pt-1">{action}</div>}
    </section>
  );
}

/** A table in its own scrolling box, so a wide one never widens the page. */
export function Table({ className, ...props }: TableHTMLAttributes<HTMLTableElement>) {
  return (
    <div className="overflow-x-auto rounded-lg border border-line/70 bg-surface shadow-raised">
      <table className={cn("w-full border-collapse text-left", className)} {...props} />
    </div>
  );
}

export function Th({ className, ...props }: ThHTMLAttributes<HTMLTableCellElement>) {
  return <th scope="col" className={cn("border-b border-line bg-raised/50 px-4 py-3 text-xs font-bold tracking-wide text-muted uppercase", className)} {...props} />;
}

export function Td({ className, ...props }: TdHTMLAttributes<HTMLTableCellElement>) {
  return <td className={cn("border-b border-line/60 px-4 py-3.5 [tr:last-child_&]:border-b-0", className)} {...props} />;
}

/** Text only screen readers get, such as a heading for an icon-only column. */
export function VisuallyHidden({ children }: { children: ReactNode }) {
  return <span className="sr-only">{children}</span>;
}

export interface PageHeaderProps {
  title: ReactNode;
  /** One calm sentence about what the page is for. */
  description?: ReactNode;
  /** The page's main buttons, kept to the right (they wrap under the title when narrow). */
  actions?: ReactNode;
  className?: string;
}

/** The top of a page: its name, what it is for, and its main actions. Every screen starts with one. */
export function PageHeader({ title, description, actions, className }: PageHeaderProps) {
  return (
    <header className={cn("flex flex-wrap items-end justify-between gap-x-6 gap-y-3", className)}>
      <div className="flex min-w-0 flex-col gap-1">
        <h1 className="text-3xl font-bold text-balance">{title}</h1>
        {description !== undefined && <p className="max-w-[60ch] text-muted">{description}</p>}
      </div>
      {actions !== undefined && <div className="flex flex-wrap items-center gap-2">{actions}</div>}
    </header>
  );
}
