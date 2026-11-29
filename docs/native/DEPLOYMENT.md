# Native worker deployment

CreatorCrate bundles one native executable, `creatorcrate-native-worker`, built from the Rust workspace in [`native/`](../../native). It is currently dormant: nothing in the application starts or calls it; only the explicit [qualification commands](#qualifying-the-worker) do. Supported targets and qualification evidence are recorded in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md); the deployment direction is in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md).

## Supported targets

AMD64 (x86-64) is the only supported CPU architecture. That is a CPU architecture scope, not an operating system restriction:

- **Docker** is the primary deployment method on any host operating system that can run the supported `linux/amd64` container. The container runs Linux; the host does not need to.
- **Direct installation** is a supported secondary method and keeps its existing operating system compatibility.
- **Qualified native executable:** only the Linux artifact below has been built and qualified. It serves the Docker container and direct installations on Linux. No native executable has yet been packaged or qualified for another direct-install operating system; see [Distribution](#distribution).

| Artifact | Docker platform | Rust target | Linkage |
| --- | --- | --- | --- |
| Linux AMD64 | `linux/amd64` | `x86_64-unknown-linux-musl` | static (static-PIE) |

Building for any other platform fails in the `native-build` stage with `unsupported platform`. The Linux artifact has no runtime dependencies, so it runs on any Linux distribution on AMD64.

## Docker

The ordinary image build compiles the worker in the `native-build` stage of the [Dockerfile](../../Dockerfile) and installs it in the runtime image. No Rust tooling, extra container or extra service is needed:

```bash
docker compose up -d --build
```

The runtime image contains:

| Path | Contents |
| --- | --- |
| `/app/native/bin/creatorcrate-native-worker` | Executable, owned by root, mode `0755` |
| `/app/native/bin/creatorcrate-native-worker.build-record` | Build record (below), owned by root, mode `0644` |

`/app` and every directory under it, including `/app/native` and `/app/native/bin`, are owned by root and not writable by the `creatorcrate` runtime user. The runtime user can run the worker but cannot modify, delete or replace it, either directly or by renaming a containing directory. The application writes only to the mounted `APP_DATA_ROOT` and `PROJECTS_ROOT` and the temporary directory.

The image build fails if the worker does not execute as the `creatorcrate` user. To inspect a built image:

```bash
docker compose exec creatorcrate native/bin/creatorcrate-native-worker --build-info
docker compose exec creatorcrate cat native/bin/creatorcrate-native-worker.build-record
```

### Qualifying the worker

An explicit qualification command starts the installed worker in its private protocol mode, validates the handshake, exchanges three qualification pings, closes its input and confirms the process exited. It is never run by the application, and it does not affect a running server:

```bash
docker compose exec creatorcrate node src/native/qualify-worker.js
```

From a direct installation, run `node src/native/qualify-worker.js` in the installation directory; it uses `native/bin/creatorcrate-native-worker` (`creatorcrate-native-worker.exe` on Windows, for which no executable has been delivered yet; see [Distribution](#distribution)). `--worker <path>` names another executable instead. The command prints each step, the worker's stderr diagnostics and the exit evidence, and ends with `RESULT: PASS` and exit status 0, or `RESULT: FAIL` and exit status 1 (for example a missing or non-executable worker, an incompatible handshake, a timeout or an unclean exit). Exit status 2 is a usage error.

### Filesystem qualification

A second explicit command checks the worker's filesystem capabilities (containment, ordinary file and directory operations, exclusive creation, separately exclusive creation over a dangling symbolic link, hard-link publication of a closed file, no-replace rename, a large-file copy, missing paths and permission denial) on a directory you name. It works only inside a new run directory it creates under that directory and removes afterwards. Run it as an unprivileged account, because as root the permission check cannot be established and the result is `FAIL`:

```bash
docker compose exec creatorcrate sh -c 'mkdir -p /tmp/qualification && native/bin/creatorcrate-native-worker --qualify-filesystem /tmp/qualification'
```

The directory must exist and should be disposable; when cleanup succeeds, the run leaves nothing else in it (see below for when it does not). The large-file check writes and copies 512 MiB by default (about 1 GiB at peak); `--large-file-bytes <n>` sets another size. Each check prints `PASS`, `FAIL` or `NOT ESTABLISHED` (the capability could not be shown on this filesystem or identity) with the operating system's result, then the cleanup outcome and `RESULT: PASS` or `RESULT: FAIL`. On a filesystem that refuses symbolic links outright (`EOPNOTSUPP`), the symlink containment and dangling-symlink checks report `NOT ESTABLISHED`; any other symbolic-link error is `FAIL`. Exit status:

| Status | Meaning |
| --- | --- |
| 0 | Every check passed, the report was written and the run directory was removed (`RESULT: PASS`). |
| 1 | Qualification or cleanup failure (`RESULT: FAIL`): a check failed or was not established, the root could not be opened, the run directory could not be created or removed, or the report could not be written. |
| 2 | Invalid usage; nothing is run. |

Once it has created its run directory, the command attempts to remove it whether the checks complete or the report fails, including when its standard output is closed. If the report can no longer be written, the cleanup outcome and `RESULT: FAIL` go to standard error instead. If the run directory cannot be removed, the command prints `cleanup: could not remove <path>` with the operating system's error and fails; remove that directory by hand. No cleanup is guaranteed if the process is killed (for example by `SIGKILL`), the host fails or the storage becomes unavailable. It is Linux-only, never run by the application, and its results describe only the filesystem it was run on; qualified results are recorded in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md).

#### On SMB storage

The same command qualifies an SMB share: give it a disposable directory on the share as mounted by the CIFS client the worker uses, and confirm the `filesystem:` line reports `smb2 (statfs f_type 0xfe534d42)`. A Docker-managed CIFS volume needs no privileged container or host SMB tooling; the Docker daemon performs the mount:

```bash
docker volume create --driver local --opt type=cifs --opt device=//<server>/<share> \
  --opt o=addr=<server>,username=<user>,password=<password>,vers=3.1.1,uid=1000,gid=1000 qualification-smb
docker run --rm -u 1000:1000 -v qualification-smb:/smb -v <volume-holding-the-worker>:/work <linux/amd64 image> \
  /work/creatorcrate-native-worker --qualify-filesystem /smb/<disposable-directory>
```

Use a disposable share and credentials; anyone who can inspect the volume can read its options.

Permission evidence differs between local and SMB storage. On local storage the permission check creates its own fixtures, removes access with `chmod` and confirms the operating system denies the unprivileged account. On SMB storage (`filesystem:` reported as `smb2` or `cifs`) it makes no `chmod` at all and reports `[NOT ESTABLISHED] permission denial: POSIX mode enforcement not exercised on SMB storage`: on a mount without POSIX extensions `chmod` only sets or clears the server's DOS read-only attribute, and the fixture could then be left in place unremovable. That line is not permission qualification. Establish SMB permission denial separately with a directory that the server, or the mount's `uid`/`dir_mode` options, already denies to the worker's account: running the command on it must fail with `run directory: cannot create …: PermissionDenied`, and creating, appending to or removing files there must be refused.

On the recorded reference environment (Samba 4.17, SMB 3.1.1, no POSIX extensions) the run ends `RESULT: FAIL` for known reasons: the share cannot create symbolic links (both symbolic-link checks `NOT ESTABLISHED`), a newly hard-linked name was briefly unreadable (`FAIL`), and permission denial is `NOT ESTABLISHED` as described above. The run directory is removed normally. See [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md#wp-14b-f1-smb-qualification-fixture-correction) before treating such a result as a regression. Worker builds before that correction ran the permission check's `chmod` on SMB and could leave a run directory that cleanup could not remove; to remove one, wait a few seconds, run `find <run-directory> -type d -exec chmod u+w {} +`, then remove it.

## Build record

Each build writes a record next to the executable:

```text
creatorcrate-native-worker 0.1.0          package version
target: x86_64-unknown-linux-musl         Rust target triple
profile: release                          Cargo build profile
rustc: rustc 1.99.1 (...)                 compiler
cargo: cargo 1.99.1 (...)
platform: linux/amd64                     Docker target platform
builder-image: rust:1.99.1-slim-bookworm  builder image reference
linkage: static                           checked by the build: no interpreter, no shared libraries
native-source-sha256: ...                 source identity (below)
cargo-lock-sha256: ...
executable-sha256: ...
```

`native-source-sha256` identifies the native source that was built, without needing a commit SHA. It is the SHA-256 of a sorted list of `<file sha256>  <path>` lines for every `*.rs`, `Cargo.toml`, `Cargo.lock` and `rust-toolchain.toml` under `native/`, excluding the generated `native/target/` and `native/bin/` directories (which the Docker build context also excludes), with carriage returns removed so Windows and Linux checkouts agree. Builds are not byte-identical, so `executable-sha256` identifies one particular build, not a source version.

## Direct installation

A direct (non-Docker) installation runs the worker from `native/bin/` of the CreatorCrate installation. The steps below apply to the Linux AMD64 artifact, that is, to direct installations on Linux. Two roles are involved:

- The **artifact builder** uses Docker and a CreatorCrate checkout to produce the executable and its build record.
- The **recipient** installs a received executable and build record. The recipient needs a Linux `x86_64` host and standard shell tools (`sha256sum`, `find`, `install`), but not Docker, Rust, Cargo or a compiler.

### Building and exporting an artifact

On any machine with Docker, in a checkout of the CreatorCrate release to be installed, export the Linux AMD64 artifact. This reuses the `native-build` stage and builds only the worker:

```bash
docker build --platform linux/amd64 --target native-artifact --output type=local,dest=native/bin .
```

The command writes `creatorcrate-native-worker` and `creatorcrate-native-worker.build-record` into `native/bin/`, which is ignored by Git and excluded from the Docker build context. Hand the recipient both files together; the record describes only the executable it was exported with.

### Verifying a received artifact

Run from the CreatorCrate installation, in Bash, with `artifact` set to the directory holding the two received files. The block defines `verify_worker`, which checks a directory holding an executable and its build record, and then runs it on the received files:

```bash
artifact=/path/to/received-files

verify_worker() (
  dir=$1
  exe="$dir/creatorcrate-native-worker"
  record="$dir/creatorcrate-native-worker.build-record"
  if [ ! -f "$exe" ] || [ ! -r "$exe" ] || [ ! -f "$record" ] || [ ! -r "$record" ] || [ ! -d native ]; then
    echo "verify_worker: executable or build record missing or unreadable in '$dir', or not run from the installation" >&2
    return 1
  fi
  status=0

  # The executable is the one the record describes.
  (cd "$dir" && echo "$(sed -n 's/^executable-sha256: //p' creatorcrate-native-worker.build-record)  creatorcrate-native-worker" | sha256sum -c -) || status=1

  # The record is for this host's architecture.
  if grep -qx "target: $(uname -m)-unknown-linux-musl" "$record"; then echo "target: OK"; else echo "target: MISMATCH"; status=1; fi

  # The record is for this installation's native source. A traversal, read or pipeline failure
  # fails the check, so a partial file list is never hashed and accepted.
  if ! source_sha=$(set -o pipefail; cd native && find . \( -path ./target -o -path ./bin \) -prune -o -type f \( -name '*.rs' -o -name Cargo.toml -o -name Cargo.lock -o -name rust-toolchain.toml \) -print \
    | LC_ALL=C sort \
    | while read -r f; do h=$(tr -d '\r' < "$f" | sha256sum | cut -d' ' -f1) || exit 1; printf '%s  %s\n' "$h" "$f"; done \
    | sha256sum | cut -d' ' -f1); then
    echo "source: UNREADABLE"; status=1
  elif grep -qx "native-source-sha256: $source_sha" "$record"; then echo "source: OK"; else echo "source: MISMATCH"; status=1; fi

  if [ "$status" -eq 0 ]; then echo "verified: $dir"; else echo "NOT VERIFIED: $dir" >&2; fi
  return "$status"
)

verify_worker "$artifact"
```

`verify_worker` returns status 0 only when the files are present and readable and all three checks print `OK`; otherwise it prints `NOT VERIFIED` and returns a nonzero status. The source check computes `native-source-sha256` (see [Build record](#build-record)) exactly as the Docker build does; if any native source directory or file cannot be read, it prints `source: UNREADABLE` and fails rather than hashing an incomplete file list. A digest failure means the executable is not the one the record describes; a source mismatch means the pair was built from a different CreatorCrate release.

### Installing

In the same shell, install both files only if `verify_worker` succeeds, and confirm the worker runs as the account that runs CreatorCrate. The block verifies again itself, so it never installs a pair that fails, even when run straight after a failed verification or without shell error handling enabled:

```bash
if verify_worker "$artifact"; then
  install -d native/bin &&
    install -m 0755 "$artifact/creatorcrate-native-worker" native/bin/ &&
    install -m 0644 "$artifact/creatorcrate-native-worker.build-record" native/bin/ &&
    native/bin/creatorcrate-native-worker --build-info
else
  echo "Not installed: verification failed." >&2
  false
fi
```

If `verify_worker` is not defined in the shell, the block fails with `command not found` and installs nothing; run the verification block first.

### Upgrading

After updating the installation to a new CreatorCrate release, verify the installed pair with the same `verify_worker` (defined by the verification block above, from the installation):

```bash
verify_worker native/bin
```

If it returns status 0 (`verified: native/bin`), the installed executable matches its record, its record matches this host and the release did not change the native source, so the installed pair may be kept. If any check fails, the installed pair is not verified and must not be kept: obtain the executable and build record built from the new release, set `artifact` to their directory, and run the [Installing](#installing) block, which verifies the replacement and replaces the previous pair only if it passes. If the replacement fails verification, the block stops without installing it; obtain a correct pair before running the worker.

### Distribution

CreatorCrate does not yet publish prebuilt worker artifacts, and no publication channel has been established. Until one exists, a recipient obtains the release-matched pair from an artifact builder. Publishing (for example, attaching the exported Linux AMD64 executable and build record to a tagged release) requires separate authorization.

Direct installations on operating systems other than Linux remain supported for CreatorCrate itself, and the worker's dormancy means they need no native executable today. A native executable for those operating systems has not yet been packaged or qualified; delivering one is an outstanding requirement before production activation of any native functionality on them. The Windows "Open locally" helper is unrelated and does not establish native Windows server qualification.
