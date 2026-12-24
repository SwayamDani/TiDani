// A question, from the browser to its answer (implementation plan P5): what the browser and
// UserDO say to each other on WS /relay/ws, and the typed RPC surfaces of QueryDO and UserDO
// (RFC 0001 §6). Hand-written: the browser's side of this socket never had a pydantic model
// beyond the server's BrowserPrompt, which the prompt schema below mirrors.
//
// The frames the server sends today (thinking_step, token, done, error) keep their shape.
// UserDO adds `sid` and `seq` to them, and three frames of its own: `hello` on connect,
// `started` once a question has a session, `reauthed` after a fresh token. A client that
// has seen `hello` may send `auth`, `resume` and `cancel`; the server never sends `hello`,
// so a client talking to it never does.

import { z } from "zod";
import type { ErrorCode, SourceRef, Telemetry, Turn } from "./generated/relay-protocol-v2.ts";
import { text, uuid } from "./runtime.ts";

// Pinned to swarm_contracts/limits.py by test/chat.test.ts.
export const MAX_PROMPT_CHARS = 16_000;
export const MAX_NODES_PER_SESSION = 256;
export const MAX_RESULTS_PER_NODE = 50;
export const MAX_EVENT_CHARS = 4_000;
export const MAX_ANSWER_CHARS = 64_000;
export const MAX_AUDIO_BYTES = 25 * 1024 * 1024;
export const MAX_TURNS = 50;
export const MAX_TURN_CHARS = 32_000;

/** How long one session may run, by mode: the server's DEADLINE_MS. */
export const DEADLINE_MS = { normal: 120_000, deep: 300_000 } as const;

/**
 * The deadline stops being a cap once the answer starts streaming: from its first token a question
 * lives until its last token plus IDLE_GRACE_MS, and in any case no longer than HARD_CEILING_MS
 * after it started (a backstop; max_tokens bounds an answer long before). Before the first token
 * the fixed deadline above stands, so a stuck question still ends.
 */
export const IDLE_GRACE_MS = 90_000;
export const HARD_CEILING_MS = 15 * 60_000;

/**
 * Why a browser's socket (the question socket, a node's log) was refused. It is opened and at
 * once closed with one of these and a reason: a handshake answered 403 shows a browser only a
 * failed connection, with nothing to tell a stale token from a missing workspace.
 */
export const SOCKET_REFUSED = {
  /** No token: sign in. */
  noToken: 4001,
  /** A token that is invalid, expired or revoked, or not allowed this socket: refresh and reconnect. */
  badToken: 4003,
  /** The account has no workspace: onboarding or billing. */
  noWorkspace: 4004,
} as const;

// --- Browser → UserDO --------------------------------------------------------------------

/** A question: the server's BrowserPrompt. Unknown fields are ignored, as pydantic ignores them. */
export const BrowserPromptSchema = z.object({
  prompt: text({ min: 1, max: MAX_PROMPT_CHARS }),
  node_filter: z.array(z.string()).max(MAX_NODES_PER_SESSION).nullish(),
  conversation_id: z.string().max(64).nullish(),
  deep_mode: z.boolean().default(false),
  scope: z.enum(["all", "company", "team"]).default("all"),
});
export type BrowserPrompt = z.output<typeof BrowserPromptSchema>;

/** A fresh access token for this socket, before the one it holds expires. */
export const BrowserAuthSchema = z.strictObject({ type: z.literal("auth"), token: z.string().min(1).max(8_192) });

/** Pick up a question after a dropped socket: every frame after `after`. */
export const BrowserResumeSchema = z.strictObject({
  type: z.literal("resume"),
  sid: uuid,
  after: z.number().int().min(0),
});

/** Stop the question in progress (closing the socket no longer does, at once: it may be a deploy). */
export const BrowserCancelSchema = z.strictObject({ type: z.literal("cancel"), sid: uuid.optional() });

export const BrowserControlSchema = z.discriminatedUnion("type", [BrowserAuthSchema, BrowserResumeSchema, BrowserCancelSchema]);
export type BrowserControl = z.output<typeof BrowserControlSchema>;

// --- UserDO → browser --------------------------------------------------------------------

/** A citation as the browser renders it: the server's browser_source. */
export interface BrowserSource {
  readonly text: string;
  readonly score: number;
  readonly source: string;
  /** The node's current name, or "removed node". */
  readonly node_id: string;
  readonly node_role: "shared";
  readonly metadata: Record<string, never>;
}

export type BrowserFrame =
  | { type: "hello"; v: 1; reauth_by: number }
  | { type: "reauthed"; reauth_by: number }
  | { type: "started"; sid: string; seq: 0; conversation_id: string }
  | { type: "thinking_step" | "token"; sid: string; seq: number; content: string }
  | {
    type: "done"; sid: string; seq: number; sources: BrowserSource[]; nodes_queried: string[]; intent: string | null;
    verticals: string[]; conversation_id: string;
    /** Only when replaying a question that finished while the browser was away: the whole answer. */
    answer?: string;
  }
  | { type: "error"; sid?: string; seq?: number; code: string; message: string };

// --- QueryDO's surface (called only by UserDO) -------------------------------------------

