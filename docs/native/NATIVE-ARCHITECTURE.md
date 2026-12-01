# CreatorCrate native architecture

**Authority:** Normative target for the initial native initiative. [ARCHITECTURE.md](../../ARCHITECTURE.md) continues to describe what the current release actually runs and links to this specification. A plan in this document does not imply a capability has shipped.

**Companion documents:** [NATIVE-MIGRATION-ROADMAP.md](NATIVE-MIGRATION-ROADMAP.md) (stage sequence and activation boundaries), [NATIVE-ARCHITECTURE-DECISIONS.md](NATIVE-ARCHITECTURE-DECISIONS.md) (decision log, `NAD-` identifiers) and [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md) (verified progress). The master supervisor maintains these four documents; no other independently maintained native architecture document exists.

**Status:** The architecture is approved. Approval is not qualification: storage, deployment and runtime capabilities named here become established only through the stage evidence recorded in the progress ledger. No native component is active in production.

## Purpose and evidence

CreatorCrate must perform ordinary authorized file operations reliably on local and supported SMB storage, with safe collision, interruption, and recovery behavior. The observed Archive incident included six failures on an after-copy staging-source check and one timestamp-only failure after successful public content verification, on a 509,519,333-byte archive. The exact six triggers and reported Watermark incidents remain unverified. The source confirms shared Archive/Watermark publication and separate equivalent proof-heavy paths across processing. Ordinary Move also has a check-then-rename overwrite race. Evidence: the production log `creatorcrate-logs-20261128T201857Z.txt` (line 67; retained outside the repository), [copy continuity](../../src/services/owned-file.js), [timestamp classification](../../src/services/owned-path-content.js), [asset move](../../src/services/asset-action-service.js).

