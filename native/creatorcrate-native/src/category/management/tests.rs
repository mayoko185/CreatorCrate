//! Catalogue jobs end to end on the engine and the session's write owner.

use std::path::PathBuf;

use rusqlite::params;

use super::*;
use crate::archive::tests::{gated_engine, waiting_token};
use crate::category::tests::{OWNER, bind_project, connection, engine_with_writer, terminal};
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Limits, Snapshot, Work};
use crate::persistence::Store;
use crate::persistence::category::ledger;
use crate::persistence::tests::{GENERATION, application_database};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// The application clock: epoch milliseconds.
fn now() -> i64 {
    let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    i64::try_from(elapsed.as_millis()).unwrap()
}

/// Project 7 (`7-p`, bound, its categories 40 `final` and 41 `wip`), whose
/// directory exists only once a test creates it: by default the project's
/// storage is unavailable.
struct Fixture {
    scratch: Scratch,
    composition: Arc<Composition>,
    database: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let projects = scratch.subdir("projects");
        let native = scratch.subdir("native");
        let database = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
        bind_project(&database);
        connection(&database)
            .execute_batch(
                "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (40, 7, 'Final', 'final', 0, 1), (41, 7, 'WIP', 'wip', 1, 1);",
            )
            .unwrap();
        let composition = Composition::open(&database, GENERATION, &projects, &native, "projects").unwrap();
        Fixture {
            scratch,
            composition: Arc::new(composition),
            database,
        }
    }

    fn project_dir(&self) -> PathBuf {
        self.scratch.path.join("projects/7-p")
    }

    fn native_entries(&self) -> usize {
        std::fs::read_dir(self.scratch.path.join("native")).unwrap().count()
    }

    fn slug(&self, id: i64) -> String {
        connection(&self.database)
            .query_row("SELECT directory_slug FROM project_asset_categories WHERE id = ?1", [id], |row| row.get(0))
            .unwrap()
    }

    fn name(&self, id: i64) -> String {
        connection(&self.database)
            .query_row("SELECT display_name FROM project_asset_categories WHERE id = ?1", [id], |row| row.get(0))
            .unwrap()
    }

    /// Categories 42 and 43 after 40 and 41: the order A, B, C, D.
    fn four(&self) {
        connection(&self.database)
            .execute_batch(
                "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (42, 7, 'Old', 'old', 2, 0), (43, 7, 'Late', 'late', 3, 1);",
            )
            .unwrap();
    }

    fn order(&self) -> Vec<i64> {
        let conn = connection(&self.database);
        let mut statement = conn
            .prepare("SELECT id FROM project_asset_categories WHERE project_id = 7 ORDER BY display_order, id")
            .unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<Vec<i64>>>().unwrap()
    }

    fn issue(&self, id: &str) {
        let now = now();
        connection(&self.database)
            .execute(
                "INSERT INTO creation_operations
                     (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'project:7:asset-categories', 'issued', ?5, ?6, ?5)",
                params![id, GENERATION, KEY, ledger::OPERATION_TYPE, now - 1000, now + 86_400_000],
            )
            .unwrap();
    }
}

/// Submits a catalogue job of project 7 with `specification` and authorizes
/// it at its gate, checking that it holds no grant and no footprint there.
fn submit(fx: &Fixture, engine: &Engine, submission: u64, specification: Value) -> u64 {
    let work = Work::Continuation(Box::new(Managing::new(Arc::clone(&fx.composition), grant(7))));
    let id = engine.submit_gated(submission, &grant(7), work).unwrap().id;
    let token = waiting_token(engine, id);
    assert_eq!(engine.authority(id), Some((false, Some(false))), "phased: no grant, no footprint");
    let bytes = specification.to_string().into_bytes();
    let declared = Declared { bytes: bytes.len(), paths: 0 };
    engine.proceed(id, &token, Some(declared), 0, &bytes, true).unwrap();
    id
}

fn outcome(snapshot: &Snapshot) -> Value {
    summary(snapshot.result.as_ref().expect("a retained outcome")).expect("a catalogue outcome")[KIND].clone()
}

fn create(operation_id: &str, name: &str, slug: &str) -> Value {
    json!({
        "project": 7,
        "operation": "create_disabled",
        "claims": {
            "operation_id": operation_id,
            "generation": GENERATION,
            "owner_key": KEY,
            "operation_type": ledger::OPERATION_TYPE,
            "target_scope": "project:7:asset-categories",
            "admission_deadline": now() + 86_400_000,
            "capability": "deliver",
        },
        "fingerprint": { "version": 1, "digest": FP },
        "intent": { "display_name": name, "directory_slug": slug },
    })
}

