use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use rusqlite::Connection;

use super::*;
use crate::filesystem::movement::{Disposal, DisposalMode, Restoration};
use crate::filesystem::removal::Outcome;
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::records::NewOperation;
use crate::persistence::tests::{GENERATION, database};

const EFFECTS_SQL: &str = include_str!("../../schema/effects.sql");
const ROTATED: &str = "fedcba9876543210fedcba9876543210";
const BYTES: u64 = 1 << 20;

struct Fixture {
    _scratch: Scratch,
    db: PathBuf,
    root_path: PathBuf,
    native_path: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let db = database(&scratch, "app.db", Some(EFFECTS_SQL));
        let root_path = scratch.subdir("root");
        let native_path = scratch.subdir("native");
        Fixture {
            _scratch: scratch,
            db,
            root_path,
            native_path,
        }
    }

    fn store(&self) -> Store {
        Store::open_expecting(&self.db, GENERATION).unwrap()
    }

    fn native(&self) -> WorkspaceArea {
        let dir = Dir::open_ambient_dir(&self.native_path, ambient_authority()).unwrap();
        WorkspaceArea::new(dir, self.native_path.clone(), "native", 1 << 20)
    }

    fn root(&self) -> ContainedRoot {
        ContainedRoot::open_ambient(&self.root_path).unwrap()
    }

    /// The composition's grant of project 7's `projects` root.
    fn scope(&self) -> Scope {
        Scope::grant(Some(7), "projects".to_owned(), self.root(), self.native())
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

fn id(n: u8) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

fn spec(n: u8) -> OperationSpec {
    OperationSpec {
        id: id(n),
        label: "Watermark".to_owned(),
        registration_context: Some(r#"{"project":7}"#.to_owned()),
    }
}

fn intent(effect: Effect, path: &str, source: Option<&str>) -> ItemSpec {
    ItemSpec {
        effect,
        path: path.to_owned(),
        source_path: source.map(str::to_owned),
        registration_context: Some(format!(r#"{{"path":"{path}"}}"#)),
    }
}

fn staged(workspace: &Workspace<'_>, name: &str, content: &str) -> Stage {
    let mut writer = workspace.create_stage(name, 1024).unwrap();
    writer.write(content.as_bytes()).unwrap();
    writer.finish().unwrap()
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

/// Puts an entry named `name` into the operation's only empty workspace,
/// the slot a capture has just allocated, so its no-replace rename fails
/// with `EEXIST`, which settles as uncertain.
fn occupy_new_slot(operation_dir: &Path, name: &str) {
    let slot = std::fs::read_dir(operation_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir() && std::fs::read_dir(path).unwrap().next().is_none())
        .expect("a newly allocated, empty slot");
    std::fs::write(slot.join(name), "occupant").unwrap();
}

/// Links the stage of the copy about to be published, the only copy stage
/// of `operation_dir` that still has a single name, at `target`: what a
/// replayed link whose first attempt succeeded leaves, so the copy's own
/// link then fails with `EEXIST` and settles as uncertain.
fn link_copy_stage(operation_dir: &Path, target: &Path) {
    use std::os::unix::fs::MetadataExt as _;
    let stage = std::fs::read_dir(operation_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path().join(publish::COPY_STAGE))
        .find(|stage| stage.metadata().is_ok_and(|meta| meta.nlink() == 1))
        .expect("the stage of the copy in flight");
    std::fs::hard_link(stage, target).unwrap();
}

fn refused<T>(result: Result<T, DurableError>) -> bool {
    matches!(result, Err(DurableError::Refused(_)))
}

fn states(store: &Store, n: u8) -> Vec<ItemState> {
    store
        .items(&id(n))
        .unwrap()
        .iter()
        .map(|i| i.state)
        .collect()
}

#[test]
fn preparation_precedes_the_directory_and_intent_precedes_mutation() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();

    // The record is committed before the directory is attempted: an existing
    // directory at the recorded name is refused and never adopted, and the
    // record stays `preparing` without establishing anything about it.
    std::fs::create_dir(fx.operation_dir(1)).unwrap();
    std::fs::write(fx.operation_dir(1).join("foreign"), "kept").unwrap();
    let Err(DurableError::Filesystem(error)) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES) else {
        panic!("an existing directory is not adopted");
    };
    assert_eq!(error.kind, FsErrorKind::Occupied);
    let record = store.operation(&id(1)).unwrap().unwrap();
    assert_eq!(
        (record.phase, record.private_dir.as_str()),
        (Phase::Preparing, private_dir(&id(1)).as_str())
    );
    assert!(store.items(&id(1)).unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(fx.operation_dir(1).join("foreign")).unwrap(),
        "kept"
    );
    assert!(matches!(
        reopen_operation(&scope, GENERATION, &record, BYTES),
        Err(DurableError::Refused(_))
    ));

    // A prepared operation owns a retained directory: dropping its
    // workspace does not remove the private data staged there.
    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(2), BYTES).unwrap();
    assert!(fx.operation_dir(2).is_dir());
    let stage = staged(dir.workspace(), "out.png", "rendered");

    // A failed intent transaction leaves no `Executing`, so nothing public
    // can be issued: the operation stays preparing, without items, and the
    // destination does not exist.
    fx.rotate_generation();
    let Err(DurableError::Persistence(PersistenceError::GenerationMismatch)) =
        prepared.begin(vec![intent(Effect::Publish, "out.png", None)])
    else {
        panic!("intent against a replaced database must fail");
    };
    drop((stage, dir));
    assert!(fx.read("out.png").is_none());
    assert_eq!(
        std::fs::read_to_string(fx.operation_dir(2).join("out.png")).unwrap(),
        "rendered"
    );
    let record = store.operation(&id(2)).unwrap().unwrap();
    assert_eq!(record.phase, Phase::Preparing);
    assert!(store.items(&id(2)).unwrap().is_empty());

    // An uncommitted record creates no directory.
    assert!(matches!(
        prepare_unsupervised(&mut store, &scope, spec(3), BYTES),
        Err(DurableError::Persistence(
            PersistenceError::GenerationMismatch
        ))
    ));
    assert!(store.operation(&id(3)).unwrap().is_none());
    assert!(!fx.operation_dir(3).exists());
}

#[test]
fn a_not_prepared_operation_never_reopens_a_directory_of_its_name() {
    let fx = Fixture::new();
    let mut store = fx.store();

    // An area holding residue refuses before any mkdir is attempted, so the
    // preparation settles as not_prepared.
    let fenced = fx.native();
    let displaced = fenced.create().unwrap();
    std::fs::rename(
        fx.native_path.join(displaced.name()),
        fx.native_path.join("moved"),
    )
    .unwrap();
    drop(displaced);
    let fenced = Scope::grant(Some(7), "projects".to_owned(), fx.root(), fenced);
    let Err(DurableError::Filesystem(error)) = prepare_unsupervised(&mut store, &fenced, spec(1), BYTES) else {
        panic!("an area holding residue creates nothing");
    };
    assert_eq!(error.kind, FsErrorKind::Residue);
    let record = store.operation(&id(1)).unwrap().unwrap();
    assert_eq!(
        (record.phase, record.outcome.as_deref()),
        (Phase::Settled, Some(NOT_PREPARED))
    );
    assert!(!fx.operation_dir(1).exists());

    // A directory that appears under the recorded name later is not the
    // operation's: it is neither reopened nor touched.
    std::fs::create_dir(fx.operation_dir(1)).unwrap();
    std::fs::write(fx.operation_dir(1).join("foreign"), "kept").unwrap();
    let Err(DurableError::Refused(why)) = reopen_operation(&fx.scope(), GENERATION, &record, BYTES)
    else {
        panic!("a not_prepared record authorizes no directory");
    };
    assert!(why.contains("never prepared"), "{why}");
    assert_eq!(
        std::fs::read_to_string(fx.operation_dir(1).join("foreign")).unwrap(),
        "kept"
    );
}

#[test]
fn binds_private_data_to_its_operation_and_keeps_candidates_on_refusal() {
    let fx = Fixture::new();
    fx.file("out/keep.txt", "");
    fx.file("c/keep.txt", "");
    fx.file("src/c.txt", "copied");
    fx.file("v/x.png", "old x");
    let scope = fx.scope();
    let (mut store_a, mut store_b, reader) = (fx.store(), fx.store(), fx.store());
    let (prepared, a) = prepare_unsupervised(&mut store_a, &scope, spec(1), BYTES).unwrap();
    let _a = prepared
        .begin(vec![intent(Effect::Publish, "out/a.png", None)])
        .unwrap();
    let (prepared, b) = prepare_unsupervised(&mut store_b, &scope, spec(2), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Publish, "out/b.png", None),
            intent(Effect::Copy, "c/one.txt", Some("src/c.txt")),
            intent(Effect::Copy, "c/two.txt", Some("src/c.txt")),
            intent(Effect::Capture, "v/x.png", None),
            intent(Effect::Replace, "v/x.png", None),
            intent(Effect::Capture, "gone/y.png", None),
            intent(Effect::Replace, "gone/y.png", None),
        ])
        .unwrap();

    // Another operation's directory, workspace, area or stage is refused
    // before anything is attempted, including a stage of another area whose
    // workspace has the same name as one of this operation's.
    let foreign = a.area().create().unwrap();
    std::fs::create_dir(fx.operation_dir(2).join(foreign.name())).unwrap();
    let namesake = b.area().reopen_recorded(foreign.name()).unwrap();
    assert!(refused(operation.publish(
        &a,
        a.workspace(),
        staged(a.workspace(), "a.png", "a")
    )));
    assert!(refused(operation.publish(
        &b,
        a.workspace(),
        staged(a.workspace(), "a2.png", "a")
    )));
    assert!(refused(operation.publish(
        &b,
        &namesake,
        staged(&foreign, "a.png", "a")
    )));
    // A stage location that the record cannot hold is refused before the
    // mutation, never dropped from the record.
    let long = b.area().create().unwrap();
    let long_stage = staged(&long, &"n".repeat(250), "long");
    assert!(refused(operation.publish(&b, &long, long_stage)));
    assert!(fx.read("out/b.png").is_none());
    assert!(refused(operation.copy(&a, |_| Flow::Continue)));
    assert!(refused(
        operation
            .capture(&a, EntryKind::File, || Flow::Continue)
            .map(|_| ())
    ));
    assert_eq!(states(&reader, 2)[0], ItemState::Planned);
    let published = operation
        .publish(&b, b.workspace(), staged(b.workspace(), "b.png", "b"))
        .unwrap();
    assert!(published.outcome.is_ok() && published.recorded.is_ok());

    // A replacement that the recorded intent refuses hands its candidate
    // back untouched, with a sibling stage in its workspace.
    let candidate = b.area().create().unwrap();
    let candidate_name = candidate.name().to_owned();
    let sibling = staged(&candidate, "sibling.png", "sibling");
    let stage = staged(&candidate, "x.png", "new x");
    let authorized = |_: &crate::filesystem::replacement::Occupant<'_>| Ok::<_, crate::filesystem::workspace::FsError>(());

    // An early refusal that the caller only tests and drops, error and
    // candidate together, removes nothing from the candidate workspace.
    let dropped = b.area().create().unwrap();
    let dropped_dir = fx.operation_dir(2).join(dropped.name());
    let dropped_sibling = staged(&dropped, "sibling.png", "dropped sibling");
    let dropped_stage = staged(&dropped, "x.png", "dropped x");
    assert!(
        operation
            .replace(
                &b,
                dropped,
                dropped_stage,
                Authority::IncumbentRequired(&authorized),
                || Flow::Continue,
            )
            .is_err()
    );
    for (name, content) in [("sibling.png", "dropped sibling"), ("x.png", "dropped x")] {
        assert_eq!(
            std::fs::read_to_string(dropped_dir.join(name)).unwrap(),
            content
        );
    }
    assert_eq!(b.area().residue(), None);
    drop(dropped_sibling);

    let Some(ReplaceRefused {
        error: DurableError::Refused(_),
        candidate,
        stage,
    }) = operation
        .replace(
            &b,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || Flow::Continue,
        )
        .err()
    else {
        panic!("the next item is a copy, not a replacement");
    };

    // Two uncertain copies: a name taken by the copy's own stage after each
    // lookup makes its link fail with EEXIST. Each item records its own
    // retained candidate.
    let operation_dir = fx.operation_dir(2);
    let occupy = |path: &str| {
        let (target, mut calls) = (fx.root_path.join(path), 0);
        let operation_dir = operation_dir.clone();
        move |_: u64| {
            calls += 1;
            if calls == 2 {
                link_copy_stage(&operation_dir, &target);
            }
            Flow::Continue
        }
    };
    let mut kept = Vec::new();
    for path in ["c/one.txt", "c/two.txt"] {
        let copied = operation.copy(&b, occupy(path)).unwrap();
        let Err(Uncopied {
            error,
            kept: Some(stage),
        }) = copied.outcome
        else {
            panic!("the copy's link was issued and failed");
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain);
        kept.push(stage);
    }
    assert_ne!(kept[0].workspace, kept[1].workspace);

    // The candidate is refused by another operation, and a candidate of
    // another operation's area by this one.
    let ReplaceRefused {
        candidate, stage, ..
    } = operation
        .replace(
            &a,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || Flow::Continue,
        )
        .err()
        .unwrap();
    // Dropping the refusal of the foreign candidate leaves that other
    // operation's workspace whole.
    let foreign_dir = fx.operation_dir(1).join(foreign.name());
    let foreign_stage = staged(&foreign, "x.png", "foreign");
    assert!(
        operation
            .replace(
                &b,
                foreign,
                foreign_stage,
                Authority::IncumbentRequired(&authorized),
                || Flow::Continue,
            )
            .is_err()
    );
    for (name, content) in [("a.png", "a"), ("x.png", "foreign")] {
        assert_eq!(
            std::fs::read_to_string(foreign_dir.join(name)).unwrap(),
            content
        );
    }
    assert_eq!(a.area().residue(), None);
    let candidate_dir = fx.operation_dir(2).join(&candidate_name);
    assert_eq!(
        std::fs::read_to_string(candidate_dir.join("x.png")).unwrap(),
        "new x"
    );
    let replaced = operation
        .replace(
            &b,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || Flow::Continue,
        )
        .unwrap();
    assert!(matches!(
        replaced.outcome,
        Replacement::Published {
            incumbent: Some(_),
            ..
        }
    ));

    // A destination parent that cannot be opened refuses the replacement
    // through the shared settlement: only its own stage is removed, and the
    // workspace stays with the sibling stage.
    let candidate = b.area().create().unwrap();
    let other_name = candidate.name().to_owned();
    let other_sibling = staged(&candidate, "sibling.png", "other sibling");
    let stage = staged(&candidate, "y.png", "new y");
    let unopened = operation
        .replace(
            &b,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || Flow::Continue,
        )
        .unwrap();
    let Replacement::Unchanged {
        error: Some(error), ..
    } = &unopened.outcome
    else {
        panic!("a missing parent refuses the replacement");
    };
    assert_eq!(error.kind, FsErrorKind::Missing);
    let other_dir = fx.operation_dir(2).join(&other_name);
    assert!(!other_dir.join("y.png").exists());
    assert_eq!(
        std::fs::read_to_string(other_dir.join("sibling.png")).unwrap(),
        "other sibling"
    );
    drop((sibling, other_sibling, unopened, published));

    let items = reader.items(&id(2)).unwrap();
    use ItemState::{Applied as A, NotApplied as N, Uncertain as U};
    assert_eq!(states(&reader, 2), [A, U, U, A, A, N, N]);
    assert_eq!(items[0].stage_name, None);
    for (item, stage) in items[1..3].iter().zip(&kept) {
        let location = format!("{}/{}", stage.workspace, stage.stage);
        assert_eq!(item.stage_name.as_deref(), Some(location.as_str()));
        assert_eq!(item.stage_length, Some(6));
        assert!(item.pending);
        assert_eq!(
            std::fs::read_to_string(fx.operation_dir(2).join(&location)).unwrap(),
            "copied"
        );
    }
    assert!(
        items[5..]
            .iter()
            .all(|i| !i.pending && i.stage_name.is_none())
    );
    assert_eq!(fx.read("v/x.png").as_deref(), Some("new x"));
    assert_eq!(
        std::fs::read_to_string(candidate_dir.join("sibling.png")).unwrap(),
        "sibling"
    );

    // A capture item is reattached only through its own operation's
    // directory.
    assert!(refused(reattach(&a, &items[3]).map(|_| ())));
    assert!(reattach(&b, &items[3]).unwrap().settled());
    drop((replaced, namesake, long));
}

