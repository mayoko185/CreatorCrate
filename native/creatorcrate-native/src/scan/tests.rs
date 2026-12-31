//! Project scans end to end: real files, the application's own schema, a real
//! engine and its write owner.

use std::cell::Cell;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use rusqlite::{Connection, params};

use super::*;
use crate::category::tests::terminal;
use crate::durable::{Relation, relation};
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{JobState, Limits, Snapshot, Work};
use crate::persistence::creation::tests::Db;
use crate::persistence::records::{
    Effect, ItemOutcome, ItemState, NewItem, NewOperation, OperationId, Phase as Recorded,
};
use crate::persistence::tests::GENERATION;

mod measures;
mod reconciliation;
mod renames;
mod scheduled;

const PROJECT: i64 = 20;

fn token(project: i64) -> String {
    format!("{project:064x}")
}

struct Fixture {
    db: Db,
    roots: Scratch,
    composition: Arc<Composition>,
    engine: Engine,
    submissions: Cell<u64>,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::with(Limits { execution_threads: 4, waiting_jobs: 32, ..Limits::qualification_of_projects() })
    }

    fn with(limits: Limits) -> Fixture {
        let db = Db::new();
        let roots = Scratch::new();
        let composition =
            Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects").unwrap();
        let engine = Engine::new(limits).unwrap();
        engine.start_writer_with(Store::open_expecting(&db.path, GENERATION).unwrap()).unwrap();
        let fx = Fixture { db, roots, composition: Arc::new(composition), engine, submissions: Cell::default() };
        fx.project(PROJECT, "p");
        fx
    }

    /// A project with its own marked directory.
    fn project(&self, id: i64, name: &str) -> PathBuf {
        let directory = format!("{id:06}-{name}");
        let conn = self.db.conn();
        conn.execute(
            "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (?1, ?2, ?3, 'tbd', 'images', ?3)",
            params![id, name, directory],
        )
        .unwrap();
        conn.execute("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?1, ?2, 'bound')", params![id, token(id)])
            .unwrap();
        let path = self.roots.path.join("projects").join(directory);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(".creatorcrate-owner"), format!("creatorcrate-owner/1 {}\n", token(id))).unwrap();
        path
    }

    fn root(&self) -> PathBuf {
        self.roots.path.join("projects").join(format!("{PROJECT:06}-p"))
    }

    fn file(&self, path: &str, bytes: impl AsRef<[u8]>) {
        write(&self.root().join(path), bytes);
    }

    fn sql(&self, sql: &str) {
        self.db.conn().execute_batch(sql).unwrap();
    }

    fn category(&self, id: i64, slug: &str, enabled: bool) {
        self.db
            .conn()
            .execute(
                "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES (?1, ?2, ?3, ?3, ?1, ?4)",
                params![id, PROJECT, slug, enabled],
            )
            .unwrap();
    }

    fn submit(&self, asked: Asked, before: Option<Before>) -> u64 {
        self.submissions.set(self.submissions.get() + 1);
        let grant = grant(asked.project);
        let mut scanning = Scanning::new(Arc::clone(&self.composition), asked);
        scanning.before = before;
        self.engine.submit(self.submissions.get(), &grant, Work::Continuation(Box::new(scanning))).unwrap().id
    }

    fn told(&self, id: u64) -> (Snapshot, Value) {
        let settled = terminal(&self.engine, id);
        let told = settled.result.as_ref().and_then(summary).map_or(Value::Null, |told| told[KIND].clone());
        assert_eq!(settled.state == JobState::Succeeded, told["outcome"] == "completed", "{settled:?} {told}");
        (settled, told)
    }

    fn scan(&self) -> Value {
        self.scan_with(None)
    }

    fn scan_with(&self, before: Option<Before>) -> Value {
        let id = self.submit(asked(PROJECT), before);
        let (_, told) = self.told(id);
        self.engine.release(id).unwrap();
        told
    }

    /// Runs `during` once before the first step of each phase it names.
    fn scan_during(&self, mut during: Vec<(Phase, Box<dyn FnOnce() + Send>)>) -> Value {
        let told = self.scan_with(Some(Box::new(move |phase, _| {
            while let Some(at) = during.iter().position(|(at, _)| *at == phase) {
                (during.remove(at).1)();
            }
        })));
        self.idle();
        told
    }

    /// Nothing a scan reserved is left.
    fn idle(&self) {
        for resource in [Resource::Structures, Resource::DatabaseRequests, Resource::Specifications] {
            assert_eq!(self.engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
    }

    /// Every row as `path|category|nested|extension|mime|size|animated|present|generation`.
    fn rows(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn
            .prepare(
                "SELECT relative_path || '|' || coalesce(category_id, '-') || '|' || nested_path || '|' || extension || '|' || mime_type
                     || '|' || size_bytes || '|' || coalesce(source_animated, '-') || '|' || is_present || '|' || source_generation
                 FROM assets WHERE project_id = ?1 ORDER BY relative_path",
            )
            .unwrap();
        let rows = statement.query_map([PROJECT], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        rows
    }

    fn paths(&self, present: bool) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement =
            conn.prepare("SELECT relative_path FROM assets WHERE project_id = ?1 AND is_present = ?2 ORDER BY relative_path").unwrap();
        let paths = statement.query_map(params![PROJECT, present], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        paths
    }
}

fn asked(project: i64) -> Asked {
    Asked { project, log: "activity", request: None, scheduled: None }
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn counts(told: &Value) -> (u64, u64, u64, u64) {
    let of = |name: &str| told[name].as_u64().unwrap_or(u64::MAX);
    (of("added"), of("updated"), of("removed"), of("total"))
}

// ─── The project's directory ────────────────────────────────────────────

#[test]
fn a_scan_begins_only_from_a_proven_directory() {
    let cases: [(&str, &str, fn(&Fixture)); 13] = [
        ("PROJECT_NOT_FOUND", "gone", |fx| fx.sql("DELETE FROM projects WHERE id = 20")),
        ("ARCHIVED_SCAN", "archived", |fx| fx.sql("UPDATE projects SET archived_at = datetime('now') WHERE id = 20")),
        ("UNBOUND", "without ownership", |fx| fx.sql("DELETE FROM project_directory_ownership")),
        ("UNBOUND", "pending ownership", |fx| fx.sql("UPDATE project_directory_ownership SET state = 'pending'")),
        ("PROJECT_DIRECTORY_INVALID", "another project's name", |fx| fx.sql("UPDATE projects SET project_dir = '000021-p' WHERE id = 20")),
        ("PROJECT_DIRECTORY_INVALID", "reserved workspace", |fx| fx.sql("UPDATE projects SET project_dir = '.creatorcrate-native' WHERE id = 20")),
        ("PROJECT_DIRECTORY_INVALID", "a link", |fx| {
            let root = fx.root();
            std::fs::rename(&root, root.with_extension("moved")).unwrap();
            symlink(root.with_extension("moved"), &root).unwrap();
        }),
        ("PROJECT_DIRECTORY_MISSING", "missing", |fx| std::fs::rename(fx.root(), fx.root().with_extension("moved")).unwrap()),
        ("MARKER_MISSING", "no marker", |fx| std::fs::remove_file(fx.root().join(".creatorcrate-owner")).unwrap()),
        ("MARKER_UNSAFE", "marker is a link", |fx| {
            let marker = fx.root().join(".creatorcrate-owner");
            std::fs::rename(&marker, fx.root().join("real")).unwrap();
            symlink("real", &marker).unwrap();
        }),
        ("MARKER_UNSAFE", "marker is a directory", |fx| {
            let marker = fx.root().join(".creatorcrate-owner");
            std::fs::remove_file(&marker).unwrap();
            std::fs::create_dir(&marker).unwrap();
        }),
        ("MARKER_MALFORMED", "marker is not one", |fx| fx.file(".creatorcrate-owner", "creatorcrate-owner/1 abc\n")),
        ("MARKER_MISMATCH", "another's marker", |fx| fx.file(".creatorcrate-owner", format!("creatorcrate-owner/1 {}\n", token(21)))),
    ];
    for (code, what, spoil) in cases {
        let fx = Fixture::new();
        fx.file("a.png", "a");
        assert_eq!(counts(&fx.scan()), (1, 0, 0, 1));
        std::fs::remove_file(fx.root().join("a.png")).unwrap();
        let before = fx.rows();
        spoil(&fx);
        assert_eq!(fx.scan()["code"], code, "{what}");
        if code != "PROJECT_NOT_FOUND" {
            assert_eq!(fx.rows(), before, "{what}: nothing is reconciled");
        }
        fx.idle();
    }
}

/// A directory put in the project's place while it was read ends the scan,
/// whether or not the storage tells directories apart, at one check however
/// many files were read.
#[test]
fn a_directory_replaced_during_the_scan_ends_it() {
    for (id, name) in [(31, "known".to_owned()), (32, format!("unknown{}", root::probe::WITHOUT_FILE_ID))] {
        for (replacement, files) in [("another", 3), ("marked", 600), ("none", 3)] {
            let fx = Fixture::new();
            let name = format!("{replacement}-{name}");
            let directory = format!("{id:06}-{name}");
            let root = fx.project(id, &name);
            (0..files).for_each(|n| write(&root.join(format!("f{n}.png")), "x"));
            let known = !name.ends_with(root::probe::WITHOUT_FILE_ID);
            let id_of = fx.submit(asked(id), None);
            assert_eq!(counts(&fx.told(id_of).1).0, files);
            // Once to begin with, and once more only without file IDs.
            assert_eq!(root::probe::proven(&directory), if known { 1 } else { 2 }, "{directory}");

            let (from, to, mark) = (root.clone(), root.with_extension("away"), replacement == "marked");
            let replace = replacement != "none";
            let mut armed = true;
            let id_of = fx.submit(
                asked(id),
                Some(Box::new(move |phase, _| {
                    if phase == Phase::Examine && std::mem::take(&mut armed) {
                        std::fs::rename(&from, &to).unwrap();
                        if replace {
                            std::fs::create_dir(&from).unwrap();
                        }
                        if mark {
                            std::fs::copy(to.join(".creatorcrate-owner"), from.join(".creatorcrate-owner")).unwrap();
                        }
                    }
                })),
            );
            let (_, told) = fx.told(id_of);
            // A directory holding the project's marker is the project's as
            // far as storage without file IDs can tell.
            if known || !mark {
                assert_eq!(told["code"], "IDENTITY_CHANGED", "{directory}: {told}");
            } else {
                assert_eq!(told["outcome"], "completed", "{directory}: {told}");
            }
            assert_eq!(fx.db.number(&format!("SELECT count(*) FROM assets WHERE project_id = {id} AND is_present = 1")), files as i64);
        }
    }
}

/// What the scan began from is confirmed in the transaction itself.
#[test]
fn a_project_changed_during_the_scan_is_not_reconciled() {
    for (sql, code) in [
        ("UPDATE project_directory_ownership SET token = printf('%064x', 9)", "IDENTITY_CHANGED"),
        ("UPDATE project_directory_ownership SET state = 'pending'", "IDENTITY_CHANGED"),
        ("UPDATE projects SET project_dir = '000020-other' WHERE id = 20", "IDENTITY_CHANGED"),
        ("UPDATE projects SET status = 'archived' WHERE id = 20", "ARCHIVED_SCAN"),
    ] {
        let fx = Fixture::new();
        fx.file("a.png", "a");
        let path = fx.db.path.clone();
        let change = move || Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        assert_eq!(fx.scan_during(vec![(Phase::Inspect, Box::new(change))])["code"], code, "{sql}");
        assert!(fx.rows().is_empty(), "{sql}");
        assert_eq!(fx.db.number("SELECT count(*) FROM application_logs"), 0);
    }
}

/// The project's directory takes another name, and its record with it, at each
/// point of a scan: the scan goes on with it, and no row is told missing.
#[test]
fn a_scan_goes_on_with_a_directory_that_was_renamed() {
    for (id, suffix) in [(41, ""), (42, root::probe::WITHOUT_FILE_ID)] {
        for phase in [Phase::Walk, Phase::Examine, Phase::Inspect] {
            let fx = Fixture::new();
            let root = fx.project(id, &format!("one{suffix}"));
            ["a.png", "b.png"].iter().for_each(|name| write(&root.join(name), name));
            assert_eq!(counts(&fx.told(fx.submit(asked(id), None)).1), (2, 0, 0, 2));
            let before = fx.rows();
            let (path, to) = (fx.db.path.clone(), format!("{id:06}-two{suffix}"));
            let mut armed = true;
            let job = fx.submit(
                asked(id),
                Some(Box::new(move |at, _| {
                    if at == phase && std::mem::take(&mut armed) {
                        std::fs::rename(&root, root.with_file_name(&to)).unwrap();
                        Connection::open(&path).unwrap().execute("UPDATE projects SET project_dir = ?1 WHERE id = ?2", params![to, id]).unwrap();
                    }
                })),
            );
            assert_eq!(counts(&fx.told(job).1), (0, 0, 0, 2), "{phase:?}{suffix}");
            assert_eq!(fx.rows(), before, "{phase:?}{suffix}");
        }
    }
}

/// The same once the directory was confirmed, while the transaction waits.
#[test]
fn a_directory_renamed_before_the_transaction_is_confirmed_again() {
    let fx = Fixture::new();
    fx.file("a.png", "a");
    let (begin, begun) = mpsc::channel();
    let (path, from) = (fx.db.path.clone(), fx.root());
    let holder = std::thread::spawn(move || {
        begun.recv().unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        begin_ready(&path);
        std::thread::sleep(Duration::from_millis(300));
        std::fs::rename(&from, from.with_file_name("000020-renamed")).unwrap();
        conn.execute_batch("UPDATE projects SET project_dir = '000020-renamed' WHERE id = 20; COMMIT").unwrap();
    });
    let locked = fx.db.path.with_extension("locked");
    let told = fx.scan_during(vec![(
        Phase::Inspect,
        Box::new(move || {
            begin.send(()).unwrap();
            while !locked.exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }),
    )]);
    holder.join().unwrap();
    assert_eq!(counts(&told), (1, 0, 0, 1));
}

/// Tells the scan that the database is locked against it.
fn begin_ready(path: &Path) {
    std::fs::write(path.with_extension("locked"), "").unwrap();
}

/// A move nobody carries on any more is not waited for.
#[test]
fn a_scan_does_not_wait_for_an_interrupted_move() {
    let fx = Fixture::new();
    std::fs::rename(fx.root(), fx.root().with_file_name("000020-other")).unwrap();
    fx.sql(
        "INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, outcome, created_at, updated_at, origin, legacy)
         VALUES (printf('%032x', 7), (SELECT value FROM app_meta WHERE key = 'creation_operation_generation'), 'Project move', 20, 'project-directories', 'x', 'executing', NULL, 1, 1, 'native', NULL)",
    );
    assert_eq!(fx.scan()["code"], "PROJECT_DIRECTORY_MISSING");
    fx.idle();
}

// ─── What is indexed ────────────────────────────────────────────────────

#[test]
fn the_index_holds_exactly_what_the_rules_admit() {
    let fx = Fixture::new();
    let indexed = [
        ("a.PNG", "png|image/png"), ("art/.hidden.png", "png|image/png"), ("art/.png", "|application/octet-stream"),
        ("art/b.cbz", "cbz|application/vnd.comicbook+zip"), ("art/c.CBR", "cbr|application/vnd.comicbook-rar"),
        ("art/d.cb7", "cb7|application/x-cb7"), ("art/e.rar", "rar|application/octet-stream"), ("art/f", "|application/octet-stream"),
        ("art/g.kra", "kra|application/x-krita"), ("art/h.krz", "krz|application/x-krita"), ("art/i.jpeg", "jpeg|image/jpeg"),
        ("art/j.tiff", "tiff|image/tiff"), ("art/k.mp4", "mp4|video/mp4"), ("art/l.webm", "webm|video/webm"), ("art/m.bmp", "bmp|image/bmp"),
        ("art/n.", "|application/octet-stream"), ("art/project.json.bak", "bak|application/octet-stream"),
        ("art/.zip", "|application/octet-stream"), ("art/.AB.project.json.tmp", "tmp|application/octet-stream"),
        ("art/back\\slash.png", "png|image/png"), ("art/new\nline.png", "png|image/png"), ("art/x.JPG", "jpg|image/jpeg"),
        ("project.jsonx", "jsonx|application/octet-stream"),
    ];
    let passed_over = [
        ".root.png", ".creatorcrate-watermark-staging/x.png", ".project.json.cleanup-1", "project.json", "art/project.json", "art/.DS_Store",
        "Thumbs.db", "art/deep/desktop.ini", "art/.0af9.project.json.tmp", "art/.git/x.png", "art/x.zip", "y.ZIP", "z.7z", "art/w.7Z",
    ];
    for path in indexed.map(|(path, _)| path).iter().chain(&passed_over) {
        fx.file(path, "12345");
    }
    symlink("a.PNG", fx.root().join("link.png")).unwrap();
    symlink("nowhere", fx.root().join("art/broken.png")).unwrap();
    symlink(fx.root().join("art"), fx.root().join("linked")).unwrap();
    rustix::fs::mknodat(rustix::fs::CWD, fx.root().join("art/fifo.gif"), rustix::fs::FileType::Fifo, 0o600.into(), 0).unwrap();
    std::fs::create_dir_all(fx.root().join("empty/deep")).unwrap();

    assert_eq!(counts(&fx.scan()), (indexed.len() as u64, 0, 0, indexed.len() as u64));
    let mut expected: Vec<String> = indexed
        .iter()
        .map(|(path, kind)| format!("{path}|-|{}|{kind}|5|-|1|0", path.rsplit_once('/').map_or("", |(parent, _)| parent)))
        .collect();
    // A backslash separates directories where a file is placed.
    *expected.iter_mut().find(|row| row.starts_with("art/back")).unwrap() =
        "art/back\\slash.png|-|art/back|png|image/png|5|-|1|0".to_owned();
    expected.sort();
    assert_eq!(fx.rows(), expected);
    assert_eq!(counts(&fx.scan()), (0, 0, 0, indexed.len() as u64), "a second scan changes nothing");
    for path in passed_over {
        assert!(walk::is_excluded(path), "{path}");
    }
    for (path, _) in indexed {
        assert!(!walk::is_excluded(path), "{path}");
    }
    assert_eq!(
        fx.db.text("SELECT kind || subsystem || level || project_id || context_json FROM application_logs WHERE event = 'project.scan.completed' ORDER BY id LIMIT 1"),
        Some(format!(r#"activityprojectsinfo20{{"discoveredCount":{0},"addedCount":{0},"updatedCount":0,"missingCount":0}}"#, indexed.len()))
    );
}

#[test]
fn a_file_belongs_to_the_category_its_first_directory_names() {
    use crate::persistence::scan::placed_for_test as placed;
    let categories = [(1, "Final"), (2, "wip"), (3, "Été")];
    for (path, category, nested) in [
        ("a.png", None, ""), ("Final/a.png", Some(1), ""), ("final/x/y/a.png", Some(1), "x/y"), ("WIP/a.png", Some(2), ""),
        ("ÉTÉ/z/a.png", Some(3), "z"), ("other/z/a.png", None, "other/z"), ("finals/a.png", None, "finals"), ("wip\\b/a.png", Some(2), "b"),
    ] {
        assert_eq!(placed(&categories, path), (category, nested.to_owned()), "{path}");
    }
    // An exact name wins; without one, two that differ in case alone tell
    // nothing.
    let twins = [(1, "final"), (2, "FINAL")];
    assert_eq!(placed(&twins, "FINAL/a.png").0, Some(2));
    assert_eq!(placed(&twins, "Final/b/a.png"), (None, "Final/b".to_owned()));

    // Disabled categories hold their files too, and a file moved between
    // them is the same one.
    let fx = Fixture::new();
    fx.category(1, "final", false);
    fx.category(2, "wip", true);
    fx.file("FINAL/deep/a.png", "a");
    fx.file("wip/b.png", "b");
    fx.scan();
    assert_eq!(fx.rows(), ["FINAL/deep/a.png|1|deep|png|image/png|1|-|1|0", "wip/b.png|2||png|image/png|1|-|1|0"]);
    fx.sql("UPDATE project_asset_categories SET directory_slug = 'done' WHERE id = 1");
    assert_eq!(counts(&fx.scan()), (0, 1, 0, 2));
    assert_eq!(fx.rows()[0], "FINAL/deep/a.png|-|FINAL/deep|png|image/png|1|-|1|0");
}

/// A name that is not text ends a scan, unless the rules pass over it anyway.
#[test]
fn an_unrepresentable_name_ends_the_scan() {
    let fx = Fixture::new();
    fx.file("a.png", "a");
    fx.scan();
    let name = |bytes: &[u8]| std::ffi::OsStr::from_bytes(bytes).to_owned();
    std::fs::write(fx.root().join(name(b".\xff.png")), "x").unwrap();
    std::fs::write(fx.root().join(name(b"\xff.zip")), "x").unwrap();
    symlink("a.png", fx.root().join(name(b"l\xff.png"))).unwrap();
    assert_eq!(fx.scan()["outcome"], "completed");
    std::fs::write(fx.root().join(name(b"\xff.png")), "x").unwrap();
    std::fs::remove_file(fx.root().join("a.png")).unwrap();
    assert_eq!(fx.scan()["code"], SCAN_UNREADABLE);
    assert_eq!(fx.paths(true), ["a.png"]);
}

// ─── What cannot be observed ────────────────────────────────────────────

#[test]
fn a_directory_that_cannot_be_read_ends_the_scan() {
    let fx = Fixture::new();
    for path in ["a.png", "locked/b.png", "open/c.png"] {
        fx.file(path, "x");
    }
    fx.scan();
    std::fs::remove_file(fx.root().join("a.png")).unwrap();
    let locked = fx.root().join("locked");
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0)).unwrap();
    let told = fx.scan();
    // Listing without searching: the names are known, the files are not.
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o444)).unwrap();
    let unsearchable = fx.scan();
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o755)).unwrap();
    for told in [told, unsearchable] {
        assert_eq!((&told["code"], &told["detail"]), (&json!(SCAN_UNREADABLE), &json!("denied")));
    }
    assert_eq!(fx.paths(true).len(), 3, "nothing is marked missing");
    assert_eq!(counts(&fx.scan()), (0, 0, 1, 3));
}

