//! Focused tests of the native category directory creation (L3-D1): live
//! jobs through the gated engine and the session's write owner, recovered
//! settlements entered on prepared durable states, and component checks.
//! Which kind each test is says its documentation.

use super::*;
use crate::archive::tests::{gated_engine, waiting_token};
use crate::category::tests::{OWNER, bind_project, connection, engine_with_writer, terminal};
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Declared, Engine, JobState, Snapshot, Work};
use crate::persistence::Store;
use crate::persistence::records::{ItemOutcome, ItemState};
use crate::persistence::tests::{GENERATION, application_database};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const WAIT: Duration = Duration::from_secs(20);

type Hook = Box<dyn FnOnce() + Send>;

/// What a live creation runs in its filesystem step, after its issue permit
/// and before its `mkdir`, keyed by the directory, which each test names
/// uniquely: a test's way to hold the filesystem phase.
static BEFORE: Mutex<Vec<(String, Hook)>> = Mutex::new(Vec::new());
/// What it runs right after its `mkdir` returned, before the outcome is
/// recorded.
static AFTER: Mutex<Vec<(String, Hook)>> = Mutex::new(Vec::new());

fn run(hooks: &Mutex<Vec<(String, Hook)>>, slug: &str) {
    let hook = {
        let mut hooks = hooks.lock().unwrap();
        hooks.iter().position(|(s, _)| s == slug).map(|index| hooks.remove(index).1)
    };
    if let Some(hook) = hook {
        hook();
    }
}

pub(crate) fn before_mkdir(slug: &str) {
    run(&BEFORE, slug);
}

pub(crate) fn after_mkdir(slug: &str) {
    run(&AFTER, slug);
}

/// What an enablement runs right after it observed its directory, before
/// the transaction relying on that observation: a test's way to act in the
/// validation-to-commit window.
static OBSERVED: Mutex<Vec<(String, Hook)>> = Mutex::new(Vec::new());

pub(crate) fn after_observation(slug: &str) {
    run(&OBSERVED, slug);
}

fn once_observed(slug: &str, hook: impl FnOnce() + Send + 'static) {
    OBSERVED.lock().unwrap().push((slug.to_owned(), Box::new(hook)));
}

/// What an enablement runs once bound, right before it asks for the read of
/// its directory: a test's way to act between the binding and the read.
static BEFORE_READ: Mutex<Vec<(String, Hook)>> = Mutex::new(Vec::new());

pub(crate) fn before_read(slug: &str) {
    run(&BEFORE_READ, slug);
}

fn once_bound(slug: &str, hook: impl FnOnce() + Send + 'static) {
    BEFORE_READ.lock().unwrap().push((slug.to_owned(), Box::new(hook)));
}

/// Waits until `held` holds of the engine's waiters.
fn until(engine: &Engine, what: &str, held: impl Fn(&Engine) -> bool) {
    let deadline = std::time::Instant::now() + WAIT;
    while !held(engine) {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn at_mkdir(slug: &str, hook: impl FnOnce() + Send + 'static) {
    BEFORE.lock().unwrap().push((slug.to_owned(), Box::new(hook)));
}

fn once_made(slug: &str, hook: impl FnOnce() + Send + 'static) {
    AFTER.lock().unwrap().push((slug.to_owned(), Box::new(hook)));
}

/// Holds the filesystem step of the creation of `slug` until the returned
/// sender releases it; the receiver hears once the step is held.
fn hold(slug: &str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    at_mkdir(slug, move || {
        entered.send(()).unwrap();
        released.recv_timeout(WAIT).unwrap();
    });
    (held, release)
}

/// Project 7 (`7-p`, bound to [`OWNER`] by its ownership row and its
/// directory's marker) beneath a projects root, a native workspace area and
/// an application database with the native schema.
struct Fixture {
    scratch: Scratch,
    composition: Arc<Composition>,
    database: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let projects = scratch.subdir("projects");
        std::fs::create_dir(projects.join("7-p")).unwrap();
        std::fs::write(projects.join("7-p/.creatorcrate-owner"), format!("creatorcrate-owner/1 {OWNER}\n")).unwrap();
        let native = scratch.subdir("native");
        let database = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
        bind_project(&database);
        let composition = Composition::open(&database, GENERATION, &projects, &native, "projects").unwrap();
        Fixture {
            scratch,
            composition: Arc::new(composition),
            database,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.scratch.path.join("projects/7-p").join(path)
    }

    /// A category row of project 7 at position `order`, enabled or not,
    /// with its directory if `dir`.
    fn category(&self, id: i64, slug: &str, order: i64, enabled: bool, dir: bool) {
        connection(&self.database)
            .execute(
                "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (?1, 7, ?2, ?2, ?3, ?4)",
                rusqlite::params![id, slug, order, enabled],
            )
            .unwrap();
        if dir {
            std::fs::create_dir(self.path(slug)).unwrap();
        }
    }

    /// `(id, display_name, display_order, enabled)` of project 7's
    /// categories in order.
    fn rows(&self) -> Vec<(i64, String, i64, bool)> {
        let conn = connection(&self.database);
        let mut statement = conn
            .prepare(
                "SELECT id, display_name, display_order, enabled FROM project_asset_categories
                 WHERE project_id = 7 ORDER BY display_order, id",
            )
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    fn operations(&self) -> Vec<(String, Option<String>)> {
        crate::archive::tests::operations(&self.database)
    }

    fn pending(&self) -> usize {
        let store = Store::open_expecting(&self.database, GENERATION).unwrap();
        let pending = store.pending(Some(7), "projects").unwrap().len();
        store.close().unwrap();
        pending
    }

    fn native(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.scratch.path.join("native"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn scope(&self) -> Scope {
        self.composition.project_scope(&project(), WORKSPACE_BYTES).unwrap()
    }
}

fn project() -> Project {
    Project {
        id: 7,
        directory: "7-p".to_owned(),
        archived: false,
    }
}

/// Project 8 (`8-p`), bound to an ownership token of its own as project 7
/// is to [`OWNER`], beside it.
fn second_project(fx: &Fixture) {
    let owner = "b".repeat(64);
    let projects = fx.scratch.path.join("projects");
    std::fs::create_dir(projects.join("8-p")).unwrap();
    std::fs::write(projects.join("8-p/.creatorcrate-owner"), format!("creatorcrate-owner/1 {owner}\n")).unwrap();
    let conn = connection(&fx.database);
    conn.execute(
        "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (8, 'q', '8-p', 'tbd', 'images', '8-p')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_directory_ownership (project_id, token, state) VALUES (8, ?1, 'bound')",
        [&owner],
    )
    .unwrap();
}

/// A prepared durable state of another operation: its one `effect` on
/// `path` admitted and pending, never recorded.
fn pending_effect(fx: &Fixture, n: u32, effect: Effect, path: &str) -> OperationId {
    let scope = fx.scope();
    let mut store = fx.composition.store().unwrap();
    let id = OperationId::parse(&format!("{n:032x}")).unwrap();
    let spec = OperationSpec {
        id: id.clone(),
        label: "Test effect".to_owned(),
        registration_context: None,
    };
    let (preparation, dir) = durable::prepare_unsupervised(&mut store, &scope, spec, WORKSPACE_BYTES).unwrap();
    drop(dir);
    let item = ItemSpec {
        effect,
        path: path.to_owned(),
        source_path: None,
        registration_context: None,
    };
    drop(preparation.begin(vec![item]).unwrap());
    store.write(|w| w.admit_item(&id, 0)).unwrap();
    store.close().unwrap();
    id
}

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FINGERPRINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn now_ms() -> i64 {
    let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    i64::try_from(elapsed.as_millis()).unwrap()
}

/// Runs the accepted keyed disabled creation (WP1) of `slug` in project 7
/// through its own catalogue job, its operation `operation_id` issued in
/// the creation ledger first, and returns the category it committed.
fn keyed_disabled(fx: &Fixture, engine: &Engine, submission: u64, operation_id: &str, slug: &str) -> i64 {
    use crate::category::management::{Managing, grant as catalogue};
    use crate::persistence::category::ledger;
    let now = now_ms();
    connection(&fx.database)
        .execute(
            "INSERT INTO creation_operations
                 (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'project:7:asset-categories', 'issued', ?5, ?6, ?5)",
            rusqlite::params![operation_id, GENERATION, KEY, ledger::OPERATION_TYPE, now - 1000, now + 86_400_000],
        )
        .unwrap();
    let work = Work::Continuation(Box::new(Managing::new(Arc::clone(&fx.composition), catalogue(7))));
    let id = engine.submit_gated(submission, &catalogue(7), work).unwrap().id;
    let token = waiting_token(engine, id);
    let bytes = json!({
        "project": 7,
        "operation": "create_disabled",
        "claims": {
            "operation_id": operation_id,
            "generation": GENERATION,
            "owner_key": KEY,
            "operation_type": ledger::OPERATION_TYPE,
            "target_scope": "project:7:asset-categories",
            "admission_deadline": now + 86_400_000,
            "capability": "deliver",
        },
        "fingerprint": { "version": 1, "digest": FINGERPRINT },
        "intent": { "display_name": slug, "directory_slug": slug },
    })
    .to_string()
    .into_bytes();
    engine
        .proceed(id, &token, Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true)
        .unwrap();
    let done = terminal(engine, id);
    let reported = crate::category::management::summary(done.result.as_ref().expect("a retained outcome")).unwrap()
        [crate::category::management::KIND]
        .clone();
    assert_eq!(reported["outcome"], "committed", "{reported}");
    connection(&fx.database)
        .query_row(
            "SELECT id FROM project_asset_categories WHERE project_id = 7 AND directory_slug = ?1 AND enabled = 0",
            [slug],
            |row| row.get(0),
        )
        .unwrap()
}

fn add(display_name: &str, slug: &str) -> Target {
    Target::Add {
        display_name: display_name.to_owned(),
        slug: slug.to_owned(),
    }
}

fn enable(category: i64, slug: &str) -> Target {
    Target::Enable {
        category,
        slug: slug.to_owned(),
    }
}

/// Submits the creation of `target` of project 7 under its grant and
/// authorizes its specification at its gate.
fn submit(fx: &Fixture, engine: &Engine, submission: u64, target: &Target) -> u64 {
    submit_in(fx, engine, submission, (7, "7-p"), target)
}

/// [`submit`] for the project `(id, directory)`.
fn submit_in(fx: &Fixture, engine: &Engine, submission: u64, (project, directory): (i64, &str), target: &Target) -> u64 {
    let grant = grant(project, target);
    let work = Work::Continuation(Box::new(Creating::new(Arc::clone(&fx.composition), grant.clone())));
    let id = engine.submit_gated(submission, &grant, work).unwrap().id;
    let token = waiting_token(engine, id);
    let creation = match target {
        Target::Add { display_name, slug } => json!({ "mode": "add", "display_name": display_name, "slug": slug }),
        Target::Enable { category, slug } => json!({ "mode": "enable", "category_id": category, "slug": slug }),
    };
    let spec = json!({ "scope": { "project_id": project, "directory": directory, "archived": false }, "creation": creation });
    let bytes = spec.to_string().into_bytes();
    let declared = Declared { bytes: bytes.len(), paths: 1 };
    engine.proceed(id, &token, Some(declared), 0, &bytes, true).unwrap();
    id
}

fn outcome(snapshot: &Snapshot) -> Value {
    summary(snapshot.result.as_ref().expect("a retained outcome")).expect("a creation outcome")[KIND.operation].clone()
}

/// Nothing is left reserved, owned or running.
fn quiescent(engine: &Engine) {
    assert!(engine.join().settled());
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    assert_eq!(engine.resources().in_use(Resource::Structures), Need::default());
    assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), Need::default());
}

/// V03, live: an enabled Add exclusively creates its directory, then
/// registers the category through the write owner at the position the
/// registering statement finds (after the catalogue's current last, here
/// moved after admission by an independent reorder), atomically with its
/// receipt naming the exact category id; the operation settles with nothing
/// pending or retained.
#[test]
fn an_enabled_add_creates_its_directory_and_appends_at_registration() {
    let fx = Fixture::new();
    fx.category(40, "kept-a", 0, true, true);
    fx.category(41, "kept-b", 1, false, false);
    let engine = engine_with_writer(&fx.database);
    // Another catalogue change commits while the creation is in its
    // filesystem phase: the append counts what the registration reads.
    once_made("wm-new", {
        let database = fx.database.clone();
        move || {
            connection(&database)
                .execute("UPDATE project_asset_categories SET display_order = 7 WHERE id = 41", [])
                .unwrap();
        }
    });
    let id = submit(&fx, &engine, 1, &add("  New Art  ", "wm-new"));
    let done = terminal(&engine, id);
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    let outcome = outcome(&done);
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["directory"].as_str(), outcome["phase"].as_str()),
        (Some("created"), Some("created"), Some("settled")),
        "{outcome}"
    );
    assert!(outcome["changed"].is_null(), "an Add reports no enablement change: {outcome}");
    assert!(fx.path("wm-new").is_dir());
    let created = outcome["category_id"].as_i64().unwrap();
    let rows = fx.rows();
    assert_eq!(rows.last().unwrap(), &(created, "New Art".to_owned(), 8, true), "{rows:?}");
    let reply: String = connection(&fx.database)
        .query_row("SELECT reply FROM native_registration_receipts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(reply, crate::persistence::category::creation::committed_reply(created, true));
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert_eq!(fx.pending(), 0);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    quiescent(&engine);
}

/// V03, V05, live: invalid fields are refused with the application's field
/// messages before anything is opened; a slug the catalogue already holds,
/// compared case-insensitively, is refused at the binding; an existing entry
/// whose name differs only by case is a physical collision, refused at the
/// `mkdir` and left as it is. None creates a row or a directory.
#[test]
fn an_add_refuses_invalid_fields_taken_slugs_and_colliding_entries() {
    let fx = Fixture::new();
    fx.category(40, "wm", 0, false, false);
    std::fs::create_dir(fx.path("Wm-Case")).unwrap();
    std::fs::write(fx.path("Wm-Case/kept.png"), b"kept").unwrap();
    let engine = engine_with_writer(&fx.database);

    let invalid = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("   ", "Bad Slug"))));
    assert_eq!((invalid["outcome"].as_str(), invalid["refusal"].as_str()), (Some("refused"), Some("invalid")));
    let fields: Vec<&str> = invalid["fields"].as_array().unwrap().iter().map(|f| f["field"].as_str().unwrap()).collect();
    assert_eq!(fields, ["displayName", "directorySlug"]);

    let taken = outcome(&terminal(&engine, submit(&fx, &engine, 2, &add("Again", "wm"))));
    assert_eq!((taken["outcome"].as_str(), taken["refusal"].as_str()), (Some("refused"), Some("slug_taken")), "{taken}");
    assert!(!fx.path("wm").exists());

    let collided = outcome(&terminal(&engine, submit(&fx, &engine, 3, &add("Case", "wm-case"))));
    assert_eq!((collided["outcome"].as_str(), collided["refusal"].as_str()), (Some("refused"), Some("exists")), "{collided}");
    assert!(!fx.path("wm-case").exists());
    assert_eq!(std::fs::read(fx.path("Wm-Case/kept.png")).unwrap(), b"kept");

    assert_eq!(fx.rows().len(), 1);
    // The collision's operation recorded its refusal and settled.
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert_eq!(fx.pending(), 0);
    quiescent(&engine);
}

