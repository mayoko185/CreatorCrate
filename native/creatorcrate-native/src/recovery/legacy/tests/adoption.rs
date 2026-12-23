//! The controlled adoption: at startup, from a finished writer, and what it
//! leaves. The staged Restore's is tested end to end in `crate::restore`, the
//! deployment's startup in `crate::connected`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::allocations::measure_charged;
use crate::jobs::{Engine, JobState, Limits, Snapshot};
use crate::persistence::legacy::{SOURCES_KEY, Unadoptable};
use crate::recovery::job::{self, Composition};
use crate::recovery::legacy::adoption::{
    Adoption, Cohort, LegacyAdoption, Position, SHARE_ROWS, Share, WORKING_BYTES, adopt_quiescent, adopt_share,
};

const SOURCE: &str = "0123456789abcdef0123456789abcdef";

fn gate_key(project: i64) -> String {
    format!("processing.recovery_required.v1.project.{project}")
}

/// The hold [`Fixture::gate`] writes for a held row.
fn hold() -> String {
    uuid(9999)
}

impl Fixture {
    fn published(&mut self, project: i64, group: &str, path: &str) {
        self.evidence(
            project,
            group,
            "published-output",
            "conversion-publication-pending",
            path,
            (Some("a.png"), Some(path)),
            None,
            Ident::None,
            "intent",
            "unchecked",
        );
    }

    fn sql(&self, sql: &str) {
        self.conn.execute_batch(sql).unwrap();
    }

    fn text(&self, sql: &str) -> Option<String> {
        self.conn.query_row(sql, [], |row| row.get(0)).ok()
    }

