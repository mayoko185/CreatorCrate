use super::*;

const GENERATION: &str = "0123456789abcdef0123456789abcdef";

fn parsed(more: Value) -> Result<Request, String> {
    let mut specification = json!({ "generation": GENERATION });
    for (name, value) in more.as_object().unwrap() {
        specification[name] = value.clone();
    }
    Request::parse(specification.to_string().as_bytes())
}

fn sound() -> [Value; 8] {
    let destination = "a".repeat(64);
    let making = json!({ "time_zone": "UTC", "destinations": { "ntfy": destination }, "base_url": "https://a.example/b" });
    let with = |operation: &str, more: Value| {
        let mut specification = json!({ "operation": operation });
        for (name, value) in more.as_object().unwrap() {
            specification[name] = value.clone();
        }
        specification
    };
    let mut page = making.clone();
    page["after"] = 0.into();
    [
        with("reconcile", json!({ "destinations": {} })),
        with("materialize_urgent", making),
        with("materialize_page", page),
        with("claim", json!({ "time_zone": "UTC", "channel": "ntfy", "destinations": { "ntfy": destination } })),
        with("check", json!({ "time_zone": "UTC", "destinations": {}, "delivery": "d", "claim": "c" })),
        with("relinquish", json!({ "delivery": "d", "claim": "c" })),
        with("complete", json!({ "delivery": "d", "claim": "c", "outcome": "transient_failure", "failure_code": "timeout", "retry_after_ms": 5 })),
        with("record_result", json!({ "channel": "email", "outcome": "accepted", "failure_code": null, "next_attempt_at": null })),
    ]
}

#[test]
fn an_operation_is_one_of_the_nine_and_takes_nothing_else() {
    let sound = sound();
    for specification in &sound {
        let name = specification["operation"].as_str().unwrap();
        let request = parsed(specification.clone()).unwrap();
        assert_eq!((request.name(), request.generation.as_str()), (name, GENERATION));
        // Nothing beside what it is about: no statement, setting, release or
        // text, whatever it is called.
        for more in ["sql", "key", "release", "release_id", "payload", "title", "authority", "limit", "kind"] {
            let mut wrong = specification.clone();
            wrong[more] = json!("x");
            assert!(parsed(wrong).unwrap_err().contains("takes no"), "{name} {more}");
        }
        // And for one database generation.
        let mut wrong = specification.clone();
        wrong["generation"] = json!("1");
        assert!(parsed(wrong).is_err());
        for member in specification.as_object().unwrap().keys().filter(|member| !["base_url", "failure_code", "retry_after_ms", "next_attempt_at"].contains(&member.as_str())) {
            let mut less = specification.clone();
            less.as_object_mut().unwrap().remove(member);
            assert!(parsed(less).is_err(), "{name} without {member}");
        }
    }
    let mut unknown = sound[0].clone();
    for name in ["configuration", "query", "save_settings", "send_test", ""] {
        unknown["operation"] = name.into();
        assert!(parsed(unknown.clone()).is_err(), "{name}");
    }
}

#[test]
fn what_an_operation_is_told_has_its_form() {
    let destination = "a".repeat(64);
    let [_, urgent, page, claim, check, _, complete, _] = sound();
    let refused = |specification: &Value, member: &str, value: Value| {
        let mut wrong = specification.clone();
        wrong[member] = value.clone();
        assert!(parsed(wrong).is_err(), "{member}: {value}");
    };
    for base in ["ftp://a", "https://a?b", "https://a#b", "https://a b", "https://a\"", "javascript:x"] {
        refused(&urgent, "base_url", base.into());
    }
    for zone in [json!(""), json!("z".repeat(129)), json!(1)] {
        refused(&urgent, "time_zone", zone.clone());
        refused(&check, "time_zone", zone);
    }
    // An address or a token is no identity of a destination.
    for wrong in [json!({ "ntfy": "https://ntfy.example/topic" }), json!({ "ntfy": "A".repeat(64) }), json!({ "pager": destination }), json!([])] {
        refused(&urgent, "destinations", wrong);
    }
    refused(&page, "after", json!(-1));
    refused(&page, "after", json!("1"));
    refused(&claim, "channel", json!("webhook"));
    refused(&claim, "destinations", json!({}));
    refused(&claim, "destinations", json!({ "ntfy": destination, "webhook": destination }));
    refused(&check, "claim", json!("c".repeat(65)));
    refused(&complete, "outcome", json!("sent"));
}

#[test]
fn a_read_is_the_configuration_or_a_claims_payload() {
    let asked = |request: Value| read(request.as_object().unwrap());
    assert!(asked(json!({ "read": "configuration", "query": { "time_zone": "Europe/London" } })).is_ok());
    assert!(asked(json!({ "read": "payload", "query": { "generation": "g", "delivery": "d", "claim": "c" } })).is_ok());
    for wrong in [
        json!({ "read": "configuration" }),
        json!({ "read": "configuration", "query": {} }),
        json!({ "read": "configuration", "query": { "time_zone": "" } }),
        json!({ "read": "configuration", "query": { "time_zone": "UTC", "key": "auth" } }),
        json!({ "read": "configuration", "subject": "release:1", "query": { "time_zone": "UTC" } }),
        json!({ "read": "payload", "query": { "delivery": "d" } }),
        json!({ "read": "releases", "query": {} }),
        json!({ "read": "application", "query": { "time_zone": "UTC" } }),
    ] {
        assert_eq!(asked(wrong.clone()).err().map(|(code, _)| code), Some("malformed_message"), "{wrong}");
    }
}

/// Its nine operations are no action a request can be authorized for.
#[test]
fn none_of_its_request_types_is_an_action() {
    use crate::authentication::admission::Action;
    for kind in [READ, SUBMIT, PROCEED, KIND] {
        assert_eq!(Action::parse(kind), None, "{kind}");
    }
}
