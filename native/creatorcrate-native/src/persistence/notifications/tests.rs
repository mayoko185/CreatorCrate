//! The decisions about notifications, against a real database with the
//! application's own schema, and their schedules in representative zones
//! against what the application's own runtime decided (`zones.jsonl`).

use std::process::Command;
use std::sync::Barrier;

use serde_json::{Value, json};

use super::schedule::Destination;
use super::*;
use crate::allocations::measure_charged;
use crate::persistence::creation::tests::Db;
use crate::persistence::now_ms;

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
/// 2026-06-15T00:00:00Z. The tests' process runs in UTC.
const TODAY: i64 = 1_781_481_600_000;
const ZONE: &str = "UTC";
const NTFY: usize = 1;
const WEBHOOK: usize = 3;

fn at(ms: i64) -> String {
    iso_timestamp(ms).unwrap()
}

fn destination(mark: u8) -> Destination {
    [mark; 64]
}

fn ready(channels: &[(usize, u8)]) -> Destinations {
    let mut destinations = Destinations::default();
    for (channel, mark) in channels {
        destinations[*channel] = Some(destination(*mark));
    }
    destinations
}

fn runtime(destinations: &Destinations) -> Runtime<'_> {
    Runtime { zone: ZONE, destinations, base: Some("https://crate.example/app") }
}

/// Measured as an operation measures it.
fn sized(db: &mut Db) -> Measured {
    let measured = db.write(|w| w.notification_titles_bytes());
    Measured { document: measured.document + 4096, ..measured }
}

fn decided<T: std::fmt::Debug>(attempt: Attempt<T>) -> T {
    match attempt {
        Attempt::Decided(done) => done,
        Attempt::Outgrown => panic!("outgrown"),
    }
}

fn preferences(more: Value) -> Value {
    let mut preferences = json!({
        "enabled": true, "enabledChannels": ["ntfy"], "emailRecipient": "", "dateOnlyTime": "09:00",
        "advance": { "enabled": false, "leadMinutes": 1440 }, "scheduled": { "enabled": true },
        "overdue": { "enabled": true, "graceMinutes": 60 }, "overdueRepeat": { "enabled": false, "intervalMinutes": 1440 },
    });
    for (name, value) in more.as_object().unwrap() {
        preferences[name] = value.clone();
    }
    preferences
}

fn save(db: &mut Db, preferences: &Value, ready: [bool; 4], now: i64) -> Decided<Settings> {
    let text = preferences.to_string();
    let submitted = Submitted::read(Node::root(text.as_bytes()));
    let measured = sized(db);
    decided(db.write(|w| w.save_notifications(&submitted, ready, measured, now)))
}

/// A database whose notifications were turned on, with `preferences`, a day
/// before [`TODAY`].
fn enabled(more: Value) -> Db {
    let mut db = Db::new();
    save(&mut db, &preferences(more), [true; 4], TODAY - DAY).unwrap();
    db
}

fn release(db: &Db, id: i64, date: &str, time: Option<&str>) {
    db.conn()
        .execute("INSERT INTO releases (id, project_id, title, planned_date, planned_time) VALUES (?1, 7, 'r' || ?1, ?2, ?3)", params![id, date, time])
        .unwrap();
}

fn sweep(db: &mut Db, destinations: &Destinations, now: i64) -> Materialized {
    let measured = sized(db);
    decided(db.write(|w| w.make_notices(0, &runtime(destinations), measured, now)))
}

fn claim(db: &mut Db, channel: usize, mark: u8, now: i64) -> Claims {
    let measured = db.write(|w| w.notification_claims_bytes(channel, now));
    let measured = Measured { document: measured.document + 4096, ..measured };
    decided(db.write(|w| w.claim_notices(channel, &runtime(&ready(&[(channel, mark)])), measured, now)))
}

fn check(db: &mut Db, claim: &Claim, destinations: &Destinations, now: i64) -> Checked {
    let measured = sized(db);
    decided(db.write(|w| w.check_notice(&claim.delivery, &claim.token, &runtime(destinations), measured, now)))
}

