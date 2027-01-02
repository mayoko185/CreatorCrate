//! The index of generated images end to end on the engine and the session's
//! write owner.

use super::*;
use crate::archive::tests::gated_engine;
use crate::category::tests::terminal;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{AdmissionError, Engine, JobState, Work};
use crate::persistence::creation::tests::Db;
use crate::persistence::publications::tests::{candidate, directory, protect, publication};
use crate::persistence::tests::GENERATION;

struct Fixture {
    db: Db,
    _roots: Scratch,
    composition: Arc<Composition>,
    engine: Arc<Engine>,
    submissions: std::cell::Cell<u64>,
}

impl Fixture {
    fn new(lost: &[bool]) -> Fixture {
        let (db, roots, engine) = (Db::new(), Scratch::new(), gated_engine());
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects").unwrap();
        let mut store = Store::open_expecting(&db.path, GENERATION).unwrap();
        store.lose_confirmations(lost);
        engine.start_writer_with(store).unwrap();
        Fixture { db, _roots: roots, composition: Arc::new(composition), engine, submissions: Default::default() }
    }

    fn accept(&self, request: &Value) -> Result<Publishing, Refused> {
        Publishing::accept(request.to_string().as_bytes(), &self.composition, self.engine.resources())
    }

    /// The outcome of one change that is accepted.
    fn run(&self, request: &Value) -> Value {
        self.settle(self.accept(request).unwrap())
    }

    fn settle(&self, publishing: Publishing) -> Value {
        self.submissions.set(self.submissions.get() + 1);
        let id = self.engine.submit_issuance(self.submissions.get(), GRANT, Work::Continuation(Box::new(publishing))).unwrap().id;
        let settled = terminal(&self.engine, id);
        let outcome = summary(settled.result.as_ref().unwrap()).unwrap()[KIND].clone();
        assert_eq!(settled.state == JobState::Succeeded, matches!(outcome["outcome"].as_str(), Some("committed" | "refused")), "{outcome}");
        self.engine.release(id).unwrap();
        outcome
    }

    fn read(&self, more: Value) -> Answer {
        read(request(READ, more).to_string().as_bytes(), &self.composition)?(&self.db.store)
    }

    fn held(&self) -> (Need, Need) {
        let ledger = self.engine.resources();
        (ledger.in_use(Resource::DatabaseRequests), ledger.in_use(Resource::Structures))
    }

    fn rows(&self) -> i64 {
        self.db.number("SELECT (SELECT COUNT(*) FROM generated_image_publications) + (SELECT COUNT(*) FROM generated_image_publication_intents)")
    }

    /// The two records of the work on the index, as they are stored.
    fn records(&self) -> (Option<String>, Option<String>) {
        let of = |key: &str| self.db.text(&format!("SELECT value FROM app_meta WHERE key = '{key}'"));
        (of("images.publication_lifecycle.v1"), of("images.project_rebuild.v1"))
    }

    fn change(&self, operation: &str, more: Value) -> Value {
        let told = self.run(&change(operation, more));
        assert_eq!(told["outcome"], "committed", "{told}");
        told["applied"].clone()
    }

    /// The image 90 is one a rebuild visits.
    fn with_an_image(lost: &[bool]) -> Fixture {
        let fx = Fixture::new(lost);
        fx.db.conn().execute_batch("UPDATE projects SET project_dir = 'q' WHERE id = 9; UPDATE assets SET mime_type = 'image/png' WHERE id = 90").unwrap();
        fx
    }
}

fn request(kind: &str, more: Value) -> Value {
    let mut request = json!({ "type": kind, "id": 1, "generation": GENERATION });
    if kind == CHANGE {
        request["submission"] = json!(1);
    }
    for (name, value) in more.as_object().unwrap() {
        request[name] = value.clone();
    }
    request
}

fn acquire(directory: &str) -> Value {
    request(CHANGE, json!({ "operation": "acquire_intent", "intent": candidate(90, directory) }))
}

fn change(operation: &str, mut more: Value) -> Value {
    more["operation"] = json!(operation);
    request(CHANGE, more)
}

