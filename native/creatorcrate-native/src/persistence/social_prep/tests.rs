//! Social Preparation, against a real database with the application's own
//! schema: what the operator issues, and what a helper may do with it.

use serde_json::{Value, json};

use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;
use crate::persistence::releases::tests::planned;

/// Forty-three characters, as an intent and a bearer token have.
fn capability(mark: char) -> CapabilityDigest {
    CapabilityDigest::of(&mark.to_string().repeat(43)).unwrap()
}

fn launch(mark: char) -> Launch {
    Launch { digest: capability(mark).hex(), expires_at: "2099-01-01 00:00:00".to_owned() }
}

/// [`planned`] with release 2, which is published, chosen for `patreon` and
/// `x` and given the assets 1 and 2.
fn prepared() -> Db {
    let db = planned();
    db.conn()
        .execute_batch(
            "INSERT INTO release_social_platforms (release_id, platform) VALUES (2, 'patreon'), (2, 'x');
             INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (2, 1, 'preview', 1), (2, 2, 'primary', 0);",
        )
        .unwrap();
    db
}

fn activate(db: &mut Db, mark: char) -> Decided<Attempt> {
    db.write(|w| w.activate(2, None, false, &launch(mark), "projects"))
}

fn code<T: std::fmt::Debug>(decided: Decided<T>) -> &'static str {
    decided.expect_err("a refusal").code
}

fn state(db: &Db, session: &str) -> String {
    db.text(&format!("SELECT state FROM social_prep_sessions WHERE id = '{session}'")).unwrap()
}

fn platforms(db: &Db) -> String {
    db.text("SELECT group_concat(platform || ':' || status || ':' || attempts, ' ') FROM (SELECT * FROM release_social_platforms WHERE release_id = 2 ORDER BY platform)").unwrap()
}

fn asked(db: &Db, session: &str, token: char, what: &Asked) -> Vec<Value> {
    records(|out| db.store.browse_session(out, session, &capability(token), what))
}

/// A session issued and redeemed: its id and the mark of its token.
fn redeemed(db: &mut Db) -> (String, char) {
    let attempt = activate(db, 'i').unwrap();
    db.write(|w| w.redeem(&capability('i'), &capability('t').hex())).unwrap();
    (attempt.session, 't')
}

fn report(db: &mut Db, session: &str, token: char, platform: &str, status: &str) -> Decided<Reported> {
    db.write(|w| w.report_platform(session, &capability(token), platform, (status, Some("code"), None)))
}

#[test]
fn an_attempt_is_issued_with_its_assets_and_platforms() {
    let mut db = prepared();
    let attempt = activate(&mut db, 'i').unwrap();
    assert_eq!((attempt.kind.as_str(), attempt.state.as_str(), attempt.platforms.as_str()), ("initial", "issued", "patreon,x"));
    assert_eq!(platforms(&db), "patreon:pending:1 x:pending:1");
    assert_eq!(
        db.text("SELECT group_concat(asset_id || role || sort_order || relative_path, ' ') FROM (SELECT * FROM social_prep_session_assets ORDER BY sort_order)").as_deref(),
        Some("2primary0a.png 1preview1art/C.png")
    );
    // Only the digest is anywhere in the database.
    assert_eq!(db.text("SELECT intent_hash FROM social_prep_sessions"), Some(capability('i').hex()));
    assert_eq!(code(activate(&mut db, 'j')), ATTEMPT_IN_PROGRESS);
}

