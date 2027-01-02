//! Batches interrupted after each of their steps, resolved by the session's own
//! schedule as the next start of the application resolves them.

use std::sync::Arc;

use super::super::tests::{attempts, recover};
use super::*;
use crate::assets::batch::ordered;
use crate::assets::numbering::{APPLY, REVIEW};
use crate::assets::storage::{Copying, Found, Moved, look, relocate, set_aside};
use crate::assets::tests::{Fixture, PROJECT, ended, rename};
use crate::filesystem::workspace::ContainedRoot;
use crate::persistence::assets::Facts;
use crate::persistence::assets::batch::{AskedBatch, Batched, PlannedBatch, Step as Taken, private};
use crate::persistence::records::OperationId;
use crate::projects::storage::fault;
use crate::scan::root::Root;

const LABEL: &str = "projects";

/// A batch whose job is gone: it is recorded, and nothing of it was done yet.
struct Left {
    fx: Fixture,
    id: OperationId,
    aside: String,
    batch: Arc<Batched>,
    steps: Vec<Taken>,
    files: Vec<Facts>,
    before: (Vec<String>, Vec<String>),
}

impl Left {
    fn new(kind: Kind, names: &[&str]) -> Left {
        Left::of(kind, names, &["a.png", "b.png", "art/c.png"])
    }

    fn of(kind: Kind, names: &[&str], paths: &[&str]) -> Left {
        let fx = Fixture::new();
        // The database has a few assets of others already.
        let first = if paths.len() > 50 { 1001 } else { 1 };
        for (id, path) in (first..).zip(paths) {
            fx.asset(id, path);
        }
        let count = if kind == Kind::Rename { names.len() } else { paths.len() - 1 };
        let asked = AskedBatch {
            kind,
            project: PROJECT,
            assets: (first..first + count as i64).collect(),
            into: matches!(kind, Kind::Move | Kind::Copy).then_some(3),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            reviewed: Vec::new(),
            numbering: None,
        };
        let planned = fx.db.store.plan_asset_batch(&asked).unwrap().unwrap();
        let PlannedBatch::Batch { batch, code: None, .. } = planned else { panic!("{planned:?}") };
        let all = |leg| (0..count as u32).map(|member| Taken { member, leg }).collect();
        let steps: Vec<Taken> = match kind {
            Kind::Move => all(Leg::Whole),
            Kind::Copy => all(Leg::Back),
            Kind::Delete => all(Leg::Aside),
            Kind::Rename => ordered(&batch),
        };
        let id = OperationId::parse(&"c".repeat(32)).unwrap();
        let before = (fx.files(), fx.rows());
        let mut left = Left { aside: kind.aside(&id), fx, id, batch: Arc::new(batch), steps, files: Vec::new(), before };
        left.files = (0..count).map(|member| left.file(&left.batch.members[member].from.clone())).collect();
        let (batch, steps, files, id) = (Arc::clone(&left.batch), left.steps.clone(), left.files.clone(), left.id.clone());
        assert!(left.fx.db.write(|w| w.admit_asset_batch(&id, LABEL, &batch, &steps, &files)).is_ok());
        left
    }

    fn root(&self) -> ContainedRoot {
        Root::open(self.fx.composition.projects(), PROJECT, &self.batch.directory, &self.batch.owner).unwrap().directory
    }

    fn file(&self, path: &str) -> Facts {
        match look(&self.root(), path) {
            Found::File(file) => file,
            found => panic!("{path}: {found:?}"),
        }
    }

    /// Takes the first `count` steps.
    fn take(&mut self, count: usize) {
        let root = self.root();
        for step in &self.steps[..count] {
            let (from, to) = self.batch.ends(&self.aside, *step);
            let Moved::There(now) = relocate(&root, &from, &to, &self.files[step.member as usize]) else { panic!("{from} to {to}") };
            self.files[step.member as usize] = now;
        }
    }

    /// Makes the first `count` copies under their private names.
    fn copy(&mut self, count: usize) {
        let root = self.root();
        for member in 0..count {
            let to = private(&self.aside, member as u32);
            let mut copying = Copying::begin(&root, &self.batch.members[member].from, &to, &self.files[member]).unwrap();
            while !copying.go_on(&mut [0; 64]).unwrap() {}
            drop(copying);
            self.files[member] = self.file(&to);
        }
    }

