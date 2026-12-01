#!/usr/bin/env bash
# Representative SMB qualification of the native worker. From the repository
# root, with Docker (Git Bash on Windows):
#
#   bash tests/native-qualification/smb-qualify.sh
#
# Disposable topology, created and removed by this invocation only (see
# owned-resources.sh): a Samba 4.17 server container (SMB 3.1.1 only, one
# share, one disposable user with a random password) on a private bridge
# network with no published ports; a Docker-managed CIFS volume mounted by the
# Docker daemon (ordinary default mount options apart from the forced
# uid/gid); unprivileged (uid 1000) worker containers with no network. No host
# SMB tooling, host configuration, privileged container or existing share is
# used.
#
#   1. normal Archive (128 MiB, 16 entries) and Watermark (6 mixed renditions)
#      runs of src/native/qualify-worker.js with input and workspace roots on
#      the share; the server's backing directory is sampled to show native
#      workspaces were written on the share;
#   2. smb-blocked-probe.mjs: genuine blocked CIFS I/O (the server container is
#      paused), same-worker control, cancellation, shutdown and forced exit;
#   3. an unrelated sentinel file on the share must be unchanged and no
#      CreatorCrate residue may remain there.
#
# The worker is built fresh from the working tree through the Dockerfile's
# native-artifact target, unless ARTIFACT_DIR names a directory holding an
# existing creatorcrate-native-worker and build record; either way it must
# match the working tree's native source and Cargo.lock. Output goes to a new
# directory under test-results/native-qualification/ (Git-ignored).
# QUAL_PROBE_TIMEOUT_S (default 900) bounds the blocked probe.
#
# Ends with "SMB QUALIFICATION RESULT: PASS" and exit status 0 only when every
# phase passed and every resource it created was confirmed removed. When the
# server's restoration or the probe's settlement cannot be confirmed, nothing
# is removed: the run fails and lists the resources left for manual
# resolution.
set -euo pipefail
export MSYS_NO_PATHCONV=1

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
QUAL=tests/native-qualification
# shellcheck source=owned-resources.sh
. "$QUAL/owned-resources.sh"

# The sentinel is created server-side and must keep its exact content.
sentinel_hash() {
  qual_docker exec "$SAMBA" sh -c 'test -f /srv/qual/unrelated.txt && sha256sum < /srv/qual/unrelated.txt' 2>/dev/null | cut -d' ' -f1
}
verify_sentinel() { # initial-hash
  local final
  final=$(sentinel_hash) || final=
  if [[ "$1" =~ ^[0-9a-f]{64}$ ]] && [ "$final" = "$1" ]; then
    echo "[PASS] sentinel unchanged: $final"
  else
    echo "[FAIL] sentinel missing, unreadable or changed: initial '$1', final '${final:-unavailable}'"
    return 1
  fi
}

samba_state() { # id -> "<running> <paused>", only from a well-formed inspection
  local state
  state=$(qual_docker container inspect -f '{{.State.Running}} {{.State.Paused}}' "$1" 2>/dev/null) || return 1
  [[ "$state" =~ ^(true|false)\ (true|false)$ ]] || return 1
  echo "$state"
}
share_clients_recorded() { # any recorded container other than the server may be using the share
  local entry
  for entry in "${OWNED_CONTAINERS[@]}"; do [ "${entry#* }" = "$SAMBA" ] || return 0; done
  return 1
}

# Unpauses this invocation's Samba server if it is paused and positively
# confirms it running and unpaused, which is required before any container
# that may be waiting on the share is terminated, waited for or removed. With
# no share client recorded, nothing can be waiting on the server.
restore_samba() {
  local id state
  id=$(qual_owned_container_id "$SAMBA") || return 0
  state=$(samba_state "$id") || state=unknown
  if [ "$state" = "true true" ]; then
    qual_docker unpause "$id" >/dev/null 2>&1 || true
    state=$(samba_state "$id") || state=unknown
    echo "$(date -u +%T) restored $SAMBA: running/paused=$state"
  fi
  [ "$state" = "true false" ] && return 0
  share_clients_recorded || return 0
  echo "could not confirm $SAMBA ($id) running and unpaused (running/paused=$state); containers using its share may be blocked" >&2
  return 1
}

# Exit code of a container that has ended, only from a successful docker wait
# answering a container exit status (0-255); a failed, timed-out, malformed or
# out-of-range answer is unknown settlement, never an exit code.
probe_wait() { # id
  local out
  out=$(qual_docker wait "$1" 2>/dev/null) || return 1
  [[ "$out" =~ ^(0|[1-9][0-9]{0,2})$ ]] && [ "$out" -le 255 ] || return 1
  echo "$out"
}

