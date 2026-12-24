//! Symbol extraction: tag queries per language, then nesting, qualified
//! names, signatures and leading documentation.
//!
//! # Query conventions
//!
//! Each `queries/<language>.scm` file holds patterns with these captures:
//!
//! * `@def.<kind>` on the declaration node (one of the kinds of
//!   [`SymbolKind::from_capture`]);
//! * `@name` on the node that names it (a declarator chain is followed down to
//!   its identifier; `a::b::c` is split into a scope and the name `c`);
//! * `@scope` (optional, repeatable) on nodes that qualify the name, such as a
//!   Go method's receiver type.
//!
//! When several patterns capture the same declaration node, the pattern that
//! comes last in the file wins, so a generic pattern is followed by the more
//! specific ones.

use crate::lang::Language;
use std::ops::Range;
use std::sync::OnceLock;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Query, QueryCursor, Tree};

/// What a symbol is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    /// A free function.
    Function,
    /// A function that belongs to a class-like container.
    Method,
    /// A class (also Kotlin/Scala classes and Swift classes).
    Class,
    /// A struct, union or record-like value type.
    Struct,
    /// An enumeration.
    Enum,
    /// A trait or protocol.
    Trait,
    /// An interface.
    Interface,
    /// A module, namespace or package-like container.
    Module,
    /// A constant or top-level immutable binding.
    Const,
    /// A type alias.
    Type,
    /// A Rust `impl` block or a Swift/Kotlin extension; named after the type.
    Impl,
    /// A singleton object (Kotlin, Scala).
    Object,
    /// A macro definition.
    Macro,
    /// A property or accessor-bearing member (C#).
    Property,
    /// A SQL table.
    Table,
    /// A SQL view.
    View,
    /// A SQL index.
    Index,
}

impl SymbolKind {
    /// Stable lower-case name; this is what the index stores as `unit_kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Class => "class",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Interface => "interface",
            SymbolKind::Module => "module",
            SymbolKind::Const => "const",
            SymbolKind::Type => "type",
            SymbolKind::Impl => "impl",
            SymbolKind::Object => "object",
            SymbolKind::Macro => "macro",
            SymbolKind::Property => "property",
            SymbolKind::Table => "table",
            SymbolKind::View => "view",
            SymbolKind::Index => "index",
        }
    }

    fn from_capture(name: &str) -> Option<SymbolKind> {
        Some(match name.strip_prefix("def.")? {
            "function" => SymbolKind::Function,
            "method" => SymbolKind::Method,
            "class" => SymbolKind::Class,
            "struct" => SymbolKind::Struct,
            "enum" => SymbolKind::Enum,
            "trait" => SymbolKind::Trait,
            "interface" => SymbolKind::Interface,
            "module" => SymbolKind::Module,
            "const" => SymbolKind::Const,
            "type" => SymbolKind::Type,
            "impl" => SymbolKind::Impl,
            "object" => SymbolKind::Object,
            "macro" => SymbolKind::Macro,
            "property" => SymbolKind::Property,
            "table" => SymbolKind::Table,
            "view" => SymbolKind::View,
            "index" => SymbolKind::Index,
            _ => return None,
        })
    }

    /// Whether members of this kind are methods and its name qualifies them.
    pub fn is_container(self) -> bool {
        matches!(
            self,
            SymbolKind::Class
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Trait
                | SymbolKind::Interface
                | SymbolKind::Impl
                | SymbolKind::Object
                | SymbolKind::Module
        )
    }

    fn owns_methods(self) -> bool {
        self.is_container() && self != SymbolKind::Module
    }
}

/// A named definition found in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// The defined name as written (`resolve_remreas_hourkclean`, `Start`).
    pub name: String,
    /// What it is.
    pub kind: SymbolKind,
    /// Dotted path through the enclosing symbols (`Server.Start`).
    pub qualified_name: String,
    /// Byte span of the declaration, including wrappers such as decorators
    /// and `export`, excluding the leading comment.
    pub span: Range<usize>,
    /// Start byte of the leading comment and attributes, equal to
    /// `span.start` when there are none.
    pub leading_start: usize,
    /// First line of the declaration, 1-based.
    pub start_line: u32,
    /// Last line of the declaration, 1-based, inclusive.
    pub end_line: u32,
    /// The declaration up to its body (`func (s *Server) Start(port int) error`).
    pub signature: String,
    /// The leading documentation comment (or Python docstring), markers removed.
    pub doc: Option<String>,
    /// Index of the enclosing symbol in the file's symbol list.
    pub parent: Option<usize>,
    /// The parser reported an error inside the declaration.
    pub has_error: bool,
}