/// V04, live: enabling a category whose valid directory exists changes the
/// catalogue alone: no operation is recorded, the directory and its contents
/// are untouched, and the category keeps its identity, slug and position.
#[test]
fn an_enablement_of_an_existing_directory_changes_the_catalogue_only() {
    let fx = Fixture::new();
    fx.category(40, "kept-a", 0, true, true);
    fx.category(41, "wm-kept", 1, false, true);
    std::fs::write(fx.path("wm-kept/page.png"), b"page").unwrap();
    let engine = engine_with_writer(&fx.database);
    let done = terminal(&engine, submit(&fx, &engine, 1, &enable(41, "wm-kept")));
    let outcome = outcome(&done);
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["directory"].as_str(), outcome["category_id"].as_i64()),
        (Some("enabled"), Some("existing"), Some(41)),
        "{outcome}"
    );
    assert_eq!(outcome["changed"], true, "{outcome}");
    assert_eq!(fx.rows(), [(40, "kept-a".to_owned(), 0, true), (41, "wm-kept".to_owned(), 1, true)]);
    assert_eq!(std::fs::read(fx.path("wm-kept/page.png")).unwrap(), b"page");
    assert!(fx.operations().is_empty(), "nothing physical is recorded");
    assert_eq!(engine.writer_stats().unwrap().committed, 2, "the binding and the enablement");
    quiescent(&engine);
}

/// V04, live: enabling a category whose directory is missing creates it for
/// exactly that category: no new row, its identity, slug and position kept,
/// its receipt naming it as enabled, not created.
#[test]
fn an_enablement_of_a_missing_directory_creates_it_for_the_same_category() {
    let fx = Fixture::new();
    fx.category(40, "kept-a", 0, true, true);
    fx.category(41, "wm-missing", 1, false, false);
    let engine = engine_with_writer(&fx.database);
    let done = terminal(&engine, submit(&fx, &engine, 1, &enable(41, "wm-missing")));
    let outcome = outcome(&done);
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["directory"].as_str(), outcome["category_id"].as_i64()),
        (Some("enabled"), Some("created"), Some(41)),
        "{outcome}"
    );
    assert_eq!(outcome["changed"], true, "{outcome}");
    assert!(fx.path("wm-missing").is_dir());
    assert_eq!(fx.rows(), [(40, "kept-a".to_owned(), 0, true), (41, "wm-missing".to_owned(), 1, true)]);
    let reply: String = connection(&fx.database)
        .query_row("SELECT reply FROM native_registration_receipts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(reply, crate::persistence::category::creation::committed_reply(41, false));
    assert_eq!(fx.pending(), 0);
    quiescent(&engine);
}

/// V04, live: a file or a link in the directory's place is refused as the
/// application refuses it, nothing created or changed; a category that no
/// longer names the slug is refused at the binding.
#[test]
fn an_enablement_refuses_a_file_a_link_or_a_changed_category() {
    let fx = Fixture::new();
    fx.category(40, "wm-file", 0, false, false);
    fx.category(41, "wm-link", 1, false, false);
    fx.category(42, "wm-other", 2, false, false);
    std::fs::write(fx.path("wm-file"), b"file").unwrap();
    std::os::unix::fs::symlink(fx.scratch.subdir("outside"), fx.path("wm-link")).unwrap();
    let engine = engine_with_writer(&fx.database);
    for (submission, target, refusal) in [
        (1, enable(40, "wm-file"), "wrong_type"),
        (2, enable(41, "wm-link"), "link"),
        (3, enable(42, "wm-renamed"), "changed"),
    ] {
        let outcome = outcome(&terminal(&engine, submit(&fx, &engine, submission, &target)));
        assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some(refusal)), "{outcome}");
    }
    assert!(fx.rows().iter().all(|row| !row.3));
    assert_eq!(std::fs::read(fx.path("wm-file")).unwrap(), b"file");
    assert!(!fx.path("wm-renamed").exists());
    assert!(fx.operations().is_empty());
    quiescent(&engine);
}

/// V09, live: a registration definitively refused after this operation's
/// own `mkdir` (the slug taken meanwhile, as a keyed disabled Add committing
/// first would take it; simulated by the catalogue row itself) closes the
/// round in the refusing transaction, and the shared cleanup removes the
/// created directory empty-only, releases its protection and settles.
#[test]
fn a_refused_registration_compensates_only_the_directory_it_created() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    once_made("wm-race", {
        let database = fx.database.clone();
        move || {
            connection(&database)
                .execute(
                    "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                     VALUES (90, 7, 'First', 'WM-race', 0, 0)",
                    [],
                )
                .unwrap();
        }
    });
    let outcome = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Race", "wm-race"))));
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["refusal"].as_str(), outcome["directory"].as_str()),
        (Some("refused"), Some("slug_taken"), Some("compensated")),
        "{outcome}"
    );
    assert_eq!(
        (outcome["compensation"].as_str(), outcome["phase"].as_str(), outcome["transition"].as_str()),
        (Some("recorded"), Some("settled"), None),
        "{outcome}"
    );
    assert!(!fx.path("wm-race").exists());
    assert_eq!(fx.rows(), [(90, "First".to_owned(), 0, false)]);
    let (permit, receipts): (String, i64) = connection(&fx.database)
        .query_row(
            "SELECT permit_token, (SELECT count(*) FROM native_registration_receipts) FROM native_operations",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((permit.as_str(), receipts), (crate::persistence::registration::CLOSED_PERMIT, 0));
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert_eq!(fx.pending(), 0);
    quiescent(&engine);
}

/// V09, live: a created directory that is no longer empty when its refused
/// registration would compensate it is kept exactly as it is, still
/// protected, and the operation waits in `attention` for an explicit
/// decision, reporting the compensation due.
#[test]
fn a_refused_registration_keeps_a_created_directory_no_longer_empty() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    once_made("wm-filled", {
        let database = fx.database.clone();
        let filled = fx.path("wm-filled/late.png");
        move || {
            std::fs::write(filled, b"late").unwrap();
            connection(&database)
                .execute(
                    "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
                     VALUES (7, 'First', 'wm-filled', 0, 0)",
                    [],
                )
                .unwrap();
        }
    });
    let outcome = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Filled", "wm-filled"))));
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["refusal"].as_str(), outcome["directory"].as_str()),
        (Some("refused"), Some("slug_taken"), Some("kept")),
        "{outcome}"
    );
    assert_eq!(outcome["compensation"], "not_applied", "{outcome}");
    assert_eq!((outcome["phase"].as_str(), outcome["transition"].as_str()), (Some("attention"), None), "{outcome}");
    assert_eq!(std::fs::read(fx.path("wm-filled/late.png")).unwrap(), b"late");
    assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
    assert_eq!(fx.pending(), 1, "the kept directory stays protected");
    quiescent(&engine);
}

/// V05, live: two requests for the same target share its grant and run in
/// order. Two requests for the same directory under different grants meet
/// at the durable admission: while an Add's member is admitted (held in its
/// filesystem step), a disabled category of the same slug committed
/// meanwhile (simulated by its row, as a keyed disabled Add commits it) and
/// then enabled has its directory's creation refused at its admission,
/// creating nothing; the Add's registration then finds the slug taken and
/// its directory is compensated. An independent Add in the same project runs
/// beside both. A category deletion's admitted absent capture likewise
/// refuses the creation of its directory by an enablement.
#[test]
fn incompatible_directory_effects_are_refused_at_admission() {
    let fx = Fixture::new();
    fx.category(50, "wm-gone", 0, false, false);
    let engine = engine_with_writer(&fx.database);

    let (held, release) = hold("wm-same");
    let first = submit(&fx, &engine, 1, &add("Same", "wm-same"));
    held.recv_timeout(WAIT).unwrap();
    fx.category(52, "wm-same", 1, false, false);
    let second = outcome(&terminal(&engine, submit(&fx, &engine, 2, &enable(52, "wm-same"))));
    assert_eq!((second["outcome"].as_str(), second["refusal"].as_str()), (Some("refused"), Some("in_use")), "{second}");
    assert!(!fx.path("wm-same").exists());
    let independent = outcome(&terminal(&engine, submit(&fx, &engine, 3, &add("Other", "wm-other"))));
    assert_eq!(independent["outcome"], "created", "{independent}");
    release.send(()).unwrap();
    let first = outcome(&terminal(&engine, first));
    assert_eq!(
        (first["outcome"].as_str(), first["refusal"].as_str(), first["directory"].as_str()),
        (Some("refused"), Some("slug_taken"), Some("compensated")),
        "{first}"
    );
    assert!(!fx.path("wm-same").exists());

    // The deletion of category 50 finds its directory absent and holds the
    // path under its admitted protection until its round is registered.
    let (entered, deleting) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    crate::category::tests::at_eligibility("wm-gone", move || {
        entered.send(()).unwrap();
        wait.recv_timeout(WAIT).unwrap();
    });
    let deletion = crate::category::tests::submit_deletion(&fx.composition, &engine, 4, 50, "wm-gone");
    deleting.recv_timeout(WAIT).unwrap();
    let refused = outcome(&terminal(&engine, submit(&fx, &engine, 5, &enable(50, "wm-gone"))));
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("in_use")), "{refused}");
    assert!(!fx.path("wm-gone").exists());
    go.send(()).unwrap();
    assert_eq!(crate::category::tests::deletion(&terminal(&engine, deletion))["outcome"], "deleted");
    assert_eq!(fx.pending(), 0);
    quiescent(&engine);
}

