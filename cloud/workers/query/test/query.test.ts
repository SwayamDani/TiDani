// QueryDO (P5.2, P6.1): one question, run by the ported pipeline. The GPU pool's server is
// faked at `fetch`; UserDO and NodeDO are the stand-ins in entry.ts. The pipeline's own
// behaviour is @swarm/context's tests; these are about what QueryDO adds around it.

import { HARD_CEILING_MS, IDLE_GRACE_MS, type QueryNode, type QueryStart } from "@swarm/contracts";
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { FakeNodeDO, FakeRouterDO, FakeUserDO } from "./entry.ts";
import type { AdmissionDO } from "../src/admission.ts";
import { DEADLINE_GRACE_MS, HEARTBEAT_MS, type QueryDO } from "../src/query.ts";

type Frame = Record<string, unknown>;
type Body = { model: string; messages: { role: string; content: string }[]; stream?: boolean; prompt?: string };
type Stage = "rewrite" | "sql" | "deep" | "synthesis";

afterEach(() => {
  vi.restoreAllMocks();
});

async function until(predicate: () => boolean | Promise<boolean>, ms = 5_000): Promise<void> {
  const end = Date.now() + ms;
  while (!(await predicate())) {
    if (Date.now() > end) throw new Error("condition never held");
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

function stageOf(body: Body): Stage {
  const system = body.messages.find((m) => m.role === "system")?.content.toLowerCase() ?? "";
  if (system.includes("query analysis")) return "rewrite";
  if (system.includes("duckdb sql")) return "sql";
  if (system.includes("search query generator")) return "deep";
  return "synthesis";
}

/**
 * The GPU pool's OpenAI-compatible server, at `fetch`. `reply` answers each chat call (a
 * string, or a Response to send as is); a streamed answer goes out in `parts`, each after
 * `gate` resolves when one is set, so a test can hold the answer mid-stream.
 */
class FakeGPU {
  readonly calls: { url: string; headers: Headers; body: Body | null }[] = [];
  gate: (() => Promise<void>) | null = null;
  embeddingsFail = false;
  aborted = false;

  constructor(readonly reply: (stage: Stage, body: Body) => string | Response = (s) => (s === "synthesis" ? "The answer." : s === "deep" ? "DONE" : "")) {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input: string | URL | Request, init?: RequestInit) => {
      const request = new Request(input, init);
      const body = request.method === "POST" ? await request.json<Body>() : null;
      this.calls.push({ url: request.url, headers: request.headers, body });
      request.signal.addEventListener("abort", () => { this.aborted = true; });
      return this.answer(new URL(request.url), body, request.signal);
    });
  }

  private answer(url: URL, body: Body | null, signal: AbortSignal): Response {
    if (url.pathname === "/v1/models") return Response.json({ data: [{ id: "m", max_model_len: 8192 }] });
    if (url.pathname === "/tokenize") return Response.json({ count: Math.floor(((body?.prompt ?? "").length + 3) / 4) });
    if (url.pathname === "/v1/embeddings") {
      if (this.embeddingsFail) return new Response(null, { status: 400 });
      const texts = (body as unknown as { input: string[] }).input;
      return Response.json({ data: texts.map((_t, index) => ({ index, embedding: [index, 1] })) });
    }
    if (url.pathname !== "/v1/chat/completions" || body === null) throw new Error(`unexpected fetch to ${url.pathname}`);
    const stage = stageOf(body);
    const reply = this.reply(stage, body);
    if (reply instanceof Response) return reply;
    if (!body.stream) return Response.json({ choices: [{ message: { content: reply } }] });
    const encoder = new TextEncoder();
    const parts = reply.match(/.{1,4}/gs) ?? [];
    const gate = this.gate;
    return new Response(new ReadableStream({
      async start(c) {
        for (const part of parts) {
          if (gate !== null) await gate();
          if (signal.aborted) return;
          c.enqueue(encoder.encode(`data: ${JSON.stringify({ choices: [{ delta: { content: part } }] })}\n\n`));
        }
        c.enqueue(encoder.encode("data: [DONE]\n\n"));
        c.close();
      },
    }), { headers: { "Content-Type": "text/event-stream" } });
  }

  chats(stage: Stage): Body[] {
    return this.calls.flatMap((c) => (c.body !== null && c.url.endsWith("/chat/completions") && stageOf(c.body) === stage ? [c.body] : []));
  }
}

const GRANT = "header.claims.signature";

