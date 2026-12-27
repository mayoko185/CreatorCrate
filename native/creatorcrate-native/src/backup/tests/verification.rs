//! What is known of a Backup's validity: listing and inspection that open
//! nothing, and the explicit verification that establishes it.

use std::sync::atomic::AtomicBool;

use super::*;
use crate::jobs::resources::BACKUP_CACHE_BYTES;

const A: &str = "creatorcrate-2026-03-01T000000Z.sqlite";
const B: &str = "creatorcrate-2026-03-02T000000Z.sqlite";
const SHIPPED: [&str; 1] = ["001_initial.sql"];

/// The fixture with its cache attached to `engine`'s ledger, as the session
/// attaches it.
fn observing(fx: &Fixture, engine: &Engine) {
    fx.managed().attach_observations(engine.resources()).unwrap();
}

fn verify(fx: &Fixture, engine: &Engine, submission: u64, name: &str) -> Value {
    run(fx, engine, submission, json!({ "operation": "verify", "filename": name }))
}

fn listing(fx: &Fixture) -> Value {
    served(fx, "backup_list", json!({ "limit": PAGE_LIMIT })).unwrap()
}

/// The status `name` is listed with, which its inspection must agree with,
/// and the page's counts, which must add up to its total.
fn status(fx: &Fixture, name: &str) -> String {
    let page = listing(fx);
    let counted: u64 = page["verification_counts"].as_object().unwrap().values().map(|count| count.as_u64().unwrap()).sum();
    assert_eq!(page["total"].as_u64(), Some(counted), "{page}");
    let entry = page["entries"].as_array().unwrap().iter().find(|entry| entry["filename"] == name).expect("listed").clone();
    let inspected = served(fx, "backup_inspect", json!({ "filename": name })).unwrap();
    assert_eq!(inspected["verification"]["status"], entry["verification"]["status"]);
    assert_eq!(inspected["verification"]["completed_at"], entry["verification"]["completed_at"]);
    entry["verification"]["status"].as_str().unwrap().to_owned()
}

/// Ends the session of `engine`: nothing stays reserved but the cache, and
/// nothing with it.
fn settled(fx: &Fixture, engine: &Engine) {
    assert!(engine.join().settled());
    assert_eq!(fx.managed().observations_held().1, 0, "no verification stays accepted");
    for resource in Resource::ALL {
        let standing = if resource == Resource::Reads { Need::new(0, BACKUP_CACHE_BYTES) } else { Need::default() };
        assert_eq!(engine.resources().in_use(resource), standing, "{resource:?}");
    }
    assert_eq!(open_beneath(&fx.backups()), 0, "every descriptor is closed");
}

/// Overwrites the middle of `path` without changing its length.
fn corrupt(path: &Path) {
    let mut bytes = fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    let end = bytes.len().min(middle + 2048);
    bytes[middle..end].fill(0xFF);
    fs::write(path, bytes).unwrap();
}

/// Verifications that began to wait for their eligibility.
fn waits(fx: &Fixture) -> usize {
    fx.managed().hold.verifications_waited.load(AtomicOrdering::SeqCst)
}

/// A held check of whatever is validated next under the fixture's Backups.
fn held_check(fx: &Fixture) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (hold, held, release) = held::Hold::new(&fx.backups(), 3);
    hold.arm();
    (held, release)
}

