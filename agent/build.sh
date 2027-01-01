#!/bin/sh
# Builds the metrics agent for both server architectures: build.sh [version] [folder]
set -eu
cd "$(dirname "$0")"
for arch in amd64 arm64; do
  CGO_ENABLED=0 GOOS=linux GOARCH=$arch go build -trimpath -ldflags "-s -w -X main.version=${1:-dev}" -o "${2:-dist}/serve-agent-linux-$arch" .
done
