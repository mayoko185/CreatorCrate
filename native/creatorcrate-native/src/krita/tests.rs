//! Selections of Krita documents end to end: real files, the application's own
//! schema, a real engine and its write owner, with a stand-in for the codec
//! adapter, or the adapter itself where the environment names it.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::archive::tests::waiting_token;
use crate::assets::tests::{Fixture, PROJECT, change, ended, rename};
use crate::category::tests::terminal;
use crate::codec::tests::script;
use crate::jobs::{Engine, JobState, Limits, Work};
use crate::persistence::Store;

/// A path of a document whose storage reports no number for it.
pub(super) const WITHOUT_FILE_ID: &str = "-without-file-id";

const LONG: Duration = Duration::from_secs(30);
const MERGED: &str = r#"printf '{"quality":"merged"}'"#;
const DONE: (&str, Option<&str>) = ("done", None);
const CHANGED: (&str, Option<&str>) = ("refused", Some(SOURCE_CHANGED));
const UNSUPPORTED: (&str, Option<&str>) = ("refused", Some(ASSET_UNSUPPORTED));

struct Documents {
    fx: Fixture,
    codec: Arc<Codec>,
    submissions: Cell<u64>,
}

impl Documents {
    /// Document 1 at `art/a.kra` and image 2, two Books of which the first has
    /// the managed cover `m`, and a stand-in adapter that does `body`.
    fn new(body: &str) -> Documents {
        Documents::with(Fixture::new(), script(body, LONG))
    }

