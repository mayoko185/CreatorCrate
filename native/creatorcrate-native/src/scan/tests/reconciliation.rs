//! A scan that carries out the reconciliation an adopted recovery operation
//! asks for: asked for, scanned, settled and released through the engine's own
//! jobs.

use super::*;
use crate::recovery::legacy::transfer;

const AT: &str = "2026-01-01T00:00:00.000Z";
const FROZEN: &str = "2026-02-01T00:00:00.000Z";

/// The group of an interrupted Watermark run that may have published each of
/// `outputs`, as its writer left it.
pub(super) fn interrupted(conn: &Connection, group: u32, outputs: &[&str]) -> OperationId {
    let id = |n: u32| format!("{n:08x}-0000-4000-8000-000000000000");
    conn.execute(
        "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at, created_at, updated_at)
         VALUES (?1, ?2, 'watermark', ?3, 'asset:1', 'replace', ?4, ?4, ?4)",
        params![id(group), PROJECT, id(group + 1), AT],
    )
    .unwrap();
    for (n, output) in (0u32..).zip(outputs) {
        conn.execute(
            "INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path,
                 source_path, destination_path, lifecycle, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'published-output', 'watermark-publication-pending', ?4, 'source.png', ?4, 'intent', ?5, ?5)",
            params![id(group + 2 + n), PROJECT, id(group), output, AT],
        )
        .unwrap();
    }
    OperationId::parse(&id(group).replace('-', "")).unwrap()
}

impl Fixture {
    /// Hands the outgoing writers' records over, as a session does.
    pub(super) fn adopt(&self) {
        transfer(&mut Store::open(&self.db.path).unwrap(), "projects", FROZEN).unwrap();
    }

    fn recovery(&self, action: Value) -> (u64, Snapshot) {
        let mut job = json!({ "kind": "recovery", "project": "20",
            "scope": { "project_id": PROJECT, "directory": "000020-p", "archived": false } });
        for (name, value) in action.as_object().unwrap() {
            job[name] = value.clone();
        }
        let request = job::parse(job.as_object().unwrap(), "20", &self.engine).unwrap();
        self.submissions.set(self.submissions.get() + 1);
        let id = self.engine.submit(self.submissions.get(), "20", job::work(&self.composition, request)).unwrap().id;
        (id, terminal(&self.engine, id))
    }

    /// The job that retained the reconciliation `operation` asks for.
    pub(super) fn asks(&self, operation: &OperationId) -> u64 {
        let (id, settled) = self.recovery(json!({ "action": "reconcile", "operation_id": operation.as_str() }));
        assert_eq!(settled.state, JobState::Succeeded, "{settled:?}");
        id
    }

    pub(super) fn scan_for(&self, request_job: u64, before: Option<Before>) -> Value {
        let job = json!({ "kind": KIND, "project": "20", "log": "diagnostic", "request_job": request_job });
        let id = self.submit(parse(job.as_object().unwrap(), &self.engine).unwrap(), before);
        let told = self.told(id).1;
        self.engine.release(id).unwrap();
        told
    }

    pub(super) fn pending(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn.prepare("SELECT path FROM native_operation_items WHERE pending = 1 ORDER BY path").unwrap();
        let paths = statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        paths
    }
}

