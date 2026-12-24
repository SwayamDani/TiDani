import { clsx, type ClassValue } from "clsx";
import { extendTailwindMerge } from "tailwind-merge";

// The brand's shadow names aren't Tailwind's, so tell the merger they're shadows, not colours.
const merge = extendTailwindMerge({ extend: { theme: { shadow: ["raised", "overlay"] } } });

/** Join class names, later Tailwind classes winning over earlier ones. */
export function cn(...values: ClassValue[]): string {
  return merge(clsx(values));
}
