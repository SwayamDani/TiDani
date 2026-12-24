//! Identifiers: every id that crosses the wire is a UUID, canonicalised on the way in
//! (`swarm_contracts.ids`, which runs `str(uuid.UUID(value))`).
//!
//! Python's `uuid.UUID` accepts several spellings of the same UUID: upper case, braces,
//! a `urn:uuid:` prefix, hyphens anywhere or none. Those are accepted here and mapped to
//! the canonical lower-case hyphenated form. Python also accepts what `int(text, 16)`
//! accepts (a sign, `0x`, underscores, surrounding whitespace, non-ASCII digits); those are
//! refused here (README, "Differences").

use serde::{Deserialize, Deserializer};

/// A string that is not a UUID.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a uuid")]
pub struct InvalidId;

/// The canonical lower-case hyphenated form of a UUID string.
pub fn canonical_uuid(text: &str) -> Result<String, InvalidId> {
    let replaced = text.replace("urn:", "").replace("uuid:", "");
    let hex: String = replaced.trim_matches(|c| c == '{' || c == '}').chars().filter(|&c| c != '-').collect();
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(InvalidId);
    }
    let hex = hex.to_ascii_lowercase();
    Ok(format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32]))
}

/// Deserialise a UUID field into its canonical form.
pub fn de_uuid<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    canonical_uuid(&text).map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const U: &str = "3e2d1c0b-a987-4654-b321-0fedcba98765";

    #[test]
    fn spellings_python_accepts_are_canonicalised() {
        for spelling in [
            U.to_string(),
            U.to_uppercase(),
            format!("{{{U}}}"),
            format!("urn:uuid:{U}"),
            U.replace('-', ""),
            "3e2d1c0ba987-4654-b321-0fedcba-98765".to_string(),
        ] {
            assert_eq!(canonical_uuid(&spelling).unwrap(), U, "{spelling}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "",
            "x",
            &U[1..],
            &format!("{U}0"),
            "+e2d1c0b-a987-4654-b321-0fedcba98765",
            " 3e2d1c0b-a987-4654-b321-0fedcba9876",
        ] {
            assert!(canonical_uuid(bad).is_err(), "{bad}");
        }
    }
}
