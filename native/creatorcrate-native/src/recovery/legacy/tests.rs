//! Legacy upgrade fixtures: a disposable database built from the actual
//! production migrations and the exact candidate schema, legacy records in
//! the shapes the Node.js writers create them, and real staging files whose
//! actual identities the evidence records where authority is tested.

use std::path::{Path, PathBuf};

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use rusqlite::{Connection, params};

mod adoption;
mod settling;

use super::*;
use crate::filesystem::birth::tests::birth_of;
use crate::filesystem::workspace::{ContainedRoot, WorkspaceArea};
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::legacy::METADATA_BYTES;
use crate::jobs::Unsupervised;
use crate::persistence::records::PendingPath;

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const ROOT_LABEL: &str = "projects";
const FROZEN_AT: &str = "2026-11-30T00:00:00.000Z";
const BEFORE: &str = "2026-11-20T10:00:00.000Z";
const LATER: &str = "2026-12-01T09:00:00.000Z";
const WATERMARK: &str = ".creatorcrate-watermark-staging";
const CONVERT: &str = ".creatorcrate-convert-staging";
const BYTES: u64 = 1 << 20;

/// The production migrations: `CREATORCRATE_MIGRATIONS`, or the repository's
/// own directory beside the native workspace.
fn migrations_dir() -> PathBuf {
    std::env::var_os("CREATORCRATE_MIGRATIONS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations"),
        PathBuf::from,
    )
}

/// Applies every production migration in order, each file and its ledger row
/// in one transaction with foreign keys off, as `persistence::initialize`
/// does, then the candidate schema. Migration 034 validates the project
/// option catalogue through a function the initializer registers; a fresh
/// database holds no catalogue for it to validate.
fn create_database(path: &Path) {
    let conn = Connection::open(path).unwrap();
    let _: String = conn
        .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
        .unwrap();
    conn.create_scalar_function(
        "is_project_option_catalogue_v1_valid",
        1,
        rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(1),
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (filename TEXT PRIMARY KEY, applied_at TEXT NOT NULL);",
    )
    .unwrap();
    let mut names: Vec<String> = std::fs::read_dir(migrations_dir())
        .expect("the production migrations")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    names.sort();
    assert!(names.len() >= 60, "{} migrations", names.len());
    for name in names {
        let sql = std::fs::read_to_string(migrations_dir().join(&name)).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn.execute_batch(&format!("BEGIN;\n{sql}\n;COMMIT;"))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        conn.execute(
            "INSERT INTO schema_migrations (filename, applied_at) VALUES (?1, datetime('now'))",
            [&name],
        )
        .unwrap();
    }
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute_batch(EFFECTS_SQL).unwrap();
}

/// The identity an evidence row records.
#[derive(Clone, Copy)]
enum Ident<'a> {
    None,
    /// The actual identity of the file at this project-relative path, as the
    /// writer recorded it when it created the copy.
    Of(&'a str),
    /// That file's device with inode zero, as shares such as SMB report it.
    ZeroInode(&'a str),
    /// That file's device and inode with a recorded zero birth time.
    ZeroBirth(&'a str),
    /// That file's device and inode, its optional birth time never recorded.
    NoBirth(&'a str),
    /// That file's device and inode with a birth one nanosecond later, as a
    /// file that was given a dead file's inode has another.
    OtherBirth(&'a str),
    /// An identity no file in the fixture has.
    Foreign,
}

struct Fixture {
    scratch: Scratch,
    db: PathBuf,
    conn: Connection,
    native: PathBuf,
    next: u32,
}

fn uuid(n: u32) -> String {
    format!("{n:08x}-0000-4000-8000-{n:012x}")
}

fn operation_id(group: &str) -> OperationId {
    OperationId::parse(&group.replace('-', "")).unwrap()
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let db = scratch.path.join("app.db");
        create_database(&db);
        let conn = Connection::open(&db).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        let native = scratch.subdir("native");
        scratch.subdir("projects");
        Fixture {
            scratch,
            db,
            conn,
            native,
            next: 1,
        }
    }

    fn store(&self) -> Store {
        Store::open(&self.db).unwrap()
    }

    fn project(&mut self, title: &str) -> i64 {
        self.conn
            .execute(
                "INSERT INTO projects (title, slug, status, project_type) VALUES (?1, ?1, 'tbd', 'images')",
                [title],
            )
            .unwrap();
        let id = self.conn.last_insert_rowid();
        std::fs::create_dir(self.root_path(id)).unwrap();
        id
    }

    fn root_path(&self, project: i64) -> PathBuf {
        self.scratch.path.join("projects").join(project.to_string())
    }

    fn scope(&self, project: i64) -> Scope {
        let area = Dir::open_ambient_dir(&self.native, ambient_authority()).unwrap();
        Scope::grant(
            Some(project),
            ROOT_LABEL.to_owned(),
            ContainedRoot::open_ambient(&self.root_path(project)).unwrap(),
            WorkspaceArea::new(area, self.native.clone(), "native", BYTES),
        )
    }

    /// A grant whose project directory is gone while held, as an
    /// unreachable share appears.
    fn unreachable_scope(&self, project: i64) -> Scope {
        let gone = self.scratch.path.join(format!("gone-{project}"));
        std::fs::create_dir(&gone).unwrap();
        let root = ContainedRoot::open_ambient(&gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();
        let area = Dir::open_ambient_dir(&self.native, ambient_authority()).unwrap();
        Scope::grant(
            Some(project),
            ROOT_LABEL.to_owned(),
            root,
            WorkspaceArea::new(area, self.native.clone(), "native", BYTES),
        )
    }

    fn file(&self, project: i64, path: &str, content: &str) {
        let path = self.root_path(project).join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(&self, project: i64, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root_path(project).join(path)).ok()
    }

    /// `(dev, ino, birth time)` as the writers record them.
    fn identity(
        &self,
        project: i64,
        ident: Ident<'_>,
    ) -> (Option<String>, Option<String>, Option<String>) {
        match ident {
            Ident::None => (None, None, None),
            Ident::Foreign => (Some("2049".into()), Some("918273".into()), None),
            Ident::Of(path) => {
                let metadata = std::fs::metadata(self.root_path(project).join(path)).unwrap();
                let birth = birth_of(&self.root_path(project).join(path));
                (
                    Some(metadata.dev().to_string()),
                    Some(metadata.ino().to_string()),
                    Some(birth.to_string()),
                )
            }
            Ident::ZeroInode(path) => {
                let (dev, _, _) = self.identity(project, Ident::Of(path));
                (dev, Some("0".into()), None)
            }
            Ident::ZeroBirth(path) => {
                let (dev, ino, _) = self.identity(project, Ident::Of(path));
                (dev, ino, Some("0".into()))
            }
            Ident::NoBirth(path) => {
                let (dev, ino, _) = self.identity(project, Ident::Of(path));
                (dev, ino, None)
            }
            Ident::OtherBirth(path) => {
                let (dev, ino, birth) = self.identity(project, Ident::Of(path));
                (dev, ino, birth.map(|birth| (birth.parse::<u128>().unwrap() + 1).to_string()))
            }
        }
    }

    /// A gate row as `processing-recovery-gate-repository.js` writes it.
    fn gate(&self, project: i64, since: &str, held: bool) {
        let value = if held {
            format!(
                r#"{{"version":1,"since":"{since}","hold":"{}"}}"#,
                uuid(9999)
            )
        } else {
            format!(r#"{{"version":1,"since":"{since}"}}"#)
        };
        self.conn
            .execute(
                "INSERT INTO app_meta (key, value) VALUES (?1, ?2)",
                params![
                    format!("processing.recovery_required.v1.project.{project}"),
                    value
                ],
            )
            .unwrap();
    }

    /// A mutation group as `createMutationGroup` and `markMutationCheckpoint`
    /// leave it.
    fn group(
        &mut self,
        project: i64,
        operation: &str,
        checkpoint: Option<&str>,
        at: &str,
    ) -> String {
        let id = uuid(self.next);
        self.next += 1;
        self.conn
            .execute(
                "INSERT INTO processing_recovery_mutation_groups
                    (group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'asset:1', ?5, ?6, ?7, ?7)",
                params![
                    id,
                    project,
                    operation,
                    uuid(5000 + self.next),
                    checkpoint,
                    checkpoint.map(|_| at),
                    at
                ],
            )
            .unwrap();
        id
    }

    /// An evidence row as `createEvidence` and the writers' finalization
    /// leave it: identity recorded once owned, content proof once complete.
    #[allow(clippy::too_many_arguments)]
    fn evidence(
        &mut self,
        project: i64,
        group: &str,
        role: &str,
        reason: &str,
        artifact: &str,
        (source, destination): (Option<&str>, Option<&str>),
        size: Option<usize>,
        identity: Ident<'_>,
        lifecycle: &str,
        observation: &str,
    ) {
        let id = uuid(self.next);
        self.next += 1;
        let (dev, ino, birth) = self.identity(project, identity);
        self.conn
            .execute(
                "INSERT INTO processing_recovery_evidence
                    (evidence_id, project_id, mutation_group_id, asset_id, artifact_role,
                     retention_reason, artifact_path, source_path, destination_path, identity_dev,
                     identity_ino, identity_birthtime_ns, expected_size, expected_sha256, lifecycle,
                     observation, observed_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         CASE WHEN ?15 = 'unchecked' THEN NULL ELSE ?16 END, ?16, ?16)",
                params![
                    id,
                    project,
                    group,
                    role,
                    reason,
                    artifact,
                    source,
                    destination,
                    dev,
                    ino,
                    birth,
                    size.map(|s| s as i64),
                    size.map(|_| "a".repeat(64)),
                    lifecycle,
                    observation,
                    BEFORE,
                ],
            )
            .unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn legacy_rows(&self) -> (i64, i64, i64) {
        (
            self.count("SELECT count(*) FROM processing_recovery_mutation_groups"),
            self.count("SELECT count(*) FROM processing_recovery_evidence"),
            self.count(
                "SELECT count(*) FROM app_meta WHERE key LIKE 'processing.recovery_required.v1.project.%'",
            ),
        )
    }

    fn native_rows(&self) -> (i64, i64) {
        (
            self.count("SELECT count(*) FROM native_operations"),
            self.count("SELECT count(*) FROM native_operation_items"),
        )
    }
}

fn adopted<'t>(transfer: &'t Transfer, legacy: &str) -> &'t Adopted {
    transfer
        .adopted
        .iter()
        .find(|adopted| adopted.legacy == legacy)
        .unwrap_or_else(|| panic!("{legacy} not adopted: {transfer:?}"))
}

fn report<'r>(reports: &'r [Report], id: &OperationId) -> &'r Report {
    reports
        .iter()
        .find(|report| &report.operation_id == id)
        .unwrap_or_else(|| panic!("no report for {}: {reports:?}", id.as_str()))
}

fn pass(store: &mut Store, scope: &Scope, access: Access) -> Vec<Report> {
    recover_legacy(store, scope, access, &mut || Flow::Continue, &Unsupervised).unwrap()
}

fn staged(token: u8, name: &str) -> String {
    format!("{}.{name}", format!("{token:02x}").repeat(8))
}

fn phase(store: &Store, id: &OperationId) -> (Phase, Option<String>) {
    let record = store.operation(id).unwrap().unwrap();
    (record.phase, record.outcome)
}

/// The scanner reconciliation of `id` as the composition reports it after a
/// successful scan of the whole project: every requested footprint path with
/// the coverage `cover` gives it.
fn scan(
    store: &mut Store,
    scope: &Scope,
    id: &OperationId,
    cover: impl Fn(&str) -> Coverage,
) -> Result<Settlement, DurableError> {
    let request = reconciliation_request(store, scope, id, Access::default())?;
    let coverage = request
        .items
        .iter()
        .flat_map(|item| item.paths.iter())
        .map(|path| cover(path))
        .collect();
    settle_reconciled(store, scope, &request, coverage, ProjectCoverage::Complete)
}

/// A scan that covered every requested path: the settled outcome.
fn reconciled(store: &mut Store, scope: &Scope, id: &OperationId) -> Option<String> {
    scan(store, scope, id, |_| Coverage::Reconciled)
        .unwrap()
        .outcome
}

fn due(store: &Store, scope: &Scope, id: &OperationId) -> Condition {
    Condition::ReconciliationDue(
        reconciliation_request(store, scope, id, Access::default()).unwrap(),
    )
}

fn pending_paths(store: &Store, project: i64) -> Vec<String> {
    let mut paths: Vec<String> = store
        .pending(Some(project), ROOT_LABEL)
        .unwrap()
        .into_iter()
        .map(|PendingPath { path, .. }| path)
        .collect();
    paths.sort();
    paths
}

#[test]
fn the_frozen_cohort_transfers_atomically_once_and_leaves_later_records_alone() {
    let mut fx = Fixture::new();
    let gate_only = fx.project("gate-only");
    let checkpointed = fx.project("checkpointed");
    let acceptance = fx.project("acceptance");
    let fresh = fx.project("fresh");

    // A gate whose project has no checkpointed group: resolved history; its
    // private copy is adopted on its own. An empty group is obsolete.
    fx.gate(gate_only, BEFORE, true);
    let private = fx.group(gate_only, "watermark", None, BEFORE);
    let copy = format!("{WATERMARK}/{}", staged(1, "0.output"));
    fx.evidence(
        gate_only,
        &private,
        "stage-output",
        "watermark-committed",
        &copy,
        (Some("a.png"), Some("a.png")),
        Some(3),
        Ident::Foreign,
        "dispensable",
        "unchecked",
    );
    let empty = fx.group(gate_only, "convert", None, BEFORE);
    // A checkpointed group with evidence carries its project's restriction.
    fx.gate(checkpointed, BEFORE, false);
    let archive = fx.group(checkpointed, "archive", Some("replace"), BEFORE);
    let backup = format!("{WATERMARK}/{}", staged(2, "archive-0.destination"));
    fx.evidence(
        checkpointed,
        &archive,
        "destination-backup",
        "archive-restoration-failed",
        &backup,
        (Some("out/book.cbz"), Some("out/book.cbz")),
        Some(5),
        Ident::Foreign,
        "recovery-critical",
        "present",
    );
    fx.evidence(
        checkpointed,
        &archive,
        "published-archive",
        "archive-publication-pending",
        "out/book.cbz",
        (None, Some("out/book.cbz")),
        None,
        Ident::None,
        "intent",
        "unchecked",
    );
    // A checkpoint with no evidence left: acceptance required.
    fx.gate(acceptance, BEFORE, false);
    let unknown = fx.group(acceptance, "workflow-prompt", Some("replace"), BEFORE);
    // A deleted project's gate, a malformed key, and records written after
    // the cohort was frozen.
    fx.gate(9_999, BEFORE, false);
    fx.conn
        .execute(
            "INSERT INTO app_meta (key, value) VALUES ('processing.recovery_required.v1.project.07', 'x')",
            [],
        )
        .unwrap();
    fx.gate(fresh, LATER, true);
    let later = fx.group(fresh, "convert", Some("public-create"), LATER);
    fx.evidence(
        fresh,
        &later,
        "published-output",
        "conversion-publication-pending",
        "b.webp",
        (Some("b.png"), Some("b.webp")),
        None,
        Ident::None,
        "intent",
        "unchecked",
    );
    // A frozen group of the fresh project too: adopted, while the gate stays
    // for the later group.
    let frozen_fresh = fx.group(fresh, "convert", None, BEFORE);

    let before = fx.legacy_rows();
    assert_eq!(before, (6, 4, 6));
    let mut store = fx.store();
    let adoption = transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();

    let gate = |project: i64| format!("processing.recovery_required.v1.project.{project}");
    assert_eq!(
        adopted(&adoption, &gate(gate_only)).disposition,
        Disposition::ResolvedHistory
    );
    assert_eq!(
        adopted(&adoption, &gate(9_999)).disposition,
        Disposition::Obsolete
    );
    assert_eq!(
        adopted(&adoption, &empty).disposition,
        Disposition::Obsolete
    );
    assert_eq!(
        adopted(&adoption, &frozen_fresh).disposition,
        Disposition::Obsolete
    );
    assert_eq!(
        adopted(&adoption, &private).disposition,
        Disposition::Active
    );
    assert_eq!(
        adopted(&adoption, &archive).disposition,
        Disposition::Active
    );
    assert_eq!(
        adopted(&adoption, &unknown).disposition,
        Disposition::AcceptanceRequired
    );
    assert_eq!(adoption.adopted.len(), 7);
    let mut subsumed = adoption.subsumed_gates.clone();
    subsumed.sort();
    let mut expected = vec![gate(checkpointed), gate(acceptance)];
    expected.sort();
    assert_eq!(subsumed, expected);
    let mut excluded = adoption.excluded_gates.clone();
    excluded.sort();
    let mut expected = vec![
        gate(fresh),
        "processing.recovery_required.v1.project.07".to_owned(),
    ];
    expected.sort();
    assert_eq!(excluded, expected);

    // Exactly one owner: only what stays legacy is in the legacy tables.
    assert_eq!(fx.legacy_rows(), (1, 1, 2));
    assert_eq!(
        fx.count(&format!(
            "SELECT count(*) FROM processing_recovery_mutation_groups WHERE group_id = '{later}'"
        )),
        1
    );
    // The legacy UUID is kept as the operation ID; the origin, not the
    // label, records the adoption, and the group is kept as immutable
    // history, never as registration context.
    let archive_id = operation_id(&archive);
    let record = store.operation(&archive_id).unwrap().unwrap();
    assert_eq!(
        (record.label.as_str(), record.phase, record.origin),
        ("legacy-archive", Phase::Attention, Origin::Legacy)
    );
    assert_eq!(record.private_dir, WATERMARK);
    assert_eq!(record.project_id, Some(checkpointed));
    assert_eq!(record.registration_context, None);
    assert!(matches!(
        record.legacy.as_deref().and_then(HistoricalOperation::parse),
        Some(HistoricalOperation::Group { checkpoint: Some(checkpoint), .. }) if checkpoint == "replace"
    ));
    let items = store.items(&archive_id).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        (items[0].effect, items[0].state),
        (Effect::Capture, ItemState::NotApplied)
    );
    assert_eq!(items[0].path, "out/book.cbz");
    assert_eq!(
        items[0].stage_name.as_deref(),
        Some(staged(2, "archive-0.destination").as_str())
    );
    assert_eq!(
        (items[0].stage_length, items[0].retained_slot.as_ref()),
        (Some(5), None)
    );
    // The full recorded identity and content hash outlive the legacy rows.
    let evidence = HistoricalItem::parse(items[0].legacy.as_deref().unwrap()).unwrap();
    let identity = evidence.identity.unwrap();
    assert_eq!(
        (identity.dev.as_str(), identity.ino.as_str(), evidence.size),
        ("2049", "918273", Some(5))
    );
    assert_eq!(evidence.sha256, Some("a".repeat(64)));
    assert_eq!(
        evidence.stage.as_deref(),
        Some(staged(2, "archive-0.destination").as_str())
    );
    assert_eq!(
        (items[1].effect, items[1].state),
        (Effect::Publish, ItemState::Uncertain)
    );
    assert!(
        items.iter().all(|item| item.pending),
        "a checkpoint protects its paths"
    );
    // An uncheckpointed copy protects nothing public.
    assert!(
        store
            .items(&operation_id(&private))
            .unwrap()
            .iter()
            .all(|item| !item.pending)
    );
    let history = store
        .operation(&adopted(&adoption, &gate(gate_only)).operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            history.label.as_str(),
            history.phase,
            history.outcome.as_deref(),
            history.acknowledged_at
        ),
        ("legacy-gate", Phase::Settled, Some("legacy_resolved"), None)
    );
    assert!(super::super::acknowledgeable(&history, &[]));
    assert!(!super::super::acknowledgeable(
        &record,
        &store.items(&record.id).unwrap()
    ));
    // The WP 4.4 fence now protects the adopted public paths.
    let pending: Vec<String> = store
        .pending(Some(checkpointed), ROOT_LABEL)
        .unwrap()
        .into_iter()
        .map(|PendingPath { path, .. }| path)
        .collect();
    assert_eq!(pending, vec!["out/book.cbz", "out/book.cbz"]);
    // Only a checkpoint without paths restricts processing admission.
    assert!(processing_restricted(&store, Some(acceptance), ROOT_LABEL).unwrap());
    assert!(!processing_restricted(&store, Some(checkpointed), ROOT_LABEL).unwrap());

    // A repeat adopts nothing and clears nothing.
    let native = fx.native_rows();
    let again = transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    assert!(
        again.adopted.is_empty() && again.subsumed_gates.is_empty(),
        "{again:?}"
    );
    assert_eq!((fx.legacy_rows(), fx.native_rows()), ((1, 1, 2), native));

    // A checkpoint without paths is never kept: only "Accept current files",
    // once its scan succeeded, settles it.
    let accepted = adopted(&adoption, &unknown).operation_id.clone();
    let reports = pass(&mut store, &fx.scope(acceptance), Access::default());
    assert_eq!(
        report(&reports, &accepted).conditions,
        vec![Condition::AcceptanceRequired]
    );
    assert!(matches!(
        keepable(&store, &accepted),
        Err(DurableError::Refused(_))
    ));
    assert_eq!(
        reconciled(&mut store, &fx.scope(acceptance), &accepted).as_deref(),
        Some("legacy_accepted")
    );
    assert!(!processing_restricted(&store, Some(acceptance), ROOT_LABEL).unwrap());
}

