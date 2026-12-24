import { QuestionSocket, type AnswerFrame, type LostReason, type SocketLike, type Timers } from "../src";

class FakeSocket implements SocketLike {
  readyState = 0;
  sent: unknown[] = [];
  closedWith: number | null = null;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: { code: number; reason?: string }) => void) | null = null;

  constructor(readonly url: string, readonly protocols: string[]) {}

  send(data: string): void {
    this.sent.push(JSON.parse(data));
  }

  close(code = 1000): void {
    this.closedWith = code;
    this.readyState = 3;
  }

  /** The server side. */
  accept(): void {
    this.readyState = 1;
    this.onopen?.({});
  }

  frame(value: unknown): void {
    this.onmessage?.({ data: JSON.stringify(value) });
  }

  drop(code: number, reason = ""): void {
    this.readyState = 3;
    this.onclose?.({ code, reason });
  }
}

/** Timers that run only when the test says so. */
class Clock implements Timers {
  time = 1_000_000;
  #pending: { at: number; fn: () => void; id: number }[] = [];
  #next = 0;

  setTimeout(fn: () => void, ms: number): unknown {
    const id = ++this.#next;
    this.#pending.push({ at: this.time + ms, fn, id });
    return id;
  }

  clearTimeout(handle: unknown): void {
    this.#pending = this.#pending.filter((p) => p.id !== handle);
  }

  now(): number {
    return this.time;
  }

  async advance(ms: number): Promise<void> {
    this.time += ms;
    const due = this.#pending.filter((p) => p.at <= this.time);
    this.#pending = this.#pending.filter((p) => p.at > this.time);
    for (const p of due) p.fn();
    await flush();
  }
}

const flush = async () => {
  for (let i = 0; i < 10; i++) await Promise.resolve();
};

function setup(tokens: (fresh: boolean) => string | null = (fresh) => (fresh ? "fresh" : "first")) {
  const sockets: FakeSocket[] = [];
  const clock = new Clock();
  const frames: AnswerFrame[] = [];
  const lost: LostReason[] = [];
  const conversations: string[] = [];
  const token = vi.fn((fresh: boolean) => Promise.resolve(tokens(fresh)));
  const q = new QuestionSocket(
    {
      baseUrl: "https://api.example",
      token,
      timers: clock,
      open: (url, protocols) => {
        const s = new FakeSocket(url, protocols);
        sockets.push(s);
        return s;
      },
    },
    { onFrame: (f) => frames.push(f), onLost: (r) => lost.push(r), onConversation: (c) => conversations.push(c) },
  );
  const last = () => {
    const s = sockets.at(-1);
    if (s === undefined) throw new Error("no socket");
    return s;
  };
  return { q, sockets, clock, frames, lost, conversations, token, last };
}

const hello = (reauthBy: number) => ({ type: "hello", v: 1, reauth_by: reauthBy });
const done = (seq: number, extra: Record<string, unknown> = {}) => ({
  type: "done", sid: "s-1", seq, sources: [{ text: "", score: 0.1, source: "/q3.pdf", node_id: "finance-laptop", node_role: "shared", metadata: {} }],
  nodes_queried: ["finance-laptop"], intent: null, verticals: [], conversation_id: "c-1", ...extra,
});

