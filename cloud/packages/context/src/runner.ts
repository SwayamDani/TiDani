// Running a stage: its own timeout, the question's deadline, a duration
// (orchestrator/src/pipeline/runner.py).
//
// A stage is a function of an AbortSignal, aborted when its time is up or the question is
// cancelled, so a stage that cannot start leaves nothing running and one that overruns stops.
//
// - run() is for stages the answer cannot do without. A timeout ends the question with
//   deadline_exceeded; any other failure propagates (a SessionFailure keeps its code;
//   anything else becomes `internal` in QueryDO).
// - optional() is for stages the answer can do without (rewrite, SQL, rerank, deep hops): a
//   failure or a timeout is logged by type and the fallback is used.
//
// Cancellation is never caught: it propagates as Cancelled through either.

import { HARD_CEILING_MS, IDLE_GRACE_MS } from "@swarm/contracts";
import { Cancelled, SessionFailure, throwIfCancelled } from "./errors.ts";
import { log } from "./log.ts";

export type Stage<T> = (signal: AbortSignal) => Promise<T>;

/** `work`, or a rejection as soon as `signal` aborts, whichever comes first. */
export function abortable<T>(work: Promise<T>, signal: AbortSignal): Promise<T> {
  if (signal.aborted) return Promise.reject(new Cancelled());
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => { reject(new Cancelled()); };
    signal.addEventListener("abort", onAbort, { once: true });
    work.then(
      (value) => { signal.removeEventListener("abort", onAbort); resolve(value); },
      (err: unknown) => { signal.removeEventListener("abort", onAbort); reject(err instanceof Error ? err : new Error(String(err))); },
    );
  });
}

export class StageRunner {
  readonly stageMs: Record<string, number> = {};
  readonly #deadline: number;
  readonly #signal: AbortSignal;
  readonly #sessionId: string;
  readonly #idleMs: number;
  readonly #ceilingAt: number;

  /**
   * `deadline` is the Date.now() by which the question must have answered. A streaming stage
   * (stream()) is held to it only until its first token; then to `idleMs` of silence and to `ceilingAt`.
   */
  constructor(deadline: number, signal: AbortSignal, sessionId: string, o: { idleMs?: number; ceilingAt?: number } = {}) {
    this.#idleMs = o.idleMs ?? IDLE_GRACE_MS;
    this.#ceilingAt = o.ceilingAt ?? deadline + HARD_CEILING_MS;
    this.#deadline = deadline;
    this.#signal = signal;
    this.#sessionId = sessionId;
  }

  /** Milliseconds left before the deadline. */
  remaining(): number {
    return this.#deadline - Date.now();
  }

  async run<T>(name: string, work: Stage<T>, timeoutMs: number): Promise<T> {
    return this.#exec(name, (signal) => work(signal), timeoutMs, false);
  }

  /**
   * A stage that streams the answer to the person. Until `touch()` is first called (the first
   * token) it has the stage's time and the question's deadline like run(); from then on the
   * deadline no longer applies: it ends after `idleMs` with no further touch, or at the ceiling,
   * and a person's cancel still ends it at once. Either way it ends as deadline_exceeded.
   */
  async stream<T>(name: string, work: (signal: AbortSignal, touch: () => void) => Promise<T>): Promise<T> {
    return this.#exec(name, work, Number.POSITIVE_INFINITY, true);
  }

  async #exec<T>(name: string, work: (signal: AbortSignal, touch: () => void) => Promise<T>, timeoutMs: number, streaming: boolean): Promise<T> {
    throwIfCancelled(this.#signal);
    const budget = Math.min(timeoutMs, this.remaining());
    if (budget <= 0) throw new SessionFailure("deadline_exceeded");
    const timer = new AbortController();
    const expire = () => { timer.abort(); };
    let handle = setTimeout(expire, budget);
    let touched = 0;
    // Renewing a timer on every token would be a timer per token: once a second is as good as an idle time of 90 s.
    const touch = () => {
      if (!streaming) return;
      const now = Date.now();
      if (touched !== 0 && now - touched < 1_000) return;
      touched = now;
      clearTimeout(handle);
      handle = setTimeout(expire, Math.max(0, Math.min(this.#idleMs, this.#ceilingAt - now)));
    };
    const signal = AbortSignal.any([this.#signal, timer.signal]);
    const start = Date.now();
    try {
      return await abortable(work(signal, touch), signal);
    } catch (err) {
      if (this.#signal.aborted) throw new Cancelled();
      if (timer.signal.aborted) {
        log("pipeline_stage_timed_out", { session_id: this.#sessionId, stage: name, ms: Date.now() - start, ...(touched === 0 ? {} : { streaming: true }) });
        throw new SessionFailure("deadline_exceeded");
      }
      throw err;
    } finally {
      clearTimeout(handle);
      this.stageMs[name] = (this.stageMs[name] ?? 0) + (Date.now() - start);
    }
  }

  async optional<T>(name: string, work: Stage<T>, timeoutMs: number, fallback: T): Promise<T> {
    try {
      return await this.run(name, work, timeoutMs);
    } catch (err) {
      if (err instanceof Cancelled) throw err;
      const fields = err instanceof SessionFailure ? { code: err.code } : { error_type: err instanceof Error ? err.name : typeof err };
      log("pipeline_optional_stage_failed", { session_id: this.#sessionId, stage: name, ...fields });
      return fallback;
    }
  }
}
