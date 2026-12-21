#!/usr/bin/env bash
# Disposable environment for the manual acceptance of native Recovery
# Details. From the repository root, with Docker (Git Bash on Windows):
#
#   bash tests/native-qualification/recovery-acceptance.sh start
#   bash tests/native-qualification/recovery-acceptance.sh share <run id>
#   bash tests/native-qualification/recovery-acceptance.sh stop <run id>
#
# `start` builds the ordinary production `runtime` image from the working
# tree under an invocation-specific tag (as sqlite-qualify.sh does), checks
# that its worker was built from the working tree's native source and that its
# src/native JavaScript matches the working tree, and starts one container of
# it running recovery-acceptance.mjs as the runtime user: the application with
# the isolated recovery acceptance composition, on a fresh data directory.
#
# ARTIFACT_DIR may name a directory holding an existing
# creatorcrate-native-worker and its build record (as for smb-qualify.sh),
# verified against the working tree's native source and Cargo.lock; the image
# then takes that worker in place of its native-build stage, which needs the
# network for the musl target and crates. Its RUN steps get an unreachable
# proxy (proxy arguments are not part of the build cache key), so a step not
# already cached fails instead of downloading.
#
# All of /data (database, projects, the native workspace, temporary files) is
# an ext4 filesystem in a disposable image in the run's output directory
# under test-results/native-qualification/ (Git-ignored), so it stays in this
# checkout; a Docker Desktop bind mount itself refuses RENAME_NOREPLACE. Only
# to attach and mount it the container is privileged and starts as root; the
# application runs as the image's runtime user without capabilities. The
# loop device belongs to the Docker VM's kernel and outlives the container, so
# the container releases it when the application exits, and the image is
# removed only once its log confirms that (release_storage).
#
# Its port is published on 127.0.0.1 only (ACCEPTANCE_PORT, default 39460);
# no network beyond that and no volume. A fresh fixture needs `stop` and then
# `start`, never docker restart: while the image is still attached (as when
# the sidecar keeps its device mounted) the container refuses to reinitialize
# it. If anything fails before the application and its
# share are ready, the storage is released and every resource it created is
# removed, as in owned-resources.sh. Once ready, the images and containers are
# kept for manual acceptance and recorded in the run's output directory.
#
# Live Explorer access: `start` also starts a Samba sidecar (images/
# samba.Dockerfile with its own entrypoint below) sharing the projects
# directory, and `share` attaches one to an environment already running,
# without touching its fixture. The sidecar mounts the loop device the
# application container attached, never a second one over the image: one
# kernel, one block device, so one ext4 superblock and the same live files.
# It then keeps only a bind mount of projects/ (no database, app data or
# temporary files) and needs CAP_SYS_ADMIN and that one device, not
# --privileged. SMB 3.1.1 only, signing mandatory, one authenticated account
# (ccshare) with a random password kept in the run's Git-ignored output
# directory, file access as the runtime uid/gid 999:999, reserved
# .creatorcrate-* entries vetoed (hidden and inaccessible), published on
# 127.0.0.1 only (ACCEPTANCE_SMB_PORT, default 39461). Windows maps it
# manually and nonpersistently with net use /TCPPORT, as printed when ready.
#
# `stop` first stops the sidecar and confirms from its log that its mount was
# released (while it is mounted, the application's own release cannot detach
# the loop device), then stops the application, confirms the storage released
# and removes its image, saves the containers' logs beside the record and
# removes exactly the recorded resources, each only after confirming its run
# label.
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
QUAL=tests/native-qualification
# shellcheck source=owned-resources.sh
. "$QUAL/owned-resources.sh"
PORT=${ACCEPTANCE_PORT:-39460}
[[ "$PORT" =~ ^[1-9][0-9]{0,4}$ ]] && [ "$PORT" -le 65535 ] || { echo "invalid ACCEPTANCE_PORT '$PORT'" >&2; exit 2; }
SMB_PORT=${ACCEPTANCE_SMB_PORT:-39461}
[[ "$SMB_PORT" =~ ^[1-9][0-9]{0,4}$ ]] && [ "$SMB_PORT" -le 65535 ] && [ "$SMB_PORT" -ne "$PORT" ] \
  || { echo "invalid ACCEPTANCE_SMB_PORT '$SMB_PORT'" >&2; exit 2; }

