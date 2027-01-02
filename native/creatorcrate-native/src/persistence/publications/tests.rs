use super::*;
use crate::persistence::creation::tests::Db;
use crate::persistence::tests::GENERATION;

pub(crate) const ROOT: &str = "projects";
pub(crate) const REVISION: &str = "0123456789abcdef";

pub(crate) fn directory(random: &str) -> String {
    format!("r-{REVISION}-{random}")
}

/// A complete publication of asset `asset` of project 9 in `directory`.
pub(crate) fn publication(asset: i64, directory: &str) -> Value {
    json!({
        "project_id": 9, "asset_id": asset, "directory_name": directory, "revision": REVISION, "generated_at": "2027-01-01T00:00:00.000Z",
        "cache_schema_version": 1, "derivative_config_version": 2, "source_relative_path": "a.png", "source_size_bytes": 10,
        "source_mtime": "2026-01-01T00:00:00.000Z", "source_generation": 3, "source_input_fingerprint": "ab".repeat(32),
        "policy_fingerprint": "0".repeat(16), "animated": true, "frame_count": 4, "source_preview_quality": "merged",
        "generation_identity_version": 1,
        "derivatives": {
            "thumbnail": { "format": "webp", "width": 10, "height": 20, "size_bytes": 30, "generation_identity": "1".repeat(16) },
            "preview": { "format": "png", "width": 40, "height": 50, "size_bytes": 0, "generation_identity": "2".repeat(16) },
        },
    })
}

pub(crate) fn candidate(asset: i64, directory: &str) -> Value {
    json!({
        "project_id": 9, "asset_id": asset, "candidate_directory_name": directory, "staging_directory_name": "tmp-abcdef",
        "expected_revision": REVISION, "previous_directory_name": null,
    })
}

pub(super) fn parsed(value: &Value) -> Result<Publication, Invalid> {
    Publication::parse(Node::root(value.to_string().as_bytes()))
}

fn intended(value: &Value) -> Result<Candidate, Invalid> {
    Candidate::parse(Node::root(value.to_string().as_bytes()))
}

/// Assets 91 to 93 of project 9 beside 90 (`a.png`).
pub(super) fn database() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, is_present) VALUES
                 (91, 9, 'Art/Σ/b.png', 'b.png', 'png', 1, '2026-01-01', 1), (92, 9, 'art2/b.png', 'b.png', 'png', 1, '2026-01-01', 1),
                 (93, 7, 'a.png', 'a.png', 'png', 1, '2026-01-01', 1);",
        )
        .unwrap();
    db
}

/// An unsettled operation of `project` whose one item protects `path` and
/// `source`.
pub(crate) fn protect(conn: &Connection, project: i64, root: &str, path: &str, source: Option<&str>) {
    conn.execute_batch("DELETE FROM native_operation_items; DELETE FROM native_operations;").unwrap();
    conn.execute(
        "INSERT INTO native_operations (operation_id, label, project_id, root_label, private_dir, generation, phase, created_at, updated_at)
         VALUES (?1, 'test', ?2, ?3, 'd', ?4, 'executing', 1, 1)",
        params!["1".repeat(32), project, root, "f".repeat(32)],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO native_operation_items (operation_id, ordinal, effect, path, source_path, state, pending) VALUES (?1, 0, 'move', ?2, ?3, 'planned', 1)",
        params!["1".repeat(32), path, source],
    )
    .unwrap();
}

fn settle(conn: &Connection) {
    conn.execute("UPDATE native_operation_items SET pending = 0", []).unwrap();
}

pub(super) fn acquire(db: &mut Db, asset: i64, directory: &str, id: &str) -> Decided<Option<Value>> {
    let candidate = intended(&candidate(asset, directory)).unwrap();
    db.write(|w| w.acquire_publication_intent(&candidate, id, ROOT))
}

fn finalize(db: &mut Db, id: &str, value: &Value) -> Decided<bool> {
    let publication = parsed(value).unwrap();
    db.write(|w| w.finalize_publication(id, &publication, ROOT))
}

