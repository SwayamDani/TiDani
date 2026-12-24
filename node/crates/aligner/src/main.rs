//! `aligner`: the node binary. See `aligner --help` and the crate README.

use convert::alloc::Limited;

/// The convert worker's heap ceiling lives in the allocator (convert README, "Isolation"). In
/// the main process it only counts (one relaxed atomic add per allocation); the limit is set
/// only in worker mode.
#[global_allocator]
static ALLOC: Limited = Limited::new();

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("convert-worker") {
        // Worker mode: one request on stdin, frames on stdout (convert::worker).
        let code =
            convert::worker::run(&mut std::io::stdin().lock(), &mut std::io::stdout().lock(), &|m| ALLOC.set_limit(m));
        std::process::exit(code);
    }
    std::process::exit(aligner::cli::main(args));
}
