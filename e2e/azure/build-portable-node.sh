#!/bin/bash
# Builds a Linux node (`aligner`) that runs on glibc 2.39 (Ubuntu 24.04), inside an ubuntu:24.04
# container, so a newer host glibc doesn't leak into the binary. From the repo root:
#   P=~/swarm-portable-build; mkdir -p $P/{cargo24,rustup,target2,ort}
#   docker run --rm -v $PWD:/repo:ro -v $P/cargo24:/cargo -v $P/rustup:/rustup -v $P/target2:/target2 \
#     -v $P/ort:/ort -e ORT_CACHE_DIR=/ort -v $PWD/e2e/azure/build-portable-node.sh:/build.sh:ro \
#     ubuntu:24.04 bash /build.sh
# Output: $P/target2/release/aligner
set -e
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq && apt-get install -y -qq build-essential curl ca-certificates pkg-config >/dev/null
export RUSTUP_HOME=/rustup CARGO_HOME=/cargo PATH=/cargo/bin:$PATH
[ -x /cargo/bin/cargo ] || curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain 1.100.1
cd /repo/node
cargo build --release -j 4 -p aligner --bin aligner --target-dir /target2
chown -R 1000:1000 /target2 /cargo /rustup /ort