function question(overrides: Partial<QueryStart> = {}): { q: QueryStart; stub: DurableObjectStub<QueryDO>; user: DurableObjectStub<FakeUserDO>; node: QueryNode } {
  const orgId = crypto.randomUUID();
  const userId = crypto.randomUUID();
  const sid = crypto.randomUUID();
  const node: QueryNode = { nodeId: crypto.randomUUID(), name: "laptop", scope: "company", level: "C", grant: GRANT };
  const q: QueryStart = {
    orgId, userId, sid, role: "member", prompt: "what changed?", mode: "normal", turns: [], nodes: [node], teams: ["t"], deadlineMs: 60_000, ...overrides,
  };
  return {
    q, node,
    stub: env.QUERY.getByName(`query:${q.orgId}:${q.sid}`),
    user: env.USER.getByName(`user:${q.orgId}:${q.userId}`) as unknown as DurableObjectStub<FakeUserDO>,
  };
}

const nodeOf = (q: QueryStart, node: QueryNode) => env.NODE.getByName(`node:${q.orgId}:${node.nodeId}`) as unknown as DurableObjectStub<FakeNodeDO>;

async function ends(user: DurableObjectStub<FakeUserDO>) {
  return (await user.calls()).filter((c) => c.kind === "finish").map((c) => JSON.parse(c.body) as { end: Record<string, unknown>; lastSeq: number });
}

async function streamed(user: DurableObjectStub<FakeUserDO>) {
  return (await user.calls()).filter((c) => c.kind === "frames").flatMap((c) => (JSON.parse(c.body) as { frames: Frame[] }).frames);
}

async function retrievals(q: QueryStart, node: QueryNode) {
  return (await nodeOf(q, node).calls()).map((c) => JSON.parse(c.body) as { grant: string; requestId: string; payload: Record<string, unknown>; timeoutMs: number });
}

/** A gate the test opens: the stream holds until then. */
function held(): { gate: () => Promise<void>; open: () => void } {
  let open: () => void = () => undefined;
  const opened = new Promise<void>((resolve) => { open = resolve; });
  return { gate: () => opened, open };
}

async function gone(stub: DurableObjectStub<QueryDO>): Promise<void> {
  await runInDurableObject(stub, async (_i: QueryDO, s) => {
    expect(s.storage.sql.exec("SELECT name FROM sqlite_master WHERE name = 'identity'").toArray()).toEqual([]);
    expect(await s.storage.getAlarm()).toBeNull();
  });
}

describe("starting", () => {
  it("answers through the pipeline: the GPU pool with its key, the node with its grant, the end to UserDO", async () => {
    const gpu = new FakeGPU();
    const { q, stub, user, node } = question();
    expect(await stub.start(q)).toBeNull();
    await until(async () => (await ends(user)).length === 1);
    const [end] = await ends(user);
    expect(end?.end).toMatchObject({ kind: "done", answer: "The answer.", contextNote: null, telemetry: { outcome: "ok", node_ids: [node.nodeId] } });
    expect(gpu.calls.every((c) => c.headers.get("Authorization") === "Bearer test-key")).toBe(true);
    const [first] = await retrievals(q, node);
    expect(first).toMatchObject({ grant: GRANT, payload: { mode: "search", query: q.prompt } });
    expect(gpu.chats("synthesis")[0]?.messages.at(-1)?.content).toContain("at A");
    await gone(stub);
  });

  it("refuses to start without a model for each required stage, and leaves nothing behind", async () => {
    new FakeGPU();
    const { q, stub } = question();
    const code = await runInDurableObject(stub, (instance: QueryDO) => {
      (instance as unknown as { env: Env }).env = { ...env, LLM_DEEP_MODEL: "" };
      return instance.start(q);
    });
    expect(code).toBe("llm_unavailable");
    await gone(stub);
  });

  it.each([
    [{ CONTEXT_STAGES: "dedupe,nonsense" }], [{ CONTEXT_CUT_TAU: "1.5" }], [{ LLM_TEMPERATURE: "hot" }],
  ])("refuses to start with a context or sampling setting it cannot read: %j", async (bad) => {
    new FakeGPU();
    const { q, stub } = question();
    const code = await runInDurableObject(stub, (instance: QueryDO) => {
      (instance as unknown as { env: Env }).env = { ...env, ...bad };
      return instance.start(q);
    });
    expect(code).toBe("llm_unavailable");
    await gone(stub);
  });

  it("starts with no nodes (the pipeline answers from none), and starts once only", async () => {
    new FakeGPU();
    const empty = question({ nodes: [] });
    expect(await empty.stub.start(empty.q)).toBeNull();
    await until(async () => (await ends(empty.user)).length === 1);
    expect((await ends(empty.user))[0]?.end).toMatchObject({ kind: "done", sources: [], telemetry: { outcome: "no_results" } });
    const { q, stub } = question();
    expect(await stub.start(q)).toBeNull();
    await expect(Promise.resolve(stub.start(q))).rejects.toThrow("started already");
  });

  it("refuses a question that is not this object's", async () => {
    new FakeGPU();
    const { q, stub } = question();
    await expect(Promise.resolve(stub.start({ ...q, sid: crypto.randomUUID() }))).rejects.toThrow("not this question");
    await expect(Promise.resolve(stub.start({ ...q, orgId: "not-an-id" }))).rejects.toThrow("canonical");
  });
});

