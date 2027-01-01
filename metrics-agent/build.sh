#!/bin/sh
# Builds the metrics agent for both server architectures into dist/, for a Serve that runs from source (`cargo run`).
# The image of Serve builds it by itself. Needs Docker: the agent has no libraries, so that it runs on any Linux.
set -eu
cd "$(dirname "$0")/.."
docker run --rm -v "$PWD:/src" -v serve-build-cargo:/usr/local/cargo/registry -v serve-build-rustup:/usr/local/rustup -v serve-build-target:/target \
  -w /src -e CARGO_TARGET_DIR=/target -e RUSTUP_TOOLCHAIN=1.100.1 -e SERVE_VERSION=dev ghcr.io/rust-cross/cargo-zigbuild:0.25.1 sh -euc '
  rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal -t x86_64-unknown-linux-musl -t aarch64-unknown-linux-musl >/dev/null 2>&1
  cargo zigbuild --release --locked -p serve-agent --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl
  mkdir -p metrics-agent/dist
  cp /target/x86_64-unknown-linux-musl/release/serve-agent metrics-agent/dist/serve-agent-linux-amd64
  cp /target/aarch64-unknown-linux-musl/release/serve-agent metrics-agent/dist/serve-agent-linux-arm64
  chown -R '"$(id -u):$(id -g)"' metrics-agent/dist'
