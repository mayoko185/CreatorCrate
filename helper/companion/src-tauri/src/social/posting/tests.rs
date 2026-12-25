//! [`CreatorCrate`] fails every one of these if a confirmation doesn't have an empty body.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::Platform::{Bluesky, Patreon, X};
use super::*;
use crate::social::mock_server::{CreatorCrate, INTENT, SESSION, TOKEN, Trouble};
use crate::social::session::SessionId;
use crate::social::transport::REQUEST_TIMEOUT;
use crate::social::views::tests::{Setup, json_of, setup};

/// A ready post for two platforms of a release that has three.
fn ready(name: &str) -> (Setup, CreatorCrate, Arc<Prepared>) {
    let setup = setup(name);
    let cc = CreatorCrate::new(&[("x", vec![]), ("patreon", vec![])], &[]);
    cc.state.lock().unwrap().other_platforms = (1, 0);
    let session = setup.publish(&cc);
    let post = setup.views.ready_post(&session).unwrap();
    assert!(requests(&cc).is_empty(), "preparing doesn't confirm anything");
    (setup, cc, post)
}

fn status(view: &PostingView, platform: Platform) -> Status {
    view.platforms.iter().find(|row| row.platform == platform).unwrap().status
}

fn message(view: &PostingView, platform: Platform) -> &str {
    &view.platforms.iter().find(|row| row.platform == platform).unwrap().message
}

fn counts(view: &PostingView) -> Option<(u32, u32, bool)> {
    view.total.map(|it| (it.posted_count, it.total_count, it.is_complete))
}

/// Such as "POST x".
fn requests(cc: &CreatorCrate) -> Vec<String> {
    let log = cc.log().into_iter();
    log.filter_map(|it| Some(it.strip_suffix("/posted")?.replace("/platforms/", ""))).collect()
}

