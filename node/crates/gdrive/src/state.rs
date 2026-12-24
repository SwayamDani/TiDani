//! The sync's persisted state (`gdrive.state`): what is known about every listed file, sealed by
//! a [`StateCipher`] and written atomically, owner-only.
//!
//! The file holds Drive file ids, names and content hashes, so it is always sealed: [`Aead`] under
//! the key the node's storage key derives for [`secrets::purpose::GDRIVE_STATE`]. There is no
//! plaintext form. A state that cannot be read (wrong key, corrupt, an unsealed file from before)
//! is treated as empty by the sync, which seals a fresh one over it at once: everything is
//! exported again and the ledger check removes what the state does not know.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::Stat;

const MAGIC: &[u8] = b"SWGD\x01";
const AAD: &[u8] = b"gdrive/state";
const VERSION: u32 = 1;

/// Why the state could not be sealed, opened, read or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateError {
    /// Wrong key, or the file was changed.
    Crypto,
    /// Not a state file (bad header, bad JSON, unknown version).
    Format,
    /// The file system refused.
    Io,
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StateError::Crypto => "state: cannot be opened",
            StateError::Format => "state: not a state file",
            StateError::Io => "state: file system error",
        })
    }
}

impl std::error::Error for StateError {}

/// Seals and opens the state file's bytes.
pub trait StateCipher: Send + Sync {
    /// The bytes to store for `plain`.
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, StateError>;
    /// The plain bytes of what [`seal`](Self::seal) produced.
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, StateError>;
}

/// AES-256-GCM: `b"SWGD\x01" || nonce(12) || ciphertext || tag`, AAD `b"gdrive/state"`, a fresh
/// random nonce per seal.
pub struct Aead {
    key: LessSafeKey,
}

impl std::fmt::Debug for Aead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Aead")
    }
}

impl Aead {
    /// The node's state cipher: the key `storage` derives for [`secrets::purpose::GDRIVE_STATE`].
    pub fn for_storage(storage: &secrets::StoreKey) -> Aead {
        Aead::new(*storage.derive(secrets::purpose::GDRIVE_STATE).expose())
    }

    /// A cipher for the 32-byte key.
    pub fn new(key: [u8; 32]) -> Aead {
        // A 32-byte key is always valid for AES-256; the fallback is unreachable.
        let unbound = UnboundKey::new(&AES_256_GCM, &key).unwrap_or_else(|_| {
            UnboundKey::new(&AES_256_GCM, &[0u8; 32]).unwrap_or_else(|_| unreachable!("AES-256 takes 32 bytes"))
        });
        Aead { key: LessSafeKey::new(unbound) }
    }
}

impl StateCipher for Aead {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, StateError> {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| StateError::Crypto)?;
        let mut buffer = plain.to_vec();
        self.key
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(AAD), &mut buffer)
            .map_err(|_| StateError::Crypto)?;
        let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + buffer.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&buffer);
        Ok(out)
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, StateError> {
        let rest = sealed.strip_prefix(MAGIC).ok_or(StateError::Format)?;
        if rest.len() < NONCE_LEN + AES_256_GCM.tag_len() {
            return Err(StateError::Format);
        }
        let (nonce, body) = rest.split_at(NONCE_LEN);
        let mut nonce_bytes = [0u8; NONCE_LEN];
        nonce_bytes.copy_from_slice(nonce);
        let mut buffer = body.to_vec();
        let plain = self
            .key
            .open_in_place(Nonce::assume_unique_for_key(nonce_bytes), Aad::from(AAD), &mut buffer)
            .map_err(|_| StateError::Crypto)?;
        Ok(plain.to_vec())
    }
}

/// Where the owner's link stands, as the last calls showed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    /// Working (or not yet known).
    #[default]
    Ok,
    /// Google refused the refresh token: the owner must sign in again.
    ReauthRequired,
    /// No Google Drive connection.
    NotLinked,
    /// The cloud refused this node.
    Refused,
}

/// Where a file stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    /// Listed, not yet processed.
    #[default]
    Pending,
    /// In the index.
    Indexed,
    /// Not indexed on purpose (the ledger has the reason).
    Skipped,
    /// Tried and failed (the ledger has the reason).
    Failed,
}

/// Everything known about one listed file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// The name as last listed.
    pub name: Option<String>,
    /// The MIME type as last listed.
    pub mime: Option<String>,
    /// The relative path it is (to be) indexed under.
    pub rel: String,
    /// Where it stands.
    pub status: EntryStatus,
    /// The ledger reason for `Skipped` and `Failed`.
    pub reason: String,
    /// SHA-256 (hex) of the last exported content, when indexed.
    pub hash: String,
    /// The ledger's stat of the indexed file.
    pub stat: Option<Stat>,
    /// When the content was last verified against the cloud (Unix seconds).
    pub last_checked_unix: f64,
    /// Consecutive export failures of this file.
    pub failures: u32,
    /// Not retried before this (Unix seconds).
    pub next_attempt_unix: f64,
    /// When the current run of failures began.
    pub first_failure_unix: Option<f64>,
    /// `modifiedTime` as last listed.
    pub modified_time: Option<String>,
}

/// The whole persisted state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Persisted {
    /// Format version (1).
    pub version: u32,
    /// Drive file id → entry.
    pub entries: BTreeMap<String, Entry>,
    /// The link's state.
    pub link_state: LinkState,
}

impl Default for Persisted {
    fn default() -> Self {
        Persisted { version: VERSION, entries: BTreeMap::new(), link_state: LinkState::Ok }
    }
}

