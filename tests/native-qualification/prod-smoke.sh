#!/usr/bin/env bash
# Disposable production smoke of the default Rust-led composition. From the
# repository root, with Docker (Git Bash on Windows):
#
#   bash tests/native-qualification/prod-smoke.sh
#
# Builds the ordinary production `runtime` image from the working tree under
# an invocation-specific tag (the context is streamed from an explicit file
# list, so test-results/ and native build output are never sent) and checks
# that its worker build record matches the working tree's native source. In a
# separate disposable container it runs the documented explicit
# qualification commands. It then starts the image's default command with the
# worker as PID 1 on a disposable application volume and tmpfs project storage,
# runs prod-smoke.mjs inside it as the runtime user, checks that a successful
# process listing taken after the smoke shows the worker and the web process
# it launched, stops it with SIGTERM and checks the exit. Two more disposable
# containers show that nothing starts without the worker: the web process
# started directly refuses and writes nothing, and the default command with
# the worker hidden never runs. Never touches any existing CreatorCrate
# container, its image or its data; publishes no port. Every resource is
# created and removed by this invocation only (see owned-resources.sh). Output
# goes to a new directory under test-results/native-qualification/
# (Git-ignored).
#
# Ends with "PRODUCTION SMOKE: PASS" and exit status 0 only when every check
# passed and every resource it created was confirmed removed. Every Docker
# call against the server container except the smoke driver itself is bounded
# by QUAL_DOCKER_TIMEOUT_S.
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
QUAL=tests/native-qualification
# shellcheck source=owned-resources.sh
. "$QUAL/owned-resources.sh"