#[test]
fn a_preparation_is_refused_for_every_reason_the_application_has() {
    let mut db = prepared();
    let named = |db: &mut Db, platforms: &[&str], reprepare| {
        let platforms: Vec<String> = platforms.iter().map(|p| (*p).to_owned()).collect();
        db.write(|w| w.activate(2, Some(&platforms), reprepare, &launch('i'), "projects"))
    };
    assert_eq!(code(named(&mut db, &["bluesky"], false)), UNKNOWN_PLATFORM);
    assert_eq!(code(named(&mut db, &["x"], true)), PLATFORM_NOT_PREPARED);
    assert_eq!(code(db.write(|w| w.activate(2, None, true, &launch('i'), "projects"))), PLATFORM_NOT_PREPARED);
    assert_eq!(code(named(&mut db, &[], false)), NOTHING_RETRYABLE);
    for (release, field) in [(1, "release_not_published"), (99, "release_not_published")] {
        let refusal = db.write(|w| w.activate(release, None, false, &launch('i'), "projects")).unwrap_err();
        assert_eq!((refusal.code, refusal.fields[0].field), (VALIDATION_FAILED, field));
    }
    db.conn().execute_batch("UPDATE assets SET is_present = 0 WHERE id = 1").unwrap();
    let refusal = activate(&mut db, 'i').unwrap_err();
    assert_eq!((refusal.code, refusal.fields[0].field, refusal.fields[0].message.as_str()), (VALIDATION_FAILED, "asset_missing", "blocking"));
    db.conn().execute_batch("UPDATE assets SET is_present = 1; UPDATE release_social_platforms SET status = 'ready' WHERE platform = 'x'").unwrap();
    assert_eq!(code(named(&mut db, &["x"], false)), REPREPARE_REQUIRED);
    assert_eq!(named(&mut db, &["x"], true).unwrap().kind, "reprepare");
    db.conn().execute_batch("UPDATE app_meta SET value = '0' WHERE key = 'social_prep.enabled'").unwrap();
    assert_eq!(code(activate(&mut db, 'i')), DISABLED);
}

/// A file native work has not settled is no input of a preparation: itself,
/// beneath a folder or as the folder of it, whatever its case.
#[test]
fn a_preparation_waits_for_native_work_on_its_files() {
    for (path, source, waits) in [
        ("ART/c.PNG", None, true),
        ("art", None, true),
        ("art/C.png/x", None, true),
        ("other", Some("a.png"), true),
        ("art/D.png", None, false),
    ] {
        let mut db = prepared();
        db.conn()
            .execute_batch(&format!(
                "INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, created_at, updated_at)
                     VALUES ('{0}', '{1}', 'archive', 7, 'projects', 'p', 'executing', 1, 1);
                 INSERT INTO native_operation_items (operation_id, ordinal, effect, path, source_path, state, pending)
                     VALUES ('{0}', 0, '{2}', '{path}', {3}, 'planned', 1);",
                "a".repeat(32),
                crate::persistence::tests::GENERATION,
                if source.is_some() { "move" } else { "publish" },
                source.map_or("NULL".to_owned(), |source| format!("'{source}'")),
            ))
            .unwrap();
        let decided = activate(&mut db, 'i');
        match waits {
            true => assert_eq!(decided.unwrap_err().fields[0].field, "asset_native_pending", "{path}"),
            false => assert!(decided.is_ok(), "{path}"),
        }
        let elsewhere = db.write(|w| w.activate(2, None, false, &launch('k'), "elsewhere"));
        assert_eq!(elsewhere.is_ok(), waits, "only the root the files are in counts");
    }
}

#[test]
fn an_intent_redeems_once_and_only_before_it_expires() {
    let mut db = prepared();
    let attempt = activate(&mut db, 'i').unwrap();
    assert_eq!(code(db.write(|w| w.redeem(&capability('x'), &capability('t').hex()))), INVALID_INTENT);
    let done = db.write(|w| w.redeem(&capability('i'), &capability('t').hex())).unwrap();
    assert_eq!((done.session.as_str(), done.release), (attempt.session.as_str(), 2));
    // The one who redeemed it finds it redeemed; nobody else redeems it.
    assert_eq!(db.write(|w| w.redeem(&capability('i'), &capability('t').hex())).unwrap(), done);
    assert_eq!(code(db.write(|w| w.redeem(&capability('i'), &capability('u').hex()))), INVALID_INTENT);
    let ends = "SELECT (strftime('%s', attempt_deadline_at) - strftime('%s', redeemed_at)) || ' ' || (strftime('%s', manual_confirmation_expires_at) - strftime('%s', redeemed_at)) FROM social_prep_sessions";
    assert_eq!(db.text(ends).as_deref(), Some("1800 86400"));

    let mut db = prepared();
    activate(&mut db, 'i').unwrap();
    db.conn().execute_batch("UPDATE social_prep_sessions SET expires_at = datetime('now')").unwrap();
    assert_eq!(code(db.write(|w| w.redeem(&capability('i'), &capability('t').hex()))), INVALID_INTENT);
    assert_eq!(state(&db, &db.text("SELECT id FROM social_prep_sessions").unwrap()), "issued");
}

