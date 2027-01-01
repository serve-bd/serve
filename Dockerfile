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

# The version of a release must not make the libraries below miss the build cache.
FROM --platform=$BUILDPLATFORM alpine:3.22 AS manifests
COPY server/Cargo.toml server/Cargo.lock /
RUN sed -i '/^name = "serve-server"$/{n;s/.*/version = "0.0.0"/}' /Cargo.toml /Cargo.lock

# The server and the worker: one program without libraries of its own.
FROM --platform=$BUILDPLATFORM ghcr.io/rust-cross/cargo-zigbuild:0.25.1 AS server
ARG TARGETARCH
WORKDIR /app/server
ENV RUSTUP_TOOLCHAIN=1.100.1
RUN rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal
RUN case "$TARGETARCH" in amd64) a=x86_64 ;; arm64) a=aarch64 ;; *) exit 1 ;; esac; echo "$a-unknown-linux-musl" > /target; rustup target add "$(cat /target)"
COPY --from=manifests /Cargo.toml /Cargo.lock ./
# The libraries on their own, so a change of Serve does not build them again.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo zigbuild --release --locked --target "$(cat /target)" && rm -r src
COPY templates/index.json /app/templates/
COPY server ./
RUN touch src/main.rs && cargo zigbuild --release --locked --target "$(cat /target)" && cp "target/$(cat /target)/release/serve-server" /serve-server

# The metrics agent remote servers run, for both server architectures. Serve copies the right one
# to each server, so no separate image is published.
FROM --platform=$BUILDPLATFORM golang:1.25-alpine AS agent
ARG SERVE_VERSION=""
WORKDIR /src
COPY agent ./
RUN ./build.sh "${SERVE_VERSION#v}" /out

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
