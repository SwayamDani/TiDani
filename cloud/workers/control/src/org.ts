// OrgDO (RFC 0001 §5.2, implementation plan P4.1): the single writer for one workspace.
//
// One object per org, `org:{org_id}`. It owns membership, the team tree, team_nodes,
// collaborations, positions, the node registry, invites, the org's wrapped keys, its
// flags and policy epoch, the hot window of its audit log, and the outbox that carries
// its effects to other objects (§7.2). It never holds chat content, retrieved text,
// classification rules or raw query events.
//
// The schema is the Postgres one (implementation plan §9) with three changes: a team's
// `ltree` path is a materialised TEXT path, set here and never by the caller; team_nodes
// is keyed by node id, not name; and the node registry drops `port` and the legacy
// `clearance` and gains `description`. What Postgres did with triggers is done here by the
// one writer, except two rules SQLite can hold on its own: a team is never reparented, and
// the audit log is append-only (rows may go only once archived to R2).

import { alert, report, targetOf } from "@swarm/telemetry";
import { type DataKey, deriveIndexKey, type PlaceName, signGrant } from "@swarm/crypto";
import { DurableObject } from "cloudflare:workers";
import { type Access, type NodeGrant, resolveAccess } from "./access.ts";
import { ARCHIVE_EVERY_MS, ArchiveBrokenError, AuditArchive, auditHash, type AuditRow, breakIn, GENESIS, VERIFY_EVERY_MS } from "./audit.ts";
import { type Jwk, MAX_GRANT_LIFETIME_SECONDS, OrgGrantKeys } from "./grant-keys.ts";
import { OrgKeys, rootFromEnv } from "./keys.ts";
import { log } from "./log.ts";
import { type AdminContext, type AdminRequest, type Caller, issueInvite, type NodeLimits, OrgAdmin, Refused, type Registered, SERVER_OWNER_PREFIX } from "./admin/org-admin.ts";
import { emailIndex } from "./directory.ts";
import { graceDays } from "./lifecycle.ts";
import { send } from "./mail.ts";
import type { PathKeys } from "./rules.ts";
import type { NodeRulesOp } from "./admin/routes.ts";
import { type Effect, Outbox } from "./outbox.ts";
import { ROUTING_METADATA, type RoutingMetadata, routingMode } from "./router.ts";
import { ROUTING_KEY_EFFECT, type RoutingKey, RoutingKeys, ROUTING_KEYS_STEP } from "./routing-keys.ts";
import { migrate } from "./schema.ts";
import { addEvents, RECENT_SCHEMA, ROLLUP_SCHEMA, type RollupEvent } from "./rollups.ts";

export { auditHash, GENESIS } from "./audit.ts";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export type AuditCategory = "security" | "query" | "system";

/** The longest a session may run; its grants live this long plus the verifier's skew. */
export const MAX_DEADLINE_MS = (MAX_GRANT_LIFETIME_SECONDS - 10) * 1000;

export interface AuthorizeRequest {
  readonly userId: string;
  /** The session the grants are for (their `sid`). */
  readonly sessionId: string;
  readonly deadlineMs: number;
  /** Narrows, never widens: only company nodes, or only team nodes. */
  readonly scope?: "all" | "company" | "team";
  /** Narrows to these node names; empty or absent means every node. */
  readonly nodes?: readonly string[];
  /** Only nodes their NodeDOs report connected, as the server grants only online nodes. */
  readonly online?: boolean;
}

export interface Authorized {
  readonly eligible: Eligible[];
  readonly belowFloor: readonly string[];
  readonly epoch: number;
  /** As the server's Principal takes it: the owner and workspace admins are admins. */
  readonly role: "admin" | "member";
  /** Node id → the level the person now holds there, online or not: history's downgrade watermark. */
  readonly levels: Readonly<Record<string, string>>;
  /** The teams they are in: routing's prior. */
  readonly teams: readonly string[];
}

export interface Eligible extends NodeGrant {
  /** EdDSA, signed by this org's active grant key, for this node at this level. */
  readonly grant: string;
}

/** An RPC named an org other than this object's, or this object has no org yet. Never a client's error. */
/**
 * One step of a cross-object people flow (OrgDO.people). `limit` is the plan's on people
 * (accounts/plan-limits.ts), as control read it from the directory; absent or null, none.
 */
export type PeopleOp =
  | { readonly op: "checkAdd"; readonly body: Record<string, unknown>; readonly limit?: number | null }
  | {
    readonly op: "add"; readonly limit?: number | null;
    readonly person: { userId: string; email: string; name?: string | null; role: "admin" | "user"; clearance: string; activated: boolean };
  }
  | { readonly op: "inviteLink"; readonly email: string; readonly resend: boolean }
  | { readonly op: "checkDelete"; readonly email: string }
  | { readonly op: "deleted"; readonly userId: string; readonly at: number; readonly days: number }
  | { readonly op: "checkRestore"; readonly email: string; readonly limit?: number | null }
  | { readonly op: "restored"; readonly userId: string };

export class WrongOrgError extends Error {
  override name = "WrongOrgError";
}

