use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use rusqlite::Connection;

use super::*;
use crate::durable::{self, ItemSpec, OperationSpec, prepare_unsupervised as prepare, private_dir};
use crate::durable::Names;
use crate::filesystem::movement::{Capture, Hop, Restoration};
use crate::filesystem::publish::Unpublished;
use crate::filesystem::read::EntryKind;
use crate::filesystem::replacement::Authority;
use crate::filesystem::workspace::tests::Scratch;
use crate::filesystem::workspace::{Stage, Workspace, WorkspaceArea};
use crate::jobs::{Engine, JobState, Limits, Unsupervised, Work};
use crate::persistence::records::PendingPath;
use crate::persistence::tests::GENERATION;

const EFFECTS_SQL: &str = include_str!("../../schema/effects.sql");
const ROTATED: &str = "fedcba9876543210fedcba9876543210";
const BYTES: u64 = 1 << 20;
/// Set by the parent test for its child process: the fixture to reopen.
const CHILD_BASE: &str = "CREATORCRATE_RECOVERY_CHILD_BASE";
const CHILD_DB: &str = "CREATORCRATE_RECOVERY_CHILD_DB";
/// A directory on local storage for the test databases, when the scratch
/// directory (TMPDIR) is on network storage: SQLite stays on local storage.
const LOCAL_DIR: &str = "CREATORCRATE_TEST_LOCAL_DIR";
/// A local directory where the SMB qualification acknowledges the outage it
/// caused (`outage`) and its end (`return`).
const OUTAGE_CONTROL: &str = "CREATORCRATE_RECOVERY_OUTAGE_CONTROL";

struct Fixture {
    _scratch: Option<Scratch>,
    base: PathBuf,
    /// A separate local directory holding the database, removed on drop.
    local: Option<PathBuf>,
    db: PathBuf,
    root_path: PathBuf,
    native_path: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let base = scratch.path.clone();
        let local = std::env::var_os(LOCAL_DIR).map(|dir| {
            let name = base.file_name().unwrap();
            let local = PathBuf::from(dir).join(name);
            std::fs::create_dir(&local).unwrap();
            local
        });
        let db = local.as_deref().unwrap_or(&base).join("app.db");
        create_database(&db);
        let (root_path, native_path) = (scratch.subdir("root"), scratch.subdir("native"));
        Fixture {
            _scratch: Some(scratch),
            base,
            local,
            db,
            root_path,
            native_path,
        }
    }

    /// The fixture a parent test created, reopened by its child process.
    fn at(base: &Path, db: &Path) -> Fixture {
        Fixture {
            _scratch: None,
            base: base.to_owned(),
            local: None,
            db: db.to_owned(),
            root_path: base.join("root"),
            native_path: base.join("native"),
        }
    }

    fn store(&self) -> Store {
        Store::open_expecting(&self.db, GENERATION).unwrap()
    }

    fn area(path: &Path) -> WorkspaceArea {
        let dir = Dir::open_ambient_dir(path, ambient_authority()).unwrap();
        WorkspaceArea::new(dir, path.to_owned(), "native", BYTES)
    }

    fn root(&self) -> ContainedRoot {
        ContainedRoot::open_ambient(&self.root_path).unwrap()
    }

    /// The composition's grant of project 7's `projects` root.
    fn scope(&self) -> Scope {
        Scope::grant(
            Some(7),
            "projects".to_owned(),
            self.root(),
            Fixture::area(&self.native_path),
        )
    }

    /// A grant whose native area's storage no longer answers: its directory
    /// is gone while held, as an unreachable share appears.
    /// The directory is local, so its removal is immediate on every storage
    /// the scratch directory may be on; the SMB outage itself is exercised
    /// by `a_share_outage_is_reconciled_only_once_the_share_answers`.
    fn unreachable_scope(&self) -> Scope {
        let gone = self.local.as_deref().unwrap_or(&self.base).join("gone");
        std::fs::create_dir(&gone).unwrap();
        let area = Fixture::area(&gone);
        std::fs::remove_dir(&gone).unwrap();
        Scope::grant(Some(7), "projects".to_owned(), self.root(), area)
    }

    fn file(&self, path: &str, content: &str) {
        let path = self.root_path.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root_path.join(path)).ok()
    }

    fn operation_dir(&self, n: u8) -> PathBuf {
        self.native_path.join(private_dir(&id(n)))
    }

    /// The files beneath operation `n`'s directory holding `content`.
    fn kept(&self, n: u8, content: &str) -> usize {
        fn walk(dir: &Path, content: &str) -> usize {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return 0;
            };
            entries
                .map(|entry| entry.unwrap().path())
                .map(|path| match path.is_dir() {
                    true => walk(&path, content),
                    false => {
                        usize::from(std::fs::read_to_string(&path).ok().as_deref() == Some(content))
                    }
                })
                .sum()
        }
        walk(&self.operation_dir(n), content)
    }

    /// Writes the round's receipt as the Node.js registration transaction
    /// does, and leaves its reply undelivered.
    fn commit(&self, request: &RegistrationRequest) {
        Connection::open(&self.db)
            .unwrap()
            .execute(
                "INSERT INTO native_registration_receipts
                    (operation_id, registration_round, permit_token, reply, committed_at)
                 VALUES (?1, ?2, ?3, '{}', 1)",
                rusqlite::params![
                    request.operation_id.as_str(),
                    request.round,
                    request.permit_token
                ],
            )
            .unwrap();
    }

    /// Rotates the database generation, as a managed Restore does.
    fn rotate_generation(&self) {
        Connection::open(&self.db)
            .unwrap()
            .execute(
                "UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'",
                [ROTATED],
            )
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(local) = &self.local {
            let _ = std::fs::remove_dir_all(local);
        }
    }
}

