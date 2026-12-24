//! Prints the syntax tree of a file, with field names, to help write queries.
//!
//! `cargo run -p swarm-code --example dump_tree -- path/to/file [language]`

use std::path::Path;

fn walk(node: tree_sitter::Node, src: &[u8], depth: usize, field: Option<&str>, out: &mut String) {
    let max: usize = std::env::var("DEPTH").ok().and_then(|d| d.parse().ok()).unwrap_or(99);
    if depth > max {
        return;
    }
    if !node.is_named() {
        return;
    }
    let text: String = String::from_utf8_lossy(&src[node.start_byte()..node.end_byte()])
        .chars()
        .take(30)
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    out.push_str(&format!(
        "{}{}{} [{}-{}] {:?}\n",
        "  ".repeat(depth),
        field.map(|f| format!("{f}: ")).unwrap_or_default(),
        node.kind(),
        node.start_byte(),
        node.end_byte(),
        text
    ));
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            walk(cursor.node(), src, depth + 1, cursor.field_name(), out);
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = Path::new(args.get(1).map(String::as_str).unwrap_or("-"));
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lang = args.get(2).and_then(|n| code::Language::from_name(n)).or_else(|| code::detect(path, &text));
    let Some(grammar) = lang.and_then(|l| l.grammar()) else {
        eprintln!("unknown or unavailable language");
        return;
    };
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&grammar).is_err() {
        return;
    }
    let Some(tree) = parser.parse(&text, None) else {
        return;
    };
    let mut out = String::new();
    walk(tree.root_node(), text.as_bytes(), 0, None, &mut out);
    print!("{out}");
}
