//! Whole Books out of and into a real database with the application's own
//! schema.

use serde_json::{Value, json};

use super::export::tag;
use super::*;
use crate::persistence::Store;
use crate::persistence::creation::tests::Db;
use crate::persistence::presets::tests::records;
use crate::reads::snapshot::{Halt, Snapshot};

const THEN: &str = "2020-01-02 03:04:05";
const LATER: &str = "2021-01-02 03:04:05";

pub(crate) fn page(title: &str, content: &str, projects: &[&str], assets: &[[&str; 2]], revisions: Vec<Value>) -> Value {
    json!({
        "title": title, "content": content, "created_at": THEN, "updated_at": LATER,
        "projects": projects, "assets": assets, "revisions": revisions,
    })
}

pub(crate) fn revision(content: &str, projects: &[&str], assets: &[[&str; 2]]) -> Value {
    json!({ "title": "Old", "content": content, "source_updated_at": THEN, "created_at": LATER, "projects": projects, "assets": assets })
}

/// A Book with `pages`, all directly in it.
pub(crate) fn book(title: &str, pages: Vec<Value>) -> Value {
    let contents: Vec<Value> = (0..pages.len()).map(|page| json!({ "page": page })).collect();
    json!({
        "title": title, "created_at": THEN, "updated_at": LATER, "chapters": [], "pages": pages, "contents": contents,
        "preview": { "mode": "random", "random_count": 5, "pages": [] },
    })
}

pub(crate) fn plan(books: &[Value]) -> Import {
    let text = json!({ "books": books }).to_string().into_bytes();
    let mut import = Import::of(&text).unwrap();
    import.keep(text);
    import
}

fn refused(books: &[Value]) -> String {
    Import::of(json!({ "books": books }).to_string().as_bytes()).err().expect("a plan that is refused")
}

fn unresolved(imported: &Imported) -> Vec<usize> {
    let bits = base64::engine::general_purpose::STANDARD.decode(&imported.unresolved).unwrap();
    (0..bits.len() * 8).filter(|at| bits[at / 8] & (1 << (at % 8)) != 0).collect()
}

/// What a read tells, each text whole.
fn whole(db: &Db, read: impl FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt>) -> Vec<Value> {
    let store = Store::open(&db.path).unwrap();
    records(|out| read(&store, out))
}

fn exported(db: &Db, books: &[i64]) -> Vec<Value> {
    whole(db, |store, out| store.browse_export(out, books))
}

/// Atlas: the Page `Preface`, the Chapter `South` with `Two` and `One`, and
/// the Chapter `North`, which is first of the Chapters, without any.
fn atlas() -> Value {
    json!({
        "title": " Atlas ", "created_at": THEN, "updated_at": LATER,
        "chapters": [
            { "title": "North", "created_at": THEN, "updated_at": THEN, "pages": [] },
            { "title": "South", "created_at": THEN, "updated_at": LATER, "pages": [2, 0] },
        ],
        "pages": [
            page("One", "one \u{1f984}\n\"q\"", &["q", "gone", "p"], &[["q", "a.png"], ["q", "b.png"]], vec![
                revision("newest", &["q", "p"], &[["none", "a.png"]]), revision("older", &["gone"], &[]), revision("oldest", &[], &[["q", "a.png"]]),
            ]),
            page("Preface", "", &[], &[], vec![]),
            page("Two", "two", &[], &[], vec![]),
        ],
        "contents": [{ "page": 1 }, { "chapter": 1 }, { "chapter": 0 }],
        "preview": { "mode": "selected", "random_count": 3, "pages": [2, 1] },
        "cover": ["q", "a.png"],
    })
}

fn image(db: &Db) {
    db.conn().execute("UPDATE assets SET mime_type = 'image/png' WHERE id = 90", []).unwrap();
}

