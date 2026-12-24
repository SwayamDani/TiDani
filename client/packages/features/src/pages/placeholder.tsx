// Stands in for screens built in later phases (Ask in 4, Knowledge in 6, Workspace and
// Settings in 7), so the shell and addresses can be used and tested now.

import { Button, EmptyState } from "@tidani/ui";
import { Link } from "@tanstack/react-router";

export function Placeholder({ title, level = 1 }: { title: string; level?: 1 | 2 }) {
  const note = <p className="text-muted">This screen is being rebuilt.</p>;
  // A tab's content sits inside its page's own padding.
  if (level === 2) {
    return (
      <section className="flex flex-col gap-3 pt-2">
        <h2 className="text-xl font-bold">{title}</h2>
        {note}
      </section>
    );
  }
  return (
    <div className="mx-auto flex w-full max-w-190 flex-col gap-4 px-4 py-6 md:px-8 md:py-9">
      {/* On a phone the top bar already names the page. */}
      <h1 className="sr-only md:not-sr-only md:text-3xl md:font-bold">{title}</h1>
      {note}
    </div>
  );
}

export function NotFoundPage() {
  return (
    <main className="grid min-h-dvh place-items-center bg-bg p-4 text-fg">
      <EmptyState
        title="There's nothing here"
        action={
          <Button asChild variant="primary">
            <Link to="/ask">Go to Ask</Link>
          </Button>
        }
      >
        The link may be old, or the page may have moved.
      </EmptyState>
    </main>
  );
}
