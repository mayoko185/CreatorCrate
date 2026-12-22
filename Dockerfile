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
# The release version check and its tests read each component's version
# declaration; only those files are copied, not the Core or Helper sources.
# The tests also load the direct start script.
COPY release-manifest.json Dockerfile ./
COPY scripts/check-release-versions.js scripts/start.js ./scripts/
COPY native/Cargo.lock ./native/
COPY native/creatorcrate-native/Cargo.toml ./native/creatorcrate-native/
COPY helper/windows/src/OpenLocally/OpenLocally.csproj ./helper/windows/src/OpenLocally/
COPY helper/windows/installer/CreatorCrate.OpenLocally.iss ./helper/windows/installer/
# Test databases are prepared by Core itself (tests/helpers/database.js).
COPY --from=native-build --chmod=0755 /out/creatorcrate-native-worker ./native/bin/creatorcrate-native-worker
RUN pnpm test

FROM base AS runtime

COPY --from=deps /app/node_modules ./node_modules
COPY --from=frontend-build /app/dist/client ./dist/client
COPY src ./src
# Prebuilt 7-Zip 26.06 RAR/7z decoder (glue + WASM) with its recipe, patch and notices.
COPY vendor/7zip-wasm ./vendor/7zip-wasm
COPY migrations ./migrations
COPY downloads ./downloads
# Version metadata read by the image version check below and by Settings:
# the release manifest and the Web package's own version declaration.
COPY package.json release-manifest.json ./
# /app and everything under it stay root-owned and not writable by the runtime
# user, so the bundled worker cannot be replaced directly or by renaming any
# containing directory. Runtime writes belong in the mounted APP_DATA_ROOT and
# PROJECTS_ROOT and the temporary directory.
COPY --from=native-build --chmod=0755 /out/creatorcrate-native-worker ./native/bin/creatorcrate-native-worker
COPY --from=native-build --chmod=0644 /out/creatorcrate-native-worker.build-record ./native/bin/creatorcrate-native-worker.build-record

# Mount point of the application-data named volume, which holds APP_DATA_ROOT
# as a directory beneath it. An empty volume takes this directory's owner when
# first mounted, so the runtime user can create the installation root there.
# APP_DATA_ROOT itself is deliberately absent from the image: startup creates
# and initializes it only where nothing shows a previous installation, and a
# migration needs it absent.
RUN mkdir -p /data/application && chown creatorcrate:creatorcrate /data/application && chmod 0750 /data/application

USER creatorcrate

# Phase 10.1A: verify the Sharp native dependency loads under the
# non-root runtime user before declaring the image ready.
RUN node -e "import('sharp').then(m => { const v = m.default.versions; if (!v.sharp || !v.vips) { process.exit(1); } console.log('sharp ' + v.sharp + ' vips ' + v.vips); })"
RUN ./native/bin/creatorcrate-native-worker --build-info

# Product version and source revision of this image (OCI annotations),
# declared late so a changed revision rebuilds no earlier layer. The version
# must equal release-manifest.json's product version (checked here and by
# scripts/check-release-versions.js). The revision is recorded only as
# supplied with --build-arg CREATORCRATE_REVISION=<git commit>; empty means
# none was supplied, never a verified provenance claim.
ARG CREATORCRATE_VERSION=0.1.0
ARG CREATORCRATE_REVISION=
LABEL org.opencontainers.image.title="CreatorCrate" \
      org.opencontainers.image.version="${CREATORCRATE_VERSION}" \
      org.opencontainers.image.revision="${CREATORCRATE_REVISION}"
# The image version, bundled Core, Web package and release manifest agree.
RUN node --input-type=module -e "const { verifyImageVersions } = await import('/app/src/release-versions.js'); const v = verifyImageVersions(); console.log('creatorcrate ' + v.product + ' (core ' + v.components.core + ', web ' + v.components.web + ', helper ' + v.components.helper + ', revision ' + (v.revision ?? 'not supplied') + ')');"

# The container starts with root privileges only for the worker's bounded
# storage preparation (DBF-L4-WP2B-DEP-F03-C1). Before anything else runs, the
# worker gives an empty APP_DATA_ROOT that the runtime user cannot use (such as
# a root-owned host directory bind-mounted there) to that user, changing
# nothing else, then irrevocably reduces itself to the creatorcrate user: the
# application server and its Node.js frontend never run as root. Its
# installation operator commands reduce themselves the same way. Run any other
# command in the container with --user creatorcrate.
USER root

EXPOSE 3000

# The Rust worker is the application server and the container's PID 1 (the
# Node.js entrypoint script execs it): it owns the installation and its
# authentication and launches the Node.js web frontend as its child, which it
# retires on SIGTERM, SIGINT or SIGHUP within Docker's default stop allowance.
# It is configured by APP_DATA_ROOT, DATABASE_PATH and PROJECTS_ROOT. It
# initializes a fresh installation by itself where nothing shows a previous
# installation, and never converts or migrates one; see docs/native/DEPLOYMENT.md.
CMD ["/app/native/bin/creatorcrate-native-worker", "--serve", "/usr/local/bin/node", "/app/src/server.js", "/app/src/native/codec-adapter.js", "/app/migrations"]