/// Each requested path is told as what the scan established of it, and only
/// what that fulfils is released.
#[test]
fn a_requested_reconciliation_settles_what_the_scan_established() {
    let fx = Fixture::new();
    let outputs = [
        ("a.png", 'r'), ("art/.hidden.png", 'r'), ("missing.png", 'm'), ("listed.png", 'm'), ("book.zip", 'e'), ("absent.zip", 'e'),
        ("generated.png", 'e'), (".private.png", 'e'), ("pack.7z", 'i'), ("art/.git", 'i'), ("folder", 'i'), ("held/x.png", 'h'),
    ];
    for path in ["a.png", "art/.hidden.png", "book.zip", "generated.png", ".private.png", "pack.7z/in.png", "art/.git/config", "folder/f.png", "held/x.png", "free.png"] {
        fx.file(path, "x");
    }
    // Recorded and gone; recorded, gone and told nothing of by anyone else.
    fx.sql("INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (20, 'listed.png', 'listed.png', 'png'), (20, 'held/x.png', 'x.png', 'png')");
    fx.db.conn().execute(&generated_artifact(), params![PROJECT, "generated.png"]).unwrap();
    let operation = interrupted(&fx.db.conn(), 0x100, &outputs.map(|(path, _)| path));
    fx.adopt();
    planned(&mut Store::open(&fx.db.path).unwrap(), 1, "HELD", None);
    admit(&mut Store::open(&fx.db.path).unwrap(), 1);
    assert_eq!(fx.pending().len(), outputs.len() + 1);

    // An ordinary scan leaves every one of them alone.
    let told = fx.scan();
    assert_eq!(counts(&told), (1, 0, 0, 3), "{told}");
    assert_eq!(told["reconciliation"], Value::Null);
    assert_eq!(fx.paths(true), ["free.png", "held/x.png", "listed.png"]);

    let request = fx.asks(&operation);
    let told = fx.scan_for(request, None);
    let reconciliation = &told["reconciliation"];
    let paths: Vec<String> = {
        let conn = fx.db.conn();
        let mut statement = conn.prepare("SELECT path FROM native_operation_items WHERE operation_id = ?1 ORDER BY ordinal").unwrap();
        statement.query_map([operation.as_str()], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let expected: String = paths.iter().map(|path| outputs.iter().find(|(output, _)| output == path).unwrap().1).collect();
    assert_eq!(reconciliation["coverage"], expected, "{told} for {paths:?}");
    assert_eq!((&reconciliation["project_coverage"], &reconciliation["request_job"]), (&json!("incomplete"), &json!(request)));
    assert_eq!(fx.db.text("SELECT kind FROM application_logs ORDER BY id DESC LIMIT 1").as_deref(), Some("diagnostic"));
    // Inspecting a directory neither enters nor changes it.
    assert!(fx.root().join("pack.7z/in.png").exists() && fx.root().join("art/.git/config").exists());
    // Only a file is passed over for being an archive, so the directory of
    // such a name was read; a hidden one was not.
    assert_eq!(fx.db.text("SELECT group_concat(relative_path) FROM assets WHERE relative_path LIKE 'pack%' OR relative_path LIKE 'art/.git%'").as_deref(), Some("pack.7z/in.png"));

    // The settlement takes the codes as they are, and the request is then
    // released.
    let (settling, settled) = fx.recovery(json!({ "action": "settle", "request_job": request,
        "coverage": reconciliation["coverage"], "project_coverage": reconciliation["project_coverage"] }));
    assert_eq!(settled.state, JobState::Succeeded, "{settled:?}");
    assert_eq!(fx.pending(), ["HELD", "art/.git", "folder", "held/x.png", "pack.7z"]);
    for job in [settling, request] {
        fx.engine.release(job).unwrap();
    }
    fx.idle();
}

/// A whole project observed without anything withheld is told so.
#[test]
fn a_reconciliation_of_everything_covers_the_project() {
    let fx = Fixture::new();
    fx.file("a.png", "x");
    fx.file("b.png", "x");
    let operation = interrupted(&fx.db.conn(), 0x100, &["a.png"]);
    fx.adopt();
    let told = fx.scan_for(fx.asks(&operation), None);
    assert_eq!((&told["reconciliation"]["coverage"], &told["reconciliation"]["project_coverage"]), (&json!("r"), &json!("complete")), "{told}");
    assert_eq!(fx.paths(true), ["a.png", "b.png"]);
}

/// What went away while it was read is not told as missing, nor is anything
/// beneath it, and the project is not covered.
#[test]
fn what_vanished_is_indeterminate() {
    let fx = Fixture::new();
    (0..300).for_each(|n| fx.file(&format!("f{n:03}.png"), "x"));
    fx.file("gone/a.png", "x");
    let operation = interrupted(&fx.db.conn(), 0x100, &["gone/a.png"]);
    fx.adopt();
    let root = fx.root();
    let mut step = 0;
    let told = fx.scan_for(
        fx.asks(&operation),
        Some(Box::new(move |phase, _| {
            step += u32::from(phase == Phase::Walk);
            if phase == Phase::Walk && step == 2 {
                std::fs::remove_dir_all(root.join("gone")).unwrap();
            }
        })),
    );
    assert_eq!((&told["reconciliation"]["coverage"], &told["reconciliation"]["project_coverage"]), (&json!("i"), &json!("incomplete")), "{told}");
}

/// Another operation's protection of the same path is not lifted, whether it
/// was there all along or only while the project was read.
#[test]
fn only_the_requested_items_are_exempt() {
    for within in [false, true] {
        let fx = Fixture::new();
        fx.file("a.png", "x");
        let operation = interrupted(&fx.db.conn(), 0x100, &["a.png"]);
        fx.adopt();
        planned(&mut Store::open(&fx.db.path).unwrap(), 1, "A.png", None);
        if !within {
            admit(&mut Store::open(&fx.db.path).unwrap(), 1);
        }
        let path = fx.db.path.clone();
        let mut armed = within;
        let told = fx.scan_for(
            fx.asks(&operation),
            Some(Box::new(move |_, _| {
                if std::mem::take(&mut armed) {
                    let mut store = Store::open(&path).unwrap();
                    admit(&mut store, 1);
                    settle(&mut store, 1);
                }
            })),
        );
        assert_eq!((&told["reconciliation"]["coverage"], &told["held"]), (&json!("h"), &json!(1)), "within {within}: {told}");
        assert!(fx.rows().is_empty());
    }
}

/// The request is compared with the records before anything is read and again
/// in the transaction; one they no longer ask for reconciles nothing.
#[test]
fn a_request_the_records_no_longer_make_is_refused() {
    for (sql, within) in [
        ("UPDATE native_operation_items SET pending = 0", false),
        ("UPDATE native_operation_items SET pending = 0", true),
        ("UPDATE native_operation_items SET state = 'applied' WHERE state <> 'applied'", true),
        ("UPDATE native_operation_items SET path = 'b.png'", true),
        ("UPDATE native_operations SET generation = 'ffffffffffffffffffffffffffffffff'", true),
    ] {
        let fx = Fixture::new();
        fx.file("a.png", "x");
        fx.file("c.png", "x");
        let operation = interrupted(&fx.db.conn(), 0x100, &["a.png"]);
        fx.adopt();
        let request = fx.asks(&operation);
        let (path, begun) = (fx.db.path.clone(), Arc::new(AtomicBool::new(false)));
        if !within {
            fx.sql(sql);
        }
        let seen = Arc::clone(&begun);
        let told = fx.scan_for(
            request,
            Some(Box::new(move |phase, _| {
                seen.store(true, Ordering::Release);
                if within && phase == Phase::Inspect {
                    Connection::open(&path).unwrap().execute_batch(sql).unwrap();
                }
            })),
        );
        assert_eq!(told["code"], "RECONCILIATION_REFUSED", "{sql}: {told}");
        assert_eq!(begun.load(Ordering::Acquire), within, "{sql}: refused before anything is read where it can be");
        assert!(fx.rows().is_empty(), "{sql}");
        fx.idle();
    }
}

/// A request is one an earlier job of the same project retained.
#[test]
fn only_a_retained_request_of_the_project_is_scanned_for() {
    let fx = Fixture::new();
    let operation = interrupted(&fx.db.conn(), 0x100, &["a.png"]);
    fx.adopt();
    let request = fx.asks(&operation);
    let ask = |job: Value| parse(job.as_object().unwrap(), &fx.engine).map(|asked| (asked.project, asked.log, asked.request.is_some()));
    assert_eq!(ask(json!({ "project": "20", "log": "activity" })), Ok((20, "activity", false)));
    assert_eq!(ask(json!({ "project": "20", "log": "diagnostic", "request_job": request })), Ok((20, "diagnostic", true)));
    for (job, code) in [
        (json!({ "project": "21", "log": "activity", "request_job": request }), "malformed_message"),
        (json!({ "project": "20", "log": "activity", "request_job": request + 40 }), "unknown_job"),
        (json!({ "project": "20", "log": "activity", "request_job": "1" }), "malformed_message"),
        (json!({ "project": "020", "log": "activity" }), "malformed_message"),
        (json!({ "project": "0", "log": "activity" }), "malformed_message"),
        (json!({ "project": 20, "log": "activity" }), "malformed_message"),
        (json!({ "project": "20" }), "malformed_message"),
        (json!({ "project": "20", "log": "debug" }), "malformed_message"),
    ] {
        assert_eq!(ask(job.clone()).unwrap_err().0, code, "{job}");
    }
}