/// Whichever commits first wins: a redeemed session is not replaced, and a
/// replaced one is not redeemed.
#[test]
fn redeeming_and_reissuing_exclude_each_other() {
    let mut db = prepared();
    let first = activate(&mut db, 'i').unwrap().session;
    db.write(|w| w.redeem(&capability('i'), &capability('t').hex())).unwrap();
    assert_eq!(code(db.write(|w| w.reissue(2, &first, &launch('j'), "projects"))), ATTEMPT_NOT_REISSUABLE);
    assert_eq!(db.number("SELECT COUNT(*) FROM social_prep_sessions"), 1);

    let mut db = prepared();
    let first = activate(&mut db, 'i').unwrap().session;
    let second = db.write(|w| w.reissue(2, &first, &launch('j'), "projects")).unwrap();
    assert_eq!((second.kind.as_str(), state(&db, &first).as_str()), ("retry", "expired"));
    assert_eq!(platforms(&db), "patreon:pending:2 x:pending:2");
    assert_eq!(code(db.write(|w| w.redeem(&capability('i'), &capability('t').hex()))), INVALID_INTENT);
    assert_eq!(db.write(|w| w.redeem(&capability('j'), &capability('t').hex())).unwrap().session, second.session);
    // Nor is one that was replaced, is another release's or is none.
    for (release, session) in [(2, first.as_str()), (1, second.session.as_str()), (2, "none")] {
        assert!(db.write(|w| w.reissue(release, session, &launch('k'), "projects")).is_err());
    }
}

/// Two connections at once, both ways round, many times: exactly one wins.
#[test]
fn a_redemption_and_a_reissue_at_the_same_time_leave_one_winner() {
    let (mut redeemed_first, mut reissued_first) = (0, 0);
    for round in 0..40 {
        let mut db = prepared();
        let first = activate(&mut db, 'i').unwrap().session;
        let mut other = Store::open(&db.path).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (redeemed, reissued) = std::thread::scope(|scope| {
            let redeeming = scope.spawn(|| {
                barrier.wait();
                other.write(|w| w.redeem(&capability('i'), &capability('t').hex())).unwrap()
            });
            barrier.wait();
            if round % 2 == 0 {
                std::thread::yield_now();
            }
            let reissued = db.store.write(|w| w.reissue(2, &first, &launch('j'), "projects")).unwrap();
            (redeeming.join().unwrap(), reissued)
        });
        assert_ne!(redeemed.is_ok(), reissued.is_ok(), "exactly one");
        if redeemed.is_ok() {
            redeemed_first += 1;
            assert_eq!((state(&db, &first).as_str(), db.number("SELECT COUNT(*) FROM social_prep_sessions")), ("redeemed", 1));
        } else {
            reissued_first += 1;
            assert_eq!((state(&db, &first).as_str(), db.number("SELECT COUNT(*) FROM social_prep_sessions")), ("expired", 2));
        }
        assert_eq!(db.number("SELECT COUNT(*) FROM social_prep_sessions WHERE state IN ('issued', 'redeemed')"), 1);
    }
    assert_eq!(redeemed_first + reissued_first, 40);
}