fn grant(project_id: Option<i64>, label: &str, root: &Path, native: &Path) -> Scope {
    let area = Dir::open_ambient_dir(native, ambient_authority()).unwrap();
    Scope::grant(
        project_id,
        label.to_owned(),
        ContainedRoot::open_ambient(root).unwrap(),
        WorkspaceArea::new(area, native.to_path_buf(), "native", 1 << 20),
    )
}

#[test]
fn records_executes_and_reopens_only_under_its_granted_scope() {
    let fx = Fixture::new();
    fx.file("out/keep.txt", "");
    let other_root = fx._scratch.subdir("root-b");
    std::fs::create_dir(other_root.join("out")).unwrap();
    let other_native = fx._scratch.subdir("native-b");
    let project_a = fx.scope();
    let project_b = grant(Some(8), "projects", &other_root, &other_native);
    let (mut store, reader) = (fx.store(), fx.store());

    // The record names the scope the operation was prepared under, and its
    // effects land beneath that scope's root only: no other root can be
    // supplied once it is prepared.
    let (prepared, dir) = prepare_unsupervised(&mut store, &project_a, spec(1), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Publish, "out/b.png", None),
        ])
        .unwrap();
    let record = reader.operation(&id(1)).unwrap().unwrap();
    assert_eq!(
        (record.project_id, record.root_label.as_str()),
        (Some(7), "projects")
    );
    let stage = staged(dir.workspace(), "a.png", "a");
    let published = operation.publish(&dir, dir.workspace(), stage).unwrap();
    assert!(published.outcome.is_ok() && published.recorded.is_ok());
    assert_eq!(fx.read("out/a.png").as_deref(), Some("a"));
    assert!(!other_root.join("out/a.png").exists());

    // A grant of another project, or of another root of the same project,
    // does not reopen the operation, though its area holds a directory of
    // the recorded name; that directory is left untouched.
    let namesake = other_native.join(private_dir(&id(1)));
    std::fs::create_dir(&namesake).unwrap();
    std::fs::write(namesake.join("foreign"), "kept").unwrap();
    let exports = grant(Some(7), "exports", &other_root, &other_native);
    for other in [&project_b, &exports] {
        let Err(DurableError::Refused(why)) = reopen_operation(other, GENERATION, &record, BYTES)
        else {
            panic!("another scope's grant reopens nothing");
        };
        assert!(why.contains("scope"), "{why}");
    }
    assert_eq!(
        std::fs::read_to_string(namesake.join("foreign")).unwrap(),
        "kept"
    );

    // The operation's own directory, opened under another grant value, is
    // refused by the executing operation; reopened under its own grant it
    // keeps working beneath the recorded root.
    let duplicate = grant(Some(7), "projects", &fx.root_path, &fx.native_path);
    let elsewhere = reopen_operation(&duplicate, GENERATION, &record, BYTES).unwrap();
    let stage = staged(elsewhere.workspace(), "b.png", "b");
    assert!(refused(operation.publish(
        &elsewhere,
        elsewhere.workspace(),
        stage
    )));
    let reopened = reopen_operation(&project_a, GENERATION, &record, BYTES).unwrap();
    let stage = staged(reopened.workspace(), "b2.png", "b");
    let published_b = operation
        .publish(&reopened, reopened.workspace(), stage)
        .unwrap();
    assert!(published_b.outcome.is_ok() && published_b.recorded.is_ok());
    assert_eq!(fx.read("out/b.png").as_deref(), Some("b"));
    assert!(!other_root.join("out/b.png").exists());
    assert_eq!(states(&reader, 1), [ItemState::Applied, ItemState::Applied]);
    drop((published, published_b, elsewhere, reopened, dir));
}

