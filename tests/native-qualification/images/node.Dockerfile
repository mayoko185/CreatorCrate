# Disposable runtime for smb-qualify.sh worker containers: Node 24.19.0 with
# the codec dependencies the qualification uses, pinned at top level only
# (yazl 3.3.1, yauzl 3.4.0, 7z-wasm 1.2.0, sharp 0.35.3); transitive versions
# are not locked. The repository's src/ is mounted read-only at /opt/cc/src at
# run time, so the qualified JavaScript is the working tree's, not a copy.
FROM node:24.19.0-bookworm-slim
WORKDIR /opt/cc
RUN printf '{"type":"module","private":true}\n' > package.json \
  && npm i --no-save --no-package-lock --no-audit --no-fund \
       yazl@3.3.1 yauzl@3.4.0 7z-wasm@1.2.0 sharp@0.35.3 \
  && npm cache clean --force \
  && node -e "import('sharp').then(({ default: s }) => console.log('sharp ' + s.versions.sharp + ', libvips ' + s.versions.vips + ', ' + process.version))"