    fn with(fx: Fixture, codec: Codec) -> Documents {
        let documents = Documents { fx, codec: Arc::new(codec), submissions: Cell::new(1000) };
        documents.document(1, "art/a.kra");
        documents.fx.asset(2, "b.png");
        documents.fx.sql(
            "INSERT INTO books (id, title, sort_order) VALUES (1, 'Atlas', 1), (2, 'Birds', 2);
             INSERT INTO managed_assets (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
                 VALUES ('m', 'book-covers/m.png', 'book-covers', 'image/png', 1, 1, 1, printf('%064d', 0));
             INSERT INTO book_primary_images (book_id, managed_asset_id) VALUES (1, 'm');",
        );
        documents
    }

    fn document(&self, id: i64, path: &str) {
        self.fx.asset(id, path);
        self.fx.sql(&format!("UPDATE assets SET mime_type = 'application/x-krita' WHERE id = {id}"));
    }

    fn file(&self, path: &str) -> PathBuf {
        self.fx.root().join(path)
    }

    /// A file outside the project the stand-in adapter can leave something in.
    fn aside(&self, name: &str) -> PathBuf {
        self.fx.roots.path.join(name)
    }

    fn submit(&self, specification: &Value) -> u64 {
        submit(self.engine(), &self.fx.composition, &self.codec, &self.submissions, specification)
    }

    /// Renames the file of `asset` as another request does.
    fn renamed(&self, asset: i64, name: &str) {
        self.submissions.set(self.submissions.get() + 1);
        let told = change(self.engine(), &self.fx.composition, self.submissions.get(), &rename(asset, name));
        assert_eq!(ended(&told), DONE, "{told}");
    }

    fn engine(&self) -> &Arc<Engine> {
        &self.fx.engine
    }

    fn told(&self, job: u64) -> Value {
        let settled = terminal(self.engine(), job);
        let told = summary(settled.result.as_ref().unwrap_or_else(|| panic!("{settled:?}"))).unwrap()[KIND].clone();
        assert_eq!(settled.state == JobState::Succeeded, matches!(told["outcome"].as_str(), Some("done" | "refused")), "{told}");
        self.engine().release(job).unwrap();
        told
    }

    /// Carries out `specification`, after which nothing is held.
    fn run(&self, specification: &Value) -> Value {
        let told = self.told(self.submit(specification));
        self.idle();
        told
    }

    fn idle(&self) {
        self.fx.idle();
        for resource in [Resource::Codecs, Resource::StagedValidations] {
            assert_eq!(self.in_use(resource), Need::default(), "{resource:?}");
        }
    }

    fn in_use(&self, resource: Resource) -> Need {
        self.engine().resources().in_use(resource)
    }

    /// `project:asset:provenance` of the project, then `Book:cover` of each.
    fn selected(&self) -> String {
        self.fx
            .db
            .text(
                "SELECT COALESCE((SELECT project_id || ':' || asset_id || ':' || provenance FROM project_primary_images), '-') || ' '
                     || (SELECT group_concat(book_id || ':' || COALESCE(asset_id, managed_asset_id)) FROM book_primary_images)",
            )
            .unwrap()
    }

    fn until(&self, what: &str, holds: impl Fn() -> bool) {
        let deadline = Instant::now() + LONG;
        while !holds() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn submit(engine: &Engine, composition: &Arc<Composition>, codec: &Arc<Codec>, submissions: &Cell<u64>, specification: &Value) -> u64 {
    submissions.set(submissions.get() + 1);
    let work = Work::Continuation(Box::new(Selecting::new(Arc::clone(composition), Arc::clone(codec))));
    let id = engine.submit_gated(submissions.get(), GRANT, work).unwrap().id;
    let bytes = specification.to_string().into_bytes();
    engine.proceed(id, &waiting_token(engine, id), Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
    id
}

fn primary(asset: i64) -> Value {
    json!({ "operation": "select_primary_image", "project": PROJECT, "asset": asset })
}

fn cover(book: i64, asset: i64) -> Value {
    json!({ "operation": "select_cover", "book": book, "asset": asset })
}

fn expecting(book: i64, asset: i64, expected: Value) -> Value {
    let mut cover = cover(book, asset);
    cover["expected"] = expected;
    cover
}

/// The adapter is given its operation, the document's size and the document
/// itself, and no path or environment.
#[test]
fn a_document_with_a_merged_image_becomes_a_primary_image_and_a_cover() {
    let aside = crate::filesystem::workspace::tests::Scratch::new();
    let seen = aside.path.join("seen");
    let body = format!(r#"{{ printf '%s|' "$#" "$@"; cat; }} >> '{}'; {MERGED}"#, seen.display());
    let documents = Documents::new(&body);
    let told = documents.run(&primary(1));
    assert_eq!(
        told,
        json!({ "operation": "select_primary_image", "outcome": "done", "code": null, "id": 1, "changed": true, "project_id": PROJECT,
            "generation": crate::persistence::tests::GENERATION })
    );
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), "2|krita_merged_probe|9|art/a.kra", "its content is its name");
    assert_eq!(documents.run(&primary(1))["changed"], json!(false));

    let told = documents.run(&expecting(1, 1, json!({ "managed": "m" })));
    assert_eq!((ended(&told), &told["changed"], &told["project_id"]), (DONE, &json!(true), &json!(PROJECT)), "{told}");
    assert_eq!(documents.run(&cover(1, 1))["changed"], json!(false));
    assert_eq!(ended(&documents.run(&expecting(2, 1, Value::Null))), DONE);
    assert_eq!(documents.selected(), "20:1:manual 1:1,2:1");
    assert_eq!(documents.fx.db.number("SELECT count(*) FROM managed_assets"), 1, "a managed image outlives its selection");
}

/// Everything the records decide is told as it is for any other image, and
/// nothing is read for it.
#[test]
fn what_the_records_refuse_is_never_read() {
    let documents = Documents::new("echo read >&2; exit 1");
    documents.document(3, "art/c.kra");
    documents.fx.sql("UPDATE assets SET is_present = 0 WHERE id = 3");
    let before = documents.selected();
    for (specification, code) in [
        (json!({ "operation": "select_primary_image", "project": 999, "asset": 1 }), "project_not_found"),
        (primary(9), "ASSET_NOT_FOUND"),
        (primary(3), "ASSET_MISSING"),
        (primary(2), ASSET_UNSUPPORTED),
        (cover(9, 1), "BOOK_NOT_FOUND"),
        (cover(1, 9), "ASSET_NOT_FOUND"),
        (cover(1, 3), "ASSET_MISSING"),
        (cover(1, 2), ASSET_UNSUPPORTED),
        (expecting(1, 1, Value::Null), "STALE_SOURCE"),
        (expecting(1, 1, json!({ "managed": "n" })), "STALE_SOURCE"),
        (expecting(2, 1, json!({ "asset": 2 })), "STALE_SOURCE"),
    ] {
        assert_eq!(ended(&documents.run(&specification)), ("refused", Some(code)), "{specification}");
    }
    documents.fx.sql("UPDATE projects SET status = 'archived' WHERE id = 20");
    assert_eq!(ended(&documents.run(&primary(1))), ("refused", Some("project_archived")));
    assert_eq!(documents.selected(), before);
}

/// A Book may have the document of an archived project.
#[test]
fn a_document_of_an_archived_project_can_be_a_cover() {
    let documents = Documents::new(MERGED);
    documents.fx.sql("UPDATE projects SET status = 'archived' WHERE id = 20");
    assert_eq!(ended(&documents.run(&cover(2, 1))), DONE);
}

#[test]
fn a_specification_names_one_selection() {
    let documents = Documents::new(MERGED);
    for specification in [
        json!([]),
        json!({ "operation": "select_primary_image", "project": PROJECT }),
        json!({ "operation": "select_primary_image", "project": 0, "asset": 1 }),
        json!({ "operation": "select_primary_image", "project": "20", "asset": 1 }),
        json!({ "operation": "select_cover", "asset": 1 }),
        json!({ "operation": "select_cover", "book": 1, "asset": 1, "expected": 7 }),
        json!({ "operation": "clear_cover", "book": 1, "asset": 1 }),
    ] {
        let job = documents.submit(&specification);
        let settled = terminal(documents.engine(), job);
        assert!(matches!(settled.state, JobState::Failed(_)) && settled.result.is_none(), "{specification} {settled:?}");
        documents.engine().release(job).unwrap();
    }
    documents.idle();
    assert_eq!(documents.selected(), "- 1:m");
}

#[test]
fn a_document_without_a_merged_image_is_refused_and_an_adapter_without_an_answer_fails() {
    let documents = |body: &str, expected: (&str, Option<&str>)| {
        let documents = Documents::new(body);
        for specification in [primary(1), cover(1, 1)] {
            assert_eq!(ended(&documents.run(&specification)), expected, "{body}");
        }
        assert_eq!(documents.selected(), "- 1:m");
    };
    documents(r#"printf '{"quality":"thumbnail"}'"#, UNSUPPORTED);
    documents(r#"printf '{"quality":null}'"#, UNSUPPORTED);
    documents("exit 1", ("failed", None));
    documents("kill -SEGV $$", ("failed", None));
    documents("printf merged", ("failed", None));
    documents("printf '{}'", ("failed", None));
    documents(r#"printf '{"quality":"excellent"}'"#, ("failed", None));
    documents("head -c 100000 /dev/zero; sleep 30", ("failed", None));
}

/// The project's directory is proven its own before anything of it is read, and
/// no link is followed to the document.
#[test]
fn a_document_that_is_not_provenly_the_projects_own_is_never_read() {
    let marker = |documents: &Documents| documents.file(".creatorcrate-owner");
    let cases: [(&str, &dyn Fn(&Documents)); 10] = [
        ("no marker", &|d| std::fs::remove_file(marker(d)).unwrap()),
        ("another's marker", &|d| std::fs::write(marker(d), format!("creatorcrate-owner/1 {}\n", "b".repeat(64))).unwrap()),
        ("a broken marker", &|d| std::fs::write(marker(d), "creatorcrate-owner").unwrap()),
        ("a linked marker", &|d| {
            std::fs::rename(marker(d), d.aside("marker")).unwrap();
            std::os::unix::fs::symlink(d.aside("marker"), marker(d)).unwrap();
        }),
        ("no ownership", &|d| d.fx.sql("DELETE FROM project_directory_ownership")),
        ("no directory", &|d| d.fx.sql("UPDATE projects SET project_dir = NULL WHERE id = 20")),
        ("no file", &|d| std::fs::remove_file(d.file("art/a.kra")).unwrap()),
        ("a linked file", &|d| {
            std::fs::rename(d.file("art/a.kra"), d.file("art/real.kra")).unwrap();
            std::os::unix::fs::symlink("real.kra", d.file("art/a.kra")).unwrap();
        }),
        ("a linked directory", &|d| {
            std::fs::rename(d.file("art"), d.file("real")).unwrap();
            std::os::unix::fs::symlink("real", d.file("art")).unwrap();
        }),
        ("a directory in its place", &|d| {
            std::fs::remove_file(d.file("art/a.kra")).unwrap();
            std::fs::create_dir(d.file("art/a.kra")).unwrap();
        }),
    ];
    for (what, prepare) in cases {
        let aside = crate::filesystem::workspace::tests::Scratch::new();
        let read = aside.path.join("read");
        let documents = Documents::new(&format!("touch '{}'; {MERGED}", read.display()));
        prepare(&documents);
        for specification in [primary(1), cover(1, 1)] {
            assert_eq!(ended(&documents.run(&specification)), UNSUPPORTED, "{what}");
        }
        assert!(!read.exists(), "{what}");
        assert_eq!(documents.selected(), "- 1:m", "{what}");
    }
}

fn keep_time(path: &Path, bytes: &str) {
    let modified = std::fs::metadata(path).unwrap().modified().unwrap();
    std::fs::write(path, bytes).unwrap();
    File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
}

/// What was read is not what would be selected once its file is another one,
/// whatever the adapter found in it.
#[test]
fn a_document_that_changed_after_it_was_read_is_not_selected() {
    let cases: [(&str, &str, fn(&Path)); 8] = [
        ("written to", "art/a.kra", |root| std::fs::write(root.join("art/a.kra"), "another length").unwrap()),
        ("written to in the same length", "art/a.kra", |root| {
            std::thread::sleep(Duration::from_millis(20));
            std::fs::write(root.join("art/a.kra"), "art/b.kra").unwrap();
        }),
        ("replaced by one alike", "art/a.kra", |root| {
            let (path, new) = (root.join("art/a.kra"), root.join("art/new.kra"));
            std::fs::write(&new, "art/a.kra").unwrap();
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            File::options().write(true).open(&new).unwrap().set_modified(modified).unwrap();
            std::fs::rename(&new, &path).unwrap();
        }),
        ("deleted", "art/a.kra", |root| std::fs::remove_file(root.join("art/a.kra")).unwrap()),
        ("replaced by a link to itself", "art/a.kra", |root| {
            std::fs::rename(root.join("art/a.kra"), root.join("art/real.kra")).unwrap();
            std::os::unix::fs::symlink("real.kra", root.join("art/a.kra")).unwrap();
        }),
        ("in a directory without a marker", "art/a.kra", |root| std::fs::remove_file(root.join(".creatorcrate-owner")).unwrap()),
        ("in another directory", "art/a.kra", |root| {
            let old = root.with_file_name("old");
            std::fs::rename(root, &old).unwrap();
            std::fs::create_dir_all(root.join("art")).unwrap();
            for name in [".creatorcrate-owner", "art/a.kra"] {
                std::fs::rename(old.join(name), root.join(name)).unwrap();
            }
        }),
        ("alike in all but its content, on storage without file numbers", "art/a-without-file-id.kra", |root| {
            keep_time(&root.join("art/a-without-file-id.kra"), "art/b-without-file-id.kra");
        }),
    ];
    for (what, path, alter) in cases {
        for (body, specification) in [(MERGED, primary(4)), (MERGED, cover(1, 4)), (r#"printf '{"quality":null}'"#, primary(4)), ("exit 1", cover(2, 4))] {
            let documents = Documents::new(body);
            if path == "art/a.kra" {
                documents.fx.sql("UPDATE assets SET id = 4 WHERE id = 1");
            } else {
                documents.document(4, path);
            }
            let root = documents.fx.root();
            documents.fx.once("probed", {
                let root = root.clone();
                move || alter(&root)
            });
            assert_eq!(ended(&documents.run(&specification)), CHANGED, "{what} {body} {specification}");
            assert_eq!(documents.selected(), "- 1:m", "{what}");
        }
    }
}

#[test]
fn storage_without_file_numbers_is_no_reason_to_refuse_a_document() {
    let documents = Documents::new(MERGED);
    let path = "art/a-without-file-id.kra";
    documents.document(4, path);
    std::fs::write(documents.file(path), "x".repeat(3 * COMPARED_BYTES + 1)).unwrap();
    assert_eq!(ended(&documents.run(&primary(4))), DONE);
}

/// The records are decided anew in the transaction that selects.
#[test]
fn a_record_that_changed_after_the_last_look_refuses_the_selection() {
    let cover_of_managed = || expecting(1, 1, json!({ "managed": "m" }));
    for (sql, specification, code) in [
        ("UPDATE assets SET relative_path = 'art/z.kra' WHERE id = 1", primary(1), SOURCE_CHANGED),
        ("UPDATE assets SET source_generation = source_generation + 1 WHERE id = 1", cover(1, 1), SOURCE_CHANGED),
        ("UPDATE assets SET extension = 'png', mime_type = 'image/png' WHERE id = 1", primary(1), SOURCE_CHANGED),
        ("UPDATE projects SET project_dir = '000020-y' WHERE id = 20", cover(1, 1), SOURCE_CHANGED),
        ("DELETE FROM project_directory_ownership", primary(1), SOURCE_CHANGED),
        ("UPDATE projects SET archived_at = 'now' WHERE id = 20", primary(1), "project_archived"),
        ("UPDATE assets SET is_present = 0 WHERE id = 1", primary(1), "ASSET_MISSING"),
        ("UPDATE assets SET is_present = 0 WHERE id = 1", cover(1, 1), "ASSET_MISSING"),
        ("DELETE FROM assets WHERE id = 1", cover(1, 1), "ASSET_NOT_FOUND"),
        ("DELETE FROM books WHERE id = 1", cover(1, 1), "BOOK_NOT_FOUND"),
        ("UPDATE book_primary_images SET managed_asset_id = NULL, asset_id = 2 WHERE book_id = 1", cover_of_managed(), "STALE_SOURCE"),
    ] {
        let documents = Documents::new(MERGED);
        let path = documents.fx.db.path.clone();
        documents.fx.once("confirmed", move || {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(&format!("PRAGMA foreign_keys = ON; {sql}")).unwrap();
        });
        assert_eq!(ended(&documents.run(&specification)), ("refused", Some(code)), "{sql}");
        assert_eq!(documents.fx.db.number("SELECT count(*) FROM project_primary_images"), 0, "{sql}");
        assert_eq!(documents.fx.db.number("SELECT count(*) FROM book_primary_images WHERE asset_id = 1"), 0, "{sql}");
    }
}

/// A selection waits for its codec unit with no worker, no database request
/// unit and no transaction: other changes of the project, of the very document
/// too, go on beside it.
#[test]
fn a_selection_that_waits_for_the_codec_holds_up_nothing() {
    let documents = Documents::new(MERGED);
    let codecs = documents.engine().resources().capacities().get(Resource::Codecs).total;
    let taken = documents.engine().resources().reserve(Class::Ordinary, &[(Resource::Codecs, codecs)]).unwrap();
    let mut waiting: Vec<u64> = (0..8).map(|_| documents.submit(&cover(2, 1))).collect();
    // More than there are workers, each with its document open.
    documents.until("they wait for the codec", || documents.in_use(Resource::Structures).bytes >= 8 * FIXED_BYTES);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(documents.in_use(Resource::DatabaseRequests), Need::default());
    documents.renamed(2, "c.png");

    // One is stopped while it waits, and takes nothing with it.
    let stopped = waiting.pop().unwrap();
    documents.engine().cancel(stopped).unwrap();
    let settled = terminal(documents.engine(), stopped);
    assert!(matches!(settled.state, JobState::Failed(_)), "{settled:?}");
    assert_eq!(summary(settled.result.as_ref().unwrap()).unwrap()[KIND]["outcome"], json!("failed"));
    documents.engine().release(stopped).unwrap();
    assert_eq!(documents.selected(), "- 1:m");

    documents.renamed(1, "z.kra");
    drop(taken);
    for job in waiting {
        assert_eq!(ended(&documents.told(job)), CHANGED);
    }
    documents.idle();
}

/// With as many codec units as execution slots, documents that take long to be
/// read leave a slot for every other change.
#[test]
fn any_number_of_slow_documents_leaves_a_worker_for_other_changes() {
    let aside = crate::filesystem::workspace::tests::Scratch::new();
    let go = aside.path.join("go");
    let mut fx = Fixture::new();
    let limits = Limits { execution_threads: 4, waiting_jobs: 64, codec_slots: 4, ..Limits::qualification_of_projects() };
    let engine = Arc::new(Engine::new(limits).unwrap());
    engine.start_writer_with(Store::open_expecting(&fx.db.path, crate::persistence::tests::GENERATION).unwrap()).unwrap();
    fx.engine = engine;
    let documents = Documents::with(fx, script(&format!("until [ -e '{}' ]; do sleep 0.02; done; {MERGED}", go.display()), LONG));
    let jobs: Vec<u64> = (0..6).map(|_| documents.submit(&cover(2, 1))).collect();
    documents.until("three are read", || documents.in_use(Resource::Codecs) == Need::count(3));
    let began = Instant::now();
    for name in ["c.png", "d.png", "e.png"] {
        documents.renamed(2, name);
    }
    assert!(began.elapsed() < Duration::from_secs(5));
    assert_eq!(documents.in_use(Resource::Codecs), Need::count(3));
    std::fs::write(&go, "").unwrap();
    for job in jobs {
        assert_eq!(ended(&documents.told(job)), DONE);
    }
    documents.idle();
}

/// While the adapter runs its units are held and nothing else is; a stop ends it
/// and gives them back.
#[test]
fn a_running_adapter_holds_its_unit_alone_and_ends_with_its_job() {
    let documents = Documents::new("exec sleep 30");
    let job = documents.submit(&primary(1));
    documents.until("the adapter runs", || documents.in_use(Resource::Codecs) == Need::count(1));
    assert_eq!(documents.in_use(Resource::DatabaseRequests), Need::default());
    documents.renamed(2, "c.png");
    let began = Instant::now();
    documents.engine().cancel(job).unwrap();
    let settled = terminal(documents.engine(), job);
    assert!(matches!(settled.state, JobState::Failed(_)), "{settled:?}");
    assert!(began.elapsed() < Duration::from_secs(5));
    documents.engine().release(job).unwrap();
    documents.idle();
    assert_eq!(documents.selected(), "- 1:m");
}

/// What a selection that expects no managed cover holds of `Structures`, from
/// before it opens its document until it ends.
const HELD_BYTES: u64 = FIXED_BYTES + RUN_BYTES;

/// A job that waits for `needs`, tells that it was given them and ends.
struct Needing {
    needs: Vec<(Resource, Need)>,
    given: Sender<()>,
}

impl Continuation for Needing {
    fn kind(&self) -> &'static str {
        "needing"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let needs = std::mem::take(&mut self.needs);
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
            }
            Completion::Reserved(_) => Next::Done(self.given.send(()).map_err(|e| e.to_string())),
            other => Next::Done(Err(format!("unexpected {other:?}"))),
        }
    }
}

impl Documents {
    /// Takes all that ordinary work may have of `Structures` but `room` bytes.
    fn leaving(&self, room: u64) -> Reservation {
        let structures = self.engine().resources().capacities().get(Resource::Structures);
        let taken = structures.total.bytes - structures.protected.bytes - room;
        self.engine().resources().reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, taken))]).unwrap()
    }

