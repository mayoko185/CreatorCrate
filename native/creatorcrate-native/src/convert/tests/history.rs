//! Prompt edits beside what the outgoing Workflow Prompt left: the records an
//! installation that is older than Core may hold, here entirely made up, in
//! projects of their own. Whatever a native edit of the very same image does,
//! is interrupted in or has taken back, the old records are classified, settled
//! and shown exactly as they are without it, and neither recovery touches what
//! is the other's.

use rusqlite::Connection;

use super::super::prompts::EditingPrompts;
use super::prompts::EDITED;
use super::*;
use crate::persistence::legacy::{SOURCES_KEY, Unadoptable};
use crate::recovery::legacy::adoption::{Adoption, adopt_quiescent};
use crate::recovery::projection::{self, Page};

const STAGING: &str = ".creatorcrate-workflow-prompts-staging";
/// The generation of a database that this one was restored over.
const EARLIER: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const BEFORE: &str = "2026-11-20T10:00:00.000Z";
const RESTORED: &str = "2026-11-25T00:00:00.000Z";
const SINCE: &str = "2026-12-01T09:00:00.000Z";
const ORIGINAL: &[u8] = b"the original";

/// What became of the two private copies of one old edit, the edited image and
/// the backup of its original. Each group has one record of either,
/// dispensable and last seen missing, no checkpoint and no gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Copies {
    /// Neither is there any more, which is how these records are usually found.
    Gone,
    /// Both are there after all, and are the files that were recorded.
    Kept,
    /// Other files have their names, and their numbers too, but were made later.
    Others,
    /// Neither is there, and the records are of an earlier generation. Beside
    /// them is a group that no adoption can keep whole.
    Earlier,
}

const PROJECTS: [(i64, Copies); 4] = [(931, Copies::Gone), (932, Copies::Kept), (933, Copies::Others), (934, Copies::Earlier)];

fn group(n: i64) -> String {
    format!("{n:08x}-0000-4000-8000-{n:012x}")
}

fn owner(project: i64) -> String {
    format!("{project:064x}")
}

fn directory(project: i64) -> String {
    format!("{project:06}-old")
}

struct World {
    fx: Fixture,
}

impl World {
    /// Four projects of one database, each with an image and the records of an
    /// outgoing edit of it, adopted as a start of Core adopts them.
    fn new() -> (World, Adoption) {
        let world = World { fx: Fixture::with(4, 4) };
        let conn = world.fx.db.conn();
        let sources = json!([{ "generation": EARLIER, "until": RESTORED }]).to_string();
        conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", [SOURCES_KEY, &sources]).unwrap();
        for (project, copies) in PROJECTS {
            let (directory, root) = (directory(project), world.root(project));
            conn.execute(
                "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (?1, ?2, ?2, 'tbd', 'images', ?2)",
                params![project, directory],
            )
            .unwrap();
            conn.execute("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?1, ?2, 'bound')", params![project, owner(project)]).unwrap();
            std::fs::create_dir_all(root.join(STAGING)).unwrap();
            std::fs::write(root.join(".creatorcrate-owner"), format!("creatorcrate-owner/1 {}\n", owner(project))).unwrap();
            std::fs::write(root.join("a.png"), ORIGINAL).unwrap();
            assert_eq!(world.fx.scan_of(project), (1, 0, 0));
            world.edited_before(&conn, project, copies, project);
            if copies == Copies::Earlier {
                let unadoptable = project + 1_000;
                world.edited_before(&conn, project, Copies::Kept, unadoptable);
                conn.execute("UPDATE processing_recovery_evidence SET retention_reason = X'FF00' WHERE mutation_group_id = ?1", [group(unadoptable)]).unwrap();
            }
        }
        let adoption = world.adopt();
        (world, adoption)
    }

    fn root(&self, project: i64) -> PathBuf {
        self.fx.roots.path.join("projects").join(directory(project))
    }

    /// The records of a finished outgoing edit of `a.png`, as its writer and a
    /// later scan left them.
    fn edited_before(&self, conn: &Connection, project: i64, copies: Copies, n: i64) {
        let at = if copies == Copies::Earlier { BEFORE } else { SINCE };
        let asset: i64 = conn.query_row("SELECT id FROM assets WHERE project_id = ?1", [project], |row| row.get(0)).unwrap();
        conn.execute(
            "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, item_key, created_at, updated_at)
             VALUES (?1, ?2, 'workflow-prompt', ?3, 'asset:' || ?4, ?5, ?5)",
            params![group(n), project, group(n + 10_000), asset, at],
        )
        .unwrap();
        for (at_row, role, suffix) in [(1, "stage-output", "png"), (2, "original-backup", "original")] {
            let copy = format!("{STAGING}/{:016x}.0.{suffix}", n);
            let path = self.root(project).join(&copy);
            let content = format!("{role} {n}");
            let (dev, ino, birth) = if matches!(copies, Copies::Kept | Copies::Others) {
                std::fs::write(&path, &content).unwrap();
                let metadata = std::fs::metadata(&path).unwrap();
                let later = u128::from(copies == Copies::Others);
                (metadata.dev(), metadata.ino(), (birth_of(&path) as u128 + later).to_string())
            } else {
                (2049, 918_273, "1700000000000000000".to_owned())
            };
            conn.execute(
                "INSERT INTO processing_recovery_evidence
                    (evidence_id, project_id, mutation_group_id, asset_id, artifact_role, retention_reason, artifact_path, source_path, destination_path,
                     identity_dev, identity_ino, identity_birthtime_ns, expected_size, expected_sha256, lifecycle, observation, observed_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'manual-scan-artifact-missing', ?6, 'a.png', 'a.png', ?7, ?8, ?9, ?10, ?11, 'dispensable', 'missing', ?12, ?12, ?12)",
                params![
                    group(n + 100_000 * at_row), project, group(n), asset, role, copy, dev.to_string(), ino.to_string(), birth,
                    content.len() as i64, generated::hex(&Sha256::digest(&content)), at
                ],
            )
            .unwrap();
        }
    }

