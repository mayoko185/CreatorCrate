#!/usr/bin/env bash
# Mixed-process SQLite qualification of the native effect store. From the
# repository root, with Docker (Git Bash on Windows):
#
#   bash tests/native-qualification/sqlite-qualify.sh [registration | recovery]
#
# Builds the ordinary production `runtime` image from the working tree, which
# runs the Dockerfile's native-build stage, under an invocation-specific tag,
# and checks the worker it installed: its build record against the working
# tree's native source and Cargo.lock, the recorded executable digest, static
# linkage, and that the runtime image has no C toolchain. In a disposable
# container of that image (no network, no volume, the database on the
# container's own filesystem) it then runs sqlite-qualify.mjs as the runtime
# user: the application's Node.js database code and separate native worker
# processes share one database. With `registration` it runs
# registration-qualify.mjs instead: the real native Store issues and settles
# registration rounds that the outgoing Node.js receipt transaction registers. With
# `recovery` it runs recovery-qualify.mjs: the worker's recovery composition,
# the Node.js recovery client and the worker's project scan reconcile an adopted legacy
# record across processes.
# The outgoing Node.js Backup, Restore, generation rotation and registration
# receipts these probes mix with the worker are no longer in the application: they run from the
# verified dual-mode historical reference (historical-reference.mjs, which
# needs that commit in the local repository), mounted read-only at
# /app/reference, where Node.js resolves the image's own node_modules.
# Resources are owned and removed as in owned-resources.sh. Output goes to a
# new directory under test-results/native-qualification/ (Git-ignored).
#
# Ends with "SQLITE QUALIFICATION: PASS" (or "REGISTRATION QUALIFICATION:
# PASS", "RECOVERY QUALIFICATION: PASS") and exit status 0 only when every
# check passed and every resource it created was confirmed removed.
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
QUAL=tests/native-qualification
# shellcheck source=owned-resources.sh
. "$QUAL/owned-resources.sh"

case "${1-sqlite}:$#" in
  sqlite:0) KIND=sqlite PROBE=sqlite-qualify.mjs RESULT="SQLITE QUALIFICATION" ;;
  registration:1) KIND=registration PROBE=registration-qualify.mjs RESULT="REGISTRATION QUALIFICATION" ;;
  recovery:1) KIND=recovery PROBE=recovery-qualify.mjs RESULT="RECOVERY QUALIFICATION" ;;
  *) echo "usage: bash $QUAL/sqlite-qualify.sh [registration | recovery]" >&2; exit 2 ;;
esac
REPO=$(pwd -W 2>/dev/null || pwd)
qual_init "$KIND"
IMAGE=cc-qual-$KIND-app:$QUAL_RUN_ID
qual_install_exit "$RESULT"
status=0
pass() { echo "[PASS] $*"; }
fail() { echo "[FAIL] $*"; status=1; }

echo "== production image (runtime target, including the native-build stage)"
qual_build_image "$IMAGE" --progress plain --platform linux/amd64 --target runtime -f Dockerfile - > "$OUT/image-build.log" 2>&1 \
  < <(tar --exclude=native/target --exclude=native/bin -cf - Dockerfile package.json pnpm-lock.yaml pnpm-workspace.yaml release-manifest.json \
        vite.config.js client src vendor/7zip-wasm migrations downloads native) \
  || { tail -n 40 "$OUT/image-build.log"; exit 1; }
if grep -q 'Setting up musl-tools' "$OUT/image-build.log"; then
  pass "native-build stage installed musl-tools and built the worker in this build"
elif step=$(grep -oE '^#[0-9]+ \[native-build [0-9]+/[0-9]+\] RUN apt-get update .*musl-tools' "$OUT/image-build.log" | head -n1 | cut -d' ' -f1) \
  && [ -n "$step" ] && grep -qx "$step CACHED" "$OUT/image-build.log"; then
  pass "native-build stage's musl-tools layer was reused from BuildKit's cache of an earlier build of the same Dockerfile"
else
  fail "the build log does not show the native-build stage's musl-tools step"
fi

qual_run_container "$QUAL_PREFIX-record" --network none --entrypoint sh "$IMAGE" -c \
  'cat /app/native/bin/creatorcrate-native-worker.build-record; echo "actual-executable-sha256: $(sha256sum /app/native/bin/creatorcrate-native-worker | cut -d" " -f1)"; echo "toolchain: $(for t in cc gcc g++ c++ musl-gcc make ld; do command -v $t; done | tr "\n" " ")"' \
  > "$OUT/image-worker.txt"
cat "$OUT/image-worker.txt"
field() { sed -n "s/^$1: //p" "$OUT/image-worker.txt"; }
source_sha=$(qual_native_source_sha)
lock_sha=$(sha256sum native/Cargo.lock | cut -d' ' -f1)
[ "$(field native-source-sha256)" = "$source_sha" ] && pass "worker built from the working tree's native source, *.sql included ($source_sha)" \
  || fail "worker source digest differs from the working tree ($source_sha)"