# Run as PID 1 of the application container: attaches and mounts the ext4
# image at /data, runs the command as the runtime user, forwards a stop to it
# and, once it exits, unmounts and detaches.
STORAGE_ENTRY='
img=/storage/data.ext4
release() {
  if grep -q " /data " /proc/mounts; then umount /data; fi
  for l in $(losetup -j "$img" | cut -d: -f1); do losetup -d "$l"; done
  if grep -q " /data " /proc/mounts || [ -n "$(losetup -j "$img")" ]; then
    echo "ACCEPTANCE STORAGE NOT RELEASED"; return 1
  fi
  echo "ACCEPTANCE STORAGE RELEASED"
}
# A restarted container can find its image still attached (the Samba sidecar
# keeps the device mounted); reinitializing would truncate and reformat the
# live filesystem and attach a second device, so refuse without touching either.
if [ -e "$img" ]; then
  attached=$(losetup -j "$img") || { echo "ACCEPTANCE STORAGE NOT INITIALIZED: cannot list loop devices of $img"; exit 1; }
  if [ -n "$attached" ]; then
    echo "ACCEPTANCE STORAGE NOT INITIALIZED: $img is still attached ($attached); use recovery-acceptance.sh stop <run id> and then start, not docker restart"
    exit 1
  fi
fi
truncate -s 512M "$img" && mkfs.ext4 -q -F "$img" || exit 1
loop=$(losetup -f --show "$img") || exit 1
echo "ACCEPTANCE STORAGE ATTACHED $loop"
mkdir -p /data && mount -n -t ext4 "$loop" /data   && mkdir /data/tmp && chown creatorcrate:creatorcrate /data /data/tmp || { release; exit 1; }
echo "acceptance storage: $(stat -f -c %T /data) image $img via $loop"
setpriv --reuid=creatorcrate --regid=creatorcrate --init-groups --inh-caps=-all --bounding-set=-all --no-new-privs   env HOME="$(getent passwd creatorcrate | cut -d: -f6)" TMPDIR=/data/tmp "$@" &
app=$!
trap "kill -TERM $app 2>/dev/null" TERM INT
wait "$app"; status=$?
while kill -0 "$app" 2>/dev/null; do wait "$app"; status=$?; done
release || status=1
exit "$status"
'