describe("routing", () => {
  const routerOf = (q: QueryStart) => env.ROUTER.getByName(`router:${q.orgId}`) as unknown as DurableObjectStub<FakeRouterDO>;
  const calls = async (q: QueryStart, kind: string) =>
    (await routerOf(q).calls()).filter((c) => c.kind === kind).map((c) => JSON.parse(c.body) as Record<string, unknown>);
  const another = (name: string): QueryNode => ({ nodeId: crypto.randomUUID(), name, scope: "company", level: "C", grant: GRANT });

  async function answered(gpu: FakeGPU, knobs: Record<string, string>, nodes: QueryNode[]) {
    const started = question({ nodes });
    for (const [name, value] of Object.entries(knobs)) await routerOf(started.q).set(name, value.replace("$0", nodes[0]?.nodeId ?? ""));
    expect(await started.stub.start(started.q)).toBeNull();
    await until(async () => (await ends(started.user)).length === 1);
    return started;
  }

  it("costs nothing when it is off: no embedding, and every node asked", async () => {
    const gpu = new FakeGPU();
    const [a, b] = [another("a"), another("b")];
    const { q } = await answered(gpu, {}, [a, b]);
    expect(gpu.calls.filter((c) => c.url.endsWith("/embeddings"))).toEqual([]);
    expect(await calls(q, "route")).toEqual([]);
    expect(await retrievals(q, a)).not.toEqual([]);
    expect(await retrievals(q, b)).not.toEqual([]);
  });

  it("in shadow asks every node, records what it would have chosen, and what was cited", async () => {
    const gpu = new FakeGPU();
    const [a, b] = [another("a"), another("b")];
    const { q } = await answered(gpu, { mode: "shadow", route: '["$0"]' }, [a, b]);
    expect(await retrievals(q, b)).not.toEqual([]);
    await until(async () => (await calls(q, "outcome")).length === 1);
    expect((await calls(q, "outcome"))[0]).toMatchObject({ chosen: [a.nodeId], measured: true, cluster: 3, teams: ["t"] });
    expect((await calls(q, "route"))[0]).toMatchObject({ prompt: q.prompt, ask: { model: "e", question: [0, 1], teams: ["t"] } });
  });

  it("hands the lane's nodes from the route back in the outcome, and nothing when the route named none", async () => {
    const gpu = new FakeGPU();
    const [a, b] = [another("a"), another("b")];
    const lane = await answered(gpu, { mode: "shadow", route: '["$0"]', gated: '{"$0":"terms"}' }, [a, b]);
    await until(async () => (await calls(lane.q, "outcome")).length === 1);
    expect((await calls(lane.q, "outcome"))[0]?.["gated"]).toEqual({ [a.nodeId]: "terms" });
    // An older RouterDO's answer has no `gated`: the outcome has none either, not an empty one.
    const [c, d] = [another("c"), another("d")];
    const plain = await answered(gpu, { mode: "shadow", route: '["$0"]' }, [c, d]);
    await until(async () => (await calls(plain.q, "outcome")).length === 1);
    expect((await calls(plain.q, "outcome"))[0]).not.toHaveProperty("gated");
  });

  it("when live asks only the route, and says so", async () => {
    const gpu = new FakeGPU();
    const [a, b] = [another("a"), another("b")];
    const { q, user } = await answered(gpu, { mode: "on", route: '["$0"]' }, [a, b]);
    expect(await retrievals(q, a)).not.toEqual([]);
    expect(await retrievals(q, b)).toEqual([]);
    expect((await ends(user))[0]?.end).toMatchObject({ kind: "done" });
    await until(async () => (await calls(q, "outcome")).length === 1);
    expect((await calls(q, "outcome"))[0]).toMatchObject({ queried: [a.nodeId], measured: false });
  });

  it("only ever narrows: a node the session wasn't given is not asked, and an empty route is no route", async () => {
    const gpu = new FakeGPU();
    const [a, b] = [another("a"), another("b")];
    const stranger = another("stranger");
    const { q } = await answered(gpu, { mode: "on", route: JSON.stringify([stranger.nodeId]) }, [a, b]);
    expect(await retrievals(q, stranger)).toEqual([]);
    expect(await retrievals(q, a)).not.toEqual([]);
    expect(await retrievals(q, b)).not.toEqual([]);
  });

  it("reports the nodes that answered every search no_match, and not the others, without the question's words in the log", async () => {
    const gpu = new FakeGPU();
    const logged = vi.spyOn(console, "log");
    const [a, b, c] = [another("a"), another("b"), another("c")];
    const started = question({ nodes: [a, b, c] });
    const { q } = started;
    await routerOf(q).set("mode", "shadow");
    await nodeOf(q, a).set("match", "no_match");
    await nodeOf(q, b).set("match", "match");
    await started.stub.start(q); // c is an older node: no field
    await until(async () => (await ends(started.user)).length === 1);
    expect(gpu.chats("synthesis")).not.toEqual([]); // b had results
    await until(async () => (await calls(q, "outcome")).length === 1);
    expect((await calls(q, "outcome"))[0]?.["noMatch"]).toEqual([a.nodeId]);
    const line = logged.mock.calls.map((x) => String(x[0])).find((l) => l.includes("route_measured")) ?? "";
    expect(JSON.parse(line)).toMatchObject({ no_match: JSON.stringify([a.nodeId]) });
    expect(line).not.toContain(q.prompt);
  });

  it("logs the router's own ranking and the rank of each cited node, as node ids and numbers only", async () => {
    new FakeGPU();
    const logged = vi.spyOn(console, "log");
    const [a, b] = [another("a"), another("b")];
    const started = question({ nodes: [a, b] });
    await routerOf(started.q).set("mode", "shadow");
    await started.stub.start(started.q);
    await until(async () => (await calls(started.q, "outcome")).length === 1);
    const line = JSON.parse(logged.mock.calls.map((x) => String(x[0])).find((l) => l.includes("route_measured")) ?? "{}") as Record<string, unknown>;
    expect(line["eligible"]).toBe(2);
    expect(String(line["ranking"]).split(",").map((r) => r.split(":")[0]).sort()).toEqual([a.nodeId, b.nodeId].sort());
    expect(Object.keys(JSON.parse(String(line["cited_rank"])) as object).every((id) => [a.nodeId, b.nodeId].includes(id))).toBe(true);
    expect(JSON.stringify(line)).not.toContain(started.q.prompt);
  });

  it("reports no node when an older node answers without match_state", async () => {
    new FakeGPU();
    const a = another("a");
    const started = question({ nodes: [a] });
    await routerOf(started.q).set("mode", "shadow");
    await started.stub.start(started.q);
    await until(async () => (await calls(started.q, "outcome")).length === 1);
    expect((await calls(started.q, "outcome"))[0]?.["noMatch"]).toEqual([]);
  });

  it("fails open when the router is down", async () => {
    const gpu = new FakeGPU();
    const [a, b] = [another("a"), another("b")];
    const { q } = await answered(gpu, { throw: "1" }, [a, b]);
    expect(await retrievals(q, a)).not.toEqual([]);
    expect(await retrievals(q, b)).not.toEqual([]);
  });

  it("routes with no question vector when it can't be embedded", async () => {
    const gpu = new FakeGPU();
    gpu.embeddingsFail = true;
    const { q } = await answered(gpu, { mode: "shadow" }, [another("a")]);
    expect((await calls(q, "route"))[0]).toMatchObject({ ask: { question: null } });
  });

  it("embeds the pending descriptions with the question, and hands them back", async () => {
    const gpu = new FakeGPU();
    const pending = [{ owner: "node:x", text: "finance" }];
    const { q } = await answered(gpu, { mode: "shadow", pending: JSON.stringify(pending) }, [another("a")]);
    const embedded = gpu.calls.find((c) => c.url.endsWith("/embeddings"))?.body as unknown as { input: string[] };
    expect(embedded.input).toEqual([q.prompt, "finance"]);
    expect((await calls(q, "save"))[0]).toEqual([{ owner: "node:x", text: "finance", vector: [1, 1] }]);
  });
});