    /// Every legacy record's identifier, and every one an adopted record's
    /// metadata names.
    fn owners(&self) -> (Vec<String>, Vec<String>) {
        let list = |sql: &str| -> Vec<String> {
            self.conn.prepare(sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        (
            list(
                "SELECT group_id FROM processing_recovery_mutation_groups UNION ALL
                 SELECT evidence_id FROM processing_recovery_evidence ORDER BY 1",
            ),
            list(
                "SELECT json_extract(legacy, '$.group') FROM native_operations WHERE json_extract(legacy, '$.kind') = 'group'
                 UNION ALL SELECT json_extract(legacy, '$.evidence') FROM native_operation_items ORDER BY 1",
            ),
        )
    }

    /// Asserts that every record of `all` has exactly one owner.
    fn owned_once(&self, all: &[String]) {
        let (legacy, native) = self.owners();
        let mut every: Vec<String> = legacy.into_iter().chain(native).collect();
        every.sort();
        assert_eq!(every, all);
    }

    /// Whether the outgoing gate or an adopted record restricts `project`.
    fn protected(&self, project: i64, path: &str) -> bool {
        self.count(&format!("SELECT count(*) FROM app_meta WHERE key = '{}'", gate_key(project))) > 0
            || pending_paths(&self.store(), project).iter().any(|pending| pending == path)
    }

    fn composition(&self, adoption: LegacyAdoption) -> Arc<Composition> {
        let store = self.store();
        let generation = store.generation().to_owned();
        store.close().unwrap();
        let projects = self.scratch.path.join("projects");
        Arc::new(Composition::open(&self.db, &generation, &projects, &self.native, ROOT_LABEL).unwrap().with_legacy_adoption(adoption))
    }

    /// The handoff of the writer `hold` of `project`, run as a job.
    fn hand_off(&self, engine: &Engine, composition: &Arc<Composition>, submission: u64, project: i64, hold: &str) -> Snapshot {
        let fields = json!({
            "kind": "recovery", "project": project.to_string(), "action": "adopt_legacy", "hold": hold,
            "scope": { "project_id": project, "directory": project.to_string(), "archived": false },
        });
        let request = job::parse(fields.as_object().unwrap(), &project.to_string(), engine).unwrap();
        let id = engine.submit(submission, &project.to_string(), job::work(composition, request)).unwrap().id;
        assert!(engine.wait_settled(Duration::from_secs(30)).settled());
        engine.status(id).unwrap()
    }
}

fn summary_of(job: &Snapshot) -> Value {
    job::summary(job.result.as_ref().expect("a retained outcome")).unwrap()
}

fn engine_over(fx: &Fixture) -> Engine {
    let engine = Engine::new(Limits::QUALIFICATION).unwrap();
    let store = fx.store();
    let generation = store.generation().to_owned();
    store.close().unwrap();
    engine.start_writer(&fx.db, &generation).unwrap();
    engine
}

fn never() -> impl FnMut() -> bool {
    || false
}

fn startup(fx: &Fixture) -> Adoption {
    let mut store = fx.store();
    let (adoption, ended) = adopt_quiescent(&mut store, ROOT_LABEL, &mut never());
    ended.unwrap();
    store.close().unwrap();
    adoption
}

#[test]
fn startup_adopts_every_finished_record_once_and_repeats_nothing() {
    let mut fx = Fixture::new();
    let gate_only = fx.project("gate-only");
    let checkpointed = fx.project("checkpointed");
    let completed = fx.project("completed");
    // Written ahead by a job that never removed it: at startup its writer is
    // gone, whatever the row's age.
    fx.gate(gate_only, LATER, true);
    fx.gate(checkpointed, BEFORE, false);
    let group = fx.group(checkpointed, "convert", Some("public-create"), LATER);
    fx.published(checkpointed, &group, "b.webp");
    // A finished group without a checkpoint, its private copy dispensable.
    let done = fx.group(completed, "watermark", None, BEFORE);
    let copy = format!("{WATERMARK}/{}", staged(1, "0.output"));
    fx.evidence(
        completed,
        &done,
        "stage-output",
        "watermark-committed",
        &copy,
        (Some("a.png"), Some("a.png")),
        Some(3),
        Ident::Foreign,
        "dispensable",
        "unchecked",
    );
    let (all, _) = fx.owners();

    let adoption = startup(&fx);
    assert_eq!(adoption, Adoption { groups: 2, gates: 1, subsumed: 1, ..Adoption::default() });
    assert_eq!(fx.legacy_rows(), (0, 0, 0));
    fx.owned_once(&all);
    let store = fx.store();
    assert_eq!(phase(&store, &operation_id(&group)), (Phase::Attention, None));
    assert_eq!(phase(&store, &operation_id(&done)), (Phase::Attention, None));
    assert_eq!(pending_paths(&store, checkpointed), vec!["b.webp"]);
    assert!(store.operation(&operation_id(&group)).unwrap().unwrap().generation == store.generation());
    assert_eq!(
        fx.text("SELECT outcome FROM native_operations WHERE label = 'legacy-gate'").as_deref(),
        Some("legacy_resolved"),
        "a gate alone is settled history"
    );
    store.close().unwrap();

    let native = fx.native_rows();
    let again = startup(&fx);
    assert!(!again.found(), "{again}");
    assert_eq!(fx.native_rows(), native);
}

/// A pass commits in shares. Stopped after any of them, or failing in one,
/// every record still has exactly one owner and every checkpointed path stays
/// protected, and the next pass finishes.
#[test]
fn an_interrupted_adoption_keeps_single_ownership_and_resumes() {
    let mut fx = Fixture::new();
    let project = fx.project("p");
    fx.gate(project, BEFORE, true);
    let groups = 3 * SHARE_ROWS / 2;
    fx.sql("BEGIN");
    for n in 0..groups {
        let group = fx.group(project, "convert", Some("public-create"), BEFORE);
        fx.published(project, &group, &format!("out/{n}.webp"));
    }
    fx.sql("COMMIT");
    let (all, _) = fx.owners();
    let last = format!("out/{}.webp", groups - 1);

    let mut store = fx.store();
    let mut asked = 0;
    let (first, ended) = adopt_quiescent(&mut store, ROOT_LABEL, &mut || {
        asked += 1;
        asked > 1
    });
    ended.unwrap();
    assert_eq!((first.groups, first.gates + first.subsumed), (SHARE_ROWS / 2, 0));
    fx.owned_once(&all);
    assert!(fx.protected(project, "out/0.webp") && fx.protected(project, &last));
    assert_eq!(fx.count("SELECT count(*) FROM app_meta WHERE key LIKE 'processing.recovery_required%'"), 1, "the gate stays with the groups");

    // A share that fails late adopts nothing.
    let before = (fx.legacy_rows(), fx.native_rows());
    store.run_on_connection(&format!(
        "CREATE TEMP TRIGGER fail BEFORE DELETE ON processing_recovery_mutation_groups
         WHEN (SELECT count(*) FROM processing_recovery_mutation_groups) = {}
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END",
        groups - SHARE_ROWS / 2 - 100
    ));
    let (failed, ended) = adopt_quiescent(&mut store, ROOT_LABEL, &mut never());
    assert!(ended.is_err() && !failed.found(), "{failed}");
    assert_eq!((fx.legacy_rows(), fx.native_rows()), before);
    fx.owned_once(&all);
    store.close().unwrap();

    // A commit whose confirmation is lost is found done, not done again.
    let mut store = fx.store();
    store.lose_confirmations(&[true]);
    let (_, ended) = adopt_quiescent(&mut store, ROOT_LABEL, &mut never());
    assert!(ended.is_err());
    fx.owned_once(&all);
    let (rest, ended) = adopt_quiescent(&mut store, ROOT_LABEL, &mut never());
    ended.unwrap();
    assert_eq!((rest.groups, rest.subsumed, rest.left), (groups - SHARE_ROWS, 1, 0));
    assert_eq!(fx.legacy_rows(), (0, 0, 0));
    fx.owned_once(&all);
    assert!(fx.protected(project, "out/0.webp") && fx.protected(project, &last));
}

/// What cannot be kept whole or understood stays exactly as it was, and
/// holds back only its own project's gate.
#[test]
fn unadoptable_records_stay_untouched_beside_the_adopted_ones() {
    let mut fx = Fixture::new();
    let long = fx.project("long");
    let binary = fx.project("binary");
    let known = fx.project("known");
    let odd = fx.project("odd");
    let sound = fx.project("sound");
    for project in [long, binary, known, sound] {
        fx.gate(project, BEFORE, false);
    }
    let over = fx.group(long, "archive", Some("replace"), BEFORE);
    fx.published(long, &over, "long.cbz");
    fx.sql(&format!(
        "UPDATE processing_recovery_mutation_groups SET checkpoint_at = '{BEFORE}{}' WHERE group_id = '{over}'",
        " ".repeat(METADATA_BYTES)
    ));
    let neighbour = fx.group(long, "convert", None, BEFORE);
    let malformed = fx.group(binary, "convert", Some("unlink"), BEFORE);
    fx.published(binary, &malformed, "binary.webp");
    fx.sql(&format!(
        "UPDATE processing_recovery_evidence SET retention_reason = X'FF00' WHERE mutation_group_id = '{malformed}'"
    ));
    let taken = fx.group(known, "convert", Some("unlink"), BEFORE);
    fx.sql(&format!(
        "INSERT INTO native_operations (operation_id, generation, label, root_label, private_dir, phase, created_at, updated_at)
         SELECT '{}', value, 'unrelated', 'projects', 'op', 'attention', 1, 1 FROM app_meta WHERE key = 'creation_operation_generation'",
        operation_id(&taken).as_str()
    ));
    // A gate value no writer writes, and a key that names no project.
    fx.sql(&format!(
        "INSERT INTO app_meta (key, value) VALUES ('{}', '{{\"version\":1,\"since\":\"{BEFORE}\",\"note\":\"kept\"}}'),
             ('processing.recovery_required.v1.project.07', 'x')",
        gate_key(odd)
    ));
    let good = fx.group(sound, "convert", Some("public-create"), BEFORE);
    fx.published(sound, &good, "good.webp");
    let rows = "SELECT group_concat(quote(group_id) || quote(checkpoint_at) || quote(updated_at)) || (SELECT group_concat(quote(evidence_id)
        || quote(retention_reason) || quote(artifact_path)) FROM processing_recovery_evidence WHERE artifact_path <> 'good.webp')
        || (SELECT group_concat(quote(key) || quote(value)) FROM app_meta WHERE key LIKE 'processing.%' AND key <> 'GOOD')
        FROM processing_recovery_mutation_groups WHERE group_id NOT IN ('G1', 'G2')"
        .replace("GOOD", &gate_key(sound))
        .replace("G1", &good)
        .replace("G2", &neighbour);
    let before = fx.text(&rows).unwrap();