[ $# -eq 0 ] || { echo "usage: bash $QUAL/prod-smoke.sh" >&2; exit 2; }
REPO=$(pwd -W 2>/dev/null || pwd)
qual_init prod
IMAGE=cc-qual-prod-app:$QUAL_RUN_ID
APP=$QUAL_PREFIX-app
qual_install_exit "PRODUCTION SMOKE"
status=0
SERVER_ENV=(-e NODE_ENV=production -e PORT=3000 -e TZ=UTC -e APP_NAME=CreatorCrate
  -e APP_DATA_ROOT=/data/application/app -e PROJECTS_ROOT=/data/projects -e DATABASE_PATH=/data/application/app/creatorcrate.db)

echo "== production image (runtime target)"
qual_build_image "$IMAGE" --platform linux/amd64 --target runtime -f Dockerfile - > "$OUT/image-build.log" 2>&1 \
  < <(tar --exclude=native/target --exclude=native/bin -cf - Dockerfile package.json pnpm-lock.yaml pnpm-workspace.yaml release-manifest.json \
        vite.config.js client src vendor/7zip-wasm migrations downloads native) \
  || { tail -n 40 "$OUT/image-build.log"; exit 1; }
qual_run_container "$QUAL_PREFIX-record" --network none --entrypoint cat "$IMAGE" \
  /app/native/bin/creatorcrate-native-worker.build-record > "$OUT/image-worker.build-record"
cat "$OUT/image-worker.build-record"
source_sha=$(qual_native_source_sha)
if grep -qx "native-source-sha256: $source_sha" "$OUT/image-worker.build-record"; then
  echo "[PASS] image worker built from the working tree's native source $source_sha"
else
  echo "[FAIL] image worker source differs from the working tree ($source_sha)"; status=1
fi
qual_js_digests src/native > "$OUT/host-sources.txt"
qual_run_container "$QUAL_PREFIX-sources" --network none --entrypoint sh "$IMAGE" \
  -c 'cd /app/src/native && for f in *.js; do printf "%s %s\n" "$(sha256sum "$f" | cut -d" " -f1)" "$f"; done' > "$OUT/image-sources.txt"
if diff "$OUT/host-sources.txt" "$OUT/image-sources.txt"; then
  echo "[PASS] image src/native JavaScript matches the working tree ($(wc -l < "$OUT/host-sources.txt") files)"
else
  echo "[FAIL] image src/native JavaScript differs from the working tree"; status=1
fi

echo "== documented explicit qualification commands in the production image (separate disposable container)"
qstatus=0
qual_run_container "$QUAL_PREFIX-qualify" --network none --tmpfs /tmp:mode=1777,exec,size=1g "$IMAGE" sh -c 'set -e
  mkdir -p /tmp/qualification
  node src/native/qualify-worker.js
  node src/native/qualify-worker.js --archive /tmp/qualification --bytes 16777216 --entries 8
  node src/native/qualify-worker.js --watermark /tmp/qualification --images 6
  echo "qualification directory entries left: $(ls -A /tmp/qualification | wc -l)"' > "$OUT/image-qualification.log" 2>&1 || qstatus=$?
grep -E "RESULT:|entries left|^shutdown" "$OUT/image-qualification.log" || true
passes=$(grep -cx 'RESULT: PASS' "$OUT/image-qualification.log" || true)
echo "documented qualification commands: exit status $qstatus, $passes of 3 RESULT: PASS"
[ "$qstatus" -eq 0 ] && [ "$passes" -eq 3 ] && grep -qx 'qualification directory entries left: 0' "$OUT/image-qualification.log" || status=1

echo "== no start without the native worker"
direct=0
qual_run_container "$QUAL_PREFIX-direct" --network none "${SERVER_ENV[@]}" \
  --tmpfs /data/application:mode=1777,size=64m --tmpfs /data/projects:mode=1777,size=64m \
  --tmpfs /app/native/bin:ro,mode=0755,size=1m --user creatorcrate \
  "$IMAGE" sh -c 'mkdir /data/application/app && node src/server.js; s=$?; echo "entries left: $(find /data/application/app /data/projects -mindepth 1 | wc -l)"; exit $s' \
  > "$OUT/direct-start.log" 2>&1 || direct=$?
cat "$OUT/direct-start.log"
if [ "$direct" -eq 1 ] && grep -q 'CreatorCrate Core is required' "$OUT/direct-start.log" && grep -qx 'entries left: 0' "$OUT/direct-start.log"; then
  echo "[PASS] the web process started directly refused (exit 1) and wrote nothing"
else
  echo "[FAIL] direct start of the web process: exit $direct"; status=1
fi
missing=0
qual_run_container "$QUAL_PREFIX-missing" --network none "${SERVER_ENV[@]}" \
  --tmpfs /data/application:mode=1777,size=64m --tmpfs /data/projects:mode=1777,size=64m \
  --tmpfs /app/native/bin:ro,mode=0755,size=1m "$IMAGE" > "$OUT/missing-worker.log" 2>&1 || missing=$?
if [ "$missing" -ne 0 ] && ! grep -q 'listening on port' "$OUT/missing-worker.log"; then
  echo "[PASS] the default command without the worker did not run (exit $missing)"
else
  echo "[FAIL] the default command without the worker: exit $missing"; status=1
fi

echo "== default Rust-led server"
qual_create_volume "$QUAL_PREFIX-application"
qual_create_container "$APP" --network none "${SERVER_ENV[@]}" \
  -v "$QUAL_PREFIX-application:/data/application" --tmpfs /data/projects:mode=1777,size=512m \
  -v "$REPO/$QUAL:/probe:ro" "$IMAGE" >/dev/null
qual_docker start "$APP" >/dev/null
ready=0
for _ in $(seq 1 150); do
  qual_docker exec "$APP" node -e "fetch('http://127.0.0.1:3000/health').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))" 2>/dev/null && { ready=1; break; }
  sleep 0.2
done
[ "$ready" -eq 1 ] || { echo "[FAIL] the server never answered /health successfully; smoke not run"; exit 1; }
smoke=0
docker exec --user creatorcrate "$APP" node /probe/prod-smoke.mjs > "$OUT/smoke.log" 2>&1 || smoke=$?
cat "$OUT/smoke.log"
grep -q '^PROD-SMOKE RESULT PASS' "$OUT/smoke.log" && [ "$smoke" -eq 0 ] || status=1
echo "smoke driver: exit status $smoke" | tee -a "$OUT/smoke.log"
# `docker top` lists the container's processes from the host, so no per-process
# read inside the container can silently drop an entry. A listing only counts
# when it succeeded, and it covers that moment only.
core=$(qual_docker inspect -f '{{.State.Pid}}' "$APP")
if listing=$(qual_docker top "$APP" -eo pid,ppid,args) \
  && awk -v core="$core" '
      $1 == core && $3 == "/app/native/bin/creatorcrate-native-worker" && $4 == "--serve" { owner = 1 }
      $2 == core && $3 == "/usr/local/bin/node" && $4 == "/app/src/server.js" { web++ }
      END { exit !(owner && web == 1) }' <<<"$listing"; then
  echo "[PASS] the container's main process is the worker and launched the one web process" | tee -a "$OUT/smoke.log"
else
  echo "[FAIL] the container's process listing failed, timed out or did not show the worker and its web process" | tee -a "$OUT/smoke.log"
  status=1
fi

echo "== ordinary shutdown"
started=$SECONDS
if ! qual_docker stop -t 30 "$APP" >/dev/null; then
  echo "[FAIL] stopping the server container failed or timed out" | tee -a "$OUT/smoke.log"
  status=1
fi
code=$(qual_docker inspect -f '{{.State.ExitCode}}' "$APP")
echo "server stopped by SIGTERM after $((SECONDS - started)) s, exit code $code" | tee -a "$OUT/smoke.log"
qual_docker logs "$APP" > "$OUT/server.log" 2>&1
tail -n 8 "$OUT/server.log"
[ "$code" -eq 0 ] && grep -q 'installation released' "$OUT/server.log" || status=1

echo "== teardown"
exit "$status"
