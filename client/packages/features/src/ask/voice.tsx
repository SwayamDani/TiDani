// A spoken question (cloud/api/frontend.md, Voice): recorded here, turned into text by the cloud
// (/relay/transcribe), and put in the question box for the person to read and send. Nothing is
// sent unread. A recording stops by itself after a minute; the button only shows where the
// browser can record.

import { ApiError } from "@tidani/api";
import { IconButton, cn } from "@tidani/ui";
import { Mic, Square } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { useApi } from "../client";

export const MAX_RECORDING_S = 60;

/** Formats the browser can record, best first, and the file name each goes up as. */
const FORMATS = [
  ["audio/webm;codecs=opus", "question.webm"],
  ["audio/webm", "question.webm"],
  ["audio/mp4", "question.m4a"],
  ["audio/ogg;codecs=opus", "question.ogg"],
] as const;

export function canRecord(): boolean {
  // Browsers leave mediaDevices out of pages that aren't secure, whatever the types say.
  return typeof MediaRecorder !== "undefined" && "mediaDevices" in navigator && typeof navigator.mediaDevices.getUserMedia === "function";
}

/** What went wrong, for the person (the contract's statuses). */
function problem(err: unknown): string {
  if (err instanceof DOMException && (err.name === "NotAllowedError" || err.name === "SecurityError")) {
    return "TiDani can't use your microphone. Allow it in your browser's settings, then try again.";
  }
  if (err instanceof DOMException && err.name === "NotFoundError") return "No microphone was found.";
  if (err instanceof ApiError && err.kind === "network") return "You're offline. Try again when your internet is back.";
  if (err instanceof ApiError && err.kind === "http") {
    switch (err.status) {
      case 400: return "Nothing was heard. Try again, a little closer to the microphone.";
      case 413: return "That recording is too long. Try a shorter one.";
      case 415: return "That recording couldn't be read. Record it again.";
      case 504: return "Turning that into text took too long. Try a shorter recording.";
      default: return "Voice isn't available right now. Type your question instead.";
    }
  }
  return "That recording didn't work. Try again.";
}

type State =
  | { readonly kind: "idle"; readonly problem: string | null }
  | { readonly kind: "starting" }
  | { readonly kind: "recording"; readonly seconds: number }
  | { readonly kind: "transcribing" };

export function VoiceButton({ onText, disabled = false }: { onText: (text: string) => void; disabled?: boolean }) {
  const api = useApi();
  const [state, setState] = useState<State>({ kind: "idle", problem: null });
  const recorder = useRef<MediaRecorder | null>(null);
  const timer = useRef<ReturnType<typeof setInterval> | null>(null);

  const stopTimer = () => {
    if (timer.current !== null) clearInterval(timer.current);
    timer.current = null;
  };
  // Leaving the page stops the microphone.
  useEffect(() => () => {
    stopTimer();
    const r = recorder.current;
    if (r !== null && r.state !== "inactive") r.stop();
  }, []);

  if (!canRecord()) return null;

  const start = async () => {
    setState({ kind: "starting" });
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch (err) {
      setState({ kind: "idle", problem: problem(err) });
      return;
    }
    const format = FORMATS.find(([type]) => MediaRecorder.isTypeSupported(type));
    const r = new MediaRecorder(stream, format === undefined ? {} : { mimeType: format[0] });
    const chunks: Blob[] = [];
    r.ondataavailable = (e) => { if (e.data.size > 0) chunks.push(e.data); };
    r.onstop = () => {
      stopTimer();
      for (const track of stream.getTracks()) track.stop();
      recorder.current = null;
      const audio = new Blob(chunks, { type: r.mimeType || (format?.[0] ?? "audio/webm") });
      if (audio.size === 0) {
        setState({ kind: "idle", problem: "Nothing was heard. Try again, a little closer to the microphone." });
        return;
      }
      setState({ kind: "transcribing" });
      api.voice.transcribe(audio, format?.[1] ?? "question.webm").then(
        (text) => {
          setState({ kind: "idle", problem: text.trim() === "" ? "Nothing was heard. Try again, a little closer to the microphone." : null });
          if (text.trim() !== "") onText(text.trim());
        },
        (err: unknown) => { setState({ kind: "idle", problem: problem(err) }); },
      );
    };
    recorder.current = r;
    r.start();
    const began = Date.now();
    setState({ kind: "recording", seconds: 0 });
    timer.current = setInterval(() => {
      const seconds = Math.floor((Date.now() - began) / 1000);
      if (seconds >= MAX_RECORDING_S) r.stop();
      else setState({ kind: "recording", seconds });
    }, 250);
  };

  const recording = state.kind === "recording";
  const busy = state.kind === "starting" || state.kind === "transcribing";
  const clock = recording ? `${String(Math.floor(state.seconds / 60))}:${String(state.seconds % 60).padStart(2, "0")}` : "";

  return (
    <>
      <IconButton
        label={recording ? "Stop recording" : "Record a question"}
        aria-pressed={recording}
        disabled={disabled || busy}
        onClick={() => {
          if (recording) recorder.current?.stop();
          else void start();
        }}
        className={cn("rounded-full", recording && "bg-err/10 text-err hover:text-err")}
        icon={recording ? <Square aria-hidden="true" className="size-4 fill-current" strokeWidth={1.75} /> : <Mic aria-hidden="true" strokeWidth={1.75} />}
      />
      <VoiceStatus state={state} clock={clock} />
    </>
  );
}

/** Below the box: how the recording is going, or why it didn't work. */
function VoiceStatus({ state, clock }: { state: State; clock: string }) {
  if (state.kind === "recording") {
    return (
      <span role="status" className="order-last basis-full px-2 pb-1 text-sm text-err">
        Recording <span aria-hidden="true">{clock}</span>
        <span className="sr-only">, up to one minute. Press Stop recording when you're done.</span>
      </span>
    );
  }
  if (state.kind === "transcribing") {
    return <span role="status" className="order-last basis-full px-2 pb-1 text-sm text-muted">Turning your recording into text</span>;
  }
  if (state.kind === "idle" && state.problem !== null) {
    return <span role="alert" className="order-last basis-full px-2 pb-1 text-sm text-err">{state.problem}</span>;
  }
  return null;
}
