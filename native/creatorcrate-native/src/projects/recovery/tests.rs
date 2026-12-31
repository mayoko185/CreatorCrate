//! What each interruption leaves, as the next session finds it: the records and
//! the storage of every step, resolved by a run of adoption over a real engine.

use std::path::Path;

use super::super::storage::{fault, make, relocate};
use super::super::tests::Fixture;
use super::*;
use crate::ownership::background::tests::run_on;
use crate::persistence::Store;
use crate::persistence::ownership::Lifecycle;
use crate::persistence::projects::{Fields, Recorded};
use crate::persistence::records::{OperationId, Phase};

const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const STAGED: &str = ".cc-creating-0123";
const ASIDE: &str = ".cc-quarantine-0123";
const LABEL: &str = "projects";

fn operation() -> OperationId {
    OperationId::parse(&"d".repeat(32)).unwrap()
}

/// One run of adoption, as the next session begins with.
fn resumed(fx: &Fixture) -> String {
    run_on(&fx.engine, &fx.composition, Lifecycle::Adoption, true)
}

fn fields(title: &str) -> Fields {
    Fields { title: title.to_owned(), status: Some("tbd".to_owned()), project_type: Some("images".to_owned()), ..Fields::default() }
}

fn recorded(fx: &Fixture, id: i64) -> Recorded {
    let conn = fx.db.conn();
    let sql = "SELECT project_dir, token, state = 'bound' FROM projects JOIN project_directory_ownership ON project_id = id WHERE id = ?1";
    conn.query_row(sql, [id], |row| Ok(Recorded { project: id, directory: row.get(0)?, owner: Some((row.get(1)?, row.get(2)?)) })).unwrap()
}

fn token(from: &Recorded) -> &str {
    &from.owner.as_ref().unwrap().0
}

fn names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// A creation interrupted anywhere between the reservation of its id and its
/// project's appearance is taken away, whatever of its directory there was.
#[test]
fn a_creation_that_was_interrupted_leaves_neither_a_project_nor_a_directory() {
    for step in 0..6 {
        let mut fx = Fixture::new();
        let reserved = fx.db.write(|w| w.begin_project(&operation(), STAGED, TOKEN, &fields("Lost"))).unwrap();
        let (projects, slugs) = (fx.composition.projects(), || reserved.categories.iter().map(|(_, slug)| slug.as_str()));
        let staged = fx.root().join(STAGED);
        match step {
            0 => {}
            1 => std::fs::create_dir(&staged).unwrap(),
            2 => std::fs::create_dir_all(staged.join("ideas")).unwrap(),
            3 => {
                // Interrupted while the marker was written.
                std::fs::create_dir_all(staged.join("ideas")).unwrap();
                std::fs::write(staged.join(".creatorcrate-owner"), "creatorcrate-ow").unwrap();
            }
            _ => make(projects, STAGED, slugs(), TOKEN).unwrap(),
        }
        if step == 5 {
            relocate(projects, STAGED, &reserved.directory, TOKEN);
            assert_eq!(names(&fx.root()), [reserved.directory.clone()]);
        }
        assert_eq!(fx.db.number("SELECT count(*) FROM projects"), 0, "step {step}: never seen");
        assert_eq!(resumed(&fx), "whole", "step {step}");
        assert_eq!(names(&fx.root()), [""; 0], "step {step}");
        assert_eq!(fx.operations(), ["project_create settled compensated 1"], "step {step}");
        assert_eq!(fx.events()[0], format!("diagnostic info project.interruption.resolved {}", reserved.project));
        // And again finds nothing to do.
        let events = fx.events().len();
        assert_eq!((resumed(&fx), fx.events().len()), ("whole".to_owned(), events));
        assert!(fx.created("Lost") > reserved.project, "step {step}");
    }
}

