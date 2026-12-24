// An invite link, shown once for sharing. It lives in component state only: never logged, stored or cached.

import { Button } from "@tidani/ui";
import { useRef, useState } from "react";

import { when } from "../knowledge/states";

export function InviteLinkPanel({ who, url, expiresAt, onClose }: { who: string; url: string; expiresAt: string | null; onClose: () => void }) {
  const field = useRef<HTMLInputElement>(null);
  const [copied, setCopied] = useState(false);
  const copy = () => {
    const input = field.current;
    const select = () => { input?.focus(); input?.select(); };
    try {
      void navigator.clipboard.writeText(url).then(() => { setCopied(true); }, select);
    } catch {
      select();
    }
  };
  const until = when(expiresAt);
  return (
    <div role="group" aria-label={`Invite link for ${who}`} className="flex min-w-0 flex-col gap-2 rounded-md border border-line bg-raised p-3 text-sm">
      <label className="flex min-w-0 flex-col gap-1">
        <span className="font-medium">Invite link</span>
        <input
          ref={field}
          readOnly
          value={url}
          onFocus={(e) => { e.currentTarget.select(); }}
          className="min-h-11 w-full min-w-0 rounded-md border border-line bg-surface px-3 text-fg focus-visible:outline-2 focus-visible:outline-accent"
        />
      </label>
      {until !== "" && <p className="text-muted">Works until {until}.</p>}
      <p className="text-muted">Anyone with this link can join as {who}, so share it privately.</p>
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="primary" onClick={copy}>Copy link</Button>
        <Button variant="ghost" onClick={onClose}>Done</Button>
        <span role="status" aria-live="polite" className="text-ok">{copied ? "Copied" : ""}</span>
      </div>
    </div>
  );
}