/// An unreadable image is known by its size and time and not by its frames,
/// so it cannot be observed whole.
#[test]
fn an_image_that_cannot_be_read_ends_the_scan() {
    let fx = Fixture::new();
    fx.file("a.gif", "x");
    std::fs::set_permissions(fx.root().join("a.gif"), PermissionsExt::from_mode(0)).unwrap();
    assert_eq!(fx.scan()["code"], SCAN_UNREADABLE);
    assert!(fx.rows().is_empty());
}

/// Every failure but a confirmed absence keeps its own classification, and
/// none of them is an absence.
#[test]
fn only_confirmed_absence_is_absence() {
    use crate::filesystem::workspace::{FsErrorKind, classify};
    use rustix::io::Errno;
    for (errno, kind) in [
        (Errno::ACCESS, FsErrorKind::Denied), (Errno::PERM, FsErrorKind::Denied), (Errno::IO, FsErrorKind::Io), (Errno::STALE, FsErrorKind::Io),
        (Errno::TIMEDOUT, FsErrorKind::Unavailable), (Errno::HOSTDOWN, FsErrorKind::Unavailable),
    ] {
        assert_eq!(Abort::from(classify("x", errno.into())), Abort::Storage(kind));
    }
}

/// A file and a directory that go away between being listed and being looked
/// at are left out, and their rows are then missing. A directory's name taken
/// by a link is not followed.
#[test]
fn an_entry_that_vanished_is_left_out() {
    let fx = Fixture::new();
    let mut files: Vec<String> = (0..300).map(|n| format!("f{n:03}.png")).collect();
    files.extend(["gone/a.png", "gone/sub/b.png", "kept/c.png", "linked/d.png"].map(str::to_owned));
    files.iter().for_each(|path| fx.file(path, "x"));
    fx.scan();
    // The root was listed and part of it looked at: all of `f*` is known by
    // name, and no directory was opened yet.
    let root = fx.root();
    let vanished = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&vanished);
    let mut step = 0;
    let told = fx.scan_with(Some(Box::new(move |phase, working| {
        if phase == Phase::Walk {
            step += 1;
            if step == 2 {
                assert!(working.set.len() >= 303 && working.walk.vanished == 0);
                (0..300).for_each(|n| std::fs::remove_file(root.join(format!("f{n:03}.png"))).unwrap());
                std::fs::remove_dir_all(root.join("gone")).unwrap();
                std::fs::rename(root.join("linked"), root.join(".elsewhere")).unwrap();
                symlink(".elsewhere", root.join("linked")).unwrap();
            }
        }
        if phase == Phase::Examine {
            seen.store(working.walk.vanished, Ordering::Release);
            assert!(!working.vanished.is_empty());
        }
    })));
    assert_eq!(told["outcome"], "completed", "{told}");
    // The two directories, and the files not looked at in the first step.
    let vanished = vanished.load(Ordering::Acquire);
    assert!((2 + 300 - walk::SLICE_ENTRIES..=302).contains(&vanished), "{vanished}");
    let missing = fx.paths(false);
    assert_eq!(missing.len(), vanished + 1, "one of the directories held two files");
    assert!(["gone/a.png", "gone/sub/b.png", "linked/d.png"].iter().all(|path| missing.contains(&(*path).to_owned())));
    fx.scan();
    assert_eq!(fx.paths(true), ["kept/c.png"], "the next scan finds the rest gone");
    fx.idle();
}

