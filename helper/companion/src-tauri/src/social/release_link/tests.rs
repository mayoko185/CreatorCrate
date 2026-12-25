use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::social::mock_server::{CreatorCrate, SESSION, TOKEN, Trouble};
use crate::social::transport::REQUEST_TIMEOUT;
use crate::social::views::tests::{Setup, setup};

const OLD: &str = "https://cc.example/old";
const NEW: &str = "https://cc.example/new?a=1&b=ä";
const OTHER: &str = "https://cc.example/other";

/// A ready post whose release has the link [`OLD`], as loaded by its page.
fn ready(name: &str) -> (Setup, CreatorCrate, Arc<Prepared>) {
    let setup = setup(name);
    let cc = CreatorCrate::new(&[("x", vec![]), ("patreon", vec![])], &[]);
    set(&cc, Some(OLD));
    let session = setup.publish(&cc);
    let post = setup.views.ready_post(&session).unwrap();
    assert!(requests(&cc).is_empty(), "preparing doesn't wait for the link");
    let view = post.release_link.load(&post, None);
    assert_eq!(state(&view), (Status::Idle, Some(OLD)));
    (setup, cc, post)
}

fn set(cc: &CreatorCrate, link: Option<&str>) {
    cc.state.lock().unwrap().release_link = link.map(str::to_owned);
}

fn stored_link(cc: &CreatorCrate) -> Option<String> {
    cc.state.lock().unwrap().release_link.clone()
}

fn state(view: &LinkView) -> (Status, Option<&str>) {
    (view.status, view.link.as_deref())
}

/// The methods of all requests about the link.
fn requests(cc: &CreatorCrate) -> Vec<String> {
    let log = cc.log().into_iter();
    log.filter_map(|it| Some(it.strip_suffix(" /release-link")?.to_owned())).collect()
}

#[test]
fn a_change_names_exactly_the_new_link_and_the_one_it_replaces() {
    let (_setup, cc, post) = ready("link-save");
    let view = post.release_link.save(&post, &format!("  {NEW}\u{feff}\n"));
    assert_eq!((state(&view), &*view.message), ((Status::Saved, Some(NEW)), "Saved."));
    let cleared = post.release_link.save(&post, " \u{a0} ");
    assert_eq!(state(&cleared), (Status::Saved, None));
    assert!(cleared.message.starts_with("Cleared."));
    assert!(cleared.revision > view.revision);
    assert_eq!(stored_link(&cc), None);

    let received = cc.server.received();
    let sent: Vec<_> = received.iter().filter(|it| it.path.ends_with("/release-link")).collect();
    let bodies = sent.iter().map(|it| serde_json::from_str(&it.body).unwrap_or_default());
    assert_eq!(
        bodies.collect::<Vec<Value>>(),
        [
            Value::Null,
            json!({ "releaseLink": NEW, "expectedReleaseLink": OLD }),
            json!({ "releaseLink": null, "expectedReleaseLink": NEW }),
        ]
    );
    for request in sent {
        assert_eq!(request.path, format!("/social-prep/{SESSION}/release-link"));
        assert_eq!(request.field("authorization"), Some(&*format!("Bearer {TOKEN}")));
        assert_eq!(request.field("cookie"), None);
    }

    // An expected link has to be the stored one, even if nobody would write it like that.
    set(&cc, Some(" https://cc.example/ "));
    post.release_link.load(&post, None);
    assert_eq!(state(&post.release_link.save(&post, NEW)), (Status::Saved, Some(NEW)));
    assert_eq!(post.release_link.save(&post, NEW).message, "CreatorCrate had this link already.");
}

#[test]
fn an_invalid_link_changes_nothing() {
    let (_setup, cc, post) = ready("link-invalid");
    let view = post.release_link.save(&post, "cc.example/new");
    assert_eq!((state(&view), &*view.message), ((Status::Invalid, Some(OLD)), INVALID));
    assert_eq!(stored_link(&cc).as_deref(), Some(OLD));
    assert_eq!(requests(&cc), ["GET", "PATCH"], "a refusal is no reason to ask again");
    assert_eq!(state(&post.release_link.save(&post, NEW)), (Status::Saved, Some(NEW)));
}