/// A disposable database shaped like the application's, holding the
/// candidate schema (as `persistence::tests::database` creates one).
fn create_database(path: &Path) {
    let conn = Connection::open(path).unwrap();
    let _: String = conn
        .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
        .unwrap();
    conn.execute_batch("CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
        .unwrap();
    conn.execute(
        "INSERT INTO app_meta (key, value) VALUES ('creation_operation_generation', ?1)",
        [GENERATION],
    )
    .unwrap();
    conn.execute_batch(crate::persistence::tests::LEGACY_TABLES).unwrap();
    conn.execute_batch(EFFECTS_SQL).unwrap();
}

fn id(n: u8) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

fn spec(n: u8) -> OperationSpec {
    OperationSpec {
        id: id(n),
        label: "Watermark".to_owned(),
        registration_context: None,
    }
}

fn intent(effect: Effect, path: &str, source: Option<&str>) -> ItemSpec {
    ItemSpec {
        effect,
        path: path.to_owned(),
        source_path: source.map(str::to_owned),
        registration_context: None,
    }
}

fn staged(workspace: &Workspace<'_>, name: &str, content: &str) -> Stage {
    let mut writer = workspace.create_stage(name, 1024).unwrap();
    writer.write(content.as_bytes()).unwrap();
    writer.finish().unwrap()
}

fn go() -> Flow {
    Flow::Continue
}

/// `Continue` for the first `n` decisions, `Stop` afterwards.
fn continue_for(n: u32) -> impl FnMut() -> Flow {
    let mut calls = 0;
    move || {
        calls += 1;
        if calls <= n {
            Flow::Continue
        } else {
            Flow::Stop
        }
    }
}

fn no_disposal(_: &OperationRecord, _: &ItemRecord) -> Option<DisposalMode> {
    None
}

fn pass(store: &mut Store, scope: &Scope, dispositions: Dispositions<'_>) -> Vec<Report> {
    recover(store, scope, BYTES, dispositions, &mut go, &Unsupervised).unwrap()
}

fn of(reports: &[Report], n: u8) -> &Report {
    reports
        .iter()
        .find(|report| report.operation_id == id(n))
        .expect("a report of the operation")
}

fn phase(store: &Store, n: u8) -> (Phase, Option<String>) {
    let record = store.operation(&id(n)).unwrap().unwrap();
    (record.phase, record.outcome)
}

fn states(store: &Store, n: u8) -> Vec<(ItemState, bool)> {
    store
        .items(&id(n))
        .unwrap()
        .iter()
        .map(|item| (item.state, item.pending))
        .collect()
}

fn pending(store: &Store) -> Vec<(u8, String, Option<String>)> {
    store
        .pending(Some(7), "projects")
        .unwrap()
        .into_iter()
        .map(
            |PendingPath {
                 operation_id,
                 path,
                 source_path,
                 ..
             }| {
                let n = u8::from_str_radix(&operation_id.as_str()[30..], 16).unwrap();
                (n, path, source_path)
            },
        )
        .collect()
}

fn path(n: u8, path: &str) -> (u8, String, Option<String>) {
    (n, path.to_owned(), None)
}

/// Executes operation `n`: the capture and replacement of `path` by a
/// candidate holding `content`, with `decide` consulted before each of the
/// two mutations, then finishes it.
fn replace(
    store: &mut Store,
    scope: &Scope,
    n: u8,
    path: &str,
    content: &str,
    decide: impl FnMut() -> Flow,
) -> durable::Finished {
    let (prepared, dir) = prepare(store, scope, spec(n), BYTES).unwrap();
    let mut executing = prepared
        .begin(vec![
            intent(Effect::Capture, path, None),
            intent(Effect::Replace, path, None),
        ])
        .unwrap();
    let candidate = dir.area().create().unwrap();
    let stage = staged(&candidate, "candidate", content);
    let executed = executing
        .replace(
            &dir,
            candidate,
            stage,
            Authority::IncumbentRequired(&|_| Ok(())),
            decide,
        )
        .unwrap();
    let durable::Executed { outcome, recorded } = executed;
    recorded.unwrap();
    drop(outcome);
    executing.finish().unwrap()
}

#[test]
fn interrupted_preparations_clear_only_their_own_bound_staging() {
    use std::os::unix::fs::PermissionsExt;

    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();

    // 1: interrupted with nothing created; 2: with only its bound empty
    // directory; 3: with private staging written in it and in a workspace of
    // its area; 4: refused by a foreign directory already holding the name;
    // 5: its directory's marker names another operation; 6: staging that
    // cannot be removed yet; 7: a preparing record that, contradictorily,
    // records items.
    for n in [1, 2, 3, 5, 6, 7] {
        let (prepared, dir) = prepare(&mut store, &scope, spec(n), BYTES).unwrap();
        if n == 3 {
            drop(staged(dir.workspace(), "private.png", "staged"));
            let workspace = dir.area().create().unwrap();
            drop(staged(&workspace, "nested.png", "staged"));
            std::mem::forget(workspace);
        }
        drop((prepared, dir));
    }
    std::fs::remove_dir_all(fx.operation_dir(1)).unwrap();
    std::fs::create_dir(fx.operation_dir(4)).unwrap();
    std::fs::write(fx.operation_dir(4).join("foreign"), "kept").unwrap();
    assert!(prepare(&mut store, &scope, spec(4), BYTES).is_err());
    let marker = |n| fx.operation_dir(n).join(durable::OPERATION_MARKER);
    std::fs::write(marker(5), std::fs::read(marker(7)).unwrap()).unwrap();
    std::fs::write(fx.operation_dir(5).join("data"), "kept").unwrap();
    let locked = fx.operation_dir(6).join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("stage"), "staged").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    store
        .write(|w| {
            w.insert_item(
                &id(7),
                &crate::persistence::records::NewItem {
                    ordinal: 0,
                    effect: Effect::Publish,
                    path: "out.png".to_owned(),
                    source_path: None,
                    registration_context: None,
                },
            )?;
            // As a record written before admission existed shows it.
            w.admit_item(&id(7), 0)
        })
        .unwrap();
    std::fs::write(fx.operation_dir(7).join("data"), "kept").unwrap();

    // Storage that does not answer establishes nothing: all stay preparing.
    let reports = pass(&mut store, &fx.unreachable_scope(), &no_disposal);
    for n in 1..=6 {
        let report = of(&reports, n);
        assert_eq!(report.phase, Phase::Preparing);
        assert!(
            matches!(report.conditions[..], [Condition::Unavailable(_)]),
            "{report:?}"
        );
    }

    // A stop between removals leaves the bound directory bound, so the next
    // pass resumes it.
    let owners = Unsupervised;
    let owned = owners.own(GENERATION, id(3).as_str()).unwrap();
    recover_operation(&mut store, &scope, BYTES, &no_disposal, &mut continue_for(0), &owned)
        .unwrap();
    assert_eq!(phase(&store, 3), (Phase::Preparing, None));
    assert!(marker(3).exists());

    for _ in 0..2 {
        let reports = pass(&mut store, &scope, &no_disposal);
        for n in [1, 2, 3] {
            assert_eq!(
                phase(&store, n),
                (Phase::Settled, Some(ABANDONED.to_owned()))
            );
            assert!(!fx.operation_dir(n).exists());
        }
        for n in [4, 5] {
            let report = of(&reports, n);
            assert_eq!(report.phase, Phase::Preparing);
            assert_eq!(report.conditions, [Condition::UnadoptedDirectory]);
        }
        let report = of(&reports, 6);
        assert_eq!(report.phase, Phase::Preparing);
        assert!(
            matches!(report.conditions[..], [Condition::Residue(_)]),
            "{report:?}"
        );
        let report = of(&reports, 7);
        assert_eq!(report.phase, Phase::Preparing);
        assert!(
            matches!(report.conditions[..], [Condition::Refused(_)]),
            "{report:?}"
        );
    }
    assert_eq!(fx.kept(4, "kept"), 1);
    assert_eq!(fx.kept(5, "kept"), 1);
    assert!(marker(6).exists());
    assert_eq!(fx.kept(7, "kept"), 1);
    // Only the contradictory record's item restricts a path, and it stays
    // protected.
    assert_eq!(pending(&store), [path(7, "out.png")]);

    // Once the obstacle is gone, the bound staging is cleared.
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(phase(&store, 6), (Phase::Settled, Some(ABANDONED.to_owned())));
    assert!(!fx.operation_dir(6).exists());

    // Keeping settles an unbound record and leaves the data where it is; the
    // directory is still never the operation's.
    keep(&mut store, &id(5)).unwrap();
    assert_eq!(phase(&store, 5), (Phase::Settled, Some(KEPT.to_owned())));
    assert_eq!(fx.kept(5, "kept"), 1);
    let record = store.operation(&id(5)).unwrap().unwrap();
    assert!(reopen_operation(&scope, GENERATION, &record, BYTES).is_err());
}

#[test]
fn an_interrupted_execution_keeps_completed_effects_and_protects_only_possibly_issued_calls() {
    let fx = Fixture::new();
    fx.file("m/x.txt", "x");
    fx.file("n/a.txt", "a");
    std::fs::create_dir(fx.root_path.join("out")).unwrap();
    let scope = fx.scope();
    let mut store = fx.store();

    // 1: the first publication is recorded; the process ends while the
    // second may be in flight, before the movements.
    let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut executing = prepared
        .begin(vec![
            intent(Effect::Publish, "out/1.txt", None),
            intent(Effect::Publish, "out/2.txt", None),
            intent(Effect::Move, "m/y.txt", Some("m/x.txt")),
            intent(Effect::Move, "m/z.txt", Some("m/y.txt")),
        ])
        .unwrap();
    let one = staged(dir.workspace(), "one", "1");
    executing
        .publish(&dir, dir.workspace(), one)
        .unwrap()
        .recorded
        .unwrap();
    let two = staged(dir.workspace(), "two", "2");
    executing.admit_next(1);
    drop((executing, two, dir));

    // 2: an ordered movement whose second hop was stopped: its completed
    // prefix stands and is never reversed.
    let (prepared, dir) = prepare(&mut store, &scope, spec(2), BYTES).unwrap();
    let hops = [("n/a.txt", "n/b.txt"), ("n/b.txt", "n/c.txt")].map(|(source, destination)| Hop {
        kind: EntryKind::File,
        source: source.to_owned(),
        destination: destination.to_owned(),
    });
    let mut executing = prepared
        .begin(
            hops.iter()
                .map(|hop| intent(Effect::Move, &hop.destination, Some(&hop.source)))
                .collect(),
        )
        .unwrap();
    executing
        .move_ordered(&hops, continue_for(1))
        .unwrap()
        .recorded
        .unwrap();
    let movement = executing.finish().unwrap().registration.unwrap();
    drop(dir);

    // 3: an ordered movement interrupted in flight, before any outcome.
    let (prepared, dir) = prepare(&mut store, &scope, spec(3), BYTES).unwrap();
    let mut executing = prepared
        .begin(vec![
            intent(Effect::Move, "q/1.txt", Some("q/0.txt")),
            intent(Effect::Move, "q/2.txt", Some("q/1.txt")),
        ])
        .unwrap();
    executing.admit_next(2);
    drop((executing, dir));

    let reports = pass(&mut store, &scope, &no_disposal);
    let Condition::RegistrationDue(publication) = &of(&reports, 1).conditions[0] else {
        panic!("the recorded publication is registered: {reports:?}");
    };
    assert_eq!(publication.round, 1);
    assert_eq!(
        states(&store, 1),
        [
            (ItemState::Applied, true),
            (ItemState::Uncertain, true),
            (ItemState::NotApplied, false),
            (ItemState::NotApplied, false),
        ]
    );
    assert_eq!(
        of(&reports, 2).conditions,
        [Condition::RegistrationDue(movement.clone())]
    );
    assert_eq!(
        states(&store, 3),
        [(ItemState::Uncertain, true), (ItemState::Uncertain, true)]
    );

    // Node commits both rounds, and both replies are lost.
    fx.commit(publication);
    fx.commit(&movement);
    for _ in 0..2 {
        let reports = pass(&mut store, &scope, &no_disposal);
        assert_eq!(phase(&store, 1).0, Phase::Attention);
        assert_eq!(
            of(&reports, 1).conditions,
            [Condition::Uncertain {
                ordinal: 1,
                path: "out/2.txt".to_owned()
            }]
        );
        assert_eq!(
            phase(&store, 2),
            (Phase::Settled, Some(RESOLVED.to_owned()))
        );
        assert_eq!(phase(&store, 3).0, Phase::Attention);
    }
    // Only the possibly issued calls stay protected, sources included; the
    // registered publication and the settled movement no longer are.
    assert_eq!(
        pending(&store),
        [
            path(1, "out/2.txt"),
            (3, "q/1.txt".to_owned(), Some("q/0.txt".to_owned())),
            (3, "q/2.txt".to_owned(), Some("q/1.txt".to_owned())),
        ]
    );
    assert_eq!(fx.read("out/1.txt").as_deref(), Some("1"));
    assert_eq!(
        (fx.read("n/a.txt"), fx.read("n/b.txt").as_deref()),
        (None, Some("a"))
    );
    assert!(!fx.operation_dir(2).exists());
    // The unrecorded stage of the possibly issued publication is kept.
    assert_eq!(fx.kept(1, "2"), 1);
}

/// The child process of the next test: it aborts after the capture of a
/// replacement, before the publication and before either outcome is
/// recorded.
#[test]
#[ignore = "run as a child process by a_process_exit_between_a_capture_and_its_record_keeps_the_original_unadopted"]
fn interrupted_replacement_child() {
    let (Some(base), Some(db)) = (std::env::var_os(CHILD_BASE), std::env::var_os(CHILD_DB)) else {
        return;
    };
    let fx = Fixture::at(Path::new(&base), Path::new(&db));
    let scope = fx.scope();
    let mut store = fx.store();
    let mut calls = 0;
    replace(
        &mut store,
        &scope,
        1,
        "art/p.png",
        "replacement",
        move || {
            calls += 1;
            if calls == 2 {
                std::process::abort();
            }
            Flow::Continue
        },
    );
    unreachable!("the child process ends at the publication decision");
}

