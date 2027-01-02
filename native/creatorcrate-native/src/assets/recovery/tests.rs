//! What an interruption left, resolved by the session's own schedule over a real
//! engine, as the next start of the application resolves it.

use std::sync::Arc;

use super::*;
use crate::assets::storage::{Found, look};
use crate::assets::tests::{Fixture, PROJECT, ended, into, rename};
use crate::jobs::Refusal;
use crate::jobs::writer::Fault;
use crate::persistence::Failure;
use crate::persistence::assets::{Asked, Change, Planned};
use crate::persistence::tests::GENERATION;
use crate::projects::storage::fault;
use crate::recovery::automatic::tests::Driven;
use crate::scan::root::Root;

const MOVED: &str = "attention - 0 pending";

/// Records that asset 1 (`a.png`) moves into `art`, as its job does right
/// before it moves the file.
fn admitted(fx: &mut Fixture) -> OperationId {
    let asked = Asked { project: PROJECT, asset: 1, change: Change::Into(Some(3)), reviewed: None };
    let Ok(Planned::Moving { moving, .. }) = fx.db.store.plan_asset_change(&asked).unwrap() else { panic!("not planned") };
    let root = Root::open(fx.composition.projects(), PROJECT, &moving.directory, &moving.owner).unwrap();
    let Found::File(file) = look(&root.directory, "a.png") else { panic!("no file") };
    let id = OperationId::parse(&"c".repeat(32)).unwrap();
    let (label, changes) = (fx.composition.root_label().to_owned(), [(moving, file)]);
    assert!(fx.db.write(|w| w.admit_asset_changes(&id, &label, &changes)).is_ok());
    id
}

/// Runs the session's own schedule until it has nothing left to try.
pub(super) fn recover(fx: &Fixture, looks: u32) {
    let reads = Arc::new(crate::reads::Reads::start(&fx.db.path, GENERATION, Arc::clone(fx.engine.resources())).unwrap());
    let mut driven = Driven::new(&fx.engine, &reads, &fx.composition);
    driven.rest(looks);
    drop(driven);
    if let Ok(reads) = Arc::try_unwrap(reads) {
        reads.join();
    }
}

fn prepared() -> Fixture {
    let fx = Fixture::new();
    fx.asset(1, "a.png");
    fx
}

#[test]
fn an_interrupted_change_is_finished_or_taken_back_and_protects_nothing_afterwards() {
    type Left = fn(&Fixture);
    fn at(fx: &Fixture, name: &str) -> std::path::PathBuf {
        fx.root().join(name)
    }
    fn moved(fx: &Fixture) {
        std::fs::rename(at(fx, "a.png"), at(fx, "art/a.png")).unwrap();
    }
    const OLD: &[&str] = &["1 a.png - 1"];
    const NEW: &[&str] = &["1 art/a.png 3 1"];
    let cases: [(&str, Left, &[&str], &[&str], &str); 9] = [
        ("before it moved", |_| {}, &["a.png=a.png"], OLD, COMPENSATED),
        ("after it moved", moved, &["art/a.png=a.png"], NEW, COMPLETED),
        (
            "between its two names",
            |fx| std::fs::hard_link(at(fx, "a.png"), at(fx, "art/a.png")).unwrap(),
            &["a.png=a.png"],
            OLD,
            COMPENSATED,
        ),
        (
            "after it moved, its category disabled since",
            |fx| {
                moved(fx);
                fx.sql("UPDATE project_asset_categories SET enabled = 0");
            },
            &["a.png=a.png"],
            OLD,
            COMPENSATED,
        ),
        (
            "after it moved, another file at its old name",
            |fx| {
                moved(fx);
                std::fs::write(at(fx, "a.png"), "new").unwrap();
            },
            &["a.png=new", "art/a.png=a.png"],
            NEW,
            COMPLETED,
        ),
        (
            "before it moved, another file at its new name",
            |fx| std::fs::write(at(fx, "art/a.png"), "new").unwrap(),
            &["a.png=a.png", "art/a.png=new"],
            OLD,
            COMPENSATED,
        ),
        ("its file gone", |fx| std::fs::remove_file(at(fx, "a.png")).unwrap(), &[], OLD, KEPT),
        (
            "its file replaced",
            |fx| {
                moved(fx);
                std::fs::write(at(fx, "art/a.png"), "edited since").unwrap();
                std::fs::rename(at(fx, "art/a.png"), at(fx, "art/b.png")).unwrap();
            },
            &["art/b.png=edited since"],
            OLD,
            KEPT,
        ),
        (
            "its asset deleted since",
            |fx| {
                moved(fx);
                fx.sql("DELETE FROM assets");
            },
            &["a.png=a.png"],
            &[],
            COMPENSATED,
        ),
    ];
    for (what, left, files, rows, outcome) in cases {
        let mut fx = prepared();
        admitted(&mut fx);
        left(&fx);
        assert_eq!(fx.operations(), ["executing - 0 pending"], "{what}");
        recover(&fx, 1);
        assert_eq!((fx.files(), fx.rows()), (files.iter().map(ToString::to_string).collect(), rows.iter().map(ToString::to_string).collect()), "{what}");
        assert_eq!(fx.operations(), [format!("settled {outcome} 1")], "{what}");
        let events = fx.events();
        assert_eq!(events.iter().filter(|event| event.contains("asset.interruption.resolved")).count(), 1, "{what}: {events:?}");
        assert_eq!(events.iter().any(|event| event.contains("asset.moved")), outcome == COMPLETED, "{what}: {events:?}");
        fx.idle();
    }
}