#[test]
fn a_creations_directory_that_holds_more_or_is_anothers_is_kept() {
    for theirs in [false, true] {
        let mut fx = Fixture::new();
        let reserved = fx.db.write(|w| w.begin_project(&operation(), STAGED, TOKEN, &fields("Lost"))).unwrap();
        let there = fx.root().join(&reserved.directory);
        if theirs {
            std::fs::create_dir(&there).unwrap();
        } else {
            make(fx.composition.projects(), &reserved.directory, ["ideas"].into_iter(), TOKEN).unwrap();
            std::fs::write(there.join("ideas/mine.txt"), "x").unwrap();
        }
        assert_eq!(resumed(&fx), "whole");
        assert_eq!(names(&fx.root()), [reserved.directory.clone()]);
        // What is another's is none of this operation's, which left nothing.
        let outcome = if theirs { "compensated" } else { "kept" };
        assert_eq!(fx.operations(), [format!("project_create settled {outcome} 1")]);
        assert_eq!(there.join("ideas/mine.txt").exists(), !theirs);
    }
}

/// A relocation interrupted at any step ends with the project where its record
/// says, and a scan of it afterwards finds every file.
#[test]
fn a_relocation_that_was_interrupted_goes_back() {
    for moved in [false, true] {
        let mut fx = Fixture::new();
        let id = fx.created("Before");
        std::fs::write(fx.root().join(fx.directory(id)).join("art/a.png"), "x").unwrap();
        let from = recorded(&fx, id);
        let to = format!("{id:06}-after");
        fx.db.write(|w| w.begin_relocation(&operation(), &from, &to, LABEL)).unwrap();
        if moved {
            relocate(fx.composition.projects(), from.directory.as_deref().unwrap(), &to, token(&from));
            assert_eq!(names(&fx.root()), [to.clone()]);
        }
        assert_eq!(fx.operations()[1], "project_relocate executing - 0 pending");
        // Until it is resolved the directory is nobody else's to move.
        let refused = fx.db.write(|w| w.begin_deletion(&OperationId::parse(&"e".repeat(32)).unwrap(), &from, ASIDE, LABEL));
        assert_eq!(refused.unwrap_err().code, "PROJECT_RECOVERY_PENDING");
        assert_eq!(resumed(&fx), "whole");
        assert_eq!(fx.directory(id), format!("{id:06}-before"));
        assert_eq!(names(&fx.root()).len(), 1);
        assert_eq!(fx.operations()[1], "project_relocate settled compensated 1");
        assert!(fx.root().join(fx.directory(id)).join("art/a.png").exists());
        assert_eq!(fx.run(&serde_json::json!({ "operation": "update", "project": id, "moves": true, "fields": { "title": "After", "status": "tbd" } }))["outcome"], "done");
        assert_eq!(fx.directory(id), to);
    }
}

/// Storage that tells nothing decides nothing: the operation waits, and with it
/// whatever would move the directory, until it does.
#[test]
fn what_storage_does_not_tell_waits_and_is_resolved_later() {
    let mut fx = Fixture::new();
    let id = fx.created("Before");
    let from = recorded(&fx, id);
    let to = format!("{id:06}-after");
    fx.db.write(|w| w.begin_relocation(&operation(), &from, &to, LABEL)).unwrap();
    relocate(fx.composition.projects(), from.directory.as_deref().unwrap(), &to, token(&from));
    fault::arm(&fx.root(), "look", |_| true);
    assert_eq!(resumed(&fx), "whole, again");
    assert_eq!(fx.operations()[1], "project_relocate executing - 0 pending");
    fault::clear(&fx.root());

    // Something took the old name: it is not replaced.
    let old = fx.root().join(from.directory.as_deref().unwrap());
    std::fs::create_dir(&old).unwrap();
    assert_eq!(run_on(&fx.engine, &fx.composition, Lifecycle::Adoption, false), "whole, again");
    assert_eq!(names(&fx.root()).len(), 2);
    std::fs::remove_dir(&old).unwrap();
    assert_eq!(run_on(&fx.engine, &fx.composition, Lifecycle::Adoption, false), "whole");
    assert_eq!(fx.directory(id), format!("{id:06}-before"));
}