    fn register(&mut self) {
        let (batch, steps, files, id) = (Arc::clone(&self.batch), self.steps.len(), self.files.clone(), self.id.clone());
        assert!(self.fx.db.write(|w| w.register_asset_batch(&id, &batch, steps, &files)).is_ok());
    }

    /// It is resolved: everything is as it was, and nothing is left of it.
    fn taken_back(&self, what: &str) {
        recover(&self.fx, 1);
        assert_eq!((self.fx.files(), self.fx.rows()), self.before, "{what}");
        assert_eq!(self.fx.operations(), ["settled compensated 1"], "{what}");
        assert!(!self.fx.root().join(&self.aside).exists(), "{what}");
        let events = self.fx.events();
        assert_eq!(events.iter().filter(|event| event.contains("asset.interruption.resolved")).count(), 1, "{what}: {events:?}");
        assert!(events.iter().all(|event| !event.contains("asset.bulk") && !event.contains("asset.renamed")), "{what}: {events:?}");
        self.fx.idle();
    }
}

#[test]
fn an_interrupted_batch_is_taken_back_from_every_step_it_came_to() {
    for taken in 0..=2 {
        let mut left = Left::new(Kind::Move, &[]);
        left.take(taken);
        left.taken_back(&format!("{taken} moved"));

        let mut left = Left::new(Kind::Delete, &[]);
        set_aside(&left.root(), &left.aside).unwrap();
        left.take(taken);
        left.taken_back(&format!("{taken} set aside"));

        let mut left = Left::new(Kind::Copy, &[]);
        set_aside(&left.root(), &left.aside).unwrap();
        left.copy(taken);
        left.taken_back(&format!("{taken} copied"));

        let mut left = Left::new(Kind::Copy, &[]);
        set_aside(&left.root(), &left.aside).unwrap();
        left.copy(2);
        let (files, id) = (left.files.clone(), left.id.clone());
        left.fx.db.write(|w| w.stage_asset_copies(&id, &files));
        left.take(taken);
        left.taken_back(&format!("{taken} copies named"));
    }
    // Two that go round with one that waits for them.
    let names = ["b", "a", "x"];
    let paths = ["a.png", "b.png", "art/c.png"];
    for taken in 0..=4 {
        for parted in [true, false] {
            let mut left = Left::of(Kind::Rename, &names, &paths);
            assert_eq!(left.steps.len(), 4);
            set_aside(&left.root(), &left.aside).unwrap();
            left.take(taken);
            if !parted {
                // Nothing is in it any more, or yet.
                let gone = std::fs::remove_dir(left.fx.root().join(&left.aside)).is_ok();
                assert_eq!(gone, taken == 0 || taken >= 3, "{taken}");
            }
            left.taken_back(&format!("{taken} renamed, {parted}"));
        }
    }
}

/// Between the two names a file has for a moment on storage that cannot refuse
/// to replace.
#[test]
fn a_file_with_two_names_loses_the_one_it_was_to_have() {
    for kind in [Kind::Move, Kind::Delete, Kind::Copy] {
        let mut left = Left::new(kind, &[]);
        if kind != Kind::Move {
            set_aside(&left.root(), &left.aside).unwrap();
        }
        if kind == Kind::Copy {
            left.copy(2);
            let (files, id) = (left.files.clone(), left.id.clone());
            left.fx.db.write(|w| w.stage_asset_copies(&id, &files));
        }
        let (from, to) = left.batch.ends(&left.aside, left.steps[0]);
        std::fs::hard_link(left.fx.root().join(from), left.fx.root().join(to)).unwrap();
        left.taken_back(kind.name());
    }
}

/// The records have changed: the files of the deleted assets go for good.
#[test]
fn a_registered_deletion_is_finished() {
    for gone in 0..=2 {
        let mut left = Left::new(Kind::Delete, &[]);
        set_aside(&left.root(), &left.aside).unwrap();
        left.take(2);
        left.register();
        for member in 0..gone {
            std::fs::remove_file(left.fx.root().join(private(&left.aside, member))).unwrap();
        }
        assert_eq!(left.fx.operations(), ["cleanup - 0"]);
        // A file that has a name of theirs since is nobody's concern.
        std::fs::write(left.fx.root().join("a.png"), "new").unwrap();
        recover(&left.fx, 1);
        assert_eq!((left.fx.files(), left.fx.rows()), (vec!["a.png=new".to_owned(), "art/c.png=art/c.png".to_owned()], vec!["3 art/c.png 3 1".to_owned()]), "{gone}");
        assert_eq!(left.fx.operations(), ["settled completed 1"], "{gone}");
        assert!(!left.fx.root().join(&left.aside).exists());
    }
}

