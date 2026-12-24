# The Workers for the end-to-end stack: gateway, control (with the consumers Worker in the
# same session, so the query-events queue is local to it) and query, each under
# `wrangler dev`, joined by the dev registry. Build context: the repo root.
#     docker build -f e2e/workers.Dockerfile .
# State (D1, the Durable Objects, R2) lives in /state, inside the container: a fresh stack
# starts empty. Configuration comes from the environment (e2e/workers-entrypoint.sh).
FROM node:22.22.1-bookworm-slim

# Plain logs: the tests read them (E12 looks for ✘ [ERROR]).
ENV CI=1 WRANGLER_SEND_METRICS=false WRANGLER_LOG_PATH=/tmp/wrangler-logs NO_COLOR=1 FORCE_COLOR=0
# workerd loads the system's CA certificates at start, even with nothing to call over TLS.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*
RUN corepack enable

WORKDIR /app
# The cloud workspace reads shared/'s JSON (file classes) at build time.
COPY shared/ ./shared/
COPY cloud/package.json cloud/pnpm-lock.yaml cloud/pnpm-workspace.yaml cloud/tsconfig.base.json ./cloud/
COPY cloud/packages/ ./cloud/packages/
COPY cloud/workers/ ./cloud/workers/
COPY cloud/migrations/ ./cloud/migrations/
RUN cd cloud && pnpm install --frozen-lockfile

COPY e2e/workers-entrypoint.sh /usr/local/bin/workers-entrypoint
COPY e2e/workers-tune.sh /usr/local/bin/workers-tune
WORKDIR /app/cloud/workers
EXPOSE 8787
CMD ["workers-entrypoint"]