fn idle(engine: &Engine) {
    assert!(engine.join().settled());
    for resource in [Resource::Structures, Resource::DatabaseRequests, Resource::Specifications] {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
    }
}

/// V03, V07–V09, V11: a disabled category is created through its keyed
/// admission and completion while the project's directory does not exist,
/// with nothing of the project or the native workspace touched; the same
/// delivery again replays the receipt with the same category.
#[test]
fn a_keyed_disabled_category_is_created_and_replayed_without_project_storage() {
    let fx = Fixture::new();
    assert!(!fx.project_dir().exists());
    let engine = engine_with_writer(&fx.database);
    let id = "0123456789abcdef0123456789abcdef";
    fx.issue(id);
    let first = terminal(&engine, submit(&fx, &engine, 1, create(id, " Extra ", "extra")));
    assert_eq!(first.state, JobState::Succeeded, "{first:?}");
    let first = outcome(&first);
    assert_eq!(first["outcome"], "committed", "{first}");
    assert!(first["category"].get("directory_slug").is_none(), "the intent's slug is never reported back");
    assert_eq!(fx.slug(first["category"]["id"].as_i64().unwrap()), "extra");
    assert_eq!(first["category"]["display_name"], "Extra");
    assert_eq!((first["category"]["display_order"].as_i64(), first["category"]["enabled"].as_bool()), (Some(2), Some(false)));
    let keyed = &first["keyed"];
    assert_eq!(
        (keyed["disposition"].as_str(), keyed["replayed"].as_bool(), keyed["newly_bound"].as_bool()),
        (Some("committed"), Some(false), Some(true)),
        "{keyed}"
    );
    assert_eq!(keyed["result"], json!({ "state": "available", "category_id": first["category"]["id"] }));
    let again = outcome(&terminal(&engine, submit(&fx, &engine, 2, create(id, " Extra ", "extra"))));
    assert_eq!(
        (again["keyed"]["disposition"].as_str(), again["keyed"]["replayed"].as_bool(), again["keyed"]["newly_bound"].as_bool()),
        (Some("committed"), Some(true), Some(false)),
        "{again}"
    );
    assert_eq!(again["category"]["id"], first["category"]["id"]);
    assert_eq!(fx.order(), [40, 41, first["category"]["id"].as_i64().unwrap()]);
    assert!(!fx.project_dir().exists() && fx.native_entries() == 0);
    let stats = engine.writer_stats().unwrap();
    assert_eq!(stats.committed, 3, "admission and completion, then the replay's admission");
    idle(&engine);
}

/// A gated engine whose write owner's store loses the confirmation of the
/// attempts `lost` marks: an actual commit reported as an I/O failure.
fn engine_losing(fx: &Fixture, lost: &[bool]) -> Arc<Engine> {
    let engine = gated_engine();
    let mut store = Store::open_expecting(&fx.database, GENERATION).unwrap();
    store.lose_confirmations(lost);
    engine.start_writer_with(store).unwrap();
    engine
}

fn run(fx: &Fixture, engine: &Engine, submission: u64, specification: Value) -> Value {
    outcome(&terminal(engine, submit(fx, engine, submission, specification)))
}

fn moving(category: i64, direction: &str) -> Value {
    json!({ "project": 7, "operation": "move", "category": category, "direction": direction })
}

fn reorder(ids: &[i64]) -> Value {
    json!({ "project": 7, "operation": "reorder", "ordered_category_ids": ids })
}

/// What an uncertain outcome reports: neither a commit nor a refusal.
fn assert_uncertain(reported: &Value) {
    assert_eq!(
        (reported["outcome"].as_str(), reported["refusal"].as_str(), reported["changed"].as_bool(), reported["recovered"].as_bool()),
        (Some("uncertain"), None, None, Some(false)),
        "{reported}"
    );
    assert!(reported["failure"].as_str().is_some_and(|failure| failure.contains("(uncertain)")), "{reported}");
}