#[test]
fn records_typed_outcomes_and_registers_only_complete_effects() {
    let fx = Fixture::new();
    fx.file("out/keep.txt", "");
    fx.file("src/c.txt", "copied");
    fx.file("orig/x.png", "old x");
    fx.file("orig/y.png", "old y");
    fx.file("m/a.txt", "moved");
    let scope = fx.scope();
    let mut store = fx.store();

    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Copy, "out/copy.txt", Some("src/c.txt")),
            intent(Effect::Capture, "orig/x.png", None),
            intent(Effect::Replace, "orig/x.png", None),
            intent(Effect::Capture, "orig/y.png", None),
            intent(Effect::Replace, "orig/y.png", None),
            intent(Effect::Move, "m/t.txt", Some("m/a.txt")),
            intent(Effect::Move, "m/final.txt", Some("m/t.txt")),
            intent(Effect::Publish, "out/stopped.png", None),
            intent(Effect::Publish, "out/never.png", None),
        ])
        .unwrap();

    let published = operation
        .publish(
            &dir,
            dir.workspace(),
            staged(dir.workspace(), "a.png", "new a"),
        )
        .unwrap();
    assert!(published.outcome.is_ok() && published.recorded.is_ok());

    let copied = operation.copy(&dir, |_| Flow::Continue).unwrap();
    assert!(matches!(copied.outcome, Ok(Some(_))));

    let authorized = |_: &crate::filesystem::replacement::Occupant<'_>| Ok::<_, crate::filesystem::workspace::FsError>(());
    let candidate = dir.area().create().unwrap();
    let stage = staged(&candidate, "x.png", "new x");
    let replaced = operation
        .replace(
            &dir,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || Flow::Continue,
        )
        .unwrap();
    assert!(matches!(
        replaced.outcome,
        Replacement::Published {
            incumbent: Some(_),
            ..
        }
    ));

    // Stopped after the capture and before publication: the capture stays
    // applied, and the candidate stage is kept with its location recorded.
    let candidate = dir.area().create().unwrap();
    let candidate_name = candidate.name().to_owned();
    let stage = staged(&candidate, "y.png", "new y");
    let stopped = operation
        .replace(
            &dir,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            continue_for(1),
        )
        .unwrap();
    assert!(matches!(
        stopped.outcome,
        Replacement::CapturedUnpublished { error: None, .. }
    ));

    // An ordered plan stopped after its first hop keeps that hop.
    let hops = [
        Hop {
            kind: EntryKind::File,
            source: "m/a.txt".to_owned(),
            destination: "m/t.txt".to_owned(),
        },
        Hop {
            kind: EntryKind::File,
            source: "m/t.txt".to_owned(),
            destination: "m/final.txt".to_owned(),
        },
    ];
    // A plan that does not match the recorded items is refused unattempted.
    assert!(matches!(
        operation.move_ordered(&hops[1..], || Flow::Continue),
        Err(DurableError::Refused(_))
    ));
    let moved = operation.move_ordered(&hops, continue_for(1)).unwrap();
    let Ok(OrderedMoves {
        completed, ending, ..
    }) = &moved.outcome
    else {
        panic!("the plan passed its preflight");
    };
    assert_eq!(
        (completed.len(), matches!(ending, Ending::Stopped)),
        (1, true)
    );

    // A stop at the publication's final boundary hands the stage back
    // unpublished.
    let unpublished = operation
        .publish_unless_stopped(
            &dir,
            dir.workspace(),
            staged(dir.workspace(), "stopped.png", "stopped"),
            || Flow::Stop,
        )
        .unwrap();
    assert!(matches!(unpublished.outcome, Ok(Publication::Stopped(_))));
    assert!(unpublished.recorded.is_ok());

    let finished = operation.finish().unwrap();
    assert_eq!(finished.phase, Phase::Registering);
    assert_eq!(finished.after_registration, Phase::Attention);
    let request = finished.registration.unwrap();
    assert_eq!(request.round, 1);
    drop((published, copied, replaced, stopped, moved, unpublished));

    use ItemState::{Applied as A, NotApplied as N};
    let items = store.items(&id(1)).unwrap();
    assert_eq!(states(&store, 1), [A, A, A, A, A, N, A, N, N, N]);
    // The incumbent of the unpublished replacement is withheld from the
    // round until its replacement is applied; everything else applied is in.
    let rounds: Vec<Option<u32>> = items.iter().map(|i| i.registered_round).collect();
    let r = Some(1u32);
    assert_eq!(rounds, [r, r, r, r, None, None, r, None, None, None]);
    assert!(items[2].retained_slot.is_some() && items[4].retained_slot.is_some());
    assert_eq!(items[4].retained_kind, Some(RetainedKind::File));
    assert_eq!(
        items[5].stage_name.as_deref(),
        Some(format!("{candidate_name}/y.png").as_str())
    );
    assert_eq!(items[5].stage_length, Some(5));
    assert!(items[5].pending, "the kept candidate stays protected");
    assert_eq!(items[7].detail.as_deref(), Some("stopped before this hop"));
    assert_eq!(items[8].detail.as_deref(), Some("stopped before publication"));
    assert_eq!(items[9].detail.as_deref(), Some(NOT_ATTEMPTED));
    assert!(!items[9].pending && !items[8].pending && !items[7].pending);
    assert!(items[..5].iter().all(|i| i.pending) && items[6].pending);
    assert_eq!(
        items[1].registration_context.as_deref(),
        Some(r#"{"path":"out/copy.txt"}"#)
    );

    assert_eq!(fx.read("out/a.png").as_deref(), Some("new a"));
    assert_eq!(fx.read("out/copy.txt").as_deref(), Some("copied"));
    assert_eq!(fx.read("orig/x.png").as_deref(), Some("new x"));
    assert!(fx.read("orig/y.png").is_none(), "the captured incumbent");
    assert_eq!(fx.read("m/t.txt").as_deref(), Some("moved"));
    assert!(fx.read("m/a.txt").is_none() && fx.read("m/final.txt").is_none());
    assert!(fx.read("out/never.png").is_none() && fx.read("out/stopped.png").is_none());
    let captured_y = fx
        .operation_dir(1)
        .join(items[4].retained_slot.as_ref().unwrap())
        .join("y.png");
    assert_eq!(std::fs::read_to_string(captured_y).unwrap(), "old y");

    // The issued round is fixed: a member's physical state cannot change,
    // and no further round is issued before its receipt.
    let mut changed = not_applied("rewritten".to_owned());
    changed.state = ItemState::Uncertain;
    assert!(matches!(
        store.write(|w| w.record_item(&id(1), 0, &changed)),
        Err(PersistenceError::Conflict(_))
    ));
    assert!(store.write(|w| w.issue_registration(&id(1))).is_err());
    assert_eq!(states(&store, 1)[0], A);
    drop(dir);
}

#[test]
fn preserves_uncertain_outcomes_and_interruption_boundaries() {
    let fx = Fixture::new();
    fx.file("u/p.png", "old p");
    fx.file("u/q.png", "old q");
    fx.file("m/a.txt", "a");
    fx.file("out/keep.txt", "");
    let scope = fx.scope();
    let mut store = fx.store();
    use Status::{NotAttempted as Unstarted, PossiblyIssued as Maybe};

    // Interrupted after the first item, once the movement plan after it was
    // admitted: its hops may all have been issued by one in-flight plan; the
    // publication after them was never admitted, so never attempted.
    {
        let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
        let mut operation = prepared
            .begin(vec![
                intent(Effect::Publish, "out/1.png", None),
                intent(Effect::Move, "m/t.txt", Some("m/a.txt")),
                intent(Effect::Move, "m/b.txt", Some("m/t.txt")),
                intent(Effect::Publish, "out/2.png", None),
            ])
            .unwrap();
        let stage = staged(dir.workspace(), "1.png", "one");
        assert!(
            operation
                .publish(&dir, dir.workspace(), stage)
                .unwrap()
                .recorded
                .is_ok()
        );
        operation.admit_next(2);
    }
    let items = store.items(&id(1)).unwrap();
    assert_eq!(
        statuses(Phase::Executing, &items),
        [Status::Applied, Maybe, Maybe, Unstarted]
    );
    // Interrupted before any call was admitted: the recorded plan alone is
    // never taken as issued.
    {
        let (prepared, _dir) = prepare_unsupervised(&mut store, &scope, spec(2), BYTES).unwrap();
        prepared
            .begin(vec![
                intent(Effect::Capture, "w/p.png", None),
                intent(Effect::Replace, "w/p.png", None),
                intent(Effect::Publish, "out/3.png", None),
            ])
            .unwrap();
    }
    let items = store.items(&id(2)).unwrap();
    assert!(items.iter().all(|item| !item.pending), "a plan protects nothing");
    assert_eq!(
        statuses(Phase::Executing, &items),
        [Unstarted, Unstarted, Unstarted]
    );
    // A record written before admission existed has every planned item
    // pending, and keeps its conservative classification by execution
    // order: a capture and its replacement are one call that may have been
    // issued; later items were never attempted.
    Connection::open(&fx.db)
        .unwrap()
        .execute(
            "UPDATE native_operation_items SET pending = 1 WHERE operation_id = ?1",
            [id(2).as_str()],
        )
        .unwrap();
    let items = store.items(&id(2)).unwrap();
    assert_eq!(
        statuses(Phase::Executing, &items),
        [Maybe, Maybe, Unstarted]
    );

    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(3), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Capture, "u/p.png", None),
            intent(Effect::Replace, "u/p.png", None),
            intent(Effect::Capture, "u/q.png", None),
            intent(Effect::Publish, "u/r.png", None),
            intent(Effect::Publish, "u/s.png", None),
        ])
        .unwrap();

    // The name taken by the candidate's own stage after publication's
    // lookup, as a replayed link whose first attempt succeeded leaves it,
    // makes the issued link fail with EEXIST: uncertain, with the captured
    // incumbent still applied and the candidate kept.
    let candidate = dir.area().create().unwrap();
    let candidate_name = candidate.name().to_owned();
    let stage = staged(&candidate, "p.png", "new p");
    let staged_at = candidate.location().join(stage.name());
    let decisions = Cell::new(0);
    let occupant = fx.root_path.join("u/p.png");
    let authorized = |_: &crate::filesystem::replacement::Occupant<'_>| Ok::<_, crate::filesystem::workspace::FsError>(());
    let replaced = operation
        .replace(
            &dir,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || {
                decisions.set(decisions.get() + 1);
                if decisions.get() == 2 {
                    std::fs::hard_link(&staged_at, &occupant).unwrap();
                }
                Flow::Continue
            },
        )
        .unwrap();
    assert!(matches!(
        &replaced.outcome,
        Replacement::Uncertain {
            phase: replacement::Phase::Publication,
            ..
        }
    ));

    // An occupied slot makes the issued capture rename fail with EEXIST: an
    // uncertain capture whose retained entry is unsettled.
    let operation_dir = fx.operation_dir(3);
    let captured = operation
        .capture(&dir, EntryKind::File, || {
            occupy_new_slot(&operation_dir, "q.png");
            Flow::Continue
        })
        .unwrap();
    let Capture::Uncertain { retained, .. } = &captured.outcome else {
        panic!("the capture rename was issued and failed");
    };
    assert!(!retained.settled());

    // A database replaced after the publication's admission: the
    // publication is issued, its record fails, and nothing is compensated or
    // issued afterwards.
    let stage = staged(dir.workspace(), "r.png", "r");
    let unrecorded = operation
        .publish_unless_stopped(&dir, dir.workspace(), stage, || {
            fx.rotate_generation();
            Flow::Continue
        })
        .unwrap();
    assert!(matches!(unrecorded.outcome, Ok(Publication::Published(_))));
    assert!(matches!(
        unrecorded.recorded,
        Err(PersistenceError::GenerationMismatch)
    ));
    let stage = staged(dir.workspace(), "s.png", "s");
    assert!(matches!(
        operation.publish(&dir, dir.workspace(), stage),
        Err(DurableError::Refused(_))
    ));
    assert!(matches!(operation.finish(), Err(DurableError::Refused(_))));
    drop((replaced, captured, unrecorded));

    let items = store.items(&id(3)).unwrap();
    use ItemState::{Applied as A, Uncertain as U};
    assert_eq!(
        items.iter().map(|i| i.state).collect::<Vec<_>>(),
        [A, U, U, ItemState::Planned, ItemState::Planned]
    );
    assert_eq!(
        statuses(Phase::Executing, &items),
        [
            Status::Applied,
            Status::Uncertain,
            Status::Uncertain,
            Maybe,
            Unstarted
        ]
    );
    assert_eq!(
        items[1].stage_name.as_deref(),
        Some(format!("{candidate_name}/p.png").as_str())
    );
    assert!(items[1].detail.as_deref().unwrap().contains("unknown"));
    assert!(items[2].retained_slot.is_some() && items[2].pending);
    assert_eq!(fx.read("u/p.png").as_deref(), Some("new p"));
    assert_eq!(fx.read("u/q.png").as_deref(), Some("old q"));
    assert_eq!(fx.read("u/r.png").as_deref(), Some("r"), "not compensated");
    assert!(
        fx.read("u/s.png").is_none(),
        "nothing issued after the failure"
    );
    assert_eq!(
        std::fs::read_to_string(operation_dir.join(&candidate_name).join("p.png")).unwrap(),
        "new p"
    );
    drop(dir);
}