    /// Submits a job that waits for `needs`, and what tells once it has them.
    fn needing(&self, needs: Vec<(Resource, Need)>) -> (u64, Receiver<()>) {
        self.submissions.set(self.submissions.get() + 1);
        let (given, told) = channel();
        let work = Work::Continuation(Box::new(Needing { needs, given }));
        // Under a grant of its own: only capacity is to hold it back.
        let grant = format!("needing-{}", self.submissions.get());
        (self.engine().submit(self.submissions.get(), &grant, work).unwrap().id, told)
    }

    fn waiting(&self, jobs: usize) {
        self.until("they wait", || self.engine().continuations().0 == jobs);
    }

    fn stopped(&self, job: u64) {
        self.engine().cancel(job).unwrap();
        let settled = terminal(self.engine(), job);
        assert!(matches!(settled.state, JobState::Failed(_)), "{settled:?}");
        assert_eq!(summary(settled.result.as_ref().unwrap()).unwrap()[KIND]["outcome"], json!("failed"));
        self.engine().release(job).unwrap();
    }
}

/// A generated operation asks for all of its settlement at once. After later
/// work was served past it, what it needs is kept for it: a selection that
/// asked for more `Structures` only now would wait behind it, and it for the
/// selection, for ever.
#[test]
fn a_generated_job_that_waits_for_what_a_selection_holds_does_not_hold_it_up() {
    let documents = Documents::new(MERGED);
    let planned = || crate::generated::resumable::Planned { path: 200, context: 200, items: 2 };
    let needs = crate::generated::resumable::needs::<crate::archive::CreateRequest>(128, std::iter::repeat_with(planned).take(64), 200);
    let need = needs.iter().find(|(resource, _)| *resource == Resource::Structures).unwrap().1.bytes;
    assert!(need > HELD_BYTES, "{need}");
    // It fits, but not beside a selection.
    let taken = documents.leaving(need);

    let ((arrived, opened), (go, wait)) = (channel(), channel::<()>());
    documents.fx.once("opened", move || {
        arrived.send(()).unwrap();
        let _ = wait.recv_timeout(LONG);
    });
    let selection = documents.submit(&primary(1));
    opened.recv_timeout(LONG).unwrap();
    let (generated, given) = documents.needing(needs);
    documents.waiting(1);
    let byte = || vec![(Resource::Structures, Need::new(0, 1))];
    let (past, served) = documents.needing(byte());
    served.recv_timeout(LONG).unwrap();
    let (behind, held_back) = documents.needing(byte());
    documents.waiting(2);
    thread::sleep(Duration::from_millis(50));
    assert!(held_back.try_recv().is_err(), "what the generated job needs is kept for it");
    assert!(given.try_recv().is_err(), "it waits for the selection");

    go.send(()).unwrap();
    assert_eq!(ended(&documents.told(selection)), DONE);
    given.recv_timeout(LONG).unwrap();
    held_back.recv_timeout(LONG).unwrap();
    for job in [generated, past, behind] {
        assert_eq!(terminal(documents.engine(), job).state, JobState::Succeeded);
        documents.engine().release(job).unwrap();
    }
    drop(taken);
    documents.idle();
    assert_eq!(documents.selected(), "20:1:manual 1:m");
}

