//! Catalogue changes end to end on the engine and the session's write owner.
//! The projects of the fixture have no directory: their storage is
//! unavailable throughout.

use super::*;

/// A creation without anything of its delivery.
const ALONE: Within<'static> = Within { delivery: &Delivery::Nothing, signatures: 0, root: "projects" };
use crate::archive::tests::{gated_engine, waiting_token};
use crate::authentication::admission::{CreationBinding, CreationParts};
use crate::category::tests::terminal;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Limits, Work};
use crate::persistence::Store;
use crate::persistence::creation::tests::{Db, OWNER};
use crate::persistence::tests::GENERATION;
use crate::persistence::transfer::tests as transfer;

const FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DAY_MS: i64 = 86_400_000;

struct Fixture {
    db: Db,
    roots: Scratch,
    composition: Arc<Composition>,
    engine: Arc<Engine>,
    submissions: std::cell::Cell<u64>,
}

impl Fixture {
    /// An engine whose write owner loses the confirmation of the attempts
    /// `lost` marks: an actual commit reported as an I/O failure.
    fn new(lost: &[bool]) -> Fixture {
        Fixture::on(gated_engine(), lost)
    }

    fn on(engine: Arc<Engine>, lost: &[bool]) -> Fixture {
        let db = Db::new();
        let roots = Scratch::new();
        let composition =
            Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects").unwrap();
        let mut store = Store::open_expecting(&db.path, GENERATION).unwrap();
        store.lose_confirmations(lost);
        engine.start_writer_with(store).unwrap();
        Fixture { db, roots, composition: Arc::new(composition), engine, submissions: Default::default() }
    }

    /// The outcome of one job with `specification`.
    fn run(&self, specification: &Value) -> Value {
        self.submissions.set(self.submissions.get() + 1);
        let work = Work::Continuation(Box::new(Changing::new(Arc::clone(&self.composition))));
        let id = self.engine.submit_gated(self.submissions.get(), GRANT, work).unwrap().id;
        let token = waiting_token(&self.engine, id);
        assert_eq!(self.engine.authority(id), Some((false, Some(false))), "phased: no grant, no footprint");
        let bytes = specification.to_string().into_bytes();
        self.engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
        let settled = terminal(&self.engine, id);
        let outcome = summary(settled.result.as_ref().expect("a retained outcome")).expect("a change's outcome")[KIND].clone();
        let established = matches!(outcome["outcome"].as_str(), Some("committed" | "refused"));
        assert_eq!(settled.state == JobState::Succeeded, established, "{outcome}");
        self.engine.release(id).unwrap();
        outcome
    }

    /// Everything reserved is returned, and nothing physical was touched.
    fn finish(self) {
        self.finish_telling(0);
    }

    /// Likewise, but for what the records still there tell of imports.
    fn finish_telling(self, told: u64) {
        assert!(self.engine.join().settled());
        for (resource, held) in [(Resource::Structures, told), (Resource::DatabaseRequests, 0), (Resource::Specifications, 0)] {
            assert_eq!(self.engine.resources().in_use(resource), Need::new(0, held), "{resource:?}");
        }
        for root in ["projects", "native"] {
            assert_eq!(std::fs::read_dir(self.roots.path.join(root)).unwrap().count(), 0, "{root}");
        }
    }
}

fn create(operation_id: &str, kind: Kind, scope: &str, intent: Value) -> Value {
    json!({
        "operation": "create",
        "claims": {
            "operation_id": operation_id,
            "generation": GENERATION,
            "owner_key": OWNER,
            "operation_type": kind.operation_type(),
            "target_scope": scope,
            "admission_deadline": crate::persistence::now_ms() + DAY_MS,
            "capability": "deliver",
        },
        "fingerprint": { "version": 1, "digest": FP },
        "intent": intent,
    })
}

/// [`create`] with what one delivery adds.
fn deliver(operation_id: &str, kind: Kind, intent: Value, delivery: Value) -> Value {
    let mut specification = create(operation_id, kind, &kind.scope(), intent);
    specification["delivery"] = delivery;
    specification
}

fn told(outcome: &Value) -> (&str, Option<&str>) {
    (outcome["outcome"].as_str().unwrap(), outcome["refusal"].as_str())
}

#[test]
fn every_change_is_one_decision_told_with_what_it_did() {
    let fx = Fixture::new(&[]);
    let archived = fx.run(&json!({ "operation": "archive_project", "project": 7 }));
    assert_eq!(told(&archived), ("committed", None), "{archived}");
    assert_eq!((&archived["applied"]["project"]["id"], &archived["applied"]["project"]["status"]), (&json!(7), &json!("archived")));
    assert_eq!(told(&fx.run(&json!({ "operation": "archive_project", "project": 7 }))), ("refused", Some("project_archived")));

    let tag = fx.run(&json!({ "operation": "ensure_tag", "name": "NSFW" }));
    assert_eq!((&tag["applied"]["tag"]["display_name"], &tag["applied"]["changed"]), (&json!("NSFW"), &json!(true)));
    let renamed = fx.run(&json!({ "operation": "rename_tag", "tag": 1, "name": " First " }));
    assert_eq!((&renamed["applied"]["tag"]["display_name"], &renamed["applied"]["changed"]), (&json!("First"), &json!(true)));
    let taken = fx.run(&json!({ "operation": "rename_tag", "tag": 1, "name": "BETA" }));
    assert_eq!((told(&taken), &taken["fields"]["name"]), (("refused", Some("TAG_NAME_TAKEN")), &json!("A tag with this name already exists.")));
    assert_eq!(told(&fx.run(&json!({ "operation": "delete_tag", "tag": 3 }))), ("committed", None));
    let tags = fx.run(&json!({ "operation": "replace_project_tags", "project": 9, "tags": [2, 1] }));
    assert_eq!(tags["applied"], json!({ "project_id": 9, "assigned": 2, "removed": 0 }));
    let reviewed = tagging::review(9, 90, &[]);
    let tags = fx.run(&json!({ "operation": "replace_asset_tags", "project": 9, "asset": 90, "tags": [1], "reviewed": reviewed }));
    assert_eq!(tags["applied"], json!({ "project_id": 9, "assigned": 1, "removed": 0 }));
    let stale = fx.run(&json!({ "operation": "replace_asset_tags", "project": 9, "asset": 90, "tags": [2], "reviewed": reviewed }));
    assert_eq!(told(&stale), ("refused", Some("tag_set_stale")));

    fx.db.conn().execute_batch("DELETE FROM app_meta WHERE key LIKE 'page_defaults.%'").unwrap();
    let types = |operation: &str| json!({ "operation": operation, "catalogue": "projectType" });
    let with = |mut change: Value, members: Value| {
        for (name, value) in members.as_object().unwrap() {
            change[name] = value.clone();
        }
        change
    };
    let listed = fx.db.text("SELECT group_concat(json_extract(value, '$.value')) FROM json_each((SELECT value FROM app_meta WHERE key = 'project_options.project_type_catalogue'), '$.entries')").unwrap();
    let mut values: Vec<&str> = listed.split(',').collect();
    values.reverse();
    assert_eq!(fx.run(&with(types("reorder_options"), json!({ "values": values })))["applied"]["count"], json!(values.len()));
    let colored = fx.run(&with(types("recolor_option"), json!({ "value": "images", "color": "#abcdef" })));
    assert_eq!(colored["applied"]["option"]["color"], "#ABCDEF");
    assert_eq!(told(&fx.run(&with(types("delete_option"), json!({ "value": "images" })))), ("refused", Some("OPTION_REPLACEMENT_REQUIRED")));
    let other = values.iter().find(|value| **value != "images").unwrap();
    let moved = fx.run(&with(types("delete_option"), json!({ "value": "images", "replacement": other })));
    assert_eq!((told(&moved), &moved["applied"]["count"]), (("committed", None), &json!(3)), "{moved}");
    fx.finish();
}

/// The page `page` with every option at `value`, or as `members` say.
fn page_values(page: Page, members: Value) -> Value {
    let mut values = json!({});
    for name in page.definitions().iter().map(|definition| definition.name) {
        values[name] = members[name].clone();
    }
    values
}

#[test]
fn every_change_of_saved_defaults_settings_and_default_categories_is_told_with_what_it_did() {
    let fx = Fixture::new(&[]);
    fx.db.conn().execute_batch("DELETE FROM app_meta WHERE key LIKE 'page_defaults%'").unwrap();
    let calendar = page_values(Page::Calendar, json!({ "view": "list", "status": "all", "weekStart": "sunday" }));
    let save = |expected: Value| json!({ "operation": "save_page_defaults", "page": "calendar", "values": calendar, "expected": expected });
    let saved = fx.run(&save(json!(0)));
    assert_eq!((told(&saved), &saved["applied"]), (("committed", None), &json!({ "generation": 1, "changed": 2 })));
    for expected in [json!(0), json!(null), json!("1")] {
        let stale = fx.run(&save(expected));
        assert_eq!((told(&stale), &stale["fields"]["generation"]), (("refused", Some("DEFAULTS_GENERATION_CONFLICT")), &json!("1")));
    }
    let reset = fx.run(&json!({ "operation": "reset_page_defaults", "page": "calendar", "expected": 1 }));
    let expected = json!({ "generation": 2, "deleted": ["view", "status", "weekStart"], "changed": true, "previous_scope": null });
    assert_eq!(reset["applied"], expected);

    let assets = json!({ "view": "list", "gridStyle": "cropped", "gridSize": "large", "listSize": "compact", "sort": "size", "order": "desc", "pageSize": "all", "extension": ["png"], "tag": { "not": "a value" } });
    let mut own = json!({ "operation": "save_page_defaults", "page": "projectAssets", "project": 9, "scope": "project", "values": assets });
    let refused = fx.run(&own);
    assert_eq!((told(&refused), &refused["fields"]), (("refused", Some("PAGE_DEFAULTS_INVALID")), &json!({ "projectAssets.tag": "This value is not supported." })));
    own["values"]["tag"] = json!("all");
    assert_eq!(fx.run(&own)["applied"], json!({ "generation": null, "changed": 9 }));
    let activated = fx.run(&json!({ "operation": "activate_page_scope", "page": "projectAssets", "project": 9, "scope": "global" }));
    assert_eq!(activated["applied"], json!({ "previous_scope": "project", "active_scope": "global" }));
    let reset = fx.run(&json!({ "operation": "reset_page_defaults", "page": "projectAssets", "project": 9 }));
    assert_eq!((&reset["applied"]["previous_scope"], reset["applied"]["deleted"].as_array().unwrap().len()), (&json!("global"), 9));

    let settings = fx.run(&json!({
        "operation": "save_settings", "pages": { "new_project": {}, "releases": { "sort": "title" } },
        "images": { "previewMaxDimension": "800" }, "clock_format": "12h", "note_revisions": "3", "rebuilds": true,
    }));
    let expected = json!({ "changed": { "notes": 1, "display": 1, "images": 1, "releases": 1 }, "rebuild_queued": true });
    assert_eq!((told(&settings), &settings["applied"]), (("committed", None), &expected), "{settings}");
    assert!(fx.db.text("SELECT value FROM app_meta WHERE key = 'images.project_rebuild.v1'").unwrap().contains(r#""phase":"queued""#));
    assert_eq!(told(&fx.run(&json!({ "operation": "queue_image_rebuild" }))), ("committed", None));

    let filter = fx.run(&json!({ "operation": "set_nsfw_filter", "enabled": true }));
    assert_eq!((&filter["applied"]["changed"], &filter["applied"]["created_tag"]["display_name"]), (&json!(true), &json!("NSFW")));
    assert_eq!(fx.run(&json!({ "operation": "set_open_locally", "folder": "C:/Art" }))["applied"], json!({ "changed": true }));
    let refused = fx.run(&json!({ "operation": "set_open_locally", "folder": "Art" }));
    assert_eq!(refused["fields"]["windowsProjectsPath"], "Windows projects path must be an absolute Windows drive path.");
    assert_eq!(fx.run(&json!({ "operation": "set_open_locally" }))["applied"], json!({ "changed": true }));
    assert_eq!(fx.run(&json!({ "operation": "set_browser_default", "value": "wip" }))["applied"], json!({ "changed": true }));
    assert_eq!(fx.run(&json!({ "operation": "set_preview_category", "value": "wip" }))["applied"], json!({ "changed": true }));
    let preference = |project: i64, value: &str| json!({ "operation": "set_project_browser_default", "project": project, "value": value });
    assert_eq!(fx.run(&preference(9, "all"))["applied"], json!({ "mode": "all", "category_id": null }));
    let refused = fx.run(&preference(9, "category:5"));
    assert_eq!((told(&refused), &refused["fields"]["categoryId"]), (("refused", Some("SETTING_INVALID")), &json!("Category must exist and belong to this project.")));
    assert_eq!(told(&fx.run(&preference(8, "all"))), ("refused", Some("project_archived")));

    let category = fx.db.number("SELECT id FROM asset_category_defaults WHERE directory_slug = 'wip'");
    let edit = json!({
        "operation": "edit_default_category", "category": category, "display_name": "Work", "directory_slug": "work",
        "reviewed": { "display_name": "WIP", "directory_slug": "wip" },
    });
    assert_eq!(told(&fx.run(&edit)), ("committed", None));
    assert_eq!(told(&fx.run(&edit)), ("refused", Some("CATEGORY_DETAILS_STALE")));
    assert_eq!(told(&fx.run(&json!({ "operation": "enable_default_category", "category": category, "enabled": false }))), ("committed", None));
    let order = |categories: Value| json!({ "operation": "reorder_default_categories", "categories": categories });
    assert_eq!(told(&fx.run(&order(json!([category])))), ("refused", Some("CATEGORY_ORDER_INVALID")));
    let ids: Vec<i64> = serde_json::from_str(&fx.db.text("SELECT json_group_array(id) FROM asset_category_defaults").unwrap()).unwrap();
    assert_eq!(fx.run(&order(json!(ids)))["applied"]["count"], json!(5));
    let deleted = fx.run(&json!({ "operation": "delete_default_category", "category": category }));
    let expected = json!({
        "category": { "id": category, "display_name": "Work", "directory_slug": "work", "enabled": false },
        "browser_default": false, "preview_category": false,
    });
    assert_eq!((told(&deleted), &deleted["applied"]), (("committed", None), &expected));
    fx.finish();
}

/// A save whose confirmation was lost is reported as it is, uncertain, and
/// not made again: another may have been made since.
#[test]
fn a_settings_save_of_unknown_outcome_is_never_repeated() {
    let fx = Fixture::new(&[true]);
    let outcome = fx.run(&json!({ "operation": "save_settings", "pages": {}, "images": { "previewMaxDimension": "800" }, "rebuilds": true }));
    assert_eq!((told(&outcome), &outcome["applied"]), (("uncertain", None), &Value::Null), "{outcome}");
    // The setting and its rebuild went the same way.
    let both = fx.db.number("SELECT COUNT(*) FROM app_meta WHERE key IN ('images.preview.max_dimension', 'images.project_rebuild.v1')");
    assert_eq!((both, fx.engine.writer_stats().unwrap().committed), (2, 0));
    fx.finish();
}

/// The settings wait for another writer of the database, as every change.
#[test]
fn a_settings_save_waits_for_another_writer_of_the_database() {
    let fx = Fixture::new(&[]);
    let other = fx.db.conn();
    other.execute_batch("BEGIN IMMEDIATE; UPDATE projects SET notes = 'held' WHERE id = 7").unwrap();
    std::thread::scope(|scope| {
        let releasing = scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        let outcome = fx.run(&json!({ "operation": "set_nsfw_filter", "enabled": true }));
        assert!(releasing.is_finished(), "the change ended while another writer held the database");
        assert_eq!(told(&outcome), ("committed", None), "{outcome}");
    });
    fx.finish();
}

/// The largest selections fit what their job reserves for them.
#[test]
fn a_large_selection_fits_its_reservation() {
    let mut db = Db::new();
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 10 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
             INSERT INTO tags (id, display_name, normalized_name) SELECT i, 't' || i, 't' || i FROM n;",
        )
        .unwrap();
    let mut values = json!({ "view": "grid", "gridStyle": "cropped", "sort": "title", "order": "asc", "status": "all", "projectType": "images" });
    values["tag"] = (10..=3000).map(|id| id.to_string()).collect::<Vec<_>>().into();
    let specification = json!({ "operation": "save_page_defaults", "page": "projects", "values": values, "expected": 0 }).to_string();
    fx_free(&db);
    let request = Request::parse(specification.as_bytes(), SpecificationAuthority::Unbound).unwrap();
    let (applied, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::apply(&request, w)));
    assert!(matches!(applied, Ok(Applied::Defaults(_))), "{applied:?}");
    let reserved = FIXED_BYTES + request.held_bytes();
    assert!(peak <= reserved, "{peak} of {reserved} bytes");
}