/// F-01, C01 (failures A to D): a relative move is one transaction deciding
/// from the order it reads, and a move whose commit may have applied is
/// never repeated. A: C moved up, its confirmation lost, is reported
/// uncertain, applied once, and a later reorder stands. B: a later reorder
/// restoring the original order stands too. C: two independent requests
/// moving the same category up from the same order are two decisions, both
/// committed, neither reported recovered. D: a boundary move whose
/// confirmation is lost never becomes a movement after a later change. A
/// competing reorder and move both commit, the result one serial order.
/// Only the attempts the requests themselves need are made.
#[test]
fn relative_moves_are_single_decisions_never_repeated_after_an_uncertain_commit() {
    let fx = Fixture::new();
    fx.four();
    let (a, b, c, d) = (40, 41, 42, 43);
    let engine = engine_losing(&fx, &[true]);
    assert_uncertain(&run(&fx, &engine, 1, moving(c, "up")));
    assert_eq!(fx.order(), [a, c, b, d], "the lost commit applied once");
    assert_eq!(run(&fx, &engine, 2, reorder(&[a, c, d, b]))["outcome"], "committed");
    assert_eq!(fx.order(), [a, c, d, b], "A: nothing moved C again");
    assert_eq!(run(&fx, &engine, 3, reorder(&[a, b, c, d]))["outcome"], "committed");
    assert_eq!(fx.order(), [a, b, c, d], "B: the restored order stands");
    let stats = engine.writer_stats().unwrap();
    assert_eq!((stats.attempts, stats.committed, stats.failed, stats.reopens), (3, 2, 1, 1));

    // C: both submitted before either is decided.
    let first = submit(&fx, &engine, 4, moving(d, "up"));
    let second = submit(&fx, &engine, 5, moving(d, "up"));
    for id in [first, second] {
        let moved = outcome(&terminal(&engine, id));
        assert_eq!(
            (moved["outcome"].as_str(), moved["changed"].as_bool(), moved["recovered"].as_bool()),
            (Some("committed"), Some(true), Some(false)),
            "{moved}"
        );
    }
    assert_eq!(fx.order(), [a, d, b, c], "two moves, two places");

    // A competing reorder and move: either serial order, each its own
    // decision (reorder first: B moves up within it; move first: the
    // reorder replaces the moved order).
    let competing = submit(&fx, &engine, 6, reorder(&[c, b, d, a]));
    let moved = submit(&fx, &engine, 7, moving(b, "up"));
    assert_eq!(outcome(&terminal(&engine, competing))["outcome"], "committed");
    let moved = outcome(&terminal(&engine, moved));
    assert_eq!((moved["outcome"].as_str(), moved["changed"].as_bool()), (Some("committed"), Some(true)), "{moved}");
    let order = fx.order();
    assert!(order == [b, c, d, a] || order == [c, b, d, a], "{order:?}");
    idle(&engine);

    // D: the boundary.
    let engine = engine_losing(&fx, &[true]);
    let top = fx.order()[0];
    assert_uncertain(&run(&fx, &engine, 1, moving(top, "up")));
    let before = fx.order();
    let changed: Vec<i64> = before.iter().rev().copied().collect();
    assert_eq!(run(&fx, &engine, 2, reorder(&changed))["outcome"], "committed");
    assert_eq!(fx.order(), changed, "D: the no-op never became a movement");
    assert_eq!(engine.writer_stats().unwrap().attempts, 2);
    idle(&engine);
}