/// One that was committed whole has ended, and nothing of it is touched.
#[test]
fn a_registered_batch_is_not_taken_back() {
    let mut left = Left::new(Kind::Move, &[]);
    left.take(2);
    left.register();
    let after = (left.fx.files(), left.fx.rows());
    recover(&left.fx, 1);
    assert_eq!((left.fx.files(), left.fx.rows()), after);
    assert_eq!(left.fx.rows()[0], "1 art/a.png 3 1");
}

/// Whoever has a name since keeps it. The file that wants it back stays
/// protected and is tried again, and the others are back at once.
#[test]
fn a_file_whose_name_is_taken_waits_for_it_alone() {
    for kind in [Kind::Move, Kind::Delete] {
        let mut left = Left::new(kind, &[]);
        if kind == Kind::Delete {
            set_aside(&left.root(), &left.aside).unwrap();
        }
        left.take(2);
        let at = left.fx.root().join("a.png");
        std::fs::write(&at, "new here").unwrap();
        recover(&left.fx, 1);
        assert_eq!(left.fx.operations(), ["attention - 0 pending"]);
        let files = left.fx.files();
        assert!(files.contains(&"a.png=new here".to_owned()) && files.contains(&"b.png=b.png".to_owned()), "{files:?}");
        assert_eq!(ended(&left.fx.run(&rename(2, "d.png"))), ("done", None));
        assert_eq!(ended(&left.fx.run(&rename(3, "A.PNG"))).0, if kind == Kind::Move { "refused" } else { "done" });
        std::fs::remove_file(&at).unwrap();
        recover(&left.fx, 1);
        assert!(left.fx.files().contains(&"a.png=a.png".to_owned()), "{:?}", left.fx.files());
        assert_eq!(left.fx.operations()[0], "settled compensated 1");
        assert!(!left.fx.root().join(&left.aside).exists());
    }
}

/// A file of a circle that cannot leave its new name is not given up for lost at
/// its private one.
#[test]
fn a_file_on_its_way_through_its_private_name_is_not_lost() {
    let mut left = Left::of(Kind::Rename, &["b", "a"], &["a.png", "b.png"]);
    set_aside(&left.root(), &left.aside).unwrap();
    left.take(3);
    fault::arm(&left.fx.root(), "rename", |name| name == "b.png");
    recover(&left.fx, 1);
    assert_eq!(left.fx.operations(), ["attention - 0 pending"]);
    assert_eq!(left.fx.files(), ["a.png=b.png", "b.png=a.png"]);
    fault::clear(&left.fx.root());
    recover(&left.fx, 1);
    assert_eq!((left.fx.files(), left.fx.rows()), left.before);
    assert_eq!(left.fx.operations(), ["settled compensated 1"]);
}

/// What somebody did with a file meanwhile stays as it is.
#[test]
fn what_was_changed_since_is_kept() {
    // The copy was edited: it is a file of the user's now.
    let mut left = Left::new(Kind::Copy, &[]);
    set_aside(&left.root(), &left.aside).unwrap();
    left.copy(2);
    let (files, id) = (left.files.clone(), left.id.clone());
    left.fx.db.write(|w| w.stage_asset_copies(&id, &files));
    left.take(2);
    std::fs::write(left.fx.root().join("art/a.png"), "edited since").unwrap();
    recover(&left.fx, 1);
    assert_eq!(left.fx.files(), ["a.png=a.png", "art/a.png=edited since", "art/c.png=art/c.png", "b.png=b.png"]);
    assert_eq!((left.fx.operations(), left.fx.rows()), (vec!["settled kept 1".to_owned()], left.before.1));

    // A file is gone from both of its names.
    let mut left = Left::new(Kind::Move, &[]);
    left.take(2);
    std::fs::rename(left.fx.root().join("art/a.png"), left.fx.root().join("elsewhere.png")).unwrap();
    recover(&left.fx, 1);
    assert_eq!(left.fx.files(), ["art/c.png=art/c.png", "b.png=b.png", "elsewhere.png=a.png"]);
    assert_eq!(left.fx.operations(), ["settled kept 1"]);
}

