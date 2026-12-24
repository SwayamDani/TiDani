//! Prints the symbols and chunks of a file.
//!
//! `cargo run -p swarm-code --example show -- path/to/file [budget]`

use code::{analyze, ApproxCounter, Options};
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: show FILE [BUDGET]");
        return;
    };
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut opts = Options::default();
    if let Some(b) = args.get(2).and_then(|b| b.parse().ok()) {
        opts.budget_tokens = b;
    }
    match analyze(Path::new(path), &text, &ApproxCounter, &opts) {
        Ok(f) => {
            println!("language {:?} status {:?}", f.language, f.status);
            for s in &f.symbols {
                println!(
                    "{:<10} {:<28} L{}-{} sig={:?} doc={:?}",
                    s.kind.as_str(),
                    s.qualified_name,
                    s.start_line,
                    s.end_line,
                    s.signature,
                    s.doc
                );
            }
            println!("names {:?}", f.defined_names);
            for c in &f.chunks {
                println!(
                    "chunk {} {:?} {}tok kind={} ref={:?} ctx={:?} forced={}",
                    c.ordinal, c.span, c.tokens, c.unit_kind, c.unit_ref, c.context, c.forced_split
                );
            }
        }
        Err(e) => eprintln!("error: {e}"),
    }
}