/// `state failure attempts` of each delivery, in the order they were made.
fn deliveries(db: &Db) -> Vec<String> {
    let conn = db.conn();
    let mut statement = conn
        .prepare("SELECT channel || ' ' || state || ' ' || COALESCE(failure_code, '-') || ' ' || attempt_count FROM release_notification_deliveries ORDER BY rowid")
        .unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

#[test]
fn preferences_are_refused_field_by_field_and_only_a_transition_needs_a_ready_channel() {
    let mut db = Db::new();
    let told = |decided: Decided<Settings>| {
        let refusal = decided.unwrap_err();
        (refusal.code, refusal.fields.into_iter().map(|field| format!("{}: {}", field.field, field.message)).collect::<Vec<_>>())
    };
    let wrong = json!({
        "enabled": "yes", "enabledChannels": ["ntfy", "pager"], "emailRecipient": "a b@c", "dateOnlyTime": "24:00",
        "advance": { "enabled": true, "leadMinutes": 43201 }, "scheduled": {}, "overdue": { "enabled": false, "graceMinutes": "-1" },
        "overdueRepeat": { "enabled": true, "intervalMinutes": 59 },
    });
    let (code, fields) = told(save(&mut db, &wrong, [true; 4], TODAY));
    assert_eq!(code, INVALID);
    assert_eq!(
        fields,
        [
            "enabled: Must be true or false.",
            "enabledChannels: Unknown notification channel.",
            "emailRecipient: Enter a valid email address.",
            "dateOnlyTime: Date-only notification time must be HH:MM.",
            "advance.leadMinutes: Must be a whole number of minutes from 1 to 43200.",
            "scheduled.enabled: Must be true or false.",
            "overdue.graceMinutes: Must be a whole number of minutes from 0 to 43200.",
            "overdueRepeat.intervalMinutes: Must be a whole number of minutes from 60 to 43200.",
            "overdueRepeat.enabled: Repeat overdue reminders require overdue reminders.",
        ]
    );
    for (more, expected) in [
        (json!({ "enabledChannels": [] }), "enabledChannels: Select at least one channel to enable release notifications."),
        (json!({ "enabledChannels": ["ntfy", "ntfy"] }), "enabledChannels: Each notification channel may be selected once."),
        (
            json!({ "overdue": { "enabled": true, "graceMinutes": 0 } }),
            "overdue.graceMinutes: Overdue grace must be above zero while the scheduled notification is enabled.",
        ),
    ] {
        assert_eq!(told(save(&mut db, &preferences(more), [true; 4], TODAY)), (INVALID, vec![expected.to_owned()]));
    }
    assert_eq!(db.number("SELECT COUNT(*) FROM app_meta WHERE key LIKE 'release_notifications%'"), 0);

    // Turning them on asks for a ready channel among those chosen; what is
    // wrong besides is told with it.
    assert_eq!(told(save(&mut db, &preferences(json!({})), [true, false, true, true], TODAY)), (NOT_READY, vec![]));
    let (code, fields) = told(save(&mut db, &preferences(json!({ "dateOnlyTime": "9" })), [false; 4], TODAY));
    assert_eq!((code, fields.len()), (NOT_READY, 1));
    let saved = save(&mut db, &preferences(json!({ "emailRecipient": " a@b " })), [false, true, false, false], TODAY).unwrap();
    assert_eq!((saved.email.as_deref(), saved.activated_at.as_deref()), (Some("a@b"), Some(at(TODAY).as_str())));
    assert_eq!(saved.activation, [(0, None), (1, Some(at(TODAY))), (0, None), (0, None)]);

    // An edit of anything else does not, and moves no activation.
    let saved = save(&mut db, &preferences(json!({ "dateOnlyTime": "10:00" })), [false; 4], TODAY + DAY).unwrap();
    assert_eq!((saved.activated_at, saved.activation[NTFY].clone()), (Some(at(TODAY)), (1, Some(at(TODAY)))));
    // Another choice does, and starts only the new channel.
    let both = preferences(json!({ "enabledChannels": ["webhook", "ntfy"] }));
    assert_eq!(told(save(&mut db, &both, [false; 4], TODAY + DAY)).0, NOT_READY);
    let saved = save(&mut db, &both, [false, true, false, false], TODAY + DAY).unwrap();
    assert_eq!(saved.channels, ["ntfy", "webhook"]);
    assert_eq!((saved.activated_at, saved.activation[NTFY].0), (Some(at(TODAY)), 1));
    assert_eq!(saved.activation[WEBHOOK], (1, Some(at(TODAY + DAY))));
    // Off needs none, and on again is a new baseline and a new generation.
    save(&mut db, &preferences(json!({ "enabled": false })), [false; 4], TODAY + DAY).unwrap();
    let saved = save(&mut db, &preferences(json!({})), [true; 4], TODAY + 2 * DAY).unwrap();
    assert_eq!((saved.activated_at, saved.activation[NTFY].clone()), (Some(at(TODAY + 2 * DAY)), (2, Some(at(TODAY + 2 * DAY)))));
    let stored = db.text("SELECT value FROM app_meta WHERE key = 'release_notifications.settings'").unwrap();
    assert_eq!(settings::normalize(Some(&stored)), settings::tree::normalize(Some(&stored)));
}

#[test]
fn a_notice_is_made_once_for_each_channel_that_was_on_when_it_became_due() {
    let mut db = enabled(json!({ "enabledChannels": ["ntfy", "webhook"] }));
    // On since later than the notice of release 1 was due.
    save(&mut db, &preferences(json!({ "enabledChannels": ["ntfy"] })), [true; 4], TODAY - DAY).unwrap();
    save(&mut db, &preferences(json!({ "enabledChannels": ["ntfy", "webhook"] })), [true; 4], TODAY + 11 * 60 * MINUTE).unwrap();
    release(&db, 1, "2026-06-15", Some("10:30"));
    release(&db, 2, "2026-06-15", Some("11:15"));
    release(&db, 3, "2026-06-13", None);
    release(&db, 4, "2026-06-16", None);
    let now = TODAY + (11 * 60 + 20) * MINUTE;
    let done = sweep(&mut db, &ready(&[(NTFY, b'a')]), now);
    // Release 3 was due before notifications were turned on, release 4 is not.
    assert_eq!((done.created, done.scanned, done.next), (2, 4, 0));
    // The webhook never had a destination since it was turned on: nothing for
    // it, now or when it has one.
    assert_eq!(deliveries(&db), ["ntfy pending - 0", "ntfy pending - 0"]);
    assert_eq!(sweep(&mut db, &ready(&[(NTFY, b'a'), (WEBHOOK, b'w')]), now + MINUTE).created, 0);
    assert_eq!(deliveries(&db).len(), 2);

    // Once established, it gets what comes while it is not ready.
    release(&db, 5, "2026-06-15", Some("11:22"));
    assert_eq!(sweep(&mut db, &Destinations::default(), now + 3 * MINUTE).created, 1);
    assert_eq!(deliveries(&db)[2..], ["ntfy pending - 0", "webhook pending - 0"]);

    let event = db.text("SELECT event_id FROM release_notification_occurrences WHERE release_id = 2").unwrap();
    let payload = db.text("SELECT payload_json FROM release_notification_occurrences WHERE release_id = 2").unwrap();
    assert_eq!(
        payload,
        format!(
            concat!(
                r#"{{"schemaVersion":1,"eventId":"{}","type":"release.scheduled","createdAt":"2026-06-15T11:20:00.000Z","dueAt":"2026-06-15T11:15:00.000Z","#,
                r#""release":{{"id":2,"title":"r2","url":"https://crate.example/app/releases/2"}},"project":{{"id":7,"title":"p"}},"#,
                r#""schedule":{{"plannedDate":"2026-06-15","plannedTime":"11:15","effectiveTime":"11:15","usedDefaultTime":false,"timeZone":"UTC","#,
                r#""scheduledAt":"2026-06-15T11:15:00.000Z"}}}}"#
            ),
            event
        )
    );
    // Titles, link and schedule stay as they were when it was made.
    db.conn().execute("UPDATE releases SET title = 'other' WHERE id = 2", []).unwrap();
    assert_eq!(sweep(&mut db, &ready(&[(NTFY, b'a')]), now + 4 * MINUTE).created, 0);
}

#[test]
fn after_an_interruption_one_current_notice_is_made_and_an_accepted_one_never_again() {
    let mut db = enabled(json!({
        "advance": { "enabled": true, "leadMinutes": 60 }, "overdueRepeat": { "enabled": true, "intervalMinutes": 60 },
    }));
    let everything = ready(&[(NTFY, b'a')]);
    release(&db, 1, "2026-06-15", Some("10:00"));
    let scheduled = TODAY + 10 * 60 * MINUTE;
    let reasons = |db: &Db| db.text("SELECT group_concat(substr(reason, 9) || '@' || substr(due_at, 12, 5)) FROM release_notification_occurrences").unwrap();
    sweep(&mut db, &everything, scheduled - 30 * MINUTE);
    assert_eq!(reasons(&db), "advance@09:00");
    // Down until the fourth repeat: only the latest is made.
    sweep(&mut db, &everything, scheduled + (60 + 4 * 60 + 5) * MINUTE);
    assert_eq!(reasons(&db), "advance@09:00,overdue_repeat@15:00");
    // What a later phase has superseded is cancelled, not sent.
    let page = claim(&mut db, NTFY, b'a', scheduled + (60 + 4 * 60 + 5) * MINUTE);
    assert_eq!((page.claims.len(), page.cleared, page.more), (1, 1, false));
    assert_eq!(deliveries(&db), ["ntfy cancelled superseded 0", "ntfy sending - 1"]);

    // An accepted one-shot notice is not sent again for another lead or grace.
    let mut db = enabled(json!({}));
    release(&db, 1, "2026-06-15", Some("10:00"));
    sweep(&mut db, &everything, scheduled + 61 * MINUTE);
    let page = claim(&mut db, NTFY, b'a', scheduled + 61 * MINUTE);
    db.write(|w| w.complete_notice(&page.claims[0].delivery, &page.claims[0].token, Sent::Accepted, None, scheduled + 61 * MINUTE));
    save(&mut db, &preferences(json!({ "overdue": { "enabled": true, "graceMinutes": 90 } })), [true; 4], scheduled + 62 * MINUTE).unwrap();
    assert_eq!(sweep(&mut db, &everything, scheduled + 91 * MINUTE).created, 1);
    assert_eq!(reasons(&db), "overdue@11:00,overdue@11:30");
    assert_eq!(deliveries(&db), ["ntfy accepted - 1"]);
    // Back at the earlier grace, that notice is found, not made again.
    save(&mut db, &preferences(json!({})), [true; 4], scheduled + 92 * MINUTE).unwrap();
    assert_eq!(sweep(&mut db, &everything, scheduled + 93 * MINUTE).created, 0);
}

#[test]
fn claims_race_and_exactly_one_holds_each_delivery() {
    let mut db = enabled(json!({}));
    release(&db, 1, "2026-06-15", Some("10:00"));
    let now = TODAY + 10 * 60 * MINUTE;
    sweep(&mut db, &ready(&[(NTFY, b'a')]), now);
    let start = Barrier::new(8);
    let won: Vec<Claims> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (path, start) = (db.path.clone(), &start);
                scope.spawn(move || {
                    let mut store = Store::open(&path).unwrap();
                    start.wait();
                    let measured = Measured { document: 8192, ..Measured::default() };
                    let destinations = ready(&[(NTFY, b'a')]);
                    loop {
                        // Another writer's turn is waited for, never taken for an answer.
                        match store.write(|w| w.claim_notices(NTFY, &runtime(&destinations), measured, now)) {
                            Ok(page) => return decided(page),
                            Err(error) if error.transient() => {}
                            Err(error) => panic!("{error}"),
                        }
                    }
                })
            })
            .collect();
        threads.into_iter().map(|thread| thread.join().unwrap()).collect()
    });
    assert_eq!(won.iter().map(|page| page.claims.len()).sum::<usize>(), 1);
    assert_eq!(deliveries(&db), ["ntfy sending - 1"]);
}

