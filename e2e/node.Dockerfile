# Headless Rust node (node/crates/aligner, `aligner serve`) for the end-to-end stack.
# Build context: the repo root. The embedding model comes from the `model` build context,
# the pinned directory build-model.sh made (rebuilding it changes the model's identity):
#     docker build -f e2e/node.Dockerfile --build-context model=node/target/embed-model -t swarm-node:e2e .
# docker-compose.yml passes it from E2E_NODE_MODEL (default ../node/target/embed-model).
# A test run never touches the network: ONNX Runtime is linked in at build time.

# Optional seeds for the cache mounts below, empty unless given as build contexts. On a slow
# network, reuse the host's downloads instead of fetching them again:
#     --build-context cargo-seed=$HOME/.cargo/registry --build-context ort-seed=$HOME/.cache/ort.pyke.io
#     --build-arg CARGO_OFFLINE=true
# (cargo's --offline flag, not CARGO_NET_OFFLINE: ort-sys reads that as "skip ONNX Runtime".)
# Only the registry's cache/ and index/ are used. The cache mounts outlive the build, so later
# builds (docker compose build with E2E_CARGO_OFFLINE=true) find everything without the seeds.
FROM scratch AS cargo-seed
FROM scratch AS ort-seed

# The Rust toolchain, copied into the build stage (no rustup download).
FROM rust:1.100-bookworm AS rust

# Ubuntu 24.04, as e2e/azure/build-portable-node.sh and the release builds: the prebuilt ONNX Runtime that
# ort links statically needs glibc 2.38+ and GCC 13's libstdc++, which Debian bookworm lacks.
FROM ubuntu:24.04 AS build
RUN --mount=type=cache,id=tidani-e2e-apt,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,id=tidani-e2e-apt-lists,target=/var/lib/apt/lists,sharing=locked \
    rm -f /etc/apt/apt.conf.d/docker-clean \
 && apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends build-essential pkg-config perl ca-certificates
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
# The release profile's fat LTO and one codegen unit make the link slow and memory-hungry;
# the e2e image trades them for a faster build. Same code, same behaviour.
ARG CARGO_PROFILE_RELEASE_LTO=off
ARG CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
ARG CARGO_BUILD_JOBS=4
ARG CARGO_OFFLINE=false
ENV CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO} \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=${CARGO_PROFILE_RELEASE_CODEGEN_UNITS} \
    CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    ORT_CACHE_DIR=/cache/ort
WORKDIR /src/node
# The node compiles in data files shared with the other languages (file_classes.json).
COPY shared/src/swarm_contracts/data/ /src/shared/src/swarm_contracts/data/
COPY node/ ./
# Cache mounts keep the registry, the target directory and ort's ONNX Runtime download between
# builds; the binary is copied out because the target directory is not part of the layer.
RUN --mount=type=cache,id=tidani-e2e-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=tidani-e2e-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=tidani-e2e-node-target-noble,target=/src/node/target \
    --mount=type=cache,id=tidani-e2e-ort,target=/cache/ort \
    --mount=type=bind,from=cargo-seed,target=/seed/cargo \
    --mount=type=bind,from=ort-seed,target=/seed/ort \
    for d in cache index; do if [ -d /seed/cargo/$d ]; then cp -a -n /seed/cargo/$d /usr/local/cargo/registry/; fi; done \
 && cp -a -n /seed/ort/. /cache/ort/ \
 && cargo build --release --locked $([ "$CARGO_OFFLINE" = true ] && echo --offline) -p aligner --bin aligner \
 && install -D -m 0755 target/release/aligner /out/aligner

FROM ubuntu:24.04
# The binary needs only glibc and libstdc++ (SQLCipher's OpenSSL and ONNX Runtime are static).
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends libstdc++6 ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home node
# The model sits beside the binary (./model), where the node looks for it.
COPY --from=build /out/aligner /opt/tidani/aligner
COPY --from=model manifest.json tokenizer.json model.onnx model.int8.onnx reduce-128.bin /opt/tidani/model/

# One watch source, /corpus (compose mounts each node's corpus there): what the Python
# aligner's `--data-dir /corpus` was. The node keeps its home in ~/.swarm/aligner.
USER node
RUN mkdir -p -m 0700 /home/node/.swarm/aligner \
 && printf '{"sources": [{"id": "6f7d2c1e-0e2a-4c55-9a43-e2e0c0a1b2c3", "path": "/corpus", "kind": "directory"}]}\n' \
      > /home/node/.swarm/aligner/sources.json
# The storage key lives in a key file in the node's home (no OS keystore in a container).
ENV TIDANI_HEADLESS=1
WORKDIR /home/node
CMD ["/opt/tidani/aligner", "serve", "--host", "127.0.0.1", "--port", "8000"]