/// V10 (RC-02 Finding 1, implementation level), live: while the creation's
/// filesystem step is held (after its issue permit, before its `mkdir`), an
/// independent transaction on another connection takes the database's write
/// lock at once (`BEGIN IMMEDIATE` with no busy wait), and a catalogue
/// change of the same project commits through the same write owner: the
/// held phase occupies no write transaction and no writer. Only then is the
/// filesystem step released, and the creation completes.
#[test]
fn the_filesystem_phase_holds_no_write_transaction() {
    let fx = Fixture::new();
    fx.category(40, "kept-a", 0, true, true);
    let engine = engine_with_writer(&fx.database);
    let (held, release) = hold("wm-slow");
    let creation = submit(&fx, &engine, 1, &add("Slow", "wm-slow"));
    held.recv_timeout(WAIT).unwrap();

    let conn = rusqlite::Connection::open(&fx.database).unwrap();
    conn.busy_timeout(Duration::ZERO).unwrap();
    conn.execute_batch(
        "BEGIN IMMEDIATE; UPDATE projects SET title = 'renamed while held' WHERE id = 7; COMMIT;",
    )
    .expect("the write lock is free while the filesystem phase is held");

    let work = Work::Continuation(Box::new(crate::category::management::Managing::new(
        Arc::clone(&fx.composition),
        crate::category::management::grant(7),
    )));
    let rename = engine.submit_gated(2, &crate::category::management::grant(7), work).unwrap().id;
    let token = waiting_token(&engine, rename);
    let bytes = json!({ "project": 7, "operation": "rename", "category": 40, "display_name": "Renamed" })
        .to_string()
        .into_bytes();
    engine
        .proceed(rename, &token, Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true)
        .unwrap();
    assert_eq!(terminal(&engine, rename).state, JobState::Succeeded);
    assert_eq!(fx.rows()[0].1, "Renamed");

    // C07: an independent sibling creation in the same project and a
    // creation in a second project complete while it is held.
    let sibling = outcome(&terminal(&engine, submit(&fx, &engine, 3, &add("Sibling", "wm-sibling"))));
    assert_eq!((sibling["outcome"].as_str(), sibling["phase"].as_str()), (Some("created"), Some("settled")), "{sibling}");
    assert!(fx.path("wm-sibling").is_dir());
    second_project(&fx);
    let other = outcome(&terminal(&engine, submit_in(&fx, &engine, 4, (8, "8-p"), &add("Elsewhere", "wm-slow"))));
    assert_eq!((other["outcome"].as_str(), other["phase"].as_str()), (Some("created"), Some("settled")), "{other}");
    assert!(fx.scratch.path.join("projects/8-p/wm-slow").is_dir());

    assert!(!fx.path("wm-slow").exists(), "the filesystem phase is still held");
    assert!(matches!(engine.status(creation).unwrap().state, JobState::Running));

    release.send(()).unwrap();
    assert_eq!(outcome(&terminal(&engine, creation))["outcome"], "created");
    quiescent(&engine);
}

/// V06, V07, live with the write owner's lost confirmations: the outcome
/// recording, the completion and the registration each commit with their
/// confirmation lost; the write owner attempts each again and recognizes it
/// from the records (the receipt, for the registration), the `mkdir` is
/// issued once, and the creation completes.
#[test]
fn lost_confirmations_are_recognized_and_the_mkdir_is_never_repeated() {
    let fx = Fixture::new();
    // Bind, identify, prepare, begin and admit precede the recording (6th),
    // the completion (7th) and the registration (8th).
    for (submission, slug, before) in [(1, "lost-record", 5), (2, "lost-complete", 6), (3, "lost-register", 7)] {
        let engine = gated_engine();
        let mut store = Store::open_expecting(&fx.database, GENERATION).unwrap();
        let mut pattern = vec![false; before];
        pattern.push(true);
        store.lose_confirmations(&pattern);
        engine.start_writer_with(store).unwrap();
        let made = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&made);
        once_made(slug, move || *counted.lock().unwrap() += 1);
        let outcome = outcome(&terminal(&engine, submit(&fx, &engine, submission, &add(slug, slug))));
        assert_eq!(outcome["outcome"], "created", "{slug}: {outcome}");
        assert_eq!(*made.lock().unwrap(), 1, "{slug}");
        assert!(fx.path(slug).is_dir());
        quiescent(&engine);
    }
    assert_eq!(fx.rows().len(), 3);
    assert_eq!(fx.pending(), 0);
}

/// L3-R3, live: an existing directory's enablement whose commit is applied
/// with its confirmation lost has no record of its own effect, so it is
/// delivered `uncertain` and never attempted again.
#[test]
fn an_uncertain_existing_enablement_is_delivered_uncertain_and_not_repeated() {
    let fx = Fixture::new();
    fx.category(41, "wm-uncertain", 0, false, true);
    let engine = gated_engine();
    let mut store = Store::open_expecting(&fx.database, GENERATION).unwrap();
    store.lose_confirmations(&[false, true]);
    engine.start_writer_with(store).unwrap();
    let outcome = outcome(&terminal(&engine, submit(&fx, &engine, 1, &enable(41, "wm-uncertain"))));
    assert_eq!(outcome["outcome"], "uncertain", "{outcome}");
    assert!(outcome["changed"].is_null(), "an uncertain commit establishes no change: {outcome}");
    assert!(fx.rows()[0].3, "the lost commit applied");
    quiescent(&engine);
}

/// What a recovered creation settlement delivered.
#[derive(Debug)]
struct Delivered {
    end: String,
    registration: Settlement,
    conditions: Vec<Condition>,
    compensation: Compensation,
    phase: Option<Phase>,
}

type Slot = Arc<Mutex<Option<Delivered>>>;

/// Enters the recovered settlement of `id` as a job of its own: owned, its
/// capacity reserved, then handed over, its writes attempted by the
/// engine's write owner.
struct Entering {
    id: OperationId,
    scope: Arc<Scope>,
    authority: Option<Authority>,
    inject: Option<crate::category::settlement::Inject>,
    slot: Slot,
}

impl Continuation for Entering {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "enter",
            ..Identity::default()
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Resumed => {
                match execution.own(GENERATION, self.id.as_str()) {
                    Ok(owned) => self.authority = Some(owned.into_authority()),
                    Err(refused) => return Next::Done(Err(format!("not owned: {refused:?}"))),
                }
                let mut needs = resumable::needs(1);
                needs.push((Resource::Structures, Need::new(0, crate::generated::cleanup::SUCCESSOR_BYTES)));
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
            }
            Completion::Reserved(mut reservation) => {
                let request = reservation.split(Resource::DatabaseRequests, Need::count(1)).unwrap();
                let slot = Arc::clone(&self.slot);
                let report: Report = Box::new(move |_, cleaned| {
                    let Cleaned { end, registration, conditions, compensation, phase, .. } = cleaned;
                    *slot.lock().unwrap() =
                        Some(Delivered { end: format!("{end:?}"), registration, conditions, compensation, phase });
                    Ok(())
                });
                let authority = self.authority.take().expect("owned at submission");
                let settling =
                    CreationSettling::recovered(self.id.clone(), authority, Arc::clone(&self.scope), (request, reservation), report);
                let next: Box<dyn Continuation> = Box::new(match self.inject.take() {
                    Some(inject) => settling.injecting(inject),
                    None => settling,
                });
                Next::Await(next, Wait::Yield)
            }
            other => Next::Done(Err(format!("the entry resumed with {other:?}"))),
        }
    }
}

static SUBMISSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);

fn settle_recovered(engine: &Engine, scope: Scope, id: &OperationId, inject: Option<crate::category::settlement::Inject>) -> Delivered {
    let slot = Slot::default();
    let entering = Entering {
        id: id.clone(),
        scope: Arc::new(scope),
        authority: None,
        inject,
        slot: Arc::clone(&slot),
    };
    let submission = SUBMISSIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let job = engine.submit(submission, "7", Work::Continuation(Box::new(entering))).unwrap().id;
    terminal(engine, job);
    slot.lock().unwrap().take().expect("a delivered result")
}

/// A prepared durable state: the Add of `slug` recorded, its private
/// directory created and bound, its intent recorded (`executing`). With
/// `admitted`, its member is admitted (pending, unrecorded, as an
/// interruption around the `mkdir` leaves it); with `mkdir`, the directory
/// exists; with `recorded`, the member's outcome is recorded as given.
fn prepared(fx: &Fixture, n: u32, slug: &str, admitted: bool, mkdir: bool, recorded: Option<ItemState>) -> OperationId {
    let scope = fx.scope();
    let mut store = fx.composition.store().unwrap();
    let id = OperationId::parse(&format!("{n:032x}")).unwrap();
    let creation = Creation {
        project_id: 7,
        slug: slug.to_owned(),
        mode: Mode::Add {
            display_name: slug.to_owned(),
        },
        original: Original {
            directory: "7-p".to_owned(),
            owner: OWNER.to_owned(),
        },
    };
    let spec = OperationSpec {
        id: id.clone(),
        label: LABEL.to_owned(),
        registration_context: Some(creation.context()),
    };
    let (preparation, dir) = durable::prepare_unsupervised(&mut store, &scope, spec, WORKSPACE_BYTES).unwrap();
    drop(dir);
    let item = ItemSpec {
        effect: Effect::CreateDirectory,
        path: slug.to_owned(),
        source_path: None,
        registration_context: None,
    };
    drop(preparation.begin(vec![item]).unwrap());
    if admitted {
        store.write(|w| w.admit_item(&id, 0)).unwrap();
    }
    if mkdir {
        std::fs::create_dir(fx.path(slug)).unwrap();
    }
    if let Some(state) = recorded {
        let outcome = ItemOutcome {
            state,
            stage_name: None,
            stage_length: None,
            retained_slot: None,
            retained_kind: None,
            pending: state != ItemState::NotApplied,
            detail: None,
        };
        store.write(|w| w.record_outcome(&id, 0, &outcome)).unwrap();
    }
    store.close().unwrap();
    id
}

/// V08, prepared states, recovered: a member recorded applied (interrupted
/// before its completion) is completed, registered with the category
/// appended as the catalogue then reads, and settled; a member admitted and
/// never recorded is uncertain whether or not a directory is there (its
/// existence is never taken as this operation's creation): it is classified
/// `uncertain`, stays protected with the directory kept, and no category is
/// registered; one never admitted was never issued and settles.
#[test]
fn interrupted_creations_recover_from_their_records() {
    let fx = Fixture::new();
    fx.category(40, "kept-a", 0, true, true);
    let applied = prepared(&fx, 1, "r-applied", true, true, Some(ItemState::Applied));
    let unknown = prepared(&fx, 2, "r-unknown", true, true, None);
    let unissued = prepared(&fx, 3, "r-unissued", true, false, None);
    let unadmitted = prepared(&fx, 4, "r-unadmitted", false, false, None);
    let engine = engine_with_writer(&fx.database);

    let delivered = settle_recovered(&engine, fx.scope(), &applied, None);
    assert!(matches!(delivered.registration, Settlement::Committed { .. }), "{delivered:?}");
    assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
    assert_eq!(fx.rows().last().unwrap().1, "r-applied");
    assert_eq!(fx.rows().last().unwrap().2, 1);

    for (id, slug, exists) in [(&unknown, "r-unknown", true), (&unissued, "r-unissued", false)] {
        let delivered = settle_recovered(&engine, fx.scope(), id, None);
        assert!(delivered.end.contains("Unresolved"), "{slug}: {delivered:?}");
        assert!(
            delivered.conditions.iter().any(|c| matches!(c, Condition::Uncertain { path, .. } if path == slug)),
            "{slug}: {delivered:?}"
        );
        assert_eq!(fx.path(slug).exists(), exists);
    }
    let delivered = settle_recovered(&engine, fx.scope(), &unadmitted, None);
    assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
    assert_eq!(fx.rows().len(), 2, "only the applied creation registered a category");
    assert_eq!(fx.pending(), 2, "the two uncertain members stay protected");
    quiescent(&engine);
}