/// One of every operation of a change.
fn changes() -> [Value; 14] {
    let standing = json!({ "run_id": "r", "cursor": 1, "attempted": 1, "succeeded": 0, "failed": 1, "skipped": 0, "failures": [{ "asset_id": 1, "message": "no" }] });
    [
        acquire(&directory("aaaaaaaa")),
        request(CHANGE, json!({ "operation": "clear_intent", "project_id": 9, "asset_id": 90, "intent_id": "x" })),
        request(CHANGE, json!({ "operation": "finalize", "intent_id": "x", "publication": publication(90, &directory("aaaaaaaa")) })),
        change("import", json!({ "asset_id": 90, "outcome": "imported", "publication": publication(90, &directory("aaaaaaaa")) })),
        change("abandon_intent", json!({ "project_id": 9, "asset_id": 90, "intent_id": "x", "unless_protected": "a.png" })),
        change("initialize_lifecycle", json!({})),
        change("complete_import", json!({})),
        change("require_repair", json!({})),
        change("admit_repair", json!({})),
        change("recover_rebuild", json!({ "restart_automatic": true })),
        change("claim_rebuild", json!({ "run_id": "r" })),
        change("checkpoint_rebuild", standing),
        change("end_rebuild", json!({ "run_id": "r" })),
        change("end_rebuild", json!({ "run_id": "r", "error": "why" })),
    ]
}

/// One of every operation of a read.
fn reads() -> [Value; 8] {
    ["publication", "intent", "protected", "intents", "lifecycle", "import_page", "rebuild", "rebuild_page"].map(|operation| match operation {
        "publication" | "intent" | "protected" => json!({ "operation": operation, "project_id": 9, "asset_id": 90 }),
        "import_page" | "rebuild_page" => json!({ "operation": operation, "cursor": 0, "upper_bound": 100 }),
        _ => json!({ "operation": operation }),
    })
}

#[test]
fn there_are_two_requests_and_neither_is_an_action_nor_anyone_elses() {
    assert_eq!(REQUESTS, [READ, CHANGE]);
    for kind in REQUESTS.into_iter().chain([KIND]) {
        assert_eq!(crate::authentication::admission::Action::parse(kind), None);
        assert!(!crate::catalogue::REQUESTS.contains(&kind) && !crate::issuance::REQUESTS.contains(&kind) && !crate::observations::REQUESTS.contains(&kind));
        assert!(!crate::scan::scheduled::REQUESTS.contains(&kind));
    }
}