# Run as PID 1 of the Samba sidecar with the application's loop device as its
# argument: mounts that device (never mkfs), keeps only a bind mount of
# projects/, serves it until stopped, then ends every smbd process and
# unmounts. The forced user is the runtime uid/gid 999 (gid 999 already
# exists in this image), so files created through the share belong to the
# application.
SHARE_ENTRY='
set -u
dev=$1
: "${SMB_PASSWORD:?SMB_PASSWORD is required}"
release() {
  if grep -q " /srv/projects " /proc/mounts; then umount /srv/projects; fi
  if grep -q " /mnt/storage " /proc/mounts; then umount /mnt/storage; fi
  if grep -qE " /(srv/projects|mnt/storage) " /proc/mounts; then
    echo "ACCEPTANCE SHARE STORAGE NOT RELEASED"; return 1
  fi
  echo "ACCEPTANCE SHARE STORAGE RELEASED"
}
smbd_pids() {
  for p in /proc/[0-9]*; do [ "$(cat "$p/comm" 2>/dev/null)" = smbd ] && echo "${p#/proc/}"; done
}
[ -b "$dev" ] || { echo "no block device $dev"; exit 1; }
useradd -r -M -u 999 -g 999 -s /usr/sbin/nologin creatorcrate || exit 1
useradd -M -u 1501 -s /usr/sbin/nologin ccshare || exit 1
printf "%s\n%s\n" "$SMB_PASSWORD" "$SMB_PASSWORD" | smbpasswd -a -s ccshare >/dev/null || exit 1
unset SMB_PASSWORD
mkdir -p /mnt/storage /srv/projects
mount -n -t ext4 -o nodev,nosuid,noexec "$dev" /mnt/storage || exit 1
echo "ACCEPTANCE SHARE STORAGE ATTACHED $dev"
mount -n --bind /mnt/storage/projects /srv/projects && umount /mnt/storage || { release; exit 1; }
cat > /etc/samba/smb.conf <<EOF
[global]
server role = standalone server
server min protocol = SMB3_11
server signing = mandatory
restrict anonymous = 2
map to guest = Never
disable netbios = yes
smb ports = 445
smb2 leases = no
load printers = no
printing = bsd
printcap name = /dev/null
disable spoolss = yes
log level = 1
[projects]
path = /srv/projects
read only = no
valid users = ccshare
force user = creatorcrate
create mask = 0644
directory mask = 0755
follow symlinks = no
veto files = /.creatorcrate-*/
oplocks = no
EOF
smbd --foreground --no-process-group --debug-stdout &
smb=$!
trap "kill -TERM $smb 2>/dev/null" TERM INT
wait "$smb"; status=$?
while kill -0 "$smb" 2>/dev/null; do wait "$smb"; status=$?; done
for _ in $(seq 1 60); do
  pids=$(smbd_pids); [ -n "$pids" ] || break
  kill -TERM $pids 2>/dev/null; sleep 0.5
done
release || status=1
exit "$status"
'

# Stops the Samba sidecar, if one was created, so no other mount of the
# application's storage remains. Fails, withholding everything after it,
# unless the sidecar is confirmed absent, or stopped with its log confirming
# the release or showing it never mounted.
release_share() {
  local smb logs running s=0
  smb=$(qual_owned_container_id "$SAMBA") || return 0
  qual_presence container "$smb" >/dev/null || s=$?
  [ "$s" -ne 1 ] || return 0
  qual_docker stop -t 60 "$smb" >/dev/null 2>&1 || true
  running=$(qual_docker container inspect -f '{{.State.Running}}' "$smb" 2>/dev/null) || running=unknown
  logs=$(qual_docker logs "$smb" 2>&1) || { echo "share: the Samba sidecar log cannot be read" >&2; return 1; }
  [ "$running" = false ] || { echo "share: could not confirm the Samba sidecar stopped" >&2; return 1; }
  if grep -q '^ACCEPTANCE SHARE STORAGE ATTACHED' <<<"$logs" && ! grep -q '^ACCEPTANCE SHARE STORAGE RELEASED' <<<"$logs"; then
    echo "share: the Samba sidecar did not confirm releasing its mount of the storage" >&2
    return 1
  fi
  echo "share: Samba stopped and its mount released"
}

# Writes the record `stop` reads: the resources of the environment as it was
# (PREV_*, when attaching) and those created by this invocation. Global
# declarations, since `stop` reads them inside a function.
write_record() {
  local OWNED_CONTAINERS=("${PREV_CONTAINERS[@]}" "${OWNED_CONTAINERS[@]}") OWNED_IMAGES=("${PREV_IMAGES[@]}" "${OWNED_IMAGES[@]}")
  local OWNED_VOLUMES=("${PREV_VOLUMES[@]}" "${OWNED_VOLUMES[@]}") OWNED_NETWORKS=("${PREV_NETWORKS[@]}" "${OWNED_NETWORKS[@]}")
  declare -p QUAL_PREFIX OWNED_CONTAINERS OWNED_IMAGES OWNED_VOLUMES OWNED_NETWORKS \
    | sed 's/^declare /declare -g /' > "$OUT/resources.sh"
}
PREV_CONTAINERS=() PREV_IMAGES=() PREV_VOLUMES=() PREV_NETWORKS=()

