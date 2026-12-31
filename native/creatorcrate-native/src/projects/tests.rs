//! Creations, changes and deletions end to end: real files, the application's
//! own schema, a real engine and its write owner.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use super::storage::fault;
use super::*;
use crate::archive::tests::waiting_token;
use crate::category::tests::terminal;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Limits, Work};
use crate::persistence::creation::tests::Db;
use crate::persistence::records::{Effect, NewItem, NewOperation, Phase};
use crate::persistence::tests::GENERATION;

pub(super) struct Fixture {
    pub(super) db: Db,
    pub(super) roots: Scratch,
    pub(super) composition: Arc<Composition>,
    pub(super) engine: Arc<Engine>,
    submissions: Cell<u64>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fault::clear(&self.root());
    }
}

/// The root the installation's projects are in, whatever else is there.
const LABEL: &str = "projects";

impl Fixture {
    pub(super) fn new() -> Fixture {
        Fixture::losing(&[])
    }

    /// One whose write owner loses the confirmation of the commits `lost` marks.
    fn losing(lost: &[bool]) -> Fixture {
        let db = Db::new();
        db.conn()
            .execute_batch(
                "DELETE FROM projects; DELETE FROM asset_category_defaults;
                 INSERT INTO asset_category_defaults (display_name, directory_slug, display_order, enabled)
                     VALUES ('Ideas', 'ideas', 4, 1), ('Off', 'off', 1, 0), ('Art work', 'art', 2, 1), ('Exports', 'exports', 9, 1);",
            )
            .unwrap();
        let roots = Scratch::new();
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), LABEL).unwrap();
        let engine = Arc::new(Engine::new(Limits { execution_threads: 4, waiting_jobs: 64, ..Limits::qualification_of_projects() }).unwrap());
        let mut store = Store::open_expecting(&db.path, GENERATION).unwrap();
        store.lose_confirmations(lost);
        engine.start_writer_with(store).unwrap();
        Fixture { db, roots, composition: Arc::new(composition), engine, submissions: Cell::default() }
    }

    pub(super) fn root(&self) -> PathBuf {
        self.roots.path.join("projects")
    }

    pub(super) fn sql(&self, sql: &str) {
        self.db.conn().execute_batch(sql).unwrap();
    }

    fn submit(&self, specification: &Value) -> u64 {
        self.submissions.set(self.submissions.get() + 1);
        let work = Work::Continuation(Box::new(Living::new(Arc::clone(&self.composition))));
        let id = self.engine.submit_gated(self.submissions.get(), GRANT, work).unwrap().id;
        let token = waiting_token(&self.engine, id);
        let bytes = specification.to_string().into_bytes();
        self.engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
        id
    }

    fn told(&self, job: u64) -> Value {
        let settled = terminal(&self.engine, job);
        let told = summary(settled.result.as_ref().unwrap_or_else(|| panic!("{settled:?}"))).unwrap()[KIND].clone();
        assert_eq!(settled.state == JobState::Succeeded, matches!(told["outcome"].as_str(), Some("done" | "refused")), "{told}");
        self.engine.release(job).unwrap();
        told
    }

    pub(super) fn run(&self, specification: &Value) -> Value {
        let told = self.told(self.submit(specification));
        for resource in [Resource::Structures, Resource::DatabaseRequests, Resource::Specifications] {
            assert_eq!(self.engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
        told
    }

    pub(super) fn create(&self, title: &str) -> Value {
        self.run(&json!({ "operation": "create", "fields": { "title": title, "description": "About", "notes": "Notes", "tags": [2, 1] } }))
    }

    /// A project created with `title`: its id.
    pub(super) fn created(&self, title: &str) -> i64 {
        let told = self.create(title);
        assert_eq!(told["outcome"], "done", "{told}");
        told["id"].as_i64().unwrap()
    }

    fn update(&self, id: i64, title: &str) -> Value {
        self.run(&renaming(id, title))
    }

    fn delete(&self, id: i64) -> Value {
        self.run(&deleting(id))
    }

    /// Everything in the projects root, by its path there.
    pub(super) fn tree(&self) -> Vec<String> {
        fn walk(root: &Path, at: &Path, into: &mut Vec<String>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                into.push(path.strip_prefix(root).unwrap().to_str().unwrap().to_owned());
                if path.symlink_metadata().unwrap().is_dir() {
                    walk(root, &path, into);
                }
            }
        }
        let mut tree = Vec::new();
        walk(&self.root(), &self.root(), &mut tree);
        tree.sort();
        tree
    }

    /// `directory token-state` of a project, and that its marker is its token's.
    pub(super) fn directory(&self, id: i64) -> String {
        let (directory, token, state): (String, String, String) = self
            .db
            .conn()
            .query_row(
                "SELECT project_dir, token, state FROM projects JOIN project_directory_ownership ON project_id = id WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, "bound");
        let marker = std::fs::read_to_string(self.root().join(&directory).join(".creatorcrate-owner")).unwrap();
        assert_eq!(marker, format!("creatorcrate-owner/1 {token}\n"));
        directory
    }

    /// `label phase outcome acknowledged` of every operation of this kind.
    pub(super) fn operations(&self) -> Vec<String> {
        let conn = self.db.conn();
        let sql = "SELECT label || ' ' || phase || ' ' || coalesce(outcome, '-') || ' ' || (acknowledged_at IS NOT NULL)
                       || (SELECT iif(sum(pending), ' pending', '') FROM native_operation_items AS i WHERE i.operation_id = o.operation_id)
                   FROM native_operations AS o WHERE root_label = 'project-directories' ORDER BY rowid";
        let mut statement = conn.prepare(sql).unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    pub(super) fn events(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn.prepare("SELECT kind || ' ' || level || ' ' || event || ' ' || coalesce(project_id, '-') FROM application_logs ORDER BY id").unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn fails(&self, point: &'static str) {
        fault::arm(&self.root(), point, |_| true);
    }

    /// Records an item of other native work in the project's directory.
    fn protect(&mut self, project: i64, operation: &str, pending: bool) {
        self.db.write(|w| {
            let id = OperationId::parse(operation).unwrap();
            w.insert_operation(&NewOperation {
                id: id.clone(),
                label: "archive_create".to_owned(),
                project_id: Some(project),
                root_label: LABEL.to_owned(),
                private_dir: format!("op-{operation}"),
                registration_context: None,
            })?;
            w.insert_item(&id, &NewItem { ordinal: 0, effect: Effect::Publish, path: "Exports/a.zip".to_owned(), source_path: None, registration_context: None })?;
            w.advance(&id, Phase::Preparing, Phase::Executing)?;
            if pending { w.admit_item(&id, 0) } else { Ok(()) }
        });
    }
}

fn deleting(id: i64) -> Value {
    json!({ "operation": "delete", "project": id })
}

fn renaming(id: i64, title: &str) -> Value {
    json!({ "operation": "update", "project": id, "moves": true, "fields": { "title": title, "status": "tbd", "project_type": "images" } })
}

fn ended(told: &Value) -> (&str, Option<&str>) {
    (told["outcome"].as_str().unwrap(), told["code"].as_str())
}

const GONE: &[&str] = &[];

#[test]
fn a_project_appears_whole_with_everything_it_is_made_of() {
    let fx = Fixture::new();
    let told = fx.create("  Élan & Co: Part 2 ");
    assert_eq!((ended(&told), &told["generation"]), (("done", None), &json!(GENERATION)), "{told}");
    let id = told["id"].as_i64().unwrap();
    let project = &told["project"];
    let directory = format!("{id:06}-elan-and-co-part-2");
    assert_eq!(
        (&project["title"], &project["slug"], &project["status"], &project["project_type"], &project["project_dir"], &project["archived_at"]),
        (&json!("Élan & Co: Part 2"), &json!("elan-and-co-part-2"), &json!("tbd"), &json!("images"), &json!(directory), &Value::Null)
    );
    assert_eq!(fx.directory(id), directory);
    // The enabled defaults in their order, and neither a manifest nor anything
    // it was prepared with.
    assert_eq!(fx.tree(), [directory.clone(), format!("{directory}/.creatorcrate-owner"), format!("{directory}/art"), format!("{directory}/exports"), format!("{directory}/ideas")]);
    let text = |sql: &str| fx.db.text(sql).unwrap();
    assert_eq!(
        text("SELECT group_concat(display_order || directory_slug || enabled || display_name) FROM (SELECT * FROM project_asset_categories ORDER BY display_order)"),
        "0art1Art work,1ideas1Ideas,2exports1Exports"
    );
    assert_eq!(text("SELECT group_concat(tag_id) FROM (SELECT tag_id FROM project_tags ORDER BY tag_id)"), "1,2");
    assert_eq!(text("SELECT default_category_mode || coalesce(default_category_id, '-') FROM project_asset_browser_preferences"), "inherit-");
    assert_eq!(text("SELECT description || notes || coalesce(patreon_url, '-') FROM projects"), "AboutNotes-");
    assert_eq!(fx.operations(), ["project_create settled completed 1"]);
    assert_eq!(fx.events(), [format!("activity info project.created {id}")]);
    assert_eq!(text("SELECT context_json FROM application_logs"), json!({ "status": "tbd", "projectType": "images" }).to_string());
    assert_eq!(fx.db.number("SELECT seq FROM sqlite_sequence WHERE name = 'projects'"), id);
}

#[test]
fn what_cannot_be_created_is_refused_with_the_messages_of_its_fields_and_leaves_nothing() {
    let fx = Fixture::new();
    fx.created("Taken");
    let before = (fx.tree(), fx.db.number("SELECT seq FROM sqlite_sequence WHERE name = 'projects'"));
    let long = |units: usize| "é".repeat(units);
    for (fields, expected) in [
        (json!({ "title": " \u{feff}" }), json!({ "title": "Title is required." })),
        (json!({ "title": long(201) }), json!({ "title": "Title must be 200 characters or fewer." })),
        (json!({ "title": "TAKEN!" }), json!({ "title": "A project with this title already exists." })),
        (
            json!({ "title": "a", "description": long(4001), "notes": long(10_001), "link": "ftp://x", "status": "archived", "project_type": "none" }),
            json!({
                "description": "Description must be 4000 characters or fewer.", "notes": "Notes must be 10000 characters or fewer.",
                "patreonUrl": "Project link must be a valid absolute HTTP or HTTPS URL.",
                "status": "", "projectType": "",
            }),
        ),
        (json!({ "title": "a", "tags": [1, 99] }), json!({ "tagIds": "One or more selected tags no longer exists. Refresh and try again." })),
    ] {
        let told = fx.run(&json!({ "operation": "create", "fields": fields }));
        assert_eq!(ended(&told), ("refused", Some("PROJECT_INVALID")), "{told}");
        let messages = told["fields"].as_object().unwrap();
        assert_eq!(messages.len(), expected.as_object().unwrap().len(), "{told}");
        for (field, message) in expected.as_object().unwrap() {
            let found = messages[field].as_str().unwrap();
            match message.as_str().unwrap() {
                "" => assert!(found.contains("must be one of: ") && !found.contains("archived"), "{found}"),
                message => assert_eq!(found, message),
            }
        }
    }
    fx.sql("UPDATE app_meta SET value = 'gone' WHERE key = 'page_defaults.new_project.project_type'");
    let told = fx.run(&json!({ "operation": "create", "fields": { "title": "a" } }));
    assert_eq!(told["fields"], json!({ "projectType": "The configured New Project Type default is missing or unavailable. Choose a valid default in Settings." }));
    assert_eq!((fx.tree(), fx.db.number("SELECT seq FROM sqlite_sequence WHERE name = 'projects'")), before, "nothing was reserved for them");
    assert_eq!(fx.operations().len(), 1);
}

/// Whatever fails, at whichever step, no project was ever to be seen, nothing is
/// left of its directory, and its id is not given out again.
#[test]
fn a_creation_that_fails_at_any_step_leaves_no_trace_and_shows_no_project() {
    for (point, nth) in [("category", 0), ("category", 2), ("marker", 0), ("rename", 0), ("commit", 0)] {
        let fx = Fixture::new();
        let kept = fx.created("Kept");
        let before = fx.tree();
        let (path, count) = (fx.db.path.clone(), Arc::new(AtomicU32::new(0)));
        let seen = Arc::new(AtomicI64::new(-1));
        if point == "commit" {
            fx.sql("CREATE TRIGGER refuse BEFORE INSERT ON project_asset_browser_preferences BEGIN SELECT RAISE(ABORT, 'refused'); END");
        }
        let watch = {
            let seen = Arc::clone(&seen);
            move || {
                let store = Store::open_reader(&path, GENERATION).unwrap();
                let reader = rusqlite::Connection::open(&path).unwrap();
                let projects: i64 = reader.query_row("SELECT count(*) FROM projects", [], |row| row.get(0)).unwrap();
                seen.store(projects, Ordering::SeqCst);
                assert!(store.unsettled(None, LABEL).unwrap().is_empty());
            }
        };
        if point == "commit" {
            fault::arm(&fx.root(), "renamed", move |_| {
                watch();
                false
            });
        } else {
            fault::arm(&fx.root(), point, move |_| {
                watch();
                count.fetch_add(1, Ordering::SeqCst) == nth
            });
        }
        let told = fx.create("Lost");
        assert_eq!(ended(&told), ("failed", None), "{point}: {told}");
        assert_eq!(seen.load(Ordering::SeqCst), 1, "{point}: only the other project is to be seen");
        assert_eq!(fx.tree(), before, "{point}");
        assert_eq!(fx.operations(), ["project_create settled completed 1", "project_create settled compensated 1"], "{point}");
        assert_eq!(fx.db.number("SELECT count(*) FROM projects"), 1);
        fx.sql("DROP TRIGGER IF EXISTS refuse");
        fault::clear(&fx.root());
        assert!(fx.created("Lost") > kept + 1, "{point}: the id is not used again");
    }
}

#[test]
fn a_directory_that_has_the_projects_name_is_never_taken_or_touched() {
    let fx = Fixture::new();
    let next = fx.created("First") + 1;
    let taken = fx.root().join(format!("{next:06}-second"));
    std::fs::create_dir(&taken).unwrap();
    let told = fx.create("Second");
    assert_eq!(ended(&told), ("failed", None), "{told}");
    assert_eq!(std::fs::read_dir(&taken).unwrap().count(), 0);
    assert_eq!(fx.names().len(), 2, "{:?}", fx.names());

    // Likewise one that appears with content once the new one is made.
    let taken = fx.root().join(format!("{:06}-third", next + 1));
    let there = taken.clone();
    fault::arm(&fx.root(), "marker", move |_| {
        std::fs::create_dir(&there).unwrap();
        std::fs::write(there.join("theirs"), "x").unwrap();
        false
    });
    assert_eq!(ended(&fx.create("Third")), ("failed", None));
    assert_eq!(std::fs::read_to_string(taken.join("theirs")).unwrap(), "x");
    assert_eq!(fx.db.number("SELECT count(*) FROM projects"), 1);
}

/// Something put in the directory while the creation fails is not removed with
/// it, and the directory keeps the project's name.
#[test]
fn a_file_put_into_a_directory_that_is_taken_away_keeps_it() {
    let fx = Fixture::new();
    fx.sql("CREATE TRIGGER refuse BEFORE INSERT ON project_tags BEGIN SELECT RAISE(ABORT, 'refused'); END");
    let root = fx.root();
    fault::arm(&fx.root(), "renamed", move |name| {
        if !name.starts_with('.') {
            std::fs::write(root.join(name).join("art").join("mine.png"), "x").unwrap();
        }
        false
    });
    let told = fx.create("Kept");
    assert_eq!(ended(&told), ("failed", None));
    let directory = format!("{:06}-kept", told["id"].as_i64().unwrap());
    assert_eq!(fx.names(), [directory.clone()]);
    assert_eq!(std::fs::read_to_string(fx.root().join(&directory).join("art/mine.png")).unwrap(), "x");
    assert_eq!(fx.operations(), ["project_create settled kept 1"]);
    assert_eq!(fx.events(), [format!("diagnostic error project.create.directory_left {}", told["id"])]);
}

#[test]
fn simultaneous_creations_neither_wait_for_each_other_nor_share_a_title() {
    let fx = Fixture::new();
    let jobs: Vec<u64> = (0..12)
        .map(|n| fx.submit(&json!({ "operation": "create", "fields": { "title": format!("Same {}", n / 3) } })))
        .collect();
    let told: Vec<Value> = jobs.into_iter().map(|job| fx.told(job)).collect();
    let done: Vec<i64> = told.iter().filter(|told| told["outcome"] == "done").map(|told| told["id"].as_i64().unwrap()).collect();
    assert_eq!(done.len(), 4, "{told:?}");
    for told in told.iter().filter(|told| told["outcome"] != "done") {
        assert_eq!((ended(told), &told["fields"]["title"]), (("refused", Some("PROJECT_INVALID")), &json!("A project with this title already exists.")));
    }
    let mut ids = done.clone();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!((ids.len(), fx.names().len()), (4, 4), "{:?}", fx.names());
    done.iter().for_each(|id| drop(fx.directory(*id)));
}

/// Every transaction of each operation may lose the confirmation of its commit:
/// it recognizes its own work and does none of it twice.
#[test]
fn a_commit_that_was_not_confirmed_is_recognized() {
    for nth in 0..2 {
        let fx = Fixture::losing(&[nth == 0, nth == 1]);
        let id = fx.created("One");
        assert_eq!((fx.directory(id), fx.names().len()), (format!("{id:06}-one"), 1), "{nth}");
        assert_eq!(fx.events().len(), 1, "{nth}");
    }
    // The creation takes two, a relocation another two after one that writes nothing.
    for nth in 3..5 {
        let fx = Fixture::losing(&(0..5).map(|at| at == nth).collect::<Vec<_>>());
        let id = fx.created("One");
        assert_eq!(ended(&fx.update(id, "Two")), ("done", None), "{nth}");
        assert_eq!((fx.directory(id), fx.names().len()), (format!("{id:06}-two"), 1), "{nth}");
    }
    for nth in 3..6 {
        let fx = Fixture::losing(&(0..6).map(|at| at == nth).collect::<Vec<_>>());
        let id = fx.created("One");
        let told = fx.delete(id);
        assert_eq!((ended(&told), &told["cleanup"]), (("done", None), &json!("complete")), "{nth}: {told}");
        assert_eq!(fx.names(), GONE, "{nth}");
        assert_eq!(fx.operations()[1], "project_delete settled completed 1", "{nth}");
    }
}

/// A change that keeps the title's slug concerns the database alone: it is made
/// while the project's storage is gone and all of it is claimed.
#[test]
fn a_change_of_the_record_alone_needs_nothing_of_the_projects_files() {
    let mut fx = Fixture::new();
    let id = fx.created("Still here");
    fx.protect(id, &"a".repeat(32), true);
    std::fs::remove_dir_all(fx.root().join(fx.directory(id))).unwrap();
    let told = fx.run(&json!({ "operation": "update", "project": id, "moves": false, "fields": {
        "title": "Still, here!", "description": "D", "notes": "N", "status": "completed", "project_type": "", "link": "https://example.com/a", "tags": [3],
    } }));
    assert_eq!(ended(&told), ("done", None), "{told}");
    assert_eq!((&told["project"]["title"], &told["project"]["status"], &told["project"]["project_type"]), (&json!("Still, here!"), &json!("completed"), &json!("images")));
    let text = |sql: &str| fx.db.text(sql).unwrap();
    assert_eq!(text("SELECT description || notes || patreon_url || project_dir FROM projects"), format!("DNhttps://example.com/a{id:06}-still-here"));
    assert_eq!(text("SELECT group_concat(tag_id) FROM project_tags"), "3");
    assert_eq!(fx.operations(), ["project_create settled completed 1"], "nothing is recorded of it");
    assert_eq!(fx.events()[1..], [format!("activity info project.updated {id}")]);

    // Without another value nothing is told of it, and tags that were not
    // submitted stay.
    let fields = json!({ "title": "Still, here!", "description": "D", "notes": "N", "status": "completed", "link": "https://example.com/a" });
    assert_eq!(ended(&fx.run(&json!({ "operation": "update", "project": id, "moves": false, "fields": fields }))), ("done", None));
    assert_eq!((fx.events().len(), text("SELECT group_concat(tag_id) FROM project_tags")), (2, "3".to_owned()));

    // One that needs more says so before anything is looked at.
    let moving = json!({ "operation": "update", "project": id, "moves": false, "fields": { "title": "Elsewhere", "status": "completed" } });
    assert_eq!(ended(&fx.run(&moving)), ("refused", Some(RELOCATES)));
    assert_eq!((text("SELECT title FROM projects"), fx.events().len()), ("Still, here!".to_owned(), 2));
}

#[test]
fn a_change_is_refused_as_the_application_refused_it() {
    let fx = Fixture::new();
    let (id, other) = (fx.created("One"), fx.created("Two"));
    assert_eq!(ended(&fx.update(999, "x")), ("refused", Some("project_not_found")));
    let told = fx.update(id, "Two");
    assert_eq!(told["fields"], json!({ "title": "A project with this title already exists." }));
    let missing = fx.run(&json!({ "operation": "update", "project": id, "moves": true, "fields": { "title": "One" } }));
    assert!(missing["fields"]["status"].as_str().unwrap().starts_with("Status must be one of: "), "{missing}");
    fx.sql(&format!("UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = {other}"));
    let told = fx.update(other, "Three");
    assert_eq!((ended(&told), &told["fields"]), (("refused", Some("PROJECT_INVALID")), &json!({ "general": "Archived projects cannot be edited." })));
    assert_eq!((fx.directory(id), fx.directory(other)), (format!("{id:06}-one"), format!("{other:06}-two")));
}

#[test]
fn a_directory_moves_whole_with_its_marker_and_its_manifest() {
    for fallback in [false, true] {
        let fx = Fixture::new();
        let id = fx.created("Before");
        let from = fx.root().join(fx.directory(id));
        std::fs::write(from.join("project.json"), "{\"any\":1}").unwrap();
        std::fs::write(from.join("art/a.png"), "bytes").unwrap();
        let owner = std::fs::read(from.join(".creatorcrate-owner")).unwrap();
        if fallback {
            // Storage that knows no rename that refuses to replace.
            fx.fails("without-noreplace");
        }
        let told = fx.update(id, "After");
        assert_eq!((ended(&told), &told["id"]), (("done", None), &json!(id)), "{told}");
        assert_eq!(fx.directory(id), format!("{id:06}-after"));
        assert_eq!(fx.names(), [format!("{id:06}-after")], "{fallback}");
        let to = fx.root().join(fx.directory(id));
        assert_eq!(std::fs::read(to.join(".creatorcrate-owner")).unwrap(), owner);
        assert_eq!((std::fs::read(to.join("project.json")).unwrap(), std::fs::read(to.join("art/a.png")).unwrap()), (b"{\"any\":1}".to_vec(), b"bytes".to_vec()));
        assert_eq!(fx.operations()[1..], ["project_relocate settled completed 1"]);
    }
}

/// `000001-one` cannot become `000001-two`: why, and that nothing changed.
#[test]
fn a_directory_that_may_not_move_stays_and_so_does_its_record() {
    type Case = (&'static str, Option<&'static str>, fn(&mut Fixture, i64));
    let cases: &[Case] = &[
        ("refused", Some("PROJECT_RECOVERY_PENDING"), |fx, id| fx.protect(id, &"a".repeat(32), true)),
        ("refused", Some("PROJECT_RECOVERY_PENDING"), |fx, id| evidence(fx, id, "intent")),
        ("refused", Some("UNBOUND"), |fx, _| fx.sql("UPDATE project_directory_ownership SET state = 'pending'")),
        ("refused", Some("PROJECT_WITHOUT_DIRECTORY"), |fx, _| fx.sql("UPDATE projects SET project_dir = NULL")),
        ("refused", Some("PROJECT_DIRECTORY_INVALID"), |fx, _| fx.sql("UPDATE projects SET project_dir = '../x'")),
        ("refused", Some("PROJECT_DIRECTORY_UNSAFE"), |fx, id| {
            let directory = fx.root().join(format!("{id:06}-one"));
            std::fs::rename(&directory, fx.root().join("real")).unwrap();
            std::os::unix::fs::symlink("real", directory).unwrap()
        }),
        ("refused", Some("PROJECT_DIRECTORY_MISSING"), |fx, id| {
            std::fs::rename(fx.root().join(format!("{id:06}-one")), fx.roots.path.join("elsewhere")).unwrap()
        }),
        ("refused", Some("MARKER_MISSING"), |fx, id| std::fs::remove_file(fx.root().join(format!("{id:06}-one/.creatorcrate-owner"))).unwrap()),
        ("refused", Some("MARKER_MISMATCH"), |fx, id| {
            std::fs::write(fx.root().join(format!("{id:06}-one/.creatorcrate-owner")), format!("creatorcrate-owner/1 {}\n", "f".repeat(64))).unwrap()
        }),
        ("failed", Some("DESTINATION_EXISTS"), |fx, id| std::fs::create_dir(fx.root().join(format!("{id:06}-two"))).unwrap()),
        // Another project records a name storage may take for the new one.
        ("failed", Some("DESTINATION_EXISTS"), |fx, id| {
            fx.sql(&format!("INSERT INTO projects (title, slug, status, project_type, project_dir) VALUES ('o', 'o', 'tbd', 'images', '{id:06}-TWO')"))
        }),
        ("failed", None, |fx, _| fx.fails("rename")),
        ("failed", None, |fx, id| {
            // Something takes the new name after it was found free.
            let root = fx.root();
            fault::arm(&fx.root(), "rename", move |_| {
                std::fs::create_dir(root.join(format!("{id:06}-two"))).unwrap();
                false
            })
        }),
        ("failed", None, |fx, _| fx.sql("CREATE TRIGGER refuse BEFORE UPDATE OF project_dir ON projects BEGIN SELECT RAISE(ABORT, 'refused'); END")),
        // Decided otherwise once the directory had moved.
        ("refused", Some("PROJECT_INVALID"), |fx, _| {
            let path = fx.db.path.clone();
            fault::arm(&fx.root(), "renamed", move |name| {
                if name.ends_with("-two") {
                    rusqlite::Connection::open(&path).unwrap().execute("UPDATE projects SET status = 'archived', archived_at = datetime('now')", []).unwrap();
                }
                false
            })
        }),
    ];
    for (case, (outcome, code, prepare)) in cases.iter().enumerate() {
        let mut fx = Fixture::new();
        let id = fx.created("One");
        prepare(&mut fx, id);
        let recorded = fx.db.text("SELECT title || slug || coalesce(project_dir, '-') FROM projects ORDER BY id LIMIT 1");
        let names = fx.names();
        let told = fx.update(id, "Two");
        let expected = if case == 12 { Some("DESTINATION_EXISTS") } else { *code };
        assert_eq!(ended(&told), (*outcome, expected), "case {case}: {told}");
        assert_eq!(fx.db.text("SELECT title || slug || coalesce(project_dir, '-') FROM projects ORDER BY id LIMIT 1"), recorded, "case {case}");
        if case == 12 {
            assert_eq!(fx.names(), [format!("{id:06}-one"), format!("{id:06}-two")]);
        } else {
            assert_eq!(fx.names(), names, "case {case}");
        }
        assert!(fx.operations()[1..].iter().all(|operation| operation == "project_relocate settled compensated 1"), "case {case}: {:?}", fx.operations());
        let level = if *outcome == "refused" && fx.operations().len() == 1 { "warn" } else { "error" };
        let logged = fx.events()[1..].to_vec();
        if *code == Some("PROJECT_RECOVERY_PENDING") {
            assert!(logged.is_empty(), "case {case}: {logged:?}");
        } else {
            assert_eq!(logged, [format!("diagnostic {level} project.update.failed {id}")], "case {case}");
        }
    }
}

/// What an outgoing writer left of its work on a file of the project.
fn evidence(fx: &Fixture, project: i64, lifecycle: &str) {
    fx.sql(&format!(
        "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, created_at, updated_at)
             VALUES ('g', {project}, 'convert', 'r', '2026', '2026');
         INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path,
             lifecycle, created_at, updated_at) VALUES ('e', {project}, 'g', 'backup', 'kept', 'art/A.png', '{lifecycle}', '2026', '2026');"
    ));
}

/// While one job has all of a project's storage no other gets any of it, and
/// none that is refused waits. A claim is refused likewise beside a job of the
/// project, whose files may be in use.
#[test]
fn a_directory_moves_only_while_nothing_else_has_the_projects_files() {
    let fx = Fixture::new();
    let id = fx.created("One");
    let holding = |lane: &str| {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (started, running) = std::sync::mpsc::channel();
        fx.submissions.set(fx.submissions.get() + 1);
        let body = Work::Test(Box::new(move |_| {
            started.send(()).unwrap();
            let _ = wait.recv();
            Ok(())
        }));
        let job = fx.engine.submit(fx.submissions.get(), lane, body).unwrap().id;
        running.recv().unwrap();
        (release, job)
    };
    for lane in [id.to_string(), crate::ownership::recovery::grant(id)] {
        let (release, job) = holding(&lane);
        assert_eq!(ended(&fx.told(fx.submit(&renaming(id, "Two")))), ("refused", Some(BUSY)), "{lane}");
        assert_eq!(ended(&fx.told(fx.submit(&json!({ "operation": "delete", "project": id })))), ("refused", Some(BUSY)), "{lane}");
        // One that needs none of it goes on beside it.
        assert_eq!(ended(&fx.told(fx.submit(&renaming(id, "one")))), ("done", None), "{lane}");
        drop(release);
        terminal(&fx.engine, job);
    }
    // Another project's work and its scans are in nobody's way.
    let (others, scans) = (holding(&(id + 1).to_string()), holding(&crate::scan::grant(id)));
    assert_eq!(ended(&fx.told(fx.submit(&renaming(id, "Two")))), ("done", None));
    drop((others.0, scans.0));

    // The other way round: a job of the project is not selected meanwhile.
    let selected = Arc::new(AtomicU32::new(0));
    let (engine, ran, submission) = (Arc::downgrade(&fx.engine), Arc::clone(&selected), fx.submissions.get() + 2);
    let during = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&during);
    fault::arm(&fx.root(), "renamed", move |_| {
        let ran = Arc::clone(&ran);
        let engine = engine.upgrade().unwrap();
        let work = Work::Test(Box::new(move |_| {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        let job = engine.submit(submission, &id.to_string(), work).unwrap().id;
        std::thread::sleep(std::time::Duration::from_millis(50));
        *seen.lock().unwrap() = Some((job, engine.status(job).unwrap().state));
        false
    });
    assert_eq!(ended(&fx.told(fx.submit(&renaming(id, "Three")))), ("done", None));
    let (job, state) = during.lock().unwrap().take().unwrap();
    assert_eq!(state, JobState::Queued, "it waits while the directory moves");
    assert_eq!((terminal(&fx.engine, job).state, selected.load(Ordering::SeqCst)), (JobState::Succeeded, 1));
}

/// What native work protects in a project is told to those who watch it by the
/// project, not by the name of its directory; a move protects nothing there.
#[test]
fn a_watch_of_the_project_goes_on_across_a_move_of_its_directory() {
    let mut fx = Fixture::new();
    let id = fx.created("One");
    let store = Store::open_expecting(&fx.db.path, GENERATION).unwrap();
    let watch = store.watch_holds(id, LABEL, 4096).unwrap();
    let watched = |watch: &crate::persistence::holds::Watch| {
        let mut paths = Vec::new();
        assert!(watch.visit(|path| {
            paths.push(path.to_owned());
            true
        }));
        paths
    };
    assert_eq!(ended(&fx.update(id, "Two")), ("done", None));
    assert_eq!(watched(&watch), GONE, "the move is none of what is in the directory");
    fx.protect(id, &"b".repeat(32), true);
    assert_eq!(watched(&watch), ["Exports/a.zip"], "admitted after the move, and still told");
    assert_eq!(ended(&fx.update(id, "Three")), ("refused", Some("PROJECT_RECOVERY_PENDING")));
    fx.sql("UPDATE native_operation_items SET pending = 0");
    assert_eq!(ended(&fx.update(id, "Three")), ("done", None));
    let later = store.watch_holds(id, LABEL, 4096).unwrap();
    assert_eq!(watched(&later), GONE, "nothing stays held by the move");
}

fn scan(fx: &Fixture, engine: &Engine, submission: u64, id: i64) -> Value {
    let asked = crate::scan::Asked { project: id, log: "activity", request: None, scheduled: None };
    let work = Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(&fx.composition), asked)));
    let job = engine.submit(submission, &crate::scan::grant(id), work).unwrap().id;
    crate::scan::summary(terminal(engine, job).result.as_ref().unwrap()).unwrap()["project_scan"].clone()
}

/// A scan before, while and after a directory moves: it never takes a file that
/// moved with it for missing, or for another.
#[test]
fn a_scan_beside_a_move_marks_nothing_missing() {
    let fx = Fixture::new();
    let id = fx.created("One");
    for name in ["a.png", "b.png"] {
        std::fs::write(fx.root().join(fx.directory(id)).join("art").join(name), name).unwrap();
    }
    let scanned = |n: u64| {
        fx.submissions.set(fx.submissions.get() + n);
        scan(&fx, &fx.engine, fx.submissions.get(), id)
    };
    assert_eq!(scanned(1)["added"], 2);
    let rows = || fx.db.text("SELECT group_concat(id || relative_path || is_present) FROM (SELECT * FROM assets WHERE project_id > 9 ORDER BY id)").unwrap();
    let before = rows();
    let unchanged = |told: &Value| {
        assert_eq!((&told["outcome"], &told["added"], &told["updated"], &told["removed"]), (&json!("completed"), &json!(0), &json!(0), &json!(0)), "{told}");
        assert_eq!(rows(), before, "the same assets, all present");
    };
    let job = scan_between(&fx, id, 2);
    assert_eq!(ended(&fx.told(fx.submit(&renaming(id, "Two")))), ("done", None));
    unchanged(&scanned_by(&fx.engine, job.lock().unwrap().expect("a scan began between the two")));
    fault::clear(&fx.root());
    unchanged(&scanned(2));
}

/// Begins a scan of `id` once its directory was renamed and before that is
/// recorded, and leaves it the time to find the directory gone; its job.
fn scan_between(fx: &Fixture, id: i64, ahead: u64) -> Arc<Mutex<Option<u64>>> {
    let begun = Arc::new(Mutex::new(None));
    let (composition, engine, submission, job) = (Arc::clone(&fx.composition), Arc::downgrade(&fx.engine), fx.submissions.get() + ahead, Arc::clone(&begun));
    fault::arm(&fx.root(), "renamed", move |_| {
        let engine = engine.upgrade().unwrap();
        let mut job = job.lock().unwrap();
        if job.is_none() {
            let asked = crate::scan::Asked { project: id, log: "activity", request: None, scheduled: None };
            let work = Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(&composition), asked)));
            let began = engine.submit(submission, &crate::scan::grant(id), work).unwrap().id;
            std::thread::sleep(std::time::Duration::from_millis(150));
            assert!(matches!(engine.status(began).unwrap().state, JobState::Running), "it waits for the move, and does not end");
            *job = Some(began);
        }
        false
    });
    begun
}

