// The browser's side of WS /relay/ws, and the limits it is checked against, pinned to
// swarm_contracts/limits.py and to what the server's BrowserPrompt accepts.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import * as chat from "../src/chat.ts";
import { SCHEMA_DIR } from "../scripts/generate.ts";

const LIMITS = readFileSync(join(SCHEMA_DIR, "..", "src", "swarm_contracts", "limits.py"), "utf-8");

function pythonLimit(name: string): number {
  const line = new RegExp(`^${name} = (.+)$`, "m").exec(LIMITS)?.[1];
  if (line === undefined) throw new Error(`${name} is not in limits.py`);
  // Only integer literals, underscores and products, as limits.py writes them.
  if (!/^[\d_ *]+$/.test(line)) throw new Error(`${name} is not a plain product: ${line}`);
  return line.split("*").reduce((n, part) => n * Number(part.trim().replace(/_/g, "")), 1);
}

describe("limits", () => {
  it.each([
    "MAX_PROMPT_CHARS", "MAX_NODES_PER_SESSION", "MAX_RESULTS_PER_NODE", "MAX_EVENT_CHARS", "MAX_ANSWER_CHARS",
    "MAX_AUDIO_BYTES", "MAX_TURNS", "MAX_TURN_CHARS",
  ] as const)("%s matches limits.py", (name) => {
    expect(chat[name]).toBe(pythonLimit(name));
  });
});

describe("the browser's prompt", () => {
  it("takes what the web UI sends", () => {
    const parsed = chat.BrowserPromptSchema.parse({ prompt: "q", node_filter: null, conversation_id: null, deep_mode: true });
    expect(parsed).toMatchObject({ prompt: "q", deep_mode: true, scope: "all" });
  });

  it("ignores what it does not know, as pydantic does", () => {
    expect(chat.BrowserPromptSchema.parse({ prompt: "q", extra: 1 })).not.toHaveProperty("extra");
  });

  it.each([
    [{ prompt: "" }],
    [{ prompt: "x".repeat(chat.MAX_PROMPT_CHARS + 1) }],
    [{ prompt: "q", scope: "everyone" }],
    [{ prompt: "q", node_filter: Array.from({ length: chat.MAX_NODES_PER_SESSION + 1 }, () => "n") }],
    [{ prompt: "q", conversation_id: "c".repeat(65) }],
    // Lone surrogates, which pydantic's JSON parser refuses: a high one, and a low one.
    [JSON.parse('{"prompt": "\\ud800"}') as object],
    [JSON.parse('{"prompt": "\\udc00x"}') as object],
  ])("refuses %j", (frame) => {
    expect(chat.BrowserPromptSchema.safeParse(frame).success).toBe(false);
  });

  it("counts characters as Python does", () => {
    expect(chat.BrowserPromptSchema.safeParse({ prompt: "😀".repeat(chat.MAX_PROMPT_CHARS) }).success).toBe(true);
    expect(chat.BrowserPromptSchema.safeParse(JSON.parse('{"prompt": "\\ud83d\\ude00"}')).success).toBe(true);
  });
});

describe("the browser's control frames", () => {
  const sid = "0b9d2c4e-7f3a-4e1b-9c8d-1a2b3c4d5e6f";

  it.each([
    [{ type: "auth", token: "t" }],
    [{ type: "resume", sid, after: 0 }],
    [{ type: "cancel" }],
    [{ type: "cancel", sid }],
  ])("takes %j", (frame) => {
    expect(chat.BrowserControlSchema.safeParse(frame).success).toBe(true);
  });

  it.each([
    [{ type: "auth" }],
    [{ type: "resume", sid: "not-an-id", after: 0 }],
    [{ type: "resume", sid, after: -1 }],
    [{ type: "resume", sid, after: 0, extra: true }],
    [{ type: "shutdown" }],
  ])("refuses %j", (frame) => {
    expect(chat.BrowserControlSchema.safeParse(frame).success).toBe(false);
  });
});
