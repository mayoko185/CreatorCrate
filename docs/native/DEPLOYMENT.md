# Native worker deployment

CreatorCrate bundles one native executable, `creatorcrate-native-worker`, built from the Rust workspace in [`native/`](../../native). It is currently dormant in ordinary production: ordinary production startup neither starts nor calls it. Only the explicit [qualification commands](#qualifying-the-worker) and the isolated acceptance composition ([Dormant durable state and recovery](#dormant-durable-state-and-recovery)), on disposable data, run it. Supported targets and qualification evidence are recorded in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md); the deployment direction is in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md).

## Supported targets

AMD64 (x86-64) is the only supported CPU architecture. That is a CPU architecture scope, not an operating system restriction:

- **Docker** is the primary deployment method on any host that can run the supported Linux AMD64 (`linux/amd64`) container. The container runs Linux; the host does not need to. Windows and macOS hosts deploy native CreatorCrate through Docker.
- **Direct installation** is a supported secondary method. Direct native deployment is supported on Linux AMD64 with the matching prebuilt worker artifact. A direct non-Linux native server artifact is not part of the approved deployment direction; see [Distribution](#distribution).
- **Qualified native executable:** only the Linux artifact below has been built and qualified. It serves the Docker container and direct installations on Linux.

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

### Job and codec qualification

The same entry point qualifies the worker's native job engine, private staging and supervised codec execution on a disposable directory you name. Each mode creates one fresh run directory inside it (an input root with generated fixtures and an empty workspace root), starts the worker's private job-qualification composition authorized for those two directories only, runs the workload while timing control requests against a 500 ms reference, reports progress, memory, codec process reaping and leftover workspaces, and removes the run directory:

```bash
docker compose exec creatorcrate sh -c 'mkdir -p /tmp/qualification && node src/native/qualify-worker.js --archive /tmp/qualification --bytes 134217728 --entries 16'
docker compose exec creatorcrate sh -c 'mkdir -p /tmp/qualification && node src/native/qualify-worker.js --watermark /tmp/qualification --images 6'
```

- `--staging <dir> [--bytes <n>]` stages one generated file (512 MiB by default) through a private workspace.
- `--archive <dir> [--bytes <n>] [--entries <n>]` encodes and validates one ZIP/CBZ archive (512 MiB in 64 entries by default) through the codec, and also exercises capacity rejection, queued and codec-waiting cancellation, running cancellation and admission closure.
- `--watermark <dir> [--images <n>] [--megapixels <n>]` renders a mixed Watermark batch (24 renditions by default; `--megapixels` renders one large JPEG repeatedly) and compares every rendition with the existing renderer by decoded pixels.

Each mode ends with `RESULT: PASS` and exit status 0, or `RESULT: FAIL` and exit status 1; 2 is a usage error. They are Linux-only, run as the unprivileged runtime user, need the codec dependencies the application already ships (`yazl`, `yauzl`, `7z-wasm`, `sharp`), and need free space for roughly twice the payload. The fixed limits they use (two execution slots, sixteen waiting jobs, one codec slot, image byte, pixel and dimension bounds, codec deadline) are qualification settings, not production limits. Nothing in the application runs these commands, and they never touch projects, the database or any path outside the named directory. A run killed before it finishes can leave its run directory, including private workspace residue; remove it by hand.

#### Representative SMB qualification

SMB is ordinary supported storage, so qualification uses ordinary SMB behavior: a disposable SMB server (for example a Samba container) and a Docker-managed CIFS volume mounted by the Docker daemon with default caching and oplock behavior. No production share, host SMB tooling, privileged container or special mount option is needed. Run the job and codec modes above with the disposable directory on the share, and confirm `stat -f -c %T <dir>` reports `smb2`. Blocked storage is qualified by pausing the disposable server container (`docker pause`) while a native job opens an input that only the server can answer: the job's execution thread must stay blocked in the kernel while the same worker keeps answering control requests, a stop request must be accepted but take effect only once the server is resumed (`docker unpause`), and the worker must then settle, clean up and exit normally. Never pause a server other people depend on. Recorded results are in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md).

#### Reproducible qualification procedures

[`tests/native-qualification/`](../../tests/native-qualification) holds the canonical drivers for the representative SMB qualification above and for a disposable production smoke with the worker unavailable. They are development procedures, not part of a deployment: they need a source checkout, Docker able to run `linux/amd64` containers, and Bash (Git Bash on Windows). They exist to requalify when the native source, the procedures or the supported topology changes; accepted results recorded in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md) do not need to be repeated with them. From the repository root:

```bash
bash tests/native-qualification/smb-qualify.sh
bash tests/native-qualification/prod-smoke.sh
```

- `smb-qualify.sh` builds a disposable Samba 4.17 server (SMB 3.1.1 only, one share, a disposable user with a random password) on a private network with no published ports, mounts its share as a Docker-managed CIFS volume, and runs, as uid 1000 with no network, the `--archive` and `--watermark` modes above with their directories on the share (sampling the server to confirm workspaces were written there), then `smb-blocked-probe.mjs`, which pauses the server under a native job and checks blocked-kernel evidence, same-worker control below the 500 ms reference, capacity, queued and running cancellation, settlement after resume, shutdown while blocked and forced exit. An unrelated sentinel file on the share must be present and unchanged afterwards, and the share must hold no CreatorCrate residue. The worker is built fresh from the working tree through the `native-artifact` target unless `ARTIFACT_DIR` names a directory holding an existing `creatorcrate-native-worker` and its build record; either way it must match the working tree's native source and `Cargo.lock`. `QUAL_PROBE_TIMEOUT_S` (default 900) bounds the blocked probe.
- `prod-smoke.sh` builds the ordinary `runtime` image from the working tree, checks that its worker build record and `src/native` JavaScript match the working tree, runs the explicit qualification commands above in one disposable container, and then runs the ordinary server with tmpfs data and `/app/native/bin` hidden. The smoke driver runs only after the server has answered `/health` successfully; if it never does, the smoke fails without running the driver. The driver checks health, project creation, Archive and Watermark Preview, Apply and job polling, the published archive, and each expected Watermark output (the project's own real `final/` directory, absent outputs before the Apply, exactly the reported paths afterwards, nonempty regular files that are not symbolic links, every pixel decoded as PNG). Afterwards one host-side `docker top` listing of the server container is taken; it counts only if it succeeded and shows `node src/server.js`, and it must then show no native worker process. A failed, timed-out or incomplete listing fails the smoke, because it cannot establish that no worker is running, and a successful listing establishes only what was running when it was taken: it is not continuous process monitoring. Finally the server is stopped with SIGTERM and must exit with status 0.

Each invocation names its containers, image tags, network, volume and output directory from a fresh run id, labels each resource `cc.qualification.run=<run id>`, refuses any name that already exists, and on every exit, including failure and interruption, removes only the resources it created. Output always goes to a new `test-results/native-qualification/<kind>-<run id>/` directory, which is never reused; the run refuses to start if any part of that parent is a symbolic link or junction, resolves outside the checkout, or is not ignored by Git (there is no output-location override). Because Docker reports a missing object and an unreachable daemon alike, a resource counts as absent only when a complete listing from Docker omits it: a failed, timed-out or malformed answer is treated as unknown, which refuses creation and keeps the resource listed as unresolved. Each resource is recorded under its intended name before it is created, so an interruption at any point leaves it listed; being listed never authorizes removal, which still requires the run's label. Every Docker call is bounded (`QUAL_DOCKER_TIMEOUT_S`, default 120) except image builds and attached workload runs, which include the production smoke's driver; a failed or timed-out server stop fails the production smoke. On every exit path (completion, deadline, failure or interruption) the SMB procedure confirms its own server running and unpaused, and, once the blocked probe has been started, confirms the probe ended (terminating it first if needed) before it removes anything; a worker's exit counts as settled only from a successful `docker wait` answering an exit status from 0 to 255. If restoration, settlement or ownership cannot be confirmed, the run removes nothing it cannot prove safe to remove, fails, and lists the identified disposable resources it leaves for manual resolution: there is no automatic recovery from every Docker failure. A container workload's own nonzero exit status is kept even when its removal also fails. They never touch an existing CreatorCrate container, image, volume or share. They end with `SMB QUALIFICATION RESULT: PASS` or `PRODUCTION SMOKE: PASS` and exit status 0 only when every check passed and every resource they created was confirmed removed; otherwise they print `FAIL`, list every resource that remains or could not be confirmed removed with the command to remove it, and exit non-zero. Docker's shared build cache is reused and not pruned.

An interruption (INT or TERM) keeps its conventional exit status (130 or 143) and never authorizes a removal the exit handling could not confirm safe. Known limitation: a signal that arrives while the exit handling itself is running (observed while it was settling the SMB probe with its bounded `docker wait`) ends the run with status 143 before cleanup, so nothing more is removed, but the list of remaining resources is not printed either. After any interrupted run that printed no teardown report, list what it may have left by the qualification label, and remove only resources carrying that run's id:

```bash
docker container ls -a --filter label=cc.qualification.run
docker network ls --filter label=cc.qualification.run
docker volume ls --filter label=cc.qualification.run
docker image ls --filter label=cc.qualification.run
```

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

### Dormant shared filesystem operations

The worker also contains the shared filesystem operations (reads, publication, Copy, movement, retention, replacement and removal) described in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md#shared-filesystem-implementation). Ordinary production does not call them and no operator command exposes them (the former Stage 05 native Archive and Watermark execution, committed with the RC-01 checkpoint, uses them only under the isolated acceptance composition); they add no deployment step, storage requirement or mount option, and ordinary SMB project storage is unchanged. They are verified by the crate's Rust tests on disposable local and representative SMB storage during development, with results recorded in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md#stage-3-complete-native-filesystem-operations). The worker flags `--qualify-range-read` and `--qualify-decoder-input` are qualification-only adapters used by `tests/native-read-feasibility-process.test.js`; they are not operator interfaces and are omitted from the usage text.

### Dormant durable state and recovery

The worker also contains the dormant native effect store and recovery described in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md#durable-effects-and-recovery-implementation). It links SQLite 3.54.1, bundled by `rusqlite` and compiled into the static executable, so the `native-build` stage installs `musl-tools` (build stage only; the runtime image receives no C toolchain). The candidate schema in `native/creatorcrate-native/schema/` is part of the native source digest (`*.sql`, below) and is not an application migration. A database holding exactly the earlier candidate schema, without `native_registration_identities`, is upgraded by the worker's own writer when it opens the database for its generation, in one transaction; read-only connections never change it. Ordinary production startup does not open the database through the worker or run native recovery (only the isolated acceptance composition below does, on disposable data), so this adds no deployment step, storage requirement or mount option, and the existing database location, Backup and Restore are unchanged.

**Database lifecycle authority.** Node.js currently opens and migrates the application database at startup and performs Backup and Restore; that is the supported deployment contract, and no procedure here changes it. The approved target transfers database startup, schema upgrades, database-facing Backup and Restore and connection retirement to one native authority (DBF-D3, package L4 in the [roadmap](NATIVE-MIGRATION-ROADMAP.md#database-and-persistence-foundation-dbf)), preserving the existing migration history, database format, backup format and existing-install semantics. It is not implemented. Once activated, which needs separate production authorization, database-dependent requests fail closed when that authority is unavailable, with no fallback to retired Node.js writers; automatic restart policy is still to be decided before production activation.

Two development procedures in [`tests/native-qualification/`](../../tests/native-qualification) exercise it, with the same resource ownership, labelling, output and teardown rules as the procedures above:

```bash
bash tests/native-qualification/sqlite-qualify.sh [registration | recovery]
bash tests/native-qualification/recovery-acceptance.sh start
bash tests/native-qualification/recovery-acceptance.sh share <run id>
bash tests/native-qualification/recovery-acceptance.sh stop <run id>
```

- `sqlite-qualify.sh` builds the ordinary `runtime` image, checks its worker against the working tree, and in a disposable container runs Node.js and native worker processes against one database: concurrency, bounded busy handling, online Backup, confirmed closure and Restore generation transition; with `registration`, registration rounds and receipts; with `recovery`, cross-process recovery of an adopted legacy record with the real scanner.
- `recovery-acceptance.sh start` runs the application with the isolated acceptance composition on a fresh fixture (where project category deletion is also native, RC-02-WP3-C1B as corrected by C2B and accepted with L2, and, with the DBF-L3-WP3 candidate as corrected by DBF-L3-WP3-C1, every other existing-project category mutation — directory creation, enablement, catalogue changes, the project browser preference and keyed disabled creation — is delivered to the native worker; client wording such as the Recovery Details `compensation_due` text reaches an image only through a current offline frontend build of its bundle, never by mounting source into an older image), published on `127.0.0.1` only (`ACCEPTANCE_PORT`, default 39460), for manual acceptance. It never uses production data. All of its `/data` (database, projects, native workspace, temporary files) is ext4 in a disposable 512 MiB image, `storage/data.ext4`, in the run's Git-ignored output directory under `test-results/native-qualification/`, so the data stays in the checkout. A Docker Desktop bind mount of the checkout cannot be used directly because it refuses `RENAME_NOREPLACE`. Only to attach and mount that image does the application container start privileged as root; the application itself runs as the runtime user without capabilities. As with `smb-qualify.sh`, `ARTIFACT_DIR` may name a directory holding an existing `creatorcrate-native-worker` and its build record, which must match the working tree's native source and `Cargo.lock`; the image then takes that worker in place of its `native-build` stage, and its build steps get an unreachable proxy, so a step not already cached fails instead of downloading.
- Live Explorer access: `start` also starts a Samba sidecar from `images/samba.Dockerfile`, and `share <run id>` attaches one to an environment that is already running without recreating its fixture. The sidecar mounts the same loop device the application attached (one block device, so the same live ext4 filesystem, never a second loop device over the image), keeps only a bind mount of `projects/` (no database, application data or temporary files), and needs `--cap-add SYS_ADMIN` and that one `--device`, not `--privileged`. It serves SMB 3.1.1 only, with mandatory signing, no guest access and one account, `ccshare`. Its random password is kept in `share-password.txt` in the run's output directory and is never printed. File access is forced to the runtime uid/gid 999:999 with ordinary 0644/0755 modes, so files created through the share belong to the application. Reserved `.creatorcrate-*` entries (native and recovery workspaces, ownership markers, staging) are vetoed: hidden and inaccessible. Oplocks and leases are off and symbolic links are not followed. The share is published on `127.0.0.1` only (`ACCEPTANCE_SMB_PORT`, default 39461; Windows already uses 445). Map it manually and nonpersistently from a non-elevated PowerShell, so Explorer sees the drive, after checking with `net use` that the letter is free. The runner prints the same commands:

  ```powershell
  net use X: \\127.0.0.1\projects /TCPPORT:39461 /user:ccshare (Get-Content '<output directory>\share-password.txt') /persistent:no
  net use X: /delete
  ```

  Files changed by the application appear in Explorer on refresh. The Windows client may briefly cache directory listings.
- `stop` stops the sidecar first and confirms from its log that its mount was released. While the sidecar is mounted, the application's own release cannot detach the loop device. It then stops the application, confirms from its log that the storage was unmounted and the loop device detached, and only then removes `storage/data.ext4`. Finally it saves both logs (`server.log`, `share.log`) and removes exactly the recorded resources, each after confirming its run label. If any release cannot be confirmed, the image and every resource are left in place and reported. Unmap the drive before `stop`.

Recorded results are in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md#stage-4-verification-evidence).

### Coordinated retirement and termination

**Approved target, implemented for the dormant compositions (DBF-P1-WP3B, partial; PASS WITH ASSIGNED RECEIVERS); not deployment-qualified** (AP-10, AR-04, RET-01 and RS-01 in [NATIVE-ARCHITECTURE-DECISIONS.md](NATIVE-ARCHITECTURE-DECISIONS.md); [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md#permanent-execution-resources-and-retirement)). Rust, Node.js and the deployment termination boundary (the Docker or service stop) share one bounded monotonic end-to-end retirement policy: no poll, retry, lost reply, signal or later shutdown phase renews the outer deadline. Retirement stops admission and new physical issue, drains safe outcome recording, receipt settlement and ownership handoffs while authority remains valid, reports incomplete drain and affected identities while communication remains available, and then escalates termination. Controlled forced termination is approved and may lose a known unrecorded memory-only result; recovery proceeds from durable records and validated workspace evidence. Signal delivery is not confirmed exit: unconfirmed exit is reported and replacement stays fenced, and database replacement requires confirmed retirement of every applicable old handle, including remaining Node.js and maintenance holders. Automatic worker restart is not decided.

**Current behavior.** Ordinary production startup does not start the worker, and the application's own shutdown handler does not compose it. Where the worker runs (qualification and isolated acceptance), a connected shutdown (`shutdown({ budgetMs })` of the native processing client or delivery channel) measures one budget from its start, 9 s by default: the worker receives it, less the supervisor's `SIGTERM` and `SIGKILL` steps (2 s each by default) and a 500 ms exit margin, as its own deadline; it keeps recording outcomes it already knows until shortly before that deadline, then exits, with status 3 if its retirement did not complete. The supervisor then closes the worker's input and waits for exit until that budget less its two escalation steps, escalates within the same budget, and reports `termination_unconfirmed` if no exit is observed. The shutdown resolves by its deadline with what it established: a confirmed exit and its status, or an unconfirmed exit, and the deliveries still outstanding; until an exit is confirmed no other worker session of the same database starts. A worker session that fails or loses its connection still terminates through the separately timed phases (graceful exit, `SIGTERM`, `SIGKILL`; 2 s each by default). [`compose.yaml`](../../compose.yaml) sets no `stop_grace_period`, so Docker's default stop timeout (10 s) applies, and the container command is `node src/server.js`. The 9 s default was chosen to fit within that default but has not been qualified against it. These are provisional values, not approved deadlines, and this document changes no deployment configuration.

**Verification timing.** RET-01 (approved): maximize practical safe settlement opportunity within one bounded retirement deadline, with escalation and exit-confirmation reserves justified by measurement rather than inherited; the current 9 s budget, 2 s signal steps and 500 ms margin are provisional, and the application server's own shutdown composition, cross-process deadline correction, measured escalation allocation and the outer Docker stop allowance must be qualified before cumulative step G acceptance, not only before production activation. RS-01 measurement-backed resource evidence in supported Docker resource envelopes is required before acceptance of each package that receives the applicable resources (L1 Packages 1 to 3 and later packages that consume them; [roadmap](NATIVE-MIGRATION-ROADMAP.md#l1-implementation-sequence-dbf-ad01)), not deferred to activation. Production deployment qualification is additional to that evidence: measure the drain and escalation intervals and qualify the complete policy against the outer Docker or service termination allowance, as part of the Linux AMD64 and Docker qualification that precedes the separately authorized production activation. No numerical deadline, deployment minimum, reduced supported operation size or operator-facing resource policy is approved here; each needs separate user approval.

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

`native-source-sha256` identifies the native source that was built, without needing a commit SHA. It is the SHA-256 of a sorted list of `<file sha256>  <path>` lines for every `*.rs`, `*.sql`, `Cargo.toml`, `Cargo.lock` and `rust-toolchain.toml` under `native/`, excluding the generated `native/target/` and `native/bin/` directories (which the Docker build context also excludes), with carriage returns removed so Windows and Linux checkouts agree. Builds are not byte-identical, so `executable-sha256` identifies one particular build, not a source version.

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
  if ! source_sha=$(set -o pipefail; cd native && find . \( -path ./target -o -path ./bin \) -prune -o -type f \( -name '*.rs' -o -name '*.sql' -o -name Cargo.toml -o -name Cargo.lock -o -name rust-toolchain.toml \) -print \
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

While the worker is dormant, an existing direct installation on an operating system other than Linux does not use it and needs no native executable. The approved native deployment direction does not include a direct non-Linux native server artifact: native CreatorCrate on Windows and macOS hosts is deployed through Docker. Production static musl qualification and matching release artifact delivery remain acceptance requirements of production qualification and activation (priority H of the foundation-first roadmap; formerly RC-06). The Windows "Open locally" helper is a separate desktop helper with its own scope; it does not establish native Windows server qualification.