/// Storage that does not answer ends nothing; once it does, the change is
/// resolved within the same session. Meanwhile its names stay protected.
#[test]
fn what_storage_does_not_tell_stays_protected_until_it_does() {
    let mut fx = prepared();
    fx.asset(2, "b.png");
    admitted(&mut fx);
    std::fs::rename(fx.root().join("a.png"), fx.root().join("art/a.png")).unwrap();
    fault::arm(&fx.root(), "look", |name| name == "art/a.png");
    recover(&fx, 2);
    assert_eq!(fx.operations(), ["executing - 0 pending"]);
    fault::clear(&fx.root());
    assert_eq!(ended(&fx.run(&rename(2, "A.png"))), ("refused", Some("NATIVE_PATH_PENDING")));
    recover(&fx, 1);
    assert_eq!((fx.operations(), &fx.rows()[0][..]), (vec!["settled completed 1".to_owned()], "1 art/a.png 3 1"));
    assert_eq!(ended(&fx.run(&rename(2, "A.png"))), ("done", None));
}

/// A change whose own job could not put its file back is resolved by the same
/// session once that is possible.
#[test]
fn a_file_that_could_not_go_back_goes_back_once_its_name_is_free() {
    let fx = prepared();
    let (path, at) = (fx.db.path.clone(), fx.root().join("a.png"));
    fx.once("moved", move || {
        rusqlite::Connection::open(path).unwrap().execute_batch("UPDATE project_asset_categories SET enabled = 0").unwrap();
        std::fs::write(at, "new here").unwrap();
    });
    assert_eq!(fx.run(&into(1, Some(3)))["outcome"], "recovery_required");
    recover(&fx, 1);
    assert_eq!(fx.operations(), [MOVED]);
    std::fs::remove_file(fx.root().join("a.png")).unwrap();
    recover(&fx, 1);
    assert_eq!((fx.files(), fx.operations()), (vec!["a.png=a.png".to_owned()], vec!["settled compensated 1".to_owned()]));
}

