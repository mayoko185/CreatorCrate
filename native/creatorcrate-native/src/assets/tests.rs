//! Changes end to end: real files, the application's own schema, a real engine
//! and its write owner.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use super::*;
use crate::archive::tests::waiting_token;
use crate::category::tests::terminal;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Limits, Work};
use crate::persistence::creation::tests::Db;
use crate::persistence::records::{Effect, NewItem, NewOperation, Phase};
use crate::persistence::tests::GENERATION;
use crate::projects::storage::fault;

pub(crate) const PROJECT: i64 = 20;
const LABEL: &str = "projects";
/// The categories every project of a [`Fixture`] has, the last one disabled.
const ART: i64 = 3;
const OFF: i64 = 4;

pub(crate) struct Fixture {
    pub(crate) db: Db,
    pub(crate) roots: Scratch,
    pub(crate) composition: Arc<Composition>,
    pub(crate) engine: Arc<Engine>,
    submissions: Cell<u64>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fault::clear(&self.root());
    }
}

impl Fixture {
    pub(crate) fn new() -> Fixture {
        Fixture::losing(&[])
    }

    /// One whose write owner loses the confirmation of the commits `lost` marks.
    pub(crate) fn losing(lost: &[bool]) -> Fixture {
        let db = Db::new();
        let roots = Scratch::new();
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), LABEL).unwrap();
        let engine = Fixture::engine(&db, lost);
        let fx = Fixture { db, roots, composition: Arc::new(composition), engine, submissions: Cell::default() };
        std::fs::create_dir_all(fx.root().join("art/deep")).unwrap();
        let token = "a".repeat(64);
        std::fs::write(fx.root().join(".creatorcrate-owner"), format!("creatorcrate-owner/1 {token}\n")).unwrap();
        fx.sql(&format!(
            "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES ({PROJECT}, 'x', 'x', 'tbd', 'images', '000020-x');
             INSERT INTO project_directory_ownership (project_id, token, state) VALUES ({PROJECT}, '{token}', 'bound');
             INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                 VALUES ({ART}, {PROJECT}, 'Art', 'art', 1, 1), ({OFF}, {PROJECT}, 'Off', 'off', 2, 0), (5, {PROJECT}, 'Lost', 'lost', 3, 1);"
        ));
        fx
    }

    fn engine(db: &Db, lost: &[bool]) -> Arc<Engine> {
        let engine = Arc::new(Engine::new(Limits { execution_threads: 4, waiting_jobs: 64, ..Limits::qualification_of_projects() }).unwrap());
        let mut store = Store::open_expecting(&db.path, GENERATION).unwrap();
        store.lose_confirmations(lost);
        engine.start_writer_with(store).unwrap();
        engine
    }

    /// The project's directory.
    pub(crate) fn root(&self) -> PathBuf {
        self.roots.path.join("projects/000020-x")
    }

    pub(crate) fn sql(&self, sql: &str) {
        self.db.conn().execute_batch(sql).unwrap();
    }

    /// Asset `id`, whose file at `path` holds its name.
    pub(crate) fn asset(&self, id: i64, path: &str) {
        std::fs::write(self.root().join(path), path).unwrap();
        let (category, nested) = match path.split_once('/') {
            Some((_, rest)) => (Some(ART), rest.rsplit_once('/').map_or("", |(nested, _)| nested)),
            None => (None, ""),
        };
        let name = crate::scan::walk::name_of(path);
        self.db
            .conn()
            .execute(
                "INSERT INTO assets (id, project_id, category_id, relative_path, nested_path, filename, extension, mime_type, size_bytes, is_present)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, 1)",
                rusqlite::params![id, PROJECT, category, path, nested, name, crate::scan::walk::extension(name), "image/png"],
            )
            .unwrap();
    }

    pub(crate) fn submit(&self, specification: &Value) -> u64 {
        self.submissions.set(self.submissions.get() + 1);
        submit(&self.engine, &self.composition, self.submissions.get(), specification)
    }

    pub(crate) fn told(&self, job: u64) -> Value {
        told(&self.engine, job)
    }

    pub(crate) fn run(&self, specification: &Value) -> Value {
        let told = self.told(self.submit(specification));
        self.idle();
        told
    }

    /// Nothing a job reserved is left.
    pub(crate) fn idle(&self) {
        for resource in [Resource::Structures, Resource::DatabaseRequests, Resource::Specifications] {
            assert_eq!(self.engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
    }

    /// `path=content` of every file, but for the marker.
    pub(crate) fn files(&self) -> Vec<String> {
        fn walk(root: &std::path::Path, at: &std::path::Path, into: &mut Vec<String>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let kind = path.symlink_metadata().unwrap();
                if kind.is_dir() {
                    walk(root, &path, into);
                } else if kind.is_file() && !path.ends_with(".creatorcrate-owner") {
                    into.push(format!("{}={}", path.strip_prefix(root).unwrap().display(), std::fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.root(), &self.root(), &mut files);
        files.sort();
        files
    }

    fn list(&self, sql: &str) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn.prepare(sql).unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    /// `id path category present` of every asset.
    pub(crate) fn rows(&self) -> Vec<String> {
        self.list("SELECT id || ' ' || relative_path || ' ' || coalesce(category_id, '-') || ' ' || is_present FROM assets WHERE project_id = 20 ORDER BY id")
    }

    /// `phase outcome acknowledged` of every change, with `pending`.
    pub(crate) fn operations(&self) -> Vec<String> {
        self.list(
            "SELECT phase || ' ' || coalesce(outcome, '-') || ' ' || (acknowledged_at IS NOT NULL)
                 || (SELECT iif(sum(pending), ' pending', '') FROM native_operation_items AS i WHERE i.operation_id = o.operation_id)
             FROM native_operations AS o WHERE label = 'Asset change' ORDER BY rowid",
        )
    }

    pub(crate) fn events(&self) -> Vec<String> {
        self.list("SELECT level || ' ' || event || ' ' || context_json FROM application_logs ORDER BY id")
    }

    /// Lets `each` run where `point` is reached, once.
    pub(crate) fn once(&self, point: &'static str, each: impl FnOnce() + Send + 'static) {
        let mut each = Some(each);
        fault::arm(&self.root(), point, move |_| {
            if let Some(each) = each.take() {
                each();
            }
            false
        });
    }

    /// Holds the next change where its file has just moved: what tells that it
    /// is there, and what lets it go on.
    fn held(&self) -> (Receiver<()>, Sender<()>) {
        let ((arrived, there), (go, wait)) = (channel(), channel::<()>());
        self.once("moved", move || {
            arrived.send(()).unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(20));
        });
        (there, go)
    }
}

fn submit(engine: &Engine, composition: &Arc<Composition>, submission: u64, specification: &Value) -> u64 {
    let work = Work::Continuation(Box::new(Changing::new(Arc::clone(composition))));
    let id = engine.submit_gated(submission, GRANT, work).unwrap().id;
    let bytes = specification.to_string().into_bytes();
    engine.proceed(id, &waiting_token(engine, id), Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
    id
}

fn told(engine: &Engine, job: u64) -> Value {
    let settled = terminal(engine, job);
    let told = summary(settled.result.as_ref().unwrap_or_else(|| panic!("{settled:?}"))).unwrap()[KIND].clone();
    assert_eq!(settled.state == JobState::Succeeded, matches!(told["outcome"].as_str(), Some("done" | "refused")), "{told}");
    engine.release(job).unwrap();
    told
}

/// Carries out `specification` as job `submission` of `engine`, for tests of
/// what goes on beside it.
pub(crate) fn change(engine: &Engine, composition: &Arc<Composition>, submission: u64, specification: &Value) -> Value {
    told(engine, submit(engine, composition, submission, specification))
}

pub(crate) fn rename(asset: i64, name: &str) -> Value {
    json!({ "operation": "rename", "project": PROJECT, "asset": asset, "name": name })
}

pub(crate) fn into(asset: i64, category: Option<i64>) -> Value {
    json!({ "operation": "move", "project": PROJECT, "asset": asset, "category": category })
}

pub(crate) fn ended(told: &Value) -> (&str, Option<&str>) {
    (told["outcome"].as_str().unwrap(), told["code"].as_str())
}

const DONE: (&str, Option<&str>) = ("done", None);

#[test]
fn a_file_is_renamed_and_moved_and_its_asset_stays_the_same() {
    let fx = Fixture::new();
    fx.asset(1, "art/deep/a.PNG");
    let told = fx.run(&rename(1, "b.webp"));
    assert_eq!((ended(&told), &told["operation"], &told["id"], &told["generation"]), (DONE, &json!("rename"), &json!(1), &json!(GENERATION)), "{told}");
    let asset = &told["asset"];
    assert_eq!(
        (&asset["relative_path"], &asset["filename"], &asset["extension"], &asset["mime_type"], &asset["nested_path"], &asset["category_id"], &asset["size_bytes"]),
        (&json!("art/deep/b.webp"), &json!("b.webp"), &json!("webp"), &json!("image/webp"), &json!("deep"), &json!(ART), &json!(14))
    );
    let modified = std::fs::metadata(fx.root().join("art/deep/b.webp")).unwrap().modified().unwrap();
    let modified = modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let recorded = crate::authentication::service::parse_iso_timestamp(asset["modified_at"].as_str().unwrap()).unwrap();
    assert!((recorded as f64 / 1000.0 - modified).abs() < 0.001);
    assert!(asset.get("generated_by").is_none());

    let told = fx.run(&json!({ "operation": "rename_basename", "project": PROJECT, "asset": 1, "name": "c.d" }));
    assert_eq!((ended(&told), &told["asset"]["relative_path"]), (DONE, &json!("art/deep/c.d.webp")), "{told}");
    let told = fx.run(&into(1, None));
    assert_eq!((ended(&told), &told["asset"]["relative_path"], &told["asset"]["nested_path"]), (DONE, &json!("c.d.webp"), &json!("")), "{told}");
    assert_eq!(ended(&fx.run(&into(1, Some(ART)))), DONE);
    assert_eq!((fx.files(), fx.rows()), (vec!["art/c.d.webp=art/deep/a.PNG".to_owned()], vec!["1 art/c.d.webp 3 1".to_owned()]));
    assert_eq!(fx.operations(), ["settled completed 1"; 4]);
    assert_eq!(
        fx.events(),
        ["info asset.renamed {}", "info asset.renamed {}", "info asset.moved {\"destinationCategoryId\":null}", "info asset.moved {\"destinationCategoryId\":3}"]
    );
    assert_eq!(fx.db.number("SELECT count(*) FROM native_registration_receipts"), 4);
}

/// The codes the application had, in the order it had them.
#[test]
fn what_storage_shows_refuses_a_change_as_the_application_refused_it() {
    let fx = Fixture::new();
    for (id, path) in [(1, "a.png"), (2, "art/b.png"), (3, "gone.png"), (4, "link.png"), (6, "folder"), (7, "art/a.png")] {
        fx.asset(id, path);
    }
    let link = |to: &str, at: &str| std::os::unix::fs::symlink(to, fx.root().join(at)).unwrap();
    for gone in ["gone.png", "link.png", "folder"] {
        std::fs::remove_file(fx.root().join(gone)).unwrap();
    }
    link("a.png", "link.png");
    std::fs::create_dir(fx.root().join("folder")).unwrap();
    std::fs::create_dir(fx.root().join("drafts")).unwrap();
    std::fs::write(fx.root().join("there.png"), "there").unwrap();
    link("nowhere", "dangling.png");
    link("art", "linked");
    fx.sql("INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (8, 20, 'recorded.png', 'recorded.png', 0), (9, 20, 'linked/b.png', 'b.png', 1);
            INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES (30, 20, 'L', 'linked', 9, 1), (31, 20, 'F', 'there.png', 10, 1);");
    let before = (fx.files(), fx.rows());
    for (specification, code) in [
        (rename(3, "x.png"), "SOURCE_MISSING"),
        (rename(4, "x.png"), "SOURCE_SYMLINK"),
        (rename(6, "x.png"), "SOURCE_NOT_REGULAR"),
        (rename(9, "x.png"), "SOURCE_PATH_UNSAFE"),
        (rename(3, "there.png"), "SOURCE_MISSING"),
        (rename(1, "there.png"), "DESTINATION_CONFLICT"),
        (rename(1, "dangling.png"), "DESTINATION_CONFLICT"),
        (rename(1, "recorded.png"), "DESTINATION_CONFLICT"),
        // A name without an extension that a category's directory has already.
        (rename(1, "art"), "DESTINATION_CONFLICT"),
        (rename(1, "drafts"), "DESTINATION_CONFLICT"),
        (rename(1, "A.PNG"), "CASE_ONLY_RENAME_UNSUPPORTED"),
        (rename(1, "a.png"), "UNCHANGED_LOCATION"),
        (rename(1, "../a.png"), "INVALID_FILENAME"),
        (into(1, Some(ART)), "DESTINATION_CONFLICT"),
        (into(1, Some(5)), "DESTINATION_DIRECTORY_MISSING"),
        (into(1, Some(30)), "DESTINATION_DIRECTORY_UNSAFE"),
        (into(1, Some(31)), "DESTINATION_DIRECTORY_UNSAFE"),
        (into(1, Some(OFF)), "DESTINATION_CATEGORY_DISABLED"),
        (into(1, Some(77)), "DESTINATION_CATEGORY_INVALID"),
        (into(1, None), "UNCHANGED_LOCATION"),
        (into(8, None), "ASSET_MISSING"),
        (into(90, None), "ASSET_NOT_FOUND"),
        (json!({ "operation": "rename", "project": PROJECT, "asset": 1, "name": "x.png", "reviewed": "v1.other" }), "ASSET_REVIEW_STALE"),
        (json!({ "operation": "rename", "project": 77, "asset": 1, "name": "x.png" }), "PROJECT_NOT_FOUND"),
        (json!({ "operation": "rename", "project": 8, "asset": 1, "name": "x.png" }), "PROJECT_ARCHIVED"),
        (json!({ "operation": "rename", "project": 9, "asset": 90, "name": "x.png" }), "PROJECT_DIRECTORY_UNSAFE"),
    ] {
        let told = fx.run(&specification);
        assert_eq!(ended(&told), ("refused", Some(code)), "{specification}: {told}");
    }
    assert_eq!((fx.files(), fx.rows()), before);
    assert!(fx.operations().is_empty() && fx.events().is_empty(), "nothing was ever begun");
}

#[test]
fn a_directory_that_is_not_proven_the_projects_own_is_not_touched() {
    let fx = Fixture::new();
    fx.asset(1, "a.png");
    let marker = fx.root().join(".creatorcrate-owner");
    let own = std::fs::read(&marker).unwrap();
    let refused = |code: &str| {
        // Before a category that is no destination is told of.
        for specification in [rename(1, "b.png"), into(1, Some(OFF))] {
            assert_eq!(ended(&fx.run(&specification)), ("refused", Some(code)));
        }
        assert_eq!((fx.files(), fx.operations().len()), (vec!["a.png=a.png".to_owned()], 0));
    };
    std::fs::write(&marker, format!("creatorcrate-owner/1 {}\n", "b".repeat(64))).unwrap();
    refused("MARKER_MISMATCH");
    std::fs::write(&marker, "none").unwrap();
    refused("MARKER_MALFORMED");
    std::fs::remove_file(&marker).unwrap();
    refused("MARKER_MISSING");
    std::fs::write(&marker, own).unwrap();
    fx.sql("UPDATE project_directory_ownership SET state = 'pending'");
    refused("UNBOUND");
    fx.sql("UPDATE project_directory_ownership SET state = 'bound'; UPDATE projects SET project_dir = '000021-x' WHERE id = 20");
    refused("PROJECT_DIRECTORY_INVALID");
    fx.sql("UPDATE projects SET project_dir = '000020-y' WHERE id = 20");
    refused("PROJECT_DIRECTORY_MISSING");
}

/// Changes of other files go on while one is under way; one that concerns
/// either of its names is refused at once, whatever case it is written in.
#[test]
fn changes_of_other_files_go_on_beside_each_other_and_one_of_the_same_name_is_refused_at_once() {
    let fx = Fixture::new();
    for (id, path) in [(1, "a.png"), (2, "b.png"), (3, "art/c.png")] {
        fx.asset(id, path);
    }
    let (there, go) = fx.held();
    let first = fx.submit(&rename(1, "Taken.png"));
    there.recv_timeout(Duration::from_secs(20)).unwrap();
    let began = Instant::now();
    assert_eq!(ended(&fx.told(fx.submit(&rename(2, "free.png")))), DONE);
    assert_eq!(ended(&fx.told(fx.submit(&into(3, None)))), DONE);
    // The first one's asset is still recorded under the old name.
    for (name, code) in [("taken.PNG", "NATIVE_PATH_PENDING"), ("A.png", "NATIVE_PATH_PENDING"), ("Taken.png", "DESTINATION_CONFLICT"), ("a.png", "DESTINATION_CONFLICT")] {
        assert_eq!(ended(&fx.told(fx.submit(&rename(2, name)))), ("refused", Some(code)), "{name}");
    }
    assert!(began.elapsed() < Duration::from_secs(10), "none of them waited for the first");
    assert_eq!(fx.engine.status(first).unwrap().state, JobState::Running);
    drop(go);
    assert_eq!(ended(&fx.told(first)), DONE);
    assert_eq!(fx.rows(), ["1 Taken.png - 1", "2 free.png - 1", "3 c.png - 1"]);
    assert_eq!(ended(&fx.run(&rename(2, "a.png"))), DONE, "the name is free again");
    assert_eq!(fx.files(), ["Taken.png=a.png", "a.png=b.png", "c.png=art/c.png"]);
}

#[test]
fn a_change_is_refused_at_once_while_other_work_has_the_whole_project() {
    let fx = Fixture::new();
    fx.asset(1, "a.png");
    let holding = |lane: String| {
        let ((started, running), (release, wait)) = (channel(), channel::<()>());
        fx.submissions.set(fx.submissions.get() + 1);
        let body = Work::Test(Box::new(move |_| {
            started.send(()).unwrap();
            let _ = wait.recv();
            Ok(())
        }));
        let job = fx.engine.submit(fx.submissions.get(), &lane, body).unwrap().id;
        running.recv().unwrap();
        (release, job)
    };
    for lane in [PROJECT.to_string(), crate::ownership::recovery::grant(PROJECT)] {
        let (release, job) = holding(lane);
        assert_eq!(ended(&fx.told(fx.submit(&rename(1, "b.png")))), ("refused", Some(BUSY)));
        drop(release);
        terminal(&fx.engine, job);
    }
    let others = [holding("21".to_owned()), holding(crate::scan::grant(PROJECT))];
    assert_eq!(ended(&fx.told(fx.submit(&rename(1, "b.png")))), DONE);
    drop(others);

    // The other way round: the project's directory is not moved meanwhile.
    let (there, go) = fx.held();
    let first = fx.submit(&rename(1, "c.png"));
    there.recv_timeout(Duration::from_secs(20)).unwrap();
    fx.submissions.set(fx.submissions.get() + 1);
    let work = Work::Continuation(Box::new(crate::projects::Living::new(Arc::clone(&fx.composition))));
    let job = fx.engine.submit_gated(fx.submissions.get(), crate::projects::GRANT, work).unwrap().id;
    let bytes = json!({ "operation": "delete", "project": PROJECT }).to_string().into_bytes();
    fx.engine.proceed(job, &waiting_token(&fx.engine, job), Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
    let told = crate::projects::summary(terminal(&fx.engine, job).result.as_ref().unwrap()).unwrap();
    assert_eq!(told[crate::projects::KIND]["code"], crate::projects::BUSY, "{told}");
    drop(go);
    assert_eq!(ended(&fx.told(first)), DONE);
}

#[test]
fn what_other_native_work_or_evidence_protects_is_not_moved() {
    let mut fx = Fixture::new();
    fx.asset(1, "a.png");
    fx.db.write(|w| {
        let id = OperationId::parse(&"b".repeat(32)).unwrap();
        w.insert_operation(&NewOperation {
            id: id.clone(),
            label: "archive_create".to_owned(),
            project_id: Some(PROJECT),
            root_label: LABEL.to_owned(),
            private_dir: "op".to_owned(),
            registration_context: None,
        })?;
        w.insert_item(&id, &NewItem { ordinal: 0, effect: Effect::Publish, path: "B.png".to_owned(), source_path: None, registration_context: None })?;
        w.advance(&id, Phase::Preparing, Phase::Executing)?;
        w.admit_item(&id, 0)
    });
    assert_eq!(ended(&fx.run(&rename(1, "b.png"))), ("refused", Some("NATIVE_PATH_PENDING")));
    fx.sql(
        "UPDATE native_operation_items SET pending = 0;
         INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, created_at, updated_at) VALUES ('g', 20, 'convert', 'r', '2026', '2026');
         INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path, source_path, lifecycle,
             created_at, updated_at) VALUES ('e', 20, 'g', 'backup', 'kept', '.private/a', 'A.PNG', 'recovery-critical', '2026', '2026');",
    );
    assert_eq!(ended(&fx.run(&rename(1, "b.png"))), ("refused", Some("NATIVE_PATH_PENDING")));
    assert_eq!((fx.files(), fx.operations().len()), (vec!["a.png=a.png".to_owned()], 0));
    fx.sql("UPDATE processing_recovery_evidence SET lifecycle = 'dispensable'");
    assert_eq!(ended(&fx.run(&rename(1, "b.png"))), DONE);
}

/// A whole scan runs while the file has not moved yet, and again once it has
/// and its asset is not recorded there: it takes the file neither for missing
/// nor for a new one.
#[test]
fn a_scan_within_a_change_leaves_its_asset_alone() {
    for point in ["rename", "moved"] {
        let fx = Fixture::new();
        fx.asset(1, "a.png");
        fx.asset(2, "art/b.png");
        let scan = |engine: &Engine, composition: &Arc<Composition>, submission: u64| {
            let asked = crate::scan::Asked { project: PROJECT, log: "activity", request: None, scheduled: None };
            let work = Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(composition), asked)));
            let job = engine.submit(submission, &crate::scan::grant(PROJECT), work).unwrap().id;
            let told = crate::scan::summary(terminal(engine, job).result.as_ref().unwrap()).unwrap()["project_scan"].clone();
            assert_eq!((&told["outcome"], &told["added"], &told["removed"]), (&json!("completed"), &json!(0), &json!(0)), "{told}");
        };
        let (engine, composition) = (Arc::downgrade(&fx.engine), Arc::clone(&fx.composition));
        fx.once(point, move || scan(&engine.upgrade().unwrap(), &composition, 50));
        fx.submissions.set(9);
        assert_eq!(ended(&fx.run(&into(1, Some(ART)))), DONE, "{point}");
        fx.submissions.set(60);
        scan(&fx.engine, &fx.composition, 60);
        assert_eq!(fx.rows(), ["1 art/a.png 3 1", "2 art/b.png 3 1"], "{point}");
    }
}

/// Whatever takes the new name, or the old one, at the last moment stays.
#[test]
fn what_appears_at_the_last_moment_is_neither_replaced_nor_moved() {
    for bound in [false, true] {
        let fx = Fixture::new();
        fx.asset(1, "a.png");
        if bound {
            fault::arm(&fx.root(), "without-noreplace", |_| true);
        }
        let at = fx.root().join("b.png");
        fx.once("rename", move || std::fs::write(at, "new").unwrap());
        assert_eq!(ended(&fx.run(&rename(1, "b.png"))), ("refused", Some("DESTINATION_CONFLICT")), "{bound}");
        assert_eq!(fx.files(), ["a.png=a.png", "b.png=new"]);
        let (at, root) = (fx.root().join("a.png"), fx.root());
        fx.once("rename", move || {
            std::fs::rename(&at, root.join("elsewhere.png")).unwrap();
            std::fs::write(at, "another").unwrap();
        });
        assert_eq!(ended(&fx.run(&rename(1, "c.png"))), ("refused", Some("SOURCE_MISSING")), "{bound}");
        assert_eq!(fx.files(), ["a.png=another", "b.png=new", "elsewhere.png=a.png"]);
        assert_eq!((fx.operations(), fx.rows()), (vec!["settled compensated 1".to_owned(), "settled kept 1".to_owned()], vec!["1 a.png - 1".to_owned()]));
    }
}

/// On storage that cannot refuse to replace, a file moves all the same.
#[test]
fn a_file_moves_on_storage_without_a_rename_that_replaces_nothing() {
    let fx = Fixture::new();
    fx.asset(1, "a.png");
    fault::arm(&fx.root(), "without-noreplace", |_| true);
    assert_eq!(ended(&fx.run(&into(1, Some(ART)))), DONE);
    assert_eq!((fx.files(), fx.rows()), (vec!["art/a.png=a.png".to_owned()], vec!["1 art/a.png 3 1".to_owned()]));
}

/// What the change was decided from is decided again once the file has moved:
/// where it holds no more, or nothing can be written, the file goes back.
#[test]
fn a_file_goes_back_where_its_change_is_not_registered() {
    let refused = |code| ("refused", Some(code));
    for (sql, expected) in [
        ("UPDATE project_asset_categories SET enabled = 0", refused("DESTINATION_CATEGORY_DISABLED")),
        ("UPDATE projects SET status = 'archived' WHERE id = 20", refused("PROJECT_ARCHIVED")),
        ("DELETE FROM assets WHERE id = 1", refused("ASSET_NOT_FOUND")),
        ("CREATE TRIGGER refuse BEFORE UPDATE ON assets BEGIN SELECT RAISE(ABORT, 'refused'); END", ("failed", None)),
    ] {
        let fx = Fixture::new();
        fx.asset(1, "a.png");
        let path = fx.db.path.clone();
        fx.once("moved", move || rusqlite::Connection::open(path).unwrap().execute_batch(&format!("PRAGMA foreign_keys = ON; {sql}")).unwrap());
        assert_eq!(ended(&fx.run(&into(1, Some(ART)))), expected, "{sql}");
        assert_eq!((fx.files(), fx.operations()), (vec!["a.png=a.png".to_owned()], vec!["settled compensated 1".to_owned()]), "{sql}");
        assert!(fx.events().is_empty());
    }
}

/// A file that cannot go back stays where it is, protected and told so.
#[test]
fn a_file_that_cannot_go_back_is_told_to_need_recovery_and_stays_protected() {
    let fx = Fixture::new();
    fx.asset(1, "a.png");
    fx.asset(2, "b.png");
    let (path, at) = (fx.db.path.clone(), fx.root().join("a.png"));
    fx.once("moved", move || {
        rusqlite::Connection::open(path).unwrap().execute_batch("UPDATE project_asset_categories SET enabled = 0").unwrap();
        std::fs::write(at, "new here").unwrap();
    });
    assert_eq!(fx.run(&into(1, Some(ART)))["outcome"], "recovery_required");
    assert_eq!(fx.files(), ["a.png=new here", "art/a.png=a.png", "b.png=b.png"]);
    assert_eq!((fx.operations(), &fx.rows()[0][..]), (vec!["attention - 0 pending".to_owned()], "1 a.png - 1"));
    assert_eq!(ended(&fx.run(&rename(2, "a.png"))), ("refused", Some("DESTINATION_CONFLICT")));
    std::fs::remove_file(fx.root().join("a.png")).unwrap();
    assert_eq!(ended(&fx.run(&rename(1, "c.png"))), ("refused", Some("SOURCE_MISSING")));
}

#[test]
fn a_commit_that_was_not_confirmed_is_recognized() {
    for lost in [&[true, false][..], &[false, true], &[true, true, true], &[false, true, true, true]] {
        let fx = Fixture::losing(lost);
        fx.asset(1, "a.png");
        let told = fx.run(&rename(1, "b.png"));
        assert_eq!((ended(&told), &told["asset"]["filename"]), (DONE, &json!("b.png")), "{lost:?}: {told}");
        assert_eq!((fx.files(), fx.rows()), (vec!["b.png=a.png".to_owned()], vec!["1 b.png - 1".to_owned()]));
        assert_eq!((fx.operations(), fx.events().len()), (vec!["settled completed 1".to_owned()], 1), "{lost:?}");
    }
}

/// The session ends while the file has moved and nothing says so yet.
#[test]
fn a_change_the_session_ends_under_is_told_as_what_is_known() {
    let fx = Fixture::new();
    fx.asset(1, "a.png");
    let ending = Arc::new(Mutex::new(None));
    let (engine, ended_by) = (Arc::downgrade(&fx.engine), Arc::clone(&ending));
    fx.once("moved", move || {
        let engine = engine.upgrade().unwrap();
        *ended_by.lock().unwrap() = Some(std::thread::spawn(move || {
            let _ = engine.retire_by(Instant::now() + Duration::from_secs(5));
        }));
        std::thread::sleep(Duration::from_millis(100));
    });
    fx.submit(&rename(1, "b.png"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while ending.lock().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    ending.lock().unwrap().take().unwrap().join().unwrap();
    // Registered while it ended, or left to the next session: never told apart
    // from where the file is.
    match fx.operations()[0].as_str() {
        "settled completed 1" => assert_eq!(fx.rows(), ["1 b.png - 1"]),
        "executing - 0 pending" => assert_eq!(fx.rows(), ["1 a.png - 1"]),
        other => panic!("{other}"),
    }
    assert_eq!(fx.files(), ["b.png=a.png"]);
}

/// What the job reserves covers what each of its steps holds at its largest,
/// with paths as long as there are, of which every byte has to be escaped.
#[test]
fn what_a_change_holds_stays_within_what_its_job_reserves() {
    use crate::allocations::measure;
    let mut fx = Fixture::new();
    let path = format!("art/{}{}", format!("{}/", "\u{1}".repeat(249)).repeat(15), "\u{1}".repeat(NAME_BYTES));
    assert!((PATH_BYTES - 200..PATH_BYTES).contains(&path.len()));
    let nested = path[4..].rsplit_once('/').unwrap().0;
    fx.db
        .conn()
        .execute(
            "INSERT INTO assets (id, project_id, category_id, relative_path, nested_path, filename, is_present) VALUES (1, 20, 3, ?1, ?2, 'a', 1)",
            [&path, nested],
        )
        .unwrap();
    let asked = Asked { project: PROJECT, asset: 1, change: Change::Name("b".repeat(NAME_BYTES)), reviewed: Some("v1.x".to_owned()) };
    assert!(fx.db.store.plan_asset_change(&asked).unwrap().is_err());
    let asked = Asked { reviewed: None, ..asked };
    let (planned, planning, _) = measure(|| fx.db.store.plan_asset_change(&asked).unwrap());
    let Ok(Planned::Moving { moving, .. }) = planned else { panic!("{planned:?}") };
    let changes = vec![(moving, Facts { device: u64::MAX, file: u64::MAX, size: i64::MAX, modified_ns: i128::from(i64::MAX), modified_ms: 1 })];
    let id = OperationId::parse(&"d".repeat(32)).unwrap();
    let (_, admitting, _) = measure(|| assert!(fx.db.write(|w| w.admit_asset_changes(&id, LABEL, &changes)).is_ok()));
    let (_, registering, _) = measure(|| {
        let told = fx.db.write(|w| w.register_asset_changes(&id, &changes)).unwrap();
        let outcome = Outcome { operation: "rename", outcome: "done", code: None, asset: told.into_iter().next(), id: Some(1), generation: String::new(), detail: None };
        let text = summary(&Retained(Arc::new(outcome))).unwrap().to_string();
        assert!(text.len() < crate::protocol::MAX_MESSAGE_BYTES);
    });
    let held = 2 * MOVING_BYTES as u64 + planning.max(admitting).max(registering);
    assert!(held < FIXED_BYTES as u64, "{planning} {admitting} {registering}: {held} of {FIXED_BYTES}");
}

#[test]
fn a_specification_that_is_none_does_nothing() {
    for (text, why) in [
        (json!([]), "must be an object"),
        (json!({ "operation": "delete", "project": 1, "asset": 1 }), "\"operation\" must be"),
        (json!({ "operation": "rename", "project": 1, "asset": 1 }), "\"name\" is missing"),
        (json!({ "operation": "rename", "project": 1, "asset": 1, "name": 1 }), "\"name\" must be"),
        (json!({ "operation": "rename", "project": 0, "asset": 1, "name": "a" }), "\"project\" must be"),
        (json!({ "operation": "rename", "project": 1, "asset": "1", "name": "a" }), "\"asset\" must be"),
        (json!({ "operation": "move", "project": 1, "asset": 1 }), "\"category\" is missing"),
        (json!({ "operation": "move", "project": 1, "asset": 1, "category": "2" }), "\"category\" must be"),
        (json!({ "operation": "move", "project": 1, "asset": 1, "category": 2, "reviewed": 1 }), "\"reviewed\" must be"),
    ] {
        let refused = parse(text.to_string().as_bytes(), &SpecificationAuthority::Unbound).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
}
