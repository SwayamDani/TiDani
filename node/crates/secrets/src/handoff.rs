//! The agent → aligner handoff: one line on the aligner's stdin.
//!
//! ```text
//! tidani-secrets/1 storage=<base64url 32 bytes> [device=<base64url device seed>]\n
//! ```
//!
//! The agent starts the aligner with `--secrets-stdin`, writes this line and closes the pipe.
//! Nothing secret is in the command line or the environment, so `ps`, `/proc/<pid>/environ`,
//! process listings in crash reports and support tools that dump the environment see none of
//! it. The aligner reads at most [`MAX_LINE`] bytes, up to the first newline, and zeroes its
//! buffer.
//!
//! The aligner answers `aligner secrets-protocol` with [`PROTOCOL`]; the agent asks before it
//! starts one, so an aligner that predates the handoff (the Python one) is started the old way.

use std::io::Read;

use zeroize::Zeroizing;

use crate::key::StoreKey;

/// The protocol name the aligner prints for `aligner secrets-protocol`.
pub const PROTOCOL: &str = "tidani-secrets/1";
/// The longest line read.
pub const MAX_LINE: usize = 4096;

/// What the agent hands over. Its `Debug` shows only which secrets are present.
#[derive(Clone)]
pub struct Handoff {
    /// The at-rest storage key.
    pub storage: StoreKey,
    /// The device key's seed (base64url), as the relay reads it, if the node is registered.
    pub device_key: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for Handoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handoff")
            .field("storage", &self.storage)
            .field("device_key", &self.device_key.as_ref().map(|_| ".."))
            .finish()
    }
}

/// Why a handoff line was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffError {
    /// Reading stdin failed.
    Io(String),
    /// The pipe closed before a full line.
    Truncated,
    /// Not a `tidani-secrets/1` line, or a field is malformed.
    Malformed(&'static str),
}

impl std::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandoffError::Io(e) => write!(f, "reading the secrets from stdin: {e}"),
            HandoffError::Truncated => write!(f, "stdin closed before the secrets line ended"),
            HandoffError::Malformed(why) => write!(f, "the secrets line is malformed: {why}"),
        }
    }
}

impl std::error::Error for HandoffError {}

impl Handoff {
    /// The line the agent writes (with its newline). Zeroed when dropped.
    pub fn line(&self) -> Zeroizing<String> {
        let mut s = Zeroizing::new(String::with_capacity(160));
        s.push_str(PROTOCOL);
        s.push_str(" storage=");
        s.push_str(&self.storage.encode());
        if let Some(d) = &self.device_key {
            s.push_str(" device=");
            s.push_str(d);
        }
        s.push('\n');
        s
    }

    /// Parses one line (without or with its newline).
    pub fn parse(line: &str) -> Result<Handoff, HandoffError> {
        let line = line.trim_end_matches(['\n', '\r']);
        let mut parts = line.split(' ');
        if parts.next() != Some(PROTOCOL) {
            return Err(HandoffError::Malformed("not a tidani-secrets/1 line"));
        }
        let mut storage = None;
        let mut device = None;
        for p in parts {
            match p.split_once('=') {
                Some(("storage", v)) if storage.is_none() => {
                    storage = Some(StoreKey::decode(v).map_err(|_| HandoffError::Malformed("storage is not a key"))?)
                }
                Some(("device", v)) if device.is_none() && !v.is_empty() => {
                    device = Some(Zeroizing::new(v.to_string()))
                }
                // Unknown fields from a newer agent are ignored; repeats are not.
                Some((k, _)) if k != "storage" && k != "device" => {}
                _ => return Err(HandoffError::Malformed("a repeated or empty field")),
            }
        }
        let storage = storage.ok_or(HandoffError::Malformed("no storage key"))?;
        Ok(Handoff { storage, device_key: device })
    }

    /// Reads the line from `r` (the aligner's stdin): at most [`MAX_LINE`] bytes, up to the
    /// first newline. Reads byte by byte so nothing after the line is consumed.
    pub fn read_from(mut r: impl Read) -> Result<Handoff, HandoffError> {
        let mut buf = Zeroizing::new(Vec::with_capacity(256));
        let mut byte = [0u8; 1];
        loop {
            match r.read(&mut byte) {
                Ok(0) => return Err(HandoffError::Truncated),
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    if buf.len() >= MAX_LINE {
                        return Err(HandoffError::Malformed("longer than 4096 bytes"));
                    }
                    buf.push(byte[0]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(HandoffError::Io(e.to_string())),
            }
        }
        let text = std::str::from_utf8(&buf).map_err(|_| HandoffError::Malformed("not UTF-8"))?;
        Handoff::parse(text)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_line_round_trips_with_and_without_a_device_key() {
        let h = Handoff { storage: StoreKey::from_bytes([3; 32]), device_key: Some(Zeroizing::new("c2VlZA".into())) };
        let back = Handoff::read_from(h.line().as_bytes()).unwrap();
        assert!(back.storage.same_as(&h.storage));
        assert_eq!(back.device_key.as_deref().map(String::as_str), Some("c2VlZA"));
        let h = Handoff { storage: StoreKey::from_bytes([4; 32]), device_key: None };
        let back = Handoff::read_from(h.line().as_bytes()).unwrap();
        assert!(back.device_key.is_none());
    }

    #[test]
    fn reading_stops_at_the_newline() {
        let h = Handoff { storage: StoreKey::from_bytes([5; 32]), device_key: None };
        let mut input = h.line().as_bytes().to_vec();
        input.extend_from_slice(b"after");
        let mut cur = std::io::Cursor::new(input);
        Handoff::read_from(&mut cur).unwrap();
        let mut rest = String::new();
        cur.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "after");
    }

    #[test]
    fn bad_lines_are_refused() {
        assert_eq!(Handoff::read_from(&b""[..]).unwrap_err(), HandoffError::Truncated);
        assert!(matches!(Handoff::parse("other/1 storage=x"), Err(HandoffError::Malformed(_))));
        assert!(matches!(Handoff::parse("tidani-secrets/1"), Err(HandoffError::Malformed(_))));
        assert!(matches!(Handoff::parse("tidani-secrets/1 storage=abc"), Err(HandoffError::Malformed(_))));
        let k = StoreKey::from_bytes([1; 32]).encode();
        assert!(matches!(
            Handoff::parse(&format!("tidani-secrets/1 storage={} storage={}", *k, *k)),
            Err(HandoffError::Malformed(_))
        ));
        assert!(Handoff::parse(&format!("tidani-secrets/1 storage={} future=1", *k)).is_ok());
        let long = vec![b'a'; MAX_LINE + 10];
        assert!(matches!(Handoff::read_from(&long[..]), Err(HandoffError::Malformed(_))));
    }

    #[test]
    fn debug_of_a_handoff_shows_no_secret() {
        let h = Handoff { storage: StoreKey::from_bytes([9; 32]), device_key: Some(Zeroizing::new("SEEDSEED".into())) };
        let d = format!("{h:?}");
        assert!(!d.contains(&*h.storage.encode()));
        assert!(!d.contains("SEEDSEED"));
    }
}
