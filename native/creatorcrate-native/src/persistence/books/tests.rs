//! The Book and Chapter decisions, their keyed creations and the reads of
//! them, against a real database with the application's own schema.

use serde_json::{Value, json};

use super::*;
use crate::persistence::category::ledger::{Capability, Fingerprint};
use crate::persistence::creation::tests::{Db, OWNER};
use crate::persistence::creation::{Admission, Closing, Completion, Entity, Kind, Listing, Owned, Resolved, Settled};
use crate::persistence::presets::tests::records;
use crate::persistence::tests::GENERATION;

const OTHER_OWNER: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const DAY_MS: i64 = 86_400_000;
const FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Books 1 `Atlas`, 2 `Birds` and 3 `Empty`. Atlas holds, in this order, the
/// Page 21, the Chapter 11 with its Pages 23 and 22, the Chapter 12 without
/// any and the Page 24.
fn shelf() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO books (id, title, sort_order, updated_at) VALUES (1, 'Atlas', 0, 'before'), (2, 'Birds', 1, 'before'), (3, 'Empty', 2, 'before');
             INSERT INTO chapters (id, book_id, title, sort_order, updated_at) VALUES (11, 1, 'North', 0, 'before'), (12, 1, 'South', 1, 'before');
             INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order) VALUES
                 (21, 1, NULL, 'Preface', '# Hello', 5), (22, 1, 11, 'Two', 'two', 1), (23, 1, 11, 'One', 'one', 0), (24, 1, NULL, 'Index', '', 0);
             INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES
                 (1, 'page', 21, 0), (1, 'chapter', 11, 1), (1, 'chapter', 12, 2), (1, 'page', 24, 3);",
        )
        .unwrap();
    db
}

fn listed(db: &Db, sql: &str) -> String {
    db.text(sql).unwrap_or_default()
}

fn books(db: &Db) -> String {
    listed(db, "SELECT group_concat(id || ':' || sort_order, ' ') FROM (SELECT * FROM books ORDER BY sort_order, id)")
}

fn chapters(db: &Db, book: i64) -> String {
    listed(db, &format!("SELECT group_concat(id || ':' || sort_order, ' ') FROM (SELECT * FROM chapters WHERE book_id = {book} ORDER BY sort_order, id)"))
}

fn contents(db: &Db, book: i64) -> String {
    listed(
        db,
        &format!("SELECT group_concat(item_type || item_id || ':' || sort_order, ' ') FROM (SELECT * FROM book_contents WHERE book_id = {book} ORDER BY sort_order)"),
    )
}

fn one(text: &str) -> Submitted {
    Submitted::One(text.to_owned())
}

fn told<T>(decided: Decided<T>) -> (&'static str, Vec<(&'static str, String)>) {
    let refusal = decided.err().expect("a refusal");
    (refusal.code, refusal.fields.into_iter().map(|field| (field.field, field.message)).collect())
}

#[test]
fn a_title_is_trimmed_and_measured_as_the_application_does() {
    let mut db = shelf();
    let book = db.write(|w| w.add_book("\u{a0}\u{feff} Größe \t")).unwrap();
    assert_eq!((book.title.as_str(), book.sort_order), ("Größe", 3), "after every other Book");
    // 200 units are 100 characters of two units each.
    assert!(db.write(|w| w.add_book(&"🦄".repeat(100))).is_ok());
    let long = ("title", "Title must be 200 characters or fewer.".to_owned());
    let missing = ("title", "Title is required.".to_owned());
    let no_text = ("title", "Title must be a string.".to_owned());
    assert_eq!(told(db.write(|w| w.add_book(&format!("{}x", "🦄".repeat(100))))), (BOOK_INVALID, vec![long.clone()]));
    assert_eq!(told(db.write(|w| w.add_book("\u{2003}"))), (BOOK_INVALID, vec![missing.clone()]));
    assert_eq!(told(db.write(|w| w.add_chapter(1, ""))), (CHAPTER_INVALID, vec![missing.clone()]));
    assert_eq!(told(db.write(|w| w.add_chapter(99, ""))), (CHAPTER_INVALID, vec![missing.clone()]), "the title is checked first");
    assert_eq!(told(db.write(|w| w.add_chapter(99, "a"))), (BOOK_NOT_FOUND, vec![]));
    assert_eq!(told(db.write(|w| w.update_book(1, Some(&one(" "))))), (BOOK_INVALID, vec![missing]));
    assert_eq!(told(db.write(|w| w.update_chapter(11, Some(&one(&"x".repeat(201)))))), (CHAPTER_INVALID, vec![long]));
    assert_eq!(told(db.write(|w| w.update_book(1, Some(&Submitted::Unusable)))), (BOOK_INVALID, vec![no_text.clone()]));
    assert_eq!(told(db.write(|w| w.update_chapter(11, Some(&Submitted::Many(vec![]))))), (CHAPTER_INVALID, vec![no_text]));
    assert_eq!(told(db.write(|w| w.update_book(99, Some(&Submitted::Unusable)))), (BOOK_NOT_FOUND, vec![]), "the Book is looked for first");
    assert_eq!(told(db.write(|w| w.update_chapter(99, None))), (CHAPTER_NOT_FOUND, vec![]));
}