#[test]
fn a_conflict_waits_for_the_user() {
    let (_setup, cc, post) = ready("link-conflict");
    let link = &post.release_link;
    let conflict = || {
        set(&cc, Some(OTHER));
        let view = link.save(&post, NEW);
        assert_eq!((state(&view), &*view.message), ((Status::Conflict, Some(OTHER)), CONFLICT));
        assert_eq!(stored_link(&cc).as_deref(), Some(OTHER));
    };
    conflict();
    let before = requests(&cc).len();
    assert_eq!(link.save(&post, NEW).status, Status::Conflict, "saving again isn't a decision");
    let view = link.resolve(&post, Choice::Server, NEW);
    assert_eq!(state(&view), (Status::Idle, Some(OTHER)));
    assert_eq!(requests(&cc).len(), before, "both are known already");
    // Without a conflict there is nothing to decide.
    assert_eq!(link.resolve(&post, Choice::Mine, NEW).status, Status::Idle);
    assert_eq!(requests(&cc).len(), before);

    set(&cc, Some(OLD));
    link.load(&post, None);
    conflict();
    assert_eq!(state(&link.resolve(&post, Choice::Mine, NEW)), (Status::Saved, Some(NEW)));
    let last = cc.server.received().last().unwrap().body.clone();
    let last: Value = serde_json::from_str(&last).unwrap();
    assert_eq!(last["expectedReleaseLink"], OTHER, "it replaces what the user has seen");

    // Somebody was faster again, and has cleared it.
    conflict();
    set(&cc, None);
    assert_eq!(state(&link.resolve(&post, Choice::Mine, NEW)), (Status::Conflict, None));
    assert_eq!(state(&link.resolve(&post, Choice::Mine, NEW)), (Status::Saved, Some(NEW)));
}

#[test]
fn reloading_never_hides_that_the_link_changed_below_a_draft() {
    let (_setup, cc, post) = ready("link-reload");
    let link = &post.release_link;
    assert_eq!(state(&link.load(&post, Some(NEW))), (Status::Idle, Some(OLD)));
    set(&cc, Some(OTHER));
    assert_eq!(state(&link.load(&post, Some(NEW))), (Status::Conflict, Some(OTHER)));
    // It stays one until it is resolved, even if the server can't be asked for a moment.
    assert_eq!(link.load(&post, Some(NEW)).status, Status::Conflict);
    cc.trouble("GET", "release-link", Trouble::LoseAnswer);
    let view = link.load(&post, Some(NEW));
    assert_eq!((state(&view), &*view.message), ((Status::Conflict, Some(OTHER)), NOT_LOADED));
    // The user has given up their draft, or entered the same.
    assert_eq!(state(&link.load(&post, None)), (Status::Idle, Some(OTHER)));
    set(&cc, Some(NEW));
    assert_eq!(state(&link.load(&post, Some(&format!("{NEW} ")))), (Status::Idle, Some(NEW)));
}

#[test]
fn a_lost_answer_is_looked_up_once_and_nothing_is_sent_twice() {
    let (_setup, cc, post) = ready("link-lost");
    let link = &post.release_link;
    for (trouble, status, stored) in [
        (Trouble::LoseAnswer, Status::Saved, NEW),
        (Trouble::Damage, Status::Saved, NEW),
        (Trouble::Refuse(503, "busy"), Status::Failed, OLD),
        (Trouble::Refuse(404, "not_found"), Status::Failed, OLD),
        (Trouble::LoseRequest, Status::Failed, OLD),
    ] {
        set(&cc, Some(OLD));
        link.load(&post, None);
        let before = requests(&cc).len();
        cc.trouble("PATCH", "release-link", trouble);
        let view = link.save(&post, NEW);
        assert_eq!(state(&view), (status, Some(stored)), "{trouble:?}");
        assert_eq!(requests(&cc)[before..], ["PATCH", "GET"], "{trouble:?}");
        let message = if status == Status::Saved { "Saved." } else { NOT_SAVED };
        assert_eq!(view.message, message);
    }
    assert_eq!(state(&link.save(&post, NEW)), (Status::Saved, Some(NEW)));
}

