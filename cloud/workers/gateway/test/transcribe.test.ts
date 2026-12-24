// P5.4: a voice prompt goes from the browser's upload straight to the speech-to-text server.

import { beforeEach, describe, expect, it, vi } from "vitest";
import worker from "../src/index.ts";
import { account, type Control, fakeControl, testEnv } from "./helpers.ts";

const STT = { STT_URL: "https://stt.test/v1", STT_MODEL: "whisper", STT_API_KEY: "stt-key" };
let control: Control;
type Seen = { url: URL; headers: Headers; body: string };
let seen: Seen[];

beforeEach(async () => {
  control = await fakeControl();
  await account();
  seen = [];
});

function transcriber(respond: () => Response) {
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    seen.push({ url: new URL(request.url), headers: request.headers, body: await request.text() });
    return respond();
  });
}

async function upload(audio: Blob | null, filename = "recording.webm") {
  const form = new FormData();
  if (audio !== null) form.set("audio", audio, filename);
  return worker.fetch(new Request("https://api.swarm.test/relay/transcribe", {
    method: "POST", body: form, headers: { Authorization: `Bearer ${await control.token()}` },
  }), testEnv(control, STT));
}

describe("a voice prompt", () => {
  it("goes straight to the transcriber, as one upload with its model and key", async () => {
    transcriber(() => Response.json({ text: "  what changed?  " }));
    const response = await upload(new Blob(["RIFF"], { type: "audio/webm" }));
    expect(await response.json()).toEqual({ text: "what changed?" });
    expect(seen[0]?.url.href).toBe("https://stt.test/v1/audio/transcriptions");
    expect(seen[0]?.headers.get("Authorization")).toBe("Bearer stt-key");
    expect(seen[0]?.body).toContain("whisper");
    expect(seen[0]?.body).toContain('filename="recording.webm"');
    expect(control.seen).toEqual([]);
  });

  it.each([
    [415, "That recording could not be read", 400],
    [415, "That recording could not be read", 422],
    [502, "Transcription failed", 500],
    [502, "Transcription failed", 503],
  ])("answers %i (%s) for a transcriber's %i", async (status, text, upstream) => {
    transcriber(() => new Response("no", { status: upstream }));
    const response = await upload(new Blob(["RIFF"]));
    expect(response.status).toBe(status);
    expect(await response.json()).toEqual({ detail: text });
  });

  it("refuses an empty recording, or none, without calling the transcriber", async () => {
    transcriber(() => Response.json({ text: "x" }));
    expect((await upload(new Blob([]))).status).toBe(400);
    expect((await upload(null)).status).toBe(422);
    expect(seen).toEqual([]);
  });
});
