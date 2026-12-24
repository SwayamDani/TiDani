//! A small owned XML tree over quick-xml's pull parser, by local names
//! (prefixes dropped: OOXML and ODF prefixes are conventional, not fixed).
//! Nesting is capped so a hostile file cannot exhaust the stack in the
//! walkers, which recurse.

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::emit::{CResult, ConvertError};

/// Deepest nesting accepted.
pub const MAX_DEPTH: usize = 400;

/// An element.
#[derive(Debug, Default, Clone)]
pub struct Node {
    /// Local name.
    pub name: String,
    /// Attributes by local name.
    pub attrs: Vec<(String, String)>,
    /// Children in order.
    pub children: Vec<Child>,
}

/// A child of an element.
#[derive(Debug, Clone)]
pub enum Child {
    /// An element.
    El(Node),
    /// Text (entities resolved).
    Text(String),
}

impl Node {
    /// An attribute by local name.
    pub fn attr(&self, local: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == local).map(|(_, v)| v.as_str())
    }

    /// Child elements.
    pub fn elements(&self) -> impl Iterator<Item = &Node> {
        self.children.iter().filter_map(|c| match c {
            Child::El(n) => Some(n),
            Child::Text(_) => None,
        })
    }

    /// First child element of a name.
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.elements().find(|n| n.name == name)
    }

    /// First descendant (depth-first, self excluded) of a name.
    pub fn find(&self, name: &str) -> Option<&Node> {
        for c in self.elements() {
            if c.name == name {
                return Some(c);
            }
            if let Some(n) = c.find(name) {
                return Some(n);
            }
        }
        None
    }

    /// All descendants of a name, outermost only (a match's own
    /// descendants are not searched).
    pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Node>) {
        for c in self.elements() {
            if c.name == name {
                out.push(c);
            } else {
                c.find_all(name, out);
            }
        }
    }

    /// All text below this element, concatenated.
    pub fn text(&self) -> String {
        let mut s = String::new();
        self.collect_text(&mut s);
        s
    }

    fn collect_text(&self, s: &mut String) {
        for c in &self.children {
            match c {
                Child::Text(t) => s.push_str(t),
                Child::El(n) => n.collect_text(s),
            }
        }
    }
}

fn decode(bytes: &[u8]) -> String {
    if let Some((enc, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return enc.decode_without_bom_handling(&bytes[bom..]).0.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{A0}',
        _ => return None,
    })
}

/// Parses a document; the returned node is a synthetic root named
/// `#document` whose children are the top-level elements.
pub fn parse(bytes: &[u8]) -> CResult<Node> {
    let text = decode(bytes);
    let mut r = Reader::from_str(&text);
    {
        let c = r.config_mut();
        c.check_end_names = false;
        c.allow_unmatched_ends = true;
        c.trim_text(false);
    }
    let mut stack: Vec<Node> = vec![Node { name: "#document".into(), ..Default::default() }];
    let attrs_of = |e: &quick_xml::events::BytesStart| -> Vec<(String, String)> {
        e.attributes()
            .with_checks(false)
            .flatten()
            .map(|a| {
                let k = a.key.local_name().as_ref().to_string();
                let v =
                    a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default();
                (k, v)
            })
            .collect()
    };
    let push_text = |stack: &mut Vec<Node>, t: &str| {
        if let Some(top) = stack.last_mut() {
            if let Some(Child::Text(prev)) = top.children.last_mut() {
                prev.push_str(t);
            } else {
                top.children.push(Child::Text(t.to_string()));
            }
        }
    };
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => {
                if stack.len() > MAX_DEPTH {
                    return Err(ConvertError::malformed(format!("XML nested deeper than {MAX_DEPTH}")));
                }
                let name = e.local_name().as_ref().to_string();
                stack.push(Node { name, attrs: attrs_of(&e), children: Vec::new() });
            }
            Ok(Event::Empty(e)) => {
                let name = e.local_name().as_ref().to_string();
                let n = Node { name, attrs: attrs_of(&e), children: Vec::new() };
                if let Some(top) = stack.last_mut() {
                    top.children.push(Child::El(n));
                }
            }
            Ok(Event::End(_)) => {
                if stack.len() > 1 {
                    if let Some(n) = stack.pop() {
                        if let Some(top) = stack.last_mut() {
                            top.children.push(Child::El(n));
                        }
                    }
                }
            }
            Ok(Event::Text(t)) => push_text(&mut stack, &t.xml10_content()),
            Ok(Event::CData(t)) => push_text(&mut stack, &t),
            Ok(Event::GeneralRef(g)) => {
                let c = match g.resolve_char_ref() {
                    Ok(Some(c)) => Some(c),
                    _ => entity(&g),
                };
                if let Some(c) = c {
                    push_text(&mut stack, c.encode_utf8(&mut [0; 4]));
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => {
                // A truncated or corrupt part: keep what was read if there is
                // anything, as a browser would; otherwise it is malformed.
                if stack.len() <= 1 && stack.first().is_none_or(|d| d.children.is_empty()) {
                    return Err(ConvertError::malformed(format!("XML: {e}")));
                }
                break;
            }
        }
    }
    while stack.len() > 1 {
        if let Some(n) = stack.pop() {
            if let Some(top) = stack.last_mut() {
                top.children.push(Child::El(n));
            }
        }
    }
    stack.pop().ok_or_else(|| ConvertError::malformed("empty XML"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entities_and_namespaces() {
        let d =
            parse(br#"<?xml version="1.0"?><w:doc xmlns:w="x"><w:p w:val="a">A &amp; B&#x41;<w:t/>C</w:p></w:doc>"#)
                .unwrap();
        let p = d.find("p").unwrap();
        assert_eq!(p.attr("val"), Some("a"));
        assert_eq!(p.text(), "A & BAC");
    }

    #[test]
    fn deep_nesting_is_refused() {
        let s = "<a>".repeat(MAX_DEPTH + 10);
        assert!(parse(s.as_bytes()).is_err());
    }
}
