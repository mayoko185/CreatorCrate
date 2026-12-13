# CreatorCrate — DBF-L3-P0
## Permanent Native Category Management
### Focused read-only implementation planning report

**Verdict — PROCEED TO SUPERVISORY ASSESSMENT, WITH TWO MATERIAL DECISIONS REQUIRED BEFORE IMPLEMENTATION.**

The permanent migration is technically justified and can reuse the accepted native execution, persistence, registration, recovery and delivery foundations. L3 should proceed independently of the suspended remaining L1 application integration.

The existing native implementation has two consequential gaps for category management. The durable effect vocabulary does not represent exclusive directory creation, and the existing keyed creation orchestrator assumes synchronous Node-owned database transactions.

Both require explicit disposition. Neither justifies reopening L2, resuming EA-P2B or modernizing the outgoing Node backend.

---

## A. Verdict and executive recommendation

I recommend **three implementation packages followed by one cumulative L3 qualification gate**.

| Package | Responsibility |
|---|---|
| DBF-L3-WP1 | Native catalogue management and keyed disabled-category creation |
| DBF-L3-WP2 | Durable directory creation, enablement, registration and recovery |
| DBF-L3-WP3 | Connected application integration and retirement of migrated Node business paths |
| DBF-L3-QUAL-01 | Real-worker, local, SMB, connected application and rendered-browser acceptance |

The separation follows actual ownership boundaries. WP1 establishes the database operations that WP2 must register. WP2 establishes physical execution and settlement. WP3 connects both to the application without retaining competing business authorities.

**RC-02 Finding 1 remains open.** Its permanent correction belongs to L3 and requires demonstrated independent database progress during delayed category filesystem execution.

**The cumulative post-L3 checkpoint cannot be satisfied by L3 alone.** A separately authorized clean L3 development checkpoint is recommended after formal L3 acceptance.

No implementation, verification execution or publication has been performed.

---

## B. Verified opening repository state

Direct read-only inspection established the following.

| Property | Verified result |
|---|---|
| Repository | `G:\Projects\creatorcrate` |
| Branch | `main` |
| Origin | `https://github.com/mayoko185/CreatorCrate.git` |
| HEAD | `6de67e7d3b03767cf7dba51595ff88f501c0a41e` |
| Parent | `8072b6e1ee6c7059eae87d14d800dd2bf2df9a81` |
| Tree | `c1878891345e2d6f2c8d9c6fac030102149a36f2` |
| Subject | `feat(native): complete category deletion and interrupted eligibility foundation` |
| Committed paths | 35 |
| Modified / added / deleted | 32 / 3 / 0 |
| Staged changes | None |
| Working-tree changes | None |
| Untracked files | None reported |
| Local `origin/main` | Matches HEAD |
| Local ahead / behind | 0 / 0 |
| Index SHA-256 | `3048ACB45E63A1E40A91B62EAD19FF733BC87703DD237D9020F8B4CD3C959028` |

**Opening baseline matches the supplied checkpoint exactly.**

The live remote was not queried. Publication and formal checkpoint closure are accepted as the assignment's reported historical standing. Local tracking information corroborates that standing.

### Documentation discrepancy

The current repository still describes the additional L2 checkpoint as prepared and awaiting independent review.