#[test]
fn a_process_exit_between_a_capture_and_its_record_keeps_the_original_unadopted() {
    let fx = Fixture::new();
    fx.file("art/p.png", "original");
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recovery::tests::interrupted_replacement_child",
            "--ignored",
            "--test-threads=1",
            "-q",
        ])
        .env(CHILD_BASE, &fx.base)
        .env(CHILD_DB, &fx.db)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success(), "the child process must end abnormally");
    // The capture happened and nothing recorded it.
    assert!(fx.read("art/p.png").is_none());
    assert_eq!(fx.kept(1, "original"), 1);

    let scope = fx.scope();
    let mut store = fx.store();
    assert_eq!(phase(&store, 1).0, Phase::Executing);
    for _ in 0..2 {
        let reports = pass(&mut store, &scope, &no_disposal);
        assert_eq!(
            of(&reports, 1).conditions,
            [
                Condition::Uncertain {
                    ordinal: 0,
                    path: "art/p.png".to_owned()
                },
                Condition::Uncertain {
                    ordinal: 1,
                    path: "art/p.png".to_owned()
                },
            ]
        );
        assert_eq!(phase(&store, 1).0, Phase::Attention);
        assert_eq!(states(&store, 1), [(ItemState::Uncertain, true); 2]);
        // The unrecorded slot is never adopted: nothing names it.
        assert!(
            store
                .items(&id(1))
                .unwrap()
                .iter()
                .all(|item| item.retained_slot.is_none())
        );
        assert_eq!(
            pending(&store),
            [path(1, "art/p.png"), path(1, "art/p.png")]
        );
    }
    assert!(fx.read("art/p.png").is_none());
    assert_eq!(fx.kept(1, "original"), 1);
    assert_eq!(fx.kept(1, "replacement"), 1);
}

#[test]
fn an_unpublished_replacement_restores_its_original_unless_its_path_is_taken() {
    let fx = Fixture::new();
    fx.file("art/p.png", "original p");
    fx.file("art/q.png", "original q");
    let scope = fx.scope();
    let mut store = fx.store();
    // Both publications are stopped after their captures: never registered.
    for (n, name) in [(1, "art/p.png"), (2, "art/q.png")] {
        let finished = replace(&mut store, &scope, n, name, "replacement", continue_for(1));
        assert_eq!(
            (finished.phase, finished.registration),
            (Phase::Attention, None)
        );
        assert!(fx.read(name).is_none());
    }
    // Something else takes q's path before recovery.
    fx.file("art/q.png", "newcomer");

    for _ in 0..2 {
        let reports = pass(&mut store, &scope, &no_disposal);
        assert_eq!(
            phase(&store, 1),
            (Phase::Settled, Some(RESOLVED.to_owned()))
        );
        let conditions = &of(&reports, 2).conditions;
        assert!(
            matches!(
                &conditions[..],
                [
                    Condition::RestorationRefused { ordinal: 0, .. },
                    Condition::Retained { ordinal: 0, .. },
                    Condition::KeptStage { ordinal: 1, .. },
                ]
            ),
            "{conditions:?}"
        );
        assert_eq!(phase(&store, 2).0, Phase::Attention);
    }
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
    assert!(!fx.operation_dir(1).exists());
    // Nothing replaced the newcomer; the original and candidate are kept.
    assert_eq!(fx.read("art/q.png").as_deref(), Some("newcomer"));
    assert_eq!(
        (fx.kept(2, "original q"), fx.kept(2, "replacement")),
        (1, 1)
    );
    assert_eq!(
        pending(&store),
        [path(2, "art/q.png"), path(2, "art/q.png")]
    );

    // Once the path is free again, the next pass restores and settles.
    std::fs::remove_file(fx.root_path.join("art/q.png")).unwrap();
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(fx.read("art/q.png").as_deref(), Some("original q"));
    assert_eq!(
        phase(&store, 2),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert!(!fx.operation_dir(2).exists());
    assert!(pending(&store).is_empty());
}

/// Operation 1's replacement of `art/p.png`, stopped after its capture, so
/// its original awaits restoration; the location of its candidate stage.
fn unpublished(fx: &Fixture, store: &mut Store, scope: &Scope) -> PathBuf {
    fx.file("art/p.png", "original p");
    replace(store, scope, 1, "art/p.png", "replacement", continue_for(1));
    let stage = store.items(&id(1)).unwrap()[1].stage_name.clone().unwrap();
    fx.operation_dir(1).join(stage)
}

/// The recorded candidate of operation 1: its location, whether its removal
/// is still due (a recorded length), and its protection.
fn candidate(store: &Store) -> (Option<String>, bool, bool) {
    let item = &store.items(&id(1)).unwrap()[1];
    (
        item.stage_name.clone(),
        item.stage_length.is_some(),
        item.pending,
    )
}

#[test]
fn a_restored_originals_candidate_never_restricts_its_path_and_is_removed_at_most_once() {
    // Interrupted between issuing the candidate's removal and recording its
    // result: the withdrawal recorded first keeps it from being issued again.
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let stage = unpublished(&fx, &mut store, &scope);
    let recorded = candidate(&store).0;
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        recover(&mut store, &scope, BYTES, &no_disposal, &mut || {
            assert!(fx.read("art/p.png").is_none(), "interrupted at the candidate's removal");
            Flow::Continue
        }, &Unsupervised)
    }));
    assert!(interrupted.is_err());
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
    assert_eq!(candidate(&store), (recorded.clone(), false, false));
    assert!(pending(&store).is_empty());
    let reports = pass(&mut store, &scope, &no_disposal);
    assert!(
        of(&reports, 1)
            .conditions
            .iter()
            .all(|c| matches!(c, Condition::Residue(_))),
        "{reports:?}"
    );
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED_WITH_RESIDUE.to_owned()))
    );
    assert_eq!(std::fs::read_to_string(&stage).unwrap(), "replacement");
    assert_eq!(candidate(&store), (recorded, false, false));

    // An unknown outcome, here a stage gone between its lookup and its
    // unlink, is recorded as issued; the location stays recorded.
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let stage = unpublished(&fx, &mut store, &scope);
    let recorded = candidate(&store).0;
    recover(&mut store, &scope, BYTES, &no_disposal, &mut || {
        if fx.read("art/p.png").is_some() && stage.exists() {
            std::fs::remove_file(&stage).unwrap();
        }
        Flow::Continue
    }, &Unsupervised)
    .unwrap();
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
    assert_eq!(candidate(&store), (recorded, false, false));
    let detail = store.items(&id(1)).unwrap()[1].detail.clone().unwrap();
    assert!(detail.contains("unknown outcome"), "{detail}");
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED_WITH_RESIDUE.to_owned()))
    );
    assert!(pending(&store).is_empty());

    // A definite refusal, here a directory in the stage's place, removes
    // nothing and leaves the removal due, without protecting the path.
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let stage = unpublished(&fx, &mut store, &scope);
    let recorded = candidate(&store).0;
    recover(&mut store, &scope, BYTES, &no_disposal, &mut || {
        if fx.read("art/p.png").is_some() && stage.is_file() {
            std::fs::remove_file(&stage).unwrap();
            std::fs::create_dir(&stage).unwrap();
        }
        Flow::Continue
    }, &Unsupervised)
    .unwrap();
    for _ in 0..2 {
        assert_eq!(candidate(&store), (recorded.clone(), true, false));
        assert!(pending(&store).is_empty());
        assert_eq!(phase(&store, 1).0, Phase::Attention);
        let reports = pass(&mut store, &scope, &no_disposal);
        assert!(
            of(&reports, 1).conditions.contains(&Condition::CandidateDue {
                ordinal: 1,
                stage: recorded.clone().unwrap()
            }),
            "{reports:?}"
        );
    }
    // Once nothing refuses it, the due removal completes and the operation
    // settles cleanly.
    std::fs::remove_dir(&stage).unwrap();
    std::fs::write(&stage, "replacement").unwrap();
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert_eq!(candidate(&store), (None, false, false));
    assert!(!fx.operation_dir(1).exists());
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));

    // A due candidate whose whole operation directory is confirmed absent has
    // nothing left to remove: it settles, while storage that does not answer
    // settles nothing, and an original still awaiting restoration in another
    // absent directory stays recorded and protected.
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let stage = unpublished(&fx, &mut store, &scope);
    let recorded = candidate(&store).0;
    recover(&mut store, &scope, BYTES, &no_disposal, &mut || {
        if fx.read("art/p.png").is_some() && stage.is_file() {
            std::fs::remove_file(&stage).unwrap();
            std::fs::create_dir(&stage).unwrap();
        }
        Flow::Continue
    }, &Unsupervised)
    .unwrap();
    assert_eq!(candidate(&store), (recorded.clone(), true, false));
    fx.file("art/q.png", "original q");
    replace(&mut store, &scope, 2, "art/q.png", "replacement", continue_for(1));
    let before = (store.items(&id(1)).unwrap(), store.items(&id(2)).unwrap());
    pass(&mut store, &fx.unreachable_scope(), &no_disposal);
    assert_eq!(
        (store.items(&id(1)).unwrap(), store.items(&id(2)).unwrap()),
        before
    );
    assert_eq!(phase(&store, 1).0, Phase::Attention);
    for n in [1, 2] {
        std::fs::remove_dir_all(fx.operation_dir(n)).unwrap();
    }
    let reports = pass(&mut store, &scope, &no_disposal);
    assert!(of(&reports, 1).conditions.is_empty(), "{reports:?}");
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert_eq!(candidate(&store), (None, false, false));
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
    assert!(
        of(&reports, 2)
            .conditions
            .contains(&Condition::PrivateDataMissing)
    );
    assert_eq!(phase(&store, 2).0, Phase::Attention);
    let items = store.items(&id(2)).unwrap();
    assert!(items[0].retained_kind.is_some() && items[1].stage_name.is_some());
    assert_eq!(
        pending(&store),
        [path(2, "art/q.png"), path(2, "art/q.png")]
    );
}