/// V07, V08, REG-01, prepared state, recovered: a registration failing for
/// a database reason is never a refusal and compensates nothing: the round
/// stays `registering` and the created directory protected; a later
/// recovered settlement registers it. A recovered creation whose original
/// binding the catalogue no longer holds is withheld exactly as it is.
#[test]
fn a_failed_registration_is_recovered_and_a_changed_binding_withheld() {
    let fx = Fixture::new();
    let failing = prepared(&fx, 5, "r-failing", true, true, Some(ItemState::Applied));
    let engine = engine_with_writer(&fx.database);
    let inject: crate::category::settlement::Inject = Arc::new(|step| {
        (step == "creation_register").then(|| PersistenceError::Conflict("injected: the registration did not run".to_owned()))
    });
    let delivered = settle_recovered(&engine, fx.scope(), &failing, Some(inject));
    assert!(!matches!(delivered.registration, Settlement::Committed { .. } | Settlement::Refused { .. }), "{delivered:?}");
    assert!(fx.path("r-failing").is_dir());
    assert_eq!(fx.operations().last().unwrap().0, "registering");
    assert_eq!(fx.pending(), 1);

    let delivered = settle_recovered(&engine, fx.scope(), &failing, None);
    assert!(matches!(delivered.registration, Settlement::Committed { .. }), "{delivered:?}");
    assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
    assert_eq!(fx.rows().len(), 1);

    let moved = prepared(&fx, 6, "r-moved", true, true, Some(ItemState::Applied));
    connection(&fx.database)
        .execute("UPDATE project_directory_ownership SET token = ?1 WHERE project_id = 7", ["f".repeat(64)])
        .unwrap();
    let delivered = settle_recovered(&engine, fx.scope(), &moved, None);
    assert!(delivered.end.contains("Withheld"), "{delivered:?}");
    assert!(fx.path("r-moved").is_dir());
    assert_eq!(fx.rows().len(), 1);
    quiescent(&engine);
}

/// Identification (component): only a creation's exact shape is one; any
/// other shape labelled a creation is malformed, and a creation context on
/// another label too. Every generic entry withholds a creation.
#[test]
fn only_an_exact_creation_is_identified_and_generic_entries_withhold_it() {
    use crate::persistence::category::{Member, identify_parts};
    let creation = Creation {
        project_id: 7,
        slug: "wm".to_owned(),
        mode: Mode::Enable { category_id: 40 },
        original: Original {
            directory: "7-p".to_owned(),
            owner: OWNER.to_owned(),
        },
    };
    let context = creation.context();
    let member = |effect, path, context| Member { ordinal: 0, effect, path, context };
    let identify = |label: &str, context: Option<&str>, members: Vec<Member<'_>>, phase| {
        identify_parts(label, Some(7), phase, context, members, false)
    };
    assert_eq!(
        identify(LABEL, Some(&context), vec![member(Effect::CreateDirectory, "wm", None)], Phase::Executing),
        Identified::Creation(creation.clone())
    );
    assert_eq!(identify(LABEL, Some(&context), vec![], Phase::Preparing), Identified::Creation(creation));
    for (members, phase) in [
        (vec![], Phase::Executing),
        (vec![member(Effect::Capture, "wm", None)], Phase::Executing),
        (vec![member(Effect::CreateDirectory, "other", None)], Phase::Executing),
        (vec![member(Effect::CreateDirectory, "wm", Some(context.as_str()))], Phase::Executing),
        (vec![member(Effect::CreateDirectory, "wm", None)], Phase::Preparing),
    ] {
        assert!(matches!(identify(LABEL, Some(&context), members, phase), Identified::Malformed(_)));
    }
    assert!(matches!(identify(LABEL, None, vec![], Phase::Preparing), Identified::Malformed(_)));
    assert!(matches!(identify("Archive", Some(&context), vec![], Phase::Executing), Identified::Malformed(_)));
    let malformed_mode = context.replace("\"enable\"", "\"other\"");
    assert!(matches!(identify(LABEL, Some(&malformed_mode), vec![], Phase::Preparing), Identified::Malformed(_)));

    // Generic entries refuse a recorded creation.
    let fx = Fixture::new();
    let id = prepared(&fx, 7, "g-withheld", true, true, Some(ItemState::Applied));
    let mut store = fx.composition.store().unwrap();
    let refused = store.write(|w| w.issue_registration(&id)).unwrap_err();
    assert!(refused.to_string().contains("only by its own settlement"), "{refused}");
    store.close().unwrap();
}

/// V11 (component): what a creation reserves needs no allowance of its own:
/// its structure, the shared successors included, stays within what the
/// engine already sizes structure capacity by for one generated execution of
/// a single path; its specification claim grows with its size; and a
/// request decodes from its spans, refused where it names another target
/// than its grant.
#[test]
fn the_creation_fits_the_existing_structure_and_specification_capacity() {
    let maximal = crate::generated::resumable::maximal_structure_bytes(1, 1 << 10);
    assert!(STRUCTURE_BYTES <= maximal, "{STRUCTURE_BYTES} > {maximal}");
    let fx = Fixture::new();
    let creating = Creating::new(Arc::clone(&fx.composition), grant(7, &add("x", "wm")));
    let claim = |bytes| creating.specification_claim(Declared { bytes, paths: 1 });
    assert!(claim(64) <= claim(65));
    let spec = |creation: Value| {
        json!({ "scope": { "project_id": 7, "directory": "7-p", "archived": false, "ignored": [[1], {"a": "b"}] }, "creation": creation })
            .to_string()
    };
    let parsed = Request::parse(spec(json!({ "mode": "add", "display_name": " Art ", "slug": "wm" })).as_bytes(), &grant(7, &add("x", "wm")))
        .unwrap()
        .unwrap();
    assert_eq!(parsed.target, add("Art", "wm"));
    let enabling = grant(7, &enable(40, "wm"));
    assert!(Request::parse(spec(json!({ "mode": "enable", "category_id": 40, "slug": "wm" })).as_bytes(), &enabling).unwrap().is_ok());
    for refused in [
        spec(json!({ "mode": "enable", "category_id": 41, "slug": "wm" })),
        spec(json!({ "mode": "enable", "category_id": [40], "slug": "wm" })),
        spec(json!({ "mode": "enable", "category_id": 40, "slug": "a/b" })),
        spec(json!({ "mode": "rename", "category_id": 40, "slug": "wm" })),
        "{\"scope\":".to_owned(),
    ] {
        assert!(Request::parse(refused.as_bytes(), &enabling).is_err(), "{refused}");
    }
}

/// C01 (WP2-R1-F01, failure A), live: an enabled Add's `mkdir` created its
/// directory and is held before its outcome is recorded; the accepted keyed
/// disabled creation (WP1) then takes the slug as category X. The
/// enablement of X finds the Add's directory there, but its binding
/// transaction finds the Add's pending exclusive creation and refuses it
/// `in_use` before anything relies on the observation: X stays disabled.
/// Released, the Add's registration is refused (the slug is taken) and its
/// own empty directory compensated, so X is left disabled with no directory
/// rather than enabled without one.
#[test]
fn c01_an_existing_directory_enablement_never_commits_over_a_pending_add() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    let (made, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    once_made("wm-raced", move || {
        made.send(()).unwrap();
        released.recv_timeout(WAIT).unwrap();
    });
    let add = submit(&fx, &engine, 1, &add("Raced", "wm-raced"));
    held.recv_timeout(WAIT).unwrap();
    assert!(fx.path("wm-raced").is_dir(), "the Add created its directory");
    let category = keyed_disabled(&fx, &engine, 2, "fedcba9876543210fedcba9876543210", "wm-raced");

    let enabled = outcome(&terminal(&engine, submit(&fx, &engine, 3, &enable(category, "wm-raced"))));
    assert_eq!((enabled["outcome"].as_str(), enabled["refusal"].as_str()), (Some("refused"), Some("in_use")), "{enabled}");
    assert!(enabled["changed"].is_null(), "{enabled}");
    assert!(fx.rows().iter().all(|row| !row.3), "nothing is enabled");

    release.send(()).unwrap();
    let added = outcome(&terminal(&engine, add));
    assert_eq!(
        (added["outcome"].as_str(), added["refusal"].as_str(), added["directory"].as_str(), added["phase"].as_str()),
        (Some("refused"), Some("slug_taken"), Some("compensated"), Some("settled")),
        "{added}"
    );
    assert!(!fx.path("wm-raced").exists());
    assert_eq!(fx.rows(), [(category, "wm-raced".to_owned(), 0, false)]);
    assert_eq!(fx.pending(), 0);

    // With nothing pending any more, the enablement creates the directory
    // for exactly that category.
    let enabled = outcome(&terminal(&engine, submit(&fx, &engine, 4, &enable(category, "wm-raced"))));
    assert_eq!(
        (enabled["outcome"].as_str(), enabled["directory"].as_str(), enabled["changed"].as_bool()),
        (Some("enabled"), Some("created"), Some(true)),
        "{enabled}"
    );
    assert!(fx.path("wm-raced").is_dir());
    quiescent(&engine);
}

/// C01 (C1-R1-F1), live, the order that was unsafe: the enablement of
/// category 70 holds the live read of its directory and has observed it
/// present; right then the category's native deletion is submitted. Its
/// capture is admitted, and its claim is refused while the read is held, so
/// it waits for it (a claim waiter holding no worker): nothing is captured,
/// so no later settlement of that deletion (deleted, or kept by recovery
/// with the category present) can follow a removal issued between the
/// observation and the commit. Meanwhile independent work completes: an Add
/// beside it, an Add in another project and a catalogue creation in the
/// same project. The enablement's transaction finds the admitted capture
/// pending and refuses `in_use` (the retained durable check), enabling
/// nothing; once its job has ended the capture is claimed and the deletion
/// removes directory and category under its own authority, so the read was
/// not kept past the job.
#[test]
fn c01_a_capture_waits_while_an_enablement_observes_its_directory() {
    let fx = Fixture::new();
    fx.category(70, "wm-observed", 0, false, true);
    second_project(&fx);
    let engine = engine_with_writer(&fx.database);
    let deletion = Arc::new(Mutex::new(None));
    let (observing, observed) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    once_observed("wm-observed", {
        let (composition, engine, deletion) = (Arc::clone(&fx.composition), Arc::clone(&engine), Arc::clone(&deletion));
        move || {
            let id = crate::category::tests::submit_deletion(&composition, &engine, 2, 70, "wm-observed");
            *deletion.lock().unwrap() = Some(id);
            until(&engine, "the capture waits for its claim", |engine| engine.authority_waiters().0 == 1);
            observing.send(()).unwrap();
            wait.recv_timeout(WAIT).unwrap();
        }
    });
    let enabling = submit(&fx, &engine, 1, &enable(70, "wm-observed"));
    observed.recv_timeout(WAIT).unwrap();
    assert!(fx.path("wm-observed").is_dir(), "nothing is captured while the observation is held");
    assert_eq!(fx.pending(), 1, "the capture is admitted, not issued");
    let sibling = outcome(&terminal(&engine, submit(&fx, &engine, 3, &add("Beside", "wm-observed-x"))));
    assert_eq!(sibling["outcome"], "created", "{sibling}");
    let other = outcome(&terminal(&engine, submit_in(&fx, &engine, 4, (8, "8-p"), &add("Other", "wm-observed"))));
    assert_eq!(other["outcome"], "created", "{other}");
    keyed_disabled(&fx, &engine, 5, "c01c01c01c01c01c01c01c01c01c01c0", "wm-catalogued");
    assert_eq!(engine.authority_waiters().0, 1, "the capture still waits");
    go.send(()).unwrap();

    let enabled = outcome(&terminal(&engine, enabling));
    assert_eq!(
        (enabled["outcome"].as_str(), enabled["refusal"].as_str(), enabled["directory"].as_str()),
        (Some("refused"), Some("in_use"), Some("existing")),
        "{enabled}"
    );
    assert!(enabled["changed"].is_null(), "{enabled}");
    assert!(!fx.rows().iter().any(|row| row.0 == 70 && row.3), "not enabled");
    let deletion = deletion.lock().unwrap().take().expect("the deletion was submitted");
    assert_eq!(crate::category::tests::deletion(&terminal(&engine, deletion))["outcome"], "deleted");
    assert!(!fx.path("wm-observed").exists());
    assert!(fx.rows().iter().all(|row| row.0 != 70), "{:?}", fx.rows());
    assert_eq!(fx.pending(), 0);
    assert_eq!(engine.authority_waiters(), (0, 0));
    quiescent(&engine);
}