/// A directory that goes away while its own files are looked at takes them
/// with it, and nothing else.
#[test]
fn a_directory_that_vanished_while_it_was_read_is_left_out_whole() {
    let fx = Fixture::new();
    (0..600).for_each(|n| fx.file(&format!("gone/f{n:03}.png"), "x"));
    fx.file("kept/c.png", "x");
    let root = fx.root();
    let mut step = 0;
    let told = fx.scan_with(Some(Box::new(move |phase, working| {
        if phase == Phase::Walk {
            step += 1;
            if step == 2 {
                assert!(working.set.len() > 100);
                std::fs::remove_dir_all(root.join("gone")).unwrap();
            }
        }
    })));
    assert_eq!(counts(&told), (1, 0, 0, 1), "{told}");
    assert_eq!(fx.paths(true), ["kept/c.png"]);
}

// ─── What becomes of a row ──────────────────────────────────────────────

#[test]
fn a_row_is_another_source_only_for_another_file() {
    let fx = Fixture::new();
    let gif = |frames: usize| animation_tests::gif(frames);
    fx.file("a.gif", gif(1));
    fx.file("b.png", "one");
    fx.scan();
    let row = |fx: &Fixture, path: &str| fx.rows().into_iter().find(|row| row.starts_with(path)).unwrap();
    assert_eq!(row(&fx, "a.gif"), format!("a.gif|-||gif|image/gif|{}|0|1|0", gif(1).len()));
    // Its animation becoming known is no other file.
    fx.sql("UPDATE assets SET source_animated = NULL");
    assert_eq!(counts(&fx.scan()), (0, 1, 0, 2));
    assert!(row(&fx, "a.gif").ends_with("|0|1|0"));
    // Another animation is, at the same size and time.
    fx.sql("UPDATE assets SET source_animated = 1 WHERE filename = 'a.gif'");
    assert_eq!(counts(&fx.scan()), (0, 1, 0, 2));
    assert!(row(&fx, "a.gif").ends_with("|0|1|1"));
    // So is another size, another time, and a file that was missing.
    fx.file("b.png", "three");
    assert_eq!(counts(&fx.scan()), (0, 1, 0, 2));
    assert!(row(&fx, "b.png").ends_with("|5|-|1|1"));
    fx.sql("UPDATE assets SET modified_at = '2020-01-01T00:00:00.000Z' WHERE filename = 'b.png'");
    fx.scan();
    assert!(row(&fx, "b.png").ends_with("|1|2"));
    std::fs::rename(fx.root().join("b.png"), fx.root().join(".b")).unwrap();
    assert_eq!(counts(&fx.scan()), (0, 0, 1, 2), "a missing row is counted in the total");
    assert!(row(&fx, "b.png").ends_with("|0|2"));
    let since = fx.db.text("SELECT missing_since FROM assets WHERE filename = 'b.png'");
    assert!(since.is_some());
    assert_eq!(counts(&fx.scan()), (0, 0, 0, 2));
    std::fs::rename(fx.root().join(".b"), fx.root().join("b.png")).unwrap();
    assert_eq!(counts(&fx.scan()), (0, 1, 0, 2));
    assert!(row(&fx, "b.png").ends_with("|1|3"));
    assert_eq!(fx.db.number("SELECT missing_since IS NULL FROM assets WHERE filename = 'b.png'"), 1);
    // A repair of what its path says is none of these.
    fx.sql("UPDATE assets SET extension = 'x', mime_type = 'y', nested_path = 'z', filename = 'c.png' WHERE filename = 'b.png'");
    assert_eq!(counts(&fx.scan()), (0, 1, 0, 2));
    assert_eq!(row(&fx, "b.png"), "b.png|-||png|image/png|5|-|1|3");
}

