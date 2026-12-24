// Why a question failed, as the person is told: a code, never exception text
// (orchestrator/src/core/errors.py).

import type { relayProtocolV2 } from "@swarm/contracts";

export type ErrorCode = relayProtocolV2.ErrorCode;

/** End the question with `code`. Thrown anywhere in the pipeline. */
export class SessionFailure extends Error {
  override readonly name = "SessionFailure";
  constructor(readonly code: ErrorCode, readonly retryable = false) {
    super(code);
  }
}

/** The LLM server could not be reached or failed mid-answer. */
export class LLMUnavailable extends SessionFailure {
  constructor() {
    super("llm_unavailable", true);
  }
}

/** The LLM server's stream went quiet for too long (an idle timeout), after it had started. */
export class LLMStalled extends LLMUnavailable {
}

/** The question was cancelled (by the person, a revocation or the deadline): never caught by a stage. */
export class Cancelled extends Error {
  override readonly name = "Cancelled";
  constructor() {
    super("cancelled");
  }
}

/** `signal`'s abort as a Cancelled, so no optional stage mistakes it for its own failure. */
export function throwIfCancelled(signal: AbortSignal): void {
  if (signal.aborted) throw new Cancelled();
}