/// Storage that does not answer ends nothing, and its answer ends it.
#[test]
fn what_storage_does_not_tell_is_looked_at_again() {
    let mut left = Left::new(Kind::Move, &[]);
    left.take(2);
    fault::arm(&left.fx.root(), "look", |name| name == "art/a.png");
    recover(&left.fx, 1);
    assert_eq!(left.fx.operations(), ["attention - 0 pending"]);
    fault::clear(&left.fx.root());
    recover(&left.fx, 1);
    assert_eq!((left.fx.files(), left.fx.rows()), left.before);
    assert_eq!(left.fx.operations(), ["settled compensated 1"]);
}

const CIRCLE: [&str; 4] = ["art/c.png=art/c.png", "art/x-art-01.png=art/x-art-01.png", "art/x-art-02.png=art/x-art-02.png", "art/x-art-03.png=new"];

/// An Auto Rename that went once around a circle and was taken back, since a name
/// was taken meanwhile. Every file has its old name and none is protected, but the
/// storage does not let the empty private directory go: that is told.
fn circled() -> (Fixture, std::path::PathBuf) {
    let fx = Fixture::new();
    for (id, path) in (1..).zip(["art/x-art-02.png", "art/x-art-01.png", "art/c.png"]) {
        fx.asset(id, path);
    }
    let mut asked = serde_json::json!({ "operation": REVIEW, "project": PROJECT, "category": 3, "assets": [1, 2, 3] });
    asked["reviewed"] = fx.run(&asked)["numbered"]["review"].clone();
    asked["operation"] = APPLY.into();
    let (taken, rows) = (fx.root().join("art/x-art-03.png"), fx.rows());
    fx.once("moved", move || std::fs::write(taken, "new").unwrap());
    fault::arm(&fx.root(), "clear", |_| true);
    assert_eq!(ended(&fx.run(&asked)), ("refused", Some("STALE_PLAN")));
    let aside = std::fs::read_dir(fx.root()).unwrap().map(|entry| entry.unwrap().path());
    let aside: Vec<_> = aside.filter(|path| path.file_name().unwrap().to_string_lossy().starts_with(".creatorcrate-rename-")).collect();
    let [aside] = &aside[..] else { panic!("{aside:?}") };
    assert_eq!(std::fs::read_dir(aside).unwrap().count(), 0);
    assert_eq!((fx.rows(), fx.files()), (rows, CIRCLE.map(str::to_owned).to_vec()));
    let aside = aside.clone();
    (fx, aside)
}