/// No generation of the fixture's own fences the page.
fn fx_free(db: &Db) {
    db.conn().execute_batch("DELETE FROM app_meta WHERE key LIKE 'page_defaults%'").unwrap();
}

#[test]
fn a_keyed_creation_runs_once_and_replays_its_receipt() {
    let fx = Fixture::new(&[]);
    let (tag, option) = ("a".repeat(32), "b".repeat(32));
    let types = Kind::ProjectOption(Catalogue::ProjectType);
    fx.db.issue(&tag, OWNER, Kind::Tag, GENERATION, DAY_MS);
    fx.db.issue(&option, OWNER, types, GENERATION, DAY_MS);
    let category = "d".repeat(32);
    fx.db.issue(&category, OWNER, Kind::DefaultCategory, GENERATION, DAY_MS);
    for (specification, entity) in [
        (
            create(
                &category,
                Kind::DefaultCategory,
                "asset-category-defaults",
                json!({ "displayName": "Ink", "directorySlug": "ink", "enabled": true }),
            ),
            "directory_slug",
        ),
        (create(&tag, Kind::Tag, "tags", json!({ "name": " Delta " })), "display_name"),
        (create(&option, types, "project-options:project-type", json!({ "name": "Print Run", "color": "#123456" })), "label"),
    ] {
        let first = fx.run(&specification);
        assert_eq!((&first["keyed"]["disposition"], &first["keyed"]["replayed"]), (&json!("committed"), &json!(false)), "{first}");
        assert!(first["keyed"]["result"]["entity"][entity].is_string(), "{first}");
        let again = fx.run(&specification);
        assert_eq!((&again["keyed"]["disposition"], &again["keyed"]["replayed"]), (&json!("committed"), &json!(true)), "{again}");
        assert_eq!(again["keyed"]["result"], first["keyed"]["result"]);
        let mut other = specification.clone();
        other["fingerprint"]["digest"] = "c".repeat(64).into();
        assert_eq!(fx.run(&other)["keyed"]["disposition"], "payload-mismatch");
    }
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM tags WHERE display_name = 'Delta'"), 1);
    // A definitive refusal is told with its message once, then by its code.
    let refused = "e".repeat(32);
    fx.db.issue(&refused, OWNER, Kind::Tag, GENERATION, DAY_MS);
    let specification = create(&refused, Kind::Tag, "tags", json!({ "name": "alpha" }));
    let first = fx.run(&specification);
    assert_eq!((&first["keyed"]["outcome_code"], &first["fields"]["name"]), (&json!("TAG_NAME_TAKEN"), &json!("A tag with this name already exists.")));
    let again = fx.run(&specification);
    assert_eq!((&again["keyed"]["disposition"], &again["keyed"]["replayed"], &again["fields"]), (&json!("rejected"), &json!(true), &Value::Null));
    fx.finish();
}

/// A keyed creation finds its own effect after a commit whose confirmation
/// was lost, at its admission and at its completion.
#[test]
fn a_keyed_creation_reconciles_a_lost_confirmation_from_the_ledger() {
    for lost in [&[true][..], &[false, true]] {
        let fx = Fixture::new(lost);
        let id = "a".repeat(32);
        fx.db.issue(&id, OWNER, Kind::Tag, GENERATION, DAY_MS);
        let outcome = fx.run(&create(&id, Kind::Tag, "tags", json!({ "name": "Delta" })));
        assert_eq!((told(&outcome), &outcome["recovered"]), (("committed", None), &json!(true)), "{outcome}");
        assert_eq!(outcome["keyed"]["result"]["state"], "available");
        assert_eq!(fx.db.number("SELECT COUNT(*) FROM tags"), 4);
        fx.finish();
    }
}

/// A change with no record of its own effect is applied once, reported
/// uncertain and never repeated; one that states what must be is repeated.
#[test]
fn an_uncertain_change_is_never_repeated_unless_it_recognizes_its_effect() {
    let fx = Fixture::new(&[true]);
    let outcome = fx.run(&json!({ "operation": "rename_tag", "tag": 1, "name": "Renamed" }));
    assert_eq!(told(&outcome), ("uncertain", None), "{outcome}");
    assert_eq!((&outcome["applied"], &outcome["recovered"]), (&Value::Null, &json!(false)));
    assert_eq!(fx.db.text("SELECT display_name FROM tags WHERE id = 1").as_deref(), Some("Renamed"));
    assert_eq!(fx.engine.writer_stats().unwrap().committed, 0);
    fx.finish();
    let fx = Fixture::new(&[true]);
    let outcome = fx.run(&json!({ "operation": "ensure_tag", "name": "NSFW" }));
    assert_eq!((told(&outcome), &outcome["recovered"]), (("committed", None), &json!(true)), "{outcome}");
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM tags"), 4);
    fx.finish();
}

/// Another writer holds the database for a while: the change waits its turn
/// and is applied, holding up nothing else meanwhile.
#[test]
fn a_change_waits_for_another_writer_of_the_database() {
    let fx = Fixture::new(&[]);
    let other = fx.db.conn();
    other.execute_batch("BEGIN IMMEDIATE; UPDATE projects SET notes = 'held' WHERE id = 7").unwrap();
    let ended = std::thread::scope(|scope| {
        let releasing = scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        let outcome = fx.run(&json!({ "operation": "archive_project", "project": 7 }));
        assert!(releasing.is_finished(), "the change ended while another writer held the database");
        outcome
    });
    assert_eq!(told(&ended), ("committed", None), "{ended}");
    assert_eq!(fx.db.text("SELECT notes || status FROM projects WHERE id = 7").as_deref(), Some("heldarchived"));
    fx.finish();
}

#[test]
fn the_canonical_intent_is_the_payload_the_application_fingerprints() {
    assert_eq!(Intent::Tag { name: " Délta ".to_owned() }.canonical(Kind::Tag), "AAAABG5hbWUAAAABcwAAAAggRMOpbHRhIA==");
    let option = Intent::ProjectOption { name: "In \"Review\" 🦄".to_owned(), color: "#22d3ee".to_owned() };
    assert_eq!(option.canonical(Kind::ProjectOption(Catalogue::Status)), "AAAABG5hbWUAAAABcwAAABBJbiAiUmV2aWV3IiDwn6aEAAAABWNvbG9yAAAAAXMAAAAHIzIyZDNlZQ==");
    let category = |name: &str, slug: &str, enabled| {
        Intent::DefaultCategory { display_name: name.to_owned(), directory_slug: slug.to_owned(), enabled }.canonical(Kind::DefaultCategory)
    };
    assert_eq!(
        category(" Größe \"A\" ", "grosse-a", true),
        "AAAAC2Rpc3BsYXlOYW1lAAAAAXMAAAANIEdyw7bDn2UgIkEiIAAAAA1kaXJlY3RvcnlTbHVnAAAAAXMAAAAIZ3Jvc3NlLWEAAAAHZW5hYmxlZAAAAAFiAAAAATE="
    );
    assert_eq!(
        category("Ink", "ink", false),
        "AAAAC2Rpc3BsYXlOYW1lAAAAAXMAAAADSW5rAAAADWRpcmVjdG9yeVNsdWcAAAABcwAAAANpbmsAAAAHZW5hYmxlZAAAAAFiAAAAATA="
    );
}

/// The keyed fingerprints of Books and Chapters are those the web layer bound
/// before (`computeFingerprint` of its creation service, over the same
/// installation secret): a title is one with its surrounding space.
#[test]
fn a_book_and_a_chapter_are_fingerprinted_as_the_application_did() {
    let keys = crate::authentication::security::Security::derive_uncovered(crate::authentication::service_tests::PEPPER).unwrap();
    let spaced = "\u{a0}Größe “A” 🦄\t";
    for (operation_type, title, canonical, fingerprint) in [
        (creation::BOOK_CREATE, "Atlas", "AAAABXRpdGxlAAAAAXMAAAAFQXRsYXM=", "758bc4558d8acea985ccf542f819cf88b025ae7ccab14fe1c1e73976dc49da8c"),
        (creation::BOOK_CREATE, " Atlas ", "AAAABXRpdGxlAAAAAXMAAAAHIEF0bGFzIA==", "79093ee312888965971f868ad20827f5f07eae8e2dc27bd19ccbb05f76efa966"),
        (creation::BOOK_CREATE, spaced, "AAAABXRpdGxlAAAAAXMAAAAXwqBHcsO2w59lIOKAnEHigJ0g8J+mhAk=", "72fd54185e96e70a0cc202178d33b13125a4c5518f0a7d9df97b7e4b90f5f9ce"),
        (creation::CHAPTER_CREATE, "Atlas", "AAAABXRpdGxlAAAAAXMAAAAFQXRsYXM=", "357cc5979e4bc598b5989c696507e581c40dbc061aee17527459ba85f3ed07cf"),
        (creation::CHAPTER_CREATE, " Atlas ", "AAAABXRpdGxlAAAAAXMAAAAHIEF0bGFzIA==", "927ec46805710b6f4ab058fe6274e4cf9ce057570e902944c60d82a4abf1db30"),
    ] {
        let title = title.to_owned();
        let intent = if operation_type == creation::BOOK_CREATE { Intent::Book { title } } else { Intent::Chapter { title } };
        let kind = if operation_type == creation::BOOK_CREATE { Kind::Book } else { Kind::Chapter(1) };
        assert_eq!(intent.canonical(kind), canonical);
        let bytes = base64::engine::general_purpose::STANDARD.decode(canonical).unwrap();
        assert_eq!(keys.canonical_fingerprint(operation_type, &bytes).unwrap().hex(), fingerprint, "{intent:?}");
    }
}

