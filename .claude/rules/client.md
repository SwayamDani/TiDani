---
paths:
  - "client/**"
---

# client/ — React screens, Electron desktop, web app

pnpm workspace (`pnpm@10.34.7`, Node 22). Run everything from `client/`.

## Packages and boundaries

- `packages/api` (`@tidani/api`) — the **only** code that talks to the cloud: http, auth/session, question and log sockets, zod schemas, `clearance.ts`. Depends only on `zod`.
- `packages/platform` — the web/desktop difference behind one interface (`desktop.ts`, `web.ts`). Depends on `api`.
- `packages/ui` — Radix + Tailwind primitives and Storybook. Depends on no workspace package.
- `packages/features` — every screen and route (TanStack Router + Query). Depends on `api`, `platform`, `ui`.
- `apps/web` — Vite site served as static assets by a Cloudflare Worker (`wrangler.jsonc`, `worker/index.ts`).
- `apps/desktop` — Electron shell: same screens plus this computer's node controls.

Keep those dependency directions; don't add new edges.

## Commands

```bash
pnpm lint && pnpm typecheck && pnpm test         # vitest + jsdom + Testing Library + axe
pnpm storybook                                   # packages/ui, port 6006; CI runs build-storybook
(cd apps/web && pnpm dev | pnpm build | pnpm test:sizes)   # test:sizes needs `pnpm exec playwright install chromium`
(cd apps/web && pnpm deploy:staging)
(cd apps/desktop && pnpm start)                  # build + electron .
env -u ELECTRON_RUN_AS_NODE node_modules/electron/dist/electron .   # dev run from apps/desktop (VS Code sets that var)
(cd apps/desktop && pnpm package)                # first: cd node && cargo build --release -p tidani-node-agent; AGENT_EXE=tidani-node-agent[.exe]
E2E_API=http://127.0.0.1:28787 pnpm --filter @tidani/api test:e2e   # needs the e2e stack up (E2E_KEEP=1)
```

CI never builds or packages the desktop app.

## Rules

- ESLint bans the globals `fetch`, `WebSocket`, `XMLHttpRequest` and `EventSource` everywhere except `packages/api/**`. The only exemption is `apps/desktop/electron/agent.ts` (talks to the local agent on 127.0.0.1). Call the cloud through `@tidani/api`, never inline in components.
- No `style` JSX attribute and no raw colours. ESLint catches a string that is exactly a hex colour, `[#…]` classes, and `rgb(`/`rgba(`/`hsl(`/`hsla(`/`oklch(`; hex buried in a longer string isn't caught, but is still banned. Use brand token classes (`bg-accent`, `text-muted`); see the brand rules.
- TypeScript is strict plus `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes`, `verbatimModuleSyntax`, `noPropertyAccessFromIndexSignature`; ESLint `strictTypeChecked`, jsx-a11y, react-hooks.
- Compare clearance levels only through `packages/api/src/clearance.ts`, never as strings.
- Web matches desktop. The only difference is `platform.node` (`NodeControls` on desktop, `null` on web); screens must not render node controls when it is `null`.
- Every screen is in the `SCREENS` list of `apps/web/e2e/sizes.spec.ts`. That test checks 360/640/768/1024/1440/1920 px plus 200% zoom, no horizontal scroll, ≥44 px tap targets, nav not covering the page, no axe violations. Add a new screen there.
- `orchestrator_id` / `orchestrator_name` are live API field names — don't rename them.

## Electron security (`apps/desktop/electron/`)

- `sandbox: true`, `contextIsolation: true`, `nodeIntegration: false`.
- The renderer loads from `app://tidani` under the strict CSP in `protocol.ts`.
- `preload.ts` exposes only `window.tidani` (`DesktopBridge`), built from checked IPC calls in `ipc.ts`. Never hand Electron or Node APIs to the renderer.
- The refresh token is encrypted with `safeStorage`. On Linux without a keychain nothing is kept. Only the main process refreshes (a refresh token works once).
- Links open in the system browser, https only.
- Never run with `--no-sandbox`. On Linux `chrome-sandbox` must be root-owned, mode 4755.
- The node agent is copied to `~/.swarm/bin` and keeps running after the window closes.

## Environment

- Build time: `VITE_API_URL` (default `https://api-staging.example.com`), `VITE_ALLOWED_LINK_HOSTS`.
- Desktop runtime: `TIDANI_API_URL` overrides the cloud URL (default staging).
- The client has no Sentry.
