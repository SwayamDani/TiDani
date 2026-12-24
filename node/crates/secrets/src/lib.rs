//! The node's at-rest storage key (RFC 0002 §10, "At rest").
//!
//! - [`StoreKey`]: 32 random bytes made on this computer, never serialised except into the
//!   OS keystore (or, on a headless computer that asked for it, a 0600 file) and the one-line
//!   handoff from the agent to the aligner. Each store gets its own key derived from it with
//!   HKDF-SHA256 ([`StoreKey::derive`], labels in [`purpose`]), so no two stores share key
//!   material and a key never has two uses.
//! - [`handoff`]: how the agent gives the aligner its secrets: one line on the aligner's
//!   stdin, so they appear in no command line and no environment (`/proc/<pid>/environ`,
//!   `ps e`, crash reporters that copy the environment).
//! - [`keystore`] (feature `os`): where the key lives and how it is created.
//! - [`perms`]: owner-only files and directories (0600/0700; on Windows a protected DACL
//!   granting only the owner and SYSTEM).
//! - [`harden`]: no core dumps of the process holding the key.

pub mod handoff;
pub mod harden;
mod key;
#[cfg(feature = "os")]
pub mod keystore;
pub mod perms;

pub use key::{purpose, KeyError, StoreKey};