/// The time is the application's: `Math.round` of milliseconds in double
/// precision, not their whole part.
#[test]
fn a_files_time_is_rounded_as_the_application_rounds_it() {
    for (seconds, nanoseconds, millis) in [
        (1_700_000_000, 123_499_999, 1_700_000_000_124i64), (1_700_000_000, 999_999_999, 1_700_000_001_000), (1_700_000_000, 400_000, 1_700_000_000_000),
        (1_700_000_000, 500_000, 1_700_000_000_001), (1, 499_999, 1000), (1, 500_000, 1001), (-1, 500_000, -999), (-1, 999_500_000, 0), (-2, 999_500_000, -1000),
        (-2, 250_500_000, -1749), (4_102_444_800, 123_499_900, 4_102_444_800_124),
    ] {
        assert_eq!(crate::backup::modified_millis(seconds, nanoseconds), millis, "{seconds}.{nanoseconds:09}");
    }
}

#[test]
fn a_generated_output_is_indexed_only_as_a_comic_or_an_asset_already() {
    let fx = Fixture::new();
    for path in ["out/a.png", "out/b.cbz", "out/c.png", "d.png"] {
        fx.file(path, "x");
    }
    fx.sql("INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (20, 'out/c.png', 'c.png', 'png')");
    for path in ["out/a.png", "out/b.cbz", "out/c.png"] {
        fx.db
            .conn()
            .execute(&generated_artifact(), params![PROJECT, path])
            .unwrap();
    }
    assert_eq!(counts(&fx.scan()), (2, 1, 0, 3));
    assert_eq!(fx.paths(true), ["d.png", "out/b.cbz", "out/c.png"]);
}

fn generated_artifact() -> String {
    "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes) VALUES (?1, ?2, 'archive', 'test', 'x', 1)".to_owned()
}

// ─── The primary image ──────────────────────────────────────────────────