#[test]
fn what_was_not_recorded_may_pass_only_where_its_failure_may() {
    let every = [
        Failure::Contention,
        Failure::Locked,
        Failure::Io,
        Failure::Wal,
        Failure::Capacity,
        Failure::Interrupted,
        Failure::Persistent,
        Failure::Configuration,
        Failure::ReadOnly,
        Failure::Corruption,
        Failure::Conflict,
        Failure::Generation,
        Failure::Panicked,
    ];
    let told = |outcome| match not_recorded(outcome) {
        Condition::DatabaseFailure { failure: "unrecorded", recoverable, detail } => (recoverable, detail),
        condition => panic!("{condition:?}"),
    };
    for class in every {
        for uncertain in [false, true] {
            let fault = || Fault { class, uncertain, detail: "why".to_owned(), earlier: None };
            let may = matches!(class, Failure::Contention | Failure::Io | Failure::Wal | Failure::Capacity | Failure::Interrupted);
            assert_eq!(told(WriteOutcome::Failed(fault())), (may, "why".to_owned()), "{class:?}");
            assert_eq!(told(WriteOutcome::Unsettled(fault())), (may, "why".to_owned()), "{class:?}");
        }
    }
    // What was not attempted says nothing of whether it can be recorded.
    for refusal in [Refusal::Retired, Refusal::NoWriter, Refusal::Unavailable("gone".to_owned())] {
        assert!(told(WriteOutcome::NotAttempted(refusal)).0);
    }
}

/// How often a schedule of its own attempts what `fx` has left in `looks` looks.
pub(super) fn attempts(fx: &Fixture, looks: u32) -> usize {
    let reads = Arc::new(crate::reads::Reads::start(&fx.db.path, GENERATION, Arc::clone(fx.engine.resources())).unwrap());
    let mut driven = Driven::new(&fx.engine, &reads, &fx.composition);
    driven.rest(looks);
    driven.entered().len()
}

/// A change whose registration the records refuse for good is not tried without
/// an end, and stays protected; the next session registers it once they take it.
#[test]
fn a_change_the_records_refuse_for_good_is_tried_once() {
    let mut fx = prepared();
    admitted(&mut fx);
    std::fs::rename(fx.root().join("a.png"), fx.root().join("art/a.png")).unwrap();
    fx.sql("CREATE TRIGGER refuse BEFORE UPDATE ON assets BEGIN SELECT RAISE(ABORT, 'refused'); END");
    assert_eq!(attempts(&fx, 5), 1);
    assert_eq!((fx.operations(), fx.files()), (vec!["executing - 0 pending".to_owned()], vec!["art/a.png=a.png".to_owned()]));
    fx.sql("DROP TRIGGER refuse");
    recover(&fx, 1);
    assert_eq!((fx.operations(), &fx.rows()[0][..]), (vec!["settled completed 1".to_owned()], "1 art/a.png 3 1"));
}

/// A live change is owned by its job, so the schedule leaves it alone.
#[test]
fn a_change_that_is_under_way_is_not_recovered() {
    let fx = prepared();
    let (path, generation) = (fx.db.path.clone(), GENERATION);
    let (composition, engine) = (Arc::clone(&fx.composition), Arc::downgrade(&fx.engine));
    fx.once("moved", move || {
        let engine = engine.upgrade().unwrap();
        let reads = Arc::new(crate::reads::Reads::start(&path, generation, Arc::clone(engine.resources())).unwrap());
        let mut driven = Driven::new(&engine, &reads, &composition);
        driven.rest(1);
        assert!(!driven.entered().is_empty(), "it was found");
        let store = crate::persistence::Store::open_reader(&path, generation).unwrap();
        assert_eq!(store.unsettled(Some(PROJECT), "projects").unwrap().len(), 1);
    });
    assert_eq!(ended(&fx.run(&into(1, Some(3)))), ("done", None));
    assert_eq!((fx.operations(), fx.rows()), (vec!["settled completed 1".to_owned()], vec!["1 art/a.png 3 1".to_owned()]));
}

/// A record that is no change of a file is left as it is.
#[test]
fn a_record_that_does_not_tell_its_change_is_not_acted_on() {
    let mut fx = prepared();
    admitted(&mut fx);
    fx.sql("UPDATE native_operation_items SET registration_context = '{}'");
    recover(&fx, 2);
    assert_eq!((fx.operations(), fx.files()), (vec!["executing - 0 pending".to_owned()], vec!["a.png=a.png".to_owned()]));
}