#[test]
fn an_unsuccessful_transfer_preserves_legacy_ownership() {
    let mut fx = Fixture::new();
    let project = fx.project("p");
    fx.gate(project, BEFORE, false);
    let first = fx.group(project, "watermark", Some("unlink"), BEFORE);
    fx.evidence(
        project,
        &first,
        "published-output",
        "watermark-publication-pending",
        "a.png",
        (Some("a.png"), Some("a.png")),
        None,
        Ident::None,
        "intent",
        "unchecked",
    );
    let second = fx.group(project, "convert", None, BEFORE);
    // The legacy schema leaves a checkpoint's time unbounded.
    let oversized = fx.group(project, "archive", Some("replace"), BEFORE);
    let long_checkpoint_at = format!("{BEFORE}{}", " ".repeat(METADATA_BYTES));
    let set_checkpoint_at = |fx: &Fixture, at: &str| {
        fx.conn
            .execute(
                "UPDATE processing_recovery_mutation_groups SET checkpoint_at = ?1 WHERE group_id = ?2",
                params![at, oversized],
            )
            .unwrap();
    };
    let before = fx.legacy_rows();

    // A record already holding the ID of the second group's adoption fails
    // the transaction after the first group's records were written.
    fx.conn
        .execute(
            "INSERT INTO native_operations (operation_id, generation, label, root_label, private_dir,
                 phase, created_at, updated_at)
             SELECT ?1, value, 'unrelated', 'projects', 'op', 'attention', 1, 1
             FROM app_meta WHERE key = 'creation_operation_generation'",
            [operation_id(&second).as_str()],
        )
        .unwrap();
    let mut store = fx.store();
    assert!(transfer(&mut store, ROOT_LABEL, FROZEN_AT).is_err());
    assert_eq!(fx.legacy_rows(), before);
    assert_eq!(fx.native_rows(), (1, 0));

    // A database Restore replaced since the store opened: refused too.
    fx.conn
        .execute("DELETE FROM native_operations", [])
        .unwrap();
    fx.conn
        .execute(
            "UPDATE app_meta SET value = 'fedcba9876543210fedcba9876543210' WHERE key = 'creation_operation_generation'",
            [],
        )
        .unwrap();
    assert!(matches!(
        transfer(&mut store, ROOT_LABEL, FROZEN_AT),
        Err(PersistenceError::GenerationMismatch)
    ));
    assert_eq!((fx.legacy_rows(), fx.native_rows()), (before, (0, 0)));
    drop(store);

    // Reopened against the current database: historical metadata beyond its
    // bound is never truncated or substituted. The transfer is refused after
    // the earlier groups' records were written, names the record, and leaves
    // no adopted record and every legacy record as it was.
    let mut store = fx.store();
    set_checkpoint_at(&fx, &long_checkpoint_at);
    match transfer(&mut store, ROOT_LABEL, FROZEN_AT) {
        Err(PersistenceError::Conflict(message)) => assert!(
            message.contains(&format!("legacy group {oversized}"))
                && message.contains(&format!("{METADATA_BYTES}-byte bound"))
                && message.contains("nothing was transferred"),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!((fx.legacy_rows(), fx.native_rows()), (before, (0, 0)));
    let kept: String = fx
        .conn
        .query_row(
            "SELECT checkpoint_at FROM processing_recovery_mutation_groups WHERE group_id = ?1",
            [&oversized],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, long_checkpoint_at);

    // Once the record is representable, it completes, keeping it exactly.
    set_checkpoint_at(&fx, BEFORE);
    let adoption = transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    assert_eq!(adoption.adopted.len(), 3);
    assert_eq!(fx.legacy_rows(), (0, 0, 0));
    let record = store.operation(&operation_id(&oversized)).unwrap().unwrap();
    assert!(matches!(
        record.legacy.as_deref().and_then(HistoricalOperation::parse),
        Some(HistoricalOperation::Group { checkpoint_at: Some(at), .. }) if at == BEFORE
    ));
}

#[test]
fn ordinary_cases_settle_and_valuable_data_is_preserved() {
    let mut fx = Fixture::new();
    let p = fx.project("p");

    // Group 1, no checkpoint: dispensable copies.
    let disposals = fx.group(p, "watermark", None, BEFORE);
    let removable = format!("{WATERMARK}/{}", staged(1, "0.output"));
    let mismatched = format!("{WATERMARK}/{}", staged(1, "0.destination"));
    let unowned = format!("{WATERMARK}/{}", staged(1, "1.output"));
    let gone = format!("{WATERMARK}/{}", staged(1, "2.output"));
    let foreign = format!("{WATERMARK}/{}", staged(1, "3.output"));
    fx.file(p, &removable, "out");
    fx.file(p, &mismatched, "longer than recorded");
    fx.file(p, &unowned, "out");
    // A same-size occupant of a recorded name that is not the recorded copy:
    // the evidence records the identity of the file CreatorCrate created,
    // here another file.
    fx.file(p, &foreign, "abc");
    fx.file(p, "elsewhere.png", "out");
    fx.evidence(
        p,
        &disposals,
        "stage-output",
        "watermark-committed",
        &removable,
        (Some("a.png"), Some("a.png")),
        Some(3),
        Ident::Of(&removable),
        "dispensable",
        "present",
    );
    fx.evidence(
        p,
        &disposals,
        "destination-backup",
        "watermark-verified-rollback",
        &mismatched,
        (Some("a.png"), Some("a.png")),
        Some(3),
        Ident::Of(&mismatched),
        "dispensable",
        "unchecked",
    );
    fx.evidence(
        p,
        &disposals,
        "stage-output",
        "watermark-committed",
        &unowned,
        (Some("b.png"), Some("b.png")),
        Some(3),
        Ident::None,
        "dispensable",
        "unchecked",
    );
    fx.evidence(
        p,
        &disposals,
        "stage-output",
        "watermark-cleanup-residue",
        &gone,
        (Some("c.png"), Some("c.png")),
        Some(3),
        Ident::Foreign,
        "dispensable",
        "unchecked",
    );
    fx.evidence(
        p,
        &disposals,
        "stage-output",
        "watermark-committed",
        &foreign,
        (Some("f.png"), Some("f.png")),
        Some(3),
        Ident::Of("elsewhere.png"),
        "dispensable",
        "present",
    );

    // Group 2, checkpoint 'unlink': the source was moved to staging and
    // could not be restored; the output was published but never registered.
    let restore = fx.group(p, "watermark", Some("unlink"), BEFORE);
    let original = format!("{WATERMARK}/{}", staged(2, "0.original"));
    fx.file(p, &original, "original bytes");
    fx.file(p, "art/d-watermarked.png", "output");
    fx.evidence(
        p,
        &restore,
        "staged-original",
        "watermark-source-restoration-failed",
        &original,
        (Some("art/d.png"), None),
        Some(14),
        Ident::Of(&original),
        "recovery-critical",
        "present",
    );
    fx.evidence(
        p,
        &restore,
        "published-output",
        "watermark-committed",
        "art/d-watermarked.png",
        (Some("art/d.png"), Some("art/d-watermarked.png")),
        None,
        Ident::Of("art/d-watermarked.png"),
        "dispensable",
        "present",
    );

    // Group 3, checkpoint 'replace': the destination is occupied again, and an
    // unfinished archive stage.
    let conflict = fx.group(p, "archive", Some("replace"), BEFORE);
    let backup = format!("{WATERMARK}/{}", staged(3, "archive-0.destination"));
    let stage = format!("{WATERMARK}/{}", staged(3, "archive-0.cbz"));
    fx.file(p, &backup, "old book");
    fx.file(p, &stage, "new bo");
    fx.file(p, "out/book.cbz", "someone else's book");
    fx.evidence(
        p,
        &conflict,
        "destination-backup",
        "archive-restoration-failed",
        &backup,
        (Some("out/book.cbz"), Some("out/book.cbz")),
        Some(8),
        Ident::Of(&backup),
        "recovery-critical",
        "present",
    );
    fx.evidence(
        p,
        &conflict,
        "archive-stage",
        "archive-publication-pending",
        &stage,
        (None, Some("out/book.cbz")),
        Some(6),
        Ident::Of(&stage),
        "intent",
        "unchecked",
    );

    // Group 4, no checkpoint, no staging directory at all: an original that
    // may be unique confirmed missing, and a role nothing recognizes.
    let absent = fx.group(p, "convert", None, BEFORE);
    fx.evidence(
        p,
        &absent,
        "original-backup",
        "conversion-publication-pending",
        &format!("{CONVERT}/{}", staged(4, "0.source")),
        (Some("e.png"), Some("e.webp")),
        Some(4),
        Ident::Foreign,
        "intent",
        "unchecked",
    );
    fx.evidence(
        p,
        &absent,
        "mystery",
        "conversion-publication-pending",
        "elsewhere/f.png",
        (None, None),
        None,
        Ident::None,
        "intent",
        "unchecked",
    );

    // Residue no record names.
    let unrecorded = format!("{WATERMARK}/{}", staged(9, "7.output"));
    fx.file(p, &unrecorded, "who knows");

    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let scope = fx.scope(p);

    // The native recovery pass leaves adopted legacy records alone.
    let no_disposal = |_: &OperationRecord, _: &ItemRecord| None;
    let native = super::super::recover(&mut store, &scope, BYTES, &no_disposal, &mut || {
        Flow::Continue
    }, &Unsupervised)
    .unwrap();
    assert!(native.is_empty(), "{native:?}");

    let reports = pass(&mut store, &scope, Access::default());
    let id = |group: &str| operation_id(group);

    // Dispensable: only the verified copy is removed. A size mismatch, a copy
    // CreatorCrate never claimed and a same-size foreign occupant are
    // preserved as reported residue that does not hold the operation; an
    // absent one settles its cleanup.
    assert_eq!(fx.read(p, &removable), None);
    assert_eq!(
        fx.read(p, &mismatched).as_deref(),
        Some("longer than recorded")
    );
    assert_eq!(fx.read(p, &unowned).as_deref(), Some("out"));
    assert_eq!(fx.read(p, &foreign).as_deref(), Some("abc"));
    let first = report(&reports, &id(&disposals));
    assert_eq!(
        (first.phase, first.outcome.as_deref()),
        (Phase::Settled, Some("legacy_resolved_with_residue"))
    );
    assert_eq!(
        first.conditions,
        vec![
            Condition::Residue(format!("{}: not removed", staged(1, "0.destination"))),
            Condition::Residue(format!("{}: not removed", staged(1, "1.output"))),
            Condition::Residue(format!("{}: not removed", staged(1, "3.output"))),
        ]
    );
    let items = store.items(&id(&disposals)).unwrap();
    assert_eq!(
        (items[0].stage_name.as_ref(), items[3].stage_name.as_ref()),
        (None, None)
    );
    assert!(
        [1, 2, 4]
            .iter()
            .all(|&i| items[i].stage_name.is_some() && items[i].stage_length.is_none())
    );

    // Recovery-critical original: restored to its free source path.
    assert_eq!(fx.read(p, &original), None);
    assert_eq!(fx.read(p, "art/d.png").as_deref(), Some("original bytes"));
    assert_eq!(
        fx.read(p, "art/d-watermarked.png").as_deref(),
        Some("output")
    );
    let restored = report(&reports, &id(&restore));
    assert_eq!(
        restored.conditions,
        vec![due(&store, &scope, &id(&restore))]
    );
    let original_item = &store.items(&id(&restore)).unwrap()[0];
    assert_eq!(
        (
            original_item.state,
            original_item.stage_name.as_ref(),
            original_item.pending
        ),
        (ItemState::Applied, None, true)
    );

    // Occupied destination: the shared decision refuses the restoration and
    // keeps the prior obligation; both are kept byte for byte, as is the
    // candidate.
    assert_eq!(fx.read(p, &backup).as_deref(), Some("old book"));
    assert_eq!(
        fx.read(p, "out/book.cbz").as_deref(),
        Some("someone else's book")
    );
    assert_eq!(fx.read(p, &stage).as_deref(), Some("new bo"));
    let conflicted = report(&reports, &id(&conflict));
    assert!(
        matches!(
            &conflicted.conditions[..],
            [
                Condition::RestorationRefused { ordinal: 0, path, .. },
                Condition::KeptStage { ordinal: 1, .. },
                Condition::ReconciliationDue(_),
            ] if path == "out/book.cbz"
        ),
        "{conflicted:?}"
    );
    let backup_item = &store.items(&id(&conflict)).unwrap()[0];
    assert_eq!(
        (backup_item.state, backup_item.stage_length),
        (ItemState::NotApplied, Some(8))
    );

    // A missing original that may be unique stays uncertain and protected,
    // and an unrecognized entry is never acted on.
    let fourth = report(&reports, &id(&absent));
    assert_eq!(
        fourth.conditions,
        vec![
            Condition::PrivateDataMissing,
            Condition::Uncertain {
                ordinal: 0,
                path: "e.png".into()
            },
            Condition::Unauthorized {
                ordinal: 1,
                path: "elsewhere/f.png".into()
            },
        ]
    );
    assert_eq!(fourth.phase, Phase::Attention);
    let missing = &store.items(&id(&absent)).unwrap()[0];
    assert_eq!(
        (
            missing.state,
            missing.pending,
            missing.stage_name.as_deref()
        ),
        (
            ItemState::Uncertain,
            true,
            Some(staged(4, "0.source").as_str())
        )
    );

    // Unrecorded residue is observed, never adopted or removed.
    let residue = observe_residue(&store, &scope).unwrap();
    assert_eq!(
        residue.entries,
        vec![UnrecordedEntry {
            namespace: WATERMARK,
            name: staged(9, "7.output"),
            kind: EntryKind::File
        }]
    );
    assert_eq!(fx.read(p, &unrecorded).as_deref(), Some("who knows"));

    // Without a successful scan nothing settles, however often it runs.
    let items_before: Vec<_> = [&disposals, &restore, &conflict, &absent]
        .iter()
        .map(|group| store.items(&id(group)).unwrap())
        .collect();
    let again = pass(&mut store, &scope, Access::default());
    assert_eq!(
        report(&again, &id(&restore)).conditions,
        restored.conditions
    );
    let items_after: Vec<_> = [&disposals, &restore, &conflict, &absent]
        .iter()
        .map(|group| store.items(&id(group)).unwrap())
        .collect();
    assert_eq!(items_before, items_after);
    assert!(
        store
            .pending(Some(p), ROOT_LABEL)
            .unwrap()
            .iter()
            .any(|p| p.path == "art/d.png")
    );

    // Once the scan succeeded, the restored original's operation settles.
    assert_eq!(
        reconciled(&mut store, &scope, &id(&restore)).as_deref(),
        Some("legacy_resolved")
    );
    // The conflict's public paths are reconciled, but its data still waits;
    // only the missing original keeps its protection, and is never a scan
    // obligation.
    assert_eq!(reconciled(&mut store, &scope, &id(&conflict)), None);
    assert!(matches!(
        reconciliation_request(&store, &scope, &id(&absent), Access::default()),
        Err(DurableError::Refused(_))
    ));
    assert_eq!(pending_paths(&store, p), vec!["e.png"]);
    assert_eq!(fx.read(p, "art/d.png").as_deref(), Some("original bytes"));
}

#[test]
fn checkpointed_disposal_waits_for_reconciliation_then_settles() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "convert", Some("replace"), BEFORE);
    let stage = format!("{CONVERT}/{}", staged(5, "0.output"));
    let source = format!("{CONVERT}/{}", staged(5, "0.source"));
    fx.file(p, &stage, "webp");
    fx.file(p, &source, "png!");
    fx.file(p, "a.webp", "webp");
    fx.evidence(
        p,
        &group,
        "stage-output",
        "conversion-committed",
        &stage,
        (Some("a.png"), Some("a.webp")),
        Some(4),
        Ident::Of(&stage),
        "dispensable",
        "unchecked",
    );
    fx.evidence(
        p,
        &group,
        "original-backup",
        "manual-scan-redundant",
        &source,
        (Some("a.png"), Some("a.webp")),
        Some(4),
        Ident::Of(&source),
        "dispensable",
        "present",
    );
    fx.evidence(
        p,
        &group,
        "published-output",
        "conversion-committed",
        "a.webp",
        (Some("a.png"), Some("a.webp")),
        None,
        Ident::Of("a.webp"),
        "dispensable",
        "present",
    );

    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let id = operation_id(&group);
    let scope = fx.scope(p);

    // A checkpoint keeps disposal back until the public paths are reconciled.
    let reports = pass(&mut store, &scope, Access::default());
    assert_eq!(
        report(&reports, &id).conditions,
        vec![due(&store, &scope, &id)]
    );
    assert_eq!(fx.read(p, &stage).as_deref(), Some("webp"));
    // Nor may a targeted Dispose act before then.
    assert_eq!(
        targets(&store, &id, Access::default()).unwrap(),
        Targets::default()
    );
    assert_eq!(reconciled(&mut store, &scope, &id), None);
    assert_eq!(
        targets(&store, &id, Access::default()).unwrap(),
        Targets {
            restore: vec![],
            dispose: vec![0, 1]
        }
    );

    // Archived: nothing is mutated, and no action is offered.
    let archived = pass(&mut store, &scope, Access { archived: true });
    assert_eq!(report(&archived, &id).conditions, vec![Condition::Archived]);
    assert_eq!(fx.read(p, &stage).as_deref(), Some("webp"));
    assert_eq!(
        targets(&store, &id, Access { archived: true }).unwrap(),
        Targets::default()
    );

    let reports = pass(&mut store, &scope, Access::default());
    let settled = report(&reports, &id);
    assert_eq!(
        (settled.phase, settled.outcome.as_deref()),
        (Phase::Settled, Some("legacy_resolved"))
    );
    assert_eq!((fx.read(p, &stage), fx.read(p, &source)), (None, None));
    assert_eq!(fx.read(p, "a.webp").as_deref(), Some("webp"));
    // Settled records are history, never reconciled again.
    assert!(pass(&mut store, &scope, Access::default()).is_empty());
}