/// C01, live, the other order: an enablement of category 71 is bound while
/// the directory is present, and right then the category's deletion claims
/// and records its capture (held before its eligibility transition). The
/// enablement's read then waits for the held capture (a capacity waiter
/// that is not authorizable, holding no worker) and observes nothing yet.
/// Released, the deletion settles `deleted`; the read is granted, the
/// directory observed absent and the read given up, and the creation's own
/// admission finds the category gone: nothing is created or enabled. The
/// read's own release never holds up the creation's write claim.
#[test]
fn c01_an_enablement_waits_for_a_held_capture_before_it_observes() {
    let fx = Fixture::new();
    fx.category(71, "wm-held", 0, false, true);
    let engine = engine_with_writer(&fx.database);
    let (captured, capturing) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    crate::category::tests::at_eligibility("wm-held", move || {
        captured.send(()).unwrap();
        wait.recv_timeout(WAIT).unwrap();
    });
    let deletion = Arc::new(Mutex::new(None));
    once_bound("wm-held", {
        let (composition, engine, deletion) = (Arc::clone(&fx.composition), Arc::clone(&engine), Arc::clone(&deletion));
        move || {
            let id = crate::category::tests::submit_deletion(&composition, &engine, 2, 71, "wm-held");
            *deletion.lock().unwrap() = Some(id);
            capturing.recv_timeout(WAIT).unwrap();
        }
    });
    let enabling = submit(&fx, &engine, 1, &enable(71, "wm-held"));
    until(&engine, "the read waits for the held capture", |engine| engine.continuations().0 == 1);
    assert!(!fx.path("wm-held").exists(), "captured");
    go.send(()).unwrap();
    let deletion = deletion.lock().unwrap().take().expect("the deletion was submitted");
    assert_eq!(crate::category::tests::deletion(&terminal(&engine, deletion))["outcome"], "deleted");

    let enabled = outcome(&terminal(&engine, enabling));
    assert_eq!(
        (enabled["outcome"].as_str(), enabled["refusal"].as_str()),
        (Some("refused"), Some("category_missing")),
        "{enabled}"
    );
    assert!(enabled["directory"].is_null(), "{enabled}");
    assert!(!fx.path("wm-held").exists() && fx.rows().is_empty());
    assert_eq!(fx.pending(), 0);
    quiescent(&engine);
}

/// C01, prepared durable state and the accepted recovery Keep: category 72's
/// directory was taken away by another operation's capture, whose outcome is
/// uncertain, and which waits in `attention` with the category present. The
/// enablement is refused `in_use` while that capture is pending (the
/// retained durable check). Recovery keeps the operation (L2's Keep,
/// unchanged): its protection is released, nothing restored and the
/// category left. The enablement then observes the directory absent under
/// its read and creates it for exactly that category: it is never enabled
/// over a missing directory.
#[test]
fn c01_after_a_kept_capture_an_enablement_creates_the_missing_directory() {
    let fx = Fixture::new();
    fx.category(72, "wm-kept", 0, false, false);
    let capture = pending_effect(&fx, 0xc1, Effect::Capture, "wm-kept");
    let mut store = fx.composition.store().unwrap();
    let uncertain = ItemOutcome {
        state: ItemState::Uncertain,
        stage_name: None,
        stage_length: None,
        retained_slot: None,
        retained_kind: None,
        pending: true,
        detail: None,
    };
    store.write(|w| w.record_outcome(&capture, 0, &uncertain)).unwrap();
    store.write(|w| w.advance(&capture, Phase::Executing, Phase::Attention)).unwrap();
    store.close().unwrap();
    let engine = engine_with_writer(&fx.database);

    let refused = outcome(&terminal(&engine, submit(&fx, &engine, 1, &enable(72, "wm-kept"))));
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("in_use")), "{refused}");
    let mut store = fx.composition.store().unwrap();
    crate::recovery::keep(&mut store, &capture).unwrap();
    store.close().unwrap();
    assert_eq!(fx.pending(), 0);
    assert_eq!(fx.rows(), [(72, "wm-kept".to_owned(), 0, false)], "the kept capture left its category");

    let enabled = outcome(&terminal(&engine, submit(&fx, &engine, 2, &enable(72, "wm-kept"))));
    assert_eq!(
        (enabled["outcome"].as_str(), enabled["directory"].as_str(), enabled["changed"].as_bool()),
        (Some("enabled"), Some("created"), Some(true)),
        "{enabled}"
    );
    assert!(fx.path("wm-kept").is_dir());
    quiescent(&engine);
}

/// C01, live: the read is given up with its job whatever the enablement
/// established. After a commit (above), after a refusal by the enablement's
/// transaction (the binding changed under the observation, restored
/// afterwards) and after an uncertain commit, the category's deletion claims
/// its capture at once and completes.
#[test]
fn c01_the_read_is_given_up_after_a_refusal_and_an_uncertain_commit() {
    let fx = Fixture::new();
    fx.category(73, "wm-refused", 0, false, true);
    fx.category(74, "wm-unsure", 1, false, true);
    let rebind = |database: PathBuf, token: String| {
        move || {
            connection(&database)
                .execute("UPDATE project_directory_ownership SET token = ?1 WHERE project_id = 7", [&token])
                .unwrap();
        }
    };
    once_observed("wm-refused", rebind(fx.database.clone(), "c".repeat(64)));
    let engine = engine_with_writer(&fx.database);
    let refused = outcome(&terminal(&engine, submit(&fx, &engine, 1, &enable(73, "wm-refused"))));
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("changed")), "{refused}");
    rebind(fx.database.clone(), OWNER.to_owned())();
    let deletion = crate::category::tests::submit_deletion(&fx.composition, &engine, 2, 73, "wm-refused");
    assert_eq!(crate::category::tests::deletion(&terminal(&engine, deletion))["outcome"], "deleted");
    quiescent(&engine);

    // Bind, then the enablement, whose confirmation is lost.
    let engine = gated_engine();
    let mut store = Store::open_expecting(&fx.database, GENERATION).unwrap();
    store.lose_confirmations(&[false, true]);
    engine.start_writer_with(store).unwrap();
    let unsure = outcome(&terminal(&engine, submit(&fx, &engine, 3, &enable(74, "wm-unsure"))));
    assert_eq!(unsure["outcome"], "uncertain", "{unsure}");
    let deletion = crate::category::tests::submit_deletion(&fx.composition, &engine, 4, 74, "wm-unsure");
    assert_eq!(crate::category::tests::deletion(&terminal(&engine, deletion))["outcome"], "deleted");
    assert_eq!(engine.authority_waiters(), (0, 0));
    quiescent(&engine);
}

/// Evidence of an outgoing processing writer that is not dispensable
/// refuses an Add, and an enablement whose directory is missing or exists,
/// of the directory it names or anything beneath it, in any of its paths and
/// in any case (WP3-R1-F3 (1): an original on its way into `originals`). No
/// row, record or directory is made and nothing is ever held. Dispensable
/// evidence, a name beside it and another project's refuse nothing.
#[test]
fn active_recovery_evidence_refuses_the_directory_it_names() {
    use crate::category::tests::{recovery_evidence, told};
    for (slug, exists) in [("originals", false), ("wm-existing", true)] {
        let fx = Fixture::new();
        let conn = connection(&fx.database);
        let engine = engine_with_writer(&fx.database);
        fx.category(60, slug, 0, false, exists);
        let rows = fx.rows();
        let mixed = format!("{}/A.png", slug.to_uppercase());
        // A free slug beside the category's, for the Add.
        let added = format!("{slug}-new");
        let mut submission = 0;
        let mut ask = |target: &Target| {
            submission += 1;
            outcome(&terminal(&engine, submit(&fx, &engine, submission, target)))
        };
        for (target, named) in [(enable(60, slug), mixed.as_str()), (enable(60, slug), slug), (add("New", &added), &format!("{added}/deep/a.png"))] {
            for (paths, lifecycle) in [
                ((named, Some("a.png"), Some(named)), "recovery-critical"),
                ((".private/1", Some(named), None), "intent"),
                ((".private/1", Some("a.png"), Some(named)), "intent"),
            ] {
                recovery_evidence(&fx.database, "e", 7, paths, lifecycle);
                let watch = fx.composition.store().unwrap().watch_holds(7, "projects", 4096).unwrap();
                let refused = ask(&target);
                assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("in_use")), "{paths:?}: {refused}");
                assert_eq!(told(&watch).len(), 0, "{paths:?}");
                conn.execute_batch("DELETE FROM processing_recovery_evidence; DELETE FROM processing_recovery_mutation_groups").unwrap();
            }
        }
        assert_eq!((fx.rows(), fx.pending(), fx.path(slug).exists(), fx.path(&added).exists()), (rows, 0, exists, false));
        assert!(fx.operations().is_empty(), "refused as it was bound");
        for named in [slug, &added] {
            recovery_evidence(&fx.database, named, 7, (&format!("{named}/a.png"), Some("a.png"), Some(named)), "dispensable");
        }
        recovery_evidence(&fx.database, "beside", 7, ("originals-2/a.png", Some("wip/originals/a.png"), Some("a.png")), "recovery-critical");
        recovery_evidence(&fx.database, "elsewhere", 8, (&format!("{slug}/a.png"), Some(&added), None), "recovery-critical");
        assert_eq!(ask(&enable(60, slug))["outcome"], "enabled");
        assert_eq!(ask(&add("New", &added))["outcome"], "created");
        quiescent(&engine);
    }
}

/// Evidence keeps its directory once an operation of its own took it over: an
/// enablement over an existing directory is refused while such an item is
/// pending, and not for another operation's, which takes nothing away.
#[test]
fn adopted_recovery_evidence_refuses_an_existing_directory_as_well() {
    let fx = Fixture::new();
    fx.category(60, "wm-adopted", 0, false, true);
    let id = pending_effect(&fx, 0xe1, Effect::Publish, "wm-adopted/a.png");
    let conn = connection(&fx.database);
    let engine = engine_with_writer(&fx.database);
    let origin = |origin: &str, legacy: Option<&str>| {
        conn.execute("UPDATE native_operations SET origin = ?2, legacy = ?3 WHERE operation_id = ?1", rusqlite::params![id.as_str(), origin, legacy]).unwrap();
    };
    origin("legacy", Some("{}"));
    let refused = outcome(&terminal(&engine, submit(&fx, &engine, 1, &enable(60, "wm-adopted"))));
    assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("in_use")), "{refused}");
    assert!(!fx.rows()[0].3);
    origin("native", None);
    assert_eq!(outcome(&terminal(&engine, submit(&fx, &engine, 2, &enable(60, "wm-adopted"))))["outcome"], "enabled");
    quiescent(&engine);
}

/// Evidence that appears between the binding and the decision that relies on
/// it is found by that decision itself: the admission of the directory's
/// creation, and the enablement over an existing directory.
#[test]
fn recovery_evidence_recorded_after_the_binding_refuses_as_well() {
    use crate::category::tests::recovery_evidence;
    for exists in [false, true] {
        let fx = Fixture::new();
        let slug = if exists { "wm-late-existing" } else { "wm-late-missing" };
        fx.category(60, slug, 0, false, exists);
        let engine = engine_with_writer(&fx.database);
        let database = fx.database.clone();
        once_observed(slug, move || {
            recovery_evidence(&database, "e", 7, (&format!("{slug}/a.png"), Some("a.png"), None), "intent");
        });
        let refused = outcome(&terminal(&engine, submit(&fx, &engine, 1, &enable(60, slug))));
        assert_eq!((refused["outcome"].as_str(), refused["refusal"].as_str()), (Some("refused"), Some("in_use")), "{refused}");
        assert_eq!((fx.rows()[0].3, fx.path(slug).exists(), fx.pending()), (false, exists, 0));
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        quiescent(&engine);
    }
}

/// A creation's directory is held from its admission, of which a scan under
/// way is told, until its refused registration compensated it. Nothing is
/// held afterwards, neither in the records nor for a scan that begins then.
#[test]
fn a_refused_creation_tells_a_scan_under_way_and_leaves_nothing_held() {
    use crate::category::tests::told;
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    let store = fx.composition.store().unwrap();
    let before = store.watch_holds(7, "projects", 4096).unwrap();
    refuse_after_mkdir(&fx, "wm-held", false);
    let refused = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Held", "wm-held"))));
    assert_eq!((refused["refusal"].as_str(), refused["directory"].as_str()), (Some("slug_taken"), Some("compensated")), "{refused}");
    assert!(!told(&before).is_empty() && told(&before).iter().all(|path| path == "wm-held"), "{:?}", told(&before));
    let after = store.watch_holds(7, "projects", 4096).unwrap();
    assert_eq!((fx.pending(), fx.path("wm-held").exists()), (0, false));
    quiescent(&engine);
    assert!(told(&after).is_empty());
    store.close().unwrap();
}