#[test]
fn a_claim_ends_as_its_holder_says_and_its_lease_bounds_every_other_end() {
    let mut db = enabled(json!({ "overdue": { "enabled": false, "graceMinutes": 60 } }));
    release(&db, 1, "2026-06-15", Some("10:00"));
    let everything = ready(&[(NTFY, b'a')]);
    let mut now = TODAY + 10 * 60 * MINUTE;
    sweep(&mut db, &everything, now);
    let first = claim(&mut db, NTFY, b'a', now).claims.remove(0);
    assert_eq!((first.attempt, first.inline), (1, true));
    assert_eq!(claim(&mut db, NTFY, b'a', now + LEASE_MS - 1), Claims::default());

    // Given back unsent it is due at once and the attempt is not counted.
    assert!(db.write(|w| w.relinquish_notice(&first.delivery, &first.token, now)));
    assert!(!db.write(|w| w.relinquish_notice(&first.delivery, &first.token, now)));
    assert_eq!(deliveries(&db), ["ntfy pending - 0"]);

    // Its lease over, another claim takes it; the earlier holder decides
    // nothing any more, and is told apart from one whose lease only ended.
    let first = claim(&mut db, NTFY, b'a', now).claims.remove(0);
    now += LEASE_MS;
    assert_eq!(check(&mut db, &first, &everything, now), Checked::Refused("claim_expired", false));
    let second = claim(&mut db, NTFY, b'a', now).claims.remove(0);
    assert_eq!(second.attempt, 2);
    assert_eq!(check(&mut db, &first, &everything, now), Checked::Refused("stale_claim", false));
    assert!(!db.write(|w| w.complete_notice(&first.delivery, &first.token, Sent::Accepted, None, now)).applied);
    assert!(matches!(check(&mut db, &second, &everything, now), Checked::Valid(Some(payload)) if payload.contains("release.scheduled")));
    assert_eq!(check(&mut db, &second, &Destinations::default(), now), Checked::Refused("destination_unavailable", false));

    // The holder completes it also after its lease, while nobody else has it.
    now += LEASE_MS + 1;
    let wait = |retry_after_ms| Sent::Transient { retry_after_ms };
    let done = db.write(|w| w.complete_notice(&second.delivery, &second.token, wait(None), Some("rate_limited"), now));
    assert_eq!(done, Completed { applied: true, state: Some("pending"), next_attempt_at: Some(at(now + 5 * MINUTE)) });
    // A provider may ask for longer than the policy, never for less, and for
    // an hour at most.
    for (asked, waited) in [(10 * MINUTE, 15), (DAY, 60)] {
        now += 60 * MINUTE;
        let next = claim(&mut db, NTFY, b'a', now).claims.remove(0);
        let done = db.write(|w| w.complete_notice(&next.delivery, &next.token, wait(Some(asked)), Some("<html>secret"), now));
        assert_eq!(done.next_attempt_at, Some(at(now + waited * MINUTE)));
    }
    assert_eq!(deliveries(&db), ["ntfy pending unspecified 4"]);
    now += 60 * MINUTE;
    let last = claim(&mut db, NTFY, b'a', now).claims.remove(0);
    assert_eq!(last.attempt, 5);
    // The last attempt, abandoned, ends the delivery.
    now += LEASE_MS;
    let page = claim(&mut db, NTFY, b'a', now);
    assert_eq!((page.claims.len(), page.cleared), (0, 1));
    assert_eq!(deliveries(&db), ["ntfy failed lease_expired 5"]);
    assert_eq!(retry_ms(5, None), None);
    assert_eq!((1..5).map(|attempts| retry_ms(attempts, None).unwrap() / MINUTE).collect::<Vec<_>>(), RETRY_MINUTES);
}