    fn adopt(&self) -> Adoption {
        let mut store = Store::open(&self.fx.db.path).unwrap();
        let (adoption, ended) = adopt_quiescent(&mut store, "projects", &mut || false);
        ended.unwrap();
        store.close().unwrap();
        adoption
    }

    fn page(&self, project: i64) -> Page {
        let store = Store::open(&self.fx.db.path).unwrap();
        let page = projection::project(&store, Some(project), "projects", Default::default(), &[], &Default::default(), None, 1 << 20).unwrap();
        assert!(page.next.is_none());
        store.close().unwrap();
        page
    }

    /// Everything that is told and kept of the old records of `project`: its
    /// view, its records but for when they were written, and the old copies.
    fn old(&self, project: i64) -> Old {
        let page = self.page(project);
        let entries = page.entries.iter().filter(|entry| entry.label.starts_with("legacy-"));
        let conn = self.fx.db.conn();
        let list = |sql: &str| -> Vec<String> {
            conn.prepare(sql).unwrap().query_map([project], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        Old {
            view: entries
                .map(|entry| {
                    let items: Vec<_> = entry.items.iter().map(|item| (item.ordinal, item.effect, &item.path, item.state, item.pending, item.disposable, &item.conditions)).collect();
                    format!(
                        "{} {} {:?} {:?} {:?} {:?} other {} {:?} {:?} {items:?}",
                        entry.operation_id.as_str(), entry.label, entry.origin, entry.phase, entry.outcome, entry.standing, entry.other_generation, entry.conditions, entry.actions
                    )
                })
                .collect(),
            unadopted: page.unadopted_legacy.groups,
            records: list(
                "SELECT operation_id || '|' || origin || '|' || phase || '|' || ifnull(outcome, '-') || '|' || generation
                 FROM native_operations WHERE project_id = ?1 AND origin = 'legacy' ORDER BY operation_id",
            ),
            files: files(&self.root(project).join(STAGING)),
        }
    }

    /// The history each adopted record keeps of what it was, and what stays
    /// with the outgoing tables, as they are to the byte.
    fn kept(&self) -> Vec<String> {
        let conn = self.fx.db.conn();
        let kept = "SELECT legacy FROM native_operations WHERE origin = 'legacy'
             UNION ALL SELECT i.legacy FROM native_operation_items AS i JOIN native_operations AS o USING (operation_id) WHERE o.origin = 'legacy'
             UNION ALL SELECT group_id || quote(checkpoint) || updated_at FROM processing_recovery_mutation_groups
             UNION ALL SELECT evidence_id || quote(retention_reason) || artifact_path || observation || updated_at FROM processing_recovery_evidence ORDER BY 1";
        conn.prepare(kept).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    fn edit(&self, project: i64, watch: Watch) -> (u64, Receiver<Told>) {
        let asset: i64 = self.fx.db.conn().query_row("SELECT id FROM assets WHERE project_id = ?1", [project], |row| row.get(0)).unwrap();
        let specification = json!({
            "scope": { "project_id": project, "directory": directory(project), "archived": false },
            "owner": owner(project),
            "options": { "positive": [{ "type": "append", "text": "x" }], "negative": [] },
            "edits": [{ "asset": asset, "source": "a.png" }],
        });
        self.fx.submit(EditingPrompts::new, &self.fx.editor(), (&specification, "edits"), None, watch)
    }

    fn check(&self, project: i64) -> Value {
        let checked = self.fx.check_of(project, &directory(project));
        assert_eq!(checked.state, JobState::Succeeded, "{project}");
        crate::recovery::job::summary(checked.result.as_ref().unwrap()).unwrap()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Old {
    view: Vec<String>,
    unadopted: u64,
    records: Vec<String>,
    files: Vec<(String, Vec<u8>)>,
}

/// The old records of every project: as they were adopted, after a check, and
/// after another.
fn stages(native: bool) -> ([Vec<Old>; 3], Vec<[u64; 3]>) {
    let (world, adoption) = World::new();
    assert_eq!((adoption.groups, adoption.gates, adoption.historical), (4, 0, 1), "{adoption}");
    assert_eq!((adoption.left, adoption.why), (1, Some(Unadoptable::Malformed)), "{adoption}");
    let kept = world.kept();
    let old = || PROJECTS.map(|(project, _)| world.old(project)).into_iter().collect::<Vec<_>>();
    let public = |project: i64| std::fs::read(world.root(project).join("a.png")).unwrap();
    let adopted = old();
    if native {
        for (project, _) in PROJECTS {
            // Lost with the edited image public and its original in its slot.
            let lost = Watch { at: Some(Box::new(|moment| if moment == Moment::Finished { Action::Lose } else { Action::Continue })), ..Watch::default() };
            let (id, _) = world.edit(project, lost);
            world.fx.settled(id);
            assert_eq!(public(project), EDITED, "{project}");
        }
        let again = world.adopt();
        assert_eq!((again.groups, again.left), (0, 1), "a native edit is nothing to adopt: {again}");
        assert_eq!(old(), adopted, "nor does it show in what was");
    }
    let mut results = Vec::new();
    for (project, _) in PROJECTS {
        let told = world.check(project);
        // The native edit is one more operation that the check settles.
        let number = |name: &str| told[name].as_u64().unwrap();
        assert_eq!(told["entries"]["settled"], u64::from(native), "{project}: {told}");
        results.push([number("operations") - u64::from(native), number("observed"), number("settled") - u64::from(native)]);
        assert_eq!(public(project), ORIGINAL, "{project}: the native edit is taken back, whatever the old one is");
        let pending = format!("SELECT count(*) FROM native_operations WHERE project_id = {project} AND origin = 'native' AND phase <> 'settled'");
        assert_eq!(world.fx.count(&pending), 0, "{project}");
    }
    let checked = old();
    if native {
        for (project, _) in PROJECTS {
            let (id, receiver) = world.edit(project, Watch::default());
            world.fx.succeeded(id, &receiver);
            assert_eq!(public(project), EDITED, "{project}: what is left of the old edit holds up no new one");
            assert_eq!(world.fx.scan_of(project), (0, 0, 0), "{project}");
        }
        assert_eq!(old(), checked);
    }
    for (project, _) in PROJECTS {
        world.check(project);
        assert_eq!(public(project) == EDITED, native, "{project}: no old record takes a new edit back");
    }
    assert_eq!(world.kept(), kept, "what was recorded is history, and stays as it was recorded");
    wait_until("every reservation is given back", || {
        Resource::ALL.into_iter().all(|resource| world.fx.engine.resources().in_use(resource) == Need::default())
    });
    ([adopted, checked, old()], results)
}

/// The records of four old edits come to the same with native edits of the same
/// images beside them as without: one whose copies are gone is settled by one
/// check, as is one whose copies are proven its own, which are removed, and one
/// whose names other files have, which are kept; one of an earlier generation is
/// observed alone and decided by nobody but the user; and what could not be
/// adopted is counted and left.
#[test]
fn old_prompt_edits_come_to_the_same_beside_native_ones() {
    let [alone, beside] = thread::scope(|scope| [false, true].map(|native| scope.spawn(move || stages(native))).map(|stage| stage.join().unwrap()));
    assert_eq!(alone.1, beside.1, "the results of the checks");
    for (stage, (alone, beside)) in alone.0.iter().zip(&beside.0).enumerate() {
        assert_eq!(alone, beside, "stage {stage}");
    }
    let [adopted, checked, last] = alone.0;
    for old in &adopted {
        assert_eq!((old.view.len(), old.records.len()), (1, 1), "{old:?}");
        assert!(old.view[0].contains("legacy-workflow-prompt Legacy Attention"), "{old:?}");
    }
    assert_eq!(adopted.iter().map(|old| old.unadopted).collect::<Vec<_>>(), [0, 0, 0, 1]);
    assert_eq!(checked, last, "a settled record is never taken up again");
    assert_eq!(alone.1, [[1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 0]], "operations, observed and settled");
    let settled = |outcome: &str| (format!("settled|{outcome}|{GENERATION}"), format!("Settled Some(\"{outcome}\") Resolved other false [] [Acknowledge]"));
    let expected = [
        (settled("legacy_resolved"), 0),
        (settled("legacy_resolved"), 0),
        (settled("legacy_resolved_with_residue"), 2),
        ((format!("attention|-|{EARLIER}"), "Attention None Active other true [] [CheckAgain, Keep]".to_owned()), 2),
    ];
    for ((old, ((record, view), files)), (project, copies)) in last.iter().zip(expected).zip(PROJECTS) {
        assert_eq!(old.records, [format!("{}|legacy|{record}", group(project).replace('-', ""))], "{copies:?}");
        assert!(old.view[0].contains(&view), "{old:?}");
        assert!(old.view[0].contains("\"a.png\", NotApplied, false"), "nothing of it protects the image: {old:?}");
        // What stays of the last are the copies that the group beside it names.
        let named = if copies == Copies::Earlier { project + 1_000 } else { project };
        assert_eq!(old.files.len(), files, "{copies:?}");
        assert!(old.files.iter().all(|(name, _)| name.starts_with(&format!("{named:016x}.0."))), "{old:?}");
    }
}