fn scanned_by(engine: &Engine, job: u64) -> Value {
    crate::scan::summary(terminal(engine, job).result.as_ref().unwrap()).unwrap()["project_scan"].clone()
}

/// A scan that finds the directory set aside waits for what becomes of it.
#[test]
fn a_scan_beside_a_deletion_ends_as_the_project_does() {
    let fx = Fixture::new();
    let gone = fx.created("Gone");
    let job = scan_between(&fx, gone, 2);
    assert_eq!(ended(&fx.told(fx.submit(&deleting(gone)))), ("done", None));
    assert_eq!(scanned_by(&fx.engine, job.lock().unwrap().unwrap())["code"], "PROJECT_NOT_FOUND");
    fault::clear(&fx.root());

    fx.submissions.set(fx.submissions.get() + 1);
    let kept = fx.created("Kept");
    fx.sql(&format!("CREATE TRIGGER stays BEFORE DELETE ON projects WHEN OLD.id = {kept} BEGIN SELECT RAISE(ABORT, 'x'); END"));
    let job = scan_between(&fx, kept, 2);
    assert_eq!(fx.told(fx.submit(&deleting(kept)))["outcome"], "failed");
    assert_eq!(scanned_by(&fx.engine, job.lock().unwrap().unwrap())["outcome"], "completed", "it was put back");
}