fn install(db: &mut Db, value: &Value) -> Decided<Installed> {
    let publication = parsed(value).unwrap();
    db.write(|w| w.install_publication(&publication, ROOT))
}

fn committed(db: &Db, project: i64, asset: i64) -> Option<Value> {
    db.store.generated_publication(project, asset).unwrap().unwrap().map(|publication| publication.told())
}

pub(super) fn rows(db: &Db) -> (i64, i64, i64) {
    let count = |table: &str| db.number(&format!("SELECT COUNT(*) FROM generated_image_{table}"));
    (count("publications"), count("derivatives"), count("publication_intents"))
}

#[test]
fn a_publication_says_exactly_what_one_is() {
    let whole = publication(90, &directory("aaaaaaaa"));
    assert_eq!(parsed(&whole).unwrap().told(), whole);
    let wrong: [(&str, Value); 24] = [
        ("project_id", json!(0)), ("asset_id", json!(1.5)), ("asset_id", json!("90")), ("asset_id", json!(1_i64 << 53)),
        ("revision", json!("0123456789ABCDEF")), ("directory_name", json!("r-0123456789abcdee-aaaaaaaa")), ("directory_name", json!("../x")),
        ("directory_name", json!(format!("/{}", directory("aaaaaaaa")))), ("directory_name", json!(directory("aaaaa"))), ("generated_at", json!("")),
        ("cache_schema_version", json!(0)), ("derivative_config_version", json!(null)), ("source_relative_path", json!("")), ("source_size_bytes", json!(-1)),
        ("source_mtime", json!(5)), ("source_generation", json!(-1)), ("source_input_fingerprint", json!("ab")), ("policy_fingerprint", json!("g".repeat(16))),
        ("animated", json!(1)), ("frame_count", json!(0)), ("source_preview_quality", json!("best")), ("generation_identity_version", json!(null)),
        ("etag", json!("x")), ("derivatives", json!({ "thumbnail": whole["derivatives"]["thumbnail"] })),
    ];
    for (member, value) in wrong {
        let mut publication = whole.clone();
        publication[member] = value.clone();
        assert!(parsed(&publication).is_err(), "{member}: {value}");
    }
    for (member, value) in [
        ("format", json!("gif")), ("width", json!(0)), ("height", json!(0)), ("size_bytes", json!(-1)), ("generation_identity", json!(null)),
        ("generation_identity", json!("x")), ("url", json!("x")),
    ] {
        let mut publication = whole.clone();
        publication["derivatives"]["preview"][member] = value.clone();
        assert!(parsed(&publication).is_err(), "{member}: {value}");
    }
    let mut third = whole.clone();
    third["derivatives"]["poster"] = whole["derivatives"]["preview"].clone();
    assert!(parsed(&third).is_err());
}

#[test]
fn an_intent_says_exactly_what_one_is() {
    let whole = candidate(90, &directory("aaaaaaaa"));
    assert!(intended(&whole).is_ok());
    for (member, value) in [
        ("project_id", json!(0)), ("asset_id", json!(null)), ("candidate_directory_name", json!("r-0123456789abcdee-aaaaaaaa")),
        ("staging_directory_name", json!("tmp-ab")), ("staging_directory_name", json!("../tmp-abcdef")), ("expected_revision", json!("0")),
        ("previous_directory_name", json!(directory("aaaaaaaa"))), ("previous_directory_name", json!("x")), ("intent_id", json!("mine")),
    ] {
        let mut intent = whole.clone();
        intent[member] = value.clone();
        assert!(intended(&intent).is_err(), "{member}: {value}");
    }
}

