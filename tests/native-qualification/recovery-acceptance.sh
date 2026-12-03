#!/usr/bin/env bash
# Disposable environment for the manual acceptance of native Recovery
# Details. From the repository root, with Docker (Git Bash on Windows):
#
#   bash tests/native-qualification/recovery-acceptance.sh start
#   bash tests/native-qualification/recovery-acceptance.sh stop <run id>
#
# `start` builds the ordinary production `runtime` image from the working
# tree under an invocation-specific tag (as sqlite-qualify.sh does), checks
# that its worker was built from the working tree's native source and that its
# src/native JavaScript matches the working tree, and starts one container of
# it running recovery-acceptance.mjs as the runtime user: the application on
# a fresh tmpfs data directory with the isolated recovery acceptance
# composition. Its port is published on 127.0.0.1 only (ACCEPTANCE_PORT,
# default 39460); no network beyond that and no volume. Restarting the
# container starts again from a fresh fixture. If anything fails before the
# application is ready, every resource it created is removed, as in
# owned-resources.sh. Once ready, the image and container are kept for manual
# acceptance and recorded in the run's output directory under
# test-results/native-qualification/ (Git-ignored).
#
# `stop` saves the container's log beside that record and removes exactly the
# recorded resources, each only after confirming its run label.
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
QUAL=tests/native-qualification
# shellcheck source=owned-resources.sh
. "$QUAL/owned-resources.sh"
PORT=${ACCEPTANCE_PORT:-39460}
[[ "$PORT" =~ ^[1-9][0-9]{0,4}$ ]] && [ "$PORT" -le 65535 ] || { echo "invalid ACCEPTANCE_PORT '$PORT'" >&2; exit 2; }

stop_environment() { # run id
  [[ "$1" =~ ^[a-z0-9][a-z0-9-]{0,40}$ ]] || { echo "invalid run id '$1'" >&2; exit 2; }
  OUT=$QUAL_OUT_PARENT/acceptance-$1
  [ -f "$OUT/resources.sh" ] || { echo "no recorded environment $OUT/resources.sh" >&2; exit 1; }
  QUAL_RUN_ID=$1
  # shellcheck source=/dev/null
  . "$OUT/resources.sh"
  local app
  app=$(qual_owned_container_id "$QUAL_PREFIX-app") && qual_docker logs "$app" > "$OUT/server.log" 2>&1 || true
  qual_cleanup || qual_cleanup || true
  # The record stays until every resource it names is confirmed removed.
  if qual_report_remaining; then
    rm -f "$OUT/resources.sh"
    echo "RECOVERY ACCEPTANCE TEARDOWN: PASS"
    exit 0
  fi
  echo "RECOVERY ACCEPTANCE TEARDOWN: FAIL"
  exit 1
}

case "${1-}:$#" in
  start:1) ;;
  stop:2) stop_environment "$2" ;;
  *) echo "usage: bash $QUAL/recovery-acceptance.sh start | stop <run id>" >&2; exit 2 ;;
esac

REPO=$(pwd -W 2>/dev/null || pwd)
qual_init acceptance
IMAGE=cc-qual-acceptance-app:$QUAL_RUN_ID
APP=$QUAL_PREFIX-app
# Until the environment is ready, any failure removes what was created.
qual_install_exit "RECOVERY ACCEPTANCE START"

echo "== production image (runtime target, including the native-build stage)"
qual_build_image "$IMAGE" --progress plain --platform linux/amd64 --target runtime -f Dockerfile - > "$OUT/image-build.log" 2>&1 \
  < <(tar --exclude=native/target --exclude=native/bin -cf - Dockerfile package.json pnpm-lock.yaml pnpm-workspace.yaml \
        vite.config.js client src vendor/7zip-wasm migrations downloads native) \
  || { tail -n 40 "$OUT/image-build.log"; exit 1; }
qual_run_container "$QUAL_PREFIX-record" --network none --entrypoint cat "$IMAGE" \
  /app/native/bin/creatorcrate-native-worker.build-record > "$OUT/image-worker.build-record"
source_sha=$(qual_native_source_sha)
grep -qx "native-source-sha256: $source_sha" "$OUT/image-worker.build-record" \
  || { echo "[FAIL] image worker source differs from the working tree ($source_sha)"; exit 1; }
echo "[PASS] image worker built from the working tree's native source $source_sha"
qual_js_digests src/native > "$OUT/host-sources.txt"
qual_run_container "$QUAL_PREFIX-sources" --network none --entrypoint sh "$IMAGE" \
  -c 'cd /app/src/native && for f in *.js; do printf "%s %s\n" "$(sha256sum "$f" | cut -d" " -f1)" "$f"; done' > "$OUT/image-sources.txt"
diff "$OUT/host-sources.txt" "$OUT/image-sources.txt" >/dev/null \
  || { echo "[FAIL] image src/native JavaScript differs from the working tree"; exit 1; }
echo "[PASS] image src/native JavaScript matches the working tree ($(wc -l < "$OUT/host-sources.txt") files)"

echo "== recovery acceptance application"
qual_create_container "$APP" -p "127.0.0.1:$PORT:3000" \
  -e NODE_ENV=production -e PORT=3000 -e TZ=UTC -e APP_NAME=CreatorCrate \
  -e APP_DATA_ROOT=/data/app -e PROJECTS_ROOT=/data/projects -e DATABASE_PATH=/data/app/creatorcrate.db \
  --tmpfs /data:mode=1777,size=512m \
  -v "$REPO/$QUAL:/probe:ro" -v "$REPO/native/creatorcrate-native/schema:/schema:ro" \
  "$IMAGE" node /probe/recovery-acceptance.mjs /schema/effects.sql >/dev/null
qual_docker start "$APP" >/dev/null
ready=0
for _ in $(seq 1 300); do
  logs=$(qual_docker logs "$APP" 2>&1) || true
  if grep -q '^RECOVERY ACCEPTANCE READY' <<<"$logs"; then ready=1; break; fi
  if grep -q '^recovery acceptance failed' <<<"$logs"; then break; fi
  sleep 0.5
done
qual_docker logs "$APP" > "$OUT/setup.log" 2>&1 || true
cat "$OUT/setup.log"
[ "$ready" -eq 1 ] || { echo "[FAIL] the acceptance application did not become ready"; exit 1; }

# Ready: keep the resources and record them for `stop`.
# Global declarations, since `stop` reads them inside a function.
declare -p QUAL_PREFIX OWNED_CONTAINERS OWNED_IMAGES OWNED_VOLUMES OWNED_NETWORKS   | sed 's/^declare /declare -g /' > "$OUT/resources.sh"
trap - EXIT INT TERM
echo "RECOVERY ACCEPTANCE ENVIRONMENT READY"
echo "  URL:       http://127.0.0.1:$PORT/projects"
echo "  container: $APP"
echo "  image:     $IMAGE"
echo "  record:    $OUT/resources.sh"
echo "  stop:      bash $QUAL/recovery-acceptance.sh stop $QUAL_RUN_ID"
