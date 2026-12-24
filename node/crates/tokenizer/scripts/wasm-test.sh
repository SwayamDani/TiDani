#!/usr/bin/env bash
# Build the tokeniser to WebAssembly and run the conformance vectors against it
# in Node. Needs: rustup target wasm32-unknown-unknown, wasm-bindgen-cli 0.2.100
# (cargo install wasm-bindgen-cli --version 0.2.100), Node 20 or newer.
set -euo pipefail

crate_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
workspace_dir="$(cd "$crate_dir/../.." && pwd)"
out_dir="${WASM_OUT_DIR:-$workspace_dir/target/wasm-pkg}"

cd "$workspace_dir"
cargo build -p swarm-tokenizer --target wasm32-unknown-unknown --release --features wasm
rm -rf "$out_dir"
wasm-bindgen --target nodejs --out-dir "$out_dir" \
  "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/swarm_tokenizer.wasm"

ls -l "$out_dir/swarm_tokenizer_bg.wasm"
WASM_PKG_DIR="$out_dir" node --test "$crate_dir/tests/wasm/conformance.test.mjs"
