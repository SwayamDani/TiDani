// File names in a prompt (orchestrator/src/pipeline/mentions.py, REMEDIATION_PLAN.md P7.6).
//
// A mention is a token shaped like `name.ext` whose extension, taken after the last dot, is
// one a node indexes (swarm_contracts file_classes.json). So `sales.csv` is a mention and its
// `.c` prefix is not, and `2.5m` or `e.g.` never are. The node resolves the names against its
// own documents; the pipeline neither lists nor matches them.

import fileClasses from "../../../../shared/src/swarm_contracts/data/file_classes.json" with { type: "json" };
import { MAX_SOURCE_MENTIONS, MAX_SOURCE_NAME_CHARS } from "./limits.ts";
import { length, WORD } from "./text.ts";

const TOKEN = new RegExp(`(?<![${WORD}.])[${WORD}\\-]+(?:\\.[${WORD}\\-]+)*\\.[A-Za-z0-9]+(?![${WORD}])`, "gu");

/** Every extension a node indexes, lower case with the dot. */
export const INDEXED_EXTENSIONS: ReadonlySet<string> = new Set(
  Object.values(fileClasses.indexed).flat().map((ext) => ext.toLowerCase()),
);

export function fileMentions(prompt: string): string[] {
  const found = new Set<string>();
  for (const [token] of prompt.matchAll(TOKEN)) {
    const dot = token.lastIndexOf(".");
    const stem = token.slice(0, dot);
    const ext = token.slice(dot + 1);
    if (stem !== "" && INDEXED_EXTENSIONS.has(`.${ext.toLowerCase()}`) && length(token) <= MAX_SOURCE_NAME_CHARS) found.add(token);
  }
  return Array.from(found).slice(0, MAX_SOURCE_MENTIONS);
}
