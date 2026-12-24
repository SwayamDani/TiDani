import * as DialogPrimitive from "@radix-ui/react-dialog";
import * as TabsPrimitive from "@radix-ui/react-tabs";
import type { ComponentProps, ReactNode } from "react";

import { cn } from "./cn";

export const Dialog = DialogPrimitive.Root;
export const DialogTrigger = DialogPrimitive.Trigger;
export const DialogClose = DialogPrimitive.Close;

export interface DialogContentProps {
  title: ReactNode;
  /** One line under the title; also what screen readers announce with it. */
  description?: ReactNode;
  children?: ReactNode;
  /** The buttons, right-aligned at the bottom. */
  footer?: ReactNode;
  className?: string;
}

export function DialogContent({ title, description, children, footer, className }: DialogContentProps) {
  return (
    <DialogPrimitive.Portal>
      <DialogPrimitive.Overlay className="ti-in-fade fixed inset-0 z-40 bg-fg/40 backdrop-blur-[3px] dark:bg-bg/65" />
      <DialogPrimitive.Content
        {...(description === undefined ? { "aria-describedby": undefined } : {})}
        className={cn(
          "fixed top-1/2 left-1/2 z-50 flex max-h-[calc(100dvh-2rem)] w-[calc(100vw-2rem)] max-w-lg -translate-x-1/2 -translate-y-1/2 flex-col gap-4 overflow-y-auto rounded-xl glass-strong p-7 text-fg focus-visible:outline-none",
          "ti-in-pop",
          className,
        )}
      >
        <div className="flex flex-col gap-1">
          <DialogPrimitive.Title className="text-xl font-bold text-balance">{title}</DialogPrimitive.Title>
          {description !== undefined && <DialogPrimitive.Description className="text-muted">{description}</DialogPrimitive.Description>}
        </div>
        {children}
        {footer !== undefined && <div className="flex flex-wrap justify-end gap-2">{footer}</div>}
      </DialogPrimitive.Content>
    </DialogPrimitive.Portal>
  );
}

export interface SheetContentProps {
  /** Named for screen readers; shown only when `showTitle`. */
  title: string;
  showTitle?: boolean;
  /** Which edge it comes from (the left by default). */
  side?: "left" | "right";
  /** Where focus goes when it closes, for a sheet that has no {@link DialogTrigger} to go back to. */
  onCloseAutoFocus?: (event: Event) => void;
  children?: ReactNode;
  className?: string;
}

/** A glass panel from an edge, over the page: the main menu on narrow screens. Use inside a {@link Dialog}. */
export function SheetContent({ title, showTitle = false, side = "left", onCloseAutoFocus, children, className }: SheetContentProps) {
  return (
    <DialogPrimitive.Portal>
      <DialogPrimitive.Overlay className="ti-in-fade fixed inset-0 z-40 bg-fg/40 backdrop-blur-[3px] dark:bg-bg/65" />
      <DialogPrimitive.Content
        aria-describedby={undefined}
        {...(onCloseAutoFocus === undefined ? {} : { onCloseAutoFocus })}
        className={cn(
          "glass-strong fixed inset-y-2 z-50 flex w-[min(22rem,calc(100vw-1.5rem))] flex-col gap-1 overflow-y-auto rounded-xl p-3 text-fg focus-visible:outline-none",
          side === "left" ? "ti-in-left left-2" : "ti-in-right right-2",
          className,
        )}
      >
        <DialogPrimitive.Title className={showTitle ? "px-2 pb-2 text-lg font-bold" : "sr-only"}>{title}</DialogPrimitive.Title>
        {children}
      </DialogPrimitive.Content>
    </DialogPrimitive.Portal>
  );
}

export const Tabs = TabsPrimitive.Root;
export const TabsContent = TabsPrimitive.Content;

export function TabsList({ className, ...props }: ComponentProps<typeof TabsPrimitive.List>) {
  return <TabsPrimitive.List className={cn("flex flex-wrap gap-5.5 border-b border-line", className)} {...props} />;
}

/** The underline style for a tab, for tabs that are links in the router rather than in-page panels. */
export const tabStyles =
  "inline-flex min-h-11 cursor-pointer items-center rounded-t-md border-b-[3px] border-transparent px-2.5 font-medium text-muted transition-colors duration-(--ti-motion-fast) no-underline hover:bg-accent/10 hover:text-fg focus-visible:outline-2 focus-visible:outline-accent aria-[current=page]:border-accent aria-[current=page]:font-bold aria-[current=page]:text-fg data-[state=active]:border-accent data-[state=active]:font-bold data-[state=active]:text-fg";

export function TabsTrigger({ className, ...props }: ComponentProps<typeof TabsPrimitive.Trigger>) {
  return <TabsPrimitive.Trigger className={cn(tabStyles, className)} {...props} />;
}