The purpose of the migration is to eliminate this proof-heavy filesystem architecture. It must not be recreated in Rust (see [Simplicity and proportionate protection](#simplicity-and-proportionate-protection)).

## Ownership and integration

```mermaid
flowchart LR
    UI["Existing JS / HTML / CSS"] --> WEB["Node.js web delivery"]
    WEB <-->|"Authorized actions, status and bounded streams"| R["Bundled Rust worker"]
    R --> J["Job execution and resource grants"]
    J --> F["Complete Rust filesystem operations"]
    F --> M["Local or SMB media"]
    F --> Q["Physical recovery and cleanup"]
    Q --> DB["SQLite native effect state"]
    J <-->|"Bounded codec steps"| C["Existing JS / Sharp / WASM"]
    J <-->|"Registration request and receipt"| WEB
    WEB -->|"Retained business transactions"| DB
```

| Responsibility | Owner in the initial initiative | Lifetime |
|---|---|---|
| Browser interface, HTTP, sessions, authentication, templates, web request authorization and response delivery | Existing browser and Node.js | Permanent delivery responsibility |
| Processing admission, queue, resource and conflict grants, execution phases, progress, cancellation and terminal result | Rust for migrated jobs | Permanent native authority. Legacy body exception for unmigrated Convert/Prompt ends in Stage 6. |
| Containment, reads, writes, staging, workspaces, publication, copy, move, replacement, removal, directory operations, cleanup and filesystem error classification | Rust | Permanent native authority |
| Physical recovery, reconciliation, pending-path classification and durable native effect state | Rust | Permanent native authority |
| Existing codecs and format validation | Bounded existing native or JS codec components, supervised by Rust when used by migrated jobs | Temporary per codec. Retire on independently accepted native parity. |
| Existing domain rules and application row registration | Node.js during the initial initiative. Rust controls execution and requests a versioned registration transaction. | Temporary per domain. Move together with the transaction when separately approved. |
| Existing schedules, catalogue reconciliation and specialized caches | Existing components consume native filesystem observations/operations where equivalent | Temporary catalogue ownership or distinct specialized lifecycle, as applicable |
| SQLite | One logical database. Rust writes native effect/recovery state; Node writes its retained domain rows and registration receipt. | SQLite retained. Transaction ownership can move by domain. |

Ship the Rust worker with CreatorCrate. Use private versioned IPC and bounded data channels. The executable supervises native work and bounded codec steps. Its internal filesystem functions are callable directly by future native components. Equivalent direct operations such as Copy or a ranged read do not need synthetic jobs. No public native listener or second user-managed service.

## Deployment and supported targets

Docker is CreatorCrate's primary deployment method ([NAD-017](NATIVE-ARCHITECTURE-DECISIONS.md)). Supported native deployment is defined by the Linux container runtime and the supported CPU architecture, not by any individual user's host operating system, NAS, server configuration or storage arrangement. The existing documented direct installation ([README.md](../../README.md), Quick start) remains a supported secondary method with its existing operating system compatibility and receives a release-matched prebuilt worker artifact. The [Dockerfile](../../Dockerfile) and [compose.yaml](../../compose.yaml) are the current starting points.

These are separate dimensions ([NAD-027](NATIVE-ARCHITECTURE-DECISIONS.md)):

1. **CPU architecture:** AMD64 (x86-64) only, by user decision. Another CPU architecture requires explicit user authorization; no Docker, host or direct-install compatibility requirement implies one.
2. **Container runtime:** the supported image is a Linux `linux/amd64` container.
3. **Host operating system:** Docker deployment is independent of the host operating system, provided the host can run that container.
4. **Direct installation:** keeps its existing operating system compatibility. Neither the AMD64 scope nor the Linux container narrows it.
5. **Native artifact qualification:** established only by recorded evidence. Only the Linux AMD64 static musl executable has been qualified. A direct-install operating system without a qualified executable is an outstanding delivery requirement, not an unsupported operating system, and no production functionality may depend on that executable before it is delivered.

- Ordinary users do not need Rust, Cargo, compilers or native development tooling to install, upgrade or run CreatorCrate.
- The worker runs under the existing non-root service identity inside the existing runtime, with no additional user-managed service.
- Static musl packaging is approved for qualification as a means of simplifying Linux deployment ([NAD-026](NATIVE-ARCHITECTURE-DECISIONS.md)). Builds use stable supported Rust tooling, pinned dependencies and appropriate build records. Byte-identical reproducibility is not required without a concrete product requirement.
- SMB is ordinary supported project storage. The architecture must not depend on media relocation, customized kernels, customized SMB configuration, disabled caching or oplocks, NAS configuration changes or additional user-managed services.
- Actual qualification uses disposable representative reference environments: the supported Linux container runtime, a local filesystem control and representative SMB storage. A user's production storage is not a mandatory qualification environment. Qualification does not certify individual NAS manufacturers, SMB server implementations or host operating systems.
- The Windows "Open locally" desktop helper ([downloads/README.md](../../downloads/README.md)) does not establish native Windows server qualification.

Universal Docker or filesystem compatibility has not been established. Qualified native artifacts are recorded by Stage 1 evidence.

## Native execution and filesystem contract

The minimal job engine owns typed requests, IDs, bounded queue, per-project ordering, resource grants, progress and terminal outcomes. Pure queued work is transient. Capture durable effects before public mutations that matter on restart. During shutdown, stop grants, invalidate stale generations, drain or stop supervised codec work, and retain pending effects. An elapsed deadline or signal request does not establish what the filesystem did. [Child process lifecycle](https://nodejs.org/download/release/latest-v24.x/docs/api/child_process.html)

### Worker supervision

The supervisor provides practical startup and handshake, version compatibility checks, bounded communication, failure detection, shutdown, appropriate execution boundaries and actual termination verification where it matters. SMB calls are not assumed to return promptly; a blocked filesystem call must not stall the control channel or the web application. A timeout or termination request does not establish that a previously submitted filesystem mutation did not occur. Stage 1 records this limitation; durable handling of such effects belongs to Stage 4. Stage 1 does not introduce a complete job supervision or recovery framework.

### Filesystem operation contract

| Operation family | Required contract |
|---|---|
| **Inspect and read** | Bind an authorized root, resolve safe relative paths, open the intended type through native handles, and stream bounded bytes. Distinguish missing, denied, unsafe and unavailable. Node owns HTTP response formatting, not general path opening. |
| **Workspace and stage** | Rust allocates controlled unique workspace and retention slots on the intended filesystem. Rust writes, finishes, flushes where required, closes and validates staged output. A codec receives scoped inputs and a bounded output sink. |
| **Publish and Copy** | One native no-replace publisher for a closed validated stage. Native Copy opens, streams, checks a complete copy, publishes and settles. Source remains intact. No file grows under a public final name. |
| **Move and directory operations** | Native no-replace move and restore. Preserve same-volume requirements, authorized cross-volume copy behavior, ordered case/cycle hops, safe directory creation and protected-root/tree rules. |
| **Replace and remove** | Capture the authorized incumbent into controlled retention before destructive completion. Publish a candidate without overwriting an unexpected occupant. Commit business registration where applicable. Restore only into a free name and purge only with established authority. |
| **Private file replacement** | Native operation for equivalent controlled, overwrite-authorized paths. Preserve distinct durability and specialized library contracts, including SQLite-native backup. |
| **Recovery and cleanup** | Rust observes the affected paths, decides complete/resumable/restore-safe/conflicting/unknown, acts through the same native operations, and removes safely authorized residue. A completed operation with nonessential residue remains successful. |

The Rust operation contract cannot branch on Archive, Watermark or another calling feature. Format and business authorization belong outside the generic filesystem operation. No stable timestamp, inode or birthtime is a universal success requirement. Preserve containment, actual authorization, meaningful byte and format validation, no-overwrite behavior and original/foreign data protection. Matching bytes alone confer no authority to delete. Ordinary authorized cleanup completes automatically where safe. An uncertain case retains potentially valuable bytes with an actionable recovery result.

Publication, copying, movement and replacement have distinct contracts. Hard-link publication of a completed private staged file is approved for qualification ([NAD-020](NATIVE-ARCHITECTURE-DECISIONS.md)); hard-link-plus-unlink is not the universal file movement implementation and is not equivalent to an atomic move. On Linux, qualify applicable native no-replace capability, such as `renameat2(RENAME_NOREPLACE)`, where appropriate. Linux CIFS implements the flag without the overwrite fallback. A successful isolated rename test does not prove server-enforced atomic no-overwrite semantics. Plain rename preceded by a check is excluded. [Linux CIFS implementation](https://github.com/torvalds/linux/blob/v6.1/fs/cifs/inode.c#L2068)

Where storage lacks a preferred primitive, record the actual limitation and evaluate an established, proportionate alternative when implementing the affected operation. Never silently use an overwrite-capable fallback. There is no blanket product policy refusing ordinary file operations solely because a preferred primitive is unsupported ([NAD-022](NATIVE-ARCHITECTURE-DECISIONS.md)). If a concrete required operation cannot be safely supported on a representative storage topology, report that specific blocker at its implementation stage. Production primitive selection belongs to Stage 3. The precise production directory movement contract is deferred to the applicable filesystem and project migration stages; accidental replacement of a foreign directory is never authorized ([NAD-021](NATIVE-ARCHITECTURE-DECISIONS.md)).

Containment prefers established maintained functionality, such as `cap-std`, over bespoke path-walking infrastructure ([NAD-025](NATIVE-ARCHITECTURE-DECISIONS.md)). `openat2` is not universally required. Use the Rust standard library wherever sufficient, and `rustix` or an equivalent established library for a concrete missing native capability. No general-purpose custom security framework.

## Native source organization

Approved convention ([NAD-028](NATIVE-ARCHITECTURE-DECISIONS.md)). `native/` is the permanent native workspace; `native/creatorcrate-native/` is its primary crate and builds the existing `creatorcrate-native-worker` executable. One primary crate is the default; another crate needs concrete justification from reuse, isolation, compilation or maintainability.

Modules are grouped by responsibility as the implementation grows. The groups below illustrate responsibilities, not a required directory inventory, and no empty placeholder is created ahead of real code:

| Responsibility | Owns |
|---|---|
| Protocol | Transport, dispatch and typed request/reply contracts. |
| Jobs | Admission, scheduling, lifecycle, execution, project and codec grants, conflicts and settlement. |
| Filesystem | The one reusable implementation of contained access, workspaces, staging, publication, copy, move, rename, replacement, removal, directory operations, cleanup and filesystem error classification. |
| Codecs | Format-specific rendering and codec process supervision, including the narrow transitional JavaScript adapters. |
| Processing | Archive, Watermark and Conversion orchestration built from the shared operations. |
| Recovery | Physical recovery decisions, acting through the shared filesystem operations. |
| Persistence | Native-owned transactional persistence under [Persistence, recovery and upgrade](#persistence-recovery-and-upgrade). |
| Domain modules | Assets, projects, scanner and media responsibilities, using the shared operations instead of duplicating them. |

Dependencies run from callers to shared services: processing, recovery and domain modules use jobs, filesystem and codecs; filesystem and codecs depend on no caller and never branch on the calling feature. No circular dependency between groups, no catch-all module, no speculative interface and no arbitrary fragmentation. Entry points (`main.rs` and the protocol dispatch) stay small and compose the session.

Tests are inline Rust unit tests beside the code, integration tests where a boundary needs them, and qualification code that exercises the actual implementation (for example `src/native/qualify-worker.js` and the cross-process Node suites), never a parallel reimplementation.

`src/native/` is the thin Node/native integration (worker supervision, protocol codec, qualification entry point) and the transitional codec adapter boundary. It is not a second core and holds no job, filesystem or recovery authority.

**Current state.** Stage 02 delivered flat modules in the primary crate: `protocol.rs`, `jobs.rs`, `workspace.rs` and `staging.rs` (the shared contained-input and private-stage slice), `codec.rs`, `archive.rs`, `watermark.rs` and `fs_qualification.rs`, composed by `main.rs`. They are not moved during Stage 02. Stage 03 planning assesses this actual source and establishes the shared filesystem organization before dependent implementation; a behavior-preserving regrouping of existing modules requires its own approved scope and independent review.

## Simplicity and proportionate protection

Use Rust standard filesystem APIs, established maintained filesystem libraries, ordinary operating-system functionality, small shared functions and proportionate error handling ([NAD-018](NATIVE-ARCHITECTURE-DECISIONS.md)). Recovery exists only where an actual product risk requires it.

The native implementation must not introduce:

- A custom transactional filesystem platform or feature-specific filesystem implementations.
- Repeated metadata continuity validation, mandatory repeated hashing, timestamp settling loops or redundant post-publication verification.
- Speculative capability frameworks, including a runtime capability management framework.
- Extensive server-side protocol tracing or per-NAS certification requirements.
- Durable recovery infrastructure for ordinary pre-mutation failures.
- Project-wide blocking for unrelated cleanup residue.

Meaningful authorization, containment, collision protection and protection of user data are preserved. Successful operations do not become failures because of nonessential cleanup residue. Every additional safeguard must address an identifiable product risk; a theoretically possible edge case alone does not justify a new subsystem.

## Persistence, recovery and upgrade

Rust directly owns one durable operation record for physical effects, keyed by operation/job ID with item paths and expected effects where needed. Rust also owns physical resolution of an older record it has adopted. It records the relevant root binding, stage and retained slots, physical phase, and scoped fence. A pending job may use this same record. Do not add a second durable job queue or recovery ledger.

Recovery is proportionate ([NAD-023](NATIVE-ARCHITECTURE-DECISIONS.md)). Ordinary reads, private writes and failures before public mutation do not need durable recovery records. Consequential destructive operations, retained originals, interrupted registered outputs and other genuinely unsettled effects require appropriate recovery. Scanning alone does not replace Copy registration: existing metadata, relationships and registration semantics are preserved. Nonessential cleanup failures do not invalidate successful work, genuinely uncertain data is preserved, and ordinary authorized operations settle automatically without mandatory metadata or hash comparisons before each cleanup action. Routine hidden-file retention is not a replacement for routine false-positive failures ([NAD-024](NATIVE-ARCHITECTURE-DECISIONS.md)). The complete durable record schema, retention and cleanup behavior are Stage 4 responsibilities.

For temporary Node registration, Rust issues a revision-bound permit. The existing domain transaction writes its business rows and one unique receipt atomically. Rust reads that receipt after a lost reply and settles once. SQLite stays on appropriate local app storage. Use compatible actual linked SQLite builds, bounded busy handling, short transactions, and a single startup migration runner. Do not hold a transaction during SMB I/O, a codec step, or an IPC wait. Backup and Restore keep their existing database contracts. Restore requires confirmed native quiescence and connection closure. An old snapshot's effects must be reconciled against current media before replay. [SQLite WAL and known fixed-version considerations](https://sqlite.org/wal.html), [SQLite backup](https://sqlite.org/backup.html), [CreatorCrate Restore](../../src/services/backup-service.js)

The first shipped native filesystem release must classify legacy holds, evidence and reports. Safely settled rollback and obsolete diagnostics leave active recovery. A resolved notice can be acknowledged without touching files. Preserve unresolved originals, backups and ambiguous output. Confirm the share is available before classifying an absent file. Register proven outputs once. Keep scope-specific restrictions, provide safe restore, keep or authorized disposal actions, and make repeat reconciliation idempotent. Legacy readers interpret old records without restoring their writer protocols.

## Performance, scope and compliance

Target one stage write, the validation required by the format, and a namespace move for a new archive. Use bounded stream reads/writes for Copy and move bytes by reference or native streaming where appropriate. Do not route full media buffers through the web process. Measure logical I/O, SMB traffic where observable, memory, codec transfer cost, retained space and web responsiveness on the representative archive and combined Watermark batches.

Archive and all Watermark modes ship together first. Later stages migrate remaining processing, asset actions, project trees, scanner/reader interfaces and equivalent managed operations. Preserve user data, names, formats, IDs, access rules and relationships. Delete old publication, copy, recovery and queue writers by their retirement gates. Future full native indexing, archives, decoders, media engines, maintenance and selected business transactions require separate approval.

No frontend rewrite, general DB rewrite, additional user-managed service, permanent codec wrapper around entire Node processing bodies, generic feature-flag system or unsafe filesystem fallback. Reviewers inspect actual call and persistence ownership before acceptance. A material deviation requires an evidence-backed decision through the master supervisor and user, recorded before implementation continues.
