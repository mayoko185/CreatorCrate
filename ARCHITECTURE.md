# CreatorCrate Architecture

## 1. Purpose and scope

This document describes how CreatorCrate is built: what the major parts are,
why they exist, how they interact, and which rules must hold when the system
changes. It is written for contributors who need to decide **where new
behavior belongs** and **which boundaries they must not cross**.

It is not an installation, configuration, or operations guide. Environment
variables, Docker Compose, persistent-storage layout, security posture for
operators, and day-to-day commands are documented in [README.md](README.md)
and are deliberately not repeated here.

**Current standing (MR-WP1, 2026-12-21; supersedes the conflicting
statements of this section, which are kept as history).** The default Docker
deployment is Rust-led (DBF-L4-WP2B, accepted). CreatorCrate Core, the bundled
`creatorcrate-native-worker --serve`, is PID 1. It owns installation
ownership, native authentication and authorization, the application database
lifecycle (initialization, migrations, generation, connection retirement,
startup and shutdown) and native Backup and Restore. DBF-L4 is accepted and
published as `79069f6a`. Core launches CreatorCrate Web, the Node.js
application this document mostly describes, as its child. The statements
below that "everything runs in Node.js", that "no native Rust component is
part of" the production application and that "no database responsibility has
been migrated" are therefore historical. Web still owns presentation and
routes. It also still performs most business transactions and direct database
reads and writes, Scan, asset, directory, project and category actions, Auto
Rename, Convert, and the synchronous Archive and Watermark bodies. The L1
execution engine, native category operations (L2, L3), native Archive and
Watermark registration and the shared filesystem and recovery implementations
remain dormant. The current standing of every responsibility, the remaining
sequence and the authoritative outstanding-receiver register are in the
[roadmap](docs/native/NATIVE-MIGRATION-ROADMAP.md#post-l4-standing-and-remaining-sequence-mr-wp1).
The product composition and versions are described in
[§2](#product-composition-and-versions). MR-WP1, which recorded this standing
and introduced product and component versioning, is formally accepted:
ACCEPTED WITH ASSIGNED RECEIVERS, after the final independent review MR-WP1-R2
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-wp1-checkpoint-01-prep--formal-acceptance-and-checkpoint-preparation)).
Its development checkpoint is prepared but not yet committed or published.
*Subsequent standing (MR-0A-WP1):* that checkpoint, MR-WP1-CHECKPOINT-01, is
committed as `682f4de8` and published to `origin/main`
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-0a-wp1--historical-reference-custody-and-confirmed-legacy-retirement)).
*Subsequent standing (MR-0A-CLOSE-01):* Stage 0A, described below, is formally
accepted: ACCEPTED WITH ASSIGNED RECEIVERS
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-0a-close-01--formal-stage-0a-acceptance-and-documentation-closeout)).
*Subsequent standing (MR-2-WP1; implemented, uncommitted, not accepted):* Core
also answers the catalogue reads behind the Projects, Project Assets, Asset
Library, Release Manage Assets and asset picker views
([§6](#authoritative-catalogue-reads)). Web keeps the other business
transactions and the reads they need. *(Since formally accepted, with
MR-2-WP1-C1 and MR-2-WP1-MAN-01; uncommitted.)*
*Subsequent standing (MR-2-WP2; implemented, uncommitted, not accepted):*
Settings lists Backups without validating them, and a Backup is verified only
on request ([§15](#native-backup-owner-connected-composition)). *(Since formally
accepted; uncommitted.)*
*Subsequent standing (MR-2-WP3; implemented, uncommitted, not accepted):* Core
also decides and writes project archiving, tags and Project options
([§6](#authoritative-catalogue-changes)). *(Since formally accepted, with
MR-2-WP3-MAN-01; uncommitted.)*
*Subsequent standing (MR-2-WP4; implemented, uncommitted, not accepted):* Core
also reads the application's settings for each request and decides and writes
their changes: saved page defaults, preferences, default asset categories, and
the image rebuild a changed setting needs
([§6](#application-settings-of-a-request)). *(Since formally accepted, with
MR-2-WP4-MAN-01; uncommitted.)*
*Subsequent standing (MR-2-WP5; implemented, uncommitted, not accepted):* Core
also reads and changes the processing configuration: presets with their keyed
creation and import, Watermark scale maps, the default Watermark and the
Watermark catalogue ([§6](#processing-configuration)). What goes with a
Watermark's file, and processing itself, stay in Node.
*(Since formally accepted, with MR-2-WP5-MAN-01 and MR-2-WP5-C1; uncommitted.)*
*Subsequent standing (MR-2-WP6A; accepted, uncommitted):* Core
also reads the Books and Chapters of the Notes with what each Book holds, and
decides and writes their changes: titles, deletion, the three orders, and the
keyed creation of a Book without a cover and of a Chapter
([§6](#books-chapters-and-their-contents)). Pages, a Book's preview settings,
export and import, and a Book saved with an uploaded cover stay in Node.
*Subsequent standing (MR-2-WP6B; accepted, uncommitted):* Core
also reads and changes the Pages: saves with their revisions, restoring one,
moves, every order, deletion with Undo, a project's related notes, and both
keyed Page creations
([§6](#pages-revisions-and-deletion-with-undo)). A Book's preview settings,
export and import, and a Book saved with an uploaded cover stay in Node.
*Subsequent standing (MR-2-WP6C; accepted, uncommitted):* Core
also reads and changes what a Book previews, together with the Book Defaults
form; selects and clears a Book's cover where the database alone decides it;
reads the Books of an export; and imports an archive that needs no file
([§6](#previews-covers-and-whole-books)). What reads or stores the file of a
cover stays in Node.

*Subsequent standing (MR-2-WP7; accepted, uncommitted):* Core
also reads and changes Releases, their assets, signatures and Social
Preparation, reads what the Dashboard and the Calendar show of them, and itself
verifies the capability a Posting Helper presents
([§6](#releases-signatures-and-social-preparation)). Node keeps the HTTP
transport of the helper, the delivery of media files, and the notifications.

*Subsequent standing (MR-2-WP8; implemented, uncommitted, not accepted):* Core
also keeps the preferences of release notifications and decides which notice is
due, who may send it, whether it still should be sent, and what becomes of it
([§6](#release-notifications)). Node keeps what reaches the network: the
transports with their addresses and credentials, the order of sending and the
timer. *(Since formally accepted, with MR-2-WP8-MAN-01; uncommitted.)*

*Subsequent standing (MR-2-WP8 accepted, uncommitted; MR-2-WP9 implemented,
uncommitted, not accepted):* Core also keeps the application's log: it checks,
redacts and stores each record, keeps the retention, clears the log and makes
the exported file ([§8](#application-logging)). It answers for `/health` whether
the database does. No route reads or writes the database itself. *(Since formally
accepted, with MR-2-WP9-MAN-01 and MR-2-WP9-C1; uncommitted.)*

*Subsequent standing (MR-2-WP10-C1; implemented, uncommitted, not accepted):*
Core also answers the remaining lookups of projects and assets behind the pages,
and reads, selects and clears a project's primary image where the database alone
decides it ([§6](#authoritative-catalogue-reads)). What Node still reads or
writes itself belongs to work with files, or to the category lifecycle. *(Since
formally accepted, with MR-2-WP10-C2 and MR-2-WP10-C1-MAN-01; uncommitted.)*

*Subsequent standing (MR-2-WP10; reconciled, uncommitted, not yet accepted, nor is
cumulative Stage 2):* the final audit finds no database work of Stage 2 left in Node.
No route holds SQL. The 37 files that still do serve the scan (Stage 3), project,
asset, category and cover files (Stage 4) and processing and generated images
(Stage 5); `src/db.js` goes with the last of them (Stage 6)
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-2-wp10--final-cumulative-stage-2-reconciliation)).

*Current standing (recorded by MR-2-CLOSE-01; supersedes the unaccepted standing of the
preceding paragraph):* after the final independent cumulative review MR-2-CUM-R1 (PASS
WITH ASSIGNED RECEIVERS), the user formally accepted the final MR-2-WP10, with the
evidence cleanup MR-2-CLEAN-01, and the complete cumulative Stage 2 (MR-D02, MR-D07,
MR-D13, MS-WP4-D03-R4), each ACCEPTED WITH ASSIGNED RECEIVERS
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-2-close-01--formal-stage-2-acceptance-and-documentation-closeout)).
This is development acceptance only: neither production activation nor cumulative L1 or
full NAA-A01 acceptance. The name of the deployment's timezone still comes from Web
(MS-WP4-D03-R4 with `tzdata`, Stage 6), and every other receiver stays open. The
development checkpoint is prepared and uncommitted; it awaits the read-only pre-commit
verification MR-2-CLOSE-01-R1 and then separately authorized commit and push operations.
Stage 3 has not started and needs its own assignment.

*Published standing (recorded by MR-3-WP1; supersedes "uncommitted", "awaits" and "Stage 3 has
not started" in the preceding paragraph):* the Stage 2 checkpoint is committed as
`0cd644ed659818c1fda981d13019d75d7dbf5c2c` (tree
`6529be84f968dc572e814764c4a1524bf0480ba1`, sole parent
`47f6fd0e2bcf8dfa70649165d4f251d57fd3abe4`) and published to `origin/main` by the
fast-forward push `47f6fd0e..0cd644ed`, verified `0 0` at 2026-12-27T02:30:10.826Z, with no
tag ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-2-push--stage-2-publication)). Its acceptance stays
development acceptance only, and every receiver stays open. Stage 3 has begun with
MR-3-WP1, which is uncommitted and not accepted (§10).

*Current standing (recorded by MR-3-WP2):* MR-3-WP1 is formally accepted by the user WITH
ASSIGNED RECEIVERS, uncommitted ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-wp1-acceptance--formal-acceptance-and-dispositions)). MR-3-WP2,
which connects it to every scan a request asks for (§10), is implemented, uncommitted, awaiting independent review (MR-3-WP2-R1) and Step 5 rendered and manual verification, not accepted.

*Current standing (recorded by MR-3-CLOSE-01; supersedes every statement of this document that a
package of Stage 3 awaits review or verification, or is not accepted):* after the independent
reviews MR-3-WP4-R1 and MR-3-CUM-R1 (each PASS WITH ASSIGNED RECEIVERS, 0 blocking defects), the
user formally accepted MR-3-WP4 and the complete cumulative Stage 3 (MR-D04, MR-D13), each
ACCEPTED WITH ASSIGNED RECEIVERS
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-close-01--formal-stage-3-acceptance-and-documentation-closeout)).
Core carries out every scan and the Node scanner is gone (§10). The 37 files that still hold SQL in
Node (172 statements, 56 transactions, no route) belong to Stages 4 to 6. This is development
acceptance only: nothing is activated in production, and neither cumulative L1 nor full NAA-A01 is
accepted. Every receiver not named closed in that record stays open. The candidate is uncommitted
over `0cd644ed`; it awaits the read-only pre-commit verification MR-3-CLOSE-01-R1 and then
separately approved commit and push operations. Stage 4 has not started and needs its own
assignment.

*Published standing (recorded by MR-4-WP1; supersedes "uncommitted", "awaits" and "Stage 4 has not
started" in the preceding paragraph):* the Stage 3 checkpoint is committed as
`47a22a962d4834f693200034c8d07f39facc46b4` (tree
`17f379168043202d6dc6b5681d0cd51920af46e0`, sole parent
`0cd644ed659818c1fda981d13019d75d7dbf5c2c`) and published to `origin/main` by the
fast-forward push `0cd644ed..47a22a96`, verified at 2026-12-28T00:27:07Z, with no tag
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-push--stage-3-publication)). Its acceptance stays
development acceptance only, and every receiver stays open. Stage 4 has begun with MR-4-WP1, which is
uncommitted over `47a22a96`, reviewed (MR-4-WP1-R1: REVISE), corrected by MR-4-WP1-C1 and formally
**ACCEPTED WITH ASSIGNED RECEIVERS** by the user
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp1-acceptance--formal-acceptance-of-cumulative-mr-4-wp1)):
Core also removes the records of missing assets (§16), after which 170 statements and 54 transactions were
left in the 37 files of Node that hold SQL.

*Current standing (MR-4-WP2; implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP2-R1 and MR-4-WP2-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp2--ownership-adoption-operator-recovery-and-manifest-cleanup-in-core)):*
Core also adopts older projects, removes their redundant manifests and recovers a project directory's
ownership for an operator (§9), and names no project for the scheduled scans before that adoption has looked
at every one (§13). Nothing of it is left in Node, which holds 153 statements and 47 transactions in 35
files.

*Current standing (MR-4-WP3; implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP3-R1 and MR-4-WP3-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp3--physical-project-lifecycle-in-core)):* MR-4-WP2 is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp2-acceptance--formal-acceptance-of-cumulative-mr-4-wp2)). Core also creates projects with
their directories, changes them and renames those directories, and deletes them (§9). Nothing of that is left in Node, which holds
137 statements and 42 transactions in 33 files.

*Current standing (MR-4-WP4; implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP4-R1 and MR-4-WP4-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp4--single-asset-physical-actions-in-core)):* MR-4-WP3 is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp3-acceptance--formal-acceptance-of-cumulative-mr-4-wp3)). Core also renames and moves the file of a
single asset (§9). The statements in Node stay as many as they were, as the move of several assets and the queued Rename still use them.

*Current standing (MR-4-WP5; implemented, uncommitted over `47a22a96`, corrected by [MR-4-WP5-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5-c1--review-rendered-verification-and-correction-of-mr-4-wp5), and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5-acceptance--formal-acceptance-of-cumulative-mr-4-wp5));
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5--batch-asset-actions-and-the-queued-rename-in-core)):* MR-4-WP4 is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp4-acceptance--formal-acceptance-of-cumulative-mr-4-wp4)). Core also moves, copies and deletes several assets
and carries out the queued Rename (§9). `asset-action-service.js` is gone, and Node holds 136 statements and 40 transactions
in 33 files. Of a project's files outside processing, Node still changes those of Auto Rename and of the categories.

*Current standing (MR-4-WP6; implemented, uncommitted over `47a22a96`, verified by MR-4-WP6-MAN-01 and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6-acceptance--formal-acceptance-of-cumulative-mr-4-wp6));
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6--auto-rename-in-core)):* MR-4-WP5 is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5-acceptance--formal-acceptance-of-cumulative-mr-4-wp5)). Core also reviews and carries out Auto Rename (§11).
`auto-rename-service.js` is gone, and Node holds 135 statements and 39 transactions in 33 files. Of a project's files outside
processing, Node still changes those of the categories alone.

*Current standing (MR-4-WP7A; implemented, uncommitted over `47a22a96`, verified by MR-4-WP7A-MAN-01 and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7a-acceptance--formal-acceptance-of-cumulative-mr-4-wp7a));
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7a--database-only-category-changes-in-core)):* MR-4-WP6 is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6-acceptance--formal-acceptance-of-cumulative-mr-4-wp6)), and MS-WP2B-F01 (FUNC03-F01) is closed.
In every graph, and without `createProcessing`, Core now makes the changes of a project's categories that concern the database alone
([Existing-project category management](#existing-project-category-management-in-core)). The creation ledger has no Node implementation left. Node holds 116 statements and
30 transactions in 29 files. What creates or deletes a category's directory is still Node's, behind the scan fence, until MR-4-WP7B.

*Current standing (MR-4-WP7B; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP7B-R1) and Step 5 rendered and manual verification, NOT accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7b--directories-of-categories-in-core)):* MR-4-WP7A is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7a-acceptance--formal-acceptance-of-cumulative-mr-4-wp7a)).
In every graph Core now also creates, enables and deletes the categories whose directory that concerns
([Directories of categories](#directories-of-categories-in-core)). `project-asset-category-service.js` is gone, and the scan fence counts nothing any more; its module
stays until MR-4-WP10. Node holds 109 statements and 27 transactions in 27 files. Of a project's files Node still writes those of processing (Stage 5), and reads the
rest that MR-4-WP8, MR-4-WP9 and Stage 5 name.

*Current standing (MR-4-WP7B-C1; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP7B-C1-R1) and a targeted Step 5 re-verification in Chromium, NOT accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7b-c1--category-feedback-that-can-be-seen)):* MR-4-WP7B was reviewed (MR-4-WP7B-R1, PASS WITH ASSIGNED
RECEIVERS) and verified in Chromium (MR-4-WP7B-MAN-01), whose review (MR-4-WP7B-MAN-01-R1) returned REVISE. This correction makes the outcome of a category change visible
([Directories of categories](#directories-of-categories-in-core)). It changes the web client, templates, stylesheet and notices alone; Core and the 109 statements are as they were.

*Current standing (MR-4-WP8; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP8-R1) and Step 5 rendered and manual verification, NOT accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp8--managed-covers-and-their-books-in-core)):* cumulative MR-4-WP7B is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7b-acceptance--formal-acceptance-of-cumulative-mr-4-wp7b)).
Core now also keeps the covers the application stores itself, and saves and imports the Books they belong to
([Managed covers in Core](#managed-covers-in-core)). Node writes no managed image and no Book any more. It holds 87 statements and 22 transactions in 22 files.
Of Books, only the selection of a Krita document as a cover is left to it, until MR-4-WP9.

*Current standing (MR-4-WP9; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP9-R1) and Step 5 rendered and manual verification, NOT accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp9--krita-documents-selected-in-core)):* cumulative MR-4-WP8 is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp8-acceptance--formal-acceptance-of-cumulative-mr-4-wp8)).
Core now also selects Krita documents as primary images and covers ([Krita documents in Core](#krita-documents-in-core)). Node selects none any more.
It holds 83 statements and 20 transactions in 18 files.

*Current standing (MR-4-WP10; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP10-R1), Step 6 consolidation, the final cumulative review (Step 7) and the formal acceptance of Stage 4 by the user, NOT accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp10--retirement-of-the-scan-fence-and-cumulative-qualification-of-stage-4)):* cumulative MR-4-WP9 is formally accepted
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp9-acceptance--formal-acceptance-of-cumulative-mr-4-wp9)).
The scan fence is gone, as nothing was left that it counted (§10). Node holds the same 83 statements and 20 transactions in 18 files: those of processing (Stage 5),
and those of previews, generated images and settings with the shared database modules (Stage 6). It changes a project's files for processing alone.

*Current standing (MR-4-CLOSE-01; supersedes every "awaiting" and "NOT accepted" of the standings of Stage 4 above;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-close-01--formal-stage-4-acceptance-and-documentation-closeout)):* after MR-4-WP10-R1 and
MR-4-CUM-R1 (each PASS WITH ASSIGNED RECEIVERS), MR-4-WP10 and the complete cumulative Stage 4 are formally ACCEPTED WITH ASSIGNED RECEIVERS by the user. This is development
acceptance only, uncommitted over `47a22a962d4834f693200034c8d07f39facc46b4`. It awaits the read-only pre-commit verification MR-4-CLOSE-01-R1, then the commit (Step 8a) and the push (Step 8b), each authorized separately.
Of the 83 statements and 20 transactions in 18 files, **Stage 5 receives 72 statements and all 20 transactions in 13 files**: those of processing and of the four files of
generated images, which the entry above gave to Stage 6. Two files with 2 statements go to Stages 5 and 6. Stage 6 receives the two statements by which a preview brings an
asset's record up to date (`asset-repository.js`), and 3 files with 7 statements are shared infrastructure. Nothing of Stage 4 is left in Node.

*Current standing (MR-5-WP1; supersedes "uncommitted" and "awaits" of the standings of Stage 4 above;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-push--stage-4-publication)):* Stage 4 is committed as `e566a62cc70dcccea3b84790e867fa94a210bcd8` (tree
`e003dca8e3796f42630c1cc0608aa0046b75bb28`, sole parent `47a22a962d4834f693200034c8d07f39facc46b4`) and published to `origin/main` by the fast-forward
`47a22a96..e566a62c` on 2026-12-31. It stays development acceptance only. Stage 5 has begun with [MR-5-G1 to MR-5-G9](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#mr-5-g1) and
14 [packages](docs/native/NATIVE-MIGRATION-ROADMAP.md#packages-of-stage-5). MR-5-WP1 is implemented, uncommitted over `e566a62c`, awaiting independent review (MR-5-WP1-R1), NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp1--decisions-of-stage-5-and-the-one-reservation-of-a-krita-selection)). Processing is still Node's.

*Current standing (supersedes, in this document, that MR-5-WP1 awaits review or is not accepted;
[acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp1-acceptance--formal-acceptance-of-mr-5-wp1)):* the user formally accepted MR-5-WP1 after MR-5-WP1-R1:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c`. MR-5-WP2 examined the known defect of Convert on SMB storage and changed no code
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp2--qualification-only-smb-investigation-of-ms-wp2b-f02)).

*Current standing (MR-5-WP3; supersedes, in this document, that MR-5-WP2 is not accepted):* the user formally accepted MR-5-WP2 with MR-5-WP2-C1:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp2-acceptance--formal-acceptance-of-cumulative-mr-5-wp2)).
MR-5-WP3 is implemented and docs-corrected by MR-5-WP3-C1, uncommitted over `e566a62c`, awaiting independent re-review (MR-5-WP3-C1-R1) and Step 5 rendered and manual verification, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp3--recovery-correctness-and-what-recovery-tells)).

*Current standing (MR-5-WP4; supersedes, in this document, that MR-5-WP3 is not accepted):* the user formally accepted MR-5-WP3 with MR-5-WP3-C1 and MR-5-WP3-MAN-01:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp3-acceptance--formal-acceptance-of-cumulative-mr-5-wp3)).
MR-5-WP4 with MR-5-WP4-C1 is implemented and corrected, uncommitted over `e566a62c`, awaiting MR-5-WP4-C1-R1 and Step 5 rendered and manual verification, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp4--what-processing-reads-the-rename-routes-and-the-sql-seam)).

*Current standing (MR-5-WP5; supersedes, in this document, that MR-5-WP4 is not accepted):* the user formally accepted MR-5-WP4 with MR-5-WP4-C1:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp4-acceptance--formal-acceptance-of-cumulative-mr-5-wp4)).
MR-5-WP5 with MR-5-WP5-C1 is implemented and corrected, uncommitted over `e566a62c`, awaiting independent re-review (MR-5-WP5-C1-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp5--conflict-scoped-fairness-and-crossing-operations),
[corrections](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp5-r1--mr-5-wp5-c1)).

*Current standing (MR-5-WP6; supersedes, in this document, that MR-5-WP5 is not accepted):* the user formally accepted MR-5-WP5 with MR-5-WP5-C1:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp5-acceptance--formal-acceptance-of-cumulative-mr-5-wp5)).
MR-5-WP6 is implemented (dormant in live composition), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP6-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp6--dormant-native-convert-staging-and-publication)).

*Current standing (MR-5-WP7; supersedes, in this document, that MR-5-WP6 is not accepted):* the user formally accepted MR-5-WP6:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp6-acceptance--formal-acceptance-of-mr-5-wp6)).
MR-5-WP7 is implemented locally (dormant in live composition), uncommitted over `e566a62c`, awaiting the run on Debian 12 Linux CIFS that MS-WP2B-F02 needs, independent review (MR-5-WP7-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp7--dormant-native-convert-originals-registration-and-recovery)).

*Current standing (MR-5-WP8; supersedes, in this document, that MR-5-WP7 is not accepted or awaits the run on Debian 12):* the user formally accepted MR-5-WP7:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp7-acceptance--formal-acceptance-of-mr-5-wp7)).
MR-5-WP8 is implemented (dormant in live composition), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP8-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp8--dormant-native-workflow-prompt)).

*Current standing (MR-5-WP9; supersedes, in this document, that MR-5-WP8 is not accepted):* the user formally accepted MR-5-WP8:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp8-acceptance--formal-acceptance-of-mr-5-wp8)),
and confirmed Option A of MR-5-WP1-N2. MR-5-WP9 is implemented (active cache-index seam in `--serve`), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP9-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp9--generated-image-publication-in-core)).

*Current standing (MR-5-WP10; supersedes, in this document, that MR-5-WP9 is not accepted):* the user formally accepted MR-5-WP9:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp9-acceptance--formal-acceptance-of-mr-5-wp9)).
MR-5-WP10 is implemented (active lifecycle & rebuild Core persistence in `--serve`), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP10-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp10--generated-image-lifecycle-and-rebuild-in-core)).

*Current standing (MR-5-WP11; supersedes, in this document, that MR-5-WP10 is not accepted):* the user formally accepted MR-5-WP10:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c` ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp10-acceptance--formal-acceptance-of-mr-5-wp10)).
MR-5-WP11 is implemented (active global Watermark ownership & scan in `--serve`; Phase A complete pending acceptance), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP11-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp11--global-watermarks-in-core)).

*Current standing (MR-5-WP12; supersedes, in this document, that MR-5-WP11 is not accepted and that EA-P2B is suspended):* the user formally accepted MR-5-WP11:
**ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c`. It ends Phase A
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp11-acceptance--formal-acceptance-of-mr-5-wp11-and-entry-into-phase-b)). EA-P2B is authorized for dormant implementation only, in MR-5-WP12 and MR-5-WP13.
MR-5-WP12 is implemented (dormant in live default composition), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP12-R1) and Step 5 disposition, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp12--resumable-archive-dormant)).

*The durable Archive of Core (MR-5-WP12; not accepted; composed by no deployment). It supersedes, for `archive_create`, what this document says of a
synchronous body.* A deployment still makes its Archives in this process: `createProcessing` is supplied by none, and `app.js` passes no native
processing client. What a composition that supplies it gets:

- *The job.* `archive_create` is continuation steps and nothing else (`crate::archive::resumable::create`): staging in the operation's own private
  directory, publication, registration, cleanup, and the complete result as the job's own. The synchronous `archive::run_create` is gone.
  `watermark_create` is still synchronous, until MR-5-WP13.
- *What it is given.* The selection once (asset ids and paths), the project ownership it was submitted under, and each archive's settings,
  destination and authorization; never a list of members ([`asset-processing-service.js`](src/services/asset-processing-service.js),
  `archiveCreateJob`). Core compares the selection and the ownership again before it reads anything.
- *Beside other work.* It takes neither the project's grant in Core nor the project's coordination in this process
  ([`processing-client.js`](src/native/processing-client.js)): it claims the files it reads, and a destination when it publishes there. Other files
  of the project can be renamed, moved, copied, deleted, scanned and released meanwhile. An action on a file it reads is refused; a destination belongs
  to whoever had it first, and the other archives of the job are still made.
- *How it ends.* Failed where an archive was refused or its registration did not commit, whatever else of it was published; its report tells which.
- *How it is presented.* By its report: a bounded summary with the status, and pages of sources, archives, members, registered identities and
  diagnostics. It is presented as running until the report is published and the result acknowledged, which frees what Core held for it and lets the
  report be evicted once its room is needed.

*Current standing (MR-5-WP13; supersedes, in this document, that MR-5-WP12 is not accepted, that the durable Archive is, and that `watermark_create` is synchronous):*
the user formally accepted MR-5-WP12: **ACCEPTED WITH ASSIGNED RECEIVERS**, development acceptance, uncommitted over `e566a62c`
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp12-acceptance--formal-acceptance-of-mr-5-wp12)). MR-5-WP13 is implemented (dormant in live default composition), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP13-R1), Step 5 disposition, and the mandatory stop-gate disposition of MR-5-G9 by master supervision and the user, NOT accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp13--resumable-watermark-dormant-and-the-benchmark-of-mr-5-g9)).

*The durable Watermark of Core (MR-5-WP13; not accepted; composed by no deployment).* A deployment still makes its watermarked images in this process.
What a composition that supplies `createProcessing` gets:

- *The job.* `watermark_create` is continuation steps and nothing else, as Archive is: images, and archives of them, staged in the operation's private
  directory, published, registered in one transaction, cleaned up, and told by a report. It takes no project grant and no coordination of the project.
  The synchronous `watermark::production::run_create` and `nativeWatermarkScopeBlockers` are gone.
- *With Delete source.* The whole batch is one: every output is public before the first source is taken out, each source goes into retention after it was
  compared with what was watermarked, and the rows go in the transaction that registers the outputs. Whatever cannot be whole is taken back. That a
  published release has a source is asked before anything is staged, as each removal is admitted, and inside that transaction. A source is disposed of
  only after the transaction committed.
- *Codec capacity.* No production job waits for a codec while it holds a worker. A codec run keeps its worker until the codec ended, so it also takes one
  of the units that never cover every worker (`crate::jobs::codec_unit`): however much codec work is asked for, one worker is left for everything else.

*Current standing (MR-5-WP14; supersedes, in this document, that MR-5-WP13 is not accepted, that the durable Archive and Watermark are composed by no deployment, and that this process carries out any processing):*
MR-5-WP13 is **ACCEPTED WITH ASSIGNED RECEIVERS** (development acceptance, uncommitted over `e566a62c`; Step 5 waived; `MR-5-WP13-R1`: `PASS WITH ASSIGNED RECEIVERS`, `0` blocking, `0` nonblocking product defects, clerical `MR-5-WP13-R1-O1` & `MR-5-WP13-R1-O2`; worker `72a9b4d326cebdf176138b05cd7cc56eda9cef9beb13c805c6d76f9a057a28b2` [`16,659,232` B], `native/` LF digest `a630435753fe19ee0050ceaba8a7ad4335c0e9bca4d2dae5f39beedc84e98e38` [`379` files]; `0` B `MR-D06` across `18/18` pins; `MR-5-WP13-N1` confirmed; **closed:** `MR-5-WP12-N6`, `E2B-R1 F2`, `E2C1-R1 F1` [Watermark], `E2C1-C3-R1 F1`/`F2`, unconverted-producer issue permit, dormant `EW`/`EA-02`, dormant Core+Archive/Watermark `CODEC-01`, `RET-01` Watermark drain, `MR-5-WP13-N2`)
([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp13-acceptance--formal-acceptance-of-mr-5-wp13-and-the-disposition-of-mr-5-g9)). Option A of MR-5-G9 is approved. MR-5-WP14 is **implemented (active combined 5-workflow native processing in `--serve`; `0` surviving Node SQLite transactions), uncommitted over `e566a62c`, awaiting independent review (MR-5-WP14-R1), Step 5 rendered browser verification (including deferred RC-05 F3–F5), and independent live Debian 12 Linux CIFS closure of MS-WP2B-F02, NOT accepted**
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp14--combined-activation-of-native-processing-and-the-end-of-nodes-transactions)).

*Processing (MR-5-WP14; not accepted).* Every deployment composes it, through [`src/native/connected-recovery.js`](src/native/connected-recovery.js):

- *One executor.* Archive, Watermark, Convert, Workflow Prompt and the queued Rename are jobs of Core. This process checks the selection and the options,
  plans what a Preview shows, makes the specification ([`asset-processing-service.js`](src/services/asset-processing-service.js)) and hands it over through
  [`src/native/processing-client.js`](src/native/processing-client.js). It stages, publishes, registers and takes back nothing, and has no other way to fall back to.
- *Nothing in this process orders work on a project.* The project operation coordinator, the holds taken together, the processing-job service, the reader of
  pending paths, and the writers of recovery evidence and gates are gone, and with them the last transactions of this process on the database. What concerns
  the same files is Core's to keep apart, by the paths each operation claims. Every statement below that Web holds, takes or asks the coordinator, or that a
  processing job holds a project, describes what was.
- *The jobs of the process* are accounted for in one registry that every application graph shares (`createProcessingJobs`): a Restore, an authentication change
  and a shutdown see every submission from before its planning until its job ended.
- *What a page is told* is the job's bounded status: the facts of its plan and its report's summary. Detail is read from the report one page at a time.
- *A project that recovery keeps closed* is refused every Preview and Apply, as Core tells it, a gate a former version left included. While Core cannot tell,
  nothing is processed.
- *At the end* the web process waits for its jobs, closes the database, ends its session with Core in order and then exits.

*Current standing (MR-5-CLOSE-01; [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-close-01--formal-stage-5-acceptance-and-documentation-closeout)):* the user formally accepted cumulative MR-5-WP14 (MR-5-WP14, MR-5-WP14-C1, MR-5-WP14-MAN-01 and
MR-5-WP14-SMB-01; [acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp14-acceptance--formal-acceptance-of-cumulative-mr-5-wp14)) and, after the final independent cumulative review MR-5-CUM-R1 (PASS WITH ASSIGNED RECEIVERS, 0 blocking and 0 nonblocking product defects),
the complete cumulative Stage 5: **ACCEPTED WITH ASSIGNED RECEIVERS**. This is development acceptance only, uncommitted over `e566a62cc70dcccea3b84790e867fa94a210bcd8`.
It is not production activation, cumulative L1 (step G), integrated RS-01 or C-R1, full NAA-A01, or Priority H. It awaits the read-only verification
MR-5-CLOSE-01-R1, then Steps 8a, 8b and 8c, each authorized separately.

**It supersedes, in the whole of this document, every earlier qualifier of Stage 5 that stands beside a passage:** "not accepted", "NOT accepted", "awaiting", "pending acceptance",
"dormant", "composed by no deployment", "no deployment has one" and "until MR-5-WP14". Each describes the time of its own package. What those passages say of Core is
accepted and runs in every deployment. Among them, by their subjects:

- above, every standing of MR-5-WP1 to MR-5-WP14, the durable Archive (MR-5-WP12), the durable Watermark (MR-5-WP13) and Processing (MR-5-WP14);
- "What a gate holds, and who goes first" (MR-5-WP5): no outgoing processing body is left that could hold its project's grant and a worker at its gate;
- the global Watermarks in Core (MR-5-WP11), here and where the first scan, its recorded outcome and the scan cycle are described: this process carries out no plan and no execution
  of a Watermark any more, it only makes the plan a Preview shows;
- the one reservation of a Krita selection (MR-5-WP1), and what a preview read of a source (MR-5-WP4);
- what a plan reads and the Rename with a native processing client (MR-5-WP4), Convert with its registration and recovery (MR-5-WP6 and MR-5-WP7), and Workflow Prompt (MR-5-WP8);
- the index of generated images (MR-5-WP9), and their lifecycle and rebuild (MR-5-WP10).

It also supersedes every older statement of this document that Archive, Watermark, Convert or Workflow Prompt are carried out by this process, that their native forms or
`createProcessing` stay dormant, that EA-P2B is suspended, that Core's actions hold the project operation coordinator, or that the Convert defect (FUNC03-F02, MS-WP2B-F02) is open.
Two things stay dormant: `--production` keeps `LegacyAdoption::Dormant`, and no page offers `retry_registration`.

*Verified for it.* In rendered Chromium 356 of 356 checks (RC-05 F3 to F5 among them), and on a live Debian 12 CIFS share 49 of 49 queued native jobs, 28 of 28 conversions among them,
with no drift told by any Scan. That closes MS-WP2B-F02. Node keeps 10 SQL statements in 5 files, 0 transactions, none in a route; all are for Stage 6.
*What is left for Stage 6 (MR-D08):* those statements, the cache-index seam (`publication_read`, `publication_change`), the operations `convert_render` and `prompt_edit` of
[`codec-adapter.js`](src/native/codec-adapter.js), and, with Stage 7, the operator's choice between memory and parallelism
([register](docs/native/NATIVE-MIGRATION-ROADMAP.md#outstanding-receiver-register)).

**Composition (MR-0A-Q1).** Every operational start runs through Core. Docker runs
`creatorcrate-native-worker --serve` directly. On Linux, `pnpm start` and
`pnpm dev` run [`scripts/start.js`](scripts/start.js), which resolves the
configuration, checks its inputs and replaces itself (`process.execve`) with
the same Core command, so there is no launcher process, supervisor or
fallback. `src/server.js` is the web process Core launches: without Core's
channel it exits before reading or creating anything. The outgoing
authentication operator commands are removed (MR-0A-Q2), and so are the
outgoing authentication, Backup and Restore implementations. The Node migration
runner and database initialization are removed too (MR-0A-WP5-B; accepted
WITH ASSIGNED RECEIVERS): Core alone creates and migrates the application database, for
operation, tests and qualification probes alike (§8).
The supported platforms stay native Linux and Docker, including Docker on
Windows ([DEPLOYMENT.md](docs/native/DEPLOYMENT.md#supported-targets)).

**Permanent native recovery (MR-1-WP6; uncommitted, not accepted, awaiting
independent review and the user's manual verification).** Recovery of
interrupted processing belongs to Core:

- *Records.* The Node.js processing writers still record their evidence and
  hold the project's recovery gate while they run
  (`processing-recovery-evidence-recorder.js`,
  `processing-recovery-gate-repository.js`). Core takes both over when it
  starts, in the stage of a Restore, and after each finished writer
  (`legacyEvidenceHandoff` of the processing router, never awaited). What it
  cannot take over stays unchanged and keeps its project's gate.
- *Composition.* The connected session belongs to the process. Each
  application graph builds its own pending-path reader, recovery client and
  handoff over it (`src/native/connected-recovery.js`), bound to the
  generation of that graph's database. Building them asks Core nothing. A
  replaced graph's client refuses every request, because its database is
  closed.
- *Coordination.* Recovery takes no project operation coordination. Every
  caller that could invalidate a path recovery still has to settle checks the
  pending-path protection instead
  ([callers and ordering](docs/native/NATIVE-ARCHITECTURE.md#durable-effects-and-recovery-implementation));
  asset actions and Auto Rename then answer `409 NATIVE_PATH_PENDING`.
  A processing job that is refused for it has the same code in its status
  *(MR-5-WP3, accepted)*. It says that nothing was changed only where the
  refusal came before the first change.
- *Recovery Details* (`routes/processing-recovery.js`) presents Core's
  records and decisions. A listing names its database opaquely, and every
  request that continues or decides on it must name the same one. Beside
  them it counts the records Core has not taken over, which offer no action.
  Core counts their groups with the page it lists; the web application adds
  the outgoing gate and the number of files *(MR-5-WP3, accepted)*.
- *Processing* stays closed for a project while the outgoing gate remains or
  an adopted record awaits "Accept current files".
- *Scans* synchronize the asset index only. A scan settles recovery solely
  for the reconciliation Core requested.

*Since (recorded by MR-1-WP7):* MR-1-WP6 with its correction MR-1-WP6-C1 is
formally accepted by the user, ACCEPTED WITH ASSIGNED RECEIVERS, and still
uncommitted.

**Automatic recovery resumption (MR-1-WP7, K4; uncommitted, not accepted,
awaiting independent review and rendered or manual verification).** Core takes
up unfinished recovery again by itself, at each start and while it runs. No
page, click or request is involved (`recovery/automatic.rs`):

- *What.* Everything "Check again" would do for a project that is not archived,
  through the same code, ownership, permits and recording. Core first proves,
  as the web application does for a click, that the project's folder is its
  own. What needs a person stays with the person: rescans, Keep, Accept,
  disposal and the retry of a refused registration.
- *When.* Storage that does not answer, a busy database, capacity in use and an
  operation another job owns are tried again after a growing, capped pause.
  Contradictions, missing authority and open decisions are not, until the
  records or the project change. The reason comes from typed conditions, never
  from message text.
- *Beside other work.* Storage is proven on a thread of its own first. An
  attempt takes no place in the job queue and no project grant, and gives way
  to a Restore and to a user's action on the same operation.
- *State.* The records are the only durable state. Pauses are kept in memory,
  bounded, and belong to one database generation.

"Check again" and the page's own refresh are unchanged. The web application
never retried recovery by itself, so nothing was retired there (MR-D13).

*Since (recorded by MR-1-WP8):* the user formally accepted MR-1-WP7 with its
correction MR-1-WP7-C1, ACCEPTED WITH ASSIGNED RECEIVERS, still uncommitted.
Two limits stay open with their receivers: a storage call that never returns
occupies a worker (MR-1-WP7-N1, priority H), and the memory of attempts is
bounded but not reserved in the resource ledger (MR-1-WP7-N2, priority C).

**Standing of Stage 1 (MR-1-WP8; executed, uncommitted, not accepted).** The
connected recovery above is qualified on its final worker and in a candidate
runtime image
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-1-wp8--final-worker-qualification-and-documentation-reconciliation)).
That is neither cumulative L1 acceptance nor production activation. Still open
or undecided: MR-WP1-Q1 (MR-D14 is not approved), an automatic restart of the
worker (DBF-D3), L1 step G, the integrated resource measurement (RS-01, C-R1),
full NAA-A01, production-image and SMB qualification (priority H), and the
original installation's stuck Recovery Report. Native processing and category
work stay uncomposed.

*Since (recorded by MR-1-CLOSE-01):* after the final independent cumulative
review MR-1-CUM-R1 (PASS WITH ASSIGNED RECEIVERS), the user formally accepted
MR-1-WP8 and the cumulative Stage 1 (MR-D01), each ACCEPTED WITH ASSIGNED
RECEIVERS
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-1-close-01--formal-stage-1-acceptance-and-documentation-closeout)).
This is development acceptance only, and everything named above as open or
undecided stays so. The development checkpoint is prepared, uncommitted, and
awaits separate commit and push authorizations.

The former Node recovery (evidence refresh and cleanup, the manual-scan
acceptance and the legacy Recovery Details) is retired
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-1-wp6--permanent-connected-recovery-and-legacy-recovery-retirement)).

Superseded Node backend implementations are retired progressively
([MR-D13](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#mr-d13)). When a
responsibility has been permanently transferred to Core and safely integrated,
its obsolete Node implementation is removed: paths, services, repositories,
execution branches, configuration, dependencies, tests and transitional
adapters. Removal comes only after the remaining callers, dependencies,
supported deployment requirements and historical compatibility
responsibilities are established. Necessary Web integration, active
transitional implementations and required historical compatibility stay, and
a dormant native implementation does not make its Node counterpart obsolete.

Stage 0A applies MR-D13 retrospectively, one package at a time:

- **0A-1** (MR-0A-WP1; formally accepted WITH ASSIGNED RECEIVERS): four
  unused surfaces of the outgoing credential provider, configuration and
  Backup service. Genuine outgoing behavior for compatibility qualification
  comes from pinned historical revisions (MR-0A-Q3;
  [procedure](docs/native/DEPLOYMENT.md#historical-reference-procedure)).
- **0A-2** (MR-0A-WP2; formally accepted WITH ASSIGNED RECEIVERS): the
  independent Node startup, its installation guard and the `auth:reset` and
  `auth:hash` commands.
- **0A-3** (MR-0A-WP3; formally accepted WITH ASSIGNED RECEIVERS): the
  outgoing Node Backup, Restore and rollback (§15).
- **0A-4** (MR-0A-WP4; formally accepted WITH ASSIGNED RECEIVERS): the
  outgoing Node authentication, credential, session, throttle and
  security-derivation authority (§14, §8).
- **0A-5** (both batches and cumulative 0A-5 formally accepted WITH ASSIGNED
  RECEIVERS): the Node database initialization and migration
  runner. Its first batch (MR-0A-WP5-A) moved ordinary test databases to Core.
  The second (MR-0A-WP5-B) converted the remaining callers and removed the
  runner, its ledger creation and the create-capable open.

The complete Stage 0A, with its cumulative functional verification, is formally
accepted WITH ASSIGNED RECEIVERS. That is development acceptance: it
activates nothing in production.
Every other Node implementation this document describes is still present. A
backend responsibility that a later stage transfers to Core retires its Node
implementation in that stage (Stages 1 to 6;
[sequence](docs/native/NATIVE-MIGRATION-ROADMAP.md#remaining-execution-sequence-mr-d12)).

The approved native Rust migration is documented separately under
[docs/native/](docs/native/): the target
[architecture](docs/native/NATIVE-ARCHITECTURE.md), the foundation-first
[roadmap](docs/native/NATIVE-MIGRATION-ROADMAP.md), the governing
[decisions](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md) and verified
[progress](docs/native/NATIVE-MIGRATION-PROGRESS.md). Those documents describe a
planned target, not the running system. Three things are kept distinct:

- **Production application.** Everything this document describes runs in
  Node.js. No native Rust component is part of it: no route, service, job,
  startup step or recovery path starts, calls or depends on the native worker,
  and Archive, Watermark, asset, project and every other file operation execute
  on the existing Node paths described below. Those Node.js filesystem callers
  remain authoritative until each is migrated under the roadmap.
- **Dormant native foundation.** The Docker image (and a direct-install export)
  carries one static Linux AMD64 executable, `creatorcrate-native-worker`,
  built from [native/](native/). It contains a private stdin/stdout protocol, a
  native job engine (admission, queue, execution, project and codec grants,
  cancellation, drain and shutdown), contained input and private staged
  workspaces, and supervised Archive and Watermark codec execution through
  narrow JavaScript adapters in [src/native/](src/native/). The worker source
  also contains the dormant shared filesystem operations of Stage 3 (contained
  reads, publication and Copy, Move/Rename and ordered movement, controlled
  retention, replacement and authorized removal), described in
  [NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#shared-filesystem-implementation);
  nothing in ordinary production calls them. The dormant Stage 4 durable-effect
  store, native recovery, legacy import and recovery communication are
  described in
  [NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#durable-effects-and-recovery-implementation).
  *Superseded for recovery (MR-1-WP6; see "Permanent native recovery" above):*
  the application composes native recovery, and the statements of this list
  that no recovery path uses the worker describe the time before it. Native
  processing stays a seam only (`createProcessing` of the `createApp` option
  `nativeRecoveryComposition`), which no deployment supplies; the candidate
  schema is not a migration. The worker's processing execution runs only in isolated
  execution: the explicit qualification commands in
  [DEPLOYMENT.md](docs/native/DEPLOYMENT.md#qualifying-the-worker), isolated
  native persistence and mixed-process qualification, and isolated
  interactive acceptance. There it may write to disposable databases and
  disposable project directories. Ordinary production operation never starts
  it; the production database, production projects and every production path
  remain outside the dormant native integration, and no production
  activation has occurred. The former Stage 05 work, committed with the RC-01
  checkpoint, adds a native processing client and job delivery (`src/native/processing-client.js`,
  `src/native/job-delivery.js`) and native Archive and Watermark execution
  (whose durable admission, since RC-02-WP3-C1A, also checks each output's
  business authorization with fixed reads of the application catalogue);
  they are composed only by the isolated acceptance composition, and ordinary
  production startup still does not start the worker. The worker source also
  holds a resumable Archive staging on the permanent continuation engine,
  with one ledger codec capacity shared by every codec consumer and
  aggregate specification accounting (DBF-P1-E2B; since DBF-P1-E2D-C1-A
  and its closure DBF-P1-E2D-C1-B, cumulatively accepted, an Archive
  job is selected with its specification's
  complete decoding claim and decodes the delivered text without a generic
  JSON tree, keeping registration contexts as canonical compact text). Since
  DBF-P1-E2D-C2 (component acceptance by the user 2026-12-08, PASS WITH
  ASSIGNED RECEIVERS) the private Archive staging
  (`archive_staging`) runs as continuation steps that wait for codec
  capacity holding no worker, and permanent resumable Watermark staging
  phases exist, composed by nothing yet; `archive_create` and
  `watermark_create` are still synchronous bodies that keep their workers
  while they wait for the codec, so the composition offering them beside
  codec continuations is not one to accept or activate (CODEC-01). The
  worker source also holds
  the shared resumable
  physical execution of generated outputs that consumes that staging's
  result through publication, replacement and the durable completion to a
  registration-ready boundary (DBF-P1-E2C1; what it needs from an issued
  effect to the acceptance of its recording is made before the effect, and
  its completion is refused while a call is unresolved, DBF-P1-E2C1-C1,
  accepted within its verified scope; the recording of an issued call's
  known outcome is attempted again automatically through recoverable
  failures, and otherwise handed back at once as a typed unresolved result
  carrying the actual outcome while the job's resources and grants are
  released and the records keep the call protected for recovery; a lock
  within the write owner's connection reopens that connection, and invalid
  database authority is never written through again and closes physical
  issue under it, DBF-P1-E2C1-C2 components accepted within their verified
  scope, SET-01 and SET-02 in DBF-P1-E2C1-C3, accepted within its verified
  scope), whose round
  is then registered
  by the session's native write owner through the shared registration
  transaction (DBF-P1-E2C2), a business refusal being recorded in the
  candidate native schema's refusal table under the round and permit
  (DBF-P1-E2C2-C1, REG-02), and which also registers a recovered
  operation's round from its durable records alone, under the job's
  ownership, requesting an unconfirmed historical round again (DBF-P1-E2D-B1,
  REG-03), which a recovery job can enter as an independent job of its own
  under the operation's exact ownership, with protected capacity reserved
  beforehand and no project grant, handing the complete registration
  standing of every round on (DBF-P1-E2D-B2-WP1, accepted within its
  verified scope). That capacity covers the one physical outcome a
  recovered settlement can have issued and not yet recorded, never one for
  each item or capture of the operation, so no history is too large to be
  entered (MR-1-WP2, accepted). After registration
  one shared cleanup continuation, for live and recovered registrations
  alike, restores, removes, disposes of and settles what the records authorize, each action
  under a permit for exactly that action and recorded as an exact
  transition through the write owner (DBF-P1-E2D-B2-WP2, accepted within
  its verified scope; its standing overlay and lost planning confirmation
  corrected by DBF-P1-E2D-B2-WP3; E2D-B2 cumulatively accepted). The live
  chain's settlement owns, from before its first command, at least one
  cleanup outcome and one structural reservation of its outputs' results
  and successors, moved through registration and cleanup to the cleanup's
  result; a live cleanup carries its outputs and held directory across
  further registration rounds within the same job and clears an execution
  that staged nothing. The structural reservation is its own resource,
  `Structures`, distinct from the specification reservation a producer
  holds: ordinary for live operations, protected for recovered entries.
  Cleanup planning reads a bounded window of item records, and a round's
  registration keeps bounded registration standings and no member or
  retained ordinals, so its structural claim does not grow with an
  operation's members or rounds. The registration transaction reads a
  round's members one at a time, validating them all in one reading before
  its statements apply them in another, with each member's context decoded
  only for what registration reads, so its working storage on the write
  owner is bounded and counted in the round's claim; atomicity, savepoint,
  receipt and refusal are unchanged (DBF-P1-E2D-D2, corrected by
  DBF-P1-E2D-D2-C1, DBF-P1-E2D-D2-C2A, DBF-P1-E2D-D2-C2B and
  DBF-P1-E2D-D2-C2B-C1; implemented, not activated; cumulative D2
  accepted and closed by the user). A result-bearing generated job owns
  one immutable result in its own job-table record from its admission,
  bounded by one of 256 result slots taken at admission (D3-DEC06,
  D3-DEC07; fixed metadata within 16 384 bytes per slot, 4 MiB in all,
  D3-DEC10) rather than by execution capacity: it runs and settles as
  any continuation job, and its result keeps only the part of the
  ordinary `Structures` and `Outcomes` reservations its execution held
  that its surviving storage measures, the rest released after the
  storage it covered; it is sealed with the job's terminal state and
  kept, exempt from pruning, until its delivery owner acknowledges or
  surrenders it, never holding protected capacity (DBF-P1-E2D-D3-1,
  failed review D3-1-R1, corrected by DBF-P1-E2D-D3-1-C1: implemented,
  not activated; cumulative D3-1 accepted and closed). Delivery is
  DBF-P1-E2D-D3-2: its permanent native correlated transport (D3-2-A:
  one reader, fixed communication builders and one writer per session,
  negotiated correlated exchanges, ownership-based protected service,
  reader-side retirement entry and deadline-aware stdin/stdout) is
  implemented and not activated; it failed review D3-2-A-R1 and its
  bounded correction (DBF-P1-E2D-D3-2-A-C1: one retirement deadline
  begun at any session end, no queued work started once nothing can be
  delivered, typed handshake and ordinary decoding, protected recovery
  paging) was accepted with A (D3-2-A-ACC). Compact job status and the
  typed result cursor (DBF-P1-E2D-D3-2-B: exact result identity, bounded
  repeatable pages, acknowledgement and surrender) are implemented and not
  activated; they failed review D3-2-B-R1 and their bounded correction
  (DBF-P1-E2D-D3-2-B-C1: a protocol invocation's stderr non-blocking
  through its retirement, so no diagnostic holds up retirement or exit;
  exact ended-owner identity) was accepted with B (D3-2-B-ACC). The Node
  side (DBF-P1-E2D-D3-2-C, under the provisional allowance D3-DEC21) is
  implemented and not activated: one correlated client per worker
  connection (one reader, one writer, per-class exchange credit released
  only on the answer, bounded waiting new work, decoded answers charged
  until consumed), shared status queries counted through every
  subscriber's consumption, and one shared incremental consumer that
  delivers a retained result's typed facts to an explicit server-side
  destination before it is acknowledged. Its connected verification
  found a native exchange-release race (D3-2-C-F1); DBF-P1-E2D-D3-2-C-C1
  corrected it in the transport (a reply's final byte and the release of
  its exchange in one critical section, no lock held while waiting for
  output) and completed the connected verification.
  DBF-P1-E2D-D3-2-C-C2 bounded the client's delivery owners at the
  session's 256, each reserved only as its submission is written and
  ended only by its job record's release or the job's absence from the
  worker, and made recovery release every settled job's record. The
  independent cumulative D3 review (D3-R1) failed: a restart requested
  after a complete traversal whose destination's finish failed read
  nothing, so an unrestarted destination could be acknowledged.
  DBF-P1-E2D-D3-2-C-C3 made a requested restart take precedence over a
  completed traversal, with every restarted page read and that traversal
  finished before acknowledgement. The focused independent cumulative
  D3 re-review (D3-R2) passed with assigned receivers; cumulative C and
  D3 are accepted and closed. EA-P1-WP1 (accepted and closed) received
  the shared prerequisites of the permanent Archive composition: a
  restart attempt's refusal undoes only that attempt, never an earlier
  one of unknown outcome; the generated execution's check before any
  effect also covers the bounded detail a staged output's result can
  still be given. The composition itself (EA-P1-WP2) stopped at its
  presentation-allocation gate (EA-01) and is suspended. The reporting
  foundation (EA-P2A, implemented as EA-P2A-RESUME3, returned REVISE by
  its independent review and corrected as EA-P2A-RESUME3-C1, whose
  review C1-R1 returned REVISE at the HTTP delivery boundary, corrected
  again as EA-P2A-RESUME3-C2, whose focused independent verification
  C2-R1 passed with nonblocking findings; formally accepted and closed
  by the user within its dormant component scope, gates G1 to G5
  satisfied; not activated) adds a native report
  store: a completed generated result's report (its original selection,
  every output's outcome, derived members, the registered identities and
  full diagnostics, conditions included) is published to session-local
  native memory under an eighth ledger resource (`Reports`,
  268 435 456 B, bytes only) reserved before any effect, and read a page
  at a time (`GET /processing/jobs/:id/report`, the native page passed
  through as received; its sections are sources, artifacts, members,
  identities and diagnostics). One permanent HTTP reporting allowance of
  2 097 152 B and at most eight detail readers (EA-10, clarified by EA-10A)
  covers report detail and the status within its boundary: a permanent
  report-bearing job's status in every state (a contract fixed when the
  job is submitted, kept whatever becomes of its report) and any job's
  queued or running status. Each is charged before any part of its body
  exists (a status for an upper bound computed from the job's fields that
  covers its serialization's copies alive at once), nothing is charged
  less than it can own or admitted beyond the allowance, and a request
  that does not fit is refused at once (CAP-01, no Retry-After). A detail
  reader stays charged until both its native retrieval and its response
  have ended, released once. An outgoing job's terminal result (legacy
  processing, Convert, Workflow Prompt, Rename, and the deployed native
  Archive and Watermark results) keeps its existing presentation outside
  that allowance until its own replacement (remaining native migration
  and legacy retirement; EA-P2B for Archive, EW for Watermark), never as a
  fallback of a report-bearing job. Control, settlement, publication,
  acknowledgement and release never depend on it. A report is
  evicted only once its result was acknowledged by its consumer and no
  reader holds it; a surrendered result's report stays until the session
  ends. A result is acknowledged only after that publication is
  confirmed. Native registration records the identities it returns
  (`native_registration_identities`, REG-05) in its own transaction, the
  receipt carrying their count, and a committed registration delivers
  those same rows to its result's report; a database from before them is
  upgraded only by its generation's writer. The compact Archive
  specification names its selected sources once with their original
  owner token (a dormant Node builder produces it), which the staging
  revalidates at execution in one interruptible pass on the write owner
  (EA-16R: same asset, same path, still present, token still bound), with
  no content identity of the sources. EA-02-WP1 (accepted and closed) changed
  the shared native reservation fairness (EA-09): an ordinary capacity
  waiter is passed by at most one later reservation that takes what it
  needs, after which its whole need is kept from later ordinary requests
  until it is served. EA-02-WP2 was returned for revision (EA-02-WP2-R1
  REVISE: its project-level shared/exclusive authority was not exact,
  its authority waiters could deadlock or block other projects through
  ageing, and its queued-project preference was rejected); its
  correction EA-02-WP2-C1 was returned for revision in turn, and the
  second correction EA-02-WP2-C2 (accepted and closed by the user;
  dormant, no composition submits it) gives the native engine
  exact operation authority (`jobs::authority`): a phased gated
  continuation, today only the dormant permanent Archive staging, takes
  no project grant, so it is selected, prepares and waits without holding
  up or waiting for its project's other jobs, and acquires the read
  claims of its footprint together with its execution capacity in one
  transition; each planned write is claimed only at its own durable
  admission, where another job holds a read of its entry (or beneath an
  entry it vacates) or a whole-binding claim. Reads share, disjoint paths
  are independent, write/write conflicts stay the durable admission's; a
  waiter whose claims are not grantable takes no part in the capacity
  rules. Temporary contention is never a business refusal: a publication
  defers an output whose destination is read, publishes its independent
  outputs, and waits for the claim without a worker, read or transaction
  (`Wait::Claim`); the durable execution admits independent items out of
  order at their own ordinals and records as never attempted only items
  the records show never admitted. Before it accesses the project, the
  staging verifies, under its granted reads, the catalogue project, its
  bound directory ownership and contained marker, and that no pending
  durable effect of another operation affects a source it reads; it waits
  for an owned obligation's settlement holding nothing (`Wait::Settle`,
  woken by the operation's committed writes or ownership end, then
  verified again), and ends with an unresolved-recovery dependency where
  no job owns the obligation. A recovered restoration claims the write of
  the path it recreates before it is issued. Granted (unmigrated) jobs
  still exclude every claim of their project both ways. The staging
  revalidates its project and its ownership token in every admission
  transaction. Production jobs all keep the project grant.
  Recovery composes them
  for this database generation's native generated operations
  (DBF-P1-E2D-B2-WP3-C1, its components accepted within their verified
  scope; closed by DBF-P1-E2D-B2-WP3-C2; E2D-B2 cumulatively accepted and
  closed by the user after E2D-B2-WP3-C2-R1): "Check again" first recovers
  everything else, then enters each such operation as a child job, bounded only by the
  protected share left free (REC-01; no count of its own), and joins them
  all. The engine keeps a job with a running child non-terminal, however
  its own work ended (failure, panic, a retirement's drain), so Node's
  project coordination, released only on a terminal job or a confirmed
  worker exit, covers every entered operation (REC-02, REC-03); "Retry registration"
  and an explicit disposal hand their job over to the same continuations,
  the disposal restricted to its one item. Interrupted preparations and
  executions are classified in the continuations, and what an action
  establishes once issued is written into storage reserved before it. The
  live composition is not activated, so Archive still runs as its
  synchronous body. A native operation that is neither generated nor a
  category's, which production never makes, is still recovered
  synchronously on its own connection, deciding registration authority from
  the complete standing of every round rather than from receipts alone, as
  the shared cleanup does. *Recovery execution (MR-1-WP3, dormant,
  accepted with assigned receivers):* no recovery action holds a worker
  while it waits at its gate, for the database or for capacity. Keep,
  acknowledgement, a reconciliation request and its settlement are decided
  on the records alone, under the ownership of their one operation and, in a
  gated session, without the project grant; what they record is read,
  compared and written in one transaction of the write owner. An adopted
  legacy operation is recovered in the check's job by planning, admitting,
  acting and recording steps, each write an exact transition, under the
  operation's ownership and the project grant, which the check gives up only
  once those operations are done; its explicit disposal is the same recovery
  restricted to one copy. Retirement beginning interrupts no write attempt; once its drain
  has ended, a write attempt still under way stops, observing the drain's
  end itself, whether the client stays connected or not, between the items
  of its substantial loops and, through SQLite's progress handler, within
  its statements, and is rolled back if it had not committed; the write
  owner then opens no store again and reports a store that fails to close
  (D1-INT, DBF-P1-E2D-D1-C1 and its correction DBF-P1-E2D-D1-C2; cumulative
  DBF-P1-E2D-D1 accepted 2026-12-08).
- **Approved direction.** Native ownership of application database access,
  job orchestration, filesystem operations, recovery and scanning follows the
  foundation-first roadmap, which superseded the RC-01 to RC-13 sequencing;
  its first work is the shared database and persistence foundation. No
  production filesystem caller or database responsibility has been migrated,
  and nothing beyond the dormant foundation has shipped.

This document is updated as each migrated responsibility actually ships.

### Governing contracts

These contracts are normative for every change to CreatorCrate, in Node.js
and in Rust. They state the approved target. Where the running system still
behaves differently, the affected section below labels that behavior as
**current transitional behavior**; it is not a target invariant and is not a
precedent for new work.

**Concurrent, non-blocking operation (application-wide, permanent).** The
user's requirement is: "nothing should prevent ANYTHING else from running
ALSO nothing should HOLD UP anything else from running".

- Independent work makes useful progress within and across projects: jobs,
  Scan, asset actions, metadata changes, Release activity, category and
  project operations, browsing and recovery. An operation is not refused, and
  is not made to wait for another operation to finish, merely because that
  operation is active.
- Replacing a refusal with whole-job waiting, a broad asset lock or a broad
  batch lock does not satisfy the requirement. Neither do project-wide or
  job-long exclusion held to simplify coordination.
- Genuinely incompatible physical effects on the same item, and unavoidable
  finite resources (CPU, memory, storage throughput, brief SQLite write
  serialization, atomic filesystem primitives, database replacement), are
  distinct from unnecessary application restrictions. The requirement does not
  demand unlimited resources or physically incompatible simultaneous
  outcomes. Genuine conflicts receive precise affected-item outcomes rather
  than holding up independent work.
- Every proposed material user-visible refusal, wait, serialization,
  admission bound or maintenance exception needs concrete justification and
  explicit user approval before it is implemented. The justification names
  the affected operations, the triggering operations or conditions, the
  concrete risk, the scope and duration, the user-visible consequences, the
  less restrictive alternatives considered, and the user's approval.
  Infrastructure reuse and a reviewer PASS are not justification. This
  contract authorizes no new refusal, waiting or serialization.
- The existing public cancellation contract is preserved: only queued jobs
  are cancellable.
- Current state: the project-wide refusal and waiting described in §4, §10
  and §11, and the synchronous Node.js Scan, asset action, Auto Rename and
  project operations that occupy the application thread, remain in ordinary
  production until their correction or native replacement milestones. The
  replacement roadmap's first milestone (RC-01) establishes this contract; it
  does not implement application-wide concurrency.

**Core ownership boundary.** Node.js retains web responsibilities: HTTP,
sessions, authentication, access authorization, presentation and delivery.
Rust owns the application core: execution, scheduling, shared complete
filesystem operations, scanning, applicable heavy processing, durable
physical effects and recovery. Approved bounded business transactions and
codec dependencies remain narrowly scoped transitional dependencies. Node.js
ownership is not expanded, and the legacy Node.js backend is not being
repaired or modernized: its remaining core responsibilities are replaced by
the Rust core milestone by milestone. Each temporary legacy limitation is
disclosed with its native retirement milestone.

**Approved permanent server direction (L4-SEQ-D04; not implemented).** The
permanent target supersedes in part the boundary above: CreatorCrate becomes
a standalone Rust application server supporting replaceable frontend
clients, with Rust as the permanent authority for authentication and
authorization as well as the application core and database lifecycle. The
Node.js web frontend keeps login presentation, secure credential delivery,
session presentation, authorized request submission and browser security
integration, and its "authentication and authorization integration" below is
web integration with that authority. Authentication storage stays independent
of the application database, its Backup and its Restore. The approved NAA
architecture (recorded by NAA-AUTH-01, accepted; its storage foundation is
implemented dormant by NAA-WP2, nothing activated) supersedes the earlier
undecided session storage and the permanent role of `auth-enablement.json` and
`operator-credential.json`: the permanent authority is one consolidated,
independent, Rust-owned SQLite authentication database, and those files and
the application `sessions` table become existing-install compatibility import
sources ([NAA](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa)).
Current behavior is unchanged: Node.js owns
authentication, sessions, CSRF and access authorization as described in this
document until the separately approved NAA milestone replaces them
([NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#permanent-standalone-rust-server-l4-seq-d04)).

**Approved installation ownership (NAA-WP1-D01 to NAA-WP1-D07; primitive
implemented dormant).** Installation ownership is an exclusive nonblocking Linux
kernel `flock` on an open read-only directory descriptor referring to
`APP_DATA_ROOT` (M1), independent of both SQLite databases and without a
persistent lock file. Startup, authority migration and offline recovery use
the same qualified Linux-kernel environment. Ownership is acquired before
relevant installation-state mutations, stays continuous through startup,
operation, migration, offline recovery and retirement for every relevant
surviving authority holder, and is released only by controlled closure of
the final ownership reference after storage closure and applicable
settlement: there is no ordinary explicit unlock, no stale-lock takeover,
no default descriptor inheritance and no per-request or per-job locking.
`APP_DATA_ROOT` and its containing path must not be externally renamed,
moved, replaced or deleted while ownership may remain active. The permanent
primitive, `InstallationOwnership` in
`native/creatorcrate-native/src/installation_ownership.rs` (NAA-OWN-01;
accepted within the bounded NAA-OWN-01-AUTH-02 scope; its Linux musl
qualification Q15, executed by NAA-QUAL-01-RESUME-01, is formally accepted
by NAA-QUAL-CLOSEOUT-01, completing the deferred installation ownership
qualification), offers acquisition with no unlock,
descriptor access, duplication, adoption or transfer, and one approved
custody extension (MS-R11-02-R2): launching the Rust-led deployment's
frontend with the locked description installed at its creation. Only the
Rust-led entrypoint (NAA-R11-02, Option T2) acquires ownership, in isolated
qualification; the ordinary activation does not. Complete connected
lifecycle ownership beyond the bounded R11-02 prerequisite stays with
DBF-L4-WP2B; deployment environments beyond the formally accepted bounded
NAA qualification remain unqualified, and the default production startup
path stays with DBF-L4-WP2B
([NAA](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa)).
*Subsequent standing
([DBF-L4-WP2B-C](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-c--permanent-production-deployment-and-qualification),
implemented, uncommitted; independent review DBF-L4-WP2B-C-R1 PASS WITH
ASSIGNED RECEIVERS; manual verification pending; not accepted):* the Rust-led
entrypoint is the default production startup path. It is the image's
command and the Compose service's PID 1, and it acquires ownership in every
default deployment ([section 3](#3-runtime-startup-and-shutdown-lifecycle)).
No actual installation has been activated. *Acceptance standing
([DBF-L4-WP2B-CHECKPOINT-02-PREP](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-checkpoint-02-prep--acceptance-finalization-and-checkpoint-preparation)):*
after the independent consolidated review DBF-L4-WP2B-CLOSE-R1, the user
formally accepted DEP-F03, Package C and cumulative DBF-L4-WP2B, each PASS
WITH ASSIGNED RECEIVERS. Complete WP2, full NAA-A01 and cumulative DBF-L4
are not accepted. The candidate's development checkpoint and its
publication each need separate authorization. *Subsequent standing
([DBF-L4-WP2-CLOSE-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2-close-c1--remaining-full-wp2-lifecycle-corrections)):*
the checkpoint is committed and published as `88f57432` (with the pre-WP2B
checkpoint `90682ba2`). The WP2 closing corrections that follow it are an
uncommitted candidate pending independent review; complete WP2 is still not
accepted. *Subsequent standing
([DBF-L4-WP2-CHECKPOINT-PREP](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2-checkpoint-prep--full-wp2-acceptance-finalization-and-checkpoint-preparation)):*
after the independent review DBF-L4-WP2-CLOSE-C1-R1, the user formally
accepted DBF-L4-WP2-CLOSE-C1 and full DBF-L4-WP2, each PASS WITH ASSIGNED
RECEIVERS. The full-WP2 development checkpoint is prepared, not committed;
its commit and publication each need separate authorization. Full NAA-A01,
WP3, WP4 and cumulative DBF-L4 are not accepted, and nothing is activated.
*Subsequent standing
([DBF-L4-WP3-WP1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1--permanent-native-application-database-backup)):*
the full-WP2 checkpoint was committed and published as `ab13b535` (over
`88f57432`; local and actual remote HEAD equal, verified by
DBF-L4-WP2-CHECKPOINT-COMMIT and DBF-L4-WP2-CHECKPOINT-PUSH). Master
supervision concurred with L4-WP3-D01, which is fully approved: WP3 preserves
the existing Settings Backup functionality and configured-storage access to
Backup files and adds no browser download. Complete NAA-A01 acceptance is not
an immediate prerequisite for WP3; its final sequencing stays with master
supervision. WP3 was then authorized and implemented as an uncommitted
candidate pending independent review (see "Native Backup owner" in §15).
*Subsequent standing
([DBF-L4-WP3-WP1-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c1--native-backup-validation-and-retirement-corrections)):*
the independent review DBF-L4-WP3-WP1-R1 returned REVISE for the technical
implementation and for full WP3 readiness (three HIGH findings: read capacity
exhaustion, an unnecessary live database read transaction, uninterruptible
validation during retirement). Their corrections are implemented in the same
uncommitted, unaccepted candidate, pending independent corrective review; WP3
is not accepted. *Subsequent standing
([DBF-L4-WP3-WP1-C2](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c2--staged-validation-concurrency-and-bounded-backup-listing)):*
the user and master supervision approved L4-WP3-D02 (C1's Backup read
subdivisions, provisional under RS-01), L4-WP3-D03 (staged validations must
not occupy every engine execution slot) and L4-WP3-D04 (bounded Settings
Backup pagination and overview aggregation). D04 is implemented in the same
candidate; D03 stopped at a decision boundary (the engine's existing capacity
eligibility cannot take a new dimension within the approved D3-DEC10 result
slot allowance) and is not implemented. Consolidated independent corrective
review is pending; WP3 is not accepted. *Subsequent standing
([DBF-L4-WP3-WP1-C3](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c3--staged-validation-integration-and-metadata-accounting)):*
the user and master supervision approved L4-WP3-D05 Option A (the
`StagedValidations` ledger dimension with the D3-DEC10 allowances amended to
17,107 bytes per slot and 4,390,602 bytes aggregate). C3 integrated and
qualified D03 with every accounting assertion active, then found that the
same dimension widens the authentication operation record that the approved
NAA-WP3-F1 allocation contract counts as O = 1,376 bytes to 1,456 bytes. It
stopped at that decision boundary (C3-D05-B01): the integrated D03 is
preserved in evidence and withheld from the candidate, which is unchanged
from C2. WP3 is not accepted. *Subsequent standing
([DBF-L4-WP3-WP1-C4](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c4--consolidated-staged-validation-and-accounting-integration)):*
the user and master supervision accepted D06-P0 and approved consolidated
L4-WP3-D06 with MS-D06-R5 to R7: O = 1,456 bytes and the consequential
accounting amendments, within unchanged enclosing allowances. C4 restored
the integrated D03 into the candidate and qualified it, with both remaining
staged-validation failure paths, on its final executable with every
accounting assertion active, so concurrent staged validations no longer take
every execution slot. Consolidated independent corrective review is pending;
WP3 is not accepted. *Subsequent standing
([DBF-L4-WP3-BROWSER-01](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-browser-01--focused-rendered-native-backup-qualification)):*
the consolidated independent corrective review DBF-L4-WP3-WP1-C4-R1,
accepted by dedicated supervision, found the cumulative technical
implementation PASS WITH ASSIGNED RECEIVERS and rendered-browser readiness
PASS with zero blocking implementation defects; full WP3 acceptance remains
outstanding for the mandatory rendered qualification. WP3 is not accepted.
That rendered qualification (B02, B03, B04, B05, D04) then passed on the
reviewed worker with no product defect observed; the architecture is
unchanged and WP3 acceptance awaits supervisory disposition. *Subsequent
standing
([DBF-L4-WP4-WP1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp4-wp1--permanent-native-application-database-restore-and-adoption)):*
the user formally accepted DBF-L4-WP3: **ACCEPTED WITH ASSIGNED RECEIVERS**
(C4-R1 and BROWSER-01 each PASS WITH ASSIGNED RECEIVERS, zero blocking
implementation defects; B06 assigned to WP4). The cumulative candidate stays
uncommitted; nothing is activated.

**Independent authentication storage (NAA-WP2-D01 to NAA-WP2-D05;
implemented dormant; NAA-WP2-R1 and NAA-WP2-R2 REVISE, corrected by NAA-WP2-C1 and NAA-WP2-C2; accepted through NAA-WP2-C2 by NAA-WP2-R3: PASS WITH ASSIGNED RECEIVERS).**
`native/creatorcrate-native/src/authentication/` keeps the authentication
authority in its own SQLite database,
`APP_DATA_ROOT/authentication/authority.sqlite3` (schema version 1 with its
own `application_id` and `user_version`, rollback journaling, `synchronous =
EXTRA`, one private connection), and non-secret lifecycle evidence naming
the installation and its eligible store in
`APP_DATA_ROOT/authentication-lifecycle.json`, outside the replaceable store.
A private owner binds installation ownership to the validated location; every
examination, opening, journal recovery, provisioning and evidence publication
borrows it. Ordinary opening admits only an established installation whose
store matches its active evidence; initialization requires an affirmative
provisioning authority that no production code constructs, and missing files
never authorize it; only positively verified legacy files establish an
unconverted installation. Questionable storage is refused, never repaired.
Uncertain outcomes (publication, transaction, closure) fence the owner until
they are settled: durability confirmed, the unclosed connection closed (it
stays in the owner's custody, with ownership, until then). Every examination
first makes the visible evidence durable, so no owner, including one that
replaced another or follows a restart, admits evidence whose publication was
never confirmed. Mounted aliases of the reserved storage are refused as
managed locations, including the storage of a separately mounted
authentication directory or evidence file. It
shares nothing with the application database and is not yet used by any
entry point; credentials and sessions belong to the authentication service
below, legacy conversion, reconstruction and activation to later NAA packages
([NAA](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa)).

**Authentication service (NAA-WP3-D01 to NAA-WP3-D05; implemented dormant,
uncommitted; independent review NAA-WP3-R1: REVISE).** `AuthenticationService` borrows
the enclosing `Installation` owner and owns its one authentication store, so
ownership outlives the service, its failures, uncertain outcomes and
settlement. Password verification and derivation (pure-Rust scrypt with
Node's encoded form, parameter limits and input semantics) run as owned
computations outside any transaction and outside the store, bound to the
owner's lifetime and admitted by a resource admission that production code
cannot yet construct; each result commits in one short `BEGIN IMMEDIATE`
transaction only against the authority snapshot it verified. Persistent
sessions keep the existing token, identifier and expiry representations;
login, logout, global invalidation, password change, enablement and
disablement are atomic, with checked generation advancement; uncertain
mutations release nothing until reconciled from their own postconditions.
Login throttling reproduces the outgoing throttle with per-key ordering. No
entry point, transport or request authorization uses it yet
([NAA](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa)).

Independent review NAA-WP3-R1 returned REVISE: outstanding obligations,
uncertain-mutation custody and accepted computations live in the service and
do not survive its failure or destruction; reconciliation correlates
mutations numerically; credential parsing and authority loading allocate
before admission, and the admission is test-only. The approved correction
NAA-WP3-C1 (C1-D01 to C1-D05) moves those obligations into a holder owned by
the native execution session, which retains the `Installation` authority
until positive release eligibility; runs credential computation in one-shot
child processes of the native executable under bounded process custody
within RET-01; services authentication transactions on the one private
connection through owned typed commands; and accounts the whole operation
lifetime in new ledger dimensions. The first C1 assignment restored the
original workspace profiles and stopped at the launch mechanism (decision
NAA-WP3-C1-G3). With C1-G3-D01 and C1-G3-R01 approved (the already-locked
`libc` as a direct dependency; a fork-based launch under ordinary
unprivileged Docker), NAA-WP3-C1-RESUME-01 implemented the correction
dormant (uncommitted, review pending): `AuthenticationAuthority` owns the
`Installation` and every obligation, its `AuthenticationService` borrows it;
accepted operations are owned records driven without blocking; credential
work runs in `--credential-computation` children of the native executable,
created by `authentication::launch` (all signals blocked around `fork`, only
async-signal-safe calls before `execve`, an explicit descriptor allowlist,
`SIGKILL` on the launching thread's death, a parent-identity check, custody
from `fork`'s return to `wait4` reaping); the ledger's Authentication,
CredentialComputations and AuthenticationSettlement dimensions have no
production capacity, so credential computation stays dormant until the
returned numerical decisions are made. G1 and G2 are not complete.
NAA-WP3-C1-RESUME-02 completed C1-D04 dormant (uncommitted, review pending):
the session's authentication owner (`authentication::owner`, one thread per
execution session, on the write owner's pattern) establishes and holds the
authority, serves bounded typed commands under submitter reservations made
before the inputs are materialized, drives accepted operations itself and
answers through `Send + 'static` recipients (independent review NAA-WP3-R2
found these reservations taken after the inputs were built; NAA-WP3-C2
corrects it); a job continuation waits for it
holding no worker (`Wait::Authenticate`, `Completion::Authenticated`). The
engine installs the owner over its own ledger
(`Engine::install_authentication`) and retires it with the session under the
same RET-01 deadline: accepted operations are interrupted at once, the
authority settles by the deadline, and an authority whose settlement did not
complete is retained on the owner's thread, still owning the installation
exclusion and every outstanding obligation, never dropped; the session's
retirement reports it unjoined. Nothing composes the owner in production.

Independent review NAA-WP3-R2 returned REVISE (R2-F01 to R2-F07). It closed the
original findings F01, F06, F07, F08 and F09; F02, F03, F04/G1 and F05/G2 stay
incomplete. The RESUME-02 owner's custody rested on its own strong reference,
so it could outlive every caller able to settle it. Consequential answers
released their reservations before delivery. Production kept an unbounded
history of observations. Inputs, the opened authority and child buffers were
allocated before or beyond their reservations. Short operations had no
protected headroom at the reservation boundary. Opening and standing used the
historical five-second busy timeout after the drain. The descriptor fallback
stopped at the current soft limit. NAA-WP3-C2 (C2-D01 to C2-D05 approved)
was reviewed by NAA-WP3-R3 (REVISE). The dormant NAA-R11-01-WP1
candidate advances the authentication lifecycle portion of DBF-L4-WP2B.
NAA-R11-01-R1 returned REVISE, and NAA-R11-01-C1 corrected retirement
boundary preservation. The user formally accepted NAA-R11-01 through C1
(NAA-R11-01-R2: PASS WITH ASSIGNED RECEIVERS; MS-R11-R1 to R4 satisfied,
R3-F01 and R3-F02 closed). WP3 keeps R3-F03, R3-F04, structural resource
accounting, numerical allocations and bounded G1/G2; DBF-L4-WP2B keeps
connected supervision, governed termination, confirmed exit and final
exclusion release.

- **Custody and startup.** C2 demonstrated a test caller holding the unique
  handle. R3 rejected the last-handle abort. The process root in
  [lifecycle.rs](native/creatorcrate-native/src/lifecycle.rs) keeps the
  installation through construction, enables opening after storing custody
  and lends the engine a `Submitter`. RET-01 reaches a blocked opening and
  remains in force after engine destruction. The root and engine each keep
  the earliest drain and deadline either has received. A later request or
  poll never recomputes or extends them. An engine that is already retiring
  when handed over passes its boundaries to the root, and authentication is
  not opened. Only verified settlement and
  closure return the still-locked installation. Connected process coverage
  and confirmed termination remain with WP2B. See the [focused evidence](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-r11-01-wp1--enclosing-execution-and-authentication).
- **Commands.** Commands are reserved from a checked `Sizing` before their
  inputs exist (`Admitted`).
- **Delivery.** Answers carry their reservations and results until a
  recipient accepts them. A recipient that is gone hands them back, and the
  answer gets an explicit counted terminal disposition (`unreceived`). Held
  settlement and session output stay owned until then.
- **Reservations.** Credential work leaves a configured short-operation
  headroom of count and bytes free in the Authentication and
  AuthenticationSettlement dimensions. Every refusal is classified with
  `Ledger::reserve_beside` (NAA-WP3-C3, R3-F03) against complete simultaneous
  demand: the standing and the operation's own reservations beside the
  request and the headroom. Demand that can never fit is a resource limit;
  only releasable occupancy is reported as in use, for new work only.
- **Authority sizing.** The authority keeps a standing reservation for its
  fixed tables, connection allowance (page cache and fixed working state) and
  five copies of the materialized authority text (one Rust copy and four for
  SQLite's own copies while a statement reads or writes it). Sizes are read
  with SQLite `octet_length` (no value load in the bundled 3.54.1) before any
  read. A larger authority grows the standing reservation without waiting.
  An installation that cannot operate normally within the configured
  envelope (its standing, a short operation, settlement, its smallest
  required credential operation or that operation's computation) is refused
  normal establishment as `Unsupported` (NAA-WP3-C4-D03), the installation
  returned with its credentials, sessions and configuration unchanged and
  nothing disabled. A reopened authority that can be held but cannot operate
  serves recovery, maintenance, logout and invalidation only. Neither is
  corruption or an invalid credential.
- **Completion ownership (NAA-WP3-C4-D01, C4-D02).** Each accepted
  operation reserves before acceptance room for the largest authority and
  session row that can exist while it is outstanding. A password change or
  enablement reserves the growth of outstanding unread operations and its
  own standing entitlement before it is accepted. It commits only an
  authority that can operate, and the standing keeps only what the actual
  result needs. Accepted work never needs fresh admission.
- **Maintenance (R3-F04).** The authority holds a standing maintenance
  reservation (one unit in each dimension) from establishment to release. The
  expired-session sweep uses only it, runs on the owner's existing driving
  loop and from lookups, never needs fresh admission and advances its
  schedule only once its removal is established.
- **Retirement.** Every connection is interruption-bound from its first
  connection attempt, and running children are killed before a batch that may
  wait.
- **Child process.** The child reads an announced request length exactly.
  Historical Base64 decoding allocates exactly the emitted bytes.
- **Descriptors.** The close fallback enumerates `/proc/self/fd` until a
  confirming pass and exits before computation otherwise.

- **Allocation (NAA-WP3-F1).** `authentication::allocation` calculates the
  three dimensions' capacities, the short-operation headroom and the
  connection and per-child allowances from one installation's examined facts,
  with checked arithmetic: the materialized authority and session
  representation in the database's encoding (UTF-16 half as large again,
  growth three bytes a character), the transitions' growth entitlements and
  the installed credential's computation at the body maximum. Counts are
  fixed (Authentication 17: 10 credential, 4 short, 2 protected, 1
  maintenance; settlement 17, 4 kept); bytes follow the installation. One
  computation, or two only where the effective processors and memory support
  them beside the deployment's aggregate; one whenever that cannot be
  established. An uncountable allocation is the installation's
  incompatibility (`Unsupported`). The authority records the facts its own
  accounted examination established. Supplying them and the aggregate before
  the ledger is constructed is the connected composition's (DBF-L4-WP2B).

C3 returned installation-specific sizing formulas
([progress record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp3-c3--authentication-completion-and-installation-specific-resource-accounting)).
NAA-WP3-R4 returned REVISE: accepted work could need fresh ordinary
reservation when the authority grew (R4-F01), a replacement could commit an
authority the envelope cannot serve (R4-F02), and establishment checked no
computation envelope (R4-F03). The user approved C4-D01 to C4-D05,
implemented by
[NAA-WP3-C4](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp3-r4-and-naa-wp3-c4--final-resource-and-admission-corrections):
completion ownership, precommit authority compatibility, refusal of
incompatible establishment, an explicit SQLite page cache and resource-aware
computation concurrency (`jobs::envelope`). NAA-WP3-R5 returned PASS WITH
ASSIGNED RECEIVERS: R3-F03 and R4-F01 to R4-F03 closed, C4-D01 to C4-D05
satisfied, structural G1 and bounded G2 suitability established. The user
approved the corrected allocation contract in both computation
configurations, installed by
[NAA-WP3-F1](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp3-r5-and-naa-wp3-f1--final-allocation-implementation)
(dormant, uncommitted). The independent final closeout NAA-WP3-FR1
confirmed the cumulative result, and the user formally accepted NAA-WP3
through F1: PASS WITH ASSIGNED RECEIVERS. The service stays dormant and
uncommitted, with nothing activated or deployment-qualified. Production
authentication startup allocation and connected lifecycle composition stay
with DBF-L4-WP2B.

**Legacy authority transfer (NAA-WP4-D01 to D06, NAA-WP4-R1 to R5;
approved, implementation authorized as one dormant package).** An
exclusive, recoverable, one-time conversion of the outgoing JSON authority
and eligible historical application sessions into the independent
authentication store, under continuous installation ownership and an
affirmative handoff authority supplied only by the enclosing composition
(DBF-L4-WP2B), with a supplementary `F_GETLK` probe for foreign holders of
the application database. Boundaries: B1 `Preparing(Conversion)` evidence;
B2 a prepared, validated store; B3 irreversible retirement (a directory
sentinel exchanged into `auth-enablement.json` with `RENAME_EXCHANGE`, the
credential retired by no-replace rename into
`authentication-retired/<store identity>/`); B4 Active evidence. Before B3
only positively identified conversion-owned artifacts may be removed and
preparation repeated; after B3 recovery rolls forward only and fails closed
without the exact prepared authority. Conversion resources are held in idle
CredentialComputations capacity. Implemented dormant as
`Installation::convert` in `authentication::conversion` (uncommitted;
focused ext4 verification with the actual outgoing Node modules passed;
not accepted). The independent review NAA-WP4-R1 returned REVISE:
primitive qualification after B1 (R1-F01) and process-lifetime retention
of probe descriptors (R1-F02). NAA-WP4-C1 corrects both (dormant,
uncommitted, closeout pending): placement and primitives are qualified
before B1 on the root's own mount with qualification objects removed by
recorded identity, each probe descriptor lives for one probe and is opened
and closed only while the process holds no other descriptor of the object,
and a repeated preparation is examined only under the conversion
reservation. Its closeout NAA-WP4-C1-R1 returned REVISE: an exceptional
probe descriptor was retained unowned and repeatably (C1-R1-F01), and mount
identification required Linux 5.8 (C1-R1-F02); NAA-WP4-C2 corrects both
(dormant, uncommitted, final closeout pending). A probe descriptor that
cannot be closed safely is owned by the enclosing installation owner's
custody, under a process-wide probe fence that admits no further probing,
so at most one exists in the process; it is closed only when no other
descriptor of the file remains (C2 at the owner's drop, C3 by checked
settlement, below). The handoff's in-process exclusion
of the application database stays mandatory (DBF-L4-WP2B). The mount
identity comes from `statx` where reported, otherwise from procfs fdinfo
for a descriptor of the object itself, with no kernel minimum. Its final
closeout NAA-WP4-C2-R1 returned REVISE: C1-R1-F02 (mount identification)
is independently closed, but C1-R1-F01 stays open through C2-R1-F01, the
sole remaining blocker: the owner's drop forgot a descriptor whose safe
closure could not be confirmed and then released installation exclusion,
and the enclosing lifecycle did not consider probe custody before release.
Every other WP4 function remains independently suitable. NAA-WP4-C3
corrects it (dormant, uncommitted): probe
custody is settled by checked, non-consuming settlement within the
installation's closure settlement, which `lifecycle::retire` requires for
release eligibility. Unsettled custody keeps the descriptor owned, the
installation in the execution root and its exclusion held, and is reported
as `AuthError::ProbeCustody`; a later retirement settles and releases it.
The fence is never reopened. Destruction contrary to eligibility is a
defensive backstop, not settlement: descriptor and exclusion are kept for
the process. The focused independent final closeout NAA-WP4-C3-R1 closed
C2-R1-F01 and, cumulatively, C1-R1-F01 (C1-R1-F02 was already closed), and
the user formally accepted NAA-WP4 through C3: PASS WITH ASSIGNED RECEIVERS.
WP4 stays dormant and uncommitted. Nothing invokes it in production and no
production activation is authorized; the in-process exclusion of the
handoff, the connected lifecycle and production handoff stay with
DBF-L4-WP2B, and storage and kernel qualification with deployment
qualification.

**Native authorization, CSRF and ownership (NAA-WP5; opening boundary
NAA-WP5-P0, assessment only, no mechanism approved).** The mandatory
pepper-loss receiving assessment (NAA-REC-01, NAA-SR05) is recorded in the
[progress ledger](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp5-p0--native-authorization-and-ownership-opening-assessment).
Source-established: the pepper keys disabled-mode CSRF and Page deletion
Undo directly (as its string) and every creation-operation key through HKDF
(as hex-decoded bytes), including the installation identifier carried by
every ticket; the creation ledger, its admitted and terminal receipts and the
committed business content do not depend on the pepper, and admitted or
terminal rows are never deleted. Pepper loss therefore makes historical
ownership, tickets and fingerprints cryptographically unverifiable without
changing any completed outcome; an admitted, unresolved operation can then
no longer be completed, listed, inspected or closed by anyone, while it can
also never execute. Whether that is acceptable is returned for decision; the
destructive reconstruction portion of NAA-WP7 stays gated. The proposed
request-bound authorization, CSRF and ownership mechanisms are returned for
decision, not approved.

*Subsequent standing (NAA-WP5-D, approved by the user; recorded before
dependent implementation).* NAA-REC-01 is reconsidered: the original pepper
stays in the consolidated authentication database, the sole operational
authority; **Option C** makes it independently recoverable through a
versioned, operator-managed, encrypted recovery export holding only the
pepper and its bindings, in operator-confirmed independent custody, with no
cloud upload, no Backup or Restore integration and no ordinary runtime
dependency (NAA-REC-D01 to D07); **Option B** is the ultimate safe-loss
fallback (accurate accounting of affected admitted creation operations,
separately authorized no-effect closure only where no business effect and no
later execution are established, otherwise preserved unresolved standing);
**Option A is rejected** as a complete permanent solution. Export,
encryption, recovery binding and reconstruction were then not implemented and needed
later approval of their exact dependency, format and procedure (returned by
NAA-WP7-A as NAA-WP7-A-D01 to D06, since approved and implemented by
NAA-WP7-A; reconstruction implemented by NAA-WP7-B-RESUME-01). WP5-D01 to
D03 with refinements WP5-R1 to R3 are approved: request-bound native
authorization at actual protected operation acceptance with definitive
ordering against security transitions (WP5-C), fixed-purpose native
derivation and verification (WP5-A) and correlated multi-frame sensitive
input on protocol 3 (WP5-B), in that sequence. The bounded WP5-A
implementation is recorded in the
[progress ledger](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp5-a--permanent-native-security-derivations);
nothing of it is activated, and no application request is authorized
natively before WP5-C.

*Subsequent standing.* The user formally accepted **NAA-WP5-A** after the
independent review NAA-WP5-A-R1: PASS WITH ASSIGNED RECEIVERS. It stays
dormant. Native refusal of malformed non-ASCII CSRF input is accepted; its
HTTP presentation is assigned to WP5-C/WP6. The receivers are:

- `ResolvedSession` confinement and `Security` reservation lifetime, by the
  package that introduces the affected use.
- The fingerprint set-sort workspace, by WP5-C unless an earlier package
  introduces its first consuming path.

**NAA-WP5-B** (permanent authentication communication) is authorized. It
stopped at its mandatory allocation gate before any dependent implementation:

- *Covered.* Multi-frame assembly into the final inputs under the request's
  own authentication-owner reservation, and everything downstream of it.
- *Not covered.* The per-session receiving state and the protected delivery
  ownership of authentication results.

The consolidated requirement NAA-WP5-B-ALLOC-01 is returned for approval
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp5-b--permanent-authentication-communication-allocation-gate)).
No transport, Node.js or browser behaviour changed.

*Subsequent standing.* The user **approved NAA-WP5-B-ALLOC-01** with the
supervisory refinements ALLOC-R1 to R3, and WP5-B resumed (NAA-WP5-B-RESUME).
The allocation-gate STOP standing is superseded; its evidence and procedural
disclosures stay as recorded. The approved allowances are bounded ceilings,
not startup allocations:

- Native, per connected session: 16 delivery descriptors of 256 bytes, 16
  receiving slots of 640 bytes, 16 recipient allocations of 64 bytes and a
  32-byte table charge, 15,392 bytes in all. Descriptors 521 to 537;
  protected communication 3,083,680 bytes; total communication 38,130,288
  bytes.
- Node.js, per connected session: 4,193,696 bytes of dedicated
  communication, for a total of 175,900,304 bytes.
- ALLOC-R1: the 16-entry bound holds from request assembly through
  admission, execution, retention, delivery and actual consumption to
  failure settlement; a unit is never reusable while its earlier delivery
  ownership is unaccounted, and transmission alone is not consumption.
- ALLOC-R2: stalled ordinary input never exhausts the receiving capacity
  protected authentication operations and accepted-work settlement need; a
  slot or protected descriptor establishes no authorization.
- ALLOC-R3: every controllable sensitive buffer is cleared, duplication and
  lifetime are minimized, and representations that cannot be cleared
  (immutable JavaScript strings, runtime-managed copies) are disclosed, not
  claimed cleared.

No further capacity, redistribution, resource dimension, thread, exchange or
frame limit, or deployment minimum is approved. WP5-A stays formally
accepted; the WP3-F1 authentication allocations are unchanged.

*Implementation standing (dormant, uncommitted, not accepted; NAA-WP5-B-R1
returned REVISE, corrected by NAA-WP5-B-C1, see below).*

- **Typed correlated requests.** A correlated job session that asks for the
  `authentication` capability carries these on the protocol 3 transport:
  - `auth_begin` declares the operation and the exact UTF-16 form of each
    input.
  - `auth_input` carries Base64 UTF-16LE pages within the 65,536-byte frame.
  - `auth_query`, `auth_release` and `auth_resolve` are protected control
    for the request's owner token.
- **Worker side** (`protocol::authentication`). Each session holds a 16-slot
  table:
  - Receiving takes the slot, the fifth-pool descriptor and the owner's
    reservation before any input exists.
  - Each request is retained until its release.
  - Its answers return through an owner-bound recipient, which hands an
    undelivered answer back for disposal.
  - The 10 credential slots are kept apart from the short operations.
- **Node side** (`src/native/authentication-client.js`, one client per
  session). It mirrors these bounds, releases a result only after the
  caller's `consume` has finished, and settles an uncertain outcome once,
  never replaying it. It limits no input: each page is encoded on its own,
  under a page permit, into a cleared workspace of at most 36,864 bytes.
  Each request is released at most once, and stays admitted until that
  release is confirmed or the session's exit is.
- **Secrets.** No persistent pepper, signing secret or CSRF secret
  crosses the boundary.
- **Clearing.** Controllable native and Node.js copies are cleared.
  Immutable JavaScript strings and runtime or kernel copies are disclosed as
  not cleared.
- **Activation.** No composition installs an owner, so nothing is
  activated.
- **Remaining for WP5-C and WP6.** Application operation acceptance,
  revocation ordering, fingerprint integration and HTTP presentation remain
  with WP5-C and WP6.

*Review standing (NAA-WP5-B-R1: REVISE).* The independent review found one
blocking finding and three further corrections, all assigned to
NAA-WP5-B-C1. C1 is implemented dormant and uncommitted, and its focused
verification passed. It awaits focused independent closeout; WP5-B is not
accepted.

- **WP5-B-R1-F01 (blocking).** The Node.js client refused inputs above an
  aggregate 102,380 UTF-16 code units and allocated a whole-request
  UTF-16LE buffer, narrowing the supported HTTP contract (an out-of-body
  operator username, URL-encoded and JSON disablement bodies, single fields
  of enablement and password change).
- **N1.** The progress record still listed NAA-WP5-B-ALLOC-01 as
  unapproved.
- **N2.** A failed consumed release was followed by a contradictory
  surrendered release, whose failure was swallowed, and the client's
  ownership counters were returned without a confirmed disposition.
- **N3.** The worker's first typed decoding could keep an uncleared owned
  copy of an escaped `auth_input` `data` string.

*Corrections (NAA-WP5-B-C1).*

- **F01.** The aggregate refusal is gone, and no other input limit replaces
  it. Inputs are encoded page by page (36,864 bytes, 49,152 Base64
  characters) into a workspace taken under a page permit and cleared on
  every exit. Exact UTF-16 code units and field boundaries are kept, and
  the native owner classifies capacity.
- **N1.** The stale progress entry is corrected; the gate's STOP evidence
  stays.
- **N2.** Each request is released once: consumed after its consumer
  finished, or surrendered after a failure. Ownership ends on a reported
  release, or on the worker's answer that it holds no such request or
  owner. A refused, unsent or unanswered release is never followed by
  another; the admission stays counted until the session's confirmed exit.
  A consumed result stands whatever its release's fate.
- **N3.** The typed decoding's owned copies of escaped strings clear
  themselves when dropped: on completion, on a refusal, on a parse failure
  and when a duplicate replaces them. `serde_json`'s internal scratch is
  disclosed as not cleared.

ALLOC-01 is preserved: native 15,392 bytes per session and 537 descriptors;
Node.js 4,193,696 dedicated bytes, of which the mutable workspace now uses at
most 8 × 36,864.

*Acceptance standing (recorded by NAA-WP5-C before its source changes).*
The user **formally accepted NAA-WP5-B through C1: PASS WITH ASSIGNED
RECEIVERS**. The independent closeout NAA-WP5-B-C1-R1 established that
F01 (complete historical input compatibility), N1 (stale documentation), N2
(confirmed result release ownership) and N3 (sensitive decoded-copy
handling) are closed; that the approved allocations are preserved; that
protected capacity and retirement are suitable; and it verified 144 native
tests, 75/75 connected Node.js checks, and 206 Node.js unit tests passed
with 5 skipped. No bounded WP5-B blocker remains. WP5-B stays dormant and
uncommitted. A count correction: the connected run r03 cleared 532
sensitive frames and the final run r05 cleared 534; the progress record had
attributed 532 to both. The receiving requirement stays assigned: connected
communication must not remain indefinitely degraded by accumulating
inaccessible retained result ownership (WP6 and the connected lifecycle).
**NAA-WP5-C (request-bound native admission with definitive ordering) is
authorized**; WP5-C and cumulative WP5 are not accepted.

*WP5-C implementation standing (dormant, uncommitted, not accepted; awaiting
independent review).* Once a session's engine has an authentication owner
(only the Rust-led connected composition of NAA-R11-02 installs one, in
isolated qualification; the ordinary activation does not start it), the protocol dispatch accepts a
protected request only under its own authority. That covers new work, control
and the authorizing `job_proceed` page (state-changing); status, results and
application reads that present no delivery owner (reading); and the recovery
reads. The authority resolves that authority (`authorize`) from the request's
own cookies, CSRF evidence and, for a keyed creation, its ticket and intent.
Each resolution is consumed by one acceptance. The admission gate orders
acceptance against every revoking transition:

- Transitions commit under its exclusive side and advance the revision
  afterwards.
- Resolutions read the revision before the durable authority.
- Acceptance re-checks revision, fence and expiry under its shared side,
  which it holds until the engine has accepted.
- An uncertain commitment fences admission until reconciliation.

Accepted work is settled, retained, delivered and released under its
acceptance's authority; subsequent user-directed actions need current
authority. Native keyed category creation accepts only the claims, owner
key, fingerprint and intent its request's authority derived. Residual
Node.js services keep direct database capability and their own
middleware until migrated, so application-wide containment of a
compromised Node.js process is not claimed. Browser route adoption is
WP6. See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp5-c--authoritative-native-operation-admission).

*Review standing and correction (NAA-WP5-C-C1, uncommitted, review
pending).* The independent review NAA-WP5-C-R1 returned REVISE with four
blocking findings: protected acceptance boundary bypasses (F01),
authorization reservation ownership (F02), a one-frame limit on keyed
creation input (F03) and cross-operation authorization substitution (F04).
It also found the fixed-purpose native receiving interfaces incomplete; they
stay within WP5. The security transition ordering, conservative global
revision invalidation, keyed-creation binding, accepted-work settlement and
WP5-B communication ownership were found suitable and are preserved. C1
corrects the findings in place:

- Every protected request needs its own authority, except `job_query`,
  `job_status` and `result_read` presenting an `owner` the worker verifies
  as this correlated session's own delivery owner of that job or result.
- An authorization binds one typed action and a digest of the request's
  actual target, compared again at acceptance. A keyed-creation binding
  opens only the category-catalogue continuation's `job_proceed`.
- Each authorization or fixed-purpose derivation is one Authentication unit
  from admission to confirmed release, with every subordinate step inside
  it.
- Keyed-creation ticket and intent travel as paged authentication inputs.
- Native fixed-purpose derivations serve pre-login and visitor CSRF, Page
  Undo ownership and tokens, the creation owner key and installation
  identity, ticket verification and the version-1 fingerprint, each for the
  requester its own evidence establishes. No secret or generic signing
  function is exposed.

Creation ticket issuance is not native: its eligibility lives in the
creation ledger the outgoing orchestrator writes, and the authority to
establish it natively is returned as a policy decision. No allocation
changed. WP5-C and cumulative WP5 are not accepted. See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp5-c-c1--authoritative-admission-correction).

*Creation ticket issuance (NAA-WP5-C-C2, approved; C1 delivered but not
independently accepted).* The user approved Option C, decisions NAA-TKT-D01
to D06 and the bounded C2 implementation. Option C composes the existing
creation ledger with Rust authentication: the `creation_operations` ledger
stays authoritative for an operation's identity, scope, generation,
eligibility, ownership, deadline and standing, and Rust authentication for
the requester, its CSRF evidence, the derived owner key, the pepper and
ticket cryptography. This narrowly amends L3-D2 by moving generic original
and recovery issuance and recovery eligibility into Rust, through the
existing engine, writer and authentication owner. Authentication never
writes the application database. There is no second ledger and no new
schema. Browser adoption and retirement of the outgoing Node issuance stay
with WP6.

C2 is implemented dormant and uncommitted, pending review:

- Four request-bound actions issue tickets. `creation_issue`,
  `creation_prepare` and `creation_recover` need the request's own verified
  CSRF; only `creation_resume`, which reads an accepted operation and issues
  a verification-only ticket, needs none. (C2 classified `creation_prepare`
  as a CSRF-free `GET` page; NAA-WP5-C-C3 corrected that: a form's `GET`
  page issues nothing, and its original preparation is a CSRF-protected
  request.) Each authorization binds the exact type, scope, ordinary or
  exclusive issuance and recovered operation, and carries the owner key the
  authority derived.
- Acceptance is the engine's admission of one phased `creation_ticket`
  continuation under that admission. The write owner then runs one ledger
  transaction (`persistence::issuance`): issuance with its exclusive check,
  or read-only recovery eligibility, under every registered type's own scope
  rule.
- Only after commitment does the authentication owner sign the `cco1`
  ticket of the committed row, or the `ccr1` ticket of an eligible row.
  There is no generic signing request.
- A lost confirmation is reconciled by the exact operation identity. The
  held result reports each failure and delivery disposition.

No allocation changed. See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp5-c-c2--native-creation-ticket-issuance).

*Final corrective review NAA-WP5-C-FR1: REVISE (correction NAA-WP5-C-C3).*
The independent reviewer closed WP5-C-R1 F01 to F04, the C1 fixed-purpose
interfaces, historical multi-frame input compatibility, request-bound
authorization confinement and single-parent authorization ownership. It found
suitable the ordinary and exclusive issuance policy, the scope rules of all
16 registered creation types, recovery eligibility and ticket semantics,
definitive acceptance ordering, the separation of authentication and ledger
authority, the existing generation fencing and the repository and evidence
preservation. Three C2 blockers remain: B1, original issuance through
`creation_prepare` without CSRF (the statement above that a native form's page
issues an original ticket without CSRF is inaccurate: no production `GET`
route legitimately issues a fresh deliver-capable ticket); B2, a retained
ticket readable through `job_query` without the job's delivery owner; B3, a
signing reservation made before the ledger write that does not hold the
complete signing working allocation, so signing reserves more after
commitment. Two product observations follow: N1, the four issuance requests
lack submission ordering; N2, the retained ticket is an ordinary `String`.
C3 corrects all five. WP5-C and cumulative WP5 are not accepted.

*NAA-WP5-C-C3 corrections (dormant, uncommitted, review pending).*

- **CSRF (B1).** `creation_prepare` is a write action: every original
  issuance, ordinary or exclusive, in either authentication mode, needs
  current request-bound authority and verified CSRF. `creation_resume` stays
  a read: read-only, verification-only `ccr1`, never a row.
- **Delivery (B2).** A `creation_ticket` job is queried, transitioned and
  released only by the exact live delivery owner of that job (existing
  correlated `Owners`); an ordinary `job_query` or `job_cancel`
  authorization is no substitute, and a session without delivery ownership
  can neither accept an issuance nor address its job. Other job kinds keep
  their query semantics.
- **Signing reservation (B3).** The request reserves its signing's complete
  Authentication need before acceptance (`Sizing::ticket`: unit, request,
  answer and `SIGNING_BYTES`, the operation bookkeeping, the keys' covering
  reservation, the pepper's examination and the ticket's working texts). The
  job holds it through the writer, commitment, reconciliation, signing and
  settlement; signing runs within it and reserves nothing more. The keys
  derive from the pepper alone, read into fixed storage, so the need no
  longer depends on the authority's size, which a later authority-changing
  operation may grow. A shortfall refuses only the unaccepted request,
  retryably (`authentication_busy`).
- **Ordering and clearing (N1, N2).** The four issuance requests share the
  transport's submission key with `job_submit`. The signed ticket moves into
  the retained outcome as a clearing representation (`Zeroizing<String>`;
  `CreationTicket` clears on drop), and the reply tree's copy is cleared once
  the frame is encoded.

No allocation, capacity, thread or dimension changed. See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp5-c-c3--creation-ticket-authority-and-settlement-correction).

*Formal acceptance: NAA-WP5-C through C1, C2 and C3, and cumulative NAA-WP5
(PASS WITH ASSIGNED RECEIVERS).* The user formally accepted both after
NAA-WP5-C-C3-R1 independently established closure of every remaining product
finding. Preserved: the closure of WP5-C-R1 F01 to F04 and of FR1 B1 to B3,
N1 and N2; the complete fixed-purpose native security interfaces; native
ticket issuance and recovery eligibility for all 16 registered creation
types; definitive operation acceptance ordering; accepted-work settlement;
and every approved allocation. Assigned receivers: NAA-WP6 (browser route
adoption and HTTP presentation, including the ordinary refusal of malformed
non-ASCII CSRF; adoption of the residual Node.js services and of native
issuance, with retirement of the outgoing Node.js issuance; live transitions;
the connected-session retained-ownership receiver; Social Preparation
capability preservation; disabled mode over a connected installation),
NAA-WP7 (NAA-REC-D01 to D07, recovery export, emergency recovery and
deployment qualification) and DBF-L4-WP2B (connected lifecycle composition).

*NAA-WP6 (authorized; stopped at its opening lifecycle dependency,
NAA-WP6-DEP-01).* WP6 is authorized to connect the existing web frontend to
the permanent Rust authentication authority in an isolated nonproduction
composition. It requires a running native composition that holds installation
ownership and an installed authentication owner over a ledger carrying the
installation-specific authentication allocation. None exists: `lifecycle::start`
has no caller outside tests, the protocol compositions construct engines with
no authentication capacity, so every typed authentication request is answered
`authentication_unavailable`, and `src/server.js` still composes the outgoing
authority. Building that composition (installation ownership with conversion
in startup order, accounted pre-ledger examination and startup allocation
construction, owner launch through `lifecycle::start`, supervision, governed
retirement, confirmed exit and release through `lifecycle::release`, and the
in-process application-database exclusion of the handoff) is assigned to
DBF-L4-WP2B, which receives the integration of the accepted NAA authority into
the connected composition. WP6 stopped before any source change. The outgoing
Node.js authentication remains the only operational authority, and no
connected composition exists. WP6 and cumulative NAA are not accepted. See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6--connected-web-authentication-and-authority-adoption).
*Subsequent disposition:* NAA-WP6-DEP-01 is resolved by the formal acceptance
of NAA-R11-02 through C1 (below), and WP6 resumed under NAA-WP6-RESUME-01,
which adopts the accepted Rust-led composition. The record above is kept as
the stop's historical standing.

*Formal acceptance: NAA-R11-02 through NAA-R11-02-C1 (PASS WITH ASSIGNED
RECEIVERS).* The independent review DBF-L4-WP2B-R11-02-C1-R1 established
closure of F01 (premature installation ownership release), F02 (startup
termination race and duplicate retirement deadline), F03 (governing
documentation discrepancies) and N2 (inaccurate release-contention
diagnostics), and the user formally accepted the permanent connected
lifecycle prerequisite. This resolves NAA-WP6-DEP-01 and authorizes WP6 to
resume. It implies no complete DBF-L4-WP2B, L4 or production acceptance.
Assigned receivers: R1-N1, conservative interrupted-initialization disposal
(NAA-WP7); R1-N3, exceptional frontend launch cleanup (remaining DBF-L4-WP2B
process supervision and deployment qualification); R1-N4, qualification
fixture residue (nonblocking, no further action); C1-R1-O1, secondary writer
closure paths that discard close errors (a mandatory permanent Rust
correction, remaining DBF-L4-WP2B); C1-R1-O2, exit-status alignment of a
joined-thread closure failure (remaining DBF-L4-WP2B; the documented
behavior is corrected below). The absence of direct writer-close-failure
injection is an accepted bounded verification limitation. *Subsequent
standing:* R1-N3, C1-R1-O1 and C1-R1-O2 are implemented by DBF-L4-WP2B-A,
pending its independent review. *Subsequent standing:* that review, A-R1,
returned REVISE (F01 status precedence, F02 late observation, F03 hosted
ledger lookup); the user approved A-D01 and A-D02, and DBF-L4-WP2B-A-C1
corrected the three findings. Its independent corrective review, A-C1-R1,
returned REVISE: F01 and F03 closed, F02 only partially corrected, and
A-C1-R1-F01 (the final release and its confirmation could escape the
retirement deadline) the sole remaining blocker, which DBF-L4-WP2B-A-C2
corrects (its final independent review A-C2-R1 returned PASS WITH
ASSIGNED RECEIVERS, and the user then formally accepted Package A; the
remaining sequence is Package B, A-D02, Package C, then the cumulative
WP2B review; Package B is implemented, its independent review B-R1 returned
REVISE, and its correction DBF-L4-WP2B-B-C1 awaits independent corrective
review); A-D02
limitation B, the historical credential examination's initial reservation
accounting, is a mandatory remaining WP2B receiver. *Subsequent standing
(DBF-L4-WP2B-D02):* B-C1-R1 returned PASS WITH ASSIGNED RECEIVERS and the
user formally accepted Package B, its receivers B-C1-R1-N01 and N02
assigned to Package C; A-D02 limitation B is implemented, uncommitted and
awaiting independent corrective implementation review, and limitation A
keeps its receivers. Every resource
and deployment obligation (Q15 musl, A21 executable and image, supported
storage, Windows-backed `EINVAL`, conditional descriptor and kernel
facilities, cgroup compatibility, integrated aggregate resources, Docker's
outer stop allowance) then stayed open (Q15, the A21 executable and image
packaging, Windows-backed `EINVAL` through NAA-QUAL-D02 and the stop
allowance for explicit invocation have since been dispositioned by
NAA-QUAL-CLOSEOUT-01; the rest remain with their receivers), and
production activation stays
prohibited.

*NAA-WP6-RESUME-01 connected web authentication (implemented, nonproduction,
uncommitted; independent WP6 review pending; not accepted).* The existing web
frontend is the covered frontend of the accepted Rust-led host. Launched by
the host, `src/server.js` connects with `connectNativeHost`, waits for the
native owner's readiness and composes the application over one native
authority. It never falls back to outgoing authentication: without a usable
channel it exits 1, and the end of the host session shuts it down. Every
protected native request a web request causes is authorized from that
request's own evidence when it is sent (request-scoped authorizers in
[`request-authority.js`](src/native/request-authority.js), consumed by the job
channel). Creation tickets are issued, recovered and resumed by the native
`creation_*` jobs ([`native-creation-operations.js`](src/services/native-creation-operations.js)),
and Node signs nothing. Live enablement and disablement follow NAA-ARCH-02
([`native-security-transitions.js`](src/auth/native-security-transitions.js)):
maintenance first, then the owner's own commitment, then adoption. A failed or
unestablished adoption blocks new requests until an explicit restart, never
reversing the commitment. Retained-ownership exhaustion ends the host session
into its governed retirement. The native processing composition is still not
supplied in production. Restore under the host is the native Restore of
DBF-L4-WP4 (section 15; formally accepted with assigned receivers,
uncommitted and not activated). See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6-resume-01--connected-web-authentication).
Under the host the frontend never migrates the application database
(DBF-L4-WP2B-A, pending independent review): it attaches only to the
existing file (`openDatabase(path, { generation })`) and confirms that
every migration of its own directory is recorded
(`assertMigrationsApplied` in [`db.js`](src/db.js)), refusing to start
otherwise. The host's native initializer, run under installation ownership
before the frontend exists, is the composition's only migration authority.
Nothing in Node.js migrates a database. The ledger is found as the native
initializer finds it, a table named `schema_migrations` in any case, so a
ledger the host accepts is never refused for its name's case; recorded
filenames are compared exactly, and an unreadable ledger is refused
(DBF-L4-WP2B-A-C1, A-R1-F03; closed by the independent corrective review
A-C1-R1).

*Attachment identity and readiness (DBF-L4-WP2-CLOSE-C1, implemented,
uncommitted, pending independent review; subsequently formally accepted with
full WP2, PASS WITH ASSIGNED RECEIVERS, by
[DBF-L4-WP2-CHECKPOINT-PREP](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2-checkpoint-prep--full-wp2-acceptance-finalization-and-checkpoint-preparation)).* The host launches the frontend with
the creation generation of the database its initializer established and its
own store verified (`CREATORCRATE_NATIVE_GENERATION`). The frontend opens the
existing file and, on that connection and before configuring anything on it,
reads `app_meta.creation_operation_generation`; a missing file, a file without
a readable generation, a different generation or an absent or malformed host
value is refused as a `DatabaseError` (status 1, a frontend failure the host
reports), the refused connection closed and the file unchanged. The frontend
keeps that connection, never reopening by path. It reads only: it never
creates, enrolls, repairs or rotates a generation, and it does not consult the
permanent logical identity (`application_database_identity`), which only the
native owner enrolls. Exact copies, restored snapshots and coordinated
external replacements carry the same generation and are not told apart
(NAA-WP7-C-D11.6). The `/health` route reports the context's refusal standing:
after an adoption failure blocks the context, `/health` answers 503
`{ status: 'unavailable' }` however responsive SQLite is, and it terminates
before session resolution as it does during maintenance.

*NAA-WP6-R1 standing and NAA-WP6-C1 authorization (recorded by NAA-WP6-C1
before its source changes).* The independent review NAA-WP6-R1 returned
**REVISE**: B1 standalone Page double render; B2 direct-startup bypass of
native installation authority and empty-channel composition selection; B3
cross-request sharing of protected query authorization through coalescing; B4
keyed native category creation authority not bound to the authorizing
`job_proceed` page; B5 unbounded authentication and issuance waiting; B6
interrupted accepted issuance not presented as outcome-unknown; O1 uncertain
security transitions presented as definitive; O2 the existing disabled-mode
visitor cookie behavior (preserved). The user authorized NAA-WP6-C1 to correct
B1 to B6 and O1 and to complete the identified connected checks. The earlier
statement that the candidate introduced no regression is withdrawn: it
introduced 48 unhandled `ERR_HTTP_HEADERS_SENT` exceptions (B1). WP6 is not
accepted. See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6-c1--connected-web-authentication-corrections).

*NAA-WP6-C1 corrections (implemented, nonproduction, uncommitted; focused
independent review pending; WP6 not accepted).* No Rust source changed.

- **Startup authority.**
  - The presence of `CREATORCRATE_NATIVE_CHANNEL_FD` alone selects the
    hosted composition; an empty or unusable value fails closed.
  - A hosted start establishes the channel, handshake, capabilities and
    owner readiness before it opens or migrates the application database.
    (Since DBF-L4-WP2B-A it only confirms the host's migrations; see above.)
  - A direct start was first examined for native evidence. *Superseded
    (MR-0A-WP2):* a start without the channel is always refused, before
    anything is read, and that examination is removed.
  - The conversion sentinel is unchanged.
  - Each application graph composes native recovery over the host's session
    (MR-1-WP6, not accepted). `main()` takes no composition: native
    processing cannot be supplied to a hosted start.
- **Request isolation.** A status query caused by a web request is never
  shared with another request (`job-delivery.js` `query`).
- **Keyed category creation.** The request's exact ticket and canonical
  intent travel from `runNativeCreationDelivery` through
  `createDisabled`, `manageCategoryCatalogue` and the job channel to the
  authorizing `job_proceed` page only. There the native owner verifies the
  ticket and binds the authority.
- **Bounded waiting.**
  - Authentication beyond the approved 16-request bound is refused at once
    as retryable busy; there is no waiter queue.
  - Issuance holds a delivery reservation before it enters the submission
    order.
  - An authorization that fails before sending is unsent, never a lost
    acceptance.
- **Issuance and transitions.**
  - An accepted issuance whose result cannot be retrieved is outcome-unknown.
  - Uncertain security transitions present only what the owner's standing
    establishes.
- **Revoked authorizing page.** A job whose authorizing page and stop are
  both refused under revoked request authority can never run, but nothing
  can end it. The session's governed retirement ends it.
  NAA-WP6-C1-RQ1 returns the native requirement that would avoid this.
  *(Superseded for sessions with delivery ownership by NAA-WP6-C2's owner
  abandonment, below; C1's evidence of the blocked grant and the retirement
  is preserved.)*

*NAA-WP6-C1-RQ1 decision and NAA-WP6-C2 authorization (recorded by
NAA-WP6-C2 before its source changes).* NAA-WP6-C1 is delivered but not
independently accepted; its corrective review is pending and WP6 is not
accepted.

- **Defect (RQ1).** A job submitted under valid request authority keeps its
  engine slot and execution grant when its initiating session is revoked
  before its authorizing `job_proceed` page is accepted. The page is refused,
  correctly, and so is `job_cancel`, which needs current authority. The job
  can never settle, so later work on the same grant cannot progress. C1
  resolves this by retiring the whole connected deployment, which is not a
  suitable disposition for ordinary logout or invalidation.
- **Decision.** The user approved **Option C**, narrow native owner-bound
  abandonment, with:
  - **NAA-RQ1-D01:** a distinct lifecycle operation by which the exact live
    delivery owner abandons its own incomplete authorization-gated job. It is
    internal resource settlement, not user-directed cancellation, and needs
    no renewed browser authority. `job_cancel` keeps its authorization.
  - **NAA-RQ1-D02:** Rust decides eligibility from the actual job and
    continuation state: only before the authorizing acceptance boundary,
    with no accepted execution or unresolved effect, for the exact owner.
  - **NAA-RQ1-D03:** abandonment and authorizing acceptance are serialized
    by the existing engine coordination and are mutually exclusive.
  - **NAA-RQ1-D04:** eligible abandonment returns the continuation, grant,
    specification, workspace and reservations, and keeps the terminal result
    under its existing ownership, presented as not executed.
  - **NAA-RQ1-D05:** the mechanism serves every gated consumer and replaces
    C1's retirement fallback for ordinary authorization refusal. Retirement
    stays for genuinely unusable communication.
- **Authorization.** NAA-WP6-C2 implements this, bounded: no allocation
  increase, schema expansion, retirement deadline, automatic restart or
  production activation.

**NAA-WP6-FR1 and browser gate.** Supervision upheld PASS WITH ASSIGNED RECEIVERS for C1 and C2. FR1 closed B1–B6, O1, NAA-RQ1-D01–D05 and applicable allocation preservation. O2 retains the existing disabled-mode cookie policy. The user authorized NAA-WP6-MAN-01 for rendered verification of the isolated Rust-led application. The hosted category composition remains a qualification-facing seam. The initial browser attempt stopped at the foreground process constraints recorded in the [progress ledger](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6-fr1-and-naa-wp6-man-01). WP6 awaits manual results and formal user acceptance.

**NAA-WP6-MAN-01-RESUME-01.** Chromium passed nine of ten scenarios in the verified Rust-led fixture. Native category management failed its full acceptance scenario on the fixture's only project, which had no directory-ownership binding. The bound-project path remains unverified. The [verification record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6-man-01-resume-01--rendered-browser-verification) records the result and governed release. EX01 expired after release. WP6 awaits supervisory disposition and formal user acceptance.

**NAA-WP6-MAN-02.** EX02 authorized the targeted follow-up. The previous fixture inserted its project directly and bypassed normal directory establishment. The follow-up stopped before startup because the reviewed fixture helper was unavailable. Bound-project category acceptance remains outstanding. See the [progress ledger](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6-man-02--targeted-category-browser-verification).

**NAA-WP6-MAN-03.** Docker engine access denial blocked execution before startup. Ordinary UI project establishment and category management remain unverified. See the [progress ledger](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6-man-03--real-user-workflow-verification).

**NAA-WP6-MAN-03-RESUME-01.** The ordinary rendered workflow established a project with bound directory ownership and a matching marker. Its ten category workflows passed in the isolated native L3 composition. Docker forced termination after the shutdown timeout, leaving governed teardown and RET-01 unverified. WP6 remains formally unaccepted. See the [progress ledger](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6-man-03-resume-01--real-user-browser-verification).

**NAA-WP6 formal acceptance.** The user formally accepted NAA-WP6: PASS WITH ASSIGNED RECEIVERS. The acceptance preserves FR1, the closure of B1–B6 and O1, O2 compatibility, NAA-RQ1-D01–D05, allocation preservation, the ten rendered category scenarios, ordinary UI project creation, native category management, the original incomplete-fixture failure and all procedural disclosures. The MAN-03 shutdown is an established fixture shutdown procedure defect with its exact signal-forwarding failure unresolved. It establishes neither a permanent Rust lifecycle defect nor an insufficient Docker stop allowance. It is not RET-01 retirement: forced container removal and the absence of package processes and listeners were verified, orderly retirement was not (the matching-loop-backing check did not establish the absence of every residual fixture attachment; NAA-WP7-A-C1 N04). Integrated qualification receives fixture signal forwarding, explicit PID 1 ownership and outer Docker stop-allowance qualification; DBF-L4-WP2B keeps R1-N3, C1-R1-O1 and C1-R1-O2 (implemented by DBF-L4-WP2B-A, pending independent review). See the [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp6--formal-acceptance).

**NAA-WP7-A.** The recovery export foundation stopped at its decision boundary with no source change. NAA-REC-D01 to D07 approve the architecture, not the exact authenticated encryption and dependency, recovery key handling, export format, pepper-binding evidence, publication or offline invocation. These are returned as NAA-WP7-A-D01 to D06 with recommendations. The authentication store remains the sole operational authority; no export, recovery key or lifecycle-evidence change exists. WP7 and cumulative NAA are not accepted. See the [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-a--permanent-recovery-export-foundation).

**NAA-WP7-A-RESUME-01 · Pepper recovery export (D01 to D06 approved by the user; not accepted, not activated).** The authentication store stays the sole operational authority; the export is an operator-held, encrypted copy of its exact pepper and never an authority of its own. `authentication/recovery.rs` seals the stored pepper text with RFC 8439 ChaCha20-Poly1305 (`chacha20poly1305 =0.11.0`) under a key HKDF-SHA256 derives from a fresh per-export 256-bit recovery key and salt, and opens an export only against the trusted installation identity and pepper binding. Lifecycle evidence version 2 (`authentication/evidence.rs`) adds that nonsecret binding: HMAC-SHA256 keyed by the decoded pepper over a domain label and the installation identity. The offline command `--export-pepper-recovery` (`authentication/recovery/export.rs`) owns the installation, reads the pepper alone through the checked store opening within the installation's approved allocation, migrates version-1 evidence to version 2 through the existing evidence publication procedure, publishes the key and then the export by exclusive no-replace creation, verifies both by independent reopening, and releases ownership only after confirmed closure. Application Backup and Restore are unaffected, ordinary operation never reads recovery material, and emergency reconstruction remains unimplemented and separately gated. After review NAA-WP7-A-R1 returned REVISE, NAA-WP7-A-C1 made the shared authority validation (`Installation::examine`, behind every standing and opening) check the stored pepper against version-2 evidence, so a store whose pepper contradicts its binding is the standing `MismatchedPepper`, refused by startup, initialization, conversion and the export and never repaired; it also corrected the export's publication dispositions and exit statuses and bounded the evidence and export decoding to the accounted eight-field table. Exact contract: [NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa) *Pepper recovery export*; standing: the [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-a-c1--recovery-export-corrections).

**NAA-WP7-A formal acceptance.** The user formally accepted NAA-WP7-A through C1 and the independent corrective closeout C1-R1: PASS WITH ASSIGNED RECEIVERS. D01–D06, the R1 review, the C1 corrections, the verified structural resource coverage, the actual package-owned fixture release, the accepted unsupported-version classification disposition and all historical disclosures are preserved; the residual `/dev/loop2` attachment stays a separate operator and supervisory disposition. Not activated. [Record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-a--formal-acceptance).

**NAA-WP7-B · Emergency authentication reconstruction (D01 to D08 approved by the user with supervisory refinements; implemented by NAA-WP7-B-RESUME-01 and corrected by NAA-WP7-B-C1; formally accepted by the user through C1: PASS WITH ASSIGNED RECEIVERS; dormant, uncommitted, not activated).** `authentication/reconstruction.rs` adds two offline operator commands under M1 installation ownership. `--examine-authentication-recovery` classifies the installation through the shared bounded classification, opens the operator's export only against the installation's own trusted version-2 evidence and reports, without changing anything, the condition, the consequences and a nonsecret reconstruction reference (SHA-256 over the trusted record, the condition, the identities and metadata of the root, the authentication directory, its files and any attempt directory, and the export's digest), or, for healthy authority, whether the material recovers exactly the operational pepper. `--reconstruct-authentication` repeats that under its own ownership, requires the reference in every confirmation and an explicit mode, prepares everything fallible (placement, reservation, terminal password entry and derivation in the accepted computation child), then commits `active` to `reconstructing` (the point of no return), renames the whole damaged `authentication/` without replacement into `authentication-retired/<replacement store>/authentication`, establishes and verifies a fresh store with the same installation identity, the exact recovered pepper and fresh credentials or the confirmed disabled mode, publishes `active`, re-examines, settles and releases; the operator restarts. Resumption is explicit and forward only from what exists, never rebuilding an established replacement or changing its mode or operator; ambiguity is refused unchanged. Lifecycle evidence keeps its format; only the two version-2 reconstruction transitions are added. Healthy-authority reset, Option B, identity adoption, ownership manufacture and Backup or Restore integration are not provided. [Contract](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa); [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-b-resume-01--emergency-authentication-reconstruction).

**NAA-WP7-B-C1 · Reconstruction safety correction (independent review NAA-WP7-B-R1: REVISE; corrected by NAA-WP7-B-C1, dormant, uncommitted; after the independent corrective closeout NAA-WP7-B-C1-R1, WP7-B formally accepted by the user through C1: PASS WITH ASSIGNED RECEIVERS).** Supervision upheld four blockers: examination mutated hot SQLite journals (B1), interrupted reconstruction misidentified incomplete replacement authority (B2), connected operational verification was incomplete (B3) and `^Z` during password entry left the terminal changed (B4); and four nonblocking findings (stale documentation, missing ignored-test counts, uncleared erased password bytes). The user approved **NAA-WP7-B-D09**: a durable nonsecret retirement-completion record, `authentication-retired/<S'>/reconstruction.json`, published only after the retirement disposition is durable and before any replacement is created, so `authentication/` is attributable to the attempt only once that record exists (`authentication/reconstruction/completion.rs`). Examination and pre-confirmation assessment are strictly read-only SQLite inspection (`Installation::inspect_only`, `store::inspect`): a hot journal leaves the standing unresolved and is never settled before confirmation; ordinary startup's read/write opening is unchanged. `^Z` during password entry cancels it with the terminal restored, and erased password bytes are cleared. Focused actual connected verification (the `--serve` lifecycle with the real Node.js frontend) covers login, sessions and creation ownership after reconstruction and governed retirement. [Contract](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa); [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-b-c1--reconstruction-safety-and-operational-verification).

**NAA-WP7-B2 · Healthy-authority emergency reset (NAA-WP7-B2-D01 to D06 approved by the user with supervisory refinements; implemented by NAA-WP7-B2-RESUME-01; after the independent review NAA-WP7-B2-R1, formally accepted by the user: PASS WITH ASSIGNED RECEIVERS (recorded by NAA-WP7-C), dormant, uncommitted, not activated; `native/creatorcrate-native/src/authentication/reset.rs`).** The native worker's offline `--examine-authentication-reset <APP_DATA_ROOT>` and `--reset-authentication-credentials <APP_DATA_ROOT> --acknowledge-session-invalidation <reference> --confirm-credential-reset <reference>` replace an inaccessible or forgotten operator password in an otherwise healthy, enabled native authority, without reconstruction, a second authentication architecture or a Node-side utility. Authorization is the installation owner's operating-system identity, exclusive M1 ownership, validated healthy enabled authority, a controlling terminal and two explicit confirmations of a nonsecret reference bound to the trusted lifecycle evidence, identities, generation and operator; examination and pre-confirmation validation are strictly read-only. One transaction through the existing authority write sets the new hash (derived in the accepted computation child from a password read by the WP7-B terminal entry), a fresh session-signing secret and generation + 1 and deletes every session; authentication stays enabled and the username, identities, pepper, lifecycle evidence and recovery exports are unchanged. An uncertain commitment is reconciled once by checked reopening (applied, not applied or unresolved), never replayed. **Superseded:** NAA-REC-02's healthy-reset outcome of durable disablement and L4-DEC-MAINTENANCE clause (10) for the native reset; the outgoing `auth:reset` is unchanged pending retirement. [Contract](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa); [decisions](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#naa-wp7-b2-d01-to-d06); [procedure](docs/native/DEPLOYMENT.md); [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-b2-resume-01--healthy-authority-emergency-reset).

**NAA-WP7-C · Irrecoverable-pepper safe loss (Option B of NAA-REC-D07; NAA-WP7-C-D01 to D10 approved by the user with supervisory refinements C-R01 to C-R05; implemented by NAA-WP7-C-RESUME-01 and corrected by NAA-WP7-C-C1 and NAA-WP7-C-C2; formally accepted by the user through C2: PASS WITH ASSIGNED RECEIVERS; dormant, uncommitted, not activated, not deployment-qualified; `native/creatorcrate-native/src/authentication/pepper_loss.rs` and `pepper_loss/record.rs`, `native/creatorcrate-native/src/persistence/pepper_loss.rs`).** The native worker's offline `--examine-pepper-loss <APP_DATA_ROOT>` (non-mutating: read-only authentication assessment, authoritative application examination — directory-relative no-follow object checks, refusal of any rollback journal, unsupported journal object or pending write-ahead log, the owner's foreign-holder probe, file-identity continuity into every connection, `immutable` reads only of a settled database — aggregate nonsecret accounting, a nonsecret confirmation reference binding the examined state and the exact closure population) and `--replace-lost-pepper <APP_DATA_ROOT> --mode <enabled|disabled> --declare-pepper-irrecoverable <reference> --acknowledge-ownership-loss <reference> --confirm-pepper-replacement <reference> [--confirm-disabled-authentication <reference>] [--operator-username <name>] [--close-unexecuted-creation-operations <reference>]` replace damaged authority (`AuthorityLost`, corrupt, inconsistent, mismatched pepper or store, retired store, under trusted version-1 or version-2 evidence) whose original pepper the operator declares irrecoverable. Authorization is the installation owner's operating-system identity, exclusive M1 ownership, three separate confirmations, an explicit mode (disabled separately confirmed) and terminal credential entry for enabled mode. The forward-only transition: the complete operator intent (`pepper-loss.json`: mode, operator, closure selection and population with its pending and previously closed counts, creation generation, application database identity, observed condition, former binding or its absence) durable in the attempt namespace first (prepared, it authorizes nothing); then commitment as a new version-2 `replacing` lifecycle standing (the point of no return), non-replacing retirement of the whole former `authentication/` into `authentication-retired/<S'>/`, the separate D09 retirement-completion record `reconstruction.json`, optional separately confirmed closure in one writer session ending checked and settled, a fresh `getrandom(2)` pepper and store, checked closure, then version-2 `active` with the new binding (the only transition that changes it). The installation identity, application database, creation generation, native operations and historical records are kept; former owner keys, tickets, recovery tickets, fingerprints and disabled-mode ownership become unverifiable and are never reissued or manufactured. Accepted unresolved creation operations are preserved by default; the optional closure writes `accepted → closed` with the reserved `CLOSED_AFTER_PEPPER_LOSS` through the native writer, only for current-generation rows of the database-model types (both proofs established from the repository's execution model), in pages of at most 500 advanced by an operation-id keyset cursor between one complete verification of the durably bound population digest before the sweep and one after (two traversals per sweep), reconciling interruption exactly and accounting earlier replacements' closures apart from the current attempt's, and only before activation. Interruption resumes explicitly and forward only, requiring the exact committed intent and refusing any change of mode, operator, closure selection, creation generation, database identity or population; ordinary startup refuses meanwhile. Former recovery exports are refused as `pepper-declared-lost` on trusted identification; a new verified export is required before the explicit restart. No new capacity, schema, dependency or endpoint. [Contract](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa); [approved decisions](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#naa-wp7-c-approved); [procedure](docs/native/DEPLOYMENT.md); [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-c-resume-01--irrecoverable-pepper-safe-loss-implementation). *Independent review NAA-WP7-C-R1: REVISE* ([R1 record](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#naa-wp7-c-r1)): B1 (the operator intent was not durable at the commitment), B2 (application database inspection and custody preconditions incomplete) and B3 (closure rescanned the whole ledger per page) upheld; N1 to N4 assigned. Corrected within the approved contract by [NAA-WP7-C-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-c-c1--irrecoverable-loss-corrective-implementation) (implemented and verified, stopped for independent corrective review). *Corrective closeout NAA-WP7-C-C1-R1: REVISE solely for S07* ([record](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#naa-wp7-c-c1-r1)): binding the application database durably by device and inode refuses a committed attempt after an ordinary remount; the approved NAA-WP7-C-D11 (Option C) replaces that binding with a permanent random 128-bit logical database identity (`app_meta` `application_database_identity`), keeps device and inode as runtime continuity within one invocation, enrolls an unidentified database only inside the confirmed replacement preflight, and assigns the identity's lifecycle rules to DBF-L4 Backup, Restore and adoption ownership; implemented by [NAA-WP7-C-C2](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-c-c2--permanent-application-database-identity) (the native `persistence::identity` representation; enrollment by the native application writer only inside a confirmed replacement preflight, never by examination, startup or the Node.js application; `pepper-loss.json` binds the logical identity; resumption after an actual ext4 remount with changed device numbers verified, a database with another logical identity refused; exact copies and restored snapshots carry the same identity and are not distinguished), B1 to B3, N1 to N4 and S07 are independently closed. *Formal acceptance (recorded by NAA-QUAL-01):* after the independent final closeout NAA-WP7-C-C2-R1, the user formally accepted cumulative NAA-WP7-C: **PASS WITH ASSIGNED RECEIVERS**, which completes the WP7 implementation (WP7-A, WP7-B, WP7-B2 and WP7-C each formally accepted) and the planned permanent NAA implementation milestones; cumulative NAA acceptance (NAA-A01) is pending. C2-R1's accepted nonblocking limitation (a narrow checkpoint-on-close window while the closure writer is opened, reachable only through concurrent external modification or an I/O fault) is described in the [native contract](docs/native/NATIVE-ARCHITECTURE.md#native-authentication-and-authorization-naa). The irrecoverable-loss commands stay dormant and unactivated; integrated deployment qualification (Q15, A21, production image and Compose, supported storage, resources, PID 1 and retirement) is recorded under [NAA-QUAL-01](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-qual-01--integrated-native-authentication-qualification) and its continuation [NAA-QUAL-01-RESUME-01](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-qual-01-resume-01--production-qualification). *Application-data storage (NAA-QUAL-D02, approved; not yet implemented):* QUAL-01 found that Docker Desktop's Windows-backed bind storage refuses the no-replace rename NAA uses to publish lifecycle evidence. The approved permanent contract makes Docker-managed named volumes the default storage for application data (both SQLite databases, installation metadata, lifecycle evidence and other internal state). Other storage remains permitted where its filesystem capabilities are established, and the deployment stays host-OS independent with SMB and host-directory project storage unchanged. The deployment configuration and a verified migration of existing installations belong to DBF-L4-WP2B; the current `compose.yaml` still bind-mounts `./data/app`. *Production qualification (NAA-QUAL-01-RESUME-01; independently reviewed by NAA-QUAL-01-R1, PASS WITH ASSIGNED RECEIVERS; formally accepted within its verified scope by [NAA-QUAL-CLOSEOUT-01](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-qual-closeout-01--formal-bounded-qualification-acceptance-and-supervisory-return)):* the Dockerfile's static musl executable (`ddad6bb0829616cc6491ea5108eafffc9160f804f671eb16560bf06fce0cb732`) and runtime image packaging are qualified, as are Q15 and, by explicit invocation of the Rust entrypoint on named volumes, the Rust-led lifecycle (PID 1, exclusion, governed retirement on stop and interrupt, recovery after SIGKILL), authentication and pseudo-terminal parity, cryptographic recovery export verification, SMB project storage in one reference topology and resource observations in one tested cgroup envelope. This is bounded qualification acceptance, not production deployment acceptance. The image's default command is still `node src/server.js`, so default Rust startup, Compose `up`, `docker compose run` with a Docker-allocated terminal, the named-volume default and the verified existing-installation migration remain mandatory DBF-L4-WP2B gates, and cumulative NAA acceptance (NAA-A01) is pending. The planned permanent NAA implementation is complete; DBF-L4-WP2B is the next substantive implementation milestone, subject to master supervision. *Subsequent standing:* the local development checkpoint `90682ba2` before WP2B was independently verified and accepted by the user; WP2B Package A, remaining connected lifecycle ownership ([DBF-L4-WP2B-A](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-a--remaining-connected-lifecycle-ownership)), is implemented and awaiting independent review; Packages B and C, complete WP2B and full NAA-A01 remain outstanding. *Subsequent standing ([DBF-L4-WP2B-C](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-c--permanent-production-deployment-and-qualification)):* Packages A and B and A-D02 (D02-R1 PASS WITH ASSIGNED RECEIVERS; D02-C1 withdrawn) are formally accepted, and the cutover policy MS-CUT-R1 to R4 is approved. Package C is implemented, uncommitted and awaiting independent review: the image's command is the Rust entrypoint, `compose.yaml` uses the external named volume `creatorcrate-application` instead of the `./data/app` bind, and default Rust startup, Compose `up`, `docker compose run` with a Docker-allocated terminal and the existing-installation migration are qualified on disposable installations. Complete WP2B, WP2 and full NAA-A01 remain outstanding; nothing is activated.

*Assessment that preceded approval (NAA-WP7-C, stopped at its decision boundary with no source change).* The approved Option B contract (NAA-REC-D07) governs: irrecoverability is an explicit operator declaration, never inferred from missing or wrong recovery material or temporary failure; no automatic replacement pepper, silent reconstruction or disablement; records and evidence preserved; no manufactured ownership, ticket reissue or automatic deletion; no-effect closure only with authoritative evidence of no effect and impossible later execution. The assessment establishes that creation-operation rows carry no pepper identity (after a replacement, former and later rows of one generation are indistinguishable), that every production creation adapter is the `database` execution model (an `accepted` row had no business effect), and that the creation generation binds native durable operations (so it is not rotated for pepper loss). The recommended procedure (separate offline commands, a new `replacing` lifecycle standing and loss record, explicitly confirmed closure with a reserved outcome code, aggregate operator-only accounting) awaited decision. *Subsequent standing:* NAA-WP7-C-D01 to D10 were approved by the user with supervisory refinements C-R01 to C-R05 ([approved record](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#naa-wp7-c-approved)) and are implemented by NAA-WP7-C-RESUME-01. [Decisions](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#naa-wp7-c-d01-to-d10); [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-wp7-c--irrecoverable-pepper-safe-loss-handling).

*NAA-WP6-C2 native pre-execution abandonment (implemented, nonproduction,
uncommitted; consolidated independent corrective review of WP6 through C1
and C2 pending; WP6 not accepted; NAA-WP6 since formally accepted, above).*

- **Operation.** `job_abandon` (`{ "job_id", "owner" }`, protocol 3,
  `protocol.rs`) is protected control keyed with the job's other
  transitions. It needs no request authority (`authority_needed` names no
  action for it) and is accepted only with the exact live delivery owner of
  that job: a missing owner is `owner_required`, a fabricated, released or
  other session's owner `owner_unknown`, another job's owner
  `owner_mismatch`; a session without correlated delivery ownership gets
  `unsupported_message`. A presented browser authority substitutes for
  nothing.
- **Eligibility and ordering.** `Engine::abandon` (`jobs.rs`) decides under
  the table lock that `proceed_admitted` holds to accept the authorizing
  page. It accepts only a gated job whose gate is `Pending` (submitted,
  queued), `Waiting` (selected, specification absent or incomplete,
  authorization refused) or `Closed`. A gate `Authorized` or beyond, even
  before the body takes the specification or a continuation its first step,
  waiting for resources or settling, is `execution_accepted`; an ungated job
  is `not_abandonable`. Each refusal changes nothing. Once abandoned, the
  stop makes every later page `gate_unavailable`; once accepted, nothing is
  stopped. `job_cancel` keeps its own authorization and semantics.
- **What a gate holds, and who goes first** *(MR-5-WP5 with MR-5-WP5-C1; not accepted)*. A gated
  continuation holds no authority at its gate. How long it waits there is its
  client's to decide, so nothing may wait for it: it is selected with the
  specification claim of 32 KiB, takes a larger one after its authorization,
  and asks for its project's grant only then, without a worker. Stopped before
  its first step it settles with its gate `Closed`, which Web reports as not
  carried out. Whoever waits for a grant, a footprint or a write claim is
  passed at most once by a newer request that keeps it waiting; then such
  requests wait behind it, or are refused at once where they never wait.
  Requests that do not concern it are never held back, and neither is a job
  that already holds what covers its request. What a request concerns is the
  project its footprint names, whatever label its job was admitted under, so a
  change of one file and work under the whole project's grant never act at
  once: the later waits, or is refused where it never waits. The outgoing processing bodies still hold their
  project's grant and a worker at their gates (until MR-5-WP14).
- **Settlement.** Abandonment reuses the existing cancellation transitions:
  a queued job settles as cancelled; a gated continuation's gate closes and
  it settles without any step; a synchronous body waiting at its gate
  observes the stop and settles. Its slot, grant, specification storage and
  continuation unit return; a borne result stays recorded until its owner
  passes it on with `job_release` and it is released. Nothing is presented
  as executed or refused by the business.
- **Web integration** (`src/native/job-delivery.js`). Whenever a delivery
  ends a job it never authorized, it uses `job_abandon` when its channel
  holds the job's delivery owner. Only a session without delivery ownership
  keeps the C1 path (`job_cancel`, then governed retirement if that is
  refused). An authorizing page the worker itself refuses (for example
  `authority_stale`) is now a definitive refusal like a pre-send denial.
  Uncertain acceptance (a lost reply) still retires the session. An
  `execution_accepted` answer is followed as authorized work. The job is
  reported `not_executed`, and the deployment keeps running.
- **Resources.** No allocation, dimension, deadline or waiting allowance
  changed: one request and reply frame of an existing protected control
  exchange, decoded typed, with the same reply as `job_cancel`.

*NAA-R11-02 (approved by the user; DEP-01 decided as Option T2, DEP-02 as
Option B, DEP-03 as Option A and DEP-04 as Option A with MS-DEP04-R1 to R4;
implemented through NAA-R11-02-C1, uncommitted; formally accepted through C1,
PASS WITH ASSIGNED RECEIVERS).* The user approved advancing the bounded part of DBF-L4-WP2B that
WP6 needs, then decided NAA-R11-02-DEP-01: **Option T2 is approved, and T1
and T3 are rejected as permanent process architectures.** Rust is the
permanent deployment entrypoint and the web frontend is its child
(MS-R11-02-R1 to R5).

**Process topology.** `creatorcrate-native-worker --serve <node> <frontend
script> <codec adapter> <migrations>` (`native/creatorcrate-native/src/
connected.rs`), configured by the frontend's own environment
(`APP_DATA_ROOT`, `DATABASE_PATH`, `PROJECTS_ROOT`, `SESSION_TTL_HOURS`), is
the one process that owns the installation. It launches the Node.js
frontend as its only covered child: the installation's locked open file
description is installed as the frontend's descriptor 3 at its `execve`,
and the frontend's end of a Unix socket pair as descriptor 4, named by
`CREATORCRATE_NATIVE_CHANNEL_FD`. Protocol 3 runs over that channel through
the existing transport and the existing Node.js connection
(`connectNativeHost` in `src/native/worker-supervisor.js`): no new
transport, service or authentication backend. The frontend leads its own
process group and dies with the native process (`PR_SET_PDEATHSIG`); the
native process is its group's reaper (`PR_SET_CHILD_SUBREAPER`). The
ordinary production activation is unchanged: the image still runs
`node src/server.js`, which still composes the outgoing authentication. At
NAA-R11-02 the entrypoint ran only in isolated qualification, then expected
to await WP6 adoption. *Subsequent standing (NAA-QUAL-CLOSEOUT-01):* WP6
established the hosted frontend composition under this entrypoint only
within nonproduction qualification, and NAA-QUAL-01-RESUME-01 qualified its
explicit invocation in the production image (formally accepted within
scope); adoption as the default production entrypoint in the Dockerfile and
Compose remains unimplemented and is assigned to DBF-L4-WP2B.

**Ownership custody (MS-R11-02-R2).** The M1 lock stays one `flock` on one
open file description. Its single approved extension,
`InstallationOwnership::launch_frontend`, installs that description in the
frontend at creation; nothing is transferred, adopted, unlocked or
reacquired later, and no second lock exists. Exclusion therefore lasts while
the native process, the frontend or any descendant holding the description
survives: an abruptly killed native process leaves exclusion with its
surviving frontend descendants until they end.

**Startup order.**

1. Installation ownership (`Installation::establish`), binding every
   configured storage location (database, projects, backups, previews,
   managed assets, temporary) away from the reserved authentication names.
2. Outgoing-authority exclusion: the conversion probe refuses startup while
   any other process holds the application database or its WAL shared
   memory, before any component opens it.
3. Authority establishment: an established installation proceeds; a
   conversion interrupted after its exchange is rolled forward without a
   handoff, within the reservation its manifest sizes; every other standing
   is refused unchanged. Startup never provisions or converts: an `Absent`
   installation and an interrupted initialization are refused with the
   operator's initialization command named, and an unconverted installation
   or a conversion interrupted before its exchange with the operator's
   offline conversion command named.
4. The two-step accounted pre-ledger examination and the engine's one ledger
   (the installation-specific authentication allocation beside the approved
   production capacities; one credential computation, C4-D05).
5. The native initializer (generation; candidate schema, never creating the
   database), the codec, the store and the reserved workspace.
6. The frontend, launched last before the execution root; then
   `lifecycle::start`, the write owner and read service, and the session.
   Typed authentication answers `authentication_unavailable` until
   `lifecycle::ready`; a failed opening begins the governed stop. A launch
   that fails once its child exists (its exit cannot be watched) keeps the
   child in custody, killed with its group; the installation is released
   only once the group is confirmed ended within the one retirement
   standing that failed startup records, and the release is then confirmed
   by a fresh acquisition (DBF-L4-WP2B-A, R11-02-R1 N3). A group confirmed
   ended only after that standing's deadline (one already expired, or a
   cleanup delayed across it) leaves custody but keeps the installation
   owned until exit, and a group never confirmed ended stays in custody:
   both are incomplete retirement, status 3 (DBF-L4-WP2B-A-C1, A-D01). A
   group confirmed ended in time does not make the release timely: the
   same standing governs the release and its confirmation, as below, and
   so does a startup refused before the frontend's launch under a recorded
   standing (DBF-L4-WP2B-A-C2; Package A formally accepted after A-C2-R1).

**Retirement and release (MS-R11-02-R5).** A termination signal (received
by one thread; the rest block it), a failed opening, the frontend closing
its channel or the frontend exiting begins the engine's retirement within
the one RET-01 deadline. A stop sends `SIGTERM` to the frontend's group;
whatever of the group remains at the retirement's drain is killed and must
be reaped by the deadline. The installation is released through
`lifecycle::release` only after checked settlement and the frontend group's
confirmed end, and release is confirmed by a fresh acquisition: a surviving
holder outside the group keeps the installation owned and the retirement is
reported incomplete. The exit status follows A-D01: 0 is a successful
governed retirement; 1 an ordinary startup or runtime failure (a startup
refusal, authentication that never became ready, an unrequested abnormal
frontend exit, a failed protocol session) whose governed retirement was
confirmed; 3 an incomplete governed retirement, whatever earlier failure
preceded it: any unconfirmed closure of the application database (a read
thread that was never joined, or a joined read thread or the write owner
whose connection failed to close), an installation retained by a failed
startup, a missed retirement deadline and an unconfirmed release. The
earlier failure's diagnostics are kept, and the precedence is reported
(`incomplete retirement takes precedence over the earlier failure`). What
an observation confirms (settlement, a frontend group's end) counts only
when confirmed before the one deadline: confirmed later, it is reported as
eventual, releases nothing, and the retirement is incomplete. The
installation then stays owned until the process exits. The same deadline
governs the release itself on every path that ends a recorded standing
(ordinary settlement, a failed launch's cleanup, a startup refused or
failing before the root under a stop): it is read again at the release
boundary, after whatever ran since the observation, and an installation
reached at or after it is kept owned until exit, never released late; it
is read again once the confirming fresh acquisition is complete, and a
release confirmed only at or after it is reported as eventual
availability of an installation this process has already relinquished,
never as retained ownership: status 3 either way. A startup failure with
no standing recorded stays the ordinary failure. The write owner
reports every failed close, at its end, to reopen, after a refused handover
and under an invalid authority. (DBF-L4-WP2B-A aligned the closure
statuses, C1-R1-O2, and corrected the write owner's secondary close paths,
C1-R1-O1; before it, a joined thread's closure failure ended with status 1.
Its independent review A-R1 returned REVISE; DBF-L4-WP2B-A-C1 applied
A-D01 and the post-observation deadline checks: before it, an earlier
failure's status 1 was kept for an incomplete retirement, and a late
observation could still release. Its review A-C1-R1 returned REVISE:
the release after a timely observation, and its confirmation, still did
not consult the deadline, so delayed work could end in status 0 or 1;
DBF-L4-WP2B-A-C2 enforces the deadline at both; Package A is formally
accepted after A-C2-R1.)
Nothing restarts.

**First initialization (NAA-R11-02-DEP-03 Option A, MS-DEP03-R1 and R2).**
A genuinely new installation is established only by the operator's explicit
one-time command `creatorcrate-native-worker --initialize-installation
<APP_DATA_ROOT> <migrations>` (`authentication/initialization.rs`), whose
named root must be the configured one. Under installation ownership it
refuses unless the standing is `Absent`, the root is empty (a projects root
beneath it excepted), no application database or companion exists and the
projects root is absent or holds no content another installation manages
(no `.creatorcrate…` entry and no project directory with a
`.creatorcrate-owner` marker; an existing artwork library is admitted,
NAA-R11-02-INIT-01); it never repairs, reconstructs (WP7) or initializes
over an outgoing authority. Its authority is consumed by the
provisioning's own `Preparing(Provisioning)` evidence, published first; the
application database is created next (`Creation::Authorized`), then the
authentication store (disabled, a fresh pepper, reserved within that
authority's own allocation) is established and verified and `Active`
evidence published. Ordinary startup then needs no confirmation. An
interruption leaves `InterruptedPreparation(Provisioning)`: startup refuses
it, and the same command completes it under the same identities, removing
only the attempt's positively identified store. No environment flag or
absence-based fallback exists. *Amended by
[DBF-L4-WP2B-C-C1](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#dbf-l4-wp2b-c-c1)
(approved policy amendment, MS-INIT-R1 to R5; implemented, uncommitted,
awaiting independent review):* the command is kept for administrative use
and is never needed for an ordinary installation. Ordinary startup
(`connected.rs`, `connected/setup.rs`) runs the same
`initialization::examine` and `initialize`. Where the installation examines
as genuinely new (an absent `APP_DATA_ROOT` beside no migration remnant, or
an empty one), it offers setup on the frontend's port (`PORT`): a minimal
setup page, `/health` 503 `setup-required`, no frontend. Absence is still
never authority: the operator confirms in a browser with a one-time setup
code that the process prints to its own log, held only in memory, accepted
once and never stored or configured, so every start needs a new
confirmation. On confirmation an absent root is created empty, owned, and
initialized under that ownership. Startup also completes
`InterruptedPreparation(Provisioning)` with no new confirmation, because
the preparing evidence already consumed that authority. Installations that
are not new are refused unchanged and never offered setup, each with its
way forward: an application database or other content without authority,
another installation's projects, a migration in progress, unmounted
storage, outgoing, damaged, lost or ambiguous authority. *Further amended by
[DBF-L4-WP2B-C-C2](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#dbf-l4-wp2b-c-c2)
(user-approved; implemented, uncommitted, awaiting independent review),
superseding the setup page, one-time setup code and browser confirmation
above and the conflicting portion of MS-INIT-R2:* ordinary startup
(`connected.rs`) initializes a fresh installation directly, with no
operator step. Where `initialization::examine` finds no evidence of a
previous installation (for an absent `APP_DATA_ROOT`: an existing parent,
no migration remnant and `examine_outside`), it runs the accepted
`initialize` at once (an absent root is first created `0750`, made durable
and owned, then examined again under that ownership) and continues into
ordinary serving; the first page is the main dashboard, with
authentication disabled. Evidence of a previous installation (content in
the root without authority, managed content in the projects root, a
migration remnant, unmounted storage, outgoing, damaged, lost or ambiguous
authority) is refused unchanged as above. Existing artwork is no such
evidence. A complete loss of every such evidence cannot be told from a new
installation and is initialized as one (accepted by the user). The setup
responder `connected/setup.rs` is removed. *Subsequent standing:* the
independent review DBF-L4-WP2B-C-C2-R1 returned PASS WITH ASSIGNED
RECEIVERS; formal Package C acceptance is held while
[DEP-F03](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#dbf-l4-wp2b-dep-f03)
(a remote fresh initialization refused with `PermissionDenied` at lifecycle
evidence publication) stays unresolved. A failed evidence publication
reports its phase (first or replacement), the failed filesystem operation
and its target, the operating-system error, and whether its temporary was
never created, removed, or not removed, never reporting a temporary that
may remain as removed (DBF-L4-WP2B-DEP-F03-DIAG-01, implemented,
uncommitted, awaiting independent corrective review; it does not resolve
DEP-F03). *Further standing (DIAG-01 formally accepted;
[DBF-L4-WP2B-DEP-F03-C1](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#dbf-l4-wp2b-dep-f03-c1),
implemented, uncommitted, awaiting independent corrective review):* before
this initialization, a container started as root first runs the server's
bounded storage preparation and privilege reduction (see the Rust-led
deployment below), so an empty root-owned `0755` directory mounted at
`APP_DATA_ROOT` is initialized as the runtime account. *Acceptance standing
([decision](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#dbf-l4-wp2b-dep-f03-acceptance)):*
the user's production-host deployment verified this, and the user formally
accepted DEP-F03 and Package C, each PASS WITH ASSIGNED RECEIVERS.

**Offline conversion of an existing installation (NAA-R11-02-DEP-04 Option
A, MS-DEP04-R1 to R4).** An existing installation's outgoing authority is
converted only by the operator's explicit one-time command
`creatorcrate-native-worker --convert-installation <APP_DATA_ROOT>
--outgoing-terminated --restart-prevented --exclusive-access`
(`authentication/handoff.rs`), run after the operator has stopped the
outgoing deployment and prevented its restart. The three confirmations are
the handoff's basis (MS-R11-02-R6 as amended by MS-DEP04-R1): an approved
operational precondition the native process does not verify, and the only
production source of a `LegacyHandoff`. Under installation ownership, with
the database-holder probe as supplementary refusal and no engine,
persistence or frontend composed, the command consumes the standing
(`Installation::convert_exclusively`): an outgoing authority is examined
within the allocation of what its sizes establish, then converted by the
accepted B1 to B4 against the converted authority's own approved allocation
(the DEP-02 Option B examination, `examine_exclusively`; refined by A-D02,
implemented by DBF-L4-WP2B-D02 and awaiting independent corrective
implementation review: a bounded pre-examination, under a smaller
reservation of the same formula and through one fixed buffer, first
establishes the installed credential's computation term, so the full
examination is held in an allocation carrying it and a valid historical
credential is refused only when its demand exceeds the installation's own
allocation, limitation A, which keeps its receivers); a conversion
interrupted before its exchange is repeated as the same attempt, one
interrupted after it only rolls forward, and an established installation is
refused for good. It reports the conversion's allocations and the
operational ledger separately from the deployment's complete memory
requirement, which it does not establish. Serving startup never converts:
it still rolls a post-exchange interruption forward and refuses every other
unconverted standing with the command named. The cumulative review
NAA-R11-02-R1 returned REVISE; NAA-R11-02-C1 corrected the connected
lifecycle: the first stop records the process's one retirement standing,
which the execution root takes at once (as its construction-time retirement
when the stop precedes it, and as a pending authentication opening's
retirement), with the frontend's publication and that standing one step;
and the root releases the installation only after the application
database's closure is confirmed (write owner and every read thread joined
with their connections closed), an unconfirmed closure keeping it owned
until the process exits. The prerequisite is formally accepted through C1
(above); at that acceptance WP2B as a whole, WP6 and cumulative NAA were not
accepted (WP6 has since been formally accepted, above; complete DBF-L4-WP2B
and cumulative NAA-A01 remain pending). See
[NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-r11-02-resume-03--exclusive-offline-legacy-conversion)
and the
[C1 record](docs/native/NATIVE-MIGRATION-PROGRESS.md#naa-r11-02-c1--focused-connected-lifecycle-correction).

**Existing-installation migration to the approved application-data storage
(NAA-QUAL-D02; DBF-L4-WP2B-B, implemented; its independent review B-R1
returned REVISE, corrected by DBF-L4-WP2B-B-C1, whose final independent
corrective review B-C1-R1 returned PASS WITH ASSIGNED RECEIVERS; formally
accepted by the user; uncommitted; not activated).** An existing
installation's application data moves to
capability-qualified storage (by default a Docker named volume) only by
the operator's explicit offline command `creatorcrate-native-worker
--migrate-installation <existing APP_DATA_ROOT> <new APP_DATA_ROOT>
--outgoing-terminated --restart-prevented --exclusive-access`
(`migration.rs`), configured like every installation command with the new
root as `APP_DATA_ROOT`. The unit moved is the complete installation root:
the application database and its log, the authentication storage and
lifecycle evidence, the retirement namespace and its records, an
unconverted installation's outgoing authentication files, Backup, preview
and asset storage and every other entry (only the database's shared-memory
index is left behind); projects and recovery exports are not moved. The
source is owned (M1) throughout, must be established or awaiting
conversion (every other standing is refused unchanged), and must stay
unchanged from its inventory to the end of the copy, with the
database-holder probe before and after. Its application database is never
opened through SQLite (its files are copied as bytes), its authentication
standing is inspected through SQLite strictly read-only, and its tree is
never written, renamed or deleted. The destination must not exist: the
copy is staged in an owned, recorded work directory `.<name>.migration`
beside it, after the storage is qualified there (network storage refused
by type; space and inodes, including the log consolidation's growth,
`RENAME_NOREPLACE`, `RENAME_EXCHANGE` and directory synchronization
established), verified byte for byte against the source and examined as
startup examines it (same standing and identities, authority opened with
its pepper binding, database integrity, its logical identity read, its log
consolidated, closure checked). A durable, nonsecret publication
commitment `.<name>.migration-publication.json` is then recorded beside
the work directory, binding the source, destination and database location
to the expected standing, identities, logical database identity and the
content of the copied source and of the final examined staging; only then
is the staging published in one `renameat2(RENAME_NOREPLACE)`, so no
partial destination is ever visible under the destination's name. A
published destination is recognized only through that commitment, under
its own ownership held through cleanup: committed standing, no log or
journal beside the database, no foreign holder, every byte the committed
content and, after an interruption, the source still the committed input,
before anything opens it through SQLite; the commitment is removed last.
An existing destination without the commitment is never adopted, and
nothing is written beside it. Failures before publication discard the
staging and this attempt's commitment; the same command resumes after an
interruption. Both installations' custody is settled checked and reported
beside the outcome (exit 0 only when both settle). Every identity,
credential, session and record travels unchanged inside the copied
contents and nothing is generated, enrolled, converted or repaired; the
original remains a complete, startable copy with the same identities,
never to be started beside the destination. The permanent post-migration
cutover, original-installation authority and rollback policy is not yet
decided and must be resolved before Package C production cutover and
actual activation. The default arrangement mounts the named volume at the
new root's parent; its Compose integration and production qualification
belong to WP2B Package C, as do two mandatory corrections before production
activation: the report's next guidance must follow the actual outcome
(B-C1-R1-N01), and the operator guidance must describe the two exceptional
exit-3 cases that may already have removed the commitment, where a retry
may correctly refuse `destination-exists` (B-C1-R1-N02). See the
[acceptance record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-d02--package-b-acceptance-and-historical-credential-examination-refinement),
the
[Package B record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-b--application-data-storage-and-existing-installation-migration),
the [B-C1 record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-b-c1--migration-recovery-and-custody-corrections)
and the [operator procedure](docs/native/DEPLOYMENT.md#migrating-an-existing-installations-application-data).

**Migration scope (approved, SC-01 and SC-02).** The objective is the
finished Rust backend, not a perfected intermediate hybrid backend.
Permanent Rust defects are corrected; legacy Node.js defects are ordinarily
eliminated by native replacement; a temporary compatibility defect may be
resolved by advancing its retirement rather than by repair. Node.js keeps only
its necessary permanent web integration: typed native requests, responsive
native protocol communication, authentication and authorization integration,
result delivery, worker supervision, connection and application lifecycle
integration, and retirement of superseded backend callers. No new temporary
Node.js registration infrastructure is introduced. This allows no new
ordinary-production regression, no loss of existing data protection or
existing-install compatibility, and no waiver of a permanent correctness
defect. The approved permanent execution, resource, persistence and
retirement architecture (AP-01 to AP-11, AR-01 to AR-04) is described in
[NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#permanent-execution-resources-and-retirement);
it is not implemented, and ordinary production ownership is unchanged.

**Database ownership (approved target, not implemented).** Rust becomes the
sole owner of application database access, through complete typed repository
and business operations that own their transactions; Node.js keeps its web
responsibilities and obtains the persistence they need through typed native
operations, never through arbitrary SQL over IPC or a transaction split
across Node.js and Rust requests. SQLite and its one-writer-at-a-time
constraint, the migration history and the database and backup formats are
preserved. No application write transaction may span filesystem or SMB work,
hashing, codecs, network delivery or IPC and job waits. The database
lifecycle (startup, migrations, Backup, Restore and connection retirement)
moves under one Rust authority. **Current state:** Node.js owns the database
lifecycle (§8, §15) and nearly every business transaction; the dormant native
store writes only its own effect tables. The rules and status are in
[NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#database-ownership-and-transactions).

**Filesystem operating contract.** Ordinary local and SMB storage are
supported, including external browsing and reading and external changes
between operations. Protection against independent external writers changing
affected files or directories during an active CreatorCrate operation is not
a requirement; concurrent internal CreatorCrate operations remain fully in
scope. Containment, no-overwrite behavior and protected-root authority are
preserved. Authorization to access a project or root is distinct from
exclusive execution ownership of it. Successful authoritative filesystem
operations are trusted; established physical effects and committed
registrations are preserved despite later nonessential failures; genuinely
uncertain effects are protected by appropriate durable evidence. Existing
authoritative functions are reused; no duplicate scheduler, queue, recovery
system, general lock registry or speculative framework is introduced.

The native counterparts of these contracts, including retained-result
ownership, are in
[NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#governing-concurrency-contract).

Two conventions are used throughout:

- **Enforced** means a rule the code or the test suite fails on. Enforcement
  points are named explicitly.
- **Convention** means a rule the codebase follows consistently but does not
  mechanically verify. Breaking a convention will not fail a test; it will
  make the codebase inconsistent.

Historical `Phase ...` markers appear in many source comments. They record
when something was introduced and carry no architectural meaning; this
document describes the system as it stands.

---

## 2. Overall system shape

CreatorCrate is a **single-process, single-operator Express application**
with server-rendered HTML, a SQLite metadata store, and a filesystem that is
authoritative for media.

```
                        ┌──────────────────────────────────────────┐
   browser  ───────────▶│  node:http server  (src/server.js)       │
   (progressive         │    └─ Vite middleware (development only) │
    enhancement)        │    └─ appContext.handleRequest           │
                        └──────────────────┬───────────────────────┘
                                           │
                        ┌──────────────────▼───────────────────────┐
                        │  Express app  (src/app.js)               │
                        │   middleware → routers → views (njk)     │
                        └───────┬──────────────────────┬───────────┘
                                │                      │
                        ┌───────▼────────┐    ┌────────▼─────────┐
                        │   services/    │    │    storage/      │
                        │ domain logic,  │    │ path safety,     │
                        │ orchestration  │    │ atomic writes    │
                        └───────┬────────┘    └────────┬─────────┘
                                │                      │
                        ┌───────▼────────┐    ┌────────▼─────────┐
                        │     data/      │    │  filesystem      │
                        │  SQL only      │    │  PROJECTS_ROOT   │
                        │  (better-sqlite3)   │  APP_DATA_ROOT   │
                        └────────────────┘    └──────────────────┘
```

Three properties shape almost every design decision:

1. **The filesystem is the source of truth for media.** SQLite holds an
   *index* of what exists on disk plus workflow metadata (projects, releases,
   notes, tags, categories). Deleting the database loses metadata; it never
   loses artwork. Scanning rebuilds the index from disk.
2. **Everything is synchronous where the filesystem is involved.**
   `better-sqlite3` is synchronous, and the scanner and storage helpers all
   use `fs.*Sync`. Asynchronous code appears only where
   an external library requires it (image encoding via `sharp`, archive
   generation, SQLite's online backup API).
3. **There is exactly one process and one operator.** Locks are in-memory
   and process-local, sessions are server-side rows, and there is no
   clustering story. Anything that assumes multiple workers is wrong here.

Top-level layout:

| Path | Role |
| --- | --- |
| [`src/`](src/) | The application |
| [`client/`](client/) | Vite entry point for the production browser bundle |
| [`migrations/`](migrations/) | Forward-only SQL schema migrations |
| [`tests/`](tests/) | Vitest suites plus a Playwright browser suite |
| [`helper/windows/`](helper/windows/) | Separate .NET protocol helper for Open Locally and social-preparation activation (see §18) |
| [`scripts/`](scripts/) | Host-side recovery CLIs and the release version consistency check |
| [`downloads/`](downloads/) | Prebuilt artifact served by the downloads route |
| [`native/`](native/) | CreatorCrate Core, the Rust application server (`creatorcrate-native-worker`) |
| [`release-manifest.json`](release-manifest.json) | Product version and the selected Core, Web and Helper versions |

### Product composition and versions

CreatorCrate is one product with three independently versioned components
([MR-D08](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#mr-d08),
[MR-D09](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#mr-d09)):

| Component | Role | Version authority |
| --- | --- | --- |
| CreatorCrate Core | The permanent Rust application server. In the default deployment it is PID 1 and launches Web as its child; its remaining backend responsibilities transfer under the roadmap | `native/creatorcrate-native/Cargo.toml` |
| CreatorCrate Web | The Node.js web frontend this document describes. Its permanent role is presentation, browser interaction and browser transport, replaceable without another backend migration | `package.json` |
| CreatorCrate Helper | The Windows .NET Open Locally and Social helper (§18) | `helper/windows/src/OpenLocally/OpenLocally.csproj` |

The property "exactly one process" above describes Web. In the default
deployment Core is a separate supervising process, and Web is its only
child. The Web's in-memory, process-local rules are unchanged.

Versions follow Semantic Versioning. `release-manifest.json` holds the product
version and names the component versions selected for it. Its component
entries must equal each component's own declaration and are not separate
authorities. The development baseline is product 0.1.0 (Core 0.1.0, Web 0.1.0,
Helper 1.3.1), which is not a qualified production release. It is accepted
with MR-WP1, and a development Docker image built from it was qualified for
its version metadata and Settings presentation (MR-WP1-QUAL-01).

- **Consistency.** `scripts/check-release-versions.js` (`pnpm check:versions`)
  verifies the manifest against Cargo.toml and its Cargo.lock entry,
  package.json, the Helper project, the installer's `MyAppVersion` and the
  Dockerfile's default image version. `tests/release-versions.test.js` runs
  that check and covers the manifest form, the image check and the
  presentation.
- **Image metadata.** The runtime image carries `release-manifest.json` and
  `package.json`. Its build checks the same agreement and labels the image
  with its product version and supplied source revision
  ([DEPLOYMENT.md](docs/native/DEPLOYMENT.md#product-and-component-versions)).
  The supplied revision is the builder's statement, and Docker's automatic
  BuildKit provenance attestation is not verified source identity either;
  verified source-to-image provenance remains outstanding.
- **Settings presentation.** `src/release-versions.js` reads the manifest once
  when the application graph is built. Settings shows it in a read-only
  **Version** panel, only to operators already admitted to Settings. The
  panel keeps apart:
  - the running Core version, which Core reported in the protocol handshake
    (`hello`) and which is shown only while that connection is ready, from
    the selected Core version;
  - the running Web package version from the selected Web version;
  - the bundled Helper installer's version from any version installed on a
    PC.

  An unreadable manifest shows as unavailable and does not stop the
  application. The health route reports no version.
- **Separate identities.** Product and component versions never replace the
  worker protocol version, database migrations, authentication and recovery
  format versions, the exact source revision or executable, bundle and image
  identities. Compatibility is still established only by the protocol and
  capability checks.
- **When versions change.** A version changes at a meaningful component or
  product release boundary, not at every commit, and a component's version
  does not change because another component changed.

---

## 3. Runtime startup and shutdown lifecycle

*Acceptance standing
([DBF-L4-WP2B-CHECKPOINT-02-PREP](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-checkpoint-02-prep--acceptance-finalization-and-checkpoint-preparation)):*
the default Docker deployment described below is accepted as part of
DBF-L4-WP2B Package C, and DEP-F03 and cumulative DBF-L4-WP2B are accepted
with it, each PASS WITH ASSIGNED RECEIVERS after the independent
consolidated review DBF-L4-WP2B-CLOSE-R1. The standing notes below keep
their history. The actual host reboot stays with master supervision,
unexecuted, and the remaining remote authentication verification is
assigned to NAA-A01. The Auto Rename and Convert defects
([MS-WP2B-F01](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#ms-wp2b-f01),
[MS-WP2B-F02](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#ms-wp2b-f02))
stay open. The frontend's attachment identity, readiness and admitted-work
shutdown corrections (DBF-L4-WP2-CLOSE-C1) are pending independent review.
*Subsequent standing
([DBF-L4-WP2-CHECKPOINT-PREP](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2-checkpoint-prep--full-wp2-acceptance-finalization-and-checkpoint-preparation)):*
those corrections and full WP2 are formally accepted, PASS WITH ASSIGNED
RECEIVERS; no operator procedure changes.

**Default Docker deployment (DBF-L4-WP2B-C; implemented, uncommitted;
independent review DBF-L4-WP2B-C-R1 PASS WITH ASSIGNED RECEIVERS; manual
verification pending; not accepted; not activated).** The container's PID 1 is the
Rust application server, `creatorcrate-native-worker --serve` (the
[Dockerfile](Dockerfile)'s command). It owns the installation
(`APP_DATA_ROOT`), its authentication and authorization authority, and the
application database's lifecycle. It refuses, unchanged, an installation that
is absent, uninitialized, awaiting conversion or damaged, and never creates,
initializes, converts or migrates one: those are explicit operator commands
(`docker compose run`). It then launches `node src/server.js` as its hosted
web frontend child, in its own process group, with the installation's locked
description and the protocol channel inherited
(`CREATORCRATE_NATIVE_CHANNEL_FD`). On `SIGTERM`, `SIGINT` or `SIGHUP` it
retires the frontend and the database within one bounded deadline and
releases the installation. [`compose.yaml`](compose.yaml) keeps application
data on the external named volume `creatorcrate-application` at the parent of
`APP_DATA_ROOT=/data/application/app` and bind-mounts `./data/projects`.
Operator procedures: [DEPLOYMENT.md](docs/native/DEPLOYMENT.md#default-compose-deployment).
*Subsequent standing
([DBF-L4-WP2B-C-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-c-c1--permanent-fresh-installation-and-deployment-corrections),
implemented, uncommitted, awaiting independent review; supersedes the
volume, port and "never initializes" statements above):* Compose creates the
named volume `creatorcrate-application` on the first `docker compose up`;
it is no longer external, so `docker compose down --volumes` would delete
it. The published host port is `CREATORCRATE_PORT` (default 3000; the
container's own port and healthcheck stay 3000), and project storage is
`CREATORCRATE_PROJECTS_PATH` (default `./data/projects`). A new installation
is set up through ordinary startup: before the frontend exists, the Rust
process answers the frontend's port with a setup page until the operator
confirms with the one-time code from the container log. *Further standing
([DBF-L4-WP2B-C-C2](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2b-c-c2--direct-automatic-fresh-initialization),
implemented, uncommitted, awaiting independent review):* that setup is
removed; the Rust process initializes a fresh installation directly
([Governing contracts](#governing-contracts), first initialization) and
continues into ordinary serving, so the first page is the main dashboard. Conversion and migration
stay explicit operator commands. *Subsequent standing
([DEP-F03](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#dbf-l4-wp2b-dep-f03),
unresolved):* the runtime account is the non-root `creatorcrate` user, as it
always was. Only an empty named volume takes the image's prepared
`/data/application` ownership; a directly bind-mounted host directory keeps
its own ownership and permissions. A remote deployment over such a bind
mount fails its first initialization with `PermissionDenied`; the cause is
unconfirmed. C-C2-R1 returned PASS WITH ASSIGNED RECEIVERS and Package C
acceptance is held. *Further standing
([DBF-L4-WP2B-DEP-F03-C1](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#dbf-l4-wp2b-dep-f03-c1),
approved by the user; implemented, uncommitted, awaiting independent
corrective review; DEP-F03 open until verified on the affected host):* the
failure is confirmed as exclusive creation in a UID 0, GID 0, mode `0755`
host directory. The image now starts the server as root for one narrowly
bounded startup phase owned by the Rust server (`elevation.rs`):
  - It runs before any thread, database, job engine or child process exists.
  - It gives an empty `APP_DATA_ROOT` the runtime account cannot use to that
    account, mode `0750`. Nothing else changes: not its contents, never
    recursively, never project storage.
  - The root is reached without following symbolic links and must not
    overlap `PROJECTS_ROOT`. It is held under the installation ownership
    lock, which ordinary startup then binds
    (`Installation::establish_owned`) instead of acquiring its own, so
    exclusion is continuous.
  - The process then irrevocably reduces itself to `creatorcrate`: real,
    effective, saved and filesystem identities, the supplementary groups,
    no capabilities and no new privileges, with inherited descriptors
    closed. The result is verified from `/proc/self/status`.
  - The reduced process keeps the non-root supplementary groups it was
    started with (Compose `group_add`, `docker run --group-add`) and its own
    groups, never group 0 or a group the image gives `root`: the groups the
    same container started as `creatorcrate` holds, on which host-directory
    or SMB project storage may depend. Preparation judges usability with the
    same groups. (The independent review DEP-F03-C1-R1 returned REVISE:
    F01, C1's reduction to its own group only, dropped those added groups.
    DBF-L4-WP2B-DEP-F03-C1-C1 corrects it; uncommitted; independently
    reviewed, DEP-F03-C1-C1-R1 PASS WITH ASSIGNED RECEIVERS, and
    technically accepted by the user together with C1. The user's
    production-host deployment prepared its bind-mounted application root
    this way and served. After a container restart there it found that
    root already usable, changed nothing and reduced privileges again;
    DBF-L4-WP2B-C-FUNC-03 records it.)
  - A failure of either step exits 1 before anything starts.
  - An absent, already usable or non-empty root is never changed.

Installation operator commands started as root are reduced the same way.
The Node.js frontend, the codec processes and the credential computation
inherit the reduced identity. (On the production-host deployment the user's
interactive credential reset showed a root-started operator command reducing
itself and then reading the password from the Docker-allocated terminal
without echo; user-reported, recorded by DBF-L4-WP2B-CLOSE-01.)

The sequence below is the frontend's own startup, as the host launches it.
Without the host's channel it exits before the first step (MR-0A-WP2). The
environment is complete when it starts: only `scripts/start.js` reads `.env`.

[`src/server.js`](src/server.js) is the process entry point and the only
place that reads the environment, touches `process.exit`, or owns timers and
signals. Its `main()` runs a fixed, fail-fast sequence:

1. **Configure** — `createConfig()` from [`src/config.js`](src/config.js)
   validates and freezes every setting. Invalid input throws `ConfigError`
   and the process exits before anything else happens.
2. **Validate mounts** — `validateMounts()` from
   [`src/filesystem.js`](src/filesystem.js) proves `APP_DATA_ROOT`,
   `PROJECTS_ROOT`, and the database's parent directory exist and are
   readable/writable. A misconfigured bind mount fails here, not at the first
   request.
   It then connects to the host and waits for its authentication standing; an
   unusable channel, handshake or authority ends startup.
3. **Ensure derived roots** — `ensurePreviewRoot()` creates the preview cache
   root. Derived directories (`previews/`, `backups/`) are computed from
   `APP_DATA_ROOT` and are deliberately *not* configurable; they are owned
   directories, not operator inputs.
4. **Load the asset manifest** — in production only, the Vite manifest is
   read and validated (see §16). A missing or malformed build aborts startup.
5. **Attach the database** — `openDatabase()` opens only the existing file of
   the generation the host named, and `assertMigrationsApplied()` confirms the
   host's migrations ([`src/db.js`](src/db.js)). Nothing is created or
   migrated here.
6. **Apply the authentication standing** — the host's standing alone decides
   whether login is required.
7. **Build the application context** — `createApplicationContext()` builds
   the Express app around the open connection (see §4 and §5), then recovers
   the generated-image rebuild record, runs the publication lifecycle's
   synchronous `prepare()` (lifecycle record, unresolved-intent recovery
   set, durable repair admission; §12), and only then signals both
   background runners. Every later database adoption repeats that order.
8. **Run the initial watermark scan** — a one-shot reconciliation of the
   global watermark library; a failure is logged, not fatal.
9. **Create the HTTP server, attach Vite in development, start the scheduler,
   and listen.**

Shutdown is idempotent and signal-driven (`SIGTERM`, `SIGINT`): close the
context's request admission, stop the scan scheduler, close the Vite server,
close the HTTP server, await the work admitted before the fence and the
scheduler's issued cycle, drain the other service owners, then close
**whichever database connection is currently active** — `appContext.db`,
not the handle opened at startup, because a live restore may have replaced
it (see §4).

*Admitted request work (DBF-L4-WP2-CLOSE-C1, pending independent review;
subsequently formally accepted with full WP2, PASS WITH ASSIGNED RECEIVERS;
maintenance receivers C1-R1-N01 to N03 in
[DBF-L4-WP2-CHECKPOINT-PREP](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp2-checkpoint-prep--full-wp2-acceptance-finalization-and-checkpoint-preparation)).*
HTTP delivery and application work have separate lifetimes. The application
context admits every request
([`admitted-request-work.js`](src/services/admitted-request-work.js)) and
holds it until its response has closed **and** every promise its handlers
returned has settled; Express 4 ignores those promises, so the context wraps
each middleware, route and error handler of every graph it publishes
(preserving error-handler arity), and route code retains the few detached
continuations its handlers do not return (`retainAdmittedWork`). A client
disconnect therefore ends delivery, never the work: a primary-image selection
awaiting its Krita inspection still commits, or fails, before the database is
retired. Once shutdown closes admission, every new request answers 503 with
`Connection: close`; admitted work continues and is neither cancelled nor
reported settled. The scan scheduler's `waitForIdle()` covers the one cycle it
may have issued, which `stop()` does not end. None of these waits is bounded in
Node: under the native host the retirement deadline (RET-01) governs them, and
a frontend still waiting at the drain is killed by the host, never reported as
settled.
*Since MR-3-WP3 (not accepted):* `stop()` cancels that cycle, with the scan Core carries out for it.
*Subsequent standing (MR-3-WP4):* MR-3-WP3 with MR-3-WP3-C1 is formally accepted WITH ASSIGNED RECEIVERS, uncommitted.
*Subsequent standing (MR-3-CLOSE-01):* so are MR-3-WP4 and cumulative Stage 3, uncommitted.

`main()` runs only when the module is the process entry point. Everything
above it in the file is exported and independently testable — that is why
`loadProductionAssetManifest`, `createDevelopmentViteServer`,
`createApplicationRequestHandler`, and `runInitialWatermarkScan` are named
exports rather than inline steps.

*Since MR-5-WP11 (not accepted)* there is no `runInitialWatermarkScan`: CreatorCrate Core scans the Watermarks of a start by itself
([Processing configuration](#processing-configuration)).

---

## 4. The application-context rebuild/swap model

[`src/app-context.js`](src/app-context.js) exists to solve one specific
problem: **every repository and service resolves its database handle at
construction time.** None of them look the connection up per request. So
replacing the live SQLite connection — which a backup restore must do —
cannot work by reassigning a `db` variable; every already-constructed object
would still close over the old, now-closed connection.

The context therefore owns a `{ db, app }` pair and rebuilds the *entire*
service graph when the connection changes:

- `replaceDatabase(newDb)` calls `createApp` against `newDb`, and only on
  success assigns `current = { db: newDb, app: newApp }`. The swap is a
  single reference assignment, so a request that already read `current`
  finishes against a consistent context and no request ever observes a
  half-swapped state.
- On failure, `current` is untouched and `newDb` is closed here so it is
  never leaked.
- `replaceAuthentication` (internal) does the same for the authentication
  standing Core has committed or reports, against the *current* database and
  under the transition's maintenance ownership. It builds a candidate options
  object first and commits `activeAppOpts` only after the rebuild succeeds.
  Nothing outside the context can change the standing: only
  [`native-security-transitions.js`](src/auth/native-security-transitions.js)
  reaches it, after Core has decided. A committed standing that cannot be
  built blocks the context until a restart (§14).

**Connection-ownership invariant.** `app-context.js` never closes a
connection the caller still owns. The backup service owns closing the
previous connection and opening the restored one; the context only ever
closes a *new* connection it was just handed, and only when building around
it threw.

**Identity that must survive a rebuild** is created once per context and
threaded into every `buildApp` call *after* `...opts`, so a stray same-named
key in the options object can never shadow it:

- the **Auto Rename signing key**, so signatures on outstanding plan tokens
  remain valid across rebuilds; route-local attempts/receipts have a separate
  lifetime (§11);
  *Since MR-4-WP6* there is no such key in Node: Core signs a review with the token of the project's ownership (§11).
- the **project operation coordinator** and the **processing-job service**,
  (both gone since MR-5-WP14: the registry of processing jobs takes their place here, see the standing at the top)
  so scanners and mutation services retain the same per-project exclusion and
  any later permitted rebuild keeps the same process-local job registry (the
  per-project exclusion is current transitional behavior, §11
  Serialization);
- the **application logger and its binding to a database generation**. The
  logger retains one process-local identity; an auth-only rebuild keeps the
  binding of the unchanged database, while a database replacement binds the
  logger to the generation of the new one, and a candidate that fails gives the
  earlier binding back. This preserves the daily retention of each database
  across same-database rebuilds, and no retained worker can record in a
  database that has been replaced. Failures to record remain non-fatal;
- the `onDatabaseReplaced` hook and the native security transitions, so a
  Restore or an authentication change triggered by a request always adopts
  back into the same context that served it.

Before either database or auth-context replacement, the context refuses the
rebuild while the processing-job service has queued or running work. That
prevents maintenance from replacing dependencies that a job still needs.
Processing job state is process-local and in-memory, so it is intentionally
lost on a process restart.

Anything else — repositories, services, routers, the Nunjucks environment —
is rebuilt from scratch. If you add state that must outlive a restore, it
belongs in `app-context.js` alongside the items above, not in `app.js`.

---

## 5. Composition root and dependency injection

[`src/app.js`](src/app.js)'s `createApp({ appName, db, projectsRoot,
previewRoot }, opts)` is the **single composition root**. It is the only
place in the application that constructs repositories and services and wires
them together.

The wiring style is deliberate and consistent:

- Each dependency is constructed **once** and threaded explicitly downward:
  a repository receives the database, a service receives the repository, a
  router receives the already-built service. Nothing downstream constructs
  its own repository.
- Shared repositories are reused rather than duplicated — services reach
  them through `projectService.repository` and `assetScanner.repository`
  rather than calling `createProjectRepository(db)` a second time. Two
  instances of a repository would be harmless for reads but would defeat the
  "one lock, one identity" invariants above.
  *Since MR-3-WP2 (not accepted):* the asset repository is the graph's own and passed on directly,
  no longer taken from `assetScanner`.
  *Since MR-3-WP4 (not accepted):* there is no `assetScanner`.
  *Since (MR-3-CLOSE-01):* MR-3-WP2, MR-3-WP3 and MR-3-WP4 are formally accepted WITH ASSIGNED RECEIVERS,
  uncommitted.
- `createApp()` constructs and composes dependencies explicitly. Many support
  an `opts.thing || createThing(...)` whole-instance override, which is an
  important **test seam**: unit and HTTP tests build a real app and inject a
  fake for the collaborator under test. Others are constructed unconditionally
  while accepting lower-level collaborator overrides, so `opts` is not a
  universal whole-instance replacement mechanism. Production never passes
  these test overrides.
- Constructed services are published on `app.locals` so out-of-band callers
  (the scan scheduler in `server.js`, tests) can reach the *currently built*
  instances after a rebuild.
- The processing-job service is injected into each processing router. The
  application context owns its instance so that a permitted later rebuild
  keeps the same process-local job registry and project coordinator; a direct
  `createApp` caller receives a fresh in-memory instance instead.

**Core's authentication is required.** `createApp` and
`createApplicationContext` refuse to build without `nativeAuthority`,
`nativeConnection` and an explicit `nativeAuthEnabled`
(`requireCoreAuthentication`), in the disabled mode as well. There is no
default, no local authority and no flag that relaxes this. Ordinary graph
tests supply an in-memory stand-in of the owner through the same options
(`tests/helpers/app.js`, `tests/helpers/native-authentication-double.js`); it
is not evidence of Core's behavior.

**Rooted vs rootless builds.** `projectsRoot` and `previewRoot` are optional.
When `projectsRoot` is absent, the filesystem-backed services
(`assetActionService`, `assetProcessingService`, `assetProcessingPlanner`,
`autoRenameService`, `projectAssetCategoryService`,
`assetWorkflowMetadataService`) are not constructed, and the routers that
depend on them are **not mounted at all** rather than mounted with `null`
dependencies that would fail at request time. The same applies to
`previewRoot` and the preview/media services. Tests exercising pure
metadata behavior use rootless builds; production always supplies both.

When you add a service, construct it in `createApp`, give it an `opts`
override, publish it on `app.locals` if anything outside the request path
needs it, and — if it requires a filesystem root — guard both its
construction and its router mount on that root.

---

## 6. Routes → services → repositories

The application is layered, and the layering is the primary architectural
constraint.

| Layer | Directory | Responsibility | Must not |
| --- | --- | --- | --- |
| Routes | [`src/routes/`](src/routes/) | HTTP shape: parse/validate input, choose status codes, render a view or JSON | Import a repository module (enforced); contain domain rules; touch the filesystem |
| Services | [`src/services/`](src/services/) | Domain logic, orchestration, transactions, invariants | Know about `req`/`res` |
| Repositories | [`src/data/`](src/data/) | SQL statements and row mapping for one table/aggregate | Contain domain rules or filesystem access |
| Storage | [`src/storage/`](src/storage/) | Path safety, containment, atomic writes, on-disk formats | Know about the database or HTTP |

**Enforced:** [`tests/route-boundary.test.js`](tests/route-boundary.test.js)
statically scans every file in `src/routes/` and fails if any of them
imports, `require()`s, or dynamically imports a `*-repository` module from
`src/data/`. This is the one layering rule with mechanical teeth, and its
teeth are narrow: it constrains **imports only**. It says nothing about what
a router may be *handed*.

**What routers actually receive today.** The table above states the
direction the codebase leans, not a wall. Two exceptions are real and
widespread, and a design that assumes they do not exist will be wrong:

- **Routers do receive repository instances by injection.** `createApp`
  passes `assetRepository` into the processing router and
  `appMetaRepository` into the settings router, and those routers call
  repository methods directly (`processing.js`
  resolves scopes through `assetRepository`). The enforced test permits this
  because nothing is imported.
- **Routers do receive the raw `better-sqlite3` handle.** `createApp` threads
  `db` into the health, projects, asset-library, assets, releases, and
  settings routers. Most of them only forward it onward, but three execute
  database work directly: [`health.js`](src/routes/health.js) runs
  `db.prepare('SELECT 1').get()` as its liveness probe (readiness also
  requires the context's refusal standing to be clear), and
  [`settings.js`](src/routes/settings.js) and the shared
  [`page-defaults.js`](src/routes/page-defaults.js) handler wrap a batch of
  service calls in `db.transaction(...)` (see §8). *Since MR-2-WP4:* the last
  two no longer do; Core writes both saves. *Since MR-2-WP9:* neither does the
  first. Core answers the probe, the health router receives no handle, and no
  route module prepares a statement or opens a transaction.

The convention is that no router reaches for `db`: a read or a change of the
catalogue is asked of Core, and what Node still queries belongs in a repository
behind a service. But a contributor should design against the boundary as it
is: only the import rule is verified, and some routers still receive the handle
to forward it.

**Conventions** (consistently followed, not test-enforced):

- Services do not import routes, and routes do not import other routes'
  internals. Route-support modules that grew too large live beside their
  router with an explicit name — [`asset-library-query.js`](src/routes/asset-library-query.js),
  [`dashboard-render.js`](src/routes/dashboard-render.js),
  [`project-assets-shared.js`](src/routes/project-assets-shared.js),
  [`release-create-form.js`](src/routes/release-create-form.js).
- One `createXRouter({ deps })` factory per file, returning an
  `express.Router`. Routers validate their required dependencies at
  construction time (`createProcessingRouter` throws `TypeError` for a
  missing service) so a wiring mistake surfaces at startup, not on the first
  request.
- A router may conditionally register a subset of its routes. `processing.js`
  mounts application-global managed-resource routes unconditionally under
  `/processing`, but registers per-project execution routes under `/projects`
  only when the rooted processing dependencies are all present.

**Failure flows across layers as typed errors, not strings.** Each layer
defines its own error class — `ConfigError`, `FilesystemError`,
`StorageError`, `DatabaseError`, `AssetManifestError`, `NativeBackupError`,
`PreviewCacheError`, `MediaError`, `AssetProcessingError`,
`WatermarkServiceError`, `ProjectOperationError`, `AutoRenameError`,
`ProjectValidationError`, `ProjectNotFoundError`, `AuthStateError`,
`CredentialError` — usually with a machine-readable `code`. The layer above
maps the type to an HTTP status. Two consequences worth preserving:

- The distinction between *source* failure and *derived-cache* failure is
  carried by the type. `StorageError` (missing/unsafe/unreadable source)
  becomes 404; `PreviewCacheError` (unwritable cache, full disk) becomes 503
  so the client retries. Callers never guess from message text.
- Error messages that cross a boundary use basenames and relative paths.
  **Absolute host paths are never leaked to a client**, and the storage and
  service layers are written to preserve that.

### Authoritative catalogue reads

*(MR-2-WP1, and MR-2-WP3 for tags and Project options; accepted,
uncommitted. Lookups by id, a project's categories and its primary image:
MR-2-WP10-C1, implemented, not accepted; since
accepted, uncommitted.)* Core reads the catalogue; Web presents
it. There is no Node query to fall back to.

- **Client.** [`catalogue-client.js`](src/native/catalogue-client.js) is the one
  way in: `createApp` builds it over the native connection and injects it as
  `catalogueReads` into the query, release and project services and, as
  `assetReads` and `assetPicker`, into the notes router. Every method is asynchronous and
  answers one whole business question from one database snapshot.
- **Routes.** Handlers that await a read are wrapped in
  [`asyncRoute`](src/routes/async-route.js), because Express 4 does not forward
  a rejected handler to the error middleware. A redirect that names an asset
  page is itself a read, so it is built outside the `try` of the scan or
  category change it follows: its failure is never told as theirs.
- **Authorization.** Each read is a typed `Read` action bound to the web request
  that needs it and, where it has one, to its project or release.
- **Size.** Results larger than one protocol frame arrive as pages of one
  retained snapshot. Web turns each page into rows before it asks for the next,
  so it never holds the raw result. At most four such reads run at once and 32
  wait, leaving the other places to small and Backup reads.
- **Failure.** A result over 32 MiB is refused whole with HTTP 422 and a message
  that asks for narrower filters. An ordinary page can reach that limit, since
  it carries the slideshow of everything that matches. An unavailable reader is
  HTTP 503. A refusal of the request's own authority is not a catalogue failure
  and passes unchanged.
- **Lookups.** A route asks `projectService.find` whether a project exists and
  what it is, and `named` for many projects or assets by id. A lookup only
  frames the answer: whatever acts on the project decides again for itself. It
  stands outside the `try` of the action it precedes, so its failure is never
  told as the action's. `projectService.findById` reads Node's own connection
  in the caller's turn. It is for the scan and for checking a deletion against
  the row in the same turn, and for nothing else.
- **Shape.** View All builds its slideshow from its own rows. Anything told once
  for a project is not repeated in its rows. Sorting is presentation only: the
  completeness of a category never depends on it.
- **Not here.** Reads made by Scan, physical asset, directory and project
  actions, processing, settings and Release scheduling still use the Node
  repositories, inside the operations they belong to.

### Authoritative catalogue changes

*(MR-2-WP3, and MR-2-WP4 for settings, saved page defaults and default asset
categories; accepted, uncommitted. The processing configuration: MR-2-WP5,
accepted, uncommitted. Books and Chapters: MR-2-WP6A, Pages: MR-2-WP6B, and
previews, covers and whole Books: MR-2-WP6C, all accepted, uncommitted. Releases,
signatures and Social Preparation: MR-2-WP7, accepted, uncommitted. The preferences
of release notifications: MR-2-WP8, accepted, uncommitted. Clearing the application's
log: MR-2-WP9, accepted, uncommitted. A project's primary image: MR-2-WP10-C1,
implemented, not accepted; since accepted, uncommitted.)* Core decides and writes
the changes of the catalogue that concern the database alone: archiving a
project, tags and their assignments, the Project option catalogues, settings and
preferences, saved page defaults, default asset categories, the
[processing configuration](#processing-configuration), the
[Books and Chapters](#books-chapters-and-their-contents), the
[Pages](#pages-revisions-and-deletion-with-undo), and the
[previews, covers and imports](#previews-covers-and-whole-books) of Books. There
is no Node writer to fall back to.

- **Client.** [`catalogue-changes.js`](src/native/catalogue-changes.js) is the
  one way in. `createApp` injects it into the project, tag, project tag, asset
  tag and option services, which only word Core's refusals and record the
  activity of a confirmed change.
- **One transaction.** Whatever a change depends on is read in the transaction
  that writes it: that the project is not archived, that a name is free, that an
  asset's tags are still the ones reviewed, which projects and saved defaults
  use an option. A route never decides from an earlier read.
- **Outcome.** A refusal has a stable code. Every other failure says what it
  establishes: that nothing was changed, or that the outcome is unknown. A lost
  answer is never told as a failure, and nothing is asked again automatically.
- **Routes.** The answer to a committed change is built outside the `try` of the
  change and needs no further read, so nothing can turn it into a failure.
- **Archiving** changes the record alone. The project's folder is never looked
  at, so it works while project storage is unavailable.
- **A project's primary image** refers to one of its own assets and to no other
  file, so choosing or clearing one stores and deletes none. Core selects an
  asset that is recorded as an image, and clears only the one the requester
  expected. Whether a Krita document can be one is told by its file alone, so
  Core refuses to decide it and
  [`project-primary-image-service.js`](src/services/project-primary-image-service.js)
  probes and selects it. A scan chooses one inside its own transaction.
  *Since MR-4-WP9 (not accepted; since formally accepted, see MR-4-CLOSE-01)* Core has the document read and selects it ([Krita documents in Core](#krita-documents-in-core)).
- **Not here.** Creating and updating a project writes its folder, record and
  tags as one operation of `project-service.js`. Its tag statements
  (`tag-repository.js`) and its check of status and type
  (`project-option-catalogue-reader.js`) stay in that transaction.
- **Since MR-4-WP3** (implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP3-R1 and MR-4-WP3-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user; supersedes "Not here" above)
  creating, updating and deleting a project are Core's as well, asked for through
  [`project-client.js`](src/native/project-client.js) (§9). `project-service.js` keeps the reads, archiving and the
  error classes of the routes; `tag-repository.js` and `project-option-catalogue-reader.js` are gone.

Tests reach the same reads through a real Core worker over a copy of their
database ([`catalogue-core.js`](tests/helpers/catalogue-core.js)).

### Application settings of a request

*(MR-2-WP4; accepted, uncommitted.)* Core reads the settings; Web presents
them.

- **One snapshot.** Once authentication has admitted a request, `createApp` has
  Core read the settings, the default asset categories and, under
  `/projects/:id`, that project's own page defaults and asset browser
  preference. [`request-settings.js`](src/native/request-settings.js) carries
  that snapshot in the request's async context, so the settings services read it
  synchronously and a page agrees with itself. Health and media routes are
  mounted before it and need no settings.
- **After a change** the snapshot is read again. If that fails, the request can
  read no settings any more: the earlier ones are never shown as the current
  ones, and the change is not told as failed.
- **Failure.** A request whose settings cannot be read is answered like any
  other failed catalogue read (HTTP 503).
- **Without a request** there is no snapshot. Work that needs a setting then, or
  inside a transaction of its own, reads it through a service composed over
  `appMetaRepository` in `createApp`: image generation and the rebuild worker,
  Scan, project creation, and a redeemed social preparation capability.

**Saved page defaults and stale saves.** The four pages whose defaults are
Global only (`projects`, `assetViewer`, `releases`, `calendar`) state the
generation a save or reset was prepared from, and Core refuses one that another
write overtook. Project Assets defaults are intentionally unfenced: a save of
them carries no generation and writes every option of the scope in use, and the
last one wins. An older tab can therefore save over newer values without being
told.

### Processing configuration

*(MR-2-WP5; accepted, uncommitted.)* Core holds the rules, the records and
the changes of processing presets, Watermark scale maps, the default Watermark
and the Watermark catalogue. Node plans and executes processing with what it
reads of them.

- **Rules.** `native/creatorcrate-native/src/presets.rs` checks and completes a
  preset's settings as `normalizeConversionOptions`,
  `normalizePromptEditOptions` and `normalizeWatermarkOptions` normalize the same
  options for execution. The two must agree: a change of an option's rule is
  made in both, and the corpus test of `presets/tests.rs` compares them.
- **System presets** and the reference scale map are established by Core's
  database initializer, once for each version of them. Web neither makes nor
  repairs them. After that they are the user's to rename, change or delete.
- **Web.** [`processing-preset-service.js`](src/services/processing-preset-service.js),
  [`watermark-scale-map-service.js`](src/services/watermark-scale-map-service.js) and
  [`watermark-default-service.js`](src/services/watermark-default-service.js) are
  asynchronous and word Core's refusals. A preset's settings are read after a
  change; if they cannot be, the change is still told as made.
- **The scale map of an operation** is read for the request that plans it and
  travels in the plan's options, so an accepted operation runs with the map its
  plan was made with. A queued job has no request to read it under.
- **Watermarks.** The catalogue and a Watermark's name are Core's. The record
  that goes with a file (scan, thumbnail, Preview, plan, execution, stored
  images) is still read and written by
  [`watermark-repository.js`](src/data/watermark-repository.js). A chosen default is
  offered only while Node finds its file to be a PNG.

*The global Watermarks in Core (MR-5-WP11; not accepted; [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp11--global-watermarks-in-core)). It supersedes the item
"Watermarks" above.* `watermark-repository.js` no longer exists, and this process holds no SQL of a Watermark. Core alone scans
`PROJECTS_ROOT/watermarks` and writes what is recorded of a Watermark
(`native/creatorcrate-native/src/watermark/scan.rs`, `persistence/watermarks.rs`).

- *Who scans.* Core by itself: once for each database it serves, so at a start and after a Restore, and then each
  `AUTO_SCAN_INTERVAL_MINUTES` (`ownership/background.rs`). And an operator, with `POST /processing/watermarks/scan`, as one job of that request
  ([`watermark-scan-client.js`](src/native/watermark-scan-client.js)). The timer of this process scans projects only.
- *What is found.* Every regular file below the directory whose name ends in `.png`, hidden ones too; no link is followed. What is a PNG is decided
  exactly as the renderer's library decides it: a stricter check would take Watermarks away that are in use.
- *What is missing.* A file that is gone or is no PNG. One that is there and cannot be read keeps its record. Where a directory cannot be listed,
  nothing at all is recorded.
- *Order.* What is recorded was always seen after everything recorded before it: a scan that was overtaken looks again. None waits for another, and
  none takes a project's grant.
- *What Node still does.* [`watermark-service.js`](src/services/watermark-service.js) reads a record through Core, under the request's authority, and
  the bytes from the file: for the image, the default, the Preview, and the plan and execution that this process carries out until MR-5-WP14. A queued
  run reads its Watermark under the request that started it, as it reads the project's categories.
- *What is gone.* To store, rename, replace or delete a Watermark: nothing offered it. Records that earlier versions stored with a file of their own
  stay usable.

### Books, Chapters and their contents

*(MR-2-WP6A; accepted, uncommitted.)* Core reads the shelf, a Book, a
Chapter and everything a Book holds, and decides and writes every change of
them that concerns the database alone
(`native/creatorcrate-native/src/persistence/books.rs`).

- **Web.** [`book-service.js`](src/services/book-service.js) and
  [`chapter-service.js`](src/services/chapter-service.js) are asynchronous.
  They word Core's refusals and record the activity of a confirmed change.
- **One snapshot.** `getBookContents` gives a Book, its Chapters, its Pages and
  their order together, so Book Detail, its navigator and the hierarchy its
  order dialog submits agree. Pages come without their texts; the previews ask
  for the texts of the Pages they show, and a Page gone since is left out.
- **Three orders.** The shelf, a Book's Chapters among themselves, and its
  contents (Chapters and direct Pages, mixed) are ordered apart. An order must
  name everything it orders, once each, as it is in the transaction that writes
  it. A deletion closes the gaps.
- **Deletion.** A Book is deleted only while it holds no Chapter and no Page,
  and a Chapter only without Pages. Either refusal is HTTP 409.
- **Damage** is told, never repaired: contents that name something missing or
  foreign, and a Chapter or Page the contents do not list, fail the page.
- **Not here.** A Book saved together with an uploaded cover stays one compound
  operation of `book-primary-image-service.js`, which no other process may
  split; only it still creates and retitles Books in Node, over
  [`book-repository.js`](src/data/book-repository.js). The whole-hierarchy save,
  which moves Pages, is described with them below.

### Pages, revisions and deletion with Undo

*(MR-2-WP6B; accepted, uncommitted.)* Core reads the Pages and decides and
writes every change of them that concerns the database alone
(`native/creatorcrate-native/src/persistence/notes.rs` and `notes/undo.rs`).
The contracts of [§8](#page-deletion-recovery) and of the
[keyed creations](#notes-creation-integration-id-04) are unchanged.

- **Web.** [`note-service.js`](src/services/note-service.js) is asynchronous. It
  holds no database handle: it asks, words Core's refusals, and records the
  activity of a confirmed change.
- **Reading.** `catalogue_notes` gives a Page with its connections, lists of
  Pages, a Book's hierarchy, a project's related notes, revisions, and the
  requester's own deletions, each from one snapshot. Texts are sent only where
  they are shown. A revision list is ids and times; one revision is read whole,
  with which of its projects and assets are gone.
- **Saving.** A save that changes something keeps the Page as it was as a
  revision and prunes to the retention setting, in one transaction. A save that
  changes nothing writes nothing, not even `updated_at`. Texts stay in SQLite:
  Core compares, copies and prunes them there, without loading them.
- **Orders.** An order names everything it orders, once each, or is refused. The
  whole-hierarchy save and the related-notes order also name the order they were
  made from, and are refused as stale when it changed.
- **Deletion with Undo.** The recovery snapshot is made, kept and read back in
  Core alone. It is measured first; memory for SQLite's own copies (six times
  its size) is reserved from the ordinary structures allowance before the
  transaction that writes it. A snapshot that could never fit, about 63 MB of
  text and history, refuses the deletion with `UNDO_SNAPSHOT_TOO_LARGE` (HTTP
  422) and leaves the Page as it is. One that only has to wait for other work
  waits.
- **Owner.** A deletion or an Undo names its owner, and Core refuses any but the
  one it derives from the request itself.
- **Reads never write.** Expired snapshots are filtered out of a read and
  removed by the next change of any Page.

### Previews, covers and whole Books

*(MR-2-WP6C; accepted, uncommitted.)* Core reads and writes what a Book
previews, its cover as far as no file decides it, and whole Books
(`native/creatorcrate-native/src/persistence/previews.rs`, `covers.rs` and
`transfer.rs`).

- **Book Defaults.** The navigation every Book shows and the Pages one Book
  previews are one form and one change. Core checks both before it writes
  either; a Page of another Book, or any failure, leaves both as they were. A
  Book without settings is told the defaults, and none are stored by reading.
- **Covers.** Core tells what covers Books have, and selects an asset that is
  recorded as an image, only from the cover the requester expected where that is
  told. Clearing compares the exact source, of either kind, and deletes nothing
  of a managed image.
- **What needs a file stays in Node.** A Krita document is a cover only if its
  file holds a merged image, so Core refuses to decide it and
  [`book-primary-image-service.js`](src/services/book-primary-image-service.js)
  probes and selects it. A managed image is stored with its Book in one compound
  operation, which is never divided.
- **Export.** [`book-export-service.js`](src/services/book-export-service.js) has
  Core read the selected Books whole, one snapshot, prepares their covers
  outside any transaction, has Core read them whole again, and refuses the export
  with HTTP 409 (`EXPORT_CHANGED`) unless both are the same. The read needs no
  CSRF evidence of its own; the form that asks for an export does. Books too
  large for a manifest are refused with HTTP 422 (`EXPORT_LIMIT_EXCEEDED`), and
  those too large for one snapshot with HTTP 422 (`read_snapshot_too_large`).
- **Import** is by one writer for the archive as a whole. Core imports it when no
  Book needs a file: none has a cover, or each links an asset that is recorded as
  an image. As soon as one needs a file prepared, probed or replaced by the
  archive's own copy, Node imports all of it, in the transaction that attaches
  those files and can take them back.
- **An import by Core** creates every Book or none. It keeps the submitted plan
  as the one text that was delivered and walks it there, finds a free title
  without holding the shelf's, keeps every revision whatever the retention
  setting, and reserves what it holds from the ordinary structures allowance
  first. It answers with the ids it made and one bit for each association, from
  which [`book-import-database-service.js`](src/services/book-import-database-service.js)
  makes the same report as before.
- *Since MR-4-WP8 (implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP8-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01):*
  a managed image is stored with its Book by Core, and Core imports every archive, whether or not its Books bring covers
  ([Managed covers in Core](#managed-covers-in-core)). Of what the entries above leave to Node, only the selection of a Krita document stays there.
- *Since MR-4-WP9 (implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP9-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01):*
  Core selects a Krita document as a cover too ([Krita documents in Core](#krita-documents-in-core)). Nothing the entries above leave to Node stays there.
- *Historical revisions (MR-4-G7, Option A; MR-4-WP8, not accepted; since formally accepted, see MR-4-CLOSE-01).* A revision keeps the ids it was connected to as two JSON lists. Every writer writes them ascending
  and each once. Reading accepts them in any order, since imports of earlier versions stored the archive's order, and refuses anything but distinct positive safe integers.
  Nothing that is stored is rewritten.

### Krita documents in Core

*(MR-4-WP9; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP9-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01.)*
*Current standing (MR-4-WP10):* formally ACCEPTED WITH ASSIGNED RECEIVERS by the user, uncommitted ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp9-acceptance--formal-acceptance-of-cumulative-mr-4-wp9)).

`native/creatorcrate-native/src/krita.rs` (the job kind `krita_selection`) and `persistence/documents.rs` (records) select a `.kra` document as the primary image
of a project or the cover of a Book. [`krita-selection-client.js`](src/native/krita-selection-client.js) is their thin client; nothing of them falls back to Node.

- **Only for documents.** An image is selected by its record alone. Core refuses a document there (`ASSET_NEEDS_PROBE`), and the service then asks for this selection.
- **Proven first.** What the document holds decides what is recorded, so the project's directory is proven by its marker (§8) before anything of it is read. The file is
  opened beneath it without following a link.
- **Read by the codec adapter.** [`codec-adapter.js`](src/native/codec-adapter.js) is given the open file as its standard input and no path. It tells which image the
  document holds, by the reader and limits previews use (`krita-preview-extractor.js`), and keeps nothing of it. Only a merged image can be selected.
- **Checked again.** After the read the directory is proven and the file opened once more. Another number, size or time, or another content where the storage reports no
  number, refuses the selection with HTTP 409 (`SOURCE_CHANGED`).
- **One transaction** decides the project, the Book, its expected cover, and the asset with its path, type and generation anew. It asks no storage. A managed image that is
  replaced stays recorded, and its file stays.
- **It holds up nothing.** No grant and no name is claimed. A codec unit is waited for without a worker, and the document is read with no transaction open and no database
  request unit held. A unit that never covers every execution slot is taken with it, so slow documents always leave a slot for other changes.
- **Its memory is reserved once** *(MR-5-WP1; implemented, uncommitted over `e566a62c`, awaiting independent review (MR-5-WP1-R1), NOT accepted).* All the job ever holds of the shared structure capacity is asked for before the
  document is opened. It never asks for more while it holds some: an older job that waits for that capacity keeps its whole need from later requests, so each could wait for
  the other. Every operation of Core has to keep to this.
- **The viewer's hint** (`inspectKritaPreviewPresentation`) and previews stay reads of Web. They authorize nothing.

### Managed covers in Core

*(MR-4-WP8; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP8-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01.)*

`native/creatorcrate-native/src/covers.rs` (the job kind `cover_change`), `covers/storage.rs` (files) and `persistence/covers.rs` (records) own the covers the application
keeps itself. [`managed-cover-client.js`](src/native/managed-cover-client.js) is their thin client; nothing of them falls back to Node.

- **Two requests.** An image is brought by a request of its own (`stage`), and a later one of the same operation saves the Book it belongs to (`create_book`,
  `update_book`) or the Books of an archive (`import_books`). So an archive of 64 MiB is brought cover by cover, and no request holds more than one image, which is
  below 14 MiB as text and thus within the 32 MiB of a specification. `discard` gives up what an operation will not use.
- **What Web decides, and what Core does.** Web decodes an image with Sharp before it is sent ([`managed-image-service.js`](src/services/managed-image-service.js),
  a receiver of MR-D08 in Stage 6). Core decodes nothing. It checks its size (10 MiB, 16,384 pixels a side, 40 million in all), that what it begins with, its media type and its
  extension are of one format, and its exact length and SHA-256; the last again right before the image is published.
- **Whose a staged cover is.** Each request is authorized like any other change: `Purpose::Write`, with the CSRF evidence and the generation. What is staged belongs to the
  requester that authority derived, to an operation that names itself by 256 random bits no browser is told, and to the database it was staged beside. Nobody else is given it,
  and it is used once. No name a client sends is part of a path.
- **Bounds.** One operation stages at most 256 covers and 64 MiB, all of them together 1,024 and 512 MiB.
- **Order.** Images are moved to `assets/book-covers/<id>/source.<extension>` first, by a rename that replaces nothing, with no transaction open. One transaction then records
  the images, the Books and which cover is whose, or nothing. A change that is refused or fails takes away its own images and no other: a replaced or cleared cover keeps its file.
- **Durable identity.** An image is staged as `assets/.staging/cover-<id>/source`, under the id its record will have. That directory outlasts the publication and goes only once the
  records say whose the image is. So a published image that may be unrecorded always has one. This replaces the receipts and `TEMP` triggers of the Node repository.
- **What takes staged images away:** the end of the job that uses them, however it ends; `discard`; 15 minutes without use; a Restore; the end of the session (RET-01); and
  the next start, before anything is served. That start also takes away a published image which has its staging directory and no record. Where the outcome of a commit cannot be
  told, everything stays for it.
- **It holds up nothing.** The managed root belongs to no project, so the job takes no grant. While one operation stages, every other request is served.

### Releases, signatures and Social Preparation

*(MR-2-WP7; accepted, uncommitted.)* Core reads and changes Releases and
everything of them that the database alone decides
(`native/creatorcrate-native/src/persistence/releases.rs`,
`releases/browse.rs`, `signatures.rs` and `social_prep.rs`).

- **Reads.** `catalogue_releases` answers the list, a Release, the Releases of a
  project, the ones assets may be added to, the Calendar and the Dashboard, each
  in one paged snapshot. A range of the Calendar is told whole or, beyond the
  32 MiB of a snapshot, refused; it is never cut.
- **Changes** are operations of the one catalogue change. The assets of a
  Release are checked and replaced in one transaction. The Dashboard's schedule
  and the Release link are compared with what the requester was shown, in the
  transaction that writes them.
- **Publication** sets the date, prepares the rows of the chosen platforms and
  changes the project's status in one transaction. Whatever fails leaves all of
  them as they were.
- **Notifications.** A change that ends a Release's notices, or archives its
  project, cancels what is unsent in its own transaction
  ([below](#release-notifications)). Web is not told and tells no one.
- **Signatures** are one document of the settings. Core checks the whole of it
  on every read and change, and neither shows nor overwrites an invalid one. One
  is added with or without a creation key.
- **What a Posting Helper may do.** A helper has no session and no CSRF
  evidence. Core derives the digest of the intent or the bearer token it
  presents, and only the session with that digest decides what it is told. The
  Release is always that session's; no identifier of the request is trusted.
  This authority is a purpose and a principal of its own, which admits the
  helper's two actions and nothing else, and no session of an operator admits
  those.
- **Redemption and reissue** meet on the database's writer lock. Whichever
  commits first has the session; the other is refused.
- **Media.** Core tells whether an asset is in the prepared snapshot and what its
  record is now. Node then opens and checks the file, and streams it.

### Release notifications

*(MR-2-WP8; accepted, uncommitted.)* Core decides everything about a notice
but its sending
(`native/creatorcrate-native/src/persistence/notifications.rs` with
`settings.rs` and `schedule.rs`; the operations in `src/notifications.rs`).
Web keeps the network
([`release-notification-runtime.js`](src/services/release-notification-runtime.js),
its lanes, its scheduler and `release-notification-transports/`).

- **Two ways in.** What an operator does passes the one admission path: the
  Settings page is a read of `catalogue_settings`, and saving it or recording a
  test is an operation of `catalogue_change`, a `Write` with its request's CSRF
  evidence. What the scheduler does has no request behind it and therefore a
  class of its own: the request types `notification_read`,
  `notification_submit` and `notification_proceed`. None of them is an `Action`;
  `Action::purpose()` names every action, so a new one cannot get a purpose by
  default. A request without an authority never becomes one of the class, and
  one of the class that carries an authority is refused. Web's client of it
  ([`notification-client.js`](src/native/notification-client.js)) is given to
  the runtime alone and to no route.
- **Nine operations** are all the class can ask: the configuration (with the
  payload of a claim), settling the destinations, making the notices that would
  expire, making those of one page of Releases, claiming for one channel,
  checking a claim just before it is sent, giving one back, completing one, and
  recording a channel's latest result. None names a statement, a setting, a
  Release or a text. The class exists until the sending itself moves to Core
  (Stage 6).
- **Generation.** Each operation names the database generation it was learned
  from, and is refused in another. After a Restore nothing claimed before can
  settle anything, even where the restored database holds the same delivery and
  the same claim.
- **Nothing waits for the network.** An operation is one short gated job, and is
  over before anything is sent: no transaction, snapshot or worker is held
  meanwhile. A claim lasts five minutes; what a crash leaves is claimed again
  after that.
- **Destinations** are known to Core as digests made by the transports.
  Addresses, credentials, a provider's answers and the text of a transport's
  error never leave Web.
- **Size.** Settings, results, titles and payloads are measured and reserved from
  the ordinary structures before they are read. A payload too long for a frame
  is read by its claim in pages. One that could not be read whole, beyond the
  32 MiB of a snapshot, is neither cut nor dropped nor claimed: it stays, and is
  counted and logged. Notices that no longer apply are cancelled in batches of 64.
- **Time.** The zone is the one the environment of Web resolves to, told with
  each request that needs it (MR-2-Q5, Option C). Core alone decides what a
  local time in it means. `restore/transform.rs` uses the same module, so a
  Restore and the running application cannot come to disagree.
- **Maintenance.** Before a database is replaced the runtime admits nothing more
  and waits for everything under way, requests to Core and claims being given
  back included. The synchronous `beginReplacement()` cannot wait and refuses
  instead.
- **Shutdown** has the one retirement deadline of everything else. Core admits no
  new job once it begins, so what becomes of a send that is still under way then
  cannot be recorded. Its claim ends with its lease and the notice may be sent a
  second time. Claims nothing was sent for are given back by the next start,
  without the loss of an attempt.

### The release-first Dashboard

`GET /` is a read-only composition across these layers. Its regions are five
attention tiles (Overdue, Needs a date, Due today, Next 7 days, Missing assets),
a two-week calendar strip with open-day quick picks, Needs a release date,
Scheduled releases (Overdue, Today, Next 7 days, Later), Recently published, and
a Projects table with status filters.

- **Release projections** come from
  one [catalogue read](#authoritative-catalogue-reads) of Core: aggregate schedule
  totals, the dated/undated/recently-published row lists, per-day strip counts,
  open days and batched per-project release summaries. **Project and asset
  projections** (the Projects table, missing-asset counts, batched per-project
  asset summaries) are one [catalogue read](#authoritative-catalogue-reads) of
  Core.
- **`workflowQueryService.getDashboardData()`** composes them for one `today`.
  It is the only Dashboard read source; the router never queries directly.
- **[`dashboard-render.js`](src/routes/dashboard-render.js)** turns that model
  into a request-scoped view model (date labels, NSFW blur, catalogue
  presentation, info-card shapes). The Dashboard hosts the New Project and
  New Release dialogs; the Projects and Releases routers reuse the renderer
  for their Dashboard-originated validation rerenders. The New Release form
  model comes from [`release-create-form.js`](src/routes/release-create-form.js),
  the same builder the Releases routes use, so project options, schedule
  defaults, platforms and signatures match every other release host.
- Thumbnails, Social Preparation summaries and Project Status/Type badges come
  from the existing primary-image, social-preparation and catalogue presenters,
  not Dashboard-specific copies. Release and Project title popovers render the
  Calendar information-card partial
  ([`calendar-info-card.njk`](src/views/partials/calendar-info-card.njk)).

Data rules the projections and composition preserve:

- Release lists and tiles count only active releases (unpublished, not
  archived) whose parent Project is not archived; Recently published applies
  the same Project exclusion to published releases. Missing assets count only
  in active Projects. Archived Projects are absent from the Projects table and
  its status counts.
- Overdue/Today/Next 7 days/Later are classified against one
  application-local calendar date (`getLocalTodayIso`), not the browser's.
  The strip's first day follows the saved Calendar week-start page default,
  so the strip and the Calendar page share one preference.
- Every total comes from an aggregate query, independently of the rows
  displayed. Needs a date, Later, Recently published, open days and the
  Projects table are display-capped (capped lists link to their full listing
  where one exists); Overdue, Today and Next 7 days are never capped.
- Project image, tag, asset-count and release-summary enrichment, and Social
  Preparation, each run once over the deduplicated union of every displayed
  Project and release, so statement count does not grow with row count.
- Page load performs no filesystem probes and no Social Preparation
  initialization; missing-asset counts read the persisted `is_present` scan
  state.

The Dashboard has no persisted layout or section configuration. A
`page_defaults.dashboard` value left in `app_meta` by an earlier version is
never read and needs no migration.

**`POST /releases/:id/schedule`** is the narrow write the Dashboard uses to
schedule an undated release and to Undo it. It is JSON-only (there is no
form-redirect variant) and date-only: a non-empty `plannedTime` is rejected.
The request must carry `expectedPlannedDate` and `expectedPlannedTime` (each
may be `null`), the schedule the client rendered. `releaseService.scheduleRelease()`
rejects missing, archived, archived-parent and published releases, then compares
the expected schedule with the stored one. The repository `UPDATE` repeats the
expected values and the active-release/active-parent conditions in its `WHERE`
clause, so a concurrent edit, publication or archive makes it affect no row and
the request fails as a conflict instead of overwriting. Responses: `200` with
the previous and new schedule (`changed: false` for a no-op), `409`
`SCHEDULE_CONFLICT` with the current schedule, `404`, or `422` for validation
and lifecycle refusals. A changed write logs the normal
`release.updated` activity and updates release notification state like any
other release edit. The client side is described in §16.

**Edit Release JSON transport.** Releases are edited only through JSON.
`GET /releases/:id/edit` answers `Accept: application/json` with the edit
model; a browser (HTML) request is only redirected to the canonical
`/releases/:id?edit=1` deep link. `POST /releases/:id` accepts the complete
Edit form (form-encoded, as the dialog submits it) with
`Accept: application/json` and answers JSON; an HTML form post is refused with
`406` before any update — there is no redirect, `returnTo` navigation or Edit
dialog rerender. The save uses `parseReleaseInput()` and
`releaseService.updateRelease()` (one transaction for fields and platform
selection) behind the global CSRF and auth middleware. The load returns the
authoritative edit model: release identity and state, form values (no default
signature is applied), the selected platforms, platform options with a
`configured` flag, saved-but-unconfigured platforms, eligibility and action
URLs; archived releases and releases in archived Projects answer `409`
`RELEASE_ARCHIVED`/`PROJECT_ARCHIVED`. A save answers `200` with the same
model rebuilt from the saved record, `422` `VALIDATION_FAILED` with field
`errors` and the submitted draft `values` (rejected platform deselection
included, nothing persisted), `422` for lifecycle refusals, `404`, or `500`
`SERVER_ERROR`, which carries no field errors. The shared async dialog binder
in [`app-dialogs.js`](src/static/client/app-dialogs.js) submits such forms;
the Edit Release dialog always submits through it and namespaces its ids with
`fieldIdPrefix` when it shares a page with New Release.

**Release link guard on Edit Release saves.** The Release link
(`releases.patreon_url`) is also written outside the browser by the Posting
Helper (§18), and a full-form save would otherwise write back the link the form
loaded. Every `POST /releases/:id` therefore carries `expectedPatreonUrl`, the
exact stored link the form loaded or later adopted (empty for none), in a hidden
field that editing the visible Release link never changes. `parseReleaseInput()`
always forwards the key; a missing or non-string value is a `422` validation
refusal ("could not confirm which Release link it loaded"), never an unguarded
save. `releaseService.updateRelease()` compares it exactly (only empty equals no
link) and the repository repeats the comparison in the full `UPDATE`'s `WHERE`
clause (`NULLIF(patreon_url, '') IS ?`), with platform-selection replacement
running only after that row write succeeds in the same transaction. A stale
expectation changes nothing and answers `409` `RELEASE_LINK_CONFLICT` with
`currentReleaseLink`; submitted values are not echoed, so the client keeps its
whole draft.

**Shared Edit Release controller.**
[`release-edit-dialog.js`](src/static/client/release-edit-dialog.js) is the one
client for that transport. A host renders a single async Edit Release dialog
(Dashboard and Calendar render it without a release; Release Detail renders
its own release); Edit actions name their release with `data-release-edit-id`,
which the controller intercepts through one delegated document listener, and
keep an `href` to the canonical deep link `/releases/:id?edit=1` for modified
clicks and copied links. That deep link renders the dialog closed with
`data-release-edit-deep-link`, and the controller opens it once through the
same load as a clicked Edit action; legacy `/releases/:id/edit` links redirect
there without any `returnTo`. Each open hides
the form, loads the JSON model, and only then rebuilds the platform choices,
retargets the form and the Archive/Delete forms, and installs the complete
field model with `setAppDialogBaseline()` — so every save sends every field and
the `selectedPlatformsPresent` marker. A load superseded by dismissal or by a
later open is dropped, the form cannot submit until hydrated, and no open is
accepted while a save is pending. After an acknowledged save the controller
dispatches `release-edit-saved` on the document with the release id and saved
model; hosts refresh from it and report their own refresh failures. Release
Detail ([`release-detail-refresh.js`](src/static/client/release-detail-refresh.js))
fetches its own page again with a GET (one-shot `edit`/`publish`/`prep`/`returnTo`
markers dropped) and replaces only the regions marked
`data-release-detail-region` — heading, notices, Manage Assets action, details,
Social Posts, description/notes, publication summary and the closed Review &
Publish dialog — leaving the Edit action, Edit and Signatures dialogs and the
selected assets in place; a failed refresh reports a saved release on a
possibly stale page and offers Retry refresh, which only refetches. An archived
render (`data-release-detail-archived`) has no Manage Assets or Edit controls, so
adopting it withdraws everything marked `data-release-detail-editing`, after any
open Edit or Signatures dialog closes.

**Returning from the Posting Helper.** The companion action dispatches its
settled event with `launchAttempted: true` only when the helper URI was handed
to the browser (not evidence that the helper opened). From then on Release
Detail arms one set of `blur`/`focus`/`visibilitychange` listeners (removed on
`pagehide`). The first focus or visibility signal after the page was left starts
one region refresh (GET only, never a poll); returns that arrive while it runs
fold into one more pass, and a save's refresh already in flight keeps its own
outcome. Busy regions (an open dialog, a companion request in flight) are left
alone and marked stale exactly as after a save. A successful return refresh is
silent; failure or an expired sign-in shows a notice with Retry. The details
region renders `data-release-link`, the stored link that render shows.

Each return refresh begins a Release link check for the page's open Edit
Release dialog and finishes it with the adopted render's link. A check judges
only a form loaded before it began. A matching link (or a visible field already
holding the new link, which is then adopted) clears the guard. A different link
shows a conflict notice and pauses saving; **Use saved Release link** writes
that link into the field and the expected value without touching any other
draft field. A failed check fails closed: saving stays paused with **Check
Release link again**, which re-reads `GET /releases/:id/edit` and compares only
its link. A save submitted while a check runs is held and continues only if the
link is confirmed unchanged. The server `409` remains authoritative for changes
after the last check: the binder keeps the draft and the controller shows the
same conflict notice from `currentReleaseLink`. The guard and server check
apply to every Edit Release entry point (Release Detail action and `?edit=1`
deep link, Dashboard, Calendar info card) because they share this dialog;
the client-side Release link check runs only on Release Detail. Elsewhere the
server `409` protects a draft from a link the helper saved.

### Review & Publish dialog

`release-publish-dialog.js` publishes through the shared async dialog binder
(`POST /releases/:id/publish` with `Accept: application/json`) using the same
`publishRelease` service as a plain form post, which keeps its redirect and HTML
`422`. JSON outcomes: `200` with the publication state; `422 VALIDATION_FAILED`
with `errors` and `values`; `409 RELEASE_ALREADY_PUBLISHED`; `422
RELEASE_ARCHIVED` or `PROJECT_ARCHIVED`; `404 RELEASE_NOT_FOUND`; `500
SERVER_ERROR`, which is sent only when nothing committed and carries no internal
detail. An outcome the client cannot read pauses Publish, because the release may
have been published: only a GET of the publication state (`GET
/releases/:id/publish` as JSON) settles it, and the POST is never repeated
automatically. The dialog dispatches `release-publish-settled` on the document:
`published` once confirmed, or `stale` when dismissed in a state the page can no
longer trust, with `archived: true` when the server reported an archived release
or project. Release Detail answers both with its GET-only region refresh, and
withdraws Review & Publish while that refresh has failed. An archived refusal
stays on the page as an error notice whether or not the refresh succeeds.

A page that does not render the dialog calls `openReleasePublishDialog(document,
releaseId, { mount, opener })`. The same GET returns the closed dialog as
`dialogHtml` while the release is publishable, so the page hosts the same dialog
and controller; it handles `release-publish-settled` for its own refresh. Only
the newest load may populate the mount, and none does while another dialog is open.

The Dashboard hosts it this way from its Overdue and Today Publish actions. A
settled publication refreshes the Dashboard through its GET-only refresh, whose
existing recovery offers Retry refresh, and the Publish action stays withdrawn
until that succeeds. A publication that initialized Social Preparation brings
Release Detail's server-rendered companion control to the Dashboard and launches
it once, where it stays for an explicit retry.

Once that control has handed the helper URI to the browser, the Dashboard arms
Release Detail's return listeners. Each return withdraws the retained controls,
then sends one Dashboard refresh and one `GET /releases/:id` per control. That
render replaces the control or, when it offers none, removes it; nothing is
clicked or launched. Returns during a pass fold into one more pass, and a control
with a request in flight is checked after it settles. A successful pass is
silent. A failed Dashboard refresh keeps the last known status and uses the
Dashboard's Retry refresh recovery. A failed `GET /releases/:id` concerns only its
control: publishing and scheduling stay available, and that control stays withdrawn
with a Check again action that sends the same GET, until a render confirms it.

---

## 7. Request and middleware lifecycle

`createApp` builds a fixed middleware chain. The order encodes real
constraints; changing it is an architectural decision, not a refactor.

1. **Maintenance admission gate.** The very first middleware. While a restore
   holds `maintenanceState.active`, every request except exact `/health` and
   extension-shaped `GET`/`HEAD` static candidates gets a 503 (HTML or JSON by
   content negotiation) before body parsing, static lookup, or routing can
   touch a closing database. The
   `maintenanceState` object is shared **by reference** with the settings
   router and survives rebuilds; it is mutated, never reassigned. Static
   candidates are recognized by having a file extension — application routes
   never do. Exemption here is admission to the database-independent chain,
   not permission to fall through into application routing.
2. **Security headers** — CSP, `X-Content-Type-Options`, `Referrer-Policy`,
   `Permissions-Policy`, `Cross-Origin-Opener-Policy`, and optional HSTS.
   The development CSP relaxes `style-src` and allows `ws:`/`wss:` for Vite
   HMR; every other mode uses the strict policy.
3. **Body parsing** — the ordinary application parser accepts JSON and
   URL-encoded forms through global `express.json()` and
   `express.urlencoded({ extended: true })` middleware.
4. **Static assets** — [`src/static/`](src/static/) at the root, and the
   Vite build output under `/vite` with long-lived immutable caching. Static
   files are served **before authentication**, which is why the auth
   middleware never has to reason about them.
5. **Database-independent maintenance termination** — while maintenance is
   active, the existing health router answers exact `/health` after security
   headers but before session resolution. After both existing static mounts, a
   second boundary returns the same maintenance 503 for every admitted request
   that remains, so extension-shaped misses cannot reach database-bound
   middleware. Outside maintenance this boundary is transparent and `/health`
   continues through the ordinary authentication chain to its normal mount.
6. **Social Preparation capability router** — its JSON and URL-encoded
   redemption endpoint follows maintenance, security headers, and body
   parsing, but deliberately precedes session resolution, ordinary CSRF, and
   `requireAuth`. The short-lived, single-use intent digest is its
   authentication; it must not be added to shared auth or CSRF exemptions.
   Redeemed helper media requests use a separate bearer capability boundary:
   authenticate the digest before revealing session state, then enforce the
   attempt deadline and authoritative state. The authenticated status probe is
   read-only; a platform status callback uses a session-owned conditional update
   and completes the redeemed session in that same transaction when its last
   owned non-terminal platform becomes terminal. Asset authorization is immutable
   from `social_prep_session_assets`; only file resolution uses the current
   asset and project rows through the hardened asset-file boundary.
7. **`resolveSession`** — resolves the session cookie into
   `res.locals.auth`. Exposes only safe state (`enabled`, `authenticated`,
   `username`, and the browser-visible CSRF token), as Core resolved it; never
   the raw token or a secret. A stale cookie is cleared.
8. **Cache policy** — `private, no-store` for `/login`, anything under
   `/settings`, and all HTML responses while auth is enabled.
9. **`exposeCsrfToken`** — must run after session resolution and before any
   handler renders a form.
10. **`requireCsrf`** — must run before the auth router so `POST /logout` is
   protected too. `GET`/`HEAD`/`OPTIONS` are exempt; login verifies its own
   pre-auth token.
11. **Auth router** (or, when auth is disabled, a `/login` redirect to
    Settings › Security, since there is no login form to render).
12. **Shell model** — `buildShellModel({ appName, path })` from
    [`src/shell/navigation.js`](src/shell/navigation.js) computes the
    navigation model once per request from `req.path` and puts it on
    `res.locals.shell`. **Routes never assemble navigation themselves**, and
    the error handler builds its own with `noActive: true` so a 404 never
    highlights a section the request never reached.
13. **`requireAuth`** — protects everything mounted below. It independently
    exempts `/health`, `/login`, and `/logout` regardless of mount order.
    HTML `GET`s redirect to `/login?next=…` (validated against open-redirect
    payloads); everything else gets a flat `401` JSON, so a mutation is
    rejected outright rather than answered with a redirect.
14. **Feature routers**, then a catch-all that raises a 404 `Error`.
15. **Centralized error handler.** Negotiates HTML (`error.njk`) versus JSON.
    Client errors (4xx) surface their message; server errors (5xx) are
    replaced with a generic message, marked `no-store`, and have
    content/disposition/ETag headers stripped so a partially-written or
    sensitive response cannot be cached or sniffed.

Mount order carries meaning in one more place: the media routes are mounted
under `/projects` **before** the asset browser/viewer router, so the deeper
media paths can never be shadowed by a future broadening of the viewer route.

---

## 8. SQLite persistence and the migration model

[`src/db.js`](src/db.js) is small on purpose. It owns the Web connection, not
the database's lifecycle:

- `openDatabase(path, { generation })` — attaches an existing database with
  `better-sqlite3`, `journal_mode = WAL` and `foreign_keys = ON`. Both
  pragmas are part of the contract: WAL for concurrent readers during a
  backup, foreign keys for referential integrity. It never creates one: a
  missing file is refused, and so is a name (such as `:memory:`) that SQLite
  would answer with a new empty database. With `generation`, the file opened
  must be the database Core initialized.
- `registerSqlFunctions(db)` — the application's deterministic SQL functions.
- `assertMigrationsApplied(db, dir)` — confirms, reading only, that every
  migration is recorded.
- `closeDatabase(db)`.

**Lifecycle authority.** Core owns the database lifecycle: it creates and
migrates the database under installation ownership, and performs Backup and
Restore (§15), before or around the Web's connection. The Web attaches the
existing database whose generation Core names, and never migrates it.

**Test databases.** Tests obtain a complete application database from
[`tests/helpers/database.js`](tests/helpers/database.js), never from a
migration engine of their own. Its first use in a test process runs Core's
initializer (the qualification-only `--initialize-database` command) on a
disposable file and verifies the result: this release's Core, exactly this
tree's migrations, a canonical generation that matches Core's report,
integrity, foreign keys, and a single checkpointed file that nothing holds
open. Each database is then a separate copy of those bytes, on disk or in
memory. Copies share the template's creation generation, as a copied real
database does; a test about distinct identities asks for `ownGeneration`,
which initializes again. The helper refuses an existing target file, and
without a matching Core in `native/bin/` it refuses to prepare anything, so
these tests run on Linux AMD64. A prepared database also has Core's native
tables, as every operational one does.

Migration history, upgrades and failing migrations are tested through Core as
well (`applyMigrations`, `openMigratedDatabase`, `migrateDatabase`). The helper
chooses only which migration files Core receives; it executes no migration and
writes no ledger row. Core refuses an incomplete set, so a migration that a
historical database has not reached is represented by a statement that cannot
succeed. Core commits every migration before it, rolls it back and stops, and
the helper checks that exactly the given migrations are recorded. An upgrade
retires the connection, runs Core on the file and attaches it again, as a new
release does. Qualification probes create their databases through
[`core-database.mjs`](tests/native-qualification/core-database.mjs).

**Migration model.** [`migrations/`](migrations/) holds forward-only SQL
files named `NNN_description.sql`. Core's initializer:

- creates `schema_migrations (filename, applied_at)` if absent;
- sorts files with a numeric-aware collation and applies each unapplied file
  **inside a transaction together with its own `schema_migrations` row**, so
  a file is either fully applied and recorded, or neither;
- toggles `PRAGMA foreign_keys = OFF` **around** (never inside) each
  transaction, restoring the prior value whatever the outcome. This is required
  because SQLite cannot change that pragma inside a transaction, and
  table-rebuild migrations — the standard way to alter a `CHECK` constraint
  — would cascade-delete child rows if foreign keys were on while the parent
  table is recreated.

There is no down-migration mechanism. Reversing a schema change means
writing a new forward migration. Table-rebuild migrations follow the SQLite
twelve-step pattern and are visible in the history as `*_new` intermediate
tables.

The schema covers projects and their per-project asset categories, the asset
index, releases and release assets, Social Preparation session/platform/asset
snapshots (including hashed redemption material and attempt deadlines), notes/books/chapters and their
associations, tags and their project/asset joins, watermarks and watermark
scale maps, processing presets, generated artifacts, generated-image
publication snapshots and intents (written by preview publication and the
publication lifecycle; committed snapshots are the normal generated-image
serving authority, switched by the SQLite finalization transaction, while
`current.json` and revision-local `meta.json` remain filesystem
publication/recovery witnesses; see section 12),
project primary images,
per-project and global page defaults, independently persisted per-project/page
active-default scopes, sessions, and a generic `app_meta` key/value table.

`app_meta` deserves a note: it is the **application-scoped settings store**.
Web reads most of it with the request
([§6](#application-settings-of-a-request)) through narrow settings services
(clock format, image policy, note revisions, preview category, NSFW filter,
Open-locally root, page defaults), and Core checks and writes their changes
(`persistence/settings.rs`, `persistence/defaults.rs`). Settings of the domains
that have not moved yet are read and written through
[`app-meta-repository.js`](src/data/app-meta-repository.js): automatic-scan
timing, release signatures and notifications, social preparation.
Adding a new global setting means adding a key and its rule in Core and a small
service that reads it, not a migration.

Project Assets Global defaults are shared through `app_meta`, while Project-only
values are stored independently in `project_page_defaults`. The active
`global`/`project` scope for each Project and page is separate durable state in
`project_page_default_scopes`; Project option-row existence never selects the
active scope. Project-only rows may therefore remain dormant while Global is
active. When Project is active, each missing or invalid Project field falls back
to its Global value without materializing a Project row.

The Project Assets Defaults POST has Core write submitted options and the selected
active scope in one transaction, then resolves the live-refresh destination using that
persisted scope. Scope toggles use the existing serialized autosave queue and live
region engine, keeping the dialog open. Reloaded dialogs read persisted scope;
query parameters do not select a defaults scope. Global saves preserve every
project's stored Project-only values.

**Category defaults and saved preferences.** Global rows in
`asset_category_defaults` are templates: project creation copies the enabled
rows into independent project-owned categories. Editing or deleting a global
default does not change those copies, their files, assets or release selections.
`assetCategoryDefaultService.deleteDefault()` deletes only that default; it does not
rewrite saved Browser Default or Preview Category values. Those settings retain
their stored slug and render as unavailable when it no longer names an enabled
default. Browser Default then resolves to All Categories for inheriting projects;
Preview Category retains its unavailable value for display.

Category Details saves from Settings always carry `reviewedDisplayName` and
`reviewedDirectorySlug`. `assetCategoryDefaultService.editDefault(id, { displayName,
directorySlug, expected })` has Core compare both saved strings, byte for byte, in
the transaction that writes (`persistence/default_categories.rs`). A changed row
yields `409` without writing; a missing row yields `404`, and missing/malformed
review fields are refused with `400`. There is no edit without `expected`. The
client-side ownership of drafts and responses is covered in Settings category
defaults in §16.

**Configurable Project options.** Projects retain `status` and `project_type`
as literal strings. Their configurable metadata lives in separate versioned
Project Status and Project Type catalogue documents in `app_meta`; each entry
owns a stable value, an immutable label, a color, and its catalogue order. The
Project-option catalogue service is the membership and mutation authority, and
the presenter supplies that metadata to Project forms, filters, cards, detail,
and the Dashboard Projects table and status filters. Catalogue reads are live, so accepted changes do not
require an application restart.

Existing option labels cannot be renamed. The `tbd` Status value and `images` Type
value are seeded entries, not protected built-ins, and may be deleted once no saved
default references them. Settings supports adding,
reordering, recoloring, and deleting entries. A deletion is blocked while the value
is selected by an applicable persisted default, including the New Project Status or
Type default and global or Project-scoped Projects Status/Type filter defaults; saved
defaults are never silently remapped. If Projects reference an otherwise deletable value, the operator selects a
valid replacement from the same catalogue, and the catalogue service bulk-reassigns
all affected Projects and deletes the source atomically. A saved-default blocker is
checked before reassignment, so the combined case cannot partially update Projects
or the catalogue.

New Project Status and New Project Type are explicit persisted Page Defaults and
are the authority when creation omits either field. Migration 034 initially
materializes `tbd` and `images`, respectively. Creation validates each configured
value against the current editable catalogue and fails clearly when the setting is
missing, stale, or invalid; it does not fall back to either seeded value or to the
first catalogue entry. Consequently, deleting a seeded entry cannot cause omitted
creation to recreate or silently reuse it.

`archived` is a system operational Project state, not an editable workflow Status.
It is absent from the Status catalogue, reserved against ordinary addition, excluded
from New/Edit selectors and reassignment targets, and cannot be the New Project
Status default. The dedicated archive transition writes the operational state, while
Projects filtering retains a system Archived view; the Dashboard excludes archived
Projects entirely. Compatibility reads
treat a Project as operationally Archived when either `archived_at` is present or
the stored Status is the legacy literal `archived`.

Catalogue order controls editable Status option ordering, including the order of
the Dashboard's Projects status filters.

Migration 033 rebuilt `projects` without the former fixed Status and Type enumeration
checks while preserving existing Project values and data. Migration 034 first
validates the persisted version-1 Status catalogue and aborts transactionally if it
is missing, malformed, or invalid; historical validation is pinned to the frozen v1
catalogue contract shared with runtime validation rather than drifting with future
catalogue versions. It then removes operational `archived` from the editable Status
catalogue, materializes missing New Project Status/Type defaults, and rebuilds
`projects` without database defaults on `status` or `project_type`. Existing data,
IDs, foreign keys, indexes, and the sequence are preserved. Both columns remain
required literal strings, but valid membership is owned by the application catalogue.
Removing the database defaults prevents static schema behavior from recreating a
catalogue option after an operator deletes it.

Note history stores old-state snapshots in `note_revisions`; each changed
`saveWithAssociations()` snapshots title, raw Markdown, and independent project
and asset ID sets before replacing the current Note, then prunes that Note's
history in the same transaction. Unchanged saves neither snapshot nor prune.
The retention limit comes from the `notes.revision_retention_count` `app_meta`
setting (default 10), read in that transaction. Restore runs in
an outer SQLite `IMMEDIATE` transaction: it materializes the Note-scoped source
revision, verifies every historical association still exists, and invokes the
same save seam exactly once. Missing targets, malformed history, replacement
failures, and pruning failures therefore leave the current Note, associations,
and history unchanged. Historical reads do not require those live targets, so
deleted associations remain inspectable even when restore is blocked.
The Notes router exposes Note-scoped historical GET and restore POST routes,
projects only revision summaries into current detail, reuses the shared sanitized
Markdown and confirmation paths, and delegates restoration semantics entirely to
the Note service.

*Since MR-2-WP6B (accepted, uncommitted):* these rules are Core's. The save,
the snapshot, the pruning and the restoration are one transaction of
`persistence/notes.rs`, and the summaries leave Core as summaries
([§6](#pages-revisions-and-deletion-with-undo)). An unchanged save no longer
touches `updated_at`.

*Since MR-2-WP6B (accepted, uncommitted):* Core reads the hierarchy, checks its
integrity, compares `expected`, checks that `target` is complete, plans and
writes, all in one transaction (`persistence/notes.rs`). Of what the next two
paragraphs name in Node, only `parseBookHierarchyPayload()`, the errors and their
codes remain; `buildCurrentBookHierarchy()`, `planBookHierarchy()` and the
repositories are gone. The rules, refusals and the single
`book.hierarchy.reordered` record are as described.

Book aggregate hierarchy validation is a read-only contract in
[`book-hierarchy.js`](src/services/book-hierarchy.js), not a mutation endpoint.
`parseBookHierarchyPayload()` accepts one JSON string containing exactly
`{ version: 1, expected, target }`. Each hierarchy is an ordered array of
`{ type: 'page', id }` or `{ type: 'chapter', id, pages: [pageId, ...] }` nodes;
IDs are positive safe integers, with no duplicate Chapters or Pages. Unknown
fields, nested Chapters, and root Page children are rejected rather than repaired.
`buildCurrentBookHierarchy()` validates ownership and complete root membership
before constructing the canonical sequence. Mixed root order comes only from
`book_contents.sort_order` (nonnegative safe integers, no ties; gaps allowed).
Chapter Pages use `notes.sort_order`, with the existing repository's ID tie-breaker;
neither `chapters.sort_order` nor root Page `notes.sort_order` determines root order.
`noteRepository.listAllForBook()` supplies every Page owned by `notes.book_id`,
including Chapter Pages, in deterministic ID order; `listForBook()` stays root-only.

`planBookHierarchy(snapshot, payload)` checks exact current/expected hierarchy
equality, then requires the target to contain the exact current Chapter and Page
sets. It returns detached current/target hierarchies, root target items, a Map of
Chapter target Page orders, changed Page destinations, and a `changed` flag.
Corruption raises `BookContentIntegrityError`; invalid submissions and stale
expectations raise `BookHierarchyValidationError` (a `BookValidationError`, with
`errors.hierarchy`; stale code `HIERARCHY_STALE`, status 409). The helper does not
read repositories, write, log, or call move/reorder methods.

`noteService.reorderBookHierarchy()` is the atomic persistence coordinator. Its
outer synchronous `better-sqlite3` immediate transaction rereads the Book, all
Chapters, all Book Pages, and root memberships; the transaction then reruns the
pure integrity, exact-expected, complete-target, and planning checks. A plan made
before that transaction is never accepted as authorization. True Page-container
changes run first through the existing private move coordinator, followed by the
exact mixed-root `bookContentRepository.reorder()` and every Chapter's exact
`noteRepository.reorder()`. A final authoritative reread and canonical equality
check occur before commit, so any move, membership, reorder, or verification
failure rolls the whole hierarchy back. Exact no-ops perform no writes. One
`book.hierarchy.reordered` activity event is emitted only after a changed commit;
the internal moves emit no per-Page events. No schema migration is required for
aggregate hierarchy persistence. `noteService.getBookHierarchy()` exposes the
same validated canonical read model to Book detail. The hosted Change Order form
submits exactly one versioned `hierarchy` JSON field to
`POST /notes/books/:bookId/hierarchy/reorder`; the route parses through
`parseBookHierarchyPayload()` and delegates persistence only to
`reorderBookHierarchy()`. Initial and stale renders use the current hierarchy for
both `expected` and `target`; a safe non-stale 422 rerender may retain the submitted
target while rebuilding all labels from current server entities. Stale submissions
return 409 with the current hierarchy, and current-integrity or persistence failures
remain server errors. The template opts into the connected mode in
`dedicated-reorder.js`; the legacy flat adapter remains unchanged for its existing
consumers. The Book hierarchy section renders Page and Chapter titles as plain text.
Connected mode owns one editor-wide drag state, uses each Page or Chapter card as the
drag surface, and enumerates direct children
of explicit hierarchy containers, accepts Chapters only at root and Pages at root or
in Chapters (including empty Chapters), and serializes the current DOM into only the
form's `data-book-hierarchy-input` after successful drag mutations. The original
`expected` hierarchy remains immutable, hierarchy movement sends no request, and Save
remains the sole aggregate POST. The same editor-wide controller handles Page and
Chapter Up/Down/Home/End movement within the current container through the existing
keyboard handle, focus restoration, and hierarchy-scoped live announcements. Page
ownership is always derived from its current DOM container. After app-dialog
enhancement, the controller composes with its existing
open/close lifecycle hooks. It captures the hierarchy actually rendered for the
current response as the loaded baseline (not `expected`), restores the existing item
nodes structurally on unsaved X/Escape close, and regenerates `target` while preserving
`expected`; backdrop clicking does not close this dialog. A native form-submit guard
prevents close restoration from replacing a
genuine Save draft before navigation. The legacy root-only reorder and Page Move paths
remain independent and available.

Book Page-preview configuration is deliberately not global metadata. Migration
030 adds one `book_page_preview_settings` row per configured Book plus the
`book_page_preview_pages` membership table. No row means the domain defaults
`random` mode, count `5`, and no selected Pages; defaults are resolved without
backfilling storage. The repository replaces the settings row and complete
selected-ID set in one SQLite transaction, while the service validates the
`random`/`selected` mode, the inclusive `1..25` count, and canonicalizes IDs.
Reads join selections back to `notes.book_id`, and writes reject missing or
foreign Pages, so Book ownership is enforced below the HTTP/UI layer. The
existing Book Defaults POST validates both the global navigation preference and
Book-scoped preview submission before saving either, then uses the shared page-
defaults custom-save hook inside one outer database transaction. This keeps the
single visible Save atomic across `app_meta` navigation and both Book preview
tables, including when either persistence path fails.
Foreign keys cascade Book and Page deletion. An `AFTER UPDATE OF book_id`
trigger removes the old Book's selection only when Page ownership changes;
Chapter/direct moves within one Book retain it, and moving away then back does
not resurrect it.

Book detail is the preview consumer. `renderBookDetail()` reads these settings
through the Book-scoped service and resolves them against the same authoritative
`getBookContents()` snapshot already used by its navigator and order dialog. The
texts of the Pages chosen are then read by id.
The hierarchy is flattened in Book order, including direct and Chapter-contained
Pages. Random mode samples eligible Pages without replacement on each request and
restores Book order for presentation; Selected mode filters stored IDs through
that catalogue. Every valid Book Page is eligible because Book detail has no
current Page. The existing `resolveBookPagePreviews()` resolver supplies the shared
`partials/book-page-previews.njk` partial. Page detail does not load preview settings
or build a preview model for rendering; it retains hierarchy resolution, Book
cover/navigation, Edit, and conditional Project/Asset associations.

Book detail presents the Book cover and polished navigation in the left column
and Page previews in the main column; the redundant main `.book-outline` is
retired. New/Edit Page dialogs reuse the polished navigator inside a native outer
Book-contents disclosure. That disclosure is presentation-only, starts collapsed,
and has no persisted default; its inner Chapter disclosures retain their own
navigation state semantics, with no duplicate Book cover in the dialog. Chapter
detail reuses the Book-cover presentation pipeline and polished shared navigator,
retains its Book ancestor link, and automatically opens the current Chapter
independently of the Book-detail navigation default. On Page detail, suppression of a leading Markdown H1
applies only to rendered output when its visible text matches the Page title.
Stored Markdown and the Edit form value remain unchanged, and other headings
continue to render.

**Transactions are normally owned above the repository layer, by a service or
a narrow coordinating route.** Repositories expose statements and
single-purpose operations; a caller composes them with `db.transaction(...)`
when several must succeed together. Repository methods normally avoid opening
nested transactions, so the caller's transaction can roll the whole unit back
— `projectService.create` relies on exactly this.

Book Defaults, which write `app_meta` and both preview tables, are one change of
Core ([§6](#previews-covers-and-whole-books); since MR-2-WP6C).

No route opens a transaction (since MR-2-WP4): the
shared [`page-defaults.js`](src/routes/page-defaults.js) handler and the Settings
defaults POST in [`settings.js`](src/routes/settings.js) submit one change, which
Core checks and writes whole. The Settings save covers every page section, the
display, image and note settings, and the image rebuild the new policy needs
(`images.project_rebuild.v1`), so a changed policy is never stored without it.
Making the images stays the worker's, outside any transaction.

### Page deletion recovery

Deleting a Page removes it for real: foreign keys still cascade, and no row is
kept as a soft delete. What makes Undo possible is a durable recovery snapshot,
for one Page at a time and for a short window. There is no trash and no way to
browse older deletions. Migration
[`046_add_note_deletion_snapshots.sql`](migrations/046_add_note_deletion_snapshots.sql)
adds `note_deletion_snapshots`, which only Core reads and writes
(`persistence/notes/undo.rs`, [§6](#pages-revisions-and-deletion-with-undo)).
It deliberately has no foreign keys to live records, because the Page is gone by
definition and its parent may go too; restoration re-validates every dependency.

A row holds a public `id`, `owner_key`, `note_id`, `book_id`, `chapter_id`,
`created_at`, `expires_at`, `restored_at`, `snapshot_version` (currently 1) and
`snapshot_json`. An active row has a payload and no `restored_at`, a restored row
has `restored_at` and no payload, and an expired row has neither. The payload
holds **saved data only; an unsaved editor draft is never in it**:

- `graph`: the raw `notes` row (original ID, content, order and timestamps), every
  raw revision row unparsed (so even malformed history survives unchanged), and
  the Page's current project and asset associations.
- `parent`: the Book's and Chapter's `created_at`, which pin their identity and not
  only their numeric IDs.
- `before`: the affected ordering (Page `sort_order`s in the container and, for a
  direct Book Page, the `book_contents` rows) plus whether the Book's selected
  previews included this Page.
- `after`: the same ordering once the deletion has applied, plus the Book's preview
  mode and selected Page IDs.

**Deletion and restoration are each one `BEGIN IMMEDIATE` transaction.**
`noteService.deleteNoteWithUndo` captures the snapshot, deletes the Page and inserts
the row together, so there is never a deletion without its snapshot or the reverse.
`restoreDeletedNote` validates, reinserts the graph with its original Page and
revision IDs and timestamps, reinstates the ordering and any preview selection,
compares the result with the snapshot, and consumes the opportunity
(`markRestored` clears the payload). No revision is created, `updated_at` does not
move, and AUTOINCREMENT high-water marks are untouched, so later IDs stay new.
A Page's rank among a project's related notes is not in the snapshot and does not
come back. Any failure rolls back everything, including the consumption,
so a refused or failed attempt keeps the opportunity, and a consumed one cannot be
restored twice. Activity (`note.deleted`, `note.deletion_undone`) is logged only
after commit.

**Restoration refuses rather than improvises.** It never moves the Page elsewhere
or overwrites newer data. Each conflict changes nothing and has its own code:

| Code | Refused when |
|---|---|
| `UNDO_UNAVAILABLE` | unknown or malformed locator, another owner's record, a wrong token, or an unknown snapshot version |
| `UNDO_EXPIRED` | the window has ended, or the payload was already cleared |
| `UNDO_ALREADY_RESTORED` | this opportunity was already consumed |
| `UNDO_PARENT_MISSING` | the Book is gone, or its `created_at` differs |
| `UNDO_PARENT_CHANGED` | the Chapter is gone, is in another Book, or its `created_at` differs |
| `UNDO_ID_CONFLICT` | the Page ID or any revision ID is occupied |
| `UNDO_ASSOCIATION_MISSING` | a project or asset the Page was connected to is gone |
| `UNDO_ORDER_CHANGED` | the container's current ordering differs from `after` |
| `UNDO_PREVIEW_CHANGED` | the Page was a selected preview and the Book's preview mode or selection differs from `after` |

A Page that was not a selected preview takes no part in the preview check, so later
preview edits do not block it. Ordering is compared conservatively for the whole
container: a later deletion in the same Chapter or the same direct Book scope
changes it, so after several deletions there Undo proceeds newest-first, and an
older one answers `UNDO_ORDER_CHANGED` until the newer ones are undone.

**Expiry and cleanup.** The window is ten minutes. Expiry is decided inside the restore transaction,
from a clock read once the write lock is held, so a cleanup failure can never make
an expired Undo valid. Being in SQLite and keyed by the persistent secret (§14),
an opportunity survives a normal application restart. Cleanup is opportunistic and
part of a change: every change of a Page runs it in its own savepoint, so its
failure cannot alter that change. Reading a deletion, or starting the application,
removes nothing (MR-2-WP6-G1). It clears
expired payloads and removes receipts 24 hours after their `expires_at`, after which
a locator simply answers `UNDO_UNAVAILABLE`. Clearing a payload is a logical
removal only: old content may physically remain in free SQLite pages, the WAL and
existing backups. Managed backup restore removes every opportunity from the staged
database (§15).

### Idempotent creation foundation (ID-01)

ID-01 adds the persistence and identity foundation for application-wide
idempotent creation. **No creation route uses it yet**: every current
creation path keeps its existing behavior until its approved integration
package. Nothing below describes a domain as protected.

*Since MR-4-WP7A (accepted, uncommitted)* the ledger is Core's alone: `creation-operation-repository.js` keeps the
forms of an identity and `readCreationGeneration`, its ledger primitives are gone, and the graph has no `creationOperationService`.

**Pieces.** Migration `049_add_creation_operations.sql` (the
`creation_operations` ledger, its triggers, and the
`creation_operation_generation` app_meta record);
`src/data/creation-operation-repository.js` (guarded ledger primitives,
`readCreationGeneration`);
`src/services/creation-operation-service.js` (canonical payload encoding,
owner subjects, evidence classification and the per-request service,
`createNativeRequestCreationService`). Core issues and verifies every ticket
and derives every owner key and fingerprint; the Web holds no key and has no
ticket authority of its own (the outgoing secret-backed service is removed,
MR-0A-WP4). The per-request service carries only what Core answered for that
one request, so `createApp` publishes the orchestrator, not a service.

**Ledger.** One row per server-issued operation: a compact receipt with
operation id (128-bit random), database generation, pseudonymous owner key,
operation type, canonical target scope, state, fingerprint version and keyed
payload fingerprint, issued/admission-deadline/accepted/resolved/updated
times (epoch ms), result version with bounded result references (≤ 8
`{kind, id, key?}`, ≤ 1 KiB, validated on write and on read) and a bounded
outcome code. It never stores request payloads, Markdown drafts or file
contents. There are no foreign keys to domain tables, so deleting a created
entity can neither cascade into its receipt nor make the operation
executable again.

**States and legal transitions.**

| State | Meaning | Shape |
|---|---|---|
| `issued` | ticket issued, nothing admitted or created | no fingerprint, no times beyond issue, no result |
| `accepted` | payload identity bound, no committed result confirmed | fingerprint + `accepted_at` |
| `committed` | creation succeeded | fingerprint, `resolved_at`, result refs |
| `rejected` | authoritative refusal, creation did not commit | fingerprint, `resolved_at`, outcome code |
| `closed` | durably fenced; no later delivery can start creation | `resolved_at`, outcome code (fingerprint iff it was admitted) |

Only `issued → accepted | closed` and `accepted → committed | rejected |
closed` exist. CHECK constraints enforce each state's shape; triggers refuse
any other transition, any change to identity columns, any change to a
terminal row, any rebinding of a bound fingerprint, inserts that do not start
`issued`, and deletion of any row that is not `issued`. These hold for any
SQL, not only the repository. An unused ticket past its deadline is not a
separate state: it stays `issued`, is never admittable, and may be removed.

*ID-F1 correction.* `operation_id` is explicitly `NOT NULL` (and must be
text): in an ordinary rowid table SQLite accepts NULL in a `TEXT PRIMARY
KEY`, and the format CHECK alone passed NULL. An identity is minted once: a
`BEFORE INSERT` guard (`creation_operations_identity_minted_once`) refuses any
insert whose `operation_id` already exists. It runs before conflict
resolution, so `INSERT OR REPLACE`, `REPLACE INTO`, `INSERT OR IGNORE` and
UPSERT (`ON CONFLICT DO NOTHING / DO UPDATE`) all abort instead of deleting
and recreating a receipt or rewriting it; this does not depend on
`recursive_triggers` (off in production), which is why the delete guard
alone could not protect a receipt from REPLACE. A duplicate plain `INSERT`
now fails with the guard's message rather than the PRIMARY KEY error.
Fresh issuance, every legal transition and bounded cleanup of expired
`issued` rows are unchanged. Migration 049 itself was amended (it was
unreleased and unapplied when corrected).

**Repository and transactions.** Each primitive is one guarded statement
(plus a read-only classification when it matched nothing), so it is atomic
alone and joins the caller's transaction without opening its own. Every
transition is keyed by the full identity (id, generation, owner, type,
scope) and by the database's *current* generation, read from app_meta inside
the same statement. Exactly one concurrent `bindPayload` binds an operation;
others observe `accepted` with `fingerprintMatches`. A caller that combines
a transition with domain writes (ID-02) must run both in one
`db.transaction(...).immediate()` so the receipt and the entity commit or
roll back together; a deferred read-then-write transaction can fail with a
busy-snapshot error under contention.

**Owners.** With authentication enabled the owner is the authenticated
operator's stable username (from the session row), never the per-session
identity, so signing in again recovers the same operations. With
authentication disabled it is the existing disabled-mode CSRF visitor cookie;
a lost or expired cookie is a new owner and never inherits old operations.
Neither mode falls back to the other, and authentication/CSRF behavior is
unchanged (`creationOwnerSubject`). The owner key is an HMAC under a derived
owner key, separated by owner kind; raw identities are not persisted.

**Tickets.** `cco1.<base64url payload>.<base64url HMAC>`; the payload is the
fixed-order array `[version, installationId, generation, operationId, type,
scope, admissionDeadline]` and the MAC also covers the owner key, which is
not disclosed. Verification enforces bounded length (768), canonical
encoding, supported version, installation, MAC (wrong owner is
indistinguishable from forgery), type and scope; for `purpose: 'admit'` also
the current generation and the deadline. `purpose: 'recover'` accepts an
earlier generation and a passed deadline; `assess` then classifies from the
ledger: `issued`, `expired`, `accepted`, terminal states, `historical`
(earlier-generation receipt present here: evidence only), `replaced-timeline`
(earlier generation, no receipt here: outcome unknowable, never fresh) or
`missing` (current generation, unexpired, no row: refused). A ticket is not
authentication, CSRF or authorization; ID-02 and domain integrations enforce
those.

**Keys.** HKDF-SHA256 over the persistent installation secret (the pepper in
Core's authentication storage, outside the application database and its
Backups; never sent to the Web) with a distinct `info` per purpose: ticket MAC, owner key, payload fingerprint,
public installation id. Replacing the pepper changes the installation: all
earlier tickets, owner keys and fingerprints then fail closed.

**Fingerprints.** `computeFingerprint(type, bytes)` is a keyed, versioned
(v1) digest bound to the operation type; `fingerprintMatches` recomputes with
the *stored* version. Inputs must be canonical bytes; `encodeFingerprintFields`
offers a typed, length-prefixed encoding (absent, exact string, integer,
boolean, ordered list, sorted set, dynamic-default sentinel, file SHA-256)
but decides nothing about semantic equivalence. Each domain integration
defines its own canonical intent.

**Retention.** Admitted and terminal rows are kept indefinitely (enforced by
trigger). Unused tickets have a seven-day first-admission deadline;
`deleteExpiredUnadmitted({ now, limit ≤ 500 })` removes only expired
`issued` rows in one statement, so a concurrent admission either wins (row
survives as `accepted`) or finds the row gone (`missing`). A removed
ticket's signed deadline has passed, so it can never become a fresh
operation. No scheduler calls cleanup; ID-02 calls it opportunistically and
bounded at ticket issuance. Measured footprint: about 470 bytes per
receipt including indexes (`test-results/creation-id-01/storage-measurement.json`).

**Result identity (requirements on integrations).** Within one database
timeline the core creation tables (`projects`, `releases`, `books`,
`chapters`, `notes`, `assets`, `tags`, category tables) use AUTOINCREMENT, so
a deleted id is not reallocated; Page deletion Undo re-inserts the same Page
with its original id, which is the same entity. Tables with a plain
`INTEGER PRIMARY KEY` (for example `watermarks`, `processing_presets`) can
reuse the highest deleted id, and so can any AUTOINCREMENT table rebuilt by a
`CREATE … INSERT SELECT … DROP … RENAME` migration, because the rebuild resets
`sqlite_sequence` to the surviving maximum. An integration whose ids can be
reused must record a stable discriminator in the result `key`, and future
rebuild migrations of receipt-referenced tables must preserve the
`sqlite_sequence` high-water mark.

**Generation fencing.** The generation identifies a database timeline. It is
created by the migration, stable across restarts, and rotated only by a
managed Restore (Core, `restore/transform.rs`, after migrations and before the
staged file is published). Triggers refuse deleting it or rotating it to a non-new value.
Because every write rereads it from the connection's own database, a graph
built around a restored database uses the new generation, and a replaced
graph's repository is bound to a closed connection. An operation from an
earlier generation can never be admitted, resumed, committed, rejected or
closed; its receipt, if the restored database holds one, is historical
evidence only. Future durable jobs and filesystem side effects must respect
the same fencing after restore.

**Reserved for later packages.** ID-02: admission/execution orchestration,
domain transaction participation, concurrent-execution resolution, status
and close endpoints, definitive failure classification (a generic 500,
dropped connection or malformed response is never proof of rejection), and
opportunistic cleanup. Later packages: domain canonicalization and result
adapters, the shared client recovery controller, Project directory
reservations, durable processing jobs and filesystem side-effect recovery,
backup-creation idempotency.

### Creation orchestration and HTTP contract (ID-02)

ID-02 adds the shared, transaction-aware orchestration and HTTP contract on
top of the ID-01 ledger, tickets and generation. **It is infrastructure only:
no production creation route is keyed yet, production wiring registers no
domain adapter, and Notes, Projects, Releases and every other creation path
keep their existing behavior.** Nothing below describes a production domain
as protected.

*Since MR-4-WP7A (accepted, uncommitted)* the orchestrator holds no database, repository or transaction. It checks an
adapter's contract and a ticket's target, builds the intent and the fingerprint, and presents what Core decided. Admission, completion,
status, listing, Close and recovery run in Core for every registered type ([`native-creation-operations.js`](src/services/native-creation-operations.js)); `runNativeCreationDelivery` is
the one route helper, and `runCreationDelivery` is gone. The two durable steps below are Core's transactions. An adapter has no `create`,
`afterFirstCommit`, `execution`, `completion` or `ledger` any more.

**Pieces.** `src/services/creation-operation-orchestrator.js` (adapter
contract, two-step delivery, status, Close, recovery listing);
`src/middleware/creation-operation-transport.js` (ticket extraction);
`src/routes/creation-operations.js` (routes, disposition → HTTP mapping,
`runCreationDelivery` for domain routes). `createApp` builds one
`app.locals.creationOperationOrchestrator` per graph over the same connection
and repository instance as `creationOperationService`, with
`opts.creationOperationAdapters` (empty in production), and mounts
`/creation-operations` after the maintenance gate, session resolution, CSRF
and `requireAuth`. `opts.creationOperationIntegrationRouter` exists only for
isolated test construction (disposable fixture routes); production never
supplies it. The one ID-01 change is additive: `service.now()` exposes the
service's validated clock so every orchestration decision uses one time
source.

**Two durable steps.** A keyed delivery is never one transaction:

1. *Admission* — `BEGIN IMMEDIATE`: verify the current generation; read the
   owner's row for the ticket's id/generation; type and scope must match the
   ticket; an `issued` row must still be before its admission deadline and is
   then bound (`issued → accepted`); an `accepted` or terminal row must carry
   the same fingerprint (otherwise payload mismatch). `COMMIT`.
2. *Completion* — `BEGIN IMMEDIATE` again: re-read the row, generation,
   owner/type/scope and the *stored* fingerprint (compared under the stored
   fingerprint version); a resolved row returns its receipt; only an
   `accepted` row runs the adapter's `create`. The whole domain graph and the
   committed receipt (`recordCommitted`) are written in this one transaction.
   The response is rendered only after `COMMIT`.

Because admission commits first, the original payload identity survives any
rollback of step 2, and a different payload can never take over the
operation.

**Refusal versus rollback versus unknown.** `create` runs inside a nested
better-sqlite3 transaction (a SAVEPOINT). A `CreationRefusal` whose code the
adapter declared rolls back exactly the adapter's partial writes and records
a definitive `rejected` receipt in the same outer transaction (422). Any
other error, an undeclared code, an invalid result reference or an async
(thenable) result rolls the whole transaction back (and, since ID-F1, any
database access the adapter deferred finds its handle revoked; see
"Transaction-scoped adapter access and admissions (ID-F1)"): the row stays `accepted` and the
original payload may be retried (500 `CREATION_NOT_COMMITTED`, returned only
after re-reading the row and finding it still `accepted`). If even that read
fails, the answer is `outcome-unknown`. A raw 500 is never treated as proof
that nothing committed: the client asks `/status`.

**Refusal outcomes.** Only the bounded outcome code (`[A-Z][A-Z0-9_]*`, from
the adapter's declared `refusalCodes`) is persisted. Codes are versioned by
name: a released code never changes meaning; a new meaning gets a new code.
The first response carries bounded field feedback (`fields`, ≤ 32 entries,
≤ 300 characters each) that is never persisted; a replay returns the code, an
optional generic `describeRefusal` message, `fields: null` and
`fieldsRetained: false`, because the original field messages were not kept
and cannot be reconstructed. Corrected content is a new operation with a
fresh key (the rejected key refuses a different payload).

**Expiry.** First admission and retry differ. Deliveries verify tickets with
`purpose: 'recover'` (MAC, installation, owner, type, scope) and decide
eligibility under the writer lock: an `issued` row enforces the seven-day
deadline; an `accepted` row executes with its original payload after the
deadline; a `committed` row replays regardless of age; `rejected`/`closed`
return their state and never execute; an earlier-generation ticket yields
`historical` (receipt present, read-only) or `replaced-timeline` (unknown
outcome); a missing row is `expired` (deadline passed) or `missing`, and is
never recreated. `purpose: 'admit'` is unchanged but is not applied to
deliveries.

**Concurrency.** The SQLite writer lock is the only serialization; there are
no process-local busy flags. Matching deliveries can all pass admission; only
the one that finds the row still `accepted` inside its completion lock
executes, and the others then read the receipt. `accepted` does not mean
"executing": it can be waiting, rolled back, interrupted by a crash or
awaiting a retry, and any matching delivery may complete it. A busy writer
lock (`SQLITE_BUSY`) yields `contention` (503, `Retry-After: 1`) with the
same operation id. This is verified with real independent connections in
worker threads and child processes killed mid-operation.

**Atomic Close.** `POST /creation-operations/close` runs under the same
writer lock: committed wins (the result is returned, 200); `rejected`/
`closed` return unchanged; an unexpired `issued` operation, or an `accepted`
operation of the `database` execution model, is closed (`CLOSED_BY_OWNER`),
so a delayed delivery sees `closed` before any domain write. An expired
unused ticket is reported `expired` without a write. Adapters with
`execution: 'external'` (future filesystem/durable-job packages) are never
closed generically while `accepted`: they must supply `closeEligibility`
proving the operation is unexecuted, otherwise Close answers
`recovery-required` (or `processing`). A status read showing no committed
result is not cancellation.

**HTTP contract.** All responses are `Cache-Control: no-store`, with JSON
shape `{ status, code?, message?, creation: { disposition, operationId, … } }`.

| Route | Auth/CSRF | Behavior |
|---|---|---|
| `POST /creation-operations` `{ operationType, scope }` (closed schema) | session + CSRF | 201 with `ticket`, `operationId`, `admissionDeadline`, `keyEnforcement`; unregistered type 400, invalid scope 400, unauthorized scope 404; never creates a domain entity; removes ≤ 25 expired unused rows |
| `GET /creation-operations/status` (ticket in `Idempotency-Key` only) | session | 200 with the authoritative disposition; never admits, binds, executes or changes state |
| `POST /creation-operations/close` (header or `_creationOperation`) | session + CSRF | atomic fencing as above |
| `GET /creation-operations?operationType&scope&limit≤50&cursor` | session | one bounded page of the owner's operations for an authorized scope (ID-F2 traversal: admitted unresolved, then unused deliverable, then history; newest first; `nextCursor`, scope `counts`): `unused`, `expired-unused`, `submitted-unresolved`, terminal states, `historical`; no tickets, fingerprints, owner keys or payloads |

Delivery dispositions (domain routes through `runCreationDelivery`): first
commit 201 (native: 303 to the result's location); committed replay 200 +
`Idempotency-Replayed: true` (native 303); payload mismatch 409
`CREATION_PAYLOAD_MISMATCH`; a verification-only recovery ticket on an
operation with no bound payload 409 `CREATION_ORIGINAL_UNVERIFIED` (ID-F2;
nothing bound or created); malformed, duplicated or conflicting key 400;
type or scope mismatch 400 `CREATION_KEY_MISMATCH`; another owner's, forged
or foreign-installation ticket 404 (concealed); missing key on a `required`
adapter 428 `CREATION_KEY_REQUIRED`; definitive refusal 422 (a replay adds
`Idempotency-Replayed`); closed 409; expired unused 410; earlier timeline 410 (corrected in ID-03; ID-02 shipped 409)
`CREATION_TIMELINE_REPLACED`; contention 503; rolled back 500
`CREATION_NOT_COMMITTED`; unknown 500 `CREATION_OUTCOME_UNKNOWN`;
`processing` 202 and `recovery-required` 409 are reserved for specialized
packages. Status reports every verified classification as 200.

**Owners and authorization.** The owner key is derived from the request
context only (`creationOwnerSubject`: operator username, or the disabled-mode
visitor cookie), never from input. Issuance and listing call the adapter's
`authorizeScope` (`purpose: 'issue'` may refuse an archived parent;
`'recover'` should not). Result lookup calls `resolveResult` with the request
context on every replay, status and listing, so existing resource
authorization applies, and replay never requires creation eligibility.

**Ticket transport.** The `Idempotency-Key` header (bare or sf-string
quoted) and/or the `_creationOperation` body field (URL-encoded, JSON, or a
multipart parser's field map); when both are present they must be equal.
Duplicated values (repeated header lines or fields), non-strings, more than
768 characters and characters outside base64url/`.` are refused.
`separateCreationTransport` removes the ticket and `_csrf` before
canonicalization, so a fresh CSRF token on retry never changes the intent and
closed JSON schemas validate domain fields only. Multipart routes keep their
admission and upload-lifetime ordering and pass their collected field map.
Tickets, fingerprints, owner keys and payloads are never logged; diagnostics
carry the operation type and error name only.

**Domain adapter contract** (`defineCreationAdapter`). Every callback is
synchronous: async functions are refused at registration (an early
diagnostic only) and a thenable result aborts the transaction. The `db`
every hook receives is a transaction-scoped handle, never the raw
connection (ID-F1, below). Fields: `operationType`; `execution`
(`database` | `external`); `keyEnforcement` (`optional` | `required`);
`refusalCodes`; `parseScope(raw)` → canonical scope or null;
`authorizeScope({ db, scope, context, purpose })`;
`canonicalize(input, { scope, context })` → `{ intent, fingerprintFields }`
using the ID-01 typed encoding (throw `CreationInputError` for malformed
input, and nothing is admitted); `create({ db, intent, scope, context,
operationId })` → `{ resultRefs }`, written on the orchestration connection
only; `resolveResult({ db, resultVersion, resultRefs, scope, context })` →
`available` | `deleted` | `unauthorized`; optional `resultLocation`,
`afterFirstCommit` (runs once, only after the delivery that committed;
failures are logged and never change the outcome), `describeRefusal` and
`closeEligibility`. `result_version` is the ledger envelope version (1);
adapters version reference semantics through `kind`.

**Transaction-scoped adapter access and admissions (ID-F1).** Correction of
two ID-R1 findings: a `create` that returned
`Promise.resolve().then(() => write())` was rolled back, yet its continuation
then wrote the graph on the same connection outside any transaction while
the receipt stayed `accepted` (so a matching retry could create again); and
the public admission object let a caller change `intent` after its
fingerprint was bound, so content B committed under A's fingerprint and
replays of A returned B.

*Retired by MR-4-WP7A (accepted, uncommitted):* no adapter runs a statement in Node any more, so
`creation-execution-scope.js` and its handles are gone. What follows is kept as the record of why they existed.

*Scoped handles* (`src/services/creation-execution-scope.js`). Adapters never
receive the raw connection. `create` gets a **write** handle leased inside
the completion SAVEPOINT; every other hook (`authorizeScope`,
`resolveResult`, `describeScope`, `closeEligibility`, `afterFirstCommit`)
gets a **read** handle (only statements SQLite reports `readonly`) leased
for that one call. The orchestrator revokes the lease synchronously in a
`finally` as the hook returns or throws (on commit, refusal, contract
violation or any error), before the savepoint is released and before any
microtask, `nextTick`, immediate or timer the adapter scheduled can run.
After revocation the handle, every statement prepared through it
(including chained `pluck`/`raw`/`expand`/`bind`), every nested transaction
function created from it and every open iterator throw
`CreationExecutionScopeError` (`SCOPE_REVOKED`) and touch nothing. A write
lease also dies permanently if it observes that its transaction has ended
(`SCOPE_NO_TRANSACTION`), so it can never serve a later transaction. The
handle exposes only `prepare`, `transaction`, `inTransaction`, `access` and
`active`; there is no `exec`, `pragma`, user function, backup or statement
`.database`, and `BEGIN`/`COMMIT`/`END`/`ROLLBACK`/`SAVEPOINT`/`RELEASE`,
`PRAGMA`, `ATTACH`, `DETACH` and `VACUUM` are refused, so a handle cannot
end, escape or reconfigure the transaction. `handle.transaction(fn)` (and its
`.deferred`/`.immediate`/`.exclusive` aliases) runs nested as a SAVEPOINT and
refuses a thenable result, so existing repositories constructed over the
handle (`createBookRepository(handle)`, etc.) work unchanged inside the
execution and die with it. A refused thenable's eventual settlement is
logged as `creation.adapter.deferred_settled` (hook, settlement, error
name/code): it is observed, never executed or treated as an outcome.
Deferred work the adapter did not return (a bare `setTimeout`,
`queueMicrotask`) fails in the adapter's own continuation; an uncaught
`CreationExecutionScopeError` there reaches the process like any other
uncaught error, which is an adapter defect.

*Trust boundary.* This is a capability discipline for trusted, reviewed
adapter code, not a sandbox: JavaScript cannot stop an adapter module that
independently imports or captures an unrestricted connection, or a
repository or service built on one. The supported contract is therefore:
**an adapter performs every database write of a creation through the `db`
handle of that `create` call** (directly, or through repositories/services
constructed over that handle for that call) and never through a
module-level, app-graph or captured connection, repository or service; it
never retains handles or statements beyond the call; and it does no
database work in deferred continuations. Read hooks follow the same rule
with their read handles. Code review of each integration enforces this.

*Admissions.* `admit` returns `{ disposition: 'admitted', newlyBound,
admission }` where `admission` is an opaque frozen handle exposing only
`operationId`, `operationType` and `scope` (labels, never authoritative).
The orchestrator keeps the claims, an owned copy of the canonical
fingerprint bytes, the intent snapshot and the admission's authorization
context snapshot (below) in a private `WeakMap`. `complete(admission)` accepts only a handle
minted by that orchestrator (and so bound to its connection and adapter
registry); anything else (a copy, a prototype child, the pre-F1 object
shape, a handle from another orchestrator or database) throws
`CreationAdmissionError` and writes nothing. A handle may be completed again
after a retryable failure; the ledger still decides (generation, owner,
type, scope, stored fingerprint, state) under the writer lock. The intent
snapshot and fingerprint bytes are taken from the same `canonicalize`
result in the same synchronous step, before any caller code runs again: the
snapshot is a detached deep copy (plain objects, dense arrays, strings,
finite numbers, booleans, null, bigint, `Buffer`/`Uint8Array` copied byte
for byte; class instances, functions, accessors, cycles, `Date` and other
non-plain values are an adapter contract error before anything is admitted;
a `"__proto__"` key stays data). Each execution receives a fresh deeply
frozen copy, so neither the caller's input, the adapter's retained
structures, nor an earlier attempt's mutation can change what executes. The
ledger still stores only the keyed fingerprint, never the payload;
per-domain canonicalization is unchanged.

*Authorization context (ID-F3).* Every orchestrator call captures its
`context` once, on entry, as a privately owned, immutable snapshot; no hook
ever receives a caller-owned object. Supported shape: a plain object whose
`auth` is narrowed to exactly `{ enabled, authenticated, username }`
(booleans and a bounded string; every other auth field, including the
session's CSRF token, is not captured), and whose other values are plain
data (null, booleans, finite numbers, strings, dense arrays, plain or
null-prototype objects; `undefined` entries are omitted), deep-copied and
deep-frozen. Functions, class instances (requests, responses, sessions,
database handles), `Buffer`s, `Date`s, `Map`/`Set`, symbols, accessors,
cycles and oversized structures throw `CreationContextError` before
anything is issued or admitted. The caller's objects are only read, never
frozen. The route passes `{ ...domainContext, auth: res.locals.auth }`; the
disabled-mode visitor secret is used only to derive the owner key and never
enters a context. When the snapshot states an authentication-enabled
operator, that operator must derive exactly the call's `ownerKey`; a
contradicting context is concealed as `not-found` (nothing binds). For an
admission, this one snapshot is the context `canonicalize`, `create` (every
attempt, including retries after rollback), `resolveResult` and
`afterFirstCommit` see: mutating or replacing the caller's objects after
`admit`, supplying a context through `complete`, or an adapter hook writing
to it (it throws) cannot change the identity a later hook sees. It is never
persisted. The snapshot fixes *who the operation acts for*, not *what that
identity may do*: domain authorization, target eligibility and the database
generation are still checked where they always were (`authorizeScope`,
`create`'s own eligibility checks, the writer-locked ledger reads), and a
later status, replay, recovery, listing or Close request is authenticated
and authorized as itself, with its own context, never with an earlier
admission's snapshot.

*ID-04+ handoff.* (1) Write `create` against `context.db` only; build any
repository you need inside `create` from that handle (statements prepared at
construction are fine). (2) Keep `create` fully synchronous; never schedule
database work. (3) Return plain-data intents from `canonicalize` (convert
dates, files and rich objects to strings, bytes or plain metadata first);
mutating `intent` inside `create` throws. (4) Read hooks get read-only
handles; `afterFirstCommit` cannot write (it runs after COMMIT). (5) Treat
`admission` as opaque; call `complete` on the orchestrator that admitted it,
or use `deliver`. External execution models (`execution: 'external'`) keep
their filesystem/job work outside these handles and still need
`closeEligibility`.

**Stable result identity (R3).** A replay must never return an unrelated
entity. Each adapter records a discriminator in the ref `key` that it can
check on resolution (the ID-02 fixture stores the creating operation id on
the entity) and reports `deleted` when the id is gone or now belongs to a
different entity. This is verified with a deliberately reused `INTEGER
PRIMARY KEY`. A deleted result is recognized as a prior creation: no
recreation, no link. Adapters for tables whose ids can be reused (a plain
`INTEGER PRIMARY KEY`, or an AUTOINCREMENT table after a rebuild migration)
must persist such a discriminator, and future rebuild migrations of
receipt-referenced tables must preserve `sqlite_sequence`. Production
adapters define theirs when they integrate.

**Restore.** Admission, completion and Close each compare the ticket's
generation with the current generation inside their writer transaction. A
rotation between admission and completion fences the write; an admission made
before a restore cannot execute afterward (since ID-F1 a rebuilt graph
refuses the replaced graph's admission handles outright); a graph bound to the replaced
connection fails closed (`outcome-unknown`, no write). Included historical
committed receipts stay readable (`historical`, with the authorized result);
missing ones are `replaced-timeline`. The maintenance gate is unchanged.

**Compatibility and cutover.** Per route family: with `keyEnforcement:
'optional'` an unkeyed request runs the route's existing code path unchanged
(no key is synthesized, since a server-generated key gives no retry
continuity), and a keyed request takes the idempotent path. Switching an
adapter to `'required'` answers unkeyed requests 428. Existing callers keep
working until their integration packages migrate them. Expired unused rows
are removed opportunistically at issuance (≤ 25 per call); admitted and
terminal receipts are never deleted; there is no scheduler.

**ID-03 handoff (client controller).** Obtain a ticket with `POST
/creation-operations` before dispatching the domain request and persist it
with the draft. Send it as `Idempotency-Key` (enhanced) or the hidden
`_creationOperation` field (native) on every retry, with the byte-identical
intent and any fresh CSRF token. After a lost issuance response, issue again
(the orphan row expires unused). After a lost delivery response or any 5xx,
query `/status` and never assume failure. On a 409 payload mismatch, retain
the original operation identity, resolve its outcome (Check result, exact
retry of the retained original, or atomic Close), preserve the newer draft
changes, and require either an authoritative closure or an intentional
separate creation before the newer draft is created under a new key; a key is
never minted automatically (see "Recovery by payload availability (ID-F2)").
On 422 show the first response's fields, or on replay the code and message
only. Treat a committed answer as the outcome. Use the paginated listing for
the native recovery view. Tickets are bearer values for their owner: keep
them out of URLs and logs; the listing returns none, and a client that lost
its ticket recovers only a verification-only one through `POST
/creation-operations/recover`.

**Not yet done.** No production adapters, keyed routes, Project reservations, filesystem or durable-job recovery, or
archive/import/backup idempotency.

### Client creation controller and recovery (ID-03)

ID-03 adds the reusable client controller, the shared recovery interface,
server-backed identity recovery and the native recovery page. **It is still
infrastructure only: production wiring registers no domain adapter, so no
Notes, Projects, Releases, Book, Chapter or other production creation form
uses it yet.** It is qualified with the disposable ID-02 widget domain
registered only through isolated test construction.

*Since MR-4-WP7A (accepted, uncommitted)* the server's part of this, `recover`, `closeById` and the listing, reads and
closes through Core for all types, disabled Project categories included. The client is unchanged.

**Pieces.** `src/static/client/creation-operation.js` (registry, sessions,
operations, intent, persistence, outcome model, default recovery renderer);
an opt-in integration in `src/static/client/app-dialogs.js`; server additions
in `creation-operation-service.js` (`reconstructTicket`),
`creation-operation-repository.js` (`findOwnedOperationById`,
`listOwnerScopeUnresolved`, since removed), `creation-operation-orchestrator.js` (`recover`,
`closeById`, unresolved-first listing, presentation hooks) and
`routes/creation-operations.js` (`POST /recover`, the native recovery page,
`prepareNativeCreationForm`, the 410 correction);
`src/views/creation-operations/recovery.njk`; a small block of shared styles
at the end of `creatorcrate.css`. ID-F2 adds the verification-only recovery
ticket (`service.recoveryTicket`, `capability` on verified claims), the
`unverified` admission refusal, the ranked keyset traversal
(`repository.pageOwnerScopeOperations`, `countOwnerScopeAttention`,
`encodeRecoveryCursor`/`decodeRecoveryCursor`) and the client's deliberate
candidate selection.

**Ownership outside replaceable DOM.** One registry per window
(`window.__creatorCrateCreationOperations`, non-enumerable) owns every
operation: ticket, operation id, type, scope, the immutable dispatched
intent, dispatch sequence, latest authoritative outcome and recovery
metadata. A *session* (keyed, e.g. `dialog:<id>`) is one intentional
creation flow; a host attaches to it and can be replaced at any time — the
next host attached to the same key is rendered the same state, and responses
are delivered to whichever host is attached when they arrive. Hosts own only
their fields, validation, serialization, editor integration, placement,
result presentation, refresh and explicit existing-record editing.

**Host adapter contract** (`session.attach(host)`): `serialize()` → intent
(throws → "could not be prepared", nothing sent); `csrfToken()` (read fresh
for every request); `onCreated(payload, response, { op, replayed })` → may
resolve `{ refreshed: false }`; `refresh({ op, result })`;
`onRejected(outcome, payload, response)`; `onUnresolved(state)`;
`onUndispatched(reason)`; `resetDraft()`; optional `reviewChanges`,
`allowCreateAnother`; `render(view)` (or use `renderCreationRecovery`).
Session API: `submit`, `retryOriginal`, `retryWithCurrentDraft` (ID-F2:
verification of re-entered values, only once the server reports a bound
fingerprint), `checkResult`, `closeOriginal`, `discardDraft`,
`createAnother`, `retryRefresh`, `acknowledge`, `reviewChanges`, `discover`,
`candidates`, `select(operationId)`, `showMoreCandidates`, `retainsDraft`,
`draftChanged`, `view`. Optional host `draftDirty()` (ID-F2) tells an
untouched form from newer edits when no original intent is held to compare. Specialized JSON owners use the
session directly with `createCreationIntent({ encoding: 'json', json })`;
they need no DOM dialog.

**Immutable submitted intent.** `createCreationIntent` freezes `{ action,
method, encoding, entries | json }`: `urlencoded` and `multipart` keep
ordered `[name, value]` entries (repeated names, explicit empty strings,
exact strings including LF/CRLF and Unicode, File/Blob values by reference);
`json` keeps the exact body string. `_csrf` and `_creationOperation` are
transport and never part of an intent. Every delivery builds a fresh body
from the retained intent (`creationRequestBody`), never from the DOM or the
editor; a fresh CSRF token travels as `X-CSRF-Token`. The intent lives in
memory for the page's lifetime only; after a hard reload it is not
reconstructed from a ticket or fingerprint, and the recovery rules of
"Recovery by payload availability (ID-F2)" apply. Retaining File bytes beyond
the browser's File snapshot is a later multipart package's concern.

**Ticket acquisition and dispatch ordering.** `submit()` captures the intent
synchronously, then `POST /creation-operations`, then binds the returned
ticket to that frozen intent, records minimal metadata, and only then
dispatches the domain request with `Idempotency-Key`. Activation during
issuance returns the same pending promise (one logical operation). A failed
or lost issuance dispatches nothing (the orphan expires unused; the next
attempt issues again). The controller distinguishes issuance failure,
serialization failure, missing transport (`fetch` absent), not-sent and
dispatched-with-unknown-outcome; an issued ticket whose delivery never left
the page is reused by the next activation. Browser storage is never a
prerequisite.

**Client states** (`CREATION_STATES`, legal edges in `CREATION_TRANSITIONS`;
client UI states, not ledger states): editing, obtaining-ticket, sending,
unconfirmed, checking-result, retrying-original, closing-original, created,
rejected, closed, payload-mismatch, processing, recovery-required,
expired-unused, deleted-result, replaced-timeline. Mapping of server
dispositions (`classifyCreationDisposition`): committed → created (result
`deleted` → deleted-result); historical committed → created (read-only,
`historical`); historical other / replaced-timeline → replaced-timeline;
rejected → rejected (field messages only when the first response carried
them); closed; expired → expired-unused; payload-mismatch; processing;
recovery-required; issued/accepted/execution-failed/contention/missing →
unconfirmed (with a specific note); not-found/no-owner/ticket errors →
recovery-required (identity kept, never a fresh opportunity). A response
with no typed disposition (raw 5xx, proxy page, rejected fetch) is
unconfirmed, never terminal. A terminal answer is applied whatever request
carried it; a non-terminal one only from the operation's latest request, and
an older request's answer never ends a newer request's wait.

**Behavior.** Normal success runs the host's existing success path and the
owning session's next Create is a new intentional creation. Definitive
refusal keeps the draft and shows the first response's fields (a replay
says the messages are no longer available); the corrected draft is a new
operation. Unknown result keeps the operation and the draft and offers
Check result, Retry original submission, Cancel original submission and
Discard draft; Create with an unchanged draft resends the original, with a
changed draft it is refused (never a second operation). A known creation
whose host refresh failed stays created and offers Refresh only (the
creation is never replayed to refresh UI). A missing transport during
uncertainty keeps the uncertainty warning and adds "The latest retry could
not be sent from this browser."

**Changed drafts.** "You have newer unsaved changes. The original submission
needs to be resolved separately." When the original is then confirmed
created: "The original submission was created. Your newer changes are still
here and have not been saved." with View result, Review changes (host hook),
Discard newer changes (completes the original normally) and, where the host
allows, Create another (explicit, new key). Newer changes are never saved
silently to the original result; existing-record update belongs to each
domain package.

**Atomic Close versus local discard.** Discard draft only resets the form;
the operation and its recovery stay. Cancel original submission calls
`POST /creation-operations/close` and waits for the confirmed disposition:
closed → the current draft may be created intentionally under a new key;
committed → the existing result is recovered; recovery-required, processing,
contention or no answer → the original ownership is retained.

**Payload mismatch.** A mismatch can mean the original already succeeded.
The controller retains the original identity, the retained original intent
(when it still has one) and the newer draft, resolves the original's outcome
(Check result, exact Retry original, Cancel original), and requires an
authoritative closure or an intentional separate creation before the newer
draft is created; it never mints a replacement key automatically.

**Recovery by payload availability (ID-F2).** ID-R1 showed that a reloaded
browser could send its *newer* draft under a recovered deliver-capable
ticket while the original request was still travelling: the newer draft
bound first and the original was refused. The rule now depends on what is
actually known:

- *A — original intent still held (same page, host replaced or not).* Retry
  original resends exactly the retained immutable intent under the original
  deliver-capable ticket, whether or not the server has bound a fingerprint
  yet; the current draft stays separate and is never substituted for it.
- *B — intent lost, fingerprint durably bound (`accepted`).* The client may
  send re-entered or reselected values for **verification** ("Verify
  re-entered values"; the panel says the server checks them and refuses
  anything that is not an exact match). They travel under the
  verification-only recovery ticket. An exact fingerprint match completes or
  replays the original (and only then are the values adopted as its
  intent); a mismatch is refused (409 payload-mismatch) without creating or
  overwriting anything, the operation and the draft are kept, the refused
  values are not recorded as the original, and no key is minted.
- *C — intent lost, nothing bound (`issued`, or unknown).* The absence of a
  fingerprint does not prove that the original request is absent, so the
  draft cannot claim the operation: "The original submission may still
  complete. Its submitted values are no longer available in this browser
  session." with Check result and Cancel original only. If the original
  commits first, its result is recovered and unsaved edits are kept (Review
  changes / Discard newer changes / Create another). If Close wins, a late
  original cannot commit and the draft may be created intentionally under a
  fresh key without reloading. An uncertain Close keeps the operation
  unresolved.

Enforcement is on the server, not only in the UI. `recover` (and native
resume) return a `ccr1` recovery ticket: the same deterministic claims as the
original `cco1` ticket under a different MAC label, so neither converts into
the other. `verifyTicket` reports `capability: 'deliver' | 'verify'` and
refuses a verify ticket for `purpose: 'admit'`. Under the admission writer
lock an `issued` row refuses a verify-capability delivery as `unverified`
(409 `CREATION_ORIGINAL_UNVERIFIED`) **without binding**, so no stale status
answer, stale client or crafted request can bind an unbound operation through
recovery, and the genuine original (`cco1`) is unaffected. A bound
fingerprint is immutable (bind only from `issued`, rebinding refused by
trigger, completion re-checks it). Status and Close accept either ticket. The
client tracks `bound` monotonically from authoritative answers and offers
verification only when it is `true`; a recovered operation with no intent
uses the host's `draftDirty()` to keep unsaved edits. Native resume
(`prepareNativeCreationForm` with `resumeOperationId`) resumes only an
`accepted` operation, for verification (`verification: true`); an `issued`
one returns `{ ok: false, unverifiable: true }` and the recovery page shows
it with Check again and Cancel only. Fresh native issuance (no resume) is
unchanged: its first submission binds normally. An issued row is never
presented as proof that the user did not press Create. Complete drafts are
never persisted in browser storage.

**Server-backed recovery (handoff correction).** The listing still returns
no tickets. `POST /creation-operations/recover` `{ operationType, scope,
operationId }` (session + CSRF, closed schema, operation id in the body,
`no-store`) proves ownership from the request's owner key and the row's
`owner_key`, checks the registered type and authorized scope
(`authorizeScope` purpose `recover`), and returns the read-only status
disposition plus — only for a current-generation unexpired unused ticket or
an admitted unresolved operation — `bound` and a `recoveryTicket`. The ticket
is derived deterministically from immutable row identity (installation,
generation, id, type, scope, admission deadline) bound to the owner key, so
no ticket secret is stored; since ID-F2 it is the **verification-only**
`ccr1` form (`service.recoveryTicket`), never the deliver-capable original
(`service.reconstructTicket` remains server-internal). It never issues,
extends or re-dates anything; expired, terminal and earlier-generation
operations get status only; another owner's id is concealed as not-found.
Delivery, status and Close rules are reused unchanged apart from the
verify-capability admission refusal. Recovery covers storage disabled
or cleared, native navigation, reload, restart and the same operator
signing in again (owner = username). With authentication disabled, the owner
is the browser-bound visitor cookie (approved limitation): clearing cookies
or another browser is a different owner.

**Bounded discovery traversal (ID-F2).** One listing response is one bounded
page (`limit` ≤ 50, default 20) of a keyset traversal in rank order —
0 admitted unresolved (`accepted`, current generation), 1 unused deliverable
(`issued`, current generation, unexpired), 2 everything else — then
`issued_at` descending, then `operation_id` ascending as the unique
tie-breaker, so equal timestamps never skip or repeat rows and neither unused
tickets nor history can crowd an admitted operation out. `nextCursor` (`c1.`
+ base64url `[rank, issuedAt, operationId]`, non-secret, validated, null on
the last page) continues after the page's last row; it grants nothing,
because every page is re-read under the request's own owner, type and scope.
Each page is one read snapshot; `counts` gives the scope's current totals
(`accepted`, `unused`). Between pages: an unchanged row is returned exactly
once; a row that changes rank (resolves, expires) may reappear in its new
rank; an operation issued after the traversal began sorts before the cursor
and appears on the next first page. Rows carry `rank` and `closable`. The
queries use the existing owner-scope index; no migration was added and no
second ledger exists.

**Browser persistence and privacy.** `localStorage`
`creatorcrate.creation-operations` = `{ v: 1, ops: [{ id, t, s, k?, d, st }] }`
(operation id, type, scope, session key, dispatch time, `issued|dispatched`),
≤ 25 entries, ≤ 30 days, rewritten from a fresh read each time (tabs keep
each other's entries), removed on a terminal outcome. Never stored: tickets,
payloads, Markdown, descriptions, file bytes, CSRF tokens or credentials.
Unavailable storage, quota errors, invalid JSON and corrupted or stale
entries degrade to "nothing stored". Metadata grants nothing: every
candidate is resolved through `recover`, and an operation the server does
not attribute to the current owner is never shown (after sign-out or owner
change). Drafts stay in memory; full draft restoration after a hard reload
is not claimed.

**Discovery** (`session.discover()`, opt-in `data-creation-discover`):
the listing's first page plus this browser's stored entries for the session
(each resolved with `recover`). ID-F2: exactly one unambiguous unresolved
operation is adopted (intent unavailable) — the session's own stored one, or
the single one known, a lone listed admitted one being recovered for that;
ambiguity is judged on stored entries and admitted operations (scope
`counts` reveal those beyond the page). Otherwise nothing is attached and
each operation is offered as a distinct candidate ("Review" per row,
`select(operationId)`), with Show more paging the listing by cursor and All
submissions linking the native page. Unused tickets seen only in the listing
are offered, never adopted. Settled outcomes are reported only for this
browser's own stored entries. Browser metadata limits never hide a server
operation: the listing and native page reach all of them.

**App-dialogs integration (opt-in).** A form opts in with
`data-creation-operation` and `data-creation-scope` (optional
`data-creation-session`, `data-creation-discover`,
`data-creation-allow-another`); every other dialog keeps its exact
submission path. The binder keeps pending-submit protection, the freeze,
submit-control ownership, `prepareRequestData` (applied when the intent is
captured), native refusal (the no-fetch path is unchanged), dirty
confirmation (`beforeClose`) and the success/failure hooks; it adds
`onCreationRefresh`, `onCreationReview`, `onCreationDiscard` and
`creationAllowsAnother`. While a request is being prepared or sent the
dialog cannot close; afterwards an unresolved dialog closes keeping its
draft (`retainsDraft`) and reopens with its recovery panel. While closed, a
session that needs the user is announced beside the page feedback with
Review submission. A creation dialog whose DOM was replaced binds on its
next activation and re-attaches to its session.

**Native recovery contract.** `GET /creation-operations/recovery?operationType&scope[&cursor]`
renders one bounded page (20) of the owner's operations in traversal order
(read-only: it never admits, binds, executes or closes), with the scope's
attention counts: Needs attention (submitted — not confirmed, with "Re-enter
and verify" when the adapter has a native form; not received yet, with the
"may still complete" note and Cancel only), Recent outcomes (created with
View result when authorized, refused, cancelled, expired, before a database
restore, deleted result) and a recovery-required note for unclosable admitted
operations. First page / Next page links (keyboard-reachable, no JavaScript)
carry only the cursor; an invalid cursor is 400.
`POST /creation-operations/recovery/close` (CSRF form, operation id and the
page's cursor only) runs the ordinary atomic Close and redirects 303 back to
the same page with the disposition name; the page re-reads the ledger.
Tickets never appear in the page or any URL. Optional adapter presentation
hooks: `label`, `describeScope` (of a `ledger: 'native'` type without a database,
and possibly a promise), `nativeFormLocation({ scope, operationId })`.
`prepareNativeCreationForm(...)` is the hook for future native create forms:
it issues a deliver-capable ticket while the page renders (before anything
can be dispatched) for the hidden `_creationOperation` field, or, with
`resumeOperationId`, resumes only an admitted original for verification
(ID-F2; unbound ones return `unverifiable`, terminal ones their
disposition). WP04A-F1 adds `exclusive: true` (`orchestrator.issueExclusive`):
issuance only while no earlier operation of the same owner, type and scope is
admitted-unresolved or issued-and-deliverable, checked and issued in one
writer transaction (`{ ok: false, unresolved: true }` otherwise). WP04A-F3
makes this a per-type adapter policy: `issuance: 'exclusive'` (default
`'open'`) routes every `orchestrator.issue` of that type — the shared
`POST /creation-operations` as well as native preparation — through
`issueExclusive`, whose refusal `POST /creation-operations` answers as the
typed **409 `CREATION_UNRESOLVED`** `{ disposition: 'unresolved',
operationType, scope, counts }` (no ticket, no other owner's data).
`notes.page.create` declares it; Project Note and the fixture types keep open
issuance. The Notes CodeMirror native
submission refusal is unchanged: an operation identity does not make native
Markdown line-ending conversion acceptable.

**HTTP correction.** Delivery of an earlier-timeline ticket (`historical`,
`replaced-timeline`) is now **410** `CREATION_TIMELINE_REPLACED` (approved
contract), distinct from expiry (`CREATION_OPERATION_EXPIRED`) by code; status
and recover still answer 200. Closed 409, payload mismatch 409, expired 410,
deleted result = committed with `result.state: 'deleted'` (never a fresh
creation), unauthorized 404. The client keys on the typed disposition, never
on the bare status.

**Future domain integration requirements (ID-04+).** Register an adapter
(stable result discriminator, `resolveResult` authorization, optional
presentation hooks); key the domain route with `runCreationDelivery`; opt
the dialog in (or use a session directly for JSON/specialized owners);
supply `onCreationRefresh` and, where meaningful, `onCreationReview` and
Create another; native forms call `prepareNativeCreationForm` (render resume forms with
wording that the server verifies re-entered values); multipart
forms keep their upload-lifetime ordering and pass File entries in the
intent; filesystem/processing domains use `execution: 'external'` with
`closeEligibility`. Not implemented here: any production adapter or route,
existing-record update from a changed draft, managed upload, Project
reservations, durable jobs, archive/import/backup idempotency.

### Notes creation integration (ID-04)

ID-04 connects production Notes Page creation to the shared foundation
(ID-01–ID-03). It supersedes, **for Notes only**, the earlier statements that
production registers no adapter. **Only the server is keyed:** both Notes
creation route families accept an *optional* key, no production template or
dialog sends one yet, and every existing unkeyed caller behaves exactly as
before. A Notes dialog is protected against duplicate creation only once its
client is migrated (ID-05; the standalone editor in WP04A-4). *ID-05 has since
migrated the Book/Chapter New Page and Project Create Note dialogs; see
"Notes creation dialogs (ID-05)". Both route families have since become
`required` (WP04A-3, WP04A-4); the current boundary is "Creation enforcement
inventory (ID-12.2)".*

*Since MR-2-WP6B (accepted, uncommitted):* both types are `completion` and
`ledger: 'native'`. Core admits and completes them, resolves their results and
answers their owner's status, listing and Close; an operation an earlier release
accepted is completed by Core too. The Node adapters canonicalize the submission,
word the refusals and read a receipt's connections. The scoped execution, the
service methods and the repository functions described below are gone, and Core
creates no Page without a key, which no route accepts. Types, scopes, intents,
refusals, receipts and answers are unchanged.

**Pieces.** `src/services/note-creation-operations.js` (the two production
adapters, canonicalization, scoped execution, result resolution);
`src/services/note-creation-input.js` (the pure Notes creation parsers, moved
unchanged out of `routes/notes.js` so the unkeyed route and the adapters read
a submission by the same rules); `noteService.createNote(input, {
creationOperationId })`, `noteService.createProjectNote(projectId, input, {
creationOperationId })` and `noteService.recordNoteCreatedActivity(page)`;
migration `050_add_note_creation_operations.sql` and the note repository's
`recordCreationOperation`, `isCreationOperationRecorded` and read-only
`createNoteCreationResultReader`; two optional presentation hooks of
`runCreationDelivery` (`presentation`, `afterDelivery`). `createApp` registers
`createNoteCreationAdapters()` ahead of any test adapters and passes the
graph's orchestrator to `createNotesRouter`.

**Operation types and scopes.**

| Type | Route | Scope (canonical) | Issuance requires |
|---|---|---|---|
| `notes.page.create` | `POST /notes` (Book New Page, Chapter New Page, standalone `/notes/new`) | the submitted parent: `book:<id>` (Book-root Page) or `chapter:<id>` | the Book / Chapter exists |
| `notes.project-note.create` | `POST /notes/projects/:projectId` (Project Detail Create Note) | `project:<id>` from the route path, never from the body | the Project exists (archived Projects stay eligible, as everywhere in Notes) |

A ticket names one type and one scope, so it can never create under another
parent or Project, and a ticket of one route family can never run on the other
(400 `CREATION_KEY_MISMATCH`, nothing admitted). For `POST /notes` the route
derives the scope from the submitted `bookId`/`chapterId` with the existing
parser; a keyed request without exactly one valid parent is refused as
`input-invalid` before anything is admitted. For Project Create Note the
Book/Chapter location (`targetContainer`, with any echoed `bookId`/
`chapterId`/`targetBookId`/`targetChapterId` that must agree, exactly as
before) is part of the intent. Status, recovery, listing and Close authorize
the scope syntactically only (the ledger's owner check still applies), so an
owner's history stays readable after its parent was archived, emptied or
deleted; issuance and execution check the current domain.

**Canonical intent and exact source.** Fingerprints use the ID-01 typed
encoding (never `JSON.stringify`). `notes.page.create`: placement kind,
parent id, title, content, `projectIds` set, `assetIds` set.
`notes.project-note.create`: host Project, placement kind, `bookId`
(echoed or null), `chapterId` (or null), title, content, `assetIds` set.
- *Exact strings.* Title and Markdown are fingerprinted exactly as submitted
  and stored exactly as the domain stores them: leading/trailing blank lines,
  LF, CRLF and lone CR as received, tabs, trailing spaces, fence indentation,
  Unicode (no normalization form applied) and HTML-like text. Any byte
  difference is a different submission (409 payload mismatch).
- *Documented equivalences* (the domain treats them identically):
  omitted `content` = `''` (creation creates an empty Page; this is not the
  update path, where omission means "unchanged"); Project/Asset IDs are
  unordered, de-duplicated sets (the junction tables keep no order), and empty
  asset placeholders are dropped as before; for Project Create Note an omitted
  host = a repeated host, and an echoed Book that agrees with the location is
  recorded as such (it can change the outcome: `BOOK_CHAPTER_MISMATCH`).
- *Not an equivalence:* the title identity is the submitted string; the
  domain's trim applies to what it stores, so `" A "` and `"A"` are two
  submissions.
- *Refused before admission* (`input-invalid`, ticket stays unused): repeated
  scalar fields, non-text title/content/location values, a missing title,
  ill-formed UTF-16 (a lone surrogate would silently become U+FFFD in SQLite),
  non-canonical IDs and contradictory placement or host claims.
- *Excluded:* `_csrf`, `_creationOperation`, the `Idempotency-Key` header and
  any field the domain ignores.

**Transaction-scoped execution.** `create` constructs the existing note,
project, asset, chapter, book and book-contents repositories and a Note
service over the write handle of that call (about 4–5 ms per keyed creation;
measured) — never the app-graph `noteService`, whose repositories capture the
unrestricted connection. That service has no logger, no revision settings and
no deletion-snapshot repository. Every write — the Note row (append
`sort_order`), the Book-root `book_contents` entry or Chapter order, the
Project/Asset connections and the `note_creation_operations` identity row —
runs in nested SAVEPOINTs inside the orchestrator's completion transaction and
commits atomically with the committed receipt. Creation writes no revision and
no Related Notes rank (a new Note follows the Project's ranked Notes in
hierarchy order, as before). Domain eligibility is re-checked there:
`NoteValidationError` → `NOTE_INVALID` (with the first response's field
messages) or `BOOK_CHAPTER_MISMATCH`; `BOOK_NOT_FOUND`; `CHAPTER_NOT_FOUND`;
`PROJECT_NOT_FOUND` (declared refusal codes; the savepoint undoes every
partial write before the rejected receipt). Any other failure rolls the whole
transaction back and leaves the operation `accepted` with its fingerprint for
an exact retry.

*Project Create Note service boundary.* The route-owned transaction of WP6.2
moved into `noteService.createProjectNote`: one immediate transaction checks
that the host Project exists, that a submitted `projectIds` only repeats the
host, that every selected Asset belongs to the host, and then calls the
service's public `createNote` once. The unkeyed route keeps its parsing,
lookups, responses and refusals; the keyed adapter calls the same method over
its scoped handle.

**Stable result identity (R3).** `result_refs = [{ kind: 'note', id, key:
operationId }]`. Migration 050 adds `note_creation_operations (note_id PK →
notes ON DELETE CASCADE, operation_id UNIQUE)`, immutable by trigger, written
only by keyed creation. A receipt resolves to its Page only while that row
pairs the Page id with the receipt's own operation id; numeric id alone,
title, Markdown and timestamps are never trusted. So a Page that later takes a
reused id (a rebuild migration's reset `sqlite_sequence`, or another
timeline) is reported as the original result `deleted`, never returned.
Deleting the Page (or its Book/Chapter) cascades the row away; Page deletion
Undo captures it in the deletion graph (`creationOperationId`, omitted when
absent so every other graph is unchanged) and re-inserts it with the Page's
original id, so a legitimately restored Page resolves again; ordinary editing
never touches it. A snapshot taken before ID-04 restores unchanged. Future
rebuild migrations of `notes` must keep this table and its rows.

**Authorization and replay.** The owner, ticket, type and scope rules of
ID-02/F2/F3 are unchanged. Notes have no per-resource visibility beyond the
authenticated operator (or disabled-mode visitor) that owns the receipt, so a
committed result is available to its owner while it exists, including after
its Project or Book was archived or its Project deleted; another owner's
operation is concealed (404). Replay never re-runs creation eligibility and
never writes: no extra `book_contents` row, no reordering, no connection, no
revision, no placement re-evaluation (the append position is computed once,
inside the committing execution).

**Activity.** The unkeyed paths log `note.created` as before (the Project
path still from inside its transaction, via the one `createNote` call). The
keyed execution logs nothing; `runCreationDelivery`'s `afterDelivery` hook
records the same `note.created` activity through
`noteService.recordNoteCreatedActivity` only for a delivery that itself
committed (`committed` with `replayed: false`, result available). Replays,
status, recovery, listing and Close never log creation. This is best-effort
diagnostic/activity logging after COMMIT; no activity outbox exists.

**HTTP contract.** The shared delivery contract applies to keyed requests
(201 first commit / 200 + `Idempotency-Replayed` replay / 409 mismatch,
closed, unverified / 410 expired or earlier timeline / 422 refusal / 500
not committed / 503 busy), with JSON body `status: 'ok' | 'error'` and
`creation`. `presentation` adds the fields the Notes dialogs already read:
`message` (`Page “…” created.` / `… was already created.`; `Note …` for
Project Create Note), `page` (`id`, `title`, `bookId`, `chapterId`, `url`,
plus `projectIds`/`assetIds` for Project Create Note), `project`, `values`,
and `errors` with the first response's field messages on 422/400. Native
keyed delivery (`_creationOperation`) redirects 303 to `/notes/:id` (the
parent's page when the result was deleted). Unkeyed requests keep `status:
'success'`, 201/302 and every existing refusal shape. Keys are never minted
for unkeyed requests. *Both types are now `required` (WP04A-3 for
`notes.project-note.create`, WP04A-4 for `notes.page.create`), so these
unkeyed answers remain only in a router built without an orchestrator.*

**Native and CodeMirror boundaries.** The server accepts the existing native
input contract (URL-encoded, `content` as received). Nothing about native
textarea line-ending conversion changed: an operation identity does not make
it acceptable, and the CodeMirror dialogs' native-submission refusal stays.
No production template carries `_creationOperation` and no adapter declares
`nativeFormLocation` yet.

**ID-05 handoff (dialogs).** Opt the New Page (Book, Chapter) and Project
Create Note dialogs into the ID-03 controller with `data-creation-operation`
= the type above and `data-creation-scope` = `book:<id>` / `chapter:<id>` /
`project:<id>` (the scope must be the parent the dialog submits to); the
intent is the dialog's exact submitted entries, so serialize the CodeMirror
source exactly (as the WP04A-2 dialogs already do) and keep it immutable for
retries. On success read `page` from the body as today and keep the blank
baseline; supply `onCreationRefresh` (refresh the host's contents/Related
Notes), `onCreationReview`, and Create another where the dialog allows it.
Treat `creation.result.state === 'deleted'` as "created, since deleted".
Rejected first responses carry `errors` (and `creation.fields`); replays carry
only the code and message. The WP04A-2 duplicate-Chapter-Page
characterization stays a characterization until then. Mandatory keys
(`keyEnforcement: 'required'`) are a later cutover per route family, after
every caller of that family sends one.

**WP04A-4 handoff (standalone editor).** `/notes/new` posts to `POST /notes`
(`notes.page.create`, scope of its fixed parent). Its exact-source transport
decision is WP04A-4's: either an enhanced submission with the immutable
source and `Idempotency-Key`, or a native form issued through
`prepareNativeCreationForm` with the hidden `_creationOperation` (and, for
resume, verification wording and a `nativeFormLocation` hook); native
submission must still not be used where the browser would rewrite line
endings. *Resolved in WP04A-4: both, kept distinct (enhanced exact source
with script; a native ticket without — since WP04A-F1 issued by a deliberate,
exclusive native preparation, not by every render), see "Standalone Notes
forms on CodeMirror (WP04A-4)".*

### Notes creation dialogs (ID-05)

ID-05 puts the three in-place Notes creation dialogs on the shared creation
controller (ID-03) against the ID-04 adapters. It resolves the WP04A-2
lost-response duplicate (a second Create after a lost answer made a second
Page). **Standalone `/notes/new` (and its validation render) is unchanged and
unprotected** until WP04A-4.

| Dialog | Host | Operation | Scope (from the server model) | Editor |
|---|---|---|---|---|
| New Page | Book Detail | `notes.page.create` | `book:<id>` | CodeMirror |
| New Page | Chapter Detail | `notes.page.create` | `chapter:<id>` | CodeMirror |
| Create Note | Project Detail (mounted on demand) | `notes.project-note.create` | `project:<id>` (`lockedProject`); the chosen Book/Chapter location is part of the intent | CodeMirror (WP04A-3) |

**Ownership.** `notes/form.njk` opts the async create forms in
(`data-creation-operation`, `data-creation-scope`, session `notes:<scope>`,
`data-creation-discover`, `data-creation-allow-another`,
`data-creation-scope-unavailable-message`). `app-dialogs.js` binds the
session; `chapter-dialogs.js` (`bindCreation`) supplies the Notes host
hooks. The controller owns the ticket, the frozen intent, exact retries,
Check result, atomic Close and the recovery panel; the earlier
unconfirmed-creation machinery of these two dialogs (`showUnconfirmed`, the
Create Note unresolved lock and retention, the speculative host read) is not
used for them, so there is one unresolved-result owner and one retry path.
Project Detail's host (`project-related-note-editor.js`) treats a Create
Note the controller still holds (`busy`/`retainsDraft`) as held: it is
reopened with its draft, never replaced, and Edit is refused meanwhile.

**Exact source capture.** `prepareRequestData` → `prepareCreationEntries`
writes the editor's Markdown into the captured entries (CodeMirror through
`prepareSubmission` with `createsContent`, so an empty body is sent as `''`;
since WP04A-3 all three dialogs are CodeMirror, and the `getMarkdown()`
branch remains only for a form without that declaration), never a stale
textarea, synchronously before ticket issuance. Ticket issuance is not a submission: nothing of the
update path's exact-write/unresolved-write bookkeeping is touched. Every
retry resends the retained intent; editing the dialog afterwards never
changes it.

**Results.** Success (delivery, replay, or a result recovered by status,
Close or recovery) is presented by `createdPageOf(payload)`, which reads the
delivery's `page` or, failing that, the shared `creation.result` — no second
POST is ever made for presentation. Feedback, View Page/View Note and the
host refresh are the existing ones. `onCreationRefresh` is Book/Chapter's
read-only `refreshHost` (reported to the controller; a later successful
page-level Retry refresh acknowledges the creation) and, for Project Detail,
the `NOTE_CREATE_COMMITTED_EVENT` whose listener owns the Related Notes read
and its retry. A creation is never repeated to refresh.

**Refusals.** Durable refusals (422 `NOTE_INVALID` …) show the first
response's field messages and focus the first invalid field; the corrected
draft is a new operation. A refusal before admission (`input-invalid`, e.g.
Create Note without a location) is shown as a refusal and the unused issued
operation is fenced with an atomic Close (controller fix, below); only a
confirmed Close lets a corrected draft start a new operation. An issuance
refused because the parent is gone (`CREATION_SCOPE_NOT_FOUND`) keeps the
dialog's own "This Chapter/Book/Project is no longer available." wording.

**Changed drafts and Review changes.** When an original confirmed created
sits beside newer edits, Review changes reads the created Page as it is now
(`GET /notes/:id`, its closed Edit Page dialog with the authoritative
baseline) and mounts that dialog in place — Book/Chapter in a
`[data-note-creation-review]` host just ahead of New Page (its form renamed
`note-review-form`, its navigator excluded from host refreshes, unmounted
once closed and settled), Project Detail through its one-at-a-time host. The
newer changes are applied over the baseline three-way: only fields changed
since the original submission (title, exact Markdown, Connections
added/removed; the original intent, or the dialog's rendered defaults after
a reload), so independent later edits stay. Nothing is saved until the
user's explicit Save through the ordinary update path (revisions and source
preservation unchanged); closing asks Discard as for any draft. A changed
Note location is not an edit: Move Page's destination is preselected and
explained, never submitted.

**Review changes is a failure-safe ownership handoff (ID-Notes-F1, N-F1).**
The creation session keeps the newer draft (`retainsDraft`: created beside
newer unsaved edits) until the receiving Edit Page dialog has demonstrably
acquired it; only then is the original completed (`discardDraft`: the
source's copy is reset, the existing success presentation and host refresh
run) and what the host set aside released. `reviewCreatedPage` →
`runReviewHandoff` in `chapter-dialogs.js`:

1. *Prepare.* The newer title, exact Markdown, Connections and placement
   are captured from the source form, which keeps holding them; the
   original committed operation stays the session's.
2. *Prepare the receiver.* The created Page is read (`GET /notes/:id`; an
   answer that fails, is not OK, is not HTML, or lacks the closed Edit Page
   dialog of exactly that Page with its complete saved baseline is a
   failure), the receiving host is resolved again (an obsolete one —
   detached, or no longer showing this Create Note — is refused), the
   source steps aside (a temporary close: the session retains the draft, so
   the binder neither resets it nor runs `onClose`), and the Edit Page
   dialog is mounted, opened and given the changes over its own baseline.
   On Project Detail, whose host shows one Notes form at a time (shared
   `#note-form` ids), `beginReview` *detaches* the Create Note whole — form,
   editor (CodeMirror since WP04A-3: the same view, history and selection
   are put back on a failed handoff) and draft intact off the page — instead
   of releasing it,
   and answers `{ dialog, restore, release }` (or `null`, with nothing
   changed, when refused or when the dialog cannot open).
3. *Confirm acquisition* (`reviewDraftAcquired`). Not a successful read, a
   mount, or a settled editor promise: the receiving dialog is connected,
   open and bound (its unsaved-changes guard and Save in place, not
   submitting or locked); its Notes editor controller — the established
   owner of the body whether or not the CodeMirror engine has attached (the
   engine starts from it; a textarea left by an engine that never loads
   saves the same way) — holds exactly the newer Markdown; the title field
   holds the newer title; the Connections controller holds the merged
   Project/Asset sets; the Move destination holds the newer placement where
   the Page offers it; and the review notice is shown.

Any failure (a refused mount, a failed or unreadable read, missing markup,
an obsolete host, an editor that cannot own the body, a dialog that cannot
open) gives the receiving dialog up — its guard set aside, since it never
owned the user's work, then closed through the binder and removed — puts the
Create Note back (Project Detail) and reopens the source with its whole
draft, its created original and Review changes, saying the Page could not be
opened for review. Nothing is sent: no creation, no update. A repeated
activation joins the handoff under way (one read, one dialog), and a delayed
answer for a session that moved on does nothing. Drafts stay in memory only.
When the Create Note is the one set aside, Project Detail's Related Notes are
told of the completed creation from the host itself
(`NOTE_CREATE_COMMITTED_EVENT` with `detail.dialogId`,
`project-detail-refresh.js`).

**Native boundaries.** Book/Chapter keep refusing native submission (before,
during and after editor load, and after load failure). Any creation dialog
refuses native submission while the controller holds an operation, with a
message that separates "nothing was sent this time" from "the earlier
submission may still have completed".

**Recovery discovery is a state (ID-Notes-F1, N-F2).** The absence of
operations in this browser's metadata proves nothing about the server, and a
failed listing is not an empty one. Each session's discovery
(`session.discoveryState()`, `CREATION_DISCOVERY_STATES`) is
`not-performed`; `pending`; `unavailable` (a listing or recover read not
sent, failed, not OK, malformed or unrecognized: nothing from that attempt is
adopted, offered or forgotten, and it can be run again — the panel's *Check
for earlier submissions*, `retryDiscovery`); `unresolved` (completed, and an
unresolved operation is known: adopted, offered as a candidate, or counted
beyond the listing page read — a first page without an adopted operation is
not proof of none, and an issued server-only operation may still have its
original in flight); or `complete` (completed, none known). Only the
server's own not-found drops a stored entry; a candidate whose recover read
fails stays offered, and a listing page that cannot be read keeps its
cursor. A form with `data-creation-discover` declares
`host.requiresDiscovery`:

- *Enhanced path.* No new operation (Create, Create another) starts before
  discovery has completed. A Create pressed while discovery is pending (or
  never ran, which starts it) waits for it — nothing is sent meanwhile — and
  is then decided again from what it found, with the intent captured at the
  press; one pressed while it is unavailable is refused, the draft kept, with
  the retry offered. Work on the current operation (retry, Check, Close,
  verification) is never gated.
- *Offered operations fence new creation (ID-Notes-F2).* A discovery that
  completed successfully is not clearance to start another operation: an
  issued server-side row does not show that its form was never submitted.
  While discovery offers any earlier unresolved operation — issued or
  accepted, found in this browser's metadata or only on the server (metadata
  cleared, storage unavailable), selected or not, listed on the page read or
  only counted or behind its cursor — ordinary Create and Create another are
  refused in the shared decision (`decide` / `discoveryGate`, reason
  `unresolved-candidates`; an unused ticket of the session's own is not sent
  either). No ticket is issued and no domain POST is sent, the editable draft
  is kept, and the compact recovery panel adds "Resolve the earlier
  submission before creating another." beside the candidates. Resolving them
  stays available: candidate selection (listed beside a settled current
  operation too), Show more (which re-reads the first page when operations
  are counted but not reachable by a cursor), Check result, exact retry,
  verification of re-entered values, Cancel original submission, Review
  changes and Discard. A committed original is recovered with the newer
  draft kept unsaved; a confirmed Close fences its late delivery; an
  uncertain Close keeps it unresolved; resolving one of several leaves the
  others fencing. Only when nothing is offered does the fence lift, and even
  then nothing is sent until the user presses Create again. Forms that do not
  declare `requiresDiscovery` keep the ID-F2 behaviour.
- *Native fallback.* `session.nativeFallbackAllowed()` is true only when
  nothing of the session is being sent, unresolved or retained, no
  non-terminal operation is current, and discovery is `complete`. Otherwise
  the unkeyed native submission is refused (`app-dialogs.js`
  `appDialogCreationNativeRefusal`, worded by the Notes host either as
  "earlier submissions here could not be checked" or as an unresolved
  earlier submission): the draft stays, nothing is sent, no operation is
  minted, nothing navigates. A missing `fetch` at bind time leaves discovery
  `not-performed`, so it is no shortcut. After an original is authoritatively
  closed or committed, and no other unresolved one is known, an intentional
  new creation is allowed.

The page hint is not raised for these no-operation states (`view.hint ===
false`); the dialog says them.

Project Create Note no longer has an unkeyed native fallback (WP04A-3): as a
CodeMirror form it refuses native submission even with nothing outstanding
and discovery complete, with the general "nothing was sent" message (an
unresolved or unchecked earlier submission keeps its own, more specific
warning). **Remaining legacy limits:** standalone `/notes/new` is still an
unkeyed caller; a native submission from a page whose scripts never ran (no
enhanced controller at all) is outside this protection; and the enhanced
client fence protects only opted-in keyed dialogs — legacy unkeyed callers
(and any request made outside these dialogs) are not fenced by it.

**Route-family enforcement.** `POST /notes` stays `keyEnforcement:
'optional'`: standalone New Page (WP04A-4) is unkeyed. `POST
/notes/projects/:projectId` is `required` since WP04A-3 (see below). No
unkeyed request is ever given a key. *WP04A-4 keyed the standalone form and
made `POST /notes` required too.*

### Project Create Note on CodeMirror (WP04A-3)

Project Detail's Related Notes Create Note is the third in-place creation
dialog on the accepted CodeMirror Notes editor, after Book and Chapter New
Page. Nothing new was built for it: `notes/form.njk` now declares
`data-notes-editor-engine="codemirror"` and `data-notes-editor-new-content`
for every async (in-place) Notes form, and `project-related-note-editor.js`
asks `enhanceNotesEditor` for `codemirror` for both dialogs it mounts. The
shared writing fields, toolbar, help, keyboard commands, source capture
(`prepareCreationEntries` → `prepareSubmission`, body always sent, `''`
included), creation controller, recovery and Review changes handoff are
those of the other dialogs. The dialog does not request the Toast UI chunk;
Toast UI stays for the standalone `/notes/new` and `/notes/:id/edit` forms
(WP04A-4).

- *Native refusal.* `refusesNativeSubmission` is set when the form is
  enhanced, so the refusal holds before the engine loads, while it loads,
  after a failed load (textarea fallback, still sent exactly through
  `fetch`) and after it initializes. The binder's warning priority is
  unchanged: an unresolved or unchecked earlier submission is named first.
- *Review changes.* The handoff is unchanged. With CodeMirror on both sides,
  a failed acquisition puts back the same detached view (draft, history,
  selection, placement, Connections), and a successful one releases it once,
  after the host's existing release delay; a load resolving for a removed
  form is refused by `initializationCurrent`.
- *Route family.* The only producer of a form posting to
  `POST /notes/projects/:projectId` is the closed dialog fragment
  `GET /notes/projects/:projectId/new`, which Project Detail mounts by script
  from a `type="button"` control; a no-JavaScript page has no Create Note.
  Every submission therefore goes through the keyed controller, and
  `notes.project-note.create` declares `keyEnforcement: 'required'`. An
  unkeyed request (JSON or native) is answered 428 `CREATION_KEY_REQUIRED`
  (native: the error page) before any domain work, with nothing created or
  admitted; an unparseable Project id stays a plain 404. The route's
  `legacy` handler is reached only then or in a router built without an
  orchestrator. The WP6.2 HTTP contract is now asserted on the keyed path,
  whose shared transport answers malformed input 400
  `CREATION_INPUT_INVALID` and domain refusals 422 `CREATION_REJECTED` with
  the same field messages. `POST /notes` stays optional.
- *Remaining standalone work (WP04A-4).* `/notes/new` (and its validation
  render) and `/notes/:id/edit` keep Toast UI and the unkeyed `POST /notes`
  path; Toast UI cannot be removed until they move. *Done in WP04A-4; see
  "Standalone Notes forms on CodeMirror (WP04A-4)".*

**Shared fixes found by this integration** (narrow): `classifyCreationDisposition`
maps `input-invalid` and the session fences it with Close; a form holding
only its untouched defaults (`draftDirty() === false`, after Discard draft or
a replaced host) has no newer changes, so a recovered original completes
normally instead of offering a Review of an empty draft; app-dialogs
re-captures that baseline after the host's own reset, focuses the first
invalid field after a refusal once the form unfreezes, and passes the typed
issuance refusal code to the host; `note-dialog-dirty.js` closes a
controller-held creation without the Discard question;
`note-connections.js` gains a read-only `describeAssets`. ID-Notes-F1 adds,
in the shared controller, the discovery states and their gate on new
operations (`discoveryState`, `retryDiscovery`, `nativeFallbackAllowed`, the
`discover` panel action, unreadable reads as unavailable) — opt-in through
`host.requiresDiscovery`, so a creation form without `data-creation-discover`
behaves as before — and, in `app-dialogs.js`, the native-fallback refusal for
any controller-bound form and the no-hint view flag. ID-Notes-F2 adds the
offered-operation fence on new creation (same opt-in), the candidate list
beside a settled current operation, and the first-page re-read in Show more.

### Standalone Notes forms on CodeMirror (WP04A-4)

The last two Notes forms on Toast UI are migrated. `GET /notes/new?bookId=` /
`?chapterId=` and `GET /notes/:id/edit` are not separate pages: each renders
its host page (Book Detail, Chapter Detail or Page Detail) with the New Page or
Edit Page dialog **open** (`noteDialogOpen`), and so do their native
re-renders. Until WP04A-4 an open dialog was rendered native and unkeyed
(`data-dialog-async="false"`, Toast UI). Now `notes/form.njk` renders every
Notes form async (`noteFormAsync = true`), so the open form is the same
form as the hosted one — CodeMirror (`data-notes-editor-engine`), new content
for New Page, the shared creation controller with discovery for New Page
(`data-creation-*`, scope = its fixed hidden parent, session `notes:<scope>`)
— plus `data-notes-standalone`. Nothing else in the editor, binder or
controller was duplicated. Neither standalone form requests the Toast UI
chunk. Toast UI's dependency and code stay (removal is WP04B: no maintained
form declares it any more).

**With script (the supported exact-source transport).** A standalone form is
saved in place exactly as its hosted dialog: an enhanced request built from
the editor's own Markdown (New Page: `prepareCreationEntries`, body always
sent, `''` included; Edit Page: the WP02 source lifecycle — unchanged body
omitted, changed body exact, exact-write and unresolved-write ownership,
reconciliation). No second serialization format was added. After an ordinary
success it goes where its native submission goes: New Page navigates to the
created Page (`chapter-dialogs.js` `standaloneDestination`, taken in
`creationRefresh` instead of reading the host again); Edit Page closes and
replaces the address with the Page's own (`history.replaceState`, no reload).
A created original beside newer edits stays on the page with the existing
View result / Review changes / Discard newer changes / Create another, and a
creation completed by Review changes (`ctrl.reviewing`) never navigates: the
Edit Page dialog on that page holds the newer draft (only its explicit,
acknowledged Save goes to the Page: WP04A-F2, below). A direct Edit Move goes
to its destination (WP04A-F2, below). Every recovery path is
the ID-03/ID-05 one. With script but no `fetch`, the form refuses native
submission like every CodeMirror form (WP02-F3); with a failed or delayed
editor chunk the textarea is the source and is still sent through the
enhanced request.

**Without script (native).** The standalone New Page is the one Notes creation
form that can be submitted natively. WP04A-F1 corrected how it obtains its
operation identity (A4-F1, A4-F2):

- *An ordinary visit issues nothing.* `GET /notes/new` renders the form with no
  ticket (`nativeCreation.mode = 'unprepared'`, `Cache-Control: no-store`).
  Its Create carries `formaction="/notes/new/prepare"`
  (`data-native-creation-prepare`) and a `<noscript>` note says that, without
  script, Create first prepares the form. Refreshing, Back, or opening the
  form in several tabs leaves nothing in the ledger, and a script-enhanced
  visit never creates an operation it would then have to retire.
- *Deliberate native preparation.* `POST /notes/new/prepare` (CSRF-protected;
  never creates, never delivers) shows the submitted draft again, exactly as
  received (title, Markdown, placement, Project and Asset Connections; no new
  normalization), with the form's own fresh deliver-capable `cco1` ticket
  (`mode="fresh"`, notice "This form is ready…"); the next Create sends it to
  `POST /notes`. A missing or invalid parent is 404 and writes nothing. In
  auth-disabled mode the owner is the visitor cookie; a cookie minted on the
  first GET is that visitor's (`readDisabledModeVisitorSecret`, `csrf.js`).
- *Authoritative issuance clearance.* Preparation — and the fresh key of a
  `rejected`/`closed`/`expired` re-render — goes through
  Core's exclusive issuance (`prepareNativeCreationForm({ exclusive: true })`,
  the native job `creation_prepare`).
  For the same owner, `notes.page.create` and parent scope it issues only
  when no operation is **admitted and unresolved** (`accepted` in the current
  timeline, also beyond its unused-ticket deadline) and none is **issued and
  still deliverable** (`issued`, current timeline, before its admission
  deadline). An issued row is no proof that its form was never sent: its
  original request may be travelling, so it fences like an admitted one. An
  unused ticket stops fencing only at its admission deadline, when admission
  itself refuses it (`bindPayload` → expired). Closed, committed, rejected,
  expired and replaced-timeline operations do not fence.
- *Atomic check-and-issue.* Core counts the owner's operations in the scope
  and inserts the new one in one immediate transaction, so two competing preparations cannot
  both read the same empty state: the second sees the first's row and is
  withheld. A busy writer lock is `contention`, any other failure
  `outcome-unknown`; a failed or incomplete look never clears issuance.
  WP04A-F3 (A4-F1): this is no longer opt-in per caller. The
  `notes.page.create` adapter declares `issuance: 'exclusive'`, so every
  ordinary New Page issuance — the enhanced controller's
  `POST /creation-operations` (Book/Chapter New Page dialogs, the standalone
  form with script) and native preparation alike — is this one transaction.
  A client's discovery listing, however recent, is never issuance clearance:
  an enhanced Create whose cached listing was empty, or whose issuance
  request was already travelling when K1 was prepared, is refused with the
  typed `409 CREATION_UNRESOLVED` while K1 can still create. Existing-ticket
  retry, status, Close and verification-only recovery are not issuance and
  are not fenced. Project Note and other types keep open issuance.
- *Native continuation when fenced.* Withheld issuance renders the draft with
  no ticket, the unprepared Create, and a notice linking the Submissions page
  (`/creation-operations/recovery?operationType=notes.page.create&scope=…`):
  Check result, Cancel this submission (atomic Close), or resume an admitted
  one for verification. After that, Create prepares again. There is no bypass
  action, nothing is cancelled automatically, and an open form never locks
  creation beyond its own admission deadline.
- *Resume.* `notes.page.create` now has `nativeFormLocation`
  (`/notes/new?<book|chapter>Id=…&resumeOperation=<operation id>`; never a
  ticket). For an admitted operation the form carries the verification-only
  `ccr1` ticket (`mode="verify"`, "Verify and create"); re-entered values that
  match the bound fingerprint complete or replay the original, anything else
  is refused 409 with nothing bound or created. An unused (unbound) operation
  cannot be resumed: the form says the original may still complete and offers
  no key; Check/Cancel are on the Submissions page.
- *Outcomes.* A native keyed `POST /notes` that commits (or replays) redirects
  303 to the Page. Every other outcome renders the standalone form again
  (`sendCreationDisposition`'s new optional `native.render`,
  `nativePageCreationRender`) with the submitted draft, field messages, a
  notice, the outcome's status, and the ticket that outcome allows:
  *retained* (same ticket: `input-invalid` — the unused key stays unused —
  `execution-failed`, `contention`, `processing`, `outcome-unknown`,
  `payload-mismatch`, `unverified`, `recovery-required`), *fresh* (a new
  intentional creation: `rejected`, `closed`, `expired`; still fenced as
  above) or *none* (`key-required`, invalid/mismatched/foreign/historical
  tickets: resolve on the Submissions page first). A domain refusal is a
  durable rejected receipt, so a corrected draft is a new operation; an
  unchanged retry after a rolled-back accepted execution reuses the original
  operation and fingerprint. A parent gone by delivery time has no form to
  render and gets the error page (nothing written).
- *Bytes.* A native body is what the browser's form encoding sent (CR LF line
  endings), and that is what is persisted and fingerprinted. The textarea
  renders a body that starts with a line break after one extra newline
  (`writing-fields.njk`), so the HTML parser's one dropped newline no longer
  loses a leading blank line on a re-render.

**Enhanced issuance refusal (WP04A-F3).** The controller
(`creation-operation.js` `issueTicket`) recognizes only the typed refusal
(409, `CREATION_UNRESOLVED`, disposition `unresolved`) as `unresolved`; any
other non-201 is an ordinary issuance failure, and none is ever an
issuance. On refusal nothing is issued or sent, the draft stays, the host is
told `issuanceUnresolved` (the dialog's error summary says an earlier
submission may still create the Page), an operation the form already showed
(e.g. a recovered created original before Create another) is shown again,
and discovery is re-read so the earlier operation is offered with Check /
Cancel / verification. Nothing is retried or sent by itself: even when the
re-read finds the scope clear, only the user's next Create issues.

**Script taking a native form over (WP04A-F1).** When script takes a
server-rendered creation form over (`app-dialogs.js`
`appDialogTakeOverNativeForm`, only with `fetch`), the hidden
`_creationOperation` field is removed (it was never part of an intent:
`TRANSPORT_FIELDS`) and so is Create's native preparation target; every
submission is then the controller's own, under its own ticket, after
discovery. **Nothing is closed, checked or adopted at startup.** The rendered
mode is no authority over the operation it names: a `fresh` (or `retained`)
mark says only what was true when the server rendered it, and the document
may be an older copy (history, a replayed or restored page) whose original
was submitted since — accepted, committed, or still in flight. That operation
stays in the ledger exactly as it is, and discovery (the server's
owner-scoped listing) finds it like any earlier submission: an unused one is
offered (Check result / Cancel original submission) and fences Create until
resolved; a lone admitted one is recovered verification-only (`ccr1`), so only
the exact original values complete it and changed values are refused
(payload-mismatch, nothing created, no key minted); a committed one stays a
committed receipt with its result on the Submissions page. A Close happens
only when the user chooses Cancel, and the controller acts on its
authoritative answer: `closed` lets a new creation proceed once no other
candidate remains; `committed` shows the original's result and keeps the
newer draft (no second Page); a lost or unknown answer keeps the original's
ownership and offers recovery again. An ordinary enhanced visit carries no
ticket, so it adds no candidate and no routine recovery prompt. A draft the
server rendered back into the standalone form (a native outcome, a
preparation, a stale copy) is kept through enhanced initialization: the New
Page binder's baseline for `data-notes-standalone` is the rendered title and
Markdown (`chapter-dialogs.js`), where it used to apply a blank one at bind and
erase the draft whose original was being recovered. The
`host.beforeDiscovery` hook remains generic controller API; the standalone
form no longer uses it. (WP04A-4's startup Close of a `fresh` ticket is
retired: it could close an accepted original from a stale document and
discarded a `committed` Close answer.)

**Native operation association (WP04A-F3, A4-F2).** Discovery's
unresolved-only listing omits a committed operation, so a replayed prepared
document whose original had committed (redirect lost) looked fresh and its
ordinary Create made a second Page. The standalone form now renders a
non-secret association beside any ticket it carries, and for a resume that
issues none: an unnamed hidden `input[data-native-creation-operation]` (the
operation id; `data-native-creation-mode` fresh/retained/verify/none; never
submitted, never the ticket; a retained ticket's id is taken only from a
ticket that verifies for the request's owner, type and scope). Takeover reads
it before removing the ticket field and calls `session.associate(id)`
(memory only, never browser storage). Discovery then first reads that
operation itself through the owner/type/scope-checked
`POST /creation-operations/recover` and adopts it whatever its state, so the
form keeps its identity:
- *issued (unbound)*: Check result / Cancel original submission; the current
  draft cannot claim it (the recovery ticket is `ccr1` and cannot bind);
- *accepted*: verification-only re-entry under `ccr1`;
- *committed*: the authoritative result is shown ("This form was already
  submitted, and its Page was created… not compared…", View result). The
  rendered draft stays; nothing is updated; no original draft is invented
  from the saved Page (which may have been edited since). Ordinary Create is
  refused (`explicit-create-another-required`) and no Dismiss is offered for
  it; **Create another** is the only way to a separate Page, and its issuance
  is still fenced by the server. A deleted result, a replaced timeline or a
  historical commit likewise need Create another;
- *closed, rejected, expired*: ordinary Create proceeds (through the fence).
A failed or unreadable specific read makes discovery `unavailable`: the
draft and the association are kept, new creation stays fenced, and
"Check for earlier submissions" reads it again (so does a failed listing
after a successful specific read: nothing from that attempt is adopted).
A replacement form re-associates (or associates nothing), which retires a
still-pending read: its answer is ignored and discovery runs again for the
current association. An ordinary enhanced `GET /notes/new` still issues,
closes and prompts nothing.

**Form ownership is independent of the presented operation (WP04A-F4,
A4-F2).** WP04A-R3 showed that the guard above lived only on the operation
the recovery panel presented (`session.current`): selecting and cancelling
another offered candidate replaced it, Dismiss of a deleted result cleared
it, and a not-found answer dropped it, each time leaving an ordinary Create
that recreated the Page. The shared controller (`creation-operation.js`
`createCreationSession`) now keeps two things apart:
- the **form's ownership** (`owner`: the associated operation id and its
  adopted record, or none when the server answered not-found), settled once
  the association is read and held in memory only; it alone decides whether
  an ordinary Create may start anything (`ownerHeld`);
- the **presented operation** (`current`): whichever operation the user is
  inspecting or resolving — the form's own, or a selected candidate.
Lifetime. The ownership holds while its operation is committed (result
available or deleted), on a replaced timeline, still unresolved, or
unavailable. It is released only by: a confirmed closed / rejected / expired
answer for that operation; the host's own completion of it (an unchanged
draft confirmed created, Discard newer changes, or a Review changes handoff
the receiving Edit Page acquired) **once that completion actually retired
the form** (WP04A-F5, below); an explicit Create another (or
an allowed ordinary Create) that the server actually **issues**; or a
different (replacement) form taking the session, while the same form bound
again keeps it. Nothing else changes it: selecting, checking, cancelling or
seeing another candidate commit; Show more / pagination; generic discovery or
its re-read after a refusal; Dismiss; Discard draft; Review changes; a
refused or failed issuance; a delayed answer for a retired association.
Presentation-only actions. While the ownership holds, no Dismiss is offered
(and `acknowledge()` on the form's own operation does nothing). A resolved
other candidate is said as the reviewed one's own outcome ("The earlier
submission you reviewed was cancelled / was created…"), never as "you can
submit your current draft", with "This form's own earlier submission still
needs your decision…", **Back to this form's submission** (the panel
presents the original again: its result and View result, or its
unavailability) and Create another. Another candidate that commits while
being reviewed never runs the host's success path (no navigation, no draft
reset). `retainsDraft()` holds and the native fallback is refused while the
ownership holds.
Unavailable original. The recover read's not-found stays privacy-preserving:
it does not say whether the id is unknown, another owner's or scope's, or was
removed by a managed restore (which rotates the generation). For a form
carrying an association it is no proof of a fresh draft, so the ownership
stays as a generic unavailable original: "The earlier submission associated
with this form is no longer available. Review your draft before creating
another…", Create another and All submissions only — no result, no
operation identity, nothing claimed about what it did or did not create.
Restore-generation fencing and recovery authorization are unchanged.
Explicit separate creation. Create another is the only continuation, and it
is never implied by Dismiss, selecting / cancelling / checking another
candidate, a discovery refresh or an ordinary Create. It captures the
current draft, still needs discovery to have completed with no offered
candidate, then the server's exclusive issuance, then the keyed delivery.
If refused (offered candidates, or the server's `CREATION_UNRESOLVED`) the
ownership, the presented original (or its unavailability) and the draft are
kept, the blocking operation is offered, and nothing is replayed after it is
resolved: the next ordinary Create is still refused, and Create another must
be chosen again. An uncertain issuance keeps the existing uncertainty
contract.

**Ownership release follows actual form retirement (WP04A-F5, A4-R4 P1).**
WP04A-R4 showed that a completion released the ownership while the form could
still bring the original's draft back. The standalone New Page is rendered
holding a draft (a native preparation, validation outcome or replayed copy):
its title and body controls carry that draft as their rendered defaults, and
the binder's saved values (`chapter-dialogs.js` `baseline`, read at bind so
the draft survives while its operation is recovered) are read from them.
Review changes then Discard in the receiving Edit, or Discard newer changes
then Back, completed the original (`hostCompleted`), the guard dropped, and
the next open re-applied the rendered draft: an ordinary Create recreated A
(two Pages, one payload fingerprint, zero revisions), even with an empty
body. The contract is now:
- *Release needs retirement.* The controller asks the host after its success
  path (`formRetired`); only a retired form releases the ownership
  (`ownerHeld`). A host that could not retire its form — or whose success
  path or retirement answer failed — keeps the completed operation as the
  form's held original: ordinary Create sends nothing, the draft is retained,
  and only an explicit Create another (through issuance) continues. While the
  success path itself runs, the form is not retained, so its close resets as
  before. A host with no hook has no rendered draft of its own; the binder
  answers `true` only for a form that carried no native association, else
  the host's `onCreationRetire` decides.
- *What retirement is* (`retireCreationForm`, every completion: ordinary
  success, Discard newer changes, an acquired Review handoff, Create another,
  a recovered unchanged draft). Before the host refresh (which may leave the
  page and keep this document for Back), the native association marker and
  notice are removed; the editor and Connections are reset to the server's
  fresh baseline (`data-note-dialog-baseline`, blank for a New Page; a new
  CodeMirror state, so no undo history); every control's rendered default
  becomes that fresh value (so `form.reset()`, a reopen, or the document
  restored from the back-forward cache shows nothing of the old draft); and
  the binder's saved values are re-read from those defaults. The parent
  placement (hidden fields) is unchanged. It counts as retired only when the
  form then demonstrably holds its fresh baseline. Hosted Book/Chapter and
  Project Detail dialogs already reset to blank defaults and are unchanged.
- *Reusable New Page.* After retirement the dialog is an ordinary fresh form:
  no recovery decision, ordinary Create through the exclusive issuance.
  Pressing Create on the blank form is an ordinary new attempt (issued, then
  refused by validation as on a clean visit) — never a recreation of A.
- *Review handoff completion.* Unchanged otherwise: a failed handoff leaves
  the original guarded with the newer draft and Review changes retryable; an
  acquired one completes and retires the source; a receiving Save updates A
  (one revision, canonical URL); a receiving Discard updates nothing and
  leaves the retired, fresh New Page.
- *Discard and Back.* Discard newer changes retires the form before its
  navigation, so Back that restores the document from the back-forward cache
  (`pageshow.persisted`) shows the fresh form with the ownership released; a
  Back that loads again renders a fresh server form.
*Limits.* Retirement covers the values this form owns (title, body,
Connections, native association). Retirement deliberately discards the
rendered draft only on completion paths whose draft is submitted, explicitly
discarded or handed to the receiving editor; nothing else clears newer
unsaved values. Browser form-state restoration of a document loaded again is
the browser's; it restores what the controls held when left (fresh after
retirement).

**Existing Page updates.** Edit Page stays an ordinary update (`POST
/notes/:id`, no creation key, revision rules unchanged). Enhanced saves are
exact as before. A **native** save (non-JSON) whose body differs from the
saved source only in its line endings (CR LF, lone CR and LF all compared as
one line break: `routes/notes.js` `nativeBodyUnchanged`) is treated as the
saved source unchanged: `content` is left out of the update, exactly as an
enhanced form omits an unchanged body, so legacy CR LF, lone CR or mixed
endings are kept byte for byte and a title- or Connections-only native save
rewrites no body. The authority is the source read in that request, never a
claim of the form. A genuinely changed native body is stored as received
(CR LF).

*Blank lines are content (WP04A-F2, A4-F3).* WP04A-4 also treated a submitted
body missing one leading newline as unchanged, to absorb the newline the HTML
parser drops straight after `<textarea>`. That equivalence is removed: the
template already writes one extra newline before a body that starts with a
line break (`writing-fields.njk`), so the parsed textarea holds every leading
blank line and an untouched native save sends them all. A submitted body
with a leading blank line fewer (`"\nbody"` → `"body"`, `"\n\nbody"` →
`"\nbody"`) or a newline-only body replaced with explicit empty content
(`"\n"` → `""`) is therefore a deliberate edit and is saved as sent, with
the ordinary revision; so is an added leading line or removed trailing lines.
Nothing is trimmed, collapsed or normalized because an unchanged form was
submitted, and no new source encoding was introduced. *Native limits:* a
native body can express no line-ending choice (every line break it sends is
CR LF, so a changed body that was LF or lone CR is stored as CR LF), and a
native Save is a full-form submission with no stale-body check: a body
changed elsewhere after the form was rendered is overwritten by the form's
(older or edited) body unless that body matches the current saved source up
to line endings. That stale native concurrency limit predates this rollout
and is unchanged.

*Direct Edit Move (WP04A-F2, A4-F4).* On the direct `/notes/:id/edit` entry
(its form carries `data-notes-standalone`, and the address is still the
`/edit` one — after a Save there has replaced it with `/notes/:id`, the page
is Page Detail and its Move stays in place), Move Page keeps the destination
contract its native move always had (a redirect to the destination): the
enhanced Move is sent once (JSON) and, once acknowledged, the browser goes to
`payload.destination.url`, the destination the server built from the
committed placement (`/notes/books/:id` for a direct Page, `/notes/chapters/:id`
for a Chapter, whichever Book it is in) — never one inferred from the form's
labels. A Move saves nothing of the draft, so when the title, Markdown or
Connections are unsaved the user is asked **before anything is sent** (the
shared confirmation dialog: "Move Page and discard changes?", Move and
discard / Keep Editing; `page-move-dialog.js` `confirmMove`). Keep Editing,
Escape or any refusal sends nothing and keeps the draft and the chosen
destination; the go-ahead sends exactly one move, and only its acknowledgment
navigates (the abandoned draft is reset first; a Back copy of the page is
read again rather than restored frozen). A refused or failed move keeps the
page, the dialog and the draft, and the next Move asks again; an unknown
outcome is settled by the existing read and stays on the page. Page Detail's
own Edit Page dialog and one opened by Review changes have no
`data-notes-standalone` and keep moving in place with the draft.

*Standalone Review changes Save (WP04A-F2, A4-F4).* On the standalone New Page
(`/notes/new`), the receiving Edit Page dialog's explicit Save, once
acknowledged for the reviewed Page (`payload.page.url` equal to its own
`/notes/:id`), navigates to that original Page's canonical address
(`mountReviewEditor`, the same `location.assign` a standalone creation
uses). Nothing earlier navigates: the recovery, Review changes, the
receiving read and mount, the draft's acquisition and the creation
session's release all stay on `/notes/new`. A failed handoff leaves draft B
in the source with Review changes offered again; a failed Save keeps the
receiving dialog, its draft and its editor history on the page; a Move from
the receiving dialog is its own explicit operation and stays in place. The
Save is an ordinary update of the original (no creation, one revision), so
Back or reload afterwards creates and updates nothing. Hosted Book/Chapter
and Project Detail review flows are unchanged (they stay in place).

**`POST /notes` key policy.** Every maintained caller now sends a key: the
Book/Chapter New Page dialogs and the standalone form through the controller,
the script-less standalone form through the ticket its native preparation
issued.
`notes.page.create` is `keyEnforcement: 'required'`: an unkeyed request is
answered 428 `CREATION_KEY_REQUIRED` (JSON; native: the standalone form again
with the draft and no key) before any domain work, nothing is created or
admitted and no key is synthesized. A parent that cannot be named is refused
as before (422 `PAGE_PARENT_INVALID` / 404). `createPageUnkeyed` runs only in
a router built without an orchestrator. Both Notes route families are now
required.

**Remaining limits.** A native (script-less) user cannot be offered the
controller's in-page recovery; the Submissions page is their recovery path,
and a native draft lost with the browser's own error page cannot be put back.
Native creation takes two Creates (prepare, then create). A prepared native
form that is abandoned fences further native preparation for that parent
until it is cancelled on the Submissions page or reaches its admission
deadline (an issued row cannot be told from a travelling request); the
enhanced form offers it as an earlier submission. Native edits cannot express
line-ending changes. The native fence covers one parent; another parent's form
is a different creation. WP04A-F3: the scoped issuance fence now applies to
enhanced New Page issuance too, so an abandoned unused enhanced or native
ticket fences ordinary New Page creation for that parent and owner until it is
cancelled or reaches its admission deadline (the enhanced form offers it);
two tabs racing for the same parent get one ticket and one typed refusal.
The association is carried only by the rendered standalone form: a replayed
document of another kind, or one stripped of the marker, falls back to the
listing, which still fences unresolved operations but not a committed one. **Correction package WP04A-F2** addresses A4-F3
(native leading-blank-line source comparison) and A4-F4 (direct Edit Move
destination, standalone Review Save navigation), described above; it awaits
the consolidated independent review. **Correction package WP04A-F3**
addresses the remaining A4-F1 (cross-mode issuance) and A4-F2 (committed
native document takeover) defects, described above. WP04A-R3 closed A4-F1
and found the remaining A4-F2 ownership defects; **correction package
WP04A-F4** separates the form's ownership from the presented operation
(described above). WP04A-R4 found that a completion released that ownership
while the form could still restore its rendered draft; **correction package
WP04A-F5** makes release follow actual form retirement (described above) and
awaits its own independent review. **WP04B is not ready to begin** before
that review qualifies the WP04A-F1 to WP04A-F5 corrections; no Notes form declares or loads Toast UI, and
`loadToastUiEditor`, the `toastui` engine entry, the dependency and its CSS
remain until WP04B removes them. *Removed in WP04B; see "Single-engine Notes
editor (WP04B)".*

### Single-engine Notes editor (WP04B)

After the WP04A correction gates were independently verified and the user
explicitly accepted the two-step no-script creation workflow, WP04B
permanently removed the legacy Toast UI editor. **CodeMirror 6
(`notes-editor-codemirror.js`) is the only enhanced Notes Markdown editor**,
on all seven Notes surfaces: Project Detail Related Note Edit, Page Detail
Edit Page, Book Detail and Chapter Detail New Page, Project Detail Create
Note, and the standalone `/notes/new` and `/notes/:id/edit` forms. It stays a
single source-only editor (toolbar, highlighting, formatting commands,
Search and Replace, table editing, heading navigation, Go to line,
Undo/Redo, help); there is no preview, split or WYSIWYG mode.

**Adapter (`notes-editor.js`).** The Toast UI loader (`loadToastUiEditor`,
its dynamic `import('@toast-ui/editor')` and the two lazily imported
stylesheets), its factory (`createToastUiEditor`, WYSIWYG options, toolbar
item list, image-hook removal), the `toastui` registry entry and the
`engine = 'toastui'` default are gone, and with them every
non-source-preserving branch. `enhanceNotesEditor(scope, { loadEditor })`
mounts every Notes form with CodeMirror, whatever it declares
(`data-notes-editor-engine="codemirror"` is still rendered by
`notes/form.njk`; an undeclared, retired or unknown declaration gets
CodeMirror too), loading the module once per call; a host's own
`loadEditor` is still told `'codemirror'`. The per-form controller is
unchanged in shape: `preservesSource` and `refusesNativeSubmission` are now
always `true`, `prepareSubmission` always applies the WP02 source rule, and
exact/unresolved write ownership is held for every form. The qualified
lifecycle guards stay as they were: `initializationCurrent` (connection,
host ownership, controller identity, not yet bound), the pending-form set,
attach-after-destroy refusal, and the textarea-first baseline
(`sourceTextareaFromBaseline`). The hosts (`chapter-dialogs.js` Review
changes, `project-related-note-editor.js`) no longer pass `engine`. Project
Detail's one-second editor release delay (`EDITOR_RELEASE_DELAY_MS`) was
first a grace for Toast UI's late toolbar update; it is kept unchanged
because the CodeMirror lifecycle was qualified with it (a load resolving
inside it is refused by `initializationCurrent`).

**Failure behavior (unchanged).** If the CodeMirror module cannot load, or
the loader answers something that is not its factory, every waiting form
keeps its visible native Markdown textarea holding the whole source, one
warning is logged, and no other enhanced editor is tried. The controller
still refuses a native submission from a script-running page
(`refusesNativeSubmission`), so a failed initialization never bypasses the
qualified submission safety; the standalone forms keep their own no-script
path.

**Native textarea support (retained).** Native textarea support is not
Toast UI and is kept whole: the `[data-notes-editor-source]` textarea and its
initial-newline compensation (`writing-fields.njk`), the no-script standalone
New Page and Edit Page, the two-step native creation (the first **Create**
— the submit button with `formaction` set to the prepare URL — prepares the
form and atomically issues its scoped ticket; the second **Create**, or
**Verify and create** in verification mode, creates), native recovery and
verification, native line-ending semantics, intentional leading and trailing
blank lines, and exact stored source when the body is unchanged. Normal
script-enabled creation remains a single Create action.

**Styles.** The Toast UI rules in `creatorcrate.css` are removed: the
`.toastui-editor-*` frame, toolbar, mode switch, container and focus rules,
and the Toast UI and ProseMirror scroll owners in the shared scrollbar
treatment (the native source textarea keeps it; CodeMirror styles its own
scroller in its theme). The refined dialog field rules keep excluding the
Notes source textarea; the dropped `.toastui-editor-defaultUI *` exclusion
sat inside `:where()`, so their specificity is unchanged.

**Markdown compatibility (retained).** `src/services/markdown-renderer.js`
is untouched: the `toast_ui_break` inline rule still renders the legacy
`<br>` break markup stored by the retired WYSIWYG editor (`<br>`, `<br/>`,
`<br />`, any case) as hard breaks without enabling raw HTML, and keeps it
literal in code. Sanitization, link handling, code-block enhancement and the
output contract are unchanged. No migration was added and no stored Markdown
is rewritten.

**Dependencies.** `@toast-ui/editor@3.2.2` is removed from
`devDependencies`. The pnpm lockfile (v9, regenerated with the repository's
pnpm 11.21.0 `install --lockfile-only`, project-local store and cache) loses
exactly the twelve packages only Toast UI needed: `@toast-ui/editor@3.2.2`,
`dompurify@2.5.9`, `orderedmap@2.1.1`, `prosemirror-commands@1.7.2`,
`prosemirror-history@1.5.0`, `prosemirror-inputrules@1.5.1`,
`prosemirror-keymap@1.2.3`, `prosemirror-model@1.25.11`,
`prosemirror-state@1.4.4`, `prosemirror-transform@1.12.0`,
`prosemirror-view@1.42.2` and `rope-sequence@1.3.4`. `w3c-keyname@2.2.8`
stays (CodeMirror uses it). Nothing was added and no other version changed.
The installed `node_modules` tree was not modified and still holds the
orphaned packages until the next `pnpm install`; it also still holds
`cherry-markdown@0.11.13` and `dompurify@3.5.0` from the rejected Cherry
Markdown qualification, which appear in neither `package.json` nor the
lockfile.

**Production build.** The entry has one dynamic import, the CodeMirror
chunk; the only stylesheet is the main one. No chunk contains a Toast UI,
ProseMirror, DOMPurify or Cherry module, and no output text names Toast UI.
Before/after (minified): Toast UI chunk `esm-*.js` 548.10 kB and its
stylesheets 166.74 kB + 15.39 kB removed; `w3c-keyname` (1.48 kB, formerly
shared) is now inlined into the CodeMirror chunk (649.25 → 650.68 kB); main
JS 1,118.68 → 1,117.00 kB; main CSS 434.37 → 431.16 kB.

**Tests.** Obsolete Toast UI assertions were converted to the accepted
CodeMirror behaviour, keeping their intent: the Related Note Edit check of
Page Detail's own dialog (now one CodeMirror editor, no other), the adapter
and source-preservation unit tests (undeclared forms now preserve the
source and refuse native submission; a failed load tries nothing else), the
layout contract (CodeMirror's own scroller and bounded host instead of the
installed Toast UI stylesheet), the build contract (CodeMirror is the one
dynamic import; no Toast UI record), and the browser smoke, padding,
delete, idempotent-creation, standalone and source-preservation specs.
Assertions that Toast UI is absent remain, as do the renderer's legacy
`<br>` tests.

**Final qualification.** Independent reviews cleared the shared creation
foundation (ID-R3), Notes creation and ownership (ID-Notes-R3 and WP04A-R6),
and the single-engine editor rollout (WP04B-R3). User manual verification
passed through the normal Docker deployment. JavaScript-disabled manual
testing was outside the acceptance scope. Automated native-path coverage
remains part of the technical qualification. The local verification record
that documented focused results and classified historical failures was later
lost (see "Milestone IV creation acceptance (ID-06, ID-07)").

### Standard Release creation (ID-06.1)

*Since MR-2-WP7 (accepted, uncommitted):* the type is `completion` and
`ledger: 'native'`. Core admits and completes it, resolves its result and
answers its owner; Web keeps the canonicalization, the wording and the delivery
boundary. Where this section names a Node transaction, it is Core's.

ID-06.1 connects standard Release creation to the shared foundation (ID-01–
ID-03): the New Release dialogs of the Dashboard and Releases pages and the
standalone New Release form (`/releases/new`, opened from Project Detail's
"Create release record"). Selected-asset creation is ID-06.2 (next section);
category-based creation is integrated separately by ID-06.3 under its own
type and route family, which requires a key (see "Category Release creation
(ID-06.3)").

**Pieces.** `src/services/release-creation-operations.js` (the adapter);
`native/creatorcrate-native/src/persistence/creation.rs` (identity, receipt and
result) and `releases.rs`; migration `051_add_release_creation_operations.sql`;
`releaseService.recordReleaseCreatedActivity`; the keyed branch of
`POST /releases` (`deliverStandardReleaseCreation`, presentation
`keyedReleaseCreationPresentation`); `createApp` registers
`createReleaseCreationAdapters()` and passes the orchestrator to the Releases
router. Client: `release-create-dialog.njk` opts the standard dialogs in;
`releases/form.njk` marks the standalone form; `release-create-dialog.js`
reads recovered results and adds `enhanceReleaseCreateStandalone`;
`app-dialogs.js` exports its error presentation for a non-dialog form
(`showAppDialogFormErrors`, `clearAppDialogFormErrors`).

| Type | Route | Scope | Key |
|---|---|---|---|
| `releases.release.create` | `POST /releases` (standard flow) | `releases` (fixed) | required (ID-12.1a) |

**Scope.** These forms choose the Project inside the form, so the Project is
part of the intent and the scope is the single `releases` target. Issuance is
open and needs no domain check; eligibility is decided at execution.

**Canonical intent.** Project id (the existing `parseStrictInt` rule), exact
title / Description / Notes strings (omitted = `''`), the effective schedule,
the Release link (empty = none) and the platform selection. "No set release
date" = no date and no time whatever stale date/time fields were sent (the
route's long-standing override). An omitted platform selection
(`selectedPlatformsPresent` absent: platforms untouched) and an explicitly
empty one are distinct identities; platforms keep their submitted order and
duplicates (the domain refuses duplicates). Excluded: transport, `returnTo`,
the retained-schedule draft fields, `publishedDate` (never applied on
creation) and `expectedPatreonUrl` (update only). Refused before admission
(`input-invalid`, ticket unused): missing/invalid Project, repeated or
non-text scalars, ill-formed Unicode and a `selectedPlatformsPresent` other
than `1`. (A keyed body carrying a selected-asset flow field —
`releaseCreateFlow`, `selectedAssetIds` — is delivered as the ID-06.2 type,
which a standard ticket cannot verify for; the standard canonicalization still
refuses those fields.)

**Execution.** Core reads the Project again within the transaction
(`PROJECT_NOT_FOUND`, `PROJECT_ARCHIVED` refusals with the existing field
messages), checks and creates the Release with the platforms configured then,
and records the identity row. Release row, platform selection,
identity and committed receipt commit in one transaction; `ReleaseValidationError`
is `RELEASE_INVALID` with the first response's field messages; anything else
rolls back and leaves the operation `accepted` for an exact retry.

**Result identity.** `result_refs = [{ kind: 'release', id, key: operationId }]`;
`release_creation_operations (release_id PK → releases ON DELETE CASCADE,
operation_id UNIQUE)`, immutable. A receipt resolves only while that row pairs
the id with its own operation id, otherwise `deleted`. Releases have no
per-resource visibility beyond the owner, so a result stays available after it
or its Project is archived. Additive migration; existing rows unchanged.

**HTTP and activity.** The shared delivery contract; `presentation` adds the
dialog's existing `message`, `release` and `values` (and `errors` on 422/400).
Native keyed delivery redirects 303 to the Release. `release.created` is
logged by `afterDelivery` only for the delivery that itself committed. Unkeyed
requests are answered 428 (see "Release and Chapter key cutover (ID-12.1a)").

**Clients.** Dashboard and Releases dialogs opt in with
`data-creation-operation`, `data-creation-scope="releases"`,
`data-creation-session="releases:create"` and `data-creation-discover`; their
success presentation and host refresh (Retry refresh is a GET) are unchanged,
and a result recovered by status, Close or recovery is presented from
`creation.result`. The standalone form, with script, submits through the same
session key: success opens `/releases/:id` (the native redirect target),
refusals are shown in place on the form's fields and summary, uncertainty uses
the shared recovery panel, and discovery on load recovers an earlier
submission instead of starting another. Without `fetch` Create sends nothing
(ID-12.1a).

**ID-06.3 handoff.** `POST /releases` requires a key since ID-12.1a. Category creation
(`POST /projects/:projectId/asset-categories/:categoryId/create-release`) is a
separate route family; see "Category Release creation (ID-06.3)".

### Selected-asset Release creation (ID-06.2)

*Since MR-2-WP7 (accepted, uncommitted):* the type is `completion` and
`ledger: 'native'`. Core admits and completes it, resolves its result and
answers its owner; Web keeps the canonicalization, the wording and the delivery
boundary. Where this section names a Node transaction, it is Core's.

ID-06.2 connects Release creation from selected Project Assets: the in-place
New Release dialog of Project Assets and the Releases handoff dialog that the
307 preparation opens (`POST /projects/:id/assets/create-release` validates
the selection and redirects 307 to `POST /releases?new=assets&projectId=:id`,
which renders the dialog). Both preparation steps stay read-only: they issue
no ticket and write nothing.

| Type | Route | Scope | Key |
|---|---|---|---|
| `releases.selected-assets-release.create` | `POST /releases` (`releaseCreateFlow=selected-assets`) | `project:<id>` | required (ID-12.1a) |

**Pieces.** The second adapter in `release-creation-operations.js`
(`RELEASE_SELECTED_ASSETS_CREATE_OPERATION`, `releaseSelectedAssetsCreationScope`);
the selected-asset keyed
branch of `POST /releases` (`deliverSelectedAssetsReleaseCreation`,
`keyedSelectedAssetsReleaseCreationPresentation`), dispatched for a keyed body
of selected-asset shape before the standard branch;
`recordReleaseCreatedActivity` takes `{ assetCount }`. Client:
`release-create-dialog.njk` opts both selected-asset dialogs in (an unusable
selection, which offers no Create, opts nothing in) and marks the handoff
`data-release-create-handoff`; `release-create-dialog.js` adds
`enhanceReleaseCreateHandoff` (the ID-06.1 standalone host, generalized as
`bindNativeReleaseCreateForm`).

**Scope.** The selection belongs to one Project's assets page, so the Project
is the target: issuance requires it to exist; archived state and asset
availability are decided at execution. The route derives the scope from the
submitted `projectId`; canonicalization refuses a Project other than the
scope's. The handoff's Project stays selectable as before: with script, a
submission for another Project moves to that Project's session and scope (only
while the current one holds nothing that needs the user), so the domain refuses
the foreign selection exactly as the native rerender did.

**Canonical intent.** The standard Release fields (the same canonicalization
as ID-06.1) plus the ordered attachment payload: each id a canonical positive
decimal integer, in first-occurrence order, a repeated id dropped where it
repeats (the domain attaches it once, at its first position), fingerprinted as
an ordered list of decimal strings. A reordered, added or removed id is a
different identity (`payload-mismatch` under the original ticket); `[a, b, a]`
and `[a, b]` are the same. Refused before admission: a flow other than
`selected-assets`, a parser-built object, a non-string or a non-canonical id.

**Execution.** Core reads the Project again (`PROJECT_NOT_FOUND`,
`PROJECT_ARCHIVED`) and creates the Release with its selected assets in the
same transaction, so every asset check (exists, belongs to the Project,
present) runs inside the completion transaction; a refused selection is
`ASSET_SELECTION_INVALID` with the route's field messages, other validation
`RELEASE_INVALID`. Release row, ordered attachment rows, platform selection,
identity row and committed receipt commit together; any other failure (a
failed attachment write included) rolls everything back and leaves the
operation `accepted` for an exact retry.

**Result, HTTP and activity.** Same identity table and rule as ID-06.1; the
resolved result adds `manageAssetsUrl` and the current `assetCount`, and the
result location is Manage Release Assets (the native redirect target).
`presentation` adds the dialogs' existing `message` ("created with N assets"),
`release` (with `manageAssetsUrl`) and host-project `values`, and on refusal
the route's selection wording ("… Update the selection on Project Assets and
try again."), which the selected-asset dialogs show in place of the code's
generic description. `release.created` is logged once, by `afterDelivery`,
with the created attachment count.

**Clients.** Project Assets' dialog uses the shared binder
(`data-creation-session="releases:selected-assets:project:<id>"`, discovery on
load); its success presentation (Manage Release Assets link, pinned feedback,
release-information refresh by GET) is unchanged, and while the operation
needs the user a close keeps the draft and the original selection (the binder
skips the selection reload and calls `onOpenRetained` instead). An operation
recovered after a reload has no retained selection, so that hook copies the
page's current selection into a form that holds none (ID-06-F1), and Verify
re-entered values sends it. Because verification never records re-entered
values as the original, such a re-entered selection follows the page
(ID-06-F2): every later retained open takes the page's current selection
again, so a mistake can be corrected on Project Assets before it is sent, and
Discard draft removes it with the rest of the draft. A selection this page
submitted or opened with is never replaced. The handoff dialog stays a native form
(`data-dialog-async="false"`): with script, Create goes through the same
session key, success navigates to `/releases/:id/assets`, refusals are shown in
the dialog's summary and fields, the dialog cannot close while a submission is
in flight and keeps its draft while the operation needs the user. While it
does, a dismissal (Close, Escape) is vetoed from following the dialog's return
location (`vetoAppDialogReturn`), so the page, the retained draft and the
recovery stay; with nothing unresolved the dismissal returns to Project Assets
as before. That Project Assets return location is the dialog's own origin, not
the invoking page's: its `returnTo` control carries `data-dialog-return-fixed`,
and reopening the dialog from `/releases` does not overwrite it (ID-06-F2). Without `fetch` neither sends anything (ID-12.1a).

### Category Release creation (ID-06.3)

*Since MR-2-WP7 (accepted, uncommitted):* the type is `completion` and
`ledger: 'native'`. Core admits and completes it, resolves its result and
answers its owner; Web keeps the canonicalization, the wording and the delivery
boundary. Where this section names a Node transaction, it is Core's.

| Type | Route | Scope | Key |
|---|---|---|---|
| `releases.category-release.create` | `POST /projects/:projectId/asset-categories/:categoryId/create-release` | `project:<projectId>:category:<categoryId>` | required |

**Compatibility decision.** The route has no rendered or scripted caller (the
category management dialog does not offer it, and its template tests assert
so), so no supported unkeyed consumer exists and the adapter requires a key.
An unkeyed request keeps the route's existing validation (malformed ids,
missing Project, missing or foreign category → 404; archived Project → 409)
and is then answered `428 CREATION_KEY_REQUIRED` with nothing written. No
client was added; a future caller issues a ticket for the path's scope.

**Intent and execution.** Both ids come from the path, so the intent is the
target alone (the route has always ignored the body; it is not
fingerprinted). Issuance requires the category to belong to the Project now.
Core reads the Project again (`PROJECT_NOT_FOUND`, `PROJECT_ARCHIVED`) and
creates the Release: title =
the category display name, schedule = now (browser-local), attachments = the
category's present assets in browser order (`CATEGORY_NOT_FOUND` when the
category is gone). Release row, attachment rows, identity row (migration 051)
and the committed receipt commit together; any other failure rolls everything
back and leaves the operation retryable.

**Result, HTTP and activity.** Same identity rule and resolved result as
ID-06.2 (`manageAssetsUrl`, `assetCount`); a native success or replay
redirects 303 to Manage Release Assets. A replay returns the original Release
and attachments even after the category's membership changed. With a ticket,
eligibility is decided only at execution, so a refusal renders the route's
existing 409 (archived) or 404 (Project or category gone). `release.created`
is logged once by `afterDelivery` with the created attachment count.

### Release creation acceptance (ID-06)

ID-06.1 (standard), ID-06.2 (selected assets) and ID-06.3 (category) passed
independent review. Correction package ID-06-F1 (retained-draft selection
re-entry through `onOpenRetained`, the handoff dismissal veto, the standalone
Platforms field wrapper) and ID-06-F2 (a re-entered selection follows the page;
the handoff's fixed return location) closed the review findings and are
described in the sections above. The user then accepted all three integrations
manually in the normal Docker deployment (**final acceptance: PASS**, recorded
2026-11-28). JavaScript-disabled flows were outside manual scope; their native
unkeyed and `428` behavior is covered by the automated HTTP suites.

Classified baseline failures, present before ID-06 and not caused by it:
`release-schedule-defaults.spec.js` "server-opened New Release dialog rerender
keeps the checked draft"; `releases-http` 4 ("release detail renders", two
"not an option, Cancel falls back", "calendar navigation does not inherit
unsupported release state"); `release-status-migration` 2;
`release-social-prep-http` and `release-social-prep-display-http` 1 each;
`assets-http` clock 1; `health` 1; `dialog-template` Archive 1;
`workflow-query-service` statement counts 6; `project-asset-categories-http` 2
(including "established dialog description"). The ID-06.1 baseline run's
"selected-assets New Release dialog rerender keeps its handoff context and
draft" failure was resolved by ID-06.2. The original consolidated record
(`test-results/id06-release-creation-verification.txt`) was later lost; see
"Milestone IV creation acceptance (ID-06, ID-07)".

**Carried forward.** Later Release callers issue a ticket for the matching
scope (`releases`, `project:<id>`, `project:<p>:category:<c>`) and reuse the
migration 051 identity table; `POST /releases` requires a key (ID-12.1a);
fingerprint lists hold strings.

### Coverless Book creation (ID-07.1a)

ID-07.1a connects Book creation **without an uploaded cover** to the shared
foundation (ID-01–ID-03): the Notes shelf New Book dialog and the standalone
New Book form (`/notes/books/new`, the same dialog rendered open with its
native form). The cover-upload branch of the same route is unchanged and
unkeyed (its durable integration is Milestone V); Chapter creation is not
integrated.

*MR-2-WP6A:* the type is `completion` and `ledger: 'native'`. Core admits and
completes it, resolves its result and answers its owner; Web keeps the
canonicalization, the wording and the delivery boundary. The identity module
`src/data/book-creation-identity.js` is gone.

**Pieces.** `src/services/book-creation-operations.js` (the adapter);
`native/creatorcrate-native/src/persistence/creation.rs` (`Kind::Book`) and
`books.rs`; migration `052_add_book_creation_operations.sql`;
`bookService.recordBookCreatedActivity`; the keyed branch of
`POST /notes/books` (`deliverBookCreation`, presentation
`keyedBookCreationPresentation`); `createApp` registers
`createBookCreationAdapters()`. Client: `notes/books/index.njk` opts the form
in; `book-create-dialog.js` adapts the shelf dialog and adds
`enhanceBookCreateStandalone`; `app-dialogs.js` adds the
`state.creationBypass` host hook and `recaptureAppDialogCreationBaseline`.

| Type | Route | Scope | Key |
|---|---|---|---|
| `notes.book.create` | `POST /notes/books` (no cover) | `books` (fixed; issuance open) | required (ID-12.1c) |

**Canonical intent.** The exact submitted title string (no trim; `" A "` and
`"A"` are two submissions, as for Notes Pages). Refused before admission
(`input-invalid`, ticket unused): a missing, repeated or non-text title and
ill-formed Unicode (a repeated multipart field is already refused by the
multipart parser, `DUPLICATE_FIELD`). Excluded: transport and the
cover-replacement fields the create form shares with Edit
(`expectedCoverKind`, `expectedCoverId`, `coverReplacementConfirmed`), which
creation has always ignored. A keyed request that carries a cover file is
refused before admission (400 `CREATION_INPUT_INVALID`, `errors.cover`).

**Execution and identity.** Core's completion transaction adds the Book (shelf
`sort_order` append, title validation → `BOOK_INVALID` with the first
response's field messages) and records `book_creation_operations (book_id PK → books ON DELETE CASCADE,
operation_id UNIQUE)`, immutable; Book row, identity and committed receipt
commit in one transaction, anything else rolls back and leaves the operation
`accepted`. `result_refs = [{ kind: 'book', id, key: operationId }]`; a
receipt resolves only while that row pairs the id with its own operation id,
otherwise `deleted` (Book deletion has no Undo; a reused id is never
returned). Future rebuild migrations of `books` must keep this table and its
rows.

**HTTP and activity.** The shared delivery contract; `presentation` adds the
dialog's existing `message`, `book` and `values: { title: '' }` (`errors` on
422/400). Native keyed delivery redirects 303 to the Book. `book.created` is
logged by `afterDelivery` only for the delivery that itself committed.
Since ID-12.1c an unkeyed coverless request is answered 428; only an unkeyed
request with a cover runs the existing code.

**Clients.** Both surfaces opt in with `data-creation-operation`,
`data-creation-scope="books"`, `data-creation-session="notes:books:create"`
and `data-creation-discover`, so either recovers an earlier submission of the
other. The creation intent drops the unselected cover input's empty file
(`dropEmptyCover`), so a coverless submission is exactly comparable; the
shelf dialog re-captures its baseline after adding that shaping. A Create
with a cover selected bypasses the controller (`creationBypass`) and is sent
by the existing path (binder fetch on the shelf, native submission on the
standalone form) only while `session.nativeFallbackAllowed()`; otherwise
nothing is sent and the dialog says why. Only that cover submission keeps the
earlier unconfirmed wording and speculative shelf read; a keyed Create's
unresolved outcome is the shared recovery panel. The shelf's success
presentation and shelf refresh are unchanged (a recovered result is presented
from `creation.result`); the standalone form opens `/notes/books/:id` on
success and shows refusals in place. Without `fetch` (ID-12.1c) a coverless
Create sends nothing; the cover upload is still sent natively.

### Chapter creation (ID-07.1b)

ID-07.1b connects Chapter creation to the shared foundation: Book Detail's New
Chapter dialog and the standalone New Chapter form
(`/notes/books/:id/chapters/new`, Book Detail with the same dialog rendered
open). Chapter editing, Page creation and Book creation are unchanged.

*MR-2-WP6A:* completed by Core, as for Books. `src/data/chapter-creation-identity.js`
is gone.

**Pieces.** `src/services/chapter-creation-operations.js` (the adapter);
`native/creatorcrate-native/src/persistence/creation.rs` (`Kind::Chapter`, which
holds the Book its scope names) and `books.rs`; migration
`053_add_chapter_creation_operations.sql`;
`chapterService.recordChapterCreatedActivity`; the keyed branch of
`POST /notes/books/:bookId/chapters` (`deliverChapterCreation`, presentation
`keyedChapterCreationPresentation`); `createApp` registers
`createChapterCreationAdapters({ reads })`, whose recovery page names the Book
through Core.

| Type | Route | Scope | Key |
|---|---|---|---|
| `notes.chapter.create` | `POST /notes/books/:bookId/chapters` | `book:<id>` (the route's Book; issuance requires it to exist) | required (ID-12.1a) |

**Intent, execution and identity.** The exact submitted title string, refused
before admission when missing, repeated, non-text or ill-formed (as for
Books). Core completes the creation, so the Chapter row (appended `sort_order`), its
`book_contents` entry, `chapter_creation_operations (chapter_id PK → chapters
ON DELETE CASCADE, operation_id UNIQUE)`, immutable, and the committed receipt
commit in one transaction. Title validation → `CHAPTER_INVALID`; a parent
Book removed after issuance → `BOOK_NOT_FOUND` (a definitive rejected receipt,
nothing written). `result_refs = [{ kind: 'chapter', id, key }]`; a deleted
Chapter or a reused id resolves `deleted`, never a replacement. Future rebuild
migrations of `chapters` must keep this table and its rows.

**HTTP and clients.** `presentation` adds the dialog's existing `message`,
`chapter` and `values`; native keyed delivery redirects 303 to the Chapter;
`chapter.created` is logged only for the delivery that itself committed;
unkeyed requests are answered 428 (ID-12.1a). Both surfaces are the same async form
(`data-dialog-async="true"`; the standalone one is marked
`data-chapter-standalone`) opting in with `data-creation-scope="book:<id>"`,
`data-creation-session="notes:chapters:book:<id>"` and
`data-creation-discover`. `chapter-dialogs.js` binds it with
`bindChapterCreation` (the earlier unconfirmed wording is replaced by the
recovery panel); success keeps the hosted Book Detail refresh and, on the
standalone form, opens the created Chapter. Without script, or without
`fetch`, Create sends nothing (ID-12.1a).

### Release signature creation (ID-07.2a)

*Since MR-2-WP7 (accepted, uncommitted):* the type is `completion` and
`ledger: 'native'`. Core admits and completes it, resolves its result and
answers its owner; Web keeps the canonicalization, the wording and the delivery
boundary. Where this section names a Node transaction, it is Core's.

ID-07.2a connects adding a Release signature to the shared foundation: the Add
signature form of the Manage Signatures dialog
(`partials/release-signatures-dialog.njk`, rendered on every page that offers
a Release form). Signature editing, reordering, the default and deletion are
unchanged.

**Pieces.** `src/services/release-signature-creation-operations.js` (the
adapter); `native/creatorcrate-native/src/persistence/signatures.rs`; migration
`054_add_release_signature_creation_operations.sql`;
`parseReleaseSignatureDocument` (the catalogue parser, now shared by the
settings service and the adapter's read-only result lookup); the keyed branch
of `POST /settings/release-signatures` (presentation
`signatureCreationPresentation`); `createApp` registers
`createReleaseSignatureCreationAdapters()` and passes the orchestrator to the
settings router.

| Type | Route | Scope | Key |
|---|---|---|---|
| `releases.signature.create` | `POST /settings/release-signatures` (JSON) | `release-signatures` (the one catalogue) | optional |

**Intent, execution and identity.** The exact submitted `name` and `body`
strings; anything but an object of exactly those two text fields (or
ill-formed UTF-16) is refused before admission. `create` runs the existing
`add` on a settings service and app metadata repository over the write handle,
so the catalogue document (the entry appended with a fresh random UUID, as
always), `release_signature_creation_operations (id INTEGER PK AUTOINCREMENT,
signature_id UNIQUE, operation_id UNIQUE)`, immutable, and the committed
receipt commit in one transaction. The integer row id is the result
reference (`[{ kind: 'release_signature', id, key }]`), because the ledger's
references are integers and signatures are UUIDs in a JSON document. Name/body
validation → `SIGNATURE_INVALID` (a definitive rejected receipt, nothing
written); a stored catalogue failing integrity validation rolls back and stays
retryable. A signature since deleted (or absent from a restored timeline)
resolves `deleted` and is never recreated; an edited one is still the result.
Identical content under two tickets is two signatures.

**HTTP and client.** Every keyed JSON answer carries the current catalogue
(`version`, `entries`, `defaultId`) beside the typed `creation` body, plus
`signature` when available and the existing `errors` map on a refusal; unkeyed
requests run the existing code and answer exactly as before. The Add form opts
in with `data-creation-operation`, `data-creation-scope="release-signatures"`,
`data-creation-session="release-signatures:add"` and `data-creation-discover`
(discovery starts when the dialog first opens).
`release-signature-manager.js` binds it with `bindAddCreation`: success
retires the draft and reconciles the list, default control and Release form
pickers from the returned catalogue; an uncertain outcome shows the recovery
panel and keeps the draft across close/reopen; Add again resends the retained
original under its key.

### Settings Tag and Default Asset category creation (ID-07.2b)

ID-07.2b connects the two Settings creation forms to the shared foundation:
Create a tag (`settings/tags.njk`) and Add category
(`settings/asset-categories.njk`). Tag assignment, renaming/editing, deletion,
reordering and Project-specific category creation are unchanged.

*Since MR-2-WP3:* the tag type is `ledger:
'native'`. Core admits and completes it, resolves its result and answers its
status, listing and Close; the Node adapter canonicalizes the submission and
presents the outcome. Types, routes, scopes, refusals and answers below are
unchanged. The default category type is still written here. *Since
MR-2-WP4:* the default category type is `ledger: 'native'`
too, and `src/data/settings-creation-identity.js` is gone; its tables and
triggers are not.

**Pieces.** `src/services/settings-creation-operations.js` (both adapters);
`src/data/settings-creation-identity.js`; migration
`055_add_settings_creation_operations.sql`; the keyed branches of
`POST /settings/tags` and `POST /settings/asset-categories`
(`deliverSettingsCreation`, presentation `settingsCreationPresentation`);
`tagService.recordTagCreatedActivity` and the exported
`TAG_NAME_TAKEN_MESSAGE`; the client binder
`src/static/client/settings-creation-forms.js`. `createApp` registers
`createSettingsCreationAdapters()`.

| Type | Route | Scope | Key |
|---|---|---|---|
| `settings.tag.create` | `POST /settings/tags` (URL-encoded, JSON answer) | `tags` | required (ID-12.1b) |
| `settings.asset-category-default.create` | `POST /settings/asset-categories` (URL-encoded, JSON answer) | `asset-category-defaults` | required (ID-12.1b) |

**Intent, execution and identity.** The exact submitted strings (`name`;
`displayName`, `directorySlug`) — no trim or case folding — and, for a
category, the enabled state as the existing `parseEnabledField` reads it (the
switch's hidden `0` + checked `1` and a lone `1` are one intent). Unknown,
missing, repeated or non-text fields, ill-formed UTF-16 and an unreadable
enabled value are refused before admission. `create` runs the existing
`createTag` / `addDefault` over services and repositories built on the write
handle, so the entity, its identity row (`tag_creation_operations` /
`asset_category_default_creation_operations`: entity id PK with FK
`ON DELETE CASCADE`, `operation_id UNIQUE`, immutable) and the committed
receipt commit in one transaction. Existing validation and uniqueness decide
refusals, recorded as definitive rejected receipts with nothing written:
`TAG_INVALID`, `TAG_NAME_TAKEN` (normalized-name conflict), `CATEGORY_INVALID`,
`CATEGORY_SLUG_TAKEN`, each with the existing field message. A result resolves
only while its identity row pairs the id with the receipt's operation id, so
a deleted entity — or a new one reusing its name, slug or id — is `deleted`,
never returned in its place. Tag activity (`tag.created`) is logged once,
after the delivery that itself committed.

**HTTP and client.** Keyed requests always answer JSON: a committed delivery
(first or replayed) adds `redirect` (the native success URL with its notice)
and `created`; a refusal adds the existing `errors` map. Unkeyed requests are
answered 428 (ID-12.1b). Each form opts
in with `data-settings-creation-form`, `data-settings-creation-success`,
`data-creation-operation`, `data-creation-scope`, `data-creation-session`
(`settings:tags:create`, `settings:asset-category-defaults:create`) and
`data-creation-discover`. Success navigates to the notice URL (the same
refresh as the native form); a refusal is shown on its field with the draft
kept; an uncertain outcome keeps the draft and shows the recovery panel, and
submitting again resends the retained original under its key, so a lost
response is resolved as the original success rather than a naming conflict.
A refresh never discards a newer draft.

### Disabled Project category creation (ID-07.2c)

ID-07.2c connects the Add form of a Project's Manage Categories dialog
(`partials/project-asset-category-management.njk`) to the shared foundation,
for a **disabled** category only. A disabled category is database-only (no
Project directory is resolved, inspected or created), so it can commit with
its receipt in one transaction and works while Project storage is
unavailable. Enabled categories create their directory and stay the existing
unkeyed route code (Milestone V); renaming, enabling, reordering, deletion and
the Project default are unchanged.

*Since MR-4-WP7A (accepted, uncommitted)* Core admits and completes this type in every graph, and gives its status, listing
and Close (`Kind::DisabledCategory` in `persistence/creation.rs`). The rules, refusals, identity row and answers below are unchanged.
`project-asset-category-creation-identity.js`, the adapter's `create` and `recordCategoryCreatedActivity` are gone; the table, its triggers and
migration 056 are not. For a project that is gone, the recovery listing answers with the owner's own history, as for every other type.

**Pieces.** `src/services/project-asset-category-creation-operations.js`;
`src/data/project-asset-category-creation-identity.js`; migration
`056_add_project_asset_category_creation_operations.sql`; the keyed branch of
`POST /projects/:projectId/asset-categories`
(`deliverDisabledCategoryCreation`, presentation
`disabledCategoryCreationPresentation`, body `renderCategoryManagementFragment`);
`projectAssetCategoryService.recordCategoryCreatedActivity`; the keyed Add
binding in `src/static/client/app-dialogs.js` (`bindDisabledCategoryCreation`,
`interceptCategoryAdd`). `createApp` registers
`createProjectAssetCategoryCreationAdapters({ projectsRoot })` when a Projects
root is configured (the existing service's constructor requires it; a
disabled `add` never touches it).

| Type | Route | Scope | Key |
|---|---|---|---|
| `projects.asset-category.disabled.create` | `POST /projects/:projectId/asset-categories` (URL-encoded, JSON answer) | `project:<projectId>:asset-categories` | required (ID-12.1c) |

**Intent, execution and identity.** The exact submitted `displayName` and
`directorySlug` (no trim or case folding) and the parsed enabled state, which
must be `false`. A keyed submission with the switch on (or omitted: the
form's default is on), unknown, missing, repeated or non-text fields,
ill-formed UTF-16 and an unreadable enabled value are refused before
admission. `returnTo` is accepted but is not part of the intent (where the
dialog answers, not what is created). Issuance requires the Project to exist;
archived state and slug availability are decided at execution. `create` runs
the existing `add` over the Project category service and repositories built
on the write handle, so validation, case-insensitive slug uniqueness within
the Project and appended display order are the existing rules, and the
category, its identity row (`project_asset_category_creation_operations`:
category id PK with FK `ON DELETE CASCADE`, `operation_id UNIQUE`, immutable)
and the committed receipt commit in one transaction. Refusals are definitive
rejected receipts with nothing written: `PROJECT_NOT_FOUND`,
`PROJECT_ARCHIVED`, `CATEGORY_INVALID`, `CATEGORY_SLUG_TAKEN` (with the
existing field message). A result resolves only while its identity row pairs
the id with the receipt's operation id in the scope's Project, so a deleted
category — or one reusing its slug or id — is `deleted`, never returned in its
place. Activity (`asset_category.created`) is logged once, after the delivery
that itself committed.

**HTTP and client.** Keyed requests always answer JSON with the typed
contract; a committed delivery (first or replayed) adds the existing enhanced
fields (`html` dialog body, `message`, `categoryId`, `focus`) and `created`; a
refusal with field messages adds `errors`, `values` and the dialog body
rendered with the draft and those errors. Unkeyed enabled Adds run the
existing code; since ID-12.1c an unkeyed disabled Add is answered 428. The form opts in with
`data-disabled-category-creation-operation`, `-scope` and `-session`
(`project-asset-categories:<projectId>:add`). With the switch off, Add goes
through the controller: success replaces the dialog body in place (fetched
from the native success page when the answer carried none, for example after
Check result); an uncertain outcome keeps the draft on the recovery panel and
Add again resends the retained original under its key; while that is
unresolved, an enabled Add is held back rather than sent.

### Project Status and Project Type option creation (ID-07.2d)

ID-07.2d connects the Add row of the Project Status and Project Type editors
of Settings → Defaults to the shared creation foundation. Both catalogues are
one JSON document each in `app_meta` (`project_options.status_catalogue`,
`project_options.project_type_catalogue`); their storage, editing (color),
reordering, deletion (with or without Project reassignment) and Project
assignment are unchanged.

*Since MR-2-WP3 (accepted, uncommitted):* Core admits and completes this
type (`ledger: 'native'`) and writes both catalogues, with the rules below
unchanged. `src/data/project-option-creation-identity.js` is gone; its table
and triggers are not.

**Pieces.** `src/services/project-option-creation-operations.js`; migration
`057_add_project_option_creation_operations.sql`; the keyed branch of
`POST /settings/defaults/project-options/:catalogue/add`
(`deliverProjectOptionCreation`, region `withProjectOptionEditorRegion`); the
keyed Add binding in `src/static/client/settings-project-option-mutations.js`
(`bindKeyedAddForm`). `ProjectOptionCatalogueValidationError` carries
`code: 'OPTION_NAME_TAKEN'` for the two existing duplicate refusals (messages
unchanged).

| Type | Route | Scope | Key |
|---|---|---|---|
| `settings.project-option.create` | `POST /settings/defaults/project-options/:catalogue/add` (URL-encoded, JSON answer) | `project-options:status` / `project-options:project-type` | required (ID-12.1b) |

**Intent, execution and identity.** The exact submitted `name` and `color`
strings (no trim or case folding; `#abcdef` and `#ABCDEF` are two
submissions). Unknown, missing, repeated or non-text fields and ill-formed
UTF-16 are refused before admission. `create` runs the existing `addOption`
over the catalogue service and repositories built on the write handle, so
trimming, slug derivation, reserved values, color normalization, name/value
uniqueness and appended order are the existing rules, and the catalogue
document, its identity row and the committed receipt commit in one
transaction. Refusals are definitive rejected receipts with nothing written:
`OPTION_NAME_TAKEN` (the existing field message) and `OPTION_INVALID`; a
catalogue failing integrity validation rolls back and stays retryable.

Option values are reusable slugs, so the identity is a table row, not the
value: `project_option_creation_operations` (`id` AUTOINCREMENT, `catalogue`,
`option_value`, `operation_id UNIQUE`, `UNIQUE (catalogue, option_value)`,
immutable). A receipt references `{ kind: 'project_option', id, key:
operation_id }` and resolves only while that row pairs the id with the
receipt's operation id and the catalogue still lists the value. `app_meta`
triggers retire a row in the statement that removes its value from its
catalogue (deletion, replacement, any rewrite or removal of the document), so
an option deleted, replaced, or re-added later under the same name (keyed or
not) is `deleted`, never returned in its place; color and order changes keep
the row. Activity (`settings.project_option.added`) is logged once, after the
delivery that itself committed.

**HTTP and client.** Keyed requests always answer JSON with the typed
contract; a committed delivery (first or replayed) adds `created` and the
editor region (`html`) with the existing "Option added." notice; a refusal
with field messages adds `errors` and the region rendered with the draft name
and the existing `VALIDATION_ERROR` feedback. Unkeyed requests are answered
428 (ID-12.1b). The form opts in with
`data-project-option-creation-operation`, `-scope` and `-session`
(`settings:project-options:<catalogue>:add`). Success swaps the region in
place (fetched from the native success page when the answer carried none);
an uncertain outcome keeps the draft on the recovery panel and Add again
resends the retained original under its key. While a keyed Add is in flight
the name is read-only (not disabled), so the controller can compare the live
draft with the submitted values.

### Processing preset creation (ID-07.2e)

ID-07.2e connects Save as preset in the Convert, Workflow Prompt and Watermark
processing dialogs to the shared creation foundation. Preset editing (Rename,
Update), deletion, application, seeding, bundle import (ID-07.3) and
processing job execution are unchanged.

*Since MR-2-WP5 (formally accepted, uncommitted):* this type and the import below are
`ledger: 'native'`. Core admits and completes them, resolves their results and
answers their status, listing and Close
([§6](#processing-configuration)). The Node adapter canonicalizes the submission,
hands Core the exact text the fingerprint is of, and reads the presets of a
receipt, which holds none (`readNativeResults`). Types, routes, scopes, intents,
refusals and answers below are unchanged. The two data modules and the Node rules
named below are gone; the tables and triggers are not.

**Pieces.** `src/services/processing-preset-creation-operations.js`;
`src/data/processing-preset-creation-identity.js`; migration
`058_add_processing_preset_creation_operations.sql`; the keyed branch of
`POST /processing/presets` (`src/routes/processing.js`); the keyed name-form
binding `bindPresetCreation` in `src/static/processing.js`. The Save rule
itself moved, unchanged, into `createProcessingPresetRecord(repository, …)`
(`processing-preset-service.js`), which `createPreset` and the adapter share.

| Type | Route | Scope | Key |
|---|---|---|---|
| `processing.preset.create` | `POST /processing/presets` (JSON) | `processing-presets:convert` / `:workflow-prompt` / `:watermark` | required (ID-12.1b) |

**Intent, execution and identity.** The processing type (it must be the
ticket's scope), the exact submitted `displayName` (no trim or case folding)
and the submitted `config` as key-sorted JSON text (member order is not
intent; every value and array order is). A top-level `watermarkId`, which
Save as preset has always accepted and never bound (a preset's Watermark is
runtime-only), is accepted with any value and is not part of the intent.
Unknown, missing or non-text fields, a non-object config, and the route's
structural refusals (prototype keys,
`watermarkPath` / `scaleMapPath` / `projectRoot` anywhere in the config) are
refused before admission; a body naming another processing type is the
ticket used out of scope. `create` runs `createProcessingPresetRecord` over a
preset repository built on the write handle, so validation, normalization
and the NOCASE per-type name uniqueness are the existing rules and the
preset, its identity row and the committed receipt commit in one
transaction. Refusals are definitive rejected receipts with nothing written:
`PRESET_NAME_TAKEN` (field `displayName`, the existing message, including
seeded preset names) and `PRESET_INVALID` (field `displayName` or `config`,
the domain's message). Any other failure rolls back and stays retryable.

`processing_presets.id` has no AUTOINCREMENT, so deleting the newest preset
lets the next one reuse its id. `processing_preset_creation_operations`
(`preset_id` PK → `processing_presets(id) ON DELETE CASCADE`, `operation_id
UNIQUE`, immutable) pairs a keyed preset with its operation; a receipt
`{ kind: 'processing_preset', id, key: operation_id }` resolves only through
that pairing, so a deleted preset, or a new one under the same name and even
the same id, is `deleted`, never returned in its place. Rename and Update
keep the row. `processing.preset.created` is logged once, after the delivery
that itself committed.

**HTTP and client.** Keyed requests answer the typed contract; a committed
delivery (first or replayed) adds `preset` (the existing answer's field)
while the preset exists; a refusal with field messages adds `errors`.
Unkeyed requests are answered 428 (ID-12.1b). The name form opts in through `presetSection(…,
operation=…)` (`data-creation-operation`, `-scope`, `-session`
`processing-presets:<type>:save`, `data-creation-discover`). The intent is
the exact JSON body Save has always sent; success reloads the list, selects
the preset and settles Modified exactly as before; an uncertain outcome keeps
the name and settings with the recovery panel inside the name form (shown
again if an earlier save is discovered after a reload); a refusal is shown in
the dialog error with the name kept.

### Processing preset bundle import creation (ID-07.3)

ID-07.3 connects Import presets in the same three dialogs to the shared
creation foundation. Preset application, editing, export, seeding and
processing job execution are unchanged.

**Pieces.** The `processing.preset.import` adapter in
`src/services/processing-preset-creation-operations.js`;
`src/data/processing-preset-import-batches.js`; migration
`059_add_processing_preset_import_batches.sql`; the keyed branch of
`POST /processing/presets/import`; `bindPresetImportCreation` in
`src/static/processing.js`. The import rule moved, unchanged, into
`importProcessingPresetBundleRecords(repository, bundle)`
(`processing-preset-service.js`), shared by `importPresetBundle` and the
adapter (supported versions, validation, normalization, ` (n)` collision
renaming against seeded, existing and in-bundle names, bundle order and the
`{ imported, renamed, presets }` summary).

| Type | Route | Scope | Key |
|---|---|---|---|
| `processing.preset.import` | `POST /processing/presets/import` (JSON) | `processing-presets:convert` / `:workflow-prompt` / `:watermark` | required (ID-12.1b) |

**Intent, execution and identity.** The processing type (the ticket's scope)
and the whole bundle as key-sorted JSON text (member order is not intent;
preset order and every value are). A non-object body, fields other than the
bundle's four, prototype keys or non-JSON values are refused before
admission; a body naming another type is the ticket used out of scope. Every
other bundle rule runs inside the operation: its refusal is the definitive
rejected receipt `PRESET_BUNDLE_INVALID` (field `presets`, the domain's
message) with nothing written. A bundle may hold any number of presets while
a receipt holds at most eight references, so a keyed import commits one
reference, `{ kind: 'processing_preset_import', id: batch id, key:
operation_id }`. `processing_preset_import_batches` (AUTOINCREMENT id,
`operation_id UNIQUE`, type, imported/renamed counts) and
`processing_preset_import_batch_presets` (`batch_id`, `position`, `preset_id
UNIQUE → processing_presets(id) ON DELETE CASCADE`), both immutable, are
written with the presets and the receipt in one transaction; an empty bundle
is an empty batch. Any other failure part-way rolls everything back and the
operation stays retryable. A replay answers the original `imported` /
`renamed` and the batch members that still exist, in bundle order: a deleted
member is omitted and a preset that later reuses its id or name is never
listed. `processing.preset.imported` is logged once (non-empty imports),
after the delivery that itself committed.

**HTTP and client.** Keyed requests answer the typed contract (201 on first
commit) plus `imported`, `renamed`, `presets` while the batch resolves, or
`errors` on a refusal; unkeyed requests are answered 428 (ID-12.1b). The
Import presets button opts in through
`presetSection(…, operation=…)` (session `processing-presets:<type>:import`,
`data-creation-discover`). Each chosen file is one intentional import: its
normalized bundle is staged as the intent and submitted under a new key; a
same-ticket retry resends exactly that bundle. Success reloads the list and
shows the existing summary; an uncertain outcome keeps the recovery panel
below the Import presets action (the Preset settings disclosure is opened for
it, including when discovered after a reload).

### Milestone IV creation acceptance (ID-06, ID-07)

ID-07.1a (coverless Book), ID-07.1b (Chapter), ID-07.2a (Release signature),
ID-07.2b (Settings Tag and Default Asset category), ID-07.2c (disabled Project
category), ID-07.2d (Project Status / Project Type option), ID-07.2e (Save as
preset) and ID-07.3 (preset bundle import) passed independent review, as did
correction package ID-07-F1a, which closed the review findings on ID-07.2c and
ID-07.2d:

- A fragment replacement after an Add (the host's own result) and a recovery
  action each recognize retirement by the form that was submitted, not the
  form currently in the region.
- Rename, delete and color mutations that replace the Manage Categories body
  or the project-option editor region carry a held Add form (busy or
  retaining a draft) into the new fragment in place of the fresh one, so the
  draft and its recovery survive; the keyed host's own result paths never do.
- Both Add forms carry `data-creation-discover`, so a stored operation is
  recovered after a full reload. Drafts are not stored.
- An enabled category Add is held back whenever the session refuses native
  fallback.
- Migration 057's `option_value` check bounds only the lower length (plus the
  slug pattern): transliteration can expand a 100-character name to 399
  characters.

The user then accepted ID-06 and ID-07 manually in the normal Docker deployment
(**final acceptance: PASS**, recorded 2026-11-28). JavaScript-disabled flows
were outside manual scope; their unkeyed behavior is covered by the automated
HTTP suites.

**Migration 057 compatibility.** 057 was corrected in place before release
(the runner records filenames only, so an already-applied 057 is never
re-run). The persistent Docker database was at 051 before manual acceptance,
so it applied 052–059 with the corrected 057 and carries no database built
from an earlier 057. A development database that applied the earlier 057
keeps its 200-character upper bound on `option_value` and needs a rebuild to
accept longer slugs.

**Classified baseline failures** (present before ID-07, unchanged by it, in
addition to the ID-06 list above): `books-http` 7, `settings-tags-http` 2 and
`tag-service` 2 (`projects.project_type` seeding); `notes-http` 2 ("enriches
chapter New/422…", "renders only the Book Chapters…"); `notes-detail-template`
3 (`formatSqliteTimestamp` filter); `release-signature-confirmation.spec.js`
pointer-drag reorder; `release-signatures.spec.js` "fresh draft … limit
rules"; `processing-preset-client` 8 and `processing-preset-dialogs-template`
2 (hand-built jsdom fixtures that never reach the keyed path).

**Evidence records.** The local, ignored records
`test-results/id06-release-creation-verification.txt` and
`test-results/notes-milestone-verification.txt` and
`test-results/creation-id-01/storage-measurement.json`, together with the
retained ID-06.1 baseline error contexts, were deleted accidentally before
ID-07.2b started; they were not regenerated (the measured figures quoted in
this document stand as recorded). This section, the ID-06 acceptance
section and the consolidated record
`test-results/milestone-iv-verification.txt` (local, ignored) replace them.

### Social Preparation activation and reissue creation

*Since MR-2-WP7 (accepted, uncommitted):* both types are `completion` and
`ledger: 'native'`. Core admits and completes it, resolves its result and
answers its owner; Web keeps the canonicalization, the wording and the delivery
boundary. Where this section names a Node transaction, it is Core's.
The launch intent is made anew for every delivery. Core is given only its digest
and expiry, which are no part of the canonical input, and tells whether this
delivery is the one that was committed; only then does Web answer with the
launch.

Social Preparation activation and explicit reissue run only through the
shared creation foundation, from the server routes to the browser's shared
companion launcher. Redemption, the capability router, media staging, the
native companion and posting confirmation are outside it.

**Pieces.** `src/services/social-prep-creation-operations.js` (both
adapters); `native/creatorcrate-native/src/persistence/social_prep.rs`; migration
`060_add_social_prep_creation_operations.sql`;
`createSocialPrepActivationRouter` (`keyedPreparationPresentation`);
`src/static/client/release-social-prep-auto-launch.js` (the browser host);
`createApp` registers `createSocialPrepCreationAdapters({ now })` with the
Social Preparation clock and passes the orchestrator and repository to the
activation router.

| Type | Route | Scope | Key |
|---|---|---|---|
| `releases.social-prep.activate` | `POST /releases/:id/social-prep/activate` (JSON) | `releases/<id>/social-prep` | required |
| `releases.social-prep.reissue` | `POST /releases/:id/social-prep/reissue` (JSON) | `releases/<id>/social-prep` | required |

A request without a ticket is answered 428 `CREATION_KEY_REQUIRED` before
the body, the Release or any Social Preparation state is read or written.

**Intent, execution and identity.** The Release is the scope. Activation's
fingerprint is the requested platform set (absent — every retryable target —
is distinct from any explicit list; duplicates and order are not intent) and
the reprepare flag (absent = false); reissue's is the exact session id it
replaces. Input the existing route rejects as malformed is refused before
admission with the same issue codes. The route generates the launch intent
for each keyed delivery and passes only its digest and expiry in the admitted
intent, outside the fingerprint. `create` runs the existing `activate` /
`reissue` on a Social Preparation service built over the write handle, so the
session (storing only the digest), its asset snapshot, platform reassignment,
the replaced session's expiry (reissue),
`social_prep_creation_operations (id AUTOINCREMENT, session_id UNIQUE →
social_prep_sessions ON DELETE CASCADE, operation_id UNIQUE, platforms)`,
immutable, and the committed receipt commit in one transaction. The receipt
references `[{ kind: 'social_prep_attempt', id, key: operation_id }]`. Every
eligibility, ownership, expiry and single-use rule is the service's own; its
refusals are definitive rejected receipts named after the service codes
(`ATTEMPT_IN_PROGRESS`, `ATTEMPT_NOT_REISSUABLE`, `VALIDATION_FAILED`, …),
with nothing written. Redemption and a keyed reissue serialize on the writer
lock: whichever commits first wins, the other is refused or finds its intent
expired.

**Launch secrets and replay.** The raw intent is never stored: not in the
receipt, the identity row or any status, recovery or listing answer, and
`resolveResult` returns no digest. Only the delivery whose own digest the
first commit executed (`replayed: false`, re-checked against the stored
digest) returns the launch URI. A replay — lost response, concurrent
same-ticket delivery — answers 200 with the original `sessionId`, its
`platforms`, `attempt: { sessionId, kind, state }` (state current, an issued
attempt past its expiry reported `expired`) and `launchWithheld: true`; it
never creates a successor or mints a capability. A lost launch is recovered
by an explicit reissue under its own new ticket; a new attempt is a new
ticket. Refusals keep the service's `error.code`, wording and `issues`
(HTTP 422 `CREATION_REJECTED`).

**Browser host.** Every maintained caller — the explicit companion action,
per-platform Prepare another post (reprepare), the automatic launch after
publication (the `?prep=1` marker on Release Detail, and the Dashboard's
`launchReleaseSocialPrepCompanion` after an in-place publication) and the
explicit Retry opening companion reissue — goes through the one shared
launcher, which is a host of the client creation controller. The companion
partial carries `data-creation-scope`; the launcher keeps one controller
session per Release, target platform and action
(`social-prep:<scope>:<platform|release>:<activate|reprepare|reissue>`) in
the window registry, so a re-rendered companion (Release Detail refresh,
Dashboard adoption) shows the same attempt. A press issues a ticket only when
no attempt of that session is unresolved; while one is, a press (or the
recovery panel's Retry) resends the retained ticket and body, and Check
result / Cancel use the shared status and Close routes. Only a first commit
with a validated `uri` launches the helper. A domain replay answers
`launchWithheld: true`; a committed status read carries no domain answer and
names the attempt only in `creation.result`. Either offers Retry opening
companion (a reissue under a new ticket) only while the attempt's state is
`issued`; a redeemed, expired or superseded attempt requires a page refresh.
That refresh-only state (a disabled "Refresh page to retry" action) releases
every controller session the companion presented and clears its recovery
panel, whichever session resolved it (a reissue resolved by Check result
included), so nothing there can send, check or launch again. A recovery panel
hidden after a busy check drops `aria-busy` (`renderCreationRecovery`), so it
does not keep announcing a busy region. The recovery
panel is shown for unconfirmed or cancelled outcomes only; confirmed launches
and refusals keep the companion's own status line.

### Release and Chapter key cutover (ID-12.1a)

`releases.release.create`, `releases.selected-assets-release.create` and
`notes.chapter.create` are `keyEnforcement: 'required'`, like
`releases.category-release.create` and both Notes Page types. Every
maintained caller sends a key through the client creation controller: the
Dashboard and Releases New Release dialogs and the standalone New Release
form (standard type), the Project Assets New Release dialog and the Releases
handoff dialog (selected-asset type), and Book Detail's New Chapter
dialog with its standalone form (`/notes/books/:bookId/chapters/new`).

**Server.** `POST /releases` delivers every submission through
`runCreationDelivery`: the selected-asset type for a body of selected-asset
shape, otherwise the standard type. `POST /notes/books/:bookId/chapters` does
the same through `deliverChapterCreation`; a Book id that cannot be parsed is
still 404. An unkeyed request is answered 428 `CREATION_KEY_REQUIRED` (JSON,
or the error page for a native post) before any domain work. Nothing is
created or admitted, no field is validated and no key is synthesized. The
unkeyed create code and the native validation re-render of both routes are
removed. Validation and refusals are the adapters' keyed dispositions
(`input-invalid` 400 before admission, `rejected` 422 at execution, with the
existing field messages in `errors`). A keyed native submission redirects 303
to its result; any other keyed native outcome renders the error page. The
selected-asset 307 preparation (`POST /projects/:id/assets/create-release` →
`POST /releases?new=assets`) is not a creation: it runs before delivery,
issues no ticket and writes nothing. A router built without an orchestrator
answers these creations 503.

**Clients.** The forms carry `data-creation-key-required`. The shared dialog
binder (`app-dialogs.js`) never sends such a form without a key. Without
`fetch`, or with a session that could not be bound, Create sends nothing,
keeps the draft and says so. `release-create-dialog.js` does the same for the
standalone and handoff forms. Before the cutover, both of these paths fell
back to an unkeyed submission.

**Exception to progressive enhancement.** Without script, New Release (all
surfaces, the Releases handoff included) and New Chapter cannot create: the
native submission is answered 428 and creates nothing. This was explicitly
accepted for ID-12.1a. Unlike the standalone New Page, no native preparation
step issues a ticket, and the selected-asset preparation deliberately writes
no ledger row.

### Settings and preset key cutover (ID-12.1b)

`settings.tag.create`, `settings.asset-category-default.create`,
`settings.project-option.create`, `processing.preset.create` and
`processing.preset.import` are `keyEnforcement: 'required'`. Their only
maintained callers already send a key through the client creation
controller: Settings → Tags "Create a tag" and Settings → Asset Categories
"Add" (`settings-creation-forms.js`), the Project Status and Project Type Add
rows (`settings-project-option-mutations.js`), and Save as preset and Import
presets in the Convert, Workflow Prompt and Watermark dialogs
(`processing.js`). `releases.signature.create` stays `optional`: its
documented API contract accepts unkeyed requests.

**Server.** Each route delivers every submission through
`runCreationDelivery`; an unkeyed request is answered 428
`CREATION_KEY_REQUIRED` (JSON) before any domain work, and nothing is
created, admitted, validated or logged. The unkeyed create code of all five
routes (native redirects, the server-rendered 422 re-render of the Tags, Asset
Categories and Project option forms, and the processing routes' 201/200
answers and error envelope) is removed. Validation, naming conflicts,
replays, recovery and activity are the adapters' keyed dispositions
described in the ID-07.2b, ID-07.2d, ID-07.2e and ID-07.3 sections. A router
built without an orchestrator answers these creations 503.

**Clients.** Where the controller cannot run (no `fetch`, or a session that
could not be bound), each of these surfaces sends nothing, keeps the draft and
says so; none falls back to an unkeyed request. The Project option Add row
no longer falls through to the editor's unkeyed fetch transport.

**No native path.** JavaScript-enabled browsers are the supported interactive
environment. Without script these forms post unkeyed and are answered 428;
no native ticket preparation exists for them.

### Conditional key cutover: coverless Book and disabled category (ID-12.1c)

`notes.book.create` and `projects.asset-category.disabled.create` are
`keyEnforcement: 'required'`, but each shares its route with a creation that
is not durable yet because it does filesystem work the completion transaction
cannot hold: the Book cover upload (managed image files) and the enabled
Project category (its directory). Enforcement is therefore decided by the
route, after the existing parser has classified the submission:

- `POST /notes/books`: after the multipart parser, a request with a ticket
  (valid or not) or without an uploaded cover is delivered as
  `notes.book.create` (`deliverBookCreation`). Only an unkeyed request with a
  cover runs the existing upload code, including its validation and guarded
  cleanup. A keyed request with a cover stays refused before admission (400),
  so a bad or foreign ticket never reaches the upload path.
- `POST /projects/:projectId/asset-categories`: a request with a ticket is
  delivered as the keyed type. Without one, the Project is loaded (404) and
  `parseEnabledField` runs with its existing default (omitted = enabled; a
  malformed value is still the 422 validation answer); a disabled value is
  answered 428 `CREATION_KEY_REQUIRED` (JSON, or the error page natively)
  before the domain runs, and an enabled one runs the existing code.

Unkeyed coverless and disabled requests create, admit, validate and log
nothing. Without an orchestrator they are answered 503. A keyed request for
the excluded mode is refused before admission (`input-invalid`, ticket
unused), so switching modes never consumes or bypasses an operation, and the
clients' fences are unchanged: a cover upload or an enabled Add is sent only
while the session shows that no earlier keyed submission may still complete.

**Clients.** The New Book form carries `data-creation-key-required` with
`data-creation-unkeyed-file="cover"`: the shared dialog binder refuses the
coverless submission wherever the controller cannot send it, and a selected
cover exempts the submission. The standalone form without `fetch` or a
session refuses a coverless Create locally (`book-create-dialog.js`). The
Manage Categories Add form without a bound session refuses a disabled Add
locally (`interceptCategoryAdd`). Without script both forms post unkeyed and
a coverless or disabled submission is answered 428.

### Creation enforcement inventory (ID-12.2)

This is the final enforcement boundary of the scoped creation rollout; the
per-package sections above describe how each piece was built, and where an
earlier section calls a type `optional` this inventory supersedes it. The
production registry holds 16 operation types: 15 required (two of them
conditionally) and one optional (`releases.signature.create`).

*Since MR-4-WP7A (accepted, uncommitted)* the native completion of `projects.asset-category.disabled.create` is that of every
graph, not of an isolated composition, and no type has another. All 16 operation types run through Core. A Book with a cover stays an unkeyed
file operation of Node's until MR-4-WP8, and uses nothing of the ledger.

| Type | Route | Key | Maintained callers |
|---|---|---|---|
| `notes.page.create` | `POST /notes` | required | Book and Chapter New Page dialogs; standalone `/notes/new` (controller, or the ticket its native preparation issued) |
| `notes.project-note.create` | `POST /notes/projects/:projectId` | required | Project Detail Create Note dialog |
| `notes.book.create` | `POST /notes/books` without a cover | required (conditional) | Notes shelf New Book dialog; standalone `/notes/books/new` |
| `notes.chapter.create` | `POST /notes/books/:bookId/chapters` | required | Book Detail New Chapter dialog; standalone `/notes/books/:bookId/chapters/new` |
| `releases.release.create` | `POST /releases` | required | Dashboard and Releases New Release dialogs; standalone `/releases/new` |
| `releases.selected-assets-release.create` | `POST /releases` (selected-asset body) | required | Project Assets New Release dialog; Releases handoff dialog, after the 307 preparation |
| `releases.category-release.create` | `POST /projects/:projectId/asset-categories/:categoryId/create-release` | required | none (no rendered or scripted caller) |
| `releases.signature.create` | `POST /settings/release-signatures` | **optional** | Manage Signatures Add (keyed); unkeyed API clients |
| `settings.tag.create` | `POST /settings/tags` | required | Settings → Tags "Create a tag" |
| `settings.asset-category-default.create` | `POST /settings/asset-categories` | required | Settings → Asset Categories Add |
| `settings.project-option.create` | `POST /settings/defaults/project-options/:catalogue/add` | required | Project Status and Project Type Add rows |
| `projects.asset-category.disabled.create` | `POST /projects/:projectId/asset-categories` with a disabled value | required (conditional) | Manage Categories Add |
| `processing.preset.create` | `POST /processing/presets` | required | Save as preset (Convert, Workflow Prompt, Watermark) |
| `processing.preset.import` | `POST /processing/presets/import` | required | Import presets (same dialogs) |
| `releases.social-prep.activate` | `POST /releases/:id/social-prep/activate` | required | shared companion launcher (explicit action, reprepare, `?prep=1`, Dashboard) |
| `releases.social-prep.reissue` | `POST /releases/:id/social-prep/reissue` | required | shared companion launcher (Retry opening companion) |

"Conditional" means the route decides after its existing parser which
creation the submission is (ID-12.1c); the excluded mode is a deferred
operation below. In the isolated native composition only,
`projects.asset-category.disabled.create` is registered with `completion:
'native'` and no `create`: its admission and completion are the native
worker's two ledger transactions in the same `creation_operations` row, and
the orchestrator only verifies the delivery (`verifyNativeDelivery`, no
transaction) and presents the worker's decision (`completeNatively`, with
`runNativeCreationDelivery` as the route helper); issuance, status, recovery,
Close and listing are unchanged and coordinate with the native transitions
through the row's guarded state (L3-D2). Creation routes not listed here (Project creation, scans,
uploads, Book bundle import, processing jobs and the like) are outside the
rollout and stay unkeyed.

**Unkeyed and unavailable answers.** For a required type, a request without a
ticket is answered 428 `CREATION_KEY_REQUIRED` before any domain work; no key
is ever synthesized. `createApp` always constructs the orchestrator; without
the installation secret it is unavailable, so issuance and keyed deliveries
answer 503 while unkeyed required requests still answer 428. A router built
without an orchestrator (a test seam) answers required creations 503, except
the two Notes Page route families, which still run their unkeyed code there
(`createPageUnkeyed` and the Project Create Note `legacy`).

**Clients.** Every maintained caller of a required type sends its key through
the client creation controller. Where the controller cannot run (no `fetch`,
or a session that could not be bound) the surface sends nothing, keeps the
draft and says so; none falls back to an unkeyed request. Among required
creations, only the standalone New Page has a native (script-less) creation
path. Every other required creation is unavailable without script by design:
JavaScript-enabled browsers are the supported interactive environment (see
§16). The two deferred filesystem-backed creations below (Book with an
uploaded cover, enabled Project category Add) are not keyed and retain their
existing behavior.

**Release signature compatibility.** `releases.signature.create` stays
`optional` because its documented API contract accepts unkeyed requests. An
unkeyed `POST /settings/release-signatures` runs the existing Add before any
orchestrator check, so it works whether or not creation operations are
available; it has no replay, status or recovery. The Manage Signatures dialog
always sends a key.

**Deferred filesystem-backed operations.** Two creations share a route with
a required type but stay unkeyed, because their filesystem work (managed
image files; a Project directory) cannot commit inside the completion
transaction. They remain functional and outside mandatory enforcement:

- *Book creation with an uploaded cover* (`POST /notes/books`, a non-empty
  `cover` part, no ticket) runs the existing upload code with its validation
  and guarded cleanup. The New Book form exempts it from the key requirement
  with `data-creation-unkeyed-file="cover"`. A keyed request carrying a cover
  is refused before admission (400, ticket unused).
- *Enabled Project category Add* (`POST /projects/:projectId/asset-categories`
  with an enabled or omitted value, no ticket) creates the category and its
  directory through the existing code and needs Project storage. A keyed
  enabled request is refused before admission (`input-invalid`).

Current limitations: neither has a ticket, replay, status read, recovery
panel or Submissions entry. After a lost response a Book with a cover can be
created twice (Book titles are not unique); a repeated enabled Add is refused
by the Project's slug uniqueness, so the user sees a naming conflict instead
of the original result. The clients send either only while the session shows
that no earlier keyed submission may still complete, so switching modes never
consumes or bypasses an operation. Making them durable needs filesystem
staging and publication bound to the completion transaction.

**Social Preparation recovery and capability boundaries.** The ledger covers
activation and reissue only: the session row, its asset snapshot, platform
assignment, the replaced session's expiry and the receipt commit together.
Redemption (`POST /social-prep/redeem`), the bearer capability APIs, media
staging, the native companion and Mark as posted are outside it and keep
their own single-use, expiry and supersession rules (§18).

- *Recovery.* A lost response is recovered by resending the same ticket or by
  a status read. The resent delivery (a domain replay) answers the original
  `sessionId`, `platforms` and `attempt { sessionId, kind, state }` with
  `launchWithheld: true`; a status read returns the committed attempt
  (`sessionId`, `kind`, `state`, `platforms`) in `creation.result`. A replay
  never returns a launch URI, never creates a successor session and never
  mints a capability. To launch again the user takes an explicit reissue under
  a new ticket, offered only while `attempt.state` is `issued`; a redeemed,
  expired or superseded attempt needs a page refresh, which then offers the
  service's current safe action. Cancel and Check result use the shared Close
  and status routes.
- *Capability boundaries.* The raw launch intent is generated per keyed
  delivery and never persisted: only its digest and expiry enter the admitted
  intent (outside the fingerprint). It appears in no receipt, identity row,
  status, recovery, listing or log answer. Only the delivery whose own digest
  the first commit stored receives the URI. Tickets and operation ids are
  owner-bound creation identities, not capabilities: holding one never yields
  an intent. A bearer media/status capability exists only after the helper
  redeems the single-use intent, and it is never given to the browser. A
  reissue expires the replaced intent, so a withheld URI is replaced, never
  recovered. The activation routes remain authenticated and CSRF-protected.

### Creation rollout final acceptance (ID-11b, ID-12)

ID-11b.1 and ID-11b.2 (Social Preparation activation and reissue), ID-12.1a,
ID-12.1b and ID-12.1c (key cutover) and ID-12.2 (the inventory above) passed
independent review, and both correction rounds are complete. The first
(Final-F1) made the refresh-only companion state release every presented
controller session and hide the recovery panel, and corrected stale
`app.js`/`notes.js` comments; the second, final correction removes
`aria-busy` from a recovery panel hidden after a busy check. The independent
reviewer passed the corrected work (**review: PASS**). The user then
passed all 22 manual acceptance checks in the normal Docker deployment
(**final acceptance: PASS**, recorded 2026-11-29), including the Dashboard
and native companion interactions. The scoped creation rollout is complete; its enforcement boundary is the
inventory above.

**Decisions retained at acceptance.**

- The refresh-only companion state keeps its disabled "Refresh page to retry"
  action and hides the recovery panel; every controller session the companion
  presented is released (see "Social Preparation activation and reissue
  creation"). A review reading of the disabled action as a defect was not
  adopted.
- `releases.signature.create` stays `optional` for its unkeyed API contract.
- A router built without an orchestrator still runs the Notes Page unkeyed
  code (`createPageUnkeyed`, the Project Create Note `legacy`). `createApp`
  always builds an orchestrator, so production never reaches it.
- Keyed Save as preset accepts and ignores a top-level `watermarkId`, as the
  removed unkeyed route did; it is outside the fingerprint.
- Without script only the standalone New Page creates among required
  creations; every other required creation answers 428 (ID-12.1a–c). The
  deferred, unkeyed cover-upload Book creation and enabled Project category
  Add retain their existing behavior.
- Cover-upload Book creation and the enabled Project category Add stay
  deferred and unkeyed until filesystem staging can be bound to the
  completion transaction ("Deferred filesystem-backed operations" above).

**Classified baseline failures.** ID-11b and ID-12 introduced none. The
pre-existing failures they observed are already in the ID-06 and ID-07 lists:
`release-social-prep-http` 1 and `release-social-prep-display-http` 1;
`processing-preset-client` 8 and `settings-tags-http` 2 (ID-12.1b);
`books-http` (`projects.project_type` seeding; 6 at ID-12.1c against 7 at
ID-07) and the `project-asset-categories-http` "established dialog
description" (ID-12.1c).

**Evidence record.** The consolidated local, ignored record
`test-results/milestone-iv-verification.txt` covers ID-06, ID-07, ID-11b and
ID-12.

### Application logging

Application logging is a process/application-context concern, not a service-local
one. The context creates one `applicationLogger` and the composition root
injects that identity into the services and routers that record it. Callers
supply only a bounded, domain-relevant event. Services do not construct loggers
of their own.

*(MR-2-WP9; accepted, uncommitted.)* Core owns the log
(`native/creatorcrate-native/src/persistence/logs.rs` with `safe.rs` and
`export.rs`; the operations in `src/observations.rs`). The logger
([`application-logger.js`](src/services/application-logger.js)) shapes and
redacts an event, so that nothing sensitive leaves the process, and asks for it
to be appended; Core checks and redacts it again and decides.

- **Two ways in.** What the application observes has no request behind it and
  therefore an internal class of its own, apart from that of
  [release notifications](#release-notifications): `observation_append` and
  `observation_prune`, which are no `Action` and are refused with an authority.
  Neither names a statement, a table or a limit, and an event called
  `logging.cleared` clears nothing. Reading, exporting and clearing the log are
  an operator's requests like any other.
- **Bounded and never waiting.** The logger has at most four operations under
  way and no queue. A fifth, or one Core cannot take, is dropped before it is
  copied, and counted: the console tells how many and why, one line a reason
  and minute. A logging call returns at once. `record()` alone tells whether the
  event was committed, for a Book import's answer.
- **Generation.** The logger is bound to the generation of the database served.
  Core refuses an operation that names another inside the transaction that would
  write. Work that records later than it observes takes the logger
  `captured()` then.
- **Health.** `GET /health` asks Core the parameterless `health_read`, without a
  session. Maintenance is told without asking, and is looked at again after the
  answer, so that an overlapping Restore is never reported as ready.

A log has a **level** — `debug`, `info`, `warn`, `error`, or `fatal` —
and a separate **kind**: `activity` for a committed user-visible/domain
outcome and `diagnostic` for operational state or failure information.
`info` and above persist by default. `debug` persistence is controlled only
by the deployment setting `PERSIST_DEBUG_LOGS`: it defaults to `false`, and
configuration accepts `true` and `false` case-insensitively after trimming
surrounding whitespace; other values are rejected. There is no mutable UI
logging-level setting.

Migration 026 adds the SQLite `application_logs` table. Its optional project ID
deliberately has no foreign key, so historical records survive project deletion.
Records contain bounded structured context and are retrieved deterministically
newest first. Core keeps at most 90 days and 50,000 rows, and removes what is
beyond that in transactions of at most 2,000. The logger asks for this when an
application graph is built and, after a successfully persisted record, no more
than once per 24 hours for each binding. An auth-only rebuild keeps the binding
and therefore its eligibility; a genuine database replacement makes a new one.

Logging is observational: a failure to record must not alter primary
application behavior. Persistence failures use the logger's direct console
fallback where available; optional context gathering is likewise isolated from
the operation it describes. Critical dependency-injection boundaries, including
the final unhandled-5xx diagnostic, additionally contain a throwing injected
logger. Failures that happen before persistent logging exists, such as migration
startup failures, remain console-visible.

Privacy is an explicit boundary, not a compliance claim. The logger sends and
Core persists bounded structured context built from safe numeric IDs, aggregate counts, enums,
and (where useful) sanitized error identity/message. It intentionally excludes
credentials, authentication/token/CSRF/session/cookie values, request bodies,
raw processing options, stack traces, absolute local paths, and arbitrary
user-authored content when an ID or count suffices. The resulting viewer is an
operational/activity log, not a tamper-resistant audit system.

Settings → Logs **Export logs** is a read-only `GET /settings/logs/export`
returning one UTF-8 TXT attachment of every entry matching the level, kind,
subsystem, and time filters, across all pages. Absent filters resolve through
saved Logs defaults; an explicitly empty filter means unfiltered. Page, page
size, and auto-refresh never affect the export. Core formats and redacts the
file within one read of the database into one snapshot, and refuses it with a
controlled error above 50,000 matching entries or 20 MiB of output, before
anything is sent. Web decodes and sends one part at a time, as fast as the
client takes them, and never holds the file; at most two exports run at once. A
snapshot that expires or is lost once the answer has begun ends the download:
it is never read a second time. Text redaction is best-effort, and the file
tells readers to review it before sharing. The viewer requests it with the current filter
controls (empty values included) via fetch, saves only a `text/plain`
attachment under the server-provided filename, and shows JSON, authentication,
and network failures as status text without leaving the page.

The same logger identity survives an application-context database replacement.
It is rebound while a candidate app is built; a failed candidate restores the
previous binding. During a replacement the logger drops ordinary events and
what was under way ends before the database is closed. A restored backup runs
migrations before publication, and `backup.restored` is recorded only after the
restored app and database are active, by the holder of the maintenance before it
ends, so that record belongs to the restored database.

Clearing deletes every record and leaves one, `logging.cleared`, in the same
transaction. Appends asked for before it have ended by then, and the logger
drops events while it runs, so none from before reappears after it.

Instrumentation records committed outcomes rather than endpoint receipt:
semantic no-ops are normally silent, bulk operations use aggregate committed
counts, and cascades/internal maintenance avoid activity spam. There is no
blanket per-request, polling, or progress logging. High-value coverage spans
processing; projects and scans; assets, categories, and tags; releases;
Books, chapters, and notes; Settings, security, and authentication; backups;
and runtime diagnostics.

*(Since MR-5-WP14 Core is that owner and this service is gone; see the standing at the top.)*
The `processing-job-service` is the central owner of processing job lifecycle
entries — queued, started, succeeded, failed, cancelled, and rejected
cancellation. Recovery and resource events remain separate so they do not
duplicate the job lifecycle. Runtime diagnostics cover completed migrations,
the initial Watermark scan outcome, server readiness, requested/completed
shutdown, and the final unhandled 5xx boundary. The two of a shutdown are told on
the console alone: Core admits no job once its retirement begins, and logging
has no deadline of its own (RET-01). The initial Watermark scan is
distinct from user-triggered Watermark processing; migration failures before a
logger exists remain console-only.

*Since MR-5-WP11 (not accepted)* Core writes the outcome of the initial Watermark scan, with the same events and values, in the transaction that
records it, and says it on its own diagnostics. It may come after server readiness, since adoption goes first.

---

## 9. Filesystem and storage architecture

[`src/storage/`](src/storage/) is the boundary between domain code and the
filesystem. Its job is to make unsafe filesystem operations impossible to
express, and it deliberately **does not trust upstream validation**.

Node.js ownership of filesystem operations is current transitional behavior.
Under the core ownership boundary (§1), shared complete filesystem operations
belong to the Rust core and replace the Node.js callers as each domain
migrates; until then the Node.js storage boundary described here remains
authoritative for those callers. New core filesystem behavior is not added as
permanent Node.js ownership.

Two roots, with different ownership:

- **`PROJECTS_ROOT`** — operator media. CreatorCrate creates and manages
  project directories and their category subdirectories, but the operator is
  expected to add and edit files directly (including over SMB). Project
  directories are **flat direct children** of `PROJECTS_ROOT`, named
  `<zero-padded-id>-<slug>`. They hold artwork/content only: project and
  category business metadata lives in SQLite (see **Legacy `project.json`**
  below), so a project directory on its own is not a complete CreatorCrate
  recovery or interchange format — database backups are.
- **`APP_DATA_ROOT`** — application-owned. The SQLite database and its WAL
  sidecars, `backups/`, `previews/`, `assets/`, and the managed auth files. Only
  CreatorCrate writes here.

`managedAssetRoot` derives from `appDataRoot/assets`, never the database's
parent directory or `PROJECTS_ROOT`; the existing app-data mount persists it.
Migration 029 adds `managed_assets`: string identity, unique relative storage
key, namespace (initially `book-covers`), verified MIME type, byte size,
dimensions, SHA-256 and creation time. These records have no Project ownership.

*Since MR-4-WP8 (implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP8-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01):* the repository, the storage module and the
ingestion that the next paragraphs describe are retired. Core stages, publishes and records managed images ([Managed covers in Core](#managed-covers-in-core)), and
`managed-image-service.js` keeps the validation alone. A single record is read from Core (`managed` of `catalogue_books`). What is said of accepted images and of the
place and immutability of originals still holds; animated WebP within the managed limits is accepted.

The SQL-only managed-asset repository accepts committed metadata and provides
single-record reads and a reference check; it does not perform filesystem work.

WP7A2 adds `managed-image-service.js` and Project-independent
`storage/managed-asset-storage.js`. `app.locals.managedImageService` exposes
`createCommittedImage({ bytes, namespace: 'book-covers' })`, returning
`{ record, ownershipToken }`. Only a Buffer containing one still PNG, JPEG or
WebP is accepted: at most 10 MiB encoded, 40 million pixels, and 16,384 pixels
per axis. Sharp verifies format and fully decodes with warning failures enabled;
APNG animation control chunks are independently rejected. WebP validation walks
the complete RIFF chunk framing and zero padding, requiring exactly one still
VP8/VP8L payload with optional extended-header/alpha and metadata chunks; animation,
duplicate image payloads and nested RIFF content are rejected. Filenames and MIME
hints are not inputs to storage or validation. Original bytes are preserved.

Private writes are flushed under `assets/.staging/operation-<random>/source`.
After validation, a hard link exclusively publishes
`book-covers/<generated-uuid>/source.<png|jpg|webp>` beneath the managed root.
Directory/file collisions fail without replacement; no API modifies published
originals. Links at or below the managed root are rejected. As with existing
identity-guarded filesystem operations, the configured parent and filesystem
must be application-controlled; this is not protection against a hostile local
process racing individual filesystem calls.

**Book-cover multipart foundation (WP7D1).** `services/book-cover-multipart.js`
exports `parseBookCoverMultipart(req)` for an unread multipart request, returning
`{ fields, cover }`; `fields` is a null-prototype string map and `cover` is null
or `{ bytes: Buffer, size }`. WP7D2A/WP7D2B mount the same HTTP adapter only on
`POST /notes/books` and the numeric `POST /notes/books/:bookId` Edit endpoint
for multipart requests (not reorder, delete, or nested Book actions). Ordinary URL-encoded Book forms
and the global CSRF middleware remain unchanged.

Direct production dependency Busboy 1.6.0 streams into bounded memory: one file
named `cover`, inclusive 10 MiB file maximum, 16 text fields, 100 UTF-8 bytes per
field name, 8 KiB per field value, and 100 KiB total decoded field names plus
values (matching the existing URL-encoded parser's default overall body budget).
An additional 11 MiB wire-body ceiling bounds multipart framing, preamble and
epilogue; an 18th multipart part is rejected, including skipped parts.
Duplicate text names are rejected rather than silently overwriting
values, including `_csrf`. Busboy also bounds each part header to 16 KiB.
Only a zero-byte part with an empty or omitted filename and generic
`application/octet-stream` MIME is normalized to no cover, matching an untouched
optional browser file input. A named zero-byte file remains an upload candidate
and is rejected by the unchanged image validation. Filename and declared MIME
are otherwise discarded; WP7A remains authoritative for image eligibility.
No filesystem APIs, staging, managed ingestion or Book mutation are
used. File chunks and the final concatenation can coexist briefly (about 20 MiB
at the file maximum, plus bounded parser/request buffers).

The `middleware/book-create-multipart.js` adapter parses before the existing
global `requireCsrf` gate, sets `req.body = result.fields`, and lets that gate
validate `_csrf` against the session or auth-disabled visitor token.
The existing `X-CSRF-Token` path is also supported. Parsing is not authorization;
never exempt multipart or defer CSRF until after ingestion/mutation. Merely
adding a parser inside the current Book router is too late for native multipart
tokens because the global gate precedes that router.

Failures reject with `BookCoverMultipartError` and fixed `code`, `status` and
`message` (400 malformed/duplicate/unexpected files, 413 limits, 415 wrong type).
Adapters must serialize only those safe properties, never stack, body or bytes.
On streaming failure the helper unpipes/pauses the request, destroys its parser
and releases retained chunks; it leaves the response socket available. The
HTTP adapter sends the safe error and closes the connection for an unread
failed body rather than resuming an unbounded drain. Existing installations need
the normal `pnpm install` dependency upgrade; no migrations or native builds
are introduced by this parser.

**New Book upload orchestration (WP7D2A).** Multipart without a file is a
keyed coverless creation (`notes.book.create`). With a cover, the adapter first calls
`bookService.validateCreateBook`, reusing the service's existing normalization
without mutation. Ordinary validation errors retain the 422 hosted New Book
dialog, submitted title and errors. No file selection is restored or UI added.
After CSRF and validation, WP7A `createCommittedImage({ bytes, namespace:
'book-covers' })` completes outside any Book transaction; WP7B
`createBookWithManagedPrimaryImage` then atomically creates the Book and selects
the managed source. Existing service activity logs follow durable commit and
the destination remains `/notes/books/:id`. The shelf's New Book dialog submits
the same multipart form with `Accept: application/json` and stays on the shelf:
success returns `201` with the created Book's URL, and refusals return JSON
errors. A directly visited `/notes/books/new` keeps the native redirect.

*Since MR-4-WP8 (implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP8-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01):* the adapter validates the title,
decodes the image, stages it with Core and has `bookService.createBookWithCover` (or `updateBookWithCover`) save both in one request. A request whose client is gone
before that save gives up what it staged. Core compensates by itself, so the token, `rollbackCommitted` and `compensate` of the paragraphs below are gone. The routes answer as
before; a save whose transaction failed is told as `DATABASE_ERROR` with status 500, and one whose end is not known as unconfirmed.

If compound save fails, the operation token goes through WP7A
`rollbackCommitted` before `compensate`. A refused/uncertain cleanup stops safe
deletion and surfaces a sanitized 500 `RECOVERY_REQUIRED`, overriding ordinary
validation failures. Invalid images return a sanitized 422; parser errors keep
their fixed 400/413/415 distinctions. Logs never receive upload bytes, filenames,
paths or raw parser errors.

Parser aborts release transient buffers. Before ingestion and after it settles,
the adapter checks request abort/response destruction; a disconnected request
does not proceed to Book creation and uses guarded cleanup for its ingested
source. WP7A has no mid-decode cancellation hook, so in-flight ingestion settles
before cleanup. Once the synchronous Book transaction succeeds, disconnects
never undo the Book or source and no automatic retry occurs. Cross-context replacement protection is described under WP7D3B2 below.

**Edit Book upload orchestration (WP7D2B).** URL-encoded and multipart no-cover
updates use the unchanged `updateBook` path and hosted Edit Book 422 rerender.
With a file, `middleware/book-edit-multipart.js` preflights ordinary fields via
`validateUpdateBook`, then reuses WP7D2A's request-local ingestion/rollback helper.
WP7E must submit `expectedCoverKind=none|project_asset|managed_asset` and
`expectedCoverId` (empty/omitted for none, canonical positive integer for Project,
exact opaque string for managed). Either existing kind additionally requires
`coverReplacementConfirmed=true`; missing/false confirmation fails before ingestion.
These fields are ignored without a file. No file restoration or upload UI is added.
The expected identity is always passed to WP7B's compound
`updateBookWithManagedPrimaryImage` transaction: confirmation cannot bypass its
source-kind-and-ID check. A stale identity returns sanitized `409 STALE_SOURCE`,
rolls back Book fields, and triggers guarded WP7A rollback then compensation of
the newly ingested source. Claiming `none` cannot replace an existing cover.
Successful replacement retains the old Project asset or managed row/file.
Cleanup uncertainty returns sanitized `500 RECOVERY_REQUIRED`; disconnect handling
is shared with New Book, including no undo after durable commit. Upload controls
and replacement warning dialogs remain WP7E; active-upload tracking is shared through WP7D3A.

**Managed-upload admission (WP7D3B1).** `services/managed-upload-tracker.js`
owns one process-local singleton, exposed as `app.locals.managedUploadTracker`.
`begin()` synchronously registers an independent operation or returns `null`
while admission is closed. Handles retain `signal`, `cancel()` and idempotent
`complete()`; `activeCount` / `hasActive()` count all admitted nonterminal
multipart Book requests, including requests without a cover. Uploads remain
concurrent, with no queue.

The first maintenance middleware in `app.js` admits multipart New Book and
numeric Edit Book POSTs before `next()`, session resolution, parsing or CSRF.
The existing case-insensitive, optional-trailing-slash matching and multipart
content-type recognition are shared with the parser mounts. The request carries
one lease into New/Edit orchestration; ingestion never registers another lease.
Parser and route finally boundaries hold it through prevalidation, image work,
compound saves, rollback/compensation and asynchronous validation rendering.
Callback-based template rendering also holds ownership. Response end/terminal
handler completion releases only after all those holds settle; socket close
alone is not terminal (even router fallthrough may defer `next()`). Parser,
CSRF/auth, no-cover, validation, recovery-required and response-write failures
all use the same lifetime. Recovery artifacts do not keep settled work active.
Disconnect signals cancellation without releasing ownership. In-flight ingestion
settles before guarded cleanup; durable Book commits are never undone on disconnect.

`tryBeginMaintenance()` synchronously returns `null` if admission is closed or
any upload is active; failure changes/cancels no operations and leaves admission
open when it was open. Otherwise it closes admission and returns an opaque owner
capability with idempotent `release()` (true only for its current ownership).
A stale release cannot release a later owner. `bindMaintenanceState(state)` binds
the existing shared object's `active` property to the authority's closed state.
Legacy boolean maintenance writes remain compatible, but clearing
them cannot release token ownership. Maintenance-first uploads receive the
unchanged 503 response before parser, CSRF, prevalidation or ingestion.

**Replacement ownership (WP7D3B2).** Database/context replacement and auth
transitions reuse this same singleton. `beginReplacement()` synchronously
acquires maintenance, then runs `assertNoActiveProcessingJobs()` while upload
admission is closed. Upload or processing conflicts refuse without cancellation,
waiting, or changing live resources; only the attempted owner is released.
Capabilities are bound to the originating connection and current graph identity.

Settings acquires its owner once Core holds a prepared Restore, and keeps it
across the connection's closure, installation, attachment, awaited graph
adoption and settlement (§15). Adoption accepts the existing owner without
reacquisition; direct replacement acquires its own. Rejected candidates are
still closed, never the current live connection.

A refused or failed preparation never takes the owner. A conflict discards the
preparation and leaves the graph serving. An original that Core serves again is
adopted before release. An outcome that cannot be confirmed keeps admission
closed and refuses requests. Successful Restore activity is logged only after
adoption. Auth enable/disable
hold ownership from the existing conflict seam through session invalidation,
rebuild and rollback. Every graph retains the same tracker and active counts.

**Shutdown drain (WP7D3B3).** At shutdown entry, the same process tracker calls
`beginShutdown()` synchronously before any asynchronous gap. Admission remains
closed permanently, including after maintenance-owner release, legacy flag writes,
and graph replacement. The existing maintenance middleware refuses New/Edit
multipart requests before parsing. Shutdown stops the scan scheduler, closes Vite,
and awaits HTTP server close, then drains managed uploads and accepted processing
work before logging completion, closing the current database and exiting. The
processing drain includes planning reservations and queued or running jobs, whether
they succeed or fail. Tracker-owned promise waiters resolve on
the final lease completion (or immediately when idle), without polling or timeout.
Disconnect cancellation does not release a lease: graph-dependent cleanup must
settle first. Shutdown does not cancel uploads, undo durable commits, or delete
retained recovery artifacts. Restore remains fail-fast; no processing admission
gate is added. Cross-restart
tracking and staging recovery remain deferred.

**Managed media foundation (WP7C1).** `managed-media-service.js`, composed as
`app.locals.managedMediaService`, is independent of Project context. Its ID-only
`resolveSource(id)` returns verified owned bytes, a record snapshot and revision;
`getDerivative(id, 'thumbnail' | 'preview')` returns WebP bytes, dimensions,
revision and cache-hit status. It accepts only committed Book-cover UUID/source
keys produced by managed ingestion. Containment, non-symlink component checks,
device/inode checks around a bounded read-only descriptor read, committed size
and SHA-256, format/dimensions and full decoding gate every request, including
cache hits. The decoder never reopens the original path. The same local-writer
race limitation described above applies; the root's ancestors are trusted config.

Managed derivatives use `previews/managed-assets/<id>/<revision>/<kind>.webp`.
The revision hashes source ID/key/hash/metadata, the shared derivative version
and actual shared sizing/quality configuration. The existing preview service's
source-neutral Sharp pipeline is reused unchanged: auto-orientation, inside fit,
no enlargement, metadata stripping and WebP (thumbnail 256px/quality 80;
preview 1600px/quality 90). Source-neutral preview-cache containment/directory
and atomic-write helpers are shared. Each independently requested derivative is
atomically published, so no Project-shaped metadata or two-file pointer is needed.
Cache reads require still WebP, expected dimensions, stripped metadata and full
decode; absent/corrupt cache data is rebuilt under per-ID FIFO serialization.

Missing, unsafe, unreadable or invalid sources raise `ManagedMediaError` with
`MEDIA_UNAVAILABLE`; cache infrastructure failures use `CACHE_UNAVAILABLE`.
Neither path mutates originals, managed records or Book selections. WP7C2 serves only
`GET /managed-assets/:id/thumbnail` and `/managed-assets/:id/preview` behind the
existing application authentication boundary, with no static managed-root mount.
Routes pass only ID and fixed kind to the service and return its derivative MIME
type and bytes with `nosniff` and private revalidation caching. Source failures
return safe 404 responses; cache failures return 503, both with `no-store`. Old derivatives are rebuildable cache;
garbage collection remains deferred.

Only after publication does the service synchronously insert verified metadata
through the repository (including its default creation timestamp). Filesystem
and SQLite commits are not atomic. Failed persistence removes only operation-owned
files and directories, checked by operation-captured device/inode identity (also
shared by the staging/publication hard link). Mutable timestamps, including
fallback birth times, are not identity components; unavailable stable IDs fail
closed. Uncertain ownership or
persistence retains files and returns a sanitized `RECOVERY_REQUIRED` error.
Operation staging is cleaned on success and failure without recursive deletion.
After a later Book/database failure, call `rollbackCommitted(ownershipToken)`
on the creating image-service instance, then `compensate(ownershipToken)`.
The first step removes only that operation's still-unreferenced database record;
the second removes only its positively identified file and still refuses while
the record exists. These are separate explicit operations, not general deletion.
The SQL-only repository's `rollbackCommitted(record)` requires the exact object
returned by its own `insertCommitted`, not an ID, copied record or lookup result.
It returns false on refusal; the service reports `ROLLBACK_REFUSED` (or
`INVALID_TOKEN` for an unknown token). The delete atomically checks all original
metadata, a private creation receipt and absence of Book references.
Connection-local TEMP receipts/triggers invalidate ownership on row mutation or
replacement, even when metadata is identical, without changing migration 029.
Rollback also refuses after another connection commits: its writes cannot be
observed by the TEMP triggers. This intentionally conservative check favors
retention over uncertain cleanup. Receipts disappear when the connection closes;
tokens are not restart/recovery credentials. No synchronous SQLite transaction
is held across asynchronous image ingestion.

The ingestion/storage layer itself exposes no arbitrary filesystem or static routes;
the application serves only the authenticated fixed managed thumbnail/preview routes
described above, without statically serving `APP_DATA_ROOT`. Managed-upload admission
and request lifetime, maintenance ownership, destructive restore/database/context
adoption coordination, auth-transition conflict protection and shutdown drain are
implemented as described above. Cross-restart stale `.staging` recovery and crash-recovery
cleanup beyond current-process lifetime guarantees remain deferred. No startup sweeps
are added; committed files are never swept for being unreferenced.

`book_primary_images` retains its Book primary key and existing Project Asset
cascade foreign key, with exactly one of `asset_id` or `managed_asset_id` set.
The managed foreign key restricts deletion of referenced records. Existing
selections remain Project Asset references without moving files. Committed
managed originals may remain unreferenced: clearing a selection or deleting a
Book does not delete them. This is persistent original storage, not a rebuildable
preview cache; no garbage collection or backup archive redesign is introduced.

**Book cover domain (WP7B).** *Since MR-2-WP6C (accepted, uncommitted):* Core
decides every selection and clearing the database alone can decide, under the
same rules ([§6](#previews-covers-and-whole-books)); this service words its
answers and keeps the selections that need a file.
`book-primary-image-service` remains the single
selection authority of Web. Repository records include both nullable foreign keys and
an explicit `source: { kind: 'project_asset' | 'managed_asset', id }`; replacing
a cover always clears the other foreign key. Source-aware expected checks and
guarded clears compare both kind and ID, including an explicit `null` expectation
for no cover. Legacy Project selection, lookup and guarded-clear APIs retain
their Project-only meaning.

Managed selection accepts committed `book-covers` records with verified PNG,
JPEG or WebP MIME metadata from WP7A, without Project eligibility or tagging.
Book presentation adds `selectedSource`; `selectedAssetId` remains Project-only.
The asynchronous Book presentation boundary verifies managed sources through
`resolveSource`: available covers receive managed thumbnail/preview URLs; missing
or corrupt sources retain their selection with `source_unavailable` and no URLs.
The shared cover partial remains source-neutral; no Project identity is invented.
Notes applies Project/tag-derived NSFW classification only to Project sources.

*Since MR-4-WP8 (implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP8-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01):* the compound operation the next
paragraph describes is Core's. `book-primary-image-service.js` keeps one transaction of its own, the selection of a Krita document (until MR-4-WP9), and records the activity of a
cover that Core saved with its Book.

*Since MR-4-WP9 (implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP9-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01):* it keeps none.
It asks Core for every selection ([Krita documents in Core](#krita-documents-in-core)).

Book service's `createBookWithManagedPrimaryImage` and
`updateBookWithManagedPrimaryImage` compose validated Book writes with selection
through the existing authority's synchronous `saveBookWithManagedPrimaryImage`.
That operation owns the outer SQLite transaction; Book and cover completion logs
are emitted only after commit. It accepts no image bytes and performs no ingestion.
On failure the caller retains WP7A's ownership token and may invoke
`rollbackCommitted(token)` followed by guarded `compensate(token)`; neither
replacement nor clearing deletes a previous managed original.

The Project filesystem safety rules, all implemented in
[`project-storage.js`](src/storage/project-storage.js) and
[`asset-file.js`](src/storage/asset-file.js) and enforced at runtime:

- Relative paths only; absolute inputs are rejected outright.
- Resolved paths must remain contained under their root — checked via
  `path.relative`, not string prefixes.
- **Every existing path component is `lstat`ed and any symbolic link is
  refused**, including the final target. This closes symlink-escape attacks
  that a containment check alone would miss.
- Project directories must be direct children of `PROJECTS_ROOT`; category
  directories must be direct children of a project directory. Historical
  status-nested paths are invalid.
- Category directory slugs are re-validated at the storage boundary against
  a portable pattern (lowercase alphanumeric, hyphen-separated) with
  explicit rejection of control characters, separators, `.`/`..`, trailing
  dots, `project.json`, and Windows reserved device names — *independently
  of* the service-layer validator that already ran.
- Destinations are never silently overwritten. `ensureNoConflict` and
  case-insensitive destination preflight reject collisions before anything
  is created.
- Removal is never recursive at this layer. `removeProjectDir` verifies
  containment, ID ownership, non-symlink, and emptiness before removing.

**Identity capture and quarantine.** Where a rollback might have to delete
something, storage captures `{dev, ino}` at creation time and refuses to
remove a path whose identity no longer matches. Where a directory must be
removed safely, it is first renamed to an unpredictable sibling
(`.cc-<kind>-<pid>-<time>-<rand>`) so a concurrent actor can no longer
influence what the subsequent check-and-remove inspects. Deliberately
absent: a "restore quarantined directory" operation. Node has no portable
atomic rename-if-absent for directories, so
`restoreQuarantinedCategoryDir` **reports** why it cannot restore and mutates
nothing, rather than racing a concurrent creator. Only in the isolated native
acceptance composition (dormant in production), a category directory's
deletion is instead the native category deletion, which captures the
directory under durable admission, or establishes it absent under the same
protection, and registers the deletion itself (preference reset, row deleted,
order compacted) in one native transaction with its receipt; Node then
performs neither a filesystem step nor a catalogue write for it. A
registration that is definitively refused, or a directory found no longer
empty once captured, is closed and the directory restored by the worker,
never over another entry. In that composition every other existing-project
category mutation is the worker's too (L3; DBF-L3-WP3 as corrected by
DBF-L3-WP3-C1, accepted with the bounded DBF-L3 acceptance): the
enabled Add and the enablement are native category creations
(`category_create`), which create or accept the directory and register the
category themselves with no write transaction spanning filesystem work; the
rename, disablement, complete-set reorder, adjacent move and project browser
preference are native catalogue decisions (`category_catalogue`); and the
keyed disabled Add (`projects.asset-category.disabled.create`) is admitted and
completed by the worker's own two ledger transactions. Node keeps routing,
authentication, CSRF, ticket verification, the canonical fingerprint, the
typed request and the existing responses and activity
(`services/native-category-management.js`); the outgoing Node mutations,
`createGuarded`, directory creation, rollback and the adapter's
transaction-scoped completion are not reachable from those routes, and a
native failure never falls back to them
([NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#durable-effects-and-recovery-implementation),
"Category directory deletion" and "Existing-project category management").
An enabled Add's worker grant names its slug by digest, so slugs of any
supported length are accepted; requests the worker refuses before anything is
issued (invalid fields, a slug longer than any supported path, unreachable
project storage) are presented as definitely not saved. That composition is
not yet complete mixed-backend acceptance: native category creation does not
share physical issue authority with the outgoing Conversion (its hardcoded
originals directory), root-level asset actions and Scan, whose native
migrations receive those dependencies (user decision D2); until then only
category component and connected category qualification are in scope.

<a id="existing-project-category-management-in-core"></a>

**Existing-project category management in Core (MR-4-WP7A; implemented, uncommitted over `47a22a96`, verified by MR-4-WP7A-MAN-01 and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7a-acceptance--formal-acceptance-of-cumulative-mr-4-wp7a));
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7a--database-only-category-changes-in-core)).** The database-only half of L3 no longer depends on `createProcessing`.
- *Core in every graph.* A category's name, its disablement, the complete order, the move of one, the project's browser preference and the keyed creation of a
  disabled category. Each is one job of the kind `category_catalogue`, asked for once by
  [`category-catalogue-client.js`](src/native/category-catalogue-client.js) under the request's own authority and CSRF evidence, and presented by
  `createNativeCategoryManagement`. There is nothing to fall back to.
- *Node's until MR-4-WP7B* ([below](#directories-of-categories-in-core)): an enabled Add, an enablement and a deletion, through `project-asset-category-service.js` and counted by the scan fence. L2 and L3-D1
  stayed dormant: `createNativeCategoryDirectories` was composed only with `createProcessing`.
- *What it holds up.* Nothing. These changes touch no file, so, as before, they neither take nor ask the project's coordination: a scan, a Conversion, an asset
  action or a directory's creation goes on beside them, and none of them is refused or waits. A physical action beside such work is refused with 409 as before.
- *Settings of the request.* After every change Core was asked for, also one whose answer is lost, `requestSettings.refresh()` renews what the request read at
  its start, so the page or fragment that answers a change shows it (MR-2-WP4-R1-N4).
- *A lost answer* is told as unknown and never repeated. It mostly comes with the end of Core's session, where the page cannot be read either; the outcome is then told by itself.

<a id="directories-of-categories-in-core"></a>

**Directories of categories in Core (MR-4-WP7B; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP7B-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7b--directories-of-categories-in-core)).** The second step of MR-4-G1. The accepted L2 deletion and L3-D1 creation and enablement no longer
depend on `createProcessing`, which stays dormant with Archive, Watermark and EA-P2B.
- *One service.* `createNativeCategoryManagement` ([`native-category-management.js`](src/services/native-category-management.js)) is `projectAssetCategoryService` in every graph. For an enabled Add, an
  enablement and a deletion it asks Core once, by a job of the kinds `category_create` and `category_delete`
  ([`category-directory-client.js`](src/native/category-directory-client.js)), under the request's own authority and CSRF evidence. There is nothing to fall back to.
- *No filesystem work within a transaction.* Core binds the project and its ownership, admits the directory in one short transaction, changes it outside every transaction, and
  registers the category with the receipt in another. A deletion removes the directory only once that committed, and puts it back where it was refused.
- *Beside processing (Stage 5).* Core's actions on a project's files and directories hold `projectOperationCoordinator` together ([`project-hold.js`](src/native/project-hold.js)). While a Conversion, an
  archive, a watermark or a workflow prompt has the project, a directory is neither made, enabled nor deleted: 409 `category_project_busy`, at once, with Core asked for nothing. An Apply that
  arrives while Core works is refused the same way. The hold ends only once Core told the outcome or its session is over, so no Conversion can meet a directory Core is still making. It is a
  Stage 5 retirement receiver of MR-D13.
- *After a crash.* What processing left protects its paths without that hold: Core refuses a deletion, an Add and an enablement whose directory active `processing_recovery_evidence` names, itself or
  beneath it, compared as `Names::Folded`, also once an operation adopted that evidence. A Conversion's `originals` is such a name (WP3-R1-F3 (1)).
- *A scan* goes on beside each of them and is not repeated: Core protects the directory by its own record from the admission until the operation is settled, a refused one included.
- *What is not known is told so.* A lost answer, a deletion or creation that did not settle, or a connection that dropped is told as unconfirmed. The dialog then keeps what was asked for and
  says to reload the categories, and to open Recovery Details where a directory is still held. It says that a former state was restored only where the change was certainly refused.
- *What was not saved is seen (MR-4-WP7B-C1; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP7B-C1-R1) and a targeted Step 5 re-verification in Chromium, NOT accepted; since formally accepted, see MR-4-CLOSE-01).*
  One element tells each change, in Manage Categories and in Settings, Asset Categories (`tellCategoryChange`). While a change is under way or saved it is for a screen reader alone, as the control
  shows that itself. Where a change was refused, or may not have been saved, the same element becomes a banner. The control is marked as well: solid where it was refused, dashed where the outcome
  is not known. A refusal tells its reason, and for a directory that is in use or awaits recovery it names Recovery Details and Check again.

**Known defect: database writes blocked during category directory creation
(ordinary production legacy behavior).** Holding a SQLite write transaction
across the directory `mkdir` and `lstat` calls blocks every other database
writer for as long as that filesystem work takes, which on SMB storage can be
long. A retained two-connection probe shows this, for adding an enabled
category, in the ordinary production (legacy) composition; it is not
corrected there. The permanent correction is native category creation, with
filesystem work outside database write transactions, which the isolated
native composition now delivers for every migrated category route (its
scope-specific closure awaits connected qualification); no further Node.js
transaction workaround is made, and the legacy path is disclosed rather than
repaired
([NATIVE-MIGRATION-PROGRESS.md](docs/native/NATIVE-MIGRATION-PROGRESS.md#outstanding-rc-02-findings-and-receiving-packages),
Finding 1).

*Since MR-4-WP7B (implemented, uncommitted, not accepted; since formally accepted, see MR-4-CLOSE-01):* the implementation this describes is gone. No category's directory is made, looked at or removed by Node, and none
within a database transaction ([Directories of categories](#directories-of-categories-in-core)). Representative SMB hardware stays outstanding under priority H.

**Legacy `project.json`.** SQLite is the sole runtime authority for project
and project-category metadata (title, slug, description, notes, link, status,
type, category names/slugs/order/enabled state). Earlier versions also wrote a
duplicate `project.json` manifest into each project directory; CreatorCrate no
longer creates, requires, reads, validates, or rewrites it during normal
operation:

- Project creation produces the database rows, the directory tree, and the
  `.creatorcrate-owner` ownership marker (below) — never a manifest.
- Metadata updates, archiving, and project-category mutations (add, rename,
  enable/disable, reorder, delete) are database operations; only real
  directory work (creating, enabling, or deleting a category directory)
  touches the filesystem, and only that work carries filesystem
  compensation.
- A slug-changing rename proves directory ownership without any manifest,
  through the ownership witness below: the source path comes only from the
  stored `project_dir` (never from the request), `resolveProjectDir` enforces
  a direct, symlink-free child of `PROJECTS_ROOT`, the directory name must
  carry the project's unique zero-padded database ID, the source must be a
  real directory carrying the project's bound marker, and the destination
  must not exist. If the stored-path update fails after the move, the
  directory is moved back.

Manifests already on disk — valid, stale, corrupt, unsupported-version, or
naming another project ID — are ignored by normal operation; one simply moves
with its directory on rename and is never imported into SQLite. The scanner
keeps skipping `project.json` and the legacy writer's temp pattern
(`.{hex}.project.json.tmp`), so they are never indexed as assets.
[`manifest.js`](src/storage/manifest.js) retains only the legacy format's
parsing, validation, and serialization definitions. Its runtime readers are
`readLegacyManifestEvidence`, used by PM-1C1 ownership adoption (below) as
one-time upgrade evidence of a project ID, and the PM-2 legacy manifest
cleanup lifecycle (below), which removes only manifests proven to be exact
duplicates of SQLite state and retains everything else. No request path calls
this module.

**Project-directory ownership witness.** Removing the manifest also removed
its role as evidence that the directory at a stored `project_dir` is still
*that* project's directory. Its replacement is a two-part witness:

- SQLite table `project_directory_ownership` (migration 042) binds a project
  to an opaque 64-character lowercase-hex token from `crypto.randomBytes(32)`,
  with state `pending` (token persisted, marker not yet confirmed) or `bound`.
  No row means unbound. Rows cascade with their project.
  [`project-directory-ownership-repository.js`](src/data/project-directory-ownership-repository.js)
  offers only conditional, exact-(project, token) transitions: create pending
  without replacing an existing row, pending → bound, and removal of a pending
  row.
- A `.creatorcrate-owner` marker, a direct child of the project directory,
  containing exactly `creatorcrate-owner/1 <token>` plus one LF and nothing
  else — no title, slug, ID, category, status, or timestamp. It is filesystem
  ownership metadata, not a business-metadata sidecar.
  [`project-ownership-marker.js`](src/storage/project-ownership-marker.js)
  generates tokens, creates the marker exclusively (never overwriting any
  existing entry) with fsync and read-back verification, and reads it
  strictly (bounded size, regular non-symlink file only), reporting
  `missing`, `malformed`, `unsafe`, and `unreadable` distinctly so I/O
  uncertainty is never mistaken for an ownership mismatch.

The witness represents **logical** project ownership, not physical directory
identity: no inode or file ID is persisted, and a marker-preserving move or
copy of the project tree carries the same token — a legitimate same-project
rename therefore keeps a valid binding. Operations may still compare `dev/ino`
*within* one mutation for continuity; that identity is never stored.

**New projects are bound at creation.** Inside the single creation
transaction: insert the project row → generate a token and insert it as the
project's `pending` row → exclusively create the project root (an existing
directory is never adopted) → create category directories → exclusively
create the marker (read back and verified) → mark exactly that
(project, token) `bound` → store `project_dir` → commit. Because every
database write, including the pending and bound transitions, lives in that
one transaction, a failed or interrupted creation leaves no project row and no
ownership row; compensation removes only the tracked, identity-checked
artifacts this call created (category directories, its own marker, the empty
root) and never touches a marker or directory it did not create. If the
marker pathname was exposed but the marker could not be confirmed
(`RECOVERY_REQUIRED`), no filesystem compensation runs at all: the public
entry may already be foreign, so the directory stays for inspection. A crash
before commit can leave an orphan directory (with a marker whose token no row
holds) — the same orphan-directory outcome as before PM-1B, never adopted by
token presence alone.

**Ownership-sensitive operations require the witness.** An operation is
ownership-sensitive when it mutates project-root filesystem state, or reads
project-root content and then changes SQLite authority from those bytes.
[`project-directory-ownership.js`](src/services/project-directory-ownership.js)
is the one verifier: bound row + safe stored path (containment, direct child,
ID prefix, no symlinks, real directory) + marker token exactly equal to the
SQLite token. Failures are distinct, fail closed, and are never repaired
(`UNBOUND`, `PROJECT_DIRECTORY_INVALID`/`_MISSING`/`_UNREADABLE`,
`MARKER_MISSING`/`_MALFORMED`/`_UNSAFE`/`_UNREADABLE`/`_MISMATCH`,
`IDENTITY_CHANGED`). It gates:

- **Project rename** (slug change): verified before the database update,
  re-verified (same directory, same token) immediately before the rename, and
  verified again at the destination before the new `project_dir` can commit;
  a failure moves the directory back — only if the destination still holds
  the directory this operation moved and the original path is free — and
  never rewrites the marker.
- **Project deletion**: verified before quarantine and again on the
  quarantined directory (restored on mismatch), and once more before the
  irreversible recursive removal. A missing or unavailable project directory
  no longer authorizes database deletion — an offline `PROJECTS_ROOT` share
  looks the same as a deleted folder — so deletion fails closed and the
  project and its relationships survive. The only database-only deletion is a
  row with no stored `project_dir` and no ownership row.
- **Category directory work**: `add` with `enabled: true`, `setEnabled(true)`,
  and `delete`. `add` with `enabled: false`, `setEnabled(false)`,
  display-name edits, and reorder stay SQLite-only and never resolve the
  project directory.
  *Since MR-4-WP7A* the second kind, the SQLite-only one, is Core's, and still never resolves the project directory.
  *Since MR-4-WP7B (implemented, uncommitted, not accepted; since formally accepted, see MR-4-CLOSE-01)* the first kind is Core's as well. It checks the same ownership, in its records and in the directory's marker, before anything physical.

- **Asset actions**: the shared project-path preflight of
  [`asset-action-service.js`](src/services/asset-action-service.js) — rename,
  basename rename, move, batch move, copy, batch copy, delete, and batch
  delete, and queued processing Rename, which reuses the same prepared rename.
  *Since MR-4-WP4* Core proves the directory itself for the rename and the move of one asset (§9), so those are no
  longer among them.
  *Since MR-4-WP5* Core does so for every one of them, and the service named here is retired (§9).
  Move and copy remain same-project only.
- **Processing execution**: the one project preflight of
  [`asset-processing-service.js`](src/services/asset-processing-service.js),
  run under the project lock before conversion/re-encode, watermarking,
  archive generation, and workflow/prompt edits inspect, stage, publish,
  replace, move to Originals, or delete anything.
- **Auto Rename**: Preview and Apply each verify independently; Apply reuses
  its one verification across plan rebuild, revalidation, and the temporary and
  final rename phases, with existing rollback unchanged.
  *Since MR-4-WP6* Core proves the directory itself, for a review and again for its application (§11).
- **Source-derived SQLite authority**: the asset scan (§10), source
  animation/tuple/generation reconciliation
  ([`source-animation-service.js`](src/services/source-animation-service.js)),
  and KRA merged-preview eligibility when it authorizes a project or Book
  primary-image selection (`previewService.inspectKritaPreviewSource`).
  *Since MR-4-WP9* Core proves the directory for such a selection, before it reads the document and again after, and `inspectKritaPreviewSource` is gone
  ([Krita documents in Core](#krita-documents-in-core)).

**Planning is not execution authority.** Processing plans (Convert, Watermark,
Archives, Prompt Editor, Rename) verify once at the planning boundary, so
ownership errors surface early and no plan is built from a substituted root.
Nothing a plan, a Preview token, or a held coordinator lock carries is an
ownership witness: queued execution and Auto Rename Apply verify again.

**Once per logical operation, never per file.** `verifier.beginOperation()`
returns an operation-local handle that verifies each distinct project at its
initial gate and reuses that result for the rest of the operation — a batch of
N assets, one processing execution, one scan, one Preview, one Apply, one
presentation policy. A scan with unusable filesystem identity re-verifies
ownership once after traversal (§10), independent of asset count. Handles
have no TTL, live in no module or service state, and are never carried across
requests, scans, queued executions, plan/apply boundaries, or
app-context reconstruction; a later operation verifies afresh. Verification is
therefore not a hot-path sidecar: ordinary generated Thumbnail/Preview serving
does not read the marker, and source reconciliation reads it only on the rare
path where a source change or unknown animation state must be written.

Project metadata edits (title without slug change, description, notes, link,
status, type, tags), archiving, DB-only category operations, and DB-only
primary-image selection/clear remain SQLite-only and never read the marker.
The service graph shares one ownership repository across every gated service.

**Pure read-only source serving is deliberately not gated.** Original-media
HTTP serving and downloads, Social Prep downloads, read-only workflow and
dimension/metadata inspection, and the viewer's KRA eligibility *hint*
(`inspectKritaPreviewPresentation`, which never authorizes a stored selection)
add no marker read; they keep their existing safe-descriptor and containment
protections. Residual limitation: if an entire project root is substituted
before such a pure read, the read may return whatever file is at the safe
relative path inside the substituted directory. This is accepted and
documented rather than hidden behind an ownership cache or per-request marker
reads.

**SMB and external edits.** Ownership binds the project *root*, not the
artwork. Editing, adding, or removing files and category subfolders inside an
owned root is supported and keeps being detected and reconciled — the marker
does not change when artwork changes and a matching marker never implies the
source bytes are unchanged. No persistent inode/file ID is stored, so a share
remount with new inode numbers, or a project-directory rename, keeps ownership.
A transient share or marker I/O failure (`PROJECT_DIRECTORY_MISSING`,
`_UNREADABLE`, `MARKER_UNREADABLE`) fails the current operation without any
destructive reconciliation; a later retry succeeds once the share is back.
Replacing or moving an entire project directory concurrently with an
ownership-sensitive CreatorCrate operation remains outside the supported
external-edit contract.

**Error surfaces.** Asset actions, processing, and scans propagate
`ProjectOwnershipError` (HTTP 409 with a path-free message through the generic
handler). A JSON scan request maps it to 409 `PROJECT_OWNERSHIP_UNAVAILABLE`;
the form scan uses the existing `scan_error=filesystem` notice — never an
apparent empty success. Auto Rename wraps it as
`PROJECT_OWNERSHIP_UNAVAILABLE` (409) with `details.ownershipCode` and the
original error as `cause`. Background processing jobs keep their generic
job-failed presentation; the job diagnostic retains the underlying error.
Optional source-derived enrichment (a listing learning an unknown animation
state) keeps the prior safe state when ownership cannot be proven.

**Existing projects are adopted automatically (PM-1C1).** Projects that
existed before PM-1B have a `projects` row and a stored `project_dir` but no
ownership row and no marker. Until adopted, every gated operation above fails
closed with `UNBOUND` (metadata-only operations, DB-only category and
selection operations, and pure read-only serving keep working).
[`project-ownership-adoption-service.js`](src/services/project-ownership-adoption-service.js)
binds those that can be proven from existing installation evidence and
recovers interrupted marker publication; it never runs inside a SQL
migration.

- *Proof.* The only accepted legacy fact is "manifest project ID equals the
  SQLite project ID": a `project.json` that is a regular non-symlink file
  directly inside the safely resolved stored project directory (same
  containment, direct-child, ID-prefix, and no-symlink rules as the
  verifier), and that parses and validates under the established legacy
  manifest parser at a supported schema version. Every other manifest field —
  title, slug, description, notes, link, categories — may be stale and is
  ignored: nothing from the manifest is ever written into SQLite, and the
  file is never rewritten or removed. Pathname, ID prefix, directory
  contents, asset similarity, timestamps, and inode identity never prove
  ownership on their own. The manifest is one-time upgrade evidence only:
  once a project is bound, rename, deletion, asset actions, scans,
  categories, and processing never consult it, and the lifecycle never
  revisits a bound project, so no `project.json` is read for it again.
- *Restart-safe binding.* Establish proof → persist a `pending` token →
  exclusively create the marker (read back and verified) → mark exactly that
  (project, token) `bound`. Each project's step runs synchronously, so no
  scan or request interleaves with it. A crash before the pending commit
  leaves nothing; after it, the next run re-establishes proof before
  publishing the marker; after a durable marker, the next run completes the
  binding; a partial marker is reported `malformed` and left untouched.
- *Existing markers are never replaced.* No row + matching manifest + valid
  marker: the marker's token is adopted (pending → re-verify → bound) — the
  case of an older database restored beside newer project files. No row +
  malformed/unsafe marker, or a marker token already bound elsewhere: left
  unbound. `pending X` + marker `X`: bound without re-reading the manifest
  (the random token only this protocol writes, at the safely resolved stored
  path, is the proof). `pending X` + no marker: published only after
  re-establishing legacy proof. `pending X` + marker `Y` or a
  malformed/unsafe marker: left pending. `bound` + missing, different,
  malformed, or unsafe marker: never repaired. A project with no stored
  `project_dir` needs no binding and is left DB-only.
- *Classification.* Every project is classified as bound, not-required
  (DB-only), `retryable` (could not currently inspect), or
  `recovery-required` (definitively unprovable or conflicting, with a
  path-free reason). `getProjectStatus(projectId)`, `listUnresolved()`, and
  `readiness()` expose this for diagnostics; explicit recovery (PM-1C2A,
  below) reads and clears it.
- *Durable progress.* One bounded `app_meta` record
  (`project_ownership.adoption.v1`: phase, committed cursor, fixed upper
  bound, outcome counts) drives the one-time pass over SQLite projects —
  archived included, never directory enumeration — in stable ID order up to
  the maximum ID captured at its start; projects created later bind
  themselves at creation. Each unresolved project has one small `app_meta`
  row (`project_ownership.adoption.v1.project.<id>`: status and reason);
  bound and DB-only projects have none. The pass is complete once every
  project up to the bound is classified, not when every project is bound.
- *SMB.* An unavailable `PROJECTS_ROOT`, a missing project directory, and any
  I/O or permission failure reading the directory, marker, or manifest (or
  writing the marker) are uncertainty, never evidence: nothing is created or
  overwritten, the current unbound/pending/bound state is kept, the project
  is `retryable`, and the pass moves on, so one offline project never blocks
  the rest. Retryable projects (and unclassified pending rows) are retried on
  a bounded backoff timer (1 min doubling to 30 min, unref'd), on `signal()`,
  and on every startup. `recovery-required` projects stay quiet: they are not
  re-read until explicit operator recovery (below).
- *Startup.* After migrations the application context calls `prepare()`
  (lifecycle record) and `signal()` (background pass) before the
  generated-image rebuild and publication lifecycles, and again on every
  database adoption (a restored database predating PM-1C1 starts its own
  pass); replacement maintenance pauses it with the other background runners.
  The automatic scan scheduler waits for an in-flight adoption run and skips
  project scans for a cycle while the one-time pass is incomplete; afterwards
  it scans normally and each still-unresolved project fails closed alone. The
  verifier reads the ownership row per operation, so a newly bound project's
  next scan or mutation works without a restart.

**Explicit operator recovery (PM-1C2A, backend only).** Projects PM-1C1
leaves `recovery-required` — missing, unsafe, malformed, unsupported, or
mismatched legacy manifests; malformed or conflicting markers; pending rows
without proof or with a conflicting marker; bound rows whose marker is
missing, different, or malformed — and bound projects whose marker a PM-1B
gate later finds missing or wrong, can be recovered by an explicit operator
request through
[`project-ownership-recovery-service.js`](src/services/project-ownership-recovery-service.js).
The operator attests that the directory already stored for the project is
that project's directory; that attestation replaces PM-1C1's legacy proof,
and on success the SQLite row is `bound` to token X and the marker carries X.

- *Explicit only.* Nothing calls it automatically — not scan, rename,
  delete, edit, processing, reconciliation, startup, or retry timers. The
  only entry point is `POST /projects/:id/ownership-recovery` (auth + CSRF
  through the application-wide middleware); `GET` on the same path returns
  the status. The operator UI (PM-1C2B) is a Project Detail notice plus
  dialog ([`project-ownership-recovery.js`](src/static/client/project-ownership-recovery.js)):
  the notice is rendered only from SQLite state (`getAttentionHint`: the
  adoption classification and ownership row, never the marker), so browsing
  a project costs no ownership-marker I/O; the marker-reading `GET` runs only
  when the operator opens the dialog or presses "Check again", and the `POST`
  only after the shared confirmation dialog, carrying the displayed
  `statusVersion` and never retried automatically. A bound project whose
  marker later vanished has no durable signal, so it gets no notice; the
  gated operation reports it.
- *Stored path only.* Recovery considers only `projects.project_dir`,
  resolved under the same safe-path rules as PM-1B/PM-1C1 (shared
  `inspectStoredProjectDirectory`). An invalid or unsafe stored path is
  refused, never "fixed"; `project_dir` is never changed and no other path
  can be supplied. Relocation is a separate future design.
- *Token choice.* Existing bound token, else existing pending token, else a
  valid marker token no row holds, else a fresh token. A marker token held by
  another project (bound or pending) is never taken: recovery refuses
  (`marker-token-in-use`) and touches neither project's row nor the marker.
  A symlinked or non-regular marker is refused (`marker-unsafe`).
- *Plans.* no row + no marker: pending → exclusive create → bind.
  no row + free valid marker X: pending X → re-verify → bind (marker never
  rewritten). pending X + X: re-verify → bind. pending X + none: create X →
  bind. bound X + none: create X (row already bound). A malformed or
  different (free) marker: *replacement* — the entry is fingerprinted,
  atomically renamed to a random `.creatorcrate-owner.quarantine-*` sibling,
  proven to be the inspected entry (else restored without clobbering), the
  new marker is created exclusively (an entry that appears meanwhile is never
  overwritten), and the quarantined file is removed only after the binding
  committed. Before publication, failure removes this attempt's own pending
  row (exact project/token/state) and restores the old marker. A new marker
  whose pathname was exposed but never confirmed is left in place with the
  quarantine (`marker-write-remnant`); after
  publication the attempt rolls forward (pending X + marker X, completable on
  retry), keeping the old marker quarantined as evidence. SQLite is never
  `bound` to a token whose marker is not in place.
- *Consistency.* No transaction spans filesystem I/O; each SQLite step is one
  conditional statement on exact (project, token, state). The attempt runs
  synchronously under the project's operation lock. A confirmation must carry
  the opaque `statusVersion` of the status the operator saw (a hash of the
  row, marker content fingerprint, and plan — no token, path, or inode); any
  change in between is refused as stale.
- *SMB.* An unavailable root, a missing project directory, or an I/O or
  permission failure at any step is "retry later": the attempt fails, the
  prior state and classification are kept, and nothing becomes a permanent
  conflict. Filesystem identity (dev/ino, where reported) is used only within
  one attempt and never persisted; content fingerprints cover shares that
  report no file ID. Projects PM-1C1 still owns (retryable, not yet reached
  by the pass, unclassified pending) are reported as retry-later, not offered
  for recovery.
- *After success.* The project's adoption classification is cleared. PM-1B
  gates read the row and marker per operation, so the next scan or mutation
  verifies the new marker normally — no restart, no scanner bypass, and no
  scan inside recovery. Business metadata stays SQLite-authoritative: no
  `project.json` is read, written, or imported.

The scanner never indexes the marker (root-level dotfiles are skipped), and
asset rename, move, and copy refuse to place an asset at the project-root
marker name.

**Since MR-4-WP2 adoption, operator recovery and manifest cleanup are CreatorCrate Core's
(implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP2-R1 and MR-4-WP2-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user; supersedes, in the three descriptions around this paragraph, where the work is
done and which modules do it).** The proofs, the order of the steps, the reasons, the `app_meta` keys and
their form, the log events, the HTTP contract and what is never touched are as described there. The Node
services and repositories named there, `manifest.js` and `legacy-manifest-cleanup.js` are gone, and so are
`readiness()`, `getProjectStatus()`, `listUnresolved()` and `dryRun()`, which had no caller. Core's part is
`native/creatorcrate-native/src/ownership/` with `persistence/ownership.rs`.

- *Two background lifecycles* (`ownership/background.rs`; MR-4-G3). They run in the serving session itself, on
  the model of the automatic recovery, and answer to no request: there is no new class of request. They start
  with the session and are not the adoption of legacy recovery records, which stays dormant under
  `--production`. One run at a time, of both together, goes from project to project as a background job of the
  engine: records read in short snapshots, storage looked at with no database connection open, then one short
  transaction of the write owner that records the step and logs it. With the two attempts of the automatic
  recovery that is at most three of the engine's four workers, so storage that never answers cannot take the
  last one. Web no longer prepares, signals, pauses, stops or awaits anything of it.
- *Bounds.* Which projects are left is the database's to tell. The process remembers one value of fixed size
  (168 bytes with its generation, asserted at compile time to be at most 256) beside its one thread's stack of
  256 KiB, outside the resource ledger (provisional, RS-01). A run reserves 11,796,480 bytes of `Structures`
  when it begins and gives way at once if they are not there.
- *Generation.* A run belongs to the database generation it began in, confirmed by every read and every
  transaction. While a Restore is prepared, installed or not yet adopted none is entered, and one under way
  stops between two projects. The restored database's own record decides where both begin again. Retirement
  ends the schedule within the one deadline; what an interruption leaves is one of the states adoption
  completes.
- *The scan gate.* `eligible_projects` tells no project, and says so, until the served database holds a
  finished adoption record. The scheduler then skips the cycle as before (`ownership-adoption-pending`). It
  does not wait for a run under way any more: the next interval asks again.
- *Cleanup and other work.* A project is left for later (`project-busy`) while a job of Core runs under its
  grant. Work Node still carries out under its own coordinator is not visible to Core. Immediately before a
  removal the project's row, categories, binding and note are read again and must be unchanged, the marker
  must still match, and the directory must still be the one that is open.
- *The page's notice* is a record of the `workspace` read of `GET /projects/:id`, from the same snapshot as the
  rest of the page and from SQLite alone.
- *Operator recovery.* `GET /projects/:id/ownership-recovery` is the catalogue read `ownership_recovery` under
  the request's own authority, without CSRF evidence. It waits for the projects' storage, so it is served with
  the Backup reads, on at most one of the two read threads. The `POST` is one `project_ownership_recovery`
  job, whose submission and authorization each need the request's CSRF evidence. `statusVersion` stays
  opaque; one shown before an update of Core is refused as stale. A note that sound ownership contradicts is
  retired by a job of the session, as a read writes nothing. Web keeps its coordinator around the `POST` and
  refuses at once beside its own work (503, `project-busy`) until Stage 5
  ([src/native/project-ownership-client.js](src/native/project-ownership-client.js)).
- *Stricter than before.* A manifest JavaScript accepted but Core's JSON reader does not (a lone surrogate, a
  number beyond a double, nesting beyond 128 levels) proves nothing and is kept: the project is left for an
  operator. A stored directory is one plain name; a spelling that only resolves to one is refused.

**Creating, changing and deleting a project (MR-4-WP3; implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP3-R1 and MR-4-WP3-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp3--physical-project-lifecycle-in-core)).** CreatorCrate Core alone does all three
(`native/creatorcrate-native/src/projects.rs` with `projects/storage.rs` and `projects/recovery.rs`, and
`persistence/projects.rs`), for one `project_lifecycle` job that stands under the request's own authority and CSRF
evidence. Web asks through [`project-client.js`](src/native/project-client.js) and has no implementation of its own.

- *Storage and the database cannot change at once.* Each operation records what it is about to do, does it, and records
  in one short transaction that it is done, together with everything the application may see of it. No transaction and
  no database connection is open while storage is asked for anything. The record is an ordinary native operation under
  a root label of its own (`project-directories`) with paths relative to the projects root. It does not refer to the
  project, so it exists before the project does and after it is gone, and needs no change of the schema.
- *Creation.* `projects.id` is `AUTOINCREMENT`, so a row that is inserted and deleted in one transaction reserves its id
  for good, and no other connection ever sees it. The directory is made whole under a private name
  (`.cc-creating-<hex>`: marker, then the enabled default categories), and moved to its canonical name, which must be
  free. Only then do the project's row, tags, categories, browser preference, ownership and activity appear, in one
  transaction. An id whose creation failed is not used again.
- *Change.* A change that keeps the directory's name is one transaction. It takes no authority over the project's files,
  waits for none, and is not refused beside other work. Otherwise the directory is moved and the record follows with
  everything that was submitted, or the directory moves back. The id, the ownership token, the marker and an old
  `project.json` stay as they are.
- *Deletion.* The directory is moved to `.cc-quarantine-<hex>`, the project is deleted, and what was moved is removed.
  Core tells what it established, from the records of the database generation it ran in: not found; failed, with the
  directory where it was; deleted; deleted with a part of the directory left; neither deleted nor put back; or
  unknown. The routes look nothing up before or after it. The activity of a deletion is logged once nothing is left.
- *Authority.* A directory moves only while no running job has the project's grant or a claim in it, claimed at once
  or refused with 409, and only while nothing recorded protects a path in it: an unsettled native item, active
  `processing_recovery_evidence`, or another operation of this kind. Its marker must hold the project's token
  immediately before it moves. Nothing is ever replaced. Cleanup of old manifests takes the same claim.
- *Interruption.* An operation nobody owns was interrupted. The first background run of a session resolves it before it
  looks at any project (adoption, above): a creation without its project is taken away, unless something else was put
  into the directory; a moved directory whose project records the old name goes back there; a deleted project's
  directory is removed further. A record that a Restore brought back takes nothing away.
- *What watches a project* (`persistence::holds`) goes by its id and by paths inside its directory, so a move
  changes nothing for it.
- *Transitional guard.* Operations Node still carries out itself hold the project coordinator (§11), which Core does not
  see. Web therefore refuses a move or a deletion at once with 409 `PROJECT_BUSY` while one is active, and an Apply of
  processing while a move or deletion is under way. Core first refuses a change that would move the directory, having
  done nothing, and Web asks again holding the coordinator, so that a change of the record alone never meets the guard.
  It is a Stage 5 retirement receiver of MR-D13, with those of MR-4-G1, MR-4-WP1 and MR-4-WP2.

**Renaming and moving one asset (MR-4-WP4; implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP4-R1 and MR-4-WP4-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp4--single-asset-physical-actions-in-core)).** CreatorCrate Core alone renames an asset's file,
with or without its extension, and moves it into a category's directory or the project's own
(`native/creatorcrate-native/src/assets.rs` with `assets/storage.rs` and `assets/recovery.rs`, and
`persistence/assets.rs`), for one `asset_change` job that stands under the request's own authority and CSRF evidence.
Web asks through [`asset-action-client.js`](src/native/asset-action-client.js) and has no implementation of its own.
Until MR-4-WP5 the move, copy and deletion of several assets and the renames of a queued Rename stayed in Node.

- *Order.* The change is decided from the records on a read-only connection; the project's directory is proven its own
  and both names are looked at; then one short transaction decides it again and records the movement, the file moves,
  and a second transaction decides it once more and registers it. That one commits the asset's new location, the
  receipt of the operation and the activity together. No transaction is open while storage is asked for anything. The asset
  keeps its id, so releases, primary images, tags and notes that refer to it stay as they are.
- *What it holds up.* Nothing but its own two names. It takes no project's grant and claims the two names at once or is
  refused with 409; only work on the whole directory, such as renaming the project, excludes it. From its admission on, an
  ordinary `native_operations` row (label `Asset change`, one `move` item) protects both names, compared without regard to
  case, from scans, processing and other changes. A change is refused with `NATIVE_PATH_PENDING` where a pending
  native item or active `processing_recovery_evidence` meets either name, above or beneath it. Changes of other files of
  the project go on beside it.
- *Nothing is replaced.* The kernel or the share itself refuses to rename onto a name that is taken. Storage without such
  a rename (a Windows folder bound into a container) is given a second name for the file, which it refuses where the name is
  taken, and only then loses the first. After every movement both names are looked at; nothing is inferred from an answer.
- *What fails.* If the change cannot be registered, the file goes back and nothing has changed. If it cannot go back, the
  request is told that recovery is required, and both names stay protected.
- *Interruption.* An operation nobody owns was interrupted. The automatic recovery of the session, or "Check again",
  finds the file by its number, or its size and time: under its new name the change is registered as it was asked for, or,
  where it is allowed no more, the file goes back; under its old one, or both, it keeps the old one alone; under neither, nothing
  is protected any more and a scan tells what is there. Storage that does not answer ends nothing. Nothing of an archived
  project is acted on.
- *Transitional guard.* All actions of Core's on a project's assets hold the project coordinator (§11) together, so they go on
  beside each other, while an operation Node still carries out itself refuses them at once with 409 `PROJECT_BUSY` and is
  refused by them. It is a Stage 5 retirement receiver of MR-D13, with those of MR-4-G1, MR-4-WP1, MR-4-WP2 and MR-4-WP3.
- *No directory of its own.* There is no action on a subdirectory of a project apart from its categories: a move only ever goes into
  a directory that is there, and makes none.

**Several assets at once, and the queued Rename (MR-4-WP5; implemented, uncommitted over `47a22a96`, corrected by [MR-4-WP5-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5-c1--review-rendered-verification-and-correction-of-mr-4-wp5), and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5-acceptance--formal-acceptance-of-cumulative-mr-4-wp5));
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5--batch-asset-actions-and-the-queued-rename-in-core)).** Core alone moves, copies and deletes selected assets, and
plans and carries out the queued Rename (`assets/batch.rs`, `assets/recovery/batch.rs` and
`persistence/assets/batch.rs`), as further operations of the same `asset_change` job. Web asks through
[`asset-action-client.js`](src/native/asset-action-client.js);
[`asset-rename-planner.js`](src/services/asset-rename-planner.js) only presents the plan Core made. `asset-action-service.js` is retired.

- *Whole or not at all.* Every file is looked at first. One transaction decides and records all of it, the files go their steps
  in slices, and one transaction registers all of it with its receipt and activity. Where a step or the registration fails, the files
  go back from the last step to the first. Only where one cannot go back is the request told that recovery is required.
  No transaction is open while storage is asked for anything.
- *What stands aside.* The files of a deletion wait in a private directory of the operation, hidden directly in the project's,
  until the transaction that deletes their assets is committed. Only then do they go for good. A copy is written whole there from the
  file that was looked at, which is opened without following a link, and gets its name only where that is free.
- *A queued Rename in order.* A name is given only once the file that had it is out of the way. Where files are to have each other's names,
  one of them steps aside into the private directory and comes back last. The assets keep their ids.
- *A deletion as it was reviewed.* The state each asset was reviewed in and the protection of published Releases are decided
  in the transaction that records the deletion, and again in the one that deletes the assets. The tokens are those of
  [`asset-delete-review.js`](src/services/asset-delete-review.js).
- *What it holds up.* The names it concerns, claimed at once or refused with 409, never the project. Scans, single changes and other
  batches of the same project go on beside it. One batch names at most 30,000 assets.
- *Interruption.* What was not registered is taken back, a page at a time. A deletion whose assets are deleted is finished. As with one asset,
  nothing of an archived project is acted on. A copy that cannot be taken away stays pending, with what it is recognized by, until storage lets it
  go. One that was changed meanwhile is kept.
- *A private directory that stays* *(MR-5-WP3, accepted)*. Where every file is back and only the directory cannot be taken away, nothing is
  protected and the operation stays open. The session tries three times; the next session or "Check again" tries again. It is never told as resolved before.
- *A file with two names.* It is recognized as one that was given its second name by this process only where the storage says it has at least two
  names. One name that answers to two spellings, as on storage that disregards case, is never taken away.
- *Guard.* Move, copy and delete hold the coordinator together with Core's other actions. The queued Rename does not take it, because
  the processing job it belongs to already holds it.

**Auto Rename (MR-4-WP6; implemented, uncommitted over `47a22a96`, verified by MR-4-WP6-MAN-01 and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6-acceptance--formal-acceptance-of-cumulative-mr-4-wp6));
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6--auto-rename-in-core)).** The renaming itself is one more batch of the kind above, with its order of names, its
private directory, its taking back and its recovery. What comes before it, the review, is described with
[Category Auto Rename](#category-auto-rename) (§11).

**Legacy manifest cleanup (PM-2).**
[`legacy-manifest-cleanup-service.js`](src/services/legacy-manifest-cleanup-service.js)
is a background maintenance lifecycle that removes historical `project.json`
files only when it can prove they are obsolete duplicates. "SQLite is
authoritative now" is never, on its own, a reason to delete; anything
ambiguous is retained and reported. There is no guarantee that every historical
manifest is removed.

- *Targets.* Only three exact name families directly in a project root:
  `project.json`, the legacy writer's temp file `.<12 hex>.project.json.tmp`,
  and the lifecycle's own interrupted-removal quarantine
  `.project.json.cleanup-<time>-<18 hex>`. Nothing is found by pattern
  matching on `*.json`: arbitrary user JSON (including lookalike names such as
  `project.json.bak` or a nested `project.json`), Book exports,
  processing-preset exports, auth files, and all `APP_DATA_ROOT` files —
  generated-image `current.json`, revision `meta.json`, managed media — are
  never inspected. Generated/publication JSON is retained on purpose; the
  generated-image publication design depends on it.
- *Ownership first.* A project is considered only when its
  `project_directory_ownership` row is `bound`, PM-1C1/PM-1C2 hold no
  adoption classification for it (not pending, retryable, or
  recovery-required), its stored directory passes the canonical path rules,
  and its `.creatorcrate-owner` marker matches the SQLite token. Otherwise it
  is `ownership-not-ready` and reconsidered on later runs. The lifecycle also
  waits for PM-1C1's one-time adoption pass, and each project step runs
  synchronously under the project's operation lock, so it never interleaves
  with a scan, a mutation, or explicit recovery of that project.
- *Proof of redundancy.* The file must be a regular non-symlink file of at
  most 1 MiB, strict UTF-8, parse and validate as a schema-3 legacy manifest,
  name this project's ID, and match what the legacy serializer
  (`serializeManifest`) would produce for the current SQLite row and its
  project-owned categories (`describeLegacyManifestDivergence`): the exact
  serializer key set; equal `id`, `title`, `slug`, `description`, `notes`,
  `patreonUrl`, `createdAt`; every category's name, slug, order, and enabled
  flag, in order; `tags: []` and `thumbnail: null` exactly as the old
  placeholders (they never represented modern tags or primary images). The one
  tolerance is `updatedAt`, which may be *older* than the row's value in the
  same exact format: the legacy writer never rewrote the manifest for
  status/type/archive changes that still bumped `updated_at`, and never read
  that field back. A newer or differently formatted value is divergent.
- *Retained, never overwritten, imported, or deleted:* divergent manifests
  (old title, description, notes, category labels/order, non-placeholder tags
  or thumbnail, unexpected fields), malformed or unsupported ones, ones naming
  another project, symlinks and non-regular entries, oversized files, temp
  files whose contents differ from current state (for example a partially
  written temp), and interrupted-removal quarantines that are not proven
  duplicates (kept where they are, never guessed back into place). A divergent
  file may be the only copy of that historical metadata. Manifests in
  directories with no SQLite project are never touched: the lifecycle is
  driven by SQLite projects, never by enumerating `PROJECTS_ROOT`.
- *Race-safe removal.* Removal is never "compare, then unlink the path". The
  proven entry is renamed to an unpredictable sibling quarantine name, the
  moved entry is re-read and must match the inspected content fingerprint
  (size + SHA-256) and, where the filesystem reports a non-zero file ID, the
  same operation-local dev/ino; only then is the quarantine unlinked.
  Ownership is re-verified immediately before the rename. A replacement that
  appeared in between is put back without clobbering (link(2), else an
  exclusive-create copy) and judged on its own merits in a later run; if it
  cannot be put back it stays in quarantine rather than being deleted. A zero
  file ID (SMB) is "unknown", never continuity proof, so the fingerprint
  decides. File IDs are never persisted.
- *SMB and retries.* An unavailable root, EIO, a permission failure, a file
  that changed while it was read, or a busy project leaves every file in
  place, classifies the project `retryable`, and the pass continues with the
  next project. Retryable and not-ready projects are revisited with a bounded,
  non-busy backoff (1 min doubling to 30 min), on `signal()`, and on every
  startup. Nothing in normal operation waits for cleanup.
- *State (`app_meta`, no migration).* `legacy_manifest_cleanup.v1` holds the
  one-time pass's phase, committed cursor over project IDs, fixed upper bound
  (projects created later never get a manifest), and cumulative counts
  (`removed`, `tempRemoved`, `noManifest`, `notRequired`).
  `legacy_manifest_cleanup.v1.project.<id>` exists only for projects with
  something to report: `retryable`, `ownership-not-ready`, or terminal
  `retained`, each with short reason codes (for example `manifest-divergent`,
  `temp-malformed`, `marker-unavailable`) — never paths or manifest content.
  After the pass completes, only retryable/not-ready projects are revisited;
  removed and retained projects are never re-read. The whole pass restarts
  idempotently if its record is lost or untrusted (for example a restored
  database). Rows of deleted projects are pruned.
- *Visibility.* Diagnostic log events (`projects.legacy_manifest.removed`,
  `.unresolved`, `.cleanup_pass_completed` with the counts) and the service's
  `readiness()` report removed, absent, retained (divergent / invalid /
  unsafe), retryable, and not-ready totals without manifest contents.
  `dryRun()` classifies every project (`would-remove`, `retain-divergent`,
  `retain-invalid`, `retain-unsafe`, `retry`, `ownership-not-ready`,
  `no-manifest`, `not-required`) with the same predicate, deleting and
  writing nothing; it is a service capability with no UI or CLI.

Removing a manifest changes no SQLite state, marker, asset, release,
category, Book reference, or primary image. Project directories remain
artwork only and are still not a complete application backup: database
backups are.

---

## 10. Asset scanning

*Current standing (MR-3-WP2; implemented, uncommitted, awaiting independent review (MR-3-WP2-R1) and Step 5 rendered and manual verification, not accepted):* every scan a request asks for
is carried out by CreatorCrate Core (["Native scan"](#native-scan) at the end of this section). That is the
manual scan, the refresh after Apply and the rescan of Recovery Details. What follows describes
`asset-scanner.js`, which only the automatic scan scheduler still uses, until MR-3-WP3. The rules of what
is indexed, how it is classified and how generated comics are treated hold for both.

*Current standing (MR-3-WP3; implemented, uncommitted, awaiting independent review (MR-3-WP3-R1) and Step 5 verification, NOT accepted):* the automatic scans are Core's too
(["Native scan"](#native-scan)). Nothing in `src/` calls `asset-scanner.js` any more; it stays until MR-3-WP4 retires it.
MR-3-WP2 with MR-3-WP2-C1 is formally accepted WITH ASSIGNED RECEIVERS, uncommitted.

*Current standing (MR-3-WP4; implemented and qualified, uncommitted, awaiting independent review (MR-3-WP4-R1), NOT accepted):* the Node scanner is
retired. `asset-scanner.js`, `reconcileScannedAssets` and what only they used no longer exist, and the link to
the file below is historical. Every scan is a `project_scan` job of CreatorCrate Core (["Native scan"](#native-scan)). The text up to
there tells how the retired scanner worked. Of it, these rules hold for Core's scan as well: what is indexed and
skipped, the proof of the directory before the traversal and the one constant check after it, the abort on
permission and I/O errors, classification, generated comics, missing files and `source_generation`. The project's
coordinator lock does not: a scan and other work of a project never refuse each other. MR-3-WP3 with MR-3-WP3-C1 is
formally accepted WITH ASSIGNED RECEIVERS, uncommitted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-wp3-acceptance--formal-acceptance-of-mr-3-wp3-with-mr-3-wp3-c1)); so are MR-3-WP1 and MR-3-WP2
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-wp4--retirement-of-the-node-scanner-and-stage-3-qualification)).
*Subsequent standing (MR-3-CLOSE-01; supersedes "awaiting independent review (MR-3-WP4-R1)" and "NOT accepted" of
this section):* MR-3-WP4 and cumulative Stage 3 are formally accepted WITH ASSIGNED RECEIVERS, uncommitted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-close-01--formal-stage-3-acceptance-and-documentation-closeout)).

[`asset-scanner.js`](src/services/asset-scanner.js) turns "what is on disk"
into "what the database says exists". It is the mechanism that makes the
filesystem authoritative.

`scanProjectAssets(projectId)` runs entirely inside the project's
coordinator lock (§11), covering project validation, directory traversal,
and the reconciliation transaction as one protected region — so a rename or
a processing run can never begin between traversal and reconciliation.

This whole-scan coordination is current transitional behavior, not a target
invariant: under the concurrency contract (§1) a Scan neither refuses nor
holds up other operations, and other operations do not refuse a Scan.
Scanning moves to the Rust core under the foundation-first roadmap
(priority F; formerly RC-09).

Inside the lock:

1. Load the current project and verify its root through the canonical
   ownership verifier (§9): bound row, safe stored path, real non-symlink
   directory, matching `.creatorcrate-owner` token. Traversal uses only the
   verifier-returned path. Any ownership failure — unbound, mismatch, missing
   or malformed marker, an unreadable marker, a missing root, an unavailable
   share — aborts here, so the project is never reconciled as empty, another
   project's files are never imported, and source generations and automatic
   primary selection never move on unverified content.
2. Walk it recursively, collecting **relative paths and metadata only** —
   no absolute path is ever stored. Skips legacy CreatorCrate sidecars
   (`project.json` and its temp form), OS junk, generic ZIP and 7Z archives, root-level
   dotfiles (including the `.creatorcrate-owner` ownership marker), hidden
   directories, and symlinks of any kind.
3. **Abort on permission or I/O errors.** This is the critical invariant: a
   traversal that cannot see the whole tree must not reconcile, because a
   partial snapshot would mark real files as missing.
   Before reconciling, the scanner establishes root continuity. When the
   operation-local filesystem identity is trustworthy, it compares the
   directory identity after traversal; a change aborts with
   `IDENTITY_CHANGED`. A zero, unavailable, non-numeric, or numerically unsafe
   file ID is never positive continuity proof. On such filesystems (including
   SMB shares without usable IDs), the scanner instead repeats canonical
   ownership verification once after traversal: the SQLite binding, stored
   path, and ownership marker must still match. This adds constant work per
   scan, regardless of asset count. A substituted root is rejected before
   reconciliation, with either `IDENTITY_CHANGED` or an ownership-verification
   error such as `MARKER_MISMATCH`, depending on the branch. Reconciliation
   never uses a root whose continuity cannot be established. Child files
   appearing, changing, or disappearing during the walk keep their existing
   semantics.
4. Load the project's categories once and classify every discovered path
   against them (both enabled and disabled, so disabled-category files still
   classify correctly).
5. Hand the **complete snapshot** to `reconcileScannedAssets` for a single
   atomic transaction: insert new paths, restore and update existing ones,
   and mark undiscovered paths missing. No database transaction is held
   while walking the directory. With native recovery composed (dormant), a
   path an unsettled native operation protects is left as recorded. The
   protection is read before the walk and again inside this transaction,
   which is then IMMEDIATE: native work may begin or settle during a walk, so
   the project coordination alone does not keep the two apart. A scan
   requested by native recovery exempts only the items it names, validated at
   both moments, and reconciles nothing if they changed.
6. Optionally apply automatic primary-image selection, which is fail-closed:
   any non-automatic (or unrecognized) provenance on an existing primary
   image is treated as manual and left alone.

Normal project asset scanning discovers CBZ, CBR and CB7 comic assets with
case-insensitive extension matching and the same directory-based category
classification as other assets. Generic ZIP and 7Z archives remain excluded;
generic RAR files may be indexed but are not classified as comics.
[`asset-metadata.js`](src/services/asset-metadata.js) classifies comics by
extension alone, so previously indexed CBR files with generic
`application/octet-stream` MIME metadata are recognized before a rescan
repairs that metadata. Comic classification grants no image-only or
video-only processing eligibility. Archive validation and page reading belong
to the comic media backend, not ordinary asset scanning. Comics never enter the
ordinary-image sources or slideshows; the shared viewer has a separate comic
reader source (§16).

Supported CreatorCrate-generated CBZ, CBR and CB7 comics enter the ordinary
asset catalogue through normal scanning, even when `generated_artifacts`
already records the path. Catalogue visibility grants no automated replacement
authority: artifact provenance, project ownership, destination identity and
stored-hash checks remain authoritative. Publication atomically synchronizes
source metadata and advances the source generation of an already indexed
generated comic in the artifact update's database transaction. This is not
an atomic filesystem/database operation: existing staged publication,
identity proofs and rollback own file safety. Discovery preserves the
artifact's ownership/provenance and the catalogue row's stable ID; the row
does not become another generated-output owner. Other new generated-artifact
paths remain excluded, using the processing planner's platform path key.
Existing asset rows at artifact-owned paths still reconcile normally, including
missing/restored state. Generated-artifact retention and cleanup remain
separate from asset reconciliation.

Assets are soft-deleted: a vanished file is marked *missing*, not removed,
so that a temporarily unmounted share or a moved file does not destroy tags,
release membership, or notes. Only Remove Missing Assets, which a person
confirms, deletes such records.

Each asset row also carries an application-controlled `source_generation`
(migration 040; existing and new rows start at 0). It is the durable
disambiguator for logically different source-file instances when the persisted
path/size/mtime tuple alone cannot tell them apart. It only increments, and
only when CreatorCrate establishes a new source instance: a scan observing a
changed size/mtime (or a known animation state flipping), a missing row being
restored (so a returning file never regains an old immutable revision merely
because its tuple matches), an in-app rewrite of the file (prompt edits,
conversion re-encode, watermark replacement, a copy/upsert over a changed or
missing row), and a request-time reconciliation after a descriptor/path
identity check proved the file was replaced — including the same-size,
same-mtime case. Unchanged scans, path-derived repairs, removal alone, and
first-time animation classification leave it unchanged. Platform
inode/file-index identities are used only transiently by those checks and are
never persisted.

---

<a id="native-scan"></a>
**Native scan (MR-3-WP1; implemented, uncommitted, not accepted, and not connected: everything above
still describes the scanner in use).** Core has a `project_scan` job that indexes the same files by
the same rules (`native/creatorcrate-native/src/scan/`, `persistence/scan.rs`). It differs in how it
stays correct beside other work:

- It takes no project coordination. A project's scans take turns in a lane of their own, and at least
  one worker always stays free of scans.
- Paths protected by an unsettled native operation or by processing recovery evidence, when the scan
  begins, when it reconciles or in between, are left as recorded.
- A recorded file is marked missing, restored or taken for another source only if a second look, at a
  moment when no other connection changed the database, found it so. Otherwise its row is left to the
  next scan. This is what covers processing evidence, which is deleted once its mutation is resolved.
- The traversal holds no database connection. One transaction of the write owner reconciles the
  catalogue, chooses the automatic primary image and records the scan.
- What it holds is reserved before it is allocated, at most 32 MiB, or the scan ends with nothing
  changed ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-wp1--native-core-project-scan-engine)).

**Connection (MR-3-WP2; implemented, uncommitted, awaiting independent review (MR-3-WP2-R1) and Step 5 rendered and manual verification, not accepted; supersedes "not
connected" above for every scan but the scheduled one).**

- [`scan-client.js`](src/native/scan-client.js) is the one client of these scans, built with every graph.
  It reads no file and no database. Each scan is one job under the request's own authority and CSRF
  evidence, and its record is released however it ended.
- `POST /projects/:id/scan` and `/scan/manual` keep their answers. They take no project coordination,
  so no scan is refused or held up for other work of its project, and none refuses it. Core alone logs
  `project.scan.completed`. What a scan can fail with is told in the application's own words; a scan
  that needs more memory than there is says so and changes nothing.
- A rescan native recovery asks for names the job that retained its request. Core exempts, scans and says
  what it established of every requested path, and exactly that is settled
  ([`recovery.js`](src/native/recovery.js)). Rescans of a project take turns with its other scans, and no
  other work is a reason to refuse one, except a decision under way about the same operation.
- [`stage4-scan-fence.js`](src/native/stage4-scan-fence.js) stands between a scan and the file actions Node
  still carries out itself (rename, move, copy, delete, Auto Rename, project and category directories),
  which record nothing Core could protect their files by. An action never waits. A scan is asked for
  only once none of its project is under way, a wait in Node that holds nothing of Core's and that a
  maintenance, the shutdown or the end of the request ends at once. A scan an action took place in is
  repeated once, before anything is settled from it. The fence is transitional and goes with Stage 4.
- *A project that is renamed while it is scanned (MR-4-WP3; implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP3-R1 and MR-4-WP3-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user).*
  Creating, renaming and deleting a project are no actions of this fence any more. A scan has the directory itself
  open, so a move does not disturb it: it goes on under the name the project's record gives it now, once that is
  confirmed to be the same directory. While the move is not recorded yet, the scan waits for that alone and holds
  nothing meanwhile. A move whose operation was interrupted is not waited for. A scan that meets a deletion ends as the
  project does.
- *An asset that is renamed or moved while its project is scanned (MR-4-WP4; implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP4-R1 and MR-4-WP4-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user).*
  Renaming and moving one asset is no action of this fence any more: Core protects both names of the file from a scan
  itself, for as long as the change is under way, and a scan under way is told of them. The fence still counts the move, copy and
  deletion of several assets, the queued Rename, Auto Rename and the project's categories.
- *Several assets while their project is scanned (MR-4-WP5; implemented, uncommitted over `47a22a96`, corrected by [MR-4-WP5-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5-c1--review-rendered-verification-and-correction-of-mr-4-wp5), and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp5-acceptance--formal-acceptance-of-cumulative-mr-4-wp5))).*
  Moving, copying and deleting several assets and the queued Rename are no actions of this fence any more, for the same reason.
  It counts Auto Rename and the project's categories alone.
- *Auto Rename while its project is scanned (MR-4-WP6; implemented, uncommitted over `47a22a96`, verified by MR-4-WP6-MAN-01 and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6-acceptance--formal-acceptance-of-cumulative-mr-4-wp6))).*
  It is no action of this fence any more either. The fence, whose module is unchanged, counts the project's categories alone, until MR-4-WP7 and MR-4-WP10.
- *Changes of a category's record while its project is scanned (MR-4-WP7A; implemented, uncommitted over `47a22a96`, verified by MR-4-WP7A-MAN-01 and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp7a-acceptance--formal-acceptance-of-cumulative-mr-4-wp7a))).*
  A new name, a disablement, the order, the preference and the creation of a disabled category touch no file. No scan is repeated for them, and they are not counted, as they were not before.
  What the fence counts is unchanged: `add`, `setEnabled` and `delete`, of which only what makes or deletes a directory is left in Node, until MR-4-WP7B and MR-4-WP10.
- *A category's directory while its project is scanned (MR-4-WP7B; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP7B-R1) and Step 5 rendered and manual verification, NOT accepted; since formally accepted, see MR-4-CLOSE-01).*
  Creating, enabling and deleting one are no actions of this fence any more, for the same reason as the others. Nothing is left that it counts, so no scan waits or is repeated for it. Its module is
  unchanged, and goes with MR-4-WP10.
- *No fence any more (MR-4-WP10; implemented, uncommitted over `47a22a96`, awaiting independent review (MR-4-WP10-R1), Step 6 consolidation, the final cumulative review (Step 7) and the formal acceptance of Stage 4 by the user, NOT accepted; since formally accepted, see MR-4-CLOSE-01).*
  `stage4-scan-fence.js`, which the entries above speak of, is removed. A scan is asked for once, whatever is done to the project's files meanwhile, and Web neither waits nor repeats it. What a scan
  must not misread is protected by records alone: those of Core's operations, and `processing_recovery_evidence` for processing, which is still Node's. **So whatever changes a project's files in Node has
  to record that first.** The scheduler ends the scans on a timer when a maintenance or the shutdown begins; a manual scan is then asked of Core like every other action
  ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp10--retirement-of-the-scan-fence-and-cumulative-qualification-of-stage-4)).
- *Known limit (MR-3-WP2-N1).* A file renamed while a scan traverses keeps its asset, but its old name can
  be left behind as a missing asset row.
- *Corrected by MR-3-WP2-C1 (implemented, uncommitted, awaiting the consolidated independent review MR-3-WP2-C1-R1, NOT accepted;
  supersedes the known limit above, pending that review).* Core records a file without a row from its one
  observation only while neither the project's rows nor the records of protection changed since the scan
  began. Otherwise a second look has to find the file still there. Rows that change after the files were
  compared with them send the scan back to compare them again, at most twice and without another
  traversal; what is unconfirmed then is left to the next scan
  ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-wp2-c1--second-look-at-new-files)).
  *Subsequent standing (MR-3-WP3):* formally accepted by the user together with MR-3-WP2; the known limit is closed.
- *The application's own scans (MR-3-WP3; implemented, uncommitted, awaiting independent review (MR-3-WP3-R1) and Step 5 verification, NOT accepted).* No request stands behind the automatic scans, so
  Core offers them a closed class of requests apart from every authorized one
  ([`scheduled.rs`](native/creatorcrate-native/src/scan/scheduled.rs)): the active projects in their order, the scan
  of one of them, and the recording of the two times Settings shows. It takes no authority, path, setting or
  reconciliation, and no request reaches it. Every request names the database generation of its graph and is
  refused in another. A project that is being scanned is passed over instead of queued again
  ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-wp3--scheduled-scans-through-core)).
  *Subsequent standing (MR-3-WP4):* MR-3-WP3 with its correction MR-3-WP3-C1 is formally accepted WITH ASSIGNED
  RECEIVERS, uncommitted ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-wp3-acceptance--formal-acceptance-of-mr-3-wp3-with-mr-3-wp3-c1)).
- *The only scan (MR-3-WP4; implemented and qualified, uncommitted, awaiting independent review (MR-3-WP4-R1), NOT accepted).* With the Node scanner retired,
  "the scanner in use" above no longer exists, and neither does a second reader of the protection a scan
  respects: `src/native/pending-paths.js` serves the file actions, processing and previews that Node still
  carries out.
  *Subsequent standing (MR-3-CLOSE-01):* MR-3-WP4 and cumulative Stage 3 are formally accepted WITH ASSIGNED
  RECEIVERS, uncommitted. That closes the last limit MR-1-WP4 had left to the scan, a hold that begins and ends
  within one traversal. The fence above stays until Stage 4, the class of scheduled scans until Stage 6
  ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-3-close-01--formal-stage-3-acceptance-and-documentation-closeout)).
  *What a preview read of a source (MR-5-WP4; not accepted):* the two writes of
  [`source-animation-service.js`](src/services/source-animation-service.js) no longer go through that module. Each is one statement that
  carries the condition itself: no unsettled operation protects the path, a directory above it or anything beneath it, with
  names compared as Core compares them, beyond ASCII (`cc_paths_overlap` of [`db.js`](src/db.js)).

## 11. Processing invariants

Asset processing (format conversion, watermarking, archive generation,
ComfyUI workflow-prompt editing, and explicit selected-file Rename) is the most invariant-dense part of the
system. The rules below hold across all of it.

### Serialization

*(Gone since MR-5-WP14, with every caller; see the standing at the top.)*
[`project-operation-coordinator.js`](src/services/project-operation-coordinator.js)
is a **process-local, per-project mutual exclusion primitive**. One instance
is created per application context and shared by the scanner, the asset
action service, the processing service, and Auto Rename — which is precisely
what makes a scan and a mutation mutually exclusive for one project.
*Since MR-3-WP2 (not accepted):* of the scans, only the scheduled one still takes it; those of Core do
not (§10).
*Since MR-3-WP3 (accepted, uncommitted) and MR-3-WP4 (not accepted):* no scan takes it, and the scanner is gone.
*Since (MR-3-CLOSE-01):* MR-3-WP4 is formally accepted too, with cumulative Stage 3; uncommitted.
The fence of [`stage4-scan-fence.js`](src/native/stage4-scan-fence.js) stands between a scan and these actions until Stage 4.
*Since MR-4-WP10 (not accepted; since formally accepted, see MR-4-CLOSE-01):* that module is gone; the actions are Core's, and a scan is kept from misreading them by what they record (§10).

Its deliberate limitations are part of the contract: it is not distributed
and does not persist across process restarts. The synchronous `run()` path
remains fail-fast: a same-project conflict is rejected immediately with
`PROJECT_OPERATION_IN_PROGRESS`. The asynchronous `runAsync()` path instead
queues same-project callbacks FIFO; a rejected callback does not prevent the
next queued callback from running. Different projects still proceed
independently. A project remains active until its asynchronous queue drains,
and synchronous callers release it in `finally`.

**Status: current transitional behavior.** The project-wide synchronous
refusal and asynchronous FIFO waiting above describe the running legacy
implementation; they are not target requirements. They conflict with the
concurrency contract (§1): while a processing job holds its project, same-
project Scan, asset actions and Auto Rename are refused and other same-
project jobs wait. These restrictions remain until their correction or native
replacement milestones retire them. A new caller of the coordinator
introduces a refusal or a wait and therefore needs the justification and
explicit user approval required by §1.

### Background processing jobs

The job-long `runAsync()` ownership in this subsection is the same current
transitional behavior as the Serialization status above. The queued-only
cancellation contract is preserved as a target contract.

Processing Apply validates the request and resolves its concrete asset scope,
then submits an in-memory job rather than waiting for the mutation to finish.
It returns HTTP `202 Accepted` with an opaque job ID. The process-local
processing-job service schedules each job through `runAsync()` and exposes a
snapshot lifecycle of `queued`, `running`, `succeeded`, `failed`, or
`cancelled`, plus coarse `{ completed, total }` progress once the work is
running. Only `queued` jobs are cancellable; a running job always runs to its
existing completion or failure path. The job service is also the sole owner of the correlated application-log lifecycle: it records queued, started, succeeded, failed, queued-cancelled, and running-cancellation-rejected events through the context-scoped logger. Route and lower-level processing services do not duplicate those entries; log-sink failures cannot change a job result.

The Apply route captures the planner's concrete ordered asset IDs and normalized
options in the job closure. Capability-gated already-coordinated executors then
run inside the job service's existing `runAsync()` owner; they must not reacquire
the same project lock. Rename follows this seam through the asset action service,
so its private locked primitive remains unavailable to ordinary callers.

The browser polls `GET /processing/jobs/:id` for status and may request
`POST /processing/jobs/:id/cancel` while the job is queued. This is HTTP
polling, not SSE or WebSockets. Queued and running jobs also block backup
maintenance and application-context database or auth replacement (current
behavior; the observable Restore and maintenance policy under the
concurrency contract is a deferred decision for the current system, while the
approved but unimplemented native lifecycle target decides it in
L4-DEC-MAINTENANCE and L4-DEC-WORKSPACE, see
[NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md#approved-l4-lifecycle-target-dbf-l4)). The job
registry is intentionally in-memory and restart-volatile. Terminal jobs are
retained for up to five minutes, with at most 100 terminal completions kept;
queued and running jobs are never retention-eviction candidates, and the
oldest terminal completions are evicted first when the cap is exceeded. An
expired or evicted job is no longer available from the status endpoint and
returns the existing job-not-found `404` condition. The client treats that as
permanent: it stops polling, clears its active/busy state, and reports that
the processing result is no longer available. Other transient polling errors
remain retryable.

### Bounded staging concurrency

Processing is **not fully serial anymore**. The application context owns one
shared [`processing-concurrency-service.js`](src/services/processing-concurrency-service.js)
limiter for all processing operations, including concurrent batches from
different projects. Its default capacity is `availableParallelism()`, clamped
to a minimum of 1 and a maximum of 4; every batch draws from that same
application-wide capacity rather than creating an independent pool.

Ordinary-image thumbnail/preview generation shares this admission boundary. The
preview service acquires one permit (`run`) only after it holds the per-asset
generation lock and has confirmed generation is still needed, and holds it
for the whole staged attempt, including selective reuse copies and the bounded
second attempt. Target authority is rechecked after the permit is granted and
before any source read. Fresh cache reads and prior-policy fallbacks never
take a permit, so cold browser previews, Book export's current-preview request,
and rebuild generation queue fairly with conversion work while cached browsing
stays outside the queue. The pool is not reentrant: no caller may hold a
permit while calling into preview generation. Lock order is always per-asset
lock, then processing permit. Comic generation uses that same pool; warm
comic reads retain archive-source admission without a generation permit (§12).

Only selected staging and preparation work is bounded concurrently. Convert
stages outputs per asset. Watermark stages per source, keeping all outputs for
one source together and in their required order. Archive staging bounds each
entry's read, render, and buffer preparation. The limiter returns results in
input order even when workers complete out of order. On a worker failure, the
failed batch drains its already-running workers before it rejects, so rollback
cannot begin while another staging worker is still mutating temporary state.

Safety-critical phases remain serial and deterministic: operation
planning/preflight; final publication; repository and result mapping where
order matters; rollback/restoration; identity-sensitive publication and
rollback checks; and final archive compression, verification, and publication.
`7z-wasm` compression remains serial on the current path. Sharp/libvips is
configured once per process before application services are constructed:
Sharp concurrency is fixed at `1`, while its cache is explicitly pinned to
the installed Sharp 0.35.3 defaults of 50 MB memory, 20 files, and 100 items.
This keeps the shared `1..4` application pool as the owner of independent
image-pipeline parallelism instead of multiplying it by another CPU-sized
libvips pool. Worker-thread/C2 behavior has not been implemented.

### Plan then apply

Apply reserves a pending submission before awaiting planner work. The processing-job service counts that reservation as active work, then transfers it synchronously to the queued job when enqueue succeeds. Validation or planning failures release the reservation, so database restore and auth-context replacement cannot slip through the planning-to-enqueue boundary.

Processing is a two-phase contract, visible in the route surface as
`.../processing/<operation>/plan` and `.../processing/<operation>/apply`.

[`asset-processing-planner.js`](src/services/asset-processing-planner.js)
produces a **read-only snapshot**: it resolves scope, inspects sources,
derives output paths, detects conflicts and intra-plan collisions, and marks
blocked items — without mutating anything and, importantly, **without taking
the project lock**. Rename accepts only an explicit selected scope plus
`options.renames`, an array containing exactly one `{ assetId, basename }`
entry per selected asset. Its planner normalizes the mapping into selected-asset
order and delegates single-file validation/destination derivation to the asset
action service's capability-gated read-only adapter. A plan is advisory by
construction.

*What a plan reads (MR-5-WP4 with MR-5-WP4-C1; implemented and corrected, uncommitted over `e566a62c`, not accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp4--what-processing-reads-the-rename-routes-and-the-sql-seam)).* Core reads all of it
for a plan but the ownership token of the directory
([`catalogue-client.js`](src/native/catalogue-client.js), two reads of `catalogue_assets`):

- `processing_scope`: the project, its categories and the assets of the scope, in one snapshot. The
  [scope service](src/services/asset-processing-scope-service.js) puts them in the submitted order, each once.
- `processing_destinations`: what is recorded at exactly the paths the plan would write to, assets and other
  generated files with their provenance, and which sources a published Release has.
- A category is processed by its whole membership (`category`), whatever a page of it sorts by or shows.

A scope that one request cannot name whole is read in several, and each is then a snapshot of its own. The
workflow metadata of an asset is found through the same client.
Execution reads the project's categories from Core when it begins, under the authority of the request that
started the job. Where Core refuses that, or cannot answer, the job fails before it changes anything.
Every other statement of execution stays with this process until its operation moves to Core.

*Rename with a native processing client (prepared by MR-5-WP4, dormant).* No deployment has one. With one, the Rename
routes stay as they are, and the job Core renames the files in (`asset_change`, `rename_batch`) is itself the job that
is polled and cancelled. Core ends such a job in order although it refused what was asked, so the client
tells by its result whether it failed. A composition that offers Rename without that job is refused when it is built.

*Convert in Core (MR-5-WP6, dormant; not accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp6--dormant-native-convert-staging-and-publication)).* No deployment uses it:
the service below still converts. Core's Convert ([`convert.rs`](native/creatorcrate-native/src/convert.rs)) differs from it in
where files are made and how they are published:

- Each source is read once and its converted image is staged in Core's own workspace of the operation, never in
  `.creatorcrate-convert-staging` in the project. Nothing is published before every selected source is converted.
- A new file is published by a hard link of its closed stage, which replaces nothing. A source converted in its
  own format is captured whole, only while it holds the bytes it was converted from, and is kept until the registration of its replacement commits.
- Size, modification time and provenance are read from the published name, and whether a GIF or WebP is animated is
  told by the renderer, so that a scan right after finds nothing to update.
- The pictures are those of the service, byte for byte. [`conversion-image.js`](src/services/conversion-image.js) renders them without
  the service's authority, as the operation `convert_render` of [`codec-adapter.js`](src/native/codec-adapter.js).

*Originals, registration and recovery of Convert in Core (MR-5-WP7, dormant; not accepted;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp7--dormant-native-convert-originals-registration-and-recovery)).* Still no deployment uses it. With it, Core's Convert
is whole, and leaves the files and catalogue rows the service below leaves:

- **Originals.** Once every image is public, originals are kept, moved into `originals` beside where they were, or deleted. Each is
  read again right before, and stays where it is unless it holds what its image was made from. One that a published release has
  refuses the whole conversion: before anything is rendered, as it is taken out, and in the registration itself.
- **All or none.** One transaction registers a conversion: rows of moved originals keep their id, tags and release attachments,
  rows of deleted ones go, a replaced source becomes a new source, and each new file gets a row. Anything that keeps it from that,
  a stop and a killed process included, takes everything back: files, folders and rows are as before.
- **Recovery** decides by the receipt of that transaction alone. With it, what is left is private and is cleaned up. Without it,
  the conversion is taken back from its records and never registered later. What a user saved over an image meanwhile stays; an original
  that cannot go back to its name is kept, protected, and tried again.
- The service keeps an empty `.creatorcrate-convert-staging` and any `originals` it made; Core makes no such staging folder, and removes
  an `originals` it made for a conversion that it takes back.

*Workflow Prompt in Core (MR-5-WP8, dormant; not accepted; [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp8--dormant-native-workflow-prompt)).*
No deployment uses it: the service below still edits prompts. To Core a prompt edit is a conversion of every selected PNG in its own place, so
it is staged, published, registered and taken back by the same code, and leaves the files and catalogue rows the service leaves:

- Each image keeps its name, its row and everything that refers to it, and becomes a new source. There is nothing to keep, move or delete:
  the original is held privately until the edit is registered, and goes back if it is not. As in the service, an image of a published release may be edited.
- All images or none. One that the rules do not change is not written, recorded or registered, and the result says why it was left alone.
- The prompt is edited by [`workflow-prompt-editor.js`](src/services/workflow-prompt-editor.js), as the operation `prompt_edit` of
  [`codec-adapter.js`](src/native/codec-adapter.js), byte for byte as in the service, for `tEXt`, `zTXt` and `iTXt`.
- Recovery records of earlier prompt edits of the service are classified and settled as before, whatever happens to native edits of the same image.

[`asset-processing-service.js`](src/services/asset-processing-service.js)
and the asset action service provide the operation executors. The processing-job
service takes the lock, and those executors **re-run authoritative preflight
from scratch** inside the already-coordinated region. A plan is never trusted as
authorization; it is a preview. Queued Rename invokes the established
single-file basename primitive in deterministic planned order. If a later item
fails, prior successful renames remain committed and the job fails; there is no
unsafe batch rename-back compensation. Category Auto Rename uses its own
signed-plan contract below rather than a Processing job.

*Since MR-4-WP5* the queued Rename is one operation of Core's (§9). It is planned and decided there, files may take each other's names,
and where an item fails the renames before it are taken back, so the job fails with nothing changed.

### Standalone archive request planning

The Archive dialog has two configuration sections: Create archives (scope and
independent entries), and Advanced options (collapsed on fresh idle openings,
run-wide replacement and per-entry base names). `client/archive-dialog.js`
owns entry identity, add/remove, conditional image controls and focus. It uses
the shared dropdown and numeric-input enhancements. Idle openings reset to
one ZIP/JPEG 80 entry; active-job openings retain configuration and status.
`+ archive` adds a fresh ZIP/JPEG 80 entry using the Dashboard New Project
button styling; removal retains at least one entry.
Entry IDs stay stable when displayed numbers change; advanced naming groups
refer to the same IDs. JPEG and WebP qualities are stored separately, and
lossless WebP disables rather than clears its lossy quality.

`client/archive-dialog.js` collects entries in display order into
`options.archives[]`, pairing advanced names by stable entry ID. It submits only
applicable quality/lossless fields and run-wide replacement/output options;
empty naming inputs are omitted so server defaults remain authoritative.
`static/processing.js` uses the shared Preview/Apply/job polling and result
lifecycle. Archive previews are guarded by a revision, request identity and
current payload comparison; configuration and source-selection changes invalidate
them. Apply requires the exact previewed payload, then freezes both configuration
sections until the job terminates. Running-job reopenings retain configuration and
job identity; idle openings restore defaults. Only terminal server success renders
batch results. Refresh assets and its retry use the shared GET-only refresh path.
An unreadable or missing Apply acknowledgement retains a locked, uncertain
submission rather than permitting a duplicate POST. The current API has no job
lookup without the returned job ID, so the user must inspect outputs and recovery
details before reloading. Other operations retain their existing submission paths.

The Archive processing endpoints accept either the existing flat options or
`options.archives`, a nonempty array of independent configurations. Each entry
has required `archiveFormat` (`zip`, `7z`, `cbz`, `cb7`) and `imageFormat`
(`jpeg`, `webp`, `png`), plus optional `setName`, `prefix`, `baseName`, `quality`,
and `lossless`. Entry fields are closed: run-wide controls belong outside the
array. `outputDirectory` is project-relative and `replaceExistingArchives`
defaults to false; source scope remains in the request's separate `scope`.
Explicit entries cannot be combined with any legacy generation/naming fields.
Directory normalization is idempotent, including repeated leading `./`
segments; leading dots in directory names are preserved.

`setName`, trimmed when nonempty, overrides prefix/base naming. ZIP/7Z default
to empty prefix and base `archive`; CBZ/CB7 default to prefix `archive_` and the
project slug as base. A supplied `baseName` overrides that fallback. Names and
prefixes are safe filename components. JPEG quality defaults to 80 for ZIP/7Z
and 85 for CBZ/CB7; WebP defaults to 90. Explicit qualities must be integers
from 1 through 100. PNG rejects quality. Only WebP accepts boolean `lossless`
(default false); its quality is still validated when supplied, but does not
affect the lossless filename.

Destinations retain the existing `_jpg_qN` and `_webp_qN` conventions, adding
`_png` and `_webp_lossless` suffixes. The requested archive format determines
the file extension; CBZ uses the ZIP container and CB7 the 7z container. Members
retain source-relative directories with converted extensions. Plans and all four
containers retain source order, including submitted selected-asset order. The
shared bundled 7z writer adds encoded images individually: existing compressed
blocks are copied before each new member, avoiding 7z's name sorting within a
new batch. This uses one compressed block per image and repeated archive copying
rather than solid compression across images. Signature and extracted-content
validation still run after creation. Extracted directory traversal may group
interleaved paths; archive-index listing determines stored member order.
Converted member names are compared case-insensitively on every host, including
their source-relative directories, so extraction cannot overwrite another member
on a case-insensitive filesystem. The planner rejects unsafe or colliding members
and duplicate destinations, using the platform path-key convention plus real
paths and available exact filesystem identities for existing destination aliases.
Existing generated artifact provenance, replacement authorization, and project containment checks
still apply. No destination is silently renamed.
Filesystem-alias conflict messages use one-based archive numbers; API
`configurationIndex` values and indexed validation fields remain zero-based.

Preview archive rows expose zero-based `configurationIndex`, `filename`,
`relativePath`, `format`, `containerFormat`, `imageFormat`, applicable `quality`
and `lossless`, plus the existing status, ownership and blocker data. Valid array
plans report `executionSupported: true`. Apply authoritatively re-plans before
enqueueing one job with every normalized configuration; the direct processing
service independently normalizes again and validates destinations under its
existing project coordination. Flat requests retain `makeArchives: true`,
`makeCbz: false` and ZIP defaults: a JPEG 80/WebP 90 pair, with optional CBZ
JPEG 85. Their names, kinds and replacement provenance remain unchanged;
the dialog's single-entry default does not change these server defaults.
There is no RAR/CBR creation capability or external RAR writer requirement.

The low-level archive writer dispatches `zip`/`cbz` to the existing ZIP writer
and `7z`/`cb7` to the bundled, round-trip-verified 7z writer; unsupported formats
are rejected. Standalone archive member rendering uses Sharp with first-frame
input and automatic orientation. It accepts JPEG and lossy WebP quality, WebP
lossless without lossy quality settings, and PNG with transparency and no quality
setting. BMP input uses the same decoded raw-pixel path as image conversion.
Archive conversion reads source bytes without rewriting or deleting the original
images; only the archive members contain the converted representations.

Standalone Archive executes every derived configuration through the same
preflight, staging, publication and recovery paths used for legacy batches.
Preflight rejects duplicate destinations and existing filesystem aliases before
staging and verifies replacement ownership for the entire batch. All archives
are staged before any publication. Descriptor-owned publication, verified
replacement backups and final batch content/identity validation precede one
SQLite transaction for all generated artifact records and committed evidence.
Uncommitted failure removes verified new outputs and restores verified prior
outputs with reconciled provenance; uncertain restoration retains evidence and
the recovery-required gate. Post-commit settlement failure retains committed
outputs and records and never invokes rollback. Progress counts each archive's
staging plus one final unit, reached only after publication, required
persistence and evidence settlement succeed.

Successful results include every output in configuration order through
`generatedPaths` and `artifacts`, with artifact IDs, paths, container formats,
quality, member counts, sizes and hashes. The client combines those results with
the submitted image settings to label each output. Archive uses the existing
job cancellation contract above: only queued jobs can be cancelled; running
generation completes or follows its failure and recovery path.

Generated archive ownership is handled during asset reconciliation (§10),
separately from retention and cleanup. Recovery cleanup accepts only ZIP, 7Z,
CBZ and CB7 archive-stage extensions in the existing private staging
namespace; public archives remain tracking-only. Identity, content proof,
lifecycle and checkpoint checks still govern cleanup authorization.

### Category Auto Rename

[`auto-rename-service.js`](src/services/auto-rename-service.js) exposes
`buildPlan(input)` and `applyPlan(projectId, planToken)`. Preview is read-only:
it validates a complete concrete category and exact asset order, optionally
with a selected subset to rename, then signs its snapshot with HMAC-SHA256.
Apply accepts the signed token, not client-proposed paths. Under the shared
project coordinator it authenticates the token, rebuilds the plan, compares the
snapshot, and rechecks category membership, database/file identity, destinations
and project-directory ownership before mutation. The signing key has the
application-context lifetime described in §4; it is not a persisted receipt.

[`assets.js`](src/routes/assets.js) owns
`POST /projects/:projectId/assets/auto-rename/preview` and `/auto-rename/apply`.
Each Preview also issues a separate attempt ID bound to its project and the
signed-token digest. Apply claims that attempt before calling the service;
the same attempt cannot run twice, even if two reviews have identical tokens.
The router keeps at most 500 attempt records in memory, with an outcome receipt
only after completion. These are bounded, context-local evidence, not durable
operation history: router rebuilds and process restarts discard them even
though the signing key survives an application-context rebuild.
`GET /projects/:projectId/assets/auto-rename/state` with
`categoryId` and optional `attempt` returns current indexed paths and that exact
attempt's state/receipt. An absent receipt proves neither failure nor success.

[`auto-rename-dialog.js`](src/static/client/auto-rename-dialog.js) mounts the
server-rendered confirmation on Project Assets. Preview shows the proposed
changes; Cancel performs no rename; Apply submits once and retires that review.
A lost/unreadable Apply response holds further Auto Rename Applies for that
project on this document, even across dialog dismissal. Check again uses only
the state GET: a matching receipt can establish committed, refused, restored or
recovery-required, while matching filenames alone cannot settle the request.
Recovery-required keeps the hold. Confirmed changes use the state-preserving
Project Assets installation contract in §16; refresh failure never repeats Apply.
Native forms retain the server-rendered Preview and redirect flow.

*Since MR-4-WP6 (implemented, uncommitted over `47a22a96`, verified by MR-4-WP6-MAN-01 and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user ([acceptance](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6-acceptance--formal-acceptance-of-cumulative-mr-4-wp6));
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp6--auto-rename-in-core))* Core reviews and applies, and `auto-rename-service.js` is retired. The routes, the attempts,
the confirmation and every rule above stay; what this section says of the service is Core's now
(`assets/numbering.rs` and `persistence/assets/numbering.rs`, asked through [`auto-rename-client.js`](src/native/auto-rename-client.js)):

- *One survey, made twice.* Preview (`plan_auto_rename`) looks at every file, numbers those that are there, lists the directories
  they lie in and compares the new names with every recorded and every listed one, regardless of case and of how Unicode composes
  them. Apply (`auto_rename`) makes the same survey again and goes on only where it has the same signature. It then claims
  the names, looks at each file once more, and is carried out as a batch (§9).
- *What is signed.* What the records say of the names (project, directory, ownership, category, the assets it has, their paths and
  presence), what each file on storage is recognized by (device, file number, size and time), and what was made of both.
  Not signed is what the records say of a file's size, time, generation and animation. The application brings that up to date
  by itself whenever it shows a file that was changed outside of it. The file itself is looked at instead, so a change of it
  after the review still refuses the review.
- *The key* is the token of the project's ownership, which is told to nobody. A signature is worth nothing for another project, owner
  or database generation, and stays good over a restart. The attempt that has to go with it does not.
- *The plan token* names the files in their order beside that signature. It is no authority: only a survey that comes to the same makes it good.
- *What is told* is what the names are made of and one byte for each file, so the review of 30,000 files fits one answer. Web writes the names out
  from the category as Core reads it, and shows them only where Core's digest of what it signed proves them the same.
- *What it holds up.* A review changes nothing and holds nothing. Its application holds what a batch does, and no project.
  Both are refused with 409 while this process itself changes files of the project.

**Known defect (FUNC03-F01; open).** The signed snapshot includes each row's
size, modification time and source generation. When a category file was
changed outside CreatorCrate and not yet rescanned, the Project Assets page's
and the confirmation dialog's own image requests reconcile that row at request
time after Preview signed it, so Apply refuses an unchanged review as no longer
current; a second review applies. It is not corrected in Node.js: the
permanent native Auto Rename and file-action migration receives it
([MS-WP2B-F01](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#ms-wp2b-f01)) and
must keep genuine stale-plan protection.
*MR-4-WP6* provides that (above) and reproduces the defect on the tree before it. The finding stays **open** until MR-4-WP6 is
reviewed, verified in Step 5 and accepted by the user.

**Closed (MS-WP2B-F01, FUNC03-F01).** The user accepted MR-4-WP6 after MR-4-WP6-R1, the rendered verification MR-4-WP6-MAN-01 and MR-4-WP6-MAN-01-R1, and
with it closed this finding ([closure](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#ms-wp2b-f01-closure)). The paragraph above describes the retired implementation.

### Stage, publish, roll back

**Status: current legacy Node.js processing.** This subsection describes how
the running Node.js mutation paths are built. Its lock, verify and
roll-back-on-every-failure shape is not a design requirement for new work;
it is superseded by the authoritative-operation, established-effect and
recovery principles at the end of
[Recovery over compensation](#recovery-over-compensation).

The current legacy mutating operations follow the same shape:

1. **Stage** — outputs are written to a staging directory inside the project
   (never to the final destination), and originals that must be moved or
   deleted are staged aside rather than removed.
2. **Verify** — staged output is inspected and, where relevant, hashed.
3. **Publish** — staged artifacts are moved into place, and the database is
   updated to match.
4. **Roll back** — on any failure, staged files are removed and staged
   originals are restored, guarded by identity checks so a rollback never
   deletes or overwrites something it did not itself create.

Rollback is **identity-verified, never blind**. `{dev, ino}` captured at
staging time is compared before any removal, and a mismatch aborts the
cleanup rather than deleting an unproven path. Generated artifacts carry a
`sha256` so a destination can be recognized as previously generated by this
operation rather than as unrelated operator content — that check is what
allows a re-run to replace its own prior output while refusing to clobber a
file it does not own.

**Known defect (FUNC03-F02; open).** On a representative SMB share, Convert's
publication of its own staged PNG or JPEG output is refused with proof
`source-changed` and rolled back (WebP outputs published). Watermark's
publication passes `pinnedOwnedSource` for its staged output and Convert's does
not, but that difference is not established as the complete cause. It is not
corrected in Node.js: the permanent native Convert and remaining processing
migration receives it
([MS-WP2B-F02](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#ms-wp2b-f02)),
investigating it before any correction.

*Closed (MR-5-CLOSE-01; [closure](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#ms-wp2b-f02-closure)).* FUNC03-F02 is closed with the formal acceptance of MR-5-WP14.
The Node.js way it concerned is gone, and Core's Convert published 28 of 28 images, in all six formats, on a live Debian 12 CIFS share.

### Recovery over compensation

Some sequences cannot be safely undone, and the codebase says so explicitly
rather than attempting a best-effort reverse. The clearest case is
[`asset-action-service.js`](src/services/asset-action-service.js): if the
physical `fs.renameSync` succeeds but a later step fails, **no rename-back is
attempted**. The destination file is left alone and the caller receives
`RECOVERY_REQUIRED`, because renaming back races with concurrent actors and
could silently overwrite a newly created file. A rescan re-indexes whatever
is actually on disk.

*Since MR-4-WP4* this holds for the move of several assets and the queued Rename alone. Core renames and moves one
asset with an operation that never replaces a file, so there the file does go back, and only one that cannot is told as
`RECOVERY_REQUIRED` (§9).

*Since MR-4-WP5* it holds for neither any more: Core puts the files of a batch back as well (§9).

The same principle governs `createCategoryDirExclusive` (never remove a
pathname whose occupant was not verified) and
`removeEmptyDirIfIdentityMatches` (an unreadable directory is never treated
as empty).

New and migrated mutating behavior belongs in the Rust core's shared
operations ([NATIVE-ARCHITECTURE.md](docs/native/NATIVE-ARCHITECTURE.md)) and
follows these principles instead of the legacy lock-verify-roll-back shape:
plan read-only; evaluate current authorization and eligibility at the actual
consequential boundary rather than holding a project or job-long lock; use
the authoritative shared operation (no-replace publication, controlled
retention, contained access) and trust its successful outcome without
repeated hashing, metadata identity proof or readback; preserve established
physical effects and committed registrations when a later nonessential step
fails; protect genuinely uncertain consequential effects with appropriate
durable evidence and leave them to recovery; and prefer a clear recovery
signal to a risky automatic undo.

---

## 12. Preview generation and media delivery

Previews are a **rebuildable derived cache** under
`APP_DATA_ROOT/previews/projects/<project-id>/<asset-id>/`. Publication is
journaled in SQLite, and the committed SQLite publication is what runtime
serving resolves (below); the derivative bytes stay on disk. Deleting the
whole preview root is always safe: the affected pairs fail byte validation and
are regenerated.

**Comic derivative sources.** Indexed CBZ, CBR (RAR4/RAR5), and CB7 assets
remain comics: they do not become ordinary images or Image Slideshow members.
Their card covers use the same Preview Service, image settings, encoder,
processing pool, derivative storage, publication journal and media routes as
ordinary generated images. The original Comic Reader is a separate consumer
of archive pages; generated covers never replace those pages.

Application construction supplies Preview Service with a lazy provider of the
graph's one Comic Media Service. Its internal
`startComicCoverSource(projectId, assetId, { signal?, deadlineMs? }, work)`
authorizes the indexed project/asset and current comic format through the
existing original-source descriptor, then safely opens the contained source
inside existing comic admission. It uses `cbz-page-reader.js` or
`cbr-cb7-page-reader.js` to inspect the canonical catalogue. A scoped, memoized
`read()` extracts original image bytes of page position 1 only when generation
needs them, never the first physical member or a later decodable page. Valid
warm hits prove the full canonical input fingerprint without reading a page. Natural path ordering, nested paths, junk exclusion,
member identity and the full catalogue remain the readers' authority. No
extracted page file or image asset is created. Solid extraction can traverse a
compressed prefix; cover generation never schedules whole-archive preparation.
An existing verified preparation may supply original bytes under a released
lease and fresh catalogue proof.

The scoped input exposes canonical page identity, lazy original `read()`,
sequential `encode(kind, policy)` and
`acceptCurrent(callback)`. It exposes no file handle or arbitrary member/path
selector. Full comic revisions bind indexed source generation, opened-file
identity and the ordered catalogue; the indexed 16-hex Reader hint and the
32-hex manifest revision are distinct from generated derivative revisions.
Before synchronous acceptance, the adapter re-lists the pinned catalogue,
checks source identity, closes the descriptor, and rechecks indexed ownership,
presence, generation, canonical format, path, lifetime and physical identity.

`image-derivative.js` is the maintained derivative encoder used by ordinary
images and supervised comic jobs. The existing disposable rendition child
validates the original first frame and invokes that encoder with server-resolved
output settings: auto-orientation, inside fit, preserved aspect ratio, no
enlargement and metadata stripping. Comic covers are static frame 0 for both
outputs; ordinary animated Preview behavior remains unchanged. The supervisor
uses the retained reader IPC channel, validates job/result identity and decoded
output, and accepts a clean-exit result arriving between child exit and channel
close. Nonzero exit, malformed/missing/duplicate results, cancellation, deadline
and shutdown still refuse; native retirement requires confirmed close.

The existing `images.thumbnail.*` and `images.preview.*` settings are
resolved separately by `project-image-settings-service.js` and
`project-image-policy.js`. Thumbnail defaults are WebP, quality 80, maximum
256px; Preview defaults are WebP, quality 90, maximum 1600px. Supported generated
formats are WebP and PNG. Thumbnail dimensions range from 64–512px and Preview
from 320–2560px; WebP quality ranges from 1–95. PNG is lossless and does not use
the WebP quality field. Comic Preview=original uses the existing non-inline
generated fallback (WebP, quality 90, maximum 1600px), never archive bytes or an
invented Original image URL. These are code defaults/ranges, not assertions
about a user's saved settings. There is no comic-specific quality setting.

Both image and comic requests resolve through `getDerivative()`,
`publishedForPresentation()` and `probeCacheEntry()` in Preview Service.
`committedPublication()` resolves the existing SQLite publication, not a second
cover cache. A valid warm comic hit proves the canonical catalogue/input,
current effective policy and graph authority, but performs no first-page read,
encode, native rendition job or generation-permit admission.

A miss uses the existing `withLock()` per-project/asset lock and
`generateAndPublish()` -> `processingPool.run()` ->
`generateAndPublishAdmitted()` lifecycle. Generation queues in the same FIFO
pool as ordinary image work before archive admission or original-byte retention;
there is no separate cover scheduler. The default shared capacity is
max(1, min(availableParallelism, 4)). Compatible comic callers coalesce under
that lock, bounded by comic admission's active plus foreground-queue capacity
(35 with defaults). Each caller retains independent deadline/cancellation and
current-source authority; one departure preserves surviving interests, while
last departure aborts the worker. Warm catalogue proof still uses the existing
archive-source admission and can refuse when that boundary is unavailable.

The operation handle separates `result` (outcome) from `retired` (confirmed
native/source cleanup and admission retirement). Preview Service captures and
awaits the exact `retired` Promise before releasing its processing permit,
including when `result` rejects. A failed source close retains its original
descriptor, admission and graph ownership; explicit maintenance/stop retries
cleanup. Unconfirmed closure remains pending rather than reporting success.
`graphAuthority.isLive()` observes the originating graph generation after
retirement: pause/stop invalidates it permanently and resume cannot revive it.
It proves graph lifetime only, not current source/policy or resource closure.
Worker-owned graph tokens are released with their interests and at worker
completion; delivered descriptors retain only their necessary generation and
caller proofs, independently of caller history.

Within `generateAndPublishAdmitted()`, `readSourceForDerivative()` obtains
the scoped canonical original; `generateDerivative()` is called directly for
ordinary images and by `comic-rendition-child.js` for admitted comic input. Both
use `projectImageGeneratedOutput()`, `encodeImageDerivative()` and
`buildDerivativePipeline()`. `findReusableDerivatives()` and
`stageReusedDerivative()` copy/validate unchanged kinds, so a one-kind policy
change does not re-encode its unchanged counterpart. Comic generation stages
the same complete Thumbnail+Preview pair described below. Its server-generated SHA-256 input fingerprint binds
a version tag,
canonical archive format, full manifest revision, page-1 entry index/path and
frame 0. Migration `047_add_generated_image_input_fingerprint.sql` adds only
nullable `source_input_fingerprint` to the existing publication table;
`meta.json` records `source.inputFingerprint`. Ordinary publications retain
NULL/absent compatibility and unchanged legacy revision identities. The same
per-asset lock, staging/pointer steps, conditional SQLite intent/finalization,
corrupt-cache repair and restore reset own these derivatives. Comic candidate
publication and intent recovery require fresh input, policy and graph authority;
an obsolete candidate is not relabelled with a current fingerprint. Rebuild
traversal includes supported present comics without changing ordinary-image
classification or legacy image backfill. Listing/scanning does not eagerly
extract every cover, and derivative files remain separate from indexed assets
and generated-artifact provenance (§10).

Both `/projects/:p/assets/:a/thumbnail` and `/projects/:p/assets/:a/preview`
serve actual PNG/WebP MIME through the normal authenticated media handlers.
`prepareDerivativeResponse()` resolves the requested derivative once, opens it
with `openDerivativeStream()`, and uses the ordinary
`derivativeCacheControl()` and `sendPreparedMediaResponse()` path. Exact
server-generated derivative revisions may receive private immutable caching
and an ETag after current authorization; absent/inexact source/policy hints
receive private revalidation. A card's `v` is only a presentation hint, not
proof or authorization. Comic requests accept only that existing `v` query;
page/member/path/policy selectors are refused. `nosniff` remains enforced.
The outer public Preview Promise performs a synchronous final authority fence before plain-value fulfillment.
Media Service repeats source/policy/publication/graph proof after stream setup;
the route repeats it immediately before synchronous header commitment. Warm
cache reuse does not bypass these fences. Source withdrawal, format/generation
change, effective pair-policy change, cancellation/deadline and graph pause/stop
refuse stale precommit success. Disconnect/refusal cleans up abandoned streams.
These checks cannot revoke bytes after HTTP streaming has already committed or
provide an immutable external filesystem snapshot.

Existing refusal bounds include 2 GiB archives, 10,000 entries, 5,000 pages,
1,024-character member paths, 64 MiB members, 4 GiB declared total output,
65,535px input edges and 100 million input pixels; CBZ also limits declared
compression ratio to 1,000. Native derivative output is limited to 32 MiB and
25 million pixels, with existing 30-second operation deadlines and confirmed
retirement ownership.
Default comic admission allows 3 active operations, 2 decoders, 32 foreground
waiters, a 15-second queue deadline and a 1,344 MiB estimated budget. Those
estimates, bounded IPC validation and Sharp limits are not an OS RSS cap or a
quota against a compromised bundled child. Oversized/invalid output is refused,
not silently encoded at lower quality. HTTP maps existing invalid/missing/stale/
unsupported/unreadable/busy outcomes to controlled 400/404/409/415/422/503 errors.

The former fixed 512px/quality-90 cover renderer, encoded-cover LRU/TTL,
independent queue/service and dedicated comic-thumbnail HTTP endpoint are
removed. Retained comic admission, preparation and native Reader/source
operations are required security/lifetime boundaries, not a duplicate cover
backend.

**Normalized publication state (the runtime authority).** Migration
`041_add_generated_image_publications.sql` adds three SQLite tables that are the
normalized runtime representation of a published pair:
`generated_image_publications` (one committed publication per asset: revision
directory basename, revision token, versions, source tuple and generation,
nullable comic source input fingerprint, and the optional legacy fields — policy fingerprint, animation, frame count, Krita
preview quality, identity version — kept `NULL` when absent rather than
defaulted), `generated_image_derivatives` (exactly one `thumbnail` and one
`preview` row: format, dimensions, byte size, optional generation identity),
and `generated_image_publication_intents` (at most one unresolved candidate per
asset: owning intent ID, candidate/staging/previous directory basenames,
expected revision). All three cascade from the owning asset through the
composite `(project_id, asset_id)` ownership key; no absolute path, URL, ETag,
or freshness result is stored. The migration only creates empty tables — it
does not scan any root or backfill.
[`generated-image-publication-repository.js`](src/data/generated-image-publication-repository.js)
validates one canonical complete snapshot, reads it with a single statement
that returns nothing unless both derivatives exist, acquires an intent without
replacing a competing owner, clears an intent only for its owning ID, and
finalizes in one transaction that verifies the owning intent and its recorded
candidate, upserts the parent, replaces both derivative rows, and deletes the
intent. An intent is writer/recovery coordination state only; it never hides
the committed snapshot.

*The index in Core (MR-5-WP9; not accepted; [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp9--generated-image-publication-in-core)). It supersedes what this
section and the next say of a repository, of synchronous transactions of this process, and of decisions that cover the index and the
lifecycle record in one transaction.* `generated-image-publication-repository.js` no longer exists. CreatorCrate Core alone reads and writes the
three tables (`native/creatorcrate-native/src/publications.rs`, `persistence/publications.rs`), with the same rules, and the Preview Service and
the lifecycle service ask it through [`generated-image-publication-client.js`](src/native/generated-image-publication-client.js). What a publication is, is written in
[`generated-image-publication.js`](src/services/generated-image-publication.js).

- *The seam.* Two internal requests, `publication_read` and `publication_change`, with a closed set of operations. They act for no web request:
  one that carries an authority is refused, and no route, browser or Helper reaches them. Each names the database generation its graph serves and
  is refused in another, where it arrives, in the snapshot and in the transaction. It is transitional and goes with Stage 6.
- *Protected sources.* Core records an intent, finalizes and installs only while no unsettled native operation protects the asset's file, a
  directory above it or something beneath it, and decides that in the transaction that writes. The Preview Service also asks before it
  generates and before it switches `current.json`. Such a request is answered as unavailable until the operation is settled; what is published
  already is served as ever, and no other work of the project holds a preview up. A protection that begins after `current.json` was switched
  leaves the candidate and its intent to recovery.
- *Two stores.* The lifecycle record is still this process's. A repair need is recorded before the intent that gives rise to it is cleared, and
  the backfill advances only past an asset whose import is settled, so an interruption between the two is only done again: an asset
  imported just before one is then counted as `alreadyPublished`.
- *Comic covers.* The acceptance that proves a comic's source stays synchronous and switches `current.json`; the finalization follows it. The
  last check of a comic derivative may not wait either, so it compares the publication with what this process, its only writer, last made it.
- *Startup.* `prepare()` no longer reads the intents; every background run does. Core being unreachable is no failure of an asset: the
  lifecycle and a rebuild are taken up again.

**Journaled publication (writer only).** The Preview Service receives this
repository from application construction (`app.js`; direct constructions bind
one to their `db`) and journals every new publication around the unchanged
filesystem steps below. After the staged set is generated, its `meta.json` is
written, the complete set is validated, and the pre-promotion source/policy
recheck passes, the normalized snapshot is built from that validated in-memory
meta (never re-read, never current row values) and an intent is committed
naming the exact candidate `r-<revision>-<rand>` directory, its staging
directory, expected revision, and the directory `current.json` named before.
Only then is staging promoted; the existing pointer-boundary recheck and the
atomic `current.json` replacement follow unchanged, and only after the pointer
names the candidate is the snapshot finalized in one synchronous transaction
(parent upsert, both derivative rows replaced, owning intent deleted). A
same-token force rebuild is therefore a distinct publication by directory.
Per-asset serialization means an intent already present for the asset is an
unresolved earlier publication: it is never overwritten or cleared, and the
new publication fails before promotion. Any failure before the pointer names
the candidate removes the operation's staging or promoted directory as before
and conditionally releases its own intent. If the pointer write fails, the
pointer is re-read: only a readable pointer naming another directory, or none,
proves the candidate unpublished. Once the pointer names the candidate — or its
outcome cannot be proven — a failure (including finalization) keeps the
candidate directory and its intent, leaves the prior committed snapshot, and is
reported as an unresolved publication rather than success; background
recovery (below) resolves it. The writer notifies the lifecycle service of
such a journal error (and of a `pending` refusal) so recovery runs in the
background; the failing request itself recovers nothing.

*The lifecycle and the rebuild in Core (MR-5-WP10; not accepted; [record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-5-wp10--generated-image-lifecycle-and-rebuild-in-core)). It supersedes
what this section and the next ones say of a lifecycle or a rebuild repository, of two stores, and of `prepare()`, `recover()`, `queueRepair()` and
`isPublicationIndexReady()` as synchronous steps.* `generated-image-publication-lifecycle-repository.js` and `generated-image-rebuild-repository.js`
no longer exist. CreatorCrate Core alone writes `images.publication_lifecycle.v1`
(`native/creatorcrate-native/src/persistence/publications/lifecycle.rs`) and `images.project_rebuild.v1` (`persistence/settings/rebuild.rs`), each in
one form, which the Settings save, the rebuild a user asks for and a Restore write as well. This process still looks at the cache, makes the images
and drives both loops, and asks for each step through
[`generated-image-publication-client.js`](src/native/generated-image-publication-client.js).

- *One transaction for each step.* An import is installed with the cursor that passes it; a candidate is given up with the repair need that causes;
  a need is settled with the rebuild that answers it. So an interrupted step was made or was not.
- *Fenced runs.* The worker's claim, checkpoint and end each name their run and are written only while it is the recorded one and its policy is the
  one in effect. A checkpoint states where the run stands, so it may be written twice. Between two steps of one image, which may not wait, the worker
  reads the policy itself and knows the run from its last question: a run replaced by another of the same policy may finish the image it is at.
- *Startup.* `recover()` and `prepare()` make work due. The first background run of either service does it, once: first the rebuild's record, then the
  lifecycle's, then an open repair, and only then does a run begin. Until that, a few milliseconds after the graph is built, a record that is none is
  still there. A failure no longer fails the start; it is tried again.
- *Readiness.* Whether an asset without a publication has none is asked of Core until the answer is yes, which then holds for the graph's life.
- *Status.* The Settings page reads the stored record as before; its form is described in
  [`generated-image-rebuild-record.js`](src/services/generated-image-rebuild-record.js).

**Publication lifecycle (backfill, intent recovery, restore, repair).**
[`generated-image-publication-lifecycle-service.js`](src/services/generated-image-publication-lifecycle-service.js)
makes the tables trustworthy before anything reads them as the runtime
authority. Its durable state is one versioned `app_meta` record,
`images.publication_lifecycle.v1`
([`generated-image-publication-lifecycle-repository.js`](src/data/generated-image-publication-lifecycle-repository.js)):
`mode` (`upgrade`, `restore`, or `reset`), `phase` (`running` or
`completed`), `cursor`, a fixed `upperBound`, per-outcome `counts`, and a
durable `repairRequired` flag. `phase: 'completed'` is the readiness signal
(`isPublicationIndexReady()`) that the one-time import or restore reset is
finished; per asset, `isAssetRecoverySettled(assetId)` is false only while
an unresolved intent for that asset still awaits recovery.

- *One-time upgrade backfill.* The first start with no record captures
  `upperBound` = the highest previewable asset ID and traverses SQLite assets
  (never cache directories) in ID order, including archived projects and
  not-present sources; orphan cache directories are never visited, and later
  assets are journaled by the writer itself. Per asset, under the per-asset
  lock, an existing committed row or intent decides it without touching the
  filesystem. Otherwise only the generation `current.json` names is
  considered (never the newest directory): the directory must be real, its
  `meta.json` must parse, name this project/asset, and hash (from its own
  recorded source/policy/generation) to the pointer revision; both
  derivatives must match `meta.json` and decode; the snapshot must normalize
  through the publication contract; and the pair must be what today's reader
  would serve for the asset's current source: fresh, or differing only by
  policy (prior-policy). Legacy-absent fields stay `NULL`, a missing source
  generation is 0, and nothing is written to asset or project rows. The
  conditional install (only while the asset has neither a committed row nor
  an intent) and the cursor/count advance are one transaction, so a crash
  never leaves the cursor past a lost import and a rerun is idempotent. Every
  other outcome (`missing`, `malformed`, `unreadable`, `invalid`,
  `incomplete`, `stale`, `unnormalizable`) records no row, advances the
  cursor so one bad entry cannot block the pass, and sets `repairRequired`.
  Once the record is `completed`, ordinary restarts do no publication JSON
  scan; only unresolved intents are inspected.
- *Targeted intent recovery.* The recovery set is the intent table
  (`listIntents()`), re-read at `prepare()` and at the start of every run;
  the cache is never enumerated to find work. Each intent is decided under
  the per-asset lock after re-checking that its `intent_id` still owns the
  asset (a live writer holds that lock from intent to finalization), and
  every write is conditional on that ID, so a newer intent is never
  finalized or cleared. By what `current.json` names: the candidate: its
  directory, `meta.json`, correspondence, and derivative pair are validated
  and the snapshot of its immutable `meta.json` is finalized through the
  repository transaction; the recorded previous directory: the candidate
  never published, so the operation's own candidate/staging directories are
  removed (never one the pointer or committed row names) and the intent is
  cleared; missing, malformed, unsafe, or naming any other directory: the
  candidate is established as unpublishable, so the intent is cleared and
  `repairRequired` set in one transaction, without touching the pointer or
  choosing a directory by existence or time. A definitively invalid or
  incomplete candidate is treated the same way. A possibly transient read
  failure retains the intent (actionable, retried on the next run) and
  blocks only that asset. The committed snapshot is never an input and is
  never deleted or invalidated: while an intent exists it remains the last
  known-good generation, and candidate uncertainty says nothing about it.
- *Restore reset.* See §15: the staged restore database has its three
  publication tables emptied and a `mode: 'restore'`, `completed`,
  `repairRequired` record written before it can replace the live database.
  A restored database is therefore never mistaken for an unfinished upgrade
  and never imports whatever the current cache holds; its assets are
  regenerated. Cache directories are left as ignored derived remnants. An
  untrusted record is handled the same way (`mode: 'reset'`) without
  deleting committed rows.
- *Repair admission.* A `repairRequired` need on a completed record is
  admitted to the existing generated-image rebuild service
  (`queueRepair()`) in the same transaction that clears the flag: an
  automatic reconcile-all run under the saved policy (marked
  `reason: 'publication-repair'`), using the approved window and shared
  processing pool unchanged. An unstarted repair or manual run already
  covers it; a started manual run defers it (the flag stays durable). No
  per-asset queue is stored: `ensureTargetGeneration` probes only the
  committed SQLite publication, so an asset without a committed row, or
  whose committed pair fails validation, is published through the journal
  (derivative reuse still allowed) and the rebuild's normal traversal is the
  repair. `requestRepair()` remains the explicit admission entry point for
  maintenance callers; request paths do not call it (below).

**Runtime authority (committed SQLite publication).** Every normal
generated-image consumer resolves the committed SQLite publication and never
inspects `current.json` or a revision-local `meta.json` — no read, open,
stat/lstat, access, or path inspection of either file, on the first request
after an ordinary restart or on any later one. The consumers are the
ordinary-image pre-lock presentation read (`getThumbnail`, `getPreview`,
including prior-policy presentation), comic worker probes after admission,
the locked serving path and its post-admission
fresh recheck, `ensureCurrentPreview` (Book export), automatic
`ensureTargetGeneration` probes, and selective derivative reuse discovery.
There is no in-memory publication cache, TTL, watcher, or pointer stat check:
each request reads SQLite.

- *One snapshot, existing rules.* One statement returns the parent row and
  both derivatives. An in-memory, parsed-meta-shaped view of that snapshot
  (the inverse of the writer's snapshot builder) feeds the existing
  freshness comparison, prior-policy eligibility, animation authority, and
  per-kind identity rules unchanged, so no second implementation exists. The
  revision directory is derived from the preview root, the IDs, and the
  validated committed `directory_name`; derivative filenames are
  `<kind>.<format>`. The committed revision must still equal the hash of its
  own recorded source/policy (the check that replaced the old pointer
  correspondence re-read), and a prior-policy pair needs its recorded
  fingerprint.
- *Actual bytes stay filesystem-validated.* Both derivative files must exist
  as regular, non-symlinked files under the preview root (complete pair); the
  requested derivative is size-, decode-, dimension-, and animation-validated
  (both, for ordinary prior-policy presentation); then the existing source proof and final
  DB/policy recheck run before the pair is served. SQLite replaces the JSON
  lookup, not byte validation, and source freshness remains request-time
  filesystem authority (source identity, source generation, animation
  classification, same-tuple replacement handling). JSON-only path checks
  are gone from this path.
- *Pending intents.* Runtime readers do not use intent rows as delivery
  authority. Ordinary-image requests keep evaluating committed generation A
  while candidate B is unresolved — during staging, promotion, delayed/failed
  finalization or recovery, even after `current.json` names B — and serve A
  without waiting on the asset lock when A passes its own checks. A request
  already holding A finishes under its own validation. If A is no longer
  servable, republication meets the unresolved intent and refuses with a
  retryable journal error (503) while recovery owns it.

  Comic requests check the shared per-asset lock before probing a publication.
  Non-force callers can join an unsealed comic worker with the same indexed
  source identity and output policy, within the caller-interest bound; this
  includes a compatible active force rebuild. They wait for that worker rather
  than immediately receiving A. Incompatible/sealed or other lock ownership
  and caller-interest limits can refuse busy (503); generation capacity uses
  the ordinary processing queue.
  An identity mismatch also aborts the obsolete comic worker. B becomes current
  only at the finalization transaction; a same-token force rebuild is distinct
  by directory name. Comic publication requires closed generation input and
  fresh source proof; each surviving caller then revalidates its canonical
  source, current policy, committed complete pair and graph authority before
  settlement, with final delivery fences still applied. Cancellation/deadline
  removes that caller; last departure aborts the worker. Failed or obsolete work
  refuses rather than guaranteeing an old-pair fallback or uninterrupted covers.
- *Missing or damaged state.* A missing committed row (a never-published
  asset, a restore reset, a deleted row) or a committed pair whose bytes are
  missing, wrong-sized, undecodable, or unsafe (including a deleted preview
  root) is regenerated on demand by the locked path through the journaling
  writer, exactly like any other absent or corrupt cache: legacy JSON is never
  read, imported, or served, nothing is synchronously backfilled or
  recovered, and the committed row is replaced only by that journaled
  publication. The publication JSON the writer itself reads and writes is
  publication activity, not runtime lookup.
- *Readiness.* Before the one-time upgrade backfill completes
  (`isPublicationIndexReady()` is false), a presentation request for an asset
  without a committed row cannot tell "not generated" from "not imported
  yet": it fails as `PreviewPublicationNotReadyError` (a controlled,
  retryable 503) without JSON fallback, generation, or repair. Rows that are
  already committed are complete snapshots and serve normally; automatic
  rebuild probes publish row-less assets through the journal. A service
  constructed without a lifecycle has no legacy cache to import and treats
  its index as ready. After an ordinary restart with a completed record, the
  first request reads SQLite directly.
- *Restore.* A restored database's empty index is never refilled from the
  surviving host cache by a request: row-less assets regenerate through the
  journal while the lifecycle's durable repair pass covers the rest.

`current.json` and each revision's `meta.json` remain the durable filesystem
publication witness and immutable generation description. They are still
written by every publication and read only by the journaling writer, explicit
intent recovery, the one-time legacy backfill, and scoped maintenance.

[`preview-cache.js`](src/storage/preview-cache.js) defines the on-disk
contract, which is an atomic-set publication scheme:

- `tmp-<rand>/` stages a **complete** set (thumbnail, preview, meta).
- Once validated, the staging directory is renamed to an immutable
  `r-<revision>-<rand>/`.
- `current.json` is then replaced atomically (temp + fsync + rename). **That
  single-file replacement is the filesystem publication event**; the runtime
  switch is the SQLite finalization that follows it. A reader sees either
  the complete prior committed pair or the complete new one — never a mixed
  set.
- Stale revision directories are harmless derived data; cleanup is deferred
  by design rather than racing readers.

Directory names are always **server-generated**; a client-supplied revision
string never influences directory or pointer identity, and no absolute host
path is written into `meta.json` or `current.json`. Freshness is decided by
comparing recorded source size/mtime plus schema and derivative-config
version markers, the asset's source generation, and the fingerprint of the
validated effective project-image policy. That same fingerprint contributes to
rendered project derivative URL revisions. The source generation is part of
the authoritative pair revision (the committed publication, `meta.json`,
`current.json`, and the public `v=` token, hence the immutable-response ETag): generation 0 adds nothing to
the token, so pre-existing revisions stay stable, while any later generation
yields a distinct revision even for an identical tuple. Metadata written
without a generation reads as generation 0 and therefore qualifies only while
the row is still at 0. A generation mismatch is a source difference: it is
never fresh, never a policy-only prior-policy fallback, and never proof for
derivative reuse. Present legacy GIF/WebP assets with unknown animation state are
inspected through the contained source descriptor when animation-sensitive
identity is needed. The result is stored on the existing asset row without
changing its source revision or asset modification timestamp. Known rows need
no source probe, and unavailable sources retain an unknown state until they can
be read. If generation finds that a known animation value disagrees with the
source, it re-inspects the contained source, conditionally updates its size,
mtime, and animation value, and retries within the existing two-attempt bound.
Incomplete GIF/WebP containers remain unknown. Metadata records each
derivative's actual format and filename;
`thumbnail.png` and `preview.png` are used only for actual PNG output. An
animated source with PNG preview selected produces `preview.webp` to preserve
animation. The generated fallback for Original selection remains WebP at
quality 90 and 1600px. Policy and source revisions are rechecked under the
asset lock before publication; a changed snapshot discards staging and retries
once. When an ordinary raster's descriptor/path identity shows the file was
replaced — after reading it, at either publication recheck, or (for a request
that queued for processing admission) against the identity pinned before
queueing while the tuple is unchanged — the row's tuple and source generation
are reconciled in one conditional update that pins the old row including its
generation, so a scan or request that won first is reloaded rather than
counted twice. The bounded retry then generates under the new revision with
reuse disabled; a replacement that cannot be reconciled, or one seen again
during the final attempt, fails safely without publishing. A same-tuple
replacement that no request observes against a pinned identity (for example
while the published pair is already fresh) is still not detected; content
hashing remains deferred. Managed Book covers retain their fixed WebP policy and revision identity.
The project media route forwards the derivative service's path and MIME.
Ordinary-image presentation requests (not `ensureCurrent` callers such as Book
export) read the published pair before taking the generation lock. A pair that
is fresh for the current source and policy authority is served as-is, exactly
as the locked path would serve it, so browsing never waits behind an in-flight
generation of that asset, including a manual force rebuild that is only
replacing it; published revision directories are immutable and the committed
SQLite publication switches only at finalization. Absent, stale,
source-mismatched, or corrupt pairs still queue on the lock. For an ordinary-image policy-only mismatch, presentation may likewise read
the prior published pair before taking the generation lock. Both files, metadata, cache schema, source
tuple, source descriptor/path identity, and animation authority must remain
valid. The service reports the pair's actual revision and `prior-policy`
state; media always sends a revalidating response without an immutable ETag
for that state, even when the request names the old revision. A cold or
source-invalid asset still uses the normal one-asset generation path. Internal
target generation uses the same staging and pointer publication path with an
explicit validated policy and an authority check immediately before
publication. Book export explicitly ensures a current generated preview.
Effective-output comparison scopes automatic rebuild work per asset, while the
thumbnail and preview remain one atomic published pair.

New generations also record versioned per-kind generation identities in
`meta.json`. They come from the shared image-policy module and cover the
effective encoder output rather than the selected presentation. Hidden WebP
quality is ignored for PNG output, an animated source with PNG selected is
identified as animated WebP, and Original keeps its fixed WebP 90/1600px
generated-fallback identity. Inside the asset lock, after each attempt's
source checks, generation re-inspects the committed SQLite publication (never
`current.json`/`meta.json`) for ordinary raster sources. Reuse requires a
complete pair on disk, a committed revision matching its own recorded
source/policy, a matching cache version, source tuple, and animation state,
plus a current-version identity for the kind. When those match, generation copies that derivative's bytes into the new
staging directory as an independent file and validates the copy like a freshly
encoded one. Only the other kind is encoded. The staged pair gets entirely new
metadata and passes the same authority and source rechecks before
`current.json` is swapped. Legacy entries without identities, Krita sources,
manual force rebuilds, and any failed copy fall back to encoding.

Image Settings saves persist an `images.project_rebuild.v1` JSON record in
`app_meta` in the same transaction as the policy change, then signal one
application-owned rebuild runner after commit. The record contains a version,
run ID, mode, target policy, phase, eligible asset count and upper ID bound,
progress counts, a bounded failure sample, and a monotonic asset-ID cursor.
The runner reads present indexed derivative sources (ordinary previewable
images and supported comics) in keyset pages;
archived projects remain eligible, while managed media is outside this query.
It keeps a bounded window of up to `B = C > 1 ? min(C - 1, 2) : 1` logical
assets in flight, where `C` is the shared processing pool's capacity (the runner only
reads `concurrency`). `B` counts every submitted asset not yet durably
checkpointed: waiting on the per-asset lock or a pool permit, generating, or
finished out of order behind an earlier unfinished asset. It never enumerates
or submits more than that, so the pool's FIFO queue never holds a project's
worth of rebuild calls. Each asset holds its own maintenance lifetime until it
settles. The runner does not acquire processing capacity itself: each asset
calls the preview service, which admits its generation through the shared
pool, so the runner never holds a permit while waiting on one. Leaving at least
one of `C` slots unsubmitted lets a cold foreground preview proceed while the
pool is otherwise idle. `B` is capped at 2 because each rebuilt asset also does
substantial synchronous cache and source-safety filesystem work on the Node
main thread; beyond two in flight that work, not Sharp, bounds throughput while
interactive requests queue behind it. Force rebuilds skip the pre-generation
cache probe whose result they would discard, and generation reads the source
asynchronously from its validated descriptor so a large or network-mounted
source does not block the event loop. The window is a submission reservation,
not priority scheduling, and
conversion, watermark, and archive work still share the same FIFO pool. At
`C = 1` the rebuild is sequential. It never holds the project-operation
coordinator across the library. The preview service remains the only
generation and atomic-publication authority.

New Settings saves replace the run ID and reset traversal, so an in-flight
obsolete target fails the preview service's publication authority check. The
superseded runner stops filling its window immediately and drains its
outstanding assets before the successor starts, so old and new windows never
overlap. A failed automatic run with unresolved traversal, or any started
(`running`/`started`) run, makes its successor reconcile all eligible assets
directly against the latest saved policy, because a started run may have
published assets beyond its durable cursor; a completed run does not widen
later changes. Failed manual force runs do not carry automatic
policy-transition scope. A manual **Rebuild generated images** POST creates a
force-mode run for the saved policy; it regenerates fresh pairs without
clearing prior generations.
Assets finish out of order, so the window is an ordered completion frontier in
traversal (keyset) order. Each entry keeps its terminal outcome in memory; the
cursor, counts, and failure sample advance only through the longest contiguous
completed prefix, applied in traversal order and possibly committed as one
batch. A slot is refilled only after that checkpoint is persisted; a failed
checkpoint stops dispatch, drains the window without further checkpoints, and
leaves the prior durable record. After a crash, later assets may already be
published ahead of the cursor; they are revisited (bounded by the window) and
become cheap no-ops for a non-force target, while the durable counts count
each asset once. Startup re-enumerates an unfinished automatic run and skips
pairs already fresh for its target. A manual force run resumes from its
cursor, repeating at most the window active during interruption.
Invalid JSON or an unsupported rebuild record is replaced during recovery by
a new automatic run for the saved validated policy, starting at cursor zero
with full reconciliation. Runner-level faults retry the authoritative run up
to three times with 250, 500, and 1000 ms delays. Exhaustion records a failed
phase and retains progress; only a durable asset checkpoint or completed run
resets the retry budget. Startup can resume a failed run from its durable cursor.
Shutdown stops new dispatch, drains the window without further checkpoints,
and leaves the marker unfinished. A restore or auth-transition request pauses
dispatch, waits for every outstanding asset to finish and checkpoint, then
acquires maintenance ownership. The pause remains
held until ownership is released; the authoritative app graph then resumes
the durable target. An auth
replacement preserves the automatic cursor, while a restored database uses
startup recovery semantics. Both stop the old graph's runner before publishing
the new graph. Per-asset failures are counted and traversal continues, ending in
`completed_with_failures`.
Settings renders the durable rebuild state on the Defaults page and polls its
authenticated status endpoint only while a run is queued or running. Successful
image-setting saves and manual rebuild requests refresh that state immediately;
the client ignores responses started before newer save or status requests.
While rebuild runs, ordinary-image requests may use the validated prior-policy
pair described above. Comic requests follow the lock/join/refusal behavior under
Pending intents and require current source/policy authority. A cold asset can
generate on demand subject to shared admission.
The shared asset presentation model selects the existing authenticated
`/original` URL for present PNG, JPEG, WebP, and GIF assets when Preview is
Original; Krita keeps the generated `/preview` fallback. Generated URLs retain
the policy-aware revision, while `/original` uses its existing no-store response.
The unified image viewer (§16) instead starts with the explicit optimized
rendition, independently of ordinary card preview policy. Its source-quality
control selects Original or Optimized; Actual Size changes only view scale.

Supported browser video is WebM (`video/webm`) and MP4 (`video/mp4`), decided
by `classifySupportedVideo()` in
[`asset-metadata.js`](src/services/asset-metadata.js) from a matching extension
and recorded MIME. That classifier is deliberately separate from
`classifyPreviewable()`: a video is never previewable, so it never reaches
Sharp, thumbnail/preview generation or rebuild, source-animation inspection,
image processing operations, or project/Book primary-image selection. The
presentation model gives it a `video` state with null thumbnail/preview URLs
and a `playbackUrl` on the authenticated `/original` route. Grid, list, and
release cards render an inert `<video preload="metadata">` frame (no controls,
never played) so the card takes the file's intrinsic aspect ratio, falling back
to a static placeholder on error. On every card surface (Project Assets, Asset
Library, release selection, release detail) an unmodified activation of the
video media link opens the one layout-level `asset-video-preview-dialog` (not
the unified image viewer, §16), which inserts a fresh native `<video controls
playsinline preload="metadata">` and calls `play()` on it from that same click;
modified clicks still navigate to the Asset Viewer. Closing pauses and removes
the player. The Asset Viewer embeds the same native player but never plays it
programmatically. Both offer a transient Loop checkbox that only sets `.loop`,
starts off for every opened video, and is never persisted. Card frames, page
load, and filter or view changes never play anything. For videos only, `/original`
honors a single `bytes=` Range (206/416) for seeking. Videos are otherwise
ordinary assets for categories, ordering, Auto Rename, rename/move, tags, and
release selection.

[`preview-service.js`](src/services/preview-service.js) owns generation and
holds a per-asset in-process lock so concurrent requests for the same asset
generate once. [`media-service.js`](src/services/media-service.js) sits above
it and turns the result into an HTTP response — ETag, `Cache-Control` chosen
by whether the client asked for the current revision, and a carefully
sanitized RFC 5987 `Content-Disposition` for original downloads.
[`media.js`](src/routes/media.js) maps `MediaError` subclasses to statuses
and nothing else.

Krita files are a special case: rather than rendering them,
[`krita-preview-extractor.js`](src/storage/krita-preview-extractor.js) reads
the embedded preview out of the `.kra`/`.krz` ZIP container through a bounded,
range-limited stream reader that refuses encrypted entries and enforces size
limits — it never extracts the archive to disk.

---

## 13. Background and automatic behavior

There is exactly one recurring background job:
[`automatic-project-scan-scheduler.js`](src/services/automatic-project-scan-scheduler.js).
It is created and owned by `server.js`, not by `createApp`, because it
outlives any individual app build.

Its architecturally interesting property is how it resolves dependencies.
The scheduler holds **no service references**. It is given a
`getScanDependencies()` callback and calls it fresh for every cycle *and
again for every project within a cycle*, so a live database restore between
two projects can never leave the cycle using a closed connection.

Other properties: disabled entirely when no interval is configured; a
non-reentrant overlap guard that skips (and logs) rather than queueing; the
first cycle fires after one interval, not at startup; per-project failures
are counted and logged without aborting the cycle; and cycle timestamps are
persisted to `app_meta` through the same fresh-resolution path, with
persistence failures logged rather than thrown.

**Current standing (MR-3-WP3; implemented, uncommitted, awaiting independent review (MR-3-WP3-R1) and Step 5 verification, NOT accepted; supersedes the resolution of dependencies per project above).**
*Subsequent standing (MR-3-WP4):* MR-3-WP3 with MR-3-WP3-C1 is formally accepted WITH ASSIGNED RECEIVERS, uncommitted; what follows stands.
*Subsequent standing (MR-3-CLOSE-01):* so is cumulative Stage 3, uncommitted; what follows still stands.
The timer stays in Node until Stage 6; everything it causes is carried out by CreatorCrate Core.

- *One cycle, one graph.* `getScanDependencies()` is asked once, as a cycle begins. The cycle keeps that
  graph's Watermark service, ownership adoption and scheduled scans
  ([`createScheduledScanClient`](src/native/scan-client.js), bound to the graph's database generation) to its
  end. It never goes on in another graph, and Core refuses it in another database.
- *Since MR-4-WP2* (implemented, uncommitted over `47a22a96`, reviewed (MR-4-WP2-R1 and MR-4-WP2-MAN-01-R1: PASS WITH ASSIGNED RECEIVERS) and formally ACCEPTED WITH ASSIGNED RECEIVERS by the user) the ownership adoption is Core's and no part of what a cycle is given: Core
  itself names no project before it is done (§9), and such a cycle is skipped and records no time.
- *Since MR-5-WP11* (not accepted) a cycle scans projects only, and is given no Watermark service: Core scans the Watermarks by itself, in the
  same interval.
- *Maintenance.* The application context pauses the scheduler with its other background work before a Restore
  or an authentication change replaces the graph: no cycle begins, the one under way is cancelled, the scan
  Core carries out for it included, and the replacement waits until nothing of it is left. An interrupted cycle
  records no time and no failure. Once the maintenance ends, whether or not it replaced anything, the next due
  time is recorded in the database then served. The path that cannot wait refuses while a cycle is under way.
- *Shutdown.* `stop()` cancels the cycle under way as well; `waitForIdle()` awaits its end within RET-01.
- *Settings* reads both times with the request's own settings (`requestSettings`), not from `app_meta` itself.

Request-created processing jobs (§11) are separate from this scheduler: they
are in-memory, process-local work submitted by Apply rather than recurring
background tasks. The only other automatic behavior at startup is the one-shot
global watermark scan, which is best-effort and never blocks the server from
listening.

---

## 14. Authentication and security architecture

Authentication is **optional, browser-managed, and outside the application
database.** CreatorCrate Core is its only authority, whether login is required
or not. It decides the standing, credentials, throttling, sessions,
transitions, pre-login and visitor CSRF, Page Undo and creation ownership,
creation-ticket issuance and verification, and every request-bound authority.
It keeps them in its own authentication storage under `APP_DATA_ROOT`, which
neither a Backup nor a Restore touches, so a Restore cannot change who can log
in, and enabling authentication needs no redeploy.

**What the Web keeps** is transport and presentation:

- [`native-authority.js`](src/auth/native-authority.js) asks Core on behalf of
  one request, over that request's own evidence, and turns an answer that
  cannot be had into `NativeAuthorityUnavailableError` (503). There is no
  fallback and no cached decision.
- [`middleware/native-auth.js`](src/middleware/native-auth.js) resolves the
  session, renders the CSRF token Core answered and refuses unauthenticated or
  unverified requests; [`auth.js`](src/middleware/auth.js) and
  [`csrf.js`](src/middleware/csrf.js) hold its cookie, redirect-target and
  submitted-token helpers.
- [`routes/native-auth.js`](src/routes/native-auth.js) presents login and
  logout. It owns `getClientAddress` (the throttle's client key; forwarded
  addresses count only when proxy trust is configured) and
  `isSafeReturnPath` (the bounded-decoding check of the post-login `next`).
- [`native-security-transitions.js`](src/auth/native-security-transitions.js)
  coordinates enablement, disablement and password change.

The Web holds no pepper, credential, session secret or throttle. The outgoing
Node.js implementation (managed credential and enablement files, password
hashing, session rows, throttle, transition service, CSRF, creation-ticket and
Undo derivations) is removed (MR-0A-WP4, Stage 0A package 0A-4). Where
compatibility qualification needs it, it runs from a pinned revision
([procedure](docs/native/DEPLOYMENT.md#historical-reference-procedure)). The
historical session table and its migrations stay part of the application
schema; nothing reads or writes that table.

`config.js` contributes only genuinely deployment-level settings — session
TTL, cookie `Secure`, proxy trust, HSTS — which apply whether or not auth is
currently enabled.

**Fail-closed startup.** A Web process whose host cannot serve authentication,
or a graph composed without it, does not start.

**Transitions are centralized.** An enablement or disablement takes
maintenance ownership (refused while an upload or processing job is active),
Core commits it and revokes the affected sessions, and the context adopts the
new standing in the running process (`replaceAuthentication`, §4). A password
change leaves the mode alone, and Core revokes every session. An outcome the
Web cannot confirm is never repeated: it reads Core's present standing and
adopts what it observes, still under the same maintenance ownership. A
standing that cannot be read or adopted blocks new requests with 503 until a
restart.

**Sessions** are Core's. The cookie carries an opaque token; session state
reaches templates solely through `res.locals.auth`.

**CSRF** is session-bound, not a plain double-submit cookie, and Core verifies
every submitted token. Two supplementary modes exist because there is not
always a session:

- *Login*: a short-lived, `HttpOnly`, `/login`-scoped anonymous cookie holds
  a secret Core minted and from which it derives the form token, so the login
  form is protected without being exempted.
- *Auth-disabled*: state-changing forms are still protected, using an
  anonymous visitor cookie and a token Core derives for it.

**Page deletion Undo** is authorized by server-derived values, with two separate
things not to be confused: the `deletionId` is a public 256-bit locator, safe in a
URL and on its own worth nothing, while the *action token* is the secret that
restoration requires. Neither knowing a locator nor holding a token works without
the matching owner.

- *Owner.* Core derives it only from the request's own evidence: the authenticated
  session when auth is on, the disabled-mode CSRF visitor cookie when it is off. Neither mode falls back to
  the other, and no request body, query or header can name an owner. Only an HMAC of
  that identity (`owner_key`) is stored. Signing out, session invalidation, clearing
  the visitor cookie or changing auth mode therefore ends access to earlier
  opportunities.
- *Keys.* Core derives `owner_key` and the token under its pepper with separate
  purpose labels, domain-separated from the visitor CSRF tokens it shows
  (`authentication/security.rs`). The Web asks for them per request
  (`resolvePageDeletionOwnerKey`, `native-authority.js`) and derives neither.
- *Token.* It is derived on demand and bound to the deletion, owner, Page and expiry.
  It is never stored in the snapshot, and never placed in a URL, HTML, browser storage
  or a log. Its one way out of the server is a `private, no-store` status GET, which
  re-derives it only after verifying the owner and that the opportunity is still
  active. The Delete response does not carry it, so nothing has to retain it.
- *Verification.* Core verifies the token against the receipt of its own requester,
  in constant time. Other owners' records answer exactly as unknown ones do. The restore POST also
  passes the ordinary authentication and CSRF middleware, and takes the token from
  its CSRF-protected body only.

**Other defenses**: a strict CSP with no inline script; `no-store` on
`/login`, `/settings/*`, and all HTML while auth is enabled; open-redirect
hardening on the post-login `next` parameter that bounded-decodes
percent-encoding and fails closed on malformed input; and Core's bounded login
throttling keyed by username plus client address (forwarded addresses are
trusted only when proxy trust is explicitly configured).

**Recovery** is host-side by design: Core's operator commands require
filesystem access to `APP_DATA_ROOT`, so a lockout cannot be resolved over the
network. The emergency credential reset replaces the operator's password and
ends every session; authentication stays enabled
([DEPLOYMENT.md](docs/native/DEPLOYMENT.md#database-lifecycle-and-maintenance-approved-l4-target)).
The outgoing `auth:reset` and `auth:hash` commands are removed.

---

## 15. Backup and restore architecture

Backups cover the **SQLite database only** — never project media, previews,
or Core's authentication storage. That scope is intentional and is what makes a
restore safe: it can never modify artwork, and it cannot change who can log
in.

CreatorCrate Core is the only Backup and Restore authority. The Web process
builds one thin client of it (`createNativeBackupService`,
[`backup-client.js`](src/native/backup-client.js)) when it has Core's
connection. An application graph without that connection has no Backup
authority: Settings reports the Backups as unavailable, creation fails and a
Restore is refused before anything changes. Tests may inject a client and the
`hostedDatabase` attachment seam. Neither is an operational fallback.

The outgoing Node.js implementation (`backup-service.js`, its Restore
rollback, `release-notification-restore.js`, the Backup directory helpers and
the three staged-Restore transformations) is removed (MR-0A-WP3, Stage 0A
package 0A-3; formally accepted WITH ASSIGNED RECEIVERS). The Web keeps only the managed filename shape,
`isManagedBackupFilename` ([`backup-storage.js`](src/storage/backup-storage.js)).
Where compatibility qualification needs the outgoing behavior, it runs from a
pinned revision
([procedure](docs/native/DEPLOYMENT.md#historical-reference-procedure)).

A Restore replaces the live connection, and the Web coordinates its own side:

1. Core prepares a private, validated, migrated and transformed copy: the
   generated-image publication index emptied and marked for regeneration
   (§12), Page deletion Undo opportunities removed, release notifications
   disabled, and a fresh creation generation (§8). The live database is not
   touched, so a refusal here leaves the graph serving.
2. Settings takes maintenance ownership (WP7D3B2 above). Active processing or
   an upload refuses the Restore, and the preparation is discarded.
3. The Web closes its connection, and Core installs. Core refuses while any
   earlier connection remains open, and returns the original on a failure.
4. The Web attaches the generation Core reports, rebuilds the application
   graph (`replaceDatabase`, `onDatabaseReplaced`) and settles the adoption.
   A lost settlement reply is asked again.
5. Sessions issued before an installed or recovered database are revoked in
   the separate authentication database, which a Restore never replaces.
6. Maintenance is released only with a usable, settled graph. An installation
   or settlement that cannot be confirmed keeps maintenance, answers 503 and
   refuses requests until a restart, which Core refuses in turn while
   unsettled Restore material remains.

### Native Backup owner (connected composition)

*DBF-L4-WP3-WP1: implemented as an uncommitted candidate, pending independent
review; not accepted ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1--permanent-native-application-database-backup)).
Subsequent standing: DBF-L4-WP3-WP1-R1 REVISE; corrected by DBF-L4-WP3-WP1-C1
in the same uncommitted candidate, pending independent corrective review; not
accepted ([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c1--native-backup-validation-and-retirement-corrections)).
DBF-L4-WP3-WP1-C2 implements L4-WP3-D04 in the same candidate and returns
L4-WP3-D03 to supervision at a decision boundary; pending consolidated
independent corrective review; not accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c2--staged-validation-concurrency-and-bounded-backup-listing)).
DBF-L4-WP3-WP1-C3 integrates and qualifies D03 under L4-WP3-D05 but withholds
it from the candidate at decision boundary C3-D05-B01 (the approved
NAA-WP3-F1 authentication term O); not accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c3--staged-validation-integration-and-metadata-accounting)).
L4-WP3-D06 resolves that boundary and DBF-L4-WP3-WP1-C4 integrates D03 into
the candidate; pending consolidated independent corrective review; not
accepted
([record](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp3-wp1-c4--consolidated-staged-validation-and-accounting-integration)).*
Under the native host the Rust worker permanently owns managed Backup creation,
validation, listing, deletion, retention and publication (L4-WP3-D01). The
outgoing `backup-service.js`, which served the non-hosted composition, is
removed (MR-0A-WP3). Settings keeps
its routes, confirmation pages, CSRF, notices and activity logging and talks to
the owner through [`backup-client.js`](src/native/backup-client.js):

- **Creation, deletion and explicit verification** are one phased native job
  kind (`database_backup`, fixed grant `database-backup`), submitted and
  authorized under the request's own session and CSRF evidence. Phased, it
  takes no project grant and no project coordination, so it neither waits for
  nor holds up project work.
- **Listing and inspection** are two records-only reads of the worker's read
  service (`backup_list` in complete keyset pages of at most 100, and
  `backup_inspect` one Backup at a time), request-bound reads without CSRF,
  as the `GET` pages that show them. They open no Backup. A listing that
  cannot be read is shown as unavailable, never as "no backups".
- **Bounded Settings listing (L4-WP3-D04, MR-2-WP2).** Nothing is
  held as a whole inventory, in Rust or Node.js. A
  `backup_list` page lies before or after a keyset cursor (modification time,
  numeric suffix, name) and carries the counts of the Backups newer and older
  than it, so every Backup stays reachable and an emptied page still tells
  what exists; the worker's scan holds at most one entry more than the page.
  The same one pass counts every managed Backup by what is known of its
  validity, so the counts always add up to the total. The Settings table shows
  one page of at most 20 Backups (`BACKUP_TABLE_PAGE_SIZE`) and the overview
  its counts, one listing read each, with newer/older navigation carried in the
  URL (`after`/`before` and the cursor's modification time) and no cursor
  history in the server. A selected Backup's confirmation finds it by its own
  `backup_inspect` read, which carries the Backup's listing metadata (null for
  anything a listing never presents). A listing that is interrupted or fails
  part way answers nothing, never a partial count.
  Navigation is not snapshot-stable: a Backup created or removed
  between requests is reflected by the next page's counts.
- **What is known of a Backup's validity (MR-2-WP2).** Only a complete
  validation establishes it, and only on request: Verify in Settings submits a
  `verify` operation of the job above. Its result is kept in memory for the
  session (`backup/observation.rs`: at most 512, in one fixed allocation
  reserved in the ledger before it is made), bound to the filename, the
  validation contract and the file's device, inode, size, mtime and ctime, and
  forgotten when any of them differs, when the Backup is deleted, pruned or
  published over, and when a Restore replaces the database. Statuses are
  `unverified`, `verifying`, `verified`, `failed` and `unavailable` (the
  storage does not identify the file). One explicit verification is accepted at
  a time and another refused at once; it waits for a staged validation holding
  no worker, keeps the file open across the check and records a result only if
  the file's identity did not change. A recorded result says nothing about
  corruption since then. **A Restore never reads it:** `restore.rs` validates
  its own copy completely, whatever is recorded.
- **Backup reads within the read service** (DBF-L4-WP3-WP1-C1). They are a
  distinct read kind (`Reads::submit_backup`): given no connection or read
  transaction of the application database, so none ever pins its WAL;
  at most one served at once (`BACKUP_READ_THREADS`, every read thread but
  one) and at most four held at once (`BACKUP_READS`, the same share of the
  read capacity of eight), counted from acceptance until the entry is gone; a
  read thread takes the oldest queued read it may serve. Ordinary reads keep
  the rest and may use everything while no Backup read is held. The frontend's
  delivery channel mirrors the share (four Backup reads in flight of eight,
  32 waiting places of 64). Unexpected failures answer `backup_unavailable`.
  No thread, pool or capacity is added.
- **Snapshot.** The worker's own source connection holds one read transaction
  across a bounded-step SQLite online Backup into private staging, so the
  snapshot is one committed state (committed WAL content included) and
  writers, readers and other Backups continue. The staged copy is converted to
  a single `DELETE`-journal file, validated as above, checked to carry the
  source's creation generation and logical identity unchanged, synchronized
  and published by a no-replace rename to the managed timestamp name or its
  first free numeric suffix. Nothing is ever overwritten; nothing unvalidated
  is published; an unconfirmed rename is reported uncertain.
- **Outcomes.** Post-publication cleanup and retention failures are warnings of
  a published Backup, never its failure; a job whose outcome was lost is
  reported unconfirmed. The live database is recognized by device and inode,
  so a database inside the Backup directory is never listed, opened as a
  Backup, pruned or deleted.
- **Lifecycle.** Every connection belongs to its job or read; a stop or the
  engine's retirement ends a creation at its next step, closing both
  connections and discarding its staging. Retention reads
  `BACKUP_RETENTION_COUNT` in the host with the frontend's rule.
  *DBF-L4-WP3-WP1-C1:* a validation observes an existing stop through
  SQLite's progress handler (the D1-INT Option A mechanism, reused): the read
  service's retirement for a validity read (*since MR-2-WP2, which has no such
  read:* the job's stop for an explicit verification), the job's stop for a
  staged snapshot. It is then interrupted inside its integrity check, its connection
  closed, and it is reported neither valid nor invalid: the read is answered
  unserved, the creation ends stopped and unpublished. A listing observes the
  retirement between its scan steps and answers nothing partial. The one
  retirement deadline and the unconfirmed-retirement fencing are unchanged;
  I/O already under way is not interrupted.
- **Staged validation concurrency (L4-WP3-D03 under L4-WP3-D05 and D06;
  implemented by DBF-L4-WP3-WP1-C4 in the uncommitted candidate; technical
  implementation PASS WITH ASSIGNED RECEIVERS by the consolidated independent
  corrective review DBF-L4-WP3-WP1-C4-R1; WP3 not accepted).** A creation's copied
  snapshot waits, holding no execution slot, for one unit of the engine's
  `StagedValidations` ledger dimension (`Wait::Reserve`, ordinary class), a
  count-only dimension whose capacity is the configured execution slots
  less one (one for a single slot, none for none), so concurrent staged
  integrity checks never take every slot and other eligible work keeps one;
  waiting validations are granted in the ledger's ordinary fair order. The
  grant resumes the staged check and the carried generation and identity
  comparison, and the unit is given back as soon as they end, before any
  outcome handling; a stop before the check returns it at once; an
  unschedulable grant discards the snapshot and fails the `validation`
  stage. The twelfth dimension widens every reservation by 16 bytes, which
  L4-WP3-D05 (result-slot metadata 17,107 bytes per slot, 4,390,602 in all)
  and L4-WP3-D06 (the authentication operation record O = 1,456 bytes and
  the consequential fixed claims, within unchanged enclosing capacities)
  account for. Single-slot engines exist only in qualification fixtures.

The authentication store is a separate file and is never part of a Backup.
Restore under the native host was refused (`restore_unavailable`) until WP4;
the native Restore below replaces that refusal.
*Standing
([DBF-L4-WP4-WP1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp4-wp1--permanent-native-application-database-restore-and-adoption)):*
WP4 implementation has commenced and is stopped before any dependent source
change at the supervisory decision referral
[L4-WP4-D01](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#l4-wp4-d01): the
logical identity (`application_database_identity`) a restored or recovered
application database holds is not defined by any approved decision (D11.6
assigns its definition to the Restore and adoption owners). The refusal, the
outgoing Node.js Restore (non-hosted composition only) and every architecture
statement above are unchanged. *Subsequent standing
([DBF-L4-WP4-WP1-I1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp4-wp1-i1--permanent-native-restore-and-adoption-implementation)):*
L4-WP4-D01 is approved as Option A (Options B to D rejected) with
MS-WP4-D01-R1 to R8: a restored database carries the selected Backup's
logical identity unchanged (absent stays absent, malformed is refused in
private preparation) and every successful Restore establishes a fresh
creation generation. Permanent native Restore is implemented in the
uncommitted candidate, replacing the hosted refusal; independent review
DBF-L4-WP4-WP1-I1-R1 returned REVISE (eleven findings), and the corrective
assignment
([DBF-L4-WP4-WP1-I1-C1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp4-wp1-i1-c1--consolidated-permanent-native-restore-corrections))
corrected the mechanism below without changing D01 Option A. The user and master
supervision subsequently granted formal approval for
[L4-WP4-D02](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#l4-wp4-d02) (with
MS-WP4-D02-R1 through R5) and
[L4-WP4-D03](docs/native/NATIVE-ARCHITECTURE-DECISIONS.md#l4-wp4-d03) (with
MS-WP4-D03-R1 through R4) after C1 implemented the proposed mechanisms;
implementation compliance with those approved requirements remains subject to
independent corrective review (DBF-L4-WP4-WP1-I1-C1-R1). WP3 remains formally
accepted (ACCEPTED WITH ASSIGNED RECEIVERS) and WP4 remains unaccepted.
*Subsequent standing
([DBF-L4-WP4-WP1-I1-C2](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp4-wp1-i1-c2--preparation-replay-safety-and-stored-value-accounting)):*
that review returned REVISE with two remaining findings, corrected by
DBF-L4-WP4-WP1-I1-C2: a discard without a token removed whatever reversible
preparation was held, not a specific one (C1-R1-F01), and preparation
extracted and parsed stored values without byte-level coverage (C1-R1-F02).
The other C1 corrections are independently closed. The C2 corrections
(preparation-specific observation and discard; byte-level stored-value
coverage, below) await independent corrective review.
*Subsequent standing
([DBF-L4-WP4-WP1-I1-C3](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp4-wp1-i1-c3--bounded-restore-resource-corrections)):*
the focused review DBF-L4-WP4-WP1-I1-C2-R1 returned REVISE. C1-R1-F01
(preparation-specific recovery and D02 replay safety) is closed. The
stored-value coverage below was not complete, and three findings remain for
DBF-L4-WP4-WP1-I1-C3: a supplemental settings reservation that could wait
for capacity its own preparation held (C2-R1-F01), and unbounded extraction
of the staged logical identity (C2-R1-F02) and of the live database's
generation and workspace token (C2-R1-F03).
*Subsequent standing
([DBF-L4-WP4-WP1-I1-C4](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-wp4-wp1-i1-c4--native-restore-preparation-ownership-correction)):*
the focused review DBF-L4-WP4-WP1-I1-C3-R1 returned REVISE. C2-R1-F01 to F03
are closed. One finding remains for DBF-L4-WP4-WP1-I1-C4: native preparation
ownership was established only when a preparation finished, so concurrent
preparations could hold their `Structures` while waiting for resources held
by one another (C3-R1-F01, HIGH). Two such cycles are reachable under the
production limits, despite their three `StagedValidations` units. The Node
frontend's one-Restore-at-a-time guard only masked this. C4 claims exclusive
in-progress ownership natively (below), qualified under the production limits;
it is uncommitted. The focused review DBF-L4-WP4-WP1-I1-C4-R1 closed C3-R1-F01
(technical implementation PASS WITH ASSIGNED RECEIVERS, rendered-browser
readiness PASS, no confirmed permanent product defect remaining); full WP4
acceptance awaits the rendered-browser qualification DBF-L4-WP4-BROWSER-01,
and WP4 is unaccepted. That qualification passed B06 to B11 and B13 in the
rendered browser with no confirmed product defect; B12's historical
unresolved presentation was not executed (BLOCKED), so WP4 stays unaccepted
pending supervisory disposition; the architecture is unchanged. The
completion DBF-L4-WP4-BROWSER-01-C1 then executed B12's scenario J (a restored
Backup's interrupted native operation preserved and presented as historical)
and B06's processing-job conflict. Both passed, so B06 to B13 have passed
cumulatively with no confirmed product defect, and WP4 remains unaccepted
pending formal disposition. *Subsequent standing
([DBF-L4-CLOSE-01](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-close-01--cumulative-database-lifecycle-closeout)):*
the user formally accepted DBF-L4-WP4: **ACCEPTED WITH ASSIGNED RECEIVERS**.
The architecture is unchanged. Two receivers are assigned. First, the
permanent connected composition composes no native recovery: B12's historical
Recovery Details presentation was verified after a restart into the native
qualification composition with the preserved L3 frontend build, so continuous
adoption and presentation in the permanent composition stay with subsequent
native recovery integration qualification (implemented by MR-1-WP6, not
accepted). Second, every applicable Settings
page request repeats the full integrity validation of each listed Backup
(L4-WP3-D04), which is slow for large, uncached Backups; its improvement is
assigned to the approved post-L4 roadmap reassessment. Cumulative DBF-L4 is
not accepted. *Subsequent standing
([DBF-L4-CLOSE-01-D1](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-close-01-d1--approved-cumulative-acceptance-sequencing-amendments)):*
the user approved the master supervisory decisions MD-1 and MD-2 and
authorized the independent cumulative review A24. Cumulative DBF-L4 stays
unaccepted until that review and formal user acceptance. The architecture is
unchanged. The remaining resource qualification (priority C and integrated
resource qualification) and the production-image and SMB qualification
(priority H) stay mandatory and outstanding. Full native authentication
acceptance (NAA-A01) stays mandatory before final production activation.
*Subsequent standing
([DBF-L4-CHECKPOINT-01-PREP](docs/native/NATIVE-MIGRATION-PROGRESS.md#dbf-l4-checkpoint-01-prep--accepted-cumulative-l4-checkpoint-preparation)):*
the independent cumulative review A24 (DBF-L4-A24-R1) returned PASS WITH
ASSIGNED RECEIVERS, and the user formally accepted bounded cumulative DBF-L4
with assigned receivers. The architecture is unchanged. This is development
acceptance only: nothing is committed, deployed or activated. The development
checkpoint DBF-L4-CHECKPOINT-01 is prepared and awaits its final independent
review and separately authorized commit and publication. Every qualification
named above stays mandatory and outstanding at its receiver, including the
production-image qualification of WP3 and WP4 (priority H). Under
L4-WP4-D02 (MS-WP4-D02-R1 through R5), `restore_discard` operates within the
existing `database_backup` job mechanism with native ownership checks,
authorized tokenless recovery, serialized atomicity and replay protection,
protection of installing/installed/recovered/uncertain material, and
preparation-specific binding (unconditional discard of whatever preparation
currently exists is not authorized). Under L4-WP4-D03 (MS-WP4-D03-R1 through
R4), the effective configured application timezone is supplied as an
application configuration input while Rust retains permanent authority over
notification transformations; the system-tzdata versus Node/ICU compatibility
limitation is preserved, and the remaining timezone frontend coupling is
recorded for the approved post-L4 roadmap reassessment so future standalone
CreatorCrate Core operation can obtain equivalent configuration without
CreatorCrate Web installed or running:

- **Native ownership.** `native/creatorcrate-native/src/restore.rs` owns
  Restore and adoption as operations of the existing `database_backup` job
  (`restore_prepare`, `restore_install`, `restore_settle`,
  `restore_discard` and the recovery observation `restore_observe`), under
  its grant and each request's own authorization and CSRF evidence. Preparation is private (a no-follow descriptor of the
  selected Backup copied into an owner-only Restore directory beside the
  database, validated, its identity examined, migrated by the native
  initializer, the four Restore transactions and a fresh creation generation
  applied, bound to the reserved workspace and verified) while the
  application keeps serving. The stage is published only as a standalone
  database: a complete, non-busy checkpoint, the rollback journal
  (`DELETE`) mode verified, the connection closed and no sidecar left; a
  sidecar is never removed. Release-notification schedule fingerprints use
  the time zone name the frontend's own runtime resolves, sent with the
  preparation request; the native side keeps the transformation and resolves
  local dates as ECMAScript's `Date` does.
- **Preparation ownership.** The Restore authority holds at most one
  reversible preparation, under an unguessable token, its record's memory
  reserved from the existing `Structures` resource until the preparation is
  discarded or settled. Another preparation is refused `preparation_held`.
  `restore_observe` reports what the authority holds and, for a reversible
  preparation, its recovery reference: a one-way derivation of that
  preparation's token, never the token. The reference identifies the
  preparation without authorizing its installation. `restore_discard` names
  exactly one preparation, by its token or by an observed reference, and
  removes it only if, under the authority's one lock (which every
  preparation, installation, discard and adoption transition takes), that
  preparation is still held idle and reversible. It never touches another
  preparation, a preparation being installed, an adopted replacement or
  recovered original, or uncertain material. A discard naming the last
  concluded preparation is answered as that preparation ended, so a retried
  or delayed discard keeps its original target and never removes a later
  preparation. An installation refused before any replacement discards its
  own preparation. A concluded token answers its outcome again and never
  authorizes an installation. Nothing beyond the last conclusion is
  retained, and there is no expiry timer. *Correction
  (DBF-L4-WP4-WP1-I1-C3-R1):* this ownership covered only a finished
  preparation. A preparation in progress claimed nothing, so several could
  reserve `Structures` and wait on one another (C3-R1-F01). DBF-L4-WP4-WP1-I1-C4
  corrects it (implemented, uncommitted; C3-R1-F01 closed by the focused
  review DBF-L4-WP4-WP1-I1-C4-R1).
  - *Ownership in progress.* A preparation claims the authority when its job
    begins, under the same lock and before it reserves or waits for
    anything. A competing preparation is refused `busy` on its next turn,
    having reserved nothing and created no stage, so at most one preparation
    holds `Structures` or waits for supplemental resources. The claim becomes
    the held preparation when it is prepared. On every other end (refusal,
    failure, stop, retirement or the job dropped) the job removes its stage
    and releases its reservations, then releases its own claim, never a
    later one. An observation reports a preparation in progress as
    `preparing`, with no reference, and nothing discards it.
- **Stored-value coverage.** Preparation reads stored values only within
  reserved coverage. The release-notification settings document's stored
  length is measured from the record alone, and its working demand reserved
  from `Structures` before it is read and normalized in place by the
  zero-DOM specification parser. A document the ledger cannot cover fails
  the preparation for its capacity. Notification and workspace record
  values are classified, or compared exactly by SQLite, without being
  extracted. SQLite loads a compared value only for a candidate of the same
  storage class and length, and only once no native operation record of
  either database exceeds the bytes the native schema admits. A longer
  record refuses the comparison (`SQLITE_TOOBIG`). *Correction
  (DBF-L4-WP4-WP1-I1-C2-R1):* this coverage was not complete. The staged
  logical identity and the live generation and workspace token were still
  selected whole, and the settings coverage was judged only on its own, not
  beside what the preparation already held (C2-R1-F01 to F03, corrected by
  DBF-L4-WP4-WP1-I1-C3, pending independent review).
  - *Waiting beside its holding.* Before it waits for its settings
    coverage, a preparation judges the combined demand: everything it holds
    together with that coverage, against the configured ordinary capacity
    (`Ledger::satisfiable_beside`, the ledger's own never-satisfiable rule,
    reserving nothing). The engine judges a wait by its increment alone, so
    a combined demand that can never fit ends the preparation with the
    existing capacity failure instead of waiting for capacity it holds
    itself. Contention still waits.
  - *Metadata within its representation.* `app_meta` values the Restore
    relies on are loaded only within their representations' bytes, their
    storage class and stored length (`typeof`, `octet_length`) known first.
    The identity authority's reader reads at most 64 octets, and then only
    the 32-digit canonical form counts as an identity. The live generation
    and workspace token are read within 32 and 64 bytes. Any other value is
    told apart from absence: an unusable live token refuses the workspace
    ownership at preparation and installation, and an unusable live
    generation fails the preparation.
- **Exclusion.** Installation establishes, in one step under the engine's
  admission lock, that the Restore is the session's only job and that the
  application database is being replaced: a competing submission is either
  admitted first, and the installation refused as a conflict, or refused
  `database_unavailable`. Reads are refused from then on, and reads already
  accepted are awaited by the read service's suspension. The exclusion holds
  through adoption, admitting only the matching `database_backup` settlement
  until the adopted generation is settled, and stays in place after an
  outcome that cannot be confirmed. No Backup runs while a Restore is being
  replaced or adopted.
- **Closure and retirement.** The read service's suspension and the write
  owner's closure are awaited in bounded slices, never by spinning, until the
  earlier of the Restore's RET-01 budget and the host's coordinated
  retirement deadline. Host retirement observed before any database file is
  moved refuses the installation (`retiring`) and discards its preparation;
  a closure still unconfirmed at the bound is unavailable, with nothing
  moved; retirement after the replacement keeps the material and the
  exclusion for connected startup to refuse. Only confirmed absence of a
  `/proc` descriptor (`ENOENT`, `ESRCH`) counts as closure; any other
  examination failure refuses the installation.
- **Replacement and settlement.** Installation retains the original and its
  sidecars, renames the verified stage in, verifies it in the write-ahead log
  mode and restarts both services on the new generation. A verification
  failure returns and reopens the original (recovered); anything that cannot
  be confirmed leaves the composition excluded. Settlement names the token
  and the adopted generation, and a settlement of any other generation is
  refused. Only settlement removes the Restore's material, ends the exclusion
  and admits reads. Connected startup refuses unsettled material, and
  material it cannot examine, before any database is opened.
- **Connected frontend.** Settings drives the operations from the existing
  confirmation POST, one Restore at a time:
  1. Preparation. A preparation found held, or one whose reply is lost, is
     observed and discarded by the recovery reference observed for it, never
     by whatever happens to be held; then a held one is followed by one more
     preparation. A discard whose reply is lost is asked again for the same
     target.
  2. Maintenance and the closure of the graph's own connection. A Restore
     that cannot enter maintenance discards its own preparation by its token.
  3. Installation.
  4. Attachment of exactly the generation the worker reports (never created;
     generation and migrations confirmed, as at startup) with the in-process
     graph rebuild.
  5. Settlement of that generation, asked again when a reply is lost.
  6. After an installed or recovered adoption has settled, best-effort
     revocation of every session through the authentication owner's global
     invalidation.
  7. Release of maintenance.

  A refused installation reattaches the original. A stopped installation, or
  one never performed, reattaches the original and discards the preparation.
  A failed attachment, an unsettled adoption or an unknown or unavailable
  outcome blocks the application context (`503`) and keeps maintenance. The
  authentication database is never part of a Restore.

---

## 16. Client architecture and Vite asset handling

The UI is **server-rendered Nunjucks enhanced by client modules**: the
server renders every page's content and the client modules build on that
markup. JavaScript-enabled browsers are the supported interactive
environment. Interactive functionality is not required to work without
script, and no no-JavaScript fallback is maintained for it: every required
durable creation except the standalone New Page needs the client creation
controller and refuses (428) a script-less submission ("Creation enforcement
inventory (ID-12.2)"). The deferred, unkeyed filesystem-backed creations
(Book with an uploaded cover, enabled Project category Add) retain their
existing behavior.

**Server-side rendering.** Templates live in [`src/views/`](src/views/), with
[`layout.njk`](src/views/layout.njk) as the shell and
[`src/views/partials/`](src/views/partials/) holding the shared component
macros (page headings, dialogs, dropdowns, status badges, empty states, the
inline-SVG icon macro, asset presentation cards). Nunjucks runs with
`autoescape: true` and `noCache: true`. Pages compose partials rather than
duplicating markup — several test suites assert that structural contract
(§17).

**Client-side enhancement.** [`src/static/creatorcrate.js`](src/static/creatorcrate.js)
is the aggregator: it imports focused modules from
[`src/static/client/`](src/static/client/), re-exports them for tests, and on
`DOMContentLoaded` runs each enhancer against `document`. The consistent
module contract is `enhanceX(root)` — idempotent, data-attribute driven,
delegated events, and a no-op when the relevant markup is absent. Shared DOM
helpers live in [`dom.js`](src/static/client/dom.js). Styling is one
stylesheet, [`creatorcrate.css`](src/static/creatorcrate.css), built on CSS
custom properties; inline presentation styles are actively tested against.

**Local filter recovery.** The shared `createLiveRegionEngine()` in
[`live-regions.js`](src/static/client/live-regions.js) keeps failures local for
Projects, Releases, Project Assets, Release Assets and the Asset Library
(`/asset-viewer`). A failed HTTP read, unreadable response, wrong response path
or missing expected region leaves the last valid results mounted and the
requested controls as chosen. A visible failure notice offers Retry; when a
modal is open the notice moves beside its form so the action remains reachable.
Retry repeats only the failed GET with its intended URL/history mode. A newer
filter choice or read supersedes that request, and only the current generation
may install content or report failure. Successful installation commits the
navigation; recovery does not replay mutation POSTs. Native GET forms and links
remain the fallback when enhancement is unavailable.

**Project Assets refresh.** `refreshProjectAssetsAfterMutation(scope,
{ onRecovered })`, exported from `live-regions.js` and re-exported by
`creatorcrate.js`, is the shared GET-only installation interface. Auto Rename,
Remove Missing, the Project Assets archive host and Processing use it. Its
promise never rejects and resolves with `{ status, url, ... }`:

| Status | Meaning |
| --- | --- |
| `installed` | The region is replaced, transient state reconciled, busy state cleared and controls bound; `reconciliation` describes selection/order survival. |
| `failed` | The read failed; existing results stay mounted and the shared GET-only Retry remains available. |
| `superseded` | A newer load owns the display; this result does not establish installation. |
| `unavailable` | This document/capability could not start a refresh. |

`refreshProjectAssetsLiveRegion(scope)` starts the same refresh but returns only
whether it started. Callers reporting synchronization use the promise interface.
An owed refresh survives failure or supersession: the next current installation
reconciles it and invokes registered `onRecovered(reconciliation)` callbacks for
the earlier failed/superseded requests. Generation invalidation prevents older
reads from replacing a newer view. Refresh uses the latest intended filters,
including a debounced, pending or failed filter navigation, and preserves its
history obligation; an idle refresh keeps the current page/view context.

Transient state is captured immediately before replacement, including edits
made while the GET was pending. Reconciliation by asset ID preserves rendered
selections, inline rename drafts, eligible form choices, open asset details,
grid style, scroll and focus without taking focus from an open dialog.
[`asset-ordering.js`](src/static/client/asset-ordering.js) retains selected IDs
hidden by filters/pagination separately: they are restored when rendered again,
never silently submitted as hidden bulk selections. IDs proven absent from the
complete project membership, or rendered no longer selectable, are removed.
Ordinary filter navigation without an owed refresh starts a new selection.

Pending category-order drafts keep their relative order, remove departed IDs
and merge new IDs from server order; additions require review before Auto
Rename. A draft whose category surface is not shown stays in document memory
until that surface returns or the page reloads. Neither refresh nor draft
restoration saves order. The installed render also reconciles category consumers,
slideshow data, heading actions, archived notice and manual-scan return context.
Sorting changes presentation only: category capabilities use actual membership
and business eligibility; filters matter when they omit category assets.

Cross-page hosted-dialog return is an explicit, opt-in contract. An invoking
link marked with `data-dialog-invocation` adds the live browser pathname,
query, and fragment as `returnTo` at activation time; an opted-in submit
control writes the same value to its form's existing `returnTo` field. For an
already-hosted dialog, capture happens after the dialog opens so restoration of
the form's initial snapshot cannot overwrite the live invocation value. The
owning route must
validate that value for its exact entity and allowed host path before carrying
it through the host redirect and native form. A validated hidden
`data-dialog-return-location` field lets `appDialogRequestClose()` navigate
only after the existing close guard accepts a terminal cancellation; ordinary
dialog close lifecycles do not navigate. A direct `/notes/books/:id/edit` link
and Project Assets -> selected-assets New Release adopt this contract. The Books
shelf's Edit Book stays on the shelf instead: it mounts the Edit Book form from
a GET of Book Detail, keeps the Book Detail autosave, and refreshes the shelf
with a GET of `/notes`. Book Detail's New Chapter and Chapter Detail's Edit Chapter
also save in place through the shared binder (`Accept: application/json`; a
direct `/chapters/new` or `/edit` URL stays native). They update the host's Book
navigators from a GET of the host page, plus the Chapter's title or Book Detail's
hierarchy editor, and leave other host content alone. Chapter Detail's Change order
saves the same way through `POST /notes/chapters/:id/notes/reorder`, which answers
JSON (`ORDER_INVALID` 422, `ORDER_STALE` 409, `CHAPTER_NOT_FOUND` 404) only when
asked; a direct `/notes/order` URL stays native. Its draft lives in the dialog until
Save, dismissal returns to the saved order, and each open re-reads the host; a read
arriving over a draft waits until the dialog closes. Save stays locked until that
read answers: a failed read freezes the shown order and offers a GET-only Check
again, and a draft overtaken by a different sequence of the same Pages cannot be
saved, only discarded. New Page on Book and Chapter
Detail saves in place too: `POST /notes` answers JSON only when asked (`201` with
`page.url`; `VALIDATION` 422, `PAGE_PARENT_INVALID` 422, `CHAPTER_NOT_FOUND` or
`BOOK_NOT_FOUND` 404, `PAGE_OPERATION_FAILED` 500), and a direct `/notes/new` URL
stays native. The host adopts its Page list, navigators and server-decided order
trigger from a GET of itself; Book Detail's random previews are adopted only when
none on screen would vanish. A New Chapter or New Page save on Book Detail also
moves the Book Detail live region's generation, so a Book Defaults, Edit Book or
hierarchy read begun before the save can no longer install; one still loading
restarts as a GET and keeps its waiters. A host read that sees that generation
move reads again. Edit Page on Page Detail saves in place the same way:
`POST /notes/:id` answers JSON only when asked (`values` is the saved baseline;
`VALIDATION` 422, `PAGE_NOT_FOUND`, `CHAPTER_NOT_FOUND` or `BOOK_NOT_FOUND` 404,
`PAGE_OPERATION_FAILED` 500), and a direct `/notes/:id/edit` URL stays native. Page
Detail adopts its content, navigators, details and revision history from a GET of
itself. That read also replaces the dialog's saved baseline, leaving any draft as
typed. Move Page in that dialog posts once through `page-move-dialog.js`, asking for
JSON (`destination` is the saved location; `MOVE_TARGET_INVALID` or
`BOOK_CHAPTER_MISMATCH` 422, `PAGE_NOT_FOUND`, `CHAPTER_NOT_FOUND` or `BOOK_NOT_FOUND`
404, `PAGE_OPERATION_FAILED` 500), and carries the destination alone: the dialog and
its draft stay open and Page Detail adopts the new location from a GET of itself. A
lost or unreadable answer is settled by that GET, never by a repeat POST. A direct
`/notes/:id/edit` move stays native and redirects to the destination. Delete Page's
form carries `data-confirm-submit-required`: `installAppConfirmationSubmitGate` lets
it submit only from the replay of a completed confirmation, and sends any other
submit (`requestSubmit`) through that same confirmation. An unsaved draft changes
the wording and offers Keep Editing. The POST goes once through
`dialog-record-delete.js` and leaves for the parent, which can offer Undo; see Page
deletion Undo below for its contract. Those
actions, Delete Chapter and Delete Book carry `data-dialog-secondary-action`: while
their dialog's form is `aria-busy` (a binder save, or a Book autosave through its
reconciliation) a click or submit is refused locally, never queued. Delete Book
and Delete Chapter then post once through `dialog-record-delete.js`, asking for JSON
(`BOOK_NOT_EMPTY` or `CHAPTER_NOT_EMPTY` 409, `BOOK_NOT_FOUND` or `CHAPTER_NOT_FOUND`
404, `BOOK_OPERATION_FAILED` or `CHAPTER_OPERATION_FAILED` 500). A refusal stays in
the dialog with drafts kept, an unreadable or lost answer is settled by a GET of the
record, and a deleted record removes its shelf card in place or leaves its own
detail page for `/notes` or its Book. A direct `/notes/chapters/:id/edit` stays
native. Project dialogs no longer use it for ordinary in-page invocation (see Project dialogs below);
`returnTo` survives for them only on direct links and native form posts.
Projects-list New Project and Releases-list New Release also retain exact list
context through native (HTML) create validation/error rerenders; their route
owners accept only canonical `/projects` and `/releases` paths, and a native
create keeps its established post-create detail destination. The Dashboard
hosts both create dialogs with a fixed `returnTo=/`; for a native post each
route owner accepts exactly `/` to rerender the Dashboard (`422`) with only its
own dialog open, and any other value falls back to its established host or
standalone form. Because both dialogs share field names, the Dashboard renders
the New Release fields with a `fieldIdPrefix`, which prefixes every field id
and the label, ARIA and picker references to it; other release hosts keep
unprefixed ids. The edit flows may also use the validated destination after a
successful mutation; a native selected-assets Release creation deliberately
retains its canonical `/releases/:id/assets` success destination.

**Page deletion Undo.** Storage, conflicts and expiry are in §8 and the security
model in §14. The flow is:

1. On Edit Page, Delete Page requires a confirmation. Its wording says Undo can
   restore the saved Page for ten minutes but may be refused. It is separate from
   closing the dialog, whose own "Discard changes?" guard concerns only a draft; with a
   draft present, the confirmation warns that Undo cannot restore it and offers Keep
   Editing.
2. `data-confirm-submit-required` lets the form submit only from the replay of a
   completed confirmation. A capture-phase gate stops any other submit
   (`requestSubmit`, say) ahead of the form's handlers and sends it through the same
   confirmation.
3. The POST commits the deletion and its snapshot, and the browser goes to the parent
   Book or Chapter.
4. The parent shows an Undo alert for each active deletion this owner has there. Undo
   reads its action token from the status GET and sends one restore POST. The token
   lives only for that call.
5. The parent refreshes its affected regions in place, and the alert says the Page was
   restored and offers a View Page link. Navigation happens only if that link is used.

Saved content, revisions, associations and position come back. Unsaved editor
content does not.

- `POST /notes/:id/delete` needs Undo: every rendered form carries a fresh
  server-preallocated `deletionId`, so a lost answer can be settled by reading that
  record, and there is no fallback to permanent deletion. JSON success is `200` with
  `message`, `page`, `redirectUrl` and `recovery` (`available`, `deletionId`,
  `createdAt`, `expiresAt`, `statusUrl`) and no token. A native post redirects to the
  same `redirectUrl`, `<parent>?notice=page_deleted&undo=<deletionId>`, which holds the
  public locator only. Refusals, which delete nothing, are `503` `UNDO_NOT_CONFIGURED`,
  `403` `UNDO_OWNER_UNAVAILABLE`, `422` `DELETION_ID_INVALID`, `409`
  `UNDO_DELETION_ID_CONFLICT` and `500` `PAGE_OPERATION_FAILED`; a native post gets the
  error page for its status. `404` `PAGE_NOT_FOUND` is reserved for a Page that has
  gone, since the client reads it that way.
- `GET /notes/page-deletions/:deletionId` is the authoritative status, for the owner
  alone: `200` `available` with `undoToken`, `200` `restored` without one, `410`
  `UNDO_EXPIRED` with safe metadata, or `404` `UNDO_UNAVAILABLE`. An owned record of
  any state also proves its Delete committed.
- `POST /notes/page-deletions/:deletionId/restore` takes `undoToken` in its body and
  makes one attempt: `200` `restored` with `page`, `parent` and `restoredAt`; `404`
  `UNDO_UNAVAILABLE`; `410` `UNDO_EXPIRED`; `409` for the other §8 codes, and
  `UNDO_ALREADY_RESTORED` adds where the Page is; `503` `UNDO_NOT_CONFIGURED`; or a
  sanitized `500` `UNDO_OPERATION_FAILED`.
- `GET /notes/page-deletions?chapterId=N` or `?bookId=N` is discovery. It names exactly
  one parent (otherwise `422` `PARENT_INVALID`) and answers this owner's active
  deletions, newest first, at most ten, with `hasMore`, and never a token or payload.
  `bookId` means Pages directly in the Book: a Page deleted from one of its Chapters
  appears only under that Chapter. With no verifiable owner the list is empty.

These routes are JSON, `private, no-store`, and registered ahead of the dynamic Note
routes. **The browser never automatically repeats an uncertain Delete or Restore.** A
lost Delete answer is settled by the status read, then by reading the Page; a lost
Restore answer by the status read, with Undo withheld until a read shows the Page is
still deleted. If reads also fail, the alert or dialog offers a read-only Check again.

The parent decides what its URL may claim. "Page deleted." renders, with the
`data-page-deletion-*` attributes, only when `undo` names this owner's active deletion
from exactly this parent; any other locator, or none, is treated as absent and claims
nothing. `?notice=page_unavailable` says only that a Page is no longer available, and
is used when a Page is found gone or an unconfirmed Delete has since expired. The
client removes both codes and the locator from the URL with `replaceState`, so a
reload or Back does not repeat the claim.

[`page-deletion-undo.js`](src/static/client/page-deletion-undo.js) runs discovery on
every load of a parent, so a refresh or return finds the same opportunities. Each gets
its own alert in a separate `[data-page-deletion-undo-alerts]` region rather than the
page feedback, so a later save does not overwrite it, and several can be active at
once. An alert shows its deadline and approximate time left. Past the deadline it
reads the status, and the server's answer decides. Expiry reports that the Page remains
deleted. `UNDO_ORDER_CHANGED` names the newer deletion to undo first, when one is on
show. A failed discovery keeps any verified notice and offers Check again; `hasMore`
adds a note that only the ten most recent are shown. Dismiss hides one alert in this tab
only: it records public locators, never tokens, in `sessionStorage`, and the server's
opportunity is untouched. A change that removes the focused control moves focus to what
the alert now offers, while focus the user moved elsewhere stays there; dismissing moves
it to the next alert or the page's heading action.

**Host refresh coordination.** Book, Chapter and Page Detail dialogs in
[`chapter-dialogs.js`](src/static/client/chapter-dialogs.js) share one host record per
document, because every read reconciles the same page. `startHostRead` is the only way
to begin a read: it takes ownership with a new request object in `host.refresh` and
records the read's settling promise in `host.latestRead`. `fetchAndInstallHost` installs
only while its request still owns `host.refresh`, so a stale answer can never overwrite
a newer one, and it reads again if the Book Detail live region's generation moved during
the fetch.

Being overtaken is not the same as being refreshed. The newer read may fail unreported,
or install less: New Chapter's read omits the preview choices that a New Page or Undo
needs. So `readHostAfterWrite`, used for anything a mutation depends on, treats internal
supersession as neither success nor failure. It waits for the newest read to settle
(`hostReadsSettled`), then makes another authoritative GET through its own installer,
until one of its reads installs (`true`) or fails while still the newest (`false`). Each
overlap costs one more GET. Callers see only that boolean: `refreshHost` for dialogs and
`refreshPageDeletionParent` for Undo. On `false` the confirmed mutation stays reported
as done, with a note that the page could not refresh and a Retry refresh that repeats
only the GET. Reconciliation never repeats a mutation POST. Reads nothing depends on
(`readHostQuietly`, `checkPageOrder`) still pass through `startHostRead`, so they can be
waited for, but do not make this guarantee.

The flows share the guarantee, not their rendering:

| Flow | Host installer | Notes |
|---|---|---|
| New Chapter | `installBookDetail` | navigators, hierarchy editor, order trigger |
| Edit Chapter, Change order | `installChapterDetail` | adds the Page list, title and order section; an open order draft waits behind the read |
| New Page, Undo on Book Detail | `installBookDetailPages` | `installBookDetail` plus details, preview choices and, when nothing shown would vanish, random previews |
| New Page, Undo on Chapter Detail | `installChapterDetail` | as for Edit Chapter |
| Edit Page, Move Page | `installPageDetail` | keeps the draft and replaces its saved baseline; a read also settles an uncertain move |

Book Defaults, Edit Book and hierarchy reads run in Book Detail's live region rather than
through `startHostRead`. Before a host read begins after a write,
`supersedeBookDetailLiveRefresh` moves that region's generation and restarts any load in
progress as a GET, keeping its waiters, so neither side installs an answer older than
the other's write.

**Shared dialog form lifecycle.** The binder in
[`app-dialogs.js`](src/static/client/app-dialogs.js) orders a save so the request holds
exactly what the user sees. Custom editors go first: `syncEditorBeforeSubmit` copies the
Markdown editor's content to its textarea from a capture-phase listener, ahead of the
binder's handler and of the editor's own late-added one. The binder then captures the
payload synchronously, as `FormData` for a form declaring `multipart/form-data` (it
carries files) and as `URLSearchParams` otherwise, and only after that sets
`state.submitting` and `aria-busy`, disables the submit controls and freezes the form
with `inert`, since a later edit would be missing from the request and lost when success
resets the form. Inert covers pointer, keyboard, editor and file picker alike,
and leaves out status regions, the action's own messages and close controls. Focus is
held on the dialog, because Escape from the body would skip its key guard.

While pending, a second submit returns early (`state.submitting`, or a host's
`submitLocked`), and `beforeClose` guards keep the dialog open since the request may
already have written. Move and Delete live in separate forms, and their native submit
would cancel the save, so while the dialog's form is `aria-busy` a capture-phase guard
refuses them, never queues them; the check reads the form each time and holds no state.
A deletion or move freezes the whole dialog with `freezeAppDialog`, because it reaches
past the form to the draft beside it. On validation, refusal or network failure the
form unlocks, and values stay as typed where the host set `preserveValuesOnError`,
otherwise taking the values the server returned. All of this is user-facing protection.
Authentication, CSRF and service validation remain authoritative on the server.

**Notes feedback alerts.** Dismiss sits at the far right of the supported feedback alerts
through scoped CSS: its feedback text becomes a `flow-root` and the button floats, whatever
wraps beside it. Page deletion uses this existing feedback rather than a new component.
The parent's rendered notice is pinned (`app-dialog-feedback--pinned`) and is retired in
favor of the Undo alert naming the same deletion, passing focus along if it held it.
Undo alerts reuse the notice styles and that Dismiss alignment in their own region.

**New Release dialog.** The ordinary Dashboard and Releases New Release dialog
([`release-create-dialog.js`](src/static/client/release-create-dialog.js))
submits through the shared async dialog binder with `Accept: application/json`,
like New Project below; the Releases handoff dialog keeps its native submission.
`POST /releases` answers `201` with the created release's id, project, title
and URL plus fresh reset values, `422` `VALIDATION_FAILED` with field `errors`
(no values echoed: the dialog keeps the whole draft), or `500` `SERVER_ERROR`
without backend detail. On success the dialog closes in place and the feedback
gains a View Release link. Reopening after a create starts from the same reset
as a dismissal: browser-local schedule, no project, no platforms, and an empty
Description (the default signature still applies once per page load). The
host refreshes with a GET only: the Dashboard through its scheduling recovery
(`dashboard-release-created`, with its Retry refresh banner), Releases through
its live region at the current URL; the Releases heading and feedback sit
outside that region, and a failed Releases refresh offers Retry refresh in the
feedback. The create is never repeated. The standalone `GET /releases/new` form
and native posts keep their redirect and rerender behaviour.

Project Assets hosts the same dialog for its selected assets, fixed to the page's
project. Each open copies the ids a native submission of `bulk-select-form` would
send (checked and enabled, in document order, so a pending reorder counts) into
hidden fields, and each close removes them. `POST /releases` with
`releaseCreateFlow=selected-assets` and `Accept: application/json` is a keyed
creation of Core, which alone decides ownership, presence and atomicity, and
answers as above; a refused selection is `422` with its reason as
the message, and success adds `manageAssetsUrl`. The dialog closes in place and
the pinned feedback offers View Release and Manage Release Assets. The asset region
is not replaced, so selections, pending order, filters and scroll stay;
`project-assets-release-sync.js` re-reads the server's render of the page with a
GET and adopts only the Add to release options and each shown asset's release
sections. Add to release is unavailable until that answer arrives, and a failed
GET keeps the confirmation and offers Retry refresh, which repeats only the GET.
A filter or view load in flight at the create is read again once it lands; any
later load is itself the fresh render.
`POST /projects/:id/assets/create-release` and `/releases?new=assets` remain as
the native handoff for a click that arrives before the page has enhanced.

**Project dialogs.** New Project and Edit Project submit through the shared
async dialog binder ([`app-dialogs.js`](src/static/client/app-dialogs.js))
with `Accept: application/json`; without that header the routes keep their
native redirect and rerender behaviour. Both keep a refused submission's
values and field errors inside the dialog, and neither dialog can be closed
while its request is pending. A lost or unreadable response is reported as
unconfirmed and is never resubmitted.

- **New Project** opens in place on the Dashboard and Projects
  ([`project-create-dialog.js`](src/static/client/project-create-dialog.js)).
  `POST /projects` answers `201` with the created project's id, title and URL
  plus fresh reset values built from the saved New Project defaults, `422`
  with field `errors`, or `500` without backend detail. On success the
  dialog closes, the page stays where it was, and the binder's feedback
  message gains an explicit View Project link; nothing navigates
  automatically. The host then refreshes its own content with a GET: the
  Dashboard through `refreshDashboard()`, Projects through its live region
  at the current URL (filters, view and scroll kept). A failed refresh is
  reported (the Dashboard appends a note to the feedback, Projects shows it in
  its live-region status); the create is not repeated. The standalone
  `GET /projects/new` form and a native `POST /projects`, which redirects to
  `/projects/:id`, remain supported.
- **Edit Project** is one dialog per host
  ([`project-edit-dialog.njk`](src/views/partials/project-edit-dialog.njk),
  [`project-edit-dialog.js`](src/static/client/project-edit-dialog.js)).
  Project Detail renders it for its own project; Projects (project cards and
  List information cards), Project Assets (not for archived projects) and the
  Dashboard information cards render it without a project, with
  `fieldIdPrefix` `edit-project-`. Edit actions name their project with
  `data-project-edit-id`, which one delegated document listener intercepts for
  unmodified primary clicks, and keep the canonical `/projects/:id/edit`
  `href`. Each open hides the form, disables submission, and loads
  `GET /projects/:id/edit` as JSON (`Vary: Accept`, `no-store`): `200` with
  every editable value (assigned tags included), the current tag options and
  the update/archive/delete action URLs, `404` `PROJECT_NOT_FOUND` or `409`
  `PROJECT_ARCHIVED`. Only a response for the requested project hydrates the
  dialog: tag options are re-rendered, the form and the Archive/Delete forms
  are retargeted, and the complete model becomes the baseline through
  `setAppDialogBaseline()`, so every save sends every field. A load superseded
  by dismissal or a later open is dropped, and no open is accepted while a
  save is pending. `POST /projects/:id` answers `200` with the same model
  rebuilt from the saved record, `422` `PROJECT_INVALID` with field `errors`,
  `PROJECT_OWNERSHIP` with the refusal's own status, `404`, or `500`
  `PROJECT_UPDATE_FAILED`. After an acknowledged save the dialog closes
  without navigating and dispatches `project-edit-saved` on the document.

Hosts refresh from `project-edit-saved` with GET requests only, so a
confirmed save is never repeated, and leave unrelated filters, selections,
drafts and page state alone:

- **Project Detail**
  ([`project-detail-refresh.js`](src/static/client/project-detail-refresh.js))
  fetches its page again without the one-shot `edit`/`returnTo`/`notice`
  markers and replaces the `data-project-detail-region` regions only when
  every one is matched, plus the heading and document title. The Releases
  section, dialogs and feedback notice are untouched; scroll and focus are
  kept.
- **Projects**
  ([`project-edit-host-refresh.js`](src/static/client/project-edit-host-refresh.js))
  refreshes its live region at the current URL, so filters, view, page and
  scroll stay as shown. Focus lost with a replaced List title moves to the
  same project's title, or to the main content when the save moved the
  project out of the filtered results.
- **Project Assets** (same module) acts only on a save of its own project. It
  applies the saved title in place and re-reads only the Open locally link
  from a GET of the current URL, since a save can rename the project folder;
  the link is disabled until that answer arrives and the asset regions,
  selection and pending order are never replaced.
- **Dashboard** reuses its edit-saved recovery: a GET refresh of
  `[data-dashboard]` (described with Dashboard scheduling below), reporting a failed
  refresh as a saved project on a possibly stale page.

Projects, Project Assets and Project Detail report a failed refresh as a saved
project on a possibly stale page and offer Retry refresh, which only repeats
the GET.

Direct links keep working. A `/projects/:id/edit` page request (a modified
click, a copied link or an old bookmark) is redirected to Project Detail's
`/projects/:id?edit=1` deep link, carrying a `returnTo` only when its path is
`/projects` or that project's `/projects/:id/assets`. That deep link renders the dialog open
with the project's values; with a validated `returnTo` it renders a
`data-dialog-return-location` field, so a successful save navigates back to
the invoking page and a terminal cancellation follows the contract above. This
navigation belongs to direct-link compatibility only: an Edit action clicked
inside a host opens that host's dialog in place and never carries `returnTo`.
A native `POST /projects/:id` still redirects to the validated `returnTo` or
Project Detail.

**Local Project and Release Archive/Delete.** The controllers
[`project-archive.js`](src/static/client/project-archive.js),
[`project-delete.js`](src/static/client/project-delete.js),
[`release-archive.js`](src/static/client/release-archive.js) and
[`release-delete.js`](src/static/client/release-delete.js) share the invoking
page's Edit dialog and confirmation lifecycle. Project hosts are Dashboard,
Projects, Project Detail and Project Assets; Release hosts are Dashboard,
Calendar and Release Detail. Confirmation names the saved record and warns about
unsaved edits; it never saves them. Pending mutations freeze the dialog and
refuse overlapping actions rather than queueing them. One confirmation sends
one POST with `Accept: application/json`; native forms keep their existing
redirect/error behavior. The routers delegate business rules to the services
and classify established outcomes separately from unknown ones.

A clean refusal or established no-change failure preserves the draft. A
confirmed archive closes the dialog and dispatches `PROJECT_ARCHIVED_EVENT` or
`RELEASE_ARCHIVED_EVENT`; confirmed deletion uses the corresponding
`PROJECT_DELETED_EVENT` or `RELEASE_DELETED_EVENT`. Host controllers refresh their
own regions with GETs, retaining unrelated dialogs, filters and drafts. Project
Assets archive adopts its read-only region through the shared refresh above.
Dashboard, Projects and Calendar retain their host page; a clean confirmed
deletion on the record's own detail/assets page retires its content and follows
the server's list destination once. Failed host refresh offers GET-only Retry
without repeating the mutation.

A lost/unreadable answer keeps an entity-specific hold and its unsaved draft
across dismissal/reopening. Check again reads `GET /projects/:id/edit` or
`GET /releases/:id/edit`: an active/present result cannot release a request that
may still run. An archived or missing result can establish the current terminal
state, without attributing it to that request. Observed deletion retires the
record's own page and offers navigation rather than leaving automatically.
Project direct-link return navigation is additionally guarded by
`vetoAppDialogReturn(document, id, predicate)` in `app-dialogs.js`, so dismissal
cannot discard an unresolved/recovery hold or its draft. The shared Edit Release
dialog has no return-location navigation. Release holds also block the affected
record's Review & Publish and Dashboard scheduling; Delete holds block Posting
Helper launch and scheduling Undo.

The business boundaries remain distinct. Project Archive is a database-only
operational transition preserving `project_dir`; it does not inspect or move the
folder. Project Delete accepts an existing active or archived project, removes
its releases and owned metadata transactionally, and uses identity-checked
folder quarantine. A deleted row with incomplete folder cleanup remains a
deletion with a warning and explicit destination link; failed restoration keeps
a recovery hold that GETs cannot clear. Release Archive/Delete reject archived
releases and archived parent projects. Published releases may still be archived
or deleted when otherwise eligible; Release Delete removes the release and its
asset associations, leaving project files/assets intact.

**Asset Detail local actions.**
[`asset-edit-dialog.js`](src/static/client/asset-edit-dialog.js) owns Tag Save,
Project/Book primary-image Set/Remove, Rename, Move and Delete in the mounted
Edit Asset dialog. Enhanced forms request JSON; native routes remain supported.
A dialog-local coordinator refuses overlapping actions, captures each payload
before freezing controls, and keeps drafts separate from saved baselines.
Authentication, CSRF, project/asset ownership, archive eligibility, primary-image
eligibility and file safety remain with the existing routes/services, not the
browser. Rename and Move keep the asset ID, project and detail URL.

`refreshAssetViewer(document, { projectId, assetId, regions })` in
[`asset-viewer-refresh.js`](src/static/client/asset-viewer-refresh.js) reads the
current detail URL with GET and installs only the requested `tags`,
`primary-image` or `file` regions plus any regions still owed by an earlier
failed/superseded read. It validates identity and all required regions before
installation, returning `installed`, `failed`, `superseded`, `missing` or
`unavailable`. Starting a mutation invalidates older reads. The dialog and other
drafts stay mounted; file reconciliation updates metadata, links and media in
place where possible, rebuilding media only when its kind changes. Saved
baselines advance from acknowledged responses or authoritative GETs without
overwriting unrelated drafts. Retry refresh and Check again repeat only GETs.

Tag replacement calls `assetTagService.replaceAssetTags(assetId, tagIds,
{ expectedReview })`: a digest binds project, asset and canonical saved tag set,
and the repository compares that set inside the replacement transaction before
any assignment changes (`TAG_SET_STALE`, `409`). Viewer Rename/Move pass
`{ reviewed }`, and Delete calls `deleteAssets(projectId, assetIds, { reviewed })`
with an asset-ID-to-token map. The witness from
[`asset-delete-review.js`](src/services/asset-delete-review.js) binds project,
asset, category, relative path and source generation; the action service checks
it under the project lock before touching files. These are comparisons of
recorded state, not additional monotonic tag/location revisions: returning to
exactly the same witnessed state matches again. Primary-image Remove instead
uses `clearPrimaryImage(..., expectedAssetId)` with an atomic match against the
retained selection; Set retains its existing service eligibility checks.

*Since MR-4-WP5* Core compares that witness, in the transaction that records the deletion and in the one that deletes the assets (§9).

Lost Tag Save, Rename or Move answers keep all Edit Asset mutations held for the
life of this document; a GET describes saved state but cannot settle those
requests. Rename/Move recovery-required also keeps a hold pending folder
inspection. Primary-image actions reconcile their displayed saved state through
a GET and release refresh holds after installation, while still reporting that
an uncertain POST was not confirmed. Delete requires the shared submit
confirmation gate and leaves automatically only on clean server-confirmed
deletion. Cleanup-incomplete deletion offers a link and warning; an uncertain
Delete stays held, and a subsequent `404` retires the viewer without automatic
navigation. No recovery path resends a mutation.

**Project Assets Remove Missing.**
[`remove-missing-assets.js`](src/static/client/remove-missing-assets.js) enhances
the local confirmation for `POST /projects/:id/assets/remove-missing`.
`assetActionService.removeMissingAssets(projectId)` runs under the project lock
and removes eligible indexed missing records across the whole project,
independent of displayed filters. Published-release assets remain protected;
the repository transaction rechecks missing-record eligibility. This is database
cleanup, not file deletion or a scan. The client takes counts/IDs from the
acknowledged response and uses the shared Project Assets refresh. A lost answer
keeps a document-local Remove Missing hold across dismissal and refreshed
regions. There is no operation receipt: Check again can refresh observations
but cannot settle that request or enable another removal on this document.
*Since MR-4-WP1 (uncommitted over `47a22a96`, reviewed (MR-4-WP1-R1: REVISE), corrected by MR-4-WP1-C1 and formally
**ACCEPTED WITH ASSIGNED RECEIVERS**;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp1--stage-4-decisions-hold-log-correction-and-native-remove-missing-assets)):*
CreatorCrate Core decides and removes, through [`asset-action-client.js`](src/native/asset-action-client.js),
and Node has no implementation of it. A first short transaction only measures what the removal will hold. A single
`IMMEDIATE` one then decides and deletes: it refuses a project that is gone or archived, keeps the records of published
releases, leaves alone, uncounted, every record whose path is protected, and deletes the rest
(`persistence/missing.rs`). What protects a path, compared under `Names::Folded`, is an active item of native work
(`native_operation_items` with `pending = 1`) and active evidence of the outgoing processing writers
(`processing_recovery_evidence` with `lifecycle <> 'dispensable'`), with its artifact, source and destination paths.
Where the ids are too many for one reply, both lists are `null` and the page shows the counts.

*Transitional guard (MR-4-WP1-C1;
[record](docs/native/NATIVE-MIGRATION-PROGRESS.md#mr-4-wp1-c1--recovery-evidence-and-the-transitional-project-guard)).*
Web still holds the project coordinator around the removal, without ever waiting for it: while an operation this
process carries out itself holds the project, the removal is refused at once with 409 `PROJECT_BUSY`, and while Core
removes, such an operation of the same project and a processing Apply are refused the same way. A processing job
accepted before the removal began to hold the project is not refused any more; it runs, and checks its files, once the
removal has ended. Native Scan and every other project go on beside it. The user approved this caller of the
coordinator (§11) with the assignment of MR-4-WP1-C1. It is a Stage 5 retirement receiver of MR-D13, together with
the check at the prepare seam of MR-4-G1.

*Since MR-4-WP4* the removal and the renames and moves of single assets hold the coordinator together (§9): they go on beside
each other, and a second removal of the same project is refused as before.

**Settings category defaults.**
[`settings-category-delete.js`](src/static/client/settings-category-delete.js)
owns local Delete on Settings → Asset Categories. Confirmation uses saved name
and slug and explains the global/project-copy boundary in §8. It gates direct
submits as well as clicks, sends one JSON-requesting POST to
`/settings/asset-categories/:id/delete`, and retains ownership by default ID
while pending/unresolved. The affected row's Details/status/Delete, category
reorder and native Add are held; unrelated settings/rows remain usable. Delete
is also refused while its required list or save dependencies are busy/stale.
Confirmed deletion removes the row, then refreshes the list and preference
regions with GETs. A lost answer offers GET-only Check again: a present ID stays
held, while an absent ID settles only that it is gone. Default IDs are never
reused. Failed display refresh retains the confirmed outcome and offers Retry
refresh, without repeating Delete.

[`category-details.js`](src/static/client/category-details.js) autosaves the
complete name/slug pair on change, serializing a latest queued payload behind
an active save. It adopts only the matching details form, preserving text typed
after submission and the focused control/caret. Queued saves following an
acknowledged write use that write's saved pair as their review baseline; the
server's atomic comparison (§8) remains authoritative. A stale refusal keeps
the draft and exposes current saved details for explicit review. The host uses
`setCategoryDetailsLifecycle(document, { requestStarted, answerInstalled })` to
track what an answer can establish; receiving a replacement form alone does
not make its whole-page render newer than an installed list GET.

List reconciliation separates current category identity/eligibility from the
saved pair against which an unsent draft was reviewed. Reads have sequence and
local-change ownership: obsolete reads do not install, and current reads keep
busy, changed or unsaved row bodies and preference regions. The current list's
row metadata supplies authoritative ID/name/slug/enabled state unless a later
Details answer establishes newer saved details. Historical response slugs are
remembered as observations of that ID, not current choices; a new ID reusing a
slug is judged independently. Only enabled current defaults are eligible
Browser Default/Preview Category choices, enforced by their services. Removing
or disabling a choice preserves stored unavailable values and unsaved selections
with an accurate warning; reconciliation never saves a replacement preference.

[`settings-asset-category-preferences-fetch-save.js`](src/static/client/settings-asset-category-preferences-fetch-save.js)
acknowledges Save only from an OK redirected HTML response containing the
initiating preference region. A login page or unrelated `200` cannot advance
the acknowledged baseline. Before adopting a saved/refused render, the
cancelable `ASSET_CATEGORY_PREFERENCE_ANSWER_EVENT` lets the category host reject
obsolete category choices while retaining what the response establishes about
the stored value. A list GET sent during a preference Save cannot roll back
that Save's later acknowledgement. After a lost/unreadable or uninstalled answer,
`ASSET_CATEGORY_PREFERENCE_SETTLED_EVENT` reconciles the retained options once
the form is no longer busy. Lost/unreadable responses retain the last
acknowledged stored value and report uncertainty. These events and GET
refreshes never retry Save; only explicit
user changes submit new values. Native preference and Details forms keep their
POST/redirect or validation/conflict-render contracts.

New Release forms omit Published date. The `POST /releases` route passes
`publishedDate: null` to both creation service paths, so submitted form data
cannot publish a release during creation. Publication remains available through
the existing edit and explicit publish routes. The server sets `isFreshCreate`
on creation form models: initial list, standalone, and selected-assets handoff
forms are fresh; validation rerenders are preserved drafts. Create forms expose
this state as `data-release-create-fresh` for later client behavior.

The processing enhancement turns an Apply `202` response into a centralized
HTTP polling loop for that dialog. It renders queued/running progress and
terminal success, failure, or cancellation from job snapshots. Closing a
dialog requests cancellation only when its locally known job is `queued`, never
when it is known to be `running`. If close precedes the Apply `202`, the client
makes the initial queued-cancellation attempt; a `409` means the job started in
the race, so it is retained and polling resumes when the dialog reopens. No
SSE/WebSocket transport is used for processing progress.

**Processing result Refresh assets.**
[`processing.js`](src/static/processing.js)'s `refreshAssetsFromResult()` binds
the shared result control in
[`processing-dialogs.njk`](src/views/partials/processing-dialogs.njk) for Rename,
Convert, Image Workflow Editor, Watermark and Archives. It calls
`refreshProjectAssetsAfterMutation()` only: the dialog, inputs and result remain
mounted while filters, view style, selections (including hidden retained IDs)
and order drafts follow the shared contract above. Repeated clicks join the
pending refresh. Only `installed`, or a later owned `onRecovered` callback,
reports success; failure offers the same GET as Retry, and supersession waits
for the newer installation. A newer Preview/Apply/reset retires older refresh
feedback ownership.

Manual Refresh creates no Processing job, invokes no Apply and performs no
filesystem scan. The separate `rescanProjectAssetsAfterApply()` behavior remains:
completed Rename, Convert and Watermark run their existing automatic scan POST
before starting the shared GET; Image Workflow Editor and Archives do not gain
an automatic scan. No scan clears the processing recovery
gate. Refresh does not alter Apply eligibility, archived restrictions or recovery
authority; it displays the server's current asset index.

Dashboard Needs-a-date scheduling ([`dashboard.js`](src/static/client/dashboard.js))
writes through the JSON-only `POST /releases/:id/schedule`, sending the
rendered schedule as the expected value so a stale write is refused with `409`
rather than overwriting. Only a well-formed success echoing the request is
treated as confirmed; a lost, malformed or `5xx` response is *unconfirmed* and
is never retried. Every confirmed write, conflict, missing release or
unconfirmed outcome is followed by an authoritative `GET /` that replaces only
the `[data-dashboard]` region. The page shell and the hosted creation dialogs
(New Project, New Release, Manage signatures) are left in place, with their
listeners and unsent values, and a response missing any required Dashboard region is rejected
rather than partially installed. The client never adjusts counts itself and
carries over only page-session state (retained confirmations with Undo, unsent
dates and validation errors on rows still undated, the Projects status filter,
focus), then re-runs the Dashboard enhancers on the new region. Each scheduling
row controller subscribes to the mutation gate, so rows the refresh removes
are explicitly disposed rather than left for garbage collection. A retained confirmation's release is usually no
longer in any capped list, so the refresh names those releases in
`GET /?retain=<ids>` and the server renders their current title popovers in an
inert `<template>`, which the client swaps into the retained rows; a release the
server no longer renders is not retained. A page-level mutation gate admits one
write-and-refresh lifecycle at a time. When that refresh fails, a recovery
controller holds the gate so no row can write with possibly stale expected
values, and a status outside the region offers Retry refresh (a GET only) and
a plain reload link; only a successful refresh releases it. The scheduling
forms render disabled and are enabled only once this whole lifecycle is wired,
so a native submit never reaches the JSON endpoint.

The Dashboard's Projects status filters filter table rows in the page only when
the table lists every active Project; otherwise they remain links to the
filtered Projects page. Dashboard title popovers are the
Calendar information cards: [`info-cards.js`](src/static/client/info-cards.js)
binds them through Calendar's hybrid lifecycle: Dashboard titles are
Calendar-style button triggers, so hover shows the card at the pointer, a
click pins it, and an outside click or Escape dismisses it. Navigation goes
through the card's Open/Edit actions rather than the title itself. The
Projects List view reuses the same title trigger, card shell and enhancer
(re-applied after Projects live-region replacement) inside the Dashboard
Projects panel and table styles. Its Open/Edit actions live only in the card;
the row background navigates through the card's Open action. The column asset
Lists (Project Assets, Release assets and the Asset Library) use the same
trigger, card shell and enhancer on asset titles, re-applied after each
live-region replacement; asset navigation stays on the thumbnail, Details and
the card's Open asset action.

**Unified image viewer and Comic Reader.** Every image preview entry point opens
one shared viewer; there is no second production image viewer.

*One shell per document.* A page opts in with `{% set unifiedViewer = true %}`
and [`layout.njk`](src/views/layout.njk) then mounts
[`partials/unified-viewer.njk`](src/views/partials/unified-viewer.njk) once,
outside `#main-content` and every replaceable live region. It is a native
`<dialog>` bound by the shared app-dialog binder, which supplies `showModal`,
focus containment, Escape and dropdown precedence, the static backdrop, body
scroll locking (`app-dialog-open`) and opener focus return.
`enhanceUnifiedViewer()` in [`unified-viewer.js`](src/static/client/unified-viewer.js)
creates one controller per document, stored on the dialog element and reached
through `unifiedViewerFor(document)`; repeated enhancement is a no-op. The
controller runs last in the `creatorcrate.js` enhancer list, after the six host
adapters and after the separate video player (`enhanceAssetVideoPreview`,
`asset-video-preview-dialog`), which the viewer never opens or controls.

*Module responsibilities.* The controller owns sessions; participants it
creates observe its frozen change records (`open`, `navigate`, `update`,
`close`, each tagged with its session id):

| Module | Responsibility |
|---|---|
| [`viewer-sequence.js`](src/static/client/viewer-sequence.js) | Pure data model: normalizes server entries into frozen sources of items keyed by project + asset (+ optional page position), never by index or filename; `single` vs `sequence` mode; explicit `wrap` and `slideshow` flags; initial selection, stepping, skipping unavailable items, and live-refresh reconciliation (`reconcileViewerSource`). Revisions are opaque strings and URLs are server-provided root-relative paths, compared by equality only. |
| [`unified-viewer.js`](src/static/client/unified-viewer.js) | Dialog sessions: `open`, `close`, `next`/`previous`/`select`, session-bound `update`, header context (title, source label, View details link), Previous/position/Next, Arrow-key navigation, and replaced-opener focus fallback. It never fetches, renders media, schedules timers or reads page thumbnails, selection or filters. |
| [`viewer-content.js`](src/static/client/viewer-content.js) | Media for the current item only: `fetch` with a fresh token and `AbortController` per load, HTTP status and `image/{jpeg,png,webp,gif}` content-type validation, decode, then an object URL in the media region; loading/failed/unavailable status with Retry; session-local Original/Optimized quality selection (decoded before atomic replacement, retaining current media on failure); at most one neighbour preload. A result arriving under a stale token is released, not installed; every object URL, request and image it created is released on navigation, replacement or close. |
| [`viewer-viewport.js`](src/static/client/viewer-viewport.js) | Geometry of the shown image or gapless comic spread: contained, centred Fit (never upscaled past 1:1), button zoom, mouse/pen and touch pan, two-contact touch pinch, and Shift+Arrow pan bounded so no empty gap opens, re-measured on resize. Its single touch classifier also resolves Fit-state swipe and edge-tap navigation. |
| [`viewer-playback.js`](src/static/client/viewer-playback.js) | Explicit slideshows only (`slideshow` source with at least two available items): Play/Pause and a 2/4/6 s speed dropdown (4 s default), autoplay on open unless reduced motion is preferred, at most one session-, item- and generation-bound advancement timer that starts only once the slide is loaded. Manual navigation, a failed or unavailable item, zoom, Actual Size, a hidden tab and close pause it; nothing resumes these pauses except Play. A pending source-quality replacement suspends the countdown while keeping playing/paused state and speed; settlement starts one fresh interval. It advances through the controller's own `next`. |
| [`viewer-fullscreen.js`](src/static/client/viewer-fullscreen.js) | Native fullscreen on the dialog's inner card (`[data-unified-viewer-card]`, since a `<dialog>` cannot itself be fullscreen) with no re-creation or reload; Escape exits fullscreen before the dialog closes (an open dropdown still takes Escape first); close, destroy and late grants exit or release fullscreen; deferred focus return once fullscreen has gone; fullscreen-only idle hiding of overlay close, context and navigation controls without changing media Fit geometry. |

*Host adapters.* Each host module binds one delegated document click handler
(guarded by a per-document bound key), acts only on an unmodified primary
click on its own trigger attribute, builds a B1 source from server-rendered
data, and opens it with the clicked element as opener plus a host fallback
focus target. Modified and middle clicks keep the link's own navigation;
Details links, checkboxes, Role controls, info cards, release actions and
video tiles are never image triggers. Missing and unsupported files get no
image trigger: the server emits image viewer attributes only for a present,
previewable image with a server-built preview URL (`viewerTriggerAttributes`
in [`asset-presentation.njk`](src/views/partials/asset-presentation.njk)).
Comic covers and Read Comic links use host-specific Reader attributes; their
first-page previews never grant ordinary-image eligibility.

| Host (page) | Module | Entry points | Refresh path |
|---|---|---|---|
| Project Assets (`/projects/:id/assets`) | [`project-assets-viewer.js`](src/static/client/project-assets-viewer.js) | Image thumbnail → single image; comic thumbnail → reader; toolbar Slideshow → complete filtered image sequence | `refreshProjectAssetsViewer()` from the live-region engine |
| Asset Library (`/asset-viewer`) | [`asset-library-viewer.js`](src/static/client/asset-library-viewer.js) | Project-qualified image thumbnail → single image; comic thumbnail → reader; toolbar Slideshow → complete cross-project filtered image sequence | `refreshAssetLibraryViewer()` from the live-region engine (filters, sort, paging, history) |
| Asset Details (`/projects/:p/assets/:a`) | [`asset-details-viewer.js`](src/static/client/asset-details-viewer.js) | Image preview → single image (link or preview-only button); comic preview → reader | `observeAssetViewerRefresh()` in [`asset-viewer-refresh.js`](src/static/client/asset-viewer-refresh.js): installed `file` region, or gone (404/retired) |
| Release Manage Assets (`/releases/:id/assets`) | [`release-assets-viewer.js`](src/static/client/release-assets-viewer.js) | Eligible image thumbnail → single image; comic thumbnail → reader | `refreshReleaseAssetsViewer()` from the live-region engine |
| Release Detail (`/releases/:id`) | [`release-detail-viewer.js`](src/static/client/release-detail-viewer.js) | Eligible selected-image thumbnail → single image; selected-comic thumbnail → reader | `observeReleaseDetailRefresh()` in [`release-detail-refresh.js`](src/static/client/release-detail-refresh.js): adopted current render, or retirement |
| Project Detail (`/projects/:id`) release strips | [`project-detail-viewer.js`](src/static/client/project-detail-viewer.js) | Eligible strip thumbnail → single image, keyed by its release | none (strips sit outside every Project Detail refresh region); `project-deleted` retirement only |

Only Project Assets and the Asset Library have explicit slideshows. A single
source holds only the clicked image, so it shows no Previous/Next, position,
playback or wrapping, and Arrow keys do nothing. A slideshow source wraps and
holds every matching image in server order, not the rendered page, cards or
selection; videos and comics are never members.

*Authoritative data.* Media descriptors are produced only on the server:
Project Assets and the Library embed the full filtered `slideshowSequence`
JSON (`[data-project-assets-viewer-sequence]`,
`[data-asset-library-viewer-sequence]`) outside their live regions; the four
single-image hosts carry `data-viewer-*` attributes (project, asset, release
where applicable, filename, preview URL, original URL only when
inline-eligible, opaque revision, Details URL). The client never builds a
media URL. Item keys are `p:<project>|a:<asset>`, so equal filenames in
different projects stay distinct, and source keys add host context
(`project-assets:<project>`, `project-detail:<project>:release:<release>`), so
the same asset opened from two release strips keeps its own release. Each
host records the session id it opened and passes it to `update()`; the
controller ignores an update for any other session, so a refresh can neither
reach a closed or replaced session nor cross hosts. Hosts reconcile only
accepted, current responses (the live-region engine and the refresh modules
discard superseded ones). B1 reconciliation keeps unchanged media without a
reload, reloads on a changed revision or URL, updates a changed original
eligibility, re-selects or closes a removed slideshow item by its rules, and
closes a single image whose asset the authority no longer offers. Release
Manage Assets reconciles a matching eligible image against its installed
server descriptor, updating revision, media URL, original eligibility, title
and Details URL as appropriate. It closes when the asset is explicitly
rendered without an eligible image trigger. Absence from a paginated result
alone does not prove deletion: filtering, ordering or pagination may hide the
asset, even with identical filter and page parameters, so the open session
is preserved. An independently authoritative removal or retirement signal can
invalidate a source where the existing host lifecycle supplies one. Release
Detail's full saved-selection presentation is authoritative: it closes when
the saved selection no longer offers the asset; Asset Details persists a
gone asset so neither the viewer nor its old trigger can reopen it. No viewer
refresh adds a backend query or polling.

*Image rendition ownership.* The additive server `imageSources` descriptor
contains canonical `projectId`, `assetId`, `sourceRevision`,
`optimized: { url, revision, eligible }`, `original: { url, eligible }`, and
`toggleEligible`. The canonical source token and policy-aware optimized token
are distinct opaque 16-character lowercase hexadecimal values. The shared
normalizer validates identity, exact supplied route/query preconditions and
eligibility. Indexed eligibility does not guarantee filesystem presence or a
successful decode. Comics and videos never select image renditions; Krita has
no inline Original. No filename-derived URLs or browser-local quality preference
are used. A new image/slideshow session desires Optimized; desired quality
carries through slideshow items, including optimized fallback for an item
without an eligible Original. Displayed quality records only decoded media.

Original uses `/original?sourceRevision=<s>`; explicit Optimized uses
`/preview?rendition=optimized&sourceRevision=<s>&v=<r>`, even when normal Preview
is Original. Both use existing authenticated, project-qualified delivery and
source proofs; revisions are equality preconditions, never authorization or
content hashes. Supplied malformed/repeated revision values return 400 and
stale expectations return 409. Explicit delivery is private/no-store, rechecks
current authority and never substitutes a prior-policy optimized publication.
Original keeps its inline MIME allowlist and containment/symlink checks. Existing
observable filesystem race limitations still apply; streaming bytes are not
made immutable by revision tokens.

The content participant fetches and decodes a candidate while leaving the
current image visible. Each image attempt has a 30-second deadline and abort
ownership; session/item token, request identity and accepted rendition metadata
must still match before installation. A successful swap releases the obsolete
object URL. Failures retain usable media and permit explicit retry. A 409
quarantines the rejected descriptor and never automatically retries its URLs;
the current source remains visible with a refresh status until an existing
host's authoritative `update()` supplies changed metadata. The viewer adds no
refresh polling/controller. Metadata-only updates preserve pending work and
geometry; changed eligibility retires pending requests. The quality button is
between Fullscreen and View details, uses a stable Original source name,
`aria-pressed` for displayed Original and `aria-busy` while loading.

Viewport `replaceContent()` preserves Fit, zoom relative to Fit and the
normalized image point at the surface centre, then clamps pan to new bounds.
Explicit Actual Size retains scale 1 for the displayed rendition; it performs
no source fetch. Fullscreen ownership and stage geometry remain with the
existing fullscreen participant.

*Focus and cleanup.* Opening records the opener; closing returns focus there
or, when a refresh replaced or removed it, to the host fallback (same asset's
current thumbnail, the Slideshow button, the release title, the Preview
heading) and finally `#main-content`, never a disconnected or inert element.
Closing from fullscreen exits it first and completes focus return afterwards;
body scroll locking is released with the dialog. Closing or replacing a
session aborts pending fetches, discards late decodes, revokes object URLs,
clears the playback timer and resets the stage; the accepted retention is
one displayed rendition plus at most one pending replacement and one optimized
neighbour preload. Old decoded results are released immediately after a successful swap. Listeners are installed once
per controller and per host document, so repeated viewing adds none.
Project Detail's `project-deleted` retirement withdraws every strip trigger
before closing its session.

*Touch, fullscreen and responsive controls.* The viewport owns one touch
sequence from first contact until every contact lifts. Two contacts pinch
around their midpoint, one contact pans enlarged content, and a single contact
that started in Fit may swipe horizontally or tap an outer edge to navigate.
The controller maps physical sides through image sequence order or the Reader's
LTR/RTL direction and spread groups. Pinch/pan, multi-contact, cancelled and
invalidated sequences cannot also navigate or toggle chrome. Controls and
per-page Retry keep their own clicks and focus. The viewport uses implicit
touch capture and `touch-action: none`; non-passive surface touchmove handling
prevents a browser fling from consuming the next control tap.

A short pointer-scoped capture guard suppresses a consumed touch's follow-up
click, without blocking the next deliberate control interaction. Source,
session, item or content replacement cancels an in-progress gesture; geometry
changes rebase or invalidate it as appropriate. The shown item's first decode
into an empty viewport preserves a gesture that began while that same item
was loading. The loading surface covers the full stage so the first touch can
reach the classifier before pixels arrive.

The fullscreen participant asks that classifier to resolve the touch before
interpreting a viewing-area tap. A stationary tap reveals hidden fullscreen
controls even while enlarged, and suppresses its own follow-up click. Mouse
and pen retain their existing drag and chrome-click behavior. Dropdown Escape
has precedence, then fullscreen exit, then dialog close. Keyboard navigation,
zoom, bounded pan and focus return continue through the same controller and
participants. Compact wrapping tools, safe-area padding and failure/Retry
positioning keep controls usable without changing Fit geometry when fullscreen
chrome hides.

*Slideshow retirement.* The old `slideshow.js` controller, entrypoint imports
and exports, legacy state/listeners, `data-slideshow-*` scaffold attributes and
scaffold CSS are removed. Current `.slideshow-trigger` styling, host-qualified
trigger and sequence attributes, and server sequence ordering remain active.
Playback belongs only to `viewer-playback.js` in the unified viewer. Source
retirement tests check physical removal as well as compiled-bundle assertions;
tree shaking alone does not establish removal.

*Compatibility and persistence.* Viewer initialization is idempotent and
participant destruction releases owned requests, listeners, timers and object
URLs. Host enhancers keep their existing delegated handlers across accepted
live-region replacements. No viewer-transition migration, setting key, database
schema or browser record format is introduced. Existing image Preview and
Thumbnail policy, project/browser presentation choices, release membership and
order, publication authority and media source identities retain their existing
owners. Settings' Preview generation policy is separate from the image viewer's
session-local Original/Optimized choice and from slideshow playback. Image
quality starts Optimized for a new session; playback uses its existing session
speed/reset behavior, without a new persistent preference. Per-comic Reader
records keep their existing versioned keys and load/save semantics, including
the known non-atomic simultaneous cross-tab write limitation.

*Comic cover delivery.* Comic cards use the normal generated `/preview`
derivative, matching ordinary cards' Preview-first presentation. The shared
generation, settings, lifetime, SQLite publication and current-only HTTP
authority are documented in §12. Reader manifest/page delivery remains
independent below; a card cover does not grant ordinary-image eligibility.

*Comic cover presentation.* `buildAssetPreviewModel()` in
[`asset-presentation.js`](src/services/asset-presentation.js) supplies
`preview.comic.cover.urls.preview` through the existing `buildPreviewUrls()`.
Present indexed metadata and valid project/asset IDs gate that URL without
opening the archive. `cover.revisionHint` binds the indexed source, normalized
canonical format and effective cover policy; the policy-independent
`comic.sourceRevision` remains the Reader's change hint. Neither hint proves
the full canonical input or generated revision: delivery owns those checks.
Comics retain `previewable=false`, `kind=null` and null ordinary image URLs;
they never gain ordinary Image Slideshow membership. Discovered generated
comics follow this same contract.

Project Assets and both release hosts use the existing `gridCard()`/`listCard()`
image branches in
[`asset-presentation.njk`](src/views/partials/asset-presentation.njk).
Global Library uses its existing ordinary Grid/List branches; individual Asset
Detail uses its existing ordinary figure/image. Each host's ordinary CSS owns
sizing, aspect ratio, object-fit, Cropped/Uncropped behavior and clipping;
Detail retains its viewport-height limit. Server-authored NSFW blur applies
identically. There is no comic square wrapper, 512px cover cap or decorative
CBZ/CBR/CB7 overlay.

The ordinary `enhancePreviewMedia()`/`enhancePreview()` and
`markPreviewLoaded()`/`markPreviewFailed()` helpers own native image state.
Cards use native `src`, `loading="lazy"` and `decoding="async"` where their
ordinary images defer; Detail retains its established eager figure behavior.
Errors reveal the existing host fallback, with an accessible Reader anchor for
readable comics. There is no automatic retry beyond supported accepted refresh.
The custom comic fetch/Blob/observer loader, its initialization, legacy
thumbnail descriptor, macros and cover-only CSS are removed; there is no second
image loader or presentation system.

Project Assets, Library and Manage Assets retain accepted live-region
replacement. Asset Detail and Release Detail synchronize the native image
source and ordinary state within retained media, preserving unchanged images,
focus and request count. Source/policy/canonical-format hints change the native
URL when needed; accepted unavailable/withdrawn comic sources clear old pixels
and Reader authority. Release Detail withdraws ordinary image viewer descriptors
when release context or saved membership is lost, retaining the static native
image and Asset Details navigation. Superseded responses cannot revive withdrawn
viewer authority. Host lookup prefers
the visible Reader fallback on failure. Reader activation, keyboard focus,
Details navigation, selection drafts, membership and release order remain
host-owned and separate from cover loading. Project Detail release strips
remain image/video-only: there is no applicable comic card or new Reader entry
point there.

*Comic reader.* [`comic-source.js`](src/static/client/comic-source.js) fetches
and validates `GET /projects/:p/assets/:a/comic`, then adapts the server's
canonical page positions and full revision into a non-wrapping, non-slideshow
source. The server uses `getComicManifest()` and `getComicPage()`. Original page bytes
come only from revision-bound `.../comic/pages/:position`;
the browser never decodes an archive. The existing unified viewer owns CBZ/CBR/CB7
reading, direction, single/two-page layout and cover alignment. Spread geometry
belongs to `viewer-spread-layout.js`; page-specific loading/Retry and source
retirement retain request/decode ownership. Reader preferences are browser-local
per project/asset in `comic-reader-preferences.js`, validated and merged by edited
field into the latest record; this is not atomic cross-tab storage. Compact
reader dropdowns, overlay navigation and fullscreen close/footer chrome preserve
the media's Fit geometry when chrome hides. Original/Optimized quality selection
and Fit/Actual Size remain separate ordinary-image concerns.

*Known qualifications.* Fullscreen relies on the browser's Fullscreen API
(the button is hidden where it is unavailable) and is qualified in Chromium
only. Resource use is bounded by ownership and release rules, not by a hard
browser memory cap. Project Detail strips are never replaced in place, so an
edit elsewhere appears only after reload. Touch pinch/pan, swipe/edge navigation,
loading-stage gestures, fullscreen reveal and compact controls are covered by
automated Chromium pointer/touch input and emulated phone viewports. This does
not establish physical-device, WebKit or Firefox acceptance. Cross-host behaviour against the compiled bundle
is covered by [`unified-viewer.spec.js`](tests/browser/unified-viewer.spec.js);
each module and host keeps its own client and browser suites.

**Three asset modes**, resolved once by `resolveAssetMode(nodeEnv)` and
exposed to templates as `assetMode`:

| Mode | `NODE_ENV` | How the browser gets JS/CSS |
| --- | --- | --- |
| `production` | `production` | Hashed Vite bundle under `/vite`, resolved through the manifest |
| `development` | `development` | Vite middleware in-process: `/@vite/client` + `/client/main.js`, with HMR over the same HTTP server |
| `test` | anything else | The raw ES modules and stylesheet straight from `src/static/`, no build step |

The `test` mode is what lets the entire Vitest suite render real pages
without running a build.

**The Vite bundle entry** is [`client/main.js`](client/main.js), which
imports [`client/main.css`](client/main.css) (a single `@import` of the
application stylesheet) and the two static entry modules. So there is one
source of truth for client code, consumed either as raw modules or through
the bundler. [`vite.config.js`](vite.config.js) sets `base: '/vite/'`,
outputs to `dist/client`, and emits a manifest.

**Manifest resolution** ([`src/asset-manifest.js`](src/asset-manifest.js)) is
the strictest part of the client story, because manifest data becomes URLs in
rendered HTML. Every entry key, `file`, `css`, `assets`, `imports`, and
`dynamicImports` value is validated as a safe relative path — rejecting
backslashes, null bytes, `%`, `?`, `#`, `:`, leading `/`, and empty/`.`/`..`
segments — and every asset path is proven to resolve *inside* the dist root.
Import references must resolve to entries that actually exist. `entry(key)`
returns a frozen `{ js, css, preload, assets }` with static imports collected
depth-first and de-duplicated. Outside production the app installs
`createUnavailableAssetManifest()`, which throws if a template ever tries to
resolve a Vite asset in a mode that has no build.

**In development, Vite is a middleware in front of the app**, not a separate
server: `createDevelopmentViteServer` runs Vite in `middlewareMode` sharing
the Node HTTP server (so HMR uses the same port), and
`createApplicationRequestHandler` composes it with the app context so Vite
gets first refusal on each request and falls through to Express.

---

## 17. Testing architecture

Two suites with different jobs, configured by
[`vitest.config.js`](vitest.config.js) and
[`playwright.config.js`](playwright.config.js). Commands are in
[README.md](README.md).

**Vitest** ([`tests/`](tests/), `node` environment, no globals) is the
primary suite and covers several distinct kinds of test:

- **HTTP tests** (`*-http.test.js`) build a real app with `createApp` over a
  temporary directory and a migrated temporary SQLite file, then drive it
  with `supertest`. These are the main behavioral contract.
- **Service and repository tests** exercise a unit against a real migrated
  database, injecting fakes through the `createApp`/factory `opts` seam
  rather than mocking modules.
- **Storage tests** ([`tests/storage/`](tests/storage/)) target the path
  safety, atomicity, and symlink-refusal guarantees of §9 directly.
- **Migration tests** (`*-migration.test.js`) assert that a specific
  migration transforms data as intended — the schema history is covered by
  tests, not just by the runner.
- **Structural tests** encode architectural rules mechanically:
  [`route-boundary.test.js`](tests/route-boundary.test.js) (§6),
  [`app-construction.test.js`](tests/app-construction.test.js) (shared
  coordinator and single-instance wiring),
  [`asset-browser-parity.test.js`](tests/asset-browser-parity.test.js)
  (two pages must keep using the same shared macros),
  [`icon-contract.test.js`](tests/icon-contract.test.js),
  [`page-components.test.js`](tests/page-components.test.js) and
  [`visual-system.test.js`](tests/visual-system.test.js) (rendered-DOM
  contracts: one `<h1>` per page, no duplicate IDs, no nested interactive
  controls, no inline presentation styles, contrast and breakpoint
  containment).
- **Client-module tests** (`*-client.test.js`) import the enhancement
  modules and drive them against a synthetic DOM.
- [`vite-build.test.js`](tests/vite-build.test.js) runs the production Vite
  configuration with test-owned temporary output, validates emitted runtime
  dependencies and the manifest through the production resolver, and checks
  current viewer contributions and legacy absence without overwriting `dist`.

**Tests authenticate through the real routes.**
[`tests/helpers/auth.js`](tests/helpers/auth.js) logs in via `POST /login`,
extracts CSRF tokens from rendered HTML, and preserves cookie jars — it never
bypasses the security middleware. A parallel helper derives the
auth-disabled-mode CSRF token from the anonymous cookie and the pepper.
Unit tests targeting session internals may inject directly; integration
tests use the helpers.

**Playwright** ([`tests/browser/`](tests/browser/), Chromium, serial, single
worker) covers what a DOM simulation cannot: it boots a real server in both
development and production asset modes against temporary data directories,
verifies that Vite dev assets load and the HMR WebSocket opens, and that the
production build's hashed assets execute. It is a small smoke suite, run
separately and requiring an explicitly installed browser — not a second
functional suite.

---

## 18. The Windows "Open locally" helper

[`helper/windows/`](helper/windows/) is a **separate subsystem with its own
language, toolchain, and lifecycle**: the `OpenLocally` assembly and
`OpenLocally.exe` executable in `CreatorCrate.OpenLocally.sln`. It targets .NET
10 LTS (`net10.0-windows10.0.17763.0`), remains a Windows GUI (`WinExe`) application, and
has zero third-party production `PackageReference`s. It registers its URI
protocols per-user under `HKCU` and has an Inno Setup installer. Its canonical
production publish is a self-contained, unpackaged, multi-file `win-x64`
payload with the private .NET and Windows App SDK/WinUI runtimes included;
trimming, NativeAOT, and ReadyToRun are disabled. The installer recursively
preserves that validated publish tree and writes setup artifacts to a separate
directory, so its output cannot become its own input. The helper remains
outside the Node build, the Node test suite, and the server process.

The stable Inno AppId also defines the per-user uninstall identity under
`HKCU`. Setup reads that identity's `DisplayVersion` during `InitializeSetup`
and uses Inno's numeric packed-version comparison against the canonical
`MyAppVersion`: upgrades and same-version repair remain allowed, while a newer
installed helper blocks an older candidate before installation mutates files or
protocol registration. Missing or malformed installed version metadata is
logged and allowed as repair rather than silently treated as newer.

Direct inspection of the retained 1.0.0 and shipped 1.1.0 setup binaries,
cross-checked against their historical `[Files]` rules, proves that each
installed only `OpenLocally.exe` under the application directory. They shipped
no loose browser/CDP automation files or directories, and the current package
naturally replaces that executable. No manifest-backed obsolete file is known;
cleanup remains a D2B2 decision and no deletion rule is present in D2B1.

The existing Open Locally boundary remains **one versioned URI contract**:

```
creatorcrate-open://open?v=2&path=<absolute-windows-path>&select=<0|1>
```

The Open Locally web side of that contract is
[`src/util/open-locally.js`](src/util/open-locally.js) — a **pure string
builder** with no filesystem or database access and no
knowledge of `PROJECTS_ROOT` or any container path. It composes the absolute
Windows path from an operator-configured Windows projects root (stored in
`app_meta` via
[`open-locally-settings-service.js`](src/services/open-locally-settings-service.js))
plus the project directory and asset relative path, and it returns `null`
rather than an unsafe URI when validation fails. The helper independently
re-validates everything it receives; neither side trusts the other.

This design is why the server can run in Docker on Linux while the operator
opens files in Explorer on Windows: the server never resolves a host path,
and the helper never learns anything about the server's own layout. The
Open Locally pathway keeps no configuration of its own — the path is supplied
with every request. Social preparation maintains only its separately documented
per-user trust state.

[`downloads.js`](src/routes/downloads.js) serves the built installer from
[`downloads/`](downloads/) under **one fixed constant filename**; the route
never resolves user input, and an exported availability probe lets Settings
hide the download action when the artifact was not built into the image.

Changing the existing `creatorcrate-open://` URI contract means changing both
sides and bumping `v`; its helper pathway remains independent of the Node
application.

### Social-preparation activation and dispatch

Social preparation is an **additive** second protocol family handled by the
same executable, not a second helper:

```
creatorcrate-social://prepare?v=2&server=<origin>&intent=<opaque-token>
```

The activation envelope carries only the protocol version, the CreatorCrate
server origin, and a short-lived opaque intent. The helper strictly parses
that shape; a version it does not support produces update-required behavior.
Content, media, and bearer capability material never enter the activation URI.
Version 1 identifies the removed automated-browser lifecycle. Manual-companion
handoffs use version 2 even though the envelope fields remain minimal and
unchanged. The current helper rejects a structurally valid v1 activation with
`unsupported_social_workflow` before trust, redemption, staging, or manual
companion construction. There is no version fallback.

An authenticated, CSRF-protected browser may replace a launch intent only by
naming the exact current issued session. The service verifies that every
platform still owned by that session is `pending`, conditionally expires the
issued row, and creates the replacement through the shared validation,
content, snapshot, and platform-assignment path inside one `BEGIN IMMEDIATE`
transaction. The replacement receives a new session and intent; the old intent
cannot redeem. A redeemed session, including one already in `staging`, cannot
be expired through this path. The live-session unique index and conditional
state update serialize concurrent reissue/redeem attempts without changing
Release publication fields or activity.

The command dispatcher preserves the Open Locally isolation boundary. A
`creatorcrate-open://` activation takes its established path and does not
initialize social trust, HTTP, media, or manual-companion components.
The existing `--register` and `--unregister` commands stay independent.
`--register-social` and `--unregister-social` register only the
`creatorcrate-social` protocol. The production installer invokes both command
pairs around its lifecycle, with each quoted protocol command pointing to the
same installed executable. Unregister removes a scheme tree only while its
command is still owned by that executable.

### Unsupported v1 and manual v2 dispatch

The helper retains no implementation of the legacy v1 automated-browser
workflow. A v1 activation fails deterministically with
`unsupported_social_workflow` directly after strict URI parsing, before any
trust prompt, DNS or network activity, redemption, media sweep, or companion
construction.

The v2 activation takes a separate manual preparation path. Its production
composition owns only origin trust, the existing social HTTP/redeem/capability
clients, the local-media resolver, and the staging service. It has no Chrome,
remote-debugging, CDP, WebSocket-browser, readiness bridge, or platform-adapter
dependency. After one redemption it moves every targeted platform to `staging`,
resolves and immediately revalidates every selected asset in authoritative
server order, constructs an immutable in-memory manual-session handoff, and
then moves each platform to `ready`. The handoff retains the origin, release ID,
server-supplied release title, exact per-platform title/body, complete asset
metadata, provenance, and usable path; it exposes no bearer capability. Failure
of any required asset produces
`failed` for that platform and `cancelled` for the other unfinished targets,
never a partial `ready`. The native manual publishing companion is implemented,
and `ready` is reported only after its operator-ready boundary. At that terminal
server-preparation boundary, the helper-owned staging lease transfers to the
companion and remains held while its window is open; closing an already-ready
window does not report cancellation or imply that publishing occurred. When the
window closes, the local lease releases and normal 24-hour retention resumes,
without extending the server capability or session through the human publishing
period.

### Trusted CreatorCrate origins and capability use

First-use server trust is for one exact normalized HTTP(S) origin and persists
per Windows user. Scheme, host, and effective port identify distinct origins;
the store contains origins only. An unknown origin requires native confirmation,
and denial happens before DNS or network activity.

HTTPS uses normal platform TLS validation without a certificate bypass.
Plain HTTP is accepted only for approved loopback, private, or local
addresses; public plaintext HTTP is rejected. Sensitive social requests disable
redirect following. For a permitted plaintext hostname, the approved DNS
answers are pinned for the connection so a later resolution cannot rebind it.

The helper redeems an intent with `POST /social-prep/redeem`, sending the
intent in the JSON body. Its response is authoritative: the helper neither
recomputes title or body, reads `notes`, nor role-filters the asset
snapshot. The subsequent media/status capability is bearer authorization only.
Capability outcomes retain meaningful distinctions, including expired,
superseded, already-finished, and invalid states.

### Trusted local media roots

Origin trust never authorizes arbitrary local-file upload. For a
server-provided Windows candidate path, the helper correlates the candidate
with the asset snapshot `relativePath` to derive a local project root. The
exact normalized origin/root pair needs separate per-user approval in the
trusted-media-root store. The candidate must satisfy containment, reparse-point,
existence and regular-file checks, and an exact-size check.

A valid Strategy A source remains external source media. It is never modified
or deleted by helper cleanup.

### Authenticated media staging and cleanup

When the candidate is unavailable, invalid, or not trusted, Strategy B downloads
the immutable server snapshot through the authenticated media endpoint. The
bearer token stays in the Authorization header, never a URL. The response
streams into helper-owned temporary storage under a deterministic safe final
filename, first through a partial file and then finalization. Per-file and
aggregate limits are 2 GiB and 8 GiB respectively, and the helper verifies
the actual byte count against the snapshot. Within one session, each asset ID
is resolved once and reused only when all safe staging metadata agrees; a
contradictory repeated representation fails closed rather than reusing a path.

Helper-owned session directories use a safe derived identifier rather than
token material and carry an ownership marker. The helper validates the complete
configured staging-root-to-session chain as non-reparse before it creates,
reuses, or reads that marker; it never claims an existing unmarked directory.
While a process actively uses a session directory it holds the marker open for
shared read access without sharing writes or deletion. This prevents the live
marker from being deleted, renamed, or replaced; other active helper processes
may still hold the same read lease. A sweeper opens that marker with read and
DELETE access under `FileShare.None`, so it conflicts with owners and other
sweepers. It also opens the staging root and session directory without following
reparse points, validates their handle attributes, and pins both identities by
withholding delete sharing throughout cleanup. The marker remains intact while
expected top-level children are removed. Only after that succeeds does the
sweeper create durable recovery ownership metadata on the session directory,
mark the marker delete-pending, and release its handle. Windows releases owner
and sweeper leases automatically on process exit. Ending a preparation run
disposes its lease deterministically but does not delete successfully staged
media.

A successfully finalized download creates dedicated last-use metadata. Its
filesystem last-write timestamp is refreshed after finalization and after each
successful pre-use revalidation; those are the only events that extend the
retention clock. Completed media remains available through exactly 24 hours
after that timestamp and becomes sweep-eligible only after the boundary. The
on-demand sweep first acquires the directory lease and validates every child as
an expected top-level regular staging file or metadata file. It removes safe
abandoned partial files, and then deletes only expired, positively owned session
directories without recursive traversal. Any nested directory, reparse point,
or unexpected object fails closed. File replacement can at most make a
non-recursive file deletion fail. Final session removal is committed with
`SetFileInformationByHandle` against the already validated, pinned directory
handle; it never resolves the session pathname again. The pinned staging-root
and session handles prevent ancestor or session replacement during that final
window. If final disposition fails after marker removal, the recovery metadata
restores the ordinary marker; if recovery streams are unavailable, cleanup
retains the marker and directory instead of attempting unsafe final removal.
Older v1 marker directories without last-use metadata retain completed
files using their newest file/directory timestamp, while failed or partial-only
directories may be removed immediately. Missing directories and competing
sweepers are benign. Malformed or reparse metadata fails closed. There is no
daemon, service, scheduled task, or resident cleanup loop, and Strategy A
sources are excluded from cleanup.

Before the manual companion exposes media, it revalidates the exact
expected path, provenance, size, regular-file status, ownership/containment,
and reparse safety. Failures return stable codes instead of dropping an item.
A missing or size-mismatched helper-owned download can be restaged through the
same authenticated capability client; capability expiry remains authoritative
and requires a new preparation. External Strategy A sources are only
revalidated and are never copied, renamed, deleted, or silently restaged by
that recovery path. This local retention lifecycle remains separate from the
server attempt, which may terminate at `ready` immediately.

Native thumbnail extraction uses a separate side-effect-free read lease,
not the availability/recovery operation. Acquisition reuses the approved
expected-path, provenance, staging-ownership, and external-root trust rules,
then pins the validated boundary directories, ownership marker when applicable,
and exact regular file with non-delete-sharing Windows handles for the bounded
extraction duration. It performs no download, restaging, trust prompt, or
retention refresh. A preview failure is local to preview presentation and does
not change the prepared asset, selection, or drag eligibility. This lease is
the exclusive filesystem boundary for the Shell/ImageList preview pipeline
described below.

Mapped SMB drives are supported by validating final paths against a pinned
root rather than comparing them as text. Each boundary-to-parent directory,
the ownership marker, and the file are opened without following reparse points,
and `GetFinalPathNameByHandleW` (normalized, DOS volume name) is read from each
pinned handle. Only `\\?\X:\...` and `\\?\UNC\server\share\...` results are
accepted. Volume-GUID, device, relative, and malformed results, and `.`/`..`,
empty, or forward-slash components, are rejected. The boundary root's handle is
verified first. A local drive root must resolve to itself. A root that resolves
to UNC is accepted only when its drive letter is a remote mapped drive
(`GetDriveTypeW` is `DRIVE_REMOTE`) and that drive's `WNetGetConnectionW`
connection plus the root's relative components equals the final path, compared
component by component without regard to case. Every later directory, the
marker, and the file must resolve to their exact relative location beneath that
verified actual root. Anything else fails closed as `media_file_unsafe` and
shows the preview-failure placeholder. That includes disconnected or unmapped
drives, `SUBST` and other aliases whose final path is not the drive's own
connection, and a link inside the share. A trusted root configured as a raw
UNC path (`\\server\share\...`) rather than a drive letter is not supported for
previews and always uses the placeholder. Preview validation stays separate
from drag and availability: a placeholder never changes Status, selection, or
drag eligibility, which keep using the availability path described earlier.
Strategy B downloads land under the local helper staging root and preview
under the local-root rule. A share that cannot report the complete pinned file
identity and version still previews, but those pixels are never cached (see the
preview cache below).

### Native manual Social Preparation helper

Social Preparation v2 is implemented exclusively as a native manual publishing workflow. The helper supports manual copying of prepared social text, dragging prepared local files, and explicit **Mark as posted** confirmation back to CreatorCrate after the operator manually publishes. Close, Copy, and Drag do not mean Posted. The helper does not post to, control, or automate social websites. It strictly parses and trusts the activation origin, redeems the single-use intent, uses the protected capability APIs, resolves and stages media with the existing containment and reparse protections, and presents the native manual publishing companion. The companion preserves Patreon title/body separation and the exact X and Bluesky post text supplied by the server.

The production helper contains no Chrome discovery or control, remote-debugging support, CDP transport, browser WebSocket connection, DOM evaluation, automated typing or upload, browser readiness/approval bridge, platform adapter, or site-specific composer automation. It never exposes media URLs or bearer tokens as a fallback. The retained native operator-host and failure-dialog infrastructure provide desktop-safe manual UI only; they do not connect to or manipulate a browser.

### Release link editing from the Posting Helper

The Posting Helper can read and change the release-level Release link, stored
in the existing `releases.patreon_url` column. No column, migration, or token
type was added. Two capability routes in
[`social-prep.js`](src/routes/social-prep.js) name only the session. The
release is always derived from the authorized session:

```
GET   /social-prep/:sessionId/release-link  -> { ok, sessionId, releaseLink }
PATCH /social-prep/:sessionId/release-link  { releaseLink, expectedReleaseLink }
                                            -> { ok, sessionId, releaseLink, changed }
```

`releaseLink` is `null` when there is none. The PATCH accepts only an
`application/json` object with exactly those two keys, each a string or `null`.
Anything else is a `422` invalid-input refusal.

**Authority.** Core makes the same check as for a posting confirmation. It takes the same redeemed bearer, compared by digest
with the session's media token. The session must be inside its fixed 24-hour
`manual_confirmation_expires_at` window, which link reads and writes never
extend, and its state must be `redeemed` or `finished`. Token failures answer
`release_link_token_missing`, `_malformed`, or `_expired` (`401`) or
`release_link_token_invalid` (`403`). A superseded or expired attempt answers
`attempt_superseded` and any other state `attempt_not_link_editable` (both
`409`). The session must also still own at least one selected platform in
`ready` or `posted` (`409` `release_link_not_eligible`). The release must be
active inside a non-archived Project (`409` `release_not_editable`, `404`
`release_not_found`). Publication does not lock the link.

**Concurrency.** Core trims `releaseLink`.
Blank means clear, which is how the optional link is removed. Any other value
must be a valid absolute HTTP(S) URL (`422` `validation_failed` with
`invalid_release_link`). `expectedReleaseLink` is an opaque snapshot compared
exactly; only an empty string equals no link. If the stored link already equals
the requested one, the PATCH is an idempotent `changed: false` success whatever
was expected. Otherwise a mismatch answers `409` `release_link_conflict` with
`currentReleaseLink`. A match writes `patreon_url` and `updated_at` only, of an
active release of an active Project. Core verifies the token, the eligibility
and the expected link, and writes, in one `BEGIN IMMEDIATE` transaction.
A changed write logs `release.updated`. Posting state, platform rows,
scheduling, publication, assets, and other release fields are untouched.

**Compatibility.** Older helpers never call these routes. The helper's
`ManualReleaseLinkClient` accepts a rejection only when both its code and HTTP
status match the contract, with the exact JSON shape. A `404`, login redirect
(redirects are never followed), HTML fallback, or non-contract `2xx` to GET
therefore means an older server: the section reports that editing isn't
available and the rest of the companion is unaffected. Browser full-form saves
are guarded separately by `expectedPatreonUrl` (§6).

**Helper controller and ownership.** The orchestrator asks the production
runtime (`IManualReleaseLinkProvider`) for one `ManualReleaseLinkController`
per companion lifetime. A creation failure never prevents the companion from
opening. The native companion borrows the controller. The orchestrator disposes
it once, after the companion has closed, alongside the posting-confirmation
controller, which it never touches. The first load starts only after `ready`
has been reported, because the server authorizes link access only then. It is
fire-and-forget, so a failure becomes section state, never a preparation or
posting failure. Each request carries the bearer only in `Authorization`
through the trusted-origin `SocialHttpClient`. One deadline (the client's
request timeout) also bounds the response body, which is capped at 64 KiB and
must name the same session.

The controller keeps the exact stored value as the compare-and-set token and
compares the user's draft through the server's trimming rule. Loads and saves
are single-flight, and the draft stays editable throughout. Saving happens only
through the explicit **Save link** button; Enter in the field does nothing. A
save is confirmed only when the response returns exactly the submitted value.
States are Loading, Ready (clean or unsaved), Saving, Saved (or "already up to
date" for `changed: false`, or "cleared"), Invalid, Conflict, Uncertain,
Failed, and Unavailable:

- **Conflict:** the server's rejection proves nothing was written. The newer
  value is recorded, the draft is kept, and Save stays disabled until the user
  chooses **Use server link** (draft replaced) or **Keep my link** (the next
  explicit save deliberately replaces the newer value). **Discard edits**
  restores an unsaved draft outside conflicts.
- **Uncertain:** a lost, timed-out, `5xx`, malformed, or contradictory PATCH
  response triggers one bounded readback GET, never an automatic re-PATCH. The
  submitted value means Saved, the prior value means Failed (not saved), and
  anything else means Conflict. If the readback also fails, the section offers
  **Reload**, and the next reload or save reconciles through GET before
  writing.
- **Unavailable:** token, superseded, or not-editable rejections stop further
  requests ("Reopen from CreatorCrate"). Ineligible, archived, or missing
  releases and older servers use their own messages.

Disposal cancels in-flight requests, stops notifications, and waits for a
subscriber already running on another thread. The controller raises
`StateChanged` on worker threads. The companion's subscriber only posts one
coalesced window message (an interlocked latch) and never touches controls or
waits for the UI thread, so disposal cannot deadlock. The UI thread then
renders the controller's current state rather than a queued snapshot, and a
closing flag plus unsubscription precede disposal.

### Posting Helper tabs and refined presentation

The Release link card is release-wide and sits outside the platform tabs. It is
the last section of the scrolling content: below the platform content and
Assets, immediately above the pinned footer. Platform selection is a single-row
native `SysTabControl32` with one tab per prepared platform in authoritative
server order, starting on the first. The control supplies Left/Right and the
UIA Tab/TabItem pattern, and the companion maps Home/End to `TCM_SETCURFOCUS`.
Every switch arrives through `TCN_SELCHANGE`. The model keeps a separate asset
selection per platform, so switching repopulates Assets with that platform's
own selection. Switching never copies, posts, changes posting state, or
redirects a pending confirmation, which stays attached to its captured
platform. Dark and light owner-paint the tabs as CreatorCrate's view switcher.
High Contrast leaves painting to the system tab control with system colors.

The window adapts the refined web dialogs: a scrolling body and a pinned
footer. The release header (title wrapped to three lines, metadata), the
Content card (tabs, editors, Copy, posting group), Assets, and finally the
Release link card form one column inside a viewport above the footer, which holds the
aggregate, transient feedback, and Close. The column is centered and capped at
1152 logical pixels. The initial client size is 980 by 920 logical pixels. The
approved narrow target and supported minimum client size is 640 by 600, which
`WM_GETMINMAXINFO` reduces to the monitor work area if the display is smaller.
When the content needs more height, the body scrolls with its own vertical
scrollbar (not a tab stop) and the mouse wheel rather than compressing
controls. Keyboard focus that lands outside the viewport scrolls its control
into view; pointer focus never scrolls the page. Native text-bound sizes follow
both DPI and the Windows Text size setting (`TextScaleFactor`, clamped to
100–225%). The WinUI editors keep their own text scaling as described below.
In dark and light, the editors use the page-dark field inside a section, a
stronger border on hover, and an 8-pixel radius. High Contrast still uses
system colors everywhere.

Every native button is owner-drawn through one path that follows the refined
dialog actions in `creatorcrate.css`. Bodies are 36 logical pixels tall (30 for
the small Release link recovery actions, like the web dialog's conflict
actions) and align with fields and the column; each window adds a 4-pixel
margin holding the 2-pixel focus ring at a 2-pixel offset. Mark as posted, the
primary, is the dark outlined footer action: page fill, strong border, semibold
label, 6-pixel radius, and an accent border on hover. Copy, Save link, the
recovery actions, and Close are transparent outlined secondaries with an
8-pixel radius that take the hover surface. Presses move the body down one
pixel, and disabled labels are struck through. High Contrast draws the system
push-button frame with a system-highlight focus ring.

The Release link edit takes its accessible name, "Release link", from the
preceding heading. Its status line is a native live region that announces only
outcomes (saved, refused, failed, or needing a decision), never loading or
typing. When a button the user just activated hides or disables, focus returns
to the field. Enter activates only a focused push button, so it can never reach
Mark as posted from the field or tabs. Closing the window with an unsaved
Release link draft discards it without a prompt.

### Deferred social-preparation work

After a successful Release publication initializes at least one configured
Social Preparation target, a plain form post to the publication route redirects
once to the Release detail page with `prep=1`. That exact marker invokes the same
release-level publishing-companion action that remains available for explicit
use: client initialization removes only `prep` with `history.replaceState` and
submits the action once. The Review & Publish dialog asks for JSON and stays on
Release Detail: `socialPreparation.available` in the response submits that same
action once, after the first in-place refresh is adopted (never after a Retry
refresh, where the explicit action is on the page instead). The Social Preparation service projects the safe mode from current
session/platform state: active/non-reissuable attempts suppress reopening;
issued unredeemed intents use exact-session reissue; and failed/cancelled or
otherwise server-retryable work uses normal server-authoritative activation.
Only when Reopen is the authoritative action does the release-level reprepare
target the full safe configured set of completed `ready` and legacy `prepared`
platforms, preserving their existing deterministic order in one fresh session,
single-use intent, and v2 URI. The existing authenticated, CSRF-protected
activation and reissue routes remain the only mutation paths, and none of these
actions republishes the Release.

Activation, reprepare and reissue are keyed creations (see "Social
Preparation activation and reissue creation" in §8). Only the first commit's
response carries the fresh v2 URI; it replaces the page's ephemeral current
session ID before one best-effort `location.assign` attempt, so a later
reissue can name that exact session without a refresh, even when the
protocol call throws. A replay withholds the URI (`launchWithheld: true`),
and a status read names only the attempt (`creation.result`). Neither the URI
nor its intent is
written to markup or browser storage, and the browser attempt is never
interpreted as helper success or used to mutate preparation status. Each
action keeps one controller session, so a press while an attempt is
unresolved resends that attempt instead of starting another. Refusals (422
`CREATION_REJECTED`) and unconfirmed outcomes remain bounded local feedback
and cannot change Release publication metadata or activity.

The following work remains deliberately outside Milestone 2:

- production Patreon, X, and Bluesky adapters;
- real platform selectors and composer behavior;
- live Social Preparation polling or social-publication tracking;
- final submission, posting, publishing, and platform API posting;
- NativeAOT, ReadyToRun, and trimming decisions.

#### Partial Social Preparation checkpoint — pause/resume (WP-E)

This partial checkpoint is not completion of Milestone 3 or the full Social
Posting feature: **Milestone 3 remains incomplete**. It does not activate
production helper integration. The list above records the Milestone 2 boundary;
the following is the current restart status. A release may target multiple
platforms. `prepared` means a composer prepared for human submission, not posted;
normal final social submission remains human-operated.

The native manual-publishing workflow extends the persisted platform-state
vocabulary without rewriting that history. `staging` means the companion is
resolving and making outgoing content and files available; `ready` means those
materials are available for manual publishing. `ready` is terminal only for the
preparation attempt and is not evidence that the operator posted or published
anything. `posted` is separate current-state evidence created only by explicit
operator confirmation, with its first server UTC time stored in `posted_at`.
Legacy `prepared` rows and `prepared_at` timestamps keep their original
browser-composer meaning and are never interpreted as posting evidence.

`release_social_platforms.is_selected` records the release's current platform
selection independently of preparation and posting history. Existing rows
migrate as selected. Exact-set replacement retains deselected rows and their
lifecycle fields, and reselecting a row restores selection without resetting
that history. It rejects deselection of a target owned by a live `issued` or
`redeemed` preparation session. New and Edit Release own and save platform
selections through the release service in the same SQLite transaction as release
metadata and any selected assets. Edit also offers its saved selected platforms
when they are no longer globally configured. A submitted presence marker
distinguishes an intentional empty selection from a request that does not own
the control. Review & Publish renders shared preparation details once and
summarizes saved selected platforms; publication uses that same saved
selected-platform set.

The manual lifecycle is `pending -> staging -> ready`, with `failed` and
`cancelled` allowed while work is pending or staging. `staging` participates in
the existing 15-minute inactivity and 30-minute hard-deadline recovery policy;
`ready` is terminal and immediately contributes to finishing the redeemed
session, so manual composition after handoff cannot extend the capability.

Redeeming a v2 manual session also fixes a distinct 24-hour
`manual_confirmation_expires_at` deadline on the already-redeemed bearer digest.
The preparation/media capability remains governed by its existing shorter
deadline and redeemed-state rules; finishing a preparation session does not
reopen media or preparation-status authority. The confirmation-specific
authentication path accepts only redeemed or finished, non-superseded sessions
within the confirmation deadline. In one `BEGIN IMMEDIATE` transaction,
`POST /social-prep/:sessionId/platforms/:platform/posted` reauthenticates that
narrow authority, verifies current target ownership, and changes only `ready ->
posted`. The POST accepts no request entity: positive `Content-Length` or any
`Transfer-Encoding` framing is rejected before confirmation. Repeating a
`posted -> posted` transition returns the original `posted_at`. The
matching confirmation-specific GET provides canonical readback when a committed
POST response is lost.

Manual Social Posts completion is a selected-platform aggregate, not Release
publication: at least one currently selected platform must exist and every
selected platform must have a current `posted` row. Unselected configured
platforms and deselected historical rows do not contribute. Explicit reprepare
honors the requested platform subset. Selecting a posted target creates fresh
session ownership, resets only that target to preparation state, and clears
only its `posted_at`; other posted targets retain their evidence. Each selected,
currently configured Posted target exposes
an explicit per-platform `Prepare another post` action. This targeted action is
the only normal UI path that intentionally starts a new attempt and clears that
target's posting confirmation; unrelated Posted targets remain untouched. An
untargeted ordinary reopen continues to cover
only `ready` and legacy `prepared`, so it cannot silently clear posting evidence.

The production v2 helper presents one raw-Win32, resizable manual publishing
window on the existing `NativeOperatorUiHost` STA/input-desktop path. The window
shows release/origin identity, switches only among the authoritative prepared
Patreon/X/Bluesky targets, copies the exact immutable prepared strings, and keeps
ordered asset selections mapped to the prepared asset objects for the later drag
package. `NativeFailureDialog` and this companion share the single
`NativeUnicodeClipboard` CF_UNICODETEXT implementation. The companion contains
no browser, CDP, adapter, embedded web surface, upload, or publish behavior. Its
asset report is also the source for generic Windows filesystem drag/drop. A
native `SysListView32` `LVN_BEGINDRAG` notification snapshots the full selected
set through stable prepared-asset ordinals in authoritative server order, feeds
that immutable snapshot into the existing drag coordinator, asynchronously
revalidates it through the WP4 availability path, and returns to the same STA for
copy-only OLE `CF_HDROP` dragging.

The companion's native visual layer is deliberately local to that window and
reuses CreatorCrate's web hierarchy rather than introducing a helper-wide UI
framework. In Windows dark app mode its page, surface, card, hover, border,
text, cyan/violet accent, focus, success, and danger values map directly to the
authoritative tokens in `src/static/creatorcrate.css`. Windows light app mode
uses a restrained companion-only adaptation of the same hierarchy and product
accents; it is not a canonical or pre-existing CreatorCrate web palette. Windows
High Contrast takes precedence over both palettes and uses system window,
text, highlight, highlight-text, and disabled-text colors with native focus
indicators and meaningful status text. Owner-drawn companion Buttons delegate
their High Contrast frame to the Windows system button renderer and use system
button-face, button-text, disabled-text, and focus cues rather than decorative
CreatorCrate colors.

The A1 hierarchy placed compact release identity above one Content card, then
Assets, then the footer; the refined presentation (see "Posting Helper tabs and
refined presentation") keeps that order, adds the release-wide Release link card
after Assets as the last scrolling section before the footer, and replaces the
A1 sizing below. Content begins with its platform tabs.
Patreon title and body, or the X/Bluesky post,
each put the model-backed Copy button in the field header immediately above the
reusable WinUI editor. The platform posting status, action, and measured helper
guidance follow the editor as one bounded group; canonical aggregate completion
is displayed as readable text at the left of a compact divided footer, with the
secondary Close action aligned at the right. The footer background and divider may
span the full window, while aggregate text, operational feedback, and Close align
to the bounded A1 content column. The footer normally uses 12 logical pixels of
vertical and 16 logical pixels of column-relative horizontal padding and adds a measured,
bounded second line only for transient operational feedback. A1 native layout
kept an 820 by 754 logical client minimum (now 640 by 600 with a scrolling body), shared normal height growth
between the post editor and Assets, bounds editor and Assets growth on very tall
windows, and centers a main column capped at 1152 logical pixels on wide windows. A2 removes Select
All and adds selection count and drag guidance to Assets. B1 owns the ListView
header, B2A owns responsive columns, B2B owns selection chrome, and C owns final
button, footer, and native chrome styling.

Package C1 establishes the native Button hierarchy without replacing any Button
HWND: Mark as posted and its reconciliation-only Retry confirmation state are the
single primary action role, while model-backed Copy actions and Close use the
restrained secondary role. Dark and light modes provide distinct normal, hover,
pressed, keyboard-focus, and disabled treatments; pressed geometry and visible
focus cues supplement color changes. The compact footer retains the controller's
server-authoritative aggregate, may use the existing success role only for the
readable all-posted message, and does not infer completion from preparation actions.

Package C2A themed the former Platform `ComboBox` and its dropdown popup. That
control has been replaced by the native platform tabs described in "Posting
Helper tabs and refined presentation", so its ComboBox and `ComboLBox` theming no
longer exists.
Package C2B completes the code implementation of the whole-window presentation
system without replacing native controls or changing A1 geometry. Native typography
has four DPI-aware logical-pixel roles built through one GDI path: a 20-pixel
semibold release heading, 12-pixel semibold section headings, 14-pixel normal
labels/body controls, and 12-pixel normal supporting text. These logical-pixel
values become negative `LOGFONT` heights at the current window DPI; they are not
point sizes and do not add a Windows Text Size multiplier. WinUI continues to own
its separately documented 16-effective-pixel accessible text scaling.

C2B also makes the shared presentation hierarchy explicit: the page surrounds
12-pixel-radius section surfaces, each section uses a compact inset raised header
panel with an 8-pixel radius, and nested editor/ListView details use the raised
surface and six-pixel control radius where the owning control safely supports it.
The native and WinUI sides now share section, nested, normal-border, strong-border,
text, muted, focus, success, and danger roles. Primary field labels and selected
asset information remain primary text; release metadata, helper guidance, and
supplementary status remain supporting text. Ready/confirming/posted/unknown state
is still stated in text, with success or danger color only as a supplement.

Dark and light use the same structural hierarchy. High Contrast bypasses C2B
decorative section panels and radii, keeps system colors/focus/selection
authoritative, and removes WinUI decorative resource overrides. Theme refreshes
reuse the production native HWNDs and both WinUI islands. Automated role, real-HWND
font, 96/144/192-DPI construction, native/WinUI resource, transition, accessibility,
and lifetime coverage verifies objective behavior but did not establish subjective
visual quality. Integrated manual visual acceptance has passed through user desktop
inspection of the completed visual packages, including the content-aware Assets
viewport correction and executable/window icon. The later real browser drop proves
the production generic multi-file source path; the earlier one-file outcome is not
reproducible as a generalized source defect. WP10D clean-machine, offline-runtime,
prerequisite, and installer validation remains outstanding.

A1 changes layout and hierarchy only. B2A keeps the native report columns
responsive to the actual ListView client width: File is the flexible primary
column, Role, Size, and Status retain compact DPI-scaled widths, and Path/staged
name remains available within a bounded useful region. If the useful minimums
exceed the viewport, the existing native horizontal scrolling remains the
overflow mechanism. Automatic sizing runs only when ListView client geometry or
DPI changes, so ordinary selection, posting, preview, and platform refreshes do
not overwrite a manual header-divider adjustment; native column reordering
remains disabled. B2B keeps the native `LVIS_SELECTED` item state authoritative
and extends the production ListView custom-draw path without replacing native
thumbnail or text painting. In dark and light modes, every selected row retains
a full-row selected surface after keyboard focus leaves the ListView and receives
a clipped, DPI-scaled CreatorCrate accent edge at the visible client leading edge.
The edge is decorative only; native focused-item state and system focus painting
remain separate from selection. High Contrast bypasses the custom selected-row
surface and accent entirely so Windows supplies system selection and focus colors.
B2 is complete through B2A and B2B; Package C1 button/footer styling, C2A
Platform selector presentation, and C2B whole-window presentation harmonization
are code-complete, and their integrated manual visual acceptance passed through
user desktop inspection rather than automated aesthetic proof. Visual redesign was
not drag/`CF_HDROP` fix evidence and no production source fix was needed: later real
browser acceptance proved the unchanged generic multi-file drag path. Individual
destination acceptance and WP10D installer/deployment validation remain outstanding;
this visual acceptance did not finalize the installer.

The executable embeds the supported Common Controls v6 dependency through its
MSBuild `ApplicationManifest`; no adjacent arbitrarily named manifest controls
activation. The raw-Win32 window uses DPI-scaled Segoe UI heading, body/control,
section, and metadata fonts plus one bounded owner for its GDI brushes/fonts.
Documented control-color, common-control theme, and custom-draw paths theme the
platform tabs, action Buttons, status, and native
asset ListView/report control without changing its keyboard or multiple-selection
semantics. Native click, Ctrl, Shift, and keyboard selection retain every valid
visible row by stable ordinal, including an unavailable row explicitly selected
by the operator. All available assets start selected; unavailable assets start
unselected. The operator adjusts each platform's selection through the native
ListView, and Assets shows `N of M selected` for all displayed rows plus guidance
for dragging the selected set or explaining an empty or unavailable selection.
The unchanged production multi-file path was later proven through a real browser
drop; the earlier one-file result is not a generalized source defect. Report rows
expose File, Role, Size, Status, and Path/staged-name text;

The report header remains the ListView-owned native `SysHeader32`, resolved with
documented `LVM_GETHEADER`; it is not replaced and retains native column and
accessibility semantics. Because that header sends `WM_NOTIFY` to its immediate
ListView parent, a narrow ListView subclass routes only the real header's
`NM_CUSTOMDRAW` notifications to an `NMCUSTOMDRAW` handler, while top-level
ListView notification validation remains unchanged. Dark and light modes use
documented prepaint, item-prepaint, and postpaint stages to paint the existing
labels, restrained dividers and bottom edge, and unused trailing header area
from companion theme roles. Parent-relative item rectangles are mapped into the
Header client before that trailing area is calculated; mapping failure skips the
trailing fill. High Contrast returns to system/native header drawing. B2A owns
responsive column sizing while B2B still owns selected-row chrome; this header work
did not change drag behavior or Package C chrome. Later browser acceptance proved
the unchanged generic multi-file path independently.

the File column now combines that filename with a DPI-scaled native thumbnail or
purpose-specific placeholder from a 32-bit-alpha ListView ImageList. Image
previews are extracted with `IShellItemImageFactory` only while one reviewed
`ManualAssetPreviewAccess` read lease pins the validated pathname. The UI installs
the placeholder and enqueues every preview request; only a background worker may
acquire a fresh lease and then consult the cache. Each lease exposes immutable
cache identity derived from its already-pinned handle: volume serial, 128-bit file
ID, verified size, and handle-reported change time. A same-path, same-size file
replacement or in-place content change therefore cannot authorize stale pixels.
If the filesystem cannot provide the complete strong identity and version, that
acquisition remains previewable through Shell extraction but is not eligible for
cache lookup or insertion. Two dedicated background threads are configured as STA
before either thread starts; each then balances its successful explicit
`CoInitializeEx(COINIT_APARTMENTTHREADED)` call with one `CoUninitialize`. These
workers bound the Shell work; on a miss each copies the returned HBITMAP into CreatorCrate-owned
BGRA pixels, releases the Shell bitmap and COM interface, and then disposes that
extraction's lease. A small synchronized per-window LRU stores only copied pixels
keyed by stable asset/path/provenance/expected-size, requested pixel size, and the
proven pinned-file identity/version. It never stores a lease or filesystem handle.

Preview requests and results carry the window generation, platform identity,
stable asset ordinal/reference, and DPI pixel size. The UI applies a result only
when all identities still match, so platform switches, DPI changes, and close
discard stale completion safely. Unavailable assets, non-image files, preview
access failures, and Shell extraction failures use distinct neutral/generated
placeholders; none changes Status, selection, prepared availability, drag
eligibility, server state, retention, staging, or capability use. Preview failure
has no network or restaging fallback. DPI and theme changes recreate the
ImageList/placeholders; each accepted request reacquires preview access and may
then use same-size cached pixels for the unchanged pinned file, while
one 256-item budget bounds all accepted work across the request queue, active
Shell extraction, and completed results awaiting the UI. Completed-result storage
has its own 64-item bound; overflow is discarded without blocking Shell workers
and releases its total-budget charge. A single interlocked notification latch
coalesces result-ready window messages, and the drain resets then rechecks the
bounded result queue so a completion racing that reset cannot be stranded.
Window shutdown synchronizes request acceptance with queue completion, drops
queued work, lets an active Shell call release its lease safely, discards late
results, and destroys the ImageList/cache after the workers finish. The documented DWM immersive dark-mode window attribute is
best-effort and nonfatal. DPI, system-color, theme, and settings notifications
rebuild the scoped resources and recalculate the header, framed
platform/content and asset sections, and footer layout.

Window creation, required controls, initial content, visibility, and the usable
message-loop boundary all precede the server `ready` writes. After those writes,
server state remains terminal `ready`, while a narrow companion availability
service retains the capability solely for WP4 revalidation and controlled
restaging until the operator closes the window. A pre-ready presentation failure
reports a bounded preparation failure and never reports `ready`; normal closure
after `ready` does not relabel the completed attempt as cancelled.

Manual-social failures carry a bounded structured diagnostic beginning at v2
activation-URI parsing and continuing through redeem parsing, preparation, command
dispatch, and process-level reporting. Stable machine
codes remain available alongside fixed stage and reason vocabulary, optional safe
platform/asset ordinals, validated numeric release identity, and numeric HTTP
status. The existing native failure dialog presents and copies that safe context,
and stderr receives the same bounded report when available. Raw activation URIs,
intent or media tokens, response bodies, outgoing social text, filenames/paths,
credentials, protected URLs, exception messages, and stack traces are never
displayed or logged by this path.

The production Windows helper treats native companion usability as the final
precondition for `ready`. After redeem and `staging`, it resolves, stages, and
revalidates the authoritative content and ordered assets, opens one resizable
raw-Win32 companion on the existing `NativeOperatorUiHost` STA/input-desktop
path, and waits until the main window and required controls are visible and
usable. Only then does it write `ready` once per target. The server runtime stays
locally owned until window close only so selected media can use the approved WP4
availability operation; it performs no later platform-status writes. Closing an
already-ready window therefore does not write `cancelled` or claim that
publishing occurred.

`ManualSocialSession` remains the immutable source for Patreon title/body and
X/Bluesky post text. Copy commands use those exact strings through the shared
native Unicode clipboard implementation rather than reading rendered controls.
The helper retains the redeemed posting-confirmation authority separately in a
private companion-lifetime client; the bearer, session identifier, and optional
server deadline do not enter `ManualSocialSession` or native presentation rows.
A narrow controller exposes independent Ready, Confirming, Posted, and
confirmation-unknown state for each captured platform. Its empty-entity POST
uses the confirmation endpoint directly, while an ambiguous POST is reconciled
through the matching authenticated GET before Posted can be shown. A lost or
unreachable response never implies Posted, retries from unknown reconcile first,
and only canonical server responses supply `posted_at` and replace the retained
selected-platform completion aggregate. The helper accepts that aggregate
only when its non-negative integer counts are ordered and `isComplete` exactly
matches `totalCount > 0 && postedCount == totalCount`. The controller serializes
complete cross-platform confirmation workflows—including an ambiguous POST and
its reconciliation GET—so the last completed local workflow retains the newest
authoritative aggregate without assuming that counts are monotonic. The
orchestrator remains the controller's sole owner and disposer; the native
companion borrows it only until the companion closes.

The native companion exposes one explicit per-platform **Mark as posted** action.
That action is enabled only for the current Ready or confirmation-unknown target,
captures that platform identity, and runs the controller workflow off the native
message loop. The UI shows Posted only after canonical server acknowledgment;
ambiguous delivery remains confirmation-unknown and offers the controller-owned
reconciliation/retry path. Switching platforms while a request is pending changes
only the displayed platform, while the eventual response remains attached to the
captured target. Close, window X, Escape, copy, drag, platform switching, and the
preparation `ready` transition never invoke posting confirmation. The controller's
retained server aggregate alone drives the compact count and all-posted message;
the all-posted state leaves the window open for review and Close.

The companion keeps server asset order and maps native multi-selection directly
to the prepared asset objects. At `LVN_BEGINDRAG`, the complete current native
selection is resolved in authoritative order; any unavailable selected row
rejects the whole drag locally before coordinator preparation, while an eligible
set becomes an immutable selection snapshot. The retained WP4 availability path
then remains authoritative for later revalidation. Helper-owned files may be restaged
only through the retained authenticated WP4 path; external files are only
revalidated. The dedicated OLE data object exposes only Unicode `CF_HDROP` in
movable `HGLOBAL` storage and creates independently owned storage for every
`GetData` call. `DoDragDrop` offers COPY only. No browser, CDP, or platform
adapter dependency exists in this v2 path.

A production-window component regression drives the real `SysListView32` with
native left-button messages and crosses `SM_CXDRAG`/`SM_CYDRAG`; Common Controls,
not the test, generates `LVN_BEGINDRAG`. It proves that an unmodified drag from an
already selected row preserves the full native multi-selection at that boundary,
while click completion collapses to that row and dragging an unselected row makes
it the sole selected drag target. `LVIS_SELECTED` remains the only selection
authority, so Ctrl/Shift pointer selection and keyboard navigation stay native.
The regression stops at the immutable coordinator snapshot. A later real physical
pointer drag from the production companion into a browser/web destination proved
the generic CreatorCrate OLE delivery boundary: all three initially selected
available assets arrived in Release/list order, repeatably, regardless of which
selected row began the drag. The original one-file outcome is therefore not
reproducible as a generalized CreatorCrate source defect; this evidence does not
guarantee that every destination accepts every file or preserves the same semantics.

Package B adds an opt-in proof-only local native window beside the unchanged
production companion. On the companion STA and message pump it registers a real
`IDropTarget`, accepts COPY-only `CF_HDROP` (`DVASPECT_CONTENT`, `lindex=-1`,
`TYMED_HGLOBAL`), calls the incoming `IDataObject.GetData`, enumerates the received
`HDROP` with `DragQueryFileW`, and releases the caller-owned `STGMEDIUM` before
returning. The drag-proof fixture availability provider is local-only: it validates
the three real generated fixture paths in incoming snapshot order and still rejects
the unavailable fourth row. The receiver never copies or moves files. This harness
isolates real production `WindowsFileDrag`/`DoDragDrop` delivery from browsers; the
local harness is diagnostic/test infrastructure and is not a prerequisite for the
production result already demonstrated through the real browser drop. Patreon, X,
and Bluesky remain destination-specific manual acceptance boundaries.

When helper-owned media exists, `SocialMediaStager` transfers its existing
exclusive marker lease to the companion. The terminal preparation attempt is not
reopened; its capability remains encapsulated by the local availability service
until close and expiry remains authoritative. The companion releases the local
lease only after pending preparation and any active `DoDragDrop` have ended,
then the existing 24-hour last-use retention policy again governs sweeping.
Successful, cancelled, and rejected drops do not shorten that lifetime. External
source files never produce or receive this lease and remain untouched.

The raw-Win32 companion now uses two production WinUI 3 `RichEditBox` islands as
its only social text presentation surfaces: one reusable Patreon-title surface
and one reusable Patreon-body/X-post/Bluesky-post surface. The islands share the
companion STA dispatcher and XAML environment, use
`DesktopWindowXamlSource`/`SiteBridge` for parenting, and take their physical
bounds directly from the current native `NativeCompanionLayout` title/body
rectangles. Platform switching updates the plain-text documents, accessible
names, visibility, and tab participation without recreating either island. The
immutable `ManualSocialSession` strings remain authoritative; dedicated Copy
buttons continue to write those exact model strings rather than reading XAML
documents, while presentation-only newline conversion is confined to the
display boundary. Those two islands inherit CreatorCrate's visual language from
the same palette hierarchy as the native companion: in dark mode the section
surface frames a nested raised graphite surface with the authoritative primary text,
subtle/strong borders, and focus-blue values from `creatorcrate.css`; light mode
uses the existing companion-only card, surface, text, border, and focus
adaptation. High Contrast is detected by the native `SPI_GETHIGHCONTRAST` theme
boundary, switches each island to `ElementTheme.Default`, removes every
CreatorCrate foreground/background/border/focus resource, and clears any
previously resolved editor brush values. Text, background, selection, and focus
then remain owned by Windows system resources.

Both content surfaces use 16-effective-pixel Segoe UI Variable Text with normal
body weight, while the Patreon title uses the same size and semibold weight. A
12-by-8-effective-pixel inset, one-pixel border, six-pixel corner radius, and
1.35-times document paragraph line spacing apply inside the existing native
island rectangles; paragraph before/after spacing remains zero so model-owned
blank lines keep their meaning. Wrapping and the standard WinUI vertical
scrollbar remain enabled, horizontal scrolling remains disabled, and focus keeps
the WinUI system focus visual plus the CreatorCrate focus-border resource.

Each visible `RichEditBox` is a UIA Control-view `Edit` with class
`RichEditBox`, a platform-specific accessible name, `TextPattern`, current text,
read-only text attributes, selection ranges, and keyboard focus. The hidden
Patreon title is removed from Control view as well as tab and hit-test routing
for X and Bluesky, then restored on Patreon without recreating its island.
Out-of-process Windows UI Automation exercises these contracts against the
production companion rather than a detached proof control.

The 16-pixel `FontSize` values are effective XAML pixels and
`IsTextScaleFactorEnabled` remains enabled, so WinUI applies the Windows
accessibility text scale without a CreatorCrate multiplier. That text scale is
independent of Per-Monitor v2 DPI: native layout owns the physical island
rectangles for the current monitor DPI, while WinUI scales and scrolls text
inside those fixed rectangles. DPI changes and settings/theme changes update
the existing islands on the companion STA; they do not recreate islands or add
Windows settings event subscriptions.

WinUI initialization, both island creations, initial content application, and
native layout now precede manual-companion readiness. Initialization failure is
bounded, unwinds partial XAML state, and fails readiness with reinstall guidance;
there is no classic social-text `Edit` fallback. Dark and light companion theme
refreshes update `RequestedTheme` without island recreation, while system High
Contrast remains `Default` so system behavior takes precedence. Automated WP10C2
coverage establishes the UIA, resource-clearing, text-scale opt-in, keyboard,
layout, theme-refresh, and lifecycle contracts, but does not claim spoken
Narrator output, genuine High Contrast visuals, non-default Windows Text Size,
or physical mixed-monitor movement; those remain manual acceptance items. By explicit approval,
clean-machine Windows 11, offline private-runtime launch, and Visual C++
prerequisite validation are deferred to WP10D installer/deployment validation;
this production-surface change does not claim those gates or alter the installer.

The removed legacy browser workflow used the historical `prepared` state. Existing persisted `prepared` rows and timestamps remain readable compatibility data, but the helper can no longer create them. Current v2 runs use only the manual `staging` and terminal `ready` lifecycle described above. Completed `ready` and historical `prepared` targets can be opened again only through the explicit release-level reprepare activation, which creates a new session and leaves the published Release and prior session unchanged.

**Current helper state:** the reviewed v2 manual companion is the only production Social Preparation implementation. The old Chrome/CDP/browser transport, browser readiness bridge, automated X, Bluesky, and Patreon adapters, legacy orchestrator/runtime, and automation-only diagnostic harnesses have been removed. The stable per-user installer now delivers that helper and registers both `creatorcrate-open` and `creatorcrate-social` to the same executable.

**Git hygiene (approved; closed once committed):** test-project generated `bin`/`obj`
output is excluded from future tracking and is no longer intended to remain tracked.
This checkpoint removes the 115 generated test `bin`/`obj` files from Git tracking
while preserving their local copies. Narrow ignore rules keep future test build
output untracked. The shipped `downloads/CreatorCrate.OpenLocally-Setup.exe`
remains intentionally tracked because the current helper download/Docker path
uses it.

**Future planning task — CreatorCrate Windows Helper — selectable Open Locally
and Social Preparation modules:** evaluate shared core versus optional components;
installing Open Locally alone, Social Preparation alone, or both; independent
protocol registration; per-user installation; existing-install upgrade and uninstall
safety; preservation of settings/trust/configuration; user-facing rename versus
internal executable/project naming; and compatibility with the existing helper
download/distribution path. No mechanics are decided here. This checkpoint does
not rename projects, executables, installer files, download routes, or internal
namespaces, and does not modify the installer.

---

## 19. Adding or changing functionality

### Where things go

| You are adding… | It belongs in… | And you must also… |
| --- | --- | --- |
| A new page or endpoint | a router in [`src/routes/`](src/routes/) | wire it in `createApp`; guard the mount if it needs a filesystem root |
| Domain logic or a multi-step operation | a service in [`src/services/`](src/services/) | construct it once in `createApp` with an `opts` override |
| A new query or table access | a repository in [`src/data/`](src/data/) | never import it from a route (enforced); reach it through a service rather than by taking `db` into a router — see §6 for what routers are handed today |
| A multi-step save that must be atomic | one typed catalogue change in Core (`changes.rs`, §6); in a domain still in Node.js, a service that owns the `db.transaction(...)` | a route never opens a transaction (§8) |
| A schema change | a new `NNN_*.sql` in [`migrations/`](migrations/) | write forward-only; add a migration test |
| Anything that resolves a path or writes a file in an existing Node.js caller | [`src/storage/`](src/storage/) (transitional, §9) | validate independently — do not trust the caller; new core filesystem behavior belongs in the Rust shared operations (§1) |
| A new global setting | a small service over `app_meta` | no migration needed |
| Shared markup | a macro in [`src/views/partials/`](src/views/partials/) | reuse it; parity tests may assert you did |
| Browser behavior | a module in [`src/static/client/`](src/static/client/) | export an idempotent `enhanceX(root)`, register it in `creatorcrate.js`, and keep the page working without it |
| State that must survive a database restore | [`src/app-context.js`](src/app-context.js) | thread it through `buildApp` after `...opts` |
| A recurring background task | `server.js`, resolving deps through a getter | never capture a service reference directly |

### Checks to run against a design

- **Does it refuse, delay, serialize or exclude any other operation?** The
  concurrency contract (§1) applies. Do not add a project-wide, job-long,
  broad asset or broad batch restriction. Any material user-visible refusal,
  wait, serialization, admission bound or maintenance exception must state
  the concrete product failure it prevents, the affected and triggering
  operations, its exact scope and duration, whether ordinary concurrent use
  remains available, the less restrictive alternatives considered, any
  conflict with an approved requirement, and the user's explicit approval.
  A new caller of `projectOperationCoordinator` is such a restriction; its
  existing use is transitional (§11).
- **Can it leave a half-applied state?** Preserve established physical
  effects and committed registrations; settle each affected item accurately;
  protect genuinely uncertain consequential effects for recovery. If a safe
  undo genuinely does not exist, return a clear recovery signal instead of
  guessing (§11, Recovery over compensation).
- **Does it delete or overwrite anything it is not authorized to?** Use the
  shared no-overwrite and controlled-retention operations, and evaluate
  current authorization at the destructive boundary. Metadata is evidence,
  not authority: do not add `{dev, ino}`, timestamp or repeated-hash identity
  proof as a new success requirement.
- **Does it assume the database connection is stable?** It must not. Resolve
  services through `app.locals` or a getter if you run outside the request
  path.
- **Does it leak an absolute host path** into an HTTP response, a log line, a
  manifest, or a cache metadata file? None of those may contain one.
- **Does it construct a repository that already exists?** Reuse the instance
  from `createApp`; a duplicate silently breaks the shared-instance
  invariants.
- **Is the router doing database work itself?** The boundary test only
  catches a repository *import*, so nothing will fail if a router runs SQL or
  opens a transaction with an injected `db`. Some already do (§6); adding
  more is a deliberate choice, and new query logic should go behind a
  service instead.
- **Does the server still render the page's content?** Client modules
  enhance server-rendered markup. JavaScript-enabled browsers are the
  supported interactive environment, so do not add a no-JavaScript fallback;
  a creation that cannot send its key refuses rather than posting unkeyed.
- **Does it need a filesystem root?** Then both the service and its router
  must be conditional on that root being present.

### Things that are deliberately not architecture

Do not generalize from these: the `Phase ...` comments (historical markers),
the `opts.x || createX()` fallbacks (a test seam, not a plugin system), and
the `app.locals` surface (an escape hatch for out-of-band callers, not a
service locator for request handlers — routers receive their dependencies
explicitly).