#[test]
fn a_session_answers_only_its_own_token_and_only_in_time() {
    let mut db = prepared();
    let (session, token) = redeemed(&mut db);
    let refusal = |db: &Db, session: &str, token: char, what: &Asked| asked(db, session, token, what)[0].clone();
    let platform = || Asked::Posted { platform: "x".to_owned() };
    assert_eq!(asked(&db, &session, token, &Asked::Status)[0][3], json!("redeemed"));
    // An unknown session and a wrong token are told alike, and nothing else.
    for (session, token) in [(session.as_str(), 'w'), ("unknown", token), (session.as_str(), 'i')] {
        for what in [Asked::Status, Asked::Prepared, Asked::Link, Asked::Asset { asset: 1 }, platform()] {
            assert_eq!(asked(&db, session, token, &what), [json!([tag::REFUSED, TOKEN_INVALID])]);
        }
    }
    // Neither can be confused with a session that was never redeemed.
    db.conn().execute_batch("INSERT INTO social_prep_sessions (id, release_id, kind, state, expires_at) VALUES ('raw', 1, 'initial', 'issued', '2099-01-01 00:00:00')").unwrap();
    assert_eq!(refusal(&db, "raw", token, &Asked::Status), json!([tag::REFUSED, TOKEN_INVALID]));

    // Each state, while preparing and afterwards.
    for (now, preparing, afterwards) in
        [("superseded", SUPERSEDED, SUPERSEDED), ("finished", FINISHED, NOT_OWNED), ("expired", NOT_ACTIVE, SUPERSEDED), ("issued", NOT_ACTIVE, NOT_ELIGIBLE)]
    {
        db.conn().execute("UPDATE social_prep_sessions SET state = ?1 WHERE id = ?2", [now, session.as_str()]).unwrap();
        assert_eq!(refusal(&db, &session, token, &Asked::Status), json!([tag::REFUSED, preparing]), "{now}");
        assert_eq!(refusal(&db, &session, token, &Asked::Posted { platform: "bluesky".to_owned() }), json!([tag::REFUSED, afterwards]), "{now}");
    }
    // The deadline is told before the state, and each use has its own.
    db.conn().execute_batch("UPDATE social_prep_sessions SET attempt_deadline_at = datetime('now')").unwrap();
    assert_eq!(refusal(&db, &session, token, &Asked::Status), json!([tag::REFUSED, TOKEN_EXPIRED]));
    db.conn().execute_batch("UPDATE social_prep_sessions SET state = 'finished', manual_confirmation_expires_at = NULL").unwrap();
    assert_eq!(refusal(&db, &session, token, &platform()), json!([tag::REFUSED, TOKEN_EXPIRED]));
    assert_eq!(code(report(&mut db, &session, token, "x", "starting")), TOKEN_EXPIRED);
    assert_eq!(code(db.write(|w| w.confirm_posted(&session, &capability(token), "x"))), TOKEN_EXPIRED);
    assert_eq!(code(db.write(|w| w.link_release(&session, &capability(token), None, None))), TOKEN_EXPIRED);
}

#[test]
fn a_session_ends_with_its_last_platform() {
    let mut db = prepared();
    let (session, token) = redeemed(&mut db);
    assert_eq!(code(report(&mut db, &session, token, "bluesky", "starting")), PLATFORM_NOT_IN_RELEASE);
    assert_eq!(code(report(&mut db, &session, token, "x", "prepared")), INVALID_TRANSITION);
    assert_eq!(report(&mut db, &session, token, "x", "starting").unwrap().attempts, 1);
    assert!(report(&mut db, &session, token, "x", "prepared").unwrap().prepared_at.is_some());
    assert_eq!(state(&db, &session), "redeemed");
    let last = report(&mut db, &session, token, "patreon", "failed").unwrap();
    assert_eq!((last.release, last.project, last.prepared_at), (2, 7, None));
    assert_eq!(state(&db, &session), "finished");
    assert_eq!(code(report(&mut db, &session, token, "patreon", "failed")), FINISHED);
    // Prepared anew, the platform is another session's.
    let next = activate(&mut db, 'j').unwrap();
    assert_eq!((next.kind.as_str(), next.platforms.as_str()), ("retry", "patreon"));
    db.conn().execute("UPDATE social_prep_sessions SET state = 'redeemed' WHERE id = ?1", [&session]).unwrap_err();
}

#[test]
fn a_platform_another_session_took_over_is_no_longer_reported() {
    let mut db = prepared();
    let (session, token) = redeemed(&mut db);
    db.conn().execute_batch("UPDATE release_social_platforms SET session_id = NULL WHERE platform = 'x'").unwrap();
    assert_eq!(code(report(&mut db, &session, token, "x", "starting")), SUPERSEDED);
}

#[test]
fn a_quiet_attempt_gives_way_and_a_busy_one_does_not() {
    let mut db = prepared();
    let (session, _) = redeemed(&mut db);
    assert_eq!(code(activate(&mut db, 'j')), ATTEMPT_IN_PROGRESS);
    let quiet = "UPDATE social_prep_sessions SET updated_at = datetime('now', '-16 minutes')";
    db.conn().execute_batch(quiet).unwrap();
    assert_eq!(code(activate(&mut db, 'j')), ATTEMPT_IN_PROGRESS, "a platform was heard of since");
    db.conn().execute_batch("UPDATE release_social_platforms SET updated_at = datetime('now', '-15 minutes')").unwrap();
    assert_eq!(activate(&mut db, 'j').unwrap().kind, "retry");
    assert_eq!(state(&db, &session), "superseded");
}