#[test]
fn an_update_tells_the_record_and_whether_its_title_changed() {
    let mut db = shelf();
    let (book, changed) = db.write(|w| w.update_book(1, Some(&one(" Atlas II ")))).unwrap();
    assert_eq!((book.id, book.title.as_str(), book.sort_order, changed), (1, "Atlas II", 0, true));
    assert_ne!(book.updated_at, "before");
    let (book, changed) = db.write(|w| w.update_book(2, None)).unwrap();
    assert_eq!((book.title.as_str(), changed), ("Birds", false));
    assert_ne!(book.updated_at, "before", "saved again as it is");
    let (chapter, changed) = db.write(|w| w.update_chapter(11, Some(&one("North ")))).unwrap();
    assert_eq!((chapter.book_id, chapter.title.as_str(), changed), (1, "North", false));
    assert!(db.write(|w| w.update_chapter(11, Some(&one("NORTH")))).unwrap().1);
}

#[test]
fn every_order_names_everything_it_orders_once_each() {
    let mut db = shelf();
    let ordered = |changed, count| Ok(Ordered { count, changed });
    assert_eq!(db.write(|w| w.reorder_books(&[3, 1, 2])), ordered(true, 3));
    assert_eq!(books(&db), "3:0 1:1 2:2");
    assert_eq!(db.write(|w| w.reorder_books(&[3, 1, 2])), ordered(false, 3));
    assert_eq!(db.write(|w| w.reorder_chapters(1, &[12, 11])), ordered(true, 2));
    assert_eq!((chapters(&db, 1).as_str(), contents(&db, 1).as_str()), ("12:0 11:1", "page21:0 chapter11:1 chapter12:2 page24:3"));
    let mixed = [Item::Chapter(12), Item::Page(24), Item::Page(21), Item::Chapter(11)];
    assert_eq!(db.write(|w| w.reorder_contents(1, &mixed)), ordered(true, 4));
    assert_eq!(contents(&db, 1), "chapter12:0 page24:1 page21:2 chapter11:3");
    assert_eq!(db.write(|w| w.reorder_contents(1, &mixed)), ordered(false, 4));
    assert_eq!(db.write(|w| w.reorder_contents(3, &[])), ordered(false, 0));
    assert_eq!(chapters(&db, 1), "12:0 11:1", "the Chapters keep their own order");

    let refused = |code, field, message: &str| (code, vec![(field, message.to_owned())]);
    let message = "Book order must contain every current book exactly once.";
    for wrong in [&[1, 2][..], &[1, 2, 3, 4], &[1, 2, 2], &[1, 2, 4], &[]] {
        assert_eq!(told(db.write(|w| w.reorder_books(wrong))), refused(ORDER_INVALID, "orderedIds", message), "{wrong:?}");
    }
    let message = "Chapter order must contain every current chapter exactly once.";
    for wrong in [&[11][..], &[11, 11], &[11, 13], &[11, 12, 13]] {
        assert_eq!(told(db.write(|w| w.reorder_chapters(1, wrong))), refused(ORDER_INVALID, "orderedIds", message), "{wrong:?}");
    }
    let message = "Book content order must contain every current item exactly once.";
    for wrong in [
        &mixed[..3],
        // The id of one kind is no name of the other.
        &[Item::Chapter(12), Item::Page(24), Item::Page(21), Item::Page(11)],
        &[Item::Chapter(12), Item::Page(24), Item::Page(21), Item::Page(21)],
        // A Page in a Chapter is no part of the order.
        &[Item::Chapter(12), Item::Page(24), Item::Page(21), Item::Chapter(11), Item::Page(22)],
    ] {
        assert_eq!(told(db.write(|w| w.reorder_contents(1, wrong))), refused(ORDER_INVALID, "orderedItems", message), "{wrong:?}");
    }
    assert_eq!(told(db.write(|w| w.reorder_chapters(9, &[]))), (BOOK_NOT_FOUND, vec![]));
    assert_eq!(told(db.write(|w| w.reorder_contents(9, &[]))), (BOOK_NOT_FOUND, vec![]));
    assert_eq!((books(&db).as_str(), contents(&db, 1).as_str()), ("3:0 1:1 2:2", "chapter12:0 page24:1 page21:2 chapter11:3"));
}

