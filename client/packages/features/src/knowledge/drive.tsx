// Knowledge, Google Drive: connect a Drive, choose which of its files TiDani may read,
// and take them off again. Connecting happens in the browser; this page waits for it.

import { DriveFile } from "@tidani/api";
import { Button, CheckboxField, EmptyState, SearchField } from "@tidani/ui";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { File, FileSpreadsheet, FileText, HardDrive, Presentation } from "lucide-react";
import { useEffect, useState } from "react";

import { useApi, usePlatform } from "../client";
import { LoadFailed, Loading, Pill, SectionHead, errorMessage, knowledgeFrame, panel } from "./states";

const DRIVE_KEYS = {
  link: ["knowledge", "drive", "link"] as const,
  synced: ["knowledge", "drive", "synced"] as const,
  files: ["knowledge", "drive", "files"] as const,
};

/** How often to ask whether the browser finished connecting, and when to give up. */
const POLL_MS = 3_000;
const GIVE_UP_MS = 10 * 60_000;

const FOLDER = "application/vnd.google-apps.folder";

export function kindOf(mime: string): string {
  const known: Record<string, string> = {
    "application/vnd.google-apps.document": "Google Doc",
    "application/vnd.google-apps.spreadsheet": "Google Sheet",
    "application/vnd.google-apps.presentation": "Google Slides",
    "application/pdf": "PDF",
    "text/plain": "Text",
  };
  return known[mime] ?? mime.split("/").pop()?.split(".").pop() ?? mime;
}

function FileIcon({ mime }: { mime: string }) {
  const Icon =
    mime.includes("spreadsheet") || mime.includes("excel") ? FileSpreadsheet
    : mime.includes("presentation") ? Presentation
    : mime.includes("document") || mime === "application/pdf" || mime.startsWith("text/") ? FileText
    : File;
  return (
    <span aria-hidden="true" className="grid size-10 shrink-0 place-items-center rounded-md bg-raised text-accent">
      <Icon className="size-5" />
    </span>
  );
}

export function DrivePage({ pollMs = POLL_MS }: { pollMs?: number } = {}) {
  const api = useApi();
  const platform = usePlatform();
  const [started, setWaiting] = useState(false);
  const [gaveUp, setGaveUp] = useState(false);
  const link = useQuery({
    queryKey: DRIVE_KEYS.link,
    queryFn: () => api.drive.link(),
    refetchInterval: (query) => (started && query.state.data?.connected !== true ? pollMs : false),
  });
  const connected = link.data?.connected === true;
  const waiting = started && !connected;

  // Stop waiting when it connects, and give up after ten minutes. Leaving the page ends both.
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => { setWaiting(false); setGaveUp(true); }, GIVE_UP_MS);
    return () => { clearTimeout(timer); };
  }, [waiting]);

  const connect = useMutation({
    mutationFn: () => api.drive.connectLink(),
    onSuccess: (url) => {
      platform.openExternal(url);
      setGaveUp(false);
      setWaiting(true);
    },
  });

  return (
    <div className={knowledgeFrame}>
      <SectionHead title="Google Drive" description="Let TiDani read chosen files from your Google Drive when it answers questions." />
      {link.isPending ? (
        <Loading what="your Google Drive connection" rows={2} />
      ) : link.isError ? (
        <LoadFailed what="Your Google Drive connection" error={link.error} retry={() => { void link.refetch(); }} />
      ) : link.data.connected ? (
        <Connected email={link.data.google_email} tokenId={link.data.token_id} />
      ) : (
        <section aria-labelledby="drive-state" className={`${panel} p-6 md:p-8`}>
          <div className="flex flex-col items-start gap-4 sm:flex-row sm:gap-5">
            <span aria-hidden="true" className="grid size-14 shrink-0 place-items-center rounded-lg bg-raised text-accent"><HardDrive className="size-7" /></span>
            <div className="flex min-w-0 flex-col items-start gap-3">
              <div className="flex flex-wrap items-center gap-3">
                <h2 id="drive-state" className="text-xl font-bold">Not connected</h2>
                <Pill>No Google account linked</Pill>
              </div>
              <p className="max-w-[60ch] text-muted">
                Connect your Google account in your browser, then choose which files to share. TiDani only reads the files you choose, and you can take them off at any time.
              </p>
              <div aria-live="polite" className="flex flex-col gap-1">
                {waiting && <p role="status">Waiting for you to finish in your browser…</p>}
                {gaveUp && <p role="status" className="text-warn">We didn't see the connection finish. Try connecting again.</p>}
                {connect.isError && <p role="alert" className="text-err">{errorMessage(connect.error)}</p>}
              </div>
              <Button variant="primary" disabled={connect.isPending} onClick={() => { connect.mutate(); }}>
                {connect.isPending ? "Opening…" : waiting ? "Open the page again" : "Connect Google Drive"}
              </Button>
            </div>
          </div>
        </section>
      )}
    </div>
  );
}

