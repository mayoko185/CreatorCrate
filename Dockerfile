# syntax=docker/dockerfile:1
ARG NATIVE_BUILDER_IMAGE=rust:1.99.1-slim-bookworm

# AMD64 (x86-64) is the only supported CPU architecture. Any other target
# platform fails here instead of producing an image without a matching worker.
# The source digest normalizes line endings so checkouts with and without CRLF
# conversion report the same source identity. Static linkage is a packaging
# requirement: no program interpreter and no shared-library dependencies.
FROM ${NATIVE_BUILDER_IMAGE} AS native-build
ARG NATIVE_BUILDER_IMAGE
ARG TARGETPLATFORM
ARG TARGETARCH
WORKDIR /native
# The bundled SQLite is C compiled for the musl target, which needs musl-gcc.
# Build stage only: the runtime image receives just the static executable.
RUN apt-get update \
  && apt-get install -y --no-install-recommends musl-tools \
  && rm -rf /var/lib/apt/lists/*
COPY native ./
RUN set -eu; \
  if [ "$TARGETARCH" != amd64 ]; then \
    echo "creatorcrate-native-worker: unsupported platform $TARGETPLATFORM" >&2; exit 1; \
  fi; \
  target=x86_64-unknown-linux-musl; \
  source_sha=$(find . -type f \( -name '*.rs' -o -name '*.sql' -o -name Cargo.toml -o -name Cargo.lock -o -name rust-toolchain.toml \) \
    | LC_ALL=C sort \
    | while read -r f; do printf '%s  %s\n' "$(tr -d '\r' < "$f" | sha256sum | cut -d' ' -f1)" "$f"; done \
    | sha256sum | cut -d' ' -f1); \
  rustup target add "$target"; \
  cargo build --release --locked --target "$target"; \
  bin="target/$target/release/creatorcrate-native-worker"; \
  if readelf -lW "$bin" | grep -q INTERP || readelf -dW "$bin" | grep -q NEEDED; then \
    echo "creatorcrate-native-worker: $target executable is not statically linked" >&2; exit 1; \
  fi; \
  mkdir /out; \
  cp "$bin" /out/creatorcrate-native-worker; \
  { \
    /out/creatorcrate-native-worker --build-info; \
    echo "cargo: $(cargo --version)"; \
    echo "platform: $TARGETPLATFORM"; \
    echo "builder-image: $NATIVE_BUILDER_IMAGE"; \
    echo "linkage: static"; \
    echo "native-source-sha256: $source_sha"; \
    echo "cargo-lock-sha256: $(sha256sum Cargo.lock | cut -d' ' -f1)"; \
    echo "executable-sha256: $(sha256sum /out/creatorcrate-native-worker | cut -d' ' -f1)"; \
  } > /out/creatorcrate-native-worker.build-record; \
  cat /out/creatorcrate-native-worker.build-record

# Export target for direct installations; see docs/native/DEPLOYMENT.md.
FROM scratch AS native-artifact
COPY --from=native-build /out/ /

FROM node:24.19.0-bookworm-slim AS base

ENV COREPACK_HOME=/usr/local/share/corepack
ENV NODE_ENV=production

RUN corepack enable && corepack install --global pnpm@11.21.0

RUN groupadd -r creatorcrate && useradd -r -g creatorcrate creatorcrate

WORKDIR /app

FROM base AS deps

RUN apt-get update \
  && apt-get install --no-install-recommends --yes python3 make g++ \
  && rm -rf /var/lib/apt/lists/*

COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile --prod

FROM deps AS frontend-build

ENV NODE_ENV=development

RUN pnpm install --frozen-lockfile
COPY vite.config.js ./
COPY client ./client
COPY src/static ./src/static
RUN pnpm build && test -f /app/dist/client/.vite/manifest.json

FROM deps AS test

ENV NODE_ENV=test
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY src ./src
COPY vendor/7zip-wasm ./vendor/7zip-wasm
COPY migrations ./migrations
COPY tests ./tests
COPY vitest.config.js ./
COPY vite.config.js ./
COPY client ./client
RUN pnpm test

FROM base AS runtime

COPY --from=deps /app/node_modules ./node_modules
COPY --from=frontend-build /app/dist/client ./dist/client
COPY src ./src
# Prebuilt 7-Zip 26.06 RAR/7z decoder (glue + WASM) with its recipe, patch and notices.
COPY vendor/7zip-wasm ./vendor/7zip-wasm
COPY migrations ./migrations
COPY downloads ./downloads
# /app and everything under it stay root-owned and not writable by the runtime
# user, so the bundled worker cannot be replaced directly or by renaming any
# containing directory. Runtime writes belong in the mounted APP_DATA_ROOT and
# PROJECTS_ROOT and the temporary directory. The worker stays dormant: nothing
# starts it.
COPY --from=native-build --chmod=0755 /out/creatorcrate-native-worker ./native/bin/creatorcrate-native-worker
COPY --from=native-build --chmod=0644 /out/creatorcrate-native-worker.build-record ./native/bin/creatorcrate-native-worker.build-record

USER creatorcrate

# Phase 10.1A: verify the Sharp native dependency loads under the
# non-root runtime user before declaring the image ready.
RUN node -e "import('sharp').then(m => { const v = m.default.versions; if (!v.sharp || !v.vips) { process.exit(1); } console.log('sharp ' + v.sharp + ' vips ' + v.vips); })"
RUN ./native/bin/creatorcrate-native-worker --build-info

EXPOSE 3000

CMD ["node", "src/server.js"]
