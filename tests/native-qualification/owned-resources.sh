# Docker resource ownership for the native qualification procedures; sourced
# by smb-qualify.sh, prod-smoke.sh and sqlite-qualify.sh, never run directly.
#
# Every invocation names its resources from its own run id, so it never needs
# to remove anything to start. A name that already exists is refused, never
# removed or reused. Each resource carries the label
# cc.qualification.run=<run id>.
#
# Docker answers `inspect` with exit status 1 both for a missing object and
# for an unreachable daemon, so a failed inspection never establishes
# absence. Presence is decided only from a complete, successfully returned and
# well-formed listing of that object type (qual_presence): present, absent,
# or unknown when the listing failed, timed out or was malformed. Only a
# confirmed absence allows a creation, and only a confirmed absence lets an
# inventory entry be forgotten.
#
# A resource is recorded by its intended name before its create or build is
# issued, so an interruption at any point cannot lose it; once Docker reports
# the object's id, the entry is switched to that id. Being recorded never
# authorizes removal: cleanup forgets an entry confirmed absent and removes
# one only after confirming its label.
# Cleanup can be repeated after a partial cleanup; whatever it cannot remove,
# or cannot confirm removed, stays in the inventory and is reported with its
# identity, which makes the procedure fail. Every Docker command other than
# image builds and attached workload runs is bounded by QUAL_DOCKER_TIMEOUT_S.

QUAL_LABEL=cc.qualification.run
QUAL_DOCKER_TIMEOUT_S=${QUAL_DOCKER_TIMEOUT_S:-120}
# Fixed, Git-ignored, repository-relative parent of every invocation's output
# directory; the procedures run from the repository root.
QUAL_OUT_PARENT=test-results/native-qualification
OWNED_CONTAINERS=() # "id name"
OWNED_VOLUMES=()    # "name"
OWNED_NETWORKS=()   # "id name"
OWNED_IMAGES=()     # "id tag" (id "?" until the build reports one)
# Containers and networks are "<name> <name>" until their id is known.

qual_docker() { timeout "$QUAL_DOCKER_TIMEOUT_S" docker "$@"; }

# Host form of an existing directory, for Docker bind sources (Windows form
# under Git Bash). Resolved from the directory itself, never by joining a
# possibly absolute path onto the repository path.
qual_host_path() { (cd "$1" && { pwd -W 2>/dev/null || pwd; }); }

# Confirms the output parent is a real directory inside this checkout (no
# symbolic link or junction on the way) that Git ignores.
qual_check_out_parent() {
  local root d=. part
  root=$(pwd -P) || return 1
  for part in ${QUAL_OUT_PARENT//\// }; do
    d=$d/$part
    [ -L "$d" ] || [ -e "$d" ] || mkdir "$d" || return 1
    if [ -L "$d" ] || [ ! -d "$d" ] || [ "$(cd "$d" && pwd -P)" != "$root/${d#./}" ]; then
      echo "refusing: output parent component $d is not a real directory inside $root" >&2; return 1
    fi
  done
  git check-ignore -q "$QUAL_OUT_PARENT/probe" || { echo "refusing: $QUAL_OUT_PARENT is not ignored by Git here" >&2; return 1; }
}

# Sets QUAL_RUN_ID (QUAL_RUN_ID may be given; it must be a fresh lowercase
# name fragment) and creates the invocation's own new output directory
# $QUAL_OUT_PARENT/<kind>-<run id>; an existing one is never reused.
qual_init() { # kind
  local kind=$1
  if [ -n "${QUAL_OUT_ROOT+set}" ]; then
    echo "QUAL_OUT_ROOT is not supported: output always goes to a new directory under $QUAL_OUT_PARENT" >&2; return 2
  fi
  QUAL_RUN_ID=${QUAL_RUN_ID:-$(date -u +%Y%m%d-%H%M%S)-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')}
  [[ "$QUAL_RUN_ID" =~ ^[a-z0-9][a-z0-9-]{0,40}$ ]] || { echo "invalid QUAL_RUN_ID '$QUAL_RUN_ID'" >&2; return 2; }
  QUAL_PREFIX="cc-qual-$kind-$QUAL_RUN_ID"
  qual_check_out_parent || return 1
  OUT="$QUAL_OUT_PARENT/$kind-$QUAL_RUN_ID"
  mkdir "$OUT" || { echo "output directory $OUT already exists; refusing to reuse it" >&2; return 1; }
  echo "run id $QUAL_RUN_ID; resources named $QUAL_PREFIX-* and cc-qual-$kind-*:$QUAL_RUN_ID; output $OUT"
}

# The daemon's complete list of one object type as "<id> <name>" lines
# (volumes: "<name> <name>"; images: "<id> <repository>:<tag>"). Fails if the
# listing fails, times out or contains a line of unexpected form.
qual_list() { # type
  local out re line
  case $1 in
    container) re='^[0-9a-f]{64} [^ ]+$'; out=$(qual_docker container ls -a --no-trunc --format '{{.ID}} {{.Names}}') || return 1 ;;
    network) re='^[0-9a-f]{64} [^ ]+$'; out=$(qual_docker network ls --no-trunc --format '{{.ID}} {{.Name}}') || return 1 ;;
    volume) re='^[A-Za-z0-9][A-Za-z0-9_.-]*$'; out=$(qual_docker volume ls --format '{{.Name}}') || return 1 ;;
    image) re='^sha256:[0-9a-f]{64} [^ ]+$'; out=$(qual_docker image ls --no-trunc --format '{{.ID}} {{.Repository}}:{{.Tag}}') || return 1 ;;
    *) return 1 ;;
  esac
  while IFS= read -r line; do
    [ -z "$line" ] || [[ "$line" =~ $re ]] || return 1
  done <<<"$out"
  if [ "$1" = volume ]; then sed 's/.*/& &/' <<<"$out"; else printf '%s\n' "$out"; fi
}

