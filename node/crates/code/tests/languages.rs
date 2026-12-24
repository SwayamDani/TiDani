//! Per-language symbol extraction against the fixtures in `tests/fixtures`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use code::{analyze, check_queries, detect, ApproxCounter, Language, Options, Status};
use std::path::Path;

fn load(name: &str) -> (String, std::path::PathBuf) {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    (std::fs::read_to_string(&p).unwrap(), p)
}

/// "kind qualified.name" for every symbol of the fixture.
fn symbols(name: &str) -> Vec<String> {
    let (text, path) = load(name);
    let f = analyze(&path, &text, &ApproxCounter, &Options::default()).unwrap();
    assert_eq!(f.status, Status::Parsed, "{name} should parse cleanly");
    f.symbols.iter().map(|s| format!("{} {}", s.kind.as_str(), s.qualified_name)).collect()
}

fn check(name: &str, expected: &[&str]) {
    let got = symbols(name);
    assert_eq!(got, expected, "symbols of {name}");
}

#[test]
fn every_query_compiles() {
    for l in Language::ALL {
        assert!(l.is_available(), "{} grammar missing", l.name());
        check_queries(l).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn python() {
    check(
        "sample.py",
        &[
            "const MAX_ITEMS",
            "function top_level",
            "class Greeter",
            "const Greeter.GREETING",
            "method Greeter.__init__",
            "method Greeter.helper",
            "class Greeter.Nested",
            "method Greeter.Nested.deep",
            "function fetch",
        ],
    );
}

#[test]
fn python_docs_decorators_and_signature() {
    let (text, path) = load("sample.py");
    let f = analyze(&path, &text, &ApproxCounter, &Options::default()).unwrap();
    let top = f.symbols.iter().find(|s| s.name == "top_level").unwrap();
    assert_eq!(top.doc.as_deref(), Some("Adds two numbers."));
    assert_eq!(top.signature, "def top_level(a: int, b: int = 2) -> int:");
    assert_eq!((top.start_line, top.end_line), (9, 14));
    let g = f.symbols.iter().find(|s| s.name == "Greeter").unwrap();
    // The decorator belongs to the declaration.
    assert!(text[g.span.clone()].starts_with("@decorator"));
    assert_eq!(g.signature, "class Greeter(Base):");
    // Locals are not symbols.
    assert!(!f.defined_names.contains(&"inner".to_string()));
    assert!(!f.defined_names.contains(&"LOCAL_CONST".to_string()));
    assert!(!f.defined_names.contains(&"lower_case".to_string()));
}

#[test]
fn javascript() {
    check(
        "sample.js",
        &[
            "const MAX",
            "function handler",
            "function add",
            "class Animal",
            "method Animal.constructor",
            "method Animal.speak",
            "method Animal.create",
            "function legacy",
        ],
    );
}

#[test]
fn typescript() {
    check(
        "sample.ts",
        &[
            "interface WombatRequest",
            "type Id",
            "enum Color",
            "const LIMIT",
            "function run",
            "class Service",
            "method Service.constructor",
            "method Service.get",
            "method Service.stop",
            "module Util",
            "function Util.helper",
            "function arrow",
        ],
    );
}

#[test]
fn tsx_uses_its_own_grammar() {
    check("sample.tsx", &["interface Props", "function Header", "function Footer", "class Page", "method Page.render"]);
}

#[test]
fn go() {
    check(
        "sample.go",
        &[
            "const MaxItems",
            "const A",
            "const B",
            "const Global",
            "struct Server",
            "interface Handler",
            "type ID",
            "function HandleTapirWebhook",
            "method Server.Start",
            "method Server.Name2",
        ],
    );
    let (text, path) = load("sample.go");
    let f = analyze(&path, &text, &ApproxCounter, &Options::default()).unwrap();
    let h = f.symbols.iter().find(|s| s.name == "HandleTapirWebhook").unwrap();
    assert_eq!(h.signature, "func HandleTapirWebhook(w http.ResponseWriter, r *http.Request)");
    assert_eq!(h.doc.as_deref(), Some("HandleTapirWebhook receives callbacks from the Tapir billing provider"));
}

#[test]
fn rust() {
    check(
        "sample.rs",
        &[
            "const MULVOM_LIMIT",
            "const GLOBAL",
            "struct Point",
            "enum Shape",
            "trait Area",
            "method Area.area",
            "method Area.name",
            "impl Point",
            "method Point.new",
            "impl Shape",
            "method Shape.area",
            "module util",
            "function util.helper",
            "type Alias",
            "function platypus_checksum",
            "macro twice",
        ],
    );
    let (text, path) = load("sample.rs");
    let f = analyze(&path, &text, &ApproxCounter, &Options::default()).unwrap();
    let p = f.symbols.iter().find(|s| s.name == "Point" && s.kind.as_str() == "struct").unwrap();
    // The doc comment and the derive attribute are part of the leading text.
    assert!(text[p.leading_start..].starts_with("/// A point."));
    assert_eq!(p.doc.as_deref(), Some("A point."));
}

#[test]
fn java() {
    check(
        "Sample.java",
        &[
            "class Ledger",
            "const Ledger.LIMIT",
            "method Ledger.Ledger",
            "method Ledger.reconcile",
            "class Ledger.Inner",
            "method Ledger.Inner.go",
            "interface Auditable",
            "method Auditable.audit",
            "enum Mode",
            "struct Pair",
        ],
    );
}

#[test]
fn c() {
    check(
        "sample.c",
        &[
            "const LIMIT",
            "struct point",
            "enum color",
            "type node_t",
            "struct node",
            "const MAXV",
            "function add",
            "function make",
        ],
    );
}

#[test]
fn cpp() {
    check(
        "sample.cpp",
        &[
            "module geo",
            "class geo.Shape",
            "method geo.Shape.area",
            "method geo.Shape.describe",
            "struct geo.Point",
            "function geo.distance",
            "function Shape_helper",
            "method geo.Shape.extra",
            "function maxOf",
        ],
    );
}

#[test]
fn csharp() {
    check(
        "sample.cs",
        &[
            "module Acme.Billing",
            "class Acme.Billing.Invoice",
            "const Acme.Billing.Invoice.Max",
            "property Acme.Billing.Invoice.Id",
            "method Acme.Billing.Invoice.Invoice",
            "method Acme.Billing.Invoice.Total",
            "method Acme.Billing.Invoice.Dispose",
            "interface Acme.Billing.IPayable",
            "method Acme.Billing.IPayable.Pay",
            "struct Acme.Billing.Money",
            "enum Acme.Billing.Status",
            "class Acme.Billing.Person",
        ],
    );
}

#[test]
fn ruby() {
    check(
        "sample.rb",
        &[
            "const MAX_ITEMS",
            "module Billing",
            "const Billing.RATE",
            "class Billing.Ledger",
            "const Billing.Ledger.LIMIT",
            "method Billing.Ledger.initialize",
            "method Billing.Ledger.total",
            "method Billing.Ledger.build",
            "method resolve_remreas_hourkclean",
        ],
    );
}

#[test]
fn php() {
    check(
        "sample.php",
        &[
            "const MAX",
            "class User",
            "const User.TABLE",
            "method User.__construct",
            "method User.find",
            "interface Jsonable",
            "method Jsonable.toJson",
            "trait Loggable",
            "method Loggable.log",
            "enum Suit",
            "function helper",
        ],
    );
}

#[test]
fn kotlin() {
    check(
        "sample.kt",
        &[
            "const LIMIT",
            "class Repo",
            "method Repo.create",
            "method Repo.fetch",
            "interface Store",
            "method Store.save",
            "object Registry",
            "method Registry.register",
            "enum Level",
            "function topLevel",
        ],
    );
}

#[test]
fn swift() {
    check(
        "sample.swift",
        &[
            "const maxItems",
            "trait Shape",
            "method Shape.area",
            "struct Circle",
            "method Circle.area",
            "class Canvas",
            "method Canvas.draw",
            "enum Direction",
            "impl Canvas",
            "method Canvas.clear",
            "function helper",
        ],
    );
}

#[test]
fn scala() {
    check(
        "sample.scala",
        &[
            "const MaxItems",
            "class Repo",
            "method Repo.fetch",
            "const Repo.limit",
            "object Registry",
            "method Registry.register",
            "trait Store",
            "method Store.save",
            "class Pair",
            "function helper",
            "enum Color",
        ],
    );
}

#[test]
fn bash() {
    check("sample.sh", &["const MAX_ITEMS", "const LIMIT", "function greet", "function cleanup"]);
}

#[test]
fn sql() {
    check("sample.sql", &["table orders", "view big_orders", "index idx_orders_total", "function add_tax"]);
}

#[test]
fn detection_by_extension_name_and_shebang() {
    let cases = [
        ("a.py", "", Some(Language::Python)),
        ("a.PY", "", Some(Language::Python)),
        ("a.tsx", "", Some(Language::Tsx)),
        ("a.mjs", "", Some(Language::JavaScript)),
        ("a.go", "", Some(Language::Go)),
        ("a.rs", "", Some(Language::Rust)),
        ("a.rb", "", Some(Language::Ruby)),
        ("Rakefile", "", Some(Language::Ruby)),
        (".bashrc", "", Some(Language::Bash)),
        ("a.hpp", "", Some(Language::Cpp)),
        ("a.h", "int x;\n", Some(Language::C)),
        ("a.h", "namespace a {\n}\n", Some(Language::Cpp)),
        ("run", "#!/usr/bin/env python3\n", Some(Language::Python)),
        ("run", "#!/bin/bash\n", Some(Language::Bash)),
        ("run", "#!/usr/bin/env -S node --flag\n", Some(Language::JavaScript)),
        ("run", "#!/usr/bin/ruby\n", Some(Language::Ruby)),
        ("run", "no shebang\n", None),
        ("notes.txt", "#!/bin/sh\n", None),
        ("a.zzq", "", None),
    ];
    for (name, text, want) in cases {
        assert_eq!(detect(Path::new(name), text), want, "{name}");
    }
    for l in Language::ALL {
        assert_eq!(Language::from_name(l.name()), Some(l));
    }
}
