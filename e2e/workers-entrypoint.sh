#!/usr/bin/env bash
# The e2e stack's Workers (e2e/workers.Dockerfile): the directory's D1 migrations, then two
# `wrangler dev` sessions with one /state between them: the gateway with control and the
# consumers Worker (8787), and query (8789). The gateway and control both use D1, which
# `wrangler dev` keeps in one SQLite file under /state: in two processes, their requests find
# it locked (SQLITE_BUSY) under load, so they share one session (in production D1 is a
# service, and nothing is shared). The sessions start one after another, the first having
# served a request before the second opens /state. Each one's output is prefixed with its
# name. If either exits, the container does.
#
# From the environment: MASTER_KEY (the key root) and EMAIL_INDEX_KEY (the directory's blind
# index), written to control's .dev.vars; STT_URL and STT_MODEL (the transcriber), to the
# gateway's (a --var would reach only the session's first Worker); and LLM_API_URL, LLM_API_KEY, LLM_TIMEOUT_SECONDS and LLM_<STAGE>_MODEL
# (QueryDO's models; wrangler.jsonc's stub defaults otherwise) and CONTEXT_WEAK_UNJUDGED (set for
# the stub, which has no reranker: docker-compose.yml). The settings an eval switches
# while the stack runs (the context engine's, the temperature, the reranker: workers-tune) are
# written into the query Worker's wrangler.jsonc instead of passed as --var, which would
# override the file: editing the file reloads the Worker with them (tests/conftest.py
# Stack.query_vars), and its stored state stays.
set -euo pipefail

STATE=/state
# --var NAME:$NAME for each of these that is set.
vars() {
  local var
  for var in "$@"; do
    if [ -n "${!var+set}" ]; then printf '%s\0' --var "$var:${!var}"; fi
  done
}
dev() {
  local name=$1
  shift
  (cd "/app/cloud/workers/$name" && exec node_modules/.bin/wrangler dev --ip 0.0.0.0 --persist-to "$STATE" \
     --show-interactive-dev-session=false "$@") 2>&1 | sed -u "s/^/[$name] /" &
}

for var in LLM_RERANK_MODEL LLM_TEMPERATURE CONTEXT_STAGES CONTEXT_CUT_TAU CONTEXT_EVIDENCE_TOKENS; do
  if [ -n "${!var+set}" ]; then workers-tune "$var" "${!var}"; fi
done

# Until the process on port $1 answers a request.
served() {
  until node -e "fetch('http://127.0.0.1:$1/healthz').then(() => process.exit(0), () => process.exit(1))"; do sleep 0.5; done
}

(cd /app/cloud/workers/gateway \
  && node_modules/.bin/wrangler d1 migrations apply swarm-directory --local --persist-to "$STATE") 2>&1 | sed -u "s/^/[d1] /"

# NAME=value lines in a Worker's .dev.vars, for each of these that is set.
dev_vars() {
  local file=$1 var
  shift
  : > "$file"
  for var in "$@"; do
    if [ -n "${!var+set}" ]; then printf '%s=%s\n' "$var" "${!var}" >> "$file"; fi
  done
}
dev_vars /app/cloud/workers/control/.dev.vars MASTER_KEY EMAIL_INDEX_KEY SENTRY_DSN
dev_vars /app/cloud/workers/gateway/.dev.vars STT_URL STT_MODEL SENTRY_DSN
dev_vars /app/cloud/workers/consumers/.dev.vars SENTRY_DSN
dev gateway -c wrangler.jsonc -c ../control/wrangler.jsonc -c ../consumers/wrangler.jsonc --port 8787 --inspector-port 9229
served 8787
mapfile -d '' query < <(vars LLM_API_URL LLM_API_KEY LLM_TIMEOUT_SECONDS LLM_REWRITE_MODEL LLM_SQL_MODEL \
  LLM_DEEP_MODEL LLM_SYNTHESIS_MODEL LLM_EMBED_MODEL CONTEXT_WEAK_UNJUDGED SENTRY_DSN)
dev query --port 8789 --inspector-port 9231 "${query[@]}"

wait -n
exit 1