#[test]
fn a_post_is_confirmed_once_and_counted() {
    let mut db = prepared();
    let (session, token) = redeemed(&mut db);
    let confirm = |db: &mut Db, platform: &str| db.write(|w| w.confirm_posted(&session, &capability(token), platform));
    assert_eq!(code(confirm(&mut db, "x")), NOT_READY);
    assert_eq!(code(confirm(&mut db, "bluesky")), NOT_OWNED);
    db.conn().execute_batch("UPDATE release_social_platforms SET status = 'ready'").unwrap();
    let done = confirm(&mut db, "x").unwrap();
    assert_eq!((done.posted, done.total), (1, 2));
    db.conn().execute_batch("UPDATE release_social_platforms SET posted_at = '2020-01-01 00:00:00' WHERE platform = 'x'").unwrap();
    assert_eq!(confirm(&mut db, "x").unwrap().posted_at, "2020-01-01 00:00:00", "found posted, not posted again");
    let told = asked(&db, &session, token, &Asked::Posted { platform: "x".to_owned() });
    assert_eq!((&told[0][2], &told[1]), (&json!("posted"), &json!([tag::COMPLETION, 1, 2])));
    db.conn().execute_batch("UPDATE release_social_platforms SET is_selected = 0 WHERE platform = 'patreon'").unwrap();
    assert_eq!(code(confirm(&mut db, "patreon")), CONFLICT);
}

/// Which release's link that is, the session says; it needs a platform the
/// session made ready, and the release must be open.
#[test]
fn the_link_is_that_of_the_sessions_own_release() {
    let mut db = prepared();
    let (session, token) = redeemed(&mut db);
    let link = |db: &mut Db, link: Option<&str>, expected: Option<&str>| db.write(|w| w.link_release(&session, &capability(token), link, expected));
    assert_eq!(code(link(&mut db, None, None)), LINK_NOT_ELIGIBLE);
    assert_eq!(asked(&db, &session, token, &Asked::Link), [json!([tag::REFUSED, LINK_NOT_ELIGIBLE])]);
    db.conn().execute_batch("UPDATE release_social_platforms SET status = 'ready' WHERE platform = 'x'").unwrap();
    assert_eq!(asked(&db, &session, token, &Asked::Link), [json!([tag::LINK, null])]);
    assert!(link(&mut db, Some(" https://p.example/2 "), None).unwrap().1);
    assert!(!link(&mut db, Some("https://p.example/2"), Some("whatever")).unwrap().1, "it already has it");
    let conflict = link(&mut db, Some("https://p.example/3"), None).unwrap_err();
    assert_eq!((conflict.code, conflict.fields[0].message.as_str()), (releases::LINK_CONFLICT, "https://p.example/2"));
    assert_eq!(code(link(&mut db, Some("nowhere"), Some("https://p.example/2"))), releases::RELEASE_INVALID);
    assert!(link(&mut db, Some(""), Some("https://p.example/2")).unwrap().1);
    assert_eq!(db.text("SELECT patreon_url FROM releases WHERE id = 1").as_deref(), Some("https://a.example/1"), "no other release's");
    db.conn().execute_batch("UPDATE releases SET archived_at = 'x' WHERE id = 2").unwrap();
    assert_eq!(code(link(&mut db, None, None)), releases::RELEASE_ARCHIVED);
    assert_eq!(asked(&db, &session, token, &Asked::Link), [json!([tag::REFUSED, releases::RELEASE_ARCHIVED])]);
}

#[test]
fn a_file_is_told_only_if_the_session_was_made_with_it() {
    let mut db = prepared();
    let (session, token) = redeemed(&mut db);
    db.conn().execute_batch("UPDATE projects SET project_dir = '7-seven' WHERE id = 7; INSERT INTO release_assets (release_id, asset_id) VALUES (2, 3)").unwrap();
    let file = |db: &Db, asset| asked(db, &session, token, &Asked::Asset { asset });
    // Moved since, it is told where it is now.
    db.conn().execute_batch("UPDATE assets SET relative_path = 'moved.png' WHERE id = 1").unwrap();
    assert_eq!(file(&db, 1), [json!([tag::FILE, "7-seven", "moved.png", "C.png", "image/png"])]);
    // Selected since, it is not part of what was authorized; nor is any other.
    for other in [3, 90, 99] {
        assert_eq!(file(&db, other), [json!([tag::REFUSED, ASSET_NOT_IN_PREPARATION])]);
    }
    db.conn().execute_batch("UPDATE assets SET category_id = NULL, project_id = 9 WHERE id = 1").unwrap();
    assert_eq!(file(&db, 1), [json!([tag::REFUSED, ASSET_UNAVAILABLE])]);
}