#[test]
fn reattaches_only_recorded_retained_capabilities_after_restart() {
    let fx = Fixture::new();
    fx.file("r/keep.txt", "keep");
    fx.file("r/odd.txt", "odd");
    fx.file("r/dir/inner.txt", "inner");
    {
        let scope = fx.scope();
        let mut store = fx.store();
        let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
        let mut operation = prepared
            .begin(vec![
                intent(Effect::Capture, "r/keep.txt", None),
                intent(Effect::Capture, "r/odd.txt", None),
                intent(Effect::Capture, "r/dir", None),
            ])
            .unwrap();
        let operation_dir = fx.operation_dir(1);
        let kept = operation.capture(&dir, EntryKind::File, || Flow::Continue);
        let odd = operation.capture(&dir, EntryKind::File, || {
            occupy_new_slot(&operation_dir, "odd.txt");
            Flow::Continue
        });
        let tree = operation.capture(&dir, EntryKind::Directory, || Flow::Continue);
        assert!(matches!(odd.unwrap().outcome, Capture::Uncertain { .. }));
        assert!(matches!(kept.unwrap().outcome, Capture::Captured(_)));
        assert!(matches!(tree.unwrap().outcome, Capture::Captured(_)));
        assert_eq!(
            operation.finish().unwrap().after_registration,
            Phase::Attention
        );
        // A slot no record names, as an interrupted capture could leave.
        std::fs::create_dir(operation_dir.join("work-unrecorded")).unwrap();
        std::fs::write(operation_dir.join("work-unrecorded/stray.txt"), "stray").unwrap();
        store.close().unwrap();
    }

    // After the restart, authority comes from the records alone.
    let scope = fx.scope();
    let store = fx.store();
    let record = store.operation(&id(1)).unwrap().unwrap();
    let items = store.items(&id(1)).unwrap();
    let mut restored = OperationRecord {
        generation: ROTATED.to_owned(),
        ..store.operation(&id(1)).unwrap().unwrap()
    };
    assert!(matches!(
        reopen_operation(&scope, GENERATION, &restored, BYTES),
        Err(DurableError::Refused(_))
    ));
    restored.generation = GENERATION.to_owned();
    restored.private_dir = "elsewhere".to_owned();
    assert!(matches!(
        reopen_operation(&scope, GENERATION, &restored, BYTES),
        Err(DurableError::Refused(_))
    ));
    let dir = reopen_operation(&scope, GENERATION, &record, BYTES).unwrap();

    // A settled capture is restored by the shared restoration.
    let keep = reattach(&dir, &items[0]).unwrap();
    assert!(keep.settled());
    assert!(matches!(
        keep.restore(dir.scope().root(), "r/keep.txt", || Flow::Continue),
        Restoration::Restored { cleanup: None, .. }
    ));
    assert_eq!(fx.read("r/keep.txt").as_deref(), Some("keep"));

    // An uncertain capture reattaches unsettled, whatever its slot holds:
    // neither restoration nor disposal is authorized, and nothing moves.
    let odd = reattach(&dir, &items[1]).unwrap();
    assert!(!odd.settled());
    let Restoration::Refused { error, retained } =
        odd.restore(dir.scope().root(), "r/odd-restored.txt", || Flow::Continue)
    else {
        panic!("an unsettled entry is not restored");
    };
    assert_eq!(error.kind, FsErrorKind::Uncertain);
    let Disposal::Kept {
        removal:
            crate::filesystem::removal::Removal {
                removed: 0,
                outcome: Outcome::Failed(error),
            },
        ..
    } = retained.dispose(DisposalMode::File, || Flow::Continue)
    else {
        panic!("an unsettled entry is not disposed of");
    };
    assert_eq!(error.kind, FsErrorKind::Uncertain);
    let odd_slot = fx
        .operation_dir(1)
        .join(items[1].retained_slot.as_ref().unwrap());
    assert_eq!(
        std::fs::read_to_string(odd_slot.join("odd.txt")).unwrap(),
        "occupant"
    );
    assert_eq!(fx.read("r/odd.txt").as_deref(), Some("odd"));
    assert!(fx.read("r/odd-restored.txt").is_none());

    // The recorded kind bounds disposal: a directory capture is not disposed
    // of as a file, and only the authorized tree disposal removes it.
    let tree = reattach(&dir, &items[2]).unwrap();
    let Disposal::Kept { retained, .. } = tree.dispose(DisposalMode::File, || Flow::Continue)
    else {
        panic!("a file disposal does not apply to a captured directory");
    };
    assert!(matches!(
        retained.dispose(DisposalMode::Tree, || Flow::Continue),
        Disposal::Disposed {
            removed: 2,
            cleanup: None
        }
    ));

    // Items that record no completed or uncertain capture retain nothing.
    let mut forged = store.items(&id(1)).unwrap().remove(0);
    forged.state = ItemState::NotApplied;
    assert!(matches!(
        reattach(&dir, &forged),
        Err(DurableError::Refused(_))
    ));
    forged.state = ItemState::Applied;
    forged.effect = Effect::Publish;
    assert!(matches!(
        reattach(&dir, &forged),
        Err(DurableError::Refused(_))
    ));

    // The unrecorded slot is neither adopted nor removed.
    assert_eq!(
        std::fs::read_to_string(fx.operation_dir(1).join("work-unrecorded/stray.txt")).unwrap(),
        "stray"
    );
    assert!(fx.operation_dir(1).is_dir());
    drop(dir);
}

fn not_admitted(error: &FsError) -> bool {
    error.kind == FsErrorKind::NotAdmitted
}

/// A recorded plan protects nothing; each call's items are protected only
/// once admitted. An entry another operation holds captured, or an ancestor
/// of it, is refused precisely while its sibling and independent effects of
/// the same batch go on; the capture's replacement group protects its path
/// across the window in which it is physically free.
#[test]
fn admission_protects_only_imminent_effects_and_refuses_only_incompatible_ones() {
    let fx = Fixture::new();
    fx.file("art/p.png", "old p");
    fx.file("art/keep.txt", "keep");
    let scope = fx.scope();
    let (mut first, mut second) = (fx.store(), fx.store());
    let reader = fx.store();
    let pending = || reader.pending(Some(7), "projects").unwrap();

    let (prepared, dir_b) = prepare_unsupervised(&mut second, &scope, spec(2), BYTES).unwrap();
    let mut other = prepared
        .begin(vec![
            intent(Effect::Publish, "art/p.png", None),
            intent(Effect::Publish, "art/2.png", None),
            intent(Effect::Capture, "art", None),
            intent(Effect::Publish, "art/3.png", None),
        ])
        .unwrap();
    assert!(pending().is_empty(), "a recorded plan reserves nothing");

    // While the replacement's capture has moved the incumbent away and its
    // publication is not yet issued, the path is free on storage but held by
    // the admitted group: another operation's publication there is refused
    // with nothing attempted and its stage handed back.
    let (prepared, dir_a) = prepare_unsupervised(&mut first, &scope, spec(1), BYTES).unwrap();
    let mut replacing = prepared
        .begin(vec![
            intent(Effect::Capture, "art/p.png", None),
            intent(Effect::Replace, "art/p.png", None),
        ])
        .unwrap();
    let candidate = dir_a.area().create().unwrap();
    let stage = staged(&candidate, "p.png", "new p");
    let decisions = Cell::new(0);
    let authorized = |_: &crate::filesystem::replacement::Occupant<'_>| Ok::<_, crate::filesystem::workspace::FsError>(());
    let replaced = replacing
        .replace(
            &dir_a,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || {
                decisions.set(decisions.get() + 1);
                if decisions.get() == 2 {
                    assert!(fx.read("art/p.png").is_none(), "captured, not yet published");
                    let stage = staged(dir_b.workspace(), "p.png", "foreign p");
                    let executed = other.publish(&dir_b, dir_b.workspace(), stage).unwrap();
                    executed.recorded.unwrap();
                    let Err(Unpublished { error, stage: Some(stage) }) = executed.outcome else {
                        panic!("refused before anything was attempted");
                    };
                    assert!(not_admitted(&error), "{error}");
                    assert!(error.to_string().contains(id(1).as_str()), "{error}");
                    dir_b.workspace().discard(stage).unwrap();
                }
                Flow::Continue
            },
        )
        .unwrap();
    let Executed { outcome: replaced, recorded } = replaced;
    recorded.unwrap();
    assert!(matches!(replaced, Replacement::Published { .. }));
    assert_eq!(fx.read("art/p.png").as_deref(), Some("new p"));

    // An independent sibling of the same batch goes on and is published.
    let stage = staged(dir_b.workspace(), "2.png", "two");
    let executed = other.publish(&dir_b, dir_b.workspace(), stage).unwrap();
    executed.recorded.unwrap();
    assert!(executed.outcome.is_ok());
    // Capturing an ancestor of entries another operation still needs is
    // refused, and the batch goes on after it.
    let executed = other
        .capture(&dir_b, EntryKind::Directory, || Flow::Continue)
        .unwrap();
    let Executed { outcome, recorded } = executed;
    recorded.unwrap();
    let Capture::Refused { error, .. } = &outcome else {
        panic!("the ancestor capture is not admitted");
    };
    assert!(not_admitted(error), "{error}");
    drop(outcome);
    let stage = staged(dir_b.workspace(), "3.png", "three");
    assert!(
        other
            .publish(&dir_b, dir_b.workspace(), stage)
            .unwrap()
            .outcome
            .is_ok()
    );
    drop(replaced);
    other.finish().unwrap();
    replacing.finish().unwrap();
    use ItemState::{Applied as A, NotApplied as N};
    assert_eq!(states(&reader, 2), [N, A, N, A]);
    assert_eq!(states(&reader, 1), [A, A]);
    assert_eq!(
        (fx.read("art/2.png").as_deref(), fx.read("art/keep.txt").as_deref()),
        (Some("two"), Some("keep"))
    );
    // Only effects with outstanding obligations are protected: the
    // replacement group awaiting registration and the published siblings;
    // never the refused items.
    let mut held: Vec<(String, u32)> = pending()
        .into_iter()
        .map(|p| (p.operation_id.as_str().to_owned(), p.ordinal))
        .collect();
    held.sort();
    let (a, b) = (id(1).as_str().to_owned(), id(2).as_str().to_owned());
    assert_eq!(held, [(a.clone(), 0), (a, 1), (b.clone(), 1), (b, 3)]);
}

/// Another connection to the database that takes its writer once asked
/// ([`Writer::take`]), runs `during` in that transaction after `hold`, and
/// commits: the contention, or the change, a delayed recording meets.
struct Writer {
    take: mpsc::Sender<()>,
    taken: mpsc::Receiver<()>,
    asked: Cell<bool>,
}

impl Writer {
    fn new(
        db: &Path,
        hold: Duration,
        during: impl FnOnce(&Connection) + Send + 'static,
    ) -> Writer {
        let (take, asked) = mpsc::channel();
        let (took, taken) = mpsc::channel();
        let db = db.to_owned();
        std::thread::spawn(move || {
            let conn = Connection::open(db).unwrap();
            if asked.recv().is_err() {
                return;
            }
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            took.send(()).unwrap();
            std::thread::sleep(hold);
            during(&conn);
            conn.execute_batch("COMMIT").unwrap();
        });
        Writer {
            take,
            taken,
            asked: Cell::new(false),
        }
    }

    /// Has the writer taken, once, and returns when it holds it.
    fn take(&self) {
        if !self.asked.replace(true) {
            self.take.send(()).unwrap();
            self.taken.recv().unwrap();
        }
    }
}

/// `(state, pending)` of item `ordinal` of operation `n`, read by `conn`.
fn item_state(conn: &Connection, n: u8, ordinal: u32) -> (String, bool) {
    conn.query_row(
        "SELECT state, pending FROM native_operation_items
         WHERE operation_id = ?1 AND ordinal = ?2",
        rusqlite::params![id(n).as_str(), ordinal],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

#[test]
fn contention_delays_a_published_outcome_until_it_is_recorded_once() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    store.set_busy_timeout(Duration::from_millis(20));
    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Publish, "out/b.png", None),
        ])
        .unwrap();
    // Another writer takes the database once the publication is admitted,
    // right before its link, and keeps it well past the busy timeout. While
    // it waits, the item is still admitted and protected, not recorded.
    let (seen_tx, seen) = mpsc::channel();
    let hold = Duration::from_millis(600);
    let writer = Writer::new(&fx.db, hold, move |conn| {
        seen_tx.send(item_state(conn, 1, 0)).unwrap();
    });
    let started = Instant::now();
    let stage = staged(dir.workspace(), "a.png", "new a");
    let published = operation
        .publish_unless_stopped(&dir, dir.workspace(), stage, || {
            writer.take();
            Flow::Continue
        })
        .unwrap();
    // One call issued the link once; only its recording was attempted again.
    assert!(started.elapsed() >= hold, "the recording waited for the writer");
    assert!(matches!(published.outcome, Ok(publish::Publication::Published(_))));
    assert!(published.recorded.is_ok(), "{:?}", published.recorded);
    assert_eq!(seen.recv().unwrap(), ("planned".to_owned(), true));
    assert_eq!(fx.read("out/a.png").as_deref(), Some("new a"));

    // The operation goes on as if nothing had waited.
    let next = operation
        .publish(&dir, dir.workspace(), staged(dir.workspace(), "b.png", "new b"))
        .unwrap();
    assert!(next.outcome.is_ok() && next.recorded.is_ok());
    let finished = operation.finish().unwrap();
    assert_eq!(finished.phase, Phase::Registering);
    assert_eq!(finished.registration.unwrap().round, 1);
    let items = store.items(&id(1)).unwrap();
    assert!(items.iter().all(|item| item.state == ItemState::Applied && item.pending));
    assert!(items.iter().all(|item| item.registered_round == Some(1)));
}

