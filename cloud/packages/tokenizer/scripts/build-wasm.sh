#!/usr/bin/env bash
# Rebuild wasm/ from node/crates/tokenizer: the crate for wasm32 (release, feature wasm), the
# wasm-bindgen `web` glue, and wasm/SOURCE.json (the crate's version and a hash of its sources,
# which test/artifact.test.ts checks against the crate). Needs rustup target
# wasm32-unknown-unknown and wasm-bindgen-cli at the crate's pinned version (0.2.100).
set -euo pipefail

pkg_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo_dir="$(cd "$pkg_dir/../../.." && pwd)"
workspace_dir="$repo_dir/node"
crate_dir="$workspace_dir/crates/tokenizer"

cd "$workspace_dir"
cargo build -p swarm-tokenizer --target wasm32-unknown-unknown --release --features wasm
rm -rf "$pkg_dir/wasm"
wasm-bindgen --target web --omit-default-module-path --out-dir "$pkg_dir/wasm" --out-name swarm_tokenizer \
  target/wasm32-unknown-unknown/release/swarm_tokenizer.wasm
node "$pkg_dir/scripts/source-hash.mjs" "$crate_dir" > "$pkg_dir/wasm/SOURCE.json"
ls -l "$pkg_dir/wasm"