#[test]
fn a_scan_chooses_only_where_nothing_else_did() {
    let chosen = |fx: &Fixture| {
        fx.db.text(
            "SELECT a.relative_path || ':' || p.provenance FROM project_primary_images p JOIN assets a ON a.id = p.asset_id WHERE p.project_id = 20",
        )
    };
    let fx = Fixture::new();
    fx.category(1, "wip", true);
    fx.category(2, "final", true);
    for path in ["wip/a.kra", "wip/b/Zoe.png", "wip/z/anna.jpg", "wip/bert.webp", "final/0.png", "wip/0.bmp"] {
        fx.file(path, "x");
    }
    fx.scan();
    assert_eq!(chosen(&fx), None, "no category is configured");
    let configure = |fx: &Fixture, slug: &str| fx.sql(&format!("INSERT OR REPLACE INTO app_meta (key, value) VALUES ('preview.default_category', '{slug}')"));
    for slug in ["__disabled__", "", "krz", "WIP"] {
        configure(&fx, slug);
        fx.scan();
        assert_eq!(chosen(&fx), None, "{slug:?}");
    }
    configure(&fx, "wip");
    for sql in ["UPDATE project_asset_categories SET enabled = 0 WHERE id = 1", "UPDATE asset_category_defaults SET enabled = 0 WHERE directory_slug = 'wip'"] {
        fx.sql(sql);
        fx.scan();
        assert_eq!(chosen(&fx), None, "{sql}");
        fx.sql("UPDATE project_asset_categories SET enabled = 1; UPDATE asset_category_defaults SET enabled = 1");
    }
    fx.scan();
    assert_eq!(chosen(&fx).as_deref(), Some("wip/z/anna.jpg:automatic"), "by the file's name, whatever its case");
    std::fs::remove_file(fx.root().join("wip/z/anna.jpg")).unwrap();
    fx.scan();
    assert_eq!(chosen(&fx).as_deref(), Some("wip/bert.webp:automatic"));
    // Without a candidate, the scan's own choice stays.
    for path in ["wip/bert.webp", "wip/b/Zoe.png"] {
        std::fs::remove_file(fx.root().join(path)).unwrap();
    }
    fx.scan();
    assert_eq!(chosen(&fx).as_deref(), Some("wip/bert.webp:automatic"));
    // A choice by hand stays, as does one of a provenance no one knows.
    fx.file("wip/new.png", "x");
    fx.sql("UPDATE project_primary_images SET provenance = 'manual', asset_id = (SELECT id FROM assets WHERE filename = '0.png')");
    fx.scan();
    assert_eq!(chosen(&fx).as_deref(), Some("final/0.png:manual"));
    fx.sql("PRAGMA ignore_check_constraints = ON; UPDATE project_primary_images SET provenance = 'elsewhere'");
    fx.scan();
    assert_eq!(chosen(&fx).as_deref(), Some("final/0.png:elsewhere"));
    fx.sql("DELETE FROM project_primary_images");
    fx.scan();
    assert_eq!(chosen(&fx).as_deref(), Some("wip/new.png:automatic"));
}

// ─── What is protected ──────────────────────────────────────────────────

fn operation(n: u32) -> OperationId {
    OperationId::parse(&format!("{n:032x}")).unwrap()
}

/// An operation with one item planned at `path`, not admitted.
fn planned(store: &mut Store, n: u32, path: &str, source: Option<&str>) {
    let id = operation(n);
    store
        .write(|w| {
            w.insert_operation(&NewOperation {
                id: id.clone(),
                label: "test".to_owned(),
                project_id: Some(PROJECT),
                root_label: "projects".to_owned(),
                private_dir: format!("d{n}"),
                registration_context: None,
            })?;
            w.advance(&id, Recorded::Preparing, Recorded::Executing)?;
            let effect = if source.is_some() { Effect::Move } else { Effect::Replace };
            w.insert_item(&id, &NewItem { ordinal: 0, effect, path: path.to_owned(), source_path: source.map(str::to_owned), registration_context: None })
        })
        .unwrap();
}

fn admit(store: &mut Store, n: u32) {
    store.write(|w| w.admit_item(&operation(n), 0)).unwrap();
}

fn settle(store: &mut Store, n: u32) {
    let done = ItemOutcome {
        state: ItemState::Applied,
        stage_name: None,
        stage_length: None,
        retained_slot: None,
        retained_kind: None,
        pending: false,
        detail: None,
    };
    store
        .write(|w| {
            w.record_item(&operation(n), 0, &done)?;
            w.settle(&operation(n), Recorded::Executing, "completed")
        })
        .unwrap();
}

/// The evidence of an outgoing writer about to act on `source`, as its own
/// repository records it.
fn evidence(conn: &Connection, id: &str, source: &str, lifecycle: &str) {
    conn.execute(
        "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, checkpoint, checkpoint_at, created_at, updated_at)
         VALUES (?1, ?2, 'convert', 'run', 'replace', 'now', 'now', 'now')",
        params![id, PROJECT],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path,
             source_path, lifecycle, created_at, updated_at)
         VALUES (?1, ?2, ?1, 'staged-original', 'conversion-pending', ?3, ?4, ?5, 'now', 'now')",
        params![id, PROJECT, format!(".private/{id}"), source, lifecycle],
    )
    .unwrap();
}

/// The writer's own end: the evidence deleted, not kept as history.
fn retire(conn: &Connection, id: &str) {
    conn.execute("DELETE FROM processing_recovery_evidence WHERE evidence_id = ?1", [id]).unwrap();
    conn.execute("DELETE FROM processing_recovery_mutation_groups WHERE group_id = ?1", [id]).unwrap();
}

/// A tree whose files a mutation can move away and back.
fn movable() -> Fixture {
    let fx = Fixture::new();
    for path in ["Art/Sub/held.png", "Art/Sub/twin.png", "art2/free.png", "pack", "top.png"] {
        fx.file(path, "x");
    }
    fx.scan();
    fx
}

type During = Vec<(Phase, Box<dyn FnOnce() + Send>)>;

/// Moves `path` away before the project is read, having `begin` protect it,
/// and puts it back before `until`, after which `end` releases it.
fn transient(fx: &Fixture, path: &str, until: Phase, begin: impl FnOnce() + Send + 'static, end: impl FnOnce() + Send + 'static) -> During {
    let (file, away) = (fx.root().join(path), fx.roots.path.join("away"));
    let (from, to) = (file.clone(), away.clone());
    vec![
        (
            Phase::Walk,
            Box::new(move || {
                begin();
                std::fs::rename(&from, &to).unwrap();
            }),
        ),
        (
            until,
            Box::new(move || {
                std::fs::rename(&away, &file).unwrap();
                end();
            }),
        ),
    ]
}

/// A native protection that began and ended while the project was read, of an
/// item recorded before it: its row is as it was, whichever way the held path
/// and the file's relate and however they are spelled.
#[test]
fn a_native_hold_within_the_scan_protects_its_paths() {
    for (held, source) in [
        ("Art/Sub/held.png", None), ("ART/sub", None), ("art", None), ("elsewhere/x.png", Some("art/sub/HELD.png")), ("Art/Sub/held.png/below", None),
    ] {
        for until in [Phase::Examine, Phase::Inspect, Phase::Verify] {
            let fx = movable();
            planned(&mut Store::open(&fx.db.path).unwrap(), 1, held, source);
            let before = fx.rows();
            let (begin, end) = (fx.db.path.clone(), fx.db.path.clone());
            let during = transient(
                &fx,
                "Art/Sub/held.png",
                until,
                move || admit(&mut Store::open(&begin).unwrap(), 1),
                move || settle(&mut Store::open(&end).unwrap(), 1),
            );
            let told = fx.scan_during(during);
            assert_eq!(counts(&told), (0, 0, 0, 5), "{held} until {until:?}: {told}");
            assert!(told["held"].as_u64().unwrap() >= 1, "{held} until {until:?}: {told}");
            assert_eq!(fx.rows(), before, "{held} until {until:?}");
            assert_eq!(counts(&fx.scan()), (0, 0, 0, 5));
        }
    }
}

/// An asset is renamed, or moved into a category, while the project is read, at
/// whichever step: its row stays the same one, present under its new name, and
/// neither name leaves another.
#[test]
fn a_file_changed_by_the_application_within_a_scan_stays_one_asset() {
    use crate::assets::tests::{change, into, rename};
    for at in [Phase::Walk, Phase::Examine, Phase::Verify, Phase::Inspect] {
        for renamed in [true, false] {
            let fx = movable();
            fx.sql("INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES (3, 20, 'A', 'art2', 1, 1)");
            fx.scan();
            // Something for every step to do.
            std::fs::remove_file(fx.root().join("Art/Sub/twin.png")).unwrap();
            let asset = fx.db.number("SELECT id FROM assets WHERE relative_path = 'top.png'");
            let changed = Arc::new(AtomicBool::new(false));
            let done = Arc::clone(&changed);
            let engine = Engine::new(Limits { execution_threads: 2, waiting_jobs: 8, ..Limits::qualification_of_projects() }).unwrap();
            engine.start_writer_with(Store::open_expecting(&fx.db.path, GENERATION).unwrap()).unwrap();
            let composition = Arc::clone(&fx.composition);
            let told = fx.scan_during(vec![(
                at,
                Box::new(move || {
                    let told = change(&engine, &composition, 1, &if renamed { rename(asset, "new.png") } else { into(asset, Some(3)) });
                    assert_eq!(told["outcome"], "done", "{told}");
                    done.store(true, Ordering::Release);
                }),
            )]);
            assert!(changed.load(Ordering::Acquire), "{at:?}");
            assert_eq!(counts(&told), (0, 0, 1, 5), "{at:?} {renamed}: {told}");
            let path = if renamed { "new.png" } else { "art2/top.png" };
            let row = format!("SELECT count(*) FROM assets WHERE id = {asset} AND relative_path = '{path}' AND is_present = 1");
            assert_eq!((fx.db.number(&row), fx.rows().len()), (1, 5), "{at:?} {renamed}: {:?}", fx.rows());
            assert_eq!(counts(&fx.scan()), (0, 0, 0, 5), "{at:?} {renamed}: the next scan has nothing to add");
        }
    }
}

