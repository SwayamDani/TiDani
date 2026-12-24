// A person's chat history in their UserDO (implementation plan P5.1): the twin of
// server/src/services/history.py, over UserDO's SQLite. Titles, previews, message bodies,
// sources and context notes are sealed at their logical places (sealed_places.json) under the
// person's own DEKs, which OrgDO hands to this object alone (OrgDO.historyKeys). There is no
// admin path: UserDO has no admin RPC.
//
// Messages are numbered per conversation from conversations.last_seq, in one transaction
// with the insert, so appends never collide or leave gaps.

import { clearanceScore, MAX_TURN_CHARS, MAX_TURNS, parseClearance, type relayProtocolV2 } from "@swarm/contracts";
import { CryptoError, type DataKey, keyIdOf, openWith, type PlaceName, placeAad, sealWith } from "@swarm/crypto";

const TITLE_CHARS = 60;
const PREVIEW_CHARS = 80;

export const HISTORY_SCHEMA = `
  CREATE TABLE conversations (
    id TEXT PRIMARY KEY,
    title_enc TEXT NOT NULL,
    preview_enc TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER, -- unused: a delete removes the row (UserDO's schema version 3 purged the old soft deletes)
    last_seq INTEGER NOT NULL DEFAULT 0
  );
  CREATE INDEX conversations_updated ON conversations (updated_at);
  CREATE TABLE messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations (id),
    seq INTEGER NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
    content_enc TEXT NOT NULL,
    sources_enc TEXT,
    context_enc TEXT,
    source_levels TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    UNIQUE (conversation_id, seq)
  );`;

export interface Conversation {
  readonly id: string;
  readonly title: string;
  readonly preview: string;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface Message {
  readonly id: string;
  readonly conversation_id: string;
  readonly seq: number;
  readonly role: string;
  readonly content: string;
  /** The stored citations (SourceRef without snippets), for the caller to render. */
  readonly sources: readonly relayProtocolV2.SourceRef[] | null;
  readonly created_at: string;
}

export class ConversationNotFoundError extends Error {
  override name = "ConversationNotFoundError";
}

/** The server's iso(): ISO 8601 with a Z. Milliseconds, where Postgres keeps microseconds. */
export function iso(ms: number): string {
  return new Date(ms).toISOString();
}

/** Python's s[:n]: code points, not UTF-16 units. */
function cut(text: string, n: number): string {
  const points = Array.from(text);
  return points.length <= n ? text : points.slice(0, n).join("");
}

/** A conversation's title from its first prompt (history.title_from). */
export function titleFrom(prompt: string): string {
  return cut(prompt.split(/\s+/u).filter((w) => w !== "").join(" "), TITLE_CHARS) || "New conversation";
}

type ConversationRow = { id: string; title_enc: string; preview_enc: string; created_at: number; updated_at: number };
type MessageRow = {
  id: string; seq: number; role: string; content_enc: string; sources_enc: string | null; context_enc: string | null;
  source_levels: string; created_at: number;
};

/** One person's history in one org. `keys` are theirs, from OrgDO; anything sealed under another opens to an error. */
export class History {
  constructor(
    private readonly sql: SqlStorage,
    private readonly storage: DurableObjectStorage,
    private readonly scope: string,
    private readonly userId: string,
    private readonly keys: ReadonlyMap<string, DataKey>,
  ) {}

  #aad(place: PlaceName, row: string) {
    return placeAad(place, { scope: this.scope, row, subject: this.userId });
  }

