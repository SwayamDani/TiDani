//! Where the storage key lives, and how it is made (feature `os`).
//!
//! The same rules for the agent and for an aligner run on its own (`aligner index`,
//! `aligner serve` without the agent), so both find the same key:
//!
//! - **OS keystore** (default): service `com.swarm.app` (or `SWARM_KEYCHAIN_SERVICE`, for
//!   tests), account [`ACCOUNT`]: macOS Keychain, Windows Credential Manager, the Secret
//!   Service (GNOME Keyring, KWallet) on Linux. If there is no usable keystore, the key is
//!   **not** put anywhere else: [`storage_key`] fails with [`KeystoreError::Unavailable`],
//!   whose message says how to choose the file fallback.
//! - **File** (only when asked: `TIDANI_HEADLESS=1`, which the agent's `--headless` flag and
//!   its system unit set): `~/.swarm/agent/secrets/aligner_storage_key` (directory 0700, file
//!   0600), the agent's headless secrets directory. This is a deliberate downgrade: the key
//!   sits on the same disk as the stores, so it protects against other OS users and against
//!   backups or sync tools that copy only `~/.swarm/aligner`, not against a stolen disk.
//!   [`Selection::location`] says which applies, and the node reports it (`/health`).
//!
//! The key is created on first use (32 random bytes) and read back once to check that the
//! keystore really kept it before anything is encrypted with it.

use std::path::{Path, PathBuf};

use crate::key::{KeyError, StoreKey};

/// The keystore account (and the file name in the headless secrets directory).
pub const ACCOUNT: &str = "aligner_storage_key";
/// The default keystore service: the desktop app's, as for the device key.
pub const DEFAULT_SERVICE: &str = "com.swarm.app";

/// Where the key is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// The OS keystore, under this service name.
    Os {
        /// Keystore service.
        service: String,
    },
    /// A 0600 file in this 0700 directory (headless only).
    File {
        /// The secrets directory.
        dir: PathBuf,
    },
}

impl Location {
    /// `os_keystore` or `file`, for `/health` and the logs.
    pub fn name(&self) -> &'static str {
        match self {
            Location::Os { .. } => "os_keystore",
            Location::File { .. } => "file",
        }
    }
}

/// The choice and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Where.
    pub location: Location,
}

/// Why no key could be had.
#[derive(Debug)]
pub enum KeystoreError {
    /// No usable OS keystore, and the file fallback was not chosen.
    Unavailable(String),
    /// The keystore or file holds something that is not a key.
    Corrupt(KeyError),
    /// The keystore accepted the key but did not give it back.
    NotKept,
    /// Reading or writing the file failed.
    Io(std::io::Error),
    /// No randomness.
    Key(KeyError),
}

impl std::fmt::Display for KeystoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeystoreError::Unavailable(e) => write!(
                f,
                "no usable OS keystore ({e}). The node encrypts its index with a key kept in the OS keystore. \
                 On a computer without one (a server), start it with TIDANI_HEADLESS=1 (the agent's --headless) \
                 to keep the key in a 0600 file under ~/.swarm/agent/secrets instead, which does not protect \
                 a stolen disk (see the aligner README, \"At rest\")"
            ),
            KeystoreError::Corrupt(e) => write!(f, "the stored storage key is unusable: {e}"),
            KeystoreError::NotKept => write!(f, "the OS keystore did not keep the storage key"),
            KeystoreError::Io(e) => write!(f, "storage key file: {e}"),
            KeystoreError::Key(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for KeystoreError {}

/// `TIDANI_HEADLESS` is set to something other than empty or `0`.
pub fn headless_requested() -> bool {
    std::env::var("TIDANI_HEADLESS").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// `~/.swarm` or `SWARM_AGENT_HOME`, as the agent resolves it.
pub fn swarm_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SWARM_AGENT_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".swarm"))
}

/// The rules above, for this process.
pub fn select() -> Selection {
    if headless_requested() {
        let dir = swarm_dir().unwrap_or_else(|| PathBuf::from(".swarm")).join("agent").join("secrets");
        return Selection { location: Location::File { dir } };
    }
    let service = std::env::var("SWARM_KEYCHAIN_SERVICE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SERVICE.to_string());
    Selection { location: Location::Os { service } }
}

/// The storage key at `sel`, created if there is none.
pub fn storage_key(sel: &Selection) -> Result<StoreKey, KeystoreError> {
    match &sel.location {
        Location::Os { service } => os_key(service),
        Location::File { dir } => file_key(dir),
    }
}

fn os_key(service: &str) -> Result<StoreKey, KeystoreError> {
    let entry = keyring::Entry::new(service, ACCOUNT).map_err(|e| KeystoreError::Unavailable(e.to_string()))?;
    match entry.get_password() {
        Ok(v) => return StoreKey::decode(&zeroize::Zeroizing::new(v)).map_err(KeystoreError::Corrupt),
        Err(keyring::Error::NoEntry) => {}
        Err(e) => return Err(KeystoreError::Unavailable(e.to_string())),
    }
    let key = StoreKey::generate().map_err(KeystoreError::Key)?;
    entry.set_password(&key.encode()).map_err(|e| KeystoreError::Unavailable(e.to_string()))?;
    // Read back: a keystore that silently drops writes must not leave the stores encrypted
    // with a key nobody kept.
    let back = entry.get_password().map(zeroize::Zeroizing::new);
    match back {
        Ok(v) if StoreKey::decode(&v).is_ok_and(|k| k.same_as(&key)) => Ok(key),
        _ => Err(KeystoreError::NotKept),
    }
}

fn file_key(dir: &Path) -> Result<StoreKey, KeystoreError> {
    let path = dir.join(ACCOUNT);
    match std::fs::read_to_string(&path) {
        Ok(v) => {
            let v = zeroize::Zeroizing::new(v);
            // Tighten a file someone loosened.
            crate::perms::private_file(&path).map_err(KeystoreError::Io)?;
            return StoreKey::decode(&v).map_err(KeystoreError::Corrupt);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(KeystoreError::Io(e)),
    }
    crate::perms::create_private_dir(dir).map_err(KeystoreError::Io)?;
    let key = StoreKey::generate().map_err(KeystoreError::Key)?;
    crate::perms::write_private(&path, key.encode().as_bytes()).map_err(KeystoreError::Io)?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_file_store_creates_once_and_reads_back_the_same_key() {
        let t = tempfile::tempdir().unwrap();
        let sel = Selection { location: Location::File { dir: t.path().join("secrets") } };
        let a = storage_key(&sel).unwrap();
        let b = storage_key(&sel).unwrap();
        assert!(a.same_as(&b));
        assert!(crate::perms::is_private(&t.path().join("secrets").join(ACCOUNT)).unwrap());
        assert!(crate::perms::is_private(&t.path().join("secrets")).unwrap());
    }

    #[test]
    fn a_corrupt_file_is_an_error_not_a_new_key() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join(ACCOUNT), "garbage").unwrap();
        let sel = Selection { location: Location::File { dir: t.path().to_path_buf() } };
        assert!(matches!(storage_key(&sel), Err(KeystoreError::Corrupt(_))));
    }

    #[test]
    fn the_unavailable_message_names_the_deliberate_fallback() {
        let m = KeystoreError::Unavailable("no dbus".into()).to_string();
        assert!(m.contains("TIDANI_HEADLESS=1") && m.contains("stolen disk"));
    }
}