/// The circle is undone and all that is left of it is its directory.
fn only_its_directory_is_left(fx: &Fixture) {
    assert_eq!(fx.operations(), ["attention - 0"]);
    assert_eq!(fx.db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1 OR state <> 'not_applied'"), 0);
}

fn resolved(fx: &Fixture) -> usize {
    fx.events().iter().filter(|event| event.contains("asset.interruption.resolved")).count()
}

/// "Check again", as a client asks for it: what it says of each operation it
/// looked at.
fn checked(fx: &Fixture, submission: u64) -> Vec<String> {
    let project = PROJECT.to_string();
    let asked = serde_json::json!({
        "kind": "recovery", "project": project, "action": "check",
        "scope": { "project_id": PROJECT, "directory": "000020-x", "archived": false },
    });
    let request = crate::recovery::job::parse(asked.as_object().unwrap(), &project, &fx.engine).unwrap();
    let job = fx.engine.submit(submission, &project, crate::recovery::job::work(&fx.composition, request)).unwrap().id;
    let ended = crate::category::tests::terminal(&fx.engine, job);
    match ended.result.as_ref().unwrap().0.downcast_ref() {
        Some(crate::recovery::job::Outcome::Checked { reports, .. }) => reports.iter().map(|report| format!("{:?} {:?}", report.phase, report.conditions)).collect(),
        _ => panic!("{:?}", ended.state),
    }
}

/// A refusal that passes: the same session takes the directory away, and nothing
/// is told to be resolved before.
#[test]
fn a_directory_the_storage_kept_for_a_moment_goes_by_itself() {
    let (fx, aside) = circled();
    only_its_directory_is_left(&fx);
    fault::clear(&fx.root());
    let mut refusals = 1;
    fault::arm(&fx.root(), "clear", move |_| {
        refusals -= 1;
        refusals >= 0
    });
    recover(&fx, 1);
    only_its_directory_is_left(&fx);
    assert!(aside.exists() && resolved(&fx) == 0);
    recover(&fx, 1);
    assert_eq!((fx.operations(), aside.exists(), resolved(&fx)), (vec!["settled compensated 1".to_owned()], false, 1));
    assert_eq!(fx.files(), CIRCLE);
    fx.idle();
}

/// One that lasts is tried a few times, holds up nothing and is told as what it
/// is; "Check again" ends it once it has passed.
#[test]
fn a_directory_the_storage_keeps_is_not_tried_without_an_end() {
    let (fx, aside) = circled();
    fault::clear(&fx.root());
    std::fs::write(aside.join("theirs.txt"), "theirs").unwrap();
    assert_eq!(attempts(&fx, 7), 3);
    only_its_directory_is_left(&fx);
    let name = aside.file_name().unwrap().to_string_lossy();
    let why = format!("Attention [Residue(\"{name}: the private directory could not be taken away; no file of the project waits for it\")]");
    assert_eq!(ended(&fx.run(&rename(3, "d.png"))), ("done", None), "nothing of it is protected");
    assert_eq!((checked(&fx, 900), resolved(&fx)), (vec![why], 0));
    assert_eq!(fx.operations(), ["attention - 0", "settled completed 1"]);
    assert_eq!(std::fs::read_to_string(aside.join("theirs.txt")).unwrap(), "theirs");

    std::fs::remove_file(aside.join("theirs.txt")).unwrap();
    assert_eq!(checked(&fx, 901), ["Settled []"]);
    assert_eq!((&fx.operations()[0][..], aside.exists(), resolved(&fx)), ("settled compensated 1", false, 1));
}

/// Storage that does not tell is waited for however long that lasts.
#[test]
fn a_directory_the_storage_does_not_tell_of_is_waited_for() {
    let (fx, aside) = circled();
    fault::clear(&fx.root());
    let other = aside.join("theirs.txt");
    std::fs::write(&other, "theirs").unwrap();
    fault::arm(&fx.root(), "look", |name| name.starts_with(".creatorcrate-rename-"));
    assert_eq!(attempts(&fx, 6), 6);
    only_its_directory_is_left(&fx);
    fault::clear(&fx.root());
    std::fs::remove_file(other).unwrap();
    recover(&fx, 1);
    assert_eq!((fx.operations(), aside.exists()), (vec!["settled compensated 1".to_owned()], false));
}

/// Has a project scan of `fx` run, and tells how many files it added.
fn scanned(fx: &Fixture, submission: u64) -> i64 {
    let asked = crate::scan::Asked { project: PROJECT, log: "activity", request: None, scheduled: None };
    let work = crate::jobs::Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(&fx.composition), asked)));
    let job = fx.engine.submit(submission, &crate::scan::grant(PROJECT), work).unwrap().id;
    let told = crate::scan::summary(crate::category::tests::terminal(&fx.engine, job).result.as_ref().unwrap()).unwrap()["project_scan"].clone();
    assert_eq!((&told["outcome"], &told["removed"]), (&serde_json::json!("completed"), &serde_json::json!(0)), "{told}");
    told["added"].as_i64().unwrap()
}

/// Copies of assets 1 and 2 that could be neither recorded nor taken away
/// again, as their job left them; and what there was before.
fn stranded() -> (Fixture, (Vec<String>, Vec<String>)) {
    let fx = Fixture::new();
    for (id, path) in (1..).zip(["a.png", "b.png", "art/c.png"]) {
        fx.asset(id, path);
    }
    let before = (fx.files(), fx.rows());
    fx.sql("CREATE TRIGGER refuse BEFORE INSERT ON assets BEGIN SELECT RAISE(ABORT, 'refused'); END");
    fault::arm(&fx.root(), "discard", |name| name.starts_with("art/"));
    let told = fx.run(&crate::assets::batch::tests::copies(&[1, 2], Some(3)));
    assert_eq!(told["outcome"], "recovery_required", "{told}");
    fx.sql("DROP TRIGGER refuse");
    waiting(&fx, 2, "told");
    (fx, before)
}

