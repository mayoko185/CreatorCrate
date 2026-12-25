use serde_json::{Value, json};

use super::*;
use crate::social::mock_server::{CreatorCrate, INTENT, MockServer, SESSION, TOKEN, Trouble, asset, response};
use crate::social::transport::system_lookup;
use crate::social::trust::tests::store;
use crate::test_dir::TempDir;

const LIMIT: Duration = Duration::from_secs(10);

/// A client for a server that the user trusts.
fn client(dir: &TempDir, origin: &InstallOrigin) -> Client {
    let trust = Arc::new(store(dir));
    trust.trust_server(origin).unwrap();
    Client::new(Server::look_up(origin, &system_lookup).unwrap(), trust)
}

fn redeem(client: &Client) -> Result<Redeemed, Failure> {
    client.redeem(&Secret::parse(INTENT).unwrap(), &Cancellation::default())
}

fn valid() -> Value {
    json!({
        "ok": true,
        "sessionId": SESSION,
        "releaseId": 12,
        "attemptDeadlineAt": "2026-12-24 12:30:00",
        "platforms": [
            { "platform": "patreon", "title": "T", "body": "", "assets": [asset(1, "a.png", 5, Some(r"D:\P\final\a.png".into()))] },
            { "platform": "x", "title": "T", "body": "B", "assets": [] },
        ],
        "mediaToken": TOKEN,
    })
}

/// Reads an answer as if both clocks showed noon.
fn check(answer: &Value) -> Option<Redeemed> {
    let now = server_date("2026-12-24 12:00:00").unwrap();
    parse::<ContentAnswer>(answer.to_string().as_bytes()).ok()?.check(now, now)
}