fn wait_for(cc: &CreatorCrate, request: &str) {
    let begun = Instant::now();
    while requests(cc).last().is_none_or(|last| last != request) {
        assert!(begun.elapsed() < Duration::from_secs(20), "{request}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_confirmation_has_no_body_and_the_server_counts() {
    let (_setup, cc, post) = ready("posted-confirm");
    let view = post.posting.check(&post);
    assert_eq!(requests(&cc), ["GET x", "GET patreon"]);
    assert_eq!(counts(&view), Some((0, 3, false)), "the third isn't part of this post");
    assert_eq!((status(&view, X), status(&view, Patreon)), (Status::Ready, Status::Ready));

    let view = post.posting.confirm(&post, X).unwrap();
    assert_eq!((status(&view, X), status(&view, Patreon)), (Status::Posted, Status::Ready));
    assert_eq!(counts(&view), Some((1, 3, false)));
    let shown = serde_json::to_value(&view).unwrap();
    assert_eq!(shown["platforms"][0]["postedAt"], "2026-12-24 12:10:00");
    assert_eq!(shown["total"], json!({ "postedCount": 1, "totalCount": 3, "isComplete": false }));

    let sent = cc.server.received().last().unwrap().clone();
    assert_eq!((&*sent.method, &*sent.body), ("POST", ""));
    assert_eq!(sent.path, format!("/social-prep/{SESSION}/platforms/x/posted"));
    assert_eq!(sent.field("content-length"), Some("0"));
    for field in ["content-type", "transfer-encoding", "cookie"] {
        assert_eq!(sent.field(field), None);
    }

    // The other platform was posted elsewhere in the meantime.
    cc.state.lock().unwrap().other_platforms = (1, 1);
    let view = post.posting.confirm(&post, Patreon).unwrap();
    assert_eq!(counts(&view), Some((3, 3, true)));
    let before = requests(&cc).len();
    post.posting.confirm(&post, X).unwrap();
    post.posting.retry(&post, X).unwrap();
    assert_eq!(requests(&cc).len(), before, "what is posted isn't confirmed again");
    assert_eq!(post.posting.confirm(&post, Bluesky).err(), Some(Unknown));
}

/// The guard of all other tests here, so it has to work itself.
#[test]
#[should_panic(expected = "content-type: application/json")]
fn a_confirmation_with_an_empty_object_would_fail_the_test() {
    use std::io::{Read, Write};

    let cc = CreatorCrate::new(&[("x", vec![])], &[]);
    let mut connection = std::net::TcpStream::connect(cc.server.address()).unwrap();
    let request = format!(
        "POST /social-prep/{SESSION}/platforms/x/posted HTTP/1.1\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{{}}"
    );
    connection.write_all(request.as_bytes()).unwrap();
    let _ = connection.read(&mut [0; 16]);
}

#[test]
fn repeated_clicks_send_one_confirmation_and_platforms_take_turns() {
    let (_setup, cc, post) = ready("posted-twice");
    cc.trouble("POST", "posted", Trouble::Delay);
    std::thread::scope(|scope| {
        let clicks = [(); 3].map(|()| scope.spawn(|| post.posting.confirm(&post, X).unwrap()));
        wait_for(&cc, "POST x");
        // The user has switched to the other platform and confirms that as well.
        let other = post.posting.confirm(&post, Patreon).unwrap();
        for click in clicks {
            assert_eq!(status(&click.join().unwrap(), X), Status::Posted);
        }
        assert_eq!((status(&other, X), status(&other, Patreon)), (Status::Posted, Status::Posted));
        assert_eq!(counts(&other), Some((2, 3, false)));
    });
    assert_eq!(requests(&cc), ["POST x", "POST patreon"]);
}

#[test]
fn a_lost_answer_is_looked_up_once() {
    for trouble in [Trouble::LoseAnswer, Trouble::Damage] {
        let (_setup, cc, post) = ready("posted-lost");
        cc.trouble("POST", "posted", trouble);
        let view = post.posting.confirm(&post, X).unwrap();
        assert_eq!((status(&view, X), counts(&view)), (Status::Posted, Some((1, 3, false))));
        assert_eq!(requests(&cc), ["POST x", "GET x"]);
    }
    for trouble in [Trouble::LoseRequest, Trouble::Refuse(503, "busy"), Trouble::Refuse(401, "login")] {
        let (_setup, cc, post) = ready("posted-not");
        cc.trouble("POST", "posted", trouble);
        let view = post.posting.confirm(&post, X).unwrap();
        assert_eq!((status(&view, X), message(&view, X)), (Status::Failed, NOT_RECORDED));
        assert_eq!(requests(&cc), ["POST x", "GET x"], "it isn't repeated without the user");
        let view = post.posting.retry(&post, X).unwrap();
        assert_eq!((status(&view, X), message(&view, X)), (Status::Posted, ""));
        assert_eq!(requests(&cc)[2..], ["GET x", "POST x"]);
    }
}

#[test]
fn retrying_asks_first_whether_the_server_knows_already() {
    let (_setup, cc, post) = ready("posted-retry");
    cc.trouble("POST", "posted", Trouble::LoseAnswer);
    cc.trouble("GET", "posted", Trouble::LoseAnswer);
    let view = post.posting.confirm(&post, X).unwrap();
    assert_eq!((status(&view, X), message(&view, X)), (Status::Uncertain, UNCERTAIN));
    assert_eq!(status(&view, Patreon), Status::Ready, "the other platform isn't affected");
    // Still unreachable.
    cc.trouble("GET", "posted", Trouble::LoseAnswer);
    assert_eq!(status(&post.posting.retry(&post, X).unwrap(), X), Status::Uncertain);
    let before = requests(&cc).len();
    let view = post.posting.retry(&post, X).unwrap();
    assert_eq!((status(&view, X), counts(&view)), (Status::Posted, Some((1, 3, false))));
    assert_eq!(requests(&cc)[before..], ["GET x"], "it had worked the first time");

    // An ordinary click is just as careful.
    cc.trouble("POST", "posted", Trouble::LoseRequest);
    cc.trouble("GET", "posted", Trouble::Damage);
    let view = post.posting.confirm(&post, Patreon).unwrap();
    assert_eq!((status(&view, Patreon), message(&view, Patreon)), (Status::Uncertain, UNSUPPORTED));
    let before = requests(&cc).len();
    assert_eq!(status(&post.posting.confirm(&post, Patreon).unwrap(), Patreon), Status::Posted);
    assert_eq!(requests(&cc)[before..], ["GET patreon", "POST patreon"]);
}

#[test]
fn a_token_that_no_longer_works_ends_it_for_all_platforms() {
    let expired = "The time for this post has run out. Prepare it again in CreatorCrate.";
    let ended = "CreatorCrate has ended this preparation. Prepare the post again there.";
    for (code, refusal, text) in [
        (401, "confirmation_token_expired", expired),
        (409, "attempt_superseded", "This post was prepared again since. Use the newer window or link."),
        (403, "confirmation_token_invalid", ended),
        (409, "attempt_not_confirmable", ended),
    ] {
        let (_setup, cc, post) = ready("posted-lapsed");
        cc.trouble("POST", "posted", Trouble::Refuse(code, refusal));
        let view = post.posting.confirm(&post, X).unwrap();
        for platform in [X, Patreon] {
            assert_eq!((status(&view, platform), message(&view, platform)), (Status::Unavailable, text));
        }
        post.posting.retry(&post, Patreon).unwrap();
        post.posting.check(&post);
        assert_eq!(requests(&cc), ["POST x"], "it isn't tried again");
    }

    // What was posted before stays so, and what is unknown is called that.
    let (_setup, cc, post) = ready("posted-lapsed-later");
    post.posting.confirm(&post, X).unwrap();
    cc.trouble("POST", "posted", Trouble::LoseAnswer);
    cc.trouble("GET", "posted", Trouble::Refuse(401, "confirmation_token_expired"));
    let view = post.posting.confirm(&post, Patreon).unwrap();
    assert_eq!((status(&view, X), status(&view, Patreon)), (Status::Posted, Status::Unavailable));
    let text = message(&view, Patreon);
    assert!(text.starts_with("Companion couldn’t find out") && text.ends_with(expired), "{text}");
}

#[test]
fn refusals_for_one_platform_leave_the_other_alone() {
    let (setup, cc, post) = ready("posted-refused");
    let again = "This post was prepared again since. Use the newer window or link.";
    for (code, text) in [
        ("confirmation_target_not_owned", again),
        ("confirmation_conflict", REFUSED),
        ("platform_not_ready", REFUSED),
    ] {
        let posting = Posting::new([X, Patreon].into_iter());
        cc.trouble("POST", "posted", Trouble::Refuse(409, code));
        let before = requests(&cc).len();
        let view = posting.confirm(&post, X).unwrap();
        assert_eq!((status(&view, X), message(&view, X)), (Status::Unavailable, text));
        assert_eq!(status(&view, Patreon), Status::Ready);
        assert_eq!(requests(&cc).len(), before + 1);
    }
    // Asking in the background never shows an error for something the user hasn't done.
    let posting = Posting::new([X, Patreon].into_iter());
    cc.trouble("GET", "posted", Trouble::LoseAnswer);
    let view = posting.check(&post);
    assert_eq!((status(&view, X), counts(&view)), (Status::Ready, None));
    assert_eq!(counts(&posting.check(&post)), Some((0, 3, false)));

    setup.trust.remove_server(&cc.server.origin().to_string()).unwrap();
    let before = cc.log().len();
    let view = posting.confirm(&post, X).unwrap();
    assert_eq!(status(&view, X), Status::Failed);
    assert!(message(&view, X).contains("nothing was sent"));
    assert_eq!(cc.log().len(), before);
}

#[test]
fn totals_that_contradict_themselves_are_not_believed() {
    let answer = |posted: u32, total: u32, complete: bool, status: &str, at: Value| {
        let body = json!({
            "ok": true, "sessionId": SESSION, "platform": "x", "status": status, "postedAt": at,
            "completion": { "postedCount": posted, "totalCount": total, "isComplete": complete },
        });
        body.to_string()
    };
    let at = || json!("2026-12-24 12:10:00");
    let (_setup, cc, post) = ready("posted-contract");
    let bodies = [
        answer(4, 3, false, "posted", at()),
        answer(1, 3, true, "posted", at()),
        answer(0, 0, true, "ready", Value::Null),
        answer(1, 3, false, "posted", Value::Null),
        answer(1, 3, false, "ready", at()),
        answer(1, 3, false, "posted", json!("yesterday")),
        answer(1, 3, false, "staging", Value::Null),
        answer(1, 3, false, "posted", at()).replace(SESSION, "another"),
        answer(1, 3, false, "posted", at()).replace("\"x\"", "\"patreon\""),
        answer(1, 3, false, "posted", at()).replace(",\"postedAt\":\"2026-12-24 12:10:00\"", ""),
        answer(1, 3, false, "posted", at()).replace("\"ok\":true", "\"ok\":false"),
        "{}".into(),
    ];
    for body in bodies {
        cc.state.lock().unwrap().says.push(body.clone());
        let read = read(&post, X);
        assert!(matches!(read, Err(NoResult::Unsupported)), "{body}");
    }
    assert!(read(&post, X).is_ok());
}

#[test]
fn closing_the_window_or_a_reset_ends_a_confirmation_and_never_sends_one() {
    for reset in [false, true] {
        let (setup, cc, post) = ready(if reset { "posted-reset" } else { "posted-close" });
        cc.trouble("POST", "posted", Trouble::Stall);
        let session = post.id.clone();
        let other = post.clone();
        let running = std::thread::spawn(move || post.posting.confirm(&post, X).map(drop));
        wait_for(&cc, "POST x");
        // This one waits for its turn, and must not get it any more.
        let waiting = std::thread::spawn(move || other.posting.confirm(&other, Patreon).map(drop));
        std::thread::sleep(Duration::from_millis(50));
        let begun = Instant::now();
        if reset {
            assert!(setup.poster.stop_all(REQUEST_TIMEOUT), "a reset waits until it has ended");
        } else {
            setup.close(&session);
        }
        running.join().unwrap().unwrap();
        waiting.join().unwrap().unwrap();
        let elapsed = begun.elapsed();
        assert!(elapsed < Duration::from_secs(5), "{reset} {elapsed:?}");
        assert!(!setup.poster.is_active());
        assert_eq!(requests(&cc), ["POST x"]);
        assert_eq!(cc.statuses(), ["ready", "ready"]);
    }

    let (setup, cc, post) = ready("posted-just-closed");
    let session = post.id.clone();
    drop(post);
    setup.close(&session);
    assert!(requests(&cc).is_empty(), "closing isn't a confirmation");
    assert!(!setup.poster.is_active());
}

#[test]
fn a_window_only_reaches_its_own_post_and_gets_no_secret() {
    let (setup, first_cc, first) = ready("posted-isolation");
    let second_cc = CreatorCrate::new(&[("bluesky", vec![])], &[]);
    let id = setup.publish(&second_cc);
    let second = setup.views.ready_post(&id).unwrap();
    first.release_link.load(&first, None);
    assert_eq!(second.posting.confirm(&second, X).err(), Some(Unknown));
    let view = second.posting.confirm(&second, Bluesky).unwrap();
    let link = second.release_link.load(&second, None);
    second.release_link.save(&second, "https://cc.example/second");
    assert_eq!(first_cc.statuses(), ["ready", "ready"]);
    assert_eq!(first_cc.state.lock().unwrap().release_link, None);
    assert_eq!(second_cc.statuses(), ["posted"]);

    second_cc.trouble("POST", "posted", Trouble::LoseAnswer);
    let texts = [
        serde_json::to_string(&view).unwrap(),
        serde_json::to_string(&link).unwrap(),
        serde_json::to_string(&second.release_link.save(&second, "nonsense")).unwrap(),
        json_of(&setup.views, &id).to_string(),
    ];
    let port = second_cc.server.address().port().to_string();
    for secret in [TOKEN, INTENT, SESSION, id.as_str()] {
        assert!(texts.iter().all(|text| !text.contains(secret)));
        assert!(crate::diagnostics::logged().iter().all(|line| !line.contains(secret)));
    }
    assert!(texts[..3].iter().all(|text| !text.contains(&port)));

    // Without a window, or before the post is ready, there is nothing to ask for.
    setup.close(&id);
    assert_eq!(setup.views.ready_post(&id).err(), Some(Unknown));
    assert_eq!(setup.views.ready_post(&SessionId::random()).err(), Some(Unknown));
}