describe("QuestionSocket", () => {
  it("opens with the token as subprotocol and sends the question once open", async () => {
    const { q, last } = setup();
    await q.ask({ prompt: "What changed in the Q3 plan?", computers: ["finance-laptop"] });
    const s = last();
    expect(s.url).toBe("wss://api.example/relay/ws");
    expect(s.protocols).toEqual(["first"]);
    expect(s.sent).toEqual([]);
    s.accept();
    expect(s.sent).toEqual([{ prompt: "What changed in the Q3 plan?", deep_mode: false, scope: "all", node_filter: ["finance-laptop"] }]);
  });

  it("streams frames in order, keeps each seq once, and closes normally after done", async () => {
    const { q, last, frames, conversations, lost } = setup();
    await q.ask({ prompt: "q" });
    const s = last();
    s.accept();
    s.frame(hello(Date.now() / 1000 + 600));
    s.frame({ type: "started", sid: "s-1", seq: 0, conversation_id: "c-1" });
    s.frame({ type: "token", sid: "s-1", seq: 1, content: "The " });
    s.frame({ type: "token", sid: "s-1", seq: 1, content: "The " });
    s.frame({ type: "something_new", sid: "s-1", seq: 2 });
    s.frame({ type: "token", sid: "s-1", seq: 3, content: "plan" });
    s.frame(done(4));
    expect(frames.map((f) => f.type)).toEqual(["token", "token", "done"]);
    expect(conversations).toEqual(["c-1"]);
    expect(s.closedWith).toBe(1000);
    expect(lost).toEqual([]);
  });

  it("resumes a dropped answer by sid from the last seq, with no repeats", async () => {
    const { q, sockets, clock, frames, last } = setup();
    await q.ask({ prompt: "q" });
    const first = last();
    first.accept();
    first.frame(hello(clock.now() / 1000 + 600));
    first.frame({ type: "started", sid: "s-1", seq: 0, conversation_id: "c-1" });
    first.frame({ type: "token", sid: "s-1", seq: 1, content: "a" });
    first.frame({ type: "token", sid: "s-1", seq: 2, content: "b" });
    first.drop(1006);

    await clock.advance(500);
    expect(sockets).toHaveLength(2);
    const second = last();
    expect(second.protocols).toEqual(["first"]);
    second.accept();
    expect(second.sent).toEqual([]);
    second.frame(hello(clock.now() / 1000 + 600));
    expect(second.sent).toEqual([{ type: "resume", sid: "s-1", after: 2 }]);
    second.frame({ type: "token", sid: "s-1", seq: 2, content: "b" });
    second.frame({ type: "token", sid: "s-1", seq: 3, content: "c" });
    second.frame(done(4, { answer: "abc" }));
    expect(frames.map((f) => (f.type === "token" ? f.content : f.type))).toEqual(["a", "b", "c", "done"]);
    expect(frames.at(-1)).toMatchObject({ type: "done", answer: "abc" });
  });

  it("reconnects with a fresh token after a 4001", async () => {
    const { q, clock, last, token } = setup();
    await q.ask({ prompt: "q" });
    const s = last();
    s.accept();
    s.frame(hello(clock.now() / 1000 + 600));
    s.frame({ type: "started", sid: "s-1", seq: 0 });
    s.drop(4001);
    await clock.advance(500);
    expect(token).toHaveBeenLastCalledWith(true);
    expect(last().protocols).toEqual(["fresh"]);
  });

  it("hands the socket a fresh token a minute before its own expires", async () => {
    const { q, clock, last } = setup();
    await q.ask({ prompt: "q" });
    const s = last();
    s.accept();
    s.frame(hello(clock.now() / 1000 + 600));
    await clock.advance(539_000);
    expect(s.sent).toHaveLength(1);
    await clock.advance(1_000);
    expect(s.sent.at(-1)).toEqual({ type: "auth", token: "fresh" });
  });

  it("asks once more with a fresh token when the handshake is refused, and only once", async () => {
    const { q, sockets, last, lost } = setup();
    await q.ask({ prompt: "q" });
    last().drop(1006);
    await flush();
    expect(sockets).toHaveLength(2);
    expect(last().protocols).toEqual(["fresh"]);
    last().accept();
    expect(last().sent).toEqual([{ prompt: "q", deep_mode: false, scope: "all" }]);

    const again = setup();
    await again.q.ask({ prompt: "q" });
    again.last().drop(1006);
    await flush();
    again.last().drop(1006);
    await flush();
    expect(again.sockets).toHaveLength(2);
    expect(again.lost).toEqual(["dropped"]);
    expect(lost).toEqual([]);
  });

  it("reads why the server refused the socket from its close code", async () => {
    // A refused socket opens, then closes at once with a code, before any frame.
    const refuse = async (codes: number[]) => {
      const t = setup();
      await t.q.ask({ prompt: "q" });
      for (const code of codes) {
        t.last().accept();
        t.last().drop(code);
        await flush();
      }
      return t;
    };
    const noWorkspace = await refuse([4004]);
    expect([noWorkspace.lost, noWorkspace.sockets.length]).toEqual([["no_workspace"], 1]);
    const noToken = await refuse([4001]);
    expect([noToken.lost, noToken.sockets.length]).toEqual([["signed_out"], 1]);
    // A bad token: once more with a fresh one, then it's over.
    const badToken = await refuse([4003, 4003]);
    expect(badToken.sockets.map((s) => s.protocols[0])).toEqual(["first", "fresh"]);
    expect(badToken.lost).toEqual(["signed_out"]);
    const fixed = await refuse([4003]);
    fixed.last().accept();
    fixed.last().frame({ type: "token", content: "ok" });
    expect(fixed.lost).toEqual([]);
    expect(fixed.frames).toHaveLength(1);
  });

  it("names why an answer was lost", async () => {
    for (const [code, reason] of [[4004, "no_workspace"], [4002, "unavailable"]] as const) {
      const { q, last, lost } = setup();
      await q.ask({ prompt: "q" });
      last().accept();
      last().drop(code);
      expect(lost).toEqual([reason]);
    }
    const signedOut = setup(() => null);
    await signedOut.q.ask({ prompt: "q" });
    expect(signedOut.sockets).toHaveLength(0);
    expect(signedOut.lost).toEqual(["signed_out"]);
  });

  it("gives up after six reconnects", async () => {
    const { q, sockets, clock, last, lost } = setup();
    await q.ask({ prompt: "q" });
    last().accept();
    last().frame({ type: "started", sid: "s-1", seq: 0 });
    for (const wait of [500, 1_000, 2_000, 4_000, 8_000, 15_000]) {
      last().drop(1006);
      await clock.advance(wait);
      last().accept();
    }
    last().drop(1006);
    expect(sockets).toHaveLength(7);
    expect(lost).toEqual(["dropped"]);
  });

  it("cancels by telling the server, then closing, and hears nothing after", async () => {
    const { q, last, frames, lost } = setup();
    await q.ask({ prompt: "q" });
    const s = last();
    s.accept();
    s.frame({ type: "started", sid: "s-1", seq: 0 });
    q.cancel();
    expect(s.sent.at(-1)).toEqual({ type: "cancel", sid: "s-1" });
    expect(s.closedWith).toBe(1000);
    s.frame({ type: "error", sid: "s-1", seq: 1, code: "cancelled", message: "The answer was cancelled." });
    expect(frames).toEqual([]);
    expect(lost).toEqual([]);
  });

  it("ends on an error frame and shows its message as sent", async () => {
    const { q, last, frames } = setup();
    await q.ask({ prompt: "q" });
    const s = last();
    s.accept();
    s.frame({ type: "error", code: "no_nodes", message: "None of your nodes can answer right now." });
    expect(frames).toEqual([{ type: "error", code: "no_nodes", message: "None of your nodes can answer right now." }]);
    expect(s.closedWith).toBe(1000);
  });
});
