use super::*;

fn parsed(request: Value) -> Result<Change, Refused> {
    Change::parse(request.as_object().unwrap())
}

#[test]
fn a_change_names_exactly_what_it_needs() {
    let digest = "a".repeat(64);
    assert_eq!(parsed(json!({ "change": "redeem", "token_digest": digest })).unwrap(), Change::Redeem { token_digest: digest.clone() });
    let told = parsed(json!({ "change": "report", "session": "s", "platform": "x", "status": "failed", "detail_code": null, "message": "m" })).unwrap();
    assert_eq!(
        told,
        Change::Report { session: "s".to_owned(), platform: "x".to_owned(), status: "failed".to_owned(), detail: None, message: Some("m".to_owned()) }
    );
    assert!(parsed(json!({ "change": "link", "session": "s", "link": null, "expected_link": "https://a" })).is_ok());
    for wrong in [
        json!({ "change": "redeem", "token_digest": "A".repeat(64) }),
        // An intent names no session, so none can be named beside it.
        json!({ "change": "redeem", "token_digest": digest, "session": "s" }),
        json!({ "change": "report", "session": "s", "platform": "x", "status": "posted" }),
        json!({ "change": "report", "session": "", "platform": "x", "status": "failed" }),
        json!({ "change": "report", "session": "s".repeat(129), "platform": "x", "status": "failed" }),
        json!({ "change": "posted", "session": "s" }),
        json!({ "change": "link", "session": "s", "link": 1 }),
        json!({ "change": "publish_release", "release": 1 }),
        json!({}),
    ] {
        assert_eq!(parsed(wrong.clone()).unwrap_err().0, "malformed_message", "{wrong}");
    }
}

#[test]
fn a_read_is_about_one_session_and_nothing_else() {
    let token = CapabilityDigest::of(&"a".repeat(43)).unwrap();
    let asked = |request: Value| read(request.as_object().unwrap(), token);
    for (name, query) in [("status", json!({})), ("prepared", json!({})), ("link", json!({})), ("posted", json!({ "platform": "x" })), ("asset", json!({ "asset": 3 }))] {
        assert!(asked(json!({ "read": name, "subject": "session:s", "query": query })).is_ok(), "{name}");
        for subject in [json!("release:3"), json!("session:"), json!(null)] {
            assert!(asked(json!({ "read": name, "subject": subject, "query": query })).is_err());
        }
        let mut more = query.clone();
        more["release"] = json!(3);
        assert!(asked(json!({ "read": name, "subject": "session:s", "query": more })).is_err());
    }
    assert!(asked(json!({ "read": "list", "subject": "session:s" })).is_err());
}