/// Before the project is deleted its directory goes back; afterwards the rest of
/// it is removed, however much of it was gone.
#[test]
fn a_deletion_that_was_interrupted_goes_back_or_is_finished() {
    for step in 0..5 {
        let mut fx = Fixture::new();
        let id = fx.created("Gone");
        let from = recorded(&fx, id);
        let directory = from.directory.clone().unwrap();
        fx.db.write(|w| w.begin_deletion(&operation(), &from, ASIDE, LABEL)).unwrap();
        if step > 0 {
            relocate(fx.composition.projects(), &directory, ASIDE, token(&from));
        }
        if step > 1 {
            fx.db.write(|w| w.finish_deletion(&operation(), &from)).unwrap();
            assert_eq!(fx.operations()[1], "project_delete cleanup - 0 pending");
        }
        match step {
            3 => std::fs::remove_file(fx.root().join(ASIDE).join(".creatorcrate-owner")).unwrap(),
            4 => std::fs::remove_dir_all(fx.root().join(ASIDE)).unwrap(),
            _ => {}
        }
        assert_eq!(resumed(&fx), "whole", "step {step}");
        if step < 2 {
            assert_eq!(fx.directory(id), directory, "step {step}");
            assert_eq!(fx.operations()[1], "project_delete settled compensated 1");
        } else {
            assert_eq!((names(&fx.root()), fx.db.number("SELECT count(*) FROM projects")), (Vec::new(), 0), "step {step}");
            assert_eq!(fx.operations()[1], "project_delete settled completed 1");
        }
    }
    // What cannot be removed is told of once, and holds up nothing any more.
    let mut fx = Fixture::new();
    let id = fx.created("Gone");
    let from = recorded(&fx, id);
    fx.db.write(|w| w.begin_deletion(&operation(), &from, ASIDE, LABEL)).unwrap();
    relocate(fx.composition.projects(), from.directory.as_deref().unwrap(), ASIDE, token(&from));
    fx.db.write(|w| w.finish_deletion(&operation(), &from)).unwrap();
    fault::arm(&fx.root(), "remove", |_| true);
    assert_eq!(resumed(&fx), "whole");
    assert_eq!((names(&fx.root()), fx.operations()[1].as_str()), (vec![ASIDE.to_owned()], "project_delete settled cleanup_incomplete 1"));
    assert_eq!(fx.events().iter().filter(|event| event.contains("warn project.interruption.resolved")).count(), 1);
}

/// A record of another database never has anything removed, but the project that
/// is bound to the token gets its directory back.
#[test]
fn a_record_of_another_generation_removes_nothing() {
    let other = "UPDATE native_operations SET generation = 'ffffffffffffffffffffffffffffffff' WHERE phase <> 'settled'";
    let mut fx = Fixture::new();
    let reserved = fx.db.write(|w| w.begin_project(&operation(), STAGED, TOKEN, &fields("Lost"))).unwrap();
    make(fx.composition.projects(), &reserved.directory, std::iter::empty(), TOKEN).unwrap();
    fx.sql(other);
    assert_eq!(resumed(&fx), "whole");
    assert_eq!((names(&fx.root()), fx.operations()), (vec![reserved.directory], vec!["project_create settled kept 1".to_owned()]));

    let mut fx = Fixture::new();
    let (gone, stays) = (fx.created("Gone"), fx.created("Stays"));
    let from = recorded(&fx, gone);
    fx.db.write(|w| w.begin_deletion(&operation(), &from, ASIDE, LABEL)).unwrap();
    relocate(fx.composition.projects(), from.directory.as_deref().unwrap(), ASIDE, token(&from));
    fx.db.write(|w| w.finish_deletion(&operation(), &from)).unwrap();
    let from = recorded(&fx, stays);
    let id = OperationId::parse(&"e".repeat(32)).unwrap();
    let to = format!("{stays:06}-moved");
    fx.db.write(|w| w.begin_relocation(&id, &from, &to, LABEL)).unwrap();
    relocate(fx.composition.projects(), from.directory.as_deref().unwrap(), &to, token(&from));
    fx.sql(other);
    assert_eq!(resumed(&fx), "whole");
    assert_eq!(names(&fx.root()), [ASIDE.to_owned(), format!("{stays:06}-stays")]);
    assert_eq!(fx.operations()[2..], ["project_delete settled cleanup_incomplete 1", "project_relocate settled compensated 1"]);
}