# 0 present (prints its id), 1 confirmed absent, 2 unknown.
qual_presence() { # type ref (id, name or image tag)
  local list id name
  list=$(qual_list "$1") || return 2
  while read -r id name; do
    [ -n "$id" ] || continue
    if [ "$id" = "$2" ] || [ "$name" = "$2" ]; then echo "$id"; return 0; fi
  done <<<"$list"
  return 1
}

# 0 carries this invocation's label, 1 confirmed to carry another value
# (in QUAL_SEEN_LABEL), 2 unknown (inspection failed or answered oddly).
qual_ownership() { # type ref
  local label re='^([a-z0-9][a-z0-9-]*|<no value>)?$'
  case $1 in
    container|image) label=$(qual_docker "$1" inspect -f "{{index .Config.Labels \"$QUAL_LABEL\"}}" "$2" 2>/dev/null) || return 2 ;;
    *) label=$(qual_docker "$1" inspect -f "{{index .Labels \"$QUAL_LABEL\"}}" "$2" 2>/dev/null) || return 2 ;;
  esac
  [[ "$label" =~ $re ]] || return 2
  QUAL_SEEN_LABEL=$label
  [ "$label" = "$QUAL_RUN_ID" ] && return 0
  return 1
}
qual_confirm_owned() { # type ref -> as qual_ownership, explaining any refusal
  local s=0
  qual_ownership "$1" "$2" || s=$?
  case $s in
    0) return 0 ;;
    1) echo "refusing: $1 $2 carries $QUAL_LABEL='$QUAL_SEEN_LABEL', not this invocation's; it is left untouched" >&2 ;;
    *) echo "unresolved: the ownership of $1 $2 could not be inspected; it is left untouched" >&2 ;;
  esac
  return "$s"
}

# Succeeds only when Docker positively confirms that no such object exists.
qual_preflight() { # type name
  local s=0
  qual_presence "$1" "$2" >/dev/null || s=$?
  case $s in
    1) return 0 ;;
    0) echo "refusing: $1 $2 already exists and was not created by this invocation; it is left untouched" >&2 ;;
    *) echo "refusing to create $1 $2: Docker could not confirm that it does not exist; nothing was created" >&2 ;;
  esac
  return 1
}