/// Reads the state at `path`: `Ok(None)` when there is no file, an error when it cannot be read.
pub fn load(path: &Path, cipher: &dyn StateCipher) -> Result<Option<Persisted>, StateError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(StateError::Io),
    };
    let plain = cipher.open(&bytes)?;
    let state: Persisted = serde_json::from_slice(&plain).map_err(|_| StateError::Format)?;
    if state.version != VERSION {
        return Err(StateError::Format);
    }
    Ok(Some(state))
}

/// Writes `state` to `path`: sealed, to an owner-only temporary file in the same directory, then
/// renamed over the old one. Missing directories are created owner-only.
pub fn save(path: &Path, cipher: &dyn StateCipher, state: &Persisted) -> Result<(), StateError> {
    let plain = serde_json::to_vec(state).map_err(|_| StateError::Format)?;
    let sealed = cipher.seal(&plain)?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_private_dir_all(dir).map_err(|_| StateError::Io)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let written = (|| {
        let mut file = private_file(&tmp)?;
        file.write_all(&sealed)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(StateError::Io);
    }
    Ok(())
}

/// Creates `dir` and any missing parents, each owner-only (0700 on Unix).
pub(crate) fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Creates (or truncates) a file that is owner-only from the first byte (0600 on Unix).
pub(crate) fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    fn sample() -> Persisted {
        let mut p = Persisted::default();
        p.entries.insert(
            "abc".into(),
            Entry {
                name: Some("Secret name".into()),
                rel: "abc/Secret name.txt".into(),
                status: EntryStatus::Indexed,
                hash: "00ff".into(),
                stat: Some(Stat { size: 3, mtime_ns: 9 }),
                ..Entry::default()
            },
        );
        p.link_state = LinkState::ReauthRequired;
        p
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let cipher = Aead::new([7; 32]);
        let path = dir.path().join("sub/gdrive.state");
        assert_eq!(load(&path, &cipher), Ok(None));
        save(&path, &cipher, &sample()).unwrap();
        assert_eq!(load(&path, &cipher).unwrap(), Some(sample()));
    }

    #[test]
    fn the_storage_key_derives_the_state_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gdrive.state");
        let storage = secrets::StoreKey::from_bytes([3; 32]);
        save(&path, &Aead::for_storage(&storage), &sample()).unwrap();
        // The derived key, not the storage key itself, and the same one each time.
        assert_eq!(load(&path, &Aead::for_storage(&secrets::StoreKey::from_bytes([3; 32]))).unwrap(), Some(sample()));
        assert_eq!(load(&path, &Aead::new([3; 32])), Err(StateError::Crypto));
        let derived = storage.derive("gdrive/state/aead");
        assert_eq!(load(&path, &Aead::new(*derived.expose())).unwrap(), Some(sample()));
        assert_eq!(load(&path, &Aead::for_storage(&secrets::StoreKey::from_bytes([4; 32]))), Err(StateError::Crypto));
    }

    #[test]
    fn sealed_state_hides_names_and_wrong_key_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gdrive.state");
        save(&path, &Aead::new([1; 32]), &sample()).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.starts_with(b"SWGD\x01"));
        assert!(!raw.windows(11).any(|w| w == b"Secret name"));
        assert_eq!(load(&path, &Aead::new([2; 32])), Err(StateError::Crypto));
    }

    #[test]
    fn tampering_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gdrive.state");
        let cipher = Aead::new([1; 32]);
        save(&path, &cipher, &sample()).unwrap();
        let good = std::fs::read(&path).unwrap();
        for index in [0, 5, 12, 17, good.len() / 2, good.len() - 1] {
            let mut bad = good.clone();
            bad[index] ^= 1;
            std::fs::write(&path, &bad).unwrap();
            assert!(load(&path, &cipher).is_err(), "byte {index}");
        }
        std::fs::write(&path, &good[..10]).unwrap();
        assert!(load(&path, &cipher).is_err());
        // Two seals of the same state differ (fresh nonce).
        assert_ne!(cipher.seal(b"x").unwrap(), cipher.seal(b"x").unwrap());
    }

    #[test]
    fn an_unsealed_or_foreign_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gdrive.state");
        let cipher = Aead::new([1; 32]);
        // Plain JSON state (as the unencrypted port once wrote it) is not read.
        let plain = serde_json::to_vec(&sample()).unwrap();
        std::fs::write(&path, &plain).unwrap();
        assert_eq!(load(&path, &cipher), Err(StateError::Format));
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(load(&path, &cipher), Err(StateError::Format));
        // Sealed, but not a state: bad JSON, a newer version.
        std::fs::write(&path, cipher.seal(b"{not json").unwrap()).unwrap();
        assert_eq!(load(&path, &cipher), Err(StateError::Format));
        std::fs::write(&path, cipher.seal(br#"{"version":2}"#).unwrap()).unwrap();
        assert_eq!(load(&path, &cipher), Err(StateError::Format));
    }

    #[cfg(unix)]
    #[test]
    fn file_is_0600_and_new_dirs_0700() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/gdrive.state");
        save(&path, &Aead::new([1; 32]), &sample()).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir.path().join("a")), 0o700);
        assert_eq!(mode(&dir.path().join("a/b")), 0o700);
        // Saving again keeps it; no temporary file is left.
        save(&path, &Aead::new([1; 32]), &sample()).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read_dir(dir.path().join("a/b")).unwrap().count(), 1);
    }
}