describe("the stream", () => {
  it("passes thinking and tokens to UserDO in order, tokens coalesced, then the end", async () => {
    new FakeGPU((s) => (s === "synthesis" ? "The answer is 42." : s === "deep" ? "DONE" : ""));
    const { q, stub, user } = question({ mode: "deep" });
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    const frames = await streamed(user);
    expect(frames.filter((f) => f["type"] === "thinking_step").map((f) => f["content"])).toEqual(["Starting deep search...", "Ranking results...", "Writing the answer..."]);
    expect(frames.filter((f) => f["type"] === "token").map((f) => f["content"]).join("")).toBe("The answer is 42.");
    expect(frames.length).toBeLessThan(8); // 17 characters in four-character parts, merged
    expect(frames.map((f) => f["seq"])).toEqual(frames.map((_, i) => i + 1));
    expect((await ends(user))[0]?.lastSeq).toBe(frames.length);
  });

  it("gives a resuming browser every frame after the one it had", async () => {
    const gpu = new FakeGPU((s) => (s === "synthesis" ? "one two three" : ""));
    const hold = held();
    gpu.gate = hold.gate;
    const { q, stub, user } = question();
    await stub.start(q);
    await until(() => gpu.chats("synthesis").length === 1);
    expect(await stub.resume(q.orgId, q.userId, q.sid, 0)).toEqual([]);
    hold.open();
    await until(async () => (await ends(user)).length === 1);
    expect(await stub.resume(q.orgId, q.userId, q.sid, 0)).toBeNull(); // ended: UserDO has it all
  });
});