#[test]
fn a_request_takes_only_what_its_operation_is_about() {
    let fx = Fixture::new(&[]);
    let before = fx.held();
    for change in changes() {
        assert!(fx.accept(&change).is_ok(), "{change}");
        for more in ["authority", "authority_owner", "sql", "table", "key", "value", "action", "principal", "path", "root_label", "owner"] {
            let mut asked = change.clone();
            asked[more] = json!("1");
            let refused = fx.accept(&asked).unwrap_err();
            assert!(refused.0 == "malformed_message" && refused.1.contains("takes no"), "{change} {more}: {refused:?}");
        }
    }
    for asked in reads() {
        assert!(fx.read(asked.clone()).is_ok(), "{asked}");
        for more in ["authority", "authority_owner", "sql", "table", "submission", "key"] {
            let mut asked = asked.clone();
            asked[more] = json!("1");
            assert_eq!(fx.read(asked).unwrap_err().0, "malformed_message", "{more}");
        }
    }
    for (operation, kind) in [
        ("delete", CHANGE), ("publication", CHANGE), ("install", CHANGE), ("queue_rebuild", CHANGE), ("queue_image_rebuild", CHANGE), ("reset", CHANGE),
        ("app_meta", READ), ("finalize", READ), ("admit_repair", READ),
    ] {
        let asked = request(kind, json!({ "operation": operation }));
        let code = if kind == CHANGE { fx.accept(&asked).unwrap_err().0 } else { fx.read(json!({ "operation": operation })).unwrap_err().0 };
        assert_eq!(code, "malformed_message", "{kind} {operation}");
    }
    let import = |more: Value| fx.accept(&change("import", more)).unwrap_err().0;
    assert_eq!(import(json!({ "asset_id": 90, "outcome": "imported", "publication": { "project_id": 9 } })), INVALID);
    let whole = publication(90, &directory("aaaaaaaa"));
    for more in [
        json!({ "asset_id": 91, "outcome": "imported", "publication": whole }),
        json!({ "asset_id": 90, "outcome": "missing", "publication": whole }),
        json!({ "asset_id": 90, "outcome": "imported" }),
        json!({ "asset_id": 90, "outcome": "fine" }),
        json!({ "asset_id": 90 }),
        json!({ "asset_id": 0, "outcome": "missing" }),
    ] {
        assert_eq!(import(more.clone()), "malformed_message", "{more}");
    }
    let failure = json!({ "asset_id": 1, "message": "x".repeat(180) });
    for (member, value, accepted) in [
        ("failures", json!(vec![failure.clone(); 8]), true),
        ("failures", json!(vec![failure.clone(); 9]), false),
        ("failures", json!([{ "asset_id": 1, "message": "x".repeat(181) }]), false),
        ("failures", json!([{ "asset_id": 1 }]), false),
        ("failures", json!({}), false),
        ("cursor", json!(-1), false),
        ("failed", json!(1.5), false),
        ("skipped", json!(1_i64 << 53), false),
        ("run_id", json!(""), false),
    ] {
        let mut asked = changes()[11].clone();
        assert_eq!(asked["operation"], "checkpoint_rebuild");
        asked[member] = value;
        assert_eq!(fx.accept(&asked).is_ok(), accepted, "{member}: {}", asked[member]);
    }
    assert!(fx.accept(&change("end_rebuild", json!({ "run_id": "r", "error": "x".repeat(181) }))).is_err());
    assert!(fx.accept(&change("recover_rebuild", json!({}))).is_err());
    assert!(fx.read(json!({ "operation": "rebuild_page", "cursor": -1, "upper_bound": 1 })).is_err());
    assert_eq!(fx.held(), before, "nothing is held for what was refused or dropped");
}

#[test]
fn a_request_is_bounded() {
    let fx = Fixture::new(&[]);
    let mut longest = changes()[3].clone();
    longest["publication"]["source_relative_path"] = json!("\u{1}".repeat(4096));
    assert!(fx.accept(&longest).is_ok(), "the longest path, every byte of it escaped");
    longest["publication"]["source_relative_path"] = json!("x".repeat(REQUEST_BYTES));
    assert!(fx.accept(&longest).unwrap_err().1.contains("at most"));
    longest["publication"]["source_relative_path"] = json!("\u{1}".repeat(4096));
    fx.db.conn().execute("UPDATE assets SET mime_type = 'image/png' WHERE id = 90", []).unwrap();
    fx.change("initialize_lifecycle", json!({}));
    assert_eq!(fx.run(&longest)["applied"]["decided"], "imported");
    let told = fx.read(json!({ "operation": "publication", "project_id": 9, "asset_id": 90 })).unwrap();
    assert!(told.to_string().len() as u64 <= crate::jobs::resources::READ_RESULT_BYTES);
}

#[test]
fn another_generation_is_refused_everywhere() {
    let fx = Fixture::new(&[]);
    let other = "0".repeat(32);
    for generation in [json!("1"), json!(null), json!(GENERATION.to_uppercase())] {
        for mut change in changes() {
            change["generation"] = generation.clone();
            assert_eq!(fx.accept(&change).unwrap_err().0, "malformed_message");
        }
    }
    for mut change in changes() {
        // Where it arrives.
        let accepted = fx.accept(&change).unwrap();
        change["generation"] = json!(other);
        assert_eq!(fx.accept(&change).unwrap_err().0, GENERATION_CHANGED);
        // In the transaction that would write, the database replaced since.
        let told = fx.settle(Publishing { generation: other.clone(), ..accepted });
        assert_eq!((&told["outcome"], &told["refusal"], &told["applied"]), (&json!("refused"), &json!(GENERATION_CHANGED), &json!(null)), "{told}");
    }
    for asked in reads() {
        let payload = request(READ, asked.clone()).to_string();
        let accepted = read(payload.as_bytes(), &fx.composition).unwrap();
        fx.composition.set_generation(&other);
        assert_eq!(fx.read(asked).unwrap_err().0, GENERATION_CHANGED, "where it arrives");
        fx.composition.set_generation(GENERATION);
        // In the snapshot that is read.
        let replaced = Db::new();
        replaced.conn().execute("UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'", [&other]).unwrap();
        assert_eq!(accepted(&Store::open(&replaced.path).unwrap()).unwrap_err().0, GENERATION_CHANGED);
    }
    assert_eq!((fx.rows(), fx.records()), (0, (None, None)));
}