#[test]
fn another_destination_cancels_what_is_unsent_and_a_missing_one_does_not() {
    let mut db = enabled(json!({}));
    release(&db, 1, "2026-06-15", Some("10:00"));
    let now = TODAY + 10 * 60 * MINUTE;
    let reconcile = |db: &mut Db, destinations: Destinations| {
        let measured = sized(db);
        decided(db.write(|w| w.reconcile_destinations(&destinations, measured, now)))
    };
    reconcile(&mut db, ready(&[(NTFY, b'a')]));
    sweep(&mut db, &Destinations::default(), now);
    assert_eq!(deliveries(&db), ["ntfy pending - 0"]);
    assert_eq!(reconcile(&mut db, Destinations::default()), Reconciled::default());
    assert_eq!(deliveries(&db), ["ntfy pending - 0"]);
    assert_eq!(reconcile(&mut db, ready(&[(NTFY, b'b')])), Reconciled { cancelled: [0, 1, 0, 0], returned: 0 });
    assert_eq!(deliveries(&db), ["ntfy cancelled destination_changed 0"]);
    // The new one gets only what comes later.
    assert_eq!(sweep(&mut db, &ready(&[(NTFY, b'b')]), now + MINUTE).created, 0);
}

/// An application that ended with claims: those it never sent are due at once
/// and lose no attempt, and the one it may have sent waits for its lease.
#[test]
fn what_was_claimed_and_never_sent_is_given_back_at_the_next_start() {
    let mut db = enabled(json!({}));
    for id in 1..=3 {
        release(&db, id, "2026-06-15", Some("10:00"));
    }
    let now = TODAY + 10 * 60 * MINUTE;
    let everything = ready(&[(NTFY, b'a')]);
    sweep(&mut db, &everything, now);
    let page = claim(&mut db, NTFY, b'a', now);
    // Checked in the very millisecond it was claimed in.
    assert!(matches!(check(&mut db, &page.claims[0], &everything, now), Checked::Valid(_)));
    // One tried before and claimed again, but not sent again.
    db.write(|w| w.complete_notice(&page.claims[1].delivery, &page.claims[1].token, Sent::Transient { retry_after_ms: None }, None, now));
    db.conn()
        .execute("UPDATE release_notification_deliveries SET last_attempt_at = ?1 WHERE delivery_id = ?2", [&at(now), &page.claims[1].delivery])
        .unwrap();
    assert_eq!(claim(&mut db, NTFY, b'a', now + MINUTE).claims.len(), 1);
    let measured = sized(&mut db);
    let done = decided(db.write(|w| w.reconcile_destinations(&Destinations::default(), measured, now + 2 * MINUTE)));
    assert_eq!(done, Reconciled { cancelled: [0; 4], returned: 2 });
    // Claims of one instant come in no particular order.
    let of = |claim: usize| -> String {
        db.conn()
            .query_row("SELECT state || ' ' || attempt_count FROM release_notification_deliveries WHERE delivery_id = ?1", [&page.claims[claim].delivery], |row| row.get(0))
            .unwrap()
    };
    assert_eq!([of(0), of(1), of(2)], ["sending 1", "pending 1", "pending 0"]);
    assert_eq!(check(&mut db, &page.claims[2], &everything, now + 2 * MINUTE), Checked::Refused("stale_claim", false));
    assert_eq!(claim(&mut db, NTFY, b'a', now + 2 * MINUTE).claims.len(), 2);
}

