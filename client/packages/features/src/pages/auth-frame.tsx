// The frame every signed-out page shares: the logo, the brand line, one card.

import { ApiError } from "@tidani/api";
import { Card, Logo } from "@tidani/ui";
import { FileText, HardDrive, KeyRound } from "lucide-react";
import type { ReactNode } from "react";

import darkLogo from "../../../../../brand/logos/logo-dark.svg";
import whiteLogo from "../../../../../brand/logos/logo-white.svg";

import { BETA_CLOSED } from "../session-flow";

/** Where the closed beta's notice sends people: the public website. */
export const WEBSITE_URL = "https://example.com";

const POINTS = [
  { icon: FileText, text: "Answers come with sources" },
  { icon: HardDrive, text: "Your files stay on your computers" },
  { icon: KeyRound, text: "Access follows your company's rules" },
] as const;

export function AuthFrame({ title, intro, children }: { title: string; intro?: ReactNode; children: ReactNode }) {
  return (
    <div className="min-h-dvh bg-bg text-fg lg:grid lg:grid-cols-[minmax(0,5fr)_minmax(0,6fr)]">
      <aside className="relative hidden flex-col justify-between gap-10 overflow-hidden bg-[linear-gradient(155deg,color-mix(in_srgb,var(--color-accent)_88%,var(--color-bg)),color-mix(in_srgb,var(--color-accent)_55%,black))] p-12 text-on-accent lg:flex xl:p-16 dark:bg-[linear-gradient(155deg,color-mix(in_srgb,var(--color-second)_18%,var(--color-surface)),var(--color-bg))] dark:text-fg">
        <div aria-hidden="true" className="pointer-events-none absolute -right-24 -top-24 size-96 rounded-full bg-[radial-gradient(closest-side,color-mix(in_srgb,var(--color-second)_45%,transparent),transparent)] opacity-60 dark:opacity-25" />
        <div aria-hidden="true" className="pointer-events-none absolute -bottom-32 -left-20 size-md rounded-full bg-[radial-gradient(closest-side,color-mix(in_srgb,white_18%,transparent),transparent)] dark:bg-[radial-gradient(closest-side,color-mix(in_srgb,var(--color-accent)_14%,transparent),transparent)]" />
        <span className="relative inline-flex">
          <img src={whiteLogo} alt="" aria-hidden="true" className="block h-9 w-auto dark:hidden" />
          <img src={darkLogo} alt="" aria-hidden="true" className="hidden h-9 w-auto dark:block" />
        </span>
        <div className="relative flex max-w-md flex-col gap-8">
          <p className="text-4xl leading-tight font-bold text-balance">Answers from your company's own files.</p>
          <ul className="flex flex-col gap-4">
            {POINTS.map(({ icon: Icon, text }) => (
              <li key={text} className="flex items-center gap-3 text-lg">
                <span aria-hidden="true" className="grid size-10 shrink-0 place-items-center rounded-lg bg-on-accent/15 ring-1 ring-on-accent/25 dark:bg-accent/15 dark:ring-accent/30">
                  <Icon size={20} className="dark:text-accent" />
                </span>
                {text}
              </li>
            ))}
          </ul>
        </div>
        <p className="relative text-sm text-on-accent/80 dark:text-muted">Built for teams whose knowledge lives on many computers.</p>
      </aside>
      <main className="grid min-h-dvh place-items-center px-4 py-10 sm:px-8 lg:min-h-0">
        <div className="flex w-full max-w-110 flex-col gap-8">
          <div className="flex flex-col gap-2 lg:hidden">
            <Logo />
            <p className="text-sm text-muted">Answers from your company's own files.</p>
          </div>
          <Card className="flex flex-col gap-6 p-6 shadow-raised sm:p-10">
            <div className="flex flex-col gap-2">
              <h1 className="text-3xl font-bold text-balance">{title}</h1>
              {intro !== undefined && <p className="text-muted">{intro}</p>}
            </div>
            {children}
          </Card>
        </div>
      </main>
    </div>
  );
}

/** A field's problem from the server's 422, by the field's name. */
export function fieldError(err: unknown, field: string): string | undefined {
  if (!(err instanceof ApiError)) return undefined;
  return err.fields.find((f) => f.loc.at(-1) === field)?.msg;
}

/** What to say under the form: the server's words, unless they belong to a field. */
export function formError(err: unknown): string | undefined {
  if (err === null || err === undefined) return undefined;
  // The closed beta is a notice of its own (BetaNotice), not a problem with the form.
  if (err instanceof ApiError) return err.fields.length === 0 && !err.betaClosed ? err.message : undefined;
  return "Something went wrong. Try again.";
}

export function FormError({ message }: { message: string | undefined }) {
  if (message === undefined) return null;
  return (
    <p role="alert" className="text-sm text-err">
      {message}
    </p>
  );
}

/** Whether the cloud refused this email for the closed beta (403 `beta_closed`). */
export const isBetaClosed = (err: unknown): boolean => err instanceof ApiError && err.betaClosed;

/** The closed beta's answer: information, not an error to fix. */
export function BetaNotice({ show = true }: { show?: boolean }) {
  if (!show) return null;
  return (
    <div role="status" className="flex flex-col gap-2 rounded-md border border-line bg-surface p-4">
      <p>{BETA_CLOSED}</p>
      <a href={WEBSITE_URL} className="inline-flex min-h-11 items-center text-sm font-medium text-accent">
        Back to the website
      </a>
    </div>
  );
}

/** The cloud's minimum (accounts/routes.ts). */
export const MIN_PASSWORD = 8;