#[test]
fn an_unknown_result_is_settled_before_the_next_change() {
    let (_setup, cc, post) = ready("link-uncertain");
    let link = &post.release_link;
    let lose_both = |change| {
        cc.trouble("PATCH", "release-link", change);
        cc.trouble("GET", "release-link", Trouble::LoseAnswer);
        let view = link.save(&post, NEW);
        assert_eq!((state(&view), &*view.message), ((Status::Uncertain, Some(OLD)), UNCERTAIN));
        assert!(view.can_reload);
    };
    // It had worked, which another save notices without repeating it.
    lose_both(Trouble::LoseAnswer);
    let before = requests(&cc).len();
    assert_eq!(state(&link.save(&post, NEW)), (Status::Saved, Some(NEW)));
    assert_eq!(requests(&cc)[before..], ["GET"]);

    // It had worked, but now the user wants another one.
    set(&cc, Some(OLD));
    link.load(&post, None);
    lose_both(Trouble::LoseAnswer);
    assert_eq!(state(&link.save(&post, "")), (Status::Saved, None));
    assert_eq!(stored_link(&cc), None);

    // It hadn't.
    set(&cc, Some(OLD));
    link.load(&post, None);
    lose_both(Trouble::LoseRequest);
    assert_eq!(state(&link.load(&post, Some(NEW))), (Status::Failed, Some(OLD)));
    // Meanwhile somebody else has changed it.
    lose_both(Trouble::LoseRequest);
    set(&cc, Some(OTHER));
    let before = requests(&cc).len();
    assert_eq!(state(&link.save(&post, NEW)), (Status::Conflict, Some(OTHER)));
    assert_eq!(requests(&cc)[before..], ["GET"]);
}

#[test]
fn a_token_that_no_longer_works_leads_back_to_creatorcrate() {
    let (_setup, cc, post) = ready("link-lapsed");
    let expired = "The time for this post has run out. Prepare it again in CreatorCrate.";
    for (status, code, message) in [
        (401, "release_link_token_expired", expired),
        (409, "attempt_superseded", "This post was prepared again since. Use the newer window or link."),
        (403, "release_link_token_invalid", "CreatorCrate has ended this preparation. Prepare the post again there."),
        (409, "attempt_not_link_editable", "CreatorCrate has ended this preparation. Prepare the post again there."),
    ] {
        let link = ReleaseLink::default();
        link.load(&post, None);
        cc.trouble("PATCH", "release-link", Trouble::Refuse(status, code));
        let view = link.save(&post, NEW);
        assert_eq!(state(&view), (Status::Unavailable, Some(OLD)), "{code}");
        assert_eq!((&*view.message, view.can_reload), (message, false));
        let before = requests(&cc).len();
        link.save(&post, NEW);
        link.load(&post, Some(NEW));
        assert_eq!(requests(&cc).len(), before, "it isn't tried again");
    }

    // The user has to know about the change, too.
    let link = ReleaseLink::default();
    link.load(&post, None);
    cc.trouble("PATCH", "release-link", Trouble::LoseAnswer);
    cc.trouble("GET", "release-link", Trouble::Refuse(401, "release_link_token_expired"));
    let view = link.save(&post, NEW);
    assert_eq!(view.status, Status::Unavailable);
    assert_eq!(view.message, format!("Companion couldn’t find out whether your last change was saved. {expired}"));

    for (status, code, message) in [
        (409, "release_link_not_eligible", "Use the newer window"),
        (409, "release_not_editable", "archived"),
        (404, "release_not_found", "no longer has this release"),
    ] {
        let link = ReleaseLink::default();
        cc.trouble("GET", "release-link", Trouble::Refuse(status, code));
        let view = link.load(&post, None);
        assert_eq!((state(&view), view.loaded), ((Status::Unavailable, None), false));
        assert!(view.message.contains(message) && view.can_reload, "{view:?}");
        assert!(link.load(&post, None).loaded, "this may change");
    }
}