/// F-02, C02: an unkeyed rename, disablement, reorder or preference whose
/// commit may have applied is delivered uncertain, never repeated and never
/// a refusal or a commit; the write owner reopens its store and commits the
/// next, independent request at once, which no repetition overwrites; every
/// resource is released. A request whose attempts failed before their
/// commit is attempted again and decides from the catalogue then current.
#[test]
fn unkeyed_decisions_with_uncertain_commits_are_delivered_uncertain_and_never_repeated() {
    let fx = Fixture::new();
    let cases = [
        (json!({ "project": 7, "operation": "rename", "category": 41, "display_name": "Drafts" }), "rename"),
        (json!({ "project": 7, "operation": "disable", "category": 41 }), "disable"),
        (reorder(&[41, 40]), "reorder"),
        (json!({ "project": 7, "operation": "preference", "value": "category:40" }), "preference"),
    ];
    for (n, (specification, operation)) in cases.into_iter().enumerate() {
        let engine = engine_losing(&fx, &[true]);
        let uncertain = run(&fx, &engine, 1, specification);
        assert_eq!(uncertain["operation"], operation);
        assert_uncertain(&uncertain);
        let later = format!("Later {n}");
        let renamed = run(&fx, &engine, 2, json!({ "project": 7, "operation": "rename", "category": 40, "display_name": later }));
        assert_eq!(renamed["outcome"], "committed", "{renamed}");
        let stats = engine.writer_stats().unwrap();
        assert_eq!((stats.attempts, stats.committed, stats.failed, stats.reopens), (2, 1, 1, 1), "{operation}");
        idle(&engine);
        assert_eq!(engine.writer_stats().unwrap().attempts, 2, "{operation}: never attempted again");
        assert_eq!(fx.name(40), later, "{operation}: the later change stands");
    }
    // The commits that were reported uncertain did apply, exactly once.
    let conn = connection(&fx.database);
    let (name, enabled, mode): (String, bool, String) = conn
        .query_row(
            "SELECT c.display_name, c.enabled, p.default_category_mode FROM project_asset_categories c, project_asset_browser_preferences p
             WHERE c.id = 41 AND p.project_id = 7",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((name.as_str(), enabled, mode.as_str()), ("Drafts", false, "category"));
    assert_eq!(fx.order(), [41, 40]);

    // Attempts that fail before their commit: contention held by another
    // connection, which changes the name meanwhile.
    let engine = engine_with_writer(&fx.database);
    let holder = connection(&fx.database);
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let id = submit(&fx, &engine, 1, json!({ "project": 7, "operation": "rename", "category": 41, "display_name": "Ours" }));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while engine.writer_stats().unwrap().deferred == 0 {
        assert!(std::time::Instant::now() < deadline, "never deferred");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    holder.execute("UPDATE project_asset_categories SET display_name = 'Ours' WHERE id = 41", []).unwrap();
    holder.execute_batch("COMMIT").unwrap();
    let renamed = outcome(&terminal(&engine, id));
    assert_eq!(
        (renamed["outcome"].as_str(), renamed["changed"].as_bool(), renamed["recovered"].as_bool()),
        (Some("committed"), Some(false), Some(false)),
        "decided from the name then current: {renamed}"
    );
    assert!(engine.writer_stats().unwrap().attempts >= 2);
    idle(&engine);
}

/// C03: a keyed creation's admission and completion keep their safe
/// repetition after a lost confirmation and reconcile it from the ledger: an
/// admission whose binding commit was lost is attempted again and finds its
/// own binding; a completion whose commit was lost replays its own receipt,
/// never first-commit work; exactly one category exists, with the original
/// result's identity.
#[test]
fn keyed_admission_and_completion_reconcile_lost_confirmations_from_the_ledger() {
    let fx = Fixture::new();
    let id = "fedcba9876543210fedcba9876543210";
    fx.issue(id);
    let engine = engine_losing(&fx, &[false, true]);
    let created = run(&fx, &engine, 1, create(id, "Lost", "lost"));
    assert_eq!(created["outcome"], "committed", "{created}");
    assert_eq!(
        (created["keyed"]["disposition"].as_str(), created["keyed"]["replayed"].as_bool(), created["recovered"].as_bool()),
        (Some("committed"), Some(true), Some(true)),
        "{created}"
    );
    let stats = engine.writer_stats().unwrap();
    assert_eq!((stats.attempts, stats.committed, stats.reopens), (3, 2, 1));
    idle(&engine);

    let admitted = "00112233445566778899aabbccddeeff";
    fx.issue(admitted);
    let engine = engine_losing(&fx, &[true]);
    let bound = run(&fx, &engine, 1, create(admitted, "Bound", "bound"));
    assert_eq!(
        (bound["outcome"].as_str(), bound["keyed"]["disposition"].as_str(), bound["keyed"]["newly_bound"].as_bool()),
        (Some("committed"), Some("committed"), Some(false)),
        "{bound}"
    );
    let stats = engine.writer_stats().unwrap();
    assert_eq!((stats.attempts, stats.committed, stats.reopens), (3, 2, 1));
    idle(&engine);

    let conn = connection(&fx.database);
    for (slug, operation, reported) in [("lost", id, &created), ("bound", admitted, &bound)] {
        let (count, category): (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), MAX(c.id) FROM project_asset_categories c
                 JOIN project_asset_category_creation_operations o ON o.category_id = c.id
                 WHERE c.directory_slug = ?1 AND o.operation_id = ?2",
                [slug, operation],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((count, Some(category)), (1, reported["keyed"]["result"]["category_id"].as_i64()), "{slug}");
    }
}

/// V01, V04, V06: refusals are definite results with their field messages;
/// a specification naming another project than the grant, or an unknown
/// operation, is refused before anything is reserved.
#[test]
fn refusals_are_results_and_malformed_specifications_are_refused() {
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    let renamed = outcome(&terminal(&engine, submit(&fx, &engine, 1, json!({ "project": 7, "operation": "rename", "category": 41, "display_name": "  Drafts " }))));
    assert_eq!((renamed["outcome"].as_str(), renamed["category"]["display_name"].as_str(), renamed["changed"].as_bool()), (Some("committed"), Some("Drafts"), Some(true)));
    assert!(renamed["category"].get("directory_slug").is_none(), "a rename reports no slug");
    let invalid = outcome(&terminal(&engine, submit(&fx, &engine, 2, json!({ "project": 7, "operation": "rename", "category": 41, "display_name": " " }))));
    assert_eq!((invalid["outcome"].as_str(), invalid["refusal"].as_str()), (Some("refused"), Some("invalid")));
    assert_eq!(invalid["fields"]["displayName"], "Display name is required.");
    let preference = outcome(&terminal(&engine, submit(&fx, &engine, 3, json!({ "project": 7, "operation": "preference", "value": "category:41" }))));
    assert_eq!(preference["preference"], json!({ "mode": "category", "category_id": 41 }));
    let disabled = outcome(&terminal(&engine, submit(&fx, &engine, 4, json!({ "project": 7, "operation": "disable", "category": 41 }))));
    assert_eq!((disabled["category"]["enabled"].as_bool(), disabled["changed"].as_bool()), (Some(false), Some(true)));
    let reordered = outcome(&terminal(&engine, submit(&fx, &engine, 5, json!({ "project": 7, "operation": "reorder", "ordered_category_ids": [41, 40] }))));
    assert_eq!((reordered["count"].as_u64(), reordered["changed"].as_bool()), (Some(2), Some(true)));
    assert_eq!(fx.order(), [41, 40]);
    connection(&fx.database).execute("UPDATE projects SET status = 'archived' WHERE id = 7", []).unwrap();
    let archived = outcome(&terminal(&engine, submit(&fx, &engine, 6, json!({ "project": 7, "operation": "disable", "category": 40 }))));
    assert_eq!((archived["outcome"].as_str(), archived["refusal"].as_str()), (Some("refused"), Some("project_archived")));
    for (n, refused) in [
        (7, json!({ "project": 8, "operation": "disable", "category": 40 })),
        (8, json!({ "project": 7, "operation": "delete", "category": 40 })),
        (9, json!({ "project": 7, "operation": "reorder", "ordered_category_ids": [40, 0] })),
        (10, json!({ "project": 7, "operation": "move", "category": 40, "direction": "left" })),
    ] {
        let done = terminal(&engine, submit(&fx, &engine, n, refused.clone()));
        assert!(matches!(done.state, JobState::Failed(_)), "{refused}: {done:?}");
    }
    idle(&engine);
}

/// V12, L3-R1: catalogue-only work on a category whose deletion is pending
/// (captured, before its registration) and on its neighbors proceeds while
/// the deletion waits, through the engine, without exclusion; the deletion
/// then registers, resetting the preference that names the category and
/// compacting the order, and keeps what the catalogue work committed.
#[test]
fn catalogue_work_proceeds_while_a_category_deletion_is_pending() {
    let fx = Fixture::new();
    std::fs::create_dir(fx.project_dir()).unwrap();
    std::fs::write(fx.project_dir().join(".creatorcrate-owner"), format!("creatorcrate-owner/1 {OWNER}\n")).unwrap();
    connection(&fx.database)
        .execute(
            "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
             VALUES (43, 7, 'Pending', 'l3-pending', 2, 1)",
            [],
        )
        .unwrap();
    std::fs::create_dir(fx.project_dir().join("l3-pending")).unwrap();
    let engine = engine_with_writer(&fx.database);
    let (during, composition) = (Arc::clone(&engine), Arc::clone(&fx.composition));
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&observed);
    crate::category::tests::at_eligibility("l3-pending", move || {
        let fx_composition = composition;
        let run = |submission: u64, specification: Value| {
            let work = Work::Continuation(Box::new(Managing::new(Arc::clone(&fx_composition), grant(7))));
            let id = during.submit_gated(submission, &grant(7), work).unwrap().id;
            let token = waiting_token(&during, id);
            let bytes = specification.to_string().into_bytes();
            during.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths: 0 }), 0, &bytes, true).unwrap();
            outcome(&terminal(&during, id))["outcome"].as_str().unwrap_or_default().to_owned()
        };
        let mut seen = seen.lock().unwrap();
        seen.push(run(10, json!({ "project": 7, "operation": "rename", "category": 43, "display_name": "Going" })));
        seen.push(run(11, json!({ "project": 7, "operation": "preference", "value": "category:43" })));
        seen.push(run(12, json!({ "project": 7, "operation": "reorder", "ordered_category_ids": [43, 41, 40] })));
        seen.push(run(13, json!({ "project": 7, "operation": "rename", "category": 41, "display_name": "Drafts" })));
    });
    let deletion = crate::category::tests::submit_deletion(&fx.composition, &engine, 1, 43, "l3-pending");
    let deleted = crate::category::tests::deletion(&terminal(&engine, deletion));
    assert_eq!(deleted["outcome"], "deleted", "{deleted}");
    assert_eq!(*observed.lock().unwrap(), ["committed"; 4]);
    assert_eq!(fx.order(), [41, 40], "compacted after the reorder");
    let conn = connection(&fx.database);
    let (mode, name): (String, String) = conn
        .query_row(
            "SELECT p.default_category_mode, c.display_name FROM project_asset_browser_preferences p, project_asset_categories c
             WHERE p.project_id = 7 AND c.id = 41",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((mode.as_str(), name.as_str()), ("inherit", "Drafts"));
    idle(&engine);
}

