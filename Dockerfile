# syntax=docker/dockerfile:1.7
# Everything is built on the runner's own platform and for both platforms of servers: to build
# under emulation is slow.

# The dashboard: static files.
FROM --platform=$BUILDPLATFORM node:26-alpine AS pm
# Only the pnpm version of package.json: the version bump of a release must not make the
# dependency layers below miss the build cache.
COPY package.json /tmp/
RUN node -e 'const p = require("/tmp/package.json"); require("fs").writeFileSync("/pm.json", JSON.stringify({ packageManager: p.packageManager }))'

FROM --platform=$BUILDPLATFORM node:26-alpine AS web
WORKDIR /app
COPY --from=pm /pm.json ./package.json
# The pnpm version package.json names (Node no longer brings corepack).
RUN npm install -g "$(node -p 'require("./package.json").packageManager.split("+")[0]')"
COPY pnpm-lock.yaml pnpm-workspace.yaml ./
# Packages come from the lockfile alone, so this layer stays cached until dependencies change.
RUN --mount=type=cache,id=pnpm,target=/root/.local/share/pnpm/store pnpm fetch --frozen-lockfile
COPY package.json ./
RUN --mount=type=cache,id=pnpm,target=/root/.local/share/pnpm/store pnpm install --frozen-lockfile --offline
COPY tsconfig.json ./
COPY public ./public
COPY src ./src
COPY web ./web
RUN pnpm build

# The server and the worker: one program without libraries of its own.
FROM --platform=$BUILDPLATFORM ghcr.io/rust-cross/cargo-zigbuild:0.25.1 AS server
ARG TARGETARCH
WORKDIR /app/server
ENV RUSTUP_TOOLCHAIN=1.100.1
RUN rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal
RUN case "$TARGETARCH" in amd64) a=x86_64 ;; arm64) a=aarch64 ;; *) exit 1 ;; esac; echo "$a-unknown-linux-musl" > /target; rustup target add "$(cat /target)"
COPY server/Cargo.toml server/Cargo.lock ./
# The libraries on their own, so a change of Serve does not build them again.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo zigbuild --release --locked --target "$(cat /target)" && rm -r src
COPY package.json /app/
COPY drizzle /app/drizzle
COPY templates/index.json /app/templates/
COPY server ./
RUN touch src/main.rs && cargo zigbuild --release --locked --target "$(cat /target)" && cp "target/$(cat /target)/release/serve-server" /serve-server

# The metrics agent remote servers run (agent/), for both server architectures. Serve copies the
# right one to each server, so no separate image is published.
FROM --platform=$BUILDPLATFORM golang:1.25-alpine AS agent
ARG SERVE_VERSION=""
WORKDIR /src
COPY agent/ ./
RUN for arch in amd64 arm64; do \
      CGO_ENABLED=0 GOOS=linux GOARCH=$arch go build -trimpath -ldflags "-s -w -X main.version=${SERVE_VERSION#v}" -o /out/serve-agent-linux-$arch . || exit 1; \
    done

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
    SERVE_MIGRATIONS_DIR=/app/drizzle \
    SERVE_AGENT_DIR=/app/agent \
    SERVE_DATA_DIR=/data/serve \
    SERVE_COMMIT=${SERVE_COMMIT} \
    SERVE_BUILD_VERSION=${SERVE_VERSION}
COPY --from=agent /out/ ./agent/
COPY drizzle ./drizzle
# The updater installs these from the new image, so the stack definition always matches the code.
COPY docker/compose.yml scripts/restore-instance.sh ./deploy/
COPY --from=web /app/web/dist ./web
COPY --from=server /serve-server /usr/local/bin/serve-server
EXPOSE 3000
HEALTHCHECK --interval=15s --timeout=5s --start-period=30s --retries=5 \
  CMD [ "$SERVE_ROLE" = "worker" ] || curl -fsS http://127.0.0.1:3000/api/health >/dev/null || exit 1
ENTRYPOINT ["/sbin/tini", "--", "/usr/local/bin/serve-server"]
CMD ["web"]
