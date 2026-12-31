//! The keyed-creation ledger transactions, the tag and option decisions and
//! the reads of them, against a real SQLite database with the application's
//! own schema (every `migrations/*.sql`).

use std::path::PathBuf;

use rusqlite::{Connection, params};

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::tests::{GENERATION, application_database};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
pub(crate) const OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const OTHER_OWNER: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const FP_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FP_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OLD_GENERATION: &str = "00000000000000000000000000000001";
const DAY_MS: i64 = 86_400_000;

/// Project 7 `tbd`/`images`, project 8 archived, project 9 with an asset
/// `90`; no project directory exists. Tags 1 `Alpha`, 2 `beta`, 3 `Gamma`.
pub(crate) struct Db {
    _scratch: Scratch,
    pub(crate) path: PathBuf,
    pub(crate) store: Store,
}

impl Db {
    pub(crate) fn new() -> Db {
        let scratch = Scratch::new();
        let path = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO projects (id, title, slug, status, project_type) VALUES (7, 'p', 'p', 'tbd', 'images'), (9, 'q', 'q', 'tbd', 'images');
                 INSERT INTO projects (id, title, slug, status, project_type, archived_at) VALUES (8, 'a', 'a', 'archived', 'images', datetime('now'));
                 INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, is_present)
                     VALUES (90, 9, 'a.png', 'a.png', 'png', 1, '2026-01-01', 1);
                 INSERT INTO tags (id, display_name, normalized_name) VALUES (1, 'Alpha', 'alpha'), (2, 'beta', 'beta'), (3, 'Gamma', 'gamma');",
            )
            .unwrap();
        let store = Store::open(&path).unwrap();
        Db { _scratch: scratch, path, store }
    }

    pub(crate) fn conn(&self) -> Connection {
        let conn = Connection::open(&self.path).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        conn
    }

    pub(crate) fn write<T>(&mut self, body: impl FnOnce(&Write<'_>) -> Result<T, PersistenceError>) -> T {
        self.store.write(body).unwrap()
    }

    pub(crate) fn text(&self, sql: &str) -> Option<String> {
        self.conn().query_row(sql, [], |row| row.get(0)).optional().unwrap()
    }

    pub(crate) fn number(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    pub(crate) fn issue(&self, id: &str, owner: &str, kind: Kind, generation: &str, deadline: i64) {
        let now = now_ms();
        self.conn()
            .execute(
                "INSERT INTO creation_operations
                     (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'issued', ?6, ?7, ?6)",
                params![id, generation, owner, kind.operation_type(), kind.scope(), now - 2 * DAY_MS, now + deadline],
            )
            .unwrap();
    }
}

fn operation(digit: char) -> String {
    std::iter::repeat_n(digit, 32).collect()
}

fn claims(kind: Kind, id: &str, generation: &str, capability: Capability) -> Claims {
    Claims::new(kind, id, generation, OWNER, now_ms() + DAY_MS, capability).unwrap()
}

fn fingerprint(digest: &str) -> Fingerprint {
    Fingerprint::new(1, digest).unwrap()
}

/// Both transactions of one delivery of a tag named `name`.
fn deliver_tag(db: &mut Db, claims: &Claims, digest: &str, name: &str) -> Completion {
    let fingerprint = fingerprint(digest);
    match db.write(|w| w.admit_keyed_creation(claims, &fingerprint)) {
        Admission::Settled(settled) => return Completion::Settled(settled),
        Admission::Admitted { .. } => {}
    }
    db.write(|w| {
        w.complete_keyed_creation(claims, &fingerprint, |w| {
            Ok(match w.create_tag(name)? {
                Ok(tag) => {
                    w.record_created_tag(tag.id, claims)?;
                    let id = tag.id;
                    Ok((Entity::Tag(tag), id))
                }
                Err(refusal) => Err(refusal),
            })
        })
    })
}

#[test]
fn a_keyed_tag_its_identity_and_its_receipt_are_one_transaction_and_replay() {
    let mut db = Db::new();
    let id = operation('a');
    db.issue(&id, OWNER, Kind::Tag, GENERATION, DAY_MS);
    let ticket = claims(Kind::Tag, &id, GENERATION, Capability::Deliver);
    let Completion::Committed(Entity::Tag(tag)) = deliver_tag(&mut db, &ticket, FP_A, "  Délta ") else { panic!("not committed") };
    assert_eq!((tag.display_name.as_str(), tag.normalized_name.as_str()), ("Délta", "délta"));
    // The receipt is the application's own serialization.
    assert_eq!(
        db.text("SELECT result_refs FROM creation_operations"),
        Some(format!(r#"[{{"kind":"tag","id":{},"key":"{id}"}}]"#, tag.id))
    );
    assert_eq!(db.number("SELECT tag_id FROM tag_creation_operations"), tag.id);

    // The same delivery is its receipt; another payload is refused; neither
    // creates anything, and a verification-only ticket replays as well.
    for capability in [Capability::Deliver, Capability::Verify] {
        let again = claims(Kind::Tag, &id, GENERATION, capability);
        let Completion::Settled(Settled::Terminal(receipt)) = deliver_tag(&mut db, &again, FP_A, "Délta") else { panic!("no receipt") };
        assert_eq!(receipt.result, Some(Resolved::Available(Entity::Tag(tag.clone()))));
    }
    assert_eq!(deliver_tag(&mut db, &ticket, FP_B, "Other"), Completion::Settled(Settled::PayloadMismatch));
    assert_eq!(db.number("SELECT COUNT(*) FROM tags"), 4);

    // A deleted tag, or another under its name, is the original one deleted.
    db.conn().execute("DELETE FROM tags WHERE id = ?1", [tag.id]).unwrap();
    db.conn().execute("INSERT INTO tags (display_name, normalized_name) VALUES ('Délta', 'délta')", []).unwrap();
    let Completion::Settled(Settled::Terminal(receipt)) = deliver_tag(&mut db, &ticket, FP_A, "Délta") else { panic!("no receipt") };
    assert_eq!(receipt.result, Some(Resolved::Deleted));
}

#[test]
fn a_refusal_is_a_receipt_and_writes_nothing_else() {
    let mut db = Db::new();
    let id = operation('b');
    db.issue(&id, OWNER, Kind::Tag, GENERATION, DAY_MS);
    let ticket = claims(Kind::Tag, &id, GENERATION, Capability::Deliver);
    let Completion::Rejected(refusal) = deliver_tag(&mut db, &ticket, FP_A, "ALPHA") else { panic!("not refused") };
    assert_eq!((refusal.code, refusal.fields[0].message.as_str()), ("TAG_NAME_TAKEN", "A tag with this name already exists."));
    assert_eq!(db.text("SELECT state || ':' || outcome_code FROM creation_operations").as_deref(), Some("rejected:TAG_NAME_TAKEN"));
    // A replay has the code alone: messages are never stored.
    let Completion::Settled(Settled::Terminal(receipt)) = deliver_tag(&mut db, &ticket, FP_A, "ALPHA") else { panic!("no receipt") };
    assert_eq!((receipt.state.as_str(), receipt.outcome_code.as_deref(), receipt.result), ("rejected", Some("TAG_NAME_TAKEN"), None));
    assert_eq!(db.number("SELECT COUNT(*) FROM tags"), 3);
}

#[test]
fn a_failure_leaves_the_operation_accepted_and_the_same_delivery_completes_it() {
    let mut db = Db::new();
    let id = operation('c');
    db.issue(&id, OWNER, Kind::Tag, GENERATION, DAY_MS);
    let ticket = claims(Kind::Tag, &id, GENERATION, Capability::Deliver);
    let bound = fingerprint(FP_A);
    assert_eq!(db.write(|w| w.admit_keyed_creation(&ticket, &bound)), Admission::Admitted { newly_bound: true });
    let failed = db.store.write(|w| {
        w.complete_keyed_creation(&ticket, &bound, |w| {
            w.create_tag("Delta")?.unwrap();
            Err(PersistenceError::Conflict("an unexpected failure".to_owned()))
        })
    });
    assert!(failed.is_err());
    assert_eq!(db.text("SELECT state FROM creation_operations").as_deref(), Some("accepted"));
    assert_eq!(db.number("SELECT COUNT(*) FROM tags"), 3);
    assert!(matches!(deliver_tag(&mut db, &ticket, FP_A, "Delta"), Completion::Committed(_)));
}

#[test]
fn what_may_not_run_is_told_apart_and_changes_nothing() {
    let mut db = Db::new();
    let bound = fingerprint(FP_A);
    let admit = |db: &mut Db, claims: &Claims| db.write(|w| w.admit_keyed_creation(claims, &bound));
    let settled = |settled| Admission::Settled(settled);
    let ids: Vec<String> = "012345".chars().map(operation).collect();
    // No row: never recreated.
    assert_eq!(admit(&mut db, &claims(Kind::Tag, &ids[0], GENERATION, Capability::Deliver)), settled(Settled::Missing));
    let late = Claims::new(Kind::Tag, &ids[0], GENERATION, OWNER, now_ms() - 1, Capability::Deliver).unwrap();
    assert_eq!(admit(&mut db, &late), settled(Settled::Expired));
    // Issued, but past its deadline.
    db.issue(&ids[1], OWNER, Kind::Tag, GENERATION, -1);
    assert_eq!(admit(&mut db, &claims(Kind::Tag, &ids[1], GENERATION, Capability::Deliver)), settled(Settled::Expired));
    // Nothing bound for a verification-only ticket to compare with.
    db.issue(&ids[2], OWNER, Kind::Tag, GENERATION, DAY_MS);
    assert_eq!(admit(&mut db, &claims(Kind::Tag, &ids[2], GENERATION, Capability::Verify)), settled(Settled::Unverified));
    // Another type's operation, and another owner's, do not exist here.
    db.issue(&ids[3], OWNER, Kind::ProjectOption(Catalogue::Status), GENERATION, DAY_MS);
    assert_eq!(admit(&mut db, &claims(Kind::Tag, &ids[3], GENERATION, Capability::Deliver)), settled(Settled::NotFound));
    db.issue(&ids[4], OTHER_OWNER, Kind::Tag, GENERATION, DAY_MS);
    assert_eq!(admit(&mut db, &claims(Kind::Tag, &ids[4], GENERATION, Capability::Deliver)), settled(Settled::Missing));
    // Of an earlier generation, as after a Restore: evidence, never a write.
    db.issue(&ids[5], OWNER, Kind::Tag, OLD_GENERATION, DAY_MS);
    let old = claims(Kind::Tag, &ids[5], OLD_GENERATION, Capability::Deliver);
    let Admission::Settled(Settled::Timeline(Some(receipt))) = admit(&mut db, &old) else { panic!("not historical") };
    assert_eq!(receipt.state, "issued");
    assert_eq!(admit(&mut db, &claims(Kind::Tag, &ids[0], OLD_GENERATION, Capability::Deliver)), settled(Settled::Timeline(None)));
    assert_eq!(db.number("SELECT COUNT(*) FROM creation_operations WHERE state <> 'issued'"), 0);
    assert_eq!(db.number("SELECT COUNT(*) FROM tags"), 3);
}

/// A database replaced under an open store refuses every write of the old one.
#[test]
fn a_store_of_an_earlier_generation_writes_nothing() {
    let mut db = Db::new();
    db.conn()
        .execute("UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'", [operation('9')])
        .unwrap();
    assert!(matches!(db.store.write(|w| w.create_tag("Delta")), Err(PersistenceError::GenerationMismatch)));
    assert!(matches!(db.store.write(|w| w.archive_project(7)), Err(PersistenceError::GenerationMismatch)));
    let before = db.text("SELECT group_concat(key || value) FROM app_meta");
    assert!(matches!(db.store.write(|w| w.set_nsfw_filter(true)), Err(PersistenceError::GenerationMismatch)));
    assert!(matches!(db.store.write(|w| w.set_browser_default("wip")), Err(PersistenceError::GenerationMismatch)));
    assert!(matches!(db.store.write(|w| w.queue_rebuild()), Err(PersistenceError::GenerationMismatch)));
    assert!(matches!(db.store.write(|w| w.reset_page_defaults(super::super::defaults::Page::Calendar, Some(0))), Err(PersistenceError::GenerationMismatch)));
    assert!(matches!(db.store.write(|w| w.add_default_category("Ink", "ink", true)), Err(PersistenceError::GenerationMismatch)));
    assert!(matches!(db.store.read(|_| ()), Err(PersistenceError::GenerationMismatch)));
    assert_eq!(db.number("SELECT COUNT(*) FROM tags"), 3);
    assert_eq!(db.text("SELECT group_concat(key || value) FROM app_meta"), before);
}

/// A default category, its identity and its receipt are one transaction, and
/// the receipt resolves to it only while it exists.
#[test]
fn a_keyed_default_category_replays_until_it_is_deleted() {
    let mut db = Db::new();
    let id = operation('c');
    db.issue(&id, OWNER, Kind::DefaultCategory, GENERATION, DAY_MS);
    let ticket = claims(Kind::DefaultCategory, &id, GENERATION, Capability::Deliver);
    let deliver = |db: &mut Db, digest: &str, slug: &str| {
        let fingerprint = fingerprint(digest);
        if let Admission::Settled(settled) = db.write(|w| w.admit_keyed_creation(&ticket, &fingerprint)) {
            return Completion::Settled(settled);
        }
        db.write(|w| {
            w.complete_keyed_creation(&ticket, &fingerprint, |w| {
                Ok(match w.add_default_category("Ink", slug, false)? {
                    Ok(category) => {
                        w.record_created_default_category(category.id, &ticket)?;
                        let id = category.id;
                        Ok((Entity::DefaultCategory(category), id))
                    }
                    Err(refusal) => Err(refusal),
                })
            })
        })
    };
    let Completion::Committed(Entity::DefaultCategory(created)) = deliver(&mut db, FP_A, "ink") else { panic!("not committed") };
    assert_eq!(
        db.text(&format!("SELECT result_refs FROM creation_operations WHERE operation_id = '{id}'")),
        Some(format!(r#"[{{"kind":"asset_category_default","id":{},"key":"{id}"}}]"#, created.id))
    );
    assert_eq!(db.number(&format!("SELECT category_id FROM asset_category_default_creation_operations WHERE operation_id = '{id}'")), created.id);
    // A replay shows it as it is now, and another payload under its ticket nothing.
    assert_eq!(db.write(|w| w.edit_default_category(created.id, "Inks", "inks", ["Ink", "ink"])), Ok(()));
    let Completion::Settled(Settled::Terminal(receipt)) = deliver(&mut db, FP_A, "ink") else { panic!("no receipt") };
    let Some(Resolved::Available(entity)) = receipt.result else { panic!("not available") };
    assert_eq!(entity.json(), json!({ "id": created.id, "display_name": "Inks", "directory_slug": "inks", "enabled": false }));
    assert_eq!(deliver(&mut db, FP_B, "other"), Completion::Settled(Settled::PayloadMismatch));
    assert!(db.write(|w| w.delete_default_category(created.id)).is_ok());
    let Completion::Settled(Settled::Terminal(receipt)) = deliver(&mut db, FP_A, "ink") else { panic!("no receipt") };
    assert_eq!(receipt.result, Some(Resolved::Deleted));
    assert_eq!(db.number("SELECT COUNT(*) FROM asset_category_defaults"), 5);

    // A taken slug is a receipt too, and leaves neither category nor identity.
    let refused = operation('d');
    db.issue(&refused, OWNER, Kind::DefaultCategory, GENERATION, DAY_MS);
    let ticket = claims(Kind::DefaultCategory, &refused, GENERATION, Capability::Deliver);
    db.write(|w| w.admit_keyed_creation(&ticket, &fingerprint(FP_A)));
    let completion = db.write(|w| {
        w.complete_keyed_creation(&ticket, &fingerprint(FP_A), |w| {
            Ok(w.add_default_category("Final", "final", true)?.map(|category| (Entity::DefaultCategory(category), 1)))
        })
    });
    let Completion::Rejected(refusal) = completion else { panic!("not rejected") };
    assert_eq!((refusal.code, refusal.fields[0].field), ("CATEGORY_SLUG_TAKEN", "directorySlug"));
    assert_eq!(db.number("SELECT COUNT(*) FROM asset_category_default_creation_operations"), 0);
}

#[test]
fn an_owner_sees_and_closes_only_its_own_operations() {
    let mut db = Db::new();
    let status = Kind::ProjectOption(Catalogue::Status);
    let ids: Vec<String> = "0123456".chars().map(operation).collect();
    db.issue(&ids[0], OWNER, Kind::Tag, GENERATION, DAY_MS);
    db.issue(&ids[1], OWNER, Kind::Tag, GENERATION, DAY_MS);
    db.issue(&ids[2], OWNER, Kind::Tag, GENERATION, -1);
    db.issue(&ids[3], OTHER_OWNER, Kind::Tag, GENERATION, DAY_MS);
    db.issue(&ids[4], OWNER, status, GENERATION, DAY_MS);
    db.issue(&ids[5], OWNER, Kind::Tag, OLD_GENERATION, DAY_MS);
    db.issue(&ids[6], OWNER, Kind::Tag, GENERATION, DAY_MS);
    let ticket = |id: &str| claims(Kind::Tag, id, GENERATION, Capability::Deliver);
    let accepted = ticket(&ids[1]);
    db.write(|w| w.admit_keyed_creation(&accepted, &fingerprint(FP_A)));
    assert!(matches!(deliver_tag(&mut db, &ticket(&ids[6]), FP_A, "Delta"), Completion::Committed(_)));

    // What needs attention first; every row once, whatever the page size.
    let list = |db: &Db, limit, after| {
        db.store.creation_page(&Listing { kind: Kind::Tag, owner_key: OWNER.to_owned(), limit, after }).unwrap()
    };
    let whole = list(&db, 50, None);
    let told: Vec<_> = whole.operations.iter().map(|(rank, standing)| (*rank, standing.disposition)).collect();
    assert_eq!(told[..2], [(0, "accepted"), (1, "issued")]);
    assert_eq!((told.len(), whole.more, whole.accepted, whole.unused), (5, false, 1, 1));
    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = list(&db, 2, after);
        paged.extend(page.operations.iter().map(|(_, standing)| standing.operation_id.clone()));
        let Some((rank, last)) = page.operations.last().filter(|_| page.more) else { break };
        after = Some(Position { rank: *rank, issued_at: last.issued_at, operation_id: last.operation_id.clone() });
    }
    assert_eq!(paged, whole.operations.iter().map(|(_, standing)| standing.operation_id.clone()).collect::<Vec<_>>());

    let owned = |kind, id: &str| Owned { kind, owner_key: OWNER.to_owned(), operation_id: id.to_owned() };
    let standing = |db: &Db, kind, id: &str| db.store.creation_standing(&owned(kind, id)).unwrap();
    assert_eq!(standing(&db, Kind::Tag, &ids[2]).unwrap().disposition, "expired");
    assert_eq!(standing(&db, Kind::Tag, &ids[5]).unwrap().disposition, "historical");
    let committed = standing(&db, Kind::Tag, &ids[6]).unwrap();
    assert!(matches!(committed.result, Some(Resolved::Available(Entity::Tag(_)))));
    assert_eq!(standing(&db, Kind::Tag, &ids[3]), None, "another owner's");
    assert_eq!(standing(&db, Kind::Tag, &ids[4]), None, "another type's");

    // An unresolved one is closed; a later delivery finds that receipt. The
    // others stay as they are.
    let mut close = |id: &str| db.write(|w| w.close_creation(&owned(Kind::Tag, id)));
    assert!(matches!(close(&ids[0]), Closing::Closed));
    assert!(matches!(close(&ids[1]), Closing::Closed));
    assert!(matches!(close(&ids[0]), Closing::Unchanged(Some(standing)) if standing.outcome_code.as_deref() == Some(CLOSED_BY_OWNER)));
    assert!(matches!(close(&ids[6]), Closing::Unchanged(Some(standing)) if standing.disposition == "committed"));
    assert!(matches!(close(&ids[5]), Closing::Unchanged(Some(standing)) if standing.disposition == "historical"));
    assert!(matches!(close(&ids[3]), Closing::Unchanged(None)));
    let Completion::Settled(settled) = deliver_tag(&mut db, &accepted, FP_A, "Late") else { panic!("a closed creation ran") };
    assert_eq!(settled.disposition(), "closed");
}

/// The rows and receipts of the category's own two transactions are the ones
/// its owner is told of and closes here.
#[test]
fn a_disabled_project_category_is_discovered_and_closed_as_its_own_transactions_left_it() {
    use crate::persistence::category::ledger::{Claims as CategoryClaims, CreationAdmission, CreationCompletion, Intent, OPERATION_TYPE, scope};

    let mut db = Db::new();
    let kind = Kind::DisabledCategory(7);
    assert_eq!(Kind::of(OPERATION_TYPE, "project:7:asset-categories"), Some(kind));
    assert_eq!((kind.operation_type(), kind.scope().as_ref()), (OPERATION_TYPE, "project:7:asset-categories"));
    for scope in ["project:07:asset-categories", "project:7", "project:0:asset-categories", "project:9007199254740992:asset-categories"] {
        assert_eq!(Kind::of(OPERATION_TYPE, scope), None, "{scope}");
    }
    let ids: Vec<String> = "01234".chars().map(operation).collect();
    for id in &ids {
        db.issue(id, OWNER, kind, GENERATION, DAY_MS);
    }
    let claims = |id: &str| {
        CategoryClaims::new(id, GENERATION, OWNER, OPERATION_TYPE, &scope(7), now_ms() + DAY_MS, Capability::Deliver).unwrap()
    };
    let deliver = |db: &mut Db, id: &str, slug: &str| {
        let (claims, fingerprint) = (claims(id), fingerprint(FP_A));
        let intent = Intent { display_name: " Sketches ".to_owned(), directory_slug: slug.to_owned() };
        assert_eq!(db.write(|w| w.admit_category_creation(&claims, &fingerprint)), CreationAdmission::Admitted { newly_bound: true });
        db.write(|w| w.complete_category_creation(&claims, &fingerprint, &intent))
    };
    let CreationCompletion::Committed(created) = deliver(&mut db, &ids[0], "sketches") else { panic!("not committed") };
    let long = "s".repeat(crate::persistence::default_categories::SLUG_BYTES + 1);
    assert!(matches!(deliver(&mut db, &ids[1], &long), CreationCompletion::Committed(_)));
    assert!(!matches!(deliver(&mut db, &ids[2], "sketches"), CreationCompletion::Committed(_)));
    db.write(|w| w.admit_category_creation(&claims(&ids[3]), &fingerprint(FP_A)));

    let owned = |id: &str| Owned { kind, owner_key: OWNER.to_owned(), operation_id: id.to_owned() };
    let standing = |db: &Db, id: &str| db.store.creation_standing(&owned(id)).unwrap().unwrap();
    let told = standing(&db, &ids[0]).result.unwrap().json();
    let entity = json!({ "id": created.id, "project_id": 7, "display_name": "Sketches", "directory_slug": "sketches", "enabled": false });
    assert_eq!(told, json!({ "state": "available", "entity": entity }));
    // A slug too long to name a directory is stored and not told.
    assert_eq!(standing(&db, &ids[1]).result.unwrap().json()["entity"]["directory_slug"], Value::Null);
    let refused = standing(&db, &ids[2]);
    assert_eq!((refused.disposition, refused.outcome_code.as_deref(), refused.result), ("rejected", Some("CATEGORY_SLUG_TAKEN"), None));
    let page = db.store.creation_page(&Listing { kind, owner_key: OWNER.to_owned(), limit: 50, after: None }).unwrap();
    assert_eq!((page.operations.len(), page.accepted, page.unused), (5, 1, 1));
    let elsewhere = Listing { kind: Kind::DisabledCategory(9), owner_key: OWNER.to_owned(), limit: 50, after: None };
    assert_eq!(db.store.creation_page(&elsewhere).unwrap().operations.len(), 0, "another project's");

    // What was submitted, and what was not, is closed; the category's own
    // transactions find that. A created one stays.
    for id in &ids[3..] {
        assert!(matches!(db.write(|w| w.close_creation(&owned(id))), Closing::Closed));
        let late = db.write(|w| w.admit_category_creation(&claims(id), &fingerprint(FP_A)));
        assert!(matches!(late, CreationAdmission::Terminal(receipt) if receipt.outcome_code.as_deref() == Some(CLOSED_BY_OWNER)));
    }
    assert!(matches!(db.write(|w| w.close_creation(&owned(&ids[0]))), Closing::Unchanged(Some(standing)) if standing.disposition == "committed"));

    // Another category under the id is not the one the operation created.
    db.conn().execute("DELETE FROM project_asset_categories WHERE id = ?1", [created.id]).unwrap();
    db.conn()
        .execute(
            "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
             VALUES (?1, 7, 'Sketches', 'sketches', 9, 0)",
            [created.id],
        )
        .unwrap();
    assert_eq!(standing(&db, &ids[0]).result, Some(Resolved::Deleted));
}