/// `count` copies are there, and each is pending with what it is recognized by.
fn waiting(fx: &Fixture, count: i64, what: &str) {
    assert_eq!(fx.operations(), ["attention - 0 pending"], "{what}");
    let kept = "SELECT count(*) FROM native_operation_items WHERE state = 'uncertain' AND pending = 1 AND stage_name = ordinal AND stage_length = 5 AND json_array_length(detail) = 5";
    assert_eq!(fx.db.number(kept), count, "{what}");
    assert_eq!(fx.files(), ["a.png=a.png", "art/a.png=a.png", "art/b.png=b.png", "art/c.png=art/c.png", "b.png=b.png"], "{what}");
}

/// A copy that cannot be taken away stays recognized for as long as that lasts,
/// however often it is looked at. Then it goes, and a scan finds nothing new.
#[test]
fn a_copy_that_cannot_be_taken_away_is_never_taken_for_undone() {
    let (fx, before) = stranded();
    for point in ["discard", "look"] {
        fault::clear(&fx.root());
        fault::arm(&fx.root(), point, |name| name.starts_with("art/"));
        for look in 0..2 {
            recover(&fx, 1);
            waiting(&fx, 2, &format!("{point} {look}"));
        }
    }
    // One of them can go before the other.
    fault::clear(&fx.root());
    fault::arm(&fx.root(), "discard", |name| name == "art/b.png");
    recover(&fx, 1);
    assert_eq!(fx.operations(), ["attention - 0 pending"]);
    assert_eq!(fx.files(), ["a.png=a.png", "art/b.png=b.png", "art/c.png=art/c.png", "b.png=b.png"]);
    assert_eq!(fx.db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 1);
    fault::clear(&fx.root());
    recover(&fx, 1);
    assert_eq!(((fx.files(), fx.rows()), fx.operations()), (before.clone(), vec!["settled compensated 1".to_owned()]));
    assert_eq!((scanned(&fx, 90), fx.rows()), (0, before.1));
}

/// One that somebody changed while it waited is a file of theirs, and the
/// others go.
#[test]
fn a_waiting_copy_that_was_changed_is_kept() {
    let (fx, before) = stranded();
    fault::clear(&fx.root());
    std::fs::write(fx.root().join("art/a.png"), "edited since").unwrap();
    recover(&fx, 1);
    assert_eq!(fx.files(), ["a.png=a.png", "art/a.png=edited since", "art/c.png=art/c.png", "b.png=b.png"]);
    assert_eq!((fx.operations(), fx.rows()), (vec!["settled kept 1".to_owned()], before.1));
    assert_eq!(scanned(&fx, 90), 1, "it is a file like any other");
}