- [NATIVE-MIGRATION-ROADMAP.md:97](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-ROADMAP.md#L97)
- [NATIVE-MIGRATION-PROGRESS.md:1011](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-PROGRESS.md#L1011)
- [NATIVE-MIGRATION-PROGRESS.md:2024](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-PROGRESS.md#L2024)

This is a historical status discrepancy. It does not invalidate the verified baseline or justify a separate documentation commit.

---

## C. Governing authority and applicable decisions

The controlling L3 scope is already established in [NATIVE-MIGRATION-ROADMAP.md:64](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-ROADMAP.md#L64).

The following authorities govern the proposed implementation.

| Authority | L3 implication |
|---|---|
| MF-01–MF-08, DBF-D1–D3 | Foundation-first migration, incremental ownership transfer and preservation of the suspended candidate |
| SR-01–SR-07 | Complete typed business operations, necessary web integration and bounded assignments |
| AP-03, AP-07–AP-10, AR-02–AR-04 | Shared authoritative persistence, independent writer service, native registration and coordinated retirement |
| SC-01–SC-03 | Preserve existing evidence, historical findings and assigned dispositions |
| CAP-01 | Existing bounded capacity, protected settlement and retryable overload policy |
| RET-01 and D1-INT | Existing retirement deadline and database-attempt interruption contract |
| REG-01–REG-04 | Authoritative success, refusal, uncertainty and recovery semantics |
| REG-05 | Exact generated-registration identities within its approved scope |
| WP3-D2–D5 | Meaningful authorization facts, operation lifetime and precise incompatible-effect handling |
| L2-D1 and L2-D2 | Preserve accepted deletion eligibility and original storage binding |
| L2-SEQ | L3 proceeds ahead of remaining L1 application integration |
| EA-14 | Preserve exact physical read/write authority where applicable |

Primary governing locations:

- [NATIVE-ARCHITECTURE.md:9](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE.md#L9) — concurrency contract.
- [NATIVE-ARCHITECTURE.md:105](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE.md#L105) — execution, resources and retirement.
- [NATIVE-ARCHITECTURE.md:271–280](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE.md#L271) — database ownership and transactions.
- [NATIVE-ARCHITECTURE.md:306–318](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE.md#L306) — existing durable implementation.
- [NATIVE-ARCHITECTURE-DECISIONS.md:109–114](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#L109) — CAP, RET and REG.
- [NATIVE-ARCHITECTURE-DECISIONS.md:229–230](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#L229) — accepted L2 decisions.
- [DEPLOYMENT.md:1–9](G:/Projects/creatorcrate/docs/native/DEPLOYMENT.md#L1) — ordinary production dormancy.

The governing architecture already settles the major execution model. L3 requires decisions about its particular durable directory effect and keyed creation ownership boundary. It requires no new general architecture, scheduler or database framework.

---

## D. Complete category-management operation inventory

### D1. Existing-project mutation surface

The main HTTP authority is [project-asset-category-management.js](G:/Projects/creatorcrate/src/routes/project-asset-category-management.js).

All paths below are relative to `/projects/:projectId/asset-categories`.

| Operation | Current entry | Existing behavior | Permanent receiver |
|---|---|---|---|
| Enabled Add | `POST /`, line 386 | Unkeyed creation, enabled by default, exclusive directory creation | WP2 |
| Disabled Add | `POST /`, keyed branch around lines 338–361 | Creation ticket required, catalogue-only creation | WP1 |
| Display-name edit | `POST /:categoryId/name`, line 628 | Changes display name, preserves slug and directory | WP1 |
| Enable | `POST /:categoryId/enabled`, line 716 | Validates existing directory or creates missing directory | WP2 |
| Disable | Same endpoint | Changes enabled flag, preserves directory and contents | WP1 |
| Batch reorder | `POST /reorder`, line 520 | Complete ordered ID sequence | WP1 |
| Move up | `POST /:categoryId/move-up`, line 773 | Adjacent swap through reorder | WP1 |
| Move down | `POST /:categoryId/move-down`, line 776 | Adjacent swap through reorder | WP1 |
| Project browser preference | `POST /default`, line 203 | Inherit, all, or an enabled project-owned category | WP1 |
| Delete | `POST /:categoryId/delete`, line 780 | Accepted L2 native deletion in migrated composition | Preserve L2 |
| Create release | `POST /:categoryId/create-release`, line 574 | Creates a release using category information | Existing release receiver |

The move endpoints are genuine alternate mutation routes. Migrating only the batch reorder endpoint would leave category ordering business decisions in Node.

The canonical legacy GET route in [project-asset-categories.js:29–36](G:/Projects/creatorcrate/src/routes/project-asset-categories.js#L29) redirects to Project Assets with the management dialog open. It does not mutate category records.

### D2. Keyed creation surface

The relevant operation is:

`projects.asset-category.disabled.create`

Its scope is:

`project:<projectId>:asset-categories`

Current implementation:

- [project-asset-category-creation-operations.js:1–58](G:/Projects/creatorcrate/src/services/project-asset-category-creation-operations.js#L1)
- [creation-operation-orchestrator.js:657–756](G:/Projects/creatorcrate/src/services/creation-operation-orchestrator.js#L657)
- [project-asset-category-creation-identity.js:29–56](G:/Projects/creatorcrate/src/data/project-asset-category-creation-identity.js#L29)
- [056_add_project_asset_category_creation_operations.sql](G:/Projects/creatorcrate/migrations/056_add_project_asset_category_creation_operations.sql)

The migration must preserve issuance eligibility, exact submitted payload identity, admission, completion, refusal, replay, result availability, owner-scoped status and recovery behavior.

An implementation that calls the worker only from the ordinary category service would miss this separate creation path.

### D3. Other catalogue writers and consumers

| Caller | Verified role | Disposition |
|---|---|---|
| [project-service.js:417–455](G:/Projects/creatorcrate/src/services/project-service.js#L417) | Copies enabled global defaults, initializes preferences and creates directories during project creation | Project-creation receiver |
| [asset-category-service.js:84–172](G:/Projects/creatorcrate/src/services/asset-category-service.js#L84) | Global default management and project initialization | Global defaults/project creation receiver |
| [settings.js:2432–2619](G:/Projects/creatorcrate/src/routes/settings.js#L2432) | Global categories, global browser default and preview category | Settings receiver |
| [asset-browser-preference-service.js:363–472](G:/Projects/creatorcrate/src/services/asset-browser-preference-service.js#L363) | Resolves effective project browser preference | Preserve read behavior |
| [project-assets-shared.js:298](G:/Projects/creatorcrate/src/routes/project-assets-shared.js#L298) | Builds category/default presentation | Web consumer |
| [workflow-query-service.js:2779](G:/Projects/creatorcrate/src/services/workflow-query-service.js#L2779) | Consumes effective preference | Workflow consumer |
| [generated/authorization.rs:483–513](G:/Projects/creatorcrate/native/creatorcrate-native/src/generated/authorization.rs#L483) | Validates enabled category and destination at output admission | Preserve existing authorization |
| [project-asset-category-sync.js](G:/Projects/creatorcrate/src/static/client/project-asset-category-sync.js) | Synchronizes rendered category consumers | Web integration |

Project initialization is a genuine category-row writer. Its transaction belongs to the creation of a new project, including ownership and root creation. Splitting that transaction into L3 would broaden the assignment into project lifecycle migration.

Global categories are templates. Changing a template is distinct from mutating an existing project's independently owned category rows.

**Recommended boundary:** L3 owns all identified management mutations of existing project categories, including their project browser preference and keyed disabled Add. Preserve project initialization, global settings and unrelated consumers with their current receivers.

---

## E. Current ownership and transaction-boundary analysis

### E1. Enabled Add

[project-asset-category-service.js:351–409](G:/Projects/creatorcrate/src/services/project-asset-category-service.js#L351) performs:

1. Input validation.
2. Project existence and archive checks.
3. Case-insensitive catalogue slug conflict checks.
4. Project directory ownership verification.
5. Directory collision preflight.
6. Calculation of the next display order.
7. Category insertion inside `db.transaction`.
8. Exclusive directory creation inside that transaction.
9. Activity logging after success.

In the native acceptance composition, `createGuarded` additionally encloses the operation in the pending-path writer transaction.

The catalogue insert and filesystem operation are coupled through SQLite writer occupation.

There is another concurrency consideration. The current ordering calculation occurs before `runAdd` begins. Permanent registration must calculate the append position against the authoritative catalogue inside its own transaction. Carrying a previously calculated display order across slow filesystem work would introduce stale-order races.

### E2. Disabled Add

The underlying `add` method supports database-only creation.

The actual keyed route constructs a fresh transaction-scoped service through `scopedCategoryService`, then invokes its synchronous `add` implementation.

[project-asset-category-creation-operations.js:151–215](G:/Projects/creatorcrate/src/services/project-asset-category-creation-operations.js#L151)

The creation orchestrator separates admission and completion:

- Transaction A binds the payload fingerprint.
- Transaction B verifies the operation again and performs domain completion.
- The domain savepoint permits a definitive rejection without retaining partial domain writes.
- Success atomically records the category, stable identity and committed receipt.
- Operational failure rolls completion back, leaving the accepted operation retryable.

[creation-operation-orchestrator.js:657–754](G:/Projects/creatorcrate/src/services/creation-operation-orchestrator.js#L657)

This is substantial business authority. It cannot remain on the migrated category delivery path.

### E3. Enable and disable

[project-asset-category-service.js:449–507](G:/Projects/creatorcrate/src/services/project-asset-category-service.js#L449)

Disable executes a catalogue update and leaves storage untouched.

Enable:

- Requires project ownership.
- Checks the target directory.
- Accepts an existing real directory.
- Exclusively creates a missing directory.
- Updates the category flag.
- Attempts identity-protected cleanup after a failed creation-associated update.

When the directory is missing, native guarded enablement executes its repeated existence check, directory creation and catalogue update inside `writeIfClear`.

Existing-directory enablement currently bypasses that guard. The permanent composition needs exact coordination during validation and registration without treating the directory as newly created.

### E4. Rename, ordering and preferences

[asset-category-repository.js:87–187](G:/Projects/creatorcrate/src/data/asset-category-repository.js#L87) supplies the current update and ordering SQL.

Rename and disable use scoped updates. Their initial business checks occur separately.

Reordering loads the current category set, verifies complete membership, shifts positions and assigns final positions inside a transaction.

The move routes construct their swap outside the repository transaction.

Project preference validation and upsert are currently separated in [asset-browser-preference-service.js:185–205](G:/Projects/creatorcrate/src/services/asset-browser-preference-service.js#L185). The route performs archive rejection separately.

The native receiver must execute each operation's authoritative validation and mutation together.

### E5. Catalogue invariants

The governing project category schema is [001_initial.sql:73–94](G:/Projects/creatorcrate/migrations/001_initial.sql#L73).

Preserve:

- Project-scoped exact category identity.
- `AUTOINCREMENT` category identifiers.
- Project-local `NOCASE` slug uniqueness.
- Nonnegative display order.
- Boolean enabled values.
- Existing deterministic display-order and ID ordering.
- Exact ownership predicates on mutations.

The naming contract is defined in [asset-category-validation.js:15–88](G:/Projects/creatorcrate/src/services/asset-category-validation.js#L15).

It includes trimmed display names of 1–100 JavaScript string units, portable lowercase alphanumeric slug segments, single hyphens, reserved device-name rejection, and rejection of path syntax and other unsafe names.

The current domain slug validator does not impose a new arbitrary slug-length cap. Preserve the existing supported contract and explicitly verify its relationship to native path/specification limits.

The Rust implementation must reproduce JavaScript length and trimming behavior where observable. Counting UTF-8 bytes or Unicode scalar values would alter valid display names.

---

## F. Historical RC-02 Finding 1 analysis

**Confirmed from current source and retained evidence.**

The defective chain is:

```text
Project category Add / missing-directory Enable
    → createGuarded
    → nativePendingPaths.writeIfClear
    → writeIfClearTx.immediate
    → category filesystem calls
    → catalogue mutation / transaction completion
```

Relevant source:

- [project-asset-category-service.js:151–155](G:/Projects/creatorcrate/src/services/project-asset-category-service.js#L151)
- [pending-paths.js:228–257](G:/Projects/creatorcrate/src/native/pending-paths.js#L228)
- [project-storage.js:577–605](G:/Projects/creatorcrate/src/storage/project-storage.js#L577)

The retained [two-connection WAL probe](G:/Projects/creatorcrate/test-results/rc02/wp3-c2b-r1/logs/probe-directory-creation.log) records the following.

| Composition | Operation | Retained result |
|---|---|---|
| Native acceptance | Enable missing directory | Other writer receives `SQLITE_BUSY` during guarded `lstatSync` and `mkdirSync` |
| Native acceptance | Enabled Add | Other writer receives `SQLITE_BUSY` |
| Native acceptance | Disabled Add | No corresponding filesystem dependency |
| Native acceptance | Enable existing directory | Separate behavior without the guarded creation transaction |
| Legacy production control | Enabled Add | Other writer receives `SQLITE_BUSY` |
| Legacy production control | Enable missing directory | Does not exhibit the same outer native guard |

The defect extends beyond `createGuarded`. Removing that wrapper alone leaves ordinary enabled Add's existing transaction around directory creation and removes protection against incompatible native operations.

That would retain the original defect while introducing an authority race.

### Required final disposition

Finding 1 may close **within completed migrated L3 scope** only after:

1. Every migrated category creation and enablement path uses the permanent native boundary.
2. No category writer transaction spans filesystem execution.
3. A separate SQLite writer demonstrably commits while native filesystem execution is delayed.
4. Exact incompatible operations remain protected.
5. Connected application qualification establishes that the outgoing guarded path is unreachable in the migrated composition.

The reachable legacy production defect must remain disclosed until legacy retirement or separately authorized cutover.

---

## G. Reusable native components and permanent operation compositions

### G1. Existing reusable components

All Rust paths below are relative to `native/creatorcrate-native/src/`.

| Component | Existing capability | L3 treatment |
|---|---|---|
| [protocol.rs:919–932](G:/Projects/creatorcrate/native/creatorcrate-native/src/protocol.rs#L919) | Gated category job admission | Extend with typed management operations |
| [category.rs:185–249](G:/Projects/creatorcrate/native/creatorcrate-native/src/category.rs#L185) | Exact category grant and validated request parsing | Reuse pattern |
| [category.rs:303–360](G:/Projects/creatorcrate/native/creatorcrate-native/src/category.rs#L303) | Project, ownership and catalogue binding | Reuse applicable checks |
| [persistence/catalogue.rs:176–310](G:/Projects/creatorcrate/native/creatorcrate-native/src/persistence/catalogue.rs#L176) | Catalogue facts, references and pending deletion | Extend narrowly |
| [jobs/authority.rs:88–211](G:/Projects/creatorcrate/native/creatorcrate-native/src/jobs/authority.rs#L88) | Live storage footprints and issue claims | Reuse |
| [durable/admission.rs:81–178](G:/Projects/creatorcrate/native/creatorcrate-native/src/durable/admission.rs#L81) | Durable effect relationships | Extend for exclusive directory authority |
| [durable/resumable.rs:333–650](G:/Projects/creatorcrate/native/creatorcrate-native/src/durable/resumable.rs#L333) | Intent, admission, issuance and recording | Extend existing operation machinery |
| [filesystem/directory.rs:43–102](G:/Projects/creatorcrate/native/creatorcrate-native/src/filesystem/directory.rs#L43) | Contained directory traversal, creation and emptiness | Extend with exact creation semantics |
| [persistence/registration.rs:235–523](G:/Projects/creatorcrate/native/creatorcrate-native/src/persistence/registration.rs#L235) | Registration rounds, settlement and retry | Reuse with category-specific eligibility |
| [category/settlement.rs:204–477](G:/Projects/creatorcrate/native/creatorcrate-native/src/category/settlement.rs#L204) | Live and recovered writer-owned settlement | Reuse execution pattern |
| [recovery/job.rs:1472–1494](G:/Projects/creatorcrate/native/creatorcrate-native/src/recovery/job.rs#L1472) | Positive identification and recovered native continuation | Extend dispatch |
| [job-delivery.js:735–758](G:/Projects/creatorcrate/src/native/job-delivery.js#L735) | Shared delivery reservation and admission | Reuse |
| [processing-client.js:450–497](G:/Projects/creatorcrate/src/native/processing-client.js#L450) | Connected category job delivery | Extend with bounded typed outcomes |

### G2. Direct catalogue operations

Rename, disable, reorder, move and preference mutation require a direct native business transaction.

```text
Typed request
    → bounded native admission
    → authoritative writer transaction
        → validate project and exact category facts
        → calculate business decision
        → mutate catalogue
        → return authoritative result
    → correlated web delivery
```

No directory lookup, operation workspace, physical recovery pipeline or durable filesystem item is warranted.

For unkeyed direct operations, preserve the existing observable delivery guarantees. Do not silently introduce stronger public idempotency or automatically replay a non-idempotent relative move after an unconfirmed commit.

### G3. Keyed disabled-category creation

Recommended permanent composition:

```text
Authenticated web request and verified creation ticket
    → exact canonical payload and fingerprint
    → typed native ledger admission
    → typed native completion
        → verify generation, owner, scope, operation and fingerprint
        → verify accepted or terminal state
        → validate category and calculate append position
        → insert disabled category
        → insert migration-056 result identity
        → commit creation receipt
    → exact replay or first-commit delivery
```

Preserve the separate admission and completion boundaries. A failed completion must leave a previously accepted operation recoverable.

The existing creation ledger supplies the receipt and stable identity for this operation. A second native filesystem receipt would duplicate authority.

### G4. Enabled Add requiring a new directory

Recommended composition:

```text
Typed gated job
    → reserve existing execution and settlement capacity
    → establish project and original ownership binding
    → record exact category creation intent
    → admit exclusive target effect
    → validate storage and destination outside SQLite
    → exclusively create the direct child
    → record the actual physical outcome
    → register category and receipt atomically
    → settle or authorize precise cleanup
    → release protection and deliver bounded result
```

The catalogue row is created at authoritative registration. Its display order is calculated then.

The admitted intent must preserve enough information to complete or reconcile the operation without the original Node request.

### G5. Enablement of an existing valid directory

Enablement starts with the same exact project/category binding and necessary physical authority.

A valid existing directory:

- Is opened through the contained, no-follow filesystem boundary.
- May contain files.
- Is never represented as newly created.
- Is never eligible for creation rollback.
- Requires authoritative validation of the original category and binding before enabling.

Where no physical mutation is needed, perform the short enablement transaction under the applicable live authority. Avoid creating an artificial physical success or registration round.

If execution discovers a missing directory, establish durable creation admission before issuing `mkdir`.

A race changing the destination between inspection and admission must be resolved through authoritative revalidation. A previously observed absence does not authorize adopting a later occupant as a newly created directory.

### G6. Existing native filesystem capability gap

The current `create_directories` implementation intentionally:

- Creates missing components.
- Accepts existing real directories.
- Accepts a concurrent `EEXIST` followed by successful directory opening.
- Returns a contained root without identifying whether this call created the target.
- Treats ordinary output parent directories as non-durable effects.

See [filesystem/directory.rs:1–80](G:/Projects/creatorcrate/native/creatorcrate-native/src/filesystem/directory.rs#L1).

Those semantics are correct for its existing callers. They are insufficient for exclusive category Add and ownership-sensitive rollback.

Extend the shared filesystem module with a contained, direct-child exclusive creation operation that returns the actual outcome and applicable existing identity evidence. Preserve `create_directories` for its current callers.

Also reproduce the existing case-insensitive physical collision preflight in [project-storage.js:527–543](G:/Projects/creatorcrate/src/storage/project-storage.js#L527). A case-sensitive filesystem may otherwise permit a destination that the existing product refuses.

---

## H. Exact authority and concurrency requirements

Two distinct dimensions must remain protected.

1. **Catalogue authority** covers project identity, category identity, slug uniqueness, enabled state where required, and current membership.
2. **Physical authority** covers the actual storage binding and affected directory relationship.

A category ID cannot establish physical path safety. Path equality cannot establish category identity.

### H1. Required relationships

| Concurrent operations | Required behavior |
|---|---|
| Add different slugs in one project | Both progress independently, append positions determined by registration order |
| Add same project and equivalent slug | One authoritative creation, precise conflict or replay for the other |
| Enabled Add and disabled Add of the same slug | Serialize the incompatible catalogue decision without allowing duplicate ownership |
| Add during unsettled deletion of the same directory | No physical recreation until deletion protection permits it |
| Enable during deletion of the same category | Coordinate the exact category and directory relationship |
| Rename or disable during pending deletion | Preserve compatible catalogue-only work while the row remains valid |
| Reorder during a delayed Add | Reorder operates on the currently committed membership, later Add appends |
| Reorder during deletion | Validate the current full set transactionally, preserve L2 compaction |
| Preference and disable | Serialize the business decisions, preserve stored preference and effective fallback |
| Preference and deletion | Preserve L2's atomic matching-preference reset |
| Generated output and later disable | Existing valid output admission remains valid under WP3-D2 |
| Independent same-project directory operations | Progress independently |
| Independent cross-project work | Progress independently |
| Unrelated database writes during SMB delay | Commit while category filesystem work remains outstanding |

The compatible management behavior is already reflected in [native-category-deletion.test.js:182–210](G:/Projects/creatorcrate/tests/native-category-deletion.test.js#L182).

### H2. Existing durable admission is insufficient for exclusive Add

[durable/admission.rs:129–138](G:/Projects/creatorcrate/native/creatorcrate-native/src/durable/admission.rs#L129) permits certain same-path `Create` relationships while another effect is planned or applied.

That cannot guarantee an exclusive directory creator.

The permanent implementation must distinguish:

- Publishing ordinary output entries.
- Creating an exclusively owned category directory.
- Vacating a directory.
- Introducing work beneath a directory whose creation might require rollback.

The affected directory and dependent descendants require appropriate protection until registration or settlement establishes their disposition.

Avoid broad project grants. Existing project-scoped ordering and preference operations require short database serialization, not an execution lock held across the filesystem job.

### H3. Outgoing callers

The following existing callers need targeted composition verification.

| Caller | Conflict and consequence | Receiver / affected gate |
|---|---|---|
| [asset-processing-service.js:507–519](G:/Projects/creatorcrate/src/services/asset-processing-service.js#L507) and directory creation at lines 808, 2540, 4716 | Existing pending-path checks and subsequent synchronous directory creation could encounter newly admitted category effects | Existing processing migration, A10–A12 |
| [asset-action-service.js:138–139](G:/Projects/creatorcrate/src/services/asset-action-service.js#L138) | Pending-path inspection by outgoing asset actions must recognize relevant directory protection | Asset actions, A11 |
| [auto-rename-service.js:2056](G:/Projects/creatorcrate/src/services/auto-rename-service.js#L2056) | Execution footprint may intersect an unsettled directory | Auto Rename, A11 |
| [asset-scanner.js:494–495](G:/Projects/creatorcrate/src/services/asset-scanner.js#L494) | An unsettled directory must not be treated as authoritative catalogue evidence | Native Scan, A11 |
| [pending-paths.js:78–114](G:/Projects/creatorcrate/src/native/pending-paths.js#L78) | Existing compatibility readers derive protection from persisted pending item paths | L3 must preserve applicable visibility |

These are actual integration surfaces. Their presence alone does not prove an exploitable composition race.

The specific risk is a caller checking protection before admission and performing an incompatible physical action afterwards, without participating in live authority.

**Disposition:** WP2 and WP3 must establish reachability and demonstrate safe interaction for the migrated category paths. If an actual incompatible outgoing caller defeats permanent authority, stop that affected acceptance claim and return the dependency for supervisory disposition. Do not introduce a blanket project lock or automatically commission its migration.

The governing external non-interference assumption remains sufficient. No routine hashes, timestamp sweeps or new physical-identity framework are warranted.

---

## I. Interruption, recovery and registration requirements

### I1. Durable representation decision

The current native schema explicitly limits item effects to:

```text
publish, copy, move, replace, capture, remove
```

See [effects.sql:88–114](G:/Projects/creatorcrate/native/creatorcrate-native/schema/effects.sql#L88) and [persistence/records.rs:57](G:/Projects/creatorcrate/native/creatorcrate-native/src/persistence/records.rs#L57).

Existing operation and item contexts can store bounded versioned domain intent. They can express:

- Operation type and intent version.
- Project and original directory binding.
- Ownership token.
- Category ID for enablement.
- Slug and requested display name where applicable.
- Intended category mutation.

The missing capability is an unambiguous durable **exclusive directory creation effect** with corresponding issue, conflict, outcome, cleanup and recovery semantics.

I recommend approving a narrow extension of the shared effect vocabulary, provisionally `create_directory`.

Use the existing operation, item, pending, state, registration-context, round, permit and receipt records. Avoid a separate category journal or new category recovery tables.

This requires a schema compatibility decision because [persistence/schema.rs:1–39](G:/Projects/creatorcrate/native/creatorcrate-native/src/persistence/schema.rs#L1) currently validates exact schema objects and recognizes only the current and pre-REG-05 shapes.

The approved implementation would have to preserve applicable existing candidate databases, historical records, and the accepted REG-05 upgrade path. Merely changing the fresh schema would be insufficient.

**No schema change is authorized by this report.**

A schema-preserving representation would be acceptable only if supervisory assessment establishes that an existing effect can represent exclusive directory creation truthfully through every current and historical reader. Current source does not establish that. Reusing `publish` simply to avoid the schema decision would conceal a materially different operation.

### I2. Outcome and interruption matrix

| Boundary | Required permanent behavior |
|---|---|
| Failure before admission | No physical creation, no catalogue mutation |
| Operation established, item never admitted | Settle as unissued where authoritative evidence proves it |
| Item admitted, effect not yet issued | Honor exact issue authority, distinguish provable non-execution from uncertainty |
| Exclusive creation definitively refused | Record `not_applied`, preserve occupant, report the accurate reason |
| Creation succeeded, recording delayed | Retain the known outcome and exact protection, retry database recording only |
| Process interrupted after possible creation, before durable outcome | Preserve genuine uncertainty, never infer creator ownership from pathname existence |
| Creation recorded, registration not issued | Recover applicable registration eligibility from authoritative records |
| Registration issued, writer unavailable | Preserve applied effect and pending protection |
| Registration commit uncertain | Reconcile exact receipt and transaction standing before further action |
| Registration committed | Replay authoritative success, preserve directory, finish settlement |
| Authoritative business refusal | Apply the approved refusal and cleanup disposition |
| Cleanup outcome uncertain | Preserve protection and reconcile, never recursively remove or repeat destructive work blindly |
| Historical, malformed or mismatched authority | Preserve evidence, expose accurate unresolved condition |

The accepted L2 distinction between operation admission and item admission must be preserved. The two signals have different recovery meaning.

### I3. Cleanup requirements

Current rollback behavior is grounded in [project-storage.js:546–605](G:/Projects/creatorcrate/src/storage/project-storage.js#L546) and [project-asset-category-service.js:324–339](G:/Projects/creatorcrate/src/services/project-asset-category-service.js#L324).

Permanent cleanup may remove a directory only when all applicable facts are established:

- This operation actually created it.
- The original authorized storage binding remains valid.
- The registration is definitively uncommitted under the approved disposition.
- No authoritative committed receipt requires preserving it.
- The directory remains eligible for empty-only removal.
- Exact live and durable authority permit the action.

A pre-existing directory is never creation compensation.

If a directory contains data, has an unproven occupant, lacks sufficient evidence or cannot safely be accessed, preserve it.

The shared [require_empty](G:/Projects/creatorcrate/native/creatorcrate-native/src/filesystem/directory.rs#L88) mechanism already supports relevant no-follow and emptiness checks.

### I4. REG requirements

| Decision | L3 application |
|---|---|
| REG-01 | Recover transient registration failures automatically, preserve successful physical work, release unnecessary execution resources and surface persistent unresolved conditions accurately |
| REG-02 | Only an authoritative refusing transaction and exact durable refusal evidence establish business refusal |
| REG-03 | Reattempt eligible ambiguous historical registrations only through applicable permanent authority, recognize existing receipts first |
| REG-04 | Infrastructure diagnostics explain current conditions and never authorize destructive action |
| REG-05 | Preserve exact generated-registration identity behavior within its approved scope, do not extend its table to categories without authorization |

[REG-05's decision](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#L204) expressly limits its implementation authority.

Category creation can carry its authoritative newly assigned category identity in the existing registration receipt reply. Keyed disabled Add already has migration-056 identity storage.

No speculative second identity table is justified.

### I5. Refusal versus automatic cleanup

A material distinction remains between the accepted generated-registration refusal policy and category creation compensation.

L2's definitive refusal closes a deletion round and restores captured material through its own approved policy. See [persistence/category.rs:646–679](G:/Projects/creatorcrate/native/creatorcrate-native/src/persistence/category.rs#L646).

L3 creation requires the corresponding disposition for an exclusively created empty directory.

I recommend **automatic protected empty-only compensation following an authoritative terminal business refusal**, with the refusal retained for accurate delivery and recovery. Once compensation is authorized and completed, the operation cannot later be registered as though that directory still existed.

An unresolved infrastructure failure must never enter this branch.

This disposition forms part of the first consequential decision in Section M.

---

## J. Resource and lifecycle requirements

The accepted L2 implementation supplies an appropriate accounting model.

[category.rs:123–182](G:/Projects/creatorcrate/native/creatorcrate-native/src/category.rs#L123) explicitly accounts for specification decoding, operation structures, paths, context copies, ownership, bounded outcome text, settlement continuation and cleanup handover.

L3 should extend that existing model only for demonstrated allocations.

| Allocation | Required treatment |
|---|---|
| Incoming management specification | Existing specification reservation and validated decoding |
| Add and enable intent | Account for retained names, slugs, project binding, domain context and exact claims |
| Directory collision enumeration | Bounded traversal, avoid retaining the entire project directory listing unnecessarily |
| New physical outcome | Typed outcome held through successful recording or protected handover |
| Reorder input | Account for complete ordered IDs and validation state |
| Keyed request | Account for verified claims, fingerprint, intent and bounded receipt/result identity |
| Registration and cleanup | Existing protected writer and settlement capacity |
| Terminal delivery | Existing bounded summary and delivery ownership |
| Recovery | Existing bounded recovery execution and settlement machinery |

A concrete risk is batch reorder. The outgoing implementation builds arrays, a set, dynamic SQL and parameter arrays proportional to category count. The native receiver must demonstrate supported-size handling without introducing an unapproved category-count limit.

Another risk is string-size equivalence. Native path bounds, context bounds and creation-ledger input limits must be checked against the currently supported domain before coding around a newly invented maximum.

Preserve:

- CAP-01 bounded waiting and overload behavior.
- Protected outcome recording and settlement.
- Existing retirement authority and timing.
- The independent writer and applicable bounded read service.
- Release of unnecessary execution capacity during database-only waits.
- Queued-only public cancellation.
- Continued settlement following client disconnect.
- Existing worker failure behavior without automatic restart.

No numerical resource change is proposed.

If an existing supported request cannot fit the approved accounting envelope, return the demonstrated shape, missing capacity and affected gate for approval.

---

## K. Permanent Node web-layer integration and outgoing responsibility retirement

### K1. Necessary Node responsibilities

Retain:

- HTTP routing and authentication.
- CSRF protection.
- Request transport parsing.
- Creation-ticket verification and applicable web identity derivation.
- Typed native request construction.
- Awaiting correlated native outcomes.
- Existing redirects, enhanced response formats and field errors.
- Dialog rendering, focus restoration and consumer synchronization.
- Appropriate activity presentation and logging after authoritative outcomes.

### K2. Business authority to retire from the migrated composition

| Existing responsibility | Required disposition |
|---|---|
| `createGuarded` | Unreachable for migrated category creation |
| Node `runAdd` and exclusive directory creation | Replaced by native Add |
| Node `setEnabled` filesystem branch | Replaced by native enablement |
| Node catalogue-only mutation decisions | Native typed transactions |
| Node `buildMovedOrder` | Native authoritative adjacent movement |
| Node project preference validation and upsert | Native preference mutation |
| `scopedCategoryService` for disabled creation | Removed from migrated execution |
| Node category completion and result-identity insertion | Native atomic completion |
| Node best-effort creation rollback | Native protected settlement |

Ordinary production implementations must remain available under their existing composition until separately authorized retirement.

### K3. The keyed creation integration constraint

[creation-operation-orchestrator.js:715–735](G:/Projects/creatorcrate/src/services/creation-operation-orchestrator.js#L715) explicitly rejects asynchronous adapter completion inside its synchronous SQLite transaction.

[creation-operations.js:218–241](G:/Projects/creatorcrate/src/routes/creation-operations.js#L218) also consumes `orchestrator.deliver()` synchronously.

Calling `await nativeCreate(...)` inside the current adapter would violate both the existing contract and the permanent transaction architecture.

The required permanent integration is a typed asynchronous native delivery path for this creation operation, selected by the migrated composition before entering the outgoing transaction-scoped adapter.

It must preserve current ticket and response behavior without placing a Node SQLite transaction around IPC.

Shared creation infrastructure for unrelated operation types remains outside L3.

### K4. Creation identity and replay

Preserve all current observable distinctions:

- Unkeyed disabled Add returns `428 CREATION_KEY_REQUIRED`.
- Enabled Add remains unkeyed.
- A keyed enabled request is rejected before admission.
- The exact original submitted display name and slug participate in fingerprinting.
- Transport fields, CSRF and `returnTo` do not alter payload identity.
- A mismatched payload cannot claim an accepted or committed operation.
- An owner's historical receipt remains accessible after the project or original category disappears, subject to existing authority.
- A reused ID or slug never substitutes for the original result.
- A first confirmed successful category creation receives its activity handling.
- A replay does not duplicate creation activity.

The current result reader joins category ID, project ID and operation identity. See [project-asset-category-creation-identity.js:43–56](G:/Projects/creatorcrate/src/data/project-asset-category-creation-identity.js#L43).

### K5. Existing result-delivery defect

The worker already contains the `result_reading` refusal in [protocol.rs:1166–1167](G:/Projects/creatorcrate/native/creatorcrate-native/src/protocol.rs#L1166).

The L2 acceptance ledger explicitly retains the one-reader defect for EA-P2B with D3-2 reporting integration.

L3 category responses should follow the existing small category summary pattern in [protocol.rs:457](G:/Projects/creatorcrate/native/creatorcrate-native/src/protocol.rs#L457) and [processing-client.js:477–486](G:/Projects/creatorcrate/src/native/processing-client.js#L477).

They do not require paged generated-output reports.

**No present evidence establishes the outstanding report-reader defect as an L3 prerequisite.** Verify that the completed category delivery remains on the bounded summary path. If that verification fails, return the concrete dependency before claiming application acceptance.

---

## L. Genuine receiving dependencies and their disposition

| Dependency | Required for L3? | Disposition |
|---|---|---|
| Existing shared writer and continuation execution | Yes | Reuse |
| Accepted L2 deletion authority | Yes | Preserve and interoperate |
| Exclusive directory effect and outcome semantics | Yes | Decision and WP2 |
| Category-specific creation-ledger completion | Yes | Decision and WP1 |
| Original project storage binding | Yes for physical operations | Reuse existing authority |
| Protected outcome recording and cleanup | Yes | Extend existing shared paths |
| Bounded category result delivery | Yes | Reuse existing delivery |
| Native project initialization | No | Existing receiver |
| Global category settings transfer | No | Existing receiver |
| Complete generic creation-ledger migration | No | Remaining database ownership |
| EA-P2B and full report delivery | No demonstrated dependency | Remain suspended |
| General recovery lifecycle expansion | No | Existing receiver |
| L4 database lifecycle | No | Reassessment after L3 |
| Asset actions, Scan and Auto Rename | Only if a concrete unsafe interaction is demonstrated | Return affected dependency |
| Application-wide resource and retirement qualification | No | Existing receivers |
| Production activation | No | Remains gated |

The acceptance composition must preserve real safety under its reachable paths. The broader system's uncompleted migration is not itself grounds for withholding bounded L3 acceptance.

---

## M. Consequential decisions requiring user approval

### Decision 1 — Durable exclusive directory creation and compensation

**Recommendation:** Approve a narrow shared durable `create_directory` effect, its necessary schema compatibility work, exact admission semantics and terminal compensation policy.

The accepted design should establish:

- Exclusive direct-child creation.
- Distinct existing-directory enablement.
- Applicable case-insensitive collision behavior.
- Exact protection against competing creators and incompatible descendants.
- A durable distinction between created, refused and uncertain outcomes.
- No adoption of an unproven existing occupant.
- Automatic protected empty-only compensation following authoritative terminal refusal.
- Preservation and truthful recovery when evidence is insufficient.

**Product implication:** A failed category registration may leave a protected unresolved directory when safe cleanup cannot be established. The application must explain that condition accurately. It must never delete an unrelated directory merely to produce a clean-looking failure.

The tradeoff is a narrowly scoped schema compatibility change in exchange for an explicit, truthful effect model. Reusing an existing effect would avoid compatibility work only if its full semantics can be proven equivalent.

### Decision 2 — Native ownership boundary for keyed disabled creation

**Recommendation:** Approve migration of this operation's authoritative ledger admission, completion, receipt interpretation and replay into Rust, with the existing authenticated Node web layer delivering verified claims and canonical fingerprint material through typed asynchronous requests.

Keep generic ticket cryptography, unrelated creation types and unrelated ledger lifecycle responsibilities with their current owners. Existing generic issuance, close and discovery operations may remain during progressive migration only where their transitions continue to coordinate correctly with Rust-owned category completion.

**Product implication:** Users retain the same disabled-category recovery experience, including lost-answer replay, while the category can be created without project storage being available.

The alternative of retaining Node-owned admission and transferring only the domain insert would leave a divided business operation and require additional cross-authority reasoning. I do not recommend it.

### Decisions already settled

No further consequential decision is presently required for:

- The shared writer architecture.
- Existing cancellation and retirement policy.
- General project-level concurrency.
- Existing category naming and membership semantics.
- Global settings scope.
- Existing-directory preservation.
- Ordinary production dormancy.

New limits, new destructive recovery actions or changes in supported request sizes would require separate approval if subsequently demonstrated necessary.

---

## N. Recommended bounded implementation sequence

### DBF-L3-WP1 — Native catalogue management and keyed disabled creation

**Objective:** Complete the database-only category operations and establish authoritative native business transactions reusable by physical registration.

**Prerequisites**

- Supervisory approval of L3 scope.
- Decision 2.
- Verified accepted baseline and applicable existing writer composition.

**Expected implementation area**

- `native/creatorcrate-native/src/category.rs` and narrowly scoped category modules.
- `native/creatorcrate-native/src/persistence/category.rs`
- `native/creatorcrate-native/src/persistence/catalogue.rs`
- Existing writer command, specification and protocol dispatch.
- Relevant creation-ledger SQL semantics currently represented by:
  - `src/data/creation-operation-repository.js`
  - `src/data/project-asset-category-creation-identity.js`
  - `src/services/creation-operation-orchestrator.js`

**Responsibility**

Implement complete typed transactions for:

- Add validation and authoritative append.
- Disabled category creation.
- Rename and disable.
- Complete-set reorder.
- Adjacent movement.
- Project browser preference mutation.
- Keyed admission, completion, refusal and replay.
- Stable result resolution.

Use the existing ledger and migration-056 identity schema.

**Exclusions**

No directory execution, general creation-ledger replacement, application activation, unrelated Settings migration or new schema.

**Documentation**

Update relevant native transaction ownership and creation-identity sections. Record the approved keyed boundary and actual implementation standing.

**Focused verification**

- Typed input rejection and exact project ownership.
- Archived and missing projects.
- Slug conflicts and normalization.
- Display-name Unicode parity.
- Duplicate, missing, foreign and stale reorder IDs.
- Adjacent movement boundaries.
- Preference fallback and deletion interactions.
- Keyed concurrency, replay, mismatch, rejection, lost acknowledgement and deleted-result behavior.
- Disabled creation with inaccessible storage.

**Independent review criteria**

Prove that the native transaction owns each business decision, supported requests remain representable and no directory dependency or cross-IPC transaction has entered catalogue-only operations.

**Completion condition**

Database-only category operations and keyed transitions independently pass their focused native verification.

**Stop conditions**

Return unsupported ledger equivalence, new schema needs, missing identity authority, unsafe resource bounds or an unavoidable transaction split.

**Receivers**

WP2 receives reusable category registration decisions. WP3 receives the approved typed operation and outcome contracts.

---

### DBF-L3-WP2 — Durable directory creation, enablement and settlement

**Objective:** Complete the physical category-management path and permanently receive Finding 1 at the implementation level.

**Prerequisites**

- WP1 business semantics.
- Decision 1, including any approved schema compatibility change.
- Existing accepted L2 and shared continuation mechanisms.

**Expected implementation area**

- `native/creatorcrate-native/schema/effects.sql`, only within approved scope.
- `src/persistence/schema.rs`
- `src/persistence/records.rs`
- `src/persistence/registration.rs`
- `src/persistence/category.rs`
- `src/filesystem/directory.rs`
- `src/durable/admission.rs`
- `src/durable/resumable.rs`
- `src/jobs/authority.rs`
- `src/category.rs`
- `src/category/settlement.rs`
- `src/recovery/job.rs`
- Applicable shared cleanup, recovery projection and protocol dispatch.

These `src/` paths are under `native/creatorcrate-native/`.

**Responsibility**

- Exclusive category directory creation.
- Existing valid directory enablement.
- Exact owner and catalogue binding.
- Physical intent, admission and actual outcome recording.
- Writer-owned registration and receipt.
- Live and recovered settlement.
- Protected cleanup and accurate unresolved presentation.
- Applicable allocation accounting.
- Precise conflict relationships with accepted deletion.

**Exclusions**

No general filesystem overhaul, generated-output digest change, new scheduler, new worker lifecycle, broad L2 requalification or unrelated migration.

**Documentation**

Record the approved effect semantics, schema compatibility if applicable, exact recovery and compensation contract, and physical authority relationships.

**Focused verification**

Use actual native mechanisms with deterministic injection around admission, issue, creation, recording, registration, receipt confirmation, cleanup and retirement.

Require a delayed-filesystem test where an independent SQLite writer commits before the filesystem operation is released.

**Independent review criteria**

Specifically inspect death windows, uncertain commitment, destination ownership, same-path conflict semantics, compensation authorization, generic operation isolation, resource handover and L2 non-regression.

**Completion condition**

All physical paths perform filesystem work outside SQLite writer transactions, recover from applicable interruption boundaries, and preserve independent work.

**Stop conditions**

Return any need for unapproved persistent evidence, unsupported schema transitions, a new resource policy, an unsafe outgoing integration or an unresolved destructive-action predicate.

**Receiver**

WP3 receives bounded permanent category-management outcomes. Qualification receives the reviewed worker and interruption scenarios.

---

### DBF-L3-WP3 — Connected Node integration and outgoing responsibility retirement

**Objective:** Deliver native category management through the actual application while retaining ordinary production behavior.

**Prerequisites**

WP1 and WP2 independently reviewed and their required corrections accepted.

**Expected implementation area**

- `src/app.js`
- `src/native/processing-client.js`
- `src/native/job-delivery.js`, only if genuinely required.
- `src/routes/project-asset-category-management.js`
- `src/routes/creation-operations.js`
- `src/services/project-asset-category-service.js`
- `src/services/project-asset-category-creation-operations.js`
- `src/services/asset-browser-preference-service.js`
- Applicable `src/native/recovery.js` projections.
- Existing client and templates only where necessary to preserve the response contract.

**Responsibility**

- Compose native category authority only in the isolated migrated application.
- Await native execution without a blocking compatibility bridge.
- Route all alternate management mutations through native authority.
- Preserve existing error codes, redirects, field errors, activity semantics and recovery presentation.
- Remove migrated reachability of guarded Node category creation, synchronous ledger completion and Node rollback.

**Exclusions**

No ordinary production activation, broader Node backend improvement, UI redesign or general result-delivery revision.

**Documentation**

Update actual application composition, category-management responsibilities, deployment qualification behavior and remaining legacy defect disclosure.

**Focused verification**

- Real worker and Express application.
- Enhanced and ordinary submission paths.
- Exact category identity, defaults and ordering.
- Disabled Add recovery.
- Native worker failure and disconnect.
- No fallback to legacy category mutation.
- Ordinary production dormancy.

**Independent review criteria**

Trace every applicable HTTP and creation operation to its authoritative transaction. Check for hidden synchronous adapter execution, alternate mutation bypasses and incorrect response translation.

**Completion condition**

Connected migrated behavior passes focused verification and ordinary production remains unchanged.

**Stop conditions**

Return actual asynchronous delivery incompatibilities, affected outstanding receiver defects or product behavior changes requiring approval.

**Receiver**

DBF-L3-QUAL-01 and final independent cumulative L3 review.

---

### DBF-L3-QUAL-01 — Cumulative technical and browser qualification

Qualification uses the reviewed implementation without introducing additional architecture.

Required:

- Representative local native execution.
- Actual SMB directory creation and enablement.
- Connected application using the reviewed worker.
- Controlled fault injection and real-worker interruptions.
- Rendered-browser acceptance.
- Independent final review.
- Explicit Finding 1 disposition.
- Formal user acceptance.

Corrections discovered during qualification must be separately tracked and reviewed within their affected scope.

---

## O. Acceptance matrix — A01 through A18

| ID | Required observable behavior | Evidence and environment | Receiver / limitation |
|---|---|---|---|
| A01 | Add, rename, enable, disable and reorder preserve product semantics | Native catalogue assertions and actual HTTP/browser actions | WP1–3, QUAL |
| A02 | Exact project/category identity, order, preferences and alternate moves remain valid | Foreign-ID rejection, complete-set tests, preference rows and rendered order | WP1, WP3 |
| A03 | Keyed disabled Add creates exactly once without storage access | Ledger admission, receipt, identity, replay and unavailable-storage tests | WP1, QUAL |
| A04 | Add refuses an existing directory while enablement accepts a valid one | Existing files preserved, correct enabled flag, no false creation outcome | WP2, actual SMB |
| A05 | Consequential physical effects have durable intent and truthful outcomes | Observe operation/item state before issue and after physical result | WP2 |
| A06 | Failed registration and interruptions preserve safe material and authority | Fault injection, restart, original binding, receipt and cleanup evidence | WP2, QUAL |
| A07 | Database-only retry never repeats successful directory creation | Count physical issues and inject recording/registration failures | WP2 |
| A08 | Exact receipt establishes committed success and identity | Lost acknowledgement, replay, missing or contradictory evidence | WP1, WP2 |
| A09 | Unrelated SQLite writer commits while category filesystem work is delayed | Independent connection and real-worker synchronization evidence | WP2, QUAL; Finding 1 |
| A10 | Independent eligible same-project and cross-project work progresses | Overlapping job records and observable completion before release | WP2, WP3, QUAL |
| A11 | Only incompatible target, ancestor, descendant or catalogue operations conflict | Both admission orders, precise refusals and preserved unaffected work | WP2; outgoing caller verification |
| A12 | Accepted deletion and new management safely coexist | Pending deletion, absent directory, category reference, preference and compaction cases | WP2, WP3 |
| A13 | Migrated application cannot invoke outgoing category business mutations | Connected execution traces and focused negative assertions | WP3 |
| A14 | Necessary asynchronous Node delivery preserves web behavior | Enhanced JSON, normal redirects, errors, focus, activity and recovery | WP3, browser |
| A15 | Ordinary production remains dormant | Ordinary fixture, startup and category actions without native activation | WP3, QUAL |
| A16 | Real local and SMB creation and enablement succeed safely | Verified CIFS mount, local SQLite, final directory and catalogue evidence | QUAL; image preflight |
| A17 | Actual rendered category-management workflows pass | Browser observations, correlated evidence, final DB and storage inspection | QUAL; compliant browser required |
| A18 | Focused regressions and independent reviews pass | Reviewed source diff, retained results, corrections and final review | Each WP and cumulative L3 |

No criterion is presently claimed passed by L3.

A09 must be an explicit release condition for Finding 1. Functional category success alone cannot establish it.

---

## P. Real-worker and representative SMB qualification plan

### P1. Reusable infrastructure

Existing relevant test sources include:

- [project-asset-category-service.test.js](G:/Projects/creatorcrate/tests/project-asset-category-service.test.js)
- [asset-category-repository.test.js](G:/Projects/creatorcrate/tests/asset-category-repository.test.js)
- [project-disabled-category-creation-http.test.js](G:/Projects/creatorcrate/tests/project-disabled-category-creation-http.test.js)
- [project-asset-category-creation-identity-migration.test.js](G:/Projects/creatorcrate/tests/project-asset-category-creation-identity-migration.test.js)
- [native-category-deletion.test.js](G:/Projects/creatorcrate/tests/native-category-deletion.test.js)
- [project-asset-category-sync.test.js](G:/Projects/creatorcrate/tests/project-asset-category-sync.test.js)
- [project-disabled-category-creation.spec.js](G:/Projects/creatorcrate/tests/browser/project-disabled-category-creation.spec.js)
- [category.rs](G:/Projects/creatorcrate/native/creatorcrate-native/src/category.rs) and [category/tests/recovered.rs](G:/Projects/creatorcrate/native/creatorcrate-native/src/category/tests/recovered.rs).

Reuse their behavioral contracts and fixture patterns. Preserve historical evidence separately from new verification.

### P2. Existing qualification images

The retained [L2 qualification report](G:/Projects/creatorcrate/test-results/dbf/l2-qual-01/report.md#L36) and [handoff](G:/Projects/creatorcrate/test-results/dbf/l2-qual-01/handoff.md#L11) establish historical suitability.

| Image | Retained identity | Assessment |
|---|---|---|
| `cc-dbfl2q-app:qual` | `sha256:675db4cb15371efb237ef9182e5104895de4761d682b2b6cec95627fef50ace8` | Useful application runtime baseline, contains the historical C2 worker and sources |
| `cc-dbfl2q-samba:qual` | `sha256:3e4d4e92abe226bac01bf52f7148b7e6855119b026a12336208ebe4adc736d05` | Suitable candidate for representative SMB qualification |

The retained application image used Node 24.19.0, locked Linux `better-sqlite3`, Express and Sharp dependencies, and a glibc debug qualification worker.

It cannot independently qualify L3 while still running its old application and worker.

The retained SMB qualification used actual CIFS 3.1.1 storage. SQLite remained on local storage for representative operation testing.

**Current image presence and runtime suitability remain unverified.** No Docker commands were executed.

### P3. Required later preflight

Before execution:

1. Verify image presence, digest, architecture and historical provenance.
2. Verify the intended L3 application source, reviewed worker, migration set and dependency compatibility.
3. Establish an authorized way to run those reviewed artifacts using the available runtime.
4. Verify disposable environment ownership, project-local evidence storage and cleanup authority.
5. Confirm the actual mounted share, protocol, permissions and representative filesystem behavior.
6. Confirm local SQLite independently from the SMB directory root.
7. Preserve accepted binaries and historical qualification evidence.

If the historical runtime cannot deliver the reviewed candidate, return the required build or environment authorization.

### P4. Technical suites

**Local component and real-worker suite**

- Normal enabled Add with initial and populated catalogues.
- Disabled Add without project storage.
- Exact duplicate slug, physical case collision, existing directory, file, symbolic link and invalid slug.
- Existing nonempty directory enablement.
- Missing-directory enablement.
- Archive and ownership changes.
- Preference, ordering and alternate moves.
- Delayed physical execution and parallel writer progress.
- Pending deletion in both admission orders.

**Controlled settlement suite**

Inject failures around:

- Operation establishment.
- Item admission.
- Physical issue.
- Outcome recording.
- Registration issue.
- Business transaction completion.
- Commit acknowledgement.
- Cleanup issue and recording.
- Connected retirement.

Correlate exact operation ID, generation, ordinal, round, permit, receipt and filesystem state wherever applicable.

**Actual interruption suite**

Use later authorized real-worker termination at observable durable states where practical. Distinguish those tests from prepared database states and component-injected outcomes.

Do not claim a narrow crash interval was reached merely because an operation had been admitted. The retained L2 admission erratum makes this distinction particularly important.

**Actual SMB suite**

Exercise normal creation, exclusive collision, existing-directory enablement with preserved contents, missing-directory enablement, failure handling and representative simultaneous independent work.

Where the actual share does not support a particular link or identity behavior, record that limitation and retain separate local coverage. A simulated filesystem cannot satisfy A16.

---

## Q. Actual rendered-browser acceptance plan

### Q1. Preflight

Before any browser interaction, the later browser agent must verify:

- Actual browser navigation, form interaction and screenshot capabilities.
- Project-local storage for screenshots, traces, downloads and other browser-generated artifacts.
- The exact screenshot destination.
- Existing and new fixture ownership.
- Application composition and worker identity.
- Correlation between browser actions, project IDs, category IDs and operation identities.
- Authority to stop and remove the disposable environment after verification.

The L2 evidence records a prior browser-tool external screenshot limitation. It is a known preflight risk, not an approved L3 storage exception.

If the browser cannot comply, stop before the affected interaction. Do not collect screenshots elsewhere and copy them afterwards.

### Q2. Actual application surface

The management UI is the **Manage Categories** dialog on:

`/projects/:projectId/assets`

It is also directly addressable through:

`/projects/:projectId/assets?manage_categories=1`

Verified sources:

- [projects/assets.njk:66–67](G:/Projects/creatorcrate/src/views/projects/assets.njk#L66)
- [projects/assets.njk:1308–1312](G:/Projects/creatorcrate/src/views/projects/assets.njk#L1308)
- [project-asset-category-management.njk](G:/Projects/creatorcrate/src/views/partials/project-asset-category-management.njk)
- [asset-browser-preference.njk](G:/Projects/creatorcrate/src/views/partials/asset-browser-preference.njk)
- [app-dialogs.js:966–1288](G:/Projects/creatorcrate/src/static/client/app-dialogs.js#L966)
- [category-reorder.js:327](G:/Projects/creatorcrate/src/static/client/category-reorder.js#L327)

The relevant management controls include the Add form, display name, directory slug, Enabled switch, Save name, individual category enabled switches, reorder handles, default-category selection and Delete.

### Q3. Proposed disposable fixtures

These are planned fixture aliases. The later qualification must record actual generated IDs.

| Fixture | Initial state |
|---|---|
| P-A | Mutable, owned local project with several enabled and disabled categories |
| P-B | Independent mutable project |
| P-C | Archived project |
| P-D | Mutable project with deliberately unavailable category storage |
| P-S | Mutable project with actual SMB storage and local SQLite |
| P-R | Disposable project containing identified interrupted operations |
| P-O | Ordinary production-composition fixture |

For every browser scenario preserve a project-local screenshot at the meaningful visible result where supported, or an approved equivalent browser observation, plus separately recorded technical evidence.

### Q4. Page-by-page sequence

| Scenario | Browser action and visible expectation | Separate authoritative verification |
|---|---|---|
| B01 — P-A Assets | Open Manage Categories from Assets, verify existing names, slugs, switches and order | Match current rows and directories |
| B02 — P-A enabled Add | Enter `Photography` / `photography`, leave Enabled on, click Add | One enabled row appended, one new directory, committed operation and receipt |
| B03 — P-A disabled Add | Enter `Drafts` / `drafts`, switch Enabled off, click Add | One disabled row, one keyed receipt and identity, no new directory |
| B04 — P-A lost answer | Use the existing lost-answer browser scenario, retry the preserved Add draft | Same operation and category identity, no duplicate row or activity |
| B05 — P-A conflict | Submit an already occupied slug with a new name | Field-level refusal, draft retained, no extra row or storage mutation |
| B06 — P-D unavailable storage | Add a disabled category, then attempt enabled creation | Disabled Add succeeds, physical request fails truthfully, no false enabled row |
| B07 — P-A existing folder | Enable a disabled category whose real folder contains a sentinel file | Enabled switch reflects success, original contents preserved, no creation compensation authority |
| B08 — P-A missing folder | Enable a disabled category without its folder | One directory created, existing category ID retained, enabled flag committed |
| B09 — P-A disable | Turn off an enabled category holding existing content | Disabled state persists, directory and content remain |
| B10 — P-A rename | Edit display name and click Save name | New name persists, slug, ID and directory remain unchanged |
| B11 — P-A ordering | Drag a reorder handle, then exercise keyboard movement such as ArrowUp or End | Rendered order survives reopening, contiguous catalogue order, no storage mutation |
| B12 — P-A preferences | Choose an enabled category as Default category, reopen Assets without filters, then disable that category | Stored preference and effective fallback agree with current rules |
| B13 — P-A deletion interaction | Delete an eligible empty category after changing order and preference | Accepted L2 deletion behavior, matching preference reset, order compacted |
| B14 — P-C archived | Open Manage Categories | Read-only notice and unavailable mutation controls, no changes |
| B15 — P-A and P-B concurrency | Delay an identified Add, perform another independent management action in P-A and one in P-B | Both complete while the first remains delayed, with correlated operation evidence |
| B16 — P-S SMB | Repeat enabled Add, existing-directory enablement and disabled creation | Actual share reflects exactly the corresponding physical changes |
| B17 — P-R creation recovery | Visit `/creation-operations/recovery` for the owner and exercise the permitted operation recovery flow | Correct unresolved/terminal status, original operation identity preserved |
| B18 — P-R Recovery Details | Open Recovery Details on Assets and use available safe actions for interrupted native creation | Accurate explanation, correct registration standing, protected material preserved or safely settled |
| B19 — P-O ordinary application | Perform representative Add, enable, disable, preference and rename operations | Ordinary behavior preserved, no native activation |

Also exercise ordinary form submission wherever the current template provides it and verify the legacy management-entry redirect.

The move-up/move-down endpoints require connected technical testing even if the current rendered controls use batch reorder. Do not invent browser controls to demonstrate endpoint coverage.

The existing browser specification already establishes useful scenarios for lost-answer replay, genuine conflicts and enabled/disabled Add at [project-disabled-category-creation.spec.js:106–206](G:/Projects/creatorcrate/tests/browser/project-disabled-category-creation.spec.js#L106).

### Q5. Evidence and teardown

For each scenario distinguish:

- What the browser agent actually observed.
- What database inspection established.
- What filesystem inspection established.
- Whether a failure or interruption was naturally observed, injected or prepared.

Before removing the disposable environment, verify final category rows, order, preferences, keyed identities, receipts, unresolved protections and all relevant directories and sentinel files.

Routine functional acceptance can be completed by an authorized fresh browser-capable agent. Consequential product decisions, subjective usability or appearance judgments where needed, and formal L3 acceptance remain with the user.

---

## R. Necessary governing-document updates

No new governance framework or README change is proposed.

| Document | Relevant section | Required update | Package |
|---|---|---|---|
| [ARCHITECTURE.md:3696](G:/Projects/creatorcrate/ARCHITECTURE.md#L3696) | Disabled Project category creation | Distinguish migrated native ledger completion from outgoing scoped Node execution | WP1 / WP3 |
| [ARCHITECTURE.md:4764–4812](G:/Projects/creatorcrate/ARCHITECTURE.md#L4764) | Category storage and known database-blocking defect | Document exclusive creation, enablement, registration, cleanup and remaining legacy reachability | WP2 / WP3 |
| [NATIVE-ARCHITECTURE.md:271](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE.md#L271) | Database ownership and transactions | Record actual native category business ownership and remaining web boundary | WP1 |
| [NATIVE-ARCHITECTURE.md:306](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE.md#L306) | Durable effects and recovery | Record approved directory effect, evidence, registration and compensation behavior | WP2 |
| [NATIVE-ARCHITECTURE-DECISIONS.md](G:/Projects/creatorcrate/docs/native/NATIVE-ARCHITECTURE-DECISIONS.md) | Applicable operative decisions | Record only explicitly approved L3 decisions, preserving prior wording and scope | WP1 / WP2 |
| [DEPLOYMENT.md:150](G:/Projects/creatorcrate/docs/native/DEPLOYMENT.md#L150) | Isolated recovery acceptance composition | Replace obsolete guarded-creation description with actual dormant L3 composition | WP3 |
| [NATIVE-MIGRATION-ROADMAP.md:64–103](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-ROADMAP.md#L64) | L3 and checkpoint sequence | Update implementation and acceptance standing, preserve cumulative prerequisites | Implementation / closeout |
| [NATIVE-MIGRATION-PROGRESS.md:1005–1031](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-PROGRESS.md#L1005) | DBF status and findings | Record package evidence, independent reviews and explicit Finding 1 disposition | Each package / closeout |
| [NATIVE-MIGRATION-PROGRESS.md:2024](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-PROGRESS.md#L2024) | L2 checkpoint standing | Reconcile the historical publication status with the reported checkpoint | Next relevant authorized documentation update |

Preserve all retained historical evidence in its original form. Add subsequent dispositions without rewriting earlier review outcomes.

---

## S. Outstanding receiving responsibility preservation

The authoritative carry-forward list is recorded at [NATIVE-MIGRATION-PROGRESS.md:2021](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-PROGRESS.md#L2021).

### S1. Direct L3 relationships

| Responsibility | L3 disposition |
|---|---|
| RC-02 Finding 1 | Direct receiver, requires explicit final disposition |
| RC-02 Findings 2 and 3 | Closed within L2, preserve |
| RC-02 Finding 4 | Apply correct classification to every new L3 writer, wider closure remains assigned |
| RC-02 Finding 5 | Apply protected physical settlement to L3, wider closure remains assigned |
| REG-01–REG-04 | Apply relevant registration and recovery policy |
| REG-05 | Preserve existing approved scope |
| Persistent physical settlement | Receive applicable category operations only |
| Structural resource and specification accounting | Demonstrate L3 allocation coverage |
| Conflict-scoped authority fairness | Preserve and test applicable category interactions |
| D3-2 result delivery | Reuse bounded summary delivery, retain report obligations |

### S2. Existing receivers retained unchanged

- Remaining L1 application integration and Package 1 acceptance.
- EA-P2B suspension.
- D3-2 result consumption and delivery, including the existing one-reader defect.
- EA-01 and EA-02 application acceptance.
- EA-16R application verification.
- Remaining generated-operation integration.
- EW and CODEC-01.
- Mixed-workload codec acceptance and F2 cutover.
- Retirement of incompatible synchronous Archive, Watermark and recovery callers.
- Wider persistent settlement, resource accounting and process supervision.
- Complete REG-01 through REG-05 obligations.
- WP1-F1 adopted-legacy reconciliation.
- D2-HIST01 and D2-HIST03.
- Automatic and historical recovery responsibilities.
- Existing-install non-removable Recovery Report acceptance.
- Workflow Prompt cases 45, 48, 51 and 64.
- Application-wide RS-01 and RET-01 qualification.
- Wider RC-02 Findings 4 and 5.
- The cumulative post-L3 checkpoint.
- L4 database lifecycle and remaining database ownership.
- Paired-grant retirement.
- Filesystem and asset actions.
- Native Scan and catalogue reconciliation.
- Production packaging and deployment qualification.
- Legacy backend retirement.

The partial dispositions of **AR-01, AP-09, R7, REG-01, E2C1, E2C2 and E2** remain unchanged.

RC-02-WP3-C2B and DBF-L1a remain historically unaccepted.

L3 must meet the applicable obligations of the components it introduces. It does not acquire authority to certify their wider application implementations.

---

## T. Proposed L3 checkpoint disposition

### T1. Original cumulative checkpoint

**Prerequisites will remain unsatisfied after L3 alone.**

The governing text in [NATIVE-MIGRATION-ROADMAP.md:101–103](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-ROADMAP.md#L101) requires applicable L0 through L3 completion, relevant acceptance gates, manual acceptance, historical dispositions and independent cumulative review.

The L2-SEQ adjustment changes sequencing. It expressly preserves the cumulative checkpoint prerequisites.

Remaining L1 integration is suspended. L1 Package 1 remains unaccepted according to the current progress ledger. The wider report-delivery and historical obligations remain assigned.

The historical C2B-R1 Node results also require their appropriate disposition. The retained record identifies one failure and leaves the second unidentified at [NATIVE-MIGRATION-PROGRESS.md:1031](G:/Projects/creatorcrate/docs/native/NATIVE-MIGRATION-PROGRESS.md#L1031). Do not infer an identity for the missing failure or silently certify those results.

### T2. Recommended additional checkpoint

Following formal L3 acceptance, establish a separately approved **DBF-L3-CHECKPOINT-01**.

Its purpose would be to preserve the accepted category-management development candidate while leaving the original cumulative checkpoint open.

Required prerequisites:

1. Formal user acceptance of completed L3.
2. Explicit final disposition of RC-02 Finding 1 within migrated scope.
3. Reviewed correction of all blocking L3 findings.
4. Passed applicable technical, SMB, connected and rendered-browser qualification.
5. Accurate governing documentation, including reachable legacy defects.
6. Accurate outstanding and partial receiver assignments.
7. Preservation of historical candidate and qualification evidence.
8. Accounting for intended committed paths and any legitimate intervening development.
9. Independent final review of the precise proposed checkpoint contents.
10. Verification that no accidental evidence, binaries, temporary data or unrelated changes enter the checkpoint.
11. Separate explicit commit authorization.
12. Separate explicit push authorization.
13. Post-publication verification of commit, tree, clean index, clean working tree, live remote alignment and zero divergence.

This checkpoint would require neither native production activation nor a claim of complete L1–L3 acceptance.

It must not initiate L4 automatically.

---

## U. Blockers, uncertainties and procedural disclosures

### U1. Material implementation decisions

Two decisions require supervisory assessment and explicit user approval:

1. Durable exclusive directory creation, schema compatibility and terminal compensation.
2. Native keyed creation-ledger ownership and asynchronous web integration.

### U2. Verification deferred to authorized implementation

The following remain deliberately unproven:

- Actual feasibility of the proposed schema transition against every supported candidate shape.
- Complete native parity for creation-ledger historical and timeline cases.
- Maximum supported reorder and specification allocation fit.
- Exact overlap behavior of outgoing synchronous callers.
- Real-worker interruption windows.
- Current Docker image presence and runtime suitability.
- Browser tool compliance with project-only artifact storage.
- Actual SMB behavior of the completed implementation.
- Live remote state.

No additional L2 qualification is requested.

### U3. Procedural disclosures

- The complete supplied pasted assignment was read from its exact local path.
- `AGENTS.md` was read before substantive repository inspection.
- Inspection used the assignment, repository sources and retained project-local evidence.
- No external memory or previous conversation was used as governing evidence.
- The requested read-only restriction precluded memory writes.
- `test-results/tmp/` was absent. The existing project-local `test-results/` directory was used for `TEMP` and `TMP`.
- PowerShell repeatedly emitted an `InitializeDefaultDrives` filesystem-provider warning. The project and requested attachment remained accessible.
- Several initial searches referenced nonexistent candidate paths or unsupported wildcard positions. Subsequent repository searches identified the actual source locations.
- No subagents, builds, tests, applications, browsers, Docker operations, downloads, Git mutations or external artifact access were performed.
- No planning report file, script, temporary directory or project artifact was created.

---

## V. Closing repository preservation verification

Closing read-only Git inspection reproduced the opening state.

| Property | Closing verification |
|---|---|
| Branch | `main` |
| HEAD | `6de67e7d3b03767cf7dba51595ff88f501c0a41e` |
| Parent | `8072b6e1ee6c7059eae87d14d800dd2bf2df9a81` |
| Tree | `c1878891345e2d6f2c8d9c6fac030102149a36f2` |
| Index SHA-256 | `3048ACB45E63A1E40A91B62EAD19FF733BC87703DD237D9020F8B4CD3C959028` |
| Working tree | Clean |
| Staging area | Clean |
| Untracked files | None reported |
| Local tracking divergence | 0 / 0 |
| Checkpoint path count | 35, unchanged |

**Repository preservation verified.**

---

**Final disposition — DBF-L3-P0 planning complete.**

Return the three-package implementation proposal and the two consequential decisions to the orchestrator for supervisory assessment and explicit user approval.

Finding 1 remains open. L2 remains accepted. EA-P2B remains suspended. The cumulative checkpoint remains mandatory.

**Stopped at the requested read-only planning boundary.**