/// Listing and inspecting open no Backup: a hold that any integrity check
/// under the directory would take is never taken, and files SQLite could not
/// even open are answered like any other. Every status is counted.
#[test]
fn listing_and_inspecting_open_and_validate_nothing() {
    let fx = Fixture::new(0);
    held::large_backup(&fx.backups(), LARGE);
    fx.historical(A, &SHIPPED, 10);
    fs::write(fx.backups().join(B), b"not a database").unwrap();
    // Unreadable to anyone but root: only its metadata is ever needed.
    fs::set_permissions(fx.backups().join(B), std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    let (hold, held, _release) = held::Hold::new(&fx.backups(), 1);
    let observed = Arc::clone(&hold.observed);
    hold.arm();
    // Without a cache, and with an empty one.
    for attached in [false, true] {
        let engine = engine_with_writer(&fx.database);
        if attached {
            observing(&fx, &engine);
        }
        let page = listing(&fx);
        assert_eq!(page["verification_counts"], json!({ "verified": 0, "failed": 0, "unverified": 3, "unavailable": 0, "verifying": 0 }));
        for entry in page["entries"].as_array().unwrap() {
            assert_eq!(entry["verification"], json!({ "status": "unverified", "completed_at": null }));
            assert_eq!(entry.as_object().unwrap().len(), 5, "no validity and no messages: {entry}");
        }
        let inspected = served(&fx, "backup_inspect", json!({ "filename": B })).unwrap();
        assert_eq!(inspected["verification"], json!({ "status": "unverified", "completed_at": null, "errors": [] }));
        assert_eq!(status(&fx, LARGE), "unverified");
        assert!(engine.join().settled());
    }
    assert_eq!(observed.load(AtomicOrdering::SeqCst), 0, "no integrity check ran");
    assert!(held.try_recv().is_err());
    // The hold is still armed: the next validation, of anything, takes it.
    held::HOLDS.lock().unwrap().retain(|hold| hold.directory != fx.backups());
}

/// unverified, verifying, then verified or failed with the time its check
/// ended and, by inspection only, its messages; verified again on request.
/// Listing goes on while a verification runs, which holds no transaction of
/// the live database.
#[test]
fn an_explicit_verification_establishes_validity_until_the_file_changes() {
    let fx = Fixture::new(0);
    held::large_backup(&fx.backups(), LARGE);
    fx.historical(A, &["001_initial.sql", "999_future.sql"], 10);
    let engine = engine_with_writer(&fx.database);
    observing(&fx, &engine);
    assert_eq!(status(&fx, LARGE), "unverified");
    let (held, release) = held_check(&fx);
    let began = now_ms();
    let job = submit(&fx, &engine, 1, json!({ "operation": "verify", "filename": LARGE }));
    held.recv_timeout(WAIT).unwrap();
    assert_eq!(status(&fx, LARGE), "verifying");
    let listed = Instant::now();
    let page = listing(&fx);
    eprintln!("MR-D07 listing during a running verification answered in {:?}", listed.elapsed());
    assert_eq!(page["verification_counts"], json!({ "verified": 0, "failed": 0, "unverified": 1, "unavailable": 0, "verifying": 1 }));
    let other = connection(&fx.database);
    other.execute("UPDATE projects SET title = 'during verification' WHERE id = 7", []).unwrap();
    assert_eq!(truncate(&other), 0, "a verification keeps no snapshot of the live database");
    drop(other);
    assert_eq!(engine.status(job).unwrap().state, JobState::Running);
    release.send(()).unwrap();
    let done = terminal(&engine, job);
    assert_eq!(done.state, JobState::Succeeded);
    let verified = outcome(&done);
    assert_eq!((verified["operation"].as_str(), verified["outcome"].as_str(), verified["filename"].as_str()), (Some("verify"), Some("verified"), Some(LARGE)), "{verified}");
    assert_eq!((&verified["errors"], &verified["failure"], &verified["refusal"], &verified["reason"]), (&json!([]), &Value::Null, &Value::Null, &Value::Null));
    assert_eq!(status(&fx, LARGE), "verified");
    let entry = served(&fx, "backup_inspect", json!({ "filename": LARGE })).unwrap()["verification"].clone();
    assert_eq!(entry["completed_at"], verified["completed_at"]);
    let ended = verified["completed_at"].as_str().unwrap().to_owned();
    let earliest = crate::authentication::service::iso_timestamp(began).unwrap();
    assert!(earliest <= ended && ended <= crate::authentication::service::iso_timestamp(now_ms()).unwrap(), "{earliest} {ended}");

    // Invalid: a completed verification whose messages only its outcome and
    // its inspection carry.
    let done = terminal(&engine, submit(&fx, &engine, 2, json!({ "operation": "verify", "filename": A })));
    assert_eq!(done.state, JobState::Succeeded, "the verification itself succeeded");
    let failed = outcome(&done);
    assert_eq!((failed["outcome"].as_str(), &failed["errors"]), (Some("failed"), &json!([message::NEWER])));
    assert_eq!(status(&fx, A), "failed");
    assert_eq!(served(&fx, "backup_inspect", json!({ "filename": A })).unwrap()["verification"]["errors"], json!([message::NEWER]));
    assert_eq!(listing(&fx)["verification_counts"], json!({ "verified": 1, "failed": 1, "unverified": 0, "unavailable": 0, "verifying": 0 }));
    // Asked for again, it is validated again.
    std::thread::sleep(Duration::from_millis(5));
    let again = verify(&fx, &engine, 3, LARGE);
    assert!(again["completed_at"].as_str().unwrap() > ended.as_str(), "{again}");

    // Another session starts knowing nothing.
    settled(&fx, &engine);
    let next = Managed::new(&fx.scratch.path, &fx.database, 0);
    let ledger = Arc::new(crate::jobs::Ledger::new(crate::jobs::capacities(&crate::jobs::Limits::production()), || {}));
    next.attach_observations(&ledger).unwrap();
    assert_eq!(inspect(&next, LARGE).unwrap()["verification"]["status"], "unverified");
}

/// A changed, replaced, corrupted, deleted or pruned file, and a new one of
/// its name, are never reported by what was known of the earlier one.
#[test]
fn a_change_of_the_file_forgets_what_was_known() {
    let fx = Fixture::new(2);
    let engine = engine_with_writer(&fx.database);
    observing(&fx, &engine);
    let path = fx.historical(A, &SHIPPED, 10);
    let other = fx.scratch.path.join("other.sqlite");
    assert_eq!(verify(&fx, &engine, 1, A)["outcome"], "verified");
    // Replaced under its name by an identical copy with the same time.
    fs::copy(&path, &other).unwrap();
    set_mtime(&other, 10);
    fs::rename(&other, &path).unwrap();
    assert_eq!(status(&fx, A), "unverified");
    assert_eq!(fx.managed().observations_held().0, 0, "forgotten on sight");
    // Corrupted in place, its length and modification time put back.
    assert_eq!(verify(&fx, &engine, 2, A)["outcome"], "verified");
    corrupt(&path);
    set_mtime(&path, 10);
    assert_eq!(status(&fx, A), "unverified");
    let failed = verify(&fx, &engine, 3, A);
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert!(!failed["errors"].as_array().unwrap().is_empty());
    assert_eq!(status(&fx, A), "failed");
    // Deleted, though it is invalid, and one of its name again.
    assert_eq!(run(&fx, &engine, 4, json!({ "operation": "delete", "filename": A }))["outcome"], "deleted");
    assert_eq!(fx.managed().observations_held().0, 0);
    fx.historical(A, &SHIPPED, 10);
    assert_eq!(status(&fx, A), "unverified");
    // Pruned by a creation's retention.
    fx.historical(B, &SHIPPED, 20);
    assert_eq!(verify(&fx, &engine, 5, A)["outcome"], "verified");
    assert_eq!(verify(&fx, &engine, 6, B)["outcome"], "verified");
    let created = create(&fx, &engine, 7);
    assert_eq!((created["outcome"].as_str(), created["retention"]["pruned"].as_u64()), (Some("published"), Some(1)), "{created}");
    assert_eq!(fx.managed().observations_held().0, 1, "only the kept one");
    assert_eq!(status(&fx, B), "verified");
    // Its own complete validation before publication is not claimed as one of
    // the published file.
    assert_eq!(status(&fx, created["filename"].as_str().unwrap()), "unverified");
    settled(&fx, &engine);
}

/// A publication forgets whatever was recorded under the name it takes.
#[test]
fn a_publication_forgets_what_was_known_of_its_name() {
    let fx = Fixture::new(0);
    let engine = engine_with_writer(&fx.database);
    observing(&fx, &engine);
    let name = published_name(1_700_000_000_000, 0).unwrap();
    let path = fx.historical(&name, &SHIPPED, 10);
    assert_eq!(verify(&fx, &engine, 1, &name)["outcome"], "verified");
    fs::remove_file(&path).unwrap();
    assert_eq!(fx.managed().observations_held().0, 1, "nothing looked at the name since");
    let staging = stage(fx.managed()).unwrap();
    fs::write(staging.join(SNAPSHOT), b"snapshot").unwrap();
    let Published::Done { name: taken, .. } = publish_at(fx.managed(), &staging, 1_700_000_000_000) else { panic!("not published") };
    assert_eq!(taken, name);
    assert_eq!(fx.managed().observations_held().0, 0);
    settled(&fx, &engine);
}

/// The file a check read must certainly be the one its name still is:
/// replaced, rewritten, deleted or forgotten during its check, it is recorded
/// neither valid nor invalid.
#[test]
fn a_file_changed_during_its_verification_is_never_recorded() {
    let fx = Fixture::new(0);
    let engine = engine_with_writer(&fx.database);
    observing(&fx, &engine);
    let path = fx.backups().join(LARGE);
    let spare = fx.scratch.path.join("spare.sqlite");
    type Change<'a> = &'a dyn Fn();
    let changes: [(&str, Change<'_>, &str, Value); 5] = [
        ("replaced", &|| fs::rename(&spare, &path).unwrap(), "unavailable", json!("changed")),
        ("rewritten", &|| set_mtime(&path, 77), "unavailable", json!("changed")),
        (
            "moved away and back",
            &|| {
                fs::rename(&path, fx.scratch.path.join("aside")).unwrap();
                std::thread::sleep(Duration::from_millis(10));
                fs::rename(fx.scratch.path.join("aside"), &path).unwrap();
            },
            "unavailable",
            json!("changed"),
        ),
        ("deleted", &|| fs::remove_file(&path).unwrap(), "not_found", Value::Null),
        ("forgotten", &|| fx.managed().forget_observations(), "unavailable", json!("changed")),
    ];
    for (submission, (what, change, expected, reason)) in changes.iter().enumerate() {
        let _ = fs::remove_file(&path);
        held::large_backup(&fx.backups(), LARGE);
        fs::copy(&path, &spare).unwrap();
        std::thread::sleep(Duration::from_millis(10));
        let (held, release) = held_check(&fx);
        let job = submit(&fx, &engine, submission as u64 + 1, json!({ "operation": "verify", "filename": LARGE }));
        held.recv_timeout(WAIT).unwrap();
        change();
        release.send(()).unwrap();
        let ended = outcome(&terminal(&engine, job));
        assert_eq!((ended["outcome"].as_str(), &ended["reason"]), (Some(*expected), reason), "{what}: {ended}");
        assert_eq!((&ended["errors"], &ended["completed_at"]), (&json!([]), &Value::Null), "{what}");
        assert_eq!(fx.managed().observations_held(), (0, 0), "{what}");
        if path.exists() {
            assert_eq!(status(&fx, LARGE), "unverified", "{what}");
        }
    }
    settled(&fx, &engine);
}

/// What is not a listed Backup is refused or not found without being opened;
/// a file its storage does not identify is unavailable and never recorded.
#[test]
fn only_an_identified_managed_backup_is_verified() {
    let live = "creatorcrate-2020-01-01T000000Z.sqlite";
    let fx = Fixture::at(&format!("backups/{live}"), 0);
    let engine = engine_with_writer(&fx.database);
    observing(&fx, &engine);
    fx.historical(A, &SHIPPED, 10);
    symlink(fx.backups().join(A), fx.backups().join(B)).unwrap();
    let mut submission = 0;
    let mut verify = |name: &str| {
        submission += 1;
        super::verification::verify(&fx, &engine, submission, name)
    };
    for (name, outcome, refusal) in [
        ("../app.db", "refused", json!("not_managed")),
        (".creatorcrate-backup-0011223344556677", "refused", json!("not_managed")),
        (B, "refused", json!("not_regular")),
        (live, "refused", json!("active_database")),
        ("creatorcrate-2026-05-01T000000Z.sqlite", "not_found", Value::Null),
    ] {
        let ended = verify(name);
        assert_eq!((ended["outcome"].as_str(), &ended["refusal"]), (Some(outcome), &refusal), "{name}: {ended}");
    }
    // Known before its storage stops identifying it.
    assert_eq!(verify(A)["outcome"], "verified");
    *fx.managed().hold.unidentified.lock().unwrap() = Some(A.to_owned());
    assert_eq!(status(&fx, A), "unavailable");
    assert_eq!(listing(&fx)["verification_counts"]["unavailable"], 1);
    assert_eq!(fx.managed().observations_held().0, 0);
    let ended = verify(A);
    assert_eq!((ended["outcome"].as_str(), &ended["reason"]), (Some("unavailable"), &json!("identity")), "{ended}");
    assert_eq!(status(&fx, A), "unavailable");
    *fx.managed().hold.unidentified.lock().unwrap() = None;
    assert_eq!(status(&fx, A), "unverified");
    settled(&fx, &engine);

    // A specification that does not name its file is an error of the job.
    assert_eq!(super::super::verification::parse(br#"{"operation":"verify"}"#), Some(Err("\"filename\" must be a string".to_owned())));
    assert_eq!(super::super::verification::parse(br#"{"operation":"delete","filename":"x"}"#), None);
}

/// One explicit verification at a time: another, of the same Backup or not,
/// is refused at once while the first runs or waits, taking no staged
/// validation; creations, deletions and unrelated work complete meanwhile,
/// and the next is accepted as soon as the first has ended.
#[test]
fn a_second_verification_is_refused_at_once_and_delays_nothing() {
    let fx = Fixture::new(0);
    held::large_backup(&fx.backups(), LARGE);
    fx.historical(A, &SHIPPED, 10);
    fx.historical(B, &SHIPPED, 20);
    let engine = slotted_engine(&fx.database, 4);
    observing(&fx, &engine);
    let units = || engine.resources().in_use(Resource::StagedValidations).count;
    let (held, release) = held_check(&fx);
    let first = submit(&fx, &engine, 1, json!({ "operation": "verify", "filename": LARGE }));
    held.recv_timeout(WAIT).unwrap();
    assert_eq!(units(), 1);
    for (submission, name, refusal) in [(2, LARGE, "already_verifying"), (3, A, "busy"), (4, A, "busy")] {
        let asked = Instant::now();
        let refused = verify(&fx, &engine, submission, name);
        assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some(refusal)), "{refused}");
        assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
        assert_eq!((units(), fx.managed().observations_held().1), (1, 1));
    }
    assert_eq!(create(&fx, &engine, 5)["outcome"], "published", "a creation validates beside it");
    assert_eq!(run(&fx, &engine, 6, json!({ "operation": "delete", "filename": B }))["outcome"], "deleted");
    assert_eq!(engine.status(first).unwrap().state, JobState::Running);
    release.send(()).unwrap();
    assert_eq!(outcome(&terminal(&engine, first))["outcome"], "verified");
    assert_eq!(verify(&fx, &engine, 7, A)["outcome"], "verified");
    settled(&fx, &engine);
}

/// While every staged validation is in use, an accepted verification waits
/// holding no slot, a second is refused without waiting, and the first runs
/// once one is free.
#[test]
fn a_waiting_verification_holds_no_slot_and_still_bounds_others() {
    let fx = Fixture::new(0);
    enlarge(&fx);
    fx.historical(A, &SHIPPED, 10);
    let engine = slotted_engine(&fx.database, 2);
    observing(&fx, &engine);
    let (held, release) = held_check(&fx);
    let creation = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    held.recv_timeout(WAIT).unwrap();
    let waiting = submit(&fx, &engine, 2, json!({ "operation": "verify", "filename": A }));
    wait_until("the verification waits", || waits(&fx) == 1);
    assert_eq!(status(&fx, A), "unverified", "not claimed to be verified while it only waits");
    let refused = verify(&fx, &engine, 3, A);
    assert_eq!(refused["refusal"], "busy", "{refused}");
    assert_eq!(run(&fx, &engine, 4, json!({ "operation": "delete", "filename": B }))["outcome"], "not_found", "a slot is free");
    release.send(()).unwrap();
    assert_eq!(outcome(&terminal(&engine, creation))["outcome"], "published");
    assert_eq!(outcome(&terminal(&engine, waiting))["outcome"], "verified");
    settled(&fx, &engine);
}

/// However a verification ends, its place and its marker are given back:
/// cancelled inside its check, cancelled while it waits, or ended by the
/// session's retirement. The Backup is never reported invalid for it.
#[test]
fn an_interrupted_verification_leaves_nothing_behind() {
    let fx = Fixture::new(0);
    enlarge(&fx);
    held::large_backup(&fx.backups(), LARGE);
    let engine = slotted_engine(&fx.database, 2);
    observing(&fx, &engine);
    let job = |submission| submit(&fx, &engine, submission, json!({ "operation": "verify", "filename": LARGE }));
    let stopped = |id: u64| {
        let ended = outcome(&terminal(&engine, id));
        assert_eq!((ended["outcome"].as_str(), &ended["errors"]), (Some("stopped"), &json!([])), "{ended}");
        assert_eq!(fx.managed().observations_held(), (0, 0));
    };

    // Inside its integrity check.
    let (held, _release) = held_check(&fx);
    let running = job(1);
    held.recv_timeout(WAIT).unwrap();
    assert_eq!(status(&fx, LARGE), "verifying");
    engine.cancel(running).unwrap();
    stopped(running);
    assert_eq!(status(&fx, LARGE), "unverified");

    // Waiting for its eligibility.
    let (held, release) = held_check(&fx);
    let creation = submit(&fx, &engine, 2, json!({ "operation": "create" }));
    held.recv_timeout(WAIT).unwrap();
    fx.managed().hold.verifications_waited.store(0, AtomicOrdering::SeqCst);
    let waiting = job(3);
    wait_until("the verification waits", || waits(&fx) == 1);
    assert_eq!(fx.managed().observations_held(), (0, 1));
    engine.cancel(waiting).unwrap();
    stopped(waiting);
    release.send(()).unwrap();
    assert_eq!(outcome(&terminal(&engine, creation))["outcome"], "published");

    // The place is free: the next is accepted and completes.
    assert_eq!(outcome(&terminal(&engine, job(4)))["outcome"], "verified");

    // By the session's retirement, inside its check.
    let (held, _release) = held_check(&fx);
    let last = job(5);
    held.recv_timeout(WAIT).unwrap();
    let began = Instant::now();
    engine.shutdown_within(Duration::from_secs(5));
    stopped(last);
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    settled(&fx, &engine);
    assert!(validate(&fx.backups().join(LARGE)).valid(), "never made invalid");
    // A stop already set is observed before the file is opened.
    let stop = StopSignal::new(Arc::new(AtomicBool::new(true)));
    assert_eq!(check(&fx.backups().join(LARGE), &stop), Validated { validation: Validation::Interrupted, closed: true });
}

/// Retirement with a verification still waiting for its eligibility.
#[test]
fn retirement_ends_a_waiting_verification() {
    let fx = Fixture::new(0);
    enlarge(&fx);
    fx.historical(A, &SHIPPED, 10);
    let engine = slotted_engine(&fx.database, 2);
    observing(&fx, &engine);
    let (held, _release) = held_check(&fx);
    let creation = submit(&fx, &engine, 1, json!({ "operation": "create" }));
    held.recv_timeout(WAIT).unwrap();
    let waiting = submit(&fx, &engine, 2, json!({ "operation": "verify", "filename": A }));
    wait_until("the verification waits", || waits(&fx) == 1);
    engine.shutdown_within(Duration::from_secs(5));
    assert_eq!(outcome(&terminal(&engine, creation))["outcome"], "stopped");
    assert_eq!(outcome(&terminal(&engine, waiting))["outcome"], "stopped");
    settled(&fx, &engine);
}

/// A session without a cache still answers, and says that it verifies
/// nothing.
#[test]
fn a_session_without_observations_verifies_nothing() {
    let fx = Fixture::new(0);
    fx.historical(A, &SHIPPED, 10);
    let engine = engine_with_writer(&fx.database);
    let ended = verify(&fx, &engine, 1, A);
    assert_eq!((ended["outcome"].as_str(), &ended["reason"]), (Some("unavailable"), &json!("unsupported")), "{ended}");
    assert_eq!(status(&fx, A), "unverified");
    idle(&engine);
}
