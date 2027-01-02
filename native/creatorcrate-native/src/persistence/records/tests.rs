use rusqlite::Connection;

use super::super::tests::{GENERATION, application_database};
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::Store;
use crate::persistence::legacy::GATE_PREFIX;
use crate::persistence::records::UnadoptedLegacy;

#[test]
fn what_nothing_has_taken_over_is_told_of_its_project_alone() {
    let scratch = Scratch::new();
    let path = application_database(&scratch, "groups.db", Some(include_str!("../../../schema/effects.sql")));
    let conn = Connection::open(&path).unwrap();
    let store = Store::open_expecting(&path, GENERATION).unwrap();
    let told = |project| store.unadopted_legacy(project).unwrap();
    let counted = |project| told(project).groups;
    assert_eq!((counted(Some(5)), counted(None)), (0, 0));

    conn.execute_batch(
        "INSERT INTO projects (id, title, slug, status, project_type) VALUES (5, 'p', 'p', 'tbd', 'images'), (6, 'q', 'q', 'tbd', 'images');
         INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, created_at, updated_at) VALUES
             ('a', 5, 'convert', 'r', '2026-11-20T10:00:00.000Z', '2026-11-20T10:00:00.000Z'),
             ('b', 5, 'archive', 'r', 'no time', 'no time'),
             ('c', 5, 'watermark', 's', '2099-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z'),
             ('d', 6, 'convert', 'r', '2026-11-20T10:00:00.000Z', '2026-11-20T10:00:00.000Z');",
    )
    .unwrap();
    assert_eq!((counted(Some(5)), counted(Some(6)), counted(Some(7)), counted(None)), (3, 1, 0, 0));
    conn.execute("DELETE FROM processing_recovery_mutation_groups WHERE group_id = 'a'", []).unwrap();
    assert_eq!((counted(Some(5)), counted(Some(6))), (2, 1));

    conn.execute_batch(
        "INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path, lifecycle, created_at, updated_at) VALUES
             ('e', 5, 'b', 'archive-stage', 'pending', 'x', 'intent', '2026-11-20T10:00:00.000Z', '2026-11-20T10:00:00.000Z'),
             ('f', 5, 'c', 'archive-stage', 'pending', 'y', 'intent', '2026-11-20T10:00:00.000Z', '2026-11-20T10:00:00.000Z');",
    )
    .unwrap();
    assert_eq!(told(Some(5)), UnadoptedLegacy { groups: 2, files: 2, gated: false });
    // A gate closes its own project, whatever it says and with no group beside
    // it, and a project whose number only begins alike is another.
    conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, 'unreadable')", [format!("{GATE_PREFIX}7")]).unwrap();
    assert_eq!(told(Some(7)), UnadoptedLegacy { groups: 0, files: 0, gated: true });
    assert!([Some(5), Some(70), None].into_iter().all(|project| !told(project).gated));
}