#[test]
fn delayed_settlements_leave_every_execution_slot_to_unrelated_work() {
    use crate::jobs::{Engine, Limits, Work};
    use std::sync::{Arc, Mutex};

    let fx = Arc::new(Fixture::new());
    let engine = Engine::new(Limits {
        execution_threads: 2,
        waiting_jobs: 16,
        retained_terminal: 100,
        terminal_retention: Duration::from_secs(300),
        codec_slots: 1,
        specification_bytes: 0,
        affected_paths: 0,
        result_slots: 0,
    })
    .unwrap();
    // The first publication takes the database's writer for a while,
    // longer than any job here needs otherwise.
    let (released_tx, released) = mpsc::channel();
    let writer = Arc::new(Mutex::new(Writer::new(&fx.db, Duration::from_millis(1500), move |_| {
        released_tx.send(Instant::now()).unwrap();
    })));
    // Two durable jobs of different projects, one per execution slot: each
    // publishes one output once both are admitted, then meets the held
    // writer in its recording and waits for it.
    let (done_tx, done) = mpsc::channel();
    let admitted = Arc::new(std::sync::Barrier::new(2));
    for n in 1..=2u8 {
        let (fx, writer, done_tx) = (Arc::clone(&fx), Arc::clone(&writer), done_tx.clone());
        let admitted = Arc::clone(&admitted);
        let body = move |execution: &crate::jobs::Execution| {
            let scope = fx.scope();
            let mut store = fx.store();
            let owned = execution.own(store.generation(), id(n).as_str()).unwrap();
            let (prepared, dir) = prepare(&mut store, &scope, spec(n), BYTES, &owned).unwrap();
            let path = format!("out/{n}.png");
            let mut operation =
                prepared.begin(vec![intent(Effect::Publish, &path, None)]).unwrap();
            // Only the held writer, not the other job's brief writes, should
            // outlast the busy timeout.
            operation.store().set_busy_timeout(Duration::from_millis(100));
            let stage = staged(dir.workspace(), "s.png", "new");
            let waited = Cell::new(false);
            let published = operation
                .publish_unless_stopped(&dir, dir.workspace(), stage, || {
                    if !waited.replace(true) {
                        admitted.wait();
                        writer.lock().unwrap().take();
                    }
                    Flow::Continue
                })
                .unwrap();
            let finished = operation.finish().map(|finished| finished.phase);
            done_tx
                .send((n, published.outcome.is_ok(), published.recorded.is_ok(), finished.ok()))
                .unwrap();
            Ok(())
        };
        engine
            .submit(u64::from(n), &format!("project-{n}"), Work::Test(Box::new(body)))
            .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while engine.parking().0 < 2 {
        assert!(Instant::now() < deadline, "both durable jobs wait parked");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Under the previous behavior both slots were held by those waits. An
    // unrelated job that needs no writer now runs to completion while the
    // writer is still held.
    let (ran_tx, ran) = mpsc::channel();
    let unrelated = engine
        .submit(
            3,
            "project-3",
            Work::Test(Box::new(move |_| {
                ran_tx.send(Instant::now()).unwrap();
                Ok(())
            })),
        )
        .unwrap()
        .id;
    let ran_at = ran.recv_timeout(Duration::from_secs(10)).unwrap();
    let released_at = released.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(ran_at < released_at, "the unrelated job ran while the writer was held");

    // Once the writer is released both settle by themselves, each effect
    // issued once and recorded.
    let mut results: Vec<_> = (0..2)
        .map(|_| done.recv_timeout(Duration::from_secs(10)).unwrap())
        .collect();
    results.sort_by_key(|result| result.0);
    assert_eq!(
        results,
        [(1, true, true, Some(Phase::Registering)), (2, true, true, Some(Phase::Registering))]
    );
    assert!(matches!(
        engine.status(unrelated).unwrap().state,
        crate::jobs::JobState::Succeeded
    ));
    assert!(engine.join().settled());
    let store = fx.store();
    for n in 1..=2u8 {
        assert_eq!(states(&store, n), [ItemState::Applied]);
        assert_eq!(fx.read(&format!("out/{n}.png")).as_deref(), Some("new"));
    }
}

#[test]
fn a_lost_confirmation_is_recognized_rather_than_repeated() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Publish, "out/b.png", None),
        ])
        .unwrap();

    // The admission commits, its confirmation is lost: the replay finds the
    // item admitted and the publication goes on, once.
    operation.store().lose_confirmations(&[true]);
    let first = operation
        .publish(&dir, dir.workspace(), staged(dir.workspace(), "a.png", "new a"))
        .unwrap();
    assert!(matches!(first.outcome, Ok(_)), "admitted after the replay");
    assert!(first.recorded.is_ok(), "{:?}", first.recorded);

    // The outcome's recording commits, its confirmation is lost: the replay
    // recognizes the recorded outcome and changes nothing.
    operation.store().lose_confirmations(&[false, true]);
    let second = operation
        .publish(&dir, dir.workspace(), staged(dir.workspace(), "b.png", "new b"))
        .unwrap();
    assert!(second.outcome.is_ok());
    assert!(second.recorded.is_ok(), "{:?}", second.recorded);

    // The intent's completion commits, its confirmation is lost: the replay
    // returns the round that transaction issued, not a second one.
    operation.store().lose_confirmations(&[true]);
    let finished = operation.finish().unwrap();
    let request = finished.registration.unwrap();
    let record = store.operation(&id(1)).unwrap().unwrap();
    assert_eq!(record.phase, Phase::Registering);
    assert_eq!((request.round, Some(request.permit_token)), (1, record.permit_token));
    assert_eq!(states(&store, 1), [ItemState::Applied, ItemState::Applied]);
    assert_eq!(fx.read("out/a.png").as_deref(), Some("new a"));
    assert_eq!(fx.read("out/b.png").as_deref(), Some("new b"));
}

#[test]
fn a_delayed_outcome_never_crosses_a_generation_or_overwrites_an_outcome() {
    // The database's generation rotates while the recording waits: the
    // outcome is never recorded against it, and the job keeps it while its
    // record stays admitted and protected for recovery.
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    store.set_busy_timeout(Duration::from_millis(20));
    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![intent(Effect::Publish, "out/a.png", None)])
        .unwrap();
    let writer = Writer::new(&fx.db, Duration::from_millis(200), |conn| {
        conn.execute(
            "UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'",
            [ROTATED],
        )
        .unwrap();
    });
    let stage = staged(dir.workspace(), "a.png", "new a");
    let published = operation
        .publish_unless_stopped(&dir, dir.workspace(), stage, || {
            writer.take();
            Flow::Continue
        })
        .unwrap();
    assert!(matches!(published.outcome, Ok(publish::Publication::Published(_))));
    assert!(matches!(published.recorded, Err(PersistenceError::GenerationMismatch)));
    assert_eq!(fx.read("out/a.png").as_deref(), Some("new a"));
    assert!(refused(operation.finish()), "a halted operation issues nothing further");
    let conn = Connection::open(&fx.db).unwrap();
    assert_eq!(item_state(&conn, 1, 0), ("planned".to_owned(), true));

    // An outcome another authority established in the meantime is refused,
    // never overwritten.
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    store.set_busy_timeout(Duration::from_millis(20));
    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(2), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![intent(Effect::Publish, "out/a.png", None)])
        .unwrap();
    let writer = Writer::new(&fx.db, Duration::from_millis(200), |conn| {
        conn.execute(
            "UPDATE native_operation_items SET state = 'uncertain' WHERE operation_id = ?1",
            [id(2).as_str()],
        )
        .unwrap();
    });
    let stage = staged(dir.workspace(), "a.png", "new a");
    let published = operation
        .publish_unless_stopped(&dir, dir.workspace(), stage, || {
            writer.take();
            Flow::Continue
        })
        .unwrap();
    assert!(published.outcome.is_ok());
    assert!(matches!(published.recorded, Err(PersistenceError::Conflict(_))));
    assert_eq!(states(&store, 2), [ItemState::Uncertain]);
}

#[test]
fn an_interrupted_outcome_is_recovered_from_what_the_records_establish() {
    use crate::recovery::{Condition, recover};
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    store.set_busy_timeout(Duration::from_millis(20));
    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Publish, "out/b.png", None),
        ])
        .unwrap();
    // The first outcome waited for the database and was recorded.
    let writer = Writer::new(&fx.db, Duration::from_millis(200), |_| {});
    let stage = staged(dir.workspace(), "a.png", "new a");
    let published = operation
        .publish_unless_stopped(&dir, dir.workspace(), stage, || {
            writer.take();
            Flow::Continue
        })
        .unwrap();
    assert!(published.recorded.is_ok());
    // The worker ends while the second publication's outcome is known only
    // in memory: admitted, applied on storage, never recorded.
    operation.admit_next(1);
    fx.file("out/b.png", "new b");
    drop(operation);
    drop(dir);

    fn no_disposal(_: &OperationRecord, _: &ItemRecord) -> Option<DisposalMode> {
        None
    }
    let reports = recover(
        &mut store,
        &scope,
        BYTES,
        &no_disposal,
        &mut || Flow::Continue,
        &crate::jobs::Unsupervised,
    )
    .unwrap();
    let conditions = &reports[0].conditions;
    // What the records establish settles automatically: the recorded
    // publication's registration is due without any decision.
    assert!(
        conditions.iter().any(|c| matches!(c, Condition::RegistrationDue(r) if r.round == 1)),
        "{conditions:?}"
    );
    // What only memory knew stays genuinely uncertain: protected, its file
    // kept, nothing guessed or replayed.
    let items = store.items(&id(1)).unwrap();
    assert_eq!((items[0].state, items[0].registered_round), (ItemState::Applied, Some(1)));
    assert_eq!((items[1].state, items[1].pending), (ItemState::Uncertain, true));
    assert_eq!(fx.read("out/a.png").as_deref(), Some("new a"));
    assert_eq!(fx.read("out/b.png").as_deref(), Some("new b"));
}

/// An outcome as comparable values.
type Facts = (ItemState, Option<String>, Option<u64>, Option<String>, Option<RetainedKind>, bool, Option<String>);

fn facts_of(outcome: &ItemOutcome) -> Facts {
    (
        outcome.state,
        outcome.stage_name.clone(),
        outcome.stage_length,
        outcome.retained_slot.clone(),
        outcome.retained_kind,
        outcome.pending,
        outcome.detail.clone(),
    )
}