/// The records of missing assets are removed while the project is read, at
/// whichever step: neither waits for or refuses the other. A file that came
/// back is there after the scan, once, and one still gone has no record.
#[test]
fn missing_records_are_removed_within_a_scan() {
    for at in [Phase::Walk, Phase::Examine, Phase::Inspect, Phase::Verify] {
        let fx = movable();
        for path in ["top.png", "art2/free.png"] {
            std::fs::remove_file(fx.root().join(path)).unwrap();
        }
        // The total counts what is recorded, missing or not.
        assert_eq!(counts(&fx.scan()), (0, 0, 2, 5));
        fx.file("top.png", "back");
        let path = fx.db.path.clone();
        let told = fx.scan_during(vec![(
            at,
            Box::new(move || {
                let mut store = Store::open(&path).unwrap();
                let measured = store.write(|w| w.missing_bytes(PROJECT, "projects")).unwrap();
                let done = store.write(|w| w.remove_missing(PROJECT, "projects", measured)).unwrap();
                let crate::persistence::notes::undo::Attempt::Decided(Ok(done)) = done else { panic!("{done:?}") };
                assert_eq!((done.removed.count, done.published.count), (2, 0));
            }),
        )]);
        assert_eq!(told["total"], json!(4), "{at:?}: {told}");
        let rows = fx.rows();
        assert_eq!(rows.iter().filter(|row| row.starts_with("top.png|") && row.contains("|4|")).count(), 1, "{at:?}: {rows:?}");
        assert!(rows.len() == 4 && !rows.iter().any(|row| row.starts_with("art2/")), "{at:?}: {rows:?}");
        assert_eq!(counts(&fx.scan()), (0, 0, 0, 4), "{at:?}");
    }
}

/// An outgoing writer's, whose evidence is gone when the scan reconciles and
/// leaves nothing in the database that tells of it.
#[test]
fn evidence_deleted_within_the_scan_marks_nothing_missing() {
    for held in ["Art/Sub/held.png", "ART/sub", "art", "Art/Sub/held.png/below"] {
        for until in [Phase::Examine, Phase::Verify, Phase::Inspect] {
            let fx = movable();
            let before = fx.rows();
            let marks = "SELECT (SELECT coalesce(max(rowid), 0) FROM processing_recovery_evidence) + (SELECT coalesce(max(rowid), 0) FROM processing_recovery_mutation_groups)";
            assert_eq!(fx.db.number(marks), 0);
            let (begin, end) = (fx.db.conn(), fx.db.conn());
            let during = transient(
                &fx,
                "Art/Sub/held.png",
                until,
                move || evidence(&begin, "e1", held, "intent"),
                move || retire(&end, "e1"),
            );
            let told = fx.scan_during(during);
            assert_eq!(counts(&told), (0, 0, 0, 5), "{held} until {until:?}: {told}");
            assert_eq!(fx.db.number(marks), 0, "nothing recorded tells of it");
            assert_eq!(told["held"].as_u64().unwrap() + told["unconfirmed"].as_u64().unwrap(), 1, "{held} until {until:?}: {told}");
            assert_eq!(fx.rows(), before, "{held} until {until:?}");
        }
    }
}

/// A file replaced meanwhile, and its row with it: the scan saw the file that
/// was there before and does not record it again.
#[test]
fn a_file_replaced_and_registered_within_the_scan_keeps_its_row() {
    let fx = movable();
    let (file, conn) = (fx.root().join("top.png"), fx.db.conn());
    let told = fx.scan_during(vec![(
        Phase::Examine,
        Box::new(move || {
            evidence(&conn, "e1", "top.png", "intent");
            std::fs::write(&file, "longer").unwrap();
            let time = crate::backup::modified_millis(
                std::os::unix::fs::MetadataExt::mtime(&file.metadata().unwrap()),
                std::os::unix::fs::MetadataExt::mtime_nsec(&file.metadata().unwrap()),
            );
            conn.execute(
                "UPDATE assets SET size_bytes = 6, modified_at = ?1, source_generation = 7 WHERE relative_path = 'top.png'",
                [crate::authentication::service::iso_timestamp(time)],
            )
            .unwrap();
            retire(&conn, "e1");
        }),
    )]);
    assert_eq!(counts(&told), (0, 0, 0, 5), "{told}");
    assert!(fx.rows().contains(&"top.png|-||png|image/png|6|-|1|7".to_owned()), "{:?}", fx.rows());
}

/// What is still protected when the scan reconciles, or was when it began,
/// is left as it is, new files included; evidence of a mutation already
/// resolved protects nothing.
#[test]
fn what_is_protected_at_either_end_is_left_alone() {
    let fx = movable();
    let conn = fx.db.conn();
    evidence(&conn, "resolved", "top.png", "dispensable");
    evidence(&conn, "began", "ART/SUB", "recovery-critical");
    std::fs::remove_file(fx.root().join("top.png")).unwrap();
    std::fs::remove_file(fx.root().join("Art/Sub/twin.png")).unwrap();
    std::fs::remove_file(fx.root().join("art2/free.png")).unwrap();
    fx.file("Art/Sub/new.png", "x");
    fx.file("art2/new.png", "x");
    let (begin, end) = (fx.db.conn(), fx.db.conn());
    let told = fx.scan_during(vec![
        (Phase::Walk, Box::new(move || retire(&begin, "began"))),
        (Phase::Inspect, Box::new(move || evidence(&end, "ends", "art2/free.png", "intent"))),
    ]);
    // Three beneath the first path, one row at the second.
    assert_eq!(told["held"], 4, "{told}");
    assert_eq!(counts(&told), (1, 0, 1, 6), "{told}");
    assert_eq!(fx.paths(true), ["Art/Sub/held.png", "Art/Sub/twin.png", "art2/free.png", "art2/new.png", "pack"]);
    assert_eq!(fx.paths(false), ["top.png"]);
}

/// The observation is repeated while others keep committing, and what no
/// undisturbed moment settled is left to the next scan rather than decided.
#[test]
fn a_busy_database_neither_stalls_a_scan_nor_decides_it() {
    let fx = movable();
    std::fs::remove_file(fx.root().join("top.png")).unwrap();
    let (stop, path) = (Arc::new(AtomicBool::new(false)), fx.db.path.clone());
    let writer = std::thread::spawn({
        let stop = Arc::clone(&stop);
        move || {
            let conn = Connection::open(path).unwrap();
            conn.execute_batch("PRAGMA synchronous = OFF").unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
            while !stop.load(Ordering::Acquire) {
                conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES ('test.busy', random())", []).unwrap();
            }
        }
    });
    let told = fx.scan();
    stop.store(true, Ordering::Release);
    writer.join().unwrap();
    assert_eq!(told["outcome"], "completed", "{told}");
    assert_eq!(told["removed"].as_u64().unwrap() + told["unconfirmed"].as_u64().unwrap(), 1, "{told}");
    fx.scan();
    assert_eq!(fx.paths(false), ["top.png"]);
}

/// Storage that ignores case answers for a renamed file's old spelling too.
/// Without such storage here, a second name of the same file stands in.
#[test]
fn a_renamed_files_old_spelling_is_missing() {
    let fx = movable();
    let (from, to) = (fx.root().join("top.png"), fx.root().join("TOP.png"));
    std::fs::rename(&from, &to).unwrap();
    // The traversal lists the new spelling alone; the old one is there again
    // when it is asked for, as the same file.
    let (link, name) = (to.clone(), from.clone());
    let told = fx.scan_during(vec![(Phase::Examine, Box::new(move || std::fs::hard_link(link, name).unwrap()))]);
    assert_eq!(counts(&told), (1, 0, 1, 6), "{told}");
    // Another file there, as after a transient absence, is left alone.
    std::fs::remove_file(&from).unwrap();
    fx.sql("UPDATE assets SET is_present = 1 WHERE relative_path = 'top.png'");
    let told = fx.scan_during(vec![(Phase::Examine, Box::new(move || std::fs::write(from, "y").unwrap()))]);
    assert_eq!((&told["removed"], &told["unconfirmed"]), (&json!(0), &json!(1)), "{told}");
}