# Starts the Samba sidecar on the loop device the running application
# container attached, and confirms both see the same projects directory.
start_share() {
  local loop mounted smb_image=cc-qual-acceptance-samba:$QUAL_RUN_ID app_id same_app same_smb ready=0
  loop=$(qual_docker exec "$APP" losetup -j /storage/data.ext4 | cut -d: -f1)
  [[ "$loop" =~ ^/dev/loop[0-9]+$ ]] || { echo "[FAIL] no single loop device is attached to the application's storage ('$loop')"; return 1; }
  mounted=$(qual_docker exec "$APP" sh -c 'grep " /data " /proc/self/mountinfo' | sed -n 's/.* - [^ ]* \([^ ]*\) .*/\1/p')
  [ "$mounted" = "$loop" ] || { echo "[FAIL] the application's /data is not mounted from $loop ('$mounted')"; return 1; }
  echo "== Samba sidecar on the application's $loop"
  qual_build_image "$smb_image" --progress plain --platform linux/amd64 -f "$QUAL/images/samba.Dockerfile" "$QUAL/images" \
    > "$OUT/samba-build.log" 2>&1 || { tail -n 40 "$OUT/samba-build.log"; return 1; }
  # The password stays in the Git-ignored output directory and the disposable
  # container's environment; it is never printed.
  (umask 077; od -An -N16 -tx1 /dev/urandom | tr -d ' \n' > "$OUT/share-password.txt") || return 1
  qual_create_container "$SAMBA" -p "127.0.0.1:$SMB_PORT:445" --cap-add SYS_ADMIN --device "$loop" \
    -e SMB_PASSWORD="$(cat "$OUT/share-password.txt")" --entrypoint sh "$smb_image" -c "$SHARE_ENTRY" share "$loop" >/dev/null || return 1
  qual_docker start "$SAMBA" >/dev/null || return 1
  for _ in $(seq 1 120); do
    [ "$(qual_docker container inspect -f '{{.State.Running}}' "$SAMBA" 2>/dev/null)" = true ] || break
    if qual_docker exec "$SAMBA" bash -c 'exec 3<>/dev/tcp/127.0.0.1/445' 2>/dev/null; then ready=1; break; fi
    sleep 0.5
  done
  qual_docker logs "$SAMBA" > "$OUT/share-setup.log" 2>&1 || true
  [ "$ready" -eq 1 ] || { cat "$OUT/share-setup.log"; echo "[FAIL] the Samba sidecar did not start serving"; return 1; }
  same_app=$(qual_docker exec "$APP" stat -c '%d %i' /data/projects) || same_app=app
  same_smb=$(qual_docker exec "$SAMBA" stat -c '%d %i' /srv/projects) || same_smb=share
  [ "$same_app" = "$same_smb" ] || { echo "[FAIL] the share is not the application's projects directory ($same_app / $same_smb)"; return 1; }
  echo "[PASS] Samba shares the application's live projects directory (device/inode $same_app) on 127.0.0.1:$SMB_PORT"
}

share_instructions() {
  local pw
  pw="$(qual_host_path "$OUT")/share-password.txt"
  echo "  Explorer:  (with X: free, in a non-elevated PowerShell)"
  echo "    net use X: \\\\127.0.0.1\\projects /TCPPORT:$SMB_PORT /user:ccshare (Get-Content '${pw//\//\\}') /persistent:no"
  echo "    net use X: /delete"
}