/// C02 (WP2-R1-F02), live and prepared, in both admission orders: an
/// Add's admitted directory creation, held before its `mkdir`, makes the
/// shared admission comparison refuse a creation beneath it (as a
/// publication into it), never one beside it; and an Add of a directory
/// beneath which another operation's publication is pending is refused at
/// its admission, creating nothing, while an independent sibling Add runs.
#[test]
fn c02_a_pending_directory_creation_and_effects_beneath_it_exclude_each_other() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    let (held, release) = hold("wm-first");
    let first = submit(&fx, &engine, 1, &add("First", "wm-first"));
    held.recv_timeout(WAIT).unwrap();
    let scope = fx.scope();
    let other = OperationId::parse(&"e".repeat(32)).unwrap();
    let mut store = fx.composition.store().unwrap();
    let beneath = store.write(|w| durable::restoration_conflict(w, &scope, &other, "wm-first/out.png")).unwrap();
    let beside = store.write(|w| durable::restoration_conflict(w, &scope, &other, "wm-first-x/out.png")).unwrap();
    store.close().unwrap();
    assert!(beneath.is_some_and(|conflict| conflict.held == "wm-first"), "a creation beneath it is refused");
    assert!(beside.is_none(), "a sibling is independent");
    release.send(()).unwrap();
    assert_eq!(outcome(&terminal(&engine, first))["outcome"], "created");

    pending_effect(&fx, 0xd1, Effect::Publish, "wm-second/out.png");
    let second = outcome(&terminal(&engine, submit(&fx, &engine, 2, &add("Second", "wm-second"))));
    assert_eq!((second["outcome"].as_str(), second["refusal"].as_str()), (Some("refused"), Some("in_use")), "{second}");
    assert!(!fx.path("wm-second").exists());
    let sibling = outcome(&terminal(&engine, submit(&fx, &engine, 3, &add("Sibling", "wm-second-x"))));
    assert_eq!(sibling["outcome"], "created", "{sibling}");
    assert_eq!(fx.pending(), 1, "only the other operation's publication stays pending");
    quiescent(&engine);
}

/// C03 (WP2-R1-F03 A), component, measured by the test executable's
/// counting allocator (Rust allocations only; SQLite's own are not
/// counted): the eligibility and binding checks compare an existing
/// category's slug and the project's directory, each a stored text far
/// longer than any path, in their statements, never copying it out, so a
/// small request allocates a small, size-independent amount; the exact
/// comparisons and their refusals are kept. The catalogue reader they no
/// longer use would copy the whole text out.
#[test]
fn c03_existing_catalogue_texts_are_compared_without_being_copied() {
    use crate::allocations::measure;
    let fx = Fixture::new();
    let long = "x".repeat(1 << 20);
    connection(&fx.database)
        .execute(
            "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
             VALUES (80, 7, 'Long', ?1, 0, 0), (81, 7, 'Short', 'wm-short', 1, 0)",
            [&long],
        )
        .unwrap();
    let creation = |category_id, slug: &str| Creation {
        project_id: 7,
        slug: slug.to_owned(),
        mode: Mode::Enable { category_id },
        original: Original {
            directory: "7-p".to_owned(),
            owner: OWNER.to_owned(),
        },
    };
    let mut store = fx.composition.store().unwrap();
    for (category, slug, expected) in [
        (80, "wm-short", Some("changed")),
        (81, "wm-short", None),
        (81, "WM-short", Some("changed")),
        (82, "wm-short", Some("category_missing")),
    ] {
        let creation = creation(category, slug);
        let (decided, peak, _) = measure(|| store.write(|w| w.creation_eligible(&creation)).unwrap());
        let refusal = decided.err().map(|why| business_refusal(&why));
        assert_eq!(refusal, expected, "{category} {slug}");
        assert!(peak < 64 << 10, "{category} {slug}: {peak} bytes for a stored slug of {} bytes", long.len());
    }
    let (row, peak, _) = measure(|| store.write(|w| w.catalogue_category(7, 80)).unwrap());
    assert!(row.is_some() && peak >= 1 << 20, "the whole-row reader copies the text: {peak}");

    connection(&fx.database)
        .execute("UPDATE projects SET project_dir = ?1 WHERE id = 7", [&long])
        .unwrap();
    let (decided, peak, _) = measure(|| store.write(|w| w.creation_bound(&creation(81, "wm-short"))).unwrap());
    assert_eq!(decided.err().map(|why| business_refusal(&why)), Some("changed"));
    assert!(peak < 64 << 10, "{peak} bytes for a stored project directory of {} bytes", long.len());
    let (owner, peak, _) = measure(|| store.write(|w| w.creation_owner(7)).unwrap());
    assert_eq!(owner, Ok(OWNER.to_owned()));
    assert!(peak < 64 << 10, "{peak}");
    store.close().unwrap();
}

/// C03 (WP2-R1-F03 B), component, measured: a validated request is moved
/// into its creation, copying no text (its slug, display name and project
/// directory are the request's own allocations), and the versioned context
/// made from a creation whose texts are all at their supported limits, with
/// every byte needing JSON's longest escape, stays within what the
/// structure reserves for it and its tree while it is made.
#[test]
fn c03_the_request_moves_into_its_creation_and_its_context_is_within_its_share() {
    use crate::allocations::{measure, measure_charged};
    use crate::persistence::category::management::DISPLAY_NAME_MAX_BYTES;
    let request = Request {
        project: project(),
        target: add("Art", "wm"),
    };
    let (creation, peak, _) = measure(|| request.into_creation());
    assert_eq!(peak, 0, "moved, not copied");
    assert_eq!((creation.slug.as_str(), creation.original.directory.as_str()), ("wm", "7-p"));

    let control = "\u{1}";
    let maximal = Creation {
        project_id: MAX_SAFE_INTEGER,
        slug: control.repeat(MAX_PATH_BYTES),
        mode: Mode::Add {
            display_name: control.repeat(DISPLAY_NAME_MAX_BYTES),
        },
        original: Original {
            directory: control.repeat(MAX_PATH_BYTES),
            owner: OWNER.to_owned(),
        },
    };
    let (context, charged) = measure_charged(|| maximal.context());
    assert!(context.len() <= CONTEXT_BYTES, "{} > {CONTEXT_BYTES}", context.len());
    // The text itself, and the tree's copies of the two directories, the
    // display name and the owner, its keys and nodes.
    let share = allocated(CONTEXT_BYTES)
        + 2 * allocated(MAX_PATH_BYTES)
        + allocated(DISPLAY_NAME_MAX_BYTES)
        + allocated(TOKEN_BYTES)
        + CONTEXT_TREE_BYTES;
    assert!(charged <= share, "{charged} > {share}");
}

/// C04 (WP2-R1-F05), live with a real persistent recording failure (a
/// trigger refusing the item's not-applied record, as SET-01's tests raise
/// one): an Add's `mkdir` meets an existing entry (a definite, non-creating
/// `Occupied`), and its recording is handed back unrecorded. The job is
/// delivered `unrecorded`, not refused and not succeeded, keeping the known
/// physical result (the collision, `exists`) and the typed unresolved
/// settlement; the admitted member stays `planned` and protected, and the
/// existing entry is untouched.
#[test]
fn c04_an_unrecorded_collision_is_delivered_unrecorded_and_stays_protected() {
    let fx = Fixture::new();
    std::fs::create_dir(fx.path("wm-taken")).unwrap();
    std::fs::write(fx.path("wm-taken/kept.png"), b"kept").unwrap();
    let engine = engine_with_writer(&fx.database);
    connection(&fx.database)
        .execute_batch(
            "CREATE TRIGGER refuse_record BEFORE UPDATE ON native_operation_items
             WHEN NEW.state = 'not_applied'
             BEGIN SELECT RAISE(ABORT, 'the record is refused'); END;",
        )
        .unwrap();
    let done = terminal(&engine, submit(&fx, &engine, 1, &add("Taken", "wm-taken")));
    let outcome = outcome(&done);
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["refusal"].as_str(), outcome["reason"].as_str()),
        (Some("unrecorded"), Some("exists"), Some("occupied")),
        "{outcome}"
    );
    assert!(outcome["directory"].is_null(), "nothing was created: {outcome}");
    let unrecorded = &outcome["unrecorded"];
    assert_eq!(unrecorded["items"][0]["state"], "not_applied", "{outcome}");
    assert_eq!(unrecorded["recording"]["failure"], "persistent", "{outcome}");
    assert!(!matches!(done.state, JobState::Succeeded), "{done:?}");
    let item: (String, bool) = connection(&fx.database)
        .query_row(
            "SELECT state, pending FROM native_operation_items WHERE operation_id = ?1",
            [outcome["operation_id"].as_str().unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(item, ("planned".to_owned(), true), "admitted, unrecorded, protected");
    assert_eq!(std::fs::read(fx.path("wm-taken/kept.png")).unwrap(), b"kept");
    quiescent(&engine);
}

/// C05 (WP2-R1-F07), live, two refused registrations, each closed in its
/// refusing transaction:
///
/// - the first's private directory cannot be opened (every permission on it
///   taken away when its `mkdir` returned, a real storage refusal), so the
///   cleanup ends before its compensation is issued: the directory is
///   reported `kept`, still there and protected, no compensation issued,
///   and the phase the `attention` its planning then committed;
/// - the second's empty-only compensation removes the directory it created
///   and its private directory is removed, but the cleanup's settlement
///   then fails persistently (a trigger refusing the operation's `settled`
///   phase, as SET-01's tests raise one): the directory is reported
///   `compensated` and `recorded`, its protection released, while the
///   phase stays `cleanup` with the settlement's transition `unrecorded`.
///   (A removal of the private
///   directory refused once it is open settles with residue instead.)
#[test]
fn c05_the_directory_disposition_is_reported_apart_from_an_unresolved_settlement() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    let slug_taken = |database: PathBuf, slug: &'static str| {
        move || {
            connection(&database)
                .execute(
                    "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
                     VALUES (7, ?1, ?1, 0, 0)",
                    [slug],
                )
                .unwrap();
        }
    };
    let locked = Arc::new(Mutex::new(None::<PathBuf>));
    once_made("wm-unopened", {
        let (taken, native, locked) = (slug_taken(fx.database.clone(), "wm-unopened"), fx.scratch.path.join("native"), Arc::clone(&locked));
        move || {
            let private: Vec<PathBuf> = std::fs::read_dir(&native).unwrap().map(|entry| entry.unwrap().path()).collect();
            assert_eq!(private.len(), 1, "{private:?}");
            std::fs::set_permissions(&private[0], std::fs::Permissions::from_mode(0o000)).unwrap();
            *locked.lock().unwrap() = Some(private[0].clone());
            taken();
        }
    });
    let kept = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Unopened", "wm-unopened"))));
    assert_eq!(
        (kept["outcome"].as_str(), kept["refusal"].as_str(), kept["directory"].as_str()),
        (Some("refused"), Some("slug_taken"), Some("kept")),
        "{kept}"
    );
    // Nothing was issued; the planning after the withheld action moved the
    // operation to `attention`, which its records hold.
    assert!(kept["compensation"].is_null(), "{kept}");
    assert_eq!((kept["phase"].as_str(), kept["transition"].as_str()), (Some("attention"), None), "{kept}");
    assert_eq!(phase_of(&fx, kept["operation_id"].as_str().unwrap()), "attention");
    assert!(fx.path("wm-unopened").is_dir(), "never compensated");
    assert_eq!(fx.pending(), 1, "the kept directory stays protected");
    let private = locked.lock().unwrap().take().expect("the private directory was locked");
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();

    connection(&fx.database)
        .execute_batch(
            "CREATE TRIGGER refuse_settlement BEFORE UPDATE ON native_operations
             WHEN NEW.phase = 'settled'
             BEGIN SELECT RAISE(ABORT, 'the settlement is refused'); END;",
        )
        .unwrap();
    once_made("wm-compensated", slug_taken(fx.database.clone(), "wm-compensated"));
    let compensated = outcome(&terminal(&engine, submit(&fx, &engine, 2, &add("Compensated", "wm-compensated"))));
    assert_eq!(
        (compensated["outcome"].as_str(), compensated["refusal"].as_str(), compensated["directory"].as_str()),
        (Some("refused"), Some("slug_taken"), Some("compensated")),
        "{compensated}"
    );
    // Recorded, then the settlement did not commit: the phase stays the
    // `cleanup` the last committed planning left.
    assert_eq!(compensated["compensation"], "recorded", "{compensated}");
    assert_eq!(
        (compensated["phase"].as_str(), compensated["transition"].as_str()),
        (Some("cleanup"), Some("unrecorded")),
        "{compensated}"
    );
    assert!(compensated["detail"].as_str().unwrap().contains("left to recovery"), "{compensated}");
    assert!(!fx.path("wm-compensated").exists());
    // A store refuses to open over a schema with the test's trigger.
    connection(&fx.database).execute_batch("DROP TRIGGER refuse_settlement;").unwrap();
    assert_eq!(phase_of(&fx, compensated["operation_id"].as_str().unwrap()), "cleanup");
    assert_eq!(fx.pending(), 1, "only the kept directory stays protected");
    assert!(fx.operations().iter().all(|(phase, _)| phase != "settled"), "{:?}", fx.operations());
    quiescent(&engine);
}