/// A reorder specification of exactly `bytes` bytes: as many one-digit
/// identifiers as fit, one per two bytes of its array.
fn maximal_reorder(bytes: usize) -> Vec<u8> {
    let head = br#"{"project":7,"operation":"reorder","ordered_category_ids":["#;
    let mut text = head.to_vec();
    text.push(b'1');
    while text.len() + 2 + 2 <= bytes {
        text.extend_from_slice(b",1");
    }
    text.extend_from_slice(b"]}");
    while text.len() < bytes {
        text.insert(head.len(), b' ');
    }
    assert_eq!(text.len(), bytes);
    text
}

/// F-04A, C05: the actual decoder of a reorder holds, beside the incoming
/// text, no more than the specification claim covers: its identifiers are
/// counted first and read into storage of exactly their number, so nothing
/// grows or is held twice while the text is held. Measured by the test
/// allocator's allocation model on the decoding thread, at 1 and 8 MiB.
#[test]
fn a_reorder_decodes_within_its_specification_claim() {
    use crate::specification::{allocation, archive_claim};
    for bytes in [1 << 20, 8 << 20] {
        let text = maximal_reorder(bytes);
        let (parsed, charged) = crate::allocations::measure_charged(|| Specified::parse(&text, &grant(7)));
        let Ok(Specified { request: Request::Reorder { ordered }, .. }) = parsed else {
            panic!("not a reorder");
        };
        let count = ordered.len();
        assert!(count > bytes / 2 - 64, "{count} identifiers");
        assert_eq!(ordered.capacity(), count, "exactly sized");
        let held = allocation(bytes as u64) + charged;
        assert!(held <= archive_claim(bytes), "{bytes}: {held} > {}", archive_claim(bytes));
        // Its structure, from the decoded request itself: the vector and
        // the transaction's sorted copy.
        let request = Request::Reorder { ordered };
        assert_eq!(request.held_bytes(), 2 * allocation((count * 8) as u64));
    }
}

