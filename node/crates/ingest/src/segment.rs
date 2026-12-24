//! Sentence and line segmentation over byte ranges of a text, shared by the
//! chunker (to split an element that alone exceeds the budget) and passage
//! selection.
//!
//! The sentence rules are deliberately small and language-agnostic, and run
//! lazily, so a paragraph of any size is segmented in constant memory:
//!
//! - `.` `!` `?` `…` end a sentence when followed (after closing quotes and
//!   brackets) by whitespace and then by something that is not a lowercase
//!   letter. A `.` after a known abbreviation (`e.g.`, `Dr.`, `Fig.`), a single
//!   letter (an initial) or inside a number (`3.7`) does not end a sentence.
//! - `。` `！` `？` and their full-width forms end a sentence without needing
//!   whitespace.
//! - A single line break does not end a sentence (hard-wrapped prose); a
//!   blank line always does.
//!
//! Every returned range starts and ends at a character boundary, does not
//! start or end with whitespace, and ranges are in order and disjoint.

use std::ops::Range;

/// Abbreviations (lower case, without the dot) after which `.` does not end
/// a sentence.
const ABBREVIATIONS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "vs", "etc", "e.g", "i.e", "eg", "ie", "cf", "fig", "figs",
    "no", "nos", "vol", "pp", "p", "ch", "sec", "art", "approx", "inc", "ltd", "co", "corp", "dept", "est", "jan",
    "feb", "mar", "apr", "jun", "jul", "aug", "sep", "sept", "oct", "nov", "dec", "mt", "ft", "al", "eq", "ref",
    "resp", "u.s", "u.k", "a.m", "p.m",
];

fn is_closing(c: char) -> bool {
    matches!(c, '"' | '\'' | ')' | ']' | '}' | '»' | '”' | '’' | '」' | '』' | '）' | '】' | '〉' | '》')
}

fn is_cjk_terminator(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '｡' | '︒')
}

fn is_latin_terminator(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…' | '‼' | '⁇' | '⁈' | '⁉')
}

/// Lazily yields the sentences of `text[range]`.
pub struct Sentences<'a> {
    text: &'a str,
    pos: usize,
    end: usize,
}

/// Sentences of `text[range]`; see the module docs for the rules.
pub fn sentences(text: &str, range: Range<usize>) -> Sentences<'_> {
    Sentences { text, pos: range.start, end: range.end.min(text.len()) }
}

impl<'a> Sentences<'a> {
    /// Whether a `.` at byte `dot` is an abbreviation, initial or number.
    fn dot_is_not_final(&self, start: usize, dot: usize) -> bool {
        let before = &self.text[start..dot];
        let word_start = before
            .char_indices()
            .rev()
            .find(|&(_, c)| c.is_whitespace() || c == '(' || c == '"')
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        let word = &before[word_start..];
        if word.is_empty() {
            return false;
        }
        let mut chars = word.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            // A single letter: an initial ("J. Smith") or a list label.
            return c.is_alphabetic() && c.is_uppercase();
        }
        let lower = word.to_lowercase();
        ABBREVIATIONS.contains(&lower.as_str())
    }
}

