//! The convert worker and a small CLI.
//!
//! - `convert-worker worker`: worker mode (the protocol in
//!   `convert::worker`); this is what `convert::isolate` starts in tests and
//!   what the node binary's own worker mode must mirror (install
//!   `convert::alloc::Limited` as the global allocator, call
//!   `convert::worker::run`).
//! - `convert-worker convert FILE...`: convert in-process and print a
//!   summary per file (`--text` adds the text, `--elements` the elements).
//! - `convert-worker isolated FILE...`: the same through a worker process.
//! - `convert-worker registry`: the format registry as JSON.
//!
//! `CONVERT_WORKER_TEST_HOOK` (worker mode only) makes the worker
//! misbehave on purpose so the parent's handling can be tested: `stall`
//! sleeps before converting, `abort` aborts, `garbage` writes an invalid frame, `overrun` sends an
//! element past the text. It is read by this binary, not by the library.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use convert::alloc::Limited;
use convert::isolate::{convert_isolated, Limits, WorkerCommand};
use convert::{Collected, Options, Outcome};

#[global_allocator]
static ALLOC: Limited = Limited::new();

fn test_hook() {
    let Ok(hook) = std::env::var("CONVERT_WORKER_TEST_HOOK") else { return };
    let out = &mut std::io::stdout();
    match hook.as_str() {
        "stall" => std::thread::sleep(Duration::from_secs(600)),
        "abort" => std::process::abort(),
        "garbage" => {
            out.write_all(b"Zxxxxgarbage").unwrap();
            out.flush().unwrap();
            std::process::exit(0);
        }
        "overrun" => {
            convert::worker::write_frame(out, b'T', b"abc").unwrap();
            let e = convert::document::Element::new(convert::document::ElementKind::Paragraph, 0..10);
            convert::worker::write_frame(out, b'E', &serde_json::to_vec(&e).unwrap()).unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_secs(600));
        }
        _ => {}
    }
}

fn summary(path: &Path, o: &Outcome, c: &Collected, ms: u128) -> String {
    let (state, reason) = o.ledger();
    let mut kinds: Vec<(&str, usize)> = Vec::new();
    for e in &c.elements {
        match kinds.iter_mut().find(|(k, _)| *k == e.kind.name()) {
            Some(x) => x.1 += 1,
            None => kinds.push((e.kind.name(), 1)),
        }
    }
    let detail = match o {
        Outcome::Converted { format, conversion, .. } => format!(
            "{format:?} text={}B enc={} warn={:?} {kinds:?}",
            conversion.text_bytes,
            conversion.encoding.as_ref().map(|e| format!("{}/{:?}", e.name, e.confidence)).unwrap_or_default(),
            conversion.warnings
        ),
        Outcome::Skipped { detail, .. } => detail.clone(),
        Outcome::Failed { error, .. } => error.clone(),
    };
    format!("{} {state} {reason} {ms}ms {detail}", path.display())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("");
    match mode {
        "worker" => {
            test_hook();
            let code = convert::worker::run(&mut std::io::stdin().lock(), &mut std::io::stdout().lock(), &|m| {
                ALLOC.set_limit(m)
            });
            std::process::exit(code);
        }
        "registry" => println!("{}", convert::registry::export_json()),
        "convert" | "isolated" => {
            let show_text = args.iter().any(|a| a == "--text");
            let show_el = args.iter().any(|a| a == "--elements");
            let exe = std::env::current_exe().expect("current exe");
            for f in args[2..].iter().filter(|a| !a.starts_with("--")) {
                let p = Path::new(f);
                let mut c = Collected::default();
                let t = Instant::now();
                let o = if mode == "convert" {
                    convert::convert_file(p, &Options::default(), &mut c)
                } else {
                    let cmd = WorkerCommand { program: exe.clone(), args: vec!["worker".into()], env: vec![] };
                    convert_isolated(&cmd, p, &Options::default(), &Limits::default(), &mut c)
                };
                println!("{}", summary(p, &o, &c, t.elapsed().as_millis()));
                if show_el {
                    for e in &c.elements {
                        println!(
                            "  [{}] {:?} {:?} {:?}",
                            e.kind.name(),
                            e.unit,
                            e.label,
                            c.span_text(e).chars().take(100).collect::<String>()
                        );
                    }
                }
                if show_text {
                    println!("{}", c.text);
                }
            }
        }
        _ => {
            eprintln!(
                "usage: convert-worker worker | convert FILE... [--text] [--elements] | isolated FILE... | registry"
            );
            std::process::exit(2);
        }
    }
}
