//! Appending and pruning end to end on the engine and the session's write
//! owner.

use super::*;
use crate::archive::tests::gated_engine;
use crate::category::tests::terminal;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Work};
use crate::persistence::Store;
use crate::persistence::creation::tests::Db;
use crate::persistence::tests::GENERATION;

struct Fixture {
    db: Db,
    _roots: Scratch,
    composition: Arc<Composition>,
    engine: Arc<Engine>,
    submissions: std::cell::Cell<u64>,
}

impl Fixture {
    fn new(debug: bool, lost: &[bool]) -> Fixture {
        let (db, roots, engine) = (Db::new(), Scratch::new(), gated_engine());
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects").unwrap();
        let mut store = Store::open_expecting(&db.path, GENERATION).unwrap();
        store.lose_confirmations(lost);
        engine.start_writer_with(store).unwrap();
        Fixture { db, _roots: roots, composition: Arc::new(composition.with_debug_logs(debug)), engine, submissions: Default::default() }
    }

    fn accept(&self, kind: &str, more: &Value) -> Result<Observing, Refused> {
        Observing::accept(kind, request(kind, more).to_string().as_bytes(), &self.composition, self.engine.resources())
    }

    /// The outcome of one request that is accepted.
    fn run(&self, kind: &str, more: &Value) -> Value {
        let observing = self.accept(kind, more).unwrap();
        self.submissions.set(self.submissions.get() + 1);
        let id = self.engine.submit_issuance(self.submissions.get(), GRANT, Work::Continuation(Box::new(observing))).unwrap().id;
        let settled = terminal(&self.engine, id);
        let outcome = summary(settled.result.as_ref().unwrap()).unwrap()[KIND].clone();
        assert_eq!(settled.state == JobState::Succeeded, matches!(outcome["outcome"].as_str(), Some("committed" | "refused")), "{outcome}");
        self.engine.release(id).unwrap();
        outcome
    }

    fn held(&self) -> (Need, Need) {
        let ledger = self.engine.resources();
        (ledger.in_use(Resource::DatabaseRequests), ledger.in_use(Resource::Structures))
    }

    fn events(&self) -> Option<String> {
        let events = self.db.text("SELECT COALESCE(group_concat(event), '') FROM (SELECT event FROM application_logs ORDER BY id)");
        events.filter(|events| !events.is_empty())
    }
}

fn request(kind: &str, more: &Value) -> Value {
    let mut request = json!({ "type": kind, "id": 1, "submission": 1, "generation": GENERATION });
    if kind == APPEND {
        for (name, value) in
            json!({ "occurred_at_ms": now_ms(), "level": "info", "kind": "activity", "subsystem": "s", "event": "e", "message": "m", "context": {} })
                .as_object()
                .unwrap()
        {
            request[name] = value.clone();
        }
    }
    for (name, value) in more.as_object().unwrap() {
        request[name] = value.clone();
    }
    request
}

#[test]
fn there_are_two_operations_and_neither_is_an_action_or_a_notification() {
    assert_eq!(REQUESTS, [APPEND, PRUNE]);
    for kind in REQUESTS.into_iter().chain([KIND]) {
        assert_eq!(crate::authentication::admission::Action::parse(kind), None);
        assert!(!crate::catalogue::REQUESTS.contains(&kind) && !crate::issuance::REQUESTS.contains(&kind));
    }
    use crate::notifications as other;
    for name in [other::READ, other::SUBMIT, other::PROCEED, other::KIND, other::GRANT] {
        assert!(!REQUESTS.contains(&name) && name != KIND && name != GRANT);
    }
}

#[test]
fn a_request_takes_only_what_its_operation_is_about() {
    let fx = Fixture::new(false, &[]);
    let before = fx.held();
    for kind in REQUESTS {
        assert!(fx.accept(kind, &json!({})).is_ok(), "{kind}");
        for more in ["sql", "table", "limit", "retention", "cutoff_ms", "now", "action", "principal", "read", "clear", "persist_debug", "operation"] {
            let refused = fx.accept(kind, &json!({ more: 1 })).unwrap_err();
            assert!(refused.0 == "malformed_message" && refused.1.contains("takes no"), "{kind} {more}: {refused:?}");
        }
        for generation in [json!("1"), json!(null), json!(GENERATION.to_uppercase())] {
            assert_eq!(fx.accept(kind, &json!({ "generation": generation })).unwrap_err().0, "malformed_message");
        }
    }
    // A prune names nothing of a record, an append no unusable record.
    assert!(fx.accept(PRUNE, &json!({ "level": "info" })).is_err());
    assert!(fx.accept(APPEND, &json!({ "level": "loud" })).is_err());
    let long = json!({ "context": { "k": "x".repeat(logs::REQUEST_BYTES) } });
    assert!(fx.accept(APPEND, &long).unwrap_err().1.contains("at most"));
    assert_eq!(fx.held(), before, "nothing is held for what was refused or dropped");
}

