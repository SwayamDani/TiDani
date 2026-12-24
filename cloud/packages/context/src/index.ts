// @swarm/context: the query pipeline, ported from orchestrator/ (RFC 0001 plan P6.1), run by
// QueryDO. Pure stages over two interfaces, an LLM and a Session, so every one is tested here
// without a Worker.

export { Cancelled, LLMUnavailable, SessionFailure } from "./errors.ts";
export type { ErrorCode } from "./errors.ts";
export {
  CONTENT_STAGES, contentCeiling, endpoints, LLMClient, misconfigured, REQUIRED_STAGES, ServerTokens, STAGES,
} from "./llm.ts";
export type { Call, ClientOptions, Endpoint, LLM, LLMStage, LLMVars, TokenCounter } from "./llm.ts";
export { CONTEXT_OFF, CONTEXT_STAGES, contextOptions } from "./engine.ts";
export type { ContextOptions, ContextStage } from "./engine.ts";
export { citedPerNode } from "./answer.ts";
export { QueryPipeline } from "./pipeline.ts";
export type { Answered, Limits } from "./pipeline.ts";
export { ANSWER_VERSION } from "./prompts.ts";
export type { Rendered } from "./prompts.ts";
export { Session } from "./session.ts";
export type { RetrieveAnswer, SessionInit, SessionNode, Transport } from "./session.ts";