/// As many selections go on as there is room for all they hold; the others
/// wait holding nothing, so any number of them ends in the end, also where a
/// part of what each holds would have found room.
#[test]
fn selections_that_share_little_room_and_one_codec_all_end() {
    for (room, at_once) in [(2 * HELD_BYTES, 2), (2 * FIXED_BYTES + RUN_BYTES - 1, 1)] {
        let aside = crate::filesystem::workspace::tests::Scratch::new();
        let go = aside.path.join("go");
        let documents = Documents::new(&format!("until [ -e '{}' ]; do sleep 0.02; done; {MERGED}", go.display()));
        let taken = documents.leaving(room);
        let used = taken.holds(Resource::Structures).bytes + at_once * HELD_BYTES;
        let jobs: Vec<u64> = (0..6).map(|_| documents.submit(&cover(2, 1))).collect();
        // One is read; the others wait for the codec or for room.
        documents.until("one is read", || documents.in_use(Resource::Codecs) == Need::count(1));
        documents.waiting(5);
        assert_eq!(documents.in_use(Resource::Structures).bytes, used, "{room}");
        assert_eq!(documents.in_use(Resource::Codecs), Need::count(1));
        std::fs::write(&go, "").unwrap();
        for job in jobs {
            assert_eq!(ended(&documents.told(job)), DONE, "{room}");
        }
        drop(taken);
        documents.idle();
    }
}