describe("spreadsheet SQL (RFC 0002 decision 4)", () => {
  const tabularModel = (statements: string[]) => (stage: Stage): string => {
    if (stage === "rewrite") return JSON.stringify({ query: "total spend", verticals: ["tabular"], query_type: "search", intent: "budget", entities: {} });
    if (stage === "sql") return statements.length > 1 ? (statements.shift() ?? "") : (statements[0] ?? "");
    return stage === "synthesis" ? "The answer." : "";
  };

  it("runs the model's statement on the same node under the same grant, with no level of its own", async () => {
    const gpu = new FakeGPU(tabularModel(["SELECT sum(total) FROM budget_s1t1"]));
    const { q, stub, user, node } = question({ prompt: "What is the total spend?" });
    await nodeOf(q, node).set("tabular", "B");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    const calls = await retrievals(q, node);
    expect(calls.every((c) => c.grant === GRANT)).toBe(true);
    const sql = calls.filter((c) => c.payload["mode"] === "sql");
    expect(sql.map((c) => c.payload["sql"])).toEqual(["SELECT sum(total) FROM budget_s1t1"]);
    for (const c of sql) {
      expect(Object.keys(c.payload).sort()).toEqual(
        ["entities", "intent", "mode", "query", "query_type", "schema_opts", "source_mentions", "sql", "top_k", "verticals"],
      );
    }
    expect(gpu.chats("synthesis")[0]?.messages.at(-1)?.content).toContain("254321");
    expect((await ends(user))[0]?.end).toMatchObject({ kind: "done", answer: "The answer." });
  });

  it("sends at most two statements a node, and says it could not compute when both are refused", async () => {
    new FakeGPU(tabularModel(["SELECT * FROM payroll", "SELECT * FROM payroll_2", "SELECT * FROM payroll_3"]));
    const { q, stub, user, node } = question({ prompt: "What is the total spend?" });
    await nodeOf(q, node).set("tabular", "B");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    expect((await retrievals(q, node)).filter((c) => c.payload["mode"] === "sql").length).toBe(2);
    expect(((await ends(user))[0]?.end as { answer: string }).answer).toMatch(/^I could not compute this/);
  });

  it("drops a result labelled above the grant, so its rows never reach a model", async () => {
    const gpu = new FakeGPU(tabularModel(["SELECT sum(total) FROM budget_s1t1"]));
    const { q, stub, user, node } = question({ prompt: "What is the total spend?" });
    await nodeOf(q, node).set("tabular", "B,D"); // the node's grant is C
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    expect(gpu.chats("sql").length).toBe(1);
    expect(gpu.calls.some((c) => JSON.stringify(c.body ?? {}).includes("254321"))).toBe(false);
    expect(((await ends(user))[0]?.end as { answer: string }).answer).toMatch(/^I could not compute this/);
  });

  it("asks no model for SQL when the cards are above the grant", async () => {
    const gpu = new FakeGPU(tabularModel(["SELECT sum(total) FROM budget_s1t1"]));
    const { q, stub, user, node } = question({ prompt: "What is the total spend?" });
    await nodeOf(q, node).set("tabular", "D");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    expect(gpu.chats("sql")).toEqual([]);
    expect((await retrievals(q, node)).filter((c) => c.payload["mode"] === "sql")).toEqual([]);
  });
});