#[test]
fn a_deletion_closes_the_gaps_and_takes_only_what_is_the_records_own() {
    let mut db = shelf();
    db.conn()
        .execute_batch(
            "UPDATE books SET sort_order = sort_order * 3; UPDATE book_contents SET sort_order = sort_order * 5;
             INSERT INTO book_page_preview_settings (book_id, mode, random_count) VALUES (3, 'random', 5);
             INSERT INTO chapter_creation_operations (chapter_id, operation_id) VALUES (12, '12121212121212121212121212121212');",
        )
        .unwrap();
    assert_eq!(told(db.write(|w| w.delete_book(1))), (BOOK_NOT_EMPTY, vec![]));
    assert_eq!(told(db.write(|w| w.delete_chapter(11))), (CHAPTER_NOT_EMPTY, vec![]));
    assert_eq!(told(db.write(|w| w.delete_book(9))), (BOOK_NOT_FOUND, vec![]));
    assert_eq!(told(db.write(|w| w.delete_chapter(9))), (CHAPTER_NOT_FOUND, vec![]));
    assert_eq!(contents(&db, 1), "page21:0 chapter11:5 chapter12:10 page24:15");

    assert_eq!(db.write(|w| w.delete_chapter(12)).unwrap().title, "South");
    assert_eq!((contents(&db, 1).as_str(), chapters(&db, 1).as_str()), ("page21:0 chapter11:1 page24:2", "11:0"));
    assert_eq!(db.number("SELECT COUNT(*) FROM chapter_creation_operations"), 0);
    // A Page alone holds its Book too.
    db.conn()
        .execute_batch("INSERT INTO notes (id, book_id, title) VALUES (30, 2, 'x'); INSERT INTO book_contents VALUES (2, 'page', 30, 0)")
        .unwrap();
    assert_eq!(told(db.write(|w| w.delete_book(2))), (BOOK_NOT_EMPTY, vec![]));
    assert_eq!(db.write(|w| w.delete_book(3)).unwrap().title, "Empty");
    assert_eq!((books(&db).as_str(), db.number("SELECT COUNT(*) FROM book_page_preview_settings")), ("1:0 2:1", 0));

    // A Chapter its Book does not list is no state a deletion may settle.
    db.conn().execute_batch("INSERT INTO chapters (id, book_id, title, sort_order) VALUES (40, 2, 'lost', 0)").unwrap();
    assert!(db.store.write(|w| w.delete_chapter(40)).is_err());
    assert_eq!(chapters(&db, 2), "40:0", "nothing of it was written");
}

#[test]
fn a_new_chapter_is_last_among_the_chapters_and_in_the_contents() {
    let mut db = shelf();
    let chapter = db.write(|w| w.add_chapter(1, " East ")).unwrap();
    assert_eq!((chapter.book_id, chapter.title.as_str(), chapter.sort_order), (1, "East", 2));
    assert_eq!(contents(&db, 1), format!("page21:0 chapter11:1 chapter12:2 page24:3 chapter{}:4", chapter.id));
    let first = db.write(|w| w.add_chapter(3, "First")).unwrap();
    assert_eq!((first.sort_order, contents(&db, 3)), (0, format!("chapter{}:0", first.id)));
}