#[test]
fn nothing_is_settled_for_another_generation() {
    let mut db = enabled(json!({}));
    let generation = db.store.generation().to_owned();
    assert_eq!(db.write(|w| Ok(w.of_generation(&generation))), None);
    assert_eq!(db.write(|w| Ok(w.of_generation(&"0".repeat(32)))), Some(Refusal::code(STALE_GENERATION)));
}

#[test]
fn stale_deliveries_are_cancelled_in_batches_within_their_scope() {
    let mut db = enabled(json!({}));
    let now = TODAY + 10 * 60 * MINUTE;
    for id in 1..=150 {
        release(&db, id, "2026-06-15", Some("10:00"));
    }
    db.conn().execute("UPDATE releases SET project_id = 9 WHERE id > 100", []).unwrap();
    sweep(&mut db, &ready(&[(NTFY, b'a')]), now);
    let unsent = |db: &Db| db.number("SELECT COUNT(*) FROM release_notification_deliveries WHERE state = 'pending'");
    assert_eq!(unsent(&db), 150);
    db.write(|w| {
        w.conn.execute("UPDATE releases SET published_date = '2026-06-15' WHERE id IN (5, 6)", [])?;
        w.outdate_notifications(Scope::Release(5), Some(ZONE), 8192, now);
        Ok(())
    });
    assert_eq!(unsent(&db), 149);
    // Settings longer than what is covered leave it to the later check.
    db.write(|w| {
        w.outdate_notifications(Scope::Release(6), Some(ZONE), 16, now);
        Ok(())
    });
    assert_eq!(unsent(&db), 149);
    db.write(|w| {
        w.conn.execute("UPDATE projects SET status = 'archived', archived_at = 'now' WHERE id = 7", [])?;
        w.outdate_notifications(Scope::Project(7), Some(ZONE), 8192, now);
        Ok(())
    });
    assert_eq!(unsent(&db), 50);
    let codes = "SELECT group_concat(code) FROM (SELECT failure_code || ':' || COUNT(*) AS code FROM release_notification_deliveries WHERE state = 'cancelled' GROUP BY failure_code ORDER BY 1)";
    assert_eq!(db.text(codes).unwrap(), "project_archived:98,release_published:2");

    // However many there are, what is held is one batch.
    db.conn().execute("UPDATE projects SET status = 'archived' WHERE id = 9", []).unwrap();
    let settings = db.write(|w| Ok(settings::stored(w.conn, 8192)?.unwrap()));
    let (looked, peak) = measure_charged(|| {
        db.write(|w| {
            let none = Destinations::default();
            let rules = Rules { settings: &settings, zone: ZONE, destinations: &none, now_ms: now, now: "now" };
            schedule::cancel_stale(w.conn, Scope::All, &rules, || Ok::<_, PersistenceError>(()))
        })
    });
    assert_eq!((looked, unsent(&db)), (Looked { seen: 50, cancelled: 50 }, 0));
    assert!(peak <= settings::WORKING_BYTES, "{peak}");
}