describe("retrieval", () => {
  it("keeps of a node's answer only what its grant allows, whatever NodeDO handed over", async () => {
    const gpu = new FakeGPU();
    const { q, stub, user, node } = question();
    await nodeOf(q, node).set("levels", "A,C,D");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    const prompt = gpu.chats("synthesis")[0]?.messages.at(-1)?.content ?? "";
    expect(prompt).toContain("at C");
    expect(prompt).not.toContain("at D");
    const end = (await ends(user))[0]?.end as { sourceLevels: Record<string, string> };
    expect(end.sourceLevels).toEqual({ [node.nodeId]: "C" });
  });

  it("gives each retrieval its own id and the time left, at most the node timeout", async () => {
    new FakeGPU();
    const { q, stub, user, node } = question();
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    const calls = await retrievals(q, node);
    expect(new Set(calls.map((c) => c.requestId)).size).toBe(calls.length);
    expect(calls.every((c) => c.timeoutMs > 0 && c.timeoutMs <= 30_000)).toBe(true);
  });

  it("asks a NodeDO that failed to take the call once more", async () => {
    new FakeGPU();
    const { q, stub, user, node } = question();
    await nodeOf(q, node).set("throws", "1");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    expect((await ends(user))[0]?.end).toMatchObject({ telemetry: { outcome: "ok" } });
  });

  it("gives a node that just dropped a moment to reconnect, and asks under a new id", async () => {
    new FakeGPU();
    const { q, stub, user, node } = question();
    await nodeOf(q, node).set("offline", "1");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    expect((await ends(user))[0]?.end).toMatchObject({ telemetry: { outcome: "ok" } });
    const asked = (await nodeOf(q, node).calls()).filter((c) => c.kind === "retrieve").map((c) => (JSON.parse(c.body) as { requestId: string }).requestId);
    expect(new Set(asked).size).toBe(asked.length);
    expect(asked.length).toBeGreaterThan(1);
  });

  it("answers that it isn't in the sources, with no synthesis, when every node says no_match", async () => {
    const gpu = new FakeGPU();
    const { q, stub, user, node } = question();
    await nodeOf(q, node).set("match", "no_match");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    const end = (await ends(user))[0]?.end;
    expect(end).toMatchObject({ kind: "done", sources: [] });
    expect(end?.["kind"] === "done" ? end["answer"] : "").toContain("not in the sources you can access");
    expect(gpu.chats("synthesis")).toEqual([]);
  });

  it("answers without a node that is offline", async () => {
    new FakeGPU();
    const { q, stub, user, node } = question();
    await nodeOf(q, node).set("answer", JSON.stringify({ ok: false, error: "node_offline" }));
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    expect((await ends(user))[0]?.end).toMatchObject({ kind: "done", telemetry: { outcome: "no_results" } });
  });

  it("puts the content ceiling on every model when an endpoint is external", async () => {
    const gpu = new FakeGPU();
    const { q, stub, user, node } = question();
    await nodeOf(q, node).set("levels", "A,C");
    await runInDurableObject(stub, (instance: QueryDO) => {
      (instance as unknown as { env: Env }).env = { ...env, LLM_SYNTHESIS_TRUST_BOUNDARY: "external", EXTERNAL_MAX_LEVEL: "B" } as Env;
      return instance.start(q);
    });
    await until(async () => (await ends(user)).length === 1);
    const prompt = gpu.chats("synthesis")[0]?.messages.at(-1)?.content ?? "";
    expect(prompt).toContain("at A");
    expect(prompt).not.toContain("at C");
  });
});