const MAX_SIGNATURE_BYTES: usize = 512;
const MAX_NAME_BYTES: usize = 200;

struct CompiledQuery {
    query: Query,
    kinds: Vec<Option<SymbolKind>>,
    name_idx: Option<u32>,
    scope_idx: Option<u32>,
}

static QUERIES: [OnceLock<Result<CompiledQuery, String>>; 17] = [const { OnceLock::new() }; 17];

fn compiled(lang: Language) -> Result<&'static CompiledQuery, String> {
    let slot = &QUERIES[Language::ALL.iter().position(|l| *l == lang).unwrap_or(0)];
    slot.get_or_init(|| {
        let grammar = lang.grammar().ok_or_else(|| "grammar not compiled in".to_string())?;
        let query =
            Query::new(&grammar, lang.query_source()).map_err(|e| format!("{}: query error: {e}", lang.name()))?;
        let names = query.capture_names();
        let kinds = names.iter().map(|n| SymbolKind::from_capture(n)).collect();
        let name_idx = names.iter().position(|n| *n == "name").map(|i| i as u32);
        let scope_idx = names.iter().position(|n| *n == "scope").map(|i| i as u32);
        Ok(CompiledQuery { query, kinds, name_idx, scope_idx })
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// Compiles every query of the built-in languages; used by tests to fail
/// loudly on a query that no longer matches its grammar.
pub fn check_queries(lang: Language) -> Result<(), String> {
    compiled(lang).map(|_| ())
}

/// Nodes inside which declarations are local, not symbols.
fn is_function_scope(lang: Language, kind: &str) -> bool {
    let common = matches!(
        kind,
        "function_definition"
            | "function_declaration"
            | "method_declaration"
            | "method_definition"
            | "constructor_declaration"
            | "arrow_function"
            | "function_expression"
            | "function"
            | "generator_function"
            | "generator_function_declaration"
            | "lambda_expression"
            | "lambda"
            | "closure_expression"
            | "func_literal"
            | "function_item"
            | "anonymous_function"
            | "lambda_literal"
            | "init_declaration"
            | "local_function_statement"
            | "accessor_declaration"
    );
    match lang {
        Language::Ruby => matches!(kind, "method" | "singleton_method" | "block" | "do_block"),
        // A Scala `val` in a template body is a member; in a block it is local.
        Language::Scala => common || kind == "block",
        Language::Sql => kind == "create_function",
        _ => common,
    }
}

/// Parent nodes that belong to a declaration and are folded into its span.
fn wraps(lang: Language, parent: Node) -> bool {
    let k = parent.kind();
    if matches!(k, "decorated_definition" | "export_statement" | "template_declaration" | "statement") {
        return !(lang == Language::Sql && k != "statement");
    }
    if matches!(k, "type_declaration" | "const_declaration" | "var_declaration") {
        // `type ( A int; B int )` holds several declarations; a single one is
        // the declaration itself.
        let mut cursor = parent.walk();
        let n = parent.named_children(&mut cursor).filter(|c| !c.kind().contains("comment")).count();
        return n == 1;
    }
    false
}

fn outer_node<'t>(lang: Language, def: Node<'t>) -> Node<'t> {
    let mut node = def;
    while let Some(p) = node.parent() {
        if wraps(lang, p) {
            node = p;
        } else {
            break;
        }
    }
    node
}

fn is_trivia(n: Node) -> bool {
    n.kind().contains("comment") || n.kind() == "attribute_item"
}

/// Start byte and comment nodes of the comments and attributes directly above
/// `outer` (no blank line between).
fn leading_trivia<'t>(outer: Node<'t>) -> (usize, Vec<Node<'t>>) {
    let mut start = outer.start_byte();
    let mut docs = Vec::new();
    let mut cur = outer;
    while let Some(prev) = cur.prev_sibling() {
        if !is_trivia(prev) {
            break;
        }
        if prev.end_position().row + 1 < cur.start_position().row {
            break;
        }
        // A comment that trails the previous statement belongs to it.
        if let Some(pp) = prev.prev_sibling() {
            if !is_trivia(pp) && pp.end_position().row == prev.start_position().row {
                break;
            }
        }
        start = prev.start_byte();
        if prev.kind().contains("comment") {
            docs.push(prev);
        }
        cur = prev;
    }
    docs.reverse();
    (start, docs)
}