#[test]
fn what_was_prepared_is_told_as_it_was_prepared() {
    let mut db = prepared();
    db.conn().execute_batch("INSERT INTO app_meta (key, value) VALUES ('open_locally.windows_projects_path', 'P:\\x') ON CONFLICT(key) DO UPDATE SET value = excluded.value").unwrap();
    let (session, token) = redeemed(&mut db);
    db.conn().execute_batch("UPDATE assets SET filename = 'later.png' WHERE id = 1").unwrap();
    let told = asked(&db, &session, token, &Asked::Prepared);
    let kinds: Vec<u64> = told.iter().map(|record| record[0].as_u64().unwrap()).collect();
    assert_eq!(kinds, [131, 133, 133, 137, 138, 138]);
    assert_eq!(told[3], json!([137, "Two", "words", null, "P:\\x"]));
    assert_eq!((&told[5][1], &told[5][4]), (&json!(1), &json!("C.png")));
    assert!(!serde_json::to_string(&told).unwrap().contains(&capability(token).hex()));
}

#[test]
fn the_operators_action_follows_the_release() {
    let mut db = prepared();
    let action = |db: &Db| records(|out| db.store.browse_action(out, 2));
    assert_eq!(action(&db), [json!([tag::ACTION, "activate", null])]);
    let session = activate(&mut db, 'i').unwrap().session;
    assert_eq!(action(&db), [json!([tag::ACTION, "reissue", session])]);
    db.write(|w| w.redeem(&capability('i'), &capability('t').hex())).unwrap();
    assert_eq!(action(&db), Vec::<Value>::new(), "nothing while it is active");
    db.conn().execute_batch("UPDATE social_prep_sessions SET state = 'finished'; UPDATE release_social_platforms SET status = 'ready'").unwrap();
    assert_eq!(action(&db), [json!([tag::ACTION, "reprepare", null])]);
    db.conn().execute_batch("UPDATE release_social_platforms SET status = 'posted', posted_at = 'x'").unwrap();
    assert_eq!(action(&db), Vec::<Value>::new());
    db.conn().execute_batch("UPDATE app_meta SET value = 'x,patreon' WHERE key = 'social_prep.platforms'").unwrap();
    assert_eq!(platforms_of(Some("x,patreon")), Vec::<&str>::new(), "a setting the application would not have stored is none");
}

#[test]
fn settings_are_stored_as_the_application_stores_them() {
    let mut db = prepared();
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    assert!(db.write(|w| w.set_preparation(Some(false), Some(&names(&["bluesky", "patreon"])))).unwrap());
    let stored = "SELECT group_concat(value, '|') FROM (SELECT value FROM app_meta WHERE key LIKE 'social_prep.%' ORDER BY key)";
    assert_eq!(db.text(stored).as_deref(), Some("0|patreon,bluesky"));
    assert!(!db.write(|w| w.set_preparation(Some(false), None)).unwrap());
    for (wrong, message) in [(&["X"][..], "Unsupported Social Preparation platform: X."), (&["x", "x"], "Duplicate Social Preparation platform: x.")] {
        assert_eq!(db.write(|w| w.set_preparation(Some(true), Some(&names(wrong)))).unwrap_err().fields[0].message, message);
    }
    assert_eq!(db.text(stored).as_deref(), Some("0|patreon,bluesky"));
}

#[test]
fn a_launch_is_a_digest_and_a_time() {
    assert!(launch('i').sound());
    for (digest, expires_at) in [("ab", "2099-01-01 00:00:00"), (&"A".repeat(64), "2099-01-01 00:00:00"), (&"a".repeat(64), "2099-01-01T00:00:00")] {
        assert!(!Launch { digest: digest.to_owned(), expires_at: expires_at.to_owned() }.sound());
    }
    assert!(reportable("pending") && reportable("cancelled") && !reportable("posted") && !reportable("other"));
    assert!(CapabilityDigest::of(&"a".repeat(42)).is_none() && CapabilityDigest::of(&"+".repeat(43)).is_none());
}
