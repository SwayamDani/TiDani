//! Token counting for the chunker's budget.
//!
//! The budget is measured with the embedding model's own tokenizer (RFC 0002
//! §3.5), through [`TokenCounter`]. With the `embed` feature,
//! [`EmbedderCounter`] implements it for `embed::Embedder`. [`HeuristicCounter`]
//! needs no model: it is for tests and for estimates, never for the real
//! budget.

use crate::error::Result;
use std::ops::Range;

/// Counts the tokens a text costs against the embedding model's budget.
pub trait TokenCounter {
    /// Content tokens of `text` (no special tokens, no truncation).
    fn count(&self, text: &str) -> Result<usize>;

    /// Byte range in `text` of each token counted by [`TokenCounter::count`],
    /// in order. Used to cut a text that alone exceeds the budget.
    fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>>;

    /// The most tokens one passage can have before the model truncates it.
    /// The chunker refuses a budget above this. `None` when unknown.
    fn max_tokens(&self) -> Option<usize> {
        None
    }

    /// Whether `count(a + w + b) == count(a) + count(b)` whenever `w` is
    /// non-empty whitespace. When true the chunker adds the counts of the
    /// pieces it packs; when false it recounts every chunk it emits (and
    /// moves pieces out until the exact count fits), which costs one more
    /// tokenizer pass over the text.
    fn additive_at_whitespace(&self) -> bool {
        false
    }
}

impl<T: TokenCounter + ?Sized> TokenCounter for &T {
    fn count(&self, text: &str) -> Result<usize> {
        (**self).count(text)
    }
    fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
        (**self).token_spans(text)
    }
    fn max_tokens(&self) -> Option<usize> {
        (**self).max_tokens()
    }
    fn additive_at_whitespace(&self) -> bool {
        (**self).additive_at_whitespace()
    }
}

/// A model-free approximation of a WordPiece tokenizer: every punctuation or
/// symbol character is a token, every character of a script written without
/// spaces (Han, kana, Hangul, Thai, ...) is a token, and a run of letters and
/// digits of `n` characters costs `1 + (n - 1) / piece_chars` tokens.
/// Whitespace is free, so the count is additive at whitespace.
///
/// On English prose it lands within roughly 15% of `bge-small-en-v1.5`'s
/// tokenizer; it exists so that the chunker can be tested without a model.
#[derive(Debug, Clone)]
pub struct HeuristicCounter {
    /// Characters per word piece after the first.
    pub piece_chars: usize,
    /// Value returned by [`TokenCounter::max_tokens`].
    pub max_tokens: Option<usize>,
}

impl Default for HeuristicCounter {
    fn default() -> Self {
        HeuristicCounter { piece_chars: 6, max_tokens: Some(510) }
    }
}

/// Characters that are one token each and never part of a word run.
pub(crate) fn is_cjk_like(c: char) -> bool {
    let u = c as u32;
    matches!(u,
        0x1100..=0x11FF
        | 0x2E80..=0x2FDF
        | 0x3000..=0x303F
        | 0x3040..=0x30FF
        | 0x3100..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFF00..=0xFFEF
        | 0x0E00..=0x0EFF
        | 0x1000..=0x109F
        | 0x1780..=0x17FF
        | 0x20000..=0x323AF
    )
}

impl HeuristicCounter {
    fn visit(&self, text: &str, mut f: impl FnMut(Range<usize>)) {
        let piece = self.piece_chars.max(1);
        let mut word: Option<(usize, usize)> = None; // (start byte, chars)
        let mut piece_start = 0usize;
        for (i, c) in text.char_indices() {
            let wordy = c.is_alphanumeric() && !is_cjk_like(c);
            if wordy {
                match &mut word {
                    Some((_, n)) => {
                        if *n % piece == 0 {
                            f(piece_start..i);
                            piece_start = i;
                        }
                        *n += 1;
                    }
                    None => {
                        word = Some((i, 1));
                        piece_start = i;
                    }
                }
                continue;
            }
            if word.take().is_some() {
                f(piece_start..i);
            }
            if !c.is_whitespace() && !c.is_control() {
                f(i..i + c.len_utf8());
            }
        }
        if word.is_some() {
            f(piece_start..text.len());
        }
    }
}

impl TokenCounter for HeuristicCounter {
    fn count(&self, text: &str) -> Result<usize> {
        let mut n = 0;
        self.visit(text, |_| n += 1);
        Ok(n)
    }

    fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
        let mut v = Vec::new();
        self.visit(text, |r| v.push(r));
        Ok(v)
    }

    fn max_tokens(&self) -> Option<usize> {
        self.max_tokens
    }

    fn additive_at_whitespace(&self) -> bool {
        true
    }
}

#[cfg(feature = "embed")]
pub use embedder::EmbedderCounter;

#[cfg(feature = "embed")]
mod embedder {
    use super::TokenCounter;
    use crate::error::{Error, Result};
    use std::ops::Range;

    /// [`TokenCounter`] over the embedding model's own tokenizer.
    ///
    /// `additive_at_whitespace` is false unless [`EmbedderCounter::assume_additive`]
    /// is called: a BERT-style tokenizer (whitespace and punctuation
    /// pre-tokenizer, as `bge-small-en-v1.5` has) is additive at whitespace,
    /// but that is a property of the model's `tokenizer.json`, not something
    /// the embed crate reports. `ingest-bench chunk-stats --check-additive`
    /// measures it on a corpus.
    pub struct EmbedderCounter<'e> {
        embedder: &'e embed::Embedder,
        budget: usize,
        additive: bool,
    }

    impl<'e> EmbedderCounter<'e> {
        /// Wraps an embedder; reads its document token budget once.
        pub fn new(embedder: &'e embed::Embedder) -> Result<Self> {
            let budget = embedder.document_token_budget().map_err(|e| Error::Counter(e.to_string()))?;
            Ok(EmbedderCounter { embedder, budget, additive: false })
        }

        /// Declares the tokenizer additive at whitespace (see the type docs).
        pub fn assume_additive(mut self, yes: bool) -> Self {
            self.additive = yes;
            self
        }
    }

    impl TokenCounter for EmbedderCounter<'_> {
        fn count(&self, text: &str) -> Result<usize> {
            self.embedder.count_tokens(text).map_err(|e| Error::Counter(e.to_string()))
        }

        fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
            self.embedder.token_spans(text).map_err(|e| Error::Counter(e.to_string()))
        }

        fn max_tokens(&self) -> Option<usize> {
            Some(self.budget)
        }

        fn additive_at_whitespace(&self) -> bool {
            self.additive
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn heuristic_counts_and_spans_agree() {
        let c = HeuristicCounter::default();
        let t = "Hello, wörld! internationalisation 中文字 x";
        let spans = c.token_spans(t).unwrap();
        assert_eq!(spans.len(), c.count(t).unwrap());
        for s in &spans {
            assert!(t.is_char_boundary(s.start) && t.is_char_boundary(s.end));
            assert!(!t[s.clone()].trim().is_empty());
        }
        // "internationalisation" is 20 chars: 1 + 19/6 = 4 pieces.
        assert_eq!(c.count("internationalisation").unwrap(), 4);
        assert_eq!(c.count("中文字").unwrap(), 3);
    }

    #[test]
    fn heuristic_is_additive_at_whitespace() {
        let c = HeuristicCounter::default();
        let a = "The quick, brown fox.";
        let b = "Jumps over 中文.";
        let joined = format!("{a} \n\t{b}");
        assert_eq!(c.count(&joined).unwrap(), c.count(a).unwrap() + c.count(b).unwrap());
    }
}
