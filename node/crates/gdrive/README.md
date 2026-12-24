# gdrive

Google Drive (Path A, OAuth My Drive) for the Rust node: a port of the Python aligner's
`connectors/google_drive/sync.py` and `sources/gdrive_registry.py`. Linux first; see "Not
done" for macOS and Windows.

## The flow

```text
 desktop app ──(person's sign-in)──▶ cloud  /connectors/gdrive/oauth/link|start|callback
                                     │  Google consent (PKCE, drive.readonly, offline)
                                     │  refresh token sealed in the person's AccountDO
 desktop app ── POST /oauth/add {file_ids} ─▶ cloud: files registered in the person's UserDO
 desktop app ── POST /gdrive/sync ─▶ node (127.0.0.1, admin token): "sync_started"

 node (planner thread, gdrive-sync)                         cloud                Google
   every 10 min, at start, on /gdrive/sync
   GET /connectors/gdrive/oauth/synced ──(fresh node API token)──▶ UserDO list
     ◀── [{id, name, mimeType}]
   per new / due / renamed / retagged file, as a governor job (≤ 2 at once):
   GET /connectors/gdrive/oauth/files/{id}/export ──(fresh token)──▶ refresh ──▶ files.export
     ◀── streamed bytes (Docs, Slides: text/plain; Sheets: text/csv; other: as stored)
   stage at <home>/.gdrive_cache/<id>/<name><ext> (0700 / 0600)
   → aligner pipeline (admission, isolated converters, tabular, rules, ledger), transient
   → staged file deleted; the index keeps the text, the tabular store the rows
```

What the node does with the list, pass by pass (`sync.rs`):

