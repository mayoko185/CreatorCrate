# CreatorCrate native migration roadmap

**Status:** The replacement roadmap RC-01 to RC-13 is the active, approved planning sequence (MS-08 in [NATIVE-ARCHITECTURE-DECISIONS.md](NATIVE-ARCHITECTURE-DECISIONS.md)). Each milestone still requires its own milestone-specific planning and approval. The original ten-stage roadmap and the deferred expanded twenty-stage roadmap are **retired**; neither governs sequencing. Stages 1 to 4 of the retired roadmap are published (Stage 4 as `6a2709637d316b5918831f6d00847047ca759d6c`). The former Stage 5 is suspended and preserved as an uncommitted candidate; its completed work is carried into the RC milestones. RC-01 is in progress. Verified status is recorded in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md). The ownership and concurrency requirements in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md) are governing constraints; decisions are recorded in [NATIVE-ARCHITECTURE-DECISIONS.md](NATIVE-ARCHITECTURE-DECISIONS.md).

## Replacement roadmap

```mermaid
flowchart LR
    subgraph A["Phase A · Architectural correction"]
        RC1["RC-01 · Governing contract and first clean checkpoint"] --> RC2["RC-02 · Concurrent effects and recovery ownership"] --> RC3["RC-03 · Native execution and resource accounting"]
    end
    subgraph B["Phase B · Reliability core"]
        RC4["RC-04 · Safe application integration and coexistence"] --> RC5["RC-05 · Complete Watermark and shared processing"] --> RC6["RC-06 · Production qualification and deployment"] --> RC7["RC-07 · Combined reliability cutover"]
    end
    subgraph C["Phase C · Remaining native ownership"]
        RC8["RC-08 · Remaining processing"] --> RC9["RC-09 · Native Scan and reconciliation"] --> RC10["RC-10 · Native asset operations"] --> RC11["RC-11 · Project/category operations and ownership"] --> RC12["RC-12 · Readers, previews, media and managed files"] --> RC13["RC-13 · Final retirement and application-wide acceptance"]
    end
    RC3 --> RC4
    RC7 --> RC8
```

| Phase | Milestone | Title | Status |
|---|---|---|---|
| A · Architectural correction | RC-01 | Governing contract and first clean checkpoint | In progress: RC-01-WP1 governing documentation (with correction RC-01-WP1-F1) and RC-01-WP2 retained-result ownership correction implemented, independently reviewed and accepted; final consolidated checkpoint review, commit and push pending |
| | RC-02 | Concurrent effects and recovery ownership | Not started |
| | RC-03 | Native execution and resource accounting | Not started |
| B · Reliability core | RC-04 | Safe application integration and coexistence | Not started |
| | RC-05 | Complete Watermark and shared processing | Not started |
| | RC-06 | Production qualification and deployment | Not started |
| | RC-07 | Combined reliability cutover | Not started |
| C · Remaining native ownership | RC-08 | Remaining processing | Not started |
| | RC-09 | Native Scan and reconciliation | Not started |
| | RC-10 | Native asset operations | Not started |
| | RC-11 | Project/category operations and ownership | Not started |
| | RC-12 | Readers, previews, media and managed files | Not started |
| | RC-13 | Final retirement and application-wide acceptance | Not started |

This is the approved planning sequence. A specific native replacement is brought forward only where a demonstrated dependency justifies it and the user explicitly approves the change. Milestone contents, packages and designs are established by each milestone's own approved plan, not by this table. RC-07 is the combined Archive, Watermark and existing-install recovery cutover (MS-06), conditional on demonstrated safe coexistence. The deferred F3/F4/F5 Watermark browser verification belongs to the RC-05 combined Watermark acceptance.

## Rules common to every milestone

