//! Recoveries end to end over a real engine, its write owner and real files.

use std::cell::Cell;
use std::os::unix::fs::symlink;
use std::time::Duration;

use super::super::background::tests::run;
use super::super::entry::fault;
use super::super::tests::{Fixture, marker_text, token};
use super::*;
use crate::category::tests::terminal;
use crate::jobs::{Engine, JobState, Work};
use crate::persistence::ownership::Lifecycle;
use crate::persistence::tests::GENERATION;
use crate::reads::Reads;

struct Recovery {
    fx: Fixture,
    submissions: Cell<u64>,
}

impl std::ops::Deref for Recovery {
    type Target = Fixture;

    fn deref(&self) -> &Fixture {
        &self.fx
    }
}

impl Recovery {
    fn new() -> Recovery {
        Recovery { fx: Fixture::new(), submissions: Cell::default() }
    }

    /// With every project looked at by adoption already.
    fn adopted(prepare: impl FnOnce(&Fixture)) -> Recovery {
        let recovery = Recovery::new();
        prepare(&recovery);
        run(&recovery, Lifecycle::Adoption, true);
        recovery
    }

    fn seen(&self, id: i64) -> Option<Value> {
        observe(&self.composition, GENERATION, id).unwrap().map(|seen| seen.told())
    }

    fn confirmed(&self, id: i64) -> String {
        self.seen(id).unwrap()["status_version"].as_str().unwrap().to_owned()
    }