/// Five thousand releases, whose sweep takes ten cycles: what will not wait is
/// made in the first pass wherever the sweep is, page by page, and each page
/// holds no more than was reserved for it.
#[test]
fn among_five_thousand_releases_no_notice_that_expires_waits_for_the_sweep() {
    let mut db = enabled(json!({ "advance": { "enabled": true, "leadMinutes": 60 } }));
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
             INSERT INTO releases (id, project_id, title, planned_date, planned_time)
                 SELECT i, 7, 'Release ' || i, CASE WHEN i > 4750 THEN '2026-06-15' ELSE '2026-08-01' END, '10:' || printf('%02d', 1 + i % 5) FROM n;",
        )
        .unwrap();
    let now = TODAY + (9 * 60 + 30) * MINUTE;
    let everything = ready(&[(NTFY, b'a')]);
    let measured = sized(&mut db);
    let mut passes = Vec::new();
    for _ in 0..4 {
        let (done, peak) = measure_charged(|| decided(db.write(|w| w.make_urgent_notices(&runtime(&everything), measured, now))));
        // What the job reserves beside what it measured.
        assert!(peak <= measured.bytes(25) + (128 << 10), "{peak}");
        passes.push((done.created, done.more));
    }
    assert_eq!(passes, [(100, true), (100, true), (50, false), (0, false)]);
    // The first to be over first, then by release.
    let first = db.text("SELECT group_concat(release_id) FROM (SELECT release_id FROM release_notification_occurrences ORDER BY rowid LIMIT 3)");
    assert_eq!(first.as_deref(), Some("4755,4760,4765"));

    let (mut after, mut pages, mut scanned) = (0, 0, 0);
    loop {
        let (done, peak) = measure_charged(|| decided(db.write(|w| w.make_notices(after, &runtime(&everything), measured, now))));
        assert!(peak <= measured.bytes(25) + (128 << 10), "{peak}");
        assert_eq!(done.created, 0);
        (pages, scanned, after) = (pages + 1, scanned + done.scanned, done.next);
        if after == 0 {
            break;
        }
    }
    // The last page is exactly full and still known to be the last.
    assert_eq!((pages, scanned), (10, 5000));
}

