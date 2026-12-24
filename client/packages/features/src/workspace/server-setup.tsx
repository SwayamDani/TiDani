// "Add a server": a workspace admin makes a one-time key and gets the commands that turn a
// machine with no desktop app into a workspace computer. The key lives in component state only:
// never logged, stored or cached, and shown once.

import { ApiError, type ServerKey } from "@tidani/api";
import { Button, Dialog, DialogClose, DialogContent, TextField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Check, Copy } from "lucide-react";
import { useState } from "react";

import { useApi, useClient } from "../client";
import { knowledgeKeys } from "../knowledge/computers";
import { errorMessage } from "../knowledge/states";
import { billingStatusKey } from "./billing-status";

const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

/** A key's remaining life in plain words: "about 15 minutes", "about 2 hours". */
export function lifeWords(expiresAt: string, now: number = Date.now()): string {
  const ms = new Date(expiresAt).getTime() - now;
  if (Number.isNaN(ms)) return "";
  if (ms <= 0) return "already expired";
  const minutes = Math.max(1, Math.round(ms / 60000));
  if (minutes < 60) return `about ${String(minutes)} minute${minutes === 1 ? "" : "s"}`;
  const hours = Math.round(minutes / 60);
  if (hours < 48) return `about ${String(hours)} hour${hours === 1 ? "" : "s"}`;
  return `about ${String(Math.round(hours / 24))} days`;
}

/** The commands, one per line. */
export function serverCommands(apiUrl: string, key: string, name: string): readonly string[] {
  return [
    `tidani-node-agent enroll --server-url ${apiUrl.replace(/\/+$/, "")} --key ${key} --name ${name}`,
    "tidani-node-agent sources add /path/to/folder",
    "tidani-node-agent install --system",
  ];
}

export function AddServerButton() {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <Button variant="primary" onClick={() => { setOpen(true); }}>Add a server</Button>
      <DialogContent
        title="Add a server"
        description="A server is an always-on computer that belongs to the workspace, not to one person. It runs the TiDani node agent with no desktop app and shares the folders you point it at."
        className="max-w-2xl"
      >
        {open && <Setup onDone={() => { setOpen(false); }} />}
      </DialogContent>
    </Dialog>
  );
}

function Setup({ onDone }: { onDone: () => void }) {
  const api = useApi();
  const client = useClient();
  const queries = useQueryClient();
  const [name, setName] = useState("server");
  const valid = NAME.test(name);
  const [issued, setIssued] = useState<{ key: ServerKey; name: string } | null>(null);
  const plan = useQuery({ queryKey: billingStatusKey, queryFn: () => api.billing.status() });
  const create = useMutation({
    mutationFn: () => api.servers.createEnrollKey(),
    onSuccess: async (key) => {
      setIssued({ key, name });
      await queries.invalidateQueries({ queryKey: knowledgeKeys.nodes });
    },
  });

  if (issued !== null) {
    const commands = serverCommands(client.platform.apiUrl, issued.key.key, issued.name);
    const life = lifeWords(issued.key.expires_at);
    return (
      <div className="flex min-w-0 flex-col gap-4">
        <p className="rounded-lg bg-raised p-3 text-sm">
          This key works once{life === "" ? "" : ` and expires in ${life}`}. It is shown only now, so copy the commands before you close this.
        </p>
        <p className="text-sm text-muted">On the server, run these three commands. Replace the folder path with what it should share.</p>
        <ol aria-label="Setup commands" className="flex flex-col gap-3">
          {commands.map((line, i) => <CommandLine key={line} label={`Command ${String(i + 1)}`} line={line} />)}
        </ol>
        <div className="flex justify-end"><Button variant="primary" onClick={onDone}>Done</Button></div>
      </div>
    );
  }

  const limits = plan.data?.limits;
  return (
    <form className="flex min-w-0 flex-col gap-4" onSubmit={(e) => { e.preventDefault(); if (valid) create.mutate(); }}>
      <TextField
        label="Server name"
        hint="How it appears in the list. Letters, numbers, dots, dashes and underscores."
        value={name}
        onChange={(e) => { create.reset(); setName(e.target.value); }}
        {...(valid ? {} : { error: "Use letters, numbers, dots, dashes or underscores, and start with a letter or number." })}
      />
      {create.isError && (
        <div role="alert" className="flex flex-col gap-1 text-sm text-err">
          <span>{refusal(create.error, limits?.servers)}</span>
          {create.error instanceof ApiError && create.error.code === "plan_limit" && (
            <Link to="/workspace/billing" onClick={onDone} className="font-medium text-accent underline">See plans in Billing</Link>
          )}
        </div>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <DialogClose asChild><Button type="button">Cancel</Button></DialogClose>
        <Button type="submit" variant="primary" disabled={!valid || create.isPending}>{create.isPending ? "Creating…" : "Create setup key"}</Button>
      </div>
    </form>
  );
}

/** The refusal in words: the plan's own number when known, else what the cloud said. */
function refusal(error: unknown, servers: number | null | undefined): string {
  if (!(error instanceof ApiError) || error.code !== "plan_limit") return errorMessage(error);
  if (servers === 0) return "Servers are part of the Growth plan.";
  if (typeof servers === "number") return `Your plan allows ${String(servers)} server${servers === 1 ? "" : "s"}, and that many are already set up.`;
  return error.message;
}

function CommandLine({ label, line }: { label: string; line: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    try {
      void navigator.clipboard.writeText(line).then(() => { setCopied(true); }, () => undefined);
    } catch {
      // Clipboard blocked: the text is selectable on screen.
    }
  };
  return (
    <li className="flex min-w-0 flex-col gap-1.5">
      <code aria-label={label} className="block min-w-0 rounded-md border border-line bg-raised p-3 text-sm [overflow-wrap:anywhere] whitespace-pre-wrap select-all">{line}</code>
      <div className="flex items-center gap-2">
        <Button aria-label={`Copy ${label.toLowerCase()}`} onClick={copy}>
          {copied ? <Check aria-hidden="true" size={16} /> : <Copy aria-hidden="true" size={16} />}
          {copied ? "Copied" : "Copy"}
        </Button>
      </div>
    </li>
  );
}