[ "$(field cargo-lock-sha256)" = "$lock_sha" ] && pass "worker built from the working tree's Cargo.lock" || fail "Cargo.lock digest differs"
[ "$(field executable-sha256)" = "$(field actual-executable-sha256)" ] && pass "installed executable matches its build record" \
  || fail "installed executable differs from its build record"
[ "$(field target)" = x86_64-unknown-linux-musl ] && [ "$(field profile)" = release ] && [ "$(field linkage)" = static ] \
  && [[ "$(field rustc)" == "rustc 1.99.1 "* ]] && [ "$(field builder-image)" = rust:1.99.1-slim-bookworm ] \
  && pass "build record: static release x86_64-unknown-linux-musl from rustc 1.99.1 in rust:1.99.1-slim-bookworm" \
  || fail "unexpected build record fields"
[ -z "$(field toolchain | tr -d ' ')" ] && pass "runtime image has no C toolchain" || fail "runtime image has a C toolchain: $(field toolchain)"
# Independent of the build stage's readelf check: no program interpreter.
qual_run_container "$QUAL_PREFIX-elf" --network none --entrypoint node "$IMAGE" -e '
  const b = require("fs").readFileSync("/app/native/bin/creatorcrate-native-worker");
  const off = Number(b.readBigUInt64LE(0x20)), size = b.readUInt16LE(0x36), n = b.readUInt16LE(0x38);
  let interp = 0; for (let i = 0; i < n; i++) if (b.readUInt32LE(off + i * size) === 3) interp++;
  console.log(`elf-class ${b[4]} machine ${b.readUInt16LE(0x12)} interp ${interp}`);' > "$OUT/image-elf.txt"
grep -qx 'elf-class 2 machine 62 interp 0' "$OUT/image-elf.txt" && pass "worker is ELF64 x86-64 without a program interpreter" \
  || fail "worker ELF check: $(cat "$OUT/image-elf.txt")"

echo "== production composition (working tree)"
# The application is connected to its host's one session, over which each of
# its graphs composes native recovery (src/native/connected-recovery.js).
# Starting a worker, naming its qualification sessions, and composing its
# recovery or processing clients any other way stay out of it.
starters=$(grep -rlE 'startNativeWorker|bundledWorkerPath|qualify-effects|--database|--recovery|registration-receipts|from .[^ ]*native/(recovery|processing-client)\.js' src --include=*.js | grep -v '^src/native/' || true)
[ -z "$starters" ] && pass "nothing outside src/native starts a native worker, names a qualification session, registers receipts or composes a native client itself" \
  || fail "native worker references outside src/native: $starters"
composers=$(grep -rlE "from '[^']*connected-recovery\.js'" src --include=*.js || true)
[ "$composers" = src/app.js ] && pass "the application graph alone composes the permanent connected recovery" \
  || fail "connected recovery is composed by: ${composers:-nothing}"
# src/app.js only asks whether a composition offers it; a harness supplies it.
dormant=$(grep -rnE 'createProcessing *(:|,|=[^=]|\([^)]*\) *\{)|createNativeProcessingClient\(' src --include=*.js | grep -v '^src/native/processing-client\.js:' || true)
[ -z "$dormant" ] && pass "nothing supplies createProcessing: native processing stays dormant" \
  || fail "native processing is supplied: $dormant"
retired=$(grep -rlE 'processing-recovery-evidence-service|manual-scan-acceptance|createProcessingRecoveryEvidenceService|createManualScanAcceptanceAuthority|reconcileAfterManualScan' src --include=*.js || true)
[ -z "$retired" ] && pass "no superseded recovery authority is left in the application" || fail "superseded recovery authority: $retired"
grep -rlq native_operations migrations && fail "a migration names native_operations" || pass "no migration names the candidate tables"

echo "== $PROBE (separate disposable container)"
REFERENCE=$OUT/reference
reference() { node "$QUAL/historical-reference.mjs" "$1" dual-mode "$REFERENCE"; }
reference materialize && pass "materialized the dual-mode historical reference" || { fail "historical reference"; exit 1; }
mixed=0
qual_run_container "$QUAL_PREFIX-mixed" --network none \
  -v "$REPO/$REFERENCE:/app/reference:ro" \
  -v "$REPO/$QUAL:/probe:ro" \
  "$IMAGE" node "/probe/$PROBE" > "$OUT/mixed.log" 2>&1 || mixed=$?
cat "$OUT/mixed.log"
grep -qx "$RESULT RESULT PASS" "$OUT/mixed.log" && [ "$mixed" -eq 0 ] || status=1
reference verify && pass "the reference is unchanged after the run" || fail "historical reference after the run"
rm -rf "$REFERENCE"

echo "== teardown"
exit "$status"