#[test]
fn an_intent_is_the_assets_one_until_its_owner_clears_it() {
    let mut db = database();
    let first = acquire(&mut db, 90, &directory("aaaaaaaa"), "one").unwrap().unwrap();
    assert_eq!((&first["intent_id"], &first["candidate_directory_name"]), (&json!("one"), &json!(directory("aaaaaaaa"))));
    assert_eq!(acquire(&mut db, 90, &directory("bbbbbbbb"), "two"), Ok(None), "a competing owner is not replaced");
    assert_eq!(db.store.publication_intent(9, 90).unwrap(), Some(first));
    assert_eq!(db.store.publication_intent(7, 90).unwrap(), None);
    assert!(acquire(&mut db, 92, &directory("cccccccc"), "three").unwrap().is_some(), "another asset has its own");
    assert_eq!(acquire(&mut db, 93, &directory("dddddddd"), "four"), Err(Refusal::code(ASSET_GONE)), "another project's asset");
    let (told, more) = db.store.publication_intents(None).unwrap();
    assert_eq!((told.iter().map(|intent| intent["asset_id"].as_i64().unwrap()).collect::<Vec<_>>(), more), (vec![90, 92], false));
    assert!(!db.write(|w| w.remove_intent(9, 90, "two")));
    assert!(!db.write(|w| w.remove_intent(7, 90, "one")));
    assert!(db.write(|w| w.remove_intent(9, 90, "one")));
    assert_eq!(rows(&db), (0, 0, 1));
}

#[test]
fn intents_are_told_page_by_page_each_once() {
    let db = database();
    let conn = db.conn();
    for asset in 1_000..1_000 + 2 * INTENTS_PAGE + 3 {
        conn.execute(
            "INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, is_present)
             VALUES (?1, 9, 'x/' || ?1, 'x', 'png', 1, '2026-01-01', 1)",
            [asset],
        )
        .unwrap();
        // Made in the opposite order of their assets, several at a time.
        conn.execute(
            "INSERT INTO generated_image_publication_intents
                 (asset_id, project_id, intent_id, candidate_directory_name, staging_directory_name, expected_revision, created_at)
             VALUES (?1, 9, 'i' || ?1, ?2, 'tmp-abcdef', ?3, printf('2026-01-01 00:00:%02d', (1100 - ?1) / 10))",
            params![asset, directory("aaaaaaaa"), REVISION],
        )
        .unwrap();
    }
    let (mut seen, mut after) = (Vec::new(), None::<(String, i64)>);
    loop {
        let (page, more) = db.store.publication_intents(after.as_ref().map(|(created, asset)| (created.as_str(), *asset))).unwrap();
        assert!(page.len() as i64 <= INTENTS_PAGE && serde_json::to_vec(&page).unwrap().len() < 32 * 1024);
        seen.extend(page.iter().map(|intent| (intent["created_at"].as_str().unwrap().to_owned(), intent["asset_id"].as_i64().unwrap())));
        after = seen.last().cloned();
        if !more {
            break;
        }
    }
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!((seen.len() as i64, &seen), (2 * INTENTS_PAGE + 3, &sorted));
}

#[test]
fn a_finalization_replaces_the_whole_publication_and_resolves_its_intent() {
    let mut db = database();
    for (random, id) in [("aaaaaaaa", "one"), ("bbbbbbbb", "two")] {
        acquire(&mut db, 90, &directory(random), id).unwrap().unwrap();
        let mut whole = publication(90, &directory(random));
        whole["derivatives"]["thumbnail"]["width"] = json!(random.len() + id.len());
        assert_eq!(finalize(&mut db, id, &whole), Ok(true));
        assert_eq!(committed(&db, 9, 90), Some(whole.clone()));
        assert_eq!(rows(&db), (1, 2, 0));
        // Its intent is gone, so it is a stale owner's now.
        assert_eq!(finalize(&mut db, id, &whole), Ok(false));
    }
    assert_eq!(committed(&db, 7, 90), None, "another project's");
}

