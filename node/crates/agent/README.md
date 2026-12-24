# TiDani node agent

Runs this computer's aligner whether or not the TiDani app is open, and answers the app's main
process on `127.0.0.1`. It replaces the aligner supervisor in `app/src-tauri` and reads the same
`~/.swarm/app-config.json` and keychain entries, so a computer the old app registered carries on.

It never holds the person's sign-in. The app registers the computer: it asks the agent for the
device public key, calls `POST /aligner/register`, and hands the answer back (`PUT /identity`).

```
tidani-node-agent serve       run; exits at once if one is already running
tidani-node-agent install     start at login (systemd user unit, LaunchAgent, Run key)
tidani-node-agent uninstall
tidani-node-agent install --system      Linux server: a systemd system unit (see Headless)
tidani-node-agent enroll --server-url <https url> --key <key> --name <name>
tidani-node-agent sources add <path> | remove <path> | list
tidani-node-agent status
```

`--headless` (or `TIDANI_HEADLESS=1`) on any command keeps secrets in a file instead of the OS keychain.

## Reaching it

`serve` writes `~/.swarm/agent/agent.json` (`port`, `token`, `pid`, `version`), readable by this
user only, and removes it on the way out. Every call sends `Authorization: Bearer <token>` and
`Host: 127.0.0.1:<port>`; one with an `Origin` header is refused, so no web page can be the caller.

| Call | What it does |
|---|---|
| `GET /status` | `state`: `not_set_up`, `stopped`, `starting`, `sharing` (`phase`, `problem`), `revoked`, `failed` (`message`); and `name`, `sharing`, `keep_sharing`, `start_with_app`, `server_url`, `aligner_path` and `aligner_built` (RFC 3339 UTC; both null if no aligner is found) |
| `GET /identity` | `device_public_key` (made on first use), `name`, and `hostname` to suggest one |
| `PUT /identity` | `{registration, server_url}`: what `/aligner/register` answered |
| `POST /start`, `POST /stop` | share, or stop; remembered across restarts |
| `POST /pause` | stop for now, and share again on the next start (the app closing with "Keep sharing" off) |
| `GET`, `POST`, `DELETE /sources` | what's shared; `{path}`; overlapping paths are refused |
| `GET /settings` | `{keep_sharing, start_with_app}` |
| `PUT /settings` | `{keep_sharing?, start_with_app?}`, either or both; 204 |
| `POST /app-opened` | the app tells the agent it opened. If `start_with_app`, the computer is set up and the aligner isn't running, it starts: `{started: bool}`. An explicit Stop holds until the next app open |
| `GET /autostart` | `{enabled}`: the systemd user unit, LaunchAgent or Run key exists |
| `POST /autostart` | `{enabled}` installs or removes it (idempotent); answers `{enabled}` |
| `/aligner/…` | the aligner's management routes (reindex, `.swarmignore`, file tree, Drive sync), with its admin token |
| `POST /quit` | stop the aligner and exit |

`revoked` means the server refused this computer: `/aligner/verify` said so, or the aligner exited
with 77. The app registers it again with the signed-in account and starts it; if that is refused
too, the person signs in again or asks an admin. A crash is restarted three times, then `failed`.

Which aligner runs: the newer, by modified time, of `~/.swarm/bin/aligner` and the one beside the
agent (placeholders under 1 MiB don't count). The
choice is logged at start and shown in `/status`, so a stale binary is visible. The aligner is
started with `ALIGNER_LOG_LEVEL=INFO` unless that is already set.

**Secrets.** Before starting a binary the agent asks it `aligner secrets-protocol`. The Rust node
answers `tidani-secrets/1`; it is started with `--secrets-stdin` and gets one line on its stdin
with the at-rest storage key and the device key (`node/crates/secrets`, `handoff`), never in its
arguments or environment. The storage key comes from the OS keystore (account
`aligner_storage_key`), made on first use; with `--headless` / `TIDANI_HEADLESS=1` from
`~/.swarm/agent/secrets/` instead. With no keystore and no headless choice the aligner is not
started, and `/status` says why (the node's README, "At rest"). An aligner that does not answer
(the Python one) is started the old way, with `SWARM_DEVICE_KEY` in its environment and no storage
key. The answer is remembered per binary (path and modified time).

`keep_sharing` is whether sharing carries on after the app closes; `start_with_app` is whether
opening the app starts it. Starting at login or boot is `/autostart`. The unit points at the
installed agent (`~/.swarm/bin/tidani-node-agent`) when there is one. Started by the unit with no
app, the agent resumes sharing if it was sharing, `keep_sharing` is on and the computer is set up.

The aligner's output goes to `~/.swarm/logs/aligner.log` (directory 0700, file 0600: it holds
local-only log fields such as paths). It never outlives the agent: on Linux the
kernel ends it when the agent dies, on Windows a job object does.

## Headless (a server, no desktop app)

```bash
tidani-node-agent enroll --server-url https://api.example.com --key <enrollment key> --name my-server
tidani-node-agent sources add /srv/documents
tidani-node-agent install --system     # prints (or writes) the unit and the commands to enable it
sudo systemctl daemon-reload && sudo systemctl enable --now tidani-node-agent
tidani-node-agent status
```

`enroll` makes the device key, calls `POST /aligner/enroll` and stores the answer as the app
would; the server's reason is printed if it refuses (plan limit, key used or expired). It turns
`sharing` and `keep_sharing` on. With no keychain (or `--headless`) the device key is kept in
`~/.swarm/agent/secrets/` (directory 0700, files 0600), and the choice is saved as `secret_store`
in `app-config.json`. `sources` goes through the running agent when there is one (the aligner
updates live), otherwise edits the config; overlapping paths are refused as in the API.

`install --system` (Linux only) writes `/etc/systemd/system/tidani-node-agent.service`, running
as the current user from boot (`Restart=on-failure`, `WantedBy=multi-user.target`). It never runs
sudo: if it can't write the file it prints the unit and the commands. The alternative is the
user unit (`tidani-node-agent install`) with `sudo loginctl enable-linger <user>`, which starts
it at boot without a login.

`SWARM_AGENT_HOME` moves `~/.swarm`, `SWARM_KEYCHAIN_SERVICE` the keychain service and
`SWARM_AGENT_PORT` the port, for tests.

```bash
cargo test && cargo clippy --all-targets -- -D warnings
```
