//! The owner's switches for what leaves the device unasked (RFC 0002 §10), persisted in the
//! home as `egress.json`:
//!
//! ```json
//! {"stats": true, "profile": true, "bloom": true, "log_watch": false}
//! ```
//!
//! `stats`, `profile` and `bloom` are on by default (the owner's decision for Bloom filters,
//! RFC 0002 §12.1); `log_watch` (an admin watching the node's log) is off until the owner turns
//! it on. The relay's [`EgressControls`] holds the live setting; this loads it at start and
//! saves it when the local API (`GET`/`PUT /egress`) changes it. A change applies to the live
//! connection at once, even if saving fails (then the answer says so).
//!
//! The file is owner-only and written atomically. A missing file gives the defaults and a
//! missing key its default; a file that exists but cannot be read or parsed turns **all four
//! off** ([`FAIL_CLOSED`]), so a broken file never re-enables what the owner turned off.

use std::path::PathBuf;

use relay::egress::{Egress, EgressControls};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::paths::Home;

/// The file's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// Send `node_stats`.
    pub stats: bool,
    /// Send `node_profile`.
    pub profile: bool,
    /// Include the Bloom filters in `node_profile` v3.
    pub bloom: bool,
    /// Let an admin watch the node's log.
    pub log_watch: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Egress::default().into()
    }
}

/// Everything off: what a damaged or unreadable file gives.
pub const FAIL_CLOSED: Settings = Settings { stats: false, profile: false, bloom: false, log_watch: false };

impl From<Egress> for Settings {
    fn from(e: Egress) -> Self {
        Settings { stats: e.stats, profile: e.profile, bloom: e.bloom, log_watch: e.log_watch }
    }
}

impl From<Settings> for Egress {
    fn from(s: Settings) -> Self {
        Egress { stats: s.stats, profile: s.profile, bloom: s.bloom, log_watch: s.log_watch }
    }
}

/// The JSON the API answers with.
pub fn to_json(e: &Egress) -> Value {
    json!({ "stats": e.stats, "profile": e.profile, "bloom": e.bloom, "log_watch": e.log_watch })
}

/// Where the settings are kept.
pub fn file(home: &Home) -> PathBuf {
    home.base.join("egress.json")
}

/// The saved settings (see the module docs for a missing or damaged file).
pub fn load(home: &Home) -> Settings {
    let path = file(home);
    let broken = |why: &str| {
        crate::nodelog::event(
            crate::nodelog::Level::Warn,
            "egress.json is damaged: everything it controls is off until the owner sets it again",
            &[crate::nodelog::local("path", path.display().to_string()), crate::nodelog::local("error", why)],
        );
        FAIL_CLOSED
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| broken(&e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => broken(&e.to_string()),
    }
}

/// Saves the settings: owner-only, atomically (a crash leaves the old file).
pub fn save(home: &Home, settings: Settings) -> std::io::Result<()> {
    let body = serde_json::to_vec_pretty(&settings).map_err(std::io::Error::other)?;
    secrets::perms::write_private(&file(home), &body)
}

/// Live controls starting at the saved settings.
pub fn controls(home: &Home) -> EgressControls {
    EgressControls::new(load(home).into())
}

/// A partial change from the API.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// New `stats`, if given.
    pub stats: Option<bool>,
    /// New `profile`, if given.
    pub profile: Option<bool>,
    /// New `bloom`, if given.
    pub bloom: Option<bool>,
    /// New `log_watch`, if given.
    pub log_watch: Option<bool>,
}

/// Applies `change` to the live controls and saves the result. The setting takes effect even
/// if the save fails (then the error says so).
pub fn apply(home: &Home, controls: &EgressControls, change: Change) -> Result<Settings, String> {
    let mut e = controls.get();
    e.stats = change.stats.unwrap_or(e.stats);
    e.profile = change.profile.unwrap_or(e.profile);
    e.bloom = change.bloom.unwrap_or(e.bloom);
    e.log_watch = change.log_watch.unwrap_or(e.log_watch);
    controls.set(e);
    let s = Settings::from(e);
    save(home, s)
        .map_err(|err| format!("not saved ({}: {err}); the change holds until the node stops", file(home).display()))?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip_and_a_damaged_file_turns_everything_off() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        assert_eq!(load(&home), Settings { stats: true, profile: true, bloom: true, log_watch: false });
        let c = controls(&home);
        let s = apply(&home, &c, Change { bloom: Some(false), log_watch: Some(true), ..Change::default() }).unwrap();
        assert_eq!(s, Settings { stats: true, profile: true, bloom: false, log_watch: true });
        assert!(!c.get().bloom && c.get().stats && c.get().log_watch, "live at once");
        assert_eq!(load(&home), s, "and saved");
        assert!(secrets::perms::is_private(&file(&home)).unwrap());
        assert!(!controls(&home).get().bloom);
        // A missing key takes its default.
        std::fs::write(file(&home), r#"{"profile": false}"#).unwrap();
        assert_eq!(load(&home), Settings { stats: true, profile: false, bloom: true, log_watch: false });
        // A damaged file never re-enables what the owner turned off.
        std::fs::write(file(&home), "not json").unwrap();
        assert_eq!(load(&home), FAIL_CLOSED);
        std::fs::write(file(&home), r#"{"log_watch": "yes"}"#).unwrap();
        assert_eq!(load(&home), FAIL_CLOSED, "a wrongly typed value is a damaged file");
        std::fs::write(file(&home), r#"{"node_stats": false}"#).unwrap();
        assert_eq!(load(&home), FAIL_CLOSED, "an unknown key is a damaged file");
    }

    #[test]
    fn a_change_holds_live_even_if_it_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        // The home is a file: egress.json cannot be written under it.
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "x").unwrap();
        let home = Home::at(&blocker);
        let c = EgressControls::default();
        let err = apply(&home, &c, Change { stats: Some(false), ..Change::default() }).unwrap_err();
        assert!(err.contains("not saved"));
        assert!(!c.get().stats, "off at once, whatever the disk says");
    }
}