#[test]
fn answers_that_break_the_contract_are_not_believed() {
    let (setup, cc, post) = ready("link-contract");
    // An older server, or a proxy that wants a password.
    for trouble in [Trouble::Damage, Trouble::Refuse(401, "unauthorized"), Trouble::Refuse(302, "login")] {
        let link = ReleaseLink::default();
        cc.trouble("GET", "release-link", trouble);
        let view = link.load(&post, None);
        assert_eq!((view.status, view.loaded, &*view.message), (Status::Failed, false, UNSUPPORTED));
        // Nothing can be compared with a link that was never loaded.
        let before = requests(&cc).len();
        link.save(&post, NEW);
        assert_eq!(requests(&cc).len(), before);
    }
    setup.trust.remove_server(&cc.server.origin().to_string()).unwrap();
    let before = cc.log().len();
    let view = post.release_link.save(&post, NEW);
    assert_eq!(state(&view), (Status::Failed, Some(OLD)));
    assert!(view.message.contains("nothing was sent"));
    assert_eq!(cc.log().len(), before);
}

#[test]
fn a_second_request_joins_the_first() {
    let (_setup, cc, post) = ready("link-join");
    cc.trouble("PATCH", "release-link", Trouble::Delay);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| post.release_link.save(&post, NEW));
        while requests(&cc).last().unwrap() != "PATCH" {
            std::thread::sleep(Duration::from_millis(2));
        }
        let second = post.release_link.save(&post, NEW);
        let first = first.join().unwrap();
        assert_eq!((state(&first), state(&second)), ((Status::Saved, Some(NEW)), (Status::Saved, Some(NEW))));
        assert_eq!(first.revision, second.revision);
    });
    assert_eq!(requests(&cc), ["GET", "PATCH"]);
}

#[test]
fn closing_the_window_or_a_reset_ends_a_change_at_once() {
    for reset in [false, true] {
        let (setup, cc, post) = ready(if reset { "link-reset" } else { "link-close" });
        cc.trouble("PATCH", "release-link", Trouble::Stall);
        let session = post.id.clone();
        let running = std::thread::spawn(move || post.release_link.save(&post, NEW).status);
        while requests(&cc).last().unwrap() != "PATCH" {
            std::thread::sleep(Duration::from_millis(2));
        }
        let begun = Instant::now();
        if reset {
            assert!(setup.poster.stop_all(REQUEST_TIMEOUT), "a reset waits until it has ended");
        } else {
            setup.close(&session);
        }
        running.join().unwrap();
        let elapsed = begun.elapsed();
        assert!(elapsed < Duration::from_secs(5), "{reset} {elapsed:?}");
        assert!(!setup.poster.is_active() && setup.views.ready_post(&session).is_err());
        assert_eq!(requests(&cc), ["GET", "PATCH"], "nothing is sent for a window that is gone");
    }
}

#[test]
fn a_link_is_trimmed_like_the_server_does_it() {
    for (link, expected) in [
        ("", None),
        ("\t\u{b}\u{c} \u{a0}\u{feff}\r\n\u{2028}\u{2029}\u{3000}\u{1680}", None),
        (" a b ", Some("a b")),
        // JavaScript doesn't call this a space.
        ("\u{85}", Some("\u{85}")),
        ("\u{200b}", Some("\u{200b}")),
    ] {
        assert_eq!(stored(link).as_deref(), expected, "{link:?}");
    }
}