impl Iterator for Sentences<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        let text = self.text;
        // Skip leading whitespace.
        let rest = &text[self.pos..self.end];
        let lead = rest.len() - rest.trim_start().len();
        self.pos += lead;
        if self.pos >= self.end {
            return None;
        }
        let start = self.pos;
        let mut it = text[start..self.end].char_indices().peekable();
        let mut prev_newline = false;
        while let Some((off, c)) = it.next() {
            let i = start + off;
            if c == '\n' {
                if prev_newline {
                    // Blank line: the sentence ends before it.
                    return Some(self.finish(start, i));
                }
                prev_newline = true;
                continue;
            }
            if c == '\r' || (prev_newline && c.is_whitespace()) {
                continue;
            }
            prev_newline = false;
            if is_cjk_terminator(c) {
                let mut cut = i + c.len_utf8();
                while let Some(&(o2, c2)) = it.peek() {
                    if is_closing(c2) || is_cjk_terminator(c2) {
                        cut = start + o2 + c2.len_utf8();
                        it.next();
                    } else {
                        break;
                    }
                }
                return Some(self.finish(start, cut));
            }
            if !is_latin_terminator(c) {
                continue;
            }
            // Runs like "?!" or "..." end together.
            let mut cut = i + c.len_utf8();
            while let Some(&(o2, c2)) = it.peek() {
                if is_latin_terminator(c2) || is_closing(c2) {
                    cut = start + o2 + c2.len_utf8();
                    it.next();
                } else {
                    break;
                }
            }
            // Must be followed by whitespace (or the end).
            let after = &text[cut..self.end];
            let Some(next_char) = after.chars().next() else {
                return Some(self.finish(start, cut));
            };
            if !next_char.is_whitespace() {
                continue;
            }
            let following = after.trim_start();
            let Some(f) = following.chars().next() else {
                return Some(self.finish(start, cut));
            };
            if f.is_lowercase() {
                continue;
            }
            if c == '.' && cut == i + 1 && self.dot_is_not_final(start, i) {
                continue;
            }
            return Some(self.finish(start, cut));
        }
        Some(self.finish(start, self.end))
    }
}

impl Sentences<'_> {
    fn finish(&mut self, start: usize, end: usize) -> Range<usize> {
        self.pos = end;
        let trimmed = self.text[start..end].trim_end();
        start..start + trimmed.len()
    }
}

/// Lines of `text[range]` that are not blank, without their line terminator
/// and trailing whitespace. Leading indentation is kept.
pub fn lines(text: &str, range: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
    let base = range.start;
    let slice = &text[range];
    let mut pos = 0usize;
    std::iter::from_fn(move || loop {
        if pos >= slice.len() {
            return None;
        }
        let end = memchr::memchr(b'\n', &slice.as_bytes()[pos..]).map(|o| pos + o).unwrap_or(slice.len());
        let line = &slice[pos..end];
        let start = pos;
        pos = end + 1;
        let t = line.trim_end();
        if t.trim_start().is_empty() {
            continue;
        }
        return Some(base + start..base + start + t.len());
    })
}

/// `range` with leading and trailing whitespace removed.
pub fn trim(text: &str, range: Range<usize>) -> Range<usize> {
    let s = &text[range.clone()];
    let lead = s.len() - s.trim_start().len();
    let t = s.trim();
    range.start + lead..range.start + lead + t.len()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn sents(t: &str) -> Vec<&str> {
        sentences(t, 0..t.len()).map(|r| &t[r]).collect()
    }

    #[test]
    fn basic_sentences() {
        assert_eq!(sents("Hello world. This is it! Really? yes."), vec!["Hello world.", "This is it!", "Really? yes."]);
    }

    #[test]
    fn abbreviations_and_numbers() {
        assert_eq!(
            sents("Dr. Smith saw e.g. Fig. 3 at 3.7 m. Then J. Doe left."),
            vec!["Dr. Smith saw e.g. Fig. 3 at 3.7 m.", "Then J. Doe left."]
        );
    }

    #[test]
    fn wrapped_lines_and_blank_lines() {
        assert_eq!(
            sents("A sentence that\nwraps here. Next one\n\nNew para."),
            vec!["A sentence that\nwraps here.", "Next one", "New para."]
        );
        assert_eq!(sents("a\r\n\r\nb"), vec!["a", "b"]);
    }

    #[test]
    fn cjk() {
        assert_eq!(sents("今日は晴れ。明日は雨！そう？"), vec!["今日は晴れ。", "明日は雨！", "そう？"]);
        assert_eq!(sents("他说：“好。”然后走了。"), vec!["他说：“好。”", "然后走了。"]);
    }

    #[test]
    fn quotes_close_sentences() {
        assert_eq!(sents("He said \"go.\" She went."), vec!["He said \"go.\"", "She went."]);
    }

    #[test]
    fn lines_skip_blank_and_crlf() {
        let t = "a\r\n  \r\n  b  \nc";
        let v: Vec<&str> = lines(t, 0..t.len()).map(|r| &t[r]).collect();
        assert_eq!(v, vec!["a", "  b", "c"]);
    }
}
