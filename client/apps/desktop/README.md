# TiDani desktop

The same screens as the website (`packages/features`), in an Electron window, plus this computer's
sharing. Three parts:

- **Renderer** (`src/`): `@tidani/features` over `desktopPlatform` (`@tidani/platform/desktop`).
  Built by Vite, served by the main process at `app://tidani` under a strict CSP
  (`electron/protocol.ts`). Sandboxed, no Node, no tokens.
- **Main** (`electron/`): holds the sign-in (refresh token encrypted with `safeStorage`; on Linux
  without a keychain nothing is kept), refreshes it (one process only: a refresh token works once),
  runs the node agent, and answers the page through checked IPC calls (`ipc.ts`, `preload.ts`).
  Links open in the system browser, https only.
- **Node agent** (`../../../node/crates/agent`): a Rust program that runs the aligner and keeps running
  after the window closes. Main copies the bundled one to `~/.swarm/bin`, starts it, and registers it
  to start at login (installed builds only).

## Running it

```bash
cd client/apps/desktop
pnpm build                                    # renderer (dist/) and main (dist-electron/)
(cd ../../../node && cargo build -p tidani-node-agent)       # the agent a dev build runs
env -u ELECTRON_RUN_AS_NODE node_modules/electron/dist/electron .
```

`TIDANI_API_URL` points it at another cloud (the local e2e stack is `http://127.0.0.1:28787`; the
build's default is staging). VS Code's terminal sets `ELECTRON_RUN_AS_NODE`, which turns Electron
into plain Node: unset it as above.

**Linux sandbox.** Electron refuses to start unless its sandbox helper is root-owned and setuid.
Once per Electron version, in a dev checkout:

```bash
sudo chown root:root client/node_modules/.pnpm/electron@*/node_modules/electron/dist/chrome-sandbox
sudo chmod 4755 client/node_modules/.pnpm/electron@*/node_modules/electron/dist/chrome-sandbox
```

Never run it with `--no-sandbox`. (Playwright adds that flag itself, so automated runs have no
process sandbox: they test behaviour, not the sandbox.)

## Packaging

`cargo build --release -p tidani-node-agent` in `node/`, then `AGENT_EXE=tidani-node-agent pnpm package` (use
`AGENT_EXE=tidani-node-agent.exe` on Windows). Installers land in `release/`. Signing, the update
feed and the installer scripts come with Phase 9.

Settings the build reads: `VITE_API_URL`, `VITE_ALLOWED_LINK_HOSTS` (as for the website).