fn issued(db: &Db, digit: char, kind: Kind) -> Claims {
    let id: String = std::iter::repeat_n(digit, 32).collect();
    db.issue(&id, OWNER, kind, GENERATION, DAY_MS);
    Claims::new(kind, &id, GENERATION, OWNER, crate::persistence::now_ms() + DAY_MS, Capability::Deliver).unwrap()
}

fn create(w: &Write<'_>, claims: &Claims, title: &str) -> Result<Decided<(Entity, i64)>, PersistenceError> {
    Ok(match claims.kind() {
        Kind::Chapter(book) => match w.add_chapter(book, title)? {
            Ok(chapter) => {
                w.record_created_chapter(chapter.id, claims)?;
                let id = chapter.id;
                Ok((Entity::Chapter(chapter), id))
            }
            Err(refusal) => Err(refusal),
        },
        _ => match w.add_book(title)? {
            Ok(book) => {
                w.record_created_book(book.id, claims)?;
                let id = book.id;
                Ok((Entity::Book(book), id))
            }
            Err(refusal) => Err(refusal),
        },
    })
}

/// Both transactions of one delivery.
fn deliver(db: &mut Db, claims: &Claims, title: &str, digest: &str) -> Completion {
    let fingerprint = Fingerprint::new(1, digest).unwrap();
    if let Admission::Settled(settled) = db.write(|w| w.admit_keyed_creation(claims, &fingerprint)) {
        return Completion::Settled(settled);
    }
    db.write(|w| w.complete_keyed_creation(claims, &fingerprint, |w| create(w, claims, title)))
}

fn receipt(completion: Completion) -> crate::persistence::creation::Receipt {
    match completion {
        Completion::Settled(Settled::Terminal(receipt)) => receipt,
        other => panic!("no receipt: {other:?}"),
    }
}

#[test]
fn a_scope_names_the_book_a_chapter_is_for_in_its_one_form() {
    assert_eq!(Kind::of("notes.book.create", "books"), Some(Kind::Book));
    assert_eq!(Kind::of("notes.chapter.create", "book:9007199254740991"), Some(Kind::Chapter(9_007_199_254_740_991)));
    assert_eq!(Kind::Chapter(12).scope(), "book:12");
    for scope in ["books", "book:", "book:0", "book:01", "book:+1", "book:9007199254740992", "chapter:1", "book:1 "] {
        assert_eq!(Kind::of("notes.chapter.create", scope), None, "{scope}");
    }
    assert_eq!(Kind::of("notes.book.create", "book:1"), None);
    assert!(Kind::completes("notes.book.create") && Kind::completes("notes.chapter.create") && !Kind::completes("projects.asset-category.disabled.create"));
}

