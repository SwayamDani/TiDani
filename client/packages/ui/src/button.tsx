import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";
import type { ButtonHTMLAttributes, ReactNode, Ref } from "react";

import { cn } from "./cn";

export const buttonStyles = cva(
  "lift inline-flex min-h-11 cursor-pointer items-center justify-center gap-2 rounded-md px-5 text-sm font-bold no-underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent disabled:pointer-events-none disabled:opacity-50",
  {
    variants: {
      variant: {
        primary: "sheen bg-accent text-on-accent shadow-raised hover:brightness-110 active:brightness-95",
        secondary: "border border-line/80 bg-surface/70 text-fg shadow-raised hover:border-accent/50 hover:bg-accent/10",
        ghost: "text-muted hover:bg-accent/10 hover:text-fg",
        danger: "border border-line/80 bg-surface/70 text-err hover:border-err/50 hover:bg-err/10",
      },
    },
    defaultVariants: { variant: "secondary" },
  },
);

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement>, VariantProps<typeof buttonStyles> {
  /** Render the single child (a link, say) with the button's look instead of a <button>. */
  asChild?: boolean;
  ref?: Ref<HTMLButtonElement>;
}

export function Button({ asChild = false, variant, className, type, ...props }: ButtonProps) {
  if (asChild) return <Slot className={cn(buttonStyles({ variant }), className)} {...props} />;
  return <button type={type ?? "button"} className={cn(buttonStyles({ variant }), className)} {...props} />;
}

export interface IconButtonProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, "aria-label" | "children"> {
  /** What the button does, read out by screen readers. Required: the button has no visible text. */
  label: string;
  icon: ReactNode;
  variant?: VariantProps<typeof buttonStyles>["variant"];
  ref?: Ref<HTMLButtonElement>;
}

export function IconButton({ label, icon, variant = "ghost", className, type, ...props }: IconButtonProps) {
  return (
    <button type={type ?? "button"} aria-label={label} title={label} className={cn(buttonStyles({ variant }), "w-11 px-0", className)} {...props}>
      {icon}
    </button>
  );
}