#[test]
fn a_selection_stopped_before_or_after_it_opened_its_document_gives_back_all_it_held() {
    let aside = crate::filesystem::workspace::tests::Scratch::new();
    let read = aside.path.join("read");
    let documents = Documents::new(&format!("touch '{}'; {MERGED}", read.display()));
    let taken = documents.leaving(HELD_BYTES - 1);
    let used = taken.holds(Resource::Structures);
    let job = documents.submit(&primary(1));
    documents.waiting(1);
    assert_eq!(documents.in_use(Resource::Structures), used, "it waits holding nothing");
    documents.stopped(job);
    assert_eq!(documents.in_use(Resource::Structures), used);
    drop(taken);
    documents.idle();

    let codecs = documents.engine().resources().capacities().get(Resource::Codecs).total;
    let taken = documents.engine().resources().reserve(Class::Ordinary, &[(Resource::Codecs, codecs)]).unwrap();
    let (arrived, opened) = channel();
    documents.fx.once("opened", move || arrived.send(()).unwrap());
    let job = documents.submit(&expecting(1, 1, json!({ "managed": "m" })));
    opened.recv_timeout(LONG).unwrap();
    documents.waiting(1);
    let held = HELD_BYTES + 2 * (1 + ALLOCATION_OVERHEAD);
    assert_eq!(documents.in_use(Resource::Structures), Need::new(0, held), "with the cover it expects");
    assert_eq!(documents.in_use(Resource::StagedValidations), Need::default());
    documents.stopped(job);
    assert_eq!(documents.in_use(Resource::Structures), Need::default());
    drop(taken);
    documents.idle();
    assert!(!read.exists());
    assert_eq!(documents.selected(), "- 1:m");
    assert_eq!(ended(&documents.run(&primary(1))), DONE);
}