/// A copy whose record does not tell what it is recognized by may be there, so
/// nothing is decided of it.
#[test]
fn a_copy_that_is_not_recognized_is_not_given_up() {
    for damage in ["detail = 'why'", "detail = 'why', stage_name = NULL, stage_length = NULL"] {
        let (fx, _) = stranded();
        fault::clear(&fx.root());
        fx.sql(&format!("UPDATE native_operation_items SET {damage}"));
        recover(&fx, 2);
        assert_eq!(fx.operations(), ["attention - 0 pending"], "{damage}");
        assert_eq!(fx.db.number("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 2, "{damage}");
        assert_eq!(fx.files().len(), 5, "{damage}");
    }
}

/// Every other kind tells its files by what was recorded before they moved,
/// which nothing that becomes of them changes.
#[test]
fn a_file_that_waits_is_recognized_whatever_its_batch_does() {
    let recorded = |left: &mut Left| {
        let id = left.id.clone();
        left.fx.db.write(|w| w.unreturned_asset_files(&id, false, None))
    };
    for kind in [Kind::Move, Kind::Copy, Kind::Delete, Kind::Rename] {
        let mut left = Left::of(kind, if kind == Kind::Rename { &["b", "a"] } else { &[] }, &["a.png", "b.png", "art/c.png"]);
        let id = left.id.clone();
        if kind == Kind::Copy {
            let files = left.files.clone();
            left.fx.db.write(|w| w.stage_asset_copies(&id, &files));
        }
        let before = recorded(&mut left);
        assert!(before.len() >= 2 && before.iter().all(|file| file.file.is_some()), "{kind:?}: {before:?}");
        let astray: Vec<_> = (0..before.len() as u32).rev().map(|ordinal| (ordinal, Ending::Astray)).collect();
        for _ in 0..2 {
            left.fx.db.write(|w| w.end_asset_steps(&id, &astray, Some("a file could not be put back")));
            assert_eq!(left.fx.db.write(|w| w.end_asset_batch(&id, false)), None, "{kind:?}");
            assert_eq!(recorded(&mut left), before, "{kind:?}");
        }
    }
}

/// A batch of many pages holds no more than one of them, whatever its size.
#[test]
fn a_batch_of_any_size_is_resolved_a_page_at_a_time() {
    use crate::allocations::measure;
    let paths: Vec<String> = (0..301).map(|n| format!("{n:03}.png")).collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let mut left = Left::of(Kind::Move, &[], &paths);
    left.take(250);
    left.taken_back("250 of 300 moved");

    let mut left = Left::of(Kind::Delete, &[], &paths);
    set_aside(&left.root(), &left.aside).unwrap();
    left.take(300);
    left.register();
    recover(&left.fx, 1);
    assert_eq!((left.fx.files().len(), left.fx.operations()), (1, vec!["settled completed 1".to_owned()]));

    // Of the longest names there are, a page has one item.
    let long = |n: u8| format!("art/{}{n}", format!("{}/", "\u{1}".repeat(249)).repeat(16));
    let mut fx = Fixture::new();
    for n in 1..=9u8 {
        fx.db.conn().execute("INSERT INTO assets (id, project_id, category_id, relative_path, nested_path, filename, is_present) VALUES (?1, 20, 3, ?2, '', ?1, 1)", rusqlite::params![n, long(n)]).unwrap();
    }
    let asked = AskedBatch { kind: Kind::Rename, project: PROJECT, assets: (1..=9).collect(), into: None, names: (1..=9).map(|n| format!("n{n}")).collect(), reviewed: Vec::new(), numbering: None };
    let PlannedBatch::Batch { batch, .. } = fx.db.store.plan_asset_batch(&asked).unwrap().unwrap() else { panic!() };
    let id = OperationId::parse(&"c".repeat(32)).unwrap();
    let steps = ordered(&batch);
    assert!(fx.db.write(|w| w.admit_asset_batch(&id, LABEL, &batch, &steps, &[Facts::default(); 9])).is_ok());
    let (page, reading, kept) = measure(|| fx.db.write(|w| w.unreturned_asset_files(&id, false, None)));
    assert!((1..9).contains(&page.len()), "{}", page.len());
    let reserved = crate::generated::registration::RECOVERED_STRUCTURE_BYTES;
    assert!(reading + kept.unsigned_abs() < reserved, "{reading} and {kept} of {reserved}");
}

/// A batch under way is owned by its job, so the schedule leaves it alone.
#[test]
fn a_batch_that_is_under_way_is_not_recovered() {
    let fx = Fixture::new();
    fx.asset(1, "a.png");
    fx.asset(2, "b.png");
    let (path, composition, engine) = (fx.db.path.clone(), Arc::clone(&fx.composition), Arc::downgrade(&fx.engine));
    fx.once("moved", move || {
        let engine = engine.upgrade().unwrap();
        let generation = crate::persistence::tests::GENERATION;
        let reads = Arc::new(crate::reads::Reads::start(&path, generation, Arc::clone(engine.resources())).unwrap());
        let mut driven = crate::recovery::automatic::tests::Driven::new(&engine, &reads, &composition);
        driven.rest(1);
        assert!(!driven.entered().is_empty(), "it was found");
    });
    assert_eq!(ended(&fx.run(&crate::assets::batch::tests::moves(&[1, 2], Some(3)))), ("done", None));
    assert_eq!(fx.operations(), ["settled completed 1"]);
}

/// A record that does not tell what the batch did is left as it is.
#[test]
fn a_record_that_does_not_tell_its_batch_is_not_acted_on() {
    let mut left = Left::new(Kind::Move, &[]);
    left.take(1);
    let files = left.fx.files();
    left.fx.sql("UPDATE native_operations SET registration_context = '{\"asset_batch\":{\"version\":9}}'");
    recover(&left.fx, 2);
    assert_eq!((left.fx.operations(), left.fx.files()), (vec!["executing - 0 pending".to_owned()], files));
}