// Types, not interfaces: SqlStorage rows need an index signature.
type Identity = { org_id: string; name: string; owner_user_id: string; created_at: number };
// Expand only (RFC 0001 §14): a later change is a new step, never an edit of one that shipped.
export const STEPS = [
  `CREATE TABLE identity (
     one INTEGER PRIMARY KEY CHECK (one = 1),
     org_id TEXT NOT NULL, name TEXT NOT NULL, owner_user_id TEXT NOT NULL, created_at INTEGER NOT NULL
   );
   CREATE TABLE policy (one INTEGER PRIMARY KEY CHECK (one = 1), epoch INTEGER NOT NULL CHECK (epoch >= 0));
   INSERT INTO policy (one, epoch) VALUES (1, 0);
   CREATE TABLE flags (name TEXT PRIMARY KEY, value TEXT NOT NULL);

   -- user_roles. One workspace per person is D1's account_index (§7.1), not this table.
   CREATE TABLE members (
     user_id TEXT PRIMARY KEY,
     role TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('admin', 'user')),
     clearance TEXT NOT NULL DEFAULT 'A',
     tag TEXT,
     created_at INTEGER NOT NULL
   );

   -- teams. path is the parent's path, '.', and this team's id: a subtree is the range
   -- (path || '.', path || '/'), which the unique index serves ('/' follows '.').
   CREATE TABLE teams (
     id TEXT PRIMARY KEY,
     name TEXT NOT NULL,
     description TEXT NOT NULL DEFAULT '',
     parent_id TEXT REFERENCES teams (id) ON DELETE CASCADE,
     level TEXT,
     path TEXT NOT NULL UNIQUE,
     created_at INTEGER NOT NULL
   );
   CREATE INDEX teams_parent ON teams (parent_id);
   CREATE TRIGGER teams_no_reparent BEFORE UPDATE OF parent_id, path ON teams
     WHEN NEW.parent_id IS NOT OLD.parent_id OR NEW.path IS NOT OLD.path
     BEGIN SELECT RAISE(ABORT, 'teams cannot be reparented: path is immutable'); END;

   CREATE TABLE team_members (
     team_id TEXT NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
     user_id TEXT NOT NULL,
     role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('member', 'lead', 'manager', 'admin')),
     clearance TEXT NOT NULL DEFAULT 'A',
     added_at INTEGER NOT NULL,
     PRIMARY KEY (team_id, user_id)
   );
   CREATE INDEX team_members_user ON team_members (user_id);

   CREATE TABLE team_collaborations (
     team_id TEXT NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
     shared_with_team_id TEXT NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
     max_clearance TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     created_by TEXT NOT NULL,
     PRIMARY KEY (team_id, shared_with_team_id)
   );
   CREATE INDEX team_collaborations_shared_with ON team_collaborations (shared_with_team_id);

   CREATE TABLE positions (
     id TEXT PRIMARY KEY,
     name TEXT NOT NULL UNIQUE,
     level TEXT NOT NULL UNIQUE,
     description TEXT NOT NULL DEFAULT '',
     is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
     created_at INTEGER NOT NULL
   );

   -- aligners. A name is a label, unique while set; the id is the identity. (One node per person, until the migration that follows.)
   CREATE TABLE nodes (
     id TEXT PRIMARY KEY,
     name TEXT,
     owner_user_id TEXT NOT NULL UNIQUE,
     scope TEXT NOT NULL DEFAULT 'company' CHECK (scope IN ('company', 'team')),
     floor TEXT NOT NULL DEFAULT 'A',
     status TEXT NOT NULL DEFAULT 'pending',
     device_public_key TEXT CHECK (device_public_key IS NULL OR (length(device_public_key) = 43 AND device_public_key NOT GLOB '*[^A-Za-z0-9_-]*')),
     description TEXT NOT NULL DEFAULT '',
     registered_at INTEGER,
     created_at INTEGER NOT NULL
   );
   CREATE UNIQUE INDEX nodes_name ON nodes (name) WHERE name IS NOT NULL;

   -- Keyed by node id (§9): renaming a node no longer moves it out of its teams.
   CREATE TABLE team_nodes (
     team_id TEXT NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
     node_id TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
     PRIMARY KEY (team_id, node_id)
   );
   CREATE INDEX team_nodes_node ON team_nodes (node_id);

   CREATE TABLE invites (
     token_hash TEXT PRIMARY KEY,
     user_id TEXT NOT NULL,
     expires_at INTEGER NOT NULL,
     used INTEGER NOT NULL DEFAULT 0 CHECK (used IN (0, 1)),
     created_at INTEGER NOT NULL
   );

   -- ingest_identities with level 'org'; a person's own live in their UserDO.
   CREATE TABLE ingest_identities (
     id TEXT PRIMARY KEY,
     local_part TEXT NOT NULL,
     google_group_email TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     rotated_at INTEGER
   );

   -- Keys (RFC 0001 §8.1), wrapped as Postgres holds them, so they move without unwrapping.
   -- scope is always this org's; it is not repeated in every row.
   CREATE TABLE kek (
     version INTEGER PRIMARY KEY CHECK (version > 0),
     wrapped TEXT NOT NULL,
     state TEXT NOT NULL CHECK (state IN ('active', 'retired')),
     created_at INTEGER NOT NULL
   );
   CREATE UNIQUE INDEX kek_one_active ON kek (state) WHERE state = 'active';
   CREATE TABLE data_keys (
     id TEXT PRIMARY KEY,
     subject TEXT NOT NULL DEFAULT '',
     purpose TEXT NOT NULL CHECK (length(purpose) BETWEEN 1 AND 200),
     kek_version INTEGER NOT NULL REFERENCES kek (version),
     wrapped TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     UNIQUE (subject, purpose)
   );
   -- The org's own grant keys (§8.3): next → active → retiring → retired. The private half is
   -- sealed at grant_signing_keys.private_key in this org's scope (sealed_places.json).
   CREATE TABLE grant_keys (
     kid TEXT PRIMARY KEY CHECK (length(kid) BETWEEN 1 AND 64),
     state TEXT NOT NULL CHECK (state IN ('next', 'active', 'retiring', 'retired')),
     private_key_enc TEXT NOT NULL,
     public_key TEXT NOT NULL,
     created_at INTEGER NOT NULL,
     activated_at INTEGER,
     retiring_at INTEGER,
     retired_at INTEGER
   );
   CREATE UNIQUE INDEX grant_keys_one_active ON grant_keys (state) WHERE state = 'active';

   -- The hot window of the audit log, hash-chained. A row goes only after the archive to R2
   -- has taken it (archived_seq), so nothing can drop a row the archive has not seen.
   CREATE TABLE audit (
     seq INTEGER PRIMARY KEY,
     category TEXT NOT NULL CHECK (category IN ('security', 'query', 'system')),
     action TEXT NOT NULL,
     detail TEXT NOT NULL,
     actor TEXT,
     at INTEGER NOT NULL,
     prev TEXT NOT NULL,
     hash TEXT NOT NULL
   );
   CREATE INDEX audit_category_at ON audit (category, at);
   -- Where the archive has reached: the last seq it holds and that row's hash, which the next
   -- row chains to once the archived rows are gone.
   CREATE TABLE audit_archive (
     one INTEGER PRIMARY KEY CHECK (one = 1), archived_seq INTEGER NOT NULL, head TEXT NOT NULL
   );
   INSERT INTO audit_archive (one, archived_seq, head) VALUES (1, 0, '${GENESIS}');
   CREATE TRIGGER audit_no_update BEFORE UPDATE ON audit
     BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END;
   CREATE TRIGGER audit_no_delete BEFORE DELETE ON audit
     WHEN OLD.seq > (SELECT archived_seq FROM audit_archive)
     BEGIN SELECT RAISE(ABORT, 'audit is append-only until archived'); END;
   CREATE TRIGGER audit_archive_forward BEFORE UPDATE ON audit_archive
     WHEN NEW.archived_seq < OLD.archived_seq
     BEGIN SELECT RAISE(ABORT, 'archived_seq only moves forward'); END;

   -- The outbox (§7.2, P4.4): written in the same transaction as the change that causes it.
   -- AUTOINCREMENT: a seq is never reused once the table drains, or receivers would take a new
   -- effect for one they have already applied.
   CREATE TABLE outbox (
     seq INTEGER PRIMARY KEY AUTOINCREMENT,
     target TEXT NOT NULL,
     kind TEXT NOT NULL,
     payload TEXT NOT NULL,
     attempts INTEGER NOT NULL DEFAULT 0,
     next_at INTEGER NOT NULL,
     created_at INTEGER NOT NULL
   );
   CREATE INDEX outbox_next_at ON outbox (next_at);
   -- What the one alarm is for besides the outbox: name → when it is next due.
   CREATE TABLE timers (name TEXT PRIMARY KEY, at INTEGER NOT NULL);
   CREATE TABLE outbox_dead (
     seq INTEGER PRIMARY KEY,
     target TEXT NOT NULL,
     kind TEXT NOT NULL,
     payload TEXT NOT NULL,
     attempts INTEGER NOT NULL,
     error TEXT NOT NULL,
     dead_at INTEGER NOT NULL
   );`,
  // P4's rollback: which audit rows this object wrote, so its export back carries only those.
  `ALTER TABLE audit ADD COLUMN source TEXT NOT NULL DEFAULT 'orgdo' CHECK (source IN ('orgdo', 'server'));`,
  // The R2 archive (audit.ts): where the window now starts, once rows the archive holds have
  // gone from it, and how far the verifier has recomputed the archive's chain.
  `ALTER TABLE audit_archive ADD COLUMN pruned_seq INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE audit_archive ADD COLUMN pruned_head TEXT NOT NULL DEFAULT '${GENESIS}';
   ALTER TABLE audit_archive ADD COLUMN verified_seq INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE audit_archive ADD COLUMN verified_head TEXT NOT NULL DEFAULT '${GENESIS}';
   CREATE TRIGGER audit_pruned_forward BEFORE UPDATE ON audit_archive
     WHEN NEW.pruned_seq < OLD.pruned_seq OR NEW.pruned_seq > NEW.archived_seq
     BEGIN SELECT RAISE(ABORT, 'pruned_seq only moves forward, and never past archived_seq'); END;`,
  // P5: which nodes are connected, as their NodeDOs report it; a session's grants go only to
  // those (RFC 0001 §6, "presence"). `at` orders the reports: a late one never wins.
  `CREATE TABLE presence (
     node_id TEXT PRIMARY KEY REFERENCES nodes (id) ON DELETE CASCADE,
     online INTEGER NOT NULL CHECK (online IN (0, 1)),
     at INTEGER NOT NULL
   );`,
  // P5.5: the query events' hourly rollups (rollups.ts).
  ROLLUP_SCHEMA,
  // P7: each member's email, sealed at members.email under this org's DEK, and its blind
  // index (the directory's, EMAIL_INDEX_KEY) to find them by; whether their account is
  // activated (a password set or a provider linked); and a deletion's mirror, so lists hide
  // them and the pending deletions can be listed. The account's own state is AccountDO's.
  `CREATE TABLE people (
     user_id TEXT PRIMARY KEY,
     email_enc TEXT NOT NULL,
     email_bidx TEXT NOT NULL UNIQUE CHECK (length(email_bidx) = 64),
     activated INTEGER NOT NULL DEFAULT 0 CHECK (activated IN (0, 1)),
     deleted_at INTEGER,
     deleted_by_user_id TEXT,
     deleted_with_org INTEGER NOT NULL DEFAULT 0 CHECK (deleted_with_org IN (0, 1))
   );`,
  // P7: the latest query events one by one (rollups.ts), for the summary and the activity log.
  RECENT_SCHEMA,
  // P8: whatever the router copies changed, however it did: triggers, so no write path can
  // forget. The next #schedule turns the flag into one effect.
  `CREATE TABLE routing_dirty (one INTEGER PRIMARY KEY CHECK (one = 1));
   CREATE TRIGGER routing_teams_add AFTER INSERT ON teams BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_teams_drop AFTER DELETE ON teams BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_teams_edit AFTER UPDATE OF description ON teams BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_team_nodes_add AFTER INSERT ON team_nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_team_nodes_drop AFTER DELETE ON team_nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_nodes_add AFTER INSERT ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_nodes_drop AFTER DELETE ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_nodes_edit AFTER UPDATE OF description ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;`,
  // A removed node stays as a row, inactive: the router's copy has to hear of that too.
  `CREATE TRIGGER routing_nodes_status AFTER UPDATE OF status ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;`,
  // Each member's name, sealed at members.name under this org's DEK: a copy of the one in
  // their AccountDO (which they alone change), so the people and team lists can show it.
  `ALTER TABLE people ADD COLUMN name_enc TEXT;`,
  // The invite's token itself, sealed at invites.token (its row: the token's hash), so the one
  // valid link can be handed out again; gone once the invite is used or has expired.
  `ALTER TABLE invites ADD COLUMN token_enc TEXT;`,
  // Several computers per person, and servers: owner_user_id is no longer UNIQUE (SQLite can't
  // drop a constraint, so the table is rebuilt), and a node has a kind. A server is the
  // workspace's, owned by no person: its owner_user_id is the synthetic `server:<uuid>`. The
  // children of nodes (team_nodes, presence) are copied aside and dropped first, so dropping
  // nodes cascades into nothing, then rebuilt and refilled, with the triggers on them.
  // server_enroll_keys: the single-use keys that enroll a server, kept as hashes like invites.
  `CREATE TABLE nodes_new (
     id TEXT PRIMARY KEY,
     name TEXT,
     owner_user_id TEXT NOT NULL,
     kind TEXT NOT NULL DEFAULT 'computer' CHECK (kind IN ('computer', 'server')),
     scope TEXT NOT NULL DEFAULT 'company' CHECK (scope IN ('company', 'team')),
     floor TEXT NOT NULL DEFAULT 'A',
     status TEXT NOT NULL DEFAULT 'pending',
     device_public_key TEXT CHECK (device_public_key IS NULL OR (length(device_public_key) = 43 AND device_public_key NOT GLOB '*[^A-Za-z0-9_-]*')),
     description TEXT NOT NULL DEFAULT '',
     registered_at INTEGER,
     created_at INTEGER NOT NULL
   );
   INSERT INTO nodes_new (id, name, owner_user_id, kind, scope, floor, status, device_public_key, description, registered_at, created_at)
     SELECT id, name, owner_user_id, 'computer', scope, floor, status, device_public_key, description, registered_at, created_at FROM nodes;
   CREATE TABLE team_nodes_saved (team_id TEXT NOT NULL, node_id TEXT NOT NULL);
   INSERT INTO team_nodes_saved (team_id, node_id) SELECT team_id, node_id FROM team_nodes;
   CREATE TABLE presence_saved (node_id TEXT NOT NULL, online INTEGER NOT NULL, at INTEGER NOT NULL);
   INSERT INTO presence_saved (node_id, online, at) SELECT node_id, online, at FROM presence;
   DROP TABLE team_nodes;
   DROP TABLE presence;
   DROP TABLE nodes;
   ALTER TABLE nodes_new RENAME TO nodes;
   CREATE UNIQUE INDEX nodes_name ON nodes (name) WHERE name IS NOT NULL;
   CREATE INDEX nodes_owner ON nodes (owner_user_id);
   CREATE TABLE team_nodes (
     team_id TEXT NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
     node_id TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
     PRIMARY KEY (team_id, node_id)
   );
   CREATE INDEX team_nodes_node ON team_nodes (node_id);
   CREATE TABLE presence (
     node_id TEXT PRIMARY KEY REFERENCES nodes (id) ON DELETE CASCADE,
     online INTEGER NOT NULL CHECK (online IN (0, 1)),
     at INTEGER NOT NULL
   );
   INSERT INTO team_nodes (team_id, node_id) SELECT team_id, node_id FROM team_nodes_saved;
   INSERT INTO presence (node_id, online, at) SELECT node_id, online, at FROM presence_saved;
   DROP TABLE team_nodes_saved;
   DROP TABLE presence_saved;
   CREATE TRIGGER routing_team_nodes_add AFTER INSERT ON team_nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_team_nodes_drop AFTER DELETE ON team_nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_nodes_add AFTER INSERT ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_nodes_drop AFTER DELETE ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_nodes_edit AFTER UPDATE OF description ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TRIGGER routing_nodes_status AFTER UPDATE OF status ON nodes BEGIN INSERT OR IGNORE INTO routing_dirty VALUES (1); END;
   CREATE TABLE server_enroll_keys (
     token_hash TEXT PRIMARY KEY,
     expires_at INTEGER NOT NULL,
     used INTEGER NOT NULL DEFAULT 0 CHECK (used IN (0, 1)),
     created_by TEXT NOT NULL,
     created_at INTEGER NOT NULL
   );`,
  // The workspace's routing key (routing-keys.ts): what every node keys its Bloom filters with.
  ROUTING_KEYS_STEP,
];

