#!/bin/sh
# Builds serve for every system into src/cli/dist/, as the archives of a release: serve_<version>_<os>_<arch>.tar.gz (.zip for
# Windows) and checksums.txt. Needs Docker.
#   src/cli/build.sh 1.2.0 [target...]     targets are like linux/amd64; all of them when none is named
set -eu
[ $# -ge 1 ] || { echo "say the version: src/cli/build.sh 1.2.0" >&2; exit 2; }
version="$1"
shift
targets="${*:-linux/amd64 linux/arm64 darwin/amd64 darwin/arm64 windows/amd64 windows/arm64}"
cd "$(dirname "$0")/../.."

triple() {
  case "$1" in
    linux/amd64) echo x86_64-unknown-linux-musl ;;
    linux/arm64) echo aarch64-unknown-linux-musl ;;
    darwin/amd64) echo x86_64-apple-darwin ;;
    darwin/arm64) echo aarch64-apple-darwin ;;
    windows/amd64) echo x86_64-pc-windows-gnu ;;
    windows/arm64) echo aarch64-pc-windows-gnullvm ;;
    *) echo "there is no target $1" >&2; exit 2 ;;
  esac
}
triples=
for t in $targets; do triples="$triples $(triple "$t")"; done

docker run --rm -v "$PWD:/src:ro" -v serve-build-cargo:/usr/local/cargo/registry -v serve-build-rustup:/usr/local/rustup -v serve-build-target:/target \
  -w /src -e CARGO_TARGET_DIR=/target -e RUSTUP_TOOLCHAIN=1.100.1 -e SERVE_CLI_VERSION="v$version" \
  -e SERVE_CLI_COMMIT="$(git rev-parse --short HEAD)" -e SERVE_CLI_DATE="$(date -u +%Y-%m-%d)" -e TRIPLES="$triples" \
  ghcr.io/rust-cross/cargo-zigbuild:0.25.1 sh -euc '
  rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal $(printf " -t %s" $TRIPLES) >/dev/null 2>&1
  cargo zigbuild --release --locked -p serve-cli $(printf " --target %s" $TRIPLES)'

rm -rf src/cli/dist
mkdir -p src/cli/dist/build
for t in $targets; do
  os="${t%/*}"
  exe=serve
  [ "$os" = windows ] && exe=serve.exe
  name="serve_${version}_${os}_${t#*/}"
  mkdir "src/cli/dist/build/$name"
  cp src/cli/README.md LICENSE "src/cli/dist/build/$name/"
  docker run --rm -v serve-build-target:/target:ro alpine:3.22 cat "/target/$(triple "$t")/release/$exe" > "src/cli/dist/build/$name/$exe"
  chmod 755 "src/cli/dist/build/$name/$exe"
  if [ "$os" = windows ]; then
    (cd src/cli/dist/build && zip -qr "../$name.zip" "$name")
  else
    tar -C src/cli/dist/build --owner=0 --group=0 -czf "src/cli/dist/$name.tar.gz" "$name"
  fi
done
rm -r src/cli/dist/build
(cd src/cli/dist && sha256sum -- serve_* > checksums.txt && cat checksums.txt)