#[test]
fn a_book_is_imported_with_everything_in_it() {
    let mut db = Db::new();
    image(&db);
    db.conn()
        .execute_batch(
            "INSERT INTO books (id, title, sort_order) VALUES (5, 'Shelf', 7);
             INSERT OR REPLACE INTO app_meta (key, value) VALUES ('notes.revision_retention_count', '1');",
        )
        .unwrap();
    let imported = db.write(|w| w.import_books(&plan(&[atlas(), book("Birds", vec![page("Only", "text", &[], &[], vec![])])]), &[])).unwrap();
    let [first, second] = imported.books[..] else { panic!("{imported:?}") };
    assert_eq!((first.id, first.suffix, second.id, second.suffix), (6, 0, 7, 0));
    assert_eq!((first.chapter.is_some(), second.chapter, second.page), (true, None, Some(first.page.unwrap() + 3)));
    // Of One: `gone`, `b.png`; of its newest revision `none`, of the older `gone`.
    assert_eq!(unresolved(&imported), [1, 4, 7, 8]);

    let told = |sql: &str| db.text(sql).unwrap();
    assert_eq!(told("SELECT group_concat(title || ':' || sort_order || ':' || created_at || ':' || updated_at, ';') FROM books WHERE id > 5"),
        format!("Atlas:8:{THEN}:{LATER};Birds:9:{THEN}:{LATER}"));
    assert_eq!(told("SELECT group_concat(title || sort_order, ' ') FROM chapters"), "North0 South1");
    assert_eq!(told("SELECT group_concat(n.title || COALESCE(c.title, '-') || n.sort_order, ' ') FROM (SELECT * FROM notes WHERE book_id = 6 ORDER BY id) n LEFT JOIN chapters c ON c.id = n.chapter_id"),
        "OneSouth1 Preface-0 TwoSouth0");
    assert_eq!(told("SELECT content FROM notes WHERE title = 'One'"), "one \u{1f984}\n\"q\"");
    assert_eq!(told("SELECT group_concat(item_type || COALESCE((SELECT title FROM notes WHERE id = item_id AND item_type = 'page'), (SELECT title FROM chapters WHERE id = item_id)), ' ')
                     FROM (SELECT * FROM book_contents WHERE book_id = 6 ORDER BY sort_order)"), "pagePreface chapterSouth chapterNorth");
    // Every revision, however many are kept otherwise, newest first by id;
    // what each was connected to ascending, as a revision is read.
    assert_eq!(told("SELECT group_concat(content || project_ids_json || asset_ids_json, ' ') FROM (SELECT * FROM note_revisions ORDER BY id DESC)"),
        "newest[7,9][] older[][] oldest[][90]");
    assert_eq!(told("SELECT group_concat(project_id) FROM note_projects") + " " + &told("SELECT group_concat(asset_id) FROM note_assets"), "7,9 90");
    assert_eq!(told("SELECT group_concat(book_id || mode || random_count) FROM book_page_preview_settings"), "6selected3,7random5");
    assert_eq!(told("SELECT group_concat(title) FROM (SELECT n.title FROM book_page_preview_pages p JOIN notes n ON n.id = p.page_id ORDER BY n.id)"), "Preface,Two");
    assert_eq!(told("SELECT book_id || ':' || asset_id FROM book_primary_images"), "6:90");
    assert!(!db.conn().prepare("PRAGMA foreign_key_check").unwrap().exists([]).unwrap());
}

/// What was imported is exported as it was submitted.
#[test]
fn an_import_exports_the_same_books() {
    let mut db = Db::new();
    image(&db);
    let id = db.write(|w| w.import_books(&plan(&[atlas()]), &[])).unwrap().books[0].id;
    let told = exported(&db, &[id, 999]);
    let of = |kind: u8| told.iter().filter(|record| record[0] == kind).map(|record| record.as_array().unwrap()[1..].to_vec()).collect::<Vec<_>>();
    assert_eq!(of(tag::EXISTING), [[json!(1)]]);
    assert_eq!(of(tag::BOOK), [[json!(id), json!("Atlas"), json!(THEN), json!(LATER)]]);
    assert_eq!(of(tag::CHAPTER).iter().map(|chapter| &chapter[1]).collect::<Vec<_>>(), ["North", "South"]);
    assert_eq!(of(tag::PAGE).iter().map(|page| &page[1]).collect::<Vec<_>>(), ["Preface", "Two", "One"]);
    assert_eq!(of(tag::ENTRY).iter().map(|entry| &entry[0]).collect::<Vec<_>>(), ["page", "chapter", "chapter"]);
    assert_eq!(of(tag::REVISION).iter().map(|revision| &revision[1]).collect::<Vec<_>>(), ["newest", "older", "oldest"]);
    let (p, q) = (json!(["p", "p", "images"]), json!(["q", "q", "images"]));
    assert_eq!(json!(of(tag::PROJECT)), json!([p, q, p, q]));
    let asset = ["a.png", "a.png", "png", "image/png", "q", "q", "images"];
    assert_eq!(json!(of(tag::ASSET)), json!([asset, asset]));
    assert_eq!((of(tag::PREVIEW), of(tag::CHOSEN).len()), (vec![vec![json!("selected"), json!(3)]], 2));
    assert_eq!(json!(of(tag::COVER)[0][..7]), json!([null, null, 90, 9, 1, "2026-01-01", 1]));
    assert_eq!(json!(of(tag::COVER)[0][7..]), json!(asset));
    assert!(of(tag::GONE).is_empty() && of(tag::DAMAGE).is_empty());
    // Before the Pages of an entry comes the entry.
    let kinds: Vec<u64> = told.iter().filter_map(|record| record[0].as_u64()).filter(|kind| [103, 104].contains(kind)).collect();
    assert_eq!(kinds, [103, 104, 103, 104, 104, 103]);
}

/// A revision's ids are told once each and ascending; those of what is gone
/// are counted.
#[test]
fn what_a_revision_lost_is_only_counted() {
    let mut db = Db::new();
    let id = db.write(|w| w.import_books(&plan(&[book("a", vec![page("b", "", &[], &[], vec![revision("", &[], &[])])])]), &[])).unwrap().books[0].id;
    db.conn().execute("UPDATE note_revisions SET project_ids_json = '[9, 500, 7, 9, 501]', asset_ids_json = '[600,90,600]'", []).unwrap();
    let told = exported(&db, &[id]);
    let at = told.iter().position(|record| record[0] == tag::REVISION).unwrap();
    assert_eq!(told[at + 1..at + 5].iter().map(|record| (record[0].as_u64().unwrap(), record[1].clone())).collect::<Vec<_>>(),
        [(106, json!("p")), (106, json!("q")), (107, json!("a.png")), (108, json!(2))]);
    assert_eq!(told[at + 4][2], 1);
}

#[test]
fn a_damaged_book_is_told_as_damaged() {
    let damaged = |sql: &str| {
        let mut db = Db::new();
        image(&db);
        let books = db.write(|w| w.import_books(&plan(&[atlas(), book("Birds", vec![page("Only", "", &[], &[], vec![])])]), &[])).unwrap().books;
        db.conn().execute_batch(&format!("PRAGMA foreign_keys = OFF; {sql}")).unwrap();
        let last = exported(&db, &[books[1].id, books[0].id]).pop().unwrap();
        (last[0] == tag::DAMAGE).then(|| last[1].as_str().unwrap().to_owned())
    };
    assert_eq!(damaged(""), None);
    let page = "(SELECT id FROM notes WHERE title = 'Only')";
    for (sql, what) in [
        ("DELETE FROM book_contents WHERE item_type = 'chapter' AND sort_order = 1", "contents"),
        ("DELETE FROM book_contents WHERE item_type = 'page' AND book_id = 1", "contents"),
        ("DELETE FROM chapters WHERE title = 'North'", "contents"),
        (&format!("UPDATE notes SET chapter_id = 1 WHERE id = {page}; DELETE FROM book_contents WHERE item_id = {page} AND item_type = 'page'"), "pages"),
        ("UPDATE note_revisions SET project_ids_json = 'x' WHERE content = 'oldest'", "projects"),
        ("UPDATE note_revisions SET project_ids_json = '{}' WHERE content = 'oldest'", "projects"),
        ("UPDATE note_revisions SET asset_ids_json = '[1, 0]' WHERE content = 'oldest'", "assets"),
        ("UPDATE note_revisions SET asset_ids_json = '[\"1\"]' WHERE content = 'oldest'", "assets"),
        (&format!("INSERT INTO book_page_preview_pages VALUES (1, {page})"), "preview"),
    ] {
        assert_eq!(damaged(sql).as_deref(), Some(what), "{sql}");
    }
}

#[test]
fn a_title_is_numbered_until_no_book_has_it() {
    let mut db = Db::new();
    let mut import = |titles: &[&str]| -> Vec<String> {
        let books: Vec<Value> = titles.iter().map(|title| book(title, vec![])).collect();
        let created = db.write(|w| w.import_books(&plan(&books), &[])).unwrap().books;
        created.iter().map(|book| {
            let title = db.text(&format!("SELECT title FROM books WHERE id = {}", book.id)).unwrap();
            assert_eq!(book.suffix == 0 || title.ends_with(&format!("-{}", book.suffix)), true, "{title}");
            title
        }).collect()
    };
    assert_eq!(import(&["Atlas", " Atlas\n", "Atlas", "atlas"]), ["Atlas", "Atlas-1", "Atlas-2", "atlas"]);
    assert_eq!(import(&["Atlas-1", "Atlas", "Atlas-1"]), ["Atlas-1-1", "Atlas-3", "Atlas-1-2"]);
    // A title that ends as a numbered one is none of these numbers.
    assert_eq!(import(&["B-01", "B-0", "B-", "B", "B"]), ["B-01", "B-0", "B-", "B", "B-1"]);

    // 200 UTF-16 units, of which a number takes the last; no character is cut.
    let pairs = "\u{1f984}".repeat(100);
    let odd = format!("x{}y", "\u{1f984}".repeat(99));
    let numbered = import(&[&pairs, &pairs, &odd, &odd]);
    assert_eq!(numbered, [pairs.clone(), format!("{}-1", "\u{1f984}".repeat(99)), odd.clone(), format!("x{}-1", "\u{1f984}".repeat(98))]);
    assert!(numbered.iter().all(|title| utf16_units(title) <= 200));
}

/// Numbers of another length follow another beginning, and more numbers than
/// one pass looks at are looked at by further ones, nothing of them held.
#[test]
fn a_free_number_is_found_beyond_one_pass() {
    let mut db = Db::new();
    let long = "a".repeat(200);
    db.conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 9000)
             INSERT INTO books (title, sort_order) SELECT substr(?1, 1, 199 - length(i)) || '-' || i, i FROM n UNION ALL SELECT ?1, 0",
            [&long],
        )
        .unwrap();
    let import = plan(&[book(&long, vec![])]);
    let ((), peak) = crate::allocations::measure_charged(|| {
        let imported = db.write(|w| w.import_books(&import, &[])).unwrap();
        assert_eq!(imported.books[0].suffix, 9001);
    });
    assert!(peak < 16 * 1024, "{peak}");
    assert_eq!(db.text("SELECT title FROM books ORDER BY id DESC LIMIT 1").unwrap(), format!("{}-9001", "a".repeat(195)));
}