#[test]
fn unavailable_storage_is_never_confirmed_absence_and_missing_originals_stay_uncertain() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "watermark", None, BEFORE);
    let original = format!("{WATERMARK}/{}", staged(6, "0.original"));
    let dispensable = format!("{WATERMARK}/{}", staged(6, "0.output"));
    fx.evidence(
        p,
        &group,
        "staged-original",
        "watermark-restoration-failed",
        &original,
        (Some("a.png"), None),
        Some(3),
        Ident::Foreign,
        "recovery-critical",
        "unchecked",
    );
    fx.evidence(
        p,
        &group,
        "stage-output",
        "watermark-committed",
        &dispensable,
        (Some("a.png"), Some("a.png")),
        Some(3),
        Ident::Foreign,
        "dispensable",
        "unchecked",
    );

    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let id = operation_id(&group);
    let before = store.items(&id).unwrap();

    // The project's storage does not answer: nothing is concluded.
    let reports = pass(&mut store, &fx.unreachable_scope(p), Access::default());
    let unreachable = report(&reports, &id);
    assert!(
        matches!(unreachable.conditions[..], [Condition::Unavailable(_)]),
        "{unreachable:?}"
    );
    assert_eq!(store.items(&id).unwrap(), before);
    assert_eq!(unreachable.phase, Phase::Attention);

    // Storage that answers without the staging directory: the dispensable
    // copy's cleanup is settled, while the missing original is recorded
    // uncertain with its location and its live target protected, never
    // taken as restored, and the operation stays unresolved.
    for _ in 0..2 {
        let reports = pass(&mut store, &fx.scope(p), Access::default());
        let answered = report(&reports, &id);
        assert_eq!(answered.phase, Phase::Attention);
        assert!(
            answered.conditions.contains(&Condition::Uncertain {
                ordinal: 0,
                path: "a.png".into()
            }),
            "{answered:?}"
        );
    }
    let items = store.items(&id).unwrap();
    assert_eq!(
        (
            items[0].state,
            items[0].pending,
            items[0].stage_name.as_deref()
        ),
        (
            ItemState::Uncertain,
            true,
            Some(staged(6, "0.original").as_str())
        )
    );
    assert_eq!(
        (items[1].state, items[1].stage_name.as_ref()),
        (ItemState::NotApplied, None)
    );
    assert_eq!(fx.read(p, "a.png"), None);
    // Neither a scan nor Keep clears it: it is never a scan obligation.
    assert!(matches!(
        reconciliation_request(&store, &fx.scope(p), &id, Access::default()),
        Err(DurableError::Refused(_))
    ));
    assert!(
        store
            .pending(Some(p), ROOT_LABEL)
            .unwrap()
            .iter()
            .any(|p| p.path == "a.png")
    );
    assert!(matches!(
        keepable(&store, &id),
        Err(DurableError::Refused(_))
    ));
}

