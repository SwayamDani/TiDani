//! Where the node's secrets come from (README, "At rest"):
//!
//! - `serve --secrets-stdin` (how the agent starts it): one line on stdin with the storage
//!   key and the device key ([`secrets::handoff`]). The environment is not read for either.
//! - otherwise (the node run by hand: `aligner index`, `search`, `status`, or `serve` without
//!   the agent): the storage key from the OS keystore, made on first use, or from the
//!   headless file when `TIDANI_HEADLESS=1` ([`secrets::keystore`]); the device key, for
//!   `serve` only, from `SWARM_DEVICE_KEY` as before (a development path; the agent never
//!   uses it with this node).
//!
//! There is no plaintext mode: without a key the node does not open its stores.

use secrets::StoreKey;
use zeroize::Zeroizing;

/// The secrets one run of the node has.
#[derive(Debug)]
pub struct Secrets {
    /// The at-rest storage key.
    pub storage: StoreKey,
    /// The device key's seed (base64url), if it came with the handoff.
    pub device_key: Option<Zeroizing<String>>,
    /// Where the storage key is kept: `os_keystore` or `file` (the agent and the node select
    /// it by the same rule from the same environment).
    pub key_store: &'static str,
    /// Whether the agent handed it over (`--secrets-stdin`).
    pub from_agent: bool,
}

/// The secrets, from stdin (`from_stdin`) or the keystore.
pub fn obtain(from_stdin: bool) -> Result<Secrets, String> {
    let sel = secrets::keystore::select();
    if from_stdin {
        let h = secrets::handoff::Handoff::read_from(std::io::stdin().lock()).map_err(|e| e.to_string())?;
        return Ok(Secrets {
            storage: h.storage,
            device_key: h.device_key,
            key_store: sel.location.name(),
            from_agent: true,
        });
    }
    let storage = secrets::keystore::storage_key(&sel).map_err(|e| e.to_string())?;
    Ok(Secrets { storage, device_key: None, key_store: sel.location.name(), from_agent: false })
}