function Connected({ email, tokenId }: { email: string; tokenId: string }) {
  const api = useApi();
  const platform = usePlatform();
  const queries = useQueryClient();
  const [confirming, setConfirming] = useState(false);
  const [adding, setAdding] = useState(false);
  const [notice, setNotice] = useState("");
  const synced = useQuery({ queryKey: DRIVE_KEYS.synced, queryFn: () => api.drive.synced() });
  const remove = useMutation({
    mutationFn: (id: string) => api.drive.removeFile(id),
    onSuccess: () => { setNotice("File removed."); void queries.invalidateQueries({ queryKey: DRIVE_KEYS.synced }); },
  });
  const disconnect = useMutation({
    mutationFn: () => api.drive.disconnect(tokenId),
    onSuccess: () => { setConfirming(false); void queries.invalidateQueries({ queryKey: DRIVE_KEYS.link }); },
  });

  return (
    <>
      <section aria-labelledby="drive-connected" className={`${panel} p-6`}>
        <div className="flex flex-wrap items-center justify-between gap-x-5 gap-y-4">
          <div className="flex min-w-0 items-center gap-4">
            <span aria-hidden="true" className="grid size-12 shrink-0 place-items-center rounded-lg bg-[color-mix(in_srgb,var(--color-ok)_14%,var(--color-surface))] text-accent"><HardDrive className="size-6" /></span>
            <div className="flex min-w-0 flex-col gap-1">
              <div className="flex flex-wrap items-center gap-2.5">
                <h2 id="drive-connected" className="text-xl font-bold">Connected</h2>
                <Pill tone="ok">Active</Pill>
              </div>
              <p className="text-muted">Google Drive is connected as <strong className="break-all text-fg">{email}</strong>.</p>
            </div>
          </div>
          {!confirming && <Button onClick={() => { setConfirming(true); }}>Disconnect</Button>}
        </div>
        {confirming && (
          <div role="group" aria-label="Disconnect Google Drive" className="mt-5 flex flex-col gap-3 rounded-md border border-err/40 bg-[color-mix(in_srgb,var(--color-err)_6%,var(--color-surface))] p-4">
            <p>Disconnect Google Drive? TiDani will stop reading your Drive files.</p>
            {disconnect.isError && <p role="alert" className="text-sm text-err">{errorMessage(disconnect.error)}</p>}
            <div className="flex flex-wrap gap-2">
              <Button variant="danger" disabled={disconnect.isPending} onClick={() => { disconnect.mutate(); }}>{disconnect.isPending ? "Disconnecting…" : "Disconnect"}</Button>
              <Button variant="ghost" onClick={() => { setConfirming(false); }}>Keep it connected</Button>
            </div>
          </div>
        )}
      </section>
      <section aria-labelledby="drive-shared" className="flex flex-col gap-4">
        <SectionHead
          id="drive-shared"
          title="Shared files"
          description="The only Drive files TiDani may read."
          actions={!adding && <Button variant="primary" onClick={() => { setAdding(true); setNotice(""); }}>Add files</Button>}
        />
        {platform.kind === "desktop" && (
          <p className="text-sm text-muted">On this computer, shared Drive files reach your workspace when you choose "Sync now" under This computer.</p>
        )}
        <p role="status" className="text-sm text-muted empty:hidden">{notice}</p>
        {adding && <Picker synced={new Set((synced.data ?? []).map((f) => f.id))} onDone={(n) => { setAdding(false); if (n > 0) setNotice(`${String(n)} ${n === 1 ? "file" : "files"} added.`); }} />}
        {synced.isPending ? (
          <Loading what="shared files" rows={2} />
        ) : synced.isError ? (
          <LoadFailed what="The shared files" error={synced.error} retry={() => { void synced.refetch(); }} />
        ) : synced.data.length === 0 ? (
          !adding && (
            <div className={panel}>
              <EmptyState title="No files shared yet">Choose the files from your Drive that TiDani may read.</EmptyState>
            </div>
          )
        ) : (
          <ul className={`${panel} flex flex-col divide-y divide-line/70`}>
            {synced.data.map((file) => (
              <li key={file.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3 hover:bg-raised/60">
                <FileIcon mime={file.mimeType} />
                <span className="flex min-w-0 grow flex-col">
                  <span className="font-medium break-all">{file.name}</span>
                  <span className="text-sm text-muted">{kindOf(file.mimeType)}</span>
                </span>
                <Button variant="ghost" disabled={remove.isPending} aria-label={`Remove ${file.name} from the shared files`} onClick={() => { remove.mutate(file.id); }}>Remove</Button>
              </li>
            ))}
          </ul>
        )}
        {remove.isError && <p role="alert" className="text-sm text-err">{errorMessage(remove.error)}</p>}
      </section>
    </>
  );
}

function Picker({ synced, onDone }: { synced: ReadonlySet<string>; onDone: (added: number) => void }) {
  const api = useApi();
  const queries = useQueryClient();
  const files = useQuery({ queryKey: DRIVE_KEYS.files, queryFn: () => api.drive.files() });
  const [search, setSearch] = useState("");
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set());
  const add = useMutation({
    mutationFn: () => api.drive.add([...chosen]),
    onSuccess: (n) => { void queries.invalidateQueries({ queryKey: DRIVE_KEYS.synced }); onDone(n); },
  });
  const choices = (files.data ?? []).filter(
    (f: DriveFile) => f.mimeType !== FOLDER && !synced.has(f.id) && f.name.toLowerCase().includes(search.trim().toLowerCase()),
  );
  const toggle = (id: string, on: boolean) => {
    const next = new Set(chosen);
    if (on) next.add(id); else next.delete(id);
    setChosen(next);
  };

  return (
    <section aria-label="Add files from Google Drive" className={`${panel} flex flex-col gap-3 p-4`}>
      <SearchField label="Search your Drive files" placeholder="Search your Drive files" value={search} onValueChange={setSearch} />
      <div aria-live="polite">
        {files.isPending ? (
          <Loading what="your Drive files" rows={2} />
        ) : files.isError ? (
          <LoadFailed what="Your Drive files" error={files.error} retry={() => { void files.refetch(); }} />
        ) : choices.length === 0 ? (
          <p className="text-muted">{search.trim() === "" ? "There are no more files to add." : "No files match that search."}</p>
        ) : (
          <ul className="flex max-h-80 flex-col gap-1 overflow-y-auto">
            {choices.map((f) => (
              <li key={f.id} className="min-h-11 rounded-md px-2 py-1.5 hover:bg-raised">
                <CheckboxField label={<span className="break-all">{f.name}</span>} description={kindOf(f.mimeType)} checked={chosen.has(f.id)} onCheckedChange={(on) => { toggle(f.id, on); }} />
              </li>
            ))}
          </ul>
        )}
      </div>
      {add.isError && <p role="alert" className="text-sm text-err">{errorMessage(add.error)}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" onClick={() => { onDone(0); }}>Cancel</Button>
        <Button variant="primary" disabled={chosen.size === 0 || add.isPending} onClick={() => { add.mutate(); }}>
          {add.isPending ? "Adding…" : chosen.size === 0 ? "Add files" : `Add ${String(chosen.size)} ${chosen.size === 1 ? "file" : "files"}`}
        </Button>
      </div>
    </section>
  );
}