/// F-03, F-04, C04 and C05: a disabled category with a slug far longer than
/// a protocol frame is created, replayed, refused as taken and reported
/// deleted, and an existing such category renamed and disabled, each with a
/// complete job reply frame (header, envelope, escaping and the largest
/// delivery ownership token) of a few kilobytes: no slug is ever reported or
/// retained, and every retained outcome holds at most [`RETAINED_BYTES`],
/// with nothing of the job's structure capacity left in use.
#[test]
fn long_slug_outcomes_are_delivered_in_bounded_frames() {
    const BOUNDED: usize = 8 << 10;
    let fx = Fixture::new();
    let engine = engine_with_writer(&fx.database);
    let slug = "a".repeat(300_000);
    let frame = |snapshot: Snapshot| -> Value {
        let retained = snapshot.result.as_ref().expect("a retained outcome");
        let heap = retained.0.downcast_ref::<ManagementOutcome>().expect("a catalogue outcome").heap();
        assert!(heap <= RETAINED_BYTES, "{heap} > {RETAINED_BYTES}");
        let bytes = crate::protocol::job_reply_frame(9, snapshot);
        let payload = &bytes[crate::protocol::HEADER_BYTES..];
        assert_eq!(bytes.len() - crate::protocol::HEADER_BYTES, u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize);
        assert!(payload.len() <= BOUNDED, "{} bytes", payload.len());
        let reply: Value = serde_json::from_slice(payload).unwrap();
        assert_eq!(reply["type"], "job", "{reply}");
        reply["result"][KIND].clone()
    };
    let first_id = "0123456789abcdef0123456789abcdef";
    fx.issue(first_id);
    let created = frame(terminal(&engine, submit(&fx, &engine, 1, create(first_id, "Long", &slug))));
    assert_eq!(created["outcome"], "committed", "{created}");
    let category = created["category"]["id"].as_i64().unwrap();
    assert_eq!(created["keyed"]["result"], json!({ "state": "available", "category_id": category }));
    assert_eq!(fx.slug(category), slug);
    let replayed = frame(terminal(&engine, submit(&fx, &engine, 2, create(first_id, "Long", &slug))));
    assert_eq!(
        (replayed["outcome"].as_str(), replayed["keyed"]["replayed"].as_bool(), replayed["category"]["id"].as_i64()),
        (Some("committed"), Some(true), Some(category))
    );
    let taken_id = "11111111111111111111111111111111";
    fx.issue(taken_id);
    let taken = frame(terminal(&engine, submit(&fx, &engine, 3, create(taken_id, "Again", &slug))));
    assert_eq!((taken["refusal"].as_str(), taken["keyed"]["outcome_code"].as_str()), (Some("CATEGORY_SLUG_TAKEN"), Some("CATEGORY_SLUG_TAKEN")));
    assert_eq!(
        taken["fields"]["directorySlug"],
        crate::persistence::category::management::SLUG_TAKEN_MESSAGE
    );
    let renamed = frame(terminal(
        &engine,
        submit(&fx, &engine, 4, json!({ "project": 7, "operation": "rename", "category": category, "display_name": "\u{1}".repeat(100) })),
    ));
    assert_eq!(renamed["outcome"], "committed");
    let disabled = frame(terminal(&engine, submit(&fx, &engine, 5, json!({ "project": 7, "operation": "disable", "category": category }))));
    assert_eq!((disabled["outcome"].as_str(), disabled["changed"].as_bool()), (Some("committed"), Some(false)));
    let conn = connection(&fx.database);
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute("DELETE FROM project_asset_categories WHERE id = ?1", [category]).unwrap();
    let deleted = frame(terminal(&engine, submit(&fx, &engine, 6, create(first_id, "Long", &slug))));
    assert_eq!(
        (deleted["outcome"].as_str(), deleted["keyed"]["result"].clone(), deleted["category"].clone()),
        (Some("committed"), json!({ "state": "deleted" }), Value::Null)
    );
    idle(&engine);
}