# Settles the blocked probe: restore the server first and confirm it, only
# then (when terminating) kill the probe, and confirm it ended. Without a
# confirmed restoration nothing that could wait on the share is attempted. A
# task blocked in CIFS may not end on the signal alone. Sets PROBE_STATUS to
# the probe's exit code, or "unknown", and PROBE_SETTLEMENT to settled or
# unsettled.
settle_probe() { # terminate (1 to kill the probe first, otherwise 0)
  local id
  PROBE_STATUS=unknown PROBE_SETTLEMENT=unsettled
  id=$(qual_owned_container_id "$PROBE") || return 1
  if ! restore_samba; then
    echo "not settling $PROBE ($id): $SAMBA is not confirmed restored; the probe is left as it is" >&2
    return 1
  fi
  if [ "$1" -eq 1 ]; then
    echo "$(date -u +%T) terminating $PROBE"
    qual_docker kill "$id" >/dev/null 2>&1 || true
  fi
  if PROBE_STATUS=$(probe_wait "$id"); then PROBE_SETTLEMENT=settled; return 0; fi
  PROBE_STATUS=unknown
  echo "could not confirm $PROBE ($id) ended: docker wait failed, timed out or answered unexpectedly; it remains" >&2
  return 1
}

worker_run() { # name, then the shell command run in the container
  local name=$1; shift
  qual_run_container "$name" -u 1000:1000 --network none \
    -v "$VOLUME:/smb" -v "$REPO/src:/opt/cc/src:ro" -v "$ARTIFACT_HOST:/artifact:ro" \
    --tmpfs /work:uid=1000,gid=1000,exec,size=512m -e HOME=/work -e TMPDIR=/work \
    "$NODE_IMAGE" sh -c 'set -e; cp /artifact/creatorcrate-native-worker /work/worker; chmod 0755 /work/worker
      sha256sum /work/worker; echo "share filesystem: $(stat -f -c %T /smb)"; grep " /smb " /proc/mounts | sed "s/,password=[^,]*//"
      cd /opt/cc/src/native && for f in *.js; do echo "source $(sha256sum "$f" | cut -d" " -f1) $f"; done; cd /opt/cc
      '"$*"
}

# Runs on every exit (normal completion, deadline, failure or interruption)
# before owned resources are removed, and is the only gate for that removal:
# once the probe has been started, which may leave it blocked on the share,
# nothing is removed until settle_probe has confirmed the server restored and
# the probe ended. A settlement not yet attempted is attempted once here,
# terminating the probe; one that already failed is not retried, and its
# resources are left for manual resolution.
before_cleanup() {
  rm -f "$OUT/.sampling"
  if [ -z "${PROBE_STARTED:-}" ] || [ "${PROBE_SETTLEMENT:-}" = settled ]; then restore_samba; return; fi
  if [ -n "${PROBE_SETTLEMENT:-}" ]; then
    echo "$PROBE was not confirmed settled; it and the resources it may depend on are left in place" >&2
    return 1
  fi
  settle_probe 1
}

sample_server() { # until the flag file disappears, list native workspaces on the server
  while [ -f "$OUT/.sampling" ]; do
    qual_docker exec "$SAMBA" sh -c 'find /srv/qual/normal -mindepth 3 -path "*/work/creatorcrate-stage-*" -printf "%s %P\n"' 2>/dev/null || true
    sleep 0.5
  done
}