#[test]
fn an_intent_is_exchanged_for_content_and_two_separate_rights() {
    let dir = TempDir::new("api-redeem");
    let cc = CreatorCrate::new(&[("bluesky", vec![asset(7, "ä.png", 5, None)]), ("x", vec![])], &[]);
    let client = client(&dir, &cc.server.origin());
    let before = SystemTime::now();
    let redeemed = redeem(&client).unwrap();
    assert_eq!(redeemed.release, 12);
    let platforms: Vec<_> = redeemed.contents.iter().map(|it| it.platform).collect();
    assert_eq!(platforms, [Platform::Bluesky, Platform::X]);
    assert_eq!(redeemed.contents[0].body, "Line 1\r\nLine 2 🎨");
    assert_eq!(redeemed.contents[0].assets[0].extension, ".png");

    // The server's clock counts, which is at noon there. Until the deadline it is half an hour.
    let minutes = |minutes: u64| before + Duration::from_secs(minutes * 60);
    let expired = |lifetime| Err(Failure::Capability(lifetime, Lapse::Expired));
    let token = Secret::parse(TOKEN).unwrap();
    assert_eq!(redeemed.preparation.token(minutes(29)), Ok(&token));
    assert_eq!(redeemed.preparation.token(minutes(31)), expired(Lifetime::Preparation));
    assert_eq!(redeemed.publishing.token(minutes(31)), Ok(&token));
    assert_eq!(redeemed.publishing.token(minutes(24 * 60 - 1)), Ok(&token));
    assert_eq!(redeemed.publishing.token(minutes(24 * 60 + 1)), expired(Lifetime::Publishing));
    assert!(redeemed.publishing.ends() >= minutes(24 * 60));
    assert_eq!(redeemed.publishing.path(), format!("/social-prep/{SESSION}"));

    let received = &cc.server.received()[0];
    assert_eq!(received.body, format!(r#"{{"intent":"{INTENT}"}}"#));
    assert_eq!(received.field("authorization"), None);
    assert_eq!(redeem(&client).unwrap_err(), Failure::InvalidIntent);
    for text in [format!("{redeemed:?}"), format!("{:#?}", redeemed.publishing)] {
        assert!(!text.contains(&TOKEN[..8]), "{text}");
    }
}

#[test]
fn content_that_breaks_the_contract_is_refused() {
    assert!(check(&valid()).is_some());
    let first_asset = "/platforms/0/assets/0";
    for (place, value) in [
        ("/ok", json!(false)),
        ("/sessionId", json!("../../admin")),
        ("/sessionId", json!(SESSION.replace('-', "/"))),
        ("/releaseId", json!(0)),
        ("/releaseId", json!(-1)),
        ("/releaseId", json!("12")),
        ("/releaseId", json!(3_000_000_000_u32)),
        ("/attemptDeadlineAt", json!("2026-12-24T12:30:00Z")),
        ("/attemptDeadlineAt", json!("2026-13-24 12:30:00")),
        ("/platforms", json!([])),
        ("/platforms", json!({})),
        ("/platforms/1/platform", json!("patreon")),
        ("/platforms/1/platform", json!("mastodon")),
        ("/platforms/0/title", json!("")),
        ("/platforms/0/body", json!(null)),
        ("/mediaToken", json!("short")),
        ("/mediaToken", json!(format!("{}\r\nX: y", &TOKEN[..37]))),
        ("/platforms/0/assets/0/assetId", json!(0)),
        ("/platforms/0/assets/0/assetId", json!(1.5)),
        ("/platforms/0/assets/0/role", json!("other")),
        ("/platforms/0/assets/0/sortOrder", json!(-1)),
        ("/platforms/0/assets/0/filename", json!("a.jpg")),
        ("/platforms/0/assets/0/extension", json!("p/ng")),
        ("/platforms/0/assets/0/extension", json!("")),
        ("/platforms/0/assets/0/mimeType", json!("image")),
        ("/platforms/0/assets/0/sizeBytes", json!(-1)),
        ("/platforms/0/assets/0/sizeBytes", json!(u64::MAX)),
        ("/platforms/0/assets/0/relativePath", json!("")),
        ("/platforms/0/assets/0/isPresent", json!(true)),
        ("/platforms/0/assets/0/isPresent", json!(2)),
        ("/platforms/0/assets/0/windowsPath", json!(5)),
    ] {
        let mut answer = valid();
        *answer.pointer_mut(place).unwrap() = value.clone();
        assert!(check(&answer).is_none(), "{place}: {value}");
    }
    for place in ["", "/platforms/0", first_asset] {
        let mut answer = valid();
        answer.pointer_mut(place).unwrap()["surprise"] = json!(1);
        assert!(check(&answer).is_none(), "unknown field in {place:?}");
        let fields = valid().pointer(place).unwrap().as_object().unwrap().clone();
        for field in fields.keys().filter(|field| *field != "windowsPath") {
            let mut answer = valid();
            answer.pointer_mut(place).unwrap().as_object_mut().unwrap().remove(field);
            assert!(check(&answer).is_none(), "{field} missing in {place:?}");
        }
    }
    let twice = json!([asset(1, "a.png", 5, None), asset(1, "a.png", 5, None)]);
    let mut answer = valid();
    answer["platforms"][0]["assets"] = twice;
    assert!(check(&answer).is_none());
    let mut answer = valid();
    answer["platforms"][0]["assets"][0]["windowsPath"] = json!(null);
    assert_eq!(check(&answer).unwrap().contents[0].assets[0].windows_path, None);
}

#[test]
fn a_deadline_that_has_passed_leaves_no_time() {
    let mut answer = valid();
    answer["attemptDeadlineAt"] = json!("2026-12-24 11:59:59");
    let redeemed = check(&answer).unwrap();
    let now = server_date("2026-12-24 12:00:00").unwrap();
    assert!(redeemed.preparation.token(now).is_err());
    assert!(redeemed.publishing.token(now).is_ok());
}

#[test]
fn an_answer_that_is_too_large_is_refused_before_it_is_read() {
    let dir = TempDir::new("api-large");
    let mock = MockServer::new(|_, connection| {
        use std::io::Write;
        let _ = write!(connection, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", MAX_CONTENT + 1);
    });
    let client = client(&dir, &mock.origin());
    assert_eq!(redeem(&client).unwrap_err(), Failure::AnswerTooLarge);
}

#[test]
fn a_failed_exchange_is_classified() {
    let dir = TempDir::new("api-refused");
    for (status, body, expected) in [
        (401, "", Failure::InvalidIntent),
        (500, r#"{"ok":false,"error":{"code":"x","message":"y"}}"#, Failure::Unreachable),
        (502, "<html>", Failure::Unreachable),
        (200, "<html>", Failure::InvalidAnswer),
        (200, "{}", Failure::InvalidAnswer),
        (302, "", Failure::RedirectRefused),
    ] {
        let mock = MockServer::new(move |_, connection| {
            use std::io::Write;
            let _ = connection.write_all(&response(status, "", body.as_bytes()));
        });
        let client = client(&dir, &mock.origin());
        assert_eq!(redeem(&client).unwrap_err(), expected, "{status} {body}");
    }
}

#[test]
fn the_server_refuses_ready_without_staging_and_companion_says_so() {
    let dir = TempDir::new("api-transition");
    let cc = CreatorCrate::new(&[("x", vec![]), ("patreon", vec![])], &[]);
    let client = client(&dir, &cc.server.origin());
    let preparation = redeem(&client).unwrap().preparation;
    let set = |platform, status| {
        client.set_status(&preparation, platform, status, None, LIMIT, &Cancellation::default())
    };
    assert_eq!(set(Platform::X, Status::Ready), Err(Failure::InvalidTransition));
    set(Platform::X, Status::Staging).unwrap();
    set(Platform::X, Status::Ready).unwrap();
    assert_eq!(set(Platform::X, Status::Failed), Err(Failure::InvalidTransition));
    assert_eq!(set(Platform::Bluesky, Status::Staging), Err(Failure::RefusedByServer));
    let statuses = client.statuses(&preparation, LIMIT, &Cancellation::default()).unwrap();
    assert_eq!(statuses, [(Platform::X, Status::Ready), (Platform::Patreon, Status::Pending)]);
    let patch = &cc.server.received()[1];
    assert_eq!((&*patch.method, &*patch.path), ("PATCH", &*format!("/social-prep/{SESSION}/platforms/x")));
    let body: Value = serde_json::from_str(&patch.body).unwrap();
    assert_eq!(body, json!({ "status": "ready", "detailCode": null, "message": null }));
}

#[test]
fn a_lost_answer_is_looked_up() {
    let dir = TempDir::new("api-lost");
    let cc = CreatorCrate::new(&[("x", vec![])], &[]);
    let client = client(&dir, &cc.server.origin());
    let preparation = redeem(&client).unwrap().preparation;
    let set = |status| {
        client.set_status(&preparation, Platform::X, status, None, LIMIT, &Cancellation::default())
    };
    cc.trouble("PATCH", "x", Trouble::LoseAnswer);
    set(Status::Staging).unwrap();
    // The request itself may have been lost too.
    cc.trouble("PATCH", "x", Trouble::Refuse(503, ""));
    assert_ne!(set(Status::Ready), Ok(()));
    cc.trouble("PATCH", "x", Trouble::LoseAnswer);
    set(Status::Ready).unwrap();
    assert_eq!(cc.statuses(), ["ready"]);
}

#[test]
fn lapsed_rights_are_told_apart_and_expired_ones_are_not_even_sent() {
    let dir = TempDir::new("api-lapsed");
    let cc = CreatorCrate::new(&[("x", vec![])], &[]);
    let client = client(&dir, &cc.server.origin());
    let mut preparation = redeem(&client).unwrap().preparation;
    for (status, code, lapse) in [
        (401, "media_token_expired", Lapse::Expired),
        (403, "media_token_invalid", Lapse::Unauthorized),
        (409, "attempt_superseded", Lapse::Superseded),
        (409, "attempt_not_active", Lapse::NotActive),
        (409, "attempt_finished", Lapse::Finished),
    ] {
        cc.trouble("GET", "status", Trouble::Refuse(status, code));
        let result = client.statuses(&preparation, LIMIT, &Cancellation::default());
        assert_eq!(result, Err(Failure::Capability(Lifetime::Preparation, lapse)));
    }
    let requests = cc.log().len();
    preparation.0.ends = SystemTime::now() - Duration::from_secs(1);
    let expired = Failure::Capability(Lifetime::Preparation, Lapse::Expired);
    let nothing = Cancellation::default();
    let file = &check(&valid()).unwrap().contents[0].assets[0];
    assert_eq!(client.statuses(&preparation, LIMIT, &nothing), Err(expired));
    assert_eq!(client.download(&preparation, file, |_| Ok(()), &nothing), Err(expired));
    assert_eq!(cc.log().len(), requests);
}

#[test]
fn a_download_has_exactly_the_announced_size() {
    let dir = TempDir::new("api-download");
    let files: [(u64, &[u8]); 3] = [(1, b"12345"), (2, b"1234"), (3, b"123456")];
    let cc = CreatorCrate::new(&[("x", vec![])], &files);
    let client = client(&dir, &cc.server.origin());
    let preparation = redeem(&client).unwrap().preparation;
    let download = |id, size| {
        let mut file = check(&valid()).unwrap().contents[0].assets[0].clone();
        (file.id, file.size) = (id, size);
        let mut data = Vec::new();
        let write = |piece: &[u8]| {
            data.extend_from_slice(piece);
            Ok(())
        };
        client.download(&preparation, &file, write, &Cancellation::default()).map(|()| data)
    };
    assert_eq!(download(1, 5).unwrap(), b"12345");
    let failed = |failure| Err(Failure::Media(failure));
    assert_eq!(download(2, 5), failed(MediaFailure::SizeMismatch));
    assert_eq!(download(3, 5), failed(MediaFailure::SizeMismatch));
    assert_eq!(download(4, 5), failed(MediaFailure::Unavailable));
    cc.trouble("GET", "1", Trouble::LoseAnswer);
    assert_eq!(download(1, 5), failed(MediaFailure::DownloadFailed));
    let requests = cc.log().len();
    assert_eq!(download(1, MAX_FILE + 1), failed(MediaFailure::FileTooLarge));
    assert_eq!(cc.log().len(), requests);

    // Without a length, the size is only known at the end.
    for (sent, size) in [("12345", 5), ("1234", 5), ("123456", 5)] {
        let mock = MockServer::new(move |_, connection| {
            use std::io::Write;
            let _ = write!(connection, "HTTP/1.1 200 OK\r\n\r\n{sent}");
        });
        let client = self::client(&dir, &mock.origin());
        let file = check(&valid()).unwrap().contents[0].assets[0].clone();
        let result = client.download(&preparation, &file, |_| Ok(()), &Cancellation::default());
        assert_eq!(result.is_ok(), sent.len() == size, "{sent}");
    }
}

#[test]
fn a_server_that_is_no_longer_trusted_gets_nothing() {
    let dir = TempDir::new("api-untrusted");
    let cc = CreatorCrate::new(&[("x", vec![])], &[]);
    let client = client(&dir, &cc.server.origin());
    let preparation = redeem(&client).unwrap().preparation;
    client.trust().remove_server(&cc.server.origin().to_string()).unwrap();
    let requests = cc.log().len();
    let result = client.statuses(&preparation, LIMIT, &Cancellation::default());
    assert_eq!(result, Err(Failure::ServerNotTrusted));
    assert_eq!(redeem(&client).unwrap_err(), Failure::ServerNotTrusted);
    assert_eq!(cc.log().len(), requests);
}

#[test]
fn both_date_formats_are_read() {
    let at = |seconds| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    assert_eq!(server_date("1970-01-01 00:00:00"), at(0));
    assert_eq!(server_date("2000-02-29 12:00:00"), at(951_825_600));
    assert_eq!(server_date("2026-12-24 15:24:53"), at(1_798_125_893));
    assert_eq!(http_date("Thu, 24 Dec 2026 15:24:53 GMT"), at(1_798_125_893));
    assert_eq!(http_date("Tue, 29 Feb 2000 12:00:00 GMT"), at(951_825_600));
    for bad in [
        "", "2026-12-24", "2026-12-24 15:24", "2026-12-24 24:00:00", "26-12-24 15:24:53",
        "2026-1-24 15:24:53", "2026-00-24 15:24:53", "+026-12-24 15:24:53", "2026-12-24 15:24:53 x",
    ] {
        assert_eq!(server_date(bad), None, "{bad}");
    }
    for bad in ["", "Thu, 24 Dec 2026 15:24:53", "Thu, 24 dec 2026 15:24:53 GMT", "Thu, x Dec 2026 15:24:53 GMT"] {
        assert_eq!(http_date(bad), None, "{bad}");
    }
}

#[test]
fn publishing_requests_tell_what_is_certain() {
    let dir = TempDir::new("api-publish");
    let cc = CreatorCrate::new(&[("x", vec![])], &[]);
    let client = client(&dir, &cc.server.origin());
    let mut publishing = redeem(&client).unwrap().publishing;
    let ask = |publishing: &Publishing, cancellation: &Cancellation| {
        let accept = |answer: Value| answer["ok"].as_bool().filter(|ok| *ok);
        client.publish(publishing, Method::Get, "release-link", None, accept, cancellation)
    };
    let never = Cancellation::default();
    let say = |body: String| cc.state.lock().unwrap().says.push(body);

    say(r#"{"ok":true}"#.into());
    assert_eq!(ask(&publishing, &never), Ok(true));
    let long = |size: usize| r#"{"ok":true}"#.to_owned() + &" ".repeat(size - 11);
    say(long(64 * 1024));
    assert_eq!(ask(&publishing, &never), Ok(true));
    say(long(64 * 1024 + 1));
    assert_eq!(ask(&publishing, &never), Err(NoResult::Unsupported));
    say(r#"{"ok":false}"#.into());
    assert_eq!(ask(&publishing, &never), Err(NoResult::Unsupported));

    // No platform is ready yet.
    let Err(NoResult::Refused(refusal)) = ask(&publishing, &never) else {
        panic!("it isn't refused");
    };
    assert!(refusal.is(409, "release_link_not_eligible"));
    assert!(!refusal.is(404, "release_link_not_eligible") && !refusal.is(409, "release_not_found"));
    for (trouble, expected) in [
        (Trouble::Refuse(500, "attempt_superseded"), NoResult::NoAnswer),
        (Trouble::Refuse(302, "attempt_superseded"), NoResult::Unsupported),
        (Trouble::Refuse(409, "attempt_superseded"), NoResult::Lapsed(Lapse::Superseded)),
        (Trouble::LoseAnswer, NoResult::NoAnswer),
    ] {
        cc.trouble("GET", "release-link", trouble);
        assert_eq!(ask(&publishing, &never), Err(expected), "{trouble:?}");
    }

    let before = cc.log().len();
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert_eq!(ask(&publishing, &cancelled), Err(NoResult::NoAnswer));
    publishing.expire();
    assert_eq!(ask(&publishing, &never), Err(NoResult::Lapsed(Lapse::Expired)));
    assert_eq!(cc.log().len(), before, "neither of them was sent");
}