#[test]
fn a_retained_original_missing_from_its_slot_is_uncertain_not_refused() {
    let fx = Fixture::new();
    fx.file("art/p.png", "original p");
    fx.file("art/q.png", "original q");
    let scope = fx.scope();
    let mut store = fx.store();
    for (n, name) in [(1, "art/p.png"), (2, "art/q.png")] {
        replace(&mut store, &scope, n, name, "replacement", continue_for(1));
    }
    let slot_of = |n: u8| {
        let item = &store.items(&id(n)).unwrap()[0];
        fx.operation_dir(n).join(item.retained_slot.clone().unwrap())
    };
    let (p_slot, q_slot) = (slot_of(1), slot_of(2));
    // 1: restored to its path by an earlier pass that ended before recording
    // it; 2: gone from its slot, with its path still free.
    std::fs::rename(p_slot.join("p.png"), fx.root_path.join("art/p.png")).unwrap();
    std::fs::remove_file(q_slot.join("q.png")).unwrap();

    for _ in 0..2 {
        let reports = pass(&mut store, &scope, &no_disposal);
        for (n, name) in [(1, "art/p.png"), (2, "art/q.png")] {
            let conditions = &of(&reports, n).conditions;
            assert!(
                matches!(
                    &conditions[..],
                    [
                        Condition::Uncertain { ordinal: 0, .. },
                        Condition::KeptStage { ordinal: 1, .. },
                    ]
                ),
                "{conditions:?}"
            );
            assert_eq!(phase(&store, n).0, Phase::Attention);
            let item = &store.items(&id(n)).unwrap()[0];
            assert_eq!((item.state, item.pending), (ItemState::Uncertain, true));
            assert!(item.retained_slot.is_some() && item.retained_kind.is_some());
            assert!(item.detail.as_deref().unwrap().contains("not in its recorded slot"));
            assert!(pending(&store).contains(&path(n, name)));
        }
        assert!(p_slot.is_dir() && q_slot.is_dir());
        assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
        assert!(fx.read("art/q.png").is_none());
    }
}

#[test]
fn a_committed_replacement_settles_from_its_receipt_and_disposes_only_authorized_originals() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let mut rounds = Vec::new();
    for (n, name) in [(1, "art/a.png"), (2, "art/b.png"), (3, "art/c.png")] {
        fx.file(name, &format!("old {n}"));
        let finished = replace(&mut store, &scope, n, name, &format!("new {n}"), go);
        rounds.push(
            finished
                .registration
                .expect("a completed replacement is registered"),
        );
    }
    // Node commits every round, and every reply is lost.
    for round in &rounds {
        fx.commit(round);
    }
    // 3's disposal was issued by an earlier pass, which ended before the
    // removal: its kind was already withdrawn, exactly as `dispose` records.
    let items = store.items(&id(3)).unwrap();
    let mut withdrawn = facts(&items[0]).released();
    withdrawn.retained_kind = None;
    store
        .write(|w| w.record_item(&id(3), 0, &withdrawn))
        .unwrap();

    // The composition authorizes disposal for 1 and 3, not for 2.
    let authorized = |record: &OperationRecord, _: &ItemRecord| {
        (record.id != id(2)).then_some(DisposalMode::File)
    };
    let reports = pass(&mut store, &scope, &authorized);
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert_eq!(fx.read("art/a.png").as_deref(), Some("new 1"));
    assert!(!fx.operation_dir(1).exists());
    // Without authority the original is kept; the registered replacement's
    // path is not restricted for it.
    assert_eq!(phase(&store, 2).0, Phase::Attention);
    assert_eq!(
        of(&reports, 2).conditions,
        [Condition::Retained {
            ordinal: 0,
            path: "art/b.png".to_owned()
        }]
    );
    assert_eq!(fx.kept(2, "old 2"), 1);
    // An interrupted disposal is never retried: the slot is kept as residue
    // and the completed operation still settles.
    assert_eq!(
        phase(&store, 3),
        (Phase::Settled, Some(RESOLVED_WITH_RESIDUE.to_owned()))
    );
    assert_eq!(fx.kept(3, "old 3"), 1);
    assert!(pending(&store).is_empty());

    // An explicit disposal of the wrong kind removes nothing.
    let conditions = dispose(
        &mut store,
        &scope,
        &id(2),
        0,
        DisposalMode::EmptyDirectory,
        &no_disposal,
        BYTES,
        &mut go,
    )
    .unwrap();
    assert!(
        matches!(conditions[..], [Condition::Refused(_)]),
        "{conditions:?}"
    );
    assert_eq!(fx.kept(2, "old 2"), 1);
    assert!(store.items(&id(2)).unwrap()[0].retained_kind.is_some());
    // An original whose replacement was not committed is never disposable.
    assert!(
        dispose(
            &mut store,
            &scope,
            &id(2),
            1,
            DisposalMode::File,
            &no_disposal,
            BYTES,
            &mut go
        )
        .is_err()
    );
    dispose(
        &mut store,
        &scope,
        &id(2),
        0,
        DisposalMode::File,
        &no_disposal,
        BYTES,
        &mut go,
    )
    .unwrap();
    assert_eq!(fx.kept(2, "old 2"), 0);
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(
        phase(&store, 2),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert!(pass(&mut store, &scope, &no_disposal).is_empty());
}

/// E2D-B2-WP3 §10, §17 G: the explicit disposal, Keep, the pass and the
/// Recovery Details eligibility read the complete registration standing,
/// never a receipt's presence alone. With a refusal recorded beside the
/// receipt of a committed replacement's round, Recovery Details offers no
/// disposal, the pass reports the contradiction and changes no item, and
/// the explicit disposal and Keep are refused: the retained original stays
/// in its slot, protected. With the refusal removed, the same disposal is
/// offered and carried out.
#[test]
fn contradicted_registration_evidence_withholds_every_recovery_decision() {
    use projection::{Action, DEFAULT_BUDGET};
    let details = |store: &Store| {
        projection::project(
            store,
            Some(7),
            "projects",
            legacy::Access::default(),
            &[],
            &Default::default(),
            None,
            DEFAULT_BUDGET,
        )
        .unwrap()
    };
    let authorized = |_: &OperationRecord, _: &ItemRecord| Some(DisposalMode::File);
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    fx.file("art/a.png", "old 1");
    let finished = replace(&mut store, &scope, 1, "art/a.png", "new 1", go);
    let request = finished.registration.unwrap();
    fx.commit(&request);
    assert_eq!(details(&store).entries[0].actions, [Action::CheckAgain, Action::Dispose]);
    let refusals = |sql: &str| {
        Connection::open(&fx.db)
            .unwrap()
            .execute(
                sql,
                rusqlite::params![request.operation_id.as_str(), request.round, request.permit_token],
            )
            .unwrap();
    };
    refusals(
        "INSERT INTO native_registration_refusals
             (operation_id, registration_round, permit_token, reason, refused_at) VALUES (?1, ?2, ?3, 'inserted', 0)",
    );

    let page = details(&store);
    assert_eq!(page.entries[0].actions, [Action::CheckAgain], "no disposal is offered");
    assert!(page.entries[0].items.iter().all(|item| !item.disposable && !item.restorable));
    let items = store.items(&id(1)).unwrap();
    let reports = pass(&mut store, &scope, &authorized);
    assert!(
        of(&reports, 1)
            .conditions
            .iter()
            .any(|c| matches!(c, Condition::Refused(why) if why.starts_with("contradicted"))),
        "{reports:?}"
    );
    assert_eq!(store.items(&id(1)).unwrap(), items, "no item changed");
    assert_ne!(phase(&store, 1).0, Phase::Settled);
    let disposal = dispose(&mut store, &scope, &id(1), 0, DisposalMode::File, &authorized, BYTES, &mut go);
    assert!(
        matches!(&disposal, Err(DurableError::Refused(why)) if why.contains("contradicted")),
        "{disposal:?}"
    );
    assert!(keep(&mut store, &id(1)).is_err());
    assert_eq!(fx.kept(1, "old 1"), 1, "the retained original is kept");
    assert!(store.items(&id(1)).unwrap()[0].retained_kind.is_some());

    refusals(
        "DELETE FROM native_registration_refusals
         WHERE operation_id = ?1 AND registration_round = ?2 AND permit_token = ?3",
    );
    assert!(details(&store).entries[0].actions.contains(&Action::Dispose));
    dispose(&mut store, &scope, &id(1), 0, DisposalMode::File, &authorized, BYTES, &mut go).unwrap();
    assert_eq!(fx.kept(1, "old 1"), 0);
    pass(&mut store, &scope, &authorized);
    assert_eq!(phase(&store, 1), (Phase::Settled, Some(RESOLVED.to_owned())));
}

#[test]
fn a_refused_round_keeps_its_effects_protected_until_it_is_retried_unchanged() {
    let fx = Fixture::new();
    std::fs::create_dir(fx.root_path.join("out")).unwrap();
    let scope = fx.scope();
    let mut store = fx.store();
    let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut executing = prepared
        .begin(vec![intent(Effect::Publish, "out/1.txt", None)])
        .unwrap();
    let stage = staged(dir.workspace(), "one", "1");
    executing
        .publish(&dir, dir.workspace(), stage)
        .unwrap()
        .recorded
        .unwrap();
    let request = executing.finish().unwrap().registration.unwrap();
    drop(dir);
    // The domain transaction definitively refuses the round.
    store
        .write(|w| w.settle_registration(&id(1), 1, Phase::Cleanup, true))
        .unwrap();

    for _ in 0..2 {
        let reports = pass(&mut store, &scope, &no_disposal);
        assert_eq!(
            of(&reports, 1).conditions,
            [Condition::RegistrationRefused { round: 1 }]
        );
        assert_eq!(pending(&store), [path(1, "out/1.txt")]);
    }
    // Keeping would bypass the registration.
    assert!(keep(&mut store, &id(1)).is_err());
    assert_eq!(retry_registration(&mut store, &id(1)).unwrap(), request);
    assert!(retry_registration(&mut store, &id(1)).is_err());
    let reports = pass(&mut store, &scope, &no_disposal);
    assert_eq!(
        of(&reports, 1).conditions,
        [Condition::RegistrationDue(request.clone())]
    );

    fx.commit(&request);
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert!(pending(&store).is_empty());
    assert_eq!(fx.read("out/1.txt").as_deref(), Some("1"));
}