- **Separate gates.** Each milestone has read-only planning approved by the user before implementation, small bounded work packages each assigned to a fresh worker, independent review, user manual acceptance where behavior changes, a final independent review, and separate explicit approvals to commit and to push. Production activation is separate from Git completion and needs its own authorization. Nothing in a commit, push or deployment approval authorizes the next milestone.
- **Clean baselines.** Every milestone begins from a clean, committed and pushed `main` matching live remote `main`, with no staged, modified or untracked files and no incomplete Git operations. **One-time exception (MS-07):** RC-01 begins from the intentional preserved Stage 05 candidate over `6a2709637d316b5918831f6d00847047ca759d6c` (74 modified tracked and 8 untracked files, fingerprint record `test-results/wp52b2-f5/final-fingerprints.txt`). That candidate is never cleaned by reset, stash, clean, revert or reconstruction, and it is not committed automatically. RC-01 establishes an early clean checkpoint after its bounded correction and applicable candidate acceptance; commit and push each still need separate approval.
- **Concurrency gate.** Planning and independent review apply the [Governing concurrency contract](NATIVE-ARCHITECTURE.md#governing-concurrency-contract) and the product-behavior assessment in [NATIVE-ARCHITECTURE-DECISIONS.md](NATIVE-ARCHITECTURE-DECISIONS.md#maintenance) to every proposed or retained refusal, wait, guard, admission bound or coordination restriction. A material user-visible restriction stops for user decision before implementation.
- **Legacy limitations.** The legacy Node.js backend is not repaired or modernized. A temporary legacy limitation is disclosed accurately, with the milestone that retires it. Application-wide concurrency is not claimed while legacy blocking paths remain active.
- **Verification.** Focused automated coverage for concrete product risks only; representative concurrent-use manual acceptance through the real interface; successful manual verification is authoritative for interactive behavior. Each milestone states what its partial acceptance establishes, as distinct from the final application-wide acceptance of RC-13. No exhaustive operation-pair matrix and no broad requalification of predecessor work.
- **Simplicity and organization.** Every milestone follows [Simplicity and proportionate protection](NATIVE-ARCHITECTURE.md#simplicity-and-proportionate-protection) and the [native source organization](NATIVE-ARCHITECTURE.md#native-source-organization) convention (NAD-028), and does not absorb responsibilities assigned to later milestones.

## Retired roadmaps (historical)

The **expanded twenty-stage roadmap** was deferred and never adopted as a governing plan; it is retired by MS-08 and is not reproduced here. The **original ten-stage roadmap** follows as it was approved. Its diagram, stage packages, exclusions, verification lists, cutover invariants, activation rules and completion report template are a historical record and an inventory of responsibilities and evidence. They are not active instructions. Where a stage obligation still applies, the applicable RC milestone's own approved plan carries it forward. Clauses prescribing ordered same-project grants or project-wide coordination are superseded by MS-03.

```mermaid
flowchart LR
    S1["1 · Native foundation"] --> S2["2 · Native execution"]
    S2 --> S3["3 · Complete native filesystem"]
    S3 --> S4["4 · Durable state and native recovery"]
    S4 --> S5["5 · Archive + Watermark activation"]
    S5 --> S6["6 · Remaining processing"]
    S6 --> S7["7 · Asset management"]
    S7 --> S8["8 · Project trees and ownership"]
    S8 --> S9["9 · Scanner, media and managed files"]
    S9 --> S10["10 · Retirement and final acceptance"]
```

### Rules common to every stage

Each stage is independently implementable, testable and reviewable **after its listed predecessors**. It has its own authorized Git endpoint. A stage may complete with new production wiring intentionally inactive. Every endpoint must leave the supported application functional and allow unrelated work to proceed. Nothing in a commit, push or deployment approval authorizes the next stage.

Every implementation stage begins from a clean, committed and pushed repository. The checked-out branch must be `main`. Local `main` must match live remote `main`, verified with a read-only remote query. There must be no staged changes, modified tracked files, untracked files or incomplete Git operations. Dirty baseline exceptions are not permitted: unrelated work is committed and pushed, or otherwise resolved by the user, before the stage begins.

Planning evidence is not implementation evidence. Architecture approval is not qualification. Production activation is separate from Git completion. A pushed commit does not, by itself, qualify a release or deploy it.

1. Verify actual branch, HEAD, local `main`, live remote `main`, index, working tree, approved predecessor commits, changed contracts, new migrations and new production callers. Report BLOCKED instead of starting if the baseline is not clean or does not match the approved predecessor.
2. Start with a read-only stage plan. Present it and obtain user approval before assigning implementation. Use small bounded packages and a fresh worker assignment for each. Each package specifies owner, scope, exclusions, files/contracts, callers, retirement, focused verification and acceptance. Each worker performs its assignment directly.
3. Review major milestones independently. Send concrete defects to fresh correction work, then re-review. Reassess the design or package after repeated unsuccessful corrections. At major boundaries, stop and request the user's original requirements again before proceeding.
4. Conduct the applicable manual checks, organize user-facing checks by page, consolidate evidence, and remove temporary artifacts. Run a final independent review of ownership, actual call paths, activation, fallback, data protection and diff scope.
5. Request approval to commit, verify the exact approved diff, and use conventional commits without attribution trailers. Request separate approval to push. Verify the live remote result. Follow the repository's Windows Git elevation rule if Git writes required escalation.
6. Return the [standardized completion report](#standardized-stage-completion-report) to the master supervisor and end the loop. The master supervisor evaluates the report and prepares the next handoff. Stage orchestrators propose material deviations; the master supervisor and user approve them before execution.

For **every** stage, commit readiness requires approved scope, independent review, focused evidence, completed applicable manual acceptance, and artifact cleanup. Push readiness additionally requires separate authorization, compatible remote state and the exact approved commit or chain. Deployment readiness requires the supported install checks and the stage's activation rules below.

Every stage follows the simplicity and proportionate-protection requirements in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md#simplicity-and-proportionate-protection). A stage resolves its own responsibilities and does not absorb those assigned to later stages.

Native source follows the [native source organization](NATIVE-ARCHITECTURE.md#native-source-organization) convention ([NAD-028](NATIVE-ARCHITECTURE-DECISIONS.md)) incrementally: one primary crate by default, modules grouped by responsibility when that responsibility grows, and no move of accepted modules as a side effect of other work. A behavior-preserving regrouping of existing modules is its own approved scope with independent review.

### Stage 1 — Native foundation

**Starts from:** A clean, committed and pushed baseline with local `main` matching live remote `main`, the approved master documents, and the approved Docker-primary deployment direction. The verified Stage 1 starting commit is recorded in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md).
**Objective and owner:** Establish bundled Rust worker deployment, a practical supervisor/handshake, and focused foundational native capability evidence. Stage 1 establishes the native foundation; it does not solve future filesystem operations or recovery conditions.

The package subdivisions are procedural and do not expand the approved Stage 1 scope.

| Package | Scope | Acceptance |
|---|---|---|
| **1.1 · Master documentation and baseline** | Place the four master documents in `docs/native/` and add a short reference from `ARCHITECTURE.md`. Record the verified starting commit. | Reviewable document change, no README edit, no claim that later stages or unverified capabilities shipped. |
| **1.2a · Rust workspace and build** | Minimal Rust package, pinned stable toolchain, lockfile and build records. | Builds with stable supported tooling and pinned dependencies. Byte-identical reproducibility is not required. |
| **1.2b · Packaging and deployment** | Docker builder stage for the supported `linux/amd64` container (AMD64 is the only supported CPU architecture, [NAD-027](NATIVE-ARCHITECTURE-DECISIONS.md)); qualification of static musl packaging; release-matched artifact plan for the documented direct installation, whose existing operating system compatibility is preserved. | Qualified native artifacts recorded, non-root execution in the existing runtime, no end-user Rust tooling or additional service. |
| **1.3a · Private protocol** | Versioned private handshake, compatibility checks and bounded messages. | Incompatible or malformed exchanges are rejected with actionable diagnostics. |
| **1.3b · Worker supervision** | Startup, failure detection, shutdown, execution boundaries, termination verification where needed, and diagnostic visibility in explicit qualification. No public production mutation route. | Missing, incompatible and terminated worker cases are actionable. Shutdown verified. No hidden fallback. Existing delivery works without a default worker dependency. |
| **1.4a · Native capabilities and local control** | Focused capability harness on disposable roots, run first against a local filesystem control. | Focused evidence for the capability list below on local storage. |
| **1.4b · Representative SMB qualification** | The same focused harness against a disposable representative SMB reference environment. | Actual representative SMB evidence for the capability list below. Qualified capabilities and unresolved limitations reported separately. |

Under the approved Stage 1 plan, WP 1.1, WP 1.2 and WP 1.3 can proceed, once individually assigned, independently of outstanding WP 1.4 qualification.

**WP 1.4 focused capability evidence.** Use the narrowest tests that establish meaningful guarantees for:

- Ordinary contained reads and writes.
- Ordinary file and directory operations.
- Existing destination protection.
- Completed-file publication.
- Hard-link capability.
- Applicable native no-replace capability.
- Representative large-file behavior.
- Genuine permission errors.
- Unavailable-storage behavior.
- Worker and web application responsiveness during blocked or slow native work.
- Local filesystem control.
- Actual representative SMB evidence.

Do not demand exhaustive protocol-level proof for every ordinary system call or deterministic reproduction of every theoretically possible race. Clearly distinguish a qualified capability from an unresolved limitation. Actual representative SMB evidence remains required before Stage 1 SMB qualification is claimed complete. A timeout or termination request does not prove that a submitted filesystem mutation did not occur; record that limitation without implementing the recovery architecture.

- **Exclusions:** Production jobs, general filesystem API, production publication, replacement, deletion or directory migration, business SQLite, native recovery, any temporary production recovery system, a runtime capability management framework, an elaborate job supervision framework, codec migration, scanner, UI cutovers, and any recovery SQL under `migrations/`.
- **Verify:** Target architecture, non-root runtime, missing/incompatible binary errors in explicit startup, clean control shutdown and no user-managed Rust tools. Run the WP 1.4 harness on the local control and on the representative disposable SMB reference environment. Independently review applicability of the native capabilities, containment, packaging, supervision, artifact provenance and absence of production activation. Manual acceptance checks supported install/startup and ordinary UI/health as a regression smoke.
- **Git/deployment/activation:** Safe to deploy with the existing production graph unchanged. The bundled worker is exercised by the controlled harness and is not required for existing production routes. No schema or user-facing behavior change.
- **Handoff:** Keep qualified OS helpers and supervisor work that later stages will use. Remove disposable fixtures and probe-only tooling with no continuing verification purpose. Record unsupported/unknown targets, unresolved limitations and blockers for Stage 2.

### Stage 2 — Unified native execution

**Starts from:** Accepted Stage 1 packaging, process boundaries and real primitive evidence.
**Objective and owner:** Rust executes one meaningful, disposable workload end to end and owns its lifecycle.

- **Packages:** `2.1` typed admission, queue, IDs, status, progress and resource grants; `2.2` reusable contained input and private closed-stage I/O slice; `2.3` fixed codec task and child supervision; `2.4` shutdown/maintenance and conflict-grant feasibility. Touch the native job library, reusable stage I/O and a test bridge around existing processing interfaces.
- **Exclusions:** Public destination writes on production projects, full native operations, database recovery, and production queue switch.
- **Verify:** Real encoded bytes through Rust-owned workspaces, one lifecycle authority, ordered same-project grants (superseded by MS-03), bounded parallelism, queued cancel, blocked storage responsiveness, late reply rejection and worker/codec shutdown. Use representative large archive and Watermark inputs on disposable storage to measure stream/backpressure and format parity.
- **Git/deployment/activation:** Packaged and testable. Node remains the sole production processing owner. No production schema or code path consumes the native queue.
- **Handoff:** Retain the single future job engine and Stage 3-bound workspace slice. Retire temporary test payloads. Record codec blockers before expanding the integration.
- **Deferred to this stage:** Complete native job execution design, job lifecycle details, codec execution integration and resource coordination.

### Stage 3 — Complete native filesystem operations

**Starts from:** Accepted Stage 2 workspace/reader slice and Stage 1 topology qualification. Stage 3 planning assesses the actual completed Stage 2 source and establishes the shared filesystem module organization (NAD-028) before dependent implementation.
**Objective and owner:** Rust provides the complete operation implementations, with isolated verification before durable production activation.

- **Packages:** `3.1` contained reads, range streams and enumeration; `3.2` staging, publication and complete Copy; `3.3` file/directory movement, restore and ordered batches; `3.4` authorized replacement, removal and controlled cleanup. Extend the Stage 2 implementation. Keep `rename_no_replace` internal to those operations.
- **Exclusions:** Production mutation, live recovery state, production scanner/reader conversion, codec rewrite.
- **Verify:** Native ownership end to end; file and directory collision, stage/write/close failures, complete visibility, retained prior data, safe restore, alias and nested-mount behavior, bounded I/O and real SMB. Qualify ranged HTTP/decoder-input feasibility through a small test adapter now. Full viewer parity remains Stage 9.
- **Git/deployment/activation:** Safe dormant library/APIs. Use isolated disposable roots for public-looking mutations in tests. No durable production writes and no unprotected runtime path.
- **Handoff:** Preserve one complete operation implementation. Stage 4 attaches durable effect and recovery boundaries to it. Do not create a second temporary implementation to make a test deployable.
- **Deferred to this stage:** Complete shared filesystem operations, production primitive selection, complete publication, copy, move, replacement and removal contracts, and necessary storage capability handling.
- **Status:** Complete and dormant (WP 3.0 source organization, 3.1 reads, 3.2 publication and Copy, 3.3a movement, 3.3b ordered movement, 3.4a retention, 3.4b replacement, 3.4c removal and disposal; all accepted); committed as `54d82663` and pushed. The resulting contracts are in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md#shared-filesystem-implementation) and NAD-029 to NAD-035.
- **Carried forward to production activation** (preconditions, not new packages): protected-root and restoration-destination authority granted by each production composition (NAD-030); the v9fs compatibility disposition for each affected caller before its activation (NAD-033); private overwrite authority and existing application-data compatibility at WP 9.4 (NAD-034). Stage 4 consumes the shared operation contracts for durable effects, physical recovery and reconciliation of their uncertain and partial outcomes, and appropriate registration and disposition authority.

### Stage 4 — Durable effects, native recovery and upgrade readiness

**Starts from:** Accepted native operations and process lifecycle.
**Objective and owner:** Rust owns persistent effects, physical reconciliation and legacy classification. Node retains existing registrations as bounded transaction participants.

- **Packages:** `4.1` mixed-process SQLite store and version/restore qualification; `4.2` atomic business registration receipt and restart replay; `4.3` physical recovery, cleanup and pending-path projection; `4.4` first-cutover scope/fence integration for legacy mutations, scanner, existing readers and Release selection; `4.5` legacy import/classification; `4.6` Recovery Details projection, targeted actions and separate history acknowledgement.
- **Exclusions:** Live schema change, live legacy import, enabling native recovery against legacy writes, production Archive/Watermark switch, full catalogue migration.
- **Verify:** Compatible actual SQLite builds, WAL contention, receipt replay, backup/restore and old-connection retirement. Crash around every consequential mutation. Run the disposable legacy upgrade matrix with active, resolved, gate-only, missing/unavailable, unregistered, retained and conflicting cases. Review real ownership and raw file outcomes across the future activation boundary.
- **Git/deployment/activation:** Check in candidate schema **outside** `migrations/`, and exercise that exact SQL in integration fixtures. Production routes, migrations, gate and UI retain current behavior. The new recovery writer/importer cannot open against production. No operator activation switch.
- **Handoff:** Provide the candidate schema, receipt and fence contract, record-ownership transfer rules, and upgrade evidence. Stage 5 promotes the same SQL with the next verified migration number.
- **Deferred to this stage:** Durable operation state, native recovery, registration receipts, automatic cleanup, exceptional retention, and legacy recovery work within the dormant preparation and later activation boundaries above.
- **Status:** Implementation complete and dormant: WP 4.1a/b persistence and mixed-process SQLite, 4.2 registration receipts, 4.3a/b durable effects and physical recovery, 4.4 pending-path protection, 4.5 legacy classification and ownership transfer, 4.6a-1 projection and native actions, 4.6a-2 recovery communication and 4.6b Recovery Details with isolated acceptance; all accepted, Milestones A to D accepted. Documentation reconciliation (WP 4.7) in progress; final consolidated review, commit and push outstanding. The contracts are in [NATIVE-ARCHITECTURE.md](NATIVE-ARCHITECTURE.md#durable-effects-and-recovery-implementation), NAD-036 and NAD-037.
- **Carried forward to Stage 5 activation** (preconditions, not new packages): the activation contracts listed in [NATIVE-MIGRATION-PROGRESS.md](NATIVE-MIGRATION-PROGRESS.md#stage-5-activation-prerequisites-from-stage-4), including candidate schema promotion, Restore worker retirement and generation transition, frozen-cohort transfer, existing-install upgrade acceptance and the two approved Recovery Details presentation follow-ups.

### Stage 5 — Archive and Watermark combined reliability release

**Starts from:** Accepted Stages 1–4, current verified code/migration baseline, disposable representative SMB reference environment and existing-install data.
**Objective and owner:** Rust genuinely executes Archive and all Watermark workflows and owns physical recovery. This is the first user-facing reliability gate.

- **Packages:** `5.1` Archive integration and its format/registration checks; `5.2` Watermark image outputs and replacement; `5.3` Watermark archive and combined batches, eligible source removal and release protections; `5.4` managed Watermark resource mutations; `5.5` combined activation, existing-install migration, queue ownership switch and compatibility fencing.
- **Exclusions:** New format engines, production release of only one workflow, migration of Convert/Prompt bodies or unrelated background jobs.
- **Verify:** All formats/order, image variants, archive-only/combined, large repeats, true collision, safe replacement/eligible removal, scanner/read fence, restart, receipts, cleanup and legacy-report disposition. Independently trace both UI workflows to the same Rust functions. The pre-cutover cohort transfers to Rust under quiescence. Fresh legacy bodies have isolated ownership until Stage 6.
- **Cutover invariants:** Each recovery record has exactly one owner. The frozen pre-cutover legacy cohort transfers to Rust under maintenance, and its translation and the retirement of the old authority commit atomically in SQLite. Transferred records are excluded from legacy cleanup and Manual Scan settlement. Before a native effect starts, intersecting legacy writers, scans, readers and attachment paths honor the same persisted fence. An older writer must never be restarted against live native effects; a server downgrade after activation is a separate recovery decision.
- **Manual acceptance:** Project Assets **Archive** and **Watermark**, managed **Watermark resources**, **Recovery Details**, and **Scan** on the representative upgraded fixture. Verify foreign/original checksums and Release relationships with a second client.
- **Git/deployment/activation:** Packages may be independently reviewed and committed dormant. Activate once both workflows, recovery, migration and prerequisite fences pass. Start native admission only after handshake, schema and active recovery ownership are established. The worker is now required for migrated operations. Remove old Archive/Watermark physical implementations and the independent Node processing queue at cutover. Convert/Prompt compatibility is bounded to Stage 6.
- **Deferred to this stage:** Archive and Watermark production cutover and end-to-end SMB reliability acceptance.

### Stage 6 — Remaining asset processing

**Starts from:** Accepted combined release and its shared job/recovery contracts.
**Objective and owner:** Rust executes Conversion, re-encoding, Originals handling and Workflow Prompt with the same filesystem operations.

- **Packages:** `6.1` conversion siblings and re-encoding; `6.2` Originals/replacement/removal boundaries; `6.3` Workflow Prompt; `6.4` final processing legacy cohort transfer and writer/hold retirement. Preserve format engines and existing business transactions.
- **Exclusions:** Native codec rewrites, asset admin UI migration and unrelated jobs.
- **Verify:** Project Assets **Convert** and **Workflow Prompt** on SMB. Preserve names, IDs, metadata, retained originals and released-asset protections through DB failure and restart. Independently verify that no legacy processing body or old recovery writer remains in these paths.
- **Git/deployment/activation:** Each scoped accepted path uses the existing native schema and worker. Remove old job-body grants, per-feature publication/rollback and general processing holds after the final transfer. No separate activation mechanism.

### Stage 7 — Asset management

**Starts from:** Accepted Stage 6 and the shared fenced filesystem authority.
**Objective and owner:** Rust owns complete asset file operations. Keep existing asset and category rules in the retained business boundary.

- **Packages:** `7.1` Copy; `7.2` Move and Rename; `7.3` Auto Rename hops and restore; `7.4` Asset Delete and recovery. Keep signed planning, release protections and catalogue-only Remove Missing. Delete final-path copy, check-then-rename, duplicate restorer and asset quarantine writer as each transfers.
- **Exclusions:** Project/tree deletion, unrelated asset features, changing IDs or UI flow.
- **Verify:** Project Assets and Asset Detail on SMB. Copy, cycle, case-only move, foreign late destination, previously released asset, interruption, retry and affected row registration. Review no-overwrite and source preservation separately from successful UI.
- **Git/deployment/activation:** Accepted callers switch as one stage. Project and directory owners still use bounded compatibility. The schema remains additive and worker is required for these migrated actions.
- **Deferred to this stage:** Feature-specific asset movement requirements and Auto Rename.

### Stage 8 — Project trees and ownership

**Starts from:** Accepted Stage 7, directory capability, current ownership data and native durable recovery.
**Objective and owner:** Rust executes project/category directory effects and repair/restore operations. Node retains applicable project/category DB decisions.

- **Packages:** `8.1` project/category directory creation and movement; `8.2` empty/category removal; `8.3` authorized project tree deletion; `8.4` ownership marker and legacy manifest repair. Keep marker binding, project root guards and scope rules.
- **Exclusions:** General scanner rewrite, asset delete redesign, media publication.
- **Verify:** Projects, Project Edit, category settings and Ownership Recovery. Verify foreign occupants, nonempty categories, nested mounts, safe restore, unavailable roots and authorized recursive removal against disposable trees. Independent review must establish that the tree and marker authorization apply to the captured object.
- **Git/deployment/activation:** Switch only accepted tree/repair callers. Retire unsafe or declined directory restore and duplicate marker/manifest restoration where equivalent. Retain only justified root-scope recovery restrictions.
- **Deferred to this stage:** Project directory operations, including the precise production directory movement contract.

### Stage 9 — Scanner, media and managed files

**Starts from:** Accepted native reader feasibility in Stage 3, Stage 4/5 fence already live, and Stage 8's ownership/namespace contracts.
**Objective and owner:** Rust owns remaining equivalent filesystem I/O. Existing catalogue, cache, codec and delivery logic retain their actual contracts.

- **Packages:** `9.1` scanner native enumeration with current catalogue reconciliation; `9.2` original and ranged media; `9.3` comic/decoder read capabilities; `9.4` preview/thumbnail generation storage and revision checks; `9.5` managed uploads/covers and remaining equivalent temporary/publication calls. Reuse established backup, export, credential and cache contracts where distinct.
- **Exclusions:** Full native indexing or renderer rewrite, replacing SQLite backup logic, generic app-data framework.
- **Verify:** Scan, Asset Detail, Comic Reader, preview/thumbnail, Release asset selection, Notes Book cover/export, and backup/restore checks. Test range, cancellation, revision correctness, unavailable roots, managed IDs and no observation of incomplete output. Preserve Stage 5 fence on all new readers.
- **Activation preconditions from Stage 3:** WP 9.4 migrates preview pointer replacement only with composition-granted private overwrite authority and after resolving compatibility for affected existing application-data configurations (NAD-034).
- **Git/deployment/activation:** Switch each accepted reader/storage caller under the existing qualified worker. Retire duplicate general open/write/temp/publish logic and the remaining legacy conflict admission path after its last caller. Preserve distinct specialized leases and caches.

### Stage 10 — Final retirement and architectural acceptance

**Starts from:** Accepted Stages 1–9 and a fresh cross-feature caller inventory.
**Objective:** Complete initial target and prove no competing general filesystem, job or recovery authority survives.

- **Packages:** `10.1` caller and ownership audit; `10.2` delete `owned-file.js`, `owned-path-content.js`, obsolete writers, queue remnants and proof tests; `10.3` final deployment/upgrade/SMB verification and documentation reconciliation. These deletions follow last-caller evidence. Narrow historic evidence interpretation can remain.
- **Exclusions:** New native workloads or new product features.
- **Verify:** Independent import/raw-mutator, transaction, queue and recovery audit. Repeat representative SMB, local compatibility and existing-install gates. Verify diagrams, docs and actual production activation agree. Evidence includes preserved bytes, relationships and accessible recovery.
- **Git/deployment/activation:** No additional feature switch needed. Supported upgrade uses native writers and the retained historic reader only where needed. Remove disposable workspaces and verify live remote after authorized push. Subsequent migrations require a new approved initiative.

### Standardized stage completion report

Historical template of the retired roadmap, not an active instruction. Use **PASS / FAIL / BLOCKED / N/A** for verdicts. A recommendation for later work is not a confirmed implementation result.

```markdown
# CreatorCrate native migration — Stage completion report

## 1. Stage identity
- Stage ID and title:
- Approved objective and plan reference:
- Repository and branch:
- Starting HEAD:
- Ending HEAD:

## 2. Delivered work
- Completed package IDs and behavior:
- Deferred packages, approval, reason and next owner:
- Architectural responsibilities transferred:
- Production callers migrated:
- New functionality active:
- New functionality intentionally inactive:
- Deployment and activation prerequisites still outstanding:

## 3. Architectural compliance
For each item, record verdict, actual call path and evidence.
- Complete Rust filesystem operations:
- Rust job execution and single status authority:
- Rust physical recovery and reconciliation:
- Native persistent-state ownership:
- Node permanent, transitional and distinct responsibilities:
- One implementation per equivalent operation:
- Compatibility boundaries, authority and retirement date/condition:
- Legacy retirement required at this stage:

## 4. Review and correction
- Independent reviewer, reviewed revision and verdict:
- Material defects and affected packages:
- Corrections, independent re-review and verdict:
- Final independent review:
- Remaining nonblocking observations:
- Unresolved blockers:

## 5. Verification
- Focused automated checks and results:
- Build and packaging checks and results:
- Page-by-page manual acceptance:
- Real SMB topology, cases and evidence:
- Local control results:
- Deployment verification:
- Existing-install upgrade and recovery verification:
- Explicit limitations and cases not executed:

## 6. Repository integrity and publication
- Approved commit SHA or chain, commit subjects and authorization reference:
- Changed file count and bounded diff summary:
- Push authorization, outcome and live remote ref verification:
- Final working tree and index state:
- Evidence that unrelated and concurrent work was preserved:

## 7. Cross-stage impact
- Approved deviations and decision IDs:
- New architectural issues or risks discovered:
- Changes to dependencies or release/activation gates:
- Compatibility introduced and its removal condition:
- Compatibility and superseded production code removed:
- Remaining legacy callers:
- Next-stage prerequisites and recommended adjustments:

## 8. Evidence and cleanup
- Retained evidence paths and descriptions:
- Temporary artifacts removed:
- Intentionally retained artifacts and reason:
- Outstanding operational or user actions:

## 9. Stop point
- Stage acceptance verdict:
- Whether the approved Git endpoint was reached:
- Conditions requiring master supervisor or user action:
```
