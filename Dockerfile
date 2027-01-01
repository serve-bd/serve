# syntax=docker/dockerfile:1.7
# Everything is built on the runner's own platform and for both platforms of servers: to build
# under emulation is slow.

# The dashboard: static files. Node is only here, not in the image.
FROM --platform=$BUILDPLATFORM node:26-alpine AS web
WORKDIR /web
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
# The pnpm version package.json names (Node no longer brings corepack).
RUN npm install -g "$(node -p 'require("./package.json").packageManager')"
RUN --mount=type=cache,id=pnpm,target=/root/.local/share/pnpm/store pnpm install --frozen-lockfile
COPY web ./
RUN pnpm build

# The manifests on their own. The version of a release must not make the libraries below miss the build cache.
FROM --platform=$BUILDPLATFORM alpine:3.22 AS manifests
COPY Cargo.toml Cargo.lock /app/
COPY src/server/Cargo.toml /app/src/server/
COPY src/agent/Cargo.toml /app/src/agent/
COPY src/cli/Cargo.toml /app/src/cli/
RUN sed -i '/^name = "serve-server"$/{n;s/.*/version = "0.0.0"/}' /app/src/server/Cargo.toml /app/Cargo.lock \
  && for d in server agent cli; do mkdir "/app/src/$d/src" && echo 'fn main() {}' > "/app/src/$d/src/main.rs"; done

FROM --platform=$BUILDPLATFORM ghcr.io/rust-cross/cargo-zigbuild:0.25.1 AS rust
WORKDIR /app
ENV RUSTUP_TOOLCHAIN=1.100.1
RUN rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal -t x86_64-unknown-linux-musl -t aarch64-unknown-linux-musl
COPY --from=manifests /app ./

# The server and the worker: one program without libraries of its own.
FROM rust AS server
ARG TARGETARCH
RUN case "$TARGETARCH" in amd64) a=x86_64 ;; arm64) a=aarch64 ;; *) exit 1 ;; esac; echo "$a-unknown-linux-musl" > /target
# The libraries on their own, so a change of Serve does not build them again.
RUN cargo zigbuild --release --locked -p serve-server --target "$(cat /target)"
COPY templates/index.json templates/
COPY Cargo.toml Cargo.lock ./
COPY src/server src/server/
RUN touch src/server/src/main.rs && cargo zigbuild --release --locked -p serve-server --target "$(cat /target)" \
  && cp "target/$(cat /target)/release/serve-server" /serve-server

# The metrics agent remote servers run, for both server architectures. Serve copies the right one
# to each server, so no separate image is published.
FROM rust AS agent
ARG SERVE_VERSION=""
COPY src/agent src/agent/
RUN touch src/agent/src/main.rs && SERVE_VERSION="${SERVE_VERSION#v}" cargo zigbuild --release --locked -p serve-agent \
    --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl \
  && mkdir /out && cp target/x86_64-unknown-linux-musl/release/serve-agent /out/serve-agent-linux-amd64 \
  && cp target/aarch64-unknown-linux-musl/release/serve-agent /out/serve-agent-linux-arm64

FROM alpine:3.22
# Checks the release signature of an image before an update installs it.
COPY --from=ghcr.io/sigstore/cosign/cosign:v3.1.3@sha256:9e5c2f2edc34351160407ca3416c61855bdf9403c3c5936e0f0be7fc261611b8 /ko-app/cosign /usr/local/bin/cosign
RUN apk add --no-cache docker-cli docker-cli-compose docker-cli-buildx git git-lfs openssh-client openssl ca-certificates tini curl bash \
  && (curl -sSL https://nixpacks.com/install.sh | bash || echo "nixpacks not installed")
# Shown in Settings → Updates; set by the image workflow.
ARG SERVE_COMMIT=""
ARG SERVE_VERSION=""
WORKDIR /app
ENV PORT=3000 \
    SERVE_WEB_DIR=/app/web \
    SERVE_AGENT_DIR=/app/agent \
    SERVE_DATA_DIR=/data/serve \
    SERVE_COMMIT=${SERVE_COMMIT} \
    SERVE_BUILD_VERSION=${SERVE_VERSION}
COPY --from=agent /out/ ./agent/
# The updater installs these from the new image, so the stack definition always matches the code.
COPY deploy ./deploy
COPY --from=web /web/dist ./web
COPY --from=server /serve-server /usr/local/bin/serve-server
EXPOSE 3000
HEALTHCHECK --interval=15s --timeout=5s --start-period=30s --retries=5 \
  CMD [ "$SERVE_ROLE" = "worker" ] || curl -fsS http://127.0.0.1:3000/api/health >/dev/null || exit 1
ENTRYPOINT ["/sbin/tini", "--", "/usr/local/bin/serve-server"]
CMD ["web"]