#[test]
fn storage_that_does_not_answer_is_never_read_as_absent() {
    let fx = Fixture::new();
    fx.file("art/p.png", "original p");
    fx.file("art/q.png", "original q");
    let scope = fx.scope();
    let mut store = fx.store();
    for (n, name) in [(1, "art/p.png"), (2, "art/q.png")] {
        replace(&mut store, &scope, n, name, "replacement", continue_for(1));
    }
    let before = (store.items(&id(1)).unwrap(), store.items(&id(2)).unwrap());

    let reports = pass(&mut store, &fx.unreachable_scope(), &no_disposal);
    for n in [1, 2] {
        assert!(
            matches!(of(&reports, n).conditions[0], Condition::Unavailable(_)),
            "{reports:?}"
        );
        assert_eq!(phase(&store, n).0, Phase::Attention);
    }
    assert_eq!(
        (store.items(&id(1)).unwrap(), store.items(&id(2)).unwrap()),
        before
    );
    assert_eq!(fx.kept(1, "original p"), 1);

    // Confirmed absence on storage that answers: 2's directory, with the
    // original it retained, was deleted externally.
    std::fs::remove_dir_all(fx.operation_dir(2)).unwrap();
    let reports = pass(&mut store, &scope, &no_disposal);
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert!(
        of(&reports, 2)
            .conditions
            .contains(&Condition::PrivateDataMissing)
    );
    assert_eq!(phase(&store, 2).0, Phase::Attention);
    assert_eq!(
        pending(&store),
        [path(2, "art/q.png"), path(2, "art/q.png")]
    );
    keep(&mut store, &id(2)).unwrap();
    assert!(pending(&store).is_empty());
}

#[test]
fn records_of_a_restored_older_generation_are_only_observed() {
    let fx = Fixture::new();
    fx.file("art/p.png", "original p");
    fx.file("art/q.png", "original q");
    fx.file("art/r.png", "original r");
    let scope = fx.scope();
    let mut store = fx.store();
    replace(
        &mut store,
        &scope,
        1,
        "art/p.png",
        "replacement",
        continue_for(1),
    );
    let round = replace(&mut store, &scope, 2, "art/q.png", "new q", go)
        .registration
        .unwrap();
    fx.commit(&round);
    // 3: a preparation, which protects nothing.
    drop(prepare(&mut store, &scope, spec(3), BYTES).unwrap());
    store.close().unwrap();
    let records = |store: &Store| {
        [1, 2].map(|n| {
            (
                store.operation(&id(n)).unwrap(),
                store.items(&id(n)).unwrap(),
            )
        })
    };

    fx.rotate_generation();
    let mut store = Store::open_expecting(&fx.db, ROTATED).unwrap();
    let before = records(&store);
    for _ in 0..2 {
        let reports = pass(&mut store, &scope, &|_, _| Some(DisposalMode::File));
        for n in [1, 2] {
            assert_eq!(
                of(&reports, n).conditions,
                [Condition::OtherGeneration(Presence::Present)]
            );
        }
        assert_eq!(records(&store), before);
    }
    // Nothing was restored, disposed of, registered or restamped.
    assert!(fx.read("art/p.png").is_none());
    assert_eq!((fx.kept(1, "original p"), fx.kept(2, "original q")), (1, 1));
    assert_eq!(phase(&store, 2).0, Phase::Registering);
    assert_eq!(pending(&store).len(), 4);
    assert!(retry_registration(&mut store, &id(2)).is_err());

    // Keep would release protection no scan reconciled: refused, changing
    // nothing, while a historical record protects paths.
    fn refused<T>(result: Result<T, DurableError>) -> bool {
        matches!(result, Err(DurableError::Refused(_)))
    }
    assert!(refused(keep(&mut store, &id(1))));
    assert!(refused(keep(&mut store, &id(2))));
    assert_eq!(records(&store), before);
    assert_eq!(pending(&store).len(), 4);
    // One that protects nothing is still kept; it touches no data.
    keep(&mut store, &id(3)).unwrap();
    assert_eq!(phase(&store, 3), (Phase::Settled, Some(KEPT.to_owned())));
    assert!(fx.operation_dir(3).exists());

    // 4: an independent current-generation operation that needs attention.
    replace(&mut store, &scope, 4, "art/r.png", "newer r", continue_for(1));
    // 5: a current-generation replacement of 2's path is not admitted while
    // the historical record protects it: nothing of it is attempted.
    replace(&mut store, &scope, 5, "art/q.png", "newer q", go);
    assert_eq!(
        states(&store, 5),
        [(ItemState::NotApplied, false), (ItemState::NotApplied, false)]
    );
    let refusal = store.items(&id(5)).unwrap()[0].detail.clone().unwrap();
    assert!(refusal.contains("not admitted") && refusal.contains(id(2).as_str()), "{refusal}");
    assert_eq!(fx.read("art/q.png").as_deref(), Some("new q"));
    use legacy::{Access, Coverage, ProjectCoverage, Relinquished};
    use projection::Action;
    let actions = |store: &Store, n: u8| {
        let page = projection::project(
            store,
            Some(7),
            "projects",
            Access::default(),
            &[],
            &Default::default(),
            None,
            projection::DEFAULT_BUDGET,
        )
        .unwrap();
        let entry = page.entries.into_iter().find(|entry| entry.operation_id == id(n));
        entry.map(|entry| entry.actions)
    };
    for n in [1, 2] {
        assert_eq!(
            actions(&store, n),
            Some(vec![Action::CheckAgain, Action::AcceptCurrentSituation])
        );
    }
    assert_eq!(actions(&store, 4), Some(vec![Action::CheckAgain, Action::Keep]));
    assert!(refused(legacy::acceptable(&store, &id(4), Access::default())));

    // The acceptance names exactly the pending paths and releases nothing.
    let access = Access::default();
    let accepted = legacy::acceptable(&store, &id(1), access).unwrap();
    let unreconciled = |ordinal| Relinquished::Unreconciled {
        ordinal,
        path: "art/p.png".to_owned(),
    };
    assert_eq!(accepted, [unreconciled(0), unreconciled(1)]);
    assert!(refused(legacy::accept_current_situation(
        &mut store,
        &scope,
        &id(1),
        &accepted[..1],
        access
    )));
    let request =
        legacy::accept_current_situation(&mut store, &scope, &id(1), &accepted, access).unwrap();
    assert_eq!(request.generation, GENERATION);
    assert!(!request.acceptance);
    let requested: Vec<_> = request
        .items
        .iter()
        .map(|item| (item.ordinal, item.paths.clone()))
        .collect();
    assert_eq!(requested, [(0, vec!["art/p.png".to_owned()]), (1, vec!["art/p.png".to_owned()])]);
    assert!(refused(legacy::reconciliation_request(&store, &scope, &id(1), access)));
    assert_eq!(records(&store), before);
    assert_eq!(pending(&store).len(), 6);

    let settle = |store: &mut Store, request: &legacy::ReconciliationRequest, coverage: [_; 2]| {
        let coverage = coverage.to_vec();
        legacy::settle_reconciled(store, &scope, request, coverage, ProjectCoverage::Complete)
    };
    // A restamped or plain request is refused.
    let restamped = legacy::ReconciliationRequest {
        generation: ROTATED.to_owned(),
        ..request.clone()
    };
    let plain = legacy::ReconciliationRequest {
        accepted: Vec::new(),
        ..request.clone()
    };
    for invalid in [&restamped, &plain] {
        assert!(refused(settle(&mut store, invalid, [Coverage::Missing; 2])));
    }
    // Insufficient coverage, such as a directory now at the path, releases
    // nothing and settles nothing.
    let nothing = [Coverage::Indeterminate, Coverage::Held];
    let partial = settle(&mut store, &request, nothing).unwrap();
    assert_eq!((partial.released, partial.outcome), (vec![], None));
    assert_eq!(records(&store), before);

    // Full coverage settles it, in its own generation and with its items'
    // recorded states, releasing only its own protection. Both items name
    // the same path, which one fulfilled entry covers for both.
    let once = [Coverage::Held, Coverage::Missing];
    let settled = settle(&mut store, &request, once).unwrap();
    assert_eq!(settled.released, [0, 1]);
    assert_eq!(settled.outcome.as_deref(), Some(legacy::ACCEPTED_UNRESOLVED));
    let record = store.operation(&id(1)).unwrap().unwrap();
    assert_eq!(
        (record.phase, record.generation.as_str()),
        (Phase::Settled, GENERATION)
    );
    assert_eq!(
        states(&store, 1),
        [(ItemState::Applied, false), (ItemState::NotApplied, false)]
    );
    assert!(fx.read("art/p.png").is_none());
    assert_eq!((fx.kept(1, "original p"), fx.kept(1, "replacement")), (1, 1));
    let protected = pending(&store);
    assert_eq!(protected.len(), 4);
    assert!(protected.iter().all(|entry| match entry.0 {
        2 => entry.1 == "art/q.png",
        _ => entry == &path(4, "art/r.png"),
    }));

    // 2's path is reported held, such as by another writer: nothing of it
    // is released.
    let accepted = legacy::acceptable(&store, &id(2), access).unwrap();
    let request =
        legacy::accept_current_situation(&mut store, &scope, &id(2), &accepted, access).unwrap();
    let held = vec![Coverage::Held; request.path_count()];
    let partial =
        legacy::settle_reconciled(&mut store, &scope, &request, held, ProjectCoverage::Incomplete)
            .unwrap();
    assert_eq!((partial.released, partial.outcome), (vec![], None));
    assert_eq!(records(&store)[1], before[1]);
    assert_eq!(pending(&store).len(), 4);

    // The settled acceptance is a notice, acknowledged records-only.
    assert_eq!(actions(&store, 1), Some(vec![Action::Acknowledge]));
    acknowledge(&mut store, Some(7), "projects", &id(1)).unwrap();
    assert_eq!(actions(&store, 1), None);
    assert_eq!(fx.kept(1, "original p"), 1);
}