/// WP2-R1 F5 / E1-R1: the outcome storage of a call is reserved before it
/// is issued, and recording what the call returned writes only into it. The
/// recorded facts are exactly those the unreserved recording makes
/// (`checked_outcome`, `movement_outcomes`), and no text is reallocated: each
/// text that stays is the very buffer reserved before the call, so nothing
/// recording needs can fail to be allocated after the effect.
#[test]
fn reserved_outcome_storage_records_issued_calls_without_allocating() {
    let scratch = Scratch::new();
    let area_path = scratch.subdir("area");
    let area = WorkspaceArea::new(
        Dir::open_ambient_dir(&area_path, ambient_authority()).unwrap(),
        area_path,
        "slot",
        u64::MAX,
    );
    let root = ContainedRoot::open_ambient(&scratch.subdir("root")).unwrap();
    let present = scratch.path.join("root/present.bin");

    let reserved_buffers = |reserved: &Reserved| -> Vec<(*const u8, *const u8)> {
        reserved
            .outcomes
            .iter()
            .map(|slot| {
                (
                    slot.retained_slot.as_ref().unwrap().as_ptr(),
                    slot.detail.as_ref().unwrap().as_ptr(),
                )
            })
            .collect()
    };

    // Captured, absent and refused captures.
    let refuse = |_: &Stat| Err(FsError::new(FsErrorKind::Changed, "refused by the check"));
    let allow = |_: &Stat| Ok(());
    let checks: [(&str, &dyn Fn(&Stat) -> Result<(), FsError>); 3] =
        [("present.bin", &allow), ("absent.bin", &allow), ("present.bin", &refuse)];
    for (path, check) in checks {
        if !present.exists() {
            std::fs::write(&present, b"x").unwrap();
        }
        let checked = movement::capture_checked(&root, path, EntryKind::File, &area, check, || Flow::Continue);
        let reserved = Reserved::new(1);
        let before = reserved_buffers(&reserved);
        let recorded = reserved.capture(&checked);
        assert_eq!(recorded.len(), 1);
        assert_eq!(facts_of(&recorded[0]), facts_of(&checked_outcome(&checked)), "{path}");
        if let Some(slot) = &recorded[0].retained_slot {
            assert_eq!(slot.as_ptr(), before[0].0, "the slot name was written in place");
        }
        if let Some(detail) = &recorded[0].detail {
            assert_eq!(detail.as_ptr(), before[0].1, "the detail was written in place");
        }
    }

    // A refused plan, a completed one and one that fails at its second hop.
    std::fs::write(scratch.path.join("root/m1"), b"1").unwrap();
    let hop = |source: &str, destination: &str| movement::Hop {
        kind: EntryKind::File,
        source: source.to_owned(),
        destination: destination.to_owned(),
    };
    let plans = [
        vec![hop("../escape", "x"), hop("m1", "y")],
        vec![hop("m1", "m2")],
        vec![hop("m2", "m3"), hop("missing", "m4"), hop("m3", "m5")],
    ];
    for hops in plans {
        let moved = movement::move_ordered(&root, &hops, || Flow::Continue);
        let reserved = Reserved::new(hops.len());
        let before = reserved_buffers(&reserved);
        let recorded = reserved.movement(&moved, hops.len());
        let expected = movement_outcomes(&moved, hops.len());
        assert_eq!(recorded.len(), expected.len());
        for (index, (recorded, expected)) in recorded.iter().zip(&expected).enumerate() {
            assert_eq!(facts_of(recorded), facts_of(expected), "hop {index}");
            if let Some(detail) = &recorded.detail {
                assert_eq!(detail.as_ptr(), before[index].1, "hop {index}'s detail was written in place");
            }
        }
    }

    // A detail longer than its column is cut within the reserved buffer, as
    // `bounded` cuts it.
    let long = FsError::new(FsErrorKind::Io, "x".repeat(4 * MAX_DETAIL_BYTES));
    let checked = movement::Checked::Absent { error: long, cleanup: None };
    let recorded = Reserved::new(1).capture(&checked);
    let detail = recorded[0].detail.as_ref().unwrap();
    assert!(detail.len() <= MAX_DETAIL_BYTES && detail.ends_with("..."), "{}", detail.len());
    assert_eq!(facts_of(&recorded[0]), facts_of(&checked_outcome(&checked)));
}

/// What [`bounded`] makes of `text` at the limit `limit` instead of
/// [`MAX_DETAIL_BYTES`].
fn cut(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit.saturating_sub(3);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// `fragments` written through [`Within`] into a buffer of `limit` bytes,
/// which is never reallocated.
fn within(limit: usize, fragments: &[&str]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(limit);
    let (buffer, capacity) = (text.as_ptr(), text.capacity());
    let mut within = Within::new(&mut text, limit);
    for fragment in fragments {
        if within.write_str(fragment).is_err() {
            break;
        }
    }
    assert_eq!((text.as_ptr(), text.capacity()), (buffer, capacity), "never reallocated");
    text
}

/// E2-R1 F7: a reserved detail cut at its limit always ends with the cut's
/// marker, as `bounded` marks it, however its parts arrive: a part that ends
/// exactly at or just short of the limit, followed by another, cuts back
/// what was written to make room for the marker. Every split of texts with
/// multibyte characters, at every limit, gives exactly what `bounded` makes
/// of the whole: valid UTF-8 within the limit.
#[test]
fn a_reserved_detail_marks_every_cut_however_its_parts_arrive() {
    assert_eq!(within(10, &["1234567890", "x"]), "1234567...");
    assert_eq!(within(10, &["123456789", "ab"]), "1234567...");
    assert_eq!(within(10, &["12345678", "9", "ab"]), "1234567...");
    assert_eq!(within(10, &["12345", "67890"]), "1234567890");
    assert_eq!(within(10, &["12345", "67890", ""]), "1234567890");
    assert_eq!(within(10, &[]), "");
    assert_eq!(within(10, &["", ""]), "");
    for text in ["plain ascii detail", "déjà vu, ünïcödé ✓ 𝄞 end", "ééééé", "𝄞𝄞𝄞"] {
        let boundaries: Vec<usize> = (0..=text.len()).filter(|&i| text.is_char_boundary(i)).collect();
        for limit in 3..=text.len() + 2 {
            for &a in &boundaries {
                for &b in boundaries.iter().filter(|&&b| b >= a) {
                    let written = within(limit, &[&text[..a], &text[a..b], &text[b..]]);
                    assert_eq!(written, cut(text, limit), "{text:?} split at {a} and {b}, limit {limit}");
                    assert!(written.len() <= limit);
                }
            }
        }
    }
    let long = "é".repeat(MAX_DETAIL_BYTES);
    assert_eq!(within(MAX_DETAIL_BYTES, &[&long[..4], "", &long[4..]]), bounded(long.clone()));
}

/// E2C1 (AR-01, WP2-R1 F5): the outcomes a publication or a replacement
/// records are written into storage reserved before the call, exactly as the
/// unreserved recording makes them (`publication`, `replacement_outcomes`),
/// each text that stays in its very reserved buffer: a publication, a stop,
/// a refusal, an uncertain link, residue, a capture and its replacement, a
/// refused or stopped capture, a captured incumbent whose replacement was
/// stopped, a refused publication, uncertain captures and publications,
/// several cleanup parts and an oversized multibyte detail; a captured
/// incumbent whose publication an actual filesystem refusal ended, and
/// uncertain captures and publications holding a retained entry.
#[test]
fn reserved_outcome_storage_records_publications_and_replacements_without_allocating() {
    let scratch = Scratch::new();
    let area = |name: &str, prefix: &'static str| {
        let path = scratch.subdir(name);
        WorkspaceArea::new(Dir::open_ambient_dir(&path, ambient_authority()).unwrap(), path, prefix, u64::MAX)
    };
    let (work, retention) = (area("work", "work"), area("retention", "slot"));
    let root = ContainedRoot::open_ambient(&scratch.subdir("root")).unwrap();
    let at = |name: &str| scratch.path.join("root").join(name);
    let kept = || Kept::new("work-1-1/archive-0.cbz".to_owned(), 42).unwrap();
    let error = |kind: FsErrorKind, text: &str| FsError::new(kind, text);
    let oversized = "é".repeat(MAX_DETAIL_BYTES);
    let buffers = |reserved: &Reserved| -> Vec<[*const u8; 3]> {
        reserved
            .outcomes
            .iter()
            .map(|slot| {
                [
                    slot.stage_name.as_ref().unwrap().as_ptr(),
                    slot.retained_slot.as_ref().unwrap().as_ptr(),
                    slot.detail.as_ref().unwrap().as_ptr(),
                ]
            })
            .collect()
    };
    let check = |recorded: &[ItemOutcome], expected: &[ItemOutcome], before: &[[*const u8; 3]], what: &str| {
        assert_eq!(recorded.len(), expected.len(), "{what}");
        for (index, (recorded, expected)) in recorded.iter().zip(expected).enumerate() {
            assert_eq!(facts_of(recorded), facts_of(expected), "{what}: item {index}");
            let texts = [&recorded.stage_name, &recorded.retained_slot, &recorded.detail];
            for (text, buffer) in texts.into_iter().zip(before[index]) {
                if let Some(text) = text {
                    assert_eq!(text.as_ptr(), buffer, "{what}: item {index}'s text was written in place");
                }
            }
        }
    };

    let publications: Vec<(&str, Result<Publication, Unpublished>)> = {
        let workspace = work.create().unwrap();
        std::fs::write(at("occupied.bin"), b"x").unwrap();
        vec![
            ("published", workspace.publish_unless_stopped(staged(&workspace, "a", "a"), &root, "a.bin", || Flow::Continue)),
            ("stopped", workspace.publish_unless_stopped(staged(&workspace, "b", "b"), &root, "b.bin", || Flow::Stop)),
            ("occupied", workspace.publish_unless_stopped(staged(&workspace, "c", "c"), &root, "occupied.bin", || Flow::Continue)),
            ("uncertain", Err(Unpublished { error: error(FsErrorKind::Uncertain, "the outcome is unknown"), stage: None })),
            (
                "residue",
                Ok(Publication::Published(Published {
                    name: "d.bin".to_owned(),
                    len: 1,
                    residue: Some(error(FsErrorKind::Io, "the private name stays")),
                })),
            ),
            (
                "oversized",
                Err(Unpublished {
                    error: error(FsErrorKind::Io, &oversized),
                    stage: Some(staged(&workspace, "e", "e")),
                }),
            ),
        ]
    };
    assert!(matches!(publications[0].1, Ok(Publication::Published(_))));
    assert!(matches!(&publications[2].1, Err(Unpublished { error, stage: Some(_) }) if error.kind == FsErrorKind::Occupied));
    for (what, published) in &publications {
        let reserved = Reserved::new(1);
        let before = buffers(&reserved);
        let recorded = reserved.publication(published, &kept());
        check(&recorded, &[publication(published, kept())], &before, what);
    }

    let allow = |_: &replacement::Occupant<'_>| Ok(());
    let refuse = |_: &replacement::Occupant<'_>| Err(FsError::new(FsErrorKind::Changed, "not the recorded bytes"));
    let candidate = |content: &str| {
        let workspace = work.create().unwrap();
        let stage = staged(&workspace, "candidate", content);
        (workspace, stage)
    };
    let replace = |name: &str, authority: Authority<'_>, decide: &mut dyn FnMut() -> Flow| {
        std::fs::write(at(name), b"incumbent").unwrap();
        let (workspace, stage) = candidate("replacement");
        replacement::replace(workspace, stage, &root, name, authority, &retention, decide)
    };
    let present = at("stopped-after-capture.bin");
    // An occupant that takes the freed name once the incumbent is captured:
    // the publication's own lookup refuses it, an actual filesystem error
    // after the capture.
    let taken = at("taken-after-capture.bin");
    let captured = |name: &str| {
        std::fs::write(at(name), b"incumbent").unwrap();
        match movement::capture(&root, name, EntryKind::File, &retention, || Flow::Continue) {
            movement::Capture::Captured(retained) => retained,
            _ => panic!("{name} was not captured"),
        }
    };
    let replacements: Vec<(&str, Replacement<'_>)> = vec![
        ("replaced", replace("replaced.bin", Authority::IncumbentRequired(&allow), &mut || Flow::Continue)),
        ("capture refused", replace("refused.bin", Authority::IncumbentRequired(&refuse), &mut || Flow::Continue)),
        ("capture stopped", replace("stopped.bin", Authority::IncumbentRequired(&allow), &mut || Flow::Stop)),
        (
            "captured, then stopped",
            replace("stopped-after-capture.bin", Authority::IncumbentRequired(&allow), &mut || {
                if present.exists() { Flow::Continue } else { Flow::Stop }
            }),
        ),
        ("publication refused", replace("occupied-free.bin", Authority::FreeOnly, &mut || Flow::Continue)),
        (
            "uncertain capture",
            Replacement::Uncertain {
                phase: replacement::Phase::Capture,
                error: error(FsErrorKind::Uncertain, "the rename's outcome is unknown"),
                incumbent: None,
                candidate: PathBuf::from("work-1-1/archive-0.cbz"),
            },
        ),
        (
            "uncertain publication",
            Replacement::Uncertain {
                phase: replacement::Phase::Publication,
                error: error(FsErrorKind::Uncertain, "the link's outcome is unknown"),
                incumbent: None,
                candidate: PathBuf::from("work-1-1/archive-0.cbz"),
            },
        ),
        (
            "residue and cleanup",
            Replacement::Published {
                published: Published {
                    name: "f.bin".to_owned(),
                    len: 1,
                    residue: Some(error(FsErrorKind::Io, "the private name stays")),
                },
                incumbent: None,
                cleanup: vec![error(FsErrorKind::Io, "first"), error(FsErrorKind::Io, "second")],
            },
        ),
        (
            "oversized with cleanup",
            Replacement::Unchanged {
                phase: replacement::Phase::Publication,
                error: Some(error(FsErrorKind::Io, &oversized)),
                cleanup: vec![error(FsErrorKind::Io, "first"), error(FsErrorKind::Io, "second")],
            },
        ),
        (
            "captured, then refused",
            replace("taken-after-capture.bin", Authority::IncumbentRequired(&allow), &mut || {
                if !taken.exists() {
                    std::fs::write(&taken, b"another entry").unwrap();
                }
                Flow::Continue
            }),
        ),
        (
            "uncertain capture with its slot",
            Replacement::Uncertain {
                phase: replacement::Phase::Capture,
                error: error(FsErrorKind::Uncertain, "the rename's outcome is unknown"),
                incumbent: Some(captured("uncertain-capture.bin")),
                candidate: PathBuf::from("work-1-1/archive-0.cbz"),
            },
        ),
        (
            "uncertain publication of a captured incumbent",
            Replacement::Uncertain {
                phase: replacement::Phase::Publication,
                error: error(FsErrorKind::Uncertain, "the link's outcome is unknown"),
                incumbent: Some(captured("uncertain-publication.bin")),
                candidate: PathBuf::from("work-1-1/archive-0.cbz"),
            },
        ),
    ];
    assert!(
        matches!(&replacements[9].1, Replacement::CapturedUnpublished { error: Some(error), .. } if error.kind == FsErrorKind::Occupied),
        "the publication after the capture was refused by the occupant"
    );
    let shapes: Vec<&str> = replacements
        .iter()
        .map(|(_, replaced)| match replaced {
            Replacement::Unchanged { .. } => "unchanged",
            Replacement::Published { .. } => "published",
            Replacement::CapturedUnpublished { .. } => "captured",
            Replacement::Uncertain { .. } => "uncertain",
        })
        .collect();
    assert_eq!(
        shapes,
        [
            "published", "unchanged", "unchanged", "captured", "unchanged", "uncertain", "uncertain", "published",
            "unchanged", "captured", "uncertain", "uncertain"
        ]
    );
    for (what, replaced) in &replacements {
        let reserved = Reserved::new(2);
        let before = buffers(&reserved);
        let recorded = reserved.replacement(replaced, &kept());
        check(&recorded, &replacement_outcomes(replaced, kept()), &before, what);
    }
}