/// Once the adapter was reaped a selection needs no codec: it ends, however it
/// ends, while others have every unit.
#[test]
fn a_selection_ends_without_the_units_its_run_gave_back() {
    for (body, changes, expected) in [
        (MERGED, false, DONE),
        ("exit 1", false, ("failed", None)),
        (MERGED, true, CHANGED),
        ("exit 1", true, CHANGED),
    ] {
        let documents = Documents::new(body);
        let (engine, path) = (Arc::clone(documents.engine()), documents.file("art/a.kra"));
        let (tell, told) = channel();
        documents.fx.once("probed", move || {
            let ledger = engine.resources();
            let held = [Resource::Codecs, Resource::StagedValidations, Resource::Structures].map(|resource| ledger.in_use(resource));
            let every = [Resource::Codecs, Resource::StagedValidations].map(|resource| (resource, ledger.capacities().get(resource).total));
            let taken = ledger.reserve(Class::Ordinary, &every);
            if changes {
                std::fs::write(path, "another length").unwrap();
            }
            tell.send((held, taken)).unwrap();
        });
        let ended_as = documents.told(documents.submit(&primary(1)));
        assert_eq!(ended(&ended_as), expected, "{body} {changes}");
        let (held, taken) = told.recv_timeout(LONG).unwrap();
        assert_eq!(held, [Need::default(), Need::default(), Need::new(0, HELD_BYTES)], "{body} {changes}");
        drop(taken.unwrap());
        documents.idle();
        assert_eq!(documents.selected(), if expected == DONE { "20:1:manual 1:m" } else { "- 1:m" });
    }
}