/// The recorded birth decides with the device, the inode and the size: the
/// one the storage tells confirms the copy, another does not, and neither
/// does a recorded birth the storage cannot confirm, as procfs, which tells
/// none. Without a recorded birth the rest decides alone, as before.
#[test]
fn a_copy_is_confirmed_by_its_recorded_birth_or_not_at_all() {
    let scratch = Scratch::new();
    std::fs::write(scratch.path.join("copy"), b"orig").unwrap();
    let born = birth_of(&scratch.path.join("copy"));
    let verified = |root: &Path, name: &str, birth_ns: Option<u128>| {
        let metadata = std::fs::metadata(root.join(name)).unwrap();
        let recorded = Recorded { dev: metadata.dev(), ino: metadata.ino(), birth_ns, size: metadata.len() };
        verify(recorded, ContainedRoot::open_ambient(root).unwrap().open_regular_file(name).unwrap())
    };
    assert_eq!(verified(&scratch.path, "copy", Some(born)), Ok(()));
    assert_eq!(verified(&scratch.path, "copy", None), Ok(()));
    let refused = Err("its recorded birth time does not match or cannot be read".to_owned());
    for other in [born + 1, born - 1, 0] {
        assert_eq!(verified(&scratch.path, "copy", Some(other)), refused, "{other} for {born}");
    }

    let proc = Path::new("/proc/self");
    assert_eq!(birth::birth_ns(std::fs::File::open(proc.join("status")).unwrap()), None, "procfs tells no birth");
    assert_eq!(verified(proc, "status", None), Ok(()));
    for recorded in [born, 0] {
        assert_eq!(verified(proc, "status", Some(recorded)), refused);
    }
}

#[test]
fn interrupted_and_uncertain_restorations_stay_protected_and_are_never_replayed() {
    let mut fx = Fixture::new();
    let mut groups = Vec::new();
    for (n, name) in [(7u8, "a.png"), (8, "b.png")] {
        let p = fx.project(name);
        let group = fx.group(p, "watermark", None, BEFORE);
        let original = format!("{WATERMARK}/{}", staged(n, "0.original"));
        fx.file(p, &original, "orig");
        fx.evidence(
            p,
            &group,
            "staged-original",
            "watermark-restoration-failed",
            &original,
            (Some(name), None),
            Some(4),
            Ident::Of(&original),
            "recovery-critical",
            "present",
        );
        groups.push((p, operation_id(&group), original, name));
    }
    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let (p, first, first_original, first_target) = &groups[0];
    let (q, second, second_original, second_target) = &groups[1];
    let (p, q) = (*p, *q);
    let scope = fx.scope(p);
    assert_eq!(
        targets(&store, first, Access::default()).unwrap().restore,
        vec![0]
    );

    // Interrupted at the movement's own decision, after the restoration was
    // recorded as possibly issued: nothing moved.
    let mut decisions = 0;
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        recover_legacy(&mut store, &scope, Access::default(), &mut || {
            decisions += 1;
            assert!(decisions < 2, "interrupted at the restoration");
            Flow::Continue
        }, &Unsupervised)
    }));
    assert!(interrupted.is_err());
    let item = &store.items(first).unwrap()[0];
    assert_eq!((item.state, item.pending), (ItemState::Planned, true));

    // The next pass never replays it, although the original is still staged
    // and its live target free: its outcome is unknown, so it stays
    // uncertain and protected, and no action is offered for it.
    for _ in 0..2 {
        let reports = pass(&mut store, &scope, Access::default());
        assert!(
            report(&reports, first)
                .conditions
                .contains(&Condition::Uncertain {
                    ordinal: 0,
                    path: (*first_target).into()
                })
        );
        assert_eq!(phase(&store, first).0, Phase::Attention);
    }
    assert_eq!(fx.read(p, first_original).as_deref(), Some("orig"));
    assert_eq!(fx.read(p, first_target), None);
    let item = &store.items(first).unwrap()[0];
    assert_eq!((item.state, item.pending), (ItemState::Uncertain, true));
    assert_eq!(
        targets(&store, first, Access::default()).unwrap(),
        Targets::default()
    );
    assert!(matches!(
        keepable(&store, first),
        Err(DurableError::Refused(_))
    ));

    // An original gone between its lookup and its movement is the shared
    // decision's uncertain outcome, exactly as for a native retained
    // original: never taken as restored or as lost.
    let staged_path = fx.root_path(q).join(second_original);
    let mut decisions = 0;
    recover_legacy(&mut store, &fx.scope(q), Access::default(), &mut || {
        decisions += 1;
        if decisions == 2 {
            std::fs::remove_file(&staged_path).unwrap();
        }
        Flow::Continue
    }, &Unsupervised)
    .unwrap();
    assert_eq!(decisions, 2);
    let item = &store.items(second).unwrap()[0];
    assert_eq!((item.state, item.pending), (ItemState::Uncertain, true));
    assert_eq!(
        item.stage_name.as_deref(),
        Some(staged(8, "0.original").as_str())
    );
    assert_eq!(fx.read(q, second_target), None);
    assert_eq!(phase(&store, second).0, Phase::Attention);
}

#[test]
fn legacy_records_never_acquire_native_registration_retention_or_label_authority() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "watermark", None, BEFORE);
    let removable = format!("{WATERMARK}/{}", staged(10, "0.output"));
    let original = format!("{WATERMARK}/{}", staged(10, "0.original"));
    fx.file(p, &removable, "out");
    fx.file(p, &original, "orig");
    fx.evidence(
        p,
        &group,
        "stage-output",
        "watermark-committed",
        &removable,
        (Some("a.png"), Some("a.png")),
        Some(3),
        Ident::Of(&removable),
        "dispensable",
        "present",
    );
    fx.evidence(
        p,
        &group,
        "staged-original",
        "watermark-restoration-failed",
        &original,
        (Some("b.png"), None),
        Some(4),
        Ident::Of(&original),
        "recovery-critical",
        "present",
    );
    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let id = operation_id(&group);
    let scope = fx.scope(p);
    fn conflict<T>(result: Result<T, PersistenceError>) -> bool {
        matches!(result, Err(PersistenceError::Conflict(_)))
    }

    // Registration issuance, retry and receipt acceptance all refuse it.
    assert!(conflict(store.write(|w| w.issue_registration(&id))));
    assert!(conflict(store.write(|w| w.retry_registration(&id))));
    assert!(conflict(store.write(|w| {
        w.settle_registration(&id, 1, Phase::Attention, false)
    })));
    // Native item insertion, Keep without named obligations and native
    // disposal refuse it too.
    assert!(conflict(store.write(|w| {
        w.insert_item(
            &id,
            &NewItem {
                ordinal: 9,
                effect: Effect::Remove,
                path: "x".into(),
                source_path: None,
                registration_context: None,
            },
        )
    })));
    assert!(matches!(
        super::super::keep(&mut store, &id),
        Err(DurableError::Refused(_))
    ));
    assert!(matches!(
        super::super::dispose(
            &mut store,
            &scope,
            &id,
            1,
            crate::filesystem::movement::DisposalMode::File,
            &|_, _| None,
            BYTES,
            &mut || Flow::Continue
        ),
        Err(DurableError::Refused(_))
    ));
    // The schema itself refuses registration or retention state on legacy
    // records, and a legacy origin without its metadata.
    for sql in [
        "UPDATE native_operation_items SET registered_round = 1 WHERE ordinal = 0",
        "UPDATE native_operation_items SET retained_slot = 's', retained_kind = 'file' WHERE ordinal = 0",
        "UPDATE native_operations SET registration_context = '{}' WHERE origin = 'legacy'",
        "UPDATE native_operations SET legacy = NULL WHERE origin = 'legacy'",
        "UPDATE native_operations SET origin = 'native' WHERE origin = 'legacy'",
    ] {
        assert!(fx.conn.execute(sql, []).is_err(), "{sql}");
    }

    // A label is a display name, never authority: a record of legacy origin
    // under any label is reconciled only as legacy, never by the native pass.
    fx.conn
        .execute(
            "UPDATE native_operations SET label = 'convert' WHERE operation_id = ?1",
            [id.as_str()],
        )
        .unwrap();
    let no_disposal = |_: &OperationRecord, _: &ItemRecord| None;
    let native = super::super::recover(&mut store, &scope, BYTES, &no_disposal, &mut || {
        Flow::Continue
    }, &Unsupervised)
    .unwrap();
    assert!(native.is_empty(), "{native:?}");

    // Malformed historical metadata confers no mutation authority: the
    // copies are preserved and reported, never removed or restored.
    fx.conn
        .execute(
            r#"UPDATE native_operation_items SET legacy = '{"role":"stage-output"}' WHERE ordinal = 0"#,
            [],
        )
        .unwrap();
    fx.conn
        .execute(
            r#"UPDATE native_operation_items
               SET legacy = replace(legacy, '"lifecycle":"recovery-critical"', '"lifecycle":"vital"')
               WHERE ordinal = 1"#,
            [],
        )
        .unwrap();
    let reports = pass(&mut store, &scope, Access::default());
    let malformed = report(&reports, &id);
    assert_eq!(
        malformed.conditions,
        vec![
            Condition::Unauthorized {
                ordinal: 0,
                path: "a.png".into()
            },
            Condition::Unauthorized {
                ordinal: 1,
                path: "b.png".into()
            },
        ]
    );
    assert_eq!(fx.read(p, &removable).as_deref(), Some("out"));
    assert_eq!(fx.read(p, &original).as_deref(), Some("orig"));
    assert_eq!(fx.read(p, "b.png"), None);
    assert_eq!(
        targets(&store, &id, Access::default()).unwrap(),
        Targets::default()
    );
    // So does malformed operation metadata, which validates no affected path
    // and restricts as a checkpoint does.
    fx.conn
        .execute(
            r#"UPDATE native_operations SET legacy = '{"kind":"group"}' WHERE operation_id = ?1"#,
            [id.as_str()],
        )
        .unwrap();
    let reports = pass(&mut store, &scope, Access::default());
    assert_eq!(
        report(&reports, &id).conditions[0],
        Condition::AcceptanceRequired
    );
    assert!(processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
    assert_eq!(fx.read(p, &original).as_deref(), Some("orig"));
    assert_eq!(phase(&store, &id).0, Phase::Attention);
}

#[test]
fn keep_relinquishes_only_named_obligations_and_preserves_the_files() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "archive", Some("replace"), BEFORE);
    let stage = format!("{WATERMARK}/{}", staged(11, "archive-0.cbz"));
    fx.file(p, &stage, "book");
    fx.evidence(
        p,
        &group,
        "archive-stage",
        "archive-publication-pending",
        &stage,
        (None, Some("out/book.cbz")),
        Some(4),
        Ident::Of(&stage),
        "intent",
        "unchecked",
    );
    fx.evidence(
        p,
        &group,
        "mystery",
        "archive-publication-pending",
        "elsewhere/x.cbz",
        (None, None),
        None,
        Ident::None,
        "intent",
        "unchecked",
    );
    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let id = operation_id(&group);
    let scope = fx.scope(p);

    // Unreconciled public obligations are never relinquished by keeping.
    assert!(matches!(
        keepable(&store, &id),
        Err(DurableError::Refused(_))
    ));
    pass(&mut store, &scope, Access::default());
    assert_eq!(reconciled(&mut store, &scope, &id), None);
    let reports = pass(&mut store, &scope, Access::default());
    assert!(
        report(&reports, &id)
            .conditions
            .contains(&Condition::KeptStage {
                ordinal: 0,
                path: "out/book.cbz".into()
            })
    );

    let obligations = keepable(&store, &id).unwrap();
    assert_eq!(
        obligations,
        vec![
            Relinquished::KeptStage {
                ordinal: 0,
                stage: staged(11, "archive-0.cbz")
            },
            Relinquished::Unauthorized {
                ordinal: 1,
                path: "elsewhere/x.cbz".into()
            },
        ]
    );
    assert_eq!(
        targets(&store, &id, Access::default()).unwrap(),
        Targets {
            restore: vec![],
            dispose: vec![0]
        }
    );
    // An acceptance that does not name exactly what is relinquished is
    // refused; the exact one settles as kept and changes no file.
    assert!(matches!(
        keep(&mut store, &id, &obligations[..1]),
        Err(DurableError::Refused(_))
    ));
    keep(&mut store, &id, &obligations).unwrap();
    assert_eq!(
        phase(&store, &id),
        (Phase::Settled, Some("kept".to_owned()))
    );
    assert_eq!(fx.read(p, &stage).as_deref(), Some("book"));
    assert!(store.pending(Some(p), ROOT_LABEL).unwrap().is_empty());
    // The kept copy stays recorded, so it is not unrecorded residue.
    assert!(observe_residue(&store, &scope).unwrap().entries.is_empty());
}