qual_record() { # type id name
  case $1 in
    container) OWNED_CONTAINERS+=("$2 $3") ;;
    network) OWNED_NETWORKS+=("$2 $3") ;;
    volume) OWNED_VOLUMES+=("$3") ;;
    image) OWNED_IMAGES+=("$2 $3") ;;
  esac
}
# Confirms the name is free, then records it as pending, before anything is
# created.
qual_record_pending() { # type name
  qual_preflight "$1" "$2" || return 1
  if [ "$1" = image ]; then qual_record image '?' "$2"; else qual_record "$1" "$2" "$2"; fi
}
# Switches a pending entry to the reported id in a single assignment, so no
# interruption point leaves the resource unrecorded.
qual_record_id() { # array-name pending-entry id-entry
  local -n list=$1
  local i
  for i in "${!list[@]}"; do [ "${list[i]}" != "$2" ] || list[i]=$3; done
}
qual_create_unconfirmed() { # type name
  echo "unresolved: the create of $1 $2 failed or answered unexpectedly; it may have been created and stays recorded until cleanup resolves it" >&2
}

qual_create_network() { # name [docker network create options...]
  local name=$1 id; shift
  qual_record_pending network "$name" || return 1
  if ! id=$(qual_docker network create --label "$QUAL_LABEL=$QUAL_RUN_ID" "$@" "$name") || [[ ! "$id" =~ ^[0-9a-f]{64}$ ]]; then
    qual_create_unconfirmed network "$name"; return 1
  fi
  qual_record_id OWNED_NETWORKS "$name $name" "$id $name"
  qual_confirm_owned network "$id" || return 1
}

qual_create_volume() { # name [docker volume create options...]
  local name=$1 s=0; shift
  qual_record_pending volume "$name" || return 1
  # `docker volume create` also succeeds for an existing name, so success does
  # not establish ownership; the label decides. A volume confirmed to carry
  # another label was not created here and is dropped from the inventory
  # untouched; one whose label cannot be read stays recorded, unresolved.
  if ! qual_docker volume create --label "$QUAL_LABEL=$QUAL_RUN_ID" "$@" "$name" >/dev/null; then
    qual_create_unconfirmed volume "$name"; return 1
  fi
  qual_confirm_owned volume "$name" || s=$?
  [ "$s" -ne 1 ] || qual_forget OWNED_VOLUMES "$name"
  [ "$s" -eq 0 ]
}