# Attaches a Samba sidecar to a running environment. On failure only what
# this invocation created is released and removed; the record keeps naming
# everything, so `stop` can resolve whatever could not be.
share_environment() { # run id
  [[ "$1" =~ ^[a-z0-9][a-z0-9-]{0,40}$ ]] || { echo "invalid run id '$1'" >&2; exit 2; }
  OUT=$QUAL_OUT_PARENT/acceptance-$1
  [ -f "$OUT/resources.sh" ] || { echo "no recorded environment $OUT/resources.sh" >&2; exit 1; }
  QUAL_RUN_ID=$1
  # shellcheck source=/dev/null
  . "$OUT/resources.sh"
  APP=$QUAL_PREFIX-app SAMBA=$QUAL_PREFIX-samba
  local app entry kind ref list s
  app=$(qual_owned_container_id "$APP") || { echo "the record names no application container" >&2; exit 1; }
  # Entries left by an earlier failed attach are dropped only once confirmed
  # absent; a sidecar or image that may still exist is left to `stop`.
  for entry in "${OWNED_CONTAINERS[@]}" "${OWNED_IMAGES[@]}"; do
    case ${entry#* } in
      "$SAMBA") kind=container ref=${entry%% *} list=OWNED_CONTAINERS ;;
      "cc-qual-acceptance-samba:$QUAL_RUN_ID") kind=image ref=${entry#* } list=OWNED_IMAGES ;;
      *) continue ;;
    esac
    s=0; qual_presence "$kind" "$ref" >/dev/null || s=$?
    [ "$s" -eq 1 ] || { echo "the record names the $kind ${entry#* }, which exists or cannot be inspected; stop the environment first" >&2; exit 1; }
    qual_forget "$list" "$entry"
  done
  qual_confirm_owned container "$app" || exit 1
  [ "$(qual_docker container inspect -f '{{.State.Running}}' "$app" 2>/dev/null)" = true ] || { echo "the application container $APP is not running" >&2; exit 1; }
  PREV_CONTAINERS=("${OWNED_CONTAINERS[@]}") PREV_IMAGES=("${OWNED_IMAGES[@]}") PREV_VOLUMES=("${OWNED_VOLUMES[@]}") PREV_NETWORKS=("${OWNED_NETWORKS[@]}")
  OWNED_CONTAINERS=() OWNED_IMAGES=() OWNED_VOLUMES=() OWNED_NETWORKS=()
  QUAL_BEFORE_CLEANUP=share_before_cleanup
  qual_install_exit "RECOVERY ACCEPTANCE SHARE"
  start_share || exit 1
  write_record
  trap - EXIT INT TERM
  echo "RECOVERY ACCEPTANCE SHARE READY"
  share_instructions
  echo "  stop:      bash $QUAL/recovery-acceptance.sh stop $QUAL_RUN_ID"
  exit 0
}
# Records the attempt's resources before anything is removed, so whatever
# cannot be removed stays recorded for `stop`; entries removed afterwards are
# confirmed absent and forgotten there.
share_before_cleanup() { write_record; release_share; }

# Stops the Samba sidecar and then the application container, if created, so
# they release the storage; then removes the disposable image. Fails, leaving
# the image and withholding removal, unless each container's log confirms the
# release or shows the image was never attached.
release_storage() {
  local app logs
  release_share || return 1
  if app=$(qual_owned_container_id "$APP"); then
    qual_docker stop -t 60 "$app" >/dev/null 2>&1 || true
    logs=$(qual_docker logs "$app" 2>&1) || { echo "storage: the application log cannot be read" >&2; return 1; }
    if grep -q '^ACCEPTANCE STORAGE ATTACHED' <<<"$logs" && ! grep -q '^ACCEPTANCE STORAGE RELEASED' <<<"$logs"; then
      echo "storage: the container did not confirm releasing $OUT/storage/data.ext4; it is left in place" >&2
      return 1
    fi
  fi
  rm -f "$OUT/storage/data.ext4" && { [ ! -d "$OUT/storage" ] || rmdir "$OUT/storage"; } || return 1
  echo "storage: ext4 released and image removed"
}