#[test]
fn a_deleted_project_goes_with_everything_of_it_but_the_records_of_native_work() {
    let mut fx = Fixture::new();
    let (id, other) = (fx.created("One"), fx.created("Two"));
    let root = fx.root().join(fx.directory(id));
    std::fs::create_dir_all(root.join("art/deep/er")).unwrap();
    std::fs::write(root.join("art/deep/er/a.png"), "x").unwrap();
    std::os::unix::fs::symlink(fx.root().join(fx.directory(other)), root.join("link")).unwrap();
    fx.sql(&format!(
        "INSERT INTO releases (id, project_id, title) VALUES (5, {id}, 'r');
         INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, is_present)
             VALUES (91, {id}, 'art/a.png', 'a.png', 'png', 1, '2026-01-01', 1);
         UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = {id};"
    ));
    // One that has nothing left to protect does not hold up the deletion.
    fx.protect(id, &"c".repeat(32), false);
    let told = fx.delete(id);
    assert_eq!((ended(&told), &told["title"], &told["cleanup"], &told["id"]), (("done", None), &json!("One"), &json!("complete"), &json!(id)), "{told}");
    assert_eq!(fx.names(), [fx.directory(other)]);
    assert_eq!(fx.tree().len(), 5, "the other project is as it was");
    for table in ["releases", "assets", "project_asset_categories", "project_tags", "project_directory_ownership", "project_asset_browser_preferences"] {
        assert_eq!(fx.db.number(&format!("SELECT count(*) FROM {table} WHERE project_id = {id}")), 0, "{table}");
    }
    assert_eq!(fx.db.number(&format!("SELECT count(*) FROM native_operations WHERE project_id = {id} AND root_label = 'projects' AND phase = 'executing'")), 1);
    assert_eq!(fx.operations()[2], "project_delete settled completed 1");
    assert_eq!(fx.events().last().unwrap(), &format!("activity info project.deleted {id}"));
    assert_eq!(ended(&fx.delete(id)), ("refused", Some("project_not_found")));
}