#[test]
fn a_failure_leaves_no_book_of_the_plan() {
    let db = Db::new();
    db.conn()
        .execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON note_revisions WHEN NEW.content = 'no' BEGIN SELECT RAISE(ABORT, 'no'); END")
        .unwrap();
    let bad = book("Second", vec![page("b", "", &["p"], &[], vec![revision("yes", &[], &[]), revision("no", &[], &[])])]);
    let mut store = Store::open(&db.path).unwrap();
    assert!(store.write(|w| w.import_books(&plan(&[book("First", vec![page("a", "", &["p"], &[], vec![])]), bad]), &[])).is_err());
    let left = "SELECT (SELECT COUNT(*) FROM books) + (SELECT COUNT(*) FROM notes) + (SELECT COUNT(*) FROM note_projects)
        + (SELECT COUNT(*) FROM note_revisions) + (SELECT COUNT(*) FROM book_contents) + (SELECT COUNT(*) FROM book_page_preview_settings)";
    assert_eq!(db.number(left), 0);
}

/// A cover that can no longer be linked refuses the whole plan before
/// anything of it is written, as a refusal is not rolled back.
#[test]
fn a_cover_that_cannot_be_linked_refuses_the_whole_plan() {
    let mut db = Db::new();
    let linking = |path: &str| {
        let mut linking = book("Second", vec![]);
        linking["cover"] = json!(["q", path]);
        plan(&[book("First", vec![]), linking])
    };
    // The asset has no media type yet.
    for path in ["a.png", "none.png"] {
        assert_eq!(db.write(|w| w.import_books(&linking(path), &[])).unwrap_err().code, COVER_CHANGED);
        assert_eq!(db.number("SELECT COUNT(*) FROM books"), 0);
    }
    image(&db);
    assert!(db.write(|w| w.import_books(&linking("a.png"), &[])).is_ok());
    for (sql, changed) in [("extension = 'kra', mime_type = 'application/x-krita'", true), ("extension = 'png', mime_type = 'image/png'", false), ("is_present = 0", true)] {
        db.conn().execute(&format!("UPDATE assets SET {sql} WHERE id = 90"), []).unwrap();
        assert_eq!(db.write(|w| w.import_books(&linking("a.png"), &[])).is_err(), changed, "{sql}");
    }
}