/// The shared completion records only a plan never admitted as never
/// attempted. While an item is admitted, and so possibly issued, with its
/// outcome unrecorded, completing the execution is refused as a conflict and
/// changes nothing: the item stays admitted and protected, the operation
/// executing, for its recording or recovery.
#[test]
fn a_completion_is_refused_while_an_admitted_item_is_unrecorded() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec(1), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Publish, "out/b.png", None),
        ])
        .unwrap();
    operation.admit_next(1);
    let refused = operation.finish().err().expect("the completion is refused");
    assert!(refused.to_string().contains("not recorded as never attempted"), "{refused}");
    drop(dir);
    let items: Vec<(ItemState, bool)> = store.items(&id(1)).unwrap().iter().map(|item| (item.state, item.pending)).collect();
    assert_eq!(items, [(ItemState::Planned, true), (ItemState::Planned, false)]);
    assert_eq!(store.operation(&id(1)).unwrap().unwrap().phase, Phase::Executing);
}

/// A registration context of exactly `bytes` bytes, two-byte characters
/// included, distinct for each `seed`.
fn context_of(seed: usize, bytes: usize) -> String {
    let mut text = format!(r#"{{"seed":{seed},"text":""#);
    while text.len() + 'é'.len_utf8() + 2 <= bytes {
        text.push('é');
    }
    while text.len() + 2 < bytes {
        text.push('x');
    }
    text.push_str("\"}");
    assert_eq!(text.len(), bytes);
    text
}

/// A generated operation's intent of `count` items: publications, captures
/// each followed by the replacement of the same path, and copies, each
/// output with a registration context of the largest supported size.
fn large_intent(count: usize) -> Vec<ItemSpec> {
    let output = |index: usize| Some(context_of(index, crate::generated::MAX_OUTPUT_CONTEXT_BYTES));
    (0..count)
        .map(|index| match index % 4 {
            0 => ItemSpec {
                effect: Effect::Publish,
                path: format!("out/{index}.zip"),
                source_path: None,
                registration_context: output(index),
            },
            1 => ItemSpec {
                effect: Effect::Capture,
                path: format!("keep/{index}.zip"),
                source_path: None,
                registration_context: Some(crate::generated::SUPERSEDED.to_owned()),
            },
            2 => ItemSpec {
                effect: Effect::Replace,
                path: format!("keep/{}.zip", index - 1),
                source_path: None,
                registration_context: output(index),
            },
            _ => ItemSpec {
                effect: Effect::Copy,
                path: format!("copy/{index}.zip"),
                source_path: Some(format!("source/{index}.zip")),
                registration_context: output(index),
            },
        })
        .collect()
}

fn copied(item: &ItemSpec) -> ItemSpec {
    ItemSpec {
        effect: item.effect,
        path: item.path.clone(),
        source_path: item.source_path.clone(),
        registration_context: item.registration_context.clone(),
    }
}

fn conflict<T: std::fmt::Debug>(result: Result<T, PersistenceError>) -> String {
    match result {
        Err(PersistenceError::Conflict(text)) => text,
        other => panic!("expected a conflict, found {other:?}"),
    }
}

/// D1: a preparation with the largest supported operation context and a
/// large intent are each recorded whole, every field byte for byte, and
/// recognized exactly when replayed after a lost confirmation. Any
/// difference, the last byte of a context included, is another operation
/// and refused, changing nothing; so is a record of another origin.
#[test]
fn a_large_preparation_and_intent_are_recorded_whole_and_replayed_exactly() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let canonical = context_of(0, crate::generated::MAX_OPERATION_CONTEXT_BYTES);
    let spec_with = |label: &str, context: Option<&str>| OperationSpec {
        id: id(1),
        label: label.to_owned(),
        registration_context: context.map(str::to_owned),
    };
    let large = spec_with("Archive", Some(&canonical));
    store.write(|w| record_preparation(w, &scope, &large)).unwrap();
    store.write(|w| record_preparation(w, &scope, &large)).unwrap();
    let prepared = store.operation(&id(1)).unwrap().unwrap();
    assert_eq!(prepared.phase, Phase::Preparing);
    assert_eq!(prepared.origin, Origin::Native);
    assert_eq!(prepared.registration_context.as_deref(), Some(canonical.as_str()));
    assert_eq!((prepared.project_id, prepared.root_label.as_str()), (Some(7), "projects"));
    assert_eq!(prepared.private_dir, private_dir(&id(1)));

    let mut last_byte = canonical.clone();
    last_byte.pop();
    last_byte.push(']');
    let shorter = context_of(0, crate::generated::MAX_OPERATION_CONTEXT_BYTES - 1);
    let other_scope = grant(Some(8), "projects", &fx.root_path, &fx.native_path);
    let other_root = grant(Some(7), "exports", &fx.root_path, &fx.native_path);
    let different = [
        (spec_with("Archive", Some(&last_byte)), &scope),
        (spec_with("Archive", Some(&shorter)), &scope),
        (spec_with("Archive", None), &scope),
        (spec_with("Watermark", Some(&canonical)), &scope),
        (spec_with("Archive", Some(&canonical)), &other_scope),
        (spec_with("Archive", Some(&canonical)), &other_root),
    ];
    for (spec, scope) in &different {
        let refused = conflict(store.write(|w| record_preparation(w, scope, spec)));
        assert!(refused.contains("as another preparation"), "{refused}");
    }
    assert_eq!(store.operation(&id(1)).unwrap().unwrap(), prepared);

    // An adopted legacy record of the same identity and fields is not this
    // native preparation.
    store
        .write(|w| {
            w.adopt_legacy_operation(
                &NewOperation {
                    id: id(2),
                    label: "Archive".to_owned(),
                    project_id: Some(7),
                    root_label: "projects".to_owned(),
                    private_dir: private_dir(&id(2)),
                    registration_context: None,
                },
                r#"{"legacy":true}"#,
            )
        })
        .unwrap();
    let legacy = OperationSpec {
        id: id(2),
        label: "Archive".to_owned(),
        registration_context: None,
    };
    conflict(store.write(|w| record_preparation(w, &scope, &legacy)));
    // Nor does it take a plan: only its adoption adds items.
    let refused = conflict(store.write(|w| record_intent(w, &id(2), &[intent(Effect::Publish, "a", None)])));
    assert!(refused.contains("adopted legacy record"), "{refused}");
    assert!(store.items(&id(2)).unwrap().is_empty());

    let items = large_intent(400);
    store.write(|w| record_intent(w, &id(1), &items)).unwrap();
    let recorded = store.items(&id(1)).unwrap();
    assert_eq!(recorded.len(), items.len());
    for (ordinal, (stored, item)) in (0u32..).zip(recorded.iter().zip(&items)) {
        assert_eq!(stored.ordinal, ordinal);
        assert_eq!(stored.effect, item.effect);
        assert_eq!(stored.path, item.path);
        assert_eq!(stored.source_path, item.source_path);
        assert_eq!(stored.registration_context, item.registration_context);
        assert_eq!((stored.state, stored.pending, stored.registered_round), (ItemState::Planned, false, None));
    }
    let executing = store.operation(&id(1)).unwrap().unwrap();
    assert_eq!(executing.phase, Phase::Executing);
    assert!(executing.updated_at >= executing.created_at);

    store.write(|w| record_intent(w, &id(1), &items)).unwrap();
    assert_eq!(store.items(&id(1)).unwrap(), recorded);

    let changed = |change: &dyn Fn(&mut Vec<ItemSpec>)| {
        let mut other: Vec<ItemSpec> = items.iter().map(copied).collect();
        change(&mut other);
        other
    };
    let last = items.len() - 1;
    let others = [
        changed(&|other| {
            let context = other[last].registration_context.as_mut().unwrap();
            context.pop();
            context.push(']');
        }),
        changed(&|other| other[last].registration_context = None),
        changed(&|other| other[3].source_path = Some("source/elsewhere.zip".to_owned())),
        changed(&|other| other[3].source_path = None),
        changed(&|other| other[0].effect = Effect::Remove),
        changed(&|other| other[1].path.push('x')),
        changed(&|other| other.swap(0, 4)),
        changed(&|other| {
            other.pop();
        }),
        changed(&|other| other.push(intent(Effect::Publish, "out/extra.zip", None))),
    ];
    for other in &others {
        let refused = conflict(store.write(|w| record_intent(w, &id(1), other)));
        assert!(refused.contains("is executing another intent"), "{refused}");
    }
    assert_eq!(store.items(&id(1)).unwrap(), recorded);
    assert_eq!(store.operation(&id(1)).unwrap().unwrap(), executing);
}