/** Where a person's history is sealed (sealed_places.json), each under a DEK of its own; with it, a finished question's last frame and their Drive files' names. */
export const HISTORY_PLACES = [
  "conversations.title", "conversations.preview", "messages.content", "messages.sources", "messages.context", "questions.final",
  // P7: the names of the person's Drive files synced to their node.
  "user_ingest_file_cache.name",
] as const satisfies readonly PlaceName[];

/**
 * Internals are `#private`: Workers RPC can call any method on the prototype, TypeScript's
 * `private` included, so the public methods are exactly the RPC surface.
 */
export class OrgDO extends DurableObject<Env> {
  private readonly sql: SqlStorage;
  #keys: OrgKeys | null = null;
  #grantKeys: OrgGrantKeys | null = null;
  #routingKeys: RoutingKeys | null = null;
  #outbox: Outbox | null = null;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    // Synchronous SQL in the constructor: it finishes before the object takes any event.
    migrate(this.sql, STEPS);
  }

  // --- Identity (RFC 0001 §5.3) ------------------------------------------------------------

  /** This object's org, if it has one and `orgId` names it. Throws {@link WrongOrgError}. */
  #identity(orgId: string): Identity {
    if (!this.#named(orgId)) throw new WrongOrgError("not this org");
    const row = this.sql.exec<Identity>("SELECT org_id, name, owner_user_id, created_at FROM identity").toArray()[0];
    if (row === undefined || row.org_id !== orgId) throw new WrongOrgError("not this org");
    return row;
  }

  /** Whether this object's name (org:{org_id}) is `orgId`'s; an unnamed one (a test's) has only its stored identity. */
  #named(orgId: string): boolean {
    const name = this.ctx.id.name;
    return name === undefined || name === `org:${orgId}`;
  }

  /**
   * Make this object org `orgId`'s. Idempotent for the same org and owner; any other call is
   * refused, so an object named after one org can never come to hold another's data.
   */
  async create(orgId: string, org: { name: string; ownerUserId: string }): Promise<void> {
    if (!UUID.test(orgId) || !UUID.test(org.ownerUserId)) throw new WrongOrgError("not a canonical id");
    if (!this.#named(orgId)) throw new WrongOrgError("not this org");
    const row = this.sql.exec<Identity>("SELECT org_id, name, owner_user_id, created_at FROM identity").toArray()[0];
    if (row !== undefined) {
      if (row.org_id !== orgId || row.owner_user_id !== org.ownerUserId) throw new WrongOrgError("not this org");
      return;
    }
    const now = Date.now();
    this.ctx.storage.transactionSync(() => {
      this.sql.exec(
        "INSERT INTO identity (one, org_id, name, owner_user_id, created_at) VALUES (1, ?, ?, ?, ?)",
        orgId, org.name, org.ownerUserId, now,
      );
      this.#audit("system", "org_created", { owner_user_id: org.ownerUserId }, null, now);
      // Born on its object, it is the org's authority from the start: its audit chain goes to
      // the R2 archive hourly, and is verified daily (audit.ts).
      this.sql.exec("INSERT INTO timers (name, at) VALUES ('audit_archive', ?) ON CONFLICT (name) DO NOTHING", now + ARCHIVE_EVERY_MS);
      this.sql.exec("INSERT INTO timers (name, at) VALUES ('audit_verify', ?) ON CONFLICT (name) DO NOTHING", now + VERIFY_EVERY_MS);
    });
    await this.#schedule();
  }

  #flag(name: string): string | undefined {
    return this.sql.exec<{ value: string }>("SELECT value FROM flags WHERE name = ?", name).toArray()[0]?.value;
  }

  #setFlag(name: string, value: string): void {
    this.sql.exec("INSERT INTO flags (name, value) VALUES (?, ?) ON CONFLICT (name) DO UPDATE SET value = excluded.value", name, value);
  }

  // --- The node registry (P4.8) -----------------------------------------------------------

  /**
   * Whether `nodeId` may connect now, with its device key and its config; null if not. The
   * server's device_node, over this org's registry: active, keyed, and run by someone still
   * in the workspace whose account is not deleted.
   */
  nodeKey(orgId: string, nodeId: string): { ok: true; nodeName: string; devicePublicKey: string; config: { floor: string; issuer: string } } | null {
    const { owner_user_id: owner } = this.#identity(orgId);
    const row = this.sql.exec<{ name: string | null; device_public_key: string; floor: string; owner_user_id: string; kind: string }>(
      "SELECT name, device_public_key, floor, owner_user_id, kind FROM nodes WHERE id = ? AND status = 'active' AND device_public_key IS NOT NULL",
      nodeId,
    ).toArray()[0];
    if (row === undefined) return null;
    // A server is the workspace's: no member runs it, so there is no account to check.
    const server = row.kind === "server" && row.owner_user_id.startsWith(SERVER_OWNER_PREFIX);
    const inWorkspace = server || row.owner_user_id === owner
      || this.sql.exec("SELECT 1 FROM members WHERE user_id = ?", row.owner_user_id).toArray().length > 0;
    if (!inWorkspace) return null;
    // P7: an owner whose account is deleted (pending its purge) connects nothing.
    if (!server && this.sql.exec("SELECT 1 FROM people WHERE user_id = ? AND deleted_at IS NOT NULL", row.owner_user_id).toArray().length > 0) return null;
    return {
      ok: true, nodeName: row.name ?? "", devicePublicKey: row.device_public_key,
      config: { floor: row.floor, issuer: this.env.GRANT_ISSUER.trim() || "swarm-server" },
    };
  }

  // --- The admin API (P4.8) ---------------------------------------------------------------

  /**
   * One admin request from `caller`, verified by the gateway: the server's answer, as it
   * would give it. The body travels as JSON text (an RPC type for any JSON is too deep).
   */
  async admin(orgId: string, caller: Caller, request: AdminRequest): Promise<{ status: number; json: string }> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    if (!UUID.test(caller.userId)) return { status: 401, json: JSON.stringify({ detail: "Invalid or malformed token" }) };
    const result = await new OrgAdmin(this.#adminContext(orgId, ownerId, name), caller).run(request);
    await this.#schedule();
    return { status: result.status, json: JSON.stringify(result.body) };
  }

  #adminContext(orgId: string, ownerId: string, orgName: string): AdminContext {
    const outbox = this.#outboxOf();
    const node = (nodeId: string) => this.env.NODE.getByName(`node:${orgId}:${nodeId}`);
    const keys = () => {
      this.#grantsOf(orgId);
      if (this.#keys === null) throw new WrongOrgError("not this org");
      return this.#keys;
    };
    return {
      sql: this.sql,
      orgId,
      ownerId,
      orgName,
      issuer: this.env.GRANT_ISSUER.trim() || "swarm-server",
      graceMs: graceDays(this.env) * 24 * 3600 * 1000,
      transaction: (fn) => this.ctx.storage.transactionSync(fn),
      audit: (category, action, detail, actor) => { this.#appendAudit(category, action, detail, actor, Date.now()); },
      effect: (target, kind, payload) => { outbox?.enqueue(target, kind, payload); },
      bumpEpoch: () => this.#bumpEpoch(),
      command: async (nodeId, frame) => node(nodeId).command(orgId, nodeId, frame),
      nodeStats: async (nodeId) => node(nodeId).stats(orgId, nodeId),
      routingStatus: async () => this.env.ROUTER.getByName(`router:${orgId}`).status(orgId),
      setRoutingMode: (mode) => {
        this.#setFlag("routing_mode", mode);
        this.sql.exec("INSERT OR IGNORE INTO routing_dirty VALUES (1)");
      },
      rulesAt: async (nodeId, level) => node(nodeId).rulesAt(orgId, nodeId, level),
      rules: async (nodeId, op) => node(nodeId).rules(orgId, nodeId, await this.#pathKeys(orgId), op),
      sealEmail: (userId, email) => keys().seal(email, "members.email", { row: userId, subject: userId }),
      openEmail: (userId, sealed) => keys().open(sealed, "members.email", { row: userId, subject: userId }),
      sealInvite: (tokenHash, userId, token) => keys().seal(token, "invites.token", { row: tokenHash, subject: userId }),
      openInvite: (tokenHash, userId, sealed) => keys().open(sealed, "invites.token", { row: tokenHash, subject: userId }),
      sealName: (userId, name) => keys().seal(name, "members.name", { row: userId, subject: userId }),
      openName: (userId, sealed) => keys().open(sealed, "members.name", { row: userId, subject: userId }),
      emailIndex: (email) => emailIndex(this.env, email),
      mail: (m) => send(this.env, m),
    };
  }

  // --- People across objects (P7): control's steps between these, around AccountDO and D1 -

  /**
   * One step of adding, deleting or restoring a person, for `caller`. control runs them in
   * order around the account and the directory (src/accounts/people.ts): the check first,
   * before anything is written; then the change here once the account side is done.
   */
  async people(orgId: string, caller: Caller, op: PeopleOp): Promise<{ status: number; json: string }> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    if (!UUID.test(caller.userId)) return { status: 401, json: JSON.stringify({ detail: "Invalid or malformed token" }) };
    const admin = new OrgAdmin(this.#adminContext(orgId, ownerId, name), caller);
    let body: unknown;
    try {
      switch (op.op) {
        case "checkAdd": body = await admin.checkAdd(op.body, op.limit ?? null); break;
        case "add": {
          const minted = await admin.addPerson(op.person, op.limit ?? null);
          body = { token: minted.token, expires_at: minted.expiresAt };
          break;
        }
        case "inviteLink": {
          const minted = await admin.inviteLink(op.email, op.resend);
          body = { user_id: minted.userId, token: minted.token, expires_at: minted.expiresAt, workspace: name };
          break;
        }
        case "checkDelete": body = await admin.checkDelete(op.email); break;
        case "deleted": {
          const nodes = admin.personDeleted(op.userId, op.at, op.days);
          for (const nodeId of nodes) await this.env.NODE.getByName(`node:${orgId}:${nodeId}`).close(orgId, nodeId, 4003, "Account deleted");
          body = { nodes: nodes.length };
          break;
        }
        case "checkRestore": body = await admin.checkRestore(op.email, op.limit ?? null); break;
        case "restored": admin.personRestored(op.userId); body = { ok: true }; break;
      }
    } catch (err) {
      if (err instanceof Refused) return { status: err.status, json: JSON.stringify(err.body()) };
      throw err;
    }
    await this.#schedule();
    return { status: 200, json: JSON.stringify(body) };
  }

  /**
   * POST /aligner/register for `caller`: their node made or updated, with its device key.
   * The server's answer, without the node's bearer token: a node signs each call with its
   * device key (P7, plan §7). A new key closes the socket the old one opened. `limits` are the
   * plan's on computers (null: none), checked in the same transaction as the write.
   */
  async registerNode(
    orgId: string, caller: Caller, node: { nodeName: string; devicePublicKey: string | null }, limits: NodeLimits | null = null,
  ): Promise<{ status: number; json: string }> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    const admin = new OrgAdmin(this.#adminContext(orgId, ownerId, name), caller);
    let r;
    try {
      r = admin.registerNode(node.nodeName, node.devicePublicKey, limits);
    } catch (err) {
      if (err instanceof Refused) return { status: err.status, json: JSON.stringify(err.body()) };
      throw err;
    }
    if (r.keyChanged) await this.env.NODE.getByName(`node:${orgId}:${r.nodeId}`).close(orgId, r.nodeId, 4003, "Device key replaced");
    log("node_registered", { org_id: orgId, node_id: r.nodeId, device_key: r.deviceKey ? 1 : 0 });
    return { status: 200, json: JSON.stringify(this.#registered(orgId, r)) };
  }

  #registered(orgId: string, r: Registered) {
    return {
      orchestrator_id: orgId, grant_issuer: this.env.GRANT_ISSUER.trim() || "swarm-server",
      grant_keys_path: `/.well-known/swarm-grant-keys/${orgId}`, node_id: r.nodeId, node_name: r.nodeName, role: r.role,
      clearance: r.clearance, min_clearance: r.floor, scope: r.scope, device_key: r.deviceKey,
    };
  }

  /** POST /relay/server-nodes/enroll-key for `caller`, a workspace admin: a key, good for a day, that enrolls one server. */
  async createServerKey(orgId: string, caller: Caller, limit: number | null): Promise<{ status: number; json: string }> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    if (!UUID.test(caller.userId)) return { status: 401, json: JSON.stringify({ detail: "Invalid or malformed token" }) };
    try {
      const made = await new OrgAdmin(this.#adminContext(orgId, ownerId, name), caller).createServerKey(limit);
      await this.#schedule();
      return { status: 200, json: JSON.stringify({ key: made.key, expires_at: new Date(made.expiresAt).toISOString() }) };
    } catch (err) {
      if (err instanceof Refused) return { status: err.status, json: JSON.stringify(err.body()) };
      throw err;
    }
  }

  /** POST /aligner/enroll: a server with a key from {@link createServerKey}; no one signed in. */
  async enrollServer(
    orgId: string, enrolment: { secret: string; nodeName: string; devicePublicKey: string }, limits: NodeLimits | null,
  ): Promise<{ status: number; json: string }> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    try {
      const r = await new OrgAdmin(this.#adminContext(orgId, ownerId, name), { userId: "", email: "" })
        .enrollServer(enrolment.secret, enrolment.nodeName, enrolment.devicePublicKey, limits);
      await this.#schedule();
      log("server_enrolled", { org_id: orgId, node_id: r.nodeId });
      return { status: 200, json: JSON.stringify(this.#registered(orgId, r)) };
    } catch (err) {
      if (err instanceof Refused) return { status: err.status, json: JSON.stringify(err.body()) };
      throw err;
    }
  }

  /** Who runs node `nodeId` (its owner's account), or null if it is not this org's or is a server (the workspace's, no one's account). */
  nodeOwner(orgId: string, nodeId: string): string | null {
    this.#identity(orgId);
    return this.sql.exec<{ owner_user_id: string }>("SELECT owner_user_id FROM nodes WHERE id = ? AND kind = 'computer'", nodeId).toArray()[0]?.owner_user_id ?? null;
  }

  /** WS /relay/nodes/{node}/logs: the node `caller` may watch, or why not. */
  watchNode(orgId: string, caller: Caller, nodeName: string): { ok: true; nodeId: string } | { ok: false; status: number; detail: string } {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    try {
      return { ok: true, nodeId: new OrgAdmin(this.#adminContext(orgId, ownerId, name), caller).nodeWatcher(nodeName) };
    } catch (err) {
      if (err instanceof Refused) return { ok: false, status: err.status, detail: err.detail };
      throw err;
    }
  }

  /**
   * What the workspace holds of what its plan limits (people, computers, servers), for `userId` if they
   * are its owner or one of its admins; null for anyone else.
   */
  usageFor(orgId: string, userId: string): { people: number; computers: number; servers: number; maxPerPerson: number } | null {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    const role = this.sql.exec<{ role: string }>("SELECT role FROM members WHERE user_id = ?", userId).toArray()[0]?.role;
    if (userId !== ownerId && role !== "admin") return null;
    return new OrgAdmin(this.#adminContext(orgId, ownerId, name), { userId, email: "" }).usage();
  }

  /** A member's workspace role and baseline clearance (for /auth/me); null if they are not one. */
  membership(orgId: string, userId: string): { role: string; clearance: string } | null {
    this.#identity(orgId);
    return this.sql.exec<{ role: string; clearance: string }>("SELECT role, clearance FROM members WHERE user_id = ?", userId).toArray()[0] ?? null;
  }

  /** The org's name and owner. */
  about(orgId: string): { name: string; ownerUserId: string } {
    const { name, owner_user_id: ownerUserId } = this.#identity(orgId);
    return { name, ownerUserId };
  }

  /**
   * The member's name changed in their account (theirs to change; a provider may fill an empty
   * one): the copy the lists read follows. Nothing if they are not in this workspace.
   */
  async setName(orgId: string, userId: string, personName: string | null): Promise<void> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    await new OrgAdmin(this.#adminContext(orgId, ownerId, name), { userId, email: "" }).nameChanged(userId, personName);
  }

  /** Their account was activated (a password set, or a provider linked): no longer "pending". */
  activated(orgId: string, userId: string): void {
    this.#identity(orgId);
    this.sql.exec("UPDATE people SET activated = 1 WHERE user_id = ?", userId);
  }

  // --- The workspace's life (P7.4): provisioning, deletion, restore, purge ------------------

  /** Provision: the owner, seated as the server's _grant_owner_admin seats them (admin, ZZ), with their email and name. */
  async seatOwner(orgId: string, owner: { userId: string; email: string; name?: string | null }): Promise<void> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    if (owner.userId !== ownerId) throw new WrongOrgError("not this org's owner");
    const ctx = this.#adminContext(orgId, ownerId, name);
    const sealed = await ctx.sealEmail(owner.userId, owner.email);
    const nameEnc = owner.name ? await ctx.sealName(owner.userId, owner.name) : null;
    const bidx = await ctx.emailIndex(owner.email);
    this.ctx.storage.transactionSync(() => {
      this.sql.exec(
        "INSERT INTO people (user_id, email_enc, email_bidx, activated, name_enc) VALUES (?, ?, ?, 1, ?)"
        + " ON CONFLICT (user_id) DO UPDATE SET email_enc = excluded.email_enc, email_bidx = excluded.email_bidx, activated = 1, name_enc = excluded.name_enc",
        owner.userId, sealed, bidx, nameEnc,
      );
      this.sql.exec(
        "INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'admin', 'ZZ', ?) ON CONFLICT (user_id) DO UPDATE SET role = 'admin'",
        owner.userId, Date.now(),
      );
      this.#bumpEpoch();
    });
  }

  /** When the workspace was suspended (its owner deleted it), or null. */
  suspendedAt(orgId: string): number | null {
    this.#identity(orgId);
    const at = this.#flag("suspended_at");
    return at === undefined ? null : Number(at);
  }

  async #emailsOf(orgId: string, userIds: readonly string[]): Promise<{ userId: string; email: string }[]> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    const ctx = this.#adminContext(orgId, ownerId, name);
    const out: { userId: string; email: string }[] = [];
    for (const userId of userIds) {
      const row = this.sql.exec<{ email_enc: string }>("SELECT email_enc FROM people WHERE user_id = ?", userId).toArray()[0];
      if (row !== undefined) out.push({ userId, email: await ctx.openEmail(userId, row.email_enc) });
    }
    return out;
  }

  /**
   * The owner deleted the workspace (soft_delete_account): it is suspended, everyone else in
   * it is taken down with it, its nodes are cut off, and it is recorded. Returns who was taken
   * down (with their emails, to be told) and the org's name. Idempotent: a second call
   * returns the same people and changes nothing.
   */
  async suspend(orgId: string, at: number, byEmail: string, days: number): Promise<{ name: string; members: { userId: string; email: string }[] }> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    if (this.#flag("suspended_at") === undefined) {
      const taken = this.ctx.storage.transactionSync(() => {
        this.#setFlag("suspended_at", String(at));
        const ids = this.sql.exec<{ user_id: string }>(
          "UPDATE people SET deleted_at = ?, deleted_with_org = 1 WHERE deleted_at IS NULL AND user_id <> ? AND user_id IN (SELECT user_id FROM members) RETURNING user_id",
          at, ownerId,
        ).toArray().length;
        this.#bumpEpoch();
        this.#appendAudit("security", "workspace_deletion_scheduled",
          `${byEmail} deleted the workspace; ${String(ids)} member(s) notified. It is suspended and will be permanently deleted after ${String(days)} days unless its owner signs in.`,
          byEmail, Date.now());
        return ids;
      });
      log("org_suspended", { org_id: orgId, members: taken });
      for (const n of this.sql.exec<{ id: string }>("SELECT id FROM nodes").toArray()) {
        await this.env.NODE.getByName(`node:${orgId}:${n.id}`).close(orgId, n.id, 4003, "Workspace deleted");
      }
    }
    const ids = this.sql.exec<{ user_id: string }>("SELECT user_id FROM people WHERE deleted_with_org = 1").toArray().map((r) => r.user_id);
    return { name, members: await this.#emailsOf(orgId, ids) };
  }

  /** The owner signed in during the grace period: the workspace and everyone it took down are back. Returns who, to be told. */
  async resume(orgId: string, ownerEmail: string): Promise<{ name: string; members: { userId: string; email: string }[] }> {
    const { name } = this.#identity(orgId);
    if (this.#flag("suspended_at") === undefined) return { name, members: [] };
    const ids = this.sql.exec<{ user_id: string }>("SELECT user_id FROM people WHERE deleted_with_org = 1").toArray().map((r) => r.user_id);
    const members = await this.#emailsOf(orgId, ids);
    this.ctx.storage.transactionSync(() => {
      this.sql.exec("DELETE FROM flags WHERE name = 'suspended_at'");
      this.sql.exec("UPDATE people SET deleted_at = NULL, deleted_by_user_id = NULL, deleted_with_org = 0 WHERE deleted_with_org = 1");
      this.#bumpEpoch();
      this.#appendAudit("security", "workspace_restored",
        `${ownerEmail} (the owner) signed in during the grace period; the workspace and ${String(ids.length)} other member(s) were restored.`,
        ownerEmail, Date.now());
    });
    log("org_resumed", { org_id: orgId, members: ids.length });
    return { name, members };
  }

  /** Everyone in the workspace and every node it has: what a purge or the reconciler walks. */
  roster(orgId: string): { members: string[]; nodes: string[] } {
    this.#identity(orgId);
    return {
      members: this.sql.exec<{ user_id: string }>("SELECT user_id FROM members ORDER BY user_id").toArray().map((r) => r.user_id),
      nodes: this.sql.exec<{ id: string }>("SELECT id FROM nodes ORDER BY id").toArray().map((r) => r.id),
    };
  }

  /** A member's account was purged: every row about them goes, their nodes too. Returns those nodes, for their objects to go. */
  async forget(orgId: string, userId: string): Promise<{ nodes: string[] }> {
    this.#identity(orgId);
    const forgotten = this.ctx.storage.transactionSync(() => {
      const nodes = this.sql.exec<{ id: string }>("SELECT id FROM nodes WHERE owner_user_id = ?", userId).toArray().map((r) => r.id);
      for (const id of nodes) this.sql.exec("DELETE FROM nodes WHERE id = ?", id);
      this.sql.exec("DELETE FROM team_members WHERE user_id = ?", userId);
      this.sql.exec("DELETE FROM invites WHERE user_id = ?", userId);
      this.sql.exec("DELETE FROM members WHERE user_id = ?", userId);
      this.sql.exec("DELETE FROM people WHERE user_id = ?", userId);
      this.#bumpEpoch();
      return { nodes };
    });
    await this.#schedule();
    return forgotten;
  }

  /**
   * The workspace's purge (DeleteWorkspace): everything this object holds goes, its keys with
   * it, so whatever ciphertext survives elsewhere no longer opens (crypto-shredding, RFC 0001
   * §13.2; with a shared KMS key, PITR's 30 days still hold the wrapped KEK).
   */
  async destroy(orgId: string): Promise<void> {
    this.#identity(orgId);
    this.#keys = null;
    this.#grantKeys = null;
    this.#routingKeys = null;
    this.#outbox = null;
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
    log("org_destroyed", { org_id: orgId });
    migrate(this.sql, STEPS);
  }

  // --- Invites (P7) ------------------------------------------------------------------------

  /** The invite whose token hashes to `tokenHash`, if there is one: whose, and its state. */
  async invite(orgId: string, tokenHash: string): Promise<{ userId: string; email: string; orgName: string; used: boolean; expired: boolean } | null> {
    const { name, owner_user_id: ownerId } = this.#identity(orgId);
    const row = this.sql.exec<{ user_id: string; expires_at: number; used: number }>(
      "SELECT user_id, expires_at, used FROM invites WHERE token_hash = ?", tokenHash,
    ).toArray()[0];
    if (row === undefined) return null;
    // An expired link keeps no sealed copy.
    if (Date.now() >= row.expires_at) this.sql.exec("UPDATE invites SET token_enc = NULL WHERE token_hash = ?", tokenHash);
    const person = this.sql.exec<{ email_enc: string }>("SELECT email_enc FROM people WHERE user_id = ? AND deleted_at IS NULL", row.user_id).toArray()[0];
    if (person === undefined) return null;
    const email = await this.#adminContext(orgId, ownerId, name).openEmail(row.user_id, person.email_enc);
    return { userId: row.user_id, email, orgName: name, used: row.used === 1, expired: Date.now() >= row.expires_at };
  }

  /** Spend an invite: whether this call did (a second accept finds it used). */
  useInvite(orgId: string, tokenHash: string): boolean {
    this.#identity(orgId);
    return this.ctx.storage.transactionSync(() => {
      const row = this.sql.exec<{ user_id: string }>("UPDATE invites SET used = 1, token_enc = NULL WHERE token_hash = ? AND used = 0 RETURNING user_id", tokenHash).toArray()[0];
      if (row === undefined) return false;
      // Whatever else was out for them is spent with it, its sealed copy gone.
      this.sql.exec("UPDATE invites SET used = 1, token_enc = NULL WHERE user_id = ? AND used = 0", row.user_id);
      this.sql.exec("UPDATE people SET activated = 1 WHERE user_id = ?", row.user_id);
      return true;
    });
  }

  /** The invite link of a member still pending (resend-invite): the valid one, or a new one if none is; null if they are not one. */
  async newInvite(orgId: string, userId: string): Promise<{ token: string; orgName: string } | null> {
    const { name, owner_user_id: ownerId } = this.#identity(orgId);
    if (this.sql.exec("SELECT 1 FROM members m JOIN people p ON p.user_id = m.user_id WHERE m.user_id = ? AND p.deleted_at IS NULL", userId).toArray().length === 0) return null;
    const { token } = await issueInvite(this.#adminContext(orgId, ownerId, name), userId);
    return { token, orgName: name };
  }

  /**
   * The keys a node's rules are sealed and indexed under: org-wide DEKs of this org's scope,
   * as the server's are, so every node's object gets the same ones and nothing more (§8.1).
   */
  async #pathKeys(orgId: string): Promise<PathKeys> {
    this.#grantsOf(orgId);
    const keys = this.#keys;
    if (keys === null) throw new WrongOrgError("not this org");
    return {
      current: await keys.dataKey("node_classifications.path"),
      history: await keys.dataKey("node_classification_history.path"),
      unmatched: await keys.dataKey("node_manifest_state.unmatched"),
      index: await deriveIndexKey((await keys.dataKey("index:classification.path")).key),
    };
  }

  /**
   * A node's own call for its rules (/aligner/classifications*), by the name its token
   * carries: the list, the version, or its status report (what it has applied, its retag,
   * and its rules that match no file).
   */
  async nodeRules(orgId: string, nodeName: string, op: NodeRulesOp): Promise<{ status: number; json: string }> {
    const { owner_user_id: ownerId, name } = this.#identity(orgId);
    const row = this.sql.exec<{ id: string }>("SELECT id FROM nodes WHERE name = ?", nodeName).toArray()[0];
    if (row === undefined) return { status: 403, json: JSON.stringify({ detail: "Node not registered in this workspace" }) };
    const json = await this.env.NODE.getByName(`node:${orgId}:${row.id}`).rules(orgId, row.id, await this.#pathKeys(orgId), op);
    if (op.op === "unmatched") return { status: 204, json: "" };
    const admin = new OrgAdmin(this.#adminContext(orgId, ownerId, name), { userId: "", email: "" });
    return { status: 200, json: JSON.stringify(await admin.withEmails(JSON.parse(json))) };
  }

  #bumpEpoch(): number {
    return this.sql.exec<{ epoch: number }>("UPDATE policy SET epoch = epoch + 1 RETURNING epoch").one().epoch;
  }

  // --- Policy epoch ------------------------------------------------------------------------

  /** The policy epoch: every grant is minted at one, and receivers apply effects by it (§7.2). */
  epoch(orgId: string): number {
    this.#identity(orgId);
    return this.sql.exec<{ epoch: number }>("SELECT epoch FROM policy").one().epoch;
  }

  // --- Keys (P4.2) ------------------------------------------------------------------------

  /** This org's key service and grant keys, made on first use (the root is read only then). */
  #grantsOf(orgId: string): OrgGrantKeys {
    this.#identity(orgId);
    this.#keys ??= new OrgKeys(this.sql, () => rootFromEnv(this.env), `org:${orgId}`);
    this.#grantKeys ??= new OrgGrantKeys(this.sql, this.#keys);
    return this.#grantKeys;
  }

  #routingKeysOf(orgId: string): RoutingKeys {
    this.#grantsOf(orgId);
    if (this.#keys === null) throw new WrongOrgError("not this org");
    this.#routingKeys ??= new RoutingKeys(this.sql, this.#keys);
    return this.#routingKeys;
  }

  /**
   * The workspace's routing key, made on first use: for NodeDO to send node `nodeId` in its
   * `routing_key` frame (null unless that node may connect now), or for RouterDO (`nodeId`
   * null). Only those two call it; no API answer carries it, and it is never logged.
   */
  async routingKey(orgId: string, nodeId: string | null): Promise<RoutingKey | null> {
    if (nodeId !== null && this.nodeKey(orgId, nodeId) === null) return null;
    const keys = this.#routingKeysOf(orgId);
    const hadOne = keys.activeId() !== null;
    const key = await keys.active();
    // The router learns the id it must match filters against with its next snapshot.
    if (!hadOne) {
      this.sql.exec("INSERT OR IGNORE INTO routing_dirty VALUES (1)");
      await this.#schedule();
    }
    return key;
  }

  /**
   * Rotate the routing key now (an operator's request, AdminApi.rotateRoutingKey): a new key and
   * id; the router stops reading filters under the old id with its next snapshot, and every
   * node is sent the new key, on which it rebuilds its filters and sends its profile again.
   */
  async rotateRoutingKey(orgId: string, actor: string): Promise<{ keyId: string }> {
    const keys = this.#routingKeysOf(orgId);
    const keyId = await keys.rotate((fn) => { this.ctx.storage.transactionSync(fn); }, (id) => {
      const outbox = this.#outboxOf();
      for (const { id: nodeId } of this.sql.exec<{ id: string }>("SELECT id FROM nodes WHERE status = 'active' ORDER BY id").toArray()) {
        outbox?.enqueue(`node:${orgId}:${nodeId}`, ROUTING_KEY_EFFECT, { key_id: id });
      }
      this.sql.exec("INSERT OR IGNORE INTO routing_dirty VALUES (1)");
      this.#audit("security", "routing_key_rotated", { key_id: id }, actor);
    });
    await this.#schedule();
    return { keyId };
  }

  /** The routing keys' ids, states and times, for operators: never a key. */
  routingKeyIds(orgId: string): { key_id: string; state: string; created_at: number; retired_at: number | null }[] {
    return this.#routingKeysOf(orgId).listing();
  }

  /** The JWKS aligners of this org verify grants with (§8.3), served at /.well-known/swarm-grant-keys/{org_id}. */
  async jwks(orgId: string): Promise<{ keys: Jwk[] }> {
    const grantKeys = this.#grantsOf(orgId);
    const published = await grantKeys.published();
    await this.#scheduleKeys(grantKeys);
    return published;
  }

  async #scheduleKeys(grantKeys: OrgGrantKeys): Promise<void> {
    if (this.sql.exec("SELECT 1 FROM timers WHERE name = 'grant_keys'").toArray().length > 0) return;
    await this.#keysDue(await grantKeys.maintain(Date.now()));
  }

  async #keysDue(due: number | null): Promise<void> {
    if (due === null) this.sql.exec("DELETE FROM timers WHERE name = 'grant_keys'");
    else this.sql.exec("INSERT INTO timers (name, at) VALUES ('grant_keys', ?) ON CONFLICT (name) DO UPDATE SET at = excluded.at", due);
    await this.#schedule();
  }

  // --- The alarm: the outbox, then the grant keys and the audit archive --------------------

  /** Set the alarm for whatever is due first, unless it is already set no later. */
  async #schedule(): Promise<void> {
    this.#routingDue();
    const timer = this.sql.exec<{ at: number | null }>("SELECT min(at) AS at FROM timers").one().at;
    const effects = this.#outboxOf()?.nextDue() ?? null;
    const due = [timer, effects].filter((t): t is number => t !== null);
    if (due.length === 0) return;
    const at = Math.min(...due);
    const current = await this.ctx.storage.getAlarm();
    if (current === null || current > at) await this.ctx.storage.setAlarm(at);
  }

  /** The router's copy is behind: one effect, whose snapshot is taken as it is delivered, so it is never stale. */
  #routingDue(): void {
    if (this.sql.exec("DELETE FROM routing_dirty RETURNING one").toArray().length === 0) return;
    const orgId = this.sql.exec<{ org_id: string }>("SELECT org_id FROM identity").toArray()[0]?.org_id;
    if (orgId !== undefined) this.#outboxOf()?.enqueue(`router:${orgId}`, ROUTING_METADATA, {});
  }

  /** What the router copies: the active nodes with their teams and descriptions, and the teams'. */
  #routingMetadata(): RoutingMetadata {
    const teams = new Map<string, string[]>();
    for (const { node_id: node, team_id: team } of this.sql.exec<{ node_id: string; team_id: string }>("SELECT node_id, team_id FROM team_nodes ORDER BY team_id").toArray()) {
      teams.set(node, [...(teams.get(node) ?? []), team]);
    }
    return {
      mode: routingMode(this.#flag("routing_mode")),
      routingKeyId: this.sql.exec<{ key_id: string }>("SELECT key_id FROM routing_keys WHERE state = 'active'").toArray()[0]?.key_id ?? null,
      nodes: this.sql.exec<{ id: string; description: string }>("SELECT id, description FROM nodes WHERE status = 'active' ORDER BY id").toArray()
        .map((n) => ({ id: n.id, description: n.description, teams: teams.get(n.id) ?? [] })),
      teams: this.sql.exec<{ id: string; description: string }>("SELECT id, description FROM teams ORDER BY id").toArray()
        .map((t) => ({ id: t.id, description: t.description })),
    };
  }

  override async alarm(): Promise<void> {
    try {
      await this.#alarm();
    } catch (err) {
      await report(targetOf(this.env, "control"), err, { where: "org_alarm" });
      throw err;
    }
  }

  async #alarm(): Promise<void> {
    const identity = this.sql.exec<{ org_id: string }>("SELECT org_id FROM identity").toArray()[0];
    if (identity === undefined) return;
    const orgId = identity.org_id;
    const now = Date.now();
    const outbox = this.#outboxOf();
    if (outbox !== null) {
      const { dead } = await outbox.drain((target, effect) => this.#deliver(orgId, target, effect), now);
      if (dead > 0) await alert(targetOf(this.env, "control"), "outbox_dead", { org_id: orgId, dead });
    }
    // Cheap, and its own judge of what is due: run whenever the org has grant keys.
    if (this.sql.exec("SELECT 1 FROM timers WHERE name = 'grant_keys'").toArray().length > 0) {
      await this.#keysDue(await this.#grantsOf(orgId).maintain(now));
    }
    await this.#archiveDue(orgId, now);
    await this.#schedule();
  }

  // --- The audit archive (audit.ts) --------------------------------------------------------

  #archive(orgId: string): AuditArchive {
    return new AuditArchive(this.sql, this.ctx.storage, this.env.AUDIT, orgId);
  }

  /** Ship, prune and verify, each when its timer is due. A failure waits and tries again; a broken chain is alerted on. */
  async #archiveDue(orgId: string, now: number): Promise<void> {
    const due = (name: string) => (this.sql.exec<{ at: number }>("SELECT at FROM timers WHERE name = ?", name).toArray()[0]?.at ?? Infinity) <= now;
    const next = (name: string, at: number) => this.sql.exec("UPDATE timers SET at = ? WHERE name = ?", at, name);
    const archive = this.#archive(orgId);
    if (due("audit_archive")) {
      try {
        const { more } = await archive.ship();
        archive.prune(now);
        next("audit_archive", more ? now + 1_000 : now + ARCHIVE_EVERY_MS);
      } catch (err) {
        this.#archiveFailed(orgId, "audit_archive", err, now);
      }
    }
    if (due("audit_verify")) {
      try {
        const { ok, more } = await archive.verify();
        if (!ok) {
          this.#setFlag("audit_archive_broken", String(now));
          await alert(targetOf(this.env, "control"), "audit_chain_broken", { org_id: orgId });
        }
        next("audit_verify", more && ok ? now + 1_000 : now + VERIFY_EVERY_MS);
      } catch (err) {
        this.#archiveFailed(orgId, "audit_verify", err, now);
      }
    }
  }

  #archiveFailed(orgId: string, timer: string, err: unknown, now: number): void {
    const broken = err instanceof ArchiveBrokenError;
    if (broken) {
      this.#setFlag("audit_archive_broken", String(now));
      this.ctx.waitUntil(alert(targetOf(this.env, "control"), "audit_archive_broken", { org_id: orgId, timer }));
    }
    log(`${timer}_failed`, { org_id: orgId, error_type: err instanceof Error ? err.name : typeof err });
    // The bucket away: soon. Broken: nothing moves past it until an operator looks, so hourly.
    this.sql.exec("UPDATE timers SET at = ? WHERE name = ?", now + (broken ? ARCHIVE_EVERY_MS : 5 * 60 * 1000), timer);
  }

  /** For operators and alerts: how far the archive, the window and the verifier have got. */
  archiveStats(orgId: string): {
    archivedSeq: number; prunedSeq: number; verifiedSeq: number; pending: number; brokenAt: number | null;
  } {
    this.#identity(orgId);
    const s = this.#archive(orgId).state();
    const broken = this.#flag("audit_archive_broken");
    return {
      archivedSeq: s.archived_seq, prunedSeq: s.pruned_seq, verifiedSeq: s.verified_seq,
      pending: this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM audit WHERE seq > ?", s.archived_seq).one().n,
      brokenAt: broken === undefined ? null : Number(broken),
    };
  }

  // --- The outbox (P4.4) -------------------------------------------------------------------

  #outboxOf(): Outbox | null {
    const orgId = this.sql.exec<{ org_id: string }>("SELECT org_id FROM identity").toArray()[0]?.org_id;
    if (orgId === undefined) return null;
    this.#outbox ??= new Outbox(this.sql, `org:${orgId}`);
    return this.#outbox;
  }

  /** Where an effect goes. A target this object can't name is refused, and ends in outbox_dead. */
  async #deliver(orgId: string, target: string, effect: Effect): Promise<void> {
    const [kind, org, id] = target.split(":");
    if (kind === "node" && org === orgId && id !== undefined && UUID.test(id)) {
      await this.env.NODE.getByName(target).apply(orgId, id, effect);
      return;
    }
    if (kind === "router" && org === orgId && id === undefined) {
      await this.env.ROUTER.getByName(target).apply(orgId, { ...effect, payload: { ...this.#routingMetadata() } });
      return;
    }
    log("outbox_unknown_target", { target_kind: kind ?? "" });
    throw new Error("unknown target");
  }

  /** For operators and alerts: effects waiting, the oldest's age, and how many gave up. */
  outboxStats(orgId: string): { pending: number; oldestMs: number | null; dead: number } {
    this.#identity(orgId);
    return this.#outboxOf()?.stats() ?? { pending: 0, oldestMs: null, dead: 0 };
  }

  // --- Access (P4.2) ----------------------------------------------------------------------

  /** Every node `userId` may reach, and those they are below the floor of, at the current epoch. */
  access(orgId: string, userId: string): Access & { epoch: number } {
    const { owner_user_id: owner } = this.#identity(orgId);
    // One synchronous read: no write can land between the tables and the epoch.
    return { ...resolveAccess(this.sql, owner, userId), epoch: this.epoch(orgId) };
  }

  /**
   * The nodes `userId` may query in this session, each with its grant, narrowed by `scope`
   * and `nodes`, and the epoch they were decided at. Grants are minted here only (§7.1).
   */
  async authorize(orgId: string, request: AuthorizeRequest): Promise<Authorized> {
    const grantKeys = this.#grantsOf(orgId);
    if (!UUID.test(request.userId) || !UUID.test(request.sessionId)) throw new RangeError("not a canonical id");
    if (!Number.isInteger(request.deadlineMs) || request.deadlineMs <= 0 || request.deadlineMs > MAX_DEADLINE_MS) {
      throw new RangeError("deadline out of range");
    }
    const access = this.access(orgId, request.userId);
    const levels = Object.fromEntries(access.grants.map((g) => [g.nodeId, g.level as string]));
    const teams = this.sql.exec<{ team_id: string }>("SELECT team_id FROM team_members WHERE user_id = ? ORDER BY team_id", request.userId).toArray().map((t) => t.team_id);
    const role = this.#roleOf(request.userId);
    // P7: a suspended workspace (deleted, in its grace period) and a deleted person get nothing.
    const cutOff = this.#flag("suspended_at") !== undefined
      || this.sql.exec("SELECT 1 FROM people WHERE user_id = ? AND deleted_at IS NOT NULL", request.userId).toArray().length > 0;
    let chosen = cutOff ? [] : access.grants;
    if (request.scope === "company" || request.scope === "team") chosen = chosen.filter((g) => g.scope === request.scope);
    if (request.nodes !== undefined && request.nodes.length > 0) {
      const wanted = new Set(request.nodes);
      chosen = chosen.filter((g) => wanted.has(g.name));
    }
    if (request.online === true) {
      const online = new Set(this.sql.exec<{ node_id: string }>("SELECT node_id FROM presence WHERE online = 1").toArray().map((r) => r.node_id));
      chosen = chosen.filter((g) => online.has(g.nodeId));
    }
    if (chosen.length === 0) return { eligible: [], belowFloor: access.belowFloor, epoch: access.epoch, role, levels, teams };

    const { kid, key } = await grantKeys.signingKey();
    const issued = Math.floor(Date.now() / 1000);
    const exp = issued + Math.floor(request.deadlineMs / 1000) + 10;
    const iss = this.env.GRANT_ISSUER.trim() || "swarm-server";
    const eligible = await Promise.all(chosen.map(async (g) => ({
      ...g,
      grant: await signGrant({
        iss, aud: g.nodeId, org: orgId, sub: request.userId, lvl: g.level, sid: request.sessionId,
        jti: crypto.randomUUID().replace(/-/g, ""), iat: issued, nbf: issued, exp,
      }, key, kid),
    })));
    await this.#scheduleKeys(grantKeys);
    return { eligible, belowFloor: access.belowFloor, epoch: access.epoch, role, levels, teams };
  }

  #roleOf(userId: string): "admin" | "member" {
    if (this.sql.exec<{ owner_user_id: string }>("SELECT owner_user_id FROM identity").one().owner_user_id === userId) return "admin";
    const row = this.sql.exec<{ role: string }>("SELECT role FROM members WHERE user_id = ?", userId).toArray()[0];
    return row?.role === "admin" ? "admin" : "member";
  }

  // --- Presence (P5) -----------------------------------------------------------------------

  /** A node's NodeDO saw its socket open or close at `at`. A report older than the last is ignored. */
  presence(orgId: string, nodeId: string, online: boolean, at: number): void {
    this.#identity(orgId);
    this.sql.exec(
      `INSERT INTO presence (node_id, online, at) SELECT ?, ?, ? WHERE EXISTS (SELECT 1 FROM nodes WHERE id = ?)
       ON CONFLICT (node_id) DO UPDATE SET online = excluded.online, at = excluded.at WHERE excluded.at >= presence.at`,
      nodeId, online ? 1 : 0, at, nodeId,
    );
  }

  /** Ask every node's NodeDO whether its socket is up, and record it: presence put right after a lost report. */
  async seedPresence(orgId: string): Promise<{ online: number }> {
    this.#identity(orgId);
    const at = Date.now();
    const ids = this.sql.exec<{ id: string }>("SELECT id FROM nodes").toArray().map((r) => r.id);
    const up = await Promise.all(ids.map((id) => this.env.NODE.getByName(`node:${orgId}:${id}`).connected(orgId, id)));
    ids.forEach((id, i) => { this.presence(orgId, id, up[i] === true, at); });
    return { online: up.filter(Boolean).length };
  }

  // --- History keys (P5.1) ------------------------------------------------------------------

  /**
   * The DEKs `userId`'s history is sealed under, for their UserDO only: subject = that
   * person, one per place. Only a member (or the owner) has any; RFC 0001 §8.1.
   */
  async historyKeys(orgId: string, userId: string): Promise<DataKey[]> {
    const { owner_user_id: owner } = this.#identity(orgId);
    if (!UUID.test(userId)) throw new RangeError("not a canonical id");
    const member = this.sql.exec("SELECT 1 FROM members WHERE user_id = ?", userId).toArray().length > 0;
    if (!member && userId !== owner) throw new WrongOrgError("not a member of this org");
    this.#grantsOf(orgId);
    const keys = this.#keys;
    if (keys === null) throw new WrongOrgError("not this org");
    return Promise.all(HISTORY_PLACES.map((place) => keys.dataKey(place, userId)));
  }

  // --- Query events (P5.5) ------------------------------------------------------------------

  /** A batch of this org's query events from the consumers Worker, counted once each. */
  rollup(orgId: string, events: readonly RollupEvent[]): { added: number } {
    this.#identity(orgId);
    return { added: this.ctx.storage.transactionSync(() => addEvents(this.sql, events)) };
  }

  /** Node id → its current name, for citations; a node without one is left out ("removed node"). */
  nodeNames(orgId: string): Record<string, string> {
    this.#identity(orgId);
    return Object.fromEntries(
      this.sql.exec<{ id: string; name: string }>("SELECT id, name FROM nodes WHERE name IS NOT NULL").toArray().map((r) => [r.id, r.name]),
    );
  }

  // --- Audit -------------------------------------------------------------------------------

  /** Append one audit row, chained to the last, inside the caller's transaction. */
  #audit(
    category: AuditCategory, action: string, detail: Record<string, unknown>, actor: string | null, at = Date.now(),
  ): void {
    this.#appendAudit(category, action, JSON.stringify(detail), actor, at);
  }

  /** Append one row with `detail` as given (an imported row keeps the server's text). */
  #appendAudit(category: string, action: string, detail: string, actor: string | null, at: number, source: "orgdo" | "server" = "orgdo"): void {
    const last = this.sql.exec<{ seq: number; hash: string }>("SELECT seq, hash FROM audit ORDER BY seq DESC LIMIT 1").toArray()[0];
    // The window's oldest rows may be gone; the window's start keeps the hash they ended at.
    const head = last ?? this.#windowStart();
    const row = { seq: head.seq + 1, category, action, detail, actor, at };
    this.sql.exec(
      "INSERT INTO audit (seq, category, action, detail, actor, at, prev, hash, source) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
      row.seq, row.category, row.action, row.detail, row.actor, row.at, head.hash, auditHash(head.hash, row), source,
    );
  }

  /** The last row pruned from the window (seq 0 and GENESIS before any): the first row left chains to it. */
  #windowStart(): { seq: number; hash: string } {
    const row = this.sql.exec<{ pruned_seq: number; pruned_head: string }>("SELECT pruned_seq, pruned_head FROM audit_archive").one();
    return { seq: row.pruned_seq, hash: row.pruned_head };
  }

  /**
   * Whether the window is intact: every row in sequence, each one's hash its own and linked to
   * the one before, the first to where the window starts. Pruned rows are the archive's to
   * verify (audit.ts).
   */
  verifyAudit(orgId: string): { ok: boolean; rows: number; head: string; brokenAt: number | null } {
    this.#identity(orgId);
    const start = this.#windowStart();
    const window = this.sql.exec<AuditRow>("SELECT seq, category, action, detail, actor, at, prev, hash FROM audit ORDER BY seq").toArray();
    const brokenAt = breakIn(window, start.seq, start.hash);
    const intact = brokenAt === null ? window : window.filter((r) => r.seq < brokenAt);
    return {
      ok: brokenAt === null, rows: intact.length + (brokenAt === null ? 0 : 1),
      head: intact.at(-1)?.hash ?? start.hash, brokenAt,
    };
  }
}
