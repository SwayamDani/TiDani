//! The seam to the shared tokeniser (RFC 0002 §3.2, §9.3).
//!
//! The index never tokenises on its own: every term it stores or matches comes
//! from a [`Tokenizer`], so the node and the cloud stay on one specification.
//! The real implementation lives in the `tokenizer` crate; [`SimpleTokenizer`]
//! is a stand-in that follows the same rules closely enough for tests and size
//! measurements.

/// Turns text into normalised terms.
///
/// Contract the index relies on:
/// - a term is non-empty, at most [`MAX_TERM_BYTES`] bytes, and contains no
///   ASCII whitespace (terms are passed to the keyword engine space-separated;
///   a term that breaks the rule is dropped, never split);
/// - the same text always gives the same terms for the same [`version`];
/// - terms are emitted once per occurrence, in text order.
///
/// [`version`]: Tokenizer::version
pub trait Tokenizer: Send + Sync {
    /// Identifies the specification; stored in `meta.tokenizer_version`. An
    /// index built with one version is rebuilt, not reused, under another.
    fn version(&self) -> &str;

    /// Calls `sink` once per term occurrence.
    fn tokenize(&self, text: &str, sink: &mut dyn FnMut(&str));

    /// The routing hash of a term (RFC 0002 §9.3). The real tokeniser crate
    /// defines it, because the cloud must compute the same value.
    fn term_hash(&self, term: &str) -> u64 {
        default_term_hash(term)
    }
}

/// Longest term the index accepts, in bytes.
pub const MAX_TERM_BYTES: usize = 64;

/// BLAKE3 of the term, first 8 bytes little-endian. Used by [`SimpleTokenizer`].
pub fn default_term_hash(term: &str) -> u64 {
    let h = blake3::hash(term.as_bytes());
    u64::from_le_bytes(h.as_bytes()[..8].try_into().unwrap())
}

/// Is `term` acceptable to the index? See the [`Tokenizer`] contract.
pub(crate) fn valid_term(term: &str) -> bool {
    !term.is_empty() && term.len() <= MAX_TERM_BYTES && !term.bytes().any(|b| b.is_ascii_whitespace() || b == 0)
}

/// A test tokeniser in the spirit of §3.2: lower-casing, identifier splitting
/// (`getUserById` and `get_user_by_id` give the whole token and its parts) and
/// character bigrams for Han and kana. Not the shipped specification: no
/// Unicode normalisation beyond `to_lowercase`, and Thai is not segmented.
#[derive(Debug, Default, Clone)]
pub struct SimpleTokenizer;

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // hiragana, katakana
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK unified
        | 0xF900..=0xFAFF // compatibility ideographs
        | 0x20000..=0x2FA1F)
}

fn is_word(c: char) -> bool {
    (c.is_alphanumeric() || c == '_') && !is_cjk(c)
}

impl SimpleTokenizer {
    fn word(&self, word: &str, sink: &mut dyn FnMut(&str)) {
        // Parts: split on '_', lower→upper case changes and letter↔digit changes.
        let mut parts: Vec<(usize, usize)> = Vec::new();
        let mut start: Option<usize> = None;
        let mut prev: Option<char> = None;
        for (i, c) in word.char_indices() {
            if c == '_' {
                if let Some(s) = start.take() {
                    parts.push((s, i));
                }
                prev = None;
                continue;
            }
            let boundary = match prev {
                Some(p) => {
                    (p.is_lowercase() && c.is_uppercase())
                        || (p.is_alphabetic() && c.is_numeric())
                        || (p.is_numeric() && c.is_alphabetic())
                }
                None => false,
            };
            if boundary {
                if let Some(s) = start.take() {
                    parts.push((s, i));
                }
            }
            if start.is_none() {
                start = Some(i);
            }
            prev = Some(c);
        }
        if let Some(s) = start {
            parts.push((s, word.len()));
        }
        let whole: String = word.trim_matches('_').to_lowercase();
        if whole.chars().count() < 2 && !whole.chars().all(|c| c.is_numeric()) {
            return;
        }
        emit(&whole, sink);
        if parts.len() > 1 {
            for (s, e) in parts {
                let p = word[s..e].to_lowercase();
                if p.chars().count() >= 2 {
                    emit(&p, sink);
                }
            }
        }
    }

    fn cjk(&self, run: &str, sink: &mut dyn FnMut(&str)) {
        let chars: Vec<(usize, char)> = run.char_indices().collect();
        if chars.len() == 1 {
            emit(run, sink);
            return;
        }
        for w in chars.windows(2) {
            let s = w[0].0;
            let e = w[1].0 + w[1].1.len_utf8();
            emit(&run[s..e], sink);
        }
    }
}

fn emit(term: &str, sink: &mut dyn FnMut(&str)) {
    if term.len() <= MAX_TERM_BYTES {
        sink(term);
    }
}

impl Tokenizer for SimpleTokenizer {
    fn version(&self) -> &str {
        "simple-1"
    }

    fn tokenize(&self, text: &str, sink: &mut dyn FnMut(&str)) {
        #[derive(PartialEq, Clone, Copy)]
        enum Kind {
            Word,
            Cjk,
            Other,
        }
        let kind = |c: char| {
            if is_cjk(c) {
                Kind::Cjk
            } else if is_word(c) {
                Kind::Word
            } else {
                Kind::Other
            }
        };
        let mut run_start = 0;
        let mut run_kind = Kind::Other;
        for (i, c) in text.char_indices() {
            let k = kind(c);
            if k != run_kind {
                match run_kind {
                    Kind::Word => self.word(&text[run_start..i], sink),
                    Kind::Cjk => self.cjk(&text[run_start..i], sink),
                    Kind::Other => {}
                }
                run_start = i;
                run_kind = k;
            }
        }
        match run_kind {
            Kind::Word => self.word(&text[run_start..], sink),
            Kind::Cjk => self.cjk(&text[run_start..], sink),
            Kind::Other => {}
        }
    }
}

/// Collects the terms of `text` into a vector (convenience for callers and tests).
pub fn terms_of(tok: &dyn Tokenizer, text: &str) -> Vec<String> {
    let mut v = Vec::new();
    tok.tokenize(text, &mut |t| v.push(t.to_owned()));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_give_whole_and_parts() {
        let t = terms_of(&SimpleTokenizer, "getUserById get_user_by_id");
        assert_eq!(t, ["getuserbyid", "get", "user", "by", "id", "get_user_by_id", "get", "user", "by", "id"]);
    }

    #[test]
    fn cjk_bigrams() {
        let t = terms_of(&SimpleTokenizer, "中文分词 ok 字");
        assert_eq!(t, ["中文", "文分", "分词", "ok", "字"]);
    }

    #[test]
    fn single_letters_dropped_numbers_kept() {
        let t = terms_of(&SimpleTokenizer, "a 7 x2 The");
        assert_eq!(t, ["7", "x2", "the"]);
    }
}