smb_main() {
  [ $# -eq 0 ] || { echo "usage: bash $QUAL/smb-qualify.sh" >&2; exit 2; }
  REPO=$(pwd -W 2>/dev/null || pwd)
  qual_init smb
  NET=$QUAL_PREFIX-net SAMBA=$QUAL_PREFIX-samba VOLUME=$QUAL_PREFIX-share PROBE=$QUAL_PREFIX-probe
  SAMBA_IMAGE=cc-qual-smb-samba:$QUAL_RUN_ID NODE_IMAGE=cc-qual-smb-node:$QUAL_RUN_ID
  CTL=$OUT/ctl
  QUAL_BEFORE_CLEANUP=before_cleanup
  qual_install_exit "SMB QUALIFICATION RESULT"
  mkdir "$CTL"
  CTL_HOST=$(qual_host_path "$CTL")
  local overall=0

  echo "== worker artifact"
  if [ -n "${ARTIFACT_DIR:-}" ]; then
    qual_verify_artifact "$ARTIFACT_DIR"
  else
    ARTIFACT_DIR=$OUT/artifact
    docker build --platform linux/amd64 --target native-artifact --output "type=local,dest=$ARTIFACT_DIR" -f Dockerfile - \
      < <(tar --exclude=native/target --exclude=native/bin -cf - Dockerfile native) > "$OUT/artifact-build.log" 2>&1 \
      || { tail -n 40 "$OUT/artifact-build.log"; exit 1; }
    qual_verify_artifact "$ARTIFACT_DIR"
  fi
  ARTIFACT_HOST=$(qual_host_path "$ARTIFACT_DIR")
  echo "host qualification sources:"; qual_js_digests src/native | sed 's/^/source /' | tee "$OUT/host-sources.txt"

  echo "== images"
  qual_build_image "$SAMBA_IMAGE" -q -f "$QUAL/images/samba.Dockerfile" "$QUAL/images" >/dev/null
  qual_build_image "$NODE_IMAGE" -q -f "$QUAL/images/node.Dockerfile" "$QUAL/images" >/dev/null
  qual_run_container "$QUAL_PREFIX-smbd-version" --entrypoint smbd "$SAMBA_IMAGE" --version

  echo "== disposable SMB server"
  local password ip
  password=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
  qual_create_network "$NET" >/dev/null
  qual_create_container "$SAMBA" --network "$NET" -e SMB_PASSWORD="$password" "$SAMBA_IMAGE" >/dev/null
  qual_docker start "$SAMBA" >/dev/null
  ip=$(qual_docker inspect -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}" "$SAMBA")
  for _ in $(seq 1 100); do
    qual_docker exec "$SAMBA" bash -c 'exec 3<>/dev/tcp/127.0.0.1/445' 2>/dev/null && break || sleep 0.2
  done
  qual_docker exec "$SAMBA" bash -c 'exec 3<>/dev/tcp/127.0.0.1/445' # fails the run if smbd never listened
  # Server-side fixtures, created before the share is mounted, so the client
  # has never seen them and opening one needs the server.
  qual_docker exec "$SAMBA" sh -c 'set -e; mkdir -p /srv/qual/blocked /srv/qual/normal
    for f in a b c; do head -c 8388608 /dev/urandom > /srv/qual/blocked/$f.bin; done
    head -c 4096 /dev/urandom > /srv/qual/unrelated.txt
    chown -R 1500:1500 /srv/qual' | tee "$OUT/server-fixtures.log"
  local sentinel
  sentinel=$(sentinel_hash)
  [[ "$sentinel" =~ ^[0-9a-f]{64}$ ]] || { echo "sentinel could not be created" >&2; exit 1; }
  echo "sentinel initial: $sentinel" | tee -a "$OUT/server-fixtures.log"
  qual_create_volume "$VOLUME" --driver local --opt type=cifs --opt "device=//$ip/qual" \
    --opt "o=addr=$ip,username=smbqual,password=$password,vers=3.1.1,uid=1000,gid=1000"
  echo "server $SAMBA at $ip on network $NET; CIFS volume $VOLUME"

  echo "== normal operation on SMB"
  local workload label status sampler seen files left
  for workload in "--archive /smb/normal --bytes 134217728 --entries 16" "--watermark /smb/normal --images 6"; do
    label=${workload%% *}; label=${label#--}
    : > "$OUT/.sampling"
    sample_server > "$OUT/normal-$label-server-samples.log" &
    sampler=$!
    status=0
    worker_run "$QUAL_PREFIX-normal-$label" "node /opt/cc/src/native/qualify-worker.js --worker /work/worker $workload" \
      > "$OUT/normal-$label.log" 2>&1 || status=$?
    rm -f "$OUT/.sampling"; wait "$sampler" || true
    tail -n 40 "$OUT/normal-$label.log"
    seen=$(awk '{print $2}' "$OUT/normal-$label-server-samples.log" | cut -d/ -f1-3 | sort -u | grep -c . || true)
    files=$(awk '{print $2}' "$OUT/normal-$label-server-samples.log" | sort -u | grep -c / || true)
    echo "=== $label: exit status $status; server-side samples saw $seen native workspace(s), $files distinct workspace entries"
    [ "$status" -eq 0 ] && [ "$seen" -gt 0 ] && grep -qx 'RESULT: PASS' "$OUT/normal-$label.log" || overall=1
    if diff <(sed -n 's/^source //p' "$OUT/host-sources.txt") <(sed -n 's/^source //p' "$OUT/normal-$label.log"); then
      echo "[PASS] $label container ran the working tree's qualification sources"
    else
      echo "[FAIL] $label container sources differ from the working tree"; overall=1
    fi
  done
  left=$(qual_docker exec "$SAMBA" sh -c 'find /srv/qual/normal -mindepth 1 | wc -l')
  echo "server /srv/qual/normal entries after the runs: $left"
  [ "$left" -eq 0 ] || overall=1

  echo "== blocked SMB probe"
  qual_create_container "$PROBE" -u 1000:1000 --network none \
    --tmpfs /in:uid=1000,gid=1000,size=256m --tmpfs /ws:uid=1000,gid=1000,size=256m \
    --tmpfs /work:uid=1000,gid=1000,exec,size=64m -e HOME=/work -e TMPDIR=/work \
    -v "$VOLUME:/in/smb" -v "$REPO/src:/opt/cc/src:ro" -v "$ARTIFACT_HOST:/artifact:ro" \
    -v "$CTL_HOST:/ctl:ro" -v "$REPO/$QUAL:/probe:ro" \
    "$NODE_IMAGE" sh -c 'set -e; cp /artifact/creatorcrate-native-worker /work/worker; chmod 0755 /work/worker
      sha256sum /work/worker; sha256sum /probe/smb-blocked-probe.mjs; exec node /probe/smb-blocked-probe.mjs' >/dev/null
  PROBE_STARTED=1
  qual_docker start "$PROBE" >/dev/null
  local paused=0 resumed=0 timed_out=0 deadline=$((SECONDS + ${QUAL_PROBE_TIMEOUT_S:-900})) running logs next probe_status
  while :; do
    running=$(qual_docker inspect -f '{{.State.Running}}' "$PROBE")
    logs=$(qual_docker logs "$PROBE" 2>&1)
    next=$((paused + 1))
    if [ "$paused" -eq "$resumed" ] && grep -qx "QUAL-PAUSE $next" <<<"$logs"; then
      [ "$next" -eq 1 ] && { qual_docker exec "$SAMBA" smbstatus -b > "$OUT/smbstatus.log" 2>&1 || true; }
      qual_docker pause "$SAMBA" >/dev/null
      echo "$(date -u +%T.%3N) paused $SAMBA ($next)"
      : > "$CTL/paused-$next"; paused=$next
    fi
    if [ "$resumed" -lt "$paused" ] && grep -qx "QUAL-RESUME $paused" <<<"$logs"; then
      qual_docker unpause "$SAMBA" >/dev/null
      echo "$(date -u +%T.%3N) resumed $SAMBA ($paused)"
      : > "$CTL/resumed-$paused"; resumed=$paused
    fi
    [ "$running" = true ] || break
    if [ "$SECONDS" -gt "$deadline" ]; then
      echo "probe timed out" >&2
      timed_out=1; overall=1
      break
    fi
    sleep 0.2
  done
  settle_probe "$timed_out" || overall=1
  probe_status=$PROBE_STATUS
  qual_docker logs "$PROBE" > "$OUT/blocked-probe.log" 2>&1 || true
  cat "$OUT/blocked-probe.log"
  echo "=== blocked probe: exit status $probe_status; pauses $paused, resumes $resumed"
  [ "$probe_status" = 0 ] && [ "$paused" -eq 3 ] && [ "$resumed" -eq 3 ] \
    && grep -q '^QUAL-RESULT PASS' "$OUT/blocked-probe.log" || overall=1
  grep -q "^$(sha256sum "$QUAL/smb-blocked-probe.mjs" | cut -d' ' -f1)  /probe/smb-blocked-probe.mjs\$" "$OUT/blocked-probe.log" \
    && echo "[PASS] probe container ran the working tree's smb-blocked-probe.mjs" \
    || { echo "[FAIL] probe source differs from the working tree"; overall=1; }

  echo "== share after all runs"
  local remaining
  remaining=$(qual_docker exec "$SAMBA" sh -c 'cd /srv/qual && find . -mindepth 1 | sort | tr "\n" " "')
  echo "server share contents after all runs: $remaining" | tee -a "$OUT/server-fixtures.log"
  if grep -q 'creatorcrate' <<<"$remaining"; then echo "[FAIL] CreatorCrate residue on the share"; overall=1; fi
  if ! verify_sentinel "$sentinel" | tee -a "$OUT/server-fixtures.log"; then overall=1; fi

  echo "== teardown"
  exit "$overall"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then smb_main "$@"; fi
