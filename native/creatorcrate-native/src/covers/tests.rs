//! Covers end to end: real files, the application's own schema, a real engine and
//! its write owner.

use std::cell::Cell;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

use super::storage::{OPERATION_BYTES, Recovered, UNUSED, recover};
use super::*;
use crate::archive::tests::waiting_token;
use crate::category::tests::terminal;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Limits, Work};
use crate::persistence::Store;
use crate::persistence::creation::tests::Db;
use crate::persistence::tests::GENERATION;
use crate::persistence::transfer::tests::{book, page, revision};
use crate::projects::storage::fault;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0];
const WEBP: &[u8] = b"RIFF\x10\0\0\0WEBPVP8 ";

struct Fixture {
    db: Db,
    installation: PathBuf,
    composition: Arc<Composition>,
    engine: Arc<Engine>,
    submissions: Cell<u64>,
    _roots: Scratch,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fault::clear(&self.root());
    }
}

/// An operation's name of itself.
fn operation(digit: char) -> String {
    digit.to_string().repeat(64)
}

/// An image that begins as `first` and holds `rest`.
fn image(first: &[u8], rest: &str) -> Vec<u8> {
    [first, rest.as_bytes()].concat()
}

/// The staging of `bytes` for the operation `a`, declared truthfully.
fn stage(bytes: &[u8], media_type: &str, extension: &str) -> Value {
    json!({
        "operation": "stage", "staged_for": operation('a'), "mime_type": media_type, "extension": extension, "size_bytes": bytes.len(),
        "width": 4, "height": 3, "sha256": *crate::authentication::lower_hex(&Sha256::digest(bytes)),
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::losing(&[])
    }

    fn losing(lost: &[bool]) -> Fixture {
        let db = Db::new();
        let roots = Scratch::new();
        let installation = roots.subdir("app");
        std::fs::create_dir_all(installation.join("assets")).unwrap();
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects")
            .unwrap()
            .with_covers(Arc::new(Covers::new(&installation)));
        let engine = Arc::new(Engine::new(Limits { execution_threads: 4, waiting_jobs: 64, ..Limits::qualification_of_projects() }).unwrap());
        let mut store = Store::open_expecting(&db.path, GENERATION).unwrap();
        store.lose_confirmations(lost);
        engine.start_writer_with(store).unwrap();
        Fixture { db, installation, composition: Arc::new(composition), engine, submissions: Cell::default(), _roots: roots }
    }

    fn root(&self) -> PathBuf {
        self.installation.join("assets")
    }

    fn covers(&self) -> &Arc<Covers> {
        self.composition.covers().unwrap()
    }

    fn submit(&self, specification: &Value, admission: SpecificationAuthority) -> u64 {
        self.submissions.set(self.submissions.get() + 1);
        let work = Work::Continuation(Box::new(Covering::new(Arc::clone(&self.composition))));
        let id = self.engine.submit_gated(self.submissions.get(), GRANT, work).unwrap().id;
        let bytes = specification.to_string().into_bytes();
        let declared = Some(Declared { bytes: bytes.len(), paths: 0 });
        self.engine.proceed_admitted(id, &waiting_token(&self.engine, id), declared, 0, &bytes, true, admission).unwrap();
        id
    }

    fn told(&self, job: u64) -> Value {
        let settled = terminal(&self.engine, job);
        let told = summary(settled.result.as_ref().unwrap_or_else(|| panic!("{settled:?}"))).unwrap()[KIND].clone();
        assert_eq!(settled.state == JobState::Succeeded, matches!(told["outcome"].as_str(), Some("done" | "refused")), "{told}");
        self.engine.release(job).unwrap();
        told
    }

    fn admitted(&self, specification: &Value, admission: SpecificationAuthority) -> Value {
        self.told(self.submit(specification, admission))
    }

    fn run(&self, specification: &Value) -> Value {
        self.admitted(specification, SpecificationAuthority::Unbound)
    }

    /// The name of `bytes`, staged for the operation `a`.
    fn staged(&self, bytes: &[u8], media_type: &str, extension: &str) -> String {
        let told = self.run(&stage(bytes, media_type, extension));
        assert_eq!(ended(&told), DONE, "{told}");
        told["staged"].as_str().unwrap().to_owned()
    }

    fn png(&self, rest: &str) -> String {
        self.staged(&image(PNG, rest), "image/png", "png")
    }

    /// Adds a Book whose cover is a PNG that holds `rest`: its id and the
    /// cover's.
    fn covered(&self, title: &str, rest: &str) -> (i64, String) {
        let told = self.run(&create(title, &self.png(rest)));
        assert_eq!(ended(&told), DONE, "{told}");
        (told["record"]["id"].as_i64().unwrap(), told["managed"].as_str().unwrap().to_owned())
    }

    /// Everything beneath the managed root but its two directories.
    fn files(&self) -> Vec<String> {
        fn walk(root: &std::path::Path, at: &std::path::Path, into: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(at) else { return };
            for entry in entries {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().to_str().unwrap().to_owned();
                if path.is_dir() && !path.is_symlink() {
                    if name.contains('/') {
                        into.push(format!("{name}/"));
                    }
                    walk(root, &path, into);
                } else {
                    into.push(name);
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.root(), &self.root(), &mut files);
        files.sort();
        files
    }

    /// The published images of `ids`, and nothing else, are there.
    fn holds(&self, ids: &[&str]) {
        let mut expected: Vec<String> = ids.iter().flat_map(|id| [format!("book-covers/{id}/"), format!("book-covers/{id}/source.png")]).collect();
        expected.sort();
        assert_eq!(self.files(), expected);
    }

    /// `Book:cover` of every Book.
    fn shelf(&self) -> String {
        self.db
            .text(
                "SELECT COALESCE(group_concat(told), '') FROM (SELECT b.title || ':' || COALESCE(p.asset_id, p.managed_asset_id, '-') AS told
                 FROM books b LEFT JOIN book_primary_images p ON p.book_id = b.id ORDER BY b.sort_order)",
            )
            .unwrap()
    }

    /// Nothing a job reserved is left.
    fn idle(&self) {
        self.idle_but_for(0);
    }

    /// Likewise, but for what the record of an import still tells.
    fn idle_but_for(&self, told: u64) {
        for (resource, held) in [(Resource::Structures, told), (Resource::DatabaseRequests, 0), (Resource::Specifications, 0)] {
            assert_eq!(self.engine.resources().in_use(resource), Need::new(0, held), "{resource:?}");
        }
    }

    fn recover(&self) -> Recovered {
        let store = Store::open(&self.db.path).unwrap();
        recover(&self.root(), |id| store.records_managed(id).map_err(std::io::Error::other)).unwrap()
    }
}

fn create(title: &str, cover: &str) -> Value {
    json!({ "operation": "create_book", "staged_for": operation('a'), "title": title, "cover": cover })
}

fn update(book: i64, title: Option<&str>, expected: Value, cover: &str) -> Value {
    let mut update = json!({ "operation": "update_book", "staged_for": operation('a'), "book": book, "expected": expected, "cover": cover });
    if let Some(title) = title {
        update["title"] = title.into();
    }
    update
}

fn import(books: &[Value]) -> Value {
    json!({ "operation": "import_books", "staged_for": operation('a'), "books": books })
}

fn bringing(title: &str, cover: &str) -> Value {
    let mut bringing = book(title, vec![]);
    bringing["cover"] = json!({ "staged": cover });
    bringing
}

fn ended(told: &Value) -> (&str, Option<&str>) {
    (told["outcome"].as_str().unwrap(), told["code"].as_str())
}

const DONE: (&str, Option<&str>) = ("done", None);

#[test]
fn a_staged_image_becomes_the_cover_of_a_new_book() {
    let fx = Fixture::new();
    std::fs::remove_dir(fx.root()).unwrap();
    for (at, (first, media_type, extension)) in
        [(PNG, "image/png", "png"), (JPEG, "image/jpeg", "jpg"), (WEBP, "image/webp", "webp")].into_iter().enumerate()
    {
        // Longer than what is decoded at a time, and of every length modulo 3.
        let bytes = image(first, &"x".repeat(100_000 + at));
        let cover = fx.staged(&bytes, media_type, extension);
        let source = fx.root().join(format!(".staging/cover-{cover}/source"));
        assert_eq!(std::fs::read(&source).unwrap(), bytes);
        assert_eq!(source.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let told = fx.run(&create(&format!(" Book {at} "), &cover));
        assert_eq!((ended(&told), &told["managed"], &told["retitled"], &told["generation"]), (DONE, &json!(cover), &json!(true), &json!(GENERATION)), "{told}");
        assert_eq!((&told["record"]["title"], &told["record"]["sort_order"]), (&json!(format!("Book {at}")), &json!(at)));
        let key = format!("book-covers/{cover}/source.{extension}");
        let published = fx.root().join(&key);
        assert_eq!(std::fs::read(&published).unwrap(), bytes);
        assert_eq!(published.parent().unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!source.parent().unwrap().exists());
        assert_eq!(
            fx.db.text(&format!("SELECT json_array(storage_key, namespace, mime_type, size_bytes, width, height, sha256) FROM managed_assets WHERE id = '{cover}'")),
            Some(json!([key, "book-covers", media_type, bytes.len(), 4, 3, *crate::authentication::lower_hex(&Sha256::digest(&bytes))]).to_string())
        );
        assert_eq!(fx.db.text(&format!("SELECT managed_asset_id FROM book_primary_images WHERE book_id = {}", told["record"]["id"])).unwrap(), cover);
    }
    assert_eq!(fx.root().metadata().unwrap().permissions().mode() & 0o777, 0o700);
    fx.idle();
}

#[test]
fn bytes_that_are_not_what_was_declared_leave_nothing() {
    let fx = Fixture::new();
    let bytes = image(PNG, "real");
    let wrong = |name: &str, value: Value| {
        let mut wrong = stage(&bytes, "image/png", "png");
        wrong[name] = value;
        wrong
    };
    let encoded = |bytes: &[u8]| json!(base64::engine::general_purpose::STANDARD.encode(bytes));
    let other = image(PNG, "fake");
    let mut refused = vec![
        wrong("sha256", json!(operation('0'))),
        wrong("size_bytes", json!(bytes.len() + 1)),
        wrong("size_bytes", json!(bytes.len() + 3)),
        wrong("size_bytes", json!(1)),
        wrong("data", encoded(&other)),
        wrong("data", json!("")),
        wrong("data", json!("*".repeat(16))),
    ];
    // What each format begins as, declared as each other one.
    for (first, own) in [(PNG, "png"), (JPEG, "jpg"), (WEBP, "webp"), (b"GIF89a", "gif"), (b"<svg xmlns=", "svg"), (b"RIFF\0\0\0\0WAVE", "wav")] {
        for (media_type, extension) in [("image/png", "png"), ("image/jpeg", "jpg"), ("image/webp", "webp")] {
            if own != extension {
                refused.push(stage(&image(first, "some more bytes"), media_type, extension));
            }
        }
    }
    for specification in &refused {
        assert_eq!(ended(&fx.run(specification)), ("refused", Some(INVALID)), "{specification}");
    }
    let invalid = [
        wrong("mime_type", json!("image/gif")),
        wrong("extension", json!("jpg")),
        wrong("extension", json!("jpeg")),
        wrong("extension", json!("../png")),
        wrong("size_bytes", json!(0)),
        wrong("size_bytes", json!(storage::COVER_BYTES + 1)),
        wrong("size_bytes", json!(1.5)),
        wrong("width", json!(0)),
        wrong("height", json!(16_385)),
        wrong("sha256", json!(operation('A'))),
        wrong("sha256", json!("0")),
        wrong("data", json!(7)),
        wrong("staged_for", json!("a")),
        wrong("staged_for", json!(operation('A'))),
        wrong("operation", json!("other")),
    ];
    for specification in invalid {
        let job = fx.submit(&specification, SpecificationAuthority::Unbound);
        let settled = terminal(&fx.engine, job);
        assert!(matches!(settled.state, JobState::Failed(_)) && settled.result.is_none(), "{specification} {settled:?}");
        fx.engine.release(job).unwrap();
    }
    let sides = |width: i64, height: i64| Image::of("image/png", "png", 9, [width, height], operation('0')).is_some();
    assert!(sides(16_384, 2_441) && !sides(16_384, 2_442) && !sides(-1, -1));
    assert_eq!(fx.files(), Vec::<String>::new());
    assert_eq!(fx.covers().discard(&claim('a')), 0);
    fx.idle();
}

fn claim(operation_named: char) -> Claim {
    Claim { owner: None, operation: operation(operation_named), generation: GENERATION.to_owned() }
}

#[test]
fn a_staged_image_is_only_its_requesters_and_its_operations() {
    let fx = Fixture::new();
    let owner = SpecificationAuthority::Authorized(Bound::DeletedPages(crate::authentication::security::tests_page_undo_owner()));
    let told = fx.admitted(&stage(&image(PNG, "own"), "image/png", "png"), owner);
    assert_eq!(ended(&told), DONE);
    let cover = told["staged"].as_str().unwrap();
    let unavailable = ("refused", Some(UNAVAILABLE));
    // Another requester, and one of whom nothing is known.
    assert_eq!(ended(&fx.run(&create("Stolen", cover))), unavailable);
    assert_eq!(ended(&fx.admitted(&create("Stolen", cover), SpecificationAuthority::Authorized(Bound::Nothing))), unavailable);
    // Its own, for another operation.
    for mut other in [create("Other", cover), update(1, None, json!(null), cover), import(&[bringing("Other", cover)])] {
        other["staged_for"] = json!(operation('b'));
        assert_eq!(ended(&fx.admitted(&other, owner)), unavailable);
    }
    // What another discards is not touched, nor is what is named with one that
    // is not there or named twice.
    assert_eq!(fx.run(&json!({ "operation": "discard", "staged_for": operation('a') }))["discarded"], 0);
    let absent = "00000000-0000-4000-8000-000000000000";
    for second in [cover, absent] {
        assert_eq!(ended(&fx.admitted(&import(&[bringing("One", cover), bringing("Two", second)]), owner)), unavailable);
    }
    for name in [absent, "", "../../x", "/etc/passwd"] {
        assert_eq!(ended(&fx.admitted(&create("None", name), owner)), unavailable);
    }
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM books"), 0);
    assert_eq!(ended(&fx.admitted(&create("Own", cover), owner)), DONE);
    // It is used once.
    assert_eq!(ended(&fx.admitted(&create("Again", cover), owner)), unavailable);
    assert_eq!(fx.shelf(), format!("Own:{cover}"));
    fx.holds(&[cover]);
    // What was staged beside another database is not this one's.
    let before = fx.png("before");
    assert!(fx.covers().take(&Claim { generation: "another".to_owned(), ..claim('a') }, std::slice::from_ref(&before)).is_none());
    fx.composition.set_generation(GENERATION);
    assert_eq!(ended(&fx.run(&create("Before", &before))), unavailable);
    fx.holds(&[cover]);
    fx.idle();
}

#[test]
fn a_replaced_cover_keeps_its_image_and_a_refused_one_is_taken_away() {
    let fx = Fixture::new();
    let (book, first) = fx.covered("Atlas", "first");
    let told = fx.run(&update(book, Some(" Atlas II "), json!({ "managed": first }), &fx.png("second")));
    let second = told["managed"].as_str().unwrap().to_owned();
    assert_eq!((ended(&told), &told["record"]["title"], &told["retitled"]), (DONE, &json!("Atlas II"), &json!(true)), "{told}");
    fx.holds(&[&first, &second]);

    fx.db.conn().execute("UPDATE books SET updated_at = 'before'", []).unwrap();
    let title = |message: &str| json!({ "title": message });
    for (specification, code, fields) in [
        (update(book, Some("New"), json!(null), "?"), "STALE_SOURCE", json!(null)),
        (update(book, Some("New"), json!({ "managed": first }), "?"), "STALE_SOURCE", json!(null)),
        (update(book, Some("New"), json!({ "asset": 90 }), "?"), "STALE_SOURCE", json!(null)),
        (update(book, Some(" "), json!({ "managed": first }), "?"), "BOOK_INVALID", title("Title is required.")),
        (update(book, Some(&"x".repeat(201)), json!({ "managed": second }), "?"), "BOOK_INVALID", title("Title must be 200 characters or fewer.")),
        (update(99, Some(" "), json!(null), "?"), "BOOK_NOT_FOUND", json!(null)),
        (create(" ", "?"), "BOOK_INVALID", title("Title is required.")),
    ] {
        let mut specification = specification;
        specification["cover"] = json!(fx.png("refused"));
        let told = fx.run(&specification);
        assert_eq!((ended(&told), &told["fields"]), (("refused", Some(code)), &fields), "{specification}");
        fx.holds(&[&first, &second]);
    }
    assert_eq!(fx.db.text("SELECT title || updated_at FROM books").unwrap(), "Atlas IIbefore", "a refusal writes nothing");
    assert_eq!(fx.db.number("SELECT COUNT(*) FROM managed_assets"), 2);

    // Without a title it keeps its own.
    let told = fx.run(&update(book, None, json!({ "managed": second }), &fx.png("third")));
    assert_eq!((ended(&told), &told["record"]["title"], &told["retitled"]), (DONE, &json!("Atlas II"), &json!(false)), "{told}");
    assert_ne!(told["record"]["updated_at"], "before");
    fx.idle();
}

/// An archive's plan: a Book with a cover of its own, one that links an asset,
/// one without any and another with its own.
fn archive(first: &str, second: &str) -> Vec<Value> {
    let mut linking = book("Linking", vec![]);
    linking["cover"] = json!(["q", "a.png"]);
    let pages = vec![page("Page", "text", &["q", "p"], &[], vec![revision("old", &["q", "p"], &[])])];
    let mut own = book("First", pages);
    own["cover"] = json!({ "staged": first });
    vec![own, linking, book("Bare", vec![]), bringing("Second", second)]
}

#[test]
fn an_archive_is_imported_with_its_covers_or_not_at_all() {
    let fx = Fixture::new();
    fx.db.conn().execute("UPDATE assets SET mime_type = 'image/png' WHERE id = 90", []).unwrap();
    let (_, earlier) = fx.covered("Second", "earlier");

    // One fails after both images are in their places and Books are written.
    fx.db.conn().execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON books WHEN NEW.title LIKE 'Second-%' BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    let covers = [fx.png("one"), fx.png("two")];
    assert_eq!(ended(&fx.run(&import(&archive(&covers[0], &covers[1])))), ("failed", Some(DATABASE)));
    fx.holds(&[&earlier]);
    fx.db.conn().execute_batch("DROP TRIGGER refuse; UPDATE assets SET is_present = 0 WHERE id = 90").unwrap();
    // One is refused.
    let covers = [fx.png("one"), fx.png("two")];
    assert_eq!(ended(&fx.run(&import(&archive(&covers[0], &covers[1])))), ("refused", Some("PROJECT_COVER_CHANGED")));
    fx.holds(&[&earlier]);
    assert_eq!((fx.shelf(), fx.db.number("SELECT COUNT(*) FROM managed_assets")), (format!("Second:{earlier}"), 1));

    fx.db.conn().execute("UPDATE assets SET is_present = 1 WHERE id = 90", []).unwrap();
    let covers = [fx.png("one"), fx.png("two")];
    let told = fx.run(&import(&archive(&covers[0], &covers[1])));
    assert_eq!((ended(&told), told["books"].as_array().unwrap().len(), &told["books"][3][1]), (DONE, 4, &json!(1)), "{told}");
    assert_eq!(fx.shelf(), format!("Second:{earlier},First:{},Linking:90,Bare:-,Second-1:{}", covers[0], covers[1]));
    fx.holds(&[&earlier, &covers[0], &covers[1]]);
    assert_eq!(std::fs::read(fx.root().join(format!("book-covers/{}/source.png", covers[1]))).unwrap(), image(PNG, "two"));
    // Connections named in no order are kept ascending.
    let ids: Vec<i64> = serde_json::from_str(&fx.db.text("SELECT project_ids_json FROM note_revisions").unwrap()).unwrap();
    assert!(ids.len() == 2 && ids[0] < ids[1], "{ids:?}");
    fx.idle_but_for(Import::of(import(&archive("", "")).to_string().as_bytes()).unwrap().told_bytes());
}

/// An import that brings none is the other kind's, and none is taken by it.
#[test]
fn an_import_without_a_cover_of_its_own_is_not_this_jobs() {
    let fx = Fixture::new();
    let job = fx.submit(&import(&[book("Bare", vec![])]), SpecificationAuthority::Unbound);
    assert!(matches!(terminal(&fx.engine, job).state, JobState::Failed(_)));
    let brings = json!({ "operation": "import_books", "books": [bringing("One", "x")] }).to_string();
    assert!(crate::changes::Request::parse(brings.as_bytes(), SpecificationAuthority::Unbound).is_err());
}

#[test]
fn a_change_storage_refuses_leaves_nothing_of_it() {
    for point in ["make", "rename", "stage"] {
        let fx = Fixture::new();
        let (book, first) = fx.covered("Atlas", "first");
        let covers = [fx.png("one"), fx.png("two")];
        // The second image of two.
        let mut calls = 0;
        let area = if point == "make" { fx.root().join("book-covers") } else { fx.root() };
        fault::arm(&area, point, move |_| {
            calls += 1;
            calls == if point == "stage" { 1 } else { 2 }
        });
        if point == "stage" {
            assert_eq!(ended(&fx.run(&stage(&image(PNG, "x"), "image/png", "png"))), ("failed", Some(STORAGE)));
            fx.covers().discard(&claim('a'));
        } else {
            assert_eq!(ended(&fx.run(&import(&archive(&covers[0], &covers[1])))), ("failed", Some(STORAGE)), "{point}");
        }
        fx.holds(&[&first]);
        assert_eq!(fx.shelf(), format!("Atlas:{first}"));
        fault::clear(&area);
        assert_eq!(ended(&fx.run(&update(book, None, json!({ "managed": first }), &fx.png("again")))), DONE);
        fx.idle();
    }
}

#[test]
fn a_staged_file_that_was_changed_is_not_published() {
    let fx = Fixture::new();
    let cover = fx.png("true");
    std::fs::write(fx.root().join(format!(".staging/cover-{cover}/source")), image(PNG, "fake")).unwrap();
    assert_eq!(ended(&fx.run(&create("Changed", &cover))), ("failed", Some(STORAGE)));
    assert_eq!((fx.files(), fx.shelf()), (vec![], String::new()));
}

/// What cannot be taken away is told, and the next start takes it away.
#[test]
fn an_image_that_stays_behind_is_found_by_the_next_start() {
    let fx = Fixture::new();
    let (book, first) = fx.covered("Atlas", "first");
    let cover = fx.png("stays");
    fault::arm(&fx.root(), "discard", |_| true);
    assert_eq!(ended(&fx.run(&update(book, None, json!(null), &cover))), ("recovery_required", None));
    assert_eq!(
        fx.files(),
        {
            let mut left: Vec<String> = [&first, &cover].iter().flat_map(|id| [format!("book-covers/{id}/"), format!("book-covers/{id}/source.png")]).collect();
            left.push(format!(".staging/cover-{cover}/"));
            left.sort();
            left
        },
        "its staging directory tells whose it was"
    );
    assert_eq!(fx.recover(), Recovered { cleared: 1, left: 0 });
    fx.holds(&[&first]);
    fx.idle();
}

#[test]
fn a_start_takes_away_what_was_never_recorded_and_nothing_else() {
    let fx = Fixture::new();
    let (_, recorded) = fx.covered("Atlas", "first");
    let write = |path: &str| {
        let path = fx.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    };
    let id = |digit: u8| format!("0000000{digit}-0000-4000-8000-000000000000");
    // Killed as it was staged, before and after its file was made, and as it
    // was published, before and after its directory was made and its file moved.
    std::fs::create_dir_all(fx.root().join(format!(".staging/cover-{}", id(1)))).unwrap();
    write(&format!(".staging/cover-{}/source", id(2)));
    write(&format!(".staging/cover-{}/source", id(3)));
    std::fs::create_dir_all(fx.root().join(format!("book-covers/{}", id(3)))).unwrap();
    std::fs::create_dir_all(fx.root().join(format!(".staging/cover-{}", id(4)))).unwrap();
    write(&format!("book-covers/{}/source.webp", id(4)));
    // Killed after its records were written.
    std::fs::create_dir_all(fx.root().join(format!(".staging/cover-{recorded}"))).unwrap();
    // Staged by the application itself, before Core did.
    write(".staging/operation-aB3xYz/source");
    let ours = 6;
    // Nobody's staging directory is what tells of these: they stay.
    let unknown = [format!("book-covers/{}/source.png", id(5)), ".staging/cover-x/source".to_owned(), ".staging/other".to_owned(), "file".to_owned()];
    unknown.iter().for_each(|path| write(path));
    assert_eq!(fx.recover(), Recovered { cleared: ours, left: 0 });
    let mut left = vec![format!("book-covers/{recorded}/"), format!("book-covers/{recorded}/source.png"), format!("book-covers/{}/", id(5)), ".staging/cover-x/".to_owned()];
    left.extend(unknown);
    left.sort();
    assert_eq!(fx.files(), left);
    assert_eq!(fx.recover(), Recovered::default());

    // Something is with it that is not its own: it is told of, and stays.
    write(&format!("book-covers/{}/notes.txt", id(6)));
    write(&format!(".staging/cover-{}/source", id(6)));
    assert_eq!(fx.recover(), Recovered { cleared: 0, left: 1 });
    assert!(fx.root().join(format!("book-covers/{}/notes.txt", id(6))).exists());
    // Without an answer of the records nothing is touched.
    let before = fx.files();
    assert!(recover(&fx.root(), |_| Err(std::io::Error::other("no answer"))).is_err());
    assert_eq!(fx.files(), before);
}

#[test]
fn a_start_follows_no_link() {
    let fx = Fixture::new();
    let outside = fx.installation.join("outside");
    std::fs::create_dir_all(outside.join("cover-00000001-0000-4000-8000-000000000000")).unwrap();
    std::fs::write(outside.join("cover-00000001-0000-4000-8000-000000000000/source"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, fx.root().join(".staging")).unwrap();
    assert!(recover(&fx.root(), |_| Ok(false)).is_err());
    assert_eq!(ended(&fx.run(&stage(&image(PNG, "x"), "image/png", "png"))), ("failed", Some(STORAGE)));
    std::fs::remove_file(fx.root().join(".staging")).unwrap();
    std::fs::remove_dir(fx.root()).unwrap();
    assert_eq!(recover(&fx.root(), |_| Ok(false)).unwrap(), Recovered::default());
    std::os::unix::fs::symlink(&outside, fx.root()).unwrap();
    assert!(recover(&fx.root(), |_| Ok(false)).is_err());
    assert_eq!(ended(&fx.run(&stage(&image(PNG, "x"), "image/png", "png"))), ("failed", Some(STORAGE)));
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    std::fs::remove_file(fx.root()).unwrap();
    std::fs::create_dir(fx.root()).unwrap();
}

#[test]
fn a_commit_that_was_not_confirmed_is_looked_up() {
    let fx = Fixture::losing(&[true]);
    let (book, cover) = fx.covered("Atlas", "first");
    assert_eq!(fx.shelf(), format!("Atlas:{cover}"));
    fx.holds(&[&cover]);
    assert_eq!(fx.db.number("SELECT id FROM books"), book);

    // What an import made can no longer be told, but it is all there.
    let fx = Fixture::losing(&[true]);
    let covers = [fx.png("one"), fx.png("two")];
    let told = fx.run(&import(&[bringing("One", &covers[0]), bringing("Two", &covers[1])]));
    assert_eq!(ended(&told), ("unknown", None), "{told}");
    assert_eq!(fx.shelf(), format!("One:{},Two:{}", covers[0], covers[1]));
    fx.holds(&[&covers[0], &covers[1]]);
    fx.idle();
}

/// Every image that is in its place when it is stopped goes again.
#[test]
fn a_stopped_import_leaves_nothing() {
    let fx = Fixture::new();
    let covers = [fx.png("one"), fx.png("two"), fx.png("three")];
    let job = Arc::new(Mutex::new(None::<u64>));
    let (engine, known) = (Arc::clone(&fx.engine), Arc::clone(&job));
    let mut moved = 0;
    fault::arm(&fx.root(), "moved", move |_| {
        moved += 1;
        if moved == 2 {
            let job = loop {
                if let Some(job) = *known.lock().unwrap() {
                    break job;
                }
                std::thread::yield_now();
            };
            engine.cancel(job).unwrap();
        }
        false
    });
    let books: Vec<Value> = covers.iter().map(|cover| bringing("Book", cover)).collect();
    let submitted = fx.submit(&import(&books), SpecificationAuthority::Unbound);
    *job.lock().unwrap() = Some(submitted);
    let settled = terminal(&fx.engine, submitted);
    assert_ne!(settled.state, JobState::Succeeded, "{settled:?}");
    fx.engine.release(submitted).unwrap();
    assert_eq!((fx.files(), fx.shelf()), (vec![], String::new()));
    fx.idle();
}

/// A job may end without being told what its transaction did, as when the
/// session ends: an image that may be recorded is not taken away then.
#[test]
fn an_image_whose_records_are_being_written_outlives_its_job() {
    let fx = Fixture::new();
    let bytes = image(PNG, "x");
    let staged = || {
        let digest = crate::authentication::lower_hex(&Sha256::digest(&bytes)).to_string();
        let declared = Image::of("image/png", "png", bytes.len() as i64, [1, 1], digest).unwrap();
        let mut staged = Staged::stage(&fx.root(), declared, &base64::engine::general_purpose::STANDARD.encode(&bytes), None).unwrap();
        staged.publish().unwrap();
        staged
    };
    drop(staged());
    assert_eq!(fx.files(), Vec::<String>::new());
    let mut recording = staged();
    recording.record_now();
    let id = recording.id().to_owned();
    drop(recording);
    let left = [format!(".staging/cover-{id}/"), format!("book-covers/{id}/"), format!("book-covers/{id}/source.png")];
    assert_eq!(fx.files(), left);
    assert_eq!(fx.recover(), Recovered { cleared: 1, left: 0 });
    assert_eq!(fx.files(), Vec::<String>::new());
    let mut refused = staged();
    refused.record_now();
    assert!(refused.withdraw());
    assert_eq!(fx.files(), Vec::<String>::new());
}

#[test]
fn what_no_operation_uses_goes() {
    let fx = Fixture::new();
    let mut other = stage(&image(PNG, "other"), "image/png", "png");
    other["staged_for"] = json!(operation('b'));
    fx.png("one");
    fx.png("two");
    let kept = fx.run(&other)["staged"].as_str().unwrap().to_owned();
    let told = fx.run(&json!({ "operation": "discard", "staged_for": operation('a') }));
    assert_eq!((ended(&told), &told["discarded"]), (DONE, &json!(2)));
    assert_eq!(fx.files(), [format!(".staging/cover-{kept}/"), format!(".staging/cover-{kept}/source")]);

    // After a while, with another database, and with the session.
    let now = Instant::now();
    assert_eq!((fx.covers().expire(now), fx.covers().expire(now + UNUSED + UNUSED)), (0, 1));
    assert_eq!(fx.files(), Vec::<String>::new());
    fx.png("three");
    fx.composition.set_generation(GENERATION);
    assert_eq!(fx.files(), Vec::<String>::new());
    fx.png("four");
    fx.covers().close();
    assert_eq!(fx.files(), Vec::<String>::new());
    // Nothing is kept any more.
    assert_eq!(ended(&fx.run(&stage(&image(PNG, "five"), "image/png", "png"))), ("failed", Some(STORAGE)));
    assert_eq!(fx.files(), Vec::<String>::new());
    fx.idle();
}

#[test]
fn an_operation_stages_as_much_as_an_archive_may_hold() {
    let fx = Fixture::new();
    let staged = |claim: Claim, size: usize| {
        let bytes = image(PNG, &"x".repeat(size - PNG.len()));
        let declared = Image::of("image/png", "png", size as i64, [1, 1], crate::authentication::lower_hex(&Sha256::digest(&bytes)).to_string());
        let staged = Staged::stage(&fx.root(), declared.unwrap(), &base64::engine::general_purpose::STANDARD.encode(&bytes), None).unwrap();
        fx.covers().keep(claim, staged)
    };
    let most = storage::COVER_BYTES as usize;
    for _ in 0..OPERATION_BYTES / storage::COVER_BYTES {
        staged(claim('a'), most).unwrap();
    }
    let left = (OPERATION_BYTES % storage::COVER_BYTES) as usize;
    assert_eq!(staged(claim('a'), left + 1), Err(Unkept::TooMuch));
    staged(claim('a'), left).unwrap();
    assert_eq!(staged(claim('a'), 16), Err(Unkept::TooMuch));
    // Another has its own share, of as many covers as an archive has Books.
    for _ in 0..storage::OPERATION_COVERS {
        staged(claim('b'), 16).unwrap();
    }
    assert_eq!(staged(claim('b'), 16), Err(Unkept::TooMuch));
    assert_eq!(fx.files().len(), 2 * (7 + storage::OPERATION_COVERS));
    // One over the limit is told so before it is written.
    assert_eq!(ended(&fx.run(&stage(&image(PNG, "one more"), "image/png", "png"))), ("refused", Some(TOO_MUCH)));
    assert_eq!((fx.covers().discard(&claim('a')), fx.covers().clear()), (7, storage::OPERATION_COVERS));
    assert_eq!(fx.files(), Vec::<String>::new());
}
