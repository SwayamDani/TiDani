// What the Knowledge screens need from the cloud: the workspace's computers, what each
// holds, and who may read it (cloud/api/frontend.md, Nodes and status; Workspace
// administration). The calls live in computers.ts; this gathers them under their screen's name.

import type { Http } from "./http";
import { computersApi } from "./computers";

export function knowledgeApi(http: Http) {
  const computers = computersApi(http);
  return {
    /** Every computer on the workspace, with its status and who may use it. */
    nodes: computers.list,
    /** Counts of what the caller may read on one computer, by file type. */
    nodeSummary: computers.holdings,
    /** Up to 500 characters; an admin's call. */
    setNodeDescription: computers.describe,
    /** The access rules on one computer, and the paths that matched no file. */
    classifications: computers.rules,
    /** Sets one rule; `level: null` removes it. Answers with all the rules, newly versioned. `expected_version` is required: a 409 means the rules moved on (see staleRules). */
    setClassification: computers.setRule,
    /** Replaces every rule, only if the rules are still at that version. */
    replaceClassifications: computers.replaceRules,
    /** Asks the computer to apply the latest rules now. `{pushed: false}` when it is offline; it applies them when it reconnects. */
    applyClassifications: computers.applyRules,
    classificationHistory: computers.ruleHistory,
  };
}
