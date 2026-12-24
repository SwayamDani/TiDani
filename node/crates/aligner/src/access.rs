//! The local access log (RFC 0002 §10): every retrieval, served or refused, one record per
//! line, appended to `~/.swarm/aligner/access.log` (owner-only). Never sent anywhere.
//! Holds no query text, no result text and no paths: request and grant ids, level, mode,
//! verticals, counts and the outcome.
//!
//! Each line is encrypted at rest: `v1.<base64url(nonce || ciphertext || tag)>`, ChaCha20-
//! Poly1305 under the key the node's storage key derives for [`secrets::purpose::ACCESS_LOG`],
//! a random 96-bit nonce per record, and the fixed associated data [`AAD`]. The file shows
//! nothing but its line count and sizes. `aligner access-log` decrypts it for the owner.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use relay::retrieval::{AccessLog, AccessOutcome, AccessRecord};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use secrets::StoreKey;
use serde_json::{json, Value};

/// The associated data of every record.
pub const AAD: &[u8] = b"tidani access.log v1";

/// The version prefix of a line.
const PREFIX: &str = "v1.";

/// An append-only access log file.
pub struct FileAccessLog {
    path: PathBuf,
    key: LessSafeKey,
    rng: SystemRandom,
    file: Mutex<Option<File>>,
}

impl std::fmt::Debug for FileAccessLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileAccessLog").field("path", &self.path).finish()
    }
}

fn aead_key(master: &StoreKey) -> Result<LessSafeKey, String> {
    let derived = master.derive(secrets::purpose::ACCESS_LOG);
    UnboundKey::new(&CHACHA20_POLY1305, derived.expose())
        .map(LessSafeKey::new)
        .map_err(|_| "access log key".to_string())
}

/// `plain` as an encrypted line (without the newline), with `nonce` as given.
fn seal(key: &LessSafeKey, nonce: [u8; NONCE_LEN], plain: &[u8]) -> Result<String, String> {
    let mut buf = plain.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(AAD), &mut buf)
        .map_err(|_| "seal".to_string())?;
    let mut raw = Vec::with_capacity(NONCE_LEN + buf.len());
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&buf);
    Ok(format!("{PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)))
}

fn open_line(key: &LessSafeKey, line: &str) -> Result<Vec<u8>, String> {
    let body = line.strip_prefix(PREFIX).ok_or("not a v1 record")?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body.trim()).map_err(|_| "not base64url")?;
    if raw.len() < NONCE_LEN + CHACHA20_POLY1305.tag_len() {
        return Err("record too short".into());
    }
    let (nonce, rest) = raw.split_at(NONCE_LEN);
    let mut n = [0u8; NONCE_LEN];
    n.copy_from_slice(nonce);
    let mut buf = rest.to_vec();
    let plain = key
        .open_in_place(Nonce::assume_unique_for_key(n), Aad::from(AAD), &mut buf)
        .map_err(|_| "does not authenticate (tampered, or another key)")?;
    Ok(plain.to_vec())
}

impl FileAccessLog {
    /// Opens (creating, owner-only) the log at `path`. `master` is the node's storage key;
    /// the log's own key is derived from it.
    pub fn open(path: &Path, master: &StoreKey) -> std::io::Result<FileAccessLog> {
        let key = aead_key(master).map_err(std::io::Error::other)?;
        let file = secrets::perms::open_private(path, OpenOptions::new().create(true).append(true))?;
        Ok(FileAccessLog { path: path.to_path_buf(), key, rng: SystemRandom::new(), file: Mutex::new(Some(file)) })
    }

    /// Where it is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn encrypted_line(&self, r: &AccessRecord) -> Result<String, String> {
        let mut nonce = [0u8; NONCE_LEN];
        self.rng.fill(&mut nonce).map_err(|_| "no randomness".to_string())?;
        seal(&self.key, nonce, line(r).as_bytes())
    }
}

/// One record as its plaintext JSON line.
pub fn line(r: &AccessRecord) -> String {
    let outcome = match r.outcome {
        AccessOutcome::Served => json!("served"),
        AccessOutcome::Refused(reason) => json!({ "refused": reason }),
    };
    json!({
        "at": r.at_unix,
        "request_id": r.request_id,
        "grant_id": r.grant_id,
        "level": r.level.map(|l| l.level()),
        "mode": r.mode,
        "verticals": r.verticals,
        "results": r.result_count,
        "sources": r.source_count,
        "outcome": outcome,
    })
    .to_string()
}

impl AccessLog for FileAccessLog {
    fn record(&self, record: &AccessRecord) {
        // A record that cannot be encrypted is not written in the clear.
        let Ok(text) = self.encrypted_line(record) else { return };
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = guard.as_mut() {
            // A failed write is not retried: the retrieval has already been answered.
            let _ = writeln!(f, "{text}");
        }
    }
}

