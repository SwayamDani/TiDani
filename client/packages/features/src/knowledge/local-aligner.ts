// What this computer's file reader (the aligner) is asked for the Knowledge screen: reading files
// again, the .swarmignore, the folder tree and its classification levels, and Google Drive sync.
// Only the routes the node agent forwards. Answers are parsed defensively: the body is unknown.

import type { NodeControls } from "@tidani/platform";
import { z } from "zod";

/** A refusal or a bad answer, with words to show as they are. */
export class AlignerError extends Error {
  constructor(message: string, readonly status: number | null = null) {
    super(message);
    this.name = "AlignerError";
  }
}

const detail = z.object({ detail: z.string() });

function describeFailure(status: number, body: unknown): string {
  const said = detail.safeParse(body);
  if (said.success && said.data.detail.trim() !== "") return said.data.detail;
  if (status === 401 || status === 403) return "This computer isn't allowed to do that.";
  if (status === 404) return "This computer doesn't know that one.";
  if (status === 409) return "That is already happening.";
  return "This computer couldn't do that. Try again in a moment.";
}

async function call<T>(node: NodeControls, method: "GET" | "POST" | "PUT", path: string, schema: z.ZodType<T>, body?: unknown): Promise<T> {
  const answer = await node.aligner(method, path, body);
  if (answer.status >= 400) throw new AlignerError(describeFailure(answer.status, answer.body), answer.status);
  const parsed = schema.safeParse(answer.body);
  if (!parsed.success) throw new AlignerError("This computer answered in a way TiDani doesn't understand.", answer.status);
  return parsed.data;
}

// --- Reading files again ---------------------------------------------------------------------

const reindexStatusBody = z.object({
  in_progress: z.boolean().catch(false),
  last_completed: z.string().nullable().catch(null),
  progress: z
    .object({
      phase: z.string().nullable().catch(null),
      pct: z.number().catch(0),
      done_chunks: z.number().catch(0),
      total_chunks: z.number().catch(0),
    })
    .nullable()
    .catch(null),
});

export interface ReindexStatus {
  readonly running: boolean;
  /** 0 to 100, when it is running and knows. */
  readonly percent: number | null;
  readonly phase: string | null;
  /** Pieces of text read so far and in all, when it is running and knows. Not files. */
  readonly doneChunks: number | null;
  readonly totalChunks: number | null;
  readonly lastCompleted: Date | null;
}

export async function reindexStatus(node: NodeControls): Promise<ReindexStatus> {
  const body = await call(node, "GET", "/reindex/status", reindexStatusBody);
  const last = body.last_completed === null ? null : new Date(body.last_completed);
  const pct = body.progress?.pct;
  const known = body.in_progress && body.progress !== null && body.progress.total_chunks > 0;
  return {
    running: body.in_progress,
    percent: body.in_progress && pct !== undefined && body.progress !== null && body.progress.total_chunks > 0 ? Math.min(100, Math.max(0, Math.round(pct))) : null,
    phase: body.progress?.phase ?? null,
    doneChunks: known ? body.progress?.done_chunks ?? null : null,
    totalChunks: known ? body.progress?.total_chunks ?? null : null,
    lastCompleted: last !== null && !Number.isNaN(last.getTime()) ? last : null,
  };
}

/** `full` reads everything again; otherwise only what changed. */
export async function startReindex(node: NodeControls, full: boolean): Promise<void> {
  await call(node, "POST", `/reindex?full=${String(full)}`, z.unknown());
}

const pendingBody = z.object({
  count: z.number().catch(0),
  created: z.number().catch(0),
  changed: z.number().catch(0),
  deleted: z.number().catch(0),
  in_progress: z.boolean().catch(false),
});

export interface PendingChanges {
  /** Files that differ from what was last read (new, edited and removed). */
  readonly count: number;
  readonly created: number;
  readonly changed: number;
  readonly deleted: number;
  /** Reading is going on, so the count isn't taken. */
  readonly running: boolean;
}

