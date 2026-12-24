// P5.4: a voice prompt, for an org whose questions run on the Durable Objects, goes from the
// browser's upload straight to the GPU pool's speech-to-text server (OpenAI-compatible
// /v1/audio/transcriptions, behind the Tunnel). It no longer crosses a WebSocket as one
// base64 frame, which exceeded the 32 MiB message limit. The answers are the server's
// (relay_transcribe): 413 too large, 400 empty, 415 a recording the transcriber refused, 502
// it failed, 504 it timed out. With no STT_URL configured the upload goes to the server.

import { MAX_AUDIO_BYTES, MAX_PROMPT_CHARS } from "@swarm/contracts";

const TIMEOUT_MS = 60_000;
/** What the transcriber answers for the recording itself, not its own failure (llm/client.py). */
const REFUSED_INPUT = new Set([400, 413, 415, 422]);
/** A multipart envelope's own bytes, beyond the recording. */
const FORM_OVERHEAD = 64 * 1024;

const detail = (status: number, text: string) => Response.json({ detail: text }, { status });

export function sttConfigured(env: Env): boolean {
  return env.STT_URL.trim() !== "";
}

export async function transcribe(request: Request, env: Env): Promise<Response> {
  const length = Number(request.headers.get("Content-Length") ?? "0");
  if (length > MAX_AUDIO_BYTES + FORM_OVERHEAD) return detail(413, "Recording too large");
  let form: FormData;
  try {
    form = await request.formData();
  } catch {
    return Response.json({ detail: [{ type: "missing", loc: ["body", "audio"], msg: "Field required" }] }, { status: 422 });
  }
  const audio = form.get("audio");
  if (audio === null || typeof audio === "string") {
    return Response.json({ detail: [{ type: "missing", loc: ["body", "audio"], msg: "Field required" }] }, { status: 422 });
  }
  if (audio.size > MAX_AUDIO_BYTES) return detail(413, "Recording too large");
  if (audio.size === 0) return detail(400, "Empty recording");

  const upload = new FormData();
  const name = Array.from(audio.name || "audio.webm").slice(0, 255).join("");
  upload.set("file", new File([await audio.arrayBuffer()], name, { type: (audio.type || "audio/webm").slice(0, 100) }));
  upload.set("model", env.STT_MODEL);
  const headers = new Headers();
  if (env.STT_API_KEY) headers.set("Authorization", `Bearer ${env.STT_API_KEY}`);
  // The Tunnel's Access application checks a service token.
  if (env.STT_ACCESS_CLIENT_ID && env.STT_ACCESS_CLIENT_SECRET) {
    headers.set("CF-Access-Client-Id", env.STT_ACCESS_CLIENT_ID);
    headers.set("CF-Access-Client-Secret", env.STT_ACCESS_CLIENT_SECRET);
  }
  let response: Response;
  try {
    response = await fetch(`${env.STT_URL.replace(/\/+$/, "")}/audio/transcriptions`, {
      method: "POST", headers, body: upload, signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch (err) {
    if (err instanceof Error && (err.name === "TimeoutError" || err.name === "AbortError")) return detail(504, "Transcription timed out");
    console.error(JSON.stringify({ event: "stt_unreachable", error_type: err instanceof Error ? err.name : typeof err }));
    return detail(502, "Transcription failed");
  }
  if (REFUSED_INPUT.has(response.status)) return detail(415, "That recording could not be read");
  if (!response.ok) {
    console.error(JSON.stringify({ event: "stt_failed", status: response.status }));
    return detail(502, "Transcription failed");
  }
  let text: unknown;
  try {
    text = (await response.json<{ text?: unknown }>()).text;
  } catch {
    return detail(502, "Transcription failed");
  }
  if (typeof text !== "string") return detail(502, "Transcription failed");
  return Response.json({ text: Array.from(text.trim()).slice(0, MAX_PROMPT_CHARS * 4).join("") });
}
