#!/usr/bin/env bash
# Build the shipped model directory for the embed crate (build time only).
#
#   node/crates/embed/scripts/build-model.sh OUT_DIR PYTHON
#
# PYTHON is an interpreter with scripts/export-requirements.txt installed (that
# file says how).
#
# 1. export_model.py: ONNX export (the legacy Python aligner's export path) and int8
#    quantisation, with the Hugging Face snapshot pinned to a revision.
# 2. embed-tool make-projection: the fixed 384 -> 128 projection for the int8
#    tier, generated from a recorded seed (never fitted; see src/quant.rs).
# 3. embed-tool write-manifest: SHA-256 of every file, the descriptor, and
#    provenance; prints the model identities.
#
# The ONNX export is deterministic for fixed tool versions (three runs gave
# the same hash) but NOT across versions: an export from an older
# sentence-transformers/optimum gave a different file. A release must build
# the directory once and pin it as an artifact; rebuilding it changes the
# identity and makes every node re-embed (RFC 0002 §6.3).
set -euo pipefail

OUT=${1:?usage: build-model.sh OUT_DIR PYTHON}
HERE=$(cd "$(dirname "$0")" && pwd)
NODE=$(cd "$HERE/../../.." && pwd)
PY=${2:?usage: build-model.sh OUT_DIR PYTHON (an interpreter with scripts/export-requirements.txt)}
SEED=20261113
REVISION=5c38ec7c405ec4b44b94cc5a9bb96e735b38267a

"$PY" -I "$HERE/export_model.py" "$OUT" --revision "$REVISION"

(cd "$NODE" && cargo build --release -p embed --bin embed-tool)
TOOL=$NODE/target/release/embed-tool

"$TOOL" make-projection --seed "$SEED" --in-dims 384 --out-dims 128 --file "$OUT/reduce-128.bin"

# Provenance from export-info.json (versions of the exporting tools).
mapfile -t PROV < <("$PY" -I -c '
import json, sys
i = json.load(open(sys.argv[1]))
for k, v in i["versions"].items(): print(f"{k}={v}")
for k, v in i["quantiser"].items(): print(f"quantiser.{k}={v}")
' "$OUT/export-info.json")
ARGS=()
for p in "${PROV[@]}"; do ARGS+=(--provenance "$p"); done

"$TOOL" write-manifest --model-dir "$OUT" \
    --id BAAI/bge-small-en-v1.5 --revision "$REVISION" \
    --dims 384 --max-tokens 512 --pooling cls --normalize true \
    --reducer reduce-128.bin \
    --provenance "projection.seed=$SEED" "${ARGS[@]}"