| Listed file | What happens | Ledger |
|---|---|---|
| new | exported and indexed | `indexed`, or the pipeline's `skipped`/`failed` |
| Google Doc / Slides / Sheet | exported by the cloud as `.txt` / `.txt` / `.csv` (the Python cache's extensions) | as above; Sheets also become tables |
| other Google type (folder, form, drawing, shortcut, ...) | not exported | `skipped: unsupported_google_type` |
| binary with no usable extension or known MIME type | not exported | `skipped: unknown_type` |
| above the admission cap of its class | download stopped at the cap, staged bytes deleted | `skipped: too_large` |
| indexed, last checked over 6 h ago, or any on `POST /gdrive/sync` | exported again; same SHA-256: nothing else | unchanged |
| content changed | indexed again (unchanged chunks keep their vectors) | `indexed` |
| renamed (name or type in the list changed) | new path indexed first, then the old one removed | new path `indexed`, old row gone |
| moved between folders | nothing (the list has no folders) | unchanged |
| `trashed: true` in the list, or no longer listed | everything indexed for it removed | row gone |
| list comes back empty (Drive unlinked: the cloud drops the files) | everything removed | no rows under the Drive root |
| export refused (`502 Drive export failed`: permission, deleted, Google's limits) | that file backs off; never indexed → | `failed: drive: export_failed (will retry)` |
| ... of an indexed file, 3 times in a row while other files export | its index removed | `failed: drive: access_lost` |
| 429 / 503 / 504 / network / `502 Failed to refresh Google token` | the whole pass backs off (full jitter, `Retry-After` as a floor, 30 s to 1 h) | unchanged |
| `401 reauth_required` (Google refused the refresh token) | pass stops, index kept | never-indexed files `failed: drive: reauth_required` |
| `404` not linked / `403` node refused | pass stops, index kept | unchanged |

Progress is resumable: the state (`<home>/gdrive.state`) is written after every file, so a
restart exports only what was not finished. At start the state is checked against the ledger:
rows the state does not hold are removed, files the index lost are exported again, and leftover
staged files (a crash) are deleted.

Clearance: a Drive file's level comes from the classification rules on its path,
`<home>/.gdrive_cache/<id>/<name><ext>` (the Python cache's layout, so rules written for the
Python node still match), with two differences from local files, both fail-closed: a Drive file
no rule covers takes the most restrictive level (`aligner::levels::DRIVE_UNCLASSIFIED_LEVEL`,
`ZZ`), even after the node has synced (a local file then takes `A`); and only rules at or below
`.gdrive_cache/` (or a file rule, or a link) cover it, so a folder rule above the cache (the
home directory, say) does not open it. A rule change re-exports the files whose level changed (the text
is not kept outside the index). Reads are verified as for local files: the stored text must
hash to the indexed chunk, and a Drive file that is no longer present (`DriveStats`) is never
served.

## Where every secret lives

| Secret | Where | Who uses it |
|---|---|---|
| Google OAuth client id and secret | cloud Worker secrets (`GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`) | cloud only |
| The person's Google refresh token | cloud, sealed in their AccountDO (their DEK) | cloud only, per request |
| Google access tokens | cloud, in memory for one request (refreshed every call) | cloud only |
| The node's device key (Ed25519 seed) | as for the relay: the agent's stdin handoff (`secrets::handoff`) | node: signs one API token per Drive request |
| Node API tokens | in memory for one request (60 s, single use) | node → cloud `Authorization` header |
| Drive file names, ids, hashes | `<home>/gdrive.state`, 0600, AES-256-GCM under the storage key's `gdrive/state/aead` derivation | node |
| Drive file content | converted text in `index.db`, rows in the tabular store; the staged copy only for its job | node |

The node never sees a Google credential: there is nothing to refresh, revoke or leak on the
device. Unlinking happens in the app (`DELETE /connectors/gdrive/oauth/{token_id}`): the cloud
revokes the grant at Google and drops the registered files, and the node's next list is empty,
which removes every Drive row, table, stat and staged file.

Tokens are never logged: errors are kinds (`ApiError::kind`), never `reqwest` errors (they
carry URLs), and no header, body, file name or content reaches the log (`Log` gets Drive file
ids, counts and kinds). The token is in no command line or environment (it is made in memory
per request). Tests plant markers in names and content and check every log line.

## Cache

**No Drive file is kept on disk.** The Python node kept every export forever in
`.gdrive_cache` (plaintext, the user's umask). Here a file is staged only while its job runs and
deleted (drop guard) whatever the outcome; the index stores the text (`store_text`, also for
plain text, whose local twins are read from disk at query time) and the tabular store the rows
(`Store::ingest_copied`, never re-read from the file). Reasons:

- the converters, the tabular store and the pipeline take a path, so a staged file is needed;
  a persistent encrypted cache would need every reader to decrypt, for no gain: the index
  already holds the text the reads verify against;
- at rest the content is then only in the stores the node encrypts (SQLCipher index,
  DuckDB encryption), with no new key use for Drive content;
- a re-export is needed only for a content check (every 6 h, or on demand) or a level change.

The cost: a staged plaintext file exists, owner-only (0700 directory, 0600 file created so
from the first byte), for the length of one job; a rule change costs a download.

The state file holds names: it is always sealed. `serve` passes `Aead::for_storage(&storage_key)`:
AES-256-GCM (random nonce, AAD `gdrive/state`) under the key the node's storage key derives for
`secrets::purpose::GDRIVE_STATE` (`gdrive/state/aead`). There is no plaintext cipher; a state
that does not open (another key, an unsealed file) is read as empty and sealed over at start.

## What leaves the device

Two requests, both to the cloud named by `SWARM_SERVER_URL`, both bodiless, no query:
`GET /connectors/gdrive/oauth/synced` and `GET /connectors/gdrive/oauth/files/{id}/export`
(the id is one the cloud listed). Each carries one fresh node API token. Content only comes in.
They are `gdrive_synced` and `gdrive_export` in [`node/egress-manifest.json`](../../egress-manifest.json),
proved by `tests/egress_manifest.rs` (the calls made are the entries, both ways; no Google host
in this crate's source; the state file on disk is sealed). The node never calls Google: no
OAuth token endpoint, no Drive API host.

## Local API (aligner)

| Route | Shape |
|---|---|
| `POST /gdrive/sync` | 202 `{"status":"sync_started"}` (a pass, every indexed file re-checked), or `{"status":"not_configured"}` without a server URL and device key; the app maps these to "started" / "not_connected" |
| `GET /gdrive/status` | new: `{configured, state, files, indexed, skipped, failed, pending, last_pass_unix, next_pass_unix, last_error}` |
| `POST /reindex?full=true` | also re-exports and re-indexes every Drive file |

## Not done

- **Changes feed.** The node polls the list as Python did, plus a content check every 6 h. The
  Drive changes API (`changes.list` with a stored page token) needs Google credentials, which
  only the cloud has: it needs a cloud endpoint (for example `GET /oauth/changes?page_token=`)
  that this port did not add. Until then edits are seen within 6 h or on "sync now", and a
  check costs a full download.
- **Trash, renames and modification times are not visible**: the cloud's list has names fixed
  at registration and no `trashed` or `modifiedTime`. The node honours `trashed` and
  `modifiedTime` if the cloud starts sending them; a trashed file still exports (the owner can
  read it) and so stays indexed until unregistered.
- **The cloud collapses Google's errors into `502 Drive export failed`**, so permission loss,
  deletion and Google's per-user rate limits look alike; the node treats them as one file's
  failure and removes an indexed file only after 3 failures while others export. Google 403/429
  rate-limit responses are never seen by the node; only the edge's 429 carries `Retry-After`.
- **Export formats are the cloud's**: Docs and Slides as plain text (no headings, tables or
  speaker notes), Sheets as CSV (Google exports only the first sheet).
- macOS and Windows: untested (owner-only modes are Unix; on Windows the staged file inherits
  the home directory's ACL).
- Shared drives and Path B (the email flow) are not part of the cloud's node routes.