    let adoption = startup(&fx);
    assert_eq!((adoption.groups, adoption.gates, adoption.subsumed), (2, 0, 1), "{adoption}");
    // Three groups, the gates they hold back, and the two unreadable rows.
    assert_eq!((adoption.left, adoption.why), (8, Some(Unadoptable::OverBound)), "{adoption}");
    assert_eq!(fx.text(&rows).unwrap(), before, "nothing of them changed");
    assert_eq!(fx.legacy_rows(), (3, 2, 5));
    assert!(fx.protected(long, "long.cbz") && fx.protected(binary, "binary.webp"));

    // Once representable, each is adopted, by the same path.
    fx.sql(&format!("UPDATE processing_recovery_mutation_groups SET checkpoint_at = '{BEFORE}' WHERE group_id = '{over}'"));
    let next = startup(&fx);
    assert_eq!((next.groups, next.subsumed, next.left), (1, 1, 6), "{next}");
}

/// A finished writer hands over its own project's records alone, and only
/// while the gate shows that no other writer holds them. Age says nothing.
#[test]
fn a_handoff_never_takes_records_from_an_active_writer() {
    let mut fx = Fixture::new();
    let finished = fx.project("finished");
    let busy = fx.project("busy");
    let released = fx.project("released");
    let mut paths = Vec::new();
    for project in [finished, busy, released] {
        let group = fx.group(project, "convert", Some("public-create"), BEFORE);
        let path = format!("{project}.webp");
        fx.published(project, &group, &path);
        paths.push(path);
    }
    // The rows of `finished` and `busy` carry a hold; `released` has none.
    fx.gate(finished, BEFORE, true);
    fx.gate(busy, BEFORE, true);
    let (all, _) = fx.owners();
    let share = |fx: &Fixture, project: i64, hold: &str| {
        let mut store = fx.store();
        let share = store.write(|w| adopt_share(w, ROOT_LABEL, Cohort::Completed { project, hold }, Position::START, SHARE_ROWS)).unwrap();
        store.close().unwrap();
        share
    };

    // Another writer's completion, for a project whose gate row is not its.
    let before = (fx.legacy_rows(), fx.native_rows());
    assert_eq!(share(&fx, busy, &uuid(1)), Share::WriterActive);
    assert_eq!((fx.legacy_rows(), fx.native_rows()), before);

    // Through the job: the one that finished, while `busy` still runs.
    let engine = engine_over(&fx);
    let composition = fx.composition(LegacyAdoption::Active);
    let handed = fx.hand_off(&engine, &composition, 1, finished, &hold());
    assert_eq!(handed.state, JobState::Succeeded);
    assert_eq!(
        summary_of(&handed),
        json!({ "status": "adopted", "complete": true, "groups": 1, "gates": 0, "carried_gates": 1, "historical": 0, "left": 0, "left_because": null })
    );
    assert_eq!(fx.legacy_rows(), (2, 2, 1), "the active writer's records and gate, and another project's, are untouched");
    fx.owned_once(&all);
    assert!(fx.protected(finished, &paths[0]) && fx.protected(busy, &paths[1]));

    // A writer that released its row and one that began since: the row is
    // the new one's, so its records and the old ones stay.
    fx.gate(released, LATER, true);
    let refused = fx.hand_off(&engine, &composition, 2, released, &uuid(7));
    assert!(matches!(&refused.state, JobState::Failed(why) if why.starts_with("refused:")), "{:?}", refused.state);
    assert_eq!(summary_of(&refused)["status"], "refused");
    assert_eq!(fx.legacy_rows(), (2, 2, 2));
    fx.sql(&format!("DELETE FROM app_meta WHERE key = '{}'", gate_key(released)));
    let handed = fx.hand_off(&engine, &composition, 3, released, &uuid(7));
    assert_eq!(summary_of(&handed)["groups"], 1);
    // Repeated, it finds nothing.
    let again = fx.hand_off(&engine, &composition, 4, released, &uuid(7));
    assert_eq!((summary_of(&again)["groups"].as_i64(), summary_of(&again)["complete"].as_bool()), (Some(0), Some(true)));
    assert_eq!(fx.legacy_rows(), (1, 1, 1));

    // The interrupted writer of `busy` never handed over: startup does.
    assert_eq!(startup(&fx).groups, 1);
    fx.owned_once(&all);
    assert!(engine.retire().settled());
}

