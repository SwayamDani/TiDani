// The questions on the Ask page, against a socket the test speaks for.

import type { DoneFrame, Message, Question, QuestionHandlers } from "@tidani/api";
import { QueryClient } from "@tanstack/react-query";

import { AskStore, historyKeys, NEW, turnsOf } from "../src/ask/store";

function setup() {
  const sockets: { question: Question | null; handlers: QuestionHandlers; cancelled: boolean }[] = [];
  const queries = new QueryClient();
  const started: string[] = [];
  const lostWorkspace = vi.fn();
  const store = new AskStore({
    queries,
    question: (handlers) => {
      const socket = { question: null as Question | null, handlers, cancelled: false };
      sockets.push(socket);
      return {
        ask: (q) => { socket.question = q; return Promise.resolve(); },
        cancel: () => { socket.cancelled = true; },
      };
    },
    onStarted: (id) => started.push(id),
    onNoWorkspace: lostWorkspace,
  });
  const last = () => {
    const s = sockets.at(-1);
    if (s === undefined) throw new Error("no socket");
    return s;
  };
  return { store, queries, sockets, started, lostWorkspace, last };
}

const DONE: DoneFrame = { type: "done", sources: [{ text: "", score: 1, source: "/q3.pdf", node_id: "finance-laptop" }], nodes_queried: ["finance-laptop"], conversation_id: "c-1" };

describe("AskStore", () => {
  it("streams an answer, then keeps it in the conversation's history and moves there", () => {
    const { store, queries, started, last } = setup();
    const seen = vi.fn();
    store.subscribe(seen);
    store.ask(NEW, "What changed in Q3?", { deep: true, computers: ["finance-laptop"] });
    expect(last().question).toEqual({ prompt: "What changed in Q3?", deep: true, computers: ["finance-laptop"] });
    expect(store.live(NEW)[0]?.status).toBe("asking");
    expect(store.busy(NEW)).toBe(true);

    last().handlers.onFrame({ type: "thinking_step", content: "Searching: Q3" });
    expect(store.live(NEW)[0]?.step).toBe("Searching: Q3");
    last().handlers.onFrame({ type: "token", content: "Revenue " });
    last().handlers.onFrame({ type: "token", content: "grew [1]" });
    expect(store.live(NEW)[0]).toMatchObject({ status: "streaming", answer: "Revenue grew [1]", step: null, sources: null });

    last().handlers.onFrame(DONE);
    expect(store.live(NEW)).toEqual([]);
    expect(store.busy(NEW)).toBe(false);
    expect(started).toEqual(["c-1"]);
    const turns = turnsOf(queries.getQueryData<Message[]>(historyKeys.messages("c-1")) ?? []);
    expect(turns).toMatchObject([{ question: "What changed in Q3?", answer: "Revenue grew [1]", status: "done", sources: [{ source: "/q3.pdf" }] }]);
    expect(store.answeredBy(turns[0]?.key ?? "")).toEqual(["finance-laptop"]);
    expect(seen).toHaveBeenCalled();
  });

  it("continues a conversation after what it already holds, without moving", () => {
    const { store, queries, started, last } = setup();
    queries.setQueryData<Message[]>(historyKeys.messages("c-1"), [
      { id: "m1", conversation_id: "c-1", seq: 1, role: "user", content: "First?", metadata: { sources: [] }, created_at: "2026-11-01T00:00:00Z" },
      { id: "m2", conversation_id: "c-1", seq: 2, role: "assistant", content: "First.", metadata: { sources: [] }, created_at: "2026-11-01T00:00:01Z" },
    ]);
    store.ask("c-1", "Second?", { deep: false });
    expect(last().question).toEqual({ prompt: "Second?", deep: false, conversationId: "c-1" });
    last().handlers.onFrame({ ...DONE, answer: "Second, in full." });
    expect(started).toEqual([]);
    const turns = turnsOf(queries.getQueryData<Message[]>(historyKeys.messages("c-1")) ?? []);
    // A resumed answer that finished while away comes whole in done.answer.
    expect(turns.map((t) => [t.question, t.answer])).toEqual([["First?", "First."], ["Second?", "Second, in full."]]);
  });

  it("stops the answer in progress before asking the next", () => {
    const { store, sockets, last } = setup();
    store.ask(NEW, "One", { deep: false });
    store.ask(NEW, "Two", { deep: false });
    expect(sockets[0]?.cancelled).toBe(true);
    expect(store.live(NEW).map((t) => t.question)).toEqual(["Two"]);
    // The first socket's late frames don't touch the second question.
    sockets[0]?.handlers.onFrame({ type: "token", content: "late" });
    expect(store.live(NEW)[0]?.answer).toBe("");
    last().handlers.onFrame({ type: "token", content: "ok" });
    expect(store.live(NEW)[0]?.answer).toBe("ok");
  });

  it("keeps what had streamed when stopped", () => {
    const { store, last } = setup();
    store.ask(NEW, "One", { deep: false });
    last().handlers.onFrame({ type: "token", content: "Partly" });
    store.stop(NEW);
    expect(last().cancelled).toBe(true);
    expect(store.live(NEW)[0]).toMatchObject({ status: "stopped", answer: "Partly" });
    expect(store.busy(NEW)).toBe(false);
  });

  it("shows the server's message, offering Try again only where it might work", () => {
    const { store, last } = setup();
    store.ask(NEW, "One", { deep: true });
    last().handlers.onFrame({ type: "error", code: "llm_unavailable", message: "The language model is unavailable right now. Try again shortly." });
    expect(store.live(NEW)[0]).toMatchObject({ status: "failed", problem: "The language model is unavailable right now. Try again shortly.", retry: { deep: true } });

    store.ask(NEW, "Too long", { deep: false });
    last().handlers.onFrame({ type: "error", code: "too_large", message: "That question is too long." });
    expect(store.live(NEW)[0]).toMatchObject({ status: "failed", retry: null });
  });

  it("says why a lost answer was lost, and leaves a workspace that is gone", () => {
    const { store, last, lostWorkspace } = setup();
    store.ask(NEW, "One", { deep: false });
    last().handlers.onLost("dropped");
    expect(store.live(NEW)[0]).toMatchObject({ status: "failed", problem: "The connection dropped before the answer finished. Try again.", retry: { deep: false } });

    store.ask(NEW, "Two", { deep: false });
    last().handlers.onLost("no_workspace");
    expect(store.live(NEW)[0]?.retry).toBeNull();
    expect(lostWorkspace).toHaveBeenCalledOnce();
  });

  it("stops everything when the page goes", () => {
    const { store, sockets } = setup();
    store.ask(NEW, "One", { deep: false });
    store.ask("c-9", "Two", { deep: false });
    store.close();
    expect(sockets.map((s) => s.cancelled)).toEqual([true, true]);
  });
});

describe("turnsOf", () => {
  it("pairs each question with its answer, in order, a question left unanswered included", () => {
    const at = "2026-11-01T00:00:00Z";
    const turns = turnsOf([
      { id: "3", conversation_id: "c", seq: 3, role: "user", content: "Q2", metadata: { sources: [] }, created_at: at },
      { id: "2", conversation_id: "c", seq: 2, role: "assistant", content: "A1", metadata: { sources: [] }, created_at: at },
      { id: "1", conversation_id: "c", seq: 1, role: "user", content: "Q1", metadata: { sources: [] }, created_at: at },
    ]);
    expect(turns.map((t) => [t.question, t.answer])).toEqual([["Q1", "A1"], ["Q2", ""]]);
  });
});