describe("the end", () => {
  it("reports a failed stage by its code", async () => {
    new FakeGPU((s) => (s === "synthesis" ? new Response("the prompt quoted back", { status: 400 }) : ""));
    const { q, stub, user } = question();
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1);
    expect((await ends(user))[0]?.end).toEqual({ kind: "failed", outcome: "error", code: "llm_unavailable" });
    await gone(stub);
  });

  it("beats while it runs, and ends at its deadline whatever a stage is doing", async () => {
    const gpu = new FakeGPU();
    const hold = held();
    gpu.gate = hold.gate;
    const { q, stub, user } = question();
    await stub.start(q);
    await until(() => gpu.chats("synthesis").length === 1);
    const before = Date.now();
    await runInDurableObject(stub, async (_i: QueryDO, s) => {
      const alarm = await s.storage.getAlarm();
      expect(alarm).not.toBeNull();
      expect((alarm ?? 0) - before).toBeLessThanOrEqual(HEARTBEAT_MS);
    });
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    expect(await ends(user)).toEqual([]); // a beat, not the deadline
    vi.spyOn(Date, "now").mockReturnValue(before + q.deadlineMs + DEADLINE_GRACE_MS + 1);
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    vi.mocked(Date.now).mockRestore();
    expect((await ends(user))[0]?.end).toEqual({ kind: "failed", outcome: "timeout", code: "deadline_exceeded" });
    await until(() => gpu.aborted);
    hold.open();
  });

  describe("once the answer streams, the deadline stops being a cap", () => {
    /** A stream that lets `n` parts through, then holds until the test lets more. */
    function stepped() {
      let allowed = 0;
      let passed = 0;
      // The promises are made here, in the test's context, not in the Durable Object's.
      let release: () => void = () => undefined;
      let current = new Promise<void>((resolve) => { release = resolve; });
      return {
        gate: async () => {
          while (passed >= allowed) await current;
          passed++;
        },
        allow(n: number) {
          allowed += n;
          const wake = release;
          current = new Promise<void>((resolve) => { release = resolve; });
          wake();
        },
      };
    }

    async function streaming() {
      const gpu = new FakeGPU((s) => (s === "synthesis" ? "x".repeat(80) : s === "deep" ? "DONE" : ""));
      const step = stepped();
      gpu.gate = step.gate;
      const { q, stub, user } = question();
      await stub.start(q);
      await until(() => gpu.chats("synthesis").length === 1);
      const started = Date.now();
      step.allow(1);
      await until(async () => (await streamed(user)).some((f) => f["type"] === "token"));
      return { gpu, step, q, stub, user, started };
    }

    it("keeps a question alive past its deadline while tokens flow, and ends it IDLE_GRACE_MS after the last one", async () => {
      const { step, q, stub, user, started } = await streaming();
      // Past the original deadline (60 s) and its grace: the first token moved it to token time + IDLE_GRACE_MS.
      vi.spyOn(Date, "now").mockReturnValue(started + q.deadlineMs + DEADLINE_GRACE_MS + 1);
      expect(await runDurableObjectAlarm(stub)).toBe(true);
      expect(await ends(user)).toEqual([]);
      vi.mocked(Date.now).mockRestore();
      step.allow(1_000);
      await until(async () => (await ends(user)).length === 1);
      expect((await ends(user))[0]?.end).toMatchObject({ kind: "done" });
      await gone(stub);
    });

    it("ends a stream that stopped for IDLE_GRACE_MS (plus the grace) as deadline_exceeded", async () => {
      const { gpu, stub, user, started } = await streaming();
      vi.spyOn(Date, "now").mockReturnValue(started + IDLE_GRACE_MS + DEADLINE_GRACE_MS + 10_000);
      expect(await runDurableObjectAlarm(stub)).toBe(true);
      vi.mocked(Date.now).mockRestore();
      expect((await ends(user))[0]?.end).toEqual({ kind: "failed", outcome: "timeout", code: "deadline_exceeded" });
      await until(() => gpu.aborted);
    });

    it("never outlives the hard ceiling, however long it streams", async () => {
      const { step, q, stub, user, started } = await streaming();
      // A token very late in the question's life: the deadline is capped at the ceiling.
      vi.spyOn(Date, "now").mockReturnValue(started + HARD_CEILING_MS - 1_000);
      step.allow(1);
      await until(() => vi.mocked(Date.now).mock.calls.length > 5);
      expect(await runDurableObjectAlarm(stub)).toBe(true);
      expect(await ends(user)).toEqual([]);
      vi.mocked(Date.now).mockReturnValue(started + HARD_CEILING_MS + DEADLINE_GRACE_MS + 10_000);
      expect(await runDurableObjectAlarm(stub)).toBe(true);
      vi.mocked(Date.now).mockRestore();
      expect(q.deadlineMs).toBeLessThan(HARD_CEILING_MS);
      expect((await ends(user))[0]?.end).toEqual({ kind: "failed", outcome: "timeout", code: "deadline_exceeded" });
    });
  });

  it("is cancelled silently: the pipeline stops, UserDO is not called back", async () => {
    const gpu = new FakeGPU();
    const hold = held();
    gpu.gate = hold.gate;
    const { q, stub, user } = question();
    await stub.start(q);
    await until(() => gpu.chats("synthesis").length === 1);
    await stub.cancel(q.orgId, crypto.randomUUID(), q.sid, "someone else");
    expect(gpu.aborted).toBe(false);
    await stub.cancel(q.orgId, q.userId, q.sid, "browser");
    await until(() => gpu.aborted);
    hold.open();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(await ends(user)).toEqual([]);
    expect(await stub.resume(q.orgId, q.userId, q.sid, 0)).toBeNull();
    await gone(stub);
  });

  it("offers an end UserDO refused again", async () => {
    new FakeGPU();
    const { q, stub, user } = question();
    await user.set("fail_finish", "1");
    await stub.start(q);
    await until(async () => (await ends(user)).length === 1, 5_000);
  });
});