#[test]
fn a_record_is_appended_once_in_its_own_generation_alone() {
    let fx = Fixture::new(false, &[]);
    let before = fx.held();
    let committed = json!({ "operation": "append", "outcome": "committed", "refusal": null, "removed": null, "failure": null });
    assert_eq!(fx.run(APPEND, &json!({ "event": "one", "context": { "password": "p" } })), committed);
    assert_eq!(fx.db.text("SELECT context_json FROM application_logs").as_deref(), Some("{\"password\":\"[redacted]\"}"));
    let stale = json!({ "generation": "0".repeat(32), "event": "stale" });
    for kind in REQUESTS {
        let stale = if kind == APPEND { stale.clone() } else { json!({ "generation": "0".repeat(32) }) };
        let told = fx.run(kind, &stale);
        assert_eq!((&told["outcome"], &told["refusal"]), (&json!("refused"), &json!("stale_generation")), "{told}");
    }
    // A record that names a clearing clears nothing.
    fx.run(APPEND, &json!({ "event": "logging.cleared", "subsystem": "settings" }));
    assert_eq!(fx.events().as_deref(), Some("one,logging.cleared"));
    assert_eq!(fx.held(), before);
}

#[test]
fn debug_records_are_the_deployments_choice_alone() {
    for kept in [false, true] {
        let fx = Fixture::new(kept, &[]);
        let debug = json!({ "level": "debug", "event": "debug" });
        match fx.accept(APPEND, &debug) {
            Ok(_) => assert!(kept),
            Err(refused) => assert!(!kept && refused.0 == "debug_disabled", "{refused:?}"),
        }
        if kept {
            assert_eq!(fx.run(APPEND, &debug)["outcome"], "committed");
        }
        assert_eq!(fx.events().as_deref(), kept.then_some("debug"));
    }
}

/// An append whose commit is not known is told so and never made again; the
/// next one is another record.
#[test]
fn an_uncertain_append_is_not_repeated() {
    let fx = Fixture::new(false, &[true]);
    assert_eq!(fx.run(APPEND, &json!({ "event": "once" }))["outcome"], "uncertain");
    assert_eq!(fx.run(APPEND, &json!({ "event": "next" }))["outcome"], "committed");
    assert_eq!(fx.events().as_deref(), Some("once,next"));
}

/// As many transactions as it takes, whatever else is appended between them,
/// and what it removed over all of them.
#[test]
fn a_prune_removes_everything_that_is_too_old() {
    let fx = Fixture::new(false, &[]);
    let before = fx.held();
    let old = now_ms() - logs::RETENTION_MS - 60_000;
    crate::persistence::logs::tests::fill(&fx.db, 2 * logs::PRUNED + 7, old, 1);
    fx.run(APPEND, &json!({ "event": "kept" }));
    let told = fx.run(PRUNE, &json!({}));
    assert_eq!(told, json!({ "operation": "prune", "outcome": "committed", "refusal": null, "removed": 2 * logs::PRUNED + 7, "failure": null }));
    assert_eq!(fx.events().as_deref(), Some("kept"));
    assert_eq!(fx.run(PRUNE, &json!({}))["removed"], 0);
    assert_eq!(fx.held(), before);
}

/// Without room it is refused at once: nothing of it waits.
#[test]
fn an_observation_never_waits_for_what_it_would_hold() {
    let fx = Fixture::new(false, &[]);
    let ledger = fx.engine.resources();
    let capacity = ledger.capacities().get(Resource::DatabaseRequests);
    let ordinary = capacity.total.count - capacity.protected.count;
    let everything = ledger.reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(ordinary))]).unwrap();
    for kind in REQUESTS {
        assert_eq!(fx.accept(kind, &json!({})).unwrap_err().0, "capacity_reached");
    }
    drop(everything);
    let held = fx.accept(APPEND, &json!({})).unwrap();
    assert_eq!(ledger.in_use(Resource::Structures), Need::new(0, JOB_BYTES), "what decoding took is given back");
    drop(held);
    assert_eq!(ledger.in_use(Resource::Structures), Need::default());
}