/// A gate row that does not say whether a writer holds it is never taken for
/// a finished one, and a dormant composition takes nothing over.
#[test]
fn an_unreadable_gate_and_a_dormant_composition_take_nothing() {
    let mut fx = Fixture::new();
    let project = fx.project("p");
    let group = fx.group(project, "convert", Some("public-create"), BEFORE);
    fx.published(project, &group, "a.webp");
    fx.sql(&format!("INSERT INTO app_meta (key, value) VALUES ('{}', 'unreadable')", gate_key(project)));
    let engine = engine_over(&fx);
    let before = (fx.legacy_rows(), fx.native_rows());
    let refused = fx.hand_off(&engine, &fx.composition(LegacyAdoption::Active), 1, project, &hold());
    assert_eq!(summary_of(&refused)["status"], "refused");
    fx.sql(&format!("DELETE FROM app_meta WHERE key = '{}'", gate_key(project)));
    let before_dormant = fx.legacy_rows();
    let dormant = fx.hand_off(&engine, &fx.composition(LegacyAdoption::Dormant), 2, project, &hold());
    assert!(matches!(&dormant.state, JobState::Failed(why) if why.contains("leaves the legacy recovery records")), "{:?}", dormant.state);
    assert_eq!((fx.legacy_rows(), fx.native_rows()), (before_dormant, before.1));
    for hold in [json!(""), json!("x".repeat(65)), json!(7), Value::Null] {
        let fields = json!({
            "kind": "recovery", "project": "1", "action": "adopt_legacy", "hold": hold,
            "scope": { "project_id": 1, "directory": "1", "archived": false },
        });
        assert!(job::parse(fields.as_object().unwrap(), "1", &engine).is_err());
    }
    assert!(engine.retire().settled());
}

