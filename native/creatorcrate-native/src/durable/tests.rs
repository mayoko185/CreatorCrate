use std::cell::Cell;
use std::path::{Path, PathBuf};

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use rusqlite::Connection;

use super::*;
use crate::filesystem::movement::{Disposal, DisposalMode, Restoration};
use crate::filesystem::removal::Outcome;
use crate::filesystem::workspace::tests::Scratch;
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
    let Err(DurableError::Filesystem(error)) = prepare(&mut store, &scope, spec(1), BYTES) else {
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
    let (prepared, dir) = prepare(&mut store, &scope, spec(2), BYTES).unwrap();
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
        prepare(&mut store, &scope, spec(3), BYTES),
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
    let Err(DurableError::Filesystem(error)) = prepare(&mut store, &fenced, spec(1), BYTES) else {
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
    let (prepared, a) = prepare(&mut store_a, &scope, spec(1), BYTES).unwrap();
    let _a = prepared
        .begin(vec![intent(Effect::Publish, "out/a.png", None)])
        .unwrap();
    let (prepared, b) = prepare(&mut store_b, &scope, spec(2), BYTES).unwrap();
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
    let authorized = |_: &rustix::fs::Stat| true;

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

    // Two uncertain copies: a name taken after each lookup makes its link
    // fail with EEXIST. Each item records its own retained candidate.
    let occupy = |path: &str| {
        let (target, mut calls) = (fx.root_path.join(path), 0);
        move |_: u64| {
            calls += 1;
            if calls == 2 {
                std::fs::write(&target, "occupant").unwrap();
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
    let (prepared, dir) = prepare(&mut store, &project_a, spec(1), BYTES).unwrap();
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

    let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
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

    let authorized = |_: &rustix::fs::Stat| true;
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

    // Interrupted after the first item: the movement hops after it may all
    // have been issued by one in-flight plan; the publication after them was
    // never attempted.
    {
        let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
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
    }
    let items = store.items(&id(1)).unwrap();
    assert_eq!(
        statuses(Phase::Executing, &items),
        [Status::Applied, Maybe, Maybe, Unstarted]
    );
    // Interrupted before any call: a capture and its replacement are one
    // call; later items were never attempted.
    {
        let (prepared, _dir) = prepare(&mut store, &scope, spec(2), BYTES).unwrap();
        prepared
            .begin(vec![
                intent(Effect::Capture, "u/p.png", None),
                intent(Effect::Replace, "u/p.png", None),
                intent(Effect::Publish, "out/3.png", None),
            ])
            .unwrap();
    }
    let items = store.items(&id(2)).unwrap();
    assert_eq!(
        statuses(Phase::Executing, &items),
        [Maybe, Maybe, Unstarted]
    );

    let (prepared, dir) = prepare(&mut store, &scope, spec(3), BYTES).unwrap();
    let mut operation = prepared
        .begin(vec![
            intent(Effect::Capture, "u/p.png", None),
            intent(Effect::Replace, "u/p.png", None),
            intent(Effect::Capture, "u/q.png", None),
            intent(Effect::Publish, "u/r.png", None),
            intent(Effect::Publish, "u/s.png", None),
        ])
        .unwrap();

    // A name taken after publication's lookup makes the issued link fail
    // with EEXIST: uncertain, with the captured incumbent still applied, the
    // occupant untouched and the candidate kept.
    let candidate = dir.area().create().unwrap();
    let candidate_name = candidate.name().to_owned();
    let stage = staged(&candidate, "p.png", "new p");
    let decisions = Cell::new(0);
    let occupant = fx.root_path.join("u/p.png");
    let authorized = |_: &rustix::fs::Stat| true;
    let replaced = operation
        .replace(
            &dir,
            candidate,
            stage,
            Authority::IncumbentRequired(&authorized),
            || {
                decisions.set(decisions.get() + 1);
                if decisions.get() == 2 {
                    std::fs::write(&occupant, "foreign").unwrap();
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

    // A database replaced between calls: the publication is issued, its
    // record fails, and nothing is compensated or issued afterwards.
    fx.rotate_generation();
    let stage = staged(dir.workspace(), "r.png", "r");
    let unrecorded = operation.publish(&dir, dir.workspace(), stage).unwrap();
    assert!(unrecorded.outcome.is_ok());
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
    assert_eq!(fx.read("u/p.png").as_deref(), Some("foreign"));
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
        let (prepared, dir) = prepare(&mut store, &scope, spec(1), BYTES).unwrap();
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