#[test]
fn a_keyed_book_and_a_keyed_chapter_run_once_and_are_never_another_under_their_id() {
    for (kind, table, refs) in [(Kind::Book, "books", "book"), (Kind::Chapter(1), "chapters", "chapter")] {
        let mut db = shelf();
        let claims = issued(&db, 'a', kind);
        let Completion::Committed(entity) = deliver(&mut db, &claims, " New ", FP) else { panic!("not created") };
        let id = entity.json()["id"].as_i64().unwrap();
        assert_eq!(entity.json()["title"], json!("New"));
        let stored = db.text(&format!("SELECT result_refs FROM creation_operations WHERE operation_id = '{}'", claims.operation_id()));
        assert_eq!(stored.unwrap(), format!(r#"[{{"kind":"{refs}","id":{id},"key":"{}"}}]"#, claims.operation_id()));
        assert_eq!(db.number(&format!("SELECT COUNT(*) FROM {table}")), if kind == Kind::Book { 4 } else { 3 });

        // A replay tells the record as it is now.
        db.conn().execute(&format!("UPDATE {table} SET title = 'Later' WHERE id = ?1"), [id]).unwrap();
        let Some(Resolved::Available(again)) = receipt(deliver(&mut db, &claims, " New ", FP)).result else { panic!("not available") };
        assert_eq!((again.json()["id"].as_i64(), &again.json()["title"]), (Some(id), &json!("Later")));
        assert!(matches!(deliver(&mut db, &claims, "New", &"b".repeat(64)), Completion::Settled(Settled::PayloadMismatch)));

        // Deleted, then another under its id: neither is the original.
        match kind {
            Kind::Book => drop(db.write(|w| w.delete_book(id)).unwrap()),
            _ => drop(db.write(|w| w.delete_chapter(id)).unwrap()),
        }
        assert_eq!(receipt(deliver(&mut db, &claims, " New ", FP)).result, Some(Resolved::Deleted));
        let insert = match kind {
            Kind::Book => format!("INSERT INTO books (id, title, sort_order) VALUES ({id}, 'Another', 9)"),
            _ => format!("INSERT INTO chapters (id, book_id, title, sort_order) VALUES ({id}, 1, 'Another', 9)"),
        };
        db.conn().execute_batch(&insert).unwrap();
        assert_eq!(receipt(deliver(&mut db, &claims, " New ", FP)).result, Some(Resolved::Deleted));
        let owned = |owner: &str| Owned { kind, owner_key: owner.to_owned(), operation_id: claims.operation_id().to_owned() };
        assert_eq!(db.store.creation_standing(&owned(OWNER)).unwrap().unwrap().result, Some(Resolved::Deleted));
        assert!(db.store.creation_standing(&owned(OTHER_OWNER)).unwrap().is_none(), "no other owner's");
    }
}

#[test]
fn a_refusal_is_a_receipt_without_its_messages_and_nothing_else_is_written() {
    let mut db = shelf();
    for (digit, kind, title, code, fields) in [
        ('a', Kind::Book, " ", BOOK_INVALID, 1),
        ('b', Kind::Chapter(1), "", CHAPTER_INVALID, 1),
        // The Book was there when the ticket was issued.
        ('c', Kind::Chapter(3), "a", BOOK_NOT_FOUND, 0),
    ] {
        let claims = issued(&db, digit, kind);
        if digit == 'c' {
            db.write(|w| w.delete_book(3)).unwrap();
        }
        let Completion::Rejected(refusal) = deliver(&mut db, &claims, title, FP) else { panic!("not refused") };
        assert_eq!((refusal.code, refusal.fields.len()), (code, fields));
        let again = receipt(deliver(&mut db, &claims, title, FP));
        assert_eq!((again.state.as_str(), again.outcome_code.as_deref(), again.result), ("rejected", Some(code), None));
    }
    assert_eq!((books(&db).as_str(), chapters(&db, 1).as_str()), ("1:0 2:1", "11:0 12:1"));
    assert_eq!(contents(&db, 1), "page21:0 chapter11:1 chapter12:2 page24:3");
}

/// An error that is no refusal leaves the operation accepted, to be delivered
/// again; and one the web layer accepted before is completed as it is.
#[test]
fn an_accepted_operation_stays_deliverable_and_its_owner_can_list_and_close_it() {
    let mut db = shelf();
    let claims = issued(&db, 'a', Kind::Chapter(1));
    db.conn().execute_batch("CREATE TRIGGER broken BEFORE INSERT ON book_contents BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    let fingerprint = Fingerprint::new(1, FP).unwrap();
    assert!(matches!(db.write(|w| w.admit_keyed_creation(&claims, &fingerprint)), Admission::Admitted { newly_bound: true }));
    assert!(db.store.write(|w| w.complete_keyed_creation(&claims, &fingerprint, |w| create(w, &claims, "East"))).is_err());
    assert_eq!(chapters(&db, 1), "11:0 12:1");
    db.conn().execute_batch("DROP TRIGGER broken").unwrap();
    assert!(matches!(deliver(&mut db, &claims, "East", FP), Completion::Committed(Entity::Chapter(_))));

    // Of another Book, and another type, though of the same owner.
    issued(&db, 'b', Kind::Chapter(2));
    issued(&db, 'c', Kind::Book);
    let page = |kind| db.store.creation_page(&Listing { kind, owner_key: OWNER.to_owned(), limit: 20, after: None }).unwrap();
    let ids = |kind| page(kind).operations.iter().map(|(_, standing)| standing.operation_id[..1].to_owned()).collect::<String>();
    assert_eq!((ids(Kind::Chapter(1)).as_str(), ids(Kind::Chapter(2)).as_str(), ids(Kind::Book).as_str()), ("a", "b", "c"));
    assert_eq!(page(Kind::Chapter(2)).unused, 1);
    let closing = |kind, digit: &str| Owned { kind, owner_key: OWNER.to_owned(), operation_id: digit.repeat(32) };
    assert!(matches!(db.write(|w| w.close_creation(&closing(Kind::Chapter(1), "b"))), Closing::Unchanged(None)));
    assert!(matches!(db.write(|w| w.close_creation(&closing(Kind::Chapter(2), "b"))), Closing::Closed));
    let closed = Claims::new(Kind::Chapter(2), &"b".repeat(32), GENERATION, OWNER, 1, Capability::Deliver).unwrap();
    assert_eq!(receipt(deliver(&mut db, &closed, "a", FP)).state, "closed");
}

#[test]
fn a_read_tells_the_shelf_a_book_and_everything_in_it_in_order() {
    let db = shelf();
    let brief = |read: Vec<Value>| -> Vec<String> { read.iter().map(|record| format!("{}:{}", record[0], record[1])).collect() };
    let every = records(|out| db.store.browse_books(out, false));
    assert_eq!(every[0].as_array().unwrap().len(), 6);
    assert_eq!((&every[0][1], &every[0][2], &every[0][3], &every[0][5]), (&json!(1), &json!("Atlas"), &json!(0), &json!("before")));
    assert_eq!(brief(every), ["70:1", "70:2", "70:3"]);
    assert_eq!(brief(records(|out| db.store.browse_books(out, true))), ["70:1", "71:11", "71:12", "70:2", "70:3"]);
    assert_eq!(brief(records(|out| db.store.browse_book(out, 1, true))), ["70:1", "71:11", "71:12"]);
    assert_eq!(brief(records(|out| db.store.browse_book(out, 2, false))), ["70:2"]);
    assert!(records(|out| db.store.browse_book(out, 9, true)).is_empty());
    let chapter = records(|out| db.store.browse_chapter(out, 11));
    assert_eq!(chapter[0].as_array().unwrap()[..5], [json!(71), json!(11), json!(1), json!("North"), json!(0)]);
    assert_eq!(brief(chapter), ["71:11", "70:1"]);
    assert!(records(|out| db.store.browse_chapter(out, 9)).is_empty());

    let read = records(|out| db.store.browse_contents(out, 1));
    let shown: Vec<Value> = read.iter().map(|record| json!([record[0], record[1], record[2]])).collect();
    assert_eq!(
        json!(shown),
        json!([
            [70, 1, "Atlas"], [73, "page", 21], [72, 21, 1], [73, "chapter", 11], [71, 11, 1], [72, 23, 1], [72, 22, 1],
            [73, "chapter", 12], [71, 12, 1], [73, "page", 24], [72, 24, 1], [74, 0, null],
        ])
    );
    let page = read[2].as_array().unwrap();
    assert_eq!((page.len(), &page[3], &page[4], &page[5]), (8, &Value::Null, &json!("Preface"), &json!(5)), "without its text");
    assert_eq!(brief(records(|out| db.store.browse_contents(out, 9))), ["74:0"]);

    // Only of Pages the Book holds, in the order asked for.
    let texts = records(|out| db.store.browse_page_texts(out, 1, &[22, 21, 99]));
    assert_eq!(json!(texts), json!([[75, 22, "two"], [75, 21, "# Hello"]]));
    assert!(records(|out| db.store.browse_page_texts(out, 2, &[22])).is_empty());
}

#[test]
fn a_read_tells_what_has_no_place_in_the_contents() {
    let db = shelf();
    let unplaced = |book| records(|out| db.store.browse_contents(out, book)).last().unwrap()[1].as_i64().unwrap();
    for (broken, expected) in [
        ("DELETE FROM book_contents WHERE item_id = 12", (1, 0)),
        ("DELETE FROM book_contents WHERE item_id = 24", (2, 0)),
        // A Page in a Chapter of another Book is out of place in both.
        ("INSERT INTO notes (id, book_id, chapter_id, title) VALUES (31, 2, 11, 'x')", (3, 1)),
    ] {
        db.conn().execute_batch(broken).unwrap();
        assert_eq!((unplaced(1), unplaced(2)), expected, "{broken}");
    }
    // An entry of nothing is told as an entry followed by nothing.
    db.conn().execute_batch("PRAGMA foreign_keys = OFF; INSERT INTO book_contents VALUES (3, 'chapter', 77, 4)").unwrap();
    assert_eq!(json!(records(|out| db.store.browse_contents(out, 3))[1..]), json!([[73, "chapter", 77, 4], [74, 0]]));
}