#[test]
fn what_an_older_cache_did_not_record_stays_unsaid() {
    let mut db = database();
    let mut legacy = publication(90, &directory("aaaaaaaa"));
    for member in ["source_input_fingerprint", "policy_fingerprint", "animated", "frame_count", "source_preview_quality", "generation_identity_version"] {
        legacy[member] = json!(null);
    }
    for kind in KINDS {
        legacy["derivatives"][kind]["generation_identity"] = json!(null);
    }
    let mut unsaid = legacy.clone();
    for member in ["policy_fingerprint", "animated", "frame_count", "generation_identity_version"] {
        unsaid.as_object_mut().unwrap().remove(member);
    }
    assert_eq!(install(&mut db, &unsaid), Ok(Installed::Installed));
    assert_eq!(committed(&db, 9, 90), Some(legacy));
    assert_eq!(db.number("SELECT COUNT(*) FROM generated_image_publications WHERE policy_fingerprint IS NULL AND animated IS NULL AND frame_count IS NULL"), 1);
}

#[test]
fn a_finalization_of_something_else_changes_nothing() {
    let mut db = database();
    acquire(&mut db, 90, &directory("aaaaaaaa"), "one").unwrap().unwrap();
    assert_eq!(finalize(&mut db, "two", &publication(90, &directory("aaaaaaaa"))), Ok(false), "another owner's");
    let refused = finalize(&mut db, "one", &publication(90, &directory("bbbbbbbb"))).unwrap_err();
    assert_eq!(refused.code, INVALID);
    assert_eq!(rows(&db), (0, 0, 1));
    // A write that fails half way leaves what was there.
    assert_eq!(finalize(&mut db, "one", &publication(90, &directory("aaaaaaaa"))), Ok(true));
    acquire(&mut db, 90, &directory("cccccccc"), "three").unwrap().unwrap();
    db.conn()
        .execute_batch("CREATE TRIGGER fails BEFORE INSERT ON generated_image_derivatives WHEN NEW.kind = 'preview' BEGIN SELECT RAISE(ABORT, 'no'); END")
        .unwrap();
    let next = parsed(&publication(90, &directory("cccccccc"))).unwrap();
    assert!(db.store.write(|w| w.finalize_publication("three", &next, ROOT)).is_err());
    assert_eq!(committed(&db, 9, 90), Some(publication(90, &directory("aaaaaaaa"))));
    assert_eq!(rows(&db), (1, 2, 1));
}

#[test]
fn an_installation_never_replaces_what_a_writer_has() {
    let mut db = database();
    assert_eq!(install(&mut db, &publication(4_000, &directory("aaaaaaaa"))), Ok(Installed::Gone));
    assert_eq!(install(&mut db, &publication(93, &directory("aaaaaaaa"))), Ok(Installed::Gone), "another project's asset");
    acquire(&mut db, 90, &directory("bbbbbbbb"), "one").unwrap().unwrap();
    assert_eq!(install(&mut db, &publication(90, &directory("aaaaaaaa"))), Ok(Installed::IntentPending));
    assert_eq!(finalize(&mut db, "one", &publication(90, &directory("bbbbbbbb"))), Ok(true));
    assert_eq!(install(&mut db, &publication(90, &directory("aaaaaaaa"))), Ok(Installed::AlreadyPublished));
    assert_eq!(committed(&db, 9, 90), Some(publication(90, &directory("bbbbbbbb"))));
    assert_eq!(install(&mut db, &publication(92, &directory("aaaaaaaa"))), Ok(Installed::Installed));
}

#[test]
fn an_incomplete_pair_is_no_publication_and_a_broken_one_is_told() {
    let mut db = database();
    assert_eq!(install(&mut db, &publication(90, &directory("aaaaaaaa"))), Ok(Installed::Installed));
    let conn = db.conn();
    conn.execute_batch("PRAGMA ignore_check_constraints = ON; UPDATE generated_image_publications SET directory_name = '/etc'").unwrap();
    assert!(db.store.generated_publication(9, 90).unwrap().is_err());
    conn.execute_batch("UPDATE generated_image_publications SET directory_name = x'00'").unwrap();
    assert!(db.store.generated_publication(9, 90).unwrap().is_err());
    for kind in KINDS {
        conn.execute("DELETE FROM generated_image_derivatives WHERE kind = ?1", [kind]).unwrap();
        assert_eq!(committed(&db, 9, 90), None, "{kind}");
    }
}