/** One node a question may retrieve from, with the grant OrgDO minted for it. */
export interface QueryNode {
  readonly nodeId: string;
  readonly name: string;
  readonly scope: "company" | "team";
  /** The level the grant carries: what QueryDO keeps of the node's results. */
  readonly level: string;
  readonly grant: string;
}

export interface QueryStart {
  readonly orgId: string;
  readonly userId: string;
  readonly sid: string;
  readonly role: "admin" | "member";
  readonly prompt: string;
  readonly mode: "normal" | "deep";
  readonly turns: readonly Turn[];
  readonly nodes: readonly QueryNode[];
  /** The asker's teams: a prior for routing, never a filter. */
  readonly teams: readonly string[];
  readonly deadlineMs: number;
}

/** An org's routing setting (RFC 0001 §10.5). `on` routes only once the shadow gate is open. */
export type RoutingMode = "off" | "shadow" | "on";

/** What QueryDO asks RouterDO. `nodes` is the session's eligible set: a route is a subset of it. */
export interface RouteAsk {
  readonly model: string;
  readonly question: readonly number[] | null;
  readonly nodes: readonly { readonly nodeId: string; readonly level: string }[];
  readonly teams: readonly string[];
  readonly mentionsSource: boolean;
  readonly fileTypes: readonly string[];
}

export interface RouteAnswer {
  /** The nodes to ask: all of them unless routing is live. */
  readonly nodeIds: readonly string[];
  /** The nodes the router would have chosen, the same as `nodeIds` when live (the settled route while not live). */
  readonly chosen: readonly string[];
  /** Every eligible node was asked, so this session can measure recall. */
  readonly measured: boolean;
  readonly cluster: number | null;
  /**
   * The nodes the Bloom lane added (RFC 0002 §9.3), by lane: kept apart in the evidence so the
   * lane's precision can be measured. Absent from an older RouterDO.
   */
  readonly gated?: Readonly<Record<string, "terms" | "names">>;
  /**
   * The router's own ranking of the eligible nodes, best first, as `[nodeId, score]` (score to 3
   * places): where the right computer ranked, whatever was asked. Node ids and numbers only.
   * Absent when routing is off and from an older RouterDO.
   */
  readonly ranking?: readonly (readonly [string, number])[];
}

/** How a question went, for the evidence and the gate. */
export interface RouteOutcome {
  readonly cluster: number | null;
  readonly teams: readonly string[];
  readonly queried: readonly string[];
  readonly chosen: readonly string[];
  readonly measured: boolean;
  /** Cited sources per node. */
  readonly cited: Readonly<Record<string, number>>;
  /** Nodes that answered every search of the question no_match (absent: none; an older QueryDO). */
  readonly noMatch?: readonly string[];
  /** RouteAnswer.gated, handed back (absent: none; an older QueryDO). */
  readonly gated?: Readonly<Record<string, "terms" | "names">>;
  readonly onTime: readonly string[];
  readonly late: readonly string[];
}

/** A frame of a question in progress; `seq` counts from 1, per question. */
export interface QueryFrame {
  readonly seq: number;
  readonly type: "thinking_step" | "token";
  readonly content: string;
}

/** How a question ended, as QueryDO reports it to UserDO, once. */
export type QueryEnd =
  | {
    readonly kind: "done";
    readonly answer: string;
    /** Only the question's own nodes, each at or below its grant's level. */
    readonly sources: readonly SourceRef[];
    readonly sourceLevels: Readonly<Record<string, string>>;
    readonly contextNote: string | null;
    readonly telemetry: Telemetry;
  }
  | { readonly kind: "failed"; readonly outcome: "error" | "timeout" | "cancelled"; readonly code: ErrorCode; readonly stageMs?: Readonly<Record<string, number>> };

/** QueryDO's RPC surface (RFC 0001 §6), named `query:{org}:{sid}`. */
export interface QueryRpc {
  /** Once. Null when the question is running; an error code when it could not start. */
  start(q: QueryStart): Promise<ErrorCode | null>;
  /** The browser, the deadline's owner, or a revocation. Idempotent. */
  cancel(orgId: string, userId: string, sid: string, reason: string): Promise<void>;
  /** Every frame after `after`, while the question runs; null once it has ended. */
  resume(orgId: string, userId: string, sid: string, after: number): Promise<QueryFrame[] | null>;
}

/** What UserDO takes from a QueryDO it started, named by the ids the question carries. */
export interface UserQueryRpc {
  frames(orgId: string, userId: string, sid: string, frames: readonly QueryFrame[]): Promise<void>;
  /** The question's end; `lastSeq` is the last frame it sent before it. */
  finish(orgId: string, userId: string, sid: string, end: QueryEnd, lastSeq: number): Promise<void>;
}

/** A retrieval QueryDO asks a node for, and the node's answer (NodeDO.retrieve). */
export interface NodeRetrieval {
  readonly requestId: string;
  readonly grant: string;
  readonly payload: unknown;
  /** How long to wait for the node, at most. */
  readonly timeoutMs: number;
}

/** The node's frame as JSON text (too loose for an RPC type), levels re-checked by NodeDO; or why there is none. */
export type NodeRetrievalResult =
  | { readonly ok: true; readonly json: string }
  | { readonly ok: false; readonly error: "node_offline" | "backpressure" | "deadline_exceeded" };