/// An operation that is under way has an owner, and a run that meets it leaves
/// it alone, its record and its directory.
#[test]
fn an_operation_under_way_is_never_taken_for_an_interrupted_one() {
    let fx = Fixture::new();
    let id = fx.created("Before");
    let (engine, composition) = (std::sync::Arc::clone(&fx.engine), std::sync::Arc::clone(&fx.composition));
    let ran = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&ran);
    fault::arm(&fx.root(), "renamed", move |_| {
        // The job's own reservations are still held, so only its end is told.
        let (engine, composition) = (std::sync::Arc::clone(&engine), std::sync::Arc::clone(&composition));
        let told = std::thread::spawn(move || crate::ownership::background::tests::ran_on(&engine, &composition, Lifecycle::Adoption, true)).join().unwrap();
        seen.lock().unwrap().push(told);
        false
    });
    assert_eq!(fx.run(&serde_json::json!({ "operation": "update", "project": id, "moves": true, "fields": { "title": "After", "status": "tbd" } }))["outcome"], "done");
    fault::clear(&fx.root());
    assert_eq!(*ran.lock().unwrap(), ["whole, again"], "it was met, and left");
    assert_eq!(fx.directory(id), format!("{id:06}-after"));
    assert_eq!(fx.operations(), ["project_create settled completed 1", "project_relocate settled completed 1"]);
}

/// One whose job could not put the directory back is told so, and is taken up
/// by the first run of the next session alone.
#[test]
fn what_its_own_job_could_not_put_back_waits_for_the_next_session() {
    let fx = Fixture::new();
    let id = fx.created("Before");
    fx.sql("CREATE TRIGGER refuse BEFORE UPDATE OF project_dir ON projects BEGIN SELECT RAISE(ABORT, 'refused'); END");
    let times = std::sync::atomic::AtomicU32::new(0);
    fault::arm(&fx.root(), "rename", move |_| times.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1);
    let update = serde_json::json!({ "operation": "update", "project": id, "moves": true, "fields": { "title": "After", "status": "tbd" } });
    assert_eq!(fx.run(&update)["outcome"], "recovery_required");
    fx.sql("DROP TRIGGER refuse");
    fault::clear(&fx.root());
    assert_eq!(fx.operations()[1], "project_relocate attention - 0 pending");
    assert_eq!(fx.run(&update)["code"], "PROJECT_DIRECTORY_MISSING");
    let again = || run_on(&fx.engine, &fx.composition, Lifecycle::Adoption, false);
    // The database adoption has not begun in has nothing to go over again.
    assert_eq!(resumed_later(&fx, again), format!("{id:06}-after"));
    assert_eq!(resumed(&fx), "whole");
    assert_eq!(fx.directory(id), format!("{id:06}-before"));
    assert_eq!(fx.run(&update)["outcome"], "done");
}

fn resumed_later(fx: &Fixture, again: impl Fn() -> String) -> String {
    assert_eq!(again(), "whole");
    names(&fx.root()).remove(0)
}

/// The records alone, as they are found again.
#[test]
fn an_interrupted_operation_is_read_with_what_the_records_say_now() {
    let mut fx = Fixture::new();
    let id = fx.created("Before");
    let from = recorded(&fx, id);
    fx.db.write(|w| w.begin_relocation(&operation(), &from, "000001-x", LABEL)).unwrap();
    fx.sql(
        "INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, created_at, updated_at)
             VALUES ('cccccccccccccccccccccccccccccccc', 'cccccccccccccccccccccccccccccccc', 'something', 3, 'project-directories', 'x', 'executing', 1, 1);",
    );
    let store = Store::open_reader(&fx.db.path, crate::persistence::tests::GENERATION).unwrap();
    let found = store.interrupted_projects(0, 8, true).unwrap();
    assert_eq!(found.len(), 2);
    let Some(Interrupted { kind: Kind::Relocation, current: true, recorded: Some(now), held: true, .. }) = &found[0].1 else { panic!("{found:?}") };
    assert_eq!(*now, from);
    assert!(found[1].1.is_none(), "one that cannot be read tells nothing");
    assert!(store.unsettled(Some(id), LABEL).unwrap().is_empty(), "it is none of the project's own work");
    fx.db.write(|w| {
        assert_eq!(w.phase_record(&operation())?.unwrap().phase, Phase::Executing);
        Ok(())
    });
}