#[test]
fn a_plan_that_does_not_agree_with_itself_is_refused() {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut changed = atlas();
        change(&mut changed);
        refused(&[changed])
    };
    for change in [
        &(|book: &mut Value| book["contents"] = json!([{ "page": 1 }, { "chapter": 1 }])) as &dyn Fn(&mut Value),
        &|book| book["contents"] = json!([{ "page": 1 }, { "chapter": 1 }, { "chapter": 0 }, { "chapter": 0 }]),
        &|book| book["contents"] = json!([{ "page": 0 }, { "page": 1 }, { "chapter": 1 }, { "chapter": 0 }]),
        &|book| book["contents"] = json!([{ "page": 1 }, { "chapter": 1 }, { "chapter": 2 }]),
        &|book| book["contents"] = json!([{ "page": 1, "chapter": 1 }, { "chapter": 0 }]),
        &|book| book["chapters"][1]["pages"] = json!([2]),
        &|book| book["chapters"][0]["pages"] = json!([2]),
        &|book| book["preview"]["pages"] = json!([2, 2]),
        &|book| book["preview"]["pages"] = json!([3]),
        &|book| book["preview"]["mode"] = json!("none"),
        &|book| book["preview"]["random_count"] = json!(26),
        &|book| book["title"] = json!(" \n"),
        &|book| book["title"] = json!("a".repeat(201)),
        &|book| book["pages"][0]["title"] = json!(null),
        &|book| book["pages"][0]["content"] = json!(7),
        &|book| book["pages"][0]["created_at"] = json!("2020-01-02T03:04:05"),
        &|book| book["pages"][0]["revisions"][0]["assets"] = json!([["q"]]),
        &|book| book["pages"][0]["projects"] = json!([7]),
        &|book| book["cover"] = json!("q"),
        &|book| drop(book.as_object_mut().unwrap().remove("chapters")),
    ] {
        assert!(!with(change).is_empty());
    }
    assert!(!refused(&[]).is_empty());
    let many: Vec<Value> = (0..BOOKS).map(|_| book("a", vec![])).collect();
    assert!(Import::of(json!({ "books": many }).to_string().as_bytes()).is_ok());
    assert!(!refused(&[many, vec![book("a", vec![])]].concat()).is_empty());
}
