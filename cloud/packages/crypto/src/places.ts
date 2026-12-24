// The places a value may be sealed at (implementation plan P4.5), the twin of
// swarm_contracts/sealed.py and pinned to sealed_places.json.
//
// An AAD's table and column are LOGICAL names, not the SQL table of the object that stores
// the value: data moves from Postgres into Durable Objects as ciphertext, so an object
// whose schema calls it something else still seals and opens at these names. Code in the
// objects builds an AAD only through {@link placeAad}, which takes a name from this list.

import { AAD } from "./envelope.ts";

export type PlaceSubject = "none" | "user" | "account";

export interface Place {
  readonly table: string;
  readonly column: string;
  /** `org` is any `org:<uuid>`. */
  readonly scopes: readonly ("platform" | "org")[];
  /** none: the subject is empty. user, account: it names the person. */
  readonly subject: PlaceSubject;
}

const place = (table: string, column: string, scopes: Place["scopes"], subject: PlaceSubject): Place =>
  ({ table, column, scopes, subject });

export const PLACES = {
  "conversations.title": place("conversations", "title", ["org"], "user"),
  "conversations.preview": place("conversations", "preview", ["org"], "user"),
  "messages.content": place("messages", "content", ["org"], "user"),
  "messages.sources": place("messages", "sources", ["org"], "user"),
  "messages.context": place("messages", "context", ["org"], "user"),
  // A finished question's last frame, kept for a browser that resumes late (UserDO, P5.1).
  "questions.final": place("questions", "final", ["org"], "user"),
  "user_ingest_file_cache.name": place("user_ingest_file_cache", "name", ["org"], "user"),
  "node_classifications.path": place("node_classifications", "path", ["org"], "none"),
  "node_classification_history.path": place("node_classification_history", "path", ["org"], "none"),
  "node_manifest_state.unmatched": place("node_manifest_state", "unmatched", ["org"], "none"),
  "grant_signing_keys.private_key": place("grant_signing_keys", "private_key", ["platform", "org"], "none"),
  "auth_signing_keys.private_key": place("auth_signing_keys", "private_key", ["platform"], "none"),
  "oauth_sessions.token": place("oauth_sessions", "token", ["platform"], "none"),
  "oauth_sessions.refresh_token": place("oauth_sessions", "refresh_token", ["platform"], "none"),
  "gdrive_oauth_tokens.refresh_token": place("gdrive_oauth_tokens", "refresh_token", ["platform"], "account"),
  // A person's email and name, in their AccountDO (P7.2).
  "oauth_accounts.email": place("oauth_accounts", "email", ["platform"], "account"),
  "oauth_accounts.name": place("oauth_accounts", "name", ["platform"], "account"),
  // A member's email in their org's OrgDO, for the admin API's lists (P7).
  "members.email": place("members", "email", ["org"], "user"),
  // A member's name beside it, a copy of the one in their AccountDO, for the same lists.
  "members.name": place("members", "name", ["org"], "user"),
  // An invite's token (a secret: the link), so the one valid link can be handed out again;
  // its row is the token's hash, the invite's key. Gone once the invite is used or expires.
  "invites.token": place("invites", "token", ["org"], "user"),
  // The workspace's routing key (32 bytes, base64url), the key of every node's Bloom filters;
  // its row is the key's id. Retired keys keep the row, without the value.
  "routing_keys.key": place("routing_keys", "key", ["org"], "none"),
} as const satisfies Record<string, Place>;

export type PlaceName = keyof typeof PLACES;

/** Not a place a value is sealed at, or not with this scope or subject. A bug, never input. */
export class UnknownPlaceError extends Error {
  override name = "UnknownPlaceError";
}

/** The place `table.column`, if it is one, checked against `scope` and `subject`. Throws {@link UnknownPlaceError}. */
export function checkPlace(scope: string, table: string, column: string, subject: string): Place {
  const found = Object.hasOwn(PLACES, `${table}.${column}`) ? PLACES[`${table}.${column}` as PlaceName] : undefined;
  if (found === undefined || found.table !== table) throw new UnknownPlaceError(`not a sealed place: ${table}.${column}`);
  const kind = scope === "platform" ? "platform" : scope.startsWith("org:") ? "org" : undefined;
  if (kind === undefined || !(found.scopes as readonly string[]).includes(kind)) {
    throw new UnknownPlaceError(`${table}.${column} is not sealed in scope ${JSON.stringify(scope)}`);
  }
  if ((found.subject === "none") !== (subject === "")) {
    throw new UnknownPlaceError(`${table}.${column} takes subject kind ${found.subject}`);
  }
  return found;
}

/** The AAD of the value at `name`, in `scope`, at `row`, of `subject` (empty for none). */
export function placeAad(name: PlaceName, at: { scope: string; row: string; subject?: string }): AAD {
  const { table, column } = PLACES[name];
  checkPlace(at.scope, table, column, at.subject ?? "");
  return new AAD({ scope: at.scope, table, column, row: at.row, subject: at.subject ?? "" });
}