/// What a deletion can come to, and what is there afterwards.
#[test]
fn a_deletion_tells_exactly_what_it_established() {
    type Case = (&'static str, Option<&'static str>, bool, bool, fn(&mut Fixture, i64));
    let cases: &[Case] = &[
        ("refused", Some("PROJECT_RECOVERY_PENDING"), true, true, |fx, id| fx.protect(id, &"a".repeat(32), true)),
        ("refused", Some("PROJECT_RECOVERY_PENDING"), true, true, |fx, id| evidence(fx, id, "recovery-critical")),
        ("refused", Some("UNBOUND"), true, true, |fx, _| fx.sql("DELETE FROM project_directory_ownership")),
        ("refused", Some("MARKER_MALFORMED"), true, true, |fx, id| {
            std::fs::write(fx.root().join(format!("{id:06}-one/.creatorcrate-owner")), "x").unwrap()
        }),
        // Retained: nothing moved.
        ("failed", None, true, true, |fx, _| fx.fails("rename")),
        // Restored: it had moved.
        ("failed", None, true, true, |fx, _| fx.sql("CREATE TRIGGER refuse BEFORE DELETE ON projects BEGIN SELECT RAISE(ABORT, 'refused'); END")),
        // Neither: it had moved and could not go back.
        ("recovery_required", None, true, false, |fx, _| {
            fx.sql("CREATE TRIGGER refuse BEFORE DELETE ON projects BEGIN SELECT RAISE(ABORT, 'refused'); END");
            let times = AtomicU32::new(0);
            fault::arm(&fx.root(), "rename", move |_| times.fetch_add(1, Ordering::SeqCst) == 1);
        }),
        // Deleted, with what could not be removed left.
        ("done", None, false, false, |fx, _| fx.fails("remove")),
    ];
    for (case, (outcome, code, recorded, there, prepare)) in cases.iter().enumerate() {
        let mut fx = Fixture::new();
        let id = fx.created("One");
        prepare(&mut fx, id);
        let told = fx.delete(id);
        assert_eq!(ended(&told), (*outcome, *code), "case {case}: {told}");
        assert_eq!(fx.db.number("SELECT count(*) FROM projects") == 1, *recorded, "case {case}");
        let names = fx.names();
        assert_eq!(names.len(), 1, "case {case}");
        assert_eq!(names[0] == format!("{id:06}-one"), *there, "case {case}: {names:?}");
        assert!(*there || names[0].starts_with(".cc-quarantine-"), "case {case}: {names:?}");
        assert!(fx.root().join(&names[0]).join("art").is_dir(), "case {case}: whole");
        match case {
            6 => assert_eq!(fx.operations()[1], "project_delete attention - 0 pending"),
            7 => {
                assert_eq!(told["cleanup"], "incomplete");
                assert_eq!(fx.operations()[1], "project_delete settled cleanup_incomplete 1", "nothing is left protected or to be done");
            }
            _ => assert!(fx.operations()[1..].iter().all(|operation| operation == "project_delete settled compensated 1"), "case {case}"),
        }
    }
    // A project without a directory has nothing to be moved. Whether that is
    // deleted is unknown where its one commit is not confirmed.
    for (lost, outcome) in [(false, "done"), (true, "unknown")] {
        let fx = Fixture::losing(&[lost]);
        fx.sql("INSERT INTO projects (id, title, slug, status, project_type) VALUES (30, 'bare', 'bare', 'tbd', 'images')");
        assert_eq!(ended(&fx.delete(30)), (outcome, None));
        assert_eq!((fx.db.number("SELECT count(*) FROM projects"), fx.operations().len()), (0, 0));
    }
}