/// V11: what a catalogue job reserves needs no allowance of its own: its
/// structure for the largest specification the production limits admit
/// stays within the production structure capacity's ordinary share, and its
/// specification claim is the Archive decoding claim, within the
/// specification share. Each operation decodes as specified.
#[test]
fn the_catalogue_job_fits_the_existing_capacity_and_decodes_each_operation() {
    let limits = Limits::production();
    let capacities = crate::jobs::capacities(&limits);
    let structures = capacities.get(Resource::Structures);
    let ordinary = structures.total.bytes - structures.protected.bytes;
    // A maximal reorder: one identifier per two bytes of text, decoded into
    // storage of exactly their number (`a_reorder_decodes_within_its_specification_claim`).
    // Its held bytes are its vector and the sorted copy, each of exactly
    // that many identifiers.
    let count = (limits.specification_bytes / 2) as u64;
    let need = FIXED_BYTES + 2 * crate::specification::allocation(count * 8);
    assert!(need <= ordinary, "{need} > {ordinary}");
    // A maximal creation: every text of the largest specification held at
    // its capacity, with the transactions' copies.
    assert!(FIXED_BYTES + 4 * limits.specification_bytes as u64 + (64 << 10) <= ordinary);
    let specifications = capacities.get(Resource::Specifications);
    let claim = crate::specification::archive_claim(limits.specification_bytes);
    assert!(claim <= specifications.total.bytes - specifications.protected.bytes);

    let parsed = |value: Value| Specified::parse(value.to_string().as_bytes(), &grant(7));
    assert!(matches!(
        parsed(json!({ "project": 7, "operation": "reorder", "ordered_category_ids": [3, 1, 2] })),
        Ok(Specified { project: 7, request: Request::Reorder { ref ordered } }) if ordered == &[3, 1, 2]
    ));
    assert!(matches!(
        parsed(json!({ "project": 7, "operation": "preference", "value": "bogus" })),
        Ok(Specified { request: Request::Preference { value: Err(_) }, .. })
    ));
    assert!(matches!(
        parsed(json!({ "project": 7, "operation": "move", "category": 4, "direction": "down" })),
        Ok(Specified { request: Request::Move { category: 4, direction: Direction::Down }, .. })
    ));
    assert!(matches!(parsed(create("0123456789abcdef0123456789abcdef", " a ", "a")), Ok(Specified { request: Request::CreateDisabled { .. }, .. })));
    let mut foreign = create("0123456789abcdef0123456789abcdef", "a", "a");
    foreign["claims"]["target_scope"] = "project:8:asset-categories".into();
    for refused in [
        foreign,
        json!({ "project": 7, "operation": "rename", "category": 9007199254740992u64, "display_name": "a" }),
        json!({ "project": 7, "operation": "rename", "category": 1, "display_name": 5 }),
        json!({ "project": "7", "operation": "disable", "category": 1 }),
        json!([]),
    ] {
        assert!(parsed(refused.clone()).is_err(), "{refused}");
    }
}