fn snapshot_of(read: impl FnOnce(&mut Snapshot<'_>) -> Result<(), Halt>) -> Result<Vec<Value>, Halt> {
    let stopping = std::sync::atomic::AtomicBool::new(false);
    let mut out = Snapshot::reserve(&stopping).unwrap();
    read(&mut out)?;
    Ok(out.bytes().split(|byte| *byte == b'\n').filter(|line| !line.is_empty()).map(|line| serde_json::from_slice(line).unwrap()).collect())
}

/// Payloads of any length: one beyond a frame is read in pages by whoever
/// holds its claim, and one no read could carry is neither claimed nor cut nor
/// lets anything else wait.
#[test]
fn a_long_payload_is_read_whole_by_its_claims_holder_and_an_undeliverable_one_is_left() {
    let mut db = enabled(json!({}));
    let now = TODAY + 10 * 60 * MINUTE;
    let long = format!("https://crate.example/{}", "p".repeat(120_000));
    let title = "\"\\\u{1}ü".repeat(40_000);
    for id in 1..=7 {
        release(&db, id, "2026-06-15", Some("10:00"));
    }
    db.conn().execute("UPDATE releases SET title = ?1 WHERE id = 7", [&title]).unwrap();
    let everything = ready(&[(NTFY, b'a')]);
    let measured = sized(&mut db);
    let runtime = Runtime { zone: ZONE, destinations: &everything, base: Some(&long) };
    let small = Measured { titles: 10, ..measured };
    assert!(matches!(db.store.write(|w| w.make_notices(0, &runtime, small, now)).unwrap(), Attempt::Outgrown));
    assert_eq!(db.number("SELECT COUNT(*) FROM release_notification_occurrences"), 0);
    let (done, peak) = measure_charged(|| decided(db.write(|w| w.make_notices(0, &runtime, measured, now))));
    assert_eq!((done.created, done.undeliverable), (7, 0));
    assert!(peak <= measured.bytes(long.len() as u64) + (128 << 10), "{peak}");

    // The first to be due can never be delivered.
    let conn = db.conn();
    let huge = format!("{{\"title\":\"{}\"}}", "x".repeat(CEILING_BYTES));
    conn.execute("UPDATE release_notification_occurrences SET payload_json = ?1 WHERE release_id = 1", [huge]).unwrap();
    conn.execute("UPDATE release_notification_deliveries SET next_attempt_at = '2026-01-01T00:00:00.000Z' WHERE rowid = 1", []).unwrap();
    // One that fits only as it is escaped here: nearly the whole result.
    let near = format!("{{\"title\":\"{}\"}}", "y".repeat(CEILING_BYTES - (64 << 10)));
    conn.execute("UPDATE release_notification_occurrences SET payload_json = ?1 WHERE release_id = 2", [&near]).unwrap();

    let page = claim(&mut db, NTFY, b'a', now);
    assert_eq!((page.claims.len(), page.more, page.undeliverable), (5, true, 0));
    let rest = claim(&mut db, NTFY, b'a', now);
    assert_eq!((rest.claims.len(), rest.more, rest.undeliverable), (1, false, 1));
    assert_eq!(deliveries(&db)[0], "ntfy pending - 0");
    let generation = db.store.generation().to_owned();
    for claim in page.claims.iter().chain(&rest.claims) {
        assert!(!claim.inline);
        assert_eq!(check(&mut db, claim, &everything, now), Checked::Valid(None));
        let kept = db.text(&format!(
            "SELECT payload_json FROM release_notification_occurrences JOIN release_notification_deliveries USING (event_id) WHERE delivery_id = '{}'",
            claim.delivery
        ));
        let records = snapshot_of(|out| db.store.browse_notification_payload(out, &generation, &claim.delivery, &claim.token)).unwrap();
        let (last, parts) = records.split_last().unwrap();
        assert_eq!((&last[0], last[1][0].as_u64()), (&json!(tag::PAYLOAD), Some(parts.len() as u64)));
        let joined: String = parts.iter().map(|part| part[0].as_str().unwrap()).collect();
        assert!(kept.as_deref() == Some(&joined), "the payload of {} was changed", claim.delivery);
        serde_json::from_str::<Value>(&joined).unwrap();
        // Nobody else is told it, and nobody of another database.
        for (generation, token) in [(generation.as_str(), "other"), ("0", claim.token.as_str())] {
            assert!(snapshot_of(|out| db.store.browse_notification_payload(out, generation, &claim.delivery, token)).unwrap().is_empty());
        }
    }
    let told = db.text("SELECT json_extract(payload_json, '$.release.title') FROM release_notification_occurrences WHERE release_id = 7");
    assert!(told == Some(title));
}

#[test]
fn the_latest_result_keeps_only_known_forms_and_one_for_each_channel() {
    let mut db = Db::new();
    let record = |db: &mut Db, channel: usize, latest: Latest| {
        let measured = db.write(|w| w.notification_results_bytes());
        decided(db.write(|w| w.record_notification_result(channel, &latest, measured)));
    };
    let next = at(TODAY + MINUTE);
    record(&mut db, NTFY, Latest::of("release", Sent::Transient { retry_after_ms: None }, Some("rate_limited"), at(TODAY), Some(&next)));
    record(&mut db, WEBHOOK, Latest::of("test", Sent::Permanent, Some("https://secret"), at(TODAY), Some(&next)));
    record(&mut db, 0, Latest::of("test", Sent::Accepted, Some("rejected"), at(TODAY), None));
    let stored = db.text("SELECT value FROM app_meta WHERE key = 'release_notifications.recent_results'").unwrap();
    assert_eq!(
        stored,
        concat!(
            r#"{"version":1,"channels":{"email":{"at":"2026-06-15T00:00:00.000Z","kind":"test","state":"accepted","code":null,"nextRetryAt":null},"#,
            r#""ntfy":{"at":"2026-06-15T00:00:00.000Z","kind":"release","state":"retry_scheduled","code":"rate_limited","nextRetryAt":"2026-06-15T00:01:00.000Z"},"#,
            r#""gotify":null,"webhook":{"at":"2026-06-15T00:00:00.000Z","kind":"test","state":"failed","code":"unspecified","nextRetryAt":null}}}"#
        )
    );
    // What a stored document has beside that is neither shown nor kept.
    let mut other: Value = serde_json::from_str(&stored).unwrap();
    other["channels"]["ntfy"]["response"] = "secret".into();
    other["channels"]["gotify"] = json!({ "at": "2026-02-30T00:00:00.000Z", "kind": "test", "state": "failed" });
    other["channels"]["pager"] = json!({});
    db.conn().execute("UPDATE app_meta SET value = ?1 WHERE key LIKE '%recent_results'", [other.to_string()]).unwrap();
    record(&mut db, 0, Latest::of("test", Sent::Accepted, None, at(TODAY), None));
    assert_eq!(db.text("SELECT value FROM app_meta WHERE key = 'release_notifications.recent_results'").unwrap(), stored);

    let told = snapshot_of(|out| db.store.browse_notifications(out, ZONE, TODAY + MINUTE)).unwrap();
    let kinds: Vec<u64> = told.iter().map(|record| record[0].as_u64().unwrap()).collect();
    assert_eq!(kinds, [170, 171, 171, 171, 172]);
    assert_eq!(told[4], json!([172, "2026-06-16", TODAY + DAY + 9 * 60 * MINUTE]));
    let generation = db.store.generation().to_owned();
    let configuration = snapshot_of(|out| db.store.browse_notification_configuration(out, "Bogus/Zone")).unwrap();
    assert_eq!(configuration, [json!([173, generation, 0, null, "Bogus/Zone"])]);
}

/// The schedules, due notices, stale reasons and urgent wall-clock ranges of
/// the zone this process runs in, against its line of the corpus. Run by the
/// test below, in a process of its own for each zone.
#[test]
#[ignore = "a process of its own, for one zone"]
fn one_zone_decides_as_the_corpus_does() {
    let zone = std::env::var("TZ").unwrap();
    let line = include_str!("zones.jsonl").lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).find(|line| line["tz"] == zone.as_str()).unwrap();
    let name = line["zone"].as_str().unwrap();
    let documents: Vec<Settings> =
        line["documents"].as_array().unwrap().iter().map(|document| settings::normalize(document.as_str())).collect();
    let mut compared = 0;
    for case in line["schedules"].as_array().unwrap() {
        let schedule = schedule::resolve(case[0].as_str(), case[1].as_str(), "09:00", name);
        let told = schedule.map(|schedule| (String::from_utf8(schedule.fingerprint.to_vec()).unwrap(), schedule.scheduled_ms));
        assert_eq!(told, case[2].as_str().map(|print| (print.to_owned(), case[3].as_i64().unwrap())), "{case}");
        compared += 1;
    }
    for case in line["due"].as_array().unwrap() {
        let settings = &documents[case[2].as_u64().unwrap() as usize];
        let schedule = schedule::resolve(case[0].as_str(), case[1].as_str(), &settings.date_only_time, name);
        let due = schedule.and_then(|schedule| schedule::due(&schedule, settings, case[3].as_i64().unwrap()));
        let told = due.map(|due| json!([due.reason.name(), at(due.due_ms), (due.reason == Reason::Repeat).then(|| at(due.due_ms))]));
        assert_eq!(told.unwrap_or(Value::Null), case[4], "{case}");
        compared += 1;
    }

    let db = Db::new();
    let conn = db.conn();
    conn.execute_batch(
        "INSERT INTO releases (id, project_id, title, planned_date) SELECT value, 7, 'r', '2026-06-15' FROM json_each('[2,3,4,5,6,7,8,9]');
         UPDATE releases SET published_date = '2026-06-01' WHERE id IN (2, 4);
         UPDATE releases SET archived_at = '2026-06-01' WHERE id IN (3, 4);
         UPDATE releases SET project_id = 8 WHERE id IN (4, 5, 6);
         UPDATE releases SET planned_time = '10:00' WHERE id = 7;
         UPDATE releases SET planned_date = NULL WHERE id = 8;",
    )
    .unwrap();
    let scheduled = line["scheduled"].as_i64().unwrap();
    let deliveries =
        [("release.scheduled", 0, None), ("release.advance", -1440, None), ("release.overdue", 60, None), ("release.overdue_repeat", 180, Some(180)),
            ("release.overdue_repeat", 181, Some(181)), ("release.overdue", 90, None)];
    let mut release_statement = conn.prepare(RELEASE).unwrap();
    for case in line["stale"].as_array().unwrap() {
        let number = |index: usize| case[index].as_i64().unwrap();
        let settings = &documents[number(1) as usize];
        let (reason, minutes, repeat) = deliveries[number(2) as usize];
        let channel = settings::channel(case[4].as_str().unwrap()).unwrap();
        // As a stored row is read.
        let sql = format!(
            "SELECT {} FROM (SELECT 1 AS rowid, ?1 AS channel, ?2 AS activation_generation, ?3 AS destination_identity) d,
                 (SELECT ?4 AS release_id, ?5 AS reason, ?6 AS schedule_fingerprint, ?7 AS due_at, ?8 AS repeat_due_at) o",
            Queued::COLUMNS
        );
        let instant = |minutes: i64| at(scheduled + minutes * MINUTE);
        let queued = conn
            .query_row(
                &sql,
                params![CHANNELS[channel], number(5), "a".repeat(64), number(0) + 1, reason, line["fingerprint"].as_str(), instant(minutes), repeat.map(instant)],
                Queued::read,
            )
            .unwrap();
        let destinations = match case[6].as_str().unwrap() {
            "none" => Destinations::default(),
            same => ready(&[(channel, if same == "same" { b'a' } else { b'b' })]),
        };
        let standing = schedule::standing(&mut release_statement, queued.release, settings, name).unwrap();
        let told = queued.stale(&standing, settings, &destinations, scheduled + number(3) * MINUTE);
        assert_eq!(told, case[7].as_str(), "{case}");
        compared += 1;
    }

    // Exactly the minutes that resolve into a range are found for it.
    for (day, hours) in [("2026-03-08", 60), ("2026-11-01", 60), ("2026-04-05", 40), ("2026-10-04", 40), ("2011-12-30", 72), ("2018-11-04", 40)] {
        let from = schedule::instant_ms(&format!("{day}T00:00:00.000Z")).unwrap() - 20 * 60 * MINUTE + 17_123;
        let through = from + hours * 60 * MINUTE;
        let ranges = schedule::walls(from, through);
        assert!(ranges.windows(2).all(|pair| pair[0].through < pair[1].from), "{ranges:?}");
        for minute in 0..=(hours + 50) * 60 {
            let wall = (from.div_euclid(MINUTE) + minute - 25 * 60) * 60;
            let text = schedule::wall_text(wall);
            let resolved = schedule::resolve(Some(&text[..10]), Some(&text[11..]), "09:00", name).map(|schedule| schedule.scheduled_ms);
            let found = ranges.iter().find(|range| (range.from..=range.through).contains(&wall)).map(|range| (wall - range.offset) * 1000);
            assert_eq!(found, resolved.filter(|instant| *instant > from && *instant <= through), "{text} of {ranges:?}");
        }
    }
    println!("ZONE {zone}: {compared} compared");
}

#[test]
fn every_zone_decides_as_the_corpus_does() {
    let zones: Vec<String> = include_str!("zones.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["tz"].as_str().unwrap().to_owned())
        .collect();
    assert!(zones.len() >= 10);
    let running: Vec<_> = zones
        .iter()
        .map(|zone| {
            Command::new(std::env::current_exe().unwrap())
                .args(["persistence::notifications::tests::one_zone_decides_as_the_corpus_does", "--exact", "--ignored", "--nocapture"])
                .env("TZ", zone)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for (zone, child) in zones.iter().zip(running) {
        let done = child.wait_with_output().unwrap();
        let (told, failed) = (String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
        assert!(done.status.success() && told.contains(&format!("ZONE {zone}: ")), "{zone}: {told}{failed}");
        print!("{}", told.lines().filter(|line| line.contains("ZONE")).map(|line| format!("{line}\n")).collect::<String>());
    }
}

/// The clock the operations use is the one the corpus's instants are of.
#[test]
fn the_clock_is_unix_time_in_milliseconds() {
    assert!(now_ms() > TODAY - 365 * DAY && schedule::instant_ms(&at(now_ms())).is_some());
}