/// The session ends while an operation is under way: what can be is put back at
/// once, and whatever stays is recorded for the next session.
#[test]
fn an_operation_the_session_ends_under_is_left_to_be_resolved() {
    for (operation, point) in [("create", "renamed"), ("update", "renamed"), ("delete", "renamed"), ("create", "marker")] {
        let fx = Fixture::new();
        let id = fx.created("One");
        let engine = Arc::downgrade(&fx.engine);
        let ended = Arc::new(Mutex::new(None));
        let ending = Arc::clone(&ended);
        fault::arm(&fx.root(), point, move |_| {
            let engine = engine.upgrade().unwrap();
            let mut ending = ending.lock().unwrap();
            if ending.is_none() {
                *ending = Some(std::thread::spawn(move || engine.retire_by(Instant::now() + Duration::from_secs(5))));
                std::thread::sleep(Duration::from_millis(100));
            }
            false
        });
        fx.submit(&match operation {
            "create" => json!({ "operation": "create", "fields": { "title": "Two" } }),
            "update" => renaming(id, "Two"),
            _ => json!({ "operation": "delete", "project": id }),
        });
        while ended.lock().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let ended = ended.lock().unwrap().take().unwrap();
        let _ = ended.join().unwrap();
        fault::clear(&fx.root());
        // Whatever of it was still recorded, the project is there or gone, never
        // halfway, and the next session finds the rest.
        let engine = Arc::new(Engine::new(Limits { execution_threads: 4, waiting_jobs: 64, ..Limits::qualification_of_projects() }).unwrap());
        engine.start_writer_with(Store::open_expecting(&fx.db.path, GENERATION).unwrap()).unwrap();
        let lifecycle = crate::persistence::ownership::Lifecycle::Adoption;
        assert_eq!(crate::ownership::background::tests::run_on(&engine, &fx.composition, lifecycle, true), "whole", "{operation} {point}");
        let settled = fx.operations();
        assert!(settled.iter().all(|operation| operation.contains(" settled ") && operation.ends_with(" 1")), "{operation} {point}: {settled:?}");
        let projects = fx.db.number("SELECT count(*) FROM projects");
        assert_eq!(fx.names().len() as i64, projects, "{operation} {point}: {:?}", fx.names());
        let conn = fx.db.conn();
        let mut statement = conn.prepare("SELECT id FROM projects").unwrap();
        for id in statement.query_map([], |row| row.get::<_, i64>(0)).unwrap() {
            fx.directory(id.unwrap());
        }
    }
}

#[test]
fn a_specification_that_is_none_does_nothing() {
    for (text, why) in [
        (json!({ "operation": "rename" }), "\"operation\" must be"),
        (json!({ "operation": "delete" }), "\"project\" must be"),
        (json!({ "operation": "delete", "project": 0 }), "\"project\" must be"),
        (json!({ "operation": "create", "fields": [] }), "\"fields\" must be"),
        (json!({ "operation": "update", "project": 1, "fields": {} }), "\"moves\" must be"),
        (json!({ "operation": "create", "fields": { "title": 1 } }), "\"title\" must be"),
        (json!({ "operation": "create", "fields": { "title": "a", "tags": [1, 1] } }), "names a tag twice"),
        (json!({ "operation": "create", "fields": { "title": "a", "tags": ["1"] } }), "\"tags[]\" must be"),
    ] {
        let refused = Request::parse(text.to_string().as_bytes(), &SpecificationAuthority::Unbound).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
}