/// The phase operation `id`'s record holds.
fn phase_of(fx: &Fixture, id: &str) -> String {
    connection(&fx.database)
        .query_row("SELECT phase FROM native_operations WHERE operation_id = ?1", [id], |row| row.get(0))
        .unwrap()
}

/// `(state, pending)` of operation `id`'s one item, as its records hold it.
fn item_of(fx: &Fixture, id: &str) -> (String, bool) {
    connection(&fx.database)
        .query_row(
            "SELECT state, pending FROM native_operation_items WHERE operation_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// A trigger refusing, persistently, the planning write that would move a
/// cleanup from `cleanup` to `attention` (as SET-01's tests raise one).
const REFUSE_ATTENTION: &str = "CREATE TRIGGER refuse_attention BEFORE UPDATE ON native_operations
     WHEN NEW.phase = 'attention' BEGIN SELECT RAISE(ABORT, 'the planning is refused'); END;";

/// Makes the registration of `slug`'s Add refused (the slug taken by a
/// category committed meanwhile) once its `mkdir` returned, first writing a
/// file into the created directory where `fill`.
fn refuse_after_mkdir(fx: &Fixture, slug: &'static str, fill: bool) {
    let (database, inside) = (fx.database.clone(), fx.path(slug).join("late.png"));
    once_made(slug, move || {
        if fill {
            std::fs::write(inside, b"late").unwrap();
        }
        connection(&database)
            .execute(
                "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (7, ?1, ?1, 0, 0)",
                [slug],
            )
            .unwrap();
    });
}

/// C02 A, D (C1-R1-F2) and C03, live: a refused registration's compensation
/// is issued under its permit and definitively not applied (the created
/// directory holds a file), and the planning after it, which would move the
/// operation to `attention`, fails persistently. The directory is reported
/// `kept` (`not_applied`), never `compensated`, with its file and its
/// protection; the phase is the `cleanup` its last committed planning read,
/// which the records still hold, with the failed transition `unrecorded`.
#[test]
fn c02_a_compensation_not_applied_is_kept_when_the_planning_after_it_fails() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    connection(&fx.database).execute_batch(REFUSE_ATTENTION).unwrap();
    refuse_after_mkdir(&fx, "wm-filled-unplanned", true);
    let kept = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Filled", "wm-filled-unplanned"))));
    connection(&fx.database).execute_batch("DROP TRIGGER refuse_attention;").unwrap();
    assert_eq!(
        (kept["outcome"].as_str(), kept["refusal"].as_str(), kept["directory"].as_str(), kept["compensation"].as_str()),
        (Some("refused"), Some("slug_taken"), Some("kept"), Some("not_applied")),
        "{kept}"
    );
    assert_eq!((kept["phase"].as_str(), kept["transition"].as_str()), (Some("cleanup"), Some("unrecorded")), "{kept}");
    let id = kept["operation_id"].as_str().unwrap();
    assert_eq!(phase_of(&fx, id), "cleanup");
    assert_eq!(item_of(&fx, id), ("applied".to_owned(), true), "unchanged and protected");
    assert_eq!(std::fs::read(fx.path("wm-filled-unplanned/late.png")).unwrap(), b"late");
    assert_eq!(fx.pending(), 1);
    quiescent(&engine);
}

/// C02 B and C03, live, with a narrow fault injection (the storage cannot be
/// made to answer an `rmdir` uncertainly): the compensation's outcome is
/// unknown, its uncertain, protected transition is recorded, and the
/// planning after it fails persistently. The directory is reported
/// `uncertain` with that recording `recorded`, never `compensated`; the
/// phase stays `cleanup` with the failed transition `unrecorded`.
#[test]
fn c02_an_uncertain_compensation_stays_uncertain_when_the_planning_after_it_fails() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    connection(&fx.database).execute_batch(REFUSE_ATTENTION).unwrap();
    refuse_after_mkdir(&fx, "wm-unknown-unplanned", false);
    crate::generated::cleanup::inject::compensation_fails("wm-unknown-unplanned", FsErrorKind::Uncertain);
    let unknown = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Unknown", "wm-unknown-unplanned"))));
    connection(&fx.database).execute_batch("DROP TRIGGER refuse_attention;").unwrap();
    assert_eq!(
        (unknown["refusal"].as_str(), unknown["directory"].as_str(), unknown["compensation"].as_str()),
        (Some("slug_taken"), Some("uncertain"), Some("recorded")),
        "{unknown}"
    );
    assert_eq!((unknown["phase"].as_str(), unknown["transition"].as_str()), (Some("cleanup"), Some("unrecorded")), "{unknown}");
    let id = unknown["operation_id"].as_str().unwrap();
    assert_eq!(phase_of(&fx, id), "cleanup");
    assert_eq!(item_of(&fx, id), ("uncertain".to_owned(), true));
    assert!(fx.path("wm-unknown-unplanned").is_dir(), "the removal was never called");
    assert_eq!(fx.pending(), 1);
    quiescent(&engine);
}

/// C02 and C03, live: the compensation removes the created directory, and
/// recording that (the compensated, released transition) fails
/// persistently. The physical result is kept (`compensated`, the path
/// absent) beside its recording's standing (`unrecorded`): the records keep
/// the item protected and the phase `cleanup`.
#[test]
fn c02_a_removal_whose_recording_fails_is_reported_removed_and_unrecorded() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    connection(&fx.database)
        .execute_batch(
            "CREATE TRIGGER refuse_release BEFORE UPDATE ON native_operation_items
             WHEN NEW.pending = 0 BEGIN SELECT RAISE(ABORT, 'the release is refused'); END;",
        )
        .unwrap();
    refuse_after_mkdir(&fx, "wm-removed-unrecorded", false);
    let removed = outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Removed", "wm-removed-unrecorded"))));
    connection(&fx.database).execute_batch("DROP TRIGGER refuse_release;").unwrap();
    assert_eq!(
        (removed["refusal"].as_str(), removed["directory"].as_str(), removed["compensation"].as_str()),
        (Some("slug_taken"), Some("compensated"), Some("unrecorded")),
        "{removed}"
    );
    assert_eq!((removed["phase"].as_str(), removed["transition"].as_str()), (Some("cleanup"), Some("unrecorded")), "{removed}");
    let id = removed["operation_id"].as_str().unwrap();
    assert_eq!(item_of(&fx, id), ("applied".to_owned(), true), "the records keep it protected");
    assert!(!fx.path("wm-removed-unrecorded").exists());
    quiescent(&engine);
}

/// C02 F, recovered on a prepared durable state, and component: a creation
/// already settled `kept` by recovery is read settled by the shared cleanup,
/// which issues no compensation and reports the phase it read; a refused
/// round delivered with such a result is never reported `compensated`
/// (nothing of this job establishes what became of the directory), and each
/// compensation result maps to its own disposition and recording.
#[test]
fn c02_an_already_settled_operation_establishes_no_compensation() {
    let fx = Fixture::new();
    let id = prepared(&fx, 0xf1, "wm-settled", true, true, Some(ItemState::Uncertain));
    let mut store = fx.composition.store().unwrap();
    store.write(|w| w.advance(&id, Phase::Executing, Phase::Attention)).unwrap();
    crate::recovery::keep(&mut store, &id).unwrap();
    store.close().unwrap();
    let engine = engine_with_writer(&fx.database);
    let delivered = settle_recovered(&engine, fx.scope(), &id, None);
    assert!(delivered.end.starts_with("AlreadySettled"), "{delivered:?}");
    assert_eq!((delivered.compensation, delivered.phase), (Compensation::NotIssued, Some(Phase::Settled)));
    assert!(fx.path("wm-settled").is_dir(), "kept as it was");
    quiescent(&engine);

    let settled = End::AlreadySettled(Some("kept".to_owned()));
    assert_eq!(disposition(Compensation::NotIssued, &settled), ("uncertain", None));
    assert_eq!(disposition(Compensation::NotIssued, &End::Settled { outcome: "resolved", replayed: false }), ("uncertain", None));
    assert_eq!(disposition(Compensation::NotIssued, &End::Unresolved), ("kept", None));
    assert_eq!(disposition(Compensation::NotApplied, &End::Unresolved), ("kept", Some("not_applied")));
    assert_eq!(disposition(Compensation::Unanswered, &End::Unresolved), ("uncertain", Some("unanswered")));
    assert_eq!(disposition(Compensation::Removed { recorded: true }, &settled), ("compensated", Some("recorded")));
    assert_eq!(disposition(Compensation::Removed { recorded: false }, &End::Unresolved), ("compensated", Some("unrecorded")));
    assert_eq!(disposition(Compensation::Uncertain { recorded: true }, &End::Unresolved), ("uncertain", Some("recorded")));
}

/// C03 (component): the phase reported is the last one a committed write
/// established, never inferred from the directory, and a later write handed
/// back unrecorded is reported as an `uncertain` or `unrecorded`
/// transition rather than as a phase it may or may not have reached.
#[test]
fn c03_the_phase_is_the_last_committed_one_and_an_unrecorded_transition_is_apart() {
    use crate::jobs::writer::Unresolved;
    let refused = Settlement::Refused { reason: "slug_taken: x".to_owned(), replayed: false };
    let undecided = Settlement::Unresolved { failure: None, detail: String::new() };
    assert_eq!(established(Some(Phase::Attention), &refused, Some(Phase::Registering)), Some(Phase::Attention));
    assert_eq!(established(None, &refused, Some(Phase::Registering)), Some(Phase::Cleanup), "the closure's own phase");
    assert_eq!(established(None, &undecided, Some(Phase::Registering)), Some(Phase::Registering));
    let unrecorded = |disposition| Unrecorded {
        disposition,
        unresolved: Unresolved::Request,
        failure: None,
        earlier: None,
        uncertain: false,
        detail: String::new(),
    };
    let uncertain = End::PlanUnrecorded(unrecorded(Disposition::Uncertain));
    let failed = End::PlanUnrecorded(unrecorded(Disposition::NotApplied(None)));
    assert_eq!(transition(&uncertain, &refused), Some("uncertain"));
    assert_eq!(transition(&failed, &refused), Some("unrecorded"));
    assert_eq!(transition(&End::Unresolved, &refused), None);
    let unsure = Settlement::Uncertain { failure: None, shared: false, detail: String::new() };
    assert_eq!(transition(&End::Unresolved, &unsure), Some("uncertain"));
}

/// C06 (WP2-R1-F08), live: an enablement reports whether its own committed
/// transaction changed the category from disabled to enabled. An existing
/// directory of an already enabled category, and a missing one, are
/// `enabled` with `changed` false; a missing directory's enablement whose
/// registration commit is recognized from its receipt after a lost
/// confirmation reports no change it cannot establish (`null`), as does an
/// uncertain commit (`an_uncertain_existing_enablement_is_...`).
#[test]
fn c06_an_enablement_reports_its_own_change_of_enabled_state() {
    let fx = Fixture::new();
    fx.category(42, "wm-on", 0, true, true);
    fx.category(43, "wm-on-missing", 1, true, false);
    fx.category(44, "wm-replayed", 2, false, false);
    let engine = engine_with_writer(&fx.database);
    for (submission, category, slug, directory) in [(1, 42, "wm-on", "existing"), (2, 43, "wm-on-missing", "created")] {
        let outcome = outcome(&terminal(&engine, submit(&fx, &engine, submission, &enable(category, slug))));
        assert_eq!(
            (outcome["outcome"].as_str(), outcome["directory"].as_str(), outcome["changed"].as_bool()),
            (Some("enabled"), Some(directory), Some(false)),
            "{outcome}"
        );
    }
    quiescent(&engine);

    // Bind, identify, prepare, begin, admit, record and complete precede
    // the registration (8th), whose confirmation is lost.
    let engine = gated_engine();
    let mut store = Store::open_expecting(&fx.database, GENERATION).unwrap();
    let mut pattern = vec![false; 7];
    pattern.push(true);
    store.lose_confirmations(&pattern);
    engine.start_writer_with(store).unwrap();
    let outcome = outcome(&terminal(&engine, submit(&fx, &engine, 3, &enable(44, "wm-replayed"))));
    assert_eq!(
        (outcome["outcome"].as_str(), outcome["directory"].as_str()),
        (Some("enabled"), Some("created")),
        "{outcome}"
    );
    assert!(outcome["changed"].is_null(), "a recognized receipt keeps no such fact: {outcome}");
    assert!(fx.rows().iter().all(|row| row.3));
    quiescent(&engine);
}

