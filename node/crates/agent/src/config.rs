// This computer's node settings, in the Tauri app's ~/.swarm/app-config.json: the same file and
// fields, so a computer registered by the old app carries over. Fields only the old app reads
// (role, user_role, activated) are kept as they are.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::paths;

// Every change is load, change, save. Two of those at once would lose one of the changes, and
// two writes of the same file at once could leave it broken, which `load` reads as defaults.
static CONFIG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AppConfig {
    pub server_url: String,
    pub role: Option<String>,
    pub activated: bool,
    /// The workspace this node belongs to. Passed to the aligner as SWARM_ORG_ID.
    pub orchestrator_id: Option<String>,
    pub user_role: Option<String>,
    /// Shared file and folder paths (absolute, with forward slashes).
    #[serde(default)]
    pub aligner_sources: Vec<String>,
    /// Deprecated: moved into aligner_sources on load.
    #[serde(default)]
    pub aligner_data_dir: Option<String>,
    /// The port the running aligner listens on.
    #[serde(default)]
    pub aligner_port: Option<u16>,
    #[serde(default)]
    pub aligner_needs_reindex: bool,
    /// This computer's id from /aligner/register. Passed as SWARM_NODE_ID.
    #[serde(default)]
    pub node_id: Option<String>,
    /// Its name, as /aligner/register answered it. Passed as SWARM_NODE_NAME.
    #[serde(default)]
    pub node_name: Option<String>,
    /// Who signs the grants this node accepts. Passed as SWARM_GRANT_ISSUER.
    #[serde(default)]
    pub grant_issuer: Option<String>,
    /// The server holds this computer's device public key.
    #[serde(default)]
    pub device_key_registered: bool,
    /// Someone asked this computer to share, and hasn't asked it to stop: the agent starts the
    /// aligner again when it starts.
    #[serde(default)]
    pub sharing: bool,
    /// Keep sharing after the app's window closes (Settings, "This computer").
    #[serde(default = "yes")]
    pub keep_sharing: bool,
    /// Start sharing when the app opens, if this computer is set up and isn't sharing.
    #[serde(default = "yes")]
    pub start_with_app: bool,
    /// Where secrets (the device key) live: "keychain" or "file". Unset until the first one is
    /// stored; once "file" (no keychain, or headless) it stays so.
    #[serde(default)]
    pub secret_store: Option<String>,
}

fn yes() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            server_url: "https://api-staging.example.com".to_string(),
            role: None,
            activated: false,
            orchestrator_id: None,
            user_role: None,
            aligner_sources: Vec::new(),
            aligner_data_dir: None,
            aligner_port: None,
            aligner_needs_reindex: false,
            node_id: None,
            node_name: None,
            grant_issuer: None,
            device_key_registered: false,
            sharing: false,
            keep_sharing: true,
            start_with_app: true,
            secret_store: None,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        paths::swarm_dir().join("app-config.json")
    }

    pub fn sources_json_path() -> PathBuf {
        paths::swarm_dir().join("aligner").join("sources.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let mut config: Self = std::fs::read_to_string(&path)
            .ok()
            .and_then(|content| serde_json::from_str(&content).ok())
            .unwrap_or_default();
        if config.migrate_aligner_sources() {
            config.save().ok();
        }
        config
    }

    /// Move the old single-folder setting into aligner_sources. True if anything changed.
    fn migrate_aligner_sources(&mut self) -> bool {
        match self.aligner_data_dir.take() {
            Some(dir) if self.aligner_sources.is_empty() && !dir.is_empty() => {
                self.aligner_sources.push(dir);
                self.aligner_needs_reindex = true;
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        let dir = path.parent().expect("config path must have parent");
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let content = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        // A rename is atomic: a reader never sees half a file, and a crash keeps the old one.
        let tmp = dir.join(format!(".app-config.json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    /// Load, change and save as one step: the only way to change a field.
    pub fn update<T>(change: impl FnOnce(&mut AppConfig) -> T) -> Result<T, String> {
        let _guard = CONFIG_LOCK.lock().map_err(|_| "config lock poisoned".to_string())?;
        let mut config = Self::load();
        let result = change(&mut config);
        config.save()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_config_without_the_new_fields_still_loads_with_defaults() {
        let old = r#"{"server_url":"https://x.example","role":"node","activated":true,"orchestrator_id":"o","user_role":null,
            "aligner_sources":["/a"],"node_id":"n","keep_sharing":false}"#;
        let c: AppConfig = serde_json::from_str(old).unwrap();
        assert!(c.start_with_app);
        assert!(!c.keep_sharing);
        assert_eq!(c.secret_store, None);
        assert_eq!(c.aligner_sources, vec!["/a"]);
    }
}