stop_environment() { # run id
  [[ "$1" =~ ^[a-z0-9][a-z0-9-]{0,40}$ ]] || { echo "invalid run id '$1'" >&2; exit 2; }
  OUT=$QUAL_OUT_PARENT/acceptance-$1
  [ -f "$OUT/resources.sh" ] || { echo "no recorded environment $OUT/resources.sh" >&2; exit 1; }
  QUAL_RUN_ID=$1
  # shellcheck source=/dev/null
  . "$OUT/resources.sh"
  local app smb released=0
  APP=$QUAL_PREFIX-app SAMBA=$QUAL_PREFIX-samba
  release_storage || released=1
  app=$(qual_owned_container_id "$APP") && qual_docker logs "$app" > "$OUT/server.log" 2>&1 || true
  smb=$(qual_owned_container_id "$SAMBA") && qual_docker logs "$smb" > "$OUT/share.log" 2>&1 || true
  if [ "$released" -ne 0 ]; then
    qual_report_remaining || true
    echo "RECOVERY ACCEPTANCE TEARDOWN: FAIL"
    exit 1
  fi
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
  share:2) share_environment "$2" ;;
  stop:2) stop_environment "$2" ;;
  *) echo "usage: bash $QUAL/recovery-acceptance.sh start | share <run id> | stop <run id>" >&2; exit 2 ;;
esac

REPO=$(pwd -W 2>/dev/null || pwd)
qual_init acceptance
IMAGE=cc-qual-acceptance-app:$QUAL_RUN_ID
APP=$QUAL_PREFIX-app SAMBA=$QUAL_PREFIX-samba
# Until the environment is ready, any failure releases the storage and removes
# what was created.
QUAL_BEFORE_CLEANUP=release_storage
qual_install_exit "RECOVERY ACCEPTANCE START"

NATIVE_STAGE=()
if [ -n "${ARTIFACT_DIR:-}" ]; then
  echo "== production image (runtime target, worker from $ARTIFACT_DIR)"
  qual_verify_artifact "$ARTIFACT_DIR" || exit 1
  mkdir -p "$OUT/native-build/out"
  cp "$ARTIFACT_DIR/creatorcrate-native-worker" "$ARTIFACT_DIR/creatorcrate-native-worker.build-record" "$OUT/native-build/out/"
  NATIVE_STAGE=(--build-context "native-build=$OUT/native-build")
  for proxy in HTTP_PROXY HTTPS_PROXY http_proxy https_proxy; do NATIVE_STAGE+=(--build-arg "$proxy=http://127.0.0.1:9"); done
else
  echo "== production image (runtime target, including the native-build stage)"
fi
qual_build_image "$IMAGE" --progress plain --platform linux/amd64 --target runtime "${NATIVE_STAGE[@]}" -f Dockerfile - > "$OUT/image-build.log" 2>&1 \
  < <(tar --exclude=native/target --exclude=native/bin -cf - Dockerfile package.json pnpm-lock.yaml pnpm-workspace.yaml release-manifest.json \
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
mkdir "$OUT/storage"
qual_create_container "$APP" -p "127.0.0.1:$PORT:3000" \
  -e NODE_ENV=production -e PORT=3000 -e TZ=UTC -e APP_NAME=CreatorCrate \
  -e APP_DATA_ROOT=/data/app -e PROJECTS_ROOT=/data/projects -e DATABASE_PATH=/data/app/creatorcrate.db \
  --privileged --user 0:0 --entrypoint sh -v "$(qual_host_path "$OUT/storage"):/storage" \
  -v "$REPO/$QUAL:/probe:ro" -v "$REPO/native/creatorcrate-native/schema:/schema:ro" \
  "$IMAGE" -c "$STORAGE_ENTRY" acceptance node /probe/recovery-acceptance.mjs /schema/effects.sql >/dev/null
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
start_share || exit 1

# Ready: keep the resources and record them for `stop`.
write_record
trap - EXIT INT TERM
echo "RECOVERY ACCEPTANCE ENVIRONMENT READY"
echo "  URL:       http://127.0.0.1:$PORT/projects"
echo "  container: $APP"
echo "  image:     $IMAGE"
echo "  storage:   $OUT/storage/data.ext4 (ext4 at /data)"
echo "  share:     $SAMBA, projects/ on 127.0.0.1:$SMB_PORT"
share_instructions
echo "  record:    $OUT/resources.sh"
echo "  stop:      bash $QUAL/recovery-acceptance.sh stop $QUAL_RUN_ID"