/// The set answers for many paths what the engine's own comparison answers
/// for each pair.
#[test]
fn the_protected_set_compares_as_admission_does() {
    let names = ["a", "A", "ab", "a.b", "É", "é", "ΣΑΣ", "σας", "", "x y"];
    let mut paths: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    for first in names {
        for second in names {
            paths.push(format!("{first}/{second}"));
            paths.push(format!("{first}/{second}/a"));
        }
    }
    let mut key = String::new();
    for names in [Names::Folded, Names::Exact] {
        for (index, held) in paths.iter().enumerate() {
            let mut set = Paths::within(names, 4096).unwrap();
            for other in [held, &paths[(index * 7) % paths.len()]] {
                set.add(other).unwrap();
            }
            set.seal();
            for path in &paths {
                let expected = [held, &paths[(index * 7) % paths.len()]].iter().any(|held| relation(path, held, names) != Relation::Unrelated);
                assert_eq!(set.touches(path, &mut key), expected, "{path:?} against {held:?} and its neighbour as {names:?}");
            }
        }
    }
    let mut small = Paths::within(Names::Folded, 64).unwrap();
    assert!((0..64).any(|n| small.add(&format!("path{n}")).is_err()), "it is bounded");
}

// ─── The lane ───────────────────────────────────────────────────────────

fn running(fx: &Fixture, id: u64) -> bool {
    fx.engine.status(id).unwrap().state == JobState::Running
}

/// A hook that reports the scan's first step and then waits to be let go.
fn held_scan() -> (Before, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (began, reports) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let mut first = true;
    let before: Before = Box::new(move |_, _| {
        if std::mem::take(&mut first) {
            began.send(()).unwrap();
            let _ = released.recv();
        }
    });
    (before, reports, release)
}

const LONG: Duration = Duration::from_secs(20);

/// In a gated session a scan waits for its client at its gate under its own
/// grant, and begins once authorized, with nothing to receive.
#[test]
fn a_gated_scan_begins_once_authorized() {
    use crate::archive::tests::waiting_token;
    use crate::jobs::Declared;
    let fx = Fixture::new();
    fx.file("a.png", "x");
    let work = Work::Continuation(Box::new(Scanning::new(Arc::clone(&fx.composition), asked(PROJECT))));
    let id = fx.engine.submit_gated(1, &grant(PROJECT), work).unwrap().id;
    let token = waiting_token(&fx.engine, id);
    assert_eq!(fx.engine.resources().in_use(Resource::Structures), Need::default(), "it holds no memory before it begins");
    fx.engine.proceed(id, &token, Some(Declared { bytes: 0, paths: 0 }), 0, &[], true).unwrap();
    assert_eq!(counts(&fx.told(id).1), (1, 0, 0, 1));
    fx.engine.release(id).unwrap();
    fx.idle();
}

/// A session submits a scan by its project, runs it under the scans' own
/// grant and tells its result with the job; a session without the projects
/// knows no such job.
#[test]
fn a_session_submits_a_scan_and_tells_its_result() {
    use crate::protocol::{self, Jobs, Recovery};
    let fx = Fixture::new();
    fx.file("a.png", "x");
    let reads = crate::reads::Reads::start(&fx.db.path, GENERATION, Arc::clone(fx.engine.resources())).unwrap();
    let identity = protocol::Identity { name: "creatorcrate-native-worker", version: "0.1.0", target: "test-target", profile: "debug" };
    let session = |granted: bool, request: Value| -> Value {
        let jobs = Jobs {
            engine: &fx.engine,
            staging: None,
            codec: None,
            recovery: granted.then_some(Recovery { reads: &reads, composition: &fx.composition }),
            gated: false,
            retires: false,
        };
        let mut input = Vec::new();
        for message in [json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs"] }), request] {
            let bytes = message.to_string().into_bytes();
            input.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            input.extend_from_slice(&bytes);
        }
        let mut output = Vec::new();
        assert_eq!(protocol::serve(&mut input.as_slice(), &mut output, &mut std::io::sink(), &identity, Some(&jobs)), 0);
        let first = 4 + u32::from_be_bytes(output[..4].try_into().unwrap()) as usize;
        serde_json::from_slice(&output[first + 4..]).unwrap()
    };
    let submit = |submission: u64, project: &str| {
        json!({ "type": "job_submit", "id": 2, "submission": submission, "job": { "kind": KIND, "project": project, "log": "activity" } })
    };
    assert_eq!(session(false, submit(1, "20"))["code"], "unsupported_job");
    assert_eq!(session(true, submit(1, "project-scan:20"))["code"], "malformed_message");
    let submitted = session(true, submit(1, "20"));
    assert_eq!((&submitted["kind"], &submitted["project"]), (&json!(KIND), &json!("project-scan:20")), "{submitted}");
    let id = submitted["job_id"].as_u64().unwrap();
    terminal(&fx.engine, id);
    let told = session(true, json!({ "type": "job_query", "id": 2, "job_id": id }));
    assert_eq!(
        told["result"],
        json!({ KIND: { "project": 20, "outcome": "completed", "added": 1, "updated": 0, "removed": 0, "total": 1, "held": 0, "unconfirmed": 0 } }),
        "{told}"
    );
    session(true, json!({ "type": "job_release", "id": 2, "job_id": id }));
    reads.join();
}

/// One project's scans run in their order, others beside them, and never as
/// many at once as there are workers: the scans here hold theirs, as a call
/// to storage that does not answer does.
#[test]
fn scans_never_hold_every_worker() {
    let fx = Fixture::new();
    for id in 41..46 {
        fx.project(id, "more");
    }
    let mut held = Vec::new();
    for project in 41..44 {
        let (before, reports, release) = held_scan();
        let id = fx.submit(asked(project), Some(before));
        reports.recv_timeout(LONG).unwrap();
        held.push((id, release));
    }
    let structures = fx.engine.resources().in_use(Resource::Structures);
    // Its project is free and a worker is, but no more scans may run; the
    // other waits for its project's.
    let capped = fx.submit(asked(44), None);
    let second = fx.submit(asked(41), None);
    // Everything else runs meanwhile, that very project's own work included.
    for project in ["41", "44", "elsewhere"] {
        fx.submissions.set(fx.submissions.get() + 1);
        let id = fx.engine.submit(fx.submissions.get(), project, Work::Test(Box::new(|_| Ok(())))).unwrap().id;
        assert_eq!(terminal(&fx.engine, id).state, JobState::Succeeded, "{project}");
    }
    for id in [capped, second] {
        assert_eq!(fx.engine.status(id).unwrap().state, JobState::Queued);
    }
    assert_eq!(fx.engine.slots_in_use(), 3);
    assert_eq!(fx.engine.resources().in_use(Resource::Structures), structures, "what waits its turn holds nothing");
    // A queued scan is cancelled where it stands.
    fx.engine.cancel(second).unwrap();
    assert_eq!(terminal(&fx.engine, second).state, JobState::Cancelled);
    let third = fx.submit(asked(41), None);
    let (first, release) = held.remove(0);
    release.send(()).unwrap();
    for id in [first, capped, third] {
        assert_eq!(fx.told(id).1["outcome"], "completed");
    }
    assert!(first < capped && capped < third);
    drop(held);
}

