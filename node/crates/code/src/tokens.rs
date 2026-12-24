//! Token counting for the chunk budget.
//!
//! [`TokenCounter`] mirrors the trait of the `ingest` crate (`count` and
//! `max_tokens`), minus `token_spans` and `additive_at_whitespace`, which this
//! crate does not need: it cuts oversized text by asking for counts. Joining
//! the two crates takes a one-line adapter that maps `ingest`'s error into
//! [`TokenError`].

use std::fmt;

/// A counter failed (a tokenizer error, usually).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenError(pub String);

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "token counter failed: {}", self.0)
    }
}

impl std::error::Error for TokenError {}

/// Counts the tokens a text costs against the embedding model's budget.
pub trait TokenCounter {
    /// Content tokens of `text` (no special tokens, no truncation).
    fn count(&self, text: &str) -> Result<usize, TokenError>;

    /// The most tokens one passage can have before the model truncates it.
    fn max_tokens(&self) -> Option<usize> {
        None
    }
}

impl<T: TokenCounter + ?Sized> TokenCounter for &T {
    fn count(&self, text: &str) -> Result<usize, TokenError> {
        (**self).count(text)
    }
    fn max_tokens(&self) -> Option<usize> {
        (**self).max_tokens()
    }
}

/// A model-free approximation: each punctuation or symbol character is a
/// token, each CJK character is a token, and a run of `n` letters and digits
/// costs `1 + (n - 1) / 4`. For tests and estimates only, never for the real
/// budget.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApproxCounter;

impl TokenCounter for ApproxCounter {
    fn count(&self, text: &str) -> Result<usize, TokenError> {
        let mut n = 0usize;
        let mut run = 0usize;
        for c in text.chars() {
            if c.is_alphanumeric() && !is_cjk(c) {
                run += 1;
                continue;
            }
            if run > 0 {
                n += 1 + (run - 1) / 4;
                run = 0;
            }
            if !c.is_whitespace() {
                n += 1;
            }
        }
        if run > 0 {
            n += 1 + (run - 1) / 4;
        }
        Ok(n)
    }
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
}