/// Retirement ends a run and a wait alike.
#[test]
fn a_retiring_session_ends_a_run_and_a_wait() {
    let documents = Documents::new("exec sleep 30");
    let jobs = [documents.submit(&primary(1)), documents.submit(&cover(1, 1))];
    documents.until("one runs and one waits", || {
        documents.in_use(Resource::Codecs) == Need::count(1) && documents.in_use(Resource::Structures).bytes >= 2 * FIXED_BYTES
    });
    let began = Instant::now();
    documents.engine().retire();
    for job in jobs {
        assert_ne!(terminal(documents.engine(), job).state, JobState::Succeeded);
    }
    assert!(began.elapsed() < Duration::from_secs(8));
    assert_eq!(documents.in_use(Resource::Codecs), Need::default());
    assert_eq!(documents.selected(), "- 1:m");
}

/// A commit that is not confirmed is looked for.
#[test]
fn a_selection_whose_commit_is_not_confirmed_is_read_back() {
    let documents = Documents::with(Fixture::losing(&[true]), script(MERGED, LONG));
    let told = documents.run(&primary(1));
    assert_eq!((ended(&told), &told["changed"], &told["project_id"]), (DONE, &json!(true), &json!(PROJECT)), "{told}");
    assert_eq!(documents.selected(), "20:1:manual 1:m");
}

