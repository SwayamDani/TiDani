// A panel beside the conversation that can be folded away. Where there is room it sits in the
// page and pushes the conversation over (so it never covers the question box); where there isn't,
// it comes over the page as a sheet, which closes with Escape or a click outside and gives focus
// back to what opened it.

import { Dialog, SheetContent, cn } from "@tidani/ui";
import { useEffect, useRef, type KeyboardEvent, type ReactNode } from "react";

import { useLingering } from "../ui-state";

export interface SidePanelProps {
  readonly side: "left" | "right";
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /** In the page (true) or a sheet over it (false). */
  readonly docked: boolean;
  readonly id: string;
  /** Its name, for screen readers and the sheet's title. */
  readonly label: string;
  /** Tailwind widths of a docked panel: the slot it opens (with the gap), and the panel in it. */
  readonly width: string;
  readonly inner: string;
  /** What focus goes back to when the panel closes. */
  readonly returnTo?: () => HTMLElement | null;
  readonly children: ReactNode;
}

export function SidePanel({ side, open, onOpenChange, docked, id, label, width, inner, returnTo, children }: SidePanelProps) {
  const mounted = useLingering(open && docked);
  const panel = useRef<HTMLElement | null>(null);
  const was = useRef(false);

  // Opened: focus lands on the panel. Closed with focus inside it: back to what opened it.
  useEffect(() => {
    if (!docked) return;
    if (open && !was.current) panel.current?.focus({ preventScroll: true });
    if (!open && was.current && (panel.current?.contains(document.activeElement) ?? false)) returnTo?.()?.focus();
    was.current = open;
  }, [open, docked, returnTo]);

  if (!docked) {
    return (
      <Dialog open={open} onOpenChange={onOpenChange}>
        <SheetContent
          title={label}
          showTitle={side === "left"}
          side={side}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            returnTo?.()?.focus();
          }}
        >
          <div id={id} className="flex flex-col gap-1">{children}</div>
        </SheetContent>
      </Dialog>
    );
  }

  const escape = (event: KeyboardEvent<HTMLElement>) => {
    // Only from inside it: a dialog opened from here also bubbles its keys through React.
    if (event.key === "Escape" && !event.defaultPrevented && event.currentTarget.contains(event.target as Node)) {
      event.stopPropagation();
      onOpenChange(false);
    }
  };

  return (
    <div
      inert={!open}
      className={cn(
        "relative shrink-0 overflow-clip transition-[width] duration-(--ti-motion-base) ease-(--ti-motion-ease) max-md:hidden",
        open ? width : "w-0",
      )}
    >
      {mounted && (
        // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- Escape closes the panel from anywhere inside it.
        <section
          id={id}
          ref={panel}
          aria-label={label}
          tabIndex={-1}
          onKeyDown={escape}
          className={cn(
            "glass sticky top-3 my-3 flex h-[calc(100dvh-1.5rem)] flex-col gap-1 overflow-y-auto rounded-xl p-3.5 focus-visible:outline-none",
            side === "left" ? "ti-in-left ms-3 me-0" : "ti-in-right ms-0 me-3",
            inner,
          )}
        >
          {children}
        </section>
      )}
    </div>
  );
}