/// A project's scans take turns in the order they were asked for.
#[test]
fn one_projects_scans_run_in_their_order() {
    let fx = Fixture::new();
    let (running_now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let ids: Vec<u64> = (0..6)
        .map(|n| {
            let (now, most, order) = (Arc::clone(&running_now), Arc::clone(&most), Arc::clone(&order));
            let mut first = true;
            fx.submit(
                asked(PROJECT),
                Some(Box::new(move |phase, _| {
                    if std::mem::take(&mut first) {
                        order.lock().unwrap().push(n);
                        most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    }
                    if phase == Phase::Inspect {
                        now.fetch_sub(1, Ordering::SeqCst);
                    }
                })),
            )
        })
        .collect();
    ids.iter().for_each(|id| assert_eq!(fx.told(*id).1["outcome"], "completed"));
    assert_eq!((most.load(Ordering::SeqCst), order.lock().unwrap().clone()), (1, (0..6).collect::<Vec<_>>()));
}

/// A scan asked to stop ends at its next entry with nothing reconciled and
/// everything given back; one held in a call to its storage ends the
/// session's retirement unsettled, which is what keeps a Restore from
/// replacing the database beneath it.
#[test]
fn a_stop_ends_a_scan_and_a_held_one_is_told() {
    let fx = Fixture::new();
    fx.file("a.png", "x");
    let (before, reports, release) = held_scan();
    let id = fx.submit(asked(PROJECT), Some(before));
    reports.recv_timeout(LONG).unwrap();
    let waiting = fx.submit(asked(PROJECT), None);
    assert!(running(&fx, id));
    assert!(!fx.engine.exclude_alone(u64::MAX), "a Restore does not begin beside it");
    let retired = fx.engine.join_until(std::time::Instant::now() + Duration::from_millis(300), true);
    assert!(!retired.settled(), "a scan that did not come back is not settled");
    assert_eq!(fx.engine.status(waiting).unwrap().state, JobState::Cancelled, "one that waits ends at once");
    release.send(()).unwrap();
    assert_eq!(terminal(&fx.engine, id).state, JobState::Cancelled);
    assert!(fx.rows().is_empty());
    fx.idle();
}

/// A project that needs more than a scan may hold, and a session that has no
/// more to give, end the scan with nothing marked missing.
#[test]
fn a_scan_that_does_not_fit_changes_nothing() {
    let fx = movable();
    std::fs::remove_file(fx.root().join("top.png")).unwrap();
    let ledger = Arc::clone(fx.engine.resources());
    let capacity = ledger.capacities().get(Resource::Structures);
    let free = capacity.total.bytes - capacity.protected.bytes - (CHUNK_BYTES as u64 + CHUNK_BYTES as u64 / 2);
    let taken = ledger.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, free))]).unwrap();
    let told = fx.scan();
    assert_eq!(told["code"], SCAN_CAPACITY_EXCEEDED, "{told}");
    assert_eq!(ledger.in_use(Resource::Structures).bytes, free, "its first chunk is given back");
    drop(taken);
    assert_eq!(fx.paths(true).len(), 5);
    assert_eq!(counts(&fx.scan()), (0, 0, 1, 5));
    fx.idle();

    // The scan's own bound, by a set that grows past it.
    let mut budget = Budget::default();
    let mut set = Set::new().unwrap();
    let ended = (0..).find_map(|n: u32| {
        set.push(&format!("{n:0>200}"), 0, 0, &mut budget, &ledger).err()
    });
    assert_eq!((ended, budget.chunks()), (Some(Full::Scan), set::MAX_CHUNKS));
    assert_eq!(ledger.in_use(Resource::Structures).bytes, (set::MAX_CHUNKS * CHUNK_BYTES) as u64);
    drop((set, budget));
    fx.idle();
}

/// The set keeps every path whole over many chunks, forgets what it is told
/// to, and hands everything back in order.
#[test]
fn a_set_spans_its_chunks() {
    let fx = Fixture::new();
    let ledger = Arc::clone(fx.engine.resources());
    let (mut budget, mut set) = (Budget::default(), Set::new().unwrap());
    let path = |n: u64| format!("{:016x}/{}", n.wrapping_mul(0x9e37_79b9_7f4a_7c15), "é".repeat((n % 40) as usize));
    for n in 0..60_000 {
        set.push(&path(n), 0, n as i64, &mut budget, &ledger).unwrap();
        if n == 50_000 {
            let mark = set.mark();
            (0..30_000).for_each(|n| set.push(&format!("gone{n}"), 0, 0, &mut budget, &ledger).unwrap());
            set.truncate(mark);
        }
    }
    set.push_child(Some(59_999), "child", DIRECTORY_FOR_TEST, &mut budget, &ledger).unwrap();
    let child = *set.get(60_000);
    assert_eq!(set.path(&child), format!("{}/child", path(59_999)));
    set.sort();
    let mut expected: Vec<String> = (0..60_000).map(path).collect();
    expected.push(format!("{}/child", path(59_999)));
    expected.sort();
    assert!(set.merge().map(|(path, _)| path.to_owned()).eq(expected.iter().cloned()));
    for n in [0, 1, 43_689, 43_690, 50_000, 50_001, 59_999] {
        assert_eq!(set.get(set.find(&path(n)).unwrap()).file_size, n as i64);
    }
    assert_eq!(set.find("absent"), None);

    // Emptied, it holds as much again in the chunks it has.
    let chunks = budget.chunks();
    for _ in 0..2 {
        set.truncate(set::Mark::default());
        assert_eq!((set.len(), set.used_bytes(), set.merge().next()), (0, 0, None));
        (0..60_000).for_each(|n| set.push(&path(n), 0, n as i64, &mut budget, &ledger).unwrap());
        assert!((0..60_000).step_by(7_919).all(|n| set.path(set.get(n)) == path(n as u64)));
    }
    assert_eq!(budget.chunks(), chunks);
}

const DIRECTORY_FOR_TEST: u16 = set::DIRECTORY;

pub(super) mod animation_tests {
    use std::io::Cursor;

    use super::super::animation::{Unread, inspect};

    /// A GIF of `frames` frames.
    pub(crate) fn gif(frames: usize) -> Vec<u8> {
        let mut bytes = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        for _ in 0..frames {
            bytes.extend_from_slice(b"\x21\xf9\x04\x00\x0a\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00");
        }
        bytes.push(0x3b);
        bytes
    }

    fn answered(bytes: &[u8], extension: &str) -> Option<bool> {
        inspect(&mut Cursor::new(bytes), bytes.len() as u64, extension, &|| false).unwrap()
    }

    /// Every file the application's own inspection was asked about, and what
    /// it answered (`animation.jsonl`; `CREATORCRATE_ANIMATION_CORPUS` names
    /// more of them).
    #[test]
    fn a_file_is_animated_as_the_application_says() {
        let more = std::env::var("CREATORCRATE_ANIMATION_CORPUS").ok().map(|path| std::fs::read_to_string(path).unwrap());
        let mut answers = [0usize; 3];
        for line in include_str!("animation.jsonl").lines().chain(more.iter().flat_map(|more| more.lines())) {
            let case: serde_json::Value = serde_json::from_str(line).unwrap();
            let hex = case["bytes"].as_str().unwrap();
            let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect();
            let expected = case["animated"].as_bool();
            assert_eq!(answered(&bytes, case["extension"].as_str().unwrap()), expected, "{line}");
            answers[expected.map_or(0, |animated| 1 + usize::from(animated))] += 1;
        }
        assert!(answers.iter().all(|answers| *answers > 5), "{answers:?}");
        println!("animation cases: unknown {}, still {}, animated {}", answers[0], answers[1], answers[2]);
    }

    /// However the reads fall and wherever the buffer ends.
    #[test]
    fn a_file_is_read_through_one_buffer() {
        struct Dribble(Cursor<Vec<u8>>, usize);
        impl std::io::Read for Dribble {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                assert!(buffer.len() <= 4096);
                self.1 = self.1 % 7 + 1;
                let most = buffer.len().min(self.1);
                self.0.read(&mut buffer[..most])
            }
        }
        impl std::io::Seek for Dribble {
            fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
                self.0.seek(position)
            }
        }
        for frames in [1, 2, 300, 2000] {
            let bytes = gif(frames);
            assert_eq!(answered(&bytes, "gif"), Some(frames > 1));
            let len = bytes.len() as u64;
            assert_eq!(inspect(&mut Dribble(Cursor::new(bytes), 0), len, "gif", &|| false).unwrap(), Some(frames > 1));
        }
        assert_eq!(answered(&gif(1), "png"), None, "no other format is read");
        let bytes = gif(2);
        let len = bytes.len() as u64;
        assert!(matches!(inspect(&mut Cursor::new(&bytes), len, "gif", &|| true), Err(Unread::Stopped)));
        assert_eq!(inspect(&mut Cursor::new(&bytes[..40]), len, "gif", &|| false).unwrap(), None, "cut short while it was read");
    }
}