fn clean_comment(raw: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in raw.lines() {
        let mut t = line.trim();
        t = t.trim_start_matches("/**").trim_start_matches("/*!").trim_start_matches("/*");
        t = t.trim_end_matches("*/");
        let t = t.trim();
        let t = ["///", "//!", "//", "--", "#", "*"].iter().find_map(|p| t.strip_prefix(p)).unwrap_or(t);
        out.push(t.trim().to_string());
    }
    while out.first().is_some_and(|l| l.is_empty()) {
        out.remove(0);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

fn python_docstring(def: Node, src: &str) -> Option<String> {
    let body = def.child_by_field_name("body")?;
    let first = body.named_child(0)?;
    if first.kind() != "expression_statement" {
        return None;
    }
    let s = first.named_child(0)?;
    if s.kind() != "string" {
        return None;
    }
    let mut cursor = s.walk();
    let content: String = s
        .named_children(&mut cursor)
        .filter(|c| c.kind() == "string_content")
        .filter_map(|c| src.get(c.byte_range()))
        .collect();
    let content = content.trim();
    (!content.is_empty()).then(|| content.to_string())
}

fn is_body_kind(kind: &str) -> bool {
    matches!(
        kind,
        "block"
            | "body_statement"
            | "compound_statement"
            | "statement_block"
            | "class_body"
            | "enum_class_body"
            | "enum_body"
            | "declaration_list"
            | "field_declaration_list"
            | "enumerator_list"
            | "enum_variant_list"
            | "enum_member_declaration_list"
            | "template_body"
            | "function_body"
            | "constructor_body"
            | "interface_body"
            | "protocol_body"
            | "object_type"
    )
}

fn cap_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn signature(def: Node, src: &str) -> String {
    let start = def.start_byte();
    let mut end = def.end_byte();
    let body = def.child_by_field_name("body").or_else(|| {
        let mut cursor = def.walk();
        let found = def.children(&mut cursor).find(|c| is_body_kind(c.kind()));
        found
    });
    match body {
        Some(b) if b.start_byte() > start => end = b.start_byte(),
        _ => {
            if let Some(nl) = src[start..end].find('\n') {
                end = start + nl;
            }
        }
    }
    let text = src[start..end].trim_end().trim_end_matches('=').trim_end();
    cap_bytes(text, MAX_SIGNATURE_BYTES).trim_end().to_string()
}

/// Descends declarator wrappers (`*make(size_t n)`) to the name node.
fn name_node(mut node: Node) -> Node {
    while node.kind().ends_with("declarator") || node.kind() == "init_declarator" {
        match node.child_by_field_name("declarator") {
            Some(inner) => node = inner,
            None => break,
        }
    }
    node
}

fn split_name(text: &str) -> Option<(Vec<String>, String)> {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_NAME_BYTES || text.contains(['\n', ' ']) {
        // `operator ==`, `~Foo ()` and multi-line names are not identifiers.
        if text.starts_with("operator") && text.len() <= MAX_NAME_BYTES && !text.contains('\n') {
            return Some((Vec::new(), text.to_string()));
        }
        return None;
    }
    let mut parts: Vec<String> = text.split("::").map(str::to_string).collect();
    let name = parts.pop()?;
    if name.is_empty() {
        return None;
    }
    Some((parts, name))
}

struct Raw<'t> {
    def: Node<'t>,
    pattern: usize,
    kind: SymbolKind,
    name: String,
    scope: Vec<String>,
}

/// Runs the language's tag query over `tree` and builds the symbol list,
/// sorted by position (outer declarations before the ones they contain).
pub fn extract(lang: Language, tree: &Tree, src: &str) -> Result<Vec<Symbol>, String> {
    let cq = compiled(lang)?;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&cq.query, tree.root_node(), src.as_bytes());
    let mut raws: Vec<Raw> = Vec::new();
    while let Some(m) = matches.next() {
        let mut def = None;
        let mut kind = None;
        let mut name = None;
        let mut scope: Vec<(usize, String)> = Vec::new();
        for c in m.captures {
            if let Some(Some(k)) = cq.kinds.get(c.index as usize) {
                def = Some(c.node);
                kind = Some(*k);
            } else if Some(c.index) == cq.name_idx {
                name = Some(c.node);
            } else if Some(c.index) == cq.scope_idx {
                if let Some(t) = src.get(c.node.byte_range()) {
                    scope.push((c.node.start_byte(), t.trim().to_string()));
                }
            }
        }
        let (Some(def), Some(kind), Some(name)) = (def, kind, name) else {
            continue;
        };
        let name = name_node(name);
        let Some(text) = src.get(name.byte_range()) else {
            continue;
        };
        let Some((mut path, name)) = split_name(text) else {
            continue;
        };
        scope.sort();
        let mut full: Vec<String> = scope.into_iter().map(|(_, s)| s).collect();
        full.append(&mut path);
        raws.push(Raw { def, pattern: m.pattern_index, kind, name, scope: full });
    }

    // One symbol per declaration node: the last matching pattern wins.
    raws.sort_by_key(|r| (r.def.id(), r.pattern));
    let mut best: Vec<Raw> = Vec::new();
    for r in raws {
        match best.last_mut() {
            Some(last) if last.def.id() == r.def.id() => *last = r,
            _ => best.push(r),
        }
    }

    // Locals are not symbols.
    best.retain(|r| {
        let mut p = r.def.parent();
        while let Some(n) = p {
            if is_function_scope(lang, n.kind()) {
                return false;
            }
            p = n.parent();
        }
        true
    });

    struct Draft<'t> {
        raw: Raw<'t>,
        outer: Node<'t>,
    }
    let mut drafts: Vec<Draft> = best
        .into_iter()
        .map(|raw| {
            let outer = outer_node(lang, raw.def);
            Draft { raw, outer }
        })
        .collect();
    drafts.sort_by_key(|d| (d.outer.start_byte(), std::cmp::Reverse(d.outer.end_byte())));

    let mut symbols: Vec<Symbol> = Vec::with_capacity(drafts.len());
    let mut stack: Vec<usize> = Vec::new();
    for d in drafts {
        let span = d.outer.start_byte()..d.outer.end_byte();
        while let Some(&top) = stack.last() {
            if symbols[top].span.end >= span.end && symbols[top].span.start <= span.start {
                break;
            }
            stack.pop();
        }
        // A container is the parent only when it really contains the span
        // (equal spans, such as a decorator wrapper, do not nest).
        let parent = stack.last().copied().filter(|&p| symbols[p].span != span);
        let mut kind = d.raw.kind;
        if kind == SymbolKind::Function {
            let in_class = parent.is_some_and(|p| symbols[p].kind.owns_methods());
            let scoped = !d.raw.scope.is_empty() && lang == Language::Cpp;
            if in_class || scoped {
                kind = SymbolKind::Method;
            }
        }
        let mut path: Vec<&str> = Vec::new();
        // Only containers qualify their members (`typedef struct node {..} node_t`
        // does not make `node` a member of `node_t`).
        let mut qparent = parent;
        while let Some(p) = qparent {
            if symbols[p].kind.is_container() {
                break;
            }
            qparent = symbols[p].parent;
        }
        if let Some(p) = qparent {
            path.push(&symbols[p].qualified_name);
        }
        let scope_joined = d.raw.scope.join(".");
        let skip_scope = qparent.is_some_and(|p| symbols[p].qualified_name.ends_with(&scope_joined));
        if !d.raw.scope.is_empty() && !skip_scope {
            path.push(&scope_joined);
        }
        path.push(&d.raw.name);
        let qualified_name = path.join(".");

        let (leading_start, docs) = leading_trivia(d.outer);
        let mut doc = if docs.is_empty() {
            None
        } else {
            let raw: Vec<&str> = docs.iter().filter_map(|n| src.get(n.byte_range())).collect();
            let c = clean_comment(&raw.join("\n"));
            (!c.is_empty()).then_some(c)
        };
        if lang == Language::Python {
            if let Some(ds) = python_docstring(d.raw.def, src) {
                doc = Some(ds);
            }
        }
        symbols.push(Symbol {
            name: d.raw.name,
            kind,
            qualified_name,
            span: span.clone(),
            leading_start,
            start_line: d.outer.start_position().row as u32 + 1,
            end_line: {
                let e = d.outer.end_position();
                let s = d.outer.start_position();
                // A node that swallows its final newline ends at column 0.
                (if e.column == 0 && e.row > s.row { e.row } else { e.row + 1 }) as u32
            },
            signature: signature(d.raw.def, src),
            doc,
            parent,
            has_error: d.outer.has_error(),
        });
        stack.push(symbols.len() - 1);
    }
    Ok(symbols)
}
