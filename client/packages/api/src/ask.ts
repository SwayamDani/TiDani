// Asking: conversation history and voice (cloud/api/frontend.md, History and Voice). The
// question itself goes over the socket: question-socket.ts.

import { z } from "zod";

import type { Http } from "./http";
import { seg } from "./http";

/** A citation: `[n]` in an answer is `sources[n - 1]`. */
export const Source = z.object({
  /** A snippet of what was used, live only: stored history holds none. */
  text: z.string().default(""),
  score: z.number().default(0),
  /** The document's path on its computer. */
  source: z.string(),
  /** The computer's name, or "removed node" once it has left. */
  node_id: z.string(),
});
export type Source = z.output<typeof Source>;

export const Conversation = z.object({
  id: z.string(),
  title: z.string(),
  preview: z.string(),
  created_at: z.string(),
  updated_at: z.string(),
});
export type Conversation = z.output<typeof Conversation>;

export const Message = z.object({
  id: z.string(),
  conversation_id: z.string(),
  seq: z.number(),
  role: z.enum(["user", "assistant"]),
  content: z.string(),
  metadata: z.object({ sources: z.array(Source).default([]) }).default({ sources: [] }),
  created_at: z.string(),
});
export type Message = z.output<typeof Message>;

const Conversations = z.object({ conversations: z.array(Conversation) });
const OneConversation = z.object({ conversation: Conversation });
const Messages = z.object({ messages: z.array(Message) });
const Deleted = z.object({ deleted: z.literal(true) });
const Transcript = z.object({ text: z.string() });

export function historyApi(http: Http) {
  return {
    /** The person's own conversations, newest first. */
    list: async () => (await http.json({ method: "GET", path: "/relay/history/conversations" }, Conversations)).conversations,

    create: async (fields: { title?: string; preview?: string } = {}) =>
      (await http.json({ method: "POST", path: "/relay/history/conversations", json: fields }, OneConversation)).conversation,

    rename: async (id: string, title: string) =>
      (await http.json({ method: "PATCH", path: `/relay/history/conversations/${seg(id)}`, json: { title } }, OneConversation)).conversation,

    remove: (id: string) =>
      http.json({ method: "DELETE", path: `/relay/history/conversations/${seg(id)}` }, Deleted).then(() => undefined),

    /** A conversation's turns, oldest first. */
    messages: async (conversationId: string) =>
      (await http.json({ method: "GET", path: "/relay/history/messages", query: { conversation_id: conversationId } }, Messages)).messages,
  };
}

export function voiceApi(http: Http) {
  return {
    /** Text for the prompt box, for the person to read and send. At most 25 MB of audio. */
    transcribe: async (audio: Blob, filename = "question.webm") => {
      const form = new FormData();
      form.set("audio", audio, filename);
      return (await http.json({ method: "POST", path: "/relay/transcribe", form }, Transcript)).text;
    },
  };
}