/// Records left legacy by a rotation belong to the generation before it:
/// adopted afterwards they keep it, so recovery only observes them, while a
/// record written since is the database's own.
#[test]
fn records_left_by_a_rotation_keep_their_source_generation() {
    let mut fx = Fixture::new();
    let project = fx.project("p");
    fx.file(project, &format!("{CONVERT}/{}", staged(3, "0.original")), "original");
    let old = fx.group(project, "convert", None, BEFORE);
    let copy = format!("{CONVERT}/{}", staged(3, "0.original"));
    fx.evidence(
        project,
        &old,
        "staged-original",
        "conversion-restoration-failed",
        &copy,
        (Some("a.png"), Some("a.webp")),
        Some(8),
        Ident::Of(&copy),
        "recovery-critical",
        "present",
    );
    let current = fx.store().generation().to_owned();
    let mut store = fx.store();
    store.write(|w| w.retain_sources("2026-11-25T00:00:00.000Z")).unwrap();
    store.close().unwrap();
    fx.sql(&format!("UPDATE app_meta SET value = '{SOURCE}' WHERE key = 'creation_operation_generation'"));
    let new = fx.group(project, "convert", Some("public-create"), LATER);
    fx.published(project, &new, "b.webp");

    let adoption = startup(&fx);
    assert_eq!((adoption.groups, adoption.historical, adoption.left), (2, 1, 0), "{adoption}");
    let mut store = fx.store();
    assert_eq!(store.generation(), SOURCE);
    let generation = |store: &Store, group: &str| store.operation(&operation_id(group)).unwrap().unwrap().generation;
    assert_eq!((generation(&store, &old), generation(&store, &new)), (current, SOURCE.to_owned()));
    // The verified original of an old record is never restored by itself.
    let reports = pass(&mut store, &fx.scope(project), Access::default());
    assert!(report(&reports, &operation_id(&old)).observed);
    assert_eq!(fx.read(project, "a.png"), None);
    assert_eq!(fx.read(project, &copy).as_deref(), Some("original"));
    store.close().unwrap();
}