/** How many files changed since they were last read. Cheap on the reader; it caches for a few seconds. */
export async function pendingChanges(node: NodeControls): Promise<PendingChanges> {
  const body = await call(node, "GET", "/reindex/pending", pendingBody);
  const count = Math.max(0, Math.round(body.count));
  return { count, created: body.created, changed: body.changed, deleted: body.deleted, running: body.in_progress };
}

// --- .swarmignore ----------------------------------------------------------------------------

const ignoreBody = z.object({ content: z.string() });

export async function getIgnore(node: NodeControls): Promise<string> {
  return (await call(node, "GET", "/swarmignore", ignoreBody)).content;
}

/** The text as the reader saved it. */
export async function saveIgnore(node: NodeControls, content: string): Promise<string> {
  return (await call(node, "PUT", "/swarmignore", ignoreBody, { content })).content;
}

// --- Folder tree -----------------------------------------------------------------------------

const treeBody = z.object({
  root: z.string().catch(""),
  files: z.array(z.object({ key: z.string(), rel: z.string(), size: z.number().catch(0) })),
  total: z.number().catch(0),
  truncated: z.boolean().catch(false),
});

export interface IndexedFile {
  /** The absolute posix path the reader and the classification rules use. */
  readonly key: string;
  /** Path under the shared folder, with "/" between parts. */
  readonly rel: string;
  readonly size: number;
}

export interface FolderListing {
  readonly files: readonly IndexedFile[];
  readonly total: number;
  /** More files than were listed. */
  readonly truncated: boolean;
}

/** The files under a shared folder, minus what .swarmignore leaves out. Null when `root` is a single file. */
export async function listFolder(node: NodeControls, root: string): Promise<FolderListing | null> {
  try {
    const body = await call(node, "GET", `/security/tree?path=${encodeURIComponent(root)}`, treeBody);
    return { files: body.files, total: body.total, truncated: body.truncated };
  } catch (err) {
    if (err instanceof AlignerError && err.status === 400) return null;
    throw err;
  }
}

const manifestBody = z.object({
  version: z.number().catch(0),
  manifest: z.record(z.string(), z.unknown()).catch({}),
});

/** A level for a path, or "partly" when only some lines of a file carry one. */
export type Level = string;
export const PARTLY = "partly";

export interface Classifications {
  readonly version: number;
  readonly rules: ReadonlyMap<string, Level>;
}

export async function classifications(node: NodeControls): Promise<Classifications> {
  const body = await call(node, "GET", "/security/manifest", manifestBody);
  const rules = new Map<string, Level>();
  for (const [path, rule] of Object.entries(body.manifest)) {
    if (typeof rule === "string") rules.set(path, rule);
    else if (typeof rule === "object" && rule !== null) rules.set(path, PARTLY);
  }
  return { version: body.version, rules };
}

/** The level a file has: its own, else its nearest folder's. Null when nothing marks it. */
export function levelOf(rules: ReadonlyMap<string, Level>, key: string): Level | null {
  const own = rules.get(key);
  if (own !== undefined) return own;
  let best: { length: number; level: Level } | null = null;
  for (const [path, level] of rules) {
    if (level === PARTLY) continue;
    const folder = path.endsWith("/") ? path : `${path}/`;
    if (key.startsWith(folder) && (best === null || folder.length > best.length)) best = { length: folder.length, level };
  }
  return best?.level ?? null;
}

// --- Google Drive ----------------------------------------------------------------------------

const driveBody = z.object({ status: z.string() });

export type DriveSync = "started" | "not_connected" | "unknown";

export async function syncDrive(node: NodeControls): Promise<DriveSync> {
  const { status } = await call(node, "POST", "/gdrive/sync", driveBody);
  if (status === "sync_started") return "started";
  if (status === "not_configured") return "not_connected";
  return "unknown";
}