#[test]
fn an_unknown_recorded_identity_authorizes_nothing() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "watermark", None, BEFORE);
    let original = format!("{WATERMARK}/{}", staged(12, "0.original"));
    let zero_birth = format!("{WATERMARK}/{}", staged(12, "0.output"));
    let no_birth = format!("{WATERMARK}/{}", staged(12, "1.output"));
    for path in [&original, &zero_birth, &no_birth] {
        fx.file(p, path, "abc");
    }
    // Inode zero: every file on such a share has the recorded device and
    // inode, so it identifies nothing.
    fx.evidence(
        p,
        &group,
        "staged-original",
        "watermark-source-restoration-failed",
        &original,
        (Some("a.png"), None),
        Some(3),
        Ident::ZeroInode(&original),
        "recovery-critical",
        "present",
    );
    // A recorded zero birth time cannot tell a reused inode apart.
    fx.evidence(
        p,
        &group,
        "stage-output",
        "watermark-committed",
        &zero_birth,
        (Some("b.png"), Some("b.png")),
        Some(3),
        Ident::ZeroBirth(&zero_birth),
        "dispensable",
        "present",
    );
    // A birth time that was never recorded is optional.
    fx.evidence(
        p,
        &group,
        "stage-output",
        "watermark-committed",
        &no_birth,
        (Some("c.png"), Some("c.png")),
        Some(3),
        Ident::NoBirth(&no_birth),
        "dispensable",
        "present",
    );

    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let id = operation_id(&group);
    // The historical evidence is kept as recorded.
    let meta = HistoricalItem::parse(store.items(&id).unwrap()[0].legacy.as_deref().unwrap());
    assert_eq!(meta.unwrap().identity.unwrap().ino, "0");

    // Neither unknown identity is eligible for a targeted action.
    assert_eq!(
        targets(&store, &id, Access::default()).unwrap(),
        Targets {
            restore: vec![],
            dispose: vec![2]
        }
    );

    // Nor does either authorize a mutation: the original is not restored and
    // stays unresolved, the dispensable copy is preserved as residue, and only
    // the copy whose identity is known is removed.
    let reports = pass(&mut store, &fx.scope(p), Access::default());
    assert_eq!(
        report(&reports, &id).conditions,
        vec![
            Condition::Unauthorized {
                ordinal: 0,
                path: "a.png".into()
            },
            Condition::Residue(format!("{}: not removed", staged(12, "0.output"))),
        ]
    );
    assert_eq!(fx.read(p, &original).as_deref(), Some("abc"));
    assert_eq!(fx.read(p, "a.png"), None);
    assert_eq!(fx.read(p, &zero_birth).as_deref(), Some("abc"));
    assert_eq!(fx.read(p, &no_birth), None);
    let items = store.items(&id).unwrap();
    assert_eq!(
        (items[0].state, items[0].stage_length),
        (ItemState::NotApplied, Some(3))
    );
    assert_eq!(items[1].stage_length, None);
    assert!(
        items[1]
            .detail
            .as_deref()
            .is_some_and(|detail| detail.ends_with("its recorded identity is malformed or unknown")),
        "{:?}",
        items[1].detail
    );
    assert_eq!(phase(&store, &id).0, Phase::Attention);
}

#[test]
fn missing_critical_candidates_stay_protected_and_cleared_stages_keep_public_protection() {
    let mut fx = Fixture::new();
    let p = fx.project("p");

    // An Archive stage retained as recovery-critical, as the writer marks it
    // when the public archive was removed and not restored: missing from a
    // staging directory that is present.
    let archive = fx.group(p, "archive", Some("replace"), BEFORE);
    let stage = format!("{WATERMARK}/{}", staged(13, "archive-0.cbz"));
    std::fs::create_dir(fx.root_path(p).join(WATERMARK)).unwrap();
    fx.evidence(
        p,
        &archive,
        "archive-stage",
        "archive-restoration-failed",
        &stage,
        (None, Some("out/book.cbz")),
        Some(4),
        Ident::Foreign,
        "recovery-critical",
        "present",
    );

    // A dispensable Convert stage of a checkpointed group whose staging
    // directory is gone: its cleanup settles, its public path does not.
    let convert = fx.group(p, "convert", Some("replace"), BEFORE);
    fx.evidence(
        p,
        &convert,
        "stage-output",
        "conversion-committed",
        &format!("{CONVERT}/{}", staged(14, "0.output")),
        (Some("d.png"), Some("d.webp")),
        Some(4),
        Ident::Foreign,
        "dispensable",
        "present",
    );

    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let (archive, convert) = (operation_id(&archive), operation_id(&convert));
    let pending = |store: &Store| pending_paths(store, p);
    let scope = fx.scope(p);
    let reports = pass(&mut store, &scope, Access::default());

    // The missing candidate is uncertain, never taken as published: its
    // recorded location is kept and its live target stays protected through
    // a scan, and neither Keep nor a targeted action disposes of it.
    assert_eq!(
        report(&reports, &archive).conditions,
        vec![
            Condition::PrivateDataMissing,
            Condition::Uncertain {
                ordinal: 0,
                path: "out/book.cbz".into()
            },
        ]
    );
    let missing = &store.items(&archive).unwrap()[0];
    assert_eq!(
        (
            missing.state,
            missing.pending,
            missing.stage_name.as_deref()
        ),
        (
            ItemState::Uncertain,
            true,
            Some(staged(13, "archive-0.cbz").as_str())
        )
    );
    assert!(matches!(
        reconciliation_request(&store, &scope, &archive, Access::default()),
        Err(DurableError::Refused(_))
    ));
    assert!(matches!(
        keepable(&store, &archive),
        Err(DurableError::Refused(_))
    ));
    assert_eq!(
        targets(&store, &archive, Access::default()).unwrap(),
        Targets::default()
    );

    // The absent dispensable stage is cleared, while its checkpoint's public
    // path stays protected until the scanner reconciles it.
    assert_eq!(
        report(&reports, &convert).conditions,
        vec![due(&store, &scope, &convert)]
    );
    let cleared = &store.items(&convert).unwrap()[0];
    assert_eq!(
        (cleared.state, cleared.stage_name.as_ref(), cleared.pending),
        (ItemState::NotApplied, None, true)
    );
    assert_eq!(pending(&store), vec!["d.webp", "out/book.cbz"]);
    assert_eq!(phase(&store, &convert).0, Phase::Attention);
    assert_eq!(
        reconciled(&mut store, &scope, &convert).as_deref(),
        Some("legacy_resolved")
    );
    assert_eq!(pending(&store), vec!["out/book.cbz"]);
}

#[test]
fn reconciliation_settles_only_eligible_items_the_scan_actually_covered() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let other = fx.project("other");

    // A checkpointed Watermark whose recovery-critical original is missing
    // from a staging directory that answers, with two published outputs.
    let group = fx.group(p, "watermark", Some("replace"), BEFORE);
    std::fs::create_dir(fx.root_path(p).join(WATERMARK)).unwrap();
    fx.evidence(
        p,
        &group,
        "staged-original",
        "watermark-restoration-failed",
        &format!("{WATERMARK}/{}", staged(15, "0.original")),
        (Some("art/a.png"), Some("art/a-wm.png")),
        Some(3),
        Ident::Foreign,
        "recovery-critical",
        "present",
    );
    for output in ["art/a-wm.png", "out/b.png"] {
        fx.evidence(
            p,
            &group,
            "published-output",
            "watermark-publication-pending",
            output,
            (Some("art/a.png"), Some(output)),
            None,
            Ident::None,
            "intent",
            "unchecked",
        );
    }
    // A legacy Archive output the scanner's policy keeps out of the
    // catalogue, its generation provenance long gone.
    let archive = fx.group(p, "archive", Some("public-create"), BEFORE);
    fx.file(p, "out/book.zip", "zip bytes");
    fx.evidence(
        p,
        &archive,
        "published-archive",
        "archive-publication-pending",
        "out/book.zip",
        (None, Some("out/book.zip")),
        None,
        Ident::None,
        "intent",
        "unchecked",
    );

    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let (id, archive) = (operation_id(&group), operation_id(&archive));
    let scope = fx.scope(p);
    pass(&mut store, &scope, Access::default());

    // Only the published outputs await a scan; the missing original's
    // protection is not a scan obligation and is never requested.
    let request = reconciliation_request(&store, &scope, &id, Access::default()).unwrap();
    assert_eq!(
        request
            .items
            .iter()
            .map(|item| (item.ordinal, item.paths.clone()))
            .collect::<Vec<_>>(),
        vec![
            (1, vec!["art/a-wm.png".to_owned()]),
            (2, vec!["out/b.png".to_owned()])
        ]
    );
    let before = store.items(&id).unwrap();

    // Ineligible targets change nothing: an item the records do not ask to
    // reconcile, another project's grant, and a coverage of more or fewer
    // paths than were requested.
    let mut forged = request.clone();
    forged.items.insert(
        0,
        RequestedItem {
            ordinal: 0,
            state: ItemState::Uncertain,
            paths: vec!["art/a.png".to_owned()],
        },
    );
    let all = |paths: usize| vec![Coverage::Reconciled; paths];
    let complete = ProjectCoverage::Complete;
    for refused in [
        settle_reconciled(&mut store, &scope, &forged, all(3), complete),
        settle_reconciled(&mut store, &fx.scope(other), &request, all(2), complete),
        settle_reconciled(&mut store, &scope, &request, all(3), complete),
        settle_reconciled(&mut store, &scope, &request, all(1), complete),
        settle_reconciled(&mut store, &scope, &request, all(0), complete),
    ] {
        assert!(
            matches!(refused, Err(DurableError::Refused(_))),
            "{refused:?}"
        );
    }
    // Nor does a request that differs from its records in any one respect.
    let differing: [fn(&mut ReconciliationRequest); 11] = [
        |request| request.project_id = None,
        |request| request.root_label = "elsewhere".to_owned(),
        |request| request.generation = "0".repeat(32),
        |request| request.acceptance = true,
        |request| request.items[0].ordinal = 0,
        |request| request.items[1].state = ItemState::Applied,
        |request| request.items[1].paths[0].push('x'),
        |request| request.items[0].paths.push("art/a.png".to_owned()),
        |request| request.items.swap(0, 1),
        |request| drop(request.items.pop()),
        |request| {
            request.accepted = vec![Relinquished::Uncertain {
                ordinal: 0,
                path: "art/a.png".to_owned(),
            }]
        },
    ];
    for (n, differ) in differing.into_iter().enumerate() {
        let mut stale = request.clone();
        differ(&mut stale);
        assert_ne!(stale, request, "{n}");
        let paths = stale.path_count();
        let refused = settle_reconciled(&mut store, &scope, &stale, all(paths), complete);
        assert!(matches!(refused, Err(DurableError::Refused(_))), "{n}: {refused:?}");
    }
    assert_eq!(store.items(&id).unwrap(), before);

    // Another hold kept the scan from reconciling one path: only the covered
    // item is released, however successful the scan was overall.
    let partial = settle_reconciled(
        &mut store,
        &scope,
        &request,
        vec![Coverage::Reconciled, Coverage::Held],
        ProjectCoverage::Incomplete,
    )
    .unwrap();
    assert_eq!(
        partial,
        Settlement {
            released: vec![1],
            outcome: None
        }
    );
    assert_eq!(
        pending_paths(&store, p),
        vec!["art/a.png", "out/b.png", "out/book.zip"]
    );
    // The earlier request is no longer current.
    assert!(matches!(
        settle_reconciled(&mut store, &scope, &request, all(2), complete),
        Err(DurableError::Refused(_))
    ));

    // A scan that established nothing releases nothing, and the same request
    // is made again.
    let again = reconciliation_request(&store, &scope, &id, Access::default()).unwrap();
    assert_eq!(again.items.len(), 1);
    for coverage in [Coverage::Held, Coverage::Indeterminate] {
        let nothing =
            settle_reconciled(&mut store, &scope, &again, vec![coverage], complete).unwrap();
        assert_eq!(nothing.released, Vec::<u32>::new());
    }
    assert_eq!(
        scan(&mut store, &scope, &id, |_| Coverage::Missing).unwrap(),
        Settlement {
            released: vec![2],
            outcome: None
        }
    );
    // The missing original stays protected and unresolved.
    assert_eq!(pending_paths(&store, p), vec!["art/a.png", "out/book.zip"]);
    assert_eq!(phase(&store, &id).0, Phase::Attention);

    // The excluded Archive output owes no catalogue state: its obligation
    // settles without reconstructed provenance, and the output is kept.
    assert_eq!(
        scan(&mut store, &scope, &archive, |_| Coverage::Excluded)
            .unwrap()
            .outcome
            .as_deref(),
        Some("legacy_resolved")
    );
    let item = &store.items(&archive).unwrap()[0];
    assert!(
        item.detail
            .as_deref()
            .is_some_and(|detail| detail.contains("provenance is not reconstructed")),
        "{item:?}"
    );
    assert_eq!(fx.read(p, "out/book.zip").as_deref(), Some("zip bytes"));
    assert_eq!(pending_paths(&store, p), vec!["art/a.png"]);
}