describe("admission (P6.6)", () => {
  const backend = () => env.ADMISSION.getByName("admission:llm.test");

  /** The org's whole cap, taken by two other questions; `free` gives back what is left of it. */
  async function full(orgId: string): Promise<{ held: string[]; free: () => Promise<void> }> {
    const held = [crypto.randomUUID(), crypto.randomUUID()];
    for (const sid of held) expect(await backend().admit(orgId, sid, Date.now() + 60_000)).toBe("admitted");
    return { held, free: async () => { for (const sid of held) await backend().release(orgId, sid); } };
  }

  it("waits for a slot on the GPU backend before any work, and gives it back at the end", async () => {
    const gpu = new FakeGPU();
    const { q, stub, user } = question();
    const cap = await full(q.orgId);
    try {
      await stub.start(q);
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(gpu.calls).toEqual([]);
      await backend().release(q.orgId, cap.held[0] ?? "");
      await until(async () => (await ends(user)).length === 1);
      expect((await ends(user))[0]?.end).toMatchObject({ kind: "done" });
      await runInDurableObject(backend(), (_i: AdmissionDO, s) => {
        expect(s.storage.sql.exec("SELECT count(*) AS n FROM leases WHERE sid = ?", q.sid).one()["n"]).toBe(0);
      });
    } finally {
      await cap.free();
    }
  });

  it("gives its place up when cancelled while it waits", async () => {
    new FakeGPU();
    const { q, stub, user } = question();
    const cap = await full(q.orgId);
    try {
      await stub.start(q);
      await stub.cancel(q.orgId, q.userId, q.sid, "browser");
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(await ends(user)).toEqual([]);
      await gone(stub);
    } finally {
      await cap.free();
    }
  });

  it("ends with deadline_exceeded when no slot came in time", async () => {
    new FakeGPU();
    const { q, stub, user } = question({ deadlineMs: 100 });
    const cap = await full(q.orgId);
    try {
      await stub.start(q);
      await until(async () => (await ends(user)).length === 1);
      expect((await ends(user))[0]?.end).toEqual({ kind: "failed", outcome: "timeout", code: "deadline_exceeded" });
    } finally {
      await cap.free();
    }
  });
});

describe("isolation (P4.9's rule, for QueryDO)", () => {
  const LIFECYCLE = new Set(["constructor", "fetch", "alarm", "webSocketMessage", "webSocketClose", "webSocketError"]);
  const CASES: Record<string, (stub: DurableObjectStub<QueryDO>, q: QueryStart, other: { orgId: string; userId: string; sid: string }) => Promise<void>> = {
    start: async (stub, q, other) => {
      await expect(Promise.resolve(stub.start({ ...q, orgId: other.orgId }))).rejects.toThrow();
      await expect(Promise.resolve(stub.start({ ...q, sid: other.sid }))).rejects.toThrow();
    },
    cancel: async (stub, q, other) => {
      await stub.cancel(other.orgId, q.userId, q.sid, "x");
      await stub.cancel(q.orgId, other.userId, q.sid, "x");
      await stub.cancel(q.orgId, q.userId, other.sid, "x");
    },
    resume: async (stub, q, other) => {
      expect(await stub.resume(other.orgId, q.userId, q.sid, 0)).toBeNull();
      expect(await stub.resume(q.orgId, other.userId, q.sid, 0)).toBeNull();
    },
  };

  it("has a case for every RPC method", async () => {
    const { QueryDO: cls } = await import("../src/query.ts");
    const methods = Object.getOwnPropertyNames(cls.prototype).filter((n) => !LIFECYCLE.has(n)).sort();
    expect(Object.keys(CASES).sort()).toEqual(methods);
  });

  it.each(Object.keys(CASES))("%s with another org's, person's or question's ids changes nothing", async (method) => {
    const gpu = new FakeGPU();
    const hold = held();
    gpu.gate = hold.gate;
    const { q, stub } = question();
    await stub.start(q);
    await until(() => gpu.chats("synthesis").length === 1);
    await CASES[method]?.(stub, q, { orgId: crypto.randomUUID(), userId: crypto.randomUUID(), sid: crypto.randomUUID() });
    expect(gpu.aborted).toBe(false);
    expect(await stub.resume(q.orgId, q.userId, q.sid, 0)).toEqual([]);
    hold.open();
  });
});