/// Under request-bound authority a keyed creation is accepted only exactly as
/// that authority bound it, and nothing else takes a creation's authority.
#[test]
fn an_authorized_keyed_creation_is_accepted_only_as_bound() {
    let id = "a".repeat(32);
    let value = create(&id, Kind::Tag, "tags", json!({ "name": "Delta" }));
    let deadline = value["claims"]["admission_deadline"].as_i64().unwrap();
    let bound = |owner_key: &str, fingerprint: &str, name: &str| {
        SpecificationAuthority::Authorized(Bound::Creation(CreationBinding::of(&CreationParts {
            owner_key,
            operation_id: &id,
            generation: GENERATION,
            operation_type: creation::TAG_CREATE,
            target_scope: "tags",
            admission_deadline: deadline,
            capability: "deliver",
            fingerprint_version: 1,
            fingerprint,
            display_name: &Intent::Tag { name: name.to_owned() }.canonical(Kind::Tag),
            directory_slug: "",
        })))
    };
    let parse = |value: &Value, authority| Request::parse(value.to_string().as_bytes(), authority);
    assert!(matches!(parse(&value, bound(OWNER, FP, "Delta")), Ok(Request::Create { .. })));
    for (authority, what) in [
        (bound(&"3".repeat(64), FP, "Delta"), "an owner key the authority did not derive"),
        (bound(OWNER, &"2".repeat(64), "Delta"), "a fingerprint the authority did not derive"),
        (bound(OWNER, FP, "Delta "), "another intent"),
        (SpecificationAuthority::Authorized(Bound::Nothing), "no creation authority"),
    ] {
        assert!(parse(&value, authority).is_err(), "{what}");
    }
    assert!(parse(&value, SpecificationAuthority::Unbound).is_ok());
    let rename = json!({ "operation": "rename_tag", "tag": 1, "name": "a" });
    assert!(parse(&rename, bound(OWNER, FP, "Delta")).is_err());
    assert!(parse(&rename, SpecificationAuthority::Authorized(Bound::Nothing)).is_ok());
}

#[test]
fn a_specification_of_another_form_is_refused_and_the_largest_fits() {
    let parse = |value: &Value| Request::parse(value.to_string().as_bytes(), SpecificationAuthority::Unbound);
    let mut foreign = create(&"a".repeat(32), Kind::Tag, "tags", json!({ "name": "a" }));
    foreign["claims"]["target_scope"] = "project-options:status".into();
    let mut uncompleted = foreign.clone();
    uncompleted["claims"]["operation_type"] = "notes.book.create".into();
    for refused in [
        foreign,
        uncompleted,
        json!([]),
        json!({ "operation": "sql", "statement": "DELETE FROM tags" }),
        json!({ "operation": "delete_tag", "tag": "1" }),
        json!({ "operation": "delete_tag", "tag": 9_007_199_254_740_992_u64 }),
        json!({ "operation": "replace_project_tags", "project": 7, "tags": [1, 1] }),
        json!({ "operation": "reorder_options", "catalogue": "colours", "values": [] }),
        json!({ "operation": "delete_option", "catalogue": "status", "value": "a", "replacement": null }),
        json!({ "operation": "save_page_defaults", "page": "dashboard", "values": {} }),
        json!({ "operation": "save_page_defaults", "page": "calendar", "values": { "sql": "x" } }),
        json!({ "operation": "save_page_defaults", "page": "calendar", "values": {}, "project": 7, "scope": "project" }),
        json!({ "operation": "save_page_defaults", "page": "projectAssets", "values": {} }),
        json!({ "operation": "save_page_defaults", "page": "projectAssets", "values": {}, "project": 7, "scope": "both" }),
        json!({ "operation": "reset_page_defaults", "page": "calendar", "project": 7 }),
        json!({ "operation": "activate_page_scope", "page": "projects", "project": 7, "scope": "global" }),
        json!({ "operation": "save_settings", "pages": { "logs": {} }, "rebuilds": true }),
        json!({ "operation": "save_settings", "pages": { "releases": {} } }),
        json!({ "operation": "save_settings", "pages": {}, "images": { "quality": "1" }, "rebuilds": true }),
        json!({ "operation": "set_nsfw_filter", "enabled": "1" }),
        json!({ "operation": "set_open_locally", "folder": null }),
        json!({ "operation": "edit_default_category", "category": 1, "display_name": "a", "directory_slug": "a" }),
        json!({ "operation": "delete_book", "book": 0 }),
        json!({ "operation": "reorder_books", "books": ["1"] }),
        json!({ "operation": "reorder_chapters", "chapters": [1] }),
        json!({ "operation": "reorder_contents", "book": 1, "items": ["chapter:1"] }),
        json!({ "operation": "reorder_contents", "book": 1, "items": [{ "chapter": 1, "page": 2 }] }),
        json!({ "operation": "reorder_contents", "book": 1, "items": [{ "page": -1 }] }),
    ] {
        assert!(parse(&refused).is_err(), "{refused}");
    }
    // The capacity a change of a specification of 1 MiB asks for exists.
    let limits = Limits::production();
    let structures = crate::jobs::capacities(&limits).get(Resource::Structures);
    let ordinary = structures.total.bytes - structures.protected.bytes;
    assert!(FIXED_BYTES + (40 << 20) + options::WORKING_BYTES <= ordinary);
}

const PNG: &str = r#"{"format":"png","originalHandling":"keep","quality":85}"#;

#[test]
fn the_processing_configuration_is_changed_one_decision_at_a_time() {
    let fx = Fixture::new(&[]);
    crate::persistence::presets::establish_reference(&mut fx.db.conn(), GENERATION).unwrap();
    let general = fx.db.number("SELECT id FROM processing_presets WHERE system_key = 'workflow-general'");
    let renamed = fx.run(&json!({ "operation": "rename_preset", "preset": general, "name": " Mine " }));
    let told_preset = json!({ "id": general, "operation_type": "workflow-prompt", "display_name": "Mine" });
    assert_eq!(renamed["applied"], json!({ "preset": told_preset, "changed": true }), "{renamed}");
    let taken = fx.run(&json!({ "operation": "rename_preset", "preset": general, "name": "BENJI" }));
    assert_eq!(told(&taken), ("refused", Some("PRESET_NAME_CONFLICT")), "{taken}");
    let replaced = fx.run(&json!({ "operation": "replace_preset", "preset": general, "config": "{\"positive\":[]}" }));
    assert_eq!(replaced["applied"], json!({ "preset": told_preset, "changed": true }), "{replaced}");
    let refused = fx.run(&json!({ "operation": "replace_preset", "preset": general, "config": "{\"projectRoot\":1}" }));
    assert_eq!(told(&refused), ("refused", Some("PRESET_FIELD_NOT_ALLOWED")));
    assert_eq!(refused["fields"], json!({ "config": "Workflow preset configuration contains an unsupported or runtime-only field." }));
    assert_eq!(told(&fx.run(&json!({ "operation": "delete_preset", "preset": general }))), ("committed", None));
    assert_eq!(told(&fx.run(&json!({ "operation": "delete_preset", "preset": general }))), ("refused", Some("PRESET_NOT_FOUND")));

    let map = fx.run(&json!({ "operation": "replace_scale_map", "definition": "{\"9x9\":1}" }));
    assert_eq!((&map["applied"]["scale_map"]["entries"], &map["applied"]["changed"]), (&json!(1), &json!(true)), "{map}");
    let same = fx.run(&json!({ "operation": "replace_scale_map", "definition": "{\"9x9\": 1.0}" }));
    assert_eq!(same["applied"]["changed"], json!(false));
    let added = fx.run(&json!({ "operation": "add_scale_map", "name": "Other", "definition": "{}" }));
    let id = &added["applied"]["scale_map"]["id"];
    assert_eq!(told(&fx.run(&json!({ "operation": "rename_scale_map", "map": id, "name": "Prints" }))), ("committed", None));
    assert_eq!(told(&fx.run(&json!({ "operation": "replace_scale_map", "map": id, "definition": "[]" }))), ("refused", Some("INVALID_SCALE_MAP")));
    assert_eq!(told(&fx.run(&json!({ "operation": "delete_scale_map", "map": id }))), ("committed", None));

    fx.db
        .conn()
        .execute("INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (5, 'w', 'w', ?1, 1, 1)", ["a".repeat(64)])
        .unwrap();
    assert_eq!(told(&fx.run(&json!({ "operation": "rename_watermark", "watermark": 5, "name": "Logo" }))), ("committed", None));
    assert_eq!(fx.run(&json!({ "operation": "choose_watermark", "watermark": 5 }))["applied"], json!({ "changed": true }));
    assert_eq!(told(&fx.run(&json!({ "operation": "choose_watermark", "watermark": 6 }))), ("refused", Some("WATERMARK_NOT_FOUND")));
    assert_eq!(fx.run(&json!({ "operation": "choose_watermark" }))["applied"], json!({ "changed": true }));
    fx.finish();
}

