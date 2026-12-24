import darkLogo from "../../../../brand/logos/logo-dark.svg";
import lightLogo from "../../../../brand/logos/logo-light.svg";
import { cn } from "./cn";

/**
 * The mark's geometry on its 48 grid, as brand/src/build.mjs draws it. Below 32 px the heavier
 * small version is used. A test checks these against the brand files.
 */
export const MARK = {
  regular: { x1: 10, x2: 38, top: 12, bottom: 38, r: 6, stroke: 4.5 },
  small: { x1: 9, x2: 39, top: 11, bottom: 39, r: 7.5, stroke: 6.5 },
} as const;

export interface MarkProps {
  /** Pixel size. */
  size?: number;
  /** Screen-reader name; leave unset where it sits beside the word TiDani. */
  label?: string;
  className?: string;
}

/** The mark in the current text colour (the accent by default). */
export function Mark({ size = 24, label, className }: MarkProps) {
  const g = size < 32 ? MARK.small : MARK.regular;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 48 48"
      className={cn("shrink-0 text-accent", className)}
      {...(label === undefined ? { "aria-hidden": true } : { role: "img", "aria-label": label })}
    >
      <path d={`M${String(g.x1)} ${String(g.top)}H${String(g.x2)}M24 ${String(g.top)}V${String(g.bottom)}`} fill="none" stroke="currentColor" strokeWidth={g.stroke} strokeLinecap="round" />
      <circle cx={g.x1} cy={g.top} r={g.r} fill="currentColor" />
      <circle cx={g.x2} cy={g.top} r={g.r} fill="currentColor" />
      <circle cx={24} cy={g.bottom} r={g.r} fill="currentColor" />
    </svg>
  );
}

/** The full logo, switching between its light and dark files with the theme. Size it with a height class. */
export function Logo({ className }: { className?: string }) {
  return (
    <span className="inline-flex">
      <img src={lightLogo} alt="TiDani" className={cn("block h-8 w-auto dark:hidden", className)} />
      <img src={darkLogo} alt="TiDani" className={cn("hidden h-8 w-auto dark:block", className)} />
    </span>
  );
}