/// D1: an intent's transaction commits every item and the phase together or
/// nothing. A failure at any item, an error before the commit, or a panic
/// unwinding through the transaction leaves the operation preparing without
/// an item; a commit whose confirmation was lost is recognized by its replay
/// rather than recorded again.
#[test]
fn an_interrupted_intent_leaves_no_item_and_a_lost_confirmation_is_recognized() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    store.write(|w| record_preparation(w, &scope, &spec(1))).unwrap();
    let items = large_intent(400);
    let untouched = store.operation(&id(1)).unwrap().unwrap();
    let unchanged = |store: &Store| {
        assert_eq!(store.operation(&id(1)).unwrap().unwrap(), untouched);
        assert!(store.items(&id(1)).unwrap().is_empty());
    };

    // The 201st item's path exceeds its column: everything before it is
    // rolled back with it.
    let mut failing: Vec<ItemSpec> = items.iter().map(copied).collect();
    failing[200].path = "x".repeat(4097);
    assert!(store.write(|w| record_intent(w, &id(1), &failing)).is_err());
    unchanged(&store);

    let before_commit = store.write(|w| {
        record_intent(w, &id(1), &items)?;
        Err::<(), _>(PersistenceError::Conflict("interrupted before the commit".to_owned()))
    });
    assert!(before_commit.is_err());
    unchanged(&store);

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.write(|w| -> Result<(), PersistenceError> {
            record_intent(w, &id(1), &items)?;
            panic!("interrupted inside the transaction")
        })
    }));
    assert!(unwound.is_err());
    unchanged(&store);

    store.lose_confirmations(&[true]);
    assert!(store.write(|w| record_intent(w, &id(1), &items)).is_err());
    let committed = store.items(&id(1)).unwrap();
    assert_eq!(committed.len(), items.len());
    assert_eq!(store.operation(&id(1)).unwrap().unwrap().phase, Phase::Executing);
    store.write(|w| record_intent(w, &id(1), &items)).unwrap();
    assert_eq!(store.items(&id(1)).unwrap(), committed);
}

/// An operation of `items` recorded executing, its first items admitted and
/// recorded with `outcomes`.
fn executed(store: &mut Store, scope: &Scope, n: u8, items: &[ItemSpec], outcomes: &[ItemOutcome]) {
    store.write(|w| record_preparation(w, scope, &spec(n))).unwrap();
    store.write(|w| record_intent(w, &id(n), items)).unwrap();
    store
        .write(|w| {
            for (ordinal, outcome) in (0u32..).zip(outcomes) {
                w.admit_item(&id(n), ordinal)?;
                w.record_outcome(&id(n), ordinal, outcome)?;
            }
            Ok(())
        })
        .unwrap();
}

fn outcome(state: ItemState, pending: bool) -> ItemOutcome {
    ItemOutcome {
        state,
        stage_name: None,
        stage_length: None,
        retained_slot: None,
        retained_kind: None,
        pending,
        detail: (state == ItemState::NotApplied).then(|| "refused".to_owned()),
    }
}

/// D1: the completion records exactly its unattempted tail as never
/// attempted, keeps everything before it, and fixes the registration round of
/// the eligible applied items in the same transaction; its replay after a
/// lost confirmation returns the committed round's permit, never a second
/// one. An interrupted completion changes nothing; one whose tail holds an
/// admitted item, or a registration round member, is refused unchanged.
#[test]
fn a_completion_records_its_exact_tail_and_one_registration_round() {
    let fx = Fixture::new();
    let scope = fx.scope();
    let mut store = fx.store();
    let items = || {
        vec![
            intent(Effect::Publish, "out/a.png", None),
            intent(Effect::Capture, "keep/b.png", None),
            intent(Effect::Replace, "keep/b.png", None),
            intent(Effect::Publish, "out/c.png", None),
            intent(Effect::Publish, "out/d.png", None),
            intent(Effect::Publish, "out/e.png", None),
        ]
    };
    // A capture applied whose replacement was not: withheld, so `attention`.
    let outcomes = [
        outcome(ItemState::Applied, true),
        outcome(ItemState::Applied, true),
        outcome(ItemState::NotApplied, false),
    ];
    let facts = |items: &[ItemSpec]| {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let state = outcomes.get(index).map_or(ItemState::NotApplied, |outcome| outcome.state);
                (item.effect, item.path.clone(), state)
            })
            .collect::<Vec<_>>()
    };
    let intent = items();
    let after = next_phase(facts(&intent).iter().map(|(effect, path, state)| (*effect, path.as_str(), *state)));
    assert_eq!(after, Phase::Attention);

    // An interrupted completion changes nothing.
    executed(&mut store, &scope, 3, &intent, &outcomes);
    let (operation, recorded) = (store.operation(&id(3)).unwrap().unwrap(), store.items(&id(3)).unwrap());
    let interrupted = store.write(|w| {
        record_completion(w, &id(3), after, [3..6])?;
        Err::<(), _>(PersistenceError::Conflict("interrupted before the commit".to_owned()))
    });
    assert!(interrupted.is_err());
    assert_eq!(store.operation(&id(3)).unwrap().unwrap(), operation);
    assert_eq!(store.items(&id(3)).unwrap(), recorded);

    executed(&mut store, &scope, 1, &intent, &outcomes);
    let before = store.items(&id(1)).unwrap();
    let request = store
        .write(|w| record_completion(w, &id(1), after, [3..6]))
        .unwrap()
        .expect("the applied publication is eligible");
    let registering = store.operation(&id(1)).unwrap().unwrap();
    assert_eq!(registering.phase, Phase::Registering);
    assert_eq!(registering.registration_round, 1);
    assert_eq!(registering.permit_token.as_deref(), Some(request.permit_token.as_str()));
    assert_eq!((request.round, request.generation.as_str()), (1, GENERATION));
    let completed = store.items(&id(1)).unwrap();
    for (index, (item, earlier)) in completed.iter().zip(&before).enumerate() {
        if index < 3 {
            let round = (index == 0).then_some(1);
            assert_eq!(item.registered_round, round, "item {index}");
            assert_eq!((item.state, item.pending, &item.detail), (earlier.state, earlier.pending, &earlier.detail));
        } else {
            assert_eq!(item.state, ItemState::NotApplied, "item {index}");
            assert_eq!(item.detail.as_deref(), Some(NOT_ATTEMPTED));
            assert!(!item.pending && item.stage_name.is_none() && item.retained_slot.is_none());
            assert_eq!(item.registered_round, None);
        }
    }
    let replayed = store.write(|w| record_completion(w, &id(1), after, [3..6])).unwrap();
    assert_eq!(replayed, Some(request));
    assert_eq!(store.operation(&id(1)).unwrap().unwrap(), registering);
    assert_eq!(store.items(&id(1)).unwrap(), completed);

    // The members of a round that can still commit keep their state, and a
    // range beyond the plan names its first missing item: each refused and
    // rolled back whole.
    let tail = not_applied(NOT_ATTEMPTED.to_owned());
    let fixed = conflict(store.write(|w| w.record_items(&id(1), 0..6, &tail)));
    assert!(fixed.starts_with("item 0 of "), "{fixed}");
    let missing = conflict(store.write(|w| w.record_items(&id(1), 5..8, &tail)));
    assert!(missing.starts_with("item 6 of "), "{missing}");
    assert_eq!(store.items(&id(1)).unwrap(), completed);

    // A lost confirmation: the replay finds the committed round and its
    // permit, and issues no other.
    executed(&mut store, &scope, 2, &intent, &outcomes);
    store.lose_confirmations(&[true]);
    assert!(store.write(|w| record_completion(w, &id(2), after, [3..6])).is_err());
    let committed = store.operation(&id(2)).unwrap().unwrap();
    assert_eq!((committed.phase, committed.registration_round), (Phase::Registering, 1));
    let replayed = store
        .write(|w| record_completion(w, &id(2), after, [3..6]))
        .unwrap()
        .expect("the committed round");
    assert_eq!(Some(replayed.permit_token.as_str()), committed.permit_token.as_deref());
    assert_eq!(store.operation(&id(2)).unwrap().unwrap(), committed);
    let members = store.items(&id(2)).unwrap().iter().filter(|item| item.registered_round.is_some()).count();
    assert_eq!(members, 1);

    // Nothing eligible: the whole plan unattempted moves to `cleanup`.
    store.write(|w| record_preparation(w, &scope, &spec(4))).unwrap();
    store.write(|w| record_intent(w, &id(4), &items())).unwrap();
    assert_eq!(store.write(|w| record_completion(w, &id(4), Phase::Cleanup, [0..6])).unwrap(), None);
    assert_eq!(store.operation(&id(4)).unwrap().unwrap().phase, Phase::Cleanup);
    assert!(store.items(&id(4)).unwrap().iter().all(|item| item.state == ItemState::NotApplied));

    // An admitted item in the tail refuses the completion, unchanged.
    store.write(|w| record_preparation(w, &scope, &spec(5))).unwrap();
    store.write(|w| record_intent(w, &id(5), &items())).unwrap();
    store.write(|w| w.admit_item(&id(5), 4)).unwrap();
    let admitted = (store.operation(&id(5)).unwrap().unwrap(), store.items(&id(5)).unwrap());
    let refused = conflict(store.write(|w| record_completion(w, &id(5), Phase::Cleanup, [0..6])));
    assert!(refused.contains("item 4 is planned and pending"), "{refused}");
    assert_eq!((store.operation(&id(5)).unwrap().unwrap(), store.items(&id(5)).unwrap()), admitted);
}

/// The completion phase as it was computed from collected facts, compared
/// pairwise: the reference [`next_phase`]'s single pass must agree with.
fn collected_next_phase(items: &[(Effect, &str, ItemState)]) -> Phase {
    let withheld = items.windows(2).any(|pair| {
        let [(capture, path, captured), (replace, replaced_path, replaced)] = pair else {
            return false;
        };
        *capture == Effect::Capture
            && *captured == ItemState::Applied
            && *replace == Effect::Replace
            && path == replaced_path
            && *replaced != ItemState::Applied
    });
    let uncertain = items.iter().any(|(_, _, state)| *state == ItemState::Uncertain);
    if withheld || uncertain {
        Phase::Attention
    } else {
        Phase::Cleanup
    }
}

/// D1: the completion phase computed in one pass equals the phase computed
/// from collected facts for every sequence of up to four items over the
/// effects, paths and states the decision distinguishes.
#[test]
fn the_completion_phase_needs_no_collected_facts() {
    let mut facts = Vec::new();
    for effect in [Effect::Capture, Effect::Replace, Effect::Publish] {
        for path in ["a", "b"] {
            for state in [ItemState::Planned, ItemState::Applied, ItemState::NotApplied, ItemState::Uncertain] {
                facts.push((effect, path, state));
            }
        }
    }
    let mut sequence = Vec::new();
    let mut compared = 0;
    fn each<'f>(
        facts: &[(Effect, &'f str, ItemState)],
        sequence: &mut Vec<(Effect, &'f str, ItemState)>,
        compared: &mut usize,
    ) {
        assert_eq!(next_phase(sequence.iter().copied()), collected_next_phase(sequence), "{sequence:?}");
        *compared += 1;
        if sequence.len() < 4 {
            for fact in facts {
                sequence.push(*fact);
                each(facts, sequence, compared);
                sequence.pop();
            }
        }
    }
    each(&facts, &mut sequence, &mut compared);
    assert_eq!(compared, 1 + 24 + 24 * 24 + 24 * 24 * 24 + 24 * 24 * 24 * 24);
}