qual_build_image() { # tag [docker build arguments...]
  local tag=$1 iid id; shift
  qual_record_pending image "$tag" || return 1
  iid="$OUT/.iid-$RANDOM$RANDOM"
  if ! docker build --label "$QUAL_LABEL=$QUAL_RUN_ID" --iidfile "$iid" -t "$tag" "$@"; then
    rm -f "$iid"; qual_create_unconfirmed image "$tag"; return 1
  fi
  id=$(cat "$iid" 2>/dev/null); rm -f "$iid"
  [[ "$id" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "unresolved: the build of $tag reported no image id" >&2; return 1; }
  qual_record_id OWNED_IMAGES "? $tag" "$id $tag"
  qual_confirm_owned image "$tag" || return 1
}

qual_create_container() { # name [docker create options...] image [command...]
  local name=$1 id; shift
  qual_record_pending container "$name" || return 1
  if ! id=$(qual_docker create --name "$name" --label "$QUAL_LABEL=$QUAL_RUN_ID" "$@") || [[ ! "$id" =~ ^[0-9a-f]{64}$ ]]; then
    qual_create_unconfirmed container "$name"; return 1
  fi
  qual_record_id OWNED_CONTAINERS "$name $name" "$id $name"
  qual_confirm_owned container "$id" || return 1
  QUAL_LAST_CONTAINER=$id
}

# Creates, runs attached and removes a short-lived container. Returns the
# container's own exit status; a removal failure after a successful run
# returns 1, and never replaces a nonzero workload status.
qual_run_container() { # name [docker create options...] image [command...]
  local name=$1 status=0
  qual_create_container "$@" || return 1
  docker start -a "$QUAL_LAST_CONTAINER" || status=$?
  if ! qual_remove_container "$name"; then
    echo "cleanup: container $name (workload exit status $status) could not be removed after its run" >&2
    [ "$status" -ne 0 ] || status=1
  fi
  return "$status"
}

qual_owned_container_id() { # name
  local entry
  for entry in "${OWNED_CONTAINERS[@]}"; do [ "${entry#* }" = "$1" ] && { echo "${entry%% *}"; return 0; }; done
  return 1
}
qual_forget() { # array-name entry
  local -n list=$1
  local kept=() e
  for e in "${list[@]}"; do [ "$e" = "$2" ] || kept+=("$e"); done
  list=("${kept[@]}")
}

# Removes one recorded container, network or volume. Succeeds only once
# Docker confirms it absent; otherwise explains why and fails.
qual_remove_entry() { # type ref display
  local s=0
  qual_presence "$1" "$2" >/dev/null || s=$?
  [ "$s" -ne 1 ] || return 0
  if [ "$s" -ne 0 ]; then echo "cleanup: could not establish whether $1 $3 still exists" >&2; return 1; fi
  qual_confirm_owned "$1" "$2" || return 1
  if [ "$1" = container ]; then qual_docker rm -f "$2"; else qual_docker "$1" rm "$2"; fi >/dev/null 2>&1 || true
  s=0; qual_presence "$1" "$2" >/dev/null || s=$?
  [ "$s" -ne 1 ] || return 0
  if [ "$s" -eq 0 ]; then echo "cleanup: $1 $3 could not be removed" >&2; else echo "cleanup: could not confirm that $1 $3 was removed" >&2; fi
  return 1
}

# Removing by tag only untags when another tag still uses the image, so
# nothing outside this invocation is deleted. A tag that now names a
# different image than the recorded one, or whose label cannot be confirmed,
# is left alone. A pending entry (id "?") has no recorded image to compare, so
# only the run-specific label decides.
qual_remove_image() { # id tag
  local current s=0
  current=$(qual_presence image "$2") || s=$?
  [ "$s" -ne 1 ] || return 0
  if [ "$s" -ne 0 ]; then echo "cleanup: could not establish whether image tag $2 still exists" >&2; return 1; fi
  if [ "$1" != '?' ] && [ "$current" != "$1" ]; then echo "cleanup: image tag $2 now names $current, not the recorded image $1; it is left untouched" >&2; return 1; fi
  qual_confirm_owned image "$2" || return 1
  qual_docker image rm "$2" >/dev/null 2>&1 || true
  s=0; qual_presence image "$2" >/dev/null || s=$?
  [ "$s" -ne 1 ] || return 0
  if [ "$s" -eq 0 ]; then echo "cleanup: image tag $2 could not be removed" >&2; else echo "cleanup: could not confirm that image tag $2 was removed" >&2; fi
  return 1
}

qual_remove_container() { # name
  local id
  id=$(qual_owned_container_id "$1") || return 0
  qual_remove_entry container "$id" "$1 ($id)" || return 1
  qual_forget OWNED_CONTAINERS "$id $1"
}

qual_cleanup() {
  local entry i ok=0
  for ((i = ${#OWNED_CONTAINERS[@]} - 1; i >= 0; i--)); do
    entry=${OWNED_CONTAINERS[i]}
    qual_remove_container "${entry#* }" || ok=1
  done
  for entry in "${OWNED_VOLUMES[@]}"; do
    if qual_remove_entry volume "$entry" "$entry"; then qual_forget OWNED_VOLUMES "$entry"; else ok=1; fi
  done
  for entry in "${OWNED_NETWORKS[@]}"; do
    if qual_remove_entry network "${entry%% *}" "${entry#* } (${entry%% *})"; then qual_forget OWNED_NETWORKS "$entry"; else ok=1; fi
  done
  for entry in "${OWNED_IMAGES[@]}"; do
    if qual_remove_image "${entry%% *}" "${entry#* }"; then qual_forget OWNED_IMAGES "$entry"; else ok=1; fi
  done
  return "$ok"
}

qual_report_remaining() {
  local entry n=$(( ${#OWNED_CONTAINERS[@]} + ${#OWNED_VOLUMES[@]} + ${#OWNED_NETWORKS[@]} + ${#OWNED_IMAGES[@]} ))
  echo "teardown: $n resource(s) created by this invocation remain or could not be confirmed removed"
  for entry in "${OWNED_CONTAINERS[@]}"; do echo "  container ${entry#* } (${entry%% *}): docker rm -f ${entry%% *}"; done
  for entry in "${OWNED_VOLUMES[@]}"; do echo "  volume $entry: docker volume rm $entry"; done
  for entry in "${OWNED_NETWORKS[@]}"; do echo "  network ${entry#* } (${entry%% *}): docker network rm ${entry%% *}"; done
  for entry in "${OWNED_IMAGES[@]}"; do echo "  image ${entry#* } (${entry%% *}): docker image rm ${entry#* }"; done
  [ "$n" -eq 0 ]
}

# Installs the exit handling shared by the procedures: INT and TERM end the
# run with their conventional status, and on every exit the optional
# QUAL_BEFORE_CLEANUP command runs first (the SMB procedure restores its
# server and settles its probe there). If it fails, nothing is removed,
# because removing a container may wait on storage that only that
# precondition makes available; every recorded resource is then reported as
# remaining, for manual resolution. The result line is
# printed only here, after teardown, so a failure at any point, or a teardown
# that cannot be confirmed, can never be followed by PASS. A signal trap runs
# inside the redirections of the command it interrupted (often >/dev/null or
# a log file), so the handler writes to the procedure's own output, saved here.
qual_install_exit() { # result-label
  QUAL_RESULT_LABEL=$1
  exec {QUAL_OUT_FD}>&1 {QUAL_ERR_FD}>&2
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap qual_on_exit EXIT
}
qual_on_exit() {
  local status=$?
  trap - EXIT INT TERM
  exec 1>&"$QUAL_OUT_FD" 2>&"$QUAL_ERR_FD"
  set +e
  if [ -n "${QUAL_BEFORE_CLEANUP:-}" ] && ! "$QUAL_BEFORE_CLEANUP"; then
    [ "$status" -ne 0 ] || status=1
    echo "cleanup withheld: $QUAL_BEFORE_CLEANUP could not establish that removal is safe" >&2
  else
    qual_cleanup || qual_cleanup
  fi
  qual_report_remaining || { [ "$status" -ne 0 ] || status=1; }
  echo "$QUAL_RESULT_LABEL: $([ "$status" -eq 0 ] && echo PASS || echo FAIL)"
  exit "$status"
}

# Source identity of the native workspace, computed exactly as the Docker
# native-build stage records it.
qual_native_source_sha() {
  (set -o pipefail; cd native && find . \( -path ./target -o -path ./bin \) -prune -o -type f \( -name '*.rs' -o -name '*.sql' -o -name Cargo.toml -o -name Cargo.lock -o -name rust-toolchain.toml \) -print \
    | LC_ALL=C sort | while read -r f; do printf '%s  %s\n' "$(tr -d '\r' < "$f" | sha256sum | cut -d' ' -f1)" "$f"; done | sha256sum | cut -d' ' -f1)
}

# Confirms that <dir>/creatorcrate-native-worker and its build record match
# the working tree's native source and Cargo.lock.
qual_verify_artifact() { # dir
  local dir=$1 record=$1/creatorcrate-native-worker.build-record source exe lock
  [ -f "$dir/creatorcrate-native-worker" ] && [ -f "$record" ] || { echo "no worker and build record in $dir" >&2; return 1; }
  source=$(qual_native_source_sha) || return 1
  exe=$(sha256sum "$dir/creatorcrate-native-worker" | cut -d' ' -f1)
  lock=$(sha256sum native/Cargo.lock | cut -d' ' -f1)
  grep -qx "native-source-sha256: $source" "$record" || { echo "artifact source differs from the working tree ($source)" >&2; return 1; }
  grep -qx "cargo-lock-sha256: $lock" "$record" || { echo "artifact Cargo.lock differs from the working tree" >&2; return 1; }
  grep -qx "executable-sha256: $exe" "$record" || { echo "artifact executable differs from its build record" >&2; return 1; }
  echo "worker artifact $dir: native source $source, executable $exe"
}

# Digest of each qualification JavaScript source, as "<sha256> <name>"
# lines, for comparing the host working tree with what a container runs.
qual_js_digests() { # dir
  (cd "$1" && for f in *.js; do printf '%s %s\n' "$(sha256sum "$f" | cut -d' ' -f1)" "$f"; done)
}
