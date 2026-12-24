//! What the exact lane looks for in a question.

use swarm_tokenizer::tokenize_query;

/// Most phrases and identifiers taken from one question.
pub const MAX_EXACT_ITEMS: usize = 8;

/// A question taken apart for the lanes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedQuery {
    /// The question with quote characters removed: what the keyword and
    /// dense lanes see.
    pub text: String,
    /// Quoted spans with at least two terms, in order (phrase lane).
    pub phrases: Vec<String>,
    /// Folded terms the tokenizer's classifier marks identifier-like
    /// (`is_identifier_like`), plus single-term quoted spans; each once, in
    /// order.
    pub identifiers: Vec<String>,
}

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{00AB}' | '\u{00BB}')
}

/// Splits `question` into the lanes' inputs. Quotes pair up left to right;
/// an unpaired quote is ignored.
pub fn parse(question: &str) -> ParsedQuery {
    let mut quoted: Vec<String> = Vec::new();
    let mut text = String::with_capacity(question.len());
    let mut open: Option<String> = None;
    for c in question.chars() {
        if is_quote(c) {
            match open.take() {
                Some(s) => quoted.push(s),
                None => open = Some(String::new()),
            }
            text.push(' ');
            continue;
        }
        if let Some(s) = open.as_mut() {
            s.push(c);
        }
        text.push(c);
    }
    let mut out = ParsedQuery { text: text.split_whitespace().collect::<Vec<_>>().join(" "), ..Default::default() };
    let push_id = |out: &mut ParsedQuery, t: String| {
        if out.identifiers.len() < MAX_EXACT_ITEMS && !out.identifiers.contains(&t) {
            out.identifiers.push(t);
        }
    };
    for q in quoted {
        let terms = tokenize_query(&q);
        match terms.len() {
            0 => {}
            1 => push_id(&mut out, terms[0].term.clone()),
            _ => {
                let p = q.split_whitespace().collect::<Vec<_>>().join(" ");
                if out.phrases.len() < MAX_EXACT_ITEMS && !out.phrases.contains(&p) {
                    out.phrases.push(p);
                }
            }
        }
    }
    for t in tokenize_query(question) {
        if t.rare {
            push_id(&mut out, t.term);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_and_identifiers() {
        let p = parse(r#"where is "quarterly budget review" for INV-2029-00418 and getUserById"#);
        assert_eq!(p.phrases, vec!["quarterly budget review"]);
        assert!(p.identifiers.contains(&"inv-2029-00418".to_string()));
        assert!(p.identifiers.contains(&"getuserbyid".to_string()));
        assert!(!p.text.contains('"'));
        assert!(p.text.contains("quarterly budget review"));
    }

    #[test]
    fn plain_question_has_no_exact_items() {
        let p = parse("how much did the budget grow last year");
        assert!(p.phrases.is_empty());
        assert!(p.identifiers.is_empty());
    }

    #[test]
    fn single_quoted_word_is_an_identifier_and_unpaired_quote_ignored() {
        let p = parse(r#"the word "zebra" and an open " quote"#);
        assert_eq!(p.identifiers, vec!["zebra"]);
        assert!(p.phrases.is_empty());
    }
}