#[test]
fn a_publication_goes_from_its_intent_to_its_finalization() {
    let fx = Fixture::new(&[]);
    let before = fx.held();
    let acquired = fx.run(&acquire(&directory("aaaaaaaa")));
    let intent = acquired["applied"]["intent"].clone();
    let id = intent["intent_id"].as_str().unwrap_or_else(|| panic!("{acquired}")).to_owned();
    assert!(id.len() == 36 && acquired["outcome"] == "committed");
    assert_eq!(fx.run(&acquire(&directory("bbbbbbbb")))["applied"], json!({ "intent": null }), "a competing one");
    assert_eq!(fx.read(reads()[1].clone()).unwrap(), json!({ "type": READ, "intent": intent }));
    assert_eq!(fx.read(reads()[3].clone()).unwrap(), json!({ "type": READ, "intents": [intent], "more": false }));
    assert_eq!(fx.read(json!({ "operation": "intents", "after_created_at": intent["created_at"], "after_asset_id": 90 })).unwrap()["intents"], json!([]));
    assert_eq!(fx.read(reads()[0].clone()).unwrap(), json!({ "type": READ, "publication": null }));

    let mut finalize = changes()[2].clone();
    assert_eq!(fx.run(&finalize)["applied"], json!({ "finalized": false }), "a stale owner's");
    finalize["intent_id"] = json!(id);
    finalize["publication"]["directory_name"] = json!(directory("bbbbbbbb"));
    let told = fx.run(&finalize);
    assert_eq!((&told["refusal"], told["message"].is_string()), (&json!(INVALID), true));
    finalize["publication"]["directory_name"] = json!(directory("aaaaaaaa"));
    protect(&fx.db.conn(), 9, "projects", "A.png", None);
    assert_eq!(fx.read(reads()[2].clone()).unwrap(), json!({ "type": READ, "protected": true }));
    assert_eq!(fx.run(&finalize)["refusal"], "NATIVE_PATH_PENDING");
    let abandon = change("abandon_intent", json!({ "project_id": 9, "asset_id": 90, "intent_id": id, "unless_protected": "a.png" }));
    assert_eq!(fx.run(&abandon)["refusal"], "NATIVE_PATH_PENDING");
    fx.db.conn().execute("UPDATE native_operation_items SET pending = 0", []).unwrap();
    assert_eq!(fx.run(&finalize)["applied"], json!({ "finalized": true }));
    assert_eq!(fx.read(reads()[0].clone()).unwrap()["publication"], publication(90, &directory("aaaaaaaa")));
    assert_eq!(fx.run(&changes()[1])["applied"], json!({ "cleared": false }));
    assert_eq!(fx.run(&abandon)["applied"], json!({ "abandoned": false }));
    assert_eq!(fx.held(), before);
}