    fn recover_as(&self, id: i64, version: &str) -> Value {
        self.submissions.set(self.submissions.get() + 1);
        let asked = json!({ "project": id.to_string(), "status_version": version });
        let asked = parse(asked.as_object().unwrap()).unwrap();
        let work = Work::Continuation(Box::new(Recovering::new(Arc::clone(&self.composition), asked)));
        let job = self.engine.submit(self.submissions.get(), &grant(id), work).unwrap().id;
        let settled = terminal(&self.engine, job);
        assert_eq!(settled.state, JobState::Succeeded);
        let told = settled.result.as_ref().and_then(summary).unwrap()[KIND].clone();
        self.engine.release(job).unwrap();
        for resource in [Resource::Structures, Resource::DatabaseRequests] {
            assert_eq!(self.engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
        told
    }

    fn recover(&self, id: i64) -> Value {
        self.recover_as(id, &self.confirmed(id))
    }
}

/// `action reason plan binding marker`.
fn standing(told: &Value) -> String {
    ["action", "reason", "plan", "binding", "marker"].map(|name| told[name].as_str().unwrap_or("-")).join(" ")
}

#[test]
fn every_plan_ends_with_the_row_and_the_marker_agreeing() {
    type Case = (&'static str, fn(&Fixture, i64), Option<i64>);
    // The plan, what it is recovered from, and the token that must survive.
    let cases: &[Case] = &[
        ("recover manifest-missing create-marker - missing", |_, _| {}, None),
        ("recover manifest-missing adopt-marker - unclaimed", |fx, id| fx.write(id, ".creatorcrate-owner", marker_text(&token(500 + id))), Some(500)),
        ("recover manifest-missing publish-pending pending missing", |fx, id| fx.own(id, &token(id), "pending"), Some(0)),
        ("recover bound-marker-missing restore-marker bound missing", |fx, id| fx.own(id, &token(id), "bound"), Some(0)),
        ("recover marker-malformed replace-marker - malformed", |fx, id| fx.write(id, ".creatorcrate-owner", "nothing"), None),
        ("recover marker-malformed replace-marker - malformed", |fx, id| fx.write(id, ".creatorcrate-owner", "x".repeat(9_000)), None),
        ("recover pending-marker-mismatch replace-marker pending different", |fx, id| {
            fx.own(id, &token(id), "pending");
            fx.write(id, ".creatorcrate-owner", marker_text(&token(700 + id)));
        }, Some(0)),
        ("recover bound-marker-mismatch replace-marker bound different", |fx, id| {
            fx.own(id, &token(id), "bound");
            fx.write(id, ".creatorcrate-owner", marker_text(&token(800 + id)));
        }, Some(0)),
    ];
    let fx = Recovery::adopted(|fx| {
        for (id, (_, prepare, _)) in (1..).zip(cases) {
            fx.project(id);
            fx.write(id, "art.png", "x");
            prepare(fx, id);
        }
    });
    for (id, (expected, _, kept)) in (1i64..).zip(cases) {
        let before = fx.seen(id).unwrap();
        assert_eq!(standing(&before), *expected, "case {id}");
        let told = fx.recover(id);
        let plan = expected.split(' ').nth(2).unwrap();
        let cleanup = if plan == "replace-marker" { "removed" } else { "none" };
        assert_eq!((&told["outcome"], &told["plan"], &told["cleanup"], &told["code"]), (&json!("recovered"), &json!(plan), &json!(cleanup), &Value::Null), "case {id}: {told}");
        assert_eq!(standing(&told["recovery"]), "none bound - bound matching", "case {id}");
        let (now, state) = fx.row(id).unwrap();
        assert_eq!((state.as_str(), fx.marker(id)), ("bound", Some(marker_text(&now))), "case {id}");
        if let Some(from) = kept {
            assert_eq!(now, token(from + id), "case {id}");
        }
        assert_eq!(fx.left(Lifecycle::Adoption, id), None);
        assert_eq!(fx.names(id), [".creatorcrate-owner", "art.png"], "case {id}: nothing is left aside");
    }
    let recovered = fx.events().into_iter().filter(|event| event.starts_with("info projects.ownership.recovered")).count();
    assert_eq!(recovered, cases.len());
}

/// An interruption after the marker is completed. Adoption does that by
/// itself, so it is offered only once adoption gave the project up.
#[test]
fn a_binding_left_pending_is_adoptions_first() {
    let fx = Recovery::adopted(|fx| drop(fx.project(1)));
    fx.sql("DELETE FROM app_meta WHERE key GLOB 'project_ownership.adoption.v1.project.*'");
    fx.own(1, &token(1), "pending");
    fx.write(1, ".creatorcrate-owner", marker_text(&token(1)));
    assert_eq!(standing(&fx.seen(1).unwrap()), "retry-later automatic-adoption-pending - pending matching");
    let refused = fx.recover(1);
    assert_eq!((&refused["code"], &refused["reason"]), (&json!("RECOVERY_UNAVAILABLE"), &json!("automatic-adoption-pending")));
    fx.sql(r#"INSERT INTO app_meta VALUES ('project_ownership.adoption.v1.project.1', '{"version":1,"status":"recovery-required","reason":"marker-write-remnant","updatedAt":"2026-01-01T00:00:00.000Z"}')"#);
    assert_eq!(fx.recover(1)["plan"], "complete-pending");
    assert_eq!(fx.row(1).unwrap(), (token(1), "bound".to_owned()));
}

#[test]
fn what_cannot_be_recovered_is_refused_and_nothing_of_it_changes() {
    type Case = (&'static str, &'static str, fn(&Fixture, i64));
    let cases: &[Case] = &[
        ("RECOVERY_BLOCKED", "marker-unsafe", |fx, id| symlink("x", fx.path(id).join(".creatorcrate-owner")).unwrap()),
        ("RECOVERY_BLOCKED", "marker-unsafe", |fx, id| std::fs::create_dir(fx.path(id).join(".creatorcrate-owner")).unwrap()),
        ("RECOVERY_BLOCKED", "marker-token-in-use", |fx, id| fx.write(id, ".creatorcrate-owner", marker_text(&token(100)))),
        ("RECOVERY_BLOCKED", "project-directory-invalid", |fx, id| fx.sql(&format!("UPDATE projects SET project_dir = '../x' WHERE id = {id}"))),
        ("RECOVERY_BLOCKED", "project-directory-unsafe", |fx, id| {
            std::fs::remove_dir(fx.path(id)).unwrap();
            std::fs::write(fx.path(id), "a file").unwrap();
        }),
        ("RECOVERY_BLOCKED", "binding-without-directory", |fx, id| {
            fx.own(id, &token(id), "bound");
            fx.sql(&format!("UPDATE projects SET project_dir = NULL WHERE id = {id}"));
        }),
        ("RECOVERY_UNAVAILABLE", "project-directory-missing", |fx, id| std::fs::remove_dir(fx.path(id)).unwrap()),
        ("RECOVERY_NOT_REQUIRED", "not-required", |fx, id| fx.sql(&format!("UPDATE projects SET project_dir = NULL WHERE id = {id}"))),
        ("RECOVERY_NOT_REQUIRED", "bound", |fx, id| {
            fx.own(id, &token(id), "bound");
            fx.write(id, ".creatorcrate-owner", marker_text(&token(id)));
        }),
    ];
    let fx = Recovery::adopted(|fx| {
        fx.bound(100);
        for (id, (.., prepare)) in (1..).zip(cases) {
            fx.project(id);
            prepare(fx, id);
        }
    });
    for (id, (code, reason, _)) in (1i64..).zip(cases) {
        let (row, marker) = (fx.row(id), fx.marker(id));
        let told = fx.recover(id);
        assert_eq!((&told["outcome"], &told["code"], &told["reason"]), (&json!("refused"), &json!(code), &json!(reason)), "case {id}: {told}");
        assert_eq!((fx.row(id), fx.marker(id)), (row, marker), "case {id}");
        assert!(told["recovery"]["status_version"].is_string());
    }
    assert_eq!(fx.recover_as(4_000, &"0".repeat(32))["code"], "PROJECT_NOT_FOUND");
    assert_eq!(fx.seen(4_000), None);
}

/// What was confirmed is exactly what is recovered: anything that changed since
/// refuses it, and the answer tells the project as it is.
#[test]
fn a_confirmation_is_of_exactly_what_was_shown() {
    let changes: &[fn(&Fixture)] = &[
        |fx| fx.write(1, ".creatorcrate-owner", "malformed otherwise"),
        |fx| fx.write(1, ".creatorcrate-owner", marker_text(&token(5))),
        |fx| std::fs::remove_file(fx.path(1).join(".creatorcrate-owner")).unwrap(),
        |fx| fx.own(1, &token(1), "pending"),
        |fx| fx.sql("DELETE FROM app_meta WHERE key GLOB 'project_ownership.adoption.v1.project.*'"),
    ];
    for (index, change) in changes.iter().enumerate() {
        let fx = Recovery::adopted(|fx| {
            fx.project(1);
            fx.write(1, ".creatorcrate-owner", "malformed");
        });
        let version = fx.confirmed(1);
        assert_eq!(version, fx.confirmed(1), "it stays the same while nothing changes");
        change(&fx);
        let (row, marker) = (fx.row(1), fx.marker(1));
        let told = fx.recover_as(1, &version);
        assert_eq!(told["code"], "RECOVERY_STATE_CHANGED", "change {index}: {told}");
        assert_eq!(told["recovery"]["status_version"], fx.confirmed(1).as_str());
        assert_eq!((fx.row(1), fx.marker(1)), (row, marker), "change {index}");
    }
    for asked in [json!({ "project": "1" }), json!({ "project": 1, "status_version": "0".repeat(32) }), json!({ "project": "1", "status_version": "X".repeat(32) })] {
        assert_eq!(parse(asked.as_object().unwrap()).unwrap_err().0, "malformed_message", "{asked}");
    }
}

/// A failure before the marker is exposed takes back the pending token and the
/// marker that made way.
#[test]
fn a_failure_before_the_new_marker_leaves_what_there_was() {
    let fx = Recovery::adopted(|fx| {
        fx.project(1);
        fx.write(1, ".creatorcrate-owner", "malformed");
    });
    let generation: Arc<str> = GENERATION.into();
    let mut recovering = Recovering::new(Arc::clone(&fx.composition), Asked { project: 1, version: fx.confirmed(1) });
    let Onward::Write(Command::Keep(None)) = recovering.begin() else { panic!("a new token is recorded first") };
    fx.own(1, &recovering.token.clone(), "pending");
    recovering.kept = true;
    // The directory is replaced once the marker is aside, as far as the
    // attempt can tell.
    let away = fx.path(1).with_extension("away");
    std::fs::rename(fx.path(1), &away).unwrap();
    std::fs::create_dir(fx.path(1)).unwrap();
    let Onward::Write(command) = recovering.publish(Plan::ReplaceMarker) else { panic!("its end is recorded") };
    let Command::Close(closing) = &command else { panic!("it ends") };
    assert!(closing.undo && closing.aside.is_none());
    assert_eq!((recovering.outcome.code, recovering.outcome.reason.as_deref()), (Some(CHANGED), Some("project-directory-changed")));
    assert_eq!(std::fs::read_to_string(away.join(".creatorcrate-owner")).unwrap(), "malformed");
    assert_eq!(std::fs::read_dir(fx.path(1)).unwrap().count(), 0, "nothing is written in the other directory");
    recovering.command = Some(command);
    crate::persistence::Store::open_expecting(&fx.db.path, &generation).unwrap().write(|w| recovering.write(w).map(drop)).unwrap();
    assert_eq!(fx.row(1), None);
    assert!(fx.events().contains(&"error projects.ownership.recovery_failed 1".to_owned()));
}

/// The look a request asks for reads and tells; it changes neither records nor
/// files, but has the note that ownership contradicts retired.
#[test]
fn looking_tells_no_path_or_token_and_only_retires_a_note_that_is_wrong() {
    let fx = Recovery::adopted(|fx| {
        fx.project(1);
        fx.write(1, ".creatorcrate-owner", marker_text(&token(41)));
        fx.bound(2);
    });
    fx.sql(r#"INSERT INTO app_meta VALUES ('project_ownership.adoption.v1.project.2', '{"version":1,"status":"recovery-required","reason":"bound-marker-missing","updatedAt":"2026-01-01T00:00:00.000Z"}')"#);
    let reads = Reads::start(&fx.db.path, GENERATION, Arc::clone(fx.engine.resources())).unwrap();
    let look = |id: i64| {
        let read = reads.submit_backup("failed", inspection(Arc::clone(&fx.composition), id)).unwrap();
        loop {
            match reads.query_with(read, |viewed| if let crate::reads::Viewed::Completed(value) = viewed { Some(value.clone()) } else { None }).unwrap() {
                Some(told) => break told,
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    };
    let told = look(1);
    assert_eq!(standing(&told["recovery"]), "recover manifest-missing adopt-marker - unclaimed");
    let text = told.to_string();
    assert!(!text.contains(&token(41)) && !text.contains("000001-p1"), "{text}");
    assert_eq!(look(77), json!({ "type": READ, "recovery": null }));
    assert_eq!((fx.row(1), fx.left(Lifecycle::Adoption, 1).unwrap()), (None, "recovery-required manifest-missing".to_owned()));
    // Sound, whatever the note says.
    assert_eq!(standing(&look(2)["recovery"]), "none bound - bound matching");
    wait(&fx.engine, || fx.left(Lifecycle::Adoption, 2).is_none());
    assert!(fx.events().contains(&"info projects.ownership.classification_retired 2".to_owned()));
    // A note written since is another one and stays.
    let store = crate::persistence::Store::open_expecting(&fx.db.path, GENERATION);
    fx.sql(r#"INSERT INTO app_meta VALUES ('project_ownership.adoption.v1.project.2', '{"version":1,"status":"retryable","reason":"marker-unavailable","updatedAt":"2026-01-01T00:00:00.000Z"}')"#);
    assert!(!store.unwrap().write(|w| w.retire_adoption(2, "{}", &token(2))).unwrap());
    assert!(fx.left(Lifecycle::Adoption, 2).is_some());
}

fn wait(_: &Engine, mut check: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("never");
}

/// A project whose malformed marker has to make way, with `arm` armed.
fn replacing(arm: impl FnOnce(&Fixture)) -> (Recovery, Value) {
    let fx = Recovery::adopted(|fx| {
        fx.project(1);
        fx.write(1, ".creatorcrate-owner", "malformed");
    });
    arm(&fx);
    let told = fx.recover(1);
    fault::clear(&fx.path(1));
    (fx, told)
}

fn refusal(told: &Value) -> String {
    format!("{} {} {}", told["code"].as_str().unwrap_or("-"), told["reason"].as_str().unwrap_or("-"), told["cleanup"].as_str().unwrap())
}

/// Until the new marker is exposed, whatever fails is taken back whole.
#[test]
fn a_failed_step_before_the_new_marker_is_taken_back() {
    let cases: [(&str, &str); 3] = [
        ("aside", "RECOVERY_UNAVAILABLE marker-quarantine-failed none"),
        ("aside-reply", "RECOVERY_UNAVAILABLE marker-quarantine-failed none"),
        ("create", "RECOVERY_UNAVAILABLE marker-write-failed none"),
    ];
    for (point, expected) in cases {
        let (fx, told) = replacing(|fx| fault::arm(&fx.path(1), point, || true));
        assert_eq!(refusal(&told), expected, "{point}");
        assert_eq!((fx.names(1), fx.marker(1).unwrap(), fx.row(1)), (vec![".creatorcrate-owner".to_owned()], "malformed".to_owned(), None), "{point}");
        assert_eq!(fx.left(Lifecycle::Adoption, 1).unwrap(), "recovery-required marker-malformed", "what was told of it stays");
        // Tried again, it succeeds.
        assert_eq!(refusal(&fx.recover(1)), "- - removed", "{point}");
        assert_eq!(fx.marker(1).unwrap(), marker_text(&fx.row(1).unwrap().0));
    }
}

/// A marker that appears while the attempt creates its own is never replaced.
/// The one that made way cannot go back over it, and is kept.
#[test]
fn a_marker_that_appears_meanwhile_wins() {
    for linked in [true, false] {
        let (fx, told) = replacing(|fx| {
            let path = fx.path(1).join(".creatorcrate-owner");
            fault::arm(&fx.path(1), "create", move || {
                std::fs::write(&path, marker_text(&token(60))).unwrap();
                false
            });
            if !linked {
                fault::arm(&fx.path(1), "link", || true);
            }
        });
        assert_eq!(refusal(&told), "RECOVERY_STATE_CHANGED marker-changed retained");
        assert_eq!((fx.marker(1).unwrap(), fx.row(1), fx.names(1).len()), (marker_text(&token(60)), None, 2));
        assert!(fx.names(1)[1].starts_with(".creatorcrate-owner.quarantine-"));
        assert!(fx.events().contains(&"warn projects.ownership.recovery_quarantine_retained 1".to_owned()));
    }
}

/// Once exposed, a marker that is not confirmed stays, with the one that made
/// way for it, and the project is noted as one that needs attention.
#[test]
fn an_exposed_marker_that_is_not_confirmed_stays_with_the_old_one() {
    let (fx, told) = replacing(|fx| fault::arm(&fx.path(1), "written", || true));
    assert_eq!(refusal(&told), "RECOVERY_UNAVAILABLE marker-write-remnant retained");
    assert_eq!((fx.row(1), fx.names(1).len()), (None, 2));
    assert_eq!(fx.left(Lifecycle::Adoption, 1).unwrap(), "recovery-required marker-write-remnant");
    // Somebody's marker in the place of the new one survives as it is.
    let (fx, told) = replacing(|fx| {
        let path = fx.path(1).join(".creatorcrate-owner");
        fault::arm(&fx.path(1), "written", move || {
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, "theirs").unwrap();
            false
        });
    });
    assert_eq!(refusal(&told), "RECOVERY_UNAVAILABLE marker-write-remnant retained");
    assert_eq!((fx.marker(1).unwrap(), fx.names(1).len(), fx.row(1)), ("theirs".to_owned(), 2, None));
}

/// After the marker is published nothing is taken back: a binding that fails
/// is told as such, and a marker that made way and cannot be removed is told.
#[test]
fn after_the_new_marker_an_attempt_is_only_ever_completed() {
    let (fx, told) = replacing(|fx| fault::arm(&fx.path(1), "unlink", || true));
    assert_eq!((told["outcome"].as_str(), refusal(&told)), (Some("recovered"), "- - retained".to_owned()));
    assert_eq!((fx.row(1).unwrap().1.as_str(), fx.names(1).len()), ("bound", 2));
    // The row is gone as it is to be bound.
    let (fx, told) = replacing(|fx| {
        let database = fx.db.path.clone();
        fault::arm(&fx.path(1), "written", move || {
            rusqlite::Connection::open(&database).unwrap().execute("DELETE FROM project_directory_ownership", []).unwrap();
            false
        });
    });
    assert_eq!(refusal(&told), "RECOVERY_STATE_CHANGED binding-changed retained");
    assert_eq!((fx.row(1), fx.names(1).len()), (None, 2));
    assert_eq!(fx.marker(1).unwrap().len(), 86, "the new marker can still be adopted");
    assert_eq!(fx.recover(1)["plan"], "adopt-marker");
}

/// What storage does not tell is never a conflict.
#[test]
fn storage_that_does_not_answer_is_tried_again_later() {
    let fx = Recovery::adopted(|fx| {
        fx.project(1);
        fx.write(1, ".creatorcrate-owner", "malformed");
    });
    fault::arm(&fx.path(1), "read", || true);
    assert_eq!(standing(&fx.seen(1).unwrap()), "retry-later marker-unavailable - - unavailable");
    let before = fx.left(Lifecycle::Adoption, 1);
    assert_eq!(refusal(&fx.recover(1)), "RECOVERY_UNAVAILABLE marker-unavailable none");
    assert_eq!(fx.left(Lifecycle::Adoption, 1), before);
    fault::clear(&fx.path(1));
    assert_eq!(standing(&fx.seen(1).unwrap()), "recover marker-malformed replace-marker - malformed");
}