/// What protects an asset's path, whatever its case: the path itself, a
/// directory above it or something beneath it, as a destination or a source.
#[test]
fn a_protected_source_is_refused_before_each_write_and_nothing_else_is() {
    let mut db = database();
    let conn = db.conn();
    acquire(&mut db, 90, &directory("aaaaaaaa"), "held").unwrap().unwrap();
    let mut of_91 = publication(91, &directory("aaaaaaaa"));
    of_91["source_relative_path"] = json!("Art/Σ/b.png");
    let pending = Refusal::code(PATH_PENDING);
    for (path, source) in [
        ("Art/Σ/b.png", None), ("ART/σ/B.PNG", None), ("art/ς", None), ("art", None), ("Art/Σ/b.png/part", None), ("other", Some("aRt/Σ/b.png")), ("other", Some("ART")),
    ] {
        protect(&conn, 9, ROOT, path, source);
        assert!(db.store.publication_source_protected(9, 91, ROOT).unwrap(), "{path} {source:?}");
        assert_eq!(acquire(&mut db, 91, &directory("aaaaaaaa"), "one"), Err(pending.clone()), "{path} {source:?}");
        assert_eq!(install(&mut db, &of_91), Err(pending.clone()), "{path} {source:?}");
        // The asset's own work goes on beside it, as does every other asset's.
        assert!(!db.store.publication_source_protected(9, 92, ROOT).unwrap());
        assert!(acquire(&mut db, 92, &directory("aaaaaaaa"), "two").unwrap().is_some(), "{path} {source:?}");
        assert!(db.write(|w| w.remove_intent(9, 92, "two")));
        assert_eq!(rows(&db), (0, 0, 1), "nothing was written for it");
    }
    settle(&conn);
    acquire(&mut db, 91, &directory("aaaaaaaa"), "one").unwrap().unwrap();
    protect(&conn, 9, ROOT, "ART/σ", None);
    assert_eq!(finalize(&mut db, "one", &of_91), Err(pending.clone()));
    assert_eq!(rows(&db), (0, 0, 2), "the intent stays for a later decision");
    let abandon = |db: &mut Db, source| db.write(|w| w.abandon_publication_intent((9, 91, "one"), source, ROOT));
    assert_eq!(abandon(&mut db, Some("Art/Σ/b.png")), Err(pending.clone()));
    // Another root, another project, and an operation that is over protect nothing here.
    for (project, root) in [(7, ROOT), (9, "elsewhere")] {
        protect(&conn, project, root, "Art/Σ/b.png", None);
        assert!(!db.store.publication_source_protected(9, 91, ROOT).unwrap());
    }
    protect(&conn, 9, ROOT, "Art", None);
    conn.execute_batch("UPDATE native_operations SET phase = 'settled', outcome = 'completed'").unwrap();
    assert_eq!(finalize(&mut db, "one", &of_91), Ok(true));
}

/// A row that was moved meanwhile has another path than the images were made
/// from; either being protected is enough.
#[test]
fn both_the_recorded_path_and_the_one_the_images_were_made_from_count() {
    let mut db = database();
    acquire(&mut db, 92, &directory("aaaaaaaa"), "one").unwrap().unwrap();
    let mut moved = publication(92, &directory("aaaaaaaa"));
    moved["source_relative_path"] = json!("before/b.png");
    let conn = db.conn();
    for path in ["before/b.png", "art2/b.png"] {
        protect(&conn, 9, ROOT, path, None);
        assert_eq!(finalize(&mut db, "one", &moved), Err(Refusal::code(PATH_PENDING)), "{path}");
        assert_eq!(db.write(|w| w.abandon_publication_intent((9, 92, "one"), Some("before/b.png"), ROOT)), Err(Refusal::code(PATH_PENDING)));
    }
    // What its own writer gives up is never kept back.
    assert!(db.write(|w| w.remove_intent(9, 92, "one")));
    assert_eq!(db.store.generation(), GENERATION);
}