/// Where the generation of a record cannot be established, it is left; the
/// boundary covers records dated ahead of the clock, and successive
/// rotations keep each record's own generation.
#[test]
fn an_unestablished_source_generation_leaves_the_record() {
    let lifecycle = |at: &str| format!(r#"{{"version":1,"mode":"restore","phase":"completed","updatedAt":"{at}"}}"#);
    let set = |fx: &Fixture, key: &str, value: &str| {
        fx.conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", [key, value]).unwrap();
    };
    // Restored before Restores recorded source generations.
    let mut fx = Fixture::new();
    let project = fx.project("p");
    fx.group(project, "convert", Some("replace"), BEFORE);
    let since = fx.group(project, "convert", Some("replace"), LATER);
    set(&fx, "images.publication_lifecycle.v1", &lifecycle(FROZEN_AT));
    let adoption = startup(&fx);
    assert_eq!((adoption.groups, adoption.left, adoption.why), (1, 1, Some(Unadoptable::Unattributed)), "{adoption}");
    assert!(fx.store().operation(&operation_id(&since)).unwrap().is_some());

    // What a Restore recorded cannot be read.
    for recorded in ["{}", "[{\"generation\":\"x\",\"until\":\"2026-11-25T00:00:00.000Z\"}]", &" ".repeat(5000)] {
        set(&fx, SOURCES_KEY, recorded);
        let adoption = startup(&fx);
        assert_eq!((adoption.groups, adoption.left, adoption.why), (0, 1, Some(Unadoptable::Unattributed)), "{adoption}");
    }

    // A database with nothing left over records exactly that.
    let empty = Fixture::new();
    let mut store = empty.store();
    store.write(|w| w.retain_sources(FROZEN_AT)).unwrap();
    store.close().unwrap();
    let recorded = |fx: &Fixture| fx.text(&format!("SELECT value FROM app_meta WHERE key = '{SOURCES_KEY}'"));
    assert_eq!(recorded(&empty).as_deref(), Some("[]"));

    // Two rotations, the second over a record dated after its own time.
    let mut fx = Fixture::new();
    let project = fx.project("p");
    let first = fx.store().generation().to_owned();
    let oldest = fx.group(project, "convert", Some("replace"), BEFORE);
    let rotate = |fx: &Fixture, now: &str, to: &str| {
        let mut store = fx.store();
        store.write(|w| w.retain_sources(now)).unwrap();
        store.close().unwrap();
        fx.sql(&format!("UPDATE app_meta SET value = '{to}' WHERE key = 'creation_operation_generation'"));
    };
    rotate(&fx, "2026-11-25T00:00:00.000Z", SOURCE);
    let ahead = fx.group(project, "convert", Some("replace"), LATER);
    rotate(&fx, FROZEN_AT, &"9".repeat(32));
    let adoption = startup(&fx);
    assert_eq!((adoption.groups, adoption.historical, adoption.left), (2, 2, 0), "{adoption}");
    let store = fx.store();
    let generation = |group: &str| store.operation(&operation_id(group)).unwrap().unwrap().generation;
    assert_eq!((generation(&oldest), generation(&ahead)), (first, SOURCE.to_owned()));
}

/// What an adoption holds never grows with the number of records, and stays
/// within its reservation with every value at the bound the legacy schema and
/// the adopted metadata put on it.
#[test]
fn an_adoption_stays_within_its_working_set() {
    let mut fx = Fixture::new();
    let project = fx.project("p");
    let wide = "\u{1D11E}".repeat(1024);
    for _ in 0..40 {
        let group = fx.group(project, "convert", Some("public-create"), BEFORE);
        for _ in 0..4 {
            fx.evidence(
                project,
                &group,
                "originals-copy",
                "conversion-publication-pending",
                &wide,
                (Some(&wide), Some(&wide)),
                Some(9),
                Ident::Foreign,
                "intent",
                "unchecked",
            );
        }
    }
    // Metadata at its bound, escapes included, and one record just beyond it.
    fx.sql(&format!(
        "UPDATE processing_recovery_mutation_groups SET checkpoint_at = '{}' WHERE rowid % 2 = 0",
        "\u{1}".repeat(280)
    ));
    fx.sql(&format!("UPDATE processing_recovery_mutation_groups SET checkpoint_at = '{}' WHERE rowid = 1", "x".repeat(1900)));
    let mut store = fx.store();
    let (share, peak) = measure_charged(|| {
        store.write(|w| adopt_share(w, ROOT_LABEL, Cohort::Quiescent, Position::START, u32::MAX)).unwrap()
    });
    eprintln!("ADOPT {share:?}: Rust peak {peak} of {WORKING_BYTES}");
    let Share::Adopted { adoption, next: None } = share else { panic!("{share:?}") };
    assert_eq!((adoption.groups, adoption.left), (39, 1), "{adoption}");
    assert!(peak <= WORKING_BYTES, "{peak}");
}