#[test]
fn a_keyed_preset_and_a_keyed_bundle_run_once_and_replay() {
    // The confirmation of the bundle's completion, the fifth attempt, is lost.
    let fx = Fixture::new(&[false, false, false, false, true]);
    let (preset, bundle) = ("a".repeat(32), "b".repeat(32));
    let kinds = (Kind::Preset(Type::Convert), Kind::PresetImport(Type::Convert));
    fx.db.issue(&preset, OWNER, kinds.0, GENERATION, DAY_MS);
    fx.db.issue(&bundle, OWNER, kinds.1, GENERATION, DAY_MS);
    let scope = "processing-presets:convert";
    let created = create(&preset, kinds.0, scope, json!({ "operationType": "convert", "displayName": " A ", "config": PNG }));
    let first = fx.run(&created);
    assert_eq!(first["keyed"]["result"]["entity"]["display_name"], json!("A"), "{first}");
    let again = fx.run(&created);
    assert_eq!((&again["keyed"]["replayed"], &again["keyed"]["result"]), (&json!(true), &first["keyed"]["result"]));

    let text = format!(r#"{{"operationType":"convert","presets":[{{"config":{PNG},"displayName":"a"}},{{"config":{PNG},"displayName":"b"}}]}}"#);
    let imported = fx.run(&create(&bundle, kinds.1, scope, json!({ "operationType": "convert", "bundle": text })));
    assert_eq!(imported["recovered"], json!(true), "{imported}");
    let told_batch = json!({ "id": 1, "operation_type": "convert", "imported": 2, "renamed": 1 });
    assert_eq!(imported["keyed"]["result"], json!({ "state": "available", "entity": told_batch }));
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM processing_presets"), 3, "attempted again, imported once");
    fx.finish();
}

/// What is fingerprinted is what is created: a text the application would
/// not have written, of another type or with a forbidden name is no intent.
#[test]
fn a_preset_intent_is_its_canonical_text_of_its_scopes_type() {
    let kind = Kind::Preset(Type::Convert);
    let (id, scope) = ("a".repeat(32), "processing-presets:convert");
    let parsed = |kind: Kind, intent: Value| Request::parse(create(&id, kind, scope, intent).to_string().as_bytes(), SpecificationAuthority::Unbound);
    let preset = |operation_type: &str, config: &str| parsed(kind, json!({ "operationType": operation_type, "displayName": "A", "config": config }));
    assert!(preset("convert", PNG).is_ok());
    assert!(preset("watermark", PNG).is_err());
    for config in ["{ }", r#"{"b":1,"a":1}"#, "{\"a\":1.0}", "[]", "{", r#"{"a":[{"__proto__":1}]}"#, r#"{"a":{"watermarkPath":""}}"#] {
        assert!(preset("convert", config).is_err(), "{config}");
    }
    let kind = Kind::PresetImport(Type::Convert);
    let bundle = |bundle: &str| parsed(kind, json!({ "operationType": "convert", "bundle": bundle }));
    // A path within a bundle is the domain's to refuse, by a receipt.
    assert!(bundle(r#"{"operationType":"convert","presets":[{"watermarkPath":""}]}"#).is_ok());
    assert!(bundle(r#"{"constructor":1}"#).is_err());

    // The application's own encoding (`encodeFingerprintFields`).
    let intent = Intent::Preset { kind: Type::Convert, display_name: "é".to_owned(), config: "{}".to_owned() };
    let mut expected = Vec::new();
    for part in ["operationType", "s", "convert", "displayName", "s", "é", "config", "s", "{}"] {
        expected.extend_from_slice(&u32::try_from(part.len()).unwrap().to_be_bytes());
        expected.extend_from_slice(part.as_bytes());
    }
    assert_eq!(intent.canonical(Kind::Preset(Type::Convert)), base64::engine::general_purpose::STANDARD.encode(expected));
}

/// The largest presets and bundles a request can carry fit what their job
/// reserves for them, and what it retains stays one small record.
#[test]
fn the_largest_presets_fit_their_reservation() {
    let mut db = Db::new();
    let small = vec![r#"{"config":{},"displayName":"a"}"#; 3_200].join(",");
    let distinct = (0..3_000).map(|at| format!(r#"{{"config":{{}},"displayName":"{at}"}}"#)).collect::<Vec<_>>().join(",");
    let rules = vec![r#"{"text":"","type":"remove"}"#; 3_600].join(",");
    let long = "x".repeat(102_000);
    let bundle = |presets: &str| json!({ "operationType": "watermark", "bundle": format!(r#"{{"operationType":"watermark","presets":[{presets}]}}"#) });
    let workflow = |rules: &str| json!({ "operationType": "workflow-prompt", "displayName": "a", "config": format!(r#"{{"positive":[{rules}]}}"#) });
    for (at, (kind, intent)) in [
        (Kind::PresetImport(Type::Watermark), bundle(&small)),
        (Kind::PresetImport(Type::Watermark), bundle(&distinct)),
        (Kind::Preset(Type::WorkflowPrompt), workflow(&rules)),
        (Kind::Preset(Type::WorkflowPrompt), workflow(&format!(r#"{{"text":"{long}","type":"remove"}}"#))),
    ]
    .into_iter()
    .enumerate()
    {
        db.conn().execute_batch("DELETE FROM processing_presets").unwrap();
        let id = format!("{at:032x}");
        let request = Request::parse(create(&id, kind, kind_scope(kind), intent).to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap();
        let Request::Create { claims, intent, .. } = &request else { panic!("a creation") };
        let (created, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::create(w, claims, intent, &ALONE)));
        assert!(created.is_ok(), "{created:?}");
        let reserved = FIXED_BYTES + request.held_bytes();
        println!("case {at}: {peak} of {reserved} bytes");
        assert!(peak <= reserved, "case {at}: {peak} of {reserved} bytes");
    }
    let preset = db.number("SELECT id FROM processing_presets");
    let config = json!({ "negative": [{ "type": "append", "text": long }] }).to_string();
    let request = Request::ReplacePreset { preset, config };
    let (applied, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::apply(&request, w)));
    assert!(matches!(applied, Ok(Applied::Preset(_, true))), "{applied:?}");
    assert!(peak <= FIXED_BYTES + request.held_bytes(), "{peak} bytes");
}

fn kind_scope(kind: Kind) -> &'static str {
    match kind {
        Kind::Preset(kind) | Kind::PresetImport(kind) => kind.scope(),
        _ => unreachable!(),
    }
}

#[test]
fn books_chapters_and_their_orders_are_changed_one_decision_at_a_time() {
    let fx = Fixture::new(&[]);
    fx.db
        .conn()
        .execute_batch(
            "INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 0), (2, 'Birds', 1);
             INSERT INTO chapters (id, book_id, title, sort_order) VALUES (11, 1, 'North', 0), (12, 1, 'South', 1);
             INSERT INTO notes (id, book_id, title) VALUES (21, 1, 'Preface');
             INSERT INTO book_contents VALUES (1, 'page', 21, 0), (1, 'chapter', 11, 1), (1, 'chapter', 12, 2);",
        )
        .unwrap();
    let applied = |specification: Value| {
        let outcome = fx.run(&specification);
        assert_eq!(told(&outcome), ("committed", None), "{outcome}");
        outcome["applied"].clone()
    };
    let refused = |specification: Value| {
        let outcome = fx.run(&specification);
        (outcome["refusal"].as_str().unwrap().to_owned(), outcome["fields"].clone())
    };
    let updated = applied(json!({ "operation": "update_book", "book": 1, "title": " Maps " }));
    assert_eq!((&updated["record"]["title"], &updated["record"]["sort_order"], &updated["changed"]), (&json!("Maps"), &json!(0), &json!(true)));
    assert_eq!(applied(json!({ "operation": "update_book", "book": 1 }))["changed"], json!(false));
    let no_text = json!({ "title": "Title must be a string." });
    assert_eq!(refused(json!({ "operation": "update_book", "book": 1, "title": ["a"] })), ("BOOK_INVALID".to_owned(), no_text.clone()));
    assert_eq!(refused(json!({ "operation": "update_chapter", "chapter": 11, "title": null })), ("CHAPTER_INVALID".to_owned(), no_text));
    let updated = applied(json!({ "operation": "update_chapter", "chapter": 11, "title": "Up" }));
    assert_eq!((&updated["record"]["book_id"], &updated["record"]["title"]), (&json!(1), &json!("Up")));

    let changed = |count, changed| json!({ "count": count, "changed": changed });
    assert_eq!(applied(json!({ "operation": "reorder_books", "books": [2, 1] })), changed(2, true));
    assert_eq!(applied(json!({ "operation": "reorder_books", "books": [2, 1] })), changed(2, false));
    assert_eq!(applied(json!({ "operation": "reorder_chapters", "book": 1, "chapters": [12, 11] })), changed(2, true));
    let items = json!([{ "chapter": 12 }, { "page": 21 }, { "chapter": 11 }]);
    assert_eq!(applied(json!({ "operation": "reorder_contents", "book": 1, "items": items })), changed(3, true));
    let stale = refused(json!({ "operation": "reorder_contents", "book": 1, "items": [{ "chapter": 12 }] }));
    let message = "Book content order must contain every current item exactly once.";
    assert_eq!(stale, ("ORDER_INVALID".to_owned(), json!({ "orderedItems": message })));
    assert_eq!(refused(json!({ "operation": "delete_book", "book": 1 })), ("BOOK_NOT_EMPTY".to_owned(), Value::Null));
    assert_eq!(applied(json!({ "operation": "delete_chapter", "chapter": 12 }))["record"]["title"], json!("South"));
    assert_eq!(applied(json!({ "operation": "delete_book", "book": 2 }))["record"]["title"], json!("Birds"));
    assert_eq!(refused(json!({ "operation": "delete_book", "book": 2 })).0, "BOOK_NOT_FOUND");
    let contents = "SELECT group_concat(item_id || ':' || sort_order, ' ') FROM (SELECT * FROM book_contents ORDER BY sort_order)";
    assert_eq!(fx.db.text(contents).as_deref(), Some("21:0 11:1"));
    fx.finish();
}

/// A keyed creation whose confirmation was lost finds its receipt; a deletion
/// has none and is never repeated.
#[test]
fn a_lost_confirmation_creates_no_second_chapter_and_repeats_no_deletion() {
    let shelf = "INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 0), (2, 'Birds', 1)";
    let fx = Fixture::new(&[true]);
    fx.db.conn().execute_batch(shelf).unwrap();
    assert_eq!(told(&fx.run(&json!({ "operation": "delete_book", "book": 2 }))), ("uncertain", None));
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM books"), 1);
    fx.finish();

    // The completion is the second attempt.
    let fx = Fixture::new(&[false, true]);
    fx.db.conn().execute_batch(shelf).unwrap();
    let (id, kind) = ("a".repeat(32), Kind::Chapter(1));
    fx.db.issue(&id, OWNER, kind, GENERATION, DAY_MS);
    let created = fx.run(&create(&id, kind, "book:1", json!({ "title": " North " })));
    assert_eq!((&created["recovered"], &created["keyed"]["disposition"]), (&json!(true), &json!("committed")), "{created}");
    assert_eq!(created["keyed"]["result"]["entity"]["title"], json!("North"));
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM chapters"), 1);
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM book_contents"), 1);
    fx.finish();
}

#[test]
fn a_new_order_waits_for_another_writer_of_the_database() {
    let fx = Fixture::new(&[]);
    fx.db.conn().execute_batch("INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 0), (2, 'Birds', 1)").unwrap();
    let other = fx.db.conn();
    other.execute_batch("BEGIN IMMEDIATE; INSERT INTO books (id, title, sort_order) VALUES (3, 'Late', 2)").unwrap();
    std::thread::scope(|scope| {
        let releasing = scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        // Decided against what the other writer left, not what was there.
        let outcome = fx.run(&json!({ "operation": "reorder_books", "books": [2, 1] }));
        assert!(releasing.is_finished(), "the change ended while another writer held the database");
        assert_eq!(told(&outcome), ("refused", Some("ORDER_INVALID")), "{outcome}");
    });
    assert_eq!(told(&fx.run(&json!({ "operation": "reorder_books", "books": [3, 2, 1] }))), ("committed", None));
    fx.finish();
}

/// The database was replaced by another generation's since: nothing is
/// written into it.
#[test]
fn a_change_of_a_replaced_database_writes_nothing() {
    let fx = Fixture::new(&[]);
    fx.db.conn().execute_batch("INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 0)").unwrap();
    fx.db.conn().execute("UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'", ["9".repeat(32)]).unwrap();
    let outcome = fx.run(&json!({ "operation": "update_book", "book": 1, "title": "Maps" }));
    assert_eq!(told(&outcome), ("failed", None), "{outcome}");
    assert_eq!(fx.db.text("SELECT title FROM books").as_deref(), Some("Atlas"));
    fx.finish();
}

/// The longest titles and the largest orders fit what their job reserves.
#[test]
fn the_largest_orders_and_titles_fit_their_reservation() {
    let mut db = Db::new();
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 12000)
             INSERT INTO books (id, title, sort_order) SELECT i, 'b', i FROM n;
             INSERT INTO chapters (id, book_id, title, sort_order) SELECT id, 1, 'c', id FROM books;
             INSERT INTO book_contents SELECT 1, 'chapter', id, id FROM books;",
        )
        .unwrap();
    let ids: Vec<i64> = (1..=12_000).rev().collect();
    let long = "\u{20ac}".repeat(200);
    let requests = [
        json!({ "operation": "reorder_books", "books": ids }),
        json!({ "operation": "reorder_chapters", "book": 1, "chapters": ids }),
        json!({ "operation": "reorder_contents", "book": 1, "items": ids.iter().map(|id| json!({ "chapter": id })).collect::<Vec<_>>() }),
        json!({ "operation": "update_book", "book": 7, "title": long }),
        json!({ "operation": "update_chapter", "chapter": 7, "title": long }),
        json!({ "operation": "delete_chapter", "chapter": 7 }),
    ];
    for specification in requests {
        let request = Request::parse(specification.to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap();
        let (applied, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::apply(&request, w)));
        assert!(applied.is_ok(), "{applied:?}");
        let reserved = FIXED_BYTES + request.held_bytes();
        assert!(peak <= reserved, "{}: {peak} of {reserved} bytes", request.name());
    }
    // Far more Chapters than an order names are refused without holding them.
    let request = Request::ReorderChapters { book: 1, chapters: vec![1] };
    let (applied, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::apply(&request, w)));
    assert_eq!(applied.unwrap_err().code, "ORDER_INVALID");
    assert!(peak <= FIXED_BYTES + request.held_bytes(), "{peak} bytes");
    let id = "a".repeat(32);
    let value = create(&id, Kind::Chapter(1), "book:1", json!({ "title": long }));
    let request = Request::parse(value.to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap();
    let Request::Create { claims, intent, .. } = &request else { panic!("a creation") };
    let (created, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::create(w, claims, intent, &ALONE)));
    assert!(created.is_ok(), "{created:?}");
    assert!(peak <= FIXED_BYTES + request.held_bytes(), "{peak} bytes");
}

/// A Book 1 with the Chapter 11, which holds the Page 22, and the Pages 21 and
/// 24 beside it.
fn shelve(db: &Db) {
    db.conn()
        .execute_batch(
            "INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 0);
             INSERT INTO chapters (id, book_id, title, sort_order) VALUES (11, 1, 'North', 0);
             INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order) VALUES (21, 1, NULL, 'Preface', '', 0), (22, 1, 11, 'Two', 'two', 0), (24, 1, NULL, 'Index', '', 1);
             INSERT INTO book_contents VALUES (1, 'page', 21, 0), (1, 'chapter', 11, 1), (1, 'page', 24, 2);",
        )
        .unwrap();
}

fn deletion(page: i64, digit: &str) -> Value {
    json!({ "operation": "delete_page", "page": page, "deletion": digit.repeat(64), "owner_key": OWNER })
}

#[test]
fn pages_are_changed_one_decision_at_a_time() {
    let fx = Fixture::new(&[]);
    shelve(&fx.db);
    let long = "x".repeat(300_000);
    let saved = fx.run(&json!({ "operation": "update_page", "page": 22, "title": " New ", "content": long, "projects": [7, 9], "assets": [] }));
    assert_eq!((told(&saved), &saved["applied"]["changed"]), (("committed", None), &json!(true)));
    let record = &saved["applied"]["record"];
    assert_eq!((&record["title"], &record["chapter_id"], record.get("content")), (&json!("New"), &json!(11), None));
    let same = fx.run(&json!({ "operation": "update_page", "page": 22, "content": long }));
    assert_eq!(same["applied"]["changed"], false);
    let wrong = fx.run(&json!({ "operation": "update_page", "page": 22, "title": null, "content": 7, "projects": {}, "assets": [1.5] }));
    assert_eq!(told(&wrong), ("refused", Some("NOTE_INVALID")));
    assert_eq!(wrong["fields"].as_object().unwrap().len(), 4, "{wrong}");
    let revision = fx.db.number("SELECT id FROM note_revisions");
    let restored = fx.run(&json!({ "operation": "restore_revision", "page": 22, "revision": revision }));
    assert_eq!((&restored["applied"]["record"]["title"], &restored["applied"]["changed"]), (&json!("Two"), &json!(true)));
    let moved = fx.run(&json!({ "operation": "move_page", "page": 22, "to": { "book": 1 } }));
    assert_eq!(moved["applied"]["from"], json!({ "book_id": 1, "chapter_id": 11 }));
    let ordered = fx.run(&json!({ "operation": "reorder_pages", "of": { "book": 1 }, "pages": [22, 24, 21] }));
    assert_eq!(ordered["applied"], json!({ "count": 3, "changed": true }));
    let expected = json!([{ "page": 21 }, { "chapter": 11 }, { "page": 24 }, { "page": 22 }]);
    let target = json!([{ "chapter": 11 }, { "inner": 22 }, { "inner": 21 }, { "page": 24 }]);
    let hierarchy = json!({ "operation": "reorder_hierarchy", "book": 1, "expected": expected, "target": target });
    assert_eq!(fx.run(&hierarchy)["applied"]["changed"], true);
    assert_eq!(told(&fx.run(&hierarchy)), ("refused", Some("HIERARCHY_STALE")));
    let related = fx.run(&json!({ "operation": "reorder_related", "project": 9, "expected": [], "notes": [] }));
    assert_eq!(related["applied"], json!({ "count": 0, "changed": false }));
    let gone = fx.run(&json!({ "operation": "delete_page", "page": 24 }));
    assert_eq!((&gone["applied"]["record"]["title"], &gone["applied"]["expires_at"]), (&json!("Index"), &Value::Null));
    fx.finish();
}

#[test]
fn a_deletion_is_measured_then_made_and_undone() {
    let fx = Fixture::new(&[]);
    shelve(&fx.db);
    let deleted = fx.run(&deletion(22, "a"));
    assert_eq!((told(&deleted), &deleted["applied"]["record"]["id"]), (("committed", None), &json!(22)), "{deleted}");
    // What was deleted has no other way out than its Undo.
    assert!(!deleted.to_string().contains("two"), "{deleted}");
    assert_eq!(told(&fx.run(&deletion(22, "b"))), ("refused", Some("NOTE_NOT_FOUND")));
    assert_eq!(told(&fx.run(&deletion(21, "a"))), ("refused", Some("UNDO_DELETION_ID_CONFLICT")));
    let undo = json!({ "operation": "undo_deletion", "deletion": "a".repeat(64), "owner_key": OWNER, "page": 22, "expires_at": deleted["applied"]["expires_at"] });
    let restored = fx.run(&undo);
    assert_eq!((told(&restored), &restored["applied"]["page_id"], &restored["applied"]["chapter_id"]), (("committed", None), &json!(22), &json!(11)));
    assert_eq!(told(&fx.run(&undo)), ("refused", Some("UNDO_ALREADY_RESTORED")));
    fx.finish();
}

/// Neither a deletion nor its Undo can tell its own effect from another's, so
/// a lost confirmation is reported as it is.
#[test]
fn a_deletion_whose_confirmation_was_lost_is_uncertain_and_not_repeated() {
    // The measuring transaction's first.
    let fx = Fixture::new(&[false, true]);
    shelve(&fx.db);
    assert_eq!(told(&fx.run(&deletion(22, "a"))), ("uncertain", None));
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM note_deletion_snapshots WHERE restored_at IS NULL"), 1);
    fx.finish();
}

fn production_engine() -> Arc<Engine> {
    Arc::new(Engine::new(Limits::production()).unwrap())
}

fn grow(db: &Db, page: i64, revisions: u32) {
    db.conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
             INSERT INTO note_revisions (note_id, title, content, project_ids_json, asset_ids_json, source_updated_at)
             SELECT ?1, 'Old', printf('%.*c', 1048576, 'x'), '[]', '[]', 'then' FROM n",
            rusqlite::params![page, revisions],
        )
        .unwrap();
}

/// A snapshot that could never be held refuses its deletion: the Page and all
/// its revisions stay, and nothing pretends it could be undone.
#[test]
fn a_page_too_large_to_be_undone_is_not_deleted() {
    let fx = Fixture::on(production_engine(), &[]);
    shelve(&fx.db);
    let most = fx.engine.resources().capacities().get(Resource::Structures);
    let ordinary = most.total.bytes - most.protected.bytes;
    assert_eq!(ordinary, 382_664_196);
    grow(&fx.db, 22, u32::try_from(ordinary / undo::working_bytes(1 << 20)).unwrap() + 1);
    let before = fx.db.text("SELECT count(*) || ' ' || max(id) FROM note_revisions");
    let refused = fx.run(&deletion(22, "a"));
    assert_eq!((told(&refused), &refused["failure"]), (("refused", Some("UNDO_SNAPSHOT_TOO_LARGE")), &Value::Null), "{refused}");
    assert_eq!(fx.db.text("SELECT count(*) || ' ' || max(id) FROM note_revisions"), before);
    assert_eq!((fx.db.number("SELECT COUNT(*) FROM notes"), fx.db.number("SELECT COUNT(*) FROM note_deletion_snapshots")), (3, 0));
    fx.finish();
}

/// Two deletions that only fit one after the other wait for each other's
/// capacity and are both made; other changes go on beside them.
#[test]
fn large_deletions_wait_for_capacity_and_never_for_each_other() {
    let fx = Fixture::on(production_engine(), &[]);
    shelve(&fx.db);
    grow(&fx.db, 22, 34);
    grow(&fx.db, 21, 34);
    let begin = |specification: Value| {
        fx.submissions.set(fx.submissions.get() + 1);
        let work = Work::Continuation(Box::new(Changing::new(Arc::clone(&fx.composition))));
        let id = fx.engine.submit_gated(fx.submissions.get(), GRANT, work).unwrap().id;
        let token = waiting_token(&fx.engine, id);
        let bytes = specification.to_string().into_bytes();
        fx.engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
        id
    };
    let deletions = [begin(deletion(22, "a")), begin(deletion(21, "b"))];
    assert_eq!(told(&fx.run(&json!({ "operation": "ensure_tag", "name": "Meanwhile" }))), ("committed", None));
    for id in deletions {
        let settled = terminal(&fx.engine, id);
        let outcome = summary(settled.result.as_ref().unwrap()).unwrap()[KIND].clone();
        assert_eq!(told(&outcome), ("committed", None), "{outcome}");
        fx.engine.release(id).unwrap();
    }
    assert!(fx.db.number("SELECT MIN(octet_length(snapshot_json)) FROM note_deletion_snapshots") > 33 << 20);
    fx.finish();
}

/// Whoever a specification says a deleted Page is of, it is the requester's.
#[test]
fn the_owner_of_a_deletion_is_only_the_one_the_request_was_admitted_for() {
    let owner = crate::authentication::security::tests_page_undo_owner();
    let own = "2".repeat(64);
    for (bound, owner_key, admitted) in [
        (Bound::DeletedPages(owner), own.as_str(), true),
        (Bound::DeletedPages(owner), OWNER, OWNER == own),
        (Bound::Nothing, own.as_str(), false),
    ] {
        let fx = Fixture::new(&[]);
        shelve(&fx.db);
        let mut specification = deletion(22, "a");
        specification["owner_key"] = owner_key.into();
        let work = Work::Continuation(Box::new(Changing::new(Arc::clone(&fx.composition))));
        let id = fx.engine.submit_gated(1, GRANT, work).unwrap().id;
        let token = waiting_token(&fx.engine, id);
        let bytes = specification.to_string().into_bytes();
        let declared = Some(Declared { bytes: bytes.len(), paths: 0 });
        fx.engine.proceed_admitted(id, &token, declared, 0, &bytes, true, SpecificationAuthority::Authorized(bound)).unwrap();
        let settled = terminal(&fx.engine, id);
        let outcome = summary(settled.result.as_ref().unwrap()).unwrap()[KIND].clone();
        let expected = if admitted { ("committed", None) } else { ("refused", Some("UNDO_UNAVAILABLE")) };
        assert_eq!(told(&outcome), expected, "{bound:?}");
        assert_eq!(fx.db.number("SELECT COUNT(*) FROM notes"), if admitted { 2 } else { 3 });
        fx.engine.release(id).unwrap();
        fx.finish();
    }
}

/// A save of a Page waits for another writer of the database, as every change.
#[test]
fn a_page_is_saved_once_another_writer_is_done() {
    let fx = Fixture::new(&[]);
    shelve(&fx.db);
    let other = fx.db.conn();
    other.execute_batch("BEGIN IMMEDIATE; UPDATE notes SET content = 'theirs' WHERE id = 22").unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        assert_eq!(told(&fx.run(&json!({ "operation": "update_page", "page": 22, "content": "ours" }))), ("committed", None));
    });
    // The other's text is the revision kept: the save read it after its commit.
    assert_eq!(fx.db.text("SELECT content FROM note_revisions").as_deref(), Some("theirs"));
    fx.finish();
}

/// The canonical encodings of the outgoing adapters and the fingerprints of
/// the service of the commit before Stage 0A, computed there.
#[test]
fn page_creations_are_fingerprinted_as_the_application_did() {
    let keys = crate::authentication::security::Security::derive_uncovered(crate::authentication::service_tests::PEPPER).unwrap();
    let page = |title: &str, content: &str, projects: &[i64], assets: &[i64]| Intent::Page {
        title: title.to_owned(),
        content: content.to_owned(),
        projects: projects.to_vec(),
        assets: assets.to_vec(),
    };
    let note = |book, chapter, title: &str, content: &str, assets: &[i64]| Intent::ProjectNote {
        book,
        chapter,
        title: title.to_owned(),
        content: content.to_owned(),
        assets: assets.to_vec(),
    };
    for (operation_type, scope, intent, canonical, fingerprint) in [
        (creation::PAGE_CREATE, "book:7", page("Atlas", "", &[], &[]), "AAAACXBsYWNlbWVudAAAAAFzAAAABGJvb2sAAAAIcGFyZW50SWQAAAABaQAAAAE3AAAABXRpdGxlAAAAAXMAAAAFQXRsYXMAAAAHY29udGVudAAAAAFzAAAAAAAAAApwcm9qZWN0SWRzAAAAAXUAAAAAAAAACGFzc2V0SWRzAAAAAXUAAAAA", "6f1e66f962d1738d3658c394d38d8dd1b81fd5ffec55cc054f2744ef277f2ba5"),
        (creation::PAGE_CREATE, "book:7", page(" Atlas ", "# A\r\n\r\n\u{201c}\u{e9}\u{201d} \u{1f984}\n", &[9, 10], &[3, 20, 100]), "AAAACXBsYWNlbWVudAAAAAFzAAAABGJvb2sAAAAIcGFyZW50SWQAAAABaQAAAAE3AAAABXRpdGxlAAAAAXMAAAAHIEF0bGFzIAAAAAdjb250ZW50AAAAAXMAAAAVIyBBDQoNCuKAnMOp4oCdIPCfpoQKAAAACnByb2plY3RJZHMAAAABdQAAAAsAAAACMTAAAAABOQAAAAhhc3NldElkcwAAAAF1AAAAEgAAAAMxMDAAAAACMjAAAAABMw==", "813f026f529861687a32255c5df791c89f6da4350ad4692a8afd2178617edea0"),
        (creation::PAGE_CREATE, "chapter:7", page("Atlas", "", &[], &[]), "AAAACXBsYWNlbWVudAAAAAFzAAAAB2NoYXB0ZXIAAAAIcGFyZW50SWQAAAABaQAAAAE3AAAABXRpdGxlAAAAAXMAAAAFQXRsYXMAAAAHY29udGVudAAAAAFzAAAAAAAAAApwcm9qZWN0SWRzAAAAAXUAAAAAAAAACGFzc2V0SWRzAAAAAXUAAAAA", "13789d5f56f2c467bef5d3441d95ec3ff9cf075777f63b1b2d7cc09fc8705f21"),
        (creation::PROJECT_NOTE_CREATE, "project:5", note(Some(7), None, "Atlas", "", &[]), "AAAABGhvc3QAAAABaQAAAAE1AAAACXBsYWNlbWVudAAAAAFzAAAABGJvb2sAAAAGYm9va0lkAAAAAWkAAAABNwAAAAljaGFwdGVySWQAAAABbgAAAAAAAAAFdGl0bGUAAAABcwAAAAVBdGxhcwAAAAdjb250ZW50AAAAAXMAAAAAAAAACGFzc2V0SWRzAAAAAXUAAAAA", "57beafc511f087a1bfe85ba7a3e816731cd5029df6f5c202968dbedd98f9f830"),
        (creation::PROJECT_NOTE_CREATE, "project:5", note(None, Some(8), " Atlas ", "x", &[9, 10]), "AAAABGhvc3QAAAABaQAAAAE1AAAACXBsYWNlbWVudAAAAAFzAAAAB2NoYXB0ZXIAAAAGYm9va0lkAAAAAW4AAAAAAAAACWNoYXB0ZXJJZAAAAAFpAAAAATgAAAAFdGl0bGUAAAABcwAAAAcgQXRsYXMgAAAAB2NvbnRlbnQAAAABcwAAAAF4AAAACGFzc2V0SWRzAAAAAXUAAAALAAAAAjEwAAAAATk=", "b9543ec699e6e3c2ee9e6a147c9ba8482121416be7e10b6e516e4c0504fabe53"),
    ] {
        let kind = Kind::of(operation_type, scope).unwrap();
        assert_eq!(intent.canonical(kind), canonical, "{intent:?}");
        let bytes = base64::engine::general_purpose::STANDARD.decode(canonical).unwrap();
        assert_eq!(keys.canonical_fingerprint(operation_type, &bytes).unwrap().hex(), fingerprint, "{intent:?}");
    }
    for (operation_type, scope) in [
        (creation::PAGE_CREATE, "project:7"),
        (creation::PAGE_CREATE, "book:07"),
        (creation::PAGE_CREATE, "books"),
        (creation::PROJECT_NOTE_CREATE, "project:7:x"),
        (creation::PROJECT_NOTE_CREATE, "book:7"),
        ("projects.asset-category.disabled.create", "project:7"),
    ] {
        assert_eq!(Kind::of(operation_type, scope), None, "{operation_type} {scope}");
    }
}

#[test]
fn a_page_creation_is_read_only_as_the_application_sends_it() {
    let parse = |kind: Kind, scope: &str, intent: Value| {
        Request::parse(create(&"a".repeat(32), kind, scope, intent).to_string().as_bytes(), SpecificationAuthority::Unbound).map(|_| ())
    };
    let whole = json!({ "title": "a", "content": "", "projectIds": [], "assetIds": [2, 1] });
    assert!(parse(Kind::BookPage(1), "book:1", whole.clone()).is_ok());
    for (member, wrong) in [("title", json!(null)), ("content", json!(null)), ("projectIds", json!([0])), ("assetIds", json!([1, 1])), ("assetIds", json!("1"))] {
        let mut intent = whole.clone();
        intent[member] = wrong;
        assert!(parse(Kind::BookPage(1), "book:1", intent).is_err(), "{member}");
    }
    let note = |book: Value, chapter: Value| json!({ "bookId": book, "chapterId": chapter, "title": "a", "content": "", "assetIds": [] });
    assert!(parse(Kind::ProjectNote(7), "project:7", note(json!(1), json!(null))).is_ok());
    assert!(parse(Kind::ProjectNote(7), "project:7", note(json!(null), json!(null))).is_err());
}

/// The longest texts and the largest orders of Pages fit what their job
/// reserves.
#[test]
fn the_largest_pages_and_orders_of_them_fit_their_reservation() {
    let mut db = Db::new();
    shelve(&db);
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 9099)
             INSERT INTO notes (id, book_id, chapter_id, title, sort_order) SELECT i, 1, 11, 'n', i FROM n;
             INSERT INTO note_projects SELECT id, 7 FROM notes WHERE id >= 100;
             UPDATE notes SET sort_order = 0 WHERE id = 22;",
        )
        .unwrap();
    let ids: Vec<i64> = (100..9_100).collect();
    let mut within = vec![22];
    within.extend(&ids);
    let places = |chapter: &[i64], book: &[i64]| -> Vec<Value> {
        let mut places = vec![json!({ "page": 21 }), json!({ "chapter": 11 })];
        places.extend(chapter.iter().map(|id| json!({ "inner": id })));
        places.extend(book.iter().map(|id| json!({ "page": id })));
        places
    };
    let mut reversed = within.clone();
    reversed.reverse();
    let long = "\u{20ac}\n".repeat(1 << 20);
    for specification in [
        json!({ "operation": "update_page", "page": 22, "title": "\u{20ac}".repeat(200), "content": long, "projects": [9, 7], "assets": [90] }),
        json!({ "operation": "reorder_related", "project": 7, "expected": within, "notes": reversed }),
        json!({ "operation": "reorder_pages", "of": { "chapter": 11 }, "pages": reversed }),
        json!({ "operation": "reorder_hierarchy", "book": 1, "expected": places(&reversed, &[24]), "target": places(&within, &[24]) }),
        json!({ "operation": "restore_revision", "page": 22, "revision": 1 }),
        json!({ "operation": "move_page", "page": 22, "to": { "book": 1 } }),
        json!({ "operation": "delete_page", "page": 22 }),
    ] {
        let request = Request::parse(specification.to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap();
        let (applied, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::apply(&request, w)));
        assert!(applied.is_ok(), "{} {applied:?}", request.name());
        assert!(peak <= FIXED_BYTES + request.held_bytes(), "{}: {peak} of {} bytes", request.name(), FIXED_BYTES + request.held_bytes());
    }
    let intent = json!({ "title": "a", "content": long, "projectIds": [7, 9], "assetIds": [90] });
    let request = Request::parse(create(&"b".repeat(32), Kind::ChapterPage(11), "chapter:11", intent).to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap();
    let Request::Create { claims, intent, .. } = &request else { panic!("a creation") };
    let (created, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::create(w, claims, intent, &ALONE)));
    assert!(created.is_ok(), "{created:?}");
    assert!(peak <= FIXED_BYTES + request.held_bytes(), "{peak} bytes");
}

/// What is told of Books is little, whatever is saved of them.
#[test]
fn a_projects_primary_image_is_changed_one_decision_at_a_time() {
    let fx = Fixture::new(&[]);
    fx.db.conn().execute("UPDATE assets SET mime_type = 'image/png' WHERE id = 90", []).unwrap();
    let change = |operation: &str, project: i64| fx.run(&json!({ "operation": operation, "project": project, "asset": 90 }));
    let stored = "SELECT asset_id || provenance FROM project_primary_images WHERE project_id = 9";
    let selected = change("select_primary_image", 9);
    assert_eq!((told(&selected), &selected["applied"]), (("committed", None), &json!({ "changed": true, "project_id": 9 })), "{selected}");
    assert_eq!(change("select_primary_image", 9)["applied"]["changed"], json!(false));
    assert_eq!(fx.db.text(stored).as_deref(), Some("90manual"));
    for (operation, project, refusal) in [
        ("clear_primary_image", 7, "STALE_CLEAR"),
        ("select_primary_image", 7, "ASSET_NOT_FOUND"),
        ("clear_primary_image", 8, "project_archived"),
        ("select_primary_image", 6, "project_not_found"),
    ] {
        assert_eq!(told(&change(operation, project)), ("refused", Some(refusal)), "{operation} {project}");
    }
    let cleared = change("clear_primary_image", 9);
    assert_eq!((told(&cleared), &cleared["applied"]), (("committed", None), &json!({ "changed": true, "project_id": 9 })), "{cleared}");
    assert_eq!(told(&change("clear_primary_image", 9)), ("refused", Some("STALE_CLEAR")));
    assert_eq!(fx.db.text(stored), None);
}

/// A project with a missing asset of its own, one a published release has and
/// one whose path native work protects.
fn missing_from(db: &Db) {
    db.conn()
        .execute_batch(&format!(
            "INSERT INTO assets (id, project_id, relative_path, filename, is_present, missing_since)
                 VALUES (70, 7, 'gone.png', 'gone.png', 0, '2026-01-01'), (71, 7, 'out.png', 'out.png', 0, '2026-01-01'),
                        (72, 7, 'Held/x.png', 'x.png', 0, '2026-01-01'), (73, 7, 'there.png', 'there.png', 1, NULL),
                        (91, 9, 'gone.png', 'gone.png', 0, '2026-01-01');
             INSERT INTO releases (id, project_id, title, published_date) VALUES (5, 7, 'r', '2026-01-01');
             INSERT INTO release_assets (release_id, asset_id) VALUES (5, 71);
             INSERT INTO native_operations (operation_id, label, project_id, root_label, private_dir, generation, phase, created_at, updated_at)
                 VALUES ('{0}', 'test', 7, 'projects', 'd', '{GENERATION}', 'executing', 1, 1);
             INSERT INTO native_operation_items (operation_id, ordinal, effect, path, state, pending) VALUES ('{0}', 0, 'capture', 'held', 'planned', 1);",
            "c".repeat(32)
        ))
        .unwrap();
}

const RECORDS: &str = "SELECT group_concat(id) FROM (SELECT id FROM assets ORDER BY id)";

/// The removal is one decision, told with exactly which records it was of;
/// what that takes stays reserved only as long as the job's record.
#[test]
fn missing_records_are_removed_in_one_decision_told_by_id() {
    let fx = Fixture::new(&[]);
    missing_from(&fx.db);
    let remove = |project: i64| fx.run(&json!({ "operation": "remove_missing_assets", "project": project }));
    assert_eq!(told(&remove(8)), ("refused", Some("project_archived")));
    assert_eq!(told(&remove(6)), ("refused", Some("project_not_found")));
    let done = remove(7);
    let list = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    // 70 and 71, each twice, seven bits to a byte.
    let expected = json!({ "removed": { "count": 1, "ids": list(&[0x8c, 1]) }, "published": { "count": 1, "ids": list(&[0x8e, 1]) } });
    assert_eq!((told(&done), &done["applied"]), (("committed", None), &expected), "{done}");
    assert_eq!(fx.db.text(RECORDS).as_deref(), Some("71,72,73,90,91"));
    let again = remove(7);
    assert_eq!(again["applied"]["removed"], json!({ "count": 0, "ids": "" }), "{again}");
    let told_bytes = |ids: [&str; 2]| {
        let list = |ids: &str| missing::Listed { count: 0, ids: Some(ids.to_owned()) };
        missing::Removed { removed: list(ids[0]), published: list(ids[1]) }.told_bytes()
    };
    fx.finish_telling(told_bytes(["1234", "1234"]) + told_bytes(["", "1234"]));
}

/// What an interrupted or refused transaction left is told as it is, and
/// nothing is removed twice or in part.
#[test]
fn a_removal_that_fails_removed_nothing_and_one_unconfirmed_says_so() {
    let fx = Fixture::new(&[]);
    missing_from(&fx.db);
    fx.db.conn().execute_batch("CREATE TRIGGER kept BEFORE DELETE ON assets BEGIN SELECT RAISE(ABORT, 'injected'); END").unwrap();
    let failed = fx.run(&json!({ "operation": "remove_missing_assets", "project": 7 }));
    assert_eq!((told(&failed), &failed["applied"]), (("failed", None), &Value::Null), "{failed}");
    assert_eq!(fx.db.text(RECORDS).as_deref(), Some("70,71,72,73,90,91"));
    fx.finish();

    // The first transaction only measures.
    let fx = Fixture::new(&[false, true]);
    missing_from(&fx.db);
    let uncertain = fx.run(&json!({ "operation": "remove_missing_assets", "project": 7 }));
    assert_eq!((told(&uncertain), &uncertain["applied"]), (("uncertain", None), &Value::Null), "{uncertain}");
    assert_eq!(fx.db.text(RECORDS).as_deref(), Some("71,72,73,90,91"));
    fx.finish();
}

/// It waits for another writer and removes what is missing then, and nothing
/// from a database another has taken the place of.
#[test]
fn a_removal_decides_once_another_writer_is_done_and_for_its_own_generation() {
    let fx = Fixture::new(&[]);
    missing_from(&fx.db);
    let other = fx.db.conn();
    other.execute_batch("BEGIN IMMEDIATE; UPDATE assets SET is_present = 1 WHERE id = 70; UPDATE assets SET is_present = 0 WHERE id = 73").unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            other.execute_batch("COMMIT").unwrap();
        });
        let done = fx.run(&json!({ "operation": "remove_missing_assets", "project": 7 }));
        assert_eq!(done["applied"]["removed"]["count"], json!(1), "{done}");
    });
    assert_eq!(fx.db.text(RECORDS).as_deref(), Some("70,71,72,90,91"));

    fx.db.conn().execute("UPDATE app_meta SET value = ?1 WHERE value = ?2", ["b".repeat(32), GENERATION.to_owned()]).unwrap();
    let outcome = fx.run(&json!({ "operation": "remove_missing_assets", "project": 9 }));
    assert_eq!(told(&outcome), ("failed", None), "{outcome}");
    assert_eq!(fx.db.text(RECORDS).as_deref(), Some("70,71,72,90,91"));
}

#[test]
fn a_change_of_a_primary_image_names_a_project_and_an_asset() {
    for operation in ["select_primary_image", "clear_primary_image"] {
        for members in [json!({}), json!({ "project": 9 }), json!({ "asset": 90 }), json!({ "project": 0, "asset": 90 }), json!({ "project": 9, "asset": "90" }), json!({ "project": 9, "asset": 1.5 })] {
            let mut specification = members;
            specification["operation"] = operation.into();
            assert!(Request::parse(specification.to_string().as_bytes(), SpecificationAuthority::Unbound).is_err(), "{specification}");
        }
    }
}

#[test]
fn a_removal_of_missing_records_names_a_project() {
    for members in [json!({}), json!({ "project": 0 }), json!({ "project": "7" }), json!({ "project": null })] {
        let mut specification = members;
        specification["operation"] = "remove_missing_assets".into();
        assert!(Request::parse(specification.to_string().as_bytes(), SpecificationAuthority::Unbound).is_err(), "{specification}");
    }
}

#[test]
fn previews_and_covers_are_changed_one_decision_at_a_time() {
    let fx = Fixture::new(&[]);
    shelve(&fx.db);
    fx.db.conn().execute("UPDATE assets SET mime_type = 'image/png' WHERE id = 90", []).unwrap();
    let previews = |pages: Value| json!({ "mode": "selected", "random_count": 3, "pages": pages });
    let replaced = fx.run(&json!({ "operation": "replace_previews", "book": 1, "previews": previews(json!([24, 21, 24])) }));
    assert_eq!((told(&replaced), &replaced["applied"]), (("committed", None), &json!({})), "{replaced}");
    let pages = "SELECT group_concat(page_id) FROM book_page_preview_pages";
    assert_eq!(fx.db.text(pages).as_deref(), Some("21,24"));
    let wrong = json!({ "mode": 1, "random_count": 2.5, "pages": [0] });
    let refused = fx.run(&json!({ "operation": "replace_previews", "book": 1, "previews": wrong }));
    assert_eq!((told(&refused), refused["fields"].as_object().unwrap().len()), (("refused", Some("BOOK_PREVIEW_INVALID")), 3));

    let defaults = |navigation: &str, pages: Value| json!({ "operation": "save_book_defaults", "book": 1, "navigation": navigation, "previews": previews(pages) });
    let navigation = "SELECT value FROM app_meta WHERE key = 'page_defaults.book_detail.navigation'";
    assert_eq!(told(&fx.run(&defaults("expanded", json!([22])))), ("committed", None));
    assert_eq!(told(&fx.run(&defaults("collapsed", json!([22, 99])))), ("refused", Some("PAGE_NOT_IN_BOOK")));
    assert_eq!((fx.db.text(navigation).as_deref(), fx.db.text(pages).as_deref()), (Some("expanded"), Some("22")));

    let selected = fx.run(&json!({ "operation": "select_cover", "book": 1, "asset": 90 }));
    assert_eq!(selected["applied"], json!({ "changed": true, "project_id": 9 }), "{selected}");
    let clear = |expected: Value| json!({ "operation": "clear_cover", "book": 1, "expected": expected });
    assert_eq!(told(&fx.run(&json!({ "operation": "select_cover", "book": 1, "asset": 90, "expected": null }))), ("refused", Some("STALE_SOURCE")));
    assert_eq!(told(&fx.run(&clear(json!({ "managed": "90" })))), ("refused", Some("STALE_CLEAR")));
    assert_eq!(fx.run(&clear(json!({ "asset": 90 })))["applied"]["changed"], true);
    assert_eq!(fx.run(&clear(json!(null)))["applied"]["changed"], false);
    fx.finish();
}

/// Neither can be told from another's, so a lost confirmation is reported as
/// it is and the change is not made again.
#[test]
fn an_import_whose_confirmation_was_lost_is_uncertain_and_not_repeated() {
    let fx = Fixture::new(&[true]);
    let outcome = fx.run(&json!({ "operation": "import_books", "books": [transfer::book("Atlas", vec![])] }));
    assert_eq!((told(&outcome), &outcome["applied"]), (("uncertain", None), &Value::Null), "{outcome}");
    assert_eq!(fx.db.text("SELECT group_concat(title) FROM books").as_deref(), Some("Atlas"));
    fx.finish();
}

/// An import waits for another writer, and finds what that one wrote.
#[test]
fn an_import_is_made_once_another_writer_is_done() {
    let fx = Fixture::new(&[]);
    let specification = json!({ "operation": "import_books", "books": [transfer::book("Atlas", vec![])] });
    let told_bytes = Import::of(specification.to_string().as_bytes()).unwrap().told_bytes();
    let other = fx.db.conn();
    other.execute_batch("BEGIN IMMEDIATE; INSERT INTO books (title, sort_order) VALUES ('Atlas', 4)").unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        let outcome = fx.run(&specification);
        assert_eq!(outcome["applied"], json!({ "books": [[2, 1, null, null]], "unresolved": "" }), "{outcome}");
    });
    fx.finish_telling(told_bytes);
}

/// No import is made into a database another has taken the place of.
#[test]
fn an_import_ends_with_the_generation_it_was_accepted_under() {
    let fx = Fixture::new(&[]);
    fx.db.conn().execute("UPDATE app_meta SET value = ?1 WHERE value = ?2", ["b".repeat(32), GENERATION.to_owned()]).unwrap();
    let outcome = fx.run(&json!({ "operation": "import_books", "books": [transfer::book("Atlas", vec![])] }));
    assert_eq!(told(&outcome), ("failed", None), "{outcome}");
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM books"), 0);
    fx.finish();
}

const MANIFEST_BYTES: usize = 8 << 20;

/// What the archive's manifest takes for a plan with these many of the
/// shortest associations, texts and records is at most `MANIFEST_BYTES`.
fn worst_plans() -> Vec<(&'static str, Vec<Value>)> {
    let slugs: Vec<String> = (0..100_000).map(|at| format!("{at:x}")).collect();
    let slugs: Vec<&str> = slugs.iter().map(String::as_str).collect();
    let text = |unit: &str| unit.repeat(MANIFEST_BYTES / serde_json::to_string(unit).unwrap().len().saturating_sub(2).max(1));
    let one = |content: &str| vec![transfer::book("a", vec![transfer::page("a", content, &[], &[], vec![])])];
    let assets: Vec<[&str; 2]> = slugs[..50_000].iter().map(|path| ["q", *path]).collect();
    vec![
        ("100,000 projects of one Page", vec![transfer::book("a", vec![transfer::page("a", "", &slugs, &[], vec![])])]),
        ("190,000 projects of two revisions", vec![transfer::book("a", vec![transfer::page("a", "", &[], &[], vec![
            transfer::revision("", &slugs[..95_000], &[]), transfer::revision("", &slugs[..95_000], &[]),
        ])])]),
        ("50,000 assets", vec![transfer::book("a", vec![transfer::page("a", "", &[], &assets, vec![])])]),
        ("one text", one(&text("x"))),
        ("one text of escapes", one(&text("\n"))),
        ("one text of other characters", one(&text("\u{1f984}"))),
        ("30,000 Pages", vec![transfer::book("a", (0..30_000).map(|_| transfer::page("a", "", &[], &[], vec![])).collect())]),
        ("40,000 revisions", vec![transfer::book("a", vec![transfer::page("a", "", &[], &[], (0..40_000).map(|_| transfer::revision("", &[], &[])).collect())])]),
        ("256 Books of one title", (0..256).map(|_| transfer::book(&"\u{20ac}".repeat(200), vec![])).collect()),
    ]
}

/// Every import an archive of the largest size can ask for holds no more than
/// its job reserved, here and in SQLite, and less than a third of what
/// ordinary work may; what it tells fits one reply and what is kept for it.
#[test]
fn the_largest_imports_fit_their_reservation_and_one_reply() {
    let alone = std::env::args().any(|argument| argument.contains("the_largest_imports_fit"));
    let sqlite = |reset: i32| {
        // SAFETY: SQLite's process-wide memory statistics, safe at any time.
        unsafe { (rusqlite::ffi::sqlite3_memory_used(), rusqlite::ffi::sqlite3_memory_highwater(reset)) }
    };
    for (what, books) in worst_plans() {
        let mut db = Db::new();
        let text = json!({ "operation": "import_books", "books": books }).to_string().into_bytes();
        drop(books);
        let bytes = text.len() as u64;
        let (request, decoding) = crate::allocations::measure_charged(|| Request::parse(&text, SpecificationAuthority::Unbound));
        let mut request = request.unwrap();
        assert!(bytes + decoding <= crate::specification::archive_claim(text.len()), "{what}: {decoding} decoding {bytes}");
        let Request::ImportBooks(import) = &mut request else { panic!("an import") };
        import.keep(text);
        let told_bytes = import.told_bytes();
        let reserved = FIXED_BYTES + request.held_bytes();
        let used = sqlite(1).0;
        let (applied, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::apply(&request, w)));
        let high = (sqlite(0).1 - used).unsigned_abs();
        let Applied::Imported(Received { imported, .. }) = applied.unwrap() else { panic!("an import") };
        let kept = imported.unresolved.capacity() + imported.books.capacity() * size_of::<crate::persistence::transfer::Created>();
        let mut outcome = Outcome::new("import_books");
        outcome.applied = Some(Applied::Imported(Received { imported, coverage: None }));
        let retained = Retained(Arc::new(outcome));
        let (summary, telling) = crate::allocations::measure_charged(|| summary(&retained).unwrap());
        let reply = summary.to_string().len();
        println!("{what}: plan {bytes}, decoding {decoding}, here {peak}, SQLite {high}, reserved {reserved}, told {reply} of {told_bytes}");
        assert!(bytes + peak <= reserved, "{what}: {bytes} and {peak} of {reserved}");
        assert!(!alone || bytes + peak + high <= reserved + SQLITE_CACHE_BYTES, "{what}: {bytes}, {peak} and {high} of {reserved}");
        assert!(reserved < 382_664_196 / 3, "{what}: {reserved}");
        assert!(kept as u64 + telling <= told_bytes, "{what}: {kept} and {telling} of {told_bytes}");
        assert!(reply < crate::protocol::MAX_MESSAGE_BYTES - 2048, "{what}: {reply}");
    }
}