/// Under request-bound authority (NAA-WP5-C) a keyed creation is accepted
/// only exactly as its request's authority bound it: its claims, owner key,
/// fingerprint and intent; never on the form of what the client sent.
#[test]
fn an_authorized_keyed_creation_is_accepted_only_as_bound() {
    use crate::authentication::admission::{CreationBinding, CreationParts};
    let value = create("0123456789abcdef0123456789abcdef", "Drafts", "drafts");
    let deadline = value["claims"]["admission_deadline"].as_i64().unwrap();
    let bound = |owner_key: &str, fingerprint: &str, display_name: &str| {
        CreationBinding::of(&CreationParts {
            owner_key,
            operation_id: "0123456789abcdef0123456789abcdef",
            generation: GENERATION,
            operation_type: ledger::OPERATION_TYPE,
            target_scope: "project:7:asset-categories",
            admission_deadline: deadline,
            capability: "deliver",
            fingerprint_version: 1,
            fingerprint,
            display_name,
            directory_slug: "drafts",
        })
    };
    let parse = |authority: SpecificationAuthority| Specified::parse_admitted(value.to_string().as_bytes(), &grant(7), authority);
    let authorized = |binding| SpecificationAuthority::Authorized { creation: Some(binding) };
    assert!(matches!(
        parse(authorized(bound(KEY, FP, "Drafts"))),
        Ok(Specified { request: Request::CreateDisabled { .. }, .. })
    ));
    let other_owner = "3".repeat(64);
    let other_print = "2".repeat(64);
    for (binding, what) in [
        (bound(&other_owner, FP, "Drafts"), "an owner key the authority did not derive"),
        (bound(KEY, &other_print, "Drafts"), "a fingerprint the authority did not derive"),
        (bound(KEY, FP, "Drafts "), "another intent"),
    ] {
        assert!(parse(authorized(binding)).is_err(), "{what}");
    }
    // Under authority, a keyed creation without its binding is refused; a
    // creation binding binds nothing else; unbound compositions are as before.
    assert!(parse(SpecificationAuthority::Authorized { creation: None }).is_err());
    let rename = json!({ "project": 7, "operation": "rename", "category": 1, "display_name": "a" });
    assert!(Specified::parse_admitted(rename.to_string().as_bytes(), &grant(7), authorized(bound(KEY, FP, "Drafts"))).is_err());
    assert!(Specified::parse_admitted(rename.to_string().as_bytes(), &grant(7), SpecificationAuthority::Authorized { creation: None }).is_ok());
    assert!(parse(SpecificationAuthority::Unbound).is_ok());
}