/// From the first start of an installation to the end of its first repair,
/// with nothing but what the application asks for.
#[test]
fn the_work_on_the_index_goes_from_its_import_to_its_repair() {
    let fx = Fixture::with_an_image(&[]);
    let before = fx.held();
    let parsed = |text: &Value| serde_json::from_str::<Value>(text.as_str().unwrap_or_else(|| panic!("{text}"))).unwrap();
    let read = |operation: &str| fx.read(json!({ "operation": operation })).unwrap();
    assert_eq!(read("lifecycle"), json!({ "type": READ, "lifecycle": null }));
    assert_eq!(read("rebuild"), json!({ "type": READ, "rebuild": null, "policy_current": false }));
    assert_eq!(fx.change("require_repair", json!({})), json!({ "recorded": false }));
    assert_eq!(fx.change("admit_repair", json!({})), json!({ "admission": null }));

    let started = fx.change("initialize_lifecycle", json!({}))["lifecycle"].clone();
    assert_eq!(read("lifecycle")["lifecycle"], started);
    let begun = parsed(&started);
    assert_eq!((&begun["mode"], &begun["phase"], &begun["cursor"], &begun["upperBound"]), (&json!("upgrade"), &json!("running"), &json!(0), &json!(90)));
    let page = fx.read(json!({ "operation": "import_page", "cursor": 0, "upper_bound": 90 })).unwrap();
    assert_eq!(page["images"], json!([{ "id": 90, "project_id": 9 }]));
    let step = fx.change("import", json!({ "asset_id": 90, "outcome": "malformed" }));
    assert_eq!(step["decided"], "malformed");
    let ended = parsed(&step["lifecycle"]);
    assert_eq!((&ended["phase"], &ended["repairRequired"], &ended["counts"]["malformed"]), (&json!("completed"), &json!(true), &json!(1)));
    assert_eq!(fx.change("import", json!({ "asset_id": 90, "outcome": "malformed" })), json!({ "lifecycle": null, "decided": null }), "once");
    assert_eq!(fx.change("complete_import", json!({}))["lifecycle"], step["lifecycle"]);

    assert_eq!(fx.change("admit_repair", json!({})), json!({ "admission": "queued" }));
    assert_eq!(fx.change("admit_repair", json!({})), json!({ "admission": null }), "the need is answered");
    let told = read("rebuild");
    let queued = parsed(&told["rebuild"]);
    assert_eq!((&told["policy_current"], &queued["reason"], &queued["reconcileAll"]), (&json!(true), &json!("publication-repair"), &json!(true)));
    let run = queued["runId"].clone();
    assert_eq!(fx.change("recover_rebuild", json!({ "restart_automatic": true })), json!({ "written": true }));
    assert_eq!(fx.change("claim_rebuild", json!({ "run_id": "another" })), json!({ "written": false }));
    assert_eq!(fx.change("claim_rebuild", json!({ "run_id": run })), json!({ "written": true }));
    let images = fx.read(json!({ "operation": "rebuild_page", "cursor": 0, "upper_bound": 90 })).unwrap();
    assert_eq!((images["images"][0]["id"].as_i64(), images["images"][0]["relative_path"].as_str()), (Some(90), Some("a.png")));
    let standing = json!({ "run_id": run, "cursor": 90, "attempted": 1, "succeeded": 0, "failed": 1, "skipped": 0, "failures": [{ "asset_id": 90, "message": "no" }] });
    assert_eq!(fx.change("checkpoint_rebuild", standing.clone()), json!({ "written": true }));
    assert_eq!(fx.change("checkpoint_rebuild", standing), json!({ "written": true }), "it says where the run stands, so twice is once");
    assert_eq!(fx.change("end_rebuild", json!({ "run_id": run })), json!({ "written": true }));
    let done = parsed(&read("rebuild")["rebuild"]);
    assert_eq!((&done["phase"], &done["failures"]), (&json!("completed_with_failures"), &json!([{ "assetId": 90, "message": "no" }])));
    assert_eq!(fx.change("end_rebuild", json!({ "run_id": run, "error": "late" })), json!({ "written": false }), "it is over");
    assert_eq!(fx.held(), before);
}