#[test]
fn a_historical_movement_is_accepted_only_with_its_whole_footprint() {
    use legacy::{Access, Coverage, ProjectCoverage, Relinquished};
    let fx = Fixture::new();
    fx.file("art/s.png", "s");
    let scope = fx.scope();
    let mut store = fx.store();
    // 1: a movement interrupted in flight, protecting its destination and
    // its source.
    let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut executing = prepared
        .begin(vec![intent(Effect::Move, "art/m.png", Some("art/s.png"))])
        .unwrap();
    executing.admit_next(1);
    drop((executing, dir));
    store.close().unwrap();
    fx.rotate_generation();
    let mut store = Store::open_expecting(&fx.db, ROTATED).unwrap();
    let before = store.items(&id(1)).unwrap();
    let refused = |result: Result<_, DurableError>| matches!(result, Err(DurableError::Refused(_)));

    // The obligations name every protected path, the source included.
    let access = Access::default();
    let accepted = legacy::acceptable(&store, &id(1), access).unwrap();
    let unreconciled = |path: &str| Relinquished::Unreconciled {
        ordinal: 0,
        path: path.to_owned(),
    };
    assert_eq!(
        accepted,
        [unreconciled("art/m.png"), unreconciled("art/s.png")]
    );
    assert!(refused(
        legacy::accept_current_situation(&mut store, &scope, &id(1), &accepted[..1], access)
            .map(drop)
    ));
    let request =
        legacy::accept_current_situation(&mut store, &scope, &id(1), &accepted, access).unwrap();
    let requested: Vec<_> = request
        .items
        .iter()
        .map(|item| item.paths.clone())
        .collect();
    assert_eq!(
        requested,
        [vec!["art/m.png".to_owned(), "art/s.png".to_owned()]]
    );

    // Covering only the destination, or only the source, releases and
    // settles nothing.
    for half in [
        [Coverage::Missing, Coverage::Held],
        [Coverage::Missing, Coverage::Indeterminate],
        [Coverage::Held, Coverage::Reconciled],
    ] {
        let partial = legacy::settle_reconciled(
            &mut store,
            &scope,
            &request,
            half.to_vec(),
            ProjectCoverage::Complete,
        )
        .unwrap();
        assert_eq!((partial.released, partial.outcome), (vec![], None));
        assert_eq!(store.items(&id(1)).unwrap(), before);
    }
    assert_eq!(
        pending(&store),
        [(1, "art/m.png".to_owned(), Some("art/s.png".to_owned()))]
    );

    // The whole footprint settles it.
    let whole = vec![Coverage::Missing, Coverage::Reconciled];
    let settled = legacy::settle_reconciled(
        &mut store,
        &scope,
        &request,
        whole,
        ProjectCoverage::Complete,
    )
    .unwrap();
    assert_eq!(settled.released, [0]);
    assert_eq!(
        settled.outcome.as_deref(),
        Some(legacy::ACCEPTED_UNRESOLVED)
    );
    assert!(pending(&store).is_empty());
    assert_eq!(fx.read("art/s.png").as_deref(), Some("s"));
}

