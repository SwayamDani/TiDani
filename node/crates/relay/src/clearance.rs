//! Clearance levels, ported from `swarm_contracts.clearance`.
//!
//! A level is a tier letter A–Z, optionally followed by a sub-level letter A–Z, ordered by
//! score (`tier * 27 + sub`), never by string: `AC` (3) is below `B` (27). Parsing is strict:
//! surrounding ASCII whitespace (`\t \n \v \f \r` and space) is dropped and case is
//! normalised, and everything else, including the empty string and non-ASCII letters that
//! upper-case to ASCII (`ß`, `ı`), is refused.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const TIER_WIDTH: u16 = 27;

/// A clearance level such as `A`, `AC` or `ZZ`. Ordered and compared by score.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Clearance(u16);

/// A string that is not a clearance level.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a clearance level")]
pub struct InvalidClearance;

impl Clearance {
    /// The lowest level, `A`.
    pub const MIN: Clearance = Clearance(0);
    /// The highest level, `ZZ`.
    pub const MAX: Clearance = Clearance(701);

    /// Parse a level exactly as `Clearance.parse` does.
    pub fn parse(text: &str) -> Result<Self, InvalidClearance> {
        let ws = |c: char| matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ');
        let core = text.trim_matches(ws);
        let bytes = core.as_bytes();
        if bytes.is_empty() || bytes.len() > 2 || !bytes.iter().all(u8::is_ascii_alphabetic) {
            return Err(InvalidClearance);
        }
        let tier = u16::from(bytes[0].to_ascii_uppercase() - b'A');
        let sub = bytes.get(1).map_or(0, |b| u16::from(b.to_ascii_uppercase() - b'A') + 1);
        Ok(Clearance(tier * TIER_WIDTH + sub))
    }

    /// Position on the ladder: `A` is 0, `ZZ` is 701.
    pub fn score(self) -> u16 {
        self.0
    }

    /// The canonical (upper-case) spelling.
    pub fn level(self) -> String {
        let tier = (self.0 / TIER_WIDTH) as u8;
        let sub = (self.0 % TIER_WIDTH) as u8;
        let mut out = String::with_capacity(2);
        out.push(char::from(b'A' + tier));
        if sub > 0 {
            out.push(char::from(b'A' + sub - 1));
        }
        out
    }
}

impl fmt::Display for Clearance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.level())
    }
}

impl fmt::Debug for Clearance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Clearance({})", self.level())
    }
}

impl Serialize for Clearance {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.level())
    }
}

impl<'de> Deserialize<'de> for Clearance {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Clearance::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::testing::shared_json;

    #[test]
    fn scores_match_the_shared_vectors() {
        let v = shared_json("clearance_vectors.json");
        for (level, score) in v["scores"].as_object().unwrap() {
            let parsed = Clearance::parse(level).unwrap();
            assert_eq!(u64::from(parsed.score()), score.as_u64().unwrap(), "{level}");
            assert_eq!(parsed.level(), *level);
        }
        for pair in v["ordering"].as_array().unwrap() {
            let lo = Clearance::parse(pair[0].as_str().unwrap()).unwrap();
            let hi = Clearance::parse(pair[1].as_str().unwrap()).unwrap();
            assert!(lo < hi, "{pair}");
        }
        assert_eq!(Clearance::parse(v["max_level"].as_str().unwrap()).unwrap(), Clearance::MAX);
        assert_eq!(Clearance::parse(v["min_level"].as_str().unwrap()).unwrap(), Clearance::MIN);
    }

    #[test]
    fn normalises_and_rejects_as_the_strict_parser_does() {
        let v = shared_json("clearance_vectors.json");
        for (text, score) in v["normalises"].as_object().unwrap() {
            // The empty string scores 0 in the lenient score functions; the strict parser refuses it.
            if text.is_empty() {
                assert!(Clearance::parse(text).is_err());
                continue;
            }
            assert_eq!(u64::from(Clearance::parse(text).unwrap().score()), score.as_u64().unwrap());
        }
        for text in v["rejects"].as_array().unwrap() {
            assert!(Clearance::parse(text.as_str().unwrap()).is_err(), "{text}");
        }
        for bad in ["ABC", "A1", "\u{1c}A", "A B", " ", "\u{a0}A"] {
            assert!(Clearance::parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(Clearance::parse("\t\n\u{0b}\u{0c}\r zz ").unwrap(), Clearance::MAX);
    }

    #[test]
    fn serialises_as_the_canonical_string() {
        let c: Clearance = serde_json::from_str("\" ac \"").unwrap();
        assert_eq!(serde_json::to_string(&c).unwrap(), "\"AC\"");
        assert!(serde_json::from_str::<Clearance>("5").is_err());
    }
}
