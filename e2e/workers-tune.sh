#!/usr/bin/env bash
# workers-tune NAME VALUE [NAME VALUE ...]: set the query Worker's top-level vars in its
# wrangler.jsonc, in the e2e workers container (e2e/workers.Dockerfile). wrangler dev watches
# that file and reloads the Worker with them; its stored state stays. Only the settings an eval
# switches are tunable, and a value may hold neither '#' nor '"'.
set -euo pipefail

CONFIG=/app/cloud/workers/query/wrangler.jsonc
TUNABLE=" LLM_RERANK_MODEL LLM_TEMPERATURE CONTEXT_STAGES CONTEXT_CUT_TAU CONTEXT_EVIDENCE_TOKENS "

# Every setting applied to the text first, then one write: wrangler reloads on the first change
# it sees, and a second write during that reload would be missed. Written back into the same
# file, not replaced (sed -i would): wrangler's watcher follows the file it saw.
original=$(cat "$CONFIG")
edited=$original
while [ "$#" -ge 2 ]; do
  name=$1 value=$2
  shift 2
  case "$TUNABLE" in *" $name "*) ;; *) echo "workers-tune: $name is not tunable" >&2; exit 2 ;; esac
  case "$value" in *'#'* | *'"'*) echo "workers-tune: $name's value holds # or \"" >&2; exit 2 ;; esac
  # The first occurrence is the top level's; the environments' copies follow it.
  edited=$(printf '%s\n' "$edited" | sed "0,\\#\"$name\": \"[^\"]*\"#s##\"$name\": \"$value\"#")
done
if [ "$#" -ne 0 ]; then echo "workers-tune: NAME VALUE pairs" >&2; exit 2; fi
if [ "$edited" != "$original" ]; then printf '%s\n' "$edited" > "$CONFIG"; fi
