//! A plain chunker for the benchmark: about `target` characters per chunk,
//! cut at line ends where possible. Returns byte ranges into the text.

pub fn chunk(text: &str, target: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = 0;
    let mut last_nl: Option<usize> = None;
    for (i, c) in text.char_indices() {
        chars += 1;
        if c == '\n' {
            last_nl = Some(i + 1);
        }
        if chars >= target {
            let cut = match last_nl {
                Some(n) if n > start && (n - start) * 2 > (i - start) => n,
                _ => i + c.len_utf8(),
            };
            out.push((start, cut));
            start = cut;
            chars = text[start..i + c.len_utf8()].chars().count();
            last_nl = None;
        }
    }
    if start < text.len() && !text[start..].trim().is_empty() {
        out.push((start, text.len()));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn covers_text() {
        let t = "ab\ncd\nef\n".repeat(100);
        let c = super::chunk(&t, 50);
        assert_eq!(c.first().unwrap().0, 0);
        assert_eq!(c.last().unwrap().1, t.len());
        for w in c.windows(2) {
            assert_eq!(w[0].1, w[1].0);
        }
    }
}