/// The page cache of a connection and what its open statements take, which
/// every transaction has whatever it writes.
const SQLITE_CACHE_BYTES: u64 = 4 << 20;

/// The longest telling there is: every Book there may be, each with the
/// largest ids, and a bit for each association there may be.
#[test]
fn the_longest_outcome_of_an_import_fits_one_reply() {
    use crate::persistence::transfer::{ASSOCIATIONS, BOOKS, Created};
    let longest = MAX_SAFE_INTEGER;
    let imported = Imported {
        books: vec![Created { id: longest, suffix: longest, chapter: Some(longest), page: Some(longest) }; BOOKS],
        unresolved: base64::engine::general_purpose::STANDARD.encode(vec![0xff; ASSOCIATIONS.div_ceil(8)]),
    };
    let mut outcome = Outcome::new("import_books");
    outcome.outcome = "committed";
    outcome.applied = Some(Applied::Imported(Received { imported, coverage: None }));
    let told = summary(&Retained(Arc::new(outcome))).unwrap().to_string().len();
    println!("the longest outcome is {told} bytes");
    assert!(told + 2048 < crate::protocol::MAX_MESSAGE_BYTES, "{told}");
}

/// What an import tells keeps its own reservation for as long as its record
/// is there, and nothing else waits for either meanwhile.
#[test]
fn what_an_import_tells_stays_reserved_as_long_as_its_record() {
    let fx = Fixture::on(production_engine(), &[]);
    let slugs: Vec<String> = (0..100_000).map(|at| if at == 70_001 { "q".to_owned() } else { format!("{at:x}") }).collect();
    let slugs: Vec<&str> = slugs.iter().map(String::as_str).collect();
    let page = transfer::page("a", "", &slugs, &[], vec![]);
    let text = json!({ "operation": "import_books", "books": [transfer::book("Atlas", vec![page])] }).to_string().into_bytes();
    let told_bytes = Import::of(&text).unwrap().told_bytes();
    let work = Work::Continuation(Box::new(Changing::new(Arc::clone(&fx.composition))));
    fx.submissions.set(1);
    let id = fx.engine.submit_gated(1, GRANT, work).unwrap().id;
    let token = waiting_token(&fx.engine, id);
    fx.engine.proceed(id, &token, Some(Declared { bytes: text.len(), paths: 0 }), 0, &text, true).unwrap();
    assert_eq!(told(&fx.run(&json!({ "operation": "ensure_tag", "name": "Meanwhile" }))), ("committed", None));
    let settled = terminal(&fx.engine, id);
    drop(text);
    let outcome = summary(settled.result.as_ref().unwrap()).unwrap()[KIND].clone();
    assert_eq!(outcome["applied"]["books"], json!([[1, 0, null, 1]]), "{}", outcome["failure"]);
    let bits = base64::engine::general_purpose::STANDARD.decode(outcome["applied"]["unresolved"].as_str().unwrap()).unwrap();
    assert_eq!((bits.len(), bits.iter().map(|byte| byte.count_zeros()).sum::<u32>(), bits[70_001 / 8] >> (70_001 % 8) & 1), (12_500, 2, 0));
    // The project `a`, as the tenth is named, and `q`.
    assert_eq!(fx.db.text("SELECT group_concat(project_id) FROM (SELECT project_id FROM note_projects ORDER BY 1)").as_deref(), Some("8,9"));
    let mut held = Need::default();
    for _ in 0..200 {
        held = fx.engine.resources().in_use(Resource::Structures);
        if held.bytes == told_bytes {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(held, Need::new(0, told_bytes));
    drop(settled);
    fx.engine.release(id).unwrap();
    // Every record there may be tells as much, and they leave most of what
    // ordinary work may hold.
    let records = Limits::production().retained_terminal as u64;
    assert!(records * 2 * told_bytes < 382_664_196 / 10, "{told_bytes}");
    for _ in 0..records {
        fx.run(&json!({ "operation": "ensure_tag", "name": "Meanwhile" }));
    }
    fx.finish();
}

/// Each payload as the outgoing application canonicalized it
/// (`encodeFingerprintFields` of its own adapters), with what the Web sends of
/// it: the fingerprint a release, a signature or a preparation was accepted
/// with before stays the one it is compared with.
#[test]
fn the_payloads_of_releases_signatures_and_preparations_are_the_applications_own() {
    let mut seen = std::collections::BTreeSet::new();
    for line in include_str!("release_payloads.txt").lines() {
        let vector: Value = serde_json::from_str(line).unwrap();
        let text = |name: &str| vector[name].as_str().unwrap();
        let kind = Kind::of(text("type"), text("scope")).unwrap();
        assert_eq!((kind.operation_type(), &*kind.scope()), (text("type"), text("scope")));
        let mut specification = create(&"a".repeat(32), kind, text("scope"), vector["intent"].clone());
        if !vector["delivery"].is_null() {
            specification["delivery"] = vector["delivery"].clone();
        }
        let request = Request::parse(specification.to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap_or_else(|e| panic!("{e}: {line}"));
        let Request::Create { intent, .. } = &request else { panic!("a creation") };
        assert_eq!(intent.canonical(kind), text("canonical"), "{line}");
        seen.insert(kind.operation_type());
    }
    assert_eq!(seen.len(), 6);
}

/// What differs with each delivery is no part of what is compared.
#[test]
fn a_delivery_is_no_part_of_the_payload() {
    let id = "a".repeat(32);
    let launched = |mark: &str| deliver(&id, Kind::Reissue(5), json!({ "sessionId": "s" }), json!({ "intentHash": mark.repeat(64), "expiresAt": "2099-01-01 00:00:00" }));
    let canonical = |specification: Value| match Request::parse(specification.to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap() {
        Request::Create { intent, .. } => intent.canonical(Kind::Reissue(5)),
        _ => panic!("a creation"),
    };
    assert_eq!(canonical(launched("a")), canonical(launched("b")));
    for wrong in [
        create(&id, Kind::Reissue(5), "releases/5/social-prep", json!({ "sessionId": "s" })),
        deliver(&id, Kind::Reissue(5), json!({ "sessionId": "s" }), json!({ "intentHash": "raw", "expiresAt": "2099-01-01 00:00:00" })),
        deliver(&id, Kind::Tag, json!({ "name": "x" }), json!({})),
        deliver(&id, Kind::CategoryRelease { project: 7, category: 4 }, json!({}), json!({ "plannedDate": "2026-01-01" })),
        create(&id, Kind::AssetsRelease(7), "project:7", json!({
            "projectId": 8, "title": "", "description": "", "notes": "", "noSetReleaseDate": false, "plannedDate": null, "plannedTime": null,
            "patreonUrl": null, "platforms": null, "assetIds": [],
        })),
    ] {
        assert!(Request::parse(wrong.to_string().as_bytes(), SpecificationAuthority::Unbound).is_err(), "{wrong}");
    }
}

fn published(db: &Db) {
    db.conn()
        .execute_batch(
            "INSERT INTO releases (id, project_id, title, published_date) VALUES (5, 7, 'r', '2026-01-01');
             INSERT INTO release_social_platforms (release_id, platform) VALUES (5, 'x');
             INSERT INTO app_meta (key, value) VALUES ('social_prep.enabled', '1'), ('social_prep.platforms', 'x') ON CONFLICT(key) DO UPDATE SET value = excluded.value;",
        )
        .unwrap();
}

/// Through the whole job: the receipt, its identity row and what it made are
/// one, and a second delivery with another launch finds the first's.
#[test]
fn a_preparation_is_committed_once_and_replayed_without_its_launch() {
    let fx = Fixture::new(&[]);
    published(&fx.db);
    let (id, kind) = ("a".repeat(32), Kind::Activation(5));
    fx.db.issue(&id, OWNER, kind, GENERATION, DAY_MS);
    let launched = |mark: &str| deliver(&id, kind, json!({ "platforms": null, "reprepare": false }), json!({ "intentHash": mark.repeat(64), "expiresAt": "2099-01-01 00:00:00" }));
    let first = fx.run(&launched("a"));
    let entity = &first["keyed"]["result"]["entity"];
    assert_eq!((&first["keyed"]["disposition"], &first["keyed"]["replayed"], &entity["platforms"]), (&json!("committed"), &json!(false), &json!(["x"])), "{first}");
    let again = fx.run(&launched("b"));
    assert_eq!((&again["keyed"]["replayed"], &again["keyed"]["result"]["entity"]["session_id"]), (&json!(true), &entity["session_id"]), "{again}");
    for told in [&first, &again] {
        assert!(!told.to_string().contains(&"a".repeat(64)) && !told.to_string().contains(&"b".repeat(64)), "no digest is told");
    }
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM social_prep_sessions"), 1);
    assert_eq!(
        fx.db.text("SELECT result_refs FROM creation_operations"),
        Some(format!(r#"[{{"kind":"social_prep_attempt","id":1,"key":"{id}"}}]"#))
    );
    // Refused, nothing but the receipt is written.
    let other = "b".repeat(32);
    fx.db.issue(&other, OWNER, kind, GENERATION, DAY_MS);
    let refused = fx.run(&deliver(&other, kind, json!({ "platforms": null, "reprepare": false }), json!({ "intentHash": "c".repeat(64), "expiresAt": "2099-01-01 00:00:00" })));
    assert_eq!((&refused["keyed"]["disposition"], &refused["keyed"]["outcome_code"]), (&json!("rejected"), &json!("ATTEMPT_IN_PROGRESS")), "{refused}");
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM social_prep_sessions"), 1);
    fx.finish();
}

#[test]
fn a_signature_is_added_with_a_key_and_without() {
    let fx = Fixture::new(&[]);
    let (id, kind) = ("a".repeat(32), Kind::Signature);
    fx.db.issue(&id, OWNER, kind, GENERATION, DAY_MS);
    let keyed = create(&id, kind, "release-signatures", json!({ "name": " One ", "body": "b" }));
    let first = fx.run(&keyed);
    let made = first["keyed"]["result"]["entity"].clone();
    assert_eq!((&made["name"], &made["body"]), (&json!("One"), &json!("b")), "{first}");
    assert_eq!(fx.run(&keyed)["keyed"]["result"]["entity"], made);
    let add = json!({ "operation": "change_signatures", "change": "add", "name": "Two", "body": "" });
    assert_eq!(told(&fx.run(&add)), ("committed", None));
    let wrong = fx.run(&json!({ "operation": "change_signatures", "change": "add", "name": "", "body": "" }));
    assert_eq!((told(&wrong), &wrong["fields"]["name"]), (("refused", Some("SIGNATURE_INVALID")), &json!("Name must be 1 to 100 characters.")));
    assert_eq!(fx.db.number("SELECT json_array_length(value, '$.entries') FROM app_meta WHERE key = 'releases.description_signatures'"), 2);
    // Deleted, the original result is gone and is not made again.
    let delete = json!({ "operation": "change_signatures", "change": "delete", "signature": made["id"] });
    assert_eq!(told(&fx.run(&delete)), ("committed", None));
    assert_eq!(fx.run(&keyed)["keyed"]["result"], json!({ "state": "deleted" }));
    // An invalid document fails the change and is left as it is.
    fx.db.conn().execute_batch("UPDATE app_meta SET value = '{}' WHERE key = 'releases.description_signatures'").unwrap();
    assert_eq!(told(&fx.run(&add)), ("failed", None));
    assert_eq!(fx.db.text("SELECT value FROM app_meta WHERE key = 'releases.description_signatures'").as_deref(), Some("{}"));
    fx.finish();
}

/// The longest texts and the largest selections fit what their job reserves.
#[test]
fn the_largest_releases_fit_their_reservation() {
    let mut db = Db::new();
    db.conn()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 9000)
             INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type) SELECT i, 7, 'f' || i, 'f' || i, 'png', 'image/png' FROM n;
             INSERT INTO releases (id, project_id, title) VALUES (5, 7, 'r'), (6, 7, 's');
             INSERT INTO release_assets (release_id, asset_id, sort_order) SELECT 6, id, id FROM assets WHERE project_id = 7;",
        )
        .unwrap();
    let ids: Vec<i64> = (1000..=9000).rev().collect();
    let (title, words, notes) = ("\u{20ac}".repeat(200), "\u{20ac}".repeat(4000), "\u{20ac}".repeat(10_000));
    let members: Vec<Value> = ids.iter().map(|id| json!({ "asset": id, "role": "preview", "order": 3 })).collect();
    let requests = [
        json!({ "operation": "update_release", "release": 5, "title": title, "description": words, "notes": notes, "link": format!("https://a.example/{}", "x".repeat(4000)) }),
        json!({ "operation": "update_release", "release": 5, "title": title, "expected_link": null }),
        json!({ "operation": "select_release_assets", "release": 5, "assets": members, "membership": true }),
        json!({ "operation": "select_release_assets", "release": 5, "assets": members, "membership": false }),
        json!({ "operation": "select_release_assets", "release": 6, "assets": [], "membership": true }),
        json!({ "operation": "add_release_assets", "release": 6, "assets": ids, "once": false }),
        json!({ "operation": "publish_release", "release": 5, "date": "2026-01-01", "project_status": "tbd" }),
        json!({ "operation": "delete_release", "release": 6 }),
    ];
    for specification in requests {
        let request = Request::parse(specification.to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap();
        let (applied, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::apply(&request, w)));
        let reserved = FIXED_BYTES + request.held_bytes();
        assert!(peak <= reserved, "{}: {peak} of {reserved} bytes, {applied:?}", request.name());
        if let Ok(applied) = applied {
            assert!(applied_json(&applied).to_string().len() < 8 * 1024, "{}", request.name());
        }
    }
    let draft = json!({
        "projectId": 7, "title": title, "description": words, "notes": notes, "noSetReleaseDate": false, "plannedDate": "2026-01-01", "plannedTime": null,
        "patreonUrl": null, "platforms": null, "assetIds": ids,
    });
    let request = Request::parse(create(&"a".repeat(32), Kind::AssetsRelease(7), "project:7", draft).to_string().as_bytes(), SpecificationAuthority::Unbound).unwrap();
    let Request::Create { claims, intent, .. } = &request else { panic!("a creation") };
    let (created, peak) = crate::allocations::measure_charged(|| db.write(|w| Changing::create(w, claims, intent, &ALONE)));
    created.unwrap();
    assert!(peak <= FIXED_BYTES + request.held_bytes(), "{peak} bytes");
}

#[test]
fn a_release_change_waits_for_another_writer_and_a_replaced_database_refuses_it() {
    let fx = Fixture::new(&[]);
    fx.db.conn().execute_batch("INSERT INTO releases (id, project_id, title, planned_date) VALUES (5, 7, 'r', '2026-05-01')").unwrap();
    let schedule = json!({ "operation": "schedule_release", "release": 5, "date": "2026-06-01", "expected_date": "2026-05-01", "expected_time": null });
    let other = fx.db.conn();
    other.execute_batch("BEGIN IMMEDIATE; UPDATE releases SET planned_date = '2026-05-02' WHERE id = 5").unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        // Decided against what the other writer left: it is another schedule.
        let outcome = fx.run(&schedule);
        assert_eq!((told(&outcome), &outcome["fields"]["plannedDate"]), (("refused", Some("SCHEDULE_CONFLICT")), &json!("2026-05-02")), "{outcome}");
    });
    fx.db.conn().execute("UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'", ["9".repeat(32)]).unwrap();
    assert_eq!(told(&fx.run(&json!({ "operation": "delete_release", "release": 5 }))), ("failed", None));
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM releases"), 1);
    fx.finish();
}