#[test]
fn a_repeated_path_is_fulfilled_in_every_item_by_any_of_its_entries() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "watermark", Some("replace"), BEFORE);
    for output in ["out/r.png", "out/held.png", "out/r.png", "out/done.png"] {
        fx.evidence(
            p,
            &group,
            "published-output",
            "watermark-publication-pending",
            output,
            (Some("art/a.png"), Some(output)),
            None,
            Ident::None,
            "intent",
            "unchecked",
        );
    }
    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let (id, scope) = (operation_id(&group), fx.scope(p));
    pass(&mut store, &scope, Access::default());
    let request = reconciliation_request(&store, &scope, &id, Access::default()).unwrap();
    let ordinals = |path: &str| -> Vec<u32> {
        let named = |item: &&RequestedItem| item.paths == [path];
        request.items.iter().filter(named).map(|item| item.ordinal).collect()
    };
    let repeated = ordinals("out/r.png");
    assert_eq!((repeated.len(), request.path_count()), (2, 4));

    // Only one entry of the repeated path is fulfilled, by exclusion.
    let mut entries = [Coverage::Held, Coverage::Excluded].into_iter();
    let coverage = request
        .items
        .iter()
        .map(|item| match item.paths[0].as_str() {
            "out/r.png" => entries.next().unwrap(),
            "out/held.png" => Coverage::Held,
            _ => Coverage::Reconciled,
        })
        .collect();
    let settled =
        settle_reconciled(&mut store, &scope, &request, coverage, ProjectCoverage::Complete)
            .unwrap();
    let mut released = [repeated.clone(), ordinals("out/done.png")].concat();
    released.sort_unstable();
    assert_eq!((settled.released, settled.outcome), (released, None));
    assert_eq!(pending_paths(&store, p), ["out/held.png"]);
    let items = store.items(&id).unwrap();
    let excluded = |ordinal: u32| {
        let detail = items[ordinal as usize].detail.as_deref().unwrap();
        detail.contains("provenance is not reconstructed")
    };
    assert!(repeated.iter().all(|ordinal| excluded(*ordinal)));
    assert!(!excluded(ordinals("out/done.png")[0]));
}

/// [`share_repeated`] against its definition, searched path by path: an
/// item's footprint is fulfilled once every path of it has some fulfilling
/// entry, and excluded once one of its paths has an excluded entry.
#[test]
fn repeated_paths_share_their_entries_as_a_search_of_every_entry_finds_them() {
    const HOW: [Coverage; 5] = [
        Coverage::Reconciled,
        Coverage::Missing,
        Coverage::Excluded,
        Coverage::Held,
        Coverage::Indeterminate,
    ];
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut below = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound as u64) as usize
    };
    let mut shared = 0;
    for _ in 0..4_000 {
        let alphabet = 1 + below(8);
        let items = (0..below(8) as u32)
            .map(|ordinal| RequestedItem {
                ordinal,
                state: ItemState::Applied,
                paths: (0..1 + below(2)).map(|_| format!("p{}", below(alphabet))).collect(),
            })
            .collect();
        let request = ReconciliationRequest {
            operation_id: OperationId::parse(&"a".repeat(32)).unwrap(),
            project_id: Some(1),
            root_label: ROOT_LABEL.to_owned(),
            generation: "b".repeat(32),
            items,
            acceptance: false,
            accepted: Vec::new(),
        };
        let reported: Vec<Coverage> =
            (0..request.path_count()).map(|_| HOW[below(HOW.len())]).collect();
        let named: Vec<(&String, Coverage)> = request
            .items
            .iter()
            .flat_map(|item| &item.paths)
            .zip(reported.iter().copied())
            .collect();
        let any = |path: &String, holds: fn(Coverage) -> bool| {
            named.iter().any(|(named, how)| *named == path && holds(*how))
        };
        let mut coverage = reported.clone();
        share_repeated(&request, &mut coverage);
        shared += usize::from(coverage != reported);
        let mut rest = coverage.as_slice();
        for item in &request.items {
            let (own, after) = rest.split_at(item.paths.len());
            rest = after;
            assert_eq!(
                own.iter().all(|how| how.fulfils()),
                item.paths.iter().all(|path| any(path, Coverage::fulfils)),
                "{request:?} {reported:?}"
            );
            assert_eq!(
                own.contains(&Coverage::Excluded),
                item.paths.iter().any(|path| any(path, |how| how == Coverage::Excluded)),
                "{request:?} {reported:?}"
            );
        }
    }
    assert!(shared > 1_000, "{shared}");
}