#[test]
fn recovery_runs_as_a_job_of_its_project() {
    let fx = Fixture::new();
    fx.file("art/p.png", "original p");
    {
        let scope = fx.scope();
        let mut store = fx.store();
        replace(
            &mut store,
            &scope,
            1,
            "art/p.png",
            "replacement",
            continue_for(1),
        );
    }
    let engine = Engine::new(Limits::QUALIFICATION).unwrap();
    let (db, root, native) = (fx.db.clone(), fx.root_path.clone(), fx.native_path.clone());
    let body = move |execution: &crate::jobs::Execution<'_>| {
        let scope = Scope::grant(
            Some(7),
            "projects".to_owned(),
            ContainedRoot::open_ambient(&root).unwrap(),
            Fixture::area(&native),
        );
        let mut store = Store::open_expecting(&db, GENERATION).map_err(|e| e.to_string())?;
        let mut decide = || match execution.stop_requested() {
            true => Flow::Stop,
            false => Flow::Continue,
        };
        recover(&mut store, &scope, BYTES, &no_disposal, &mut decide, &Unsupervised).map_err(|e| e.to_string())?;
        store.close().map_err(|e| e.to_string())
    };
    // The project grant: the job of project 7 runs alone for that project.
    engine.submit(1, "7", Work::Test(Box::new(body))).unwrap();
    assert!(engine.wait_settled(Duration::from_secs(30)).settled());
    assert_eq!(engine.status(1).unwrap().state, JobState::Succeeded);
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
    assert_eq!(
        phase(&fx.store(), 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
}

/// Waits until the qualification acknowledges `step` in `control`.
fn acknowledged(control: &Path, step: &str) {
    println!("QUAL-{step}");
    for _ in 0..600 {
        if control.join(step).exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("{step} was not acknowledged");
}

/// Run on SMB only, by the WP 4.3b qualification: the share's server is
/// stopped while the scope is held, then started again.
#[test]
#[ignore = "run by the SMB qualification, which stops and restarts the share's server"]
fn a_share_outage_is_reconciled_only_once_the_share_answers() {
    let Some(control) = std::env::var_os(OUTAGE_CONTROL) else {
        return;
    };
    let control = PathBuf::from(control);
    let fx = Fixture::new();
    fx.file("art/p.png", "original p");
    let scope = fx.scope();
    let mut store = fx.store();
    // 1: a retained original awaiting restoration; 2: a preparation whose
    // directory does not exist.
    replace(
        &mut store,
        &scope,
        1,
        "art/p.png",
        "replacement",
        continue_for(1),
    );
    drop(prepare(&mut store, &scope, spec(2), BYTES).unwrap());
    std::fs::remove_dir(fx.operation_dir(2)).unwrap();
    let records = |store: &Store| {
        [1, 2].map(|n| {
            (
                store.operation(&id(n)).unwrap(),
                store.items(&id(n)).unwrap(),
            )
        })
    };
    let before = records(&store);

    acknowledged(&control, "outage");
    let reports = pass(&mut store, &scope, &no_disposal);
    for n in [1, 2] {
        let conditions = &of(&reports, n).conditions;
        println!("outage: operation {n}: {conditions:?}");
        assert!(
            matches!(conditions[0], Condition::Unavailable(_)),
            "{conditions:?}"
        );
    }
    assert_eq!(records(&store), before);

    acknowledged(&control, "return");
    // The client reconnects on its own; until it has, a pass changes nothing.
    let mut passes = 0;
    while store.operation(&id(1)).unwrap().unwrap().phase != Phase::Settled {
        passes += 1;
        assert!(passes <= 30, "the share did not answer again");
        let reports = pass(&mut store, &scope, &no_disposal);
        println!("return pass {passes}: {reports:?}");
        if store.operation(&id(1)).unwrap().unwrap().phase != Phase::Settled {
            assert_eq!(records(&store)[0], before[0]);
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert_eq!(
        phase(&store, 2),
        (Phase::Settled, Some(ABANDONED.to_owned()))
    );
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original p"));
    assert!(!fx.operation_dir(1).exists());
}

#[test]
fn recovery_details_show_native_recovery_but_never_ordinary_completions() {
    use crate::persistence::records::RetainedKind;
    use projection::{Action, DEFAULT_BUDGET, Observation, Page, Standing};
    let details = |store: &Store, reports: &[Report]| -> Page {
        projection::project(
            store,
            Some(7),
            "projects",
            legacy::Access::default(),
            reports,
            &Default::default(),
            None,
            DEFAULT_BUDGET,
        )
        .unwrap()
    };
    let standings = |page: &Page| -> Vec<(OperationId, Standing)> {
        page.entries
            .iter()
            .map(|entry| (entry.operation_id.clone(), entry.standing))
            .collect()
    };
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    // 1 completes and is registered; 2 and 3 are stopped after their
    // captures, and something else takes 3's path.
    fx.file("art/a.png", "old 1");
    let finished = replace(&mut store, &scope, 1, "art/a.png", "new 1", go);
    fx.commit(&finished.registration.unwrap());
    for (n, name) in [(2, "art/p.png"), (3, "art/q.png")] {
        fx.file(name, "original");
        replace(&mut store, &scope, n, name, "replacement", continue_for(1));
    }
    fx.file("art/q.png", "newcomer");

    // Records only: everything unsettled is active and unobserved, and Keep
    // is offered exactly where `keep` would accept it.
    let page = details(&store, &[]);
    assert_eq!(
        standings(&page),
        vec![
            (id(1), Standing::Active),
            (id(2), Standing::Active),
            (id(3), Standing::Active),
        ]
    );
    assert!(
        page.entries
            .iter()
            .all(|entry| entry.storage == Observation::NotObserved)
    );
    // A committed round's retained original may be disposed of explicitly;
    // an unpublished replacement's original is restored by Check again.
    let flags = |entry: &projection::Entry| -> Vec<(bool, bool)> {
        entry
            .items
            .iter()
            .map(|item| (item.restorable, item.disposable))
            .collect()
    };
    assert_eq!(
        page.entries[0].actions,
        [Action::CheckAgain, Action::Dispose]
    );
    assert_eq!(flags(&page.entries[0]), [(false, true), (false, false)]);
    assert_eq!(page.entries[1].actions, [Action::CheckAgain, Action::Keep]);
    assert_eq!(flags(&page.entries[1]), [(true, false), (false, false)]);
    // Only a disposable original names its recorded kind, which its disposal
    // must name.
    let kinds = |page: &Page| -> Vec<Vec<Option<RetainedKind>>> {
        page.entries
            .iter()
            .map(|entry| entry.items.iter().map(|item| item.retained_kind).collect())
            .collect()
    };
    assert_eq!(
        kinds(&page),
        [[Some(RetainedKind::File), None], [None, None], [None, None]]
    );
    // An archived project is offered no native pass, which would restore and
    // remove, and no disposal; Keep is records-only.
    let archived = |store: &Store, reports: &[Report]| -> Page {
        let access = legacy::Access { archived: true };
        projection::project(
            store,
            Some(7),
            "projects",
            access,
            reports,
            &Default::default(),
            None,
            DEFAULT_BUDGET,
        )
        .unwrap()
    };
    let page = archived(&store, &[]);
    assert!(page.entries[0].actions.is_empty());
    assert_eq!(page.entries[1].actions, [Action::Keep]);
    assert!(kinds(&page).iter().flatten().all(Option::is_none));
    assert!(
        page.entries
            .iter()
            .flat_map(flags)
            .all(|(restorable, disposable)| !restorable && !disposable)
    );

    // Storage that does not answer, then a restoration refused by an
    // occupied destination.
    let reports = pass(&mut store, &fx.unreachable_scope(), &no_disposal);
    assert_eq!(
        standings(&details(&store, &reports))[1..],
        [
            (id(2), Standing::Unavailable),
            (id(3), Standing::Unavailable)
        ]
    );
    let authorized = |_: &OperationRecord, _: &ItemRecord| Some(DisposalMode::File);
    let reports = pass(&mut store, &scope, &authorized);
    assert_eq!(
        phase(&store, 1),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    assert_eq!(
        phase(&store, 2),
        (Phase::Settled, Some(RESOLVED.to_owned()))
    );
    // The ordinary completion records no notice; the restoration does.
    let page = details(&store, &reports);
    assert_eq!(
        standings(&page),
        vec![
            (id(3), Standing::Conflict),
            (id(2), Standing::SettledAutomatically),
        ]
    );
    assert_eq!(page.entries[0].storage, Observation::Answered);
    assert_eq!(page.entries[1].actions, [Action::Acknowledge]);
    assert_eq!(
        archived(&store, &reports).entries[1].actions,
        [Action::Acknowledge]
    );
    let refused =
        |result: Result<(), DurableError>| matches!(result, Err(DurableError::Refused(_)));
    assert!(refused(acknowledge(
        &mut store,
        Some(7),
        "projects",
        &id(1)
    )));
    assert!(refused(acknowledge(
        &mut store,
        Some(8),
        "projects",
        &id(2)
    )));
    assert!(refused(acknowledge(
        &mut store,
        Some(7),
        "projects",
        &id(3)
    )));

    // Keeping the conflict is an explicit decision, which is a notice too;
    // acknowledging changes nothing else and survives a reload.
    keep(&mut store, &id(3)).unwrap();
    acknowledge(&mut store, Some(7), "projects", &id(2)).unwrap();
    store.close().unwrap();
    let store = fx.store();
    assert_eq!(
        standings(&details(&store, &[])),
        vec![(id(3), Standing::Resolved)]
    );
    let record = store.operation(&id(2)).unwrap().unwrap();
    assert!(record.acknowledged_at.is_some());
    assert_eq!(record.outcome.as_deref(), Some(RESOLVED));
    assert_eq!(fx.read("art/p.png").as_deref(), Some("original"));
    assert_eq!(fx.read("art/q.png").as_deref(), Some("newcomer"));
}

/// Executes operation `n`: one publication per path, in order, each staged
/// with `content`, then finishes it. Returns each output's typed outcome:
/// `None` once published, otherwise the refusal's classification.
fn publish_batch(
    store: &mut Store,
    scope: &Scope,
    n: u8,
    paths: &[&str],
) -> (Vec<Option<FsErrorKind>>, durable::Finished) {
    let (prepared, dir) = prepare(store, scope, spec(n), BYTES).unwrap();
    let mut executing = prepared
        .begin(paths.iter().map(|path| intent(Effect::Publish, path, None)).collect())
        .unwrap();
    let mut outcomes = Vec::new();
    for (index, _) in paths.iter().enumerate() {
        let stage = staged(dir.workspace(), &format!("{index}"), &format!("{n}"));
        let executed = executing.publish(&dir, dir.workspace(), stage).unwrap();
        executed.recorded.unwrap();
        outcomes.push(match executed.outcome {
            Ok(_) => None,
            Err(unpublished) => {
                if let Some(stage) = unpublished.stage {
                    dir.workspace().discard(stage).unwrap();
                }
                Some(unpublished.error.kind)
            }
        });
    }
    (outcomes, executing.finish().unwrap())
}

/// Protection lasts exactly as long as a consequential obligation: an
/// admitted call that may have been issued stays protected through recovery
/// until an explicit decision, while the never-admitted rest of its plan
/// protects nothing; a replacement group stays protected until its
/// registration commits, not while only its retained private original
/// remains, after which the no-replace primitive decides a later creation.
#[test]
fn protection_lasts_only_while_consequential_obligations_are_open() {
    use ItemState::{Applied as A, NotApplied as N, Uncertain as U};
    let fx = Fixture::new();
    fx.file("art/p.png", "old p");
    std::fs::create_dir(fx.root_path.join("out")).unwrap();
    let scope = fx.scope();
    let mut store = fx.store();

    // 1: interrupted with its first publication admitted, its second never.
    let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut executing = prepared
        .begin(vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Publish, "out/b.png", None),
        ])
        .unwrap();
    executing.admit_next(1);
    drop((executing, dir));
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(states(&store, 1), [(U, true), (N, false)]);
    assert_eq!(phase(&store, 1).0, Phase::Attention);

    // 2: a replacement awaiting its registration.
    let round = replace(&mut store, &scope, 2, "art/p.png", "new p", go)
        .registration
        .unwrap();

    // 3: one batch. The uncertain path and the replaced path are refused at
    // once and precisely; the path that 1 only planned is published.
    let (outcomes, _) = publish_batch(
        &mut store,
        &scope,
        3,
        &["out/a.png", "out/b.png", "art/p.png"],
    );
    let refused = Some(FsErrorKind::NotAdmitted);
    assert_eq!(outcomes, [refused, None, refused]);
    assert_eq!(states(&store, 3), [(N, false), (A, true), (N, false)]);
    assert_eq!(fx.read("out/b.png").as_deref(), Some("3"));
    assert_eq!(fx.read("art/p.png").as_deref(), Some("new p"));

    // Once 2's registration commits its protection is released, although
    // its retained original stays for a decision: a later creation at the
    // path is admitted, and the primitive refuses it as occupied.
    fx.commit(&round);
    let reports = pass(&mut store, &scope, &no_disposal);
    assert!(
        of(&reports, 2)
            .conditions
            .contains(&Condition::Retained { ordinal: 0, path: "art/p.png".to_owned() }),
        "{reports:?}"
    );
    assert_eq!(states(&store, 2), [(A, false), (A, false)]);
    let (outcomes, _) = publish_batch(&mut store, &scope, 4, &["art/p.png"]);
    assert_eq!(outcomes, [Some(FsErrorKind::Occupied)]);

    // The uncertain item stays protected until it is explicitly kept.
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(states(&store, 1), [(U, true), (N, false)]);
    keep(&mut store, &id(1)).unwrap();
    let (outcomes, _) = publish_batch(&mut store, &scope, 5, &["out/a.png"]);
    assert_eq!(outcomes, [None]);
    assert_eq!(fx.read("out/a.png").as_deref(), Some("5"));
}

/// A restoration is admitted like any creation: an original whose
/// replacement did not publish is not restored over a path another
/// operation's unsettled effect holds, and stays retained and protected for
/// a later pass, which restores it once that effect is settled.
#[test]
fn a_restoration_is_admitted_against_other_operations_effects() {
    let fx = Fixture::new();
    fx.file("art/p.png", "old p");
    let scope = fx.scope();
    let mut store = fx.store();
    // 1: the original is captured; its replacement stopped before publication.
    replace(&mut store, &scope, 1, "art/p.png", "new p", continue_for(1));
    assert!(fx.read("art/p.png").is_none());
    // 2: an uncertain publication of another operation on the same path, as
    // a record written before admission existed could hold one.
    store
        .write(|w| {
            w.insert_operation(&crate::persistence::records::NewOperation {
                id: id(2),
                label: "Watermark".to_owned(),
                project_id: Some(7),
                root_label: "projects".to_owned(),
                private_dir: private_dir(&id(2)),
                registration_context: None,
            })?;
            w.advance(&id(2), Phase::Preparing, Phase::Executing)?;
            w.insert_item(
                &id(2),
                &crate::persistence::records::NewItem {
                    ordinal: 0,
                    effect: Effect::Publish,
                    path: "art/p.png".to_owned(),
                    source_path: None,
                    registration_context: None,
                },
            )?;
            w.record_item(
                &id(2),
                0,
                &ItemOutcome {
                    state: ItemState::Uncertain,
                    stage_name: None,
                    stage_length: None,
                    retained_slot: None,
                    retained_kind: None,
                    pending: true,
                    detail: None,
                },
            )
        })
        .unwrap();
    let owners = Unsupervised;
    let owned = owners.own(GENERATION, id(1).as_str()).unwrap();
    let reports =
        recover_operation(&mut store, &scope, BYTES, &no_disposal, &mut go, &owned).unwrap();
    let refusal = of(&reports, 1)
        .conditions
        .iter()
        .find_map(|condition| match condition {
            Condition::RestorationRefused { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the restoration is refused");
    assert!(refusal.contains("not admitted") && refusal.contains(id(2).as_str()), "{refusal}");
    assert!(fx.read("art/p.png").is_none());
    assert_eq!(fx.kept(1, "old p"), 1);
    assert!(store.items(&id(1)).unwrap()[0].pending);

    // Once the other effect is settled, the next pass restores it.
    store
        .write(|w| {
            let mut released = facts(&w.items(&id(2))?[0]);
            released.state = ItemState::NotApplied;
            released.pending = false;
            w.record_item(&id(2), 0, &released)?;
            w.settle(&id(2), Phase::Executing, KEPT)
        })
        .unwrap();
    drop(owned);
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(fx.read("art/p.png").as_deref(), Some("old p"));
}

fn not_admitted(error: &FsError) -> bool {
    error.kind == FsErrorKind::NotAdmitted
}

/// Admission is decided and recorded in one transaction of each operation's
/// own connection: of two operations capturing one entry at once, exactly one
/// is admitted, and the other is refused with nothing attempted.
#[test]
fn admission_never_grants_contradictory_authority_across_connections() {
    let fx = Fixture::new();
    fx.file("race/q.png", "q");
    let barrier = std::sync::Barrier::new(2);
    let admitted: Vec<bool> = std::thread::scope(|threads| {
        let racers: Vec<_> = [1u8, 2]
            .map(|n| {
                let (fx, barrier) = (&fx, &barrier);
                threads.spawn(move || {
                    let scope = fx.scope();
                    let mut store = fx.store();
                    let (prepared, dir) =
                        prepare(&mut store, &scope, spec(n), BYTES).unwrap();
                    let mut operation = prepared
                        .begin(vec![intent(Effect::Capture, "race/q.png", None)])
                        .unwrap();
                    barrier.wait();
                    let captured = operation
                        .capture(&dir, EntryKind::File, || Flow::Continue)
                        .unwrap();
                    captured.recorded.unwrap();
                    match captured.outcome {
                        Capture::Captured(_) => true,
                        Capture::Refused { error, .. } if not_admitted(&error) => false,
                        _ => panic!("operation {n}: an unexpected capture outcome"),
                    }
                })
            })
            .into();
        racers.into_iter().map(|racer| racer.join().unwrap()).collect()
    });
    assert_eq!(admitted.iter().filter(|&&a| a).count(), 1, "{admitted:?}");
    assert!(fx.read("race/q.png").is_none(), "captured once");
    let reader = fx.store();
    let refused = if admitted[0] { 2 } else { 1 };
    let item = &reader.items(&id(refused)).unwrap()[0];
    assert_eq!((item.state, item.pending), (ItemState::NotApplied, false));
    assert!(item.detail.as_deref().unwrap().contains("not admitted"));
}

/// Names compare as the scope's binding grants, checked against what the
/// storage under test actually does with a differently spelled name: under
/// the default `Folded` grant a creation at an alias of an entry another
/// operation holds captured is refused on every storage; an `Exact` grant
/// admits it, which keeps two distinct entries only where the storage is
/// case-sensitive, and where it folds case lets the creation occupy the
/// captured entry's own name.
#[test]
fn names_compare_as_the_binding_grants() {
    let fx = Fixture::new();
    // Probed on a name of its own: a network client may cache a looked-up
    // alias of the test's own path for a moment after it is captured.
    fx.file("probe/Case.txt", "");
    let folds_case = fx.root_path.join("probe/case.txt").exists();
    fx.file("Exports/Cover.png", "original");
    std::fs::create_dir_all(fx.root_path.join("exports")).unwrap();
    let folded = fx.scope();
    let exact = fx.scope().with_names(Names::Exact);
    let mut store = fx.store();

    let (prepared, dir) = prepare(&mut store, &folded, spec(1), BYTES).unwrap();
    let mut capturing = prepared
        .begin(vec![intent(Effect::Capture, "Exports/Cover.png", None)])
        .unwrap();
    let captured = capturing
        .capture(&dir, EntryKind::File, || Flow::Continue)
        .unwrap();
    captured.recorded.unwrap();
    let Capture::Captured(retained) = captured.outcome else {
        panic!("captured");
    };

    let publish_alias = |n: u8, scope: &Scope| {
        let mut store = fx.store();
        let (prepared, dir) = prepare(&mut store, scope, spec(n), BYTES).unwrap();
        let mut operation = prepared
            .begin(vec![intent(Effect::Publish, "exports/cover.png", None)])
            .unwrap();
        let stage = staged(dir.workspace(), "cover.png", "other");
        let executed = operation.publish(&dir, dir.workspace(), stage).unwrap();
        executed.recorded.unwrap();
        let published = match executed.outcome {
            Ok(_) => true,
            Err(Unpublished { error, stage }) => {
                assert!(not_admitted(&error), "{error}");
                drop(stage);
                false
            }
        };
        operation.finish().unwrap();
        published
    };
    assert!(!publish_alias(2, &folded), "a possible alias is not admitted");
    assert!(publish_alias(3, &exact), "an exact grant admits the other spelling");

    let restored = retained.restore(folded.root(), "Exports/Cover.png", || Flow::Continue);
    if folds_case {
        // Both spellings are one entry: the exact grant let another operation
        // take the captured entry's name, and its restoration is refused.
        assert!(matches!(restored, Restoration::Refused { .. }));
        assert_eq!(fx.read("Exports/Cover.png").as_deref(), Some("other"));
    } else {
        // Distinct entries on case-sensitive storage: both stand.
        assert!(matches!(restored, Restoration::Restored { .. }));
        assert_eq!(fx.read("Exports/Cover.png").as_deref(), Some("original"));
        assert_eq!(fx.read("exports/cover.png").as_deref(), Some("other"));
    }
    eprintln!("storage folds case: {folds_case}");
}

/// Two ordinary creations of one free name are left to the no-replace
/// primitive. The one whose link is refused because the other took the name
/// after its lookup is definitely not applied: it keeps no protection,
/// registers nothing, settles without a decision and leaves the winner's
/// output intact, which registers and is later replaced as usual.
#[test]
fn a_creation_that_loses_a_name_to_another_is_definitely_not_applied() {
    use ItemState::{Applied as A, NotApplied as N};
    let fx = Fixture::new();
    std::fs::create_dir(fx.root_path.join("out")).unwrap();
    let scope = fx.scope();
    let (mut store, mut other) = (fx.store(), fx.store());
    let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut winner = prepared
        .begin(vec![intent(Effect::Publish, "out/a.png", None)])
        .unwrap();
    let (prepared, loser_dir) = prepare(&mut other, &scope, spec(2), BYTES).unwrap();
    let mut loser = prepared
        .begin(vec![intent(Effect::Publish, "out/a.png", None)])
        .unwrap();

    // Both are admitted; the winner publishes after the loser's admission
    // and lookup, immediately before the loser's link.
    let mut won = None;
    let stage = staged(loser_dir.workspace(), "a.png", "2");
    let lost = loser
        .publish_unless_stopped(&loser_dir, loser_dir.workspace(), stage, || {
            if won.is_none() {
                let stage = staged(dir.workspace(), "a.png", "1");
                won = Some(winner.publish(&dir, dir.workspace(), stage).unwrap());
            }
            Flow::Continue
        })
        .unwrap();
    lost.recorded.unwrap();
    let Err(Unpublished {
        error,
        stage: Some(stage),
    }) = lost.outcome
    else {
        panic!("the losing link was not definitely refused");
    };
    assert_eq!(error.kind, FsErrorKind::Occupied, "{error}");
    loser_dir.workspace().discard(stage).unwrap();
    let won = won.expect("the winner published first");
    won.recorded.unwrap();
    assert!(won.outcome.is_ok());

    assert!(loser.finish().unwrap().registration.is_none());
    let round = winner.finish().unwrap().registration.unwrap();
    drop((loser_dir, dir));
    assert_eq!(states(&store, 1), [(A, true)]);
    assert_eq!(states(&store, 2), [(N, false)]);
    assert_eq!(pending(&store), [path(1, "out/a.png")]);

    // The loser settles on its own, with nothing left for a decision, and
    // the winner's output is untouched.
    let reports = pass(&mut store, &scope, &no_disposal);
    assert_eq!(phase(&store, 2), (Phase::Settled, Some(RESOLVED.to_owned())));
    assert!(of(&reports, 2).conditions.is_empty(), "{reports:?}");
    assert_eq!(fx.read("out/a.png").as_deref(), Some("1"));
    assert!(!fx.operation_dir(2).exists(), "its private staging is cleaned up");

    // Once the winner's registration commits, nothing holds the name: a
    // replacement is admitted without any decision.
    fx.commit(&round);
    pass(&mut store, &scope, &no_disposal);
    assert!(pending(&store).is_empty());
    replace(&mut store, &scope, 3, "out/a.png", "3", go);
    assert_eq!(fx.read("out/a.png").as_deref(), Some("3"));
}

/// A publication's missing directories are created only once it is
/// admitted. A directory therefore never takes the name of an entry another
/// operation holds captured, live or interrupted, which then stays
/// restorable; a creation beside it, or a shared new parent, is unaffected.
#[test]
fn a_directory_is_never_created_at_a_name_awaiting_restoration() {
    use ItemState::{Applied as A, NotApplied as N};
    let fx = Fixture::new();
    fx.file("out/p", "original p");
    let scope = fx.scope();
    let mut store = fx.store();

    // 1: its original is captured and its replacement stopped before
    // publication: the original awaits restoration to out/p.
    replace(&mut store, &scope, 1, "out/p", "new p", continue_for(1));
    assert!(fx.read("out/p").is_none());

    // 2: a publication beneath out/p is refused before any directory is
    // created; its siblings beneath one new parent are published.
    let (outcomes, finished) = publish_batch(
        &mut store,
        &scope,
        2,
        &["out/p/a.png", "out/q/a.png", "out/q/b.png"],
    );
    assert_eq!(outcomes, [Some(FsErrorKind::NotAdmitted), None, None]);
    assert_eq!(states(&store, 2), [(N, false), (A, true), (A, true)]);
    assert!(!fx.root_path.join("out/p").exists(), "no directory took the name");
    fx.commit(&finished.registration.unwrap());

    // The original is restored where it was, and nothing stays pending.
    pass(&mut store, &scope, &no_disposal);
    assert_eq!(fx.read("out/p").as_deref(), Some("original p"));
    assert_eq!(fx.read("out/q/b.png").as_deref(), Some("2"));
    assert!(pending(&store).is_empty());
}