#[test]
fn a_record_that_is_none_is_told_and_fails_every_step_until_the_next_start() {
    let fx = Fixture::with_an_image(&[]);
    for (key, operation, steps) in [
        ("images.publication_lifecycle.v1", "lifecycle", vec![changes()[7].clone(), changes()[8].clone(), changes()[3].clone()]),
        ("images.project_rebuild.v1", "rebuild", vec![changes()[10].clone(), changes()[11].clone(), changes()[12].clone(), changes()[13].clone()]),
    ] {
        fx.db.conn().execute("INSERT INTO app_meta (key, value) VALUES (?1, '{\"version\":1}')", [key]).unwrap();
        assert_eq!(fx.read(json!({ "operation": operation })).unwrap_err().0, RECORD_INVALID);
        for step in steps {
            let told = fx.run(&step);
            assert_eq!(told["outcome"], "failed", "{told}");
        }
    }
    assert!(fx.change("initialize_lifecycle", json!({}))["lifecycle"].as_str().unwrap().contains(r#""mode":"reset""#));
    assert_eq!(fx.change("recover_rebuild", json!({ "restart_automatic": false })), json!({ "written": true }));
    for operation in ["lifecycle", "rebuild"] {
        assert!(fx.read(json!({ "operation": operation })).unwrap()[operation].is_string(), "{operation}");
    }
}

/// The longest record the application can write is read and told whole.
#[test]
fn the_longest_record_is_told() {
    let fx = Fixture::with_an_image(&[]);
    fx.change("recover_rebuild", json!({ "restart_automatic": true }));
    fx.db.conn().execute("INSERT INTO app_meta (key, value) VALUES ('images.project_rebuild.v1', '')", []).unwrap();
    fx.change("recover_rebuild", json!({ "restart_automatic": true }));
    let run = serde_json::from_str::<Value>(fx.records().1.as_deref().unwrap()).unwrap()["runId"].clone();
    fx.change("claim_rebuild", json!({ "run_id": run }));
    let failures = vec![json!({ "asset_id": (1_i64 << 53) - 1, "message": "\u{1}".repeat(180) }); 8];
    fx.change("checkpoint_rebuild", json!({ "run_id": run, "cursor": 90, "attempted": 8, "succeeded": 0, "failed": 8, "skipped": 0, "failures": failures }));
    fx.change("end_rebuild", json!({ "run_id": run, "error": "\u{1}".repeat(180) }));
    let told = fx.read(json!({ "operation": "rebuild" })).unwrap();
    let stored = fx.records().1.unwrap();
    assert!(stored.len() < RECORD_BYTES as usize, "{}", stored.len());
    assert_eq!(told["rebuild"], json!(stored));
    assert!(told.to_string().len() as u64 <= crate::jobs::resources::READ_RESULT_BYTES);
}

/// A change whose commit is not known is told so and never made again.
#[test]
fn an_uncertain_change_is_not_repeated() {
    let fx = Fixture::new(&[true]);
    let told = fx.run(&acquire(&directory("aaaaaaaa")));
    assert_eq!((&told["outcome"], &told["applied"]), (&json!("uncertain"), &json!(null)));
    assert_eq!(fx.rows(), 1, "what it did is read from the index");
    assert_eq!(fx.run(&acquire(&directory("bbbbbbbb")))["applied"], json!({ "intent": null }));
}

#[test]
fn a_change_never_waits_for_what_it_would_hold() {
    let fx = Fixture::new(&[]);
    let ledger = fx.engine.resources();
    let capacity = ledger.capacities().get(Resource::DatabaseRequests);
    let ordinary = capacity.total.count - capacity.protected.count;
    let everything = ledger.reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(ordinary))]).unwrap();
    for change in changes() {
        assert_eq!(fx.accept(&change).unwrap_err().0, "capacity_reached");
    }
    drop(everything);
    assert!(fx.accept(&changes()[0]).is_ok());
}

/// Nothing is accepted once the session retires, and what was ends first.
#[test]
fn a_retiring_session_ends_what_it_accepted_and_takes_no_more() {
    let fx = Fixture::new(&[]);
    let (first, second) = (fx.accept(&changes()[0]).unwrap(), fx.accept(&changes()[5]).unwrap());
    let id = fx.engine.submit_issuance(1, GRANT, Work::Continuation(Box::new(first))).unwrap().id;
    fx.engine.drain();
    assert!(matches!(fx.engine.submit_issuance(2, GRANT, Work::Continuation(Box::new(second))), Err(AdmissionError::Closed)));
    assert_eq!(terminal(&fx.engine, id).state, JobState::Succeeded);
    assert_eq!((fx.rows(), fx.records()), (1, (None, None)));
}
