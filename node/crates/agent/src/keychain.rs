// Where this computer's secrets (the device key) are kept: the OS keychain, or, where there is
// none (a headless server) or when asked (`--headless`, TIDANI_HEADLESS=1), a 0600 file under
// the agent's directory. The choice is saved in app-config.json so later runs use the same store.

use keyring::Entry;
use std::path::PathBuf;

use crate::{config::AppConfig, paths};

/// The Tauri app's service name: the device key it stored stays this computer's.
/// `SWARM_KEYCHAIN_SERVICE` names another, so a test never touches the real key.
fn service() -> String {
    std::env::var("SWARM_KEYCHAIN_SERVICE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "com.swarm.app".to_string())
}

const FILE: &str = "file";
const KEYCHAIN: &str = "keychain";

fn headless_requested() -> bool {
    std::env::var("TIDANI_HEADLESS").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// Where secrets go now.
fn use_file() -> bool {
    headless_requested() || AppConfig::load().secret_store.as_deref() == Some(FILE)
}

fn remember(store: &str) {
    AppConfig::update(|c| c.secret_store = Some(store.to_string())).ok();
}

fn secrets_dir() -> PathBuf {
    paths::agent_dir().join("secrets")
}

fn secret_path(key: &str) -> PathBuf {
    // Keys are fixed names; never let one climb out of the directory.
    secrets_dir().join(key.replace(['/', '\\', '.'], "_"))
}

mod file {
    use super::*;
    use std::io::Write;

    pub fn set(key: &str, value: &str) -> Result<(), String> {
        let dir = secrets_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let path = secret_path(key);
        let tmp = path.with_extension("tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options.open(&tmp).map_err(|e| e.to_string())?;
        f.write_all(value.as_bytes()).map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    pub fn get(key: &str) -> Result<Option<String>, String> {
        match std::fs::read_to_string(secret_path(key)) {
            Ok(v) => Ok(Some(v.trim().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn delete(key: &str) -> Result<(), String> {
        match std::fs::remove_file(secret_path(key)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

mod os {
    use super::*;

    pub fn set(key: &str, value: &str) -> Result<(), String> {
        Entry::new(&service(), key).map_err(|e| e.to_string())?.set_password(value).map_err(|e| e.to_string())
    }

    pub fn get(key: &str) -> Result<Option<String>, String> {
        let entry = Entry::new(&service(), key).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn delete(key: &str) -> Result<(), String> {
        let entry = Entry::new(&service(), key).map_err(|e| e.to_string())?;
        match entry.delete_password() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

pub struct Keychain;

impl Keychain {
    pub fn set(key: &str, value: &str) -> Result<(), String> {
        if use_file() {
            remember(FILE);
            return file::set(key, value);
        }
        match os::set(key, value) {
            Ok(()) => {
                if AppConfig::load().secret_store.is_none() {
                    remember(KEYCHAIN);
                }
                Ok(())
            }
            Err(e) => {
                // No keychain here (no Secret Service on a server): keep it in a private file.
                eprintln!("node-agent: no usable keychain ({e}); keeping secrets in {}", secrets_dir().display());
                file::set(key, value)?;
                remember(FILE);
                Ok(())
            }
        }
    }

    pub fn get(key: &str) -> Result<Option<String>, String> {
        if use_file() {
            return file::get(key);
        }
        match os::get(key) {
            Ok(Some(v)) => Ok(Some(v)),
            // An unreadable keychain may be the one that was never there: a file may hold it.
            Ok(None) | Err(_) => match file::get(key) {
                Ok(Some(v)) => Ok(Some(v)),
                _ => os::get(key),
            },
        }
    }

    pub fn delete(key: &str) -> Result<(), String> {
        if use_file() {
            return file::delete(key);
        }
        file::delete(key).ok();
        os::delete(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // These set the process environment, so they share one test.
    #[cfg(unix)]
    #[test]
    fn the_file_store_keeps_secrets_private_and_is_chosen_once() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("SWARM_AGENT_HOME", home.path());
        std::env::set_var("TIDANI_HEADLESS", "1");

        assert_eq!(Keychain::get("k").unwrap(), None);
        Keychain::set("k", "secret").unwrap();
        assert_eq!(Keychain::get("k").unwrap().as_deref(), Some("secret"));
        let path = secret_path("k");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(secrets_dir()).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(AppConfig::load().secret_store.as_deref(), Some("file"));

        // Later runs, without the flag, use the same store.
        std::env::remove_var("TIDANI_HEADLESS");
        assert_eq!(Keychain::get("k").unwrap().as_deref(), Some("secret"));
        Keychain::delete("k").unwrap();
        assert_eq!(Keychain::get("k").unwrap(), None);
    }
}