#[test]
fn a_checkpoint_of_unrecognized_entries_only_stays_restricted_until_accepted() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "workflow-prompt", Some("replace"), BEFORE);
    fx.file(p, "art/x.png", "whose?");
    fx.evidence(
        p,
        &group,
        "mystery",
        "publication-pending",
        "art/x.png",
        (Some("art/x.png"), None),
        None,
        Ident::None,
        "intent",
        "unchecked",
    );
    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let id = operation_id(&group);
    let scope = fx.scope(p);

    // A nonempty item list validates no affected path.
    assert!(processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
    assert!(matches!(
        keepable(&store, &id),
        Err(DurableError::Refused(_))
    ));
    let unauthorized = || Condition::Unauthorized {
        ordinal: 0,
        path: "art/x.png".into(),
    };
    let reports = pass(&mut store, &scope, Access::default());
    assert_eq!(
        report(&reports, &id).conditions,
        vec![Condition::AcceptanceRequired, unauthorized()]
    );
    let archived = pass(&mut store, &scope, Access { archived: true });
    assert_eq!(
        report(&archived, &id).conditions,
        vec![
            Condition::AcceptanceRequired,
            unauthorized(),
            Condition::Archived
        ]
    );
    assert!(matches!(
        reconciliation_request(&store, &scope, &id, Access { archived: true }),
        Err(DurableError::Refused(_))
    ));

    // "Accept current files" is a scan of the project with nothing exempt;
    // nothing but that acceptance settles it.
    let request = reconciliation_request(&store, &scope, &id, Access::default()).unwrap();
    assert!(request.acceptance && request.items.is_empty());
    let mut ordinary = request.clone();
    ordinary.acceptance = false;
    assert!(matches!(
        settle_reconciled(
            &mut store,
            &scope,
            &ordinary,
            vec![],
            ProjectCoverage::Complete
        ),
        Err(DurableError::Refused(_))
    ));
    assert!(processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
    // A scan that succeeded but left part of the project unreconciled (another
    // hold, a branch that vanished mid-walk) accepts nothing, however empty
    // its item list; the same request stays current.
    assert_eq!(
        settle_reconciled(
            &mut store,
            &scope,
            &request,
            vec![],
            ProjectCoverage::Incomplete
        )
        .unwrap(),
        Settlement {
            released: vec![],
            outcome: None
        }
    );
    assert_eq!(phase(&store, &id), (Phase::Attention, None));
    assert!(processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
    assert_eq!(
        settle_reconciled(&mut store, &scope, &request, vec![], ProjectCoverage::Complete)
            .unwrap()
            .outcome
            .as_deref(),
        Some("legacy_accepted")
    );
    assert!(!processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
    // Acceptance deletes nothing.
    assert_eq!(fx.read(p, "art/x.png").as_deref(), Some("whose?"));
}

#[test]
fn an_archived_project_settles_confirmed_absent_cleanup_and_keeps_everything_else() {
    let mut fx = Fixture::new();
    let p = fx.project("p");
    let group = fx.group(p, "convert", Some("replace"), BEFORE);
    let absent = format!("{CONVERT}/{}", staged(16, "0.output"));
    let present = format!("{CONVERT}/{}", staged(16, "0.source"));
    fx.file(p, &present, "png!");
    fx.file(p, "a.webp", "webp");
    fx.evidence(
        p,
        &group,
        "stage-output",
        "conversion-committed",
        &absent,
        (Some("a.png"), Some("a.webp")),
        Some(4),
        Ident::Foreign,
        "dispensable",
        "present",
    );
    fx.evidence(
        p,
        &group,
        "original-backup",
        "manual-scan-redundant",
        &present,
        (Some("a.png"), Some("a.webp")),
        Some(4),
        Ident::Of(&present),
        "dispensable",
        "present",
    );
    fx.evidence(
        p,
        &group,
        "published-output",
        "conversion-committed",
        "a.webp",
        (Some("a.png"), Some("a.webp")),
        None,
        Ident::None,
        "dispensable",
        "present",
    );
    let mut store = fx.store();
    transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
    let id = operation_id(&group);
    let archived = Access { archived: true };
    let before = store.items(&id).unwrap();

    // Storage that does not answer is never taken as empty.
    let reports = pass(&mut store, &fx.unreachable_scope(p), archived);
    assert!(
        matches!(
            report(&reports, &id).conditions[..],
            [Condition::Unavailable(_), ..]
        ),
        "{reports:?}"
    );
    assert_eq!(store.items(&id).unwrap(), before);

    // Observed read-only: the absent dispensable stage's cleanup settles
    // without unarchiving, while the present copy is not removed, the public
    // path keeps its protection, and no scan is requested.
    let scope = fx.scope(p);
    let reports = pass(&mut store, &scope, archived);
    assert_eq!(report(&reports, &id).conditions, vec![Condition::Archived]);
    let items = store.items(&id).unwrap();
    assert_eq!(
        (items[0].stage_name.as_ref(), items[0].pending),
        (None, true)
    );
    assert_eq!(
        items[1].stage_name.as_deref(),
        Some(staged(16, "0.source").as_str())
    );
    assert_eq!(fx.read(p, &present).as_deref(), Some("png!"));
    assert_eq!(pending_paths(&store, p), vec!["a.png", "a.webp", "a.webp"]);
    assert_eq!(phase(&store, &id).0, Phase::Attention);
    assert!(matches!(
        reconciliation_request(&store, &scope, &id, archived),
        Err(DurableError::Refused(_))
    ));
    assert_eq!(targets(&store, &id, archived).unwrap(), Targets::default());

    // Once unarchived, the public path is reconciled and the rest settles.
    assert_eq!(reconciled(&mut store, &scope, &id), None);
    let reports = pass(&mut store, &scope, Access::default());
    assert_eq!(
        phase(&store, &id),
        (Phase::Settled, Some("legacy_resolved".to_owned()))
    );
    assert!(report(&reports, &id).conditions.is_empty());
    assert_eq!(fx.read(p, &present), None);
    assert_eq!(fx.read(p, "a.webp").as_deref(), Some("webp"));
}

mod details {
    //! Recovery Details: the records-only projection, its bounded retrieval
    //! and pass enrichment, resolved-history acknowledgement, "Accept current
    //! situation" and explicit disposal.

    use super::*;
    use crate::persistence::legacy::GATE_PREFIX;
    use crate::recovery::acknowledge;
    use crate::recovery::projection::{
        self, Action, CopyRole, Cursor, DEFAULT_BUDGET, ItemCondition, Observation, Page, Standing,
    };

    fn details(
        store: &Store,
        project: i64,
        access: Access,
        reports: &[Report],
        after: Option<&Cursor>,
        budget: usize,
    ) -> Page {
        projection::project(
            store,
            Some(project),
            ROOT_LABEL,
            access,
            reports,
            &Default::default(),
            after,
            budget,
        )
        .unwrap()
    }

    fn standings(page: &Page) -> Vec<(OperationId, Standing)> {
        page.entries
            .iter()
            .map(|entry| (entry.operation_id.clone(), entry.standing))
            .collect()
    }

    fn actions<'p>(page: &'p Page, id: &OperationId) -> &'p [Action] {
        &page
            .entries
            .iter()
            .find(|entry| &entry.operation_id == id && !entry.continued)
            .unwrap_or_else(|| panic!("no entry for {}: {page:?}", id.as_str()))
            .actions
    }

    /// Every regular file beneath the project root, with its content.
    fn files(fx: &Fixture, project: i64) -> Vec<(String, String)> {
        fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    let name = path
                        .strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    out.push((name, std::fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&fx.root_path(project), &fx.root_path(project), &mut out);
        out.sort();
        out
    }

    fn gate_of(adoption: &Transfer, project: i64) -> OperationId {
        adopted(adoption, &format!("{GATE_PREFIX}{project}"))
            .operation_id
            .clone()
    }

    /// What recovery has not taken over is counted, never listed: all of it
    /// before the adoption, and only what no adoption may take after it.
    #[test]
    fn the_groups_recovery_has_not_taken_over_are_counted_on_every_page() {
        let mut fx = Fixture::new();
        let (p, q) = (fx.project("p"), fx.project("q"));
        fx.group(p, "convert", Some("replace"), BEFORE);
        fx.group(p, "convert", Some("replace"), LATER);
        fx.group(p, "archive", None, LATER);
        let counted = |store: &Store, project| {
            let page = details(store, project, Access::default(), &[], None, DEFAULT_BUDGET);
            assert_eq!(page.to_json()["unadopted_legacy"]["groups"], page.unadopted_legacy.groups);
            (page.unadopted_legacy.groups, page.entries.len())
        };
        let mut store = fx.store();
        assert_eq!((counted(&store, p), counted(&store, q)), ((3, 0), (0, 0)));
        transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        assert_eq!((counted(&store, p), counted(&store, q)), ((2, 1), (0, 0)));
        assert_eq!(fx.count("SELECT count(*) FROM processing_recovery_mutation_groups"), 2, "reading them changes none");
    }

    /// Two originals the records alone would have put back, one of which is
    /// another file than the one recorded: the pass restores the first and
    /// reports the second as not its own, and what it reports so is not told
    /// as one CreatorCrate puts back by itself.
    #[test]
    fn a_copy_a_pass_could_not_confirm_is_not_told_as_one_it_puts_back() {
        let mut fx = Fixture::new();
        let p = fx.project("p");
        let group = fx.group(p, "watermark", None, BEFORE);
        for (n, name) in [(40u8, "a.png"), (41, "b.png")] {
            let original = format!("{WATERMARK}/{}", staged(n, "0.original"));
            fx.file(p, &original, "orig");
            fx.evidence(
                p,
                &group,
                "staged-original",
                "watermark-restoration-failed",
                &original,
                (Some(name), None),
                Some(4),
                if n == 40 { Ident::Of(&original) } else { Ident::OtherBirth(&original) },
                "recovery-critical",
                "present",
            );
        }
        let mut store = fx.store();
        transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        let restorable = |page: &Page| -> Vec<bool> { page.entries[0].items.iter().map(|item| item.restorable).collect() };
        let records = details(&store, p, Access::default(), &[], None, DEFAULT_BUDGET);
        assert_eq!(restorable(&records), [true, true], "the records alone");

        let reports = pass(&mut store, &fx.scope(p), Access::default());
        assert_eq!(fx.read(p, "a.png").as_deref(), Some("orig"), "the confirmed copy is put back");
        assert_eq!(fx.read(p, "b.png"), None);
        assert_eq!(fx.read(p, &format!("{WATERMARK}/{}", staged(41, "0.original"))).as_deref(), Some("orig"), "the other is kept");
        let told = details(&store, p, Access::default(), &reports, None, DEFAULT_BUDGET);
        let unconfirmed = &told.entries[0].items[1];
        assert_eq!(unconfirmed.conditions, [ItemCondition::Unauthorized]);
        assert!(!unconfirmed.restorable);
        assert_eq!(told.to_json()["entries"][0]["items"][1]["restorable"], false);
        assert_eq!(targets(&store, &operation_id(&group), Access::default()).unwrap().restore, [1], "the records still hold it");
    }

    #[test]
    fn records_only_projection_is_bounded_resumable_and_enriched_only_by_a_pass() {
        let mut fx = Fixture::new();
        let p = fx.project("p");
        fx.gate(p, BEFORE, false);
        // Settles once its dispensable copy is removed.
        let settles = fx.group(p, "watermark", None, BEFORE);
        let spent = format!("{WATERMARK}/{}", staged(30, "0.output"));
        fx.file(p, &spent, "out");
        fx.evidence(
            p,
            &settles,
            "stage-output",
            "watermark-committed",
            &spent,
            (Some("a.png"), Some("a.png")),
            Some(3),
            Ident::Of(&spent),
            "dispensable",
            "present",
        );
        // Restores its original and keeps an intent copy.
        let active = fx.group(p, "watermark", None, BEFORE);
        let original = format!("{WATERMARK}/{}", staged(31, "0.original"));
        let intent = format!("{WATERMARK}/{}", staged(31, "0.output"));
        fx.file(p, &original, "orig");
        fx.file(p, &intent, "half");
        fx.evidence(
            p,
            &active,
            "staged-original",
            "watermark-restoration-failed",
            &original,
            (Some("b.png"), None),
            Some(4),
            Ident::Of(&original),
            "recovery-critical",
            "present",
        );
        fx.evidence(
            p,
            &active,
            "stage-output",
            "watermark-publication-pending",
            &intent,
            (Some("b.png"), Some("b.png")),
            Some(4),
            Ident::Of(&intent),
            "intent",
            "present",
        );
        // A checkpoint of unrecognized entries only, in another project.
        let q = fx.project("q");
        let restricted = fx.group(q, "convert", Some("replace"), BEFORE);
        fx.evidence(
            q,
            &restricted,
            "mystery",
            "conversion-publication-pending",
            "x.png",
            (None, None),
            None,
            Ident::None,
            "intent",
            "unchecked",
        );
        let mut store = fx.store();
        let adoption = transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        let gate_id = gate_of(&adoption, p);
        let (settles, active) = (operation_id(&settles), operation_id(&active));
        let before = files(&fx, p);

        // Records only: active recovery in creation order, then the resolved
        // gate; nothing observed, no pass condition claimed.
        let page = details(&store, p, Access::default(), &[], None, DEFAULT_BUDGET);
        assert_eq!(
            standings(&page),
            vec![
                (settles.clone(), Standing::Active),
                (active.clone(), Standing::Active),
                (gate_id.clone(), Standing::Resolved),
            ]
        );
        assert!(page.next.is_none() && !page.processing_restricted);
        for entry in &page.entries {
            assert_eq!(entry.storage, Observation::NotObserved);
            assert!(entry.conditions.is_empty() && entry.complete && !entry.continued);
            assert!(entry.items.iter().all(|item| item.conditions.is_empty()));
        }
        let roles = |page: &Page| -> Vec<_> {
            page.entries[1]
                .items
                .iter()
                .map(|item| {
                    (
                        item.role,
                        item.critical,
                        item.staged,
                        item.pending,
                        item.restorable,
                        item.disposable,
                    )
                })
                .collect()
        };
        assert_eq!(
            roles(&page),
            vec![
                (Some(CopyRole::Original), true, true, false, true, false),
                (Some(CopyRole::Candidate), false, true, false, false, true),
            ]
        );
        assert_eq!(page.entries[1].since.as_deref(), Some(BEFORE));
        assert_eq!(
            actions(&page, &active),
            [Action::CheckAgain, Action::Keep, Action::Dispose]
        );
        assert_eq!(actions(&page, &gate_id), [Action::Acknowledge]);
        // An archived project offers no physical action, only records-only
        // ones.
        let archived = details(
            &store,
            p,
            Access { archived: true },
            &[],
            None,
            DEFAULT_BUDGET,
        );
        assert_eq!(
            actions(&archived, &active),
            [Action::CheckAgain, Action::Keep]
        );
        assert!(
            roles(&archived)
                .iter()
                .all(|(.., restorable, disposable)| !restorable && !disposable)
        );

        // It never touches storage: the same page with the project gone.
        let aside = fx.scratch.path.join("aside");
        std::fs::rename(fx.root_path(p), &aside).unwrap();
        assert_eq!(
            details(&store, p, Access::default(), &[], None, DEFAULT_BUDGET),
            page
        );
        std::fs::rename(&aside, fx.root_path(p)).unwrap();

        // The smallest budget still delivers every entry and item exactly
        // once, one per page, splitting operations and resuming at their
        // items.
        let flatten = |page: &Page| -> Vec<(String, Option<u32>)> {
            page.entries
                .iter()
                .flat_map(|entry| {
                    let id = entry.operation_id.as_str().to_owned();
                    let mut parts: Vec<_> = (!entry.continued)
                        .then(|| (id.clone(), None))
                        .into_iter()
                        .collect();
                    parts.extend(
                        entry
                            .items
                            .iter()
                            .map(|item| (id.clone(), Some(item.ordinal))),
                    );
                    parts
                })
                .collect()
        };
        let (mut paged, mut cursor, mut pages) = (Vec::new(), None, Vec::new());
        loop {
            let small = details(&store, p, Access::default(), &[], cursor.as_ref(), 1);
            assert!(!small.entries.is_empty());
            paged.extend(flatten(&small));
            cursor = small.next.clone();
            pages.push(small);
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(paged, flatten(&page));
        assert_eq!(pages.len(), paged.len());
        let split = &pages[2].entries[0];
        assert!(!split.complete && split.items.is_empty() && !split.actions.is_empty());
        let continued = &pages[3].entries[0];
        assert!(continued.continued && continued.actions.is_empty());
        assert_eq!(continued.items.len(), 1);

        // A checkpoint with no validated path restricts processing, and only
        // its acceptance scan is offered, never while archived.
        let restricted = operation_id(&restricted);
        let page_q = details(&store, q, Access::default(), &[], None, DEFAULT_BUDGET);
        assert!(page_q.processing_restricted);
        assert_eq!(
            actions(&page_q, &restricted),
            [Action::CheckAgain, Action::AcceptCurrentFiles]
        );
        let archived_q = details(
            &store,
            q,
            Access { archived: true },
            &[],
            None,
            DEFAULT_BUDGET,
        );
        assert_eq!(actions(&archived_q, &restricted), [Action::CheckAgain]);
        // Its pass concludes from the records alone, so it claims no storage
        // answer.
        let reports = pass(&mut store, &fx.scope(q), Access::default());
        assert_eq!(
            report(&reports, &restricted).conditions[0],
            Condition::AcceptanceRequired
        );
        let observed = details(&store, q, Access::default(), &reports, None, DEFAULT_BUDGET);
        assert_eq!(
            (observed.entries[0].standing, &observed.entries[0].storage),
            (Standing::Active, &Observation::NotObserved)
        );

        // A pass that cannot observe storage makes it unavailable, nothing
        // else.
        let reports = pass(&mut store, &fx.unreachable_scope(p), Access::default());
        let unavailable = details(&store, p, Access::default(), &reports, None, DEFAULT_BUDGET);
        assert_eq!(
            standings(&unavailable)[..2],
            [
                (settles.clone(), Standing::Unavailable),
                (active.clone(), Standing::Unavailable),
            ]
        );
        assert!(matches!(
            unavailable.entries[0].storage,
            Observation::Unavailable(_)
        ));
        assert_eq!(files(&fx, p), before);

        // A pass that settles an operation shows it as settled
        // automatically; its conditions enrich only the reported items.
        // History is newest settlement first: settle after the gate's
        // millisecond.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let reports = pass(&mut store, &fx.scope(p), Access::default());
        let enriched = details(&store, p, Access::default(), &reports, None, DEFAULT_BUDGET);
        assert_eq!(
            standings(&enriched),
            vec![
                (active.clone(), Standing::Active),
                (settles.clone(), Standing::SettledAutomatically),
                (gate_id.clone(), Standing::Resolved),
            ]
        );
        let entry = &enriched.entries[0];
        assert_eq!(entry.storage, Observation::Answered);
        assert_eq!(
            (
                entry.items[0].state,
                entry.items[0].pending,
                entry.items[0].awaiting_scan
            ),
            (ItemState::Applied, true, true)
        );
        assert_eq!(entry.items[1].conditions, [ItemCondition::KeptStage]);
        // Without the reports, the same records read as resolved history.
        assert_eq!(
            standings(&details(
                &store,
                p,
                Access::default(),
                &[],
                None,
                DEFAULT_BUDGET
            ))[1],
            (settles.clone(), Standing::Resolved)
        );
    }

    #[test]
    fn acknowledgement_affects_only_eligible_history_and_survives_reload() {
        let mut fx = Fixture::new();
        let p = fx.project("p");
        let q = fx.project("q");
        fx.gate(p, BEFORE, false);
        let active = fx.group(q, "watermark", Some("replace"), BEFORE);
        fx.evidence(
            q,
            &active,
            "published-output",
            "watermark-publication-pending",
            "out/a.png",
            (Some("a.png"), Some("out/a.png")),
            None,
            Ident::None,
            "dispensable",
            "unchecked",
        );
        let mut store = fx.store();
        let adoption = transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        let gate_id = gate_of(&adoption, p);
        let active = operation_id(&active);
        let refused =
            |result: Result<(), DurableError>| matches!(result, Err(DurableError::Refused(_)));

        // Another project's request, and an active record, are refused.
        assert!(refused(acknowledge(
            &mut store,
            Some(q),
            ROOT_LABEL,
            &gate_id
        )));
        assert!(refused(acknowledge(
            &mut store,
            Some(q),
            ROOT_LABEL,
            &active
        )));
        let record = store.operation(&active).unwrap().unwrap();
        assert_eq!(
            (record.phase, record.acknowledged_at),
            (Phase::Attention, None)
        );

        // The archived project's history is acknowledged without unarchiving
        // and without its storage.
        std::fs::remove_dir(fx.root_path(p)).unwrap();
        let archived = Access { archived: true };
        assert_eq!(
            actions(
                &details(&store, p, archived, &[], None, DEFAULT_BUDGET),
                &gate_id
            ),
            [Action::Acknowledge]
        );
        acknowledge(&mut store, Some(p), ROOT_LABEL, &gate_id).unwrap();
        assert!(refused(acknowledge(
            &mut store,
            Some(p),
            ROOT_LABEL,
            &gate_id
        )));
        store.close().unwrap();

        let store = fx.store();
        assert!(
            details(&store, p, archived, &[], None, DEFAULT_BUDGET)
                .entries
                .is_empty()
        );
        let record = store.operation(&gate_id).unwrap().unwrap();
        assert!(record.acknowledged_at.is_some());
        assert_eq!(
            (record.phase, record.outcome.as_deref()),
            (Phase::Settled, Some("legacy_resolved"))
        );
        // Nothing of the active record was released.
        assert_eq!(pending_paths(&store, q), vec!["out/a.png"]);
    }

    #[test]
    fn accepting_the_current_situation_preserves_uncertain_outcomes_and_waits_for_its_scan() {
        let mut fx = Fixture::new();
        let p = fx.project("p");
        let group = fx.group(p, "watermark", Some("replace"), BEFORE);
        let original = format!("{WATERMARK}/{}", staged(40, "0.original"));
        std::fs::create_dir_all(fx.root_path(p).join(WATERMARK)).unwrap();
        fx.file(p, "keep.txt", "unrelated");
        fx.evidence(
            p,
            &group,
            "staged-original",
            "watermark-restoration-failed",
            &original,
            (Some("a.png"), None),
            Some(3),
            Ident::Foreign,
            "recovery-critical",
            "unchecked",
        );
        fx.evidence(
            p,
            &group,
            "published-output",
            "watermark-publication-pending",
            "out/a.png",
            (Some("a.png"), Some("out/a.png")),
            None,
            Ident::None,
            "dispensable",
            "unchecked",
        );
        // A record that will belong to another generation.
        let q = fx.project("q");
        let other = fx.group(q, "watermark", Some("replace"), BEFORE);
        fx.evidence(
            q,
            &other,
            "published-output",
            "watermark-publication-pending",
            "out/q.png",
            (Some("q.png"), Some("out/q.png")),
            None,
            Ident::None,
            "dispensable",
            "unchecked",
        );
        let mut store = fx.store();
        transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        let (id, other) = (operation_id(&group), operation_id(&other));
        let scope = fx.scope(p);
        pass(&mut store, &scope, Access::default());
        // The recovery-critical original is missing: uncertain and protected,
        // never relinquished by Keep.
        let item = &store.items(&id).unwrap()[0];
        assert_eq!((item.state, item.pending), (ItemState::Uncertain, true));
        assert!(keepable(&store, &id).is_err());
        let before = files(&fx, p);

        let accepted = acceptable(&store, &id, Access::default()).unwrap();
        assert_eq!(
            accepted,
            vec![Relinquished::Uncertain {
                ordinal: 0,
                path: "a.png".into()
            }]
        );
        // Its published path awaits the scanner: the rescan that
        // `reconciliation_request` admits is offered.
        let page = details(&store, p, Access::default(), &[], None, DEFAULT_BUDGET);
        assert_eq!(
            actions(&page, &id),
            [
                Action::CheckAgain,
                Action::AcceptCurrentSituation,
                Action::Rescan
            ]
        );
        assert!(reconciliation_request(&store, &scope, &id, Access::default()).is_ok());
        // Its scan is withheld while archived; a stale or different
        // confirmation is refused.
        let archived = Access { archived: true };
        let page = details(&store, p, archived, &[], None, DEFAULT_BUDGET);
        assert_eq!(actions(&page, &id), [Action::CheckAgain]);
        assert!(acceptable(&store, &id, archived).is_err());
        assert!(accept_current_situation(&mut store, &scope, &id, &accepted, archived).is_err());
        for stale in [
            vec![],
            vec![Relinquished::Uncertain {
                ordinal: 1,
                path: "out/a.png".into(),
            }],
        ] {
            assert!(
                accept_current_situation(&mut store, &scope, &id, &stale, Access::default())
                    .is_err()
            );
        }
        let request =
            accept_current_situation(&mut store, &scope, &id, &accepted, Access::default())
                .unwrap();
        let requested: Vec<_> = request.items.iter().map(|item| item.ordinal).collect();
        assert_eq!(
            (requested, request.accepted.clone()),
            (vec![0, 1], accepted.clone())
        );
        assert_eq!(phase(&store, &id).0, Phase::Attention);

        // Another hold keeps the accepted target from being reconciled: the
        // independent public path settles as covered, nothing is accepted.
        let partial = settle_reconciled(
            &mut store,
            &scope,
            &request,
            vec![Coverage::Held, Coverage::Reconciled],
            ProjectCoverage::Complete,
        )
        .unwrap();
        assert_eq!((partial.released, partial.outcome), (vec![1], None));
        let item = &store.items(&id).unwrap()[0];
        assert_eq!((item.state, item.pending), (ItemState::Uncertain, true));
        // That request is now stale.
        let full =
            |request: &ReconciliationRequest| vec![Coverage::Reconciled; request.path_count()];
        assert!(
            settle_reconciled(
                &mut store,
                &scope,
                &request,
                full(&request),
                ProjectCoverage::Complete
            )
            .is_err()
        );

        // Confirmed again and fully reconciled: settled as accepted, the
        // item still uncertain, never restored, and no file changed.
        let accepted = acceptable(&store, &id, Access::default()).unwrap();
        let request =
            accept_current_situation(&mut store, &scope, &id, &accepted, Access::default())
                .unwrap();
        let settled = settle_reconciled(
            &mut store,
            &scope,
            &request,
            full(&request),
            ProjectCoverage::Incomplete,
        )
        .unwrap();
        assert_eq!(
            (settled.released, settled.outcome.as_deref()),
            (vec![0], Some("accepted_unresolved"))
        );
        let item = &store.items(&id).unwrap()[0];
        assert_eq!(
            (item.state, item.pending, item.stage_name.as_deref()),
            (
                ItemState::Uncertain,
                false,
                Some(staged(40, "0.original").as_str())
            )
        );
        assert_eq!(files(&fx, p), before);
        assert!(pending_paths(&store, p).is_empty());
        let page = details(&store, p, Access::default(), &[], None, DEFAULT_BUDGET);
        assert_eq!(standings(&page), vec![(id.clone(), Standing::Resolved)]);
        assert_eq!(
            page.entries[0].outcome.as_deref(),
            Some("accepted_unresolved")
        );

        // Another generation's record: accepting its unresolved history
        // establishes no catalogue state, so its public path stays protected
        // until the acceptance scan covers it. The record keeps its own
        // generation throughout.
        let historical = store.operation(&other).unwrap().unwrap().generation;
        fx.conn
            .execute(
                "UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'",
                ["fedcba9876543210fedcba9876543210"],
            )
            .unwrap();
        store.close().unwrap();
        let mut store = fx.store();
        let scope_q = fx.scope(q);
        assert!(keepable(&store, &other).is_err());
        // Only an explicit acceptance reconciles it, never while archived.
        assert!(reconciliation_request(&store, &scope_q, &other, Access::default()).is_err());
        let page = details(&store, q, Access::default(), &[], None, DEFAULT_BUDGET);
        let entry = &page.entries[0];
        assert!(entry.other_generation && entry.items[0].awaiting_scan);
        assert!(!actions(&page, &other).contains(&Action::Rescan));
        assert!(acceptable(&store, &other, archived).is_err());
        assert!(accept_current_situation(&mut store, &scope_q, &other, &[], archived).is_err());
        let accepted = acceptable(&store, &other, Access::default()).unwrap();
        assert_eq!(
            accepted,
            vec![Relinquished::Unreconciled {
                ordinal: 0,
                path: "out/q.png".into()
            }]
        );
        let request =
            accept_current_situation(&mut store, &scope_q, &other, &accepted, Access::default())
                .unwrap();
        assert_eq!(request.generation, historical);
        assert_ne!(request.generation, store.generation());
        assert_eq!(
            request
                .items
                .iter()
                .map(|item| item.ordinal)
                .collect::<Vec<_>>(),
            vec![0]
        );
        assert_eq!(phase(&store, &other).0, Phase::Attention);
        assert_eq!(pending_paths(&store, q), vec!["out/q.png"]);

        // A request restamped into the current generation is refused.
        let mut restamped = request.clone();
        restamped.generation = store.generation().to_owned();
        assert!(
            settle_reconciled(
                &mut store,
                &scope_q,
                &restamped,
                full(&restamped),
                ProjectCoverage::Complete
            )
            .is_err()
        );
        // A scan another hold kept from the path releases nothing.
        let held = settle_reconciled(
            &mut store,
            &scope_q,
            &request,
            vec![Coverage::Held],
            ProjectCoverage::Complete,
        )
        .unwrap();
        assert_eq!((held.released, held.outcome), (vec![], None));
        assert_eq!(pending_paths(&store, q), vec!["out/q.png"]);
        // Covered, it settles as accepted, its item still uncertain, and
        // nothing of the other project changed.
        let settled = settle_reconciled(
            &mut store,
            &scope_q,
            &request,
            full(&request),
            ProjectCoverage::Incomplete,
        )
        .unwrap();
        assert_eq!(
            (settled.released, settled.outcome.as_deref()),
            (vec![0], Some("accepted_unresolved"))
        );
        let record = store.operation(&other).unwrap().unwrap();
        assert_eq!(
            (record.phase, record.generation),
            (Phase::Settled, historical)
        );
        assert_eq!(store.items(&other).unwrap()[0].state, ItemState::Uncertain);
        assert!(pending_paths(&store, q).is_empty());
        assert_eq!(files(&fx, p), before);
    }

    #[test]
    fn an_older_generation_checkpoint_is_accepted_only_by_a_complete_scan() {
        let mut fx = Fixture::new();
        let p = fx.project("p");
        let group = fx.group(p, "workflow-prompt", Some("replace"), BEFORE);
        fx.file(p, "art/x.png", "whose?");
        fx.evidence(
            p,
            &group,
            "mystery",
            "publication-pending",
            "art/x.png",
            (Some("art/x.png"), None),
            None,
            Ident::None,
            "intent",
            "unchecked",
        );
        let mut store = fx.store();
        transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        let id = operation_id(&group);
        let historical = store.operation(&id).unwrap().unwrap().generation;
        fx.conn
            .execute(
                "UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'",
                ["fedcba9876543210fedcba9876543210"],
            )
            .unwrap();
        store.close().unwrap();
        let mut store = fx.store();
        let scope = fx.scope(p);

        // It restricts processing, and its acceptance scan is offered except
        // while archived.
        assert!(processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
        let page = details(&store, p, Access::default(), &[], None, DEFAULT_BUDGET);
        assert!(page.entries[0].other_generation);
        assert_eq!(
            actions(&page, &id),
            [Action::CheckAgain, Action::AcceptCurrentFiles]
        );
        let archived = Access { archived: true };
        let page = details(&store, p, archived, &[], None, DEFAULT_BUDGET);
        assert_eq!(actions(&page, &id), [Action::CheckAgain]);
        assert!(reconciliation_request(&store, &scope, &id, archived).is_err());

        let request = reconciliation_request(&store, &scope, &id, Access::default()).unwrap();
        assert!(request.acceptance && request.items.is_empty());
        assert_eq!(request.generation, historical);
        // Stale: restamped into the current generation, or no longer an
        // acceptance.
        let mut restamped = request.clone();
        restamped.generation = store.generation().to_owned();
        let mut ordinary = request.clone();
        ordinary.acceptance = false;
        for stale in [&restamped, &ordinary] {
            assert!(matches!(
                settle_reconciled(&mut store, &scope, stale, vec![], ProjectCoverage::Complete),
                Err(DurableError::Refused(_))
            ));
        }
        // An incomplete scan accepts nothing; the request stays current.
        assert_eq!(
            settle_reconciled(
                &mut store,
                &scope,
                &request,
                vec![],
                ProjectCoverage::Incomplete
            )
            .unwrap(),
            Settlement {
                released: vec![],
                outcome: None
            }
        );
        assert!(processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
        assert_eq!(
            settle_reconciled(&mut store, &scope, &request, vec![], ProjectCoverage::Complete)
                .unwrap()
                .outcome
                .as_deref(),
            Some("legacy_accepted")
        );
        assert!(!processing_restricted(&store, Some(p), ROOT_LABEL).unwrap());
        assert_eq!(
            store.operation(&id).unwrap().unwrap().generation,
            historical
        );
        assert_eq!(fx.read(p, "art/x.png").as_deref(), Some("whose?"));
    }

    #[test]
    fn explicit_disposal_discards_only_the_confirmed_verified_copy() {
        let mut fx = Fixture::new();
        let p = fx.project("p");
        let group = fx.group(p, "watermark", None, BEFORE);
        let names = [
            staged(50, "0.output"),
            staged(50, "1.output"),
            staged(50, "2.output"),
        ];
        let paths: Vec<String> = names
            .iter()
            .map(|name| format!("{WATERMARK}/{name}"))
            .collect();
        for path in &paths {
            fx.file(p, path, "abc");
        }
        // 0: a verified recovery-critical candidate; 1 and 2: copies whose
        // occupant is not the recorded file, dispensable and critical.
        let copies = [
            (
                "a.png",
                "watermark-public-created-unclaimed",
                "recovery-critical",
                Ident::Of(&paths[0]),
            ),
            (
                "b.png",
                "watermark-publication-pending",
                "intent",
                Ident::Foreign,
            ),
            (
                "c.png",
                "watermark-public-created-unclaimed",
                "recovery-critical",
                Ident::Foreign,
            ),
        ];
        for (index, (target, reason, lifecycle, ident)) in copies.into_iter().enumerate() {
            fx.evidence(
                p,
                &group,
                "stage-output",
                reason,
                &paths[index],
                (Some(target), Some(target)),
                Some(3),
                ident,
                lifecycle,
                "present",
            );
        }
        let mut store = fx.store();
        transfer(&mut store, ROOT_LABEL, FROZEN_AT).unwrap();
        let id = operation_id(&group);
        let scope = fx.scope(p);
        let target = |ordinal: usize, stage: &str| DisposalTarget {
            ordinal: ordinal as u32,
            path: ["a.png", "b.png", "c.png"][ordinal].to_owned(),
            stage: stage.to_owned(),
        };
        let dispose = |store: &mut Store, target: &DisposalTarget, access: Access| {
            super::dispose(store, &scope, &id, target, access, &mut || Flow::Continue)
        };
        // Preliminarily eligible, all three.
        assert_eq!(
            targets(&store, &id, Access::default()).unwrap().dispose,
            vec![0, 1, 2]
        );

        // Foreign occupants are preserved: a dispensable one becomes residue
        // that is never removed, a critical one stays unauthorized.
        assert!(
            dispose(&mut store, &target(1, &names[1]), Access::default())
                .unwrap()
                .is_empty()
        );
        let conditions = dispose(&mut store, &target(2, &names[2]), Access::default()).unwrap();
        assert_eq!(
            conditions,
            [Condition::Unauthorized {
                ordinal: 2,
                path: "c.png".into()
            }]
        );
        assert_eq!(fx.read(p, &paths[1]).as_deref(), Some("abc"));
        assert_eq!(fx.read(p, &paths[2]).as_deref(), Some("abc"));
        assert_eq!(
            targets(&store, &id, Access::default()).unwrap().dispose,
            vec![0, 2]
        );

        // Recovery itself never discards the recovery-critical candidate.
        pass(&mut store, &scope, Access::default());
        assert_eq!(fx.read(p, &paths[0]).as_deref(), Some("abc"));

        // A confirmation for another copy, or an archived project, refuses.
        assert!(dispose(&mut store, &target(0, &names[1]), Access::default()).is_err());
        assert!(dispose(&mut store, &target(0, &names[0]), Access { archived: true }).is_err());
        assert_eq!(fx.read(p, &paths[0]).as_deref(), Some("abc"));

        // The confirmed, verified copy is discarded exactly once.
        assert!(
            dispose(&mut store, &target(0, &names[0]), Access::default())
                .unwrap()
                .is_empty()
        );
        assert_eq!(fx.read(p, &paths[0]), None);
        let item = &store.items(&id).unwrap()[0];
        assert_eq!(
            (item.stage_name.as_ref(), item.pending, item.state),
            (None, false, ItemState::NotApplied)
        );
        assert!(dispose(&mut store, &target(0, &names[0]), Access::default()).is_err());
        assert_eq!(fx.read(p, &paths[1]).as_deref(), Some("abc"));
        assert_eq!(fx.read(p, &paths[2]).as_deref(), Some("abc"));
    }
}