/// Submits a creation of project 7 under `grant` with `creation` as its
/// specification's `creation` member, whatever target the grant names.
fn submit_raw(fx: &Fixture, engine: &Engine, submission: u64, grant: &str, creation: Value) -> u64 {
    let work = Work::Continuation(Box::new(Creating::new(Arc::clone(&fx.composition), grant.to_owned())));
    let id = engine.submit_gated(submission, grant, work).unwrap().id;
    let token = waiting_token(engine, id);
    let spec = json!({ "scope": { "project_id": 7, "directory": "7-p", "archived": false }, "creation": creation });
    let bytes = spec.to_string().into_bytes();
    engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths: 1 }), 0, &bytes, true).unwrap();
    id
}

/// A disabled category of project 7 with this slug and no directory.
fn disabled(fx: &Fixture, id: i64, slug: &str, order: i64) {
    connection(&fx.database)
        .execute(
            "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
             VALUES (?1, 7, 'Long', ?2, ?3, 0)",
            rusqlite::params![id, slug, order],
        )
        .unwrap();
}

/// WP3-C1 F1 (component): an Add's grant names the SHA-256 of its exact
/// slug, so it is bounded for any slug and any project, equal for equal
/// slugs and distinct across slugs and projects; the fixed vector is the one
/// the application's test checks (`tests/native-category-management.test.js`).
/// A request is refused where its slug is not the one its grant names.
#[test]
fn wp3c1_the_add_grant_is_bounded_and_names_the_exact_slug() {
    assert_eq!(
        grant(7, &add("Ignored", "wm")),
        "category-create:7:1a6c21b2d495962c3f8cc9aae253669c33f781ca27a3d5474eeca4006e8abd98"
    );
    assert_eq!(grant(7, &add("A", "wm")), grant(7, &add("B", "wm")), "the display name is not the target");
    assert_ne!(grant(7, &add("A", "wm")), grant(7, &add("A", "wm2")));
    assert_ne!(grant(7, &add("A", "wm")), grant(8, &add("A", "wm")));
    assert_eq!(grant(7, &enable(40, "wm")), "category-enable:7:40");
    for slug in ["a".repeat(255), "b".repeat(1024), "c".repeat(100_000)] {
        let longest = grant(MAX_SAFE_INTEGER, &add("x", &slug));
        assert_eq!(longest.len(), 97, "{longest}");
        assert!(longest.len() <= crate::jobs::MAX_PROJECT_BYTES);
    }
    let spec = |creation: Value| {
        json!({ "scope": { "project_id": 7, "directory": "7-p", "archived": false }, "creation": creation }).to_string()
    };
    let add_spec = spec(json!({ "mode": "add", "display_name": "Art", "slug": "wm" }));
    assert!(Request::parse(add_spec.as_bytes(), &grant(7, &add("x", "wm"))).unwrap().is_ok());
    for other in [grant(7, &add("x", "wm2")), grant(8, &add("x", "wm")), "category-create:7:wm".to_owned(), grant(7, &enable(40, "wm"))] {
        assert!(Request::parse(add_spec.as_bytes(), &other).is_err(), "{other}");
    }
}

/// WP3-C1 F1 (component): an Add's display name is trimmed before it is
/// measured, whatever its untrimmed length; one too long once trimmed and a
/// slug of any length are refused with the application's field messages; a
/// valid slug longer than any supported path is refused unsupported, as is
/// the enablement of a disabled category with such a slug. The messages for
/// a slug too long to be copied are exactly the naming contract's.
#[test]
fn wp3c1_add_fields_are_validated_whatever_their_length() {
    let parse = |display_name: &str, slug: &str| {
        let text = json!({
            "scope": { "project_id": 7, "directory": "7-p", "archived": false },
            "creation": { "mode": "add", "display_name": display_name, "slug": slug }
        })
        .to_string();
        Request::parse(text.as_bytes(), &grant(7, &add("x", slug))).unwrap()
    };
    let padding = " \t\n\u{3000}".repeat(2000);
    let padded = parse(&format!("{padding}Art{padding}"), "wm").unwrap();
    assert!(padding.len() > 4 * MAX_PATH_BYTES);
    assert_eq!(padded.target, add("Art", "wm"));
    let too_long = parse(&"n".repeat(5000), "wm");
    assert_eq!(
        too_long.err(),
        Some(Refused::Invalid(vec![FieldError { field: "displayName", message: crate::persistence::category::management::DISPLAY_NAME_TOO_LONG }]))
    );
    let valid_long = "a-".repeat(127) + "z";
    assert_eq!(parse("Long", &valid_long).unwrap().target, add("Long", &valid_long));
    assert_eq!(parse("Over", &"d".repeat(MAX_PATH_BYTES + 1)).err(), Some(Refused::Unsupported));
    for (name, slug) in [("Long", "D".repeat(MAX_PATH_BYTES + 1)), ("", "d".repeat(MAX_PATH_BYTES + 1)), ("  ", "-".repeat(2000))] {
        let Err(Refused::Invalid(errors)) = parse(name, &slug) else { panic!("{name:?}") };
        assert_eq!(errors, field_errors(name, &slug));
        assert_eq!(Err(errors), ValidCategory::new(name, &slug).map(|_| ()));
    }
    let enabling = json!({
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
        "creation": { "mode": "enable", "category_id": 40, "slug": "e".repeat(MAX_PATH_BYTES + 1) }
    })
    .to_string();
    assert_eq!(Request::parse(enabling.as_bytes(), &grant(7, &enable(40, "x"))).unwrap().err(), Some(Refused::Unsupported));
    assert!(Request::parse(enabling.as_bytes(), &grant(7, &enable(41, "x"))).is_err());
}

/// WP3-C1 F1/F2, live: Adds whose slugs cross the earlier grant bound (200
/// bytes) and reach the 255-byte component limit of the scratch storage are
/// created and registered under their exact slugs; a 256-byte component is
/// refused by the storage's own `mkdir`; a padded display name is saved
/// trimmed. Every request refused before anything is issued (an unsupported
/// slug, an overlong display name, an enablement of a disabled category with
/// an overlong slug, a request naming another target than its grant) is
/// retained as a definite refusal with no operation, row or directory.
#[test]
fn wp3c1_long_slugs_are_created_and_unissued_refusals_are_retained() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    let crossing = "a".repeat(200);
    let component = "b".repeat(255);
    for (submission, slug) in [(1, &crossing), (2, &component)] {
        let done = terminal(&engine, submit(&fx, &engine, submission, &add("Long", slug)));
        let outcome = outcome(&done);
        assert_eq!((done.state, outcome["outcome"].as_str()), (JobState::Succeeded, Some("created")), "{outcome}");
        assert!(fx.path(slug).is_dir());
        let stored: String = connection(&fx.database)
            .query_row("SELECT directory_slug FROM project_asset_categories WHERE id = ?1", [outcome["category_id"].as_i64().unwrap()], |row| row.get(0))
            .unwrap();
        assert_eq!(&stored, slug);
    }
    let padded = outcome(&terminal(&engine, submit(&fx, &engine, 3, &add(&format!("{}Padded{}", " ".repeat(5000), " ".repeat(5000)), "padded"))));
    assert_eq!(padded["outcome"], "created", "{padded}");
    assert!(fx.rows().iter().any(|row| row.1 == "Padded"));
    let operations = fx.operations().len();

    let over = outcome(&terminal(&engine, submit(&fx, &engine, 4, &add("Over", &"c".repeat(256)))));
    assert_eq!(over["outcome"], "refused", "{over}");
    assert!(over["directory"].is_null(), "{over}");
    assert!(!fx.path(&"c".repeat(256)).exists());
    assert_eq!(fx.operations().len(), operations + 1, "the storage's own mkdir refused it");
    let operations = operations + 1;

    let huge = outcome(&terminal(&engine, submit(&fx, &engine, 5, &add("Huge", &"d".repeat(MAX_PATH_BYTES + 1)))));
    assert_eq!(
        (huge["outcome"].as_str(), huge["refusal"].as_str(), huge["reason"].as_str()),
        (Some("refused"), Some("unsupported"), Some("invalid_path")),
        "{huge}"
    );
    let named = outcome(&terminal(&engine, submit(&fx, &engine, 6, &add(&"n".repeat(5000), "named"))));
    assert_eq!((named["outcome"].as_str(), named["refusal"].as_str()), (Some("refused"), Some("invalid")), "{named}");
    assert_eq!(named["fields"][0]["field"], "displayName");
    let long_disabled = "e".repeat(MAX_PATH_BYTES + 1);
    disabled(&fx, 60, &long_disabled, 10);
    let enabling = outcome(&terminal(&engine, submit(&fx, &engine, 7, &enable(60, &long_disabled))));
    assert_eq!(
        (enabling["mode"].as_str(), enabling["outcome"].as_str(), enabling["refusal"].as_str()),
        (Some("enable"), Some("refused"), Some("unsupported")),
        "{enabling}"
    );
    let mismatched = submit_raw(&fx, &engine, 8, &grant(7, &add("x", "granted")), json!({ "mode": "add", "display_name": "Other", "slug": "other" }));
    let mismatched = outcome(&terminal(&engine, mismatched));
    assert_eq!((mismatched["outcome"].as_str(), mismatched["refusal"].as_str()), (Some("refused"), Some("malformed")), "{mismatched}");
    for unissued in [&huge, &named, &enabling, &mismatched] {
        assert!(unissued["operation_id"].is_null(), "{unissued}");
    }
    assert_eq!(fx.operations().len(), operations, "nothing was identified for an unissued refusal");
    assert!(!fx.path("other").exists() && !fx.path("granted").exists() && !fx.path("named").exists());
    let rows = fx.rows();
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows.iter().any(|row| row.0 == 60 && !row.3), "the long disabled category stays disabled");
    assert_eq!(fx.pending(), 0);
    quiescent(&engine);
}

/// WP3-C1 F2, live: when the project directory cannot be opened, or its
/// ownership marker cannot be read, before anything is identified, an Add
/// and an enablement end `failed` with that reason retained, no operation
/// identity, and nothing recorded or created; a job never ends without its
/// outcome.
#[test]
fn wp3c1_unreachable_project_storage_is_a_definite_failure_before_anything() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    disabled(&fx, 61, "wm-off", 0);
    let engine = engine_with_writer(&fx.database);
    let marker = fx.path(".creatorcrate-owner");
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::read(&marker).is_err(), "the test runs unprivileged, so the marker is unreadable");
    let mut outcomes = vec![
        (Some("denied"), outcome(&terminal(&engine, submit(&fx, &engine, 1, &add("Art", "wm-art"))))),
        (Some("denied"), outcome(&terminal(&engine, submit(&fx, &engine, 2, &enable(61, "wm-off"))))),
    ];
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o644)).unwrap();
    let projects = fx.scratch.path.join("projects");
    std::fs::rename(projects.join("7-p"), projects.join("7-p-away")).unwrap();
    outcomes.push((None, outcome(&terminal(&engine, submit(&fx, &engine, 3, &add("Art", "wm-art"))))));
    outcomes.push((None, outcome(&terminal(&engine, submit(&fx, &engine, 4, &enable(61, "wm-off"))))));
    std::fs::rename(projects.join("7-p-away"), projects.join("7-p")).unwrap();
    for (reason, outcome) in &outcomes {
        assert_eq!(outcome["outcome"], "failed", "{outcome}");
        assert_eq!(outcome["reason"].as_str(), *reason, "{outcome}");
        assert!(outcome["operation_id"].is_null() && outcome["directory"].is_null() && outcome["refusal"].is_null(), "{outcome}");
        assert!(outcome["failure"].as_str().unwrap().contains("nothing was changed"), "{outcome}");
    }
    assert!(fx.operations().is_empty());
    assert_eq!(fx.rows(), [(61, "Long".to_owned(), 0, false)]);
    assert!(!fx.path("wm-art").exists() && !fx.path("wm-off").exists());
    assert_eq!(fx.pending(), 0);
    quiescent(&engine);
}

/// Unused helpers of the fixture stay compiled for the reader.
#[allow(dead_code)]
fn database(fx: &Fixture) -> &Path {
    &fx.database
}