/// Every record of the log at `path`, decrypted, in file order: the JSON of the record, or why
/// that line is not readable (a line that fails to authenticate is an error entry; the rest
/// are still read). A missing file is an empty log.
pub fn read(path: &Path, master: &StoreKey) -> Vec<Result<Value, String>> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let key = match aead_key(master) {
        Ok(k) => k,
        Err(e) => return vec![Err(e)],
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(i, l)| {
            open_line(&key, l.trim())
                .and_then(|p| serde_json::from_slice::<Value>(&p).map_err(|e| e.to_string()))
                .map_err(|e| format!("line {}: {e}", i + 1))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay::clearance::Clearance;
    use relay::frames::{Mode, Vertical};

    fn record(id: &str) -> AccessRecord {
        AccessRecord {
            at_unix: 1_700_000_000.5,
            request_id: id.into(),
            grant_id: Some("grant-zq81".into()),
            level: Clearance::parse("C").ok(),
            mode: Some(Mode::Search),
            verticals: vec![Vertical::Text, Vertical::Tabular],
            result_count: 3,
            source_count: 0,
            outcome: AccessOutcome::Served,
        }
    }

    fn key(n: u8) -> StoreKey {
        StoreKey::from_bytes([n; 32])
    }

    #[test]
    fn the_file_shows_no_field_names_and_no_ids() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("access.log");
        let log = FileAccessLog::open(&p, &key(1)).unwrap();
        log.record(&record("req-marker-0001"));
        log.record(&record("req-marker-0002"));
        let raw = std::fs::read_to_string(&p).unwrap();
        assert_eq!(raw.lines().count(), 2);
        for needle in
            ["request_id", "grant_id", "verticals", "served", "req-marker", "grant-zq81", "tabular", "results"]
        {
            assert!(!raw.contains(needle), "{needle} in the file");
        }
        assert!(raw.lines().all(|l| l.starts_with("v1.")));
        assert!(secrets::perms::is_private(&p).unwrap());
    }

    #[test]
    fn records_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("access.log");
        let log = FileAccessLog::open(&p, &key(1)).unwrap();
        log.record(&record("req-1"));
        log.record(&record("req-2"));
        drop(log);
        // Reopening appends.
        FileAccessLog::open(&p, &key(1)).unwrap().record(&record("req-3"));
        let got = read(&p, &key(1));
        assert_eq!(got.len(), 3);
        let first = got[0].as_ref().unwrap();
        assert_eq!(first["request_id"], "req-1");
        assert_eq!(first["grant_id"], "grant-zq81");
        assert_eq!(first["results"], 3);
        assert_eq!(first["outcome"], "served");
        assert_eq!(got[2].as_ref().unwrap()["request_id"], "req-3");
        // The same record twice does not give the same line (a fresh nonce each).
        let raw = std::fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert_ne!(lines[0], lines[1]);
    }

    #[test]
    fn a_tampered_line_fails_and_the_others_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("access.log");
        let log = FileAccessLog::open(&p, &key(1)).unwrap();
        for i in 0..3 {
            log.record(&record(&format!("req-{i}")));
        }
        let raw = std::fs::read_to_string(&p).unwrap();
        let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
        // Flip one character in the middle of the second record.
        let mid = lines[1].len() / 2;
        let c = lines[1].as_bytes()[mid];
        let swapped = if c == b'A' { 'B' } else { 'A' };
        lines[1].replace_range(mid..=mid, &swapped.to_string());
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        let got = read(&p, &key(1));
        assert!(got[0].is_ok() && got[2].is_ok());
        let err = got[1].as_ref().unwrap_err();
        assert!(err.contains("line 2") && err.contains("authenticate"), "{err}");
    }

    #[test]
    fn a_record_moved_between_logs_with_other_aad_or_the_wrong_key_fails() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("access.log");
        FileAccessLog::open(&p, &key(1)).unwrap().record(&record("req-1"));
        let wrong = read(&p, &key(2));
        assert!(wrong[0].is_err(), "another key reads nothing");
        // The right key but other associated data does not open it either.
        let k = aead_key(&key(1)).unwrap();
        let line = std::fs::read_to_string(&p).unwrap();
        let body = line.trim().strip_prefix("v1.").unwrap();
        let mut raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).unwrap();
        let (nonce, rest) = raw.split_at_mut(NONCE_LEN);
        let mut n = [0u8; NONCE_LEN];
        n.copy_from_slice(nonce);
        assert!(k.open_in_place(Nonce::assume_unique_for_key(n), Aad::from(b"other"), rest).is_err());
    }
}