/// One member of an archive as it is stored.
struct Member<'a> {
    name: &'a str,
    data: &'a [u8],
    encrypted: bool,
    /// The size it claims to have, where that is not its own.
    claims: Option<u32>,
}

fn member<'a>(name: &'a str, data: &'a [u8]) -> Member<'a> {
    Member { name, data, encrypted: false, claims: None }
}

/// A ZIP archive that stores `members`, listing each `copies` times.
fn zip(members: &[Member<'_>], copies: usize) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for member in members {
        let common = |version: u16| {
            let mut fields = Vec::new();
            for field in [version, u16::from(member.encrypted), 0, 0, 33] {
                fields.extend(field.to_le_bytes());
            }
            for field in [0, member.claims.unwrap_or(member.data.len() as u32), member.claims.unwrap_or(member.data.len() as u32)] {
                fields.extend(field.to_le_bytes());
            }
            fields.extend((member.name.len() as u16).to_le_bytes());
            fields.extend(0u16.to_le_bytes());
            fields
        };
        let at = out.len() as u32;
        out.extend(*b"PK\x03\x04");
        out.extend(common(20));
        out.extend(member.name.as_bytes());
        out.extend(member.data);
        let mut entry = b"PK\x01\x02\x14\0".to_vec();
        entry.extend(common(20));
        entry.extend([0u8; 10]);
        entry.extend(at.to_le_bytes());
        entry.extend(member.name.as_bytes());
        directory.extend(entry.repeat(copies));
    }
    let at = out.len() as u32;
    out.extend(&directory);
    out.extend(*b"PK\x05\x06\0\0\0\0");
    let entries = (members.len() * copies) as u16;
    out.extend(entries.to_le_bytes());
    out.extend(entries.to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend([0, 0]);
    out
}

/// The real codec adapter, when `CREATORCRATE_CODEC_NODE` and
/// `CREATORCRATE_CODEC_ADAPTER` name it: which documents it finds to hold a
/// merged image.
#[test]
fn the_real_codec_adapter_tells_which_documents_can_be_selected() {
    let (Some(node), Some(adapter)) = (std::env::var_os("CREATORCRATE_CODEC_NODE"), std::env::var_os("CREATORCRATE_CODEC_ADAPTER")) else {
        eprintln!("skipped: CREATORCRATE_CODEC_NODE and CREATORCRATE_CODEC_ADAPTER are not set");
        return;
    };
    let documents = Documents::with(Fixture::new(), Codec::node(Path::new(&node), Path::new(&adapter), None).unwrap());
    let (merged, thumbnail) = (member("mergedimage.png", b"the merged image"), member("preview.png", b"the thumbnail"));
    let valid = zip(&[thumbnail, merged], 1);
    let write = |bytes: &[u8]| std::fs::write(documents.file("art/a.kra"), bytes).unwrap();
    write(&valid);
    let told = documents.run(&primary(1));
    assert_eq!(ended(&told), DONE, "{told}");
    assert_eq!(ended(&documents.run(&expecting(1, 1, json!({ "managed": "m" })))), DONE);
    let selected = documents.selected();
    assert_eq!(selected, "20:1:manual 1:1");

    let large = 256 * 1024 * 1024 + 1;
    for (what, bytes) in [
        ("a thumbnail alone", zip(&[member("preview.png", b"the thumbnail")], 1)),
        ("neither image", zip(&[member("maindoc.xml", b"<DOC/>")], 1)),
        ("an encrypted image", zip(&[Member { encrypted: true, ..member("mergedimage.png", b"secret") }], 1)),
        ("an image that claims to be too large", zip(&[Member { claims: Some(large), ..member("mergedimage.png", b"small") }], 1)),
        ("an image that ends early", zip(&[Member { claims: Some(5000), ..member("mergedimage.png", b"small") }], 1)),
        ("too many entries", zip(&[member("mergedimage.png", b"m")], 10_001)),
        ("half a document", valid[..valid.len() / 2].to_vec()),
        ("no archive", b"not an archive".to_vec()),
        ("nothing", Vec::new()),
    ] {
        write(&bytes);
        for specification in [primary(1), cover(2, 1)] {
            assert_eq!(ended(&documents.run(&specification)), UNSUPPORTED, "{what}");
        }
        assert_eq!(documents.selected(), selected, "{what}");
    }

    write(&valid);
    documents.fx.once("probed", {
        let path = documents.file("art/a.kra");
        move || std::fs::write(path, "saved again").unwrap()
    });
    assert_eq!(ended(&documents.run(&cover(2, 1))), CHANGED);
    assert_eq!(documents.selected(), selected);
}