  #seal(place: PlaceName, row: string, value: string): Promise<string> {
    const aad = this.#aad(place, row);
    const key = this.keys.get(aad.purpose);
    if (key === undefined) throw new CryptoError();
    return sealWith(key, value, aad);
  }

  async #open(place: PlaceName, row: string, value: string | null): Promise<string | null> {
    if (value === null) return null;
    const key = [...this.keys.values()].find((k) => k.id === keyIdOf(value));
    if (key === undefined) throw new CryptoError();
    return openWith(key, value, this.#aad(place, row));
  }

  async #conversation(r: ConversationRow): Promise<Conversation> {
    return {
      id: r.id,
      title: (await this.#open("conversations.title", r.id, r.title_enc)) ?? "",
      preview: (await this.#open("conversations.preview", r.id, r.preview_enc)) ?? "",
      created_at: iso(r.created_at),
      updated_at: iso(r.updated_at),
    };
  }

  /** A finished question's last frame, sealed for the while UserDO keeps it (questions.final). */
  sealFinal(sid: string, frame: string): Promise<string> {
    return this.#seal("questions.final", sid, frame);
  }

  async openFinal(sid: string, sealed: string): Promise<string> {
    return (await this.#open("questions.final", sid, sealed)) ?? "";
  }

  async create(title: string, preview = ""): Promise<Conversation> {
    const id = crypto.randomUUID();
    const now = Date.now();
    const t = cut(title, TITLE_CHARS);
    const p = cut(preview, PREVIEW_CHARS);
    const titleEnc = await this.#seal("conversations.title", id, t);
    const previewEnc = await this.#seal("conversations.preview", id, p);
    this.sql.exec(
      "INSERT INTO conversations (id, title_enc, preview_enc, created_at, updated_at) VALUES (?, ?, ?, ?, ?)", id, titleEnc, previewEnc, now, now,
    );
    return { id, title: t, preview: p, created_at: iso(now), updated_at: iso(now) };
  }

  async rename(id: string, title: string): Promise<Conversation> {
    const t = cut(title, TITLE_CHARS);
    const titleEnc = await this.#seal("conversations.title", id, t);
    const row = this.sql.exec<ConversationRow>(
      "UPDATE conversations SET title_enc = ?, updated_at = ? WHERE id = ? RETURNING id, title_enc, preview_enc, created_at, updated_at",
      titleEnc, Date.now(), id,
    ).toArray()[0];
    if (row === undefined) throw new ConversationNotFoundError(id);
    return this.#conversation(row);
  }

  async list(): Promise<Conversation[]> {
    const rows = this.sql.exec<ConversationRow>(
      "SELECT id, title_enc, preview_enc, created_at, updated_at FROM conversations ORDER BY updated_at DESC",
    ).toArray();
    return Promise.all(rows.map((r) => this.#conversation(r)));
  }

  /**
   * A real delete, in one transaction: the conversation, every message of it (bodies, cited
   * paths, deep-mode excerpts) and the sealed last frame of any question it asked. Only the
   * questions row's bookkeeping stays (sid, node names, no content) until it is pruned. Ids are
   * minted here, never taken from a caller, so nothing can bring a deleted one back: a prompt
   * naming it starts a new conversation, and an answer still in flight for it is not stored.
   */
  delete(id: string): boolean {
    return this.storage.transactionSync(() => {
      this.sql.exec("DELETE FROM messages WHERE conversation_id = ?", id);
      this.sql.exec("UPDATE questions SET final = NULL WHERE conversation_id = ?", id);
      return this.sql.exec("DELETE FROM conversations WHERE id = ? RETURNING id", id).toArray().length > 0;
    });
  }

  exists(id: string): boolean {
    return this.sql.exec("SELECT 1 FROM conversations WHERE id = ?", id).toArray().length > 0;
  }

  /**
   * Append a message, numbered after the last one, in one transaction. `sources` are stored
   * citations (SourceRef without snippets); `contextNote` is what later turns see besides the
   * content, never shown.
   */
  async append(
    conversationId: string, role: "user" | "assistant", content: string,
    extra: { sources?: readonly unknown[]; sourceLevels?: Readonly<Record<string, string>>; contextNote?: string | null } = {},
  ): Promise<{ id: string; seq: number }> {
    const id = crypto.randomUUID();
    const contentEnc = await this.#seal("messages.content", id, content);
    const sourcesEnc = extra.sources !== undefined && extra.sources.length > 0
      ? await this.#seal("messages.sources", id, JSON.stringify(extra.sources)) : null;
    const contextEnc = extra.contextNote ? await this.#seal("messages.context", id, extra.contextNote) : null;
    const now = Date.now();
    return this.storage.transactionSync(() => {
      const seq = this.sql.exec<{ last_seq: number }>(
        "UPDATE conversations SET last_seq = last_seq + 1, updated_at = ? WHERE id = ? RETURNING last_seq", now, conversationId,
      ).toArray()[0]?.last_seq;
      if (seq === undefined) throw new ConversationNotFoundError(conversationId);
      this.sql.exec(
        `INSERT INTO messages (id, conversation_id, seq, role, content_enc, sources_enc, context_enc, source_levels, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        id, conversationId, seq, role, contentEnc, sourcesEnc, contextEnc, JSON.stringify(extra.sourceLevels ?? {}), now,
      );
      return { id, seq };
    });
  }

  async messages(conversationId: string): Promise<Message[]> {
    const rows = this.sql.exec<MessageRow>(
      `SELECT m.id, m.seq, m.role, m.content_enc, m.sources_enc, m.context_enc, m.source_levels, m.created_at FROM messages m
       WHERE m.conversation_id = ? ORDER BY m.seq`,
      conversationId,
    ).toArray();
    return Promise.all(rows.map(async (r) => {
      const sources = await this.#open("messages.sources", r.id, r.sources_enc);
      return {
        id: r.id, conversation_id: conversationId, seq: r.seq, role: r.role,
        content: (await this.#open("messages.content", r.id, r.content_enc)) ?? "",
        sources: sources === null ? null : (JSON.parse(sources) as relayProtocolV2.SourceRef[]),
        created_at: iso(r.created_at),
      };
    }));
  }

  /**
   * The earlier turns a new prompt may see, oldest first (history.context_turns). An
   * assistant turn is dropped when it drew on a node the person can no longer reach, or at a
   * level above what they now hold there: a downgrade must not leave higher-level answers in
   * the model's context. `levelsNow` maps node id → the person's current level on it.
   */
  async contextTurns(conversationId: string, levelsNow: Readonly<Record<string, string>>): Promise<relayProtocolV2.Turn[]> {
    const rows = this.sql.exec<MessageRow>(
      `SELECT m.id, m.seq, m.role, m.content_enc, m.sources_enc, m.context_enc, m.source_levels, m.created_at FROM messages m
       WHERE m.conversation_id = ? ORDER BY m.seq DESC LIMIT ?`,
      conversationId, MAX_TURNS,
    ).toArray().reverse();
    const turns: relayProtocolV2.Turn[] = [];
    for (const r of rows) {
      const levels = JSON.parse(r.source_levels) as Record<string, string>;
      if (r.role === "assistant" && !stillVisible(levels, levelsNow)) continue;
      let content = (await this.#open("messages.content", r.id, r.content_enc)) ?? "";
      const note = await this.#open("messages.context", r.id, r.context_enc);
      if (note) content = `${content}\n\n${note}`;
      turns.push({ role: r.role as "user" | "assistant", content: cut(content, MAX_TURN_CHARS), level: turnLevel(levels) });
    }
    return turns;
  }
}

/** The highest level a turn drew on: what a model must be allowed to see to read it. */
function turnLevel(sourceLevels: Readonly<Record<string, string>>): relayProtocolV2.Turn["level"] {
  let highest = parseClearance("A");
  for (const level of Object.values(sourceLevels)) {
    const parsed = parseClearance(level);
    if (clearanceScore(parsed) > clearanceScore(highest)) highest = parsed;
  }
  return highest;
}

function stillVisible(sourceLevels: Readonly<Record<string, string>>, levelsNow: Readonly<Record<string, string>>): boolean {
  for (const [nodeId, level] of Object.entries(sourceLevels)) {
    const current = levelsNow[nodeId];
    if (current === undefined || clearanceScore(parseClearance(level)) > clearanceScore(parseClearance(current))) return false;
  }
  return true;
}
