//! Adoption and cleanup end to end: real files, the application's own schema, a
//! real engine and its write owner.

use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::{OptionalExtension as _, params};
use serde_json::{Value, json};

use super::background::tests::run;
use super::entry::{self, Entry, Returned, Unmoved};
use super::manifest::{self, Kind};
use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, Limits};
use crate::persistence::Store;
use crate::persistence::creation::tests::Db;
use crate::persistence::ownership::Lifecycle;
use crate::persistence::tests::GENERATION;
use crate::recovery::job::Composition;

pub(crate) struct Fixture {
    pub(super) db: Db,
    pub(super) roots: Scratch,
    pub(super) composition: Arc<Composition>,
    pub(super) engine: Arc<Engine>,
}

pub(super) fn token(n: i64) -> String {
    format!("{n:064x}")
}

pub(super) fn marker_text(token: &str) -> String {
    format!("creatorcrate-owner/1 {token}\n")
}

impl Fixture {
    pub(super) fn new() -> Fixture {
        let db = Db::new();
        db.conn().execute_batch("DELETE FROM projects").unwrap();
        let roots = Scratch::new();
        let restoration = Arc::new(crate::restore::Authority::new(&db.path, None));
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects")
            .unwrap()
            .with_restoration(Arc::clone(&restoration));
        let engine = Arc::new(Engine::new(Limits { execution_threads: 4, waiting_jobs: 32, ..Limits::qualification_of_projects() }).unwrap());
        engine.start_writer_with(Store::open_expecting(&db.path, GENERATION).unwrap()).unwrap();
        restoration.attach_engine(&engine);
        Fixture { db, roots, composition: Arc::new(composition), engine }
    }

    pub(super) fn path(&self, id: i64) -> PathBuf {
        self.roots.path.join("projects").join(format!("{id:06}-p{id}"))
    }

    /// A project older than the marker, with its directory.
    pub(super) fn project(&self, id: i64) -> PathBuf {
        self.db
            .conn()
            .execute(
                "INSERT INTO projects (id, title, slug, status, project_type, project_dir, description, notes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'tbd', 'images', ?4, 'About \"it\"', '', '2025-01-02 03:04:05', '2025-02-03 04:05:06')",
                params![id, format!("Project {id}"), format!("p{id}"), format!("{id:06}-p{id}")],
            )
            .unwrap();
        std::fs::create_dir(self.path(id)).unwrap();
        self.path(id)
    }

    pub(super) fn own(&self, id: i64, token: &str, state: &str) {
        let sql = "INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?1, ?2, ?3)";
        self.db.conn().execute(sql, params![id, token, state]).unwrap();
    }

    /// A project that is bound, with its marker.
    pub(super) fn bound(&self, id: i64) -> PathBuf {
        let path = self.project(id);
        self.own(id, &token(id), "bound");
        std::fs::write(path.join(".creatorcrate-owner"), marker_text(&token(id))).unwrap();
        path
    }

    pub(super) fn sql(&self, sql: &str) {
        self.db.conn().execute_batch(sql).unwrap();
    }

    pub(super) fn row(&self, id: i64) -> Option<(String, String)> {
        let sql = "SELECT token, state FROM project_directory_ownership WHERE project_id = ?1";
        self.db.conn().query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?))).optional().unwrap()
    }

    pub(super) fn marker(&self, id: i64) -> Option<String> {
        std::fs::read_to_string(self.path(id).join(".creatorcrate-owner")).ok()
    }

    pub(super) fn meta(&self, key: &str) -> Option<Value> {
        let text: Option<String> = self.db.conn().query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |row| row.get(0)).optional().unwrap();
        text.map(|text| serde_json::from_str(&text).unwrap())
    }

    /// \`status reason[,reason]\` of what \`of\` has left to tell of a project.
    pub(super) fn left(&self, of: Lifecycle, id: i64) -> Option<String> {
        let told = self.meta(&format!("{}.project.{id}", of.key()))?;
        assert_eq!((&told["version"], told["updatedAt"].is_string()), (&json!(1), true));
        let reasons = told["reason"].as_str().map(str::to_owned).unwrap_or_else(|| {
            told["reasons"].as_array().unwrap().iter().map(|reason| reason.as_str().unwrap()).collect::<Vec<_>>().join(",")
        });
        Some(format!("{} {reasons}", told["status"].as_str().unwrap()))
    }

    pub(super) fn events(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn.prepare("SELECT level || ' ' || event || ' ' || coalesce(project_id, '-') FROM application_logs ORDER BY id").unwrap();
        let events = statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        events
    }

    /// What the old writer wrote for the project as it is recorded.
    pub(super) fn manifest(&self, id: i64) -> Value {
        let facts = Store::open_reader(&self.db.path, GENERATION).unwrap().manifest_facts(id).unwrap().unwrap();
        let iso = |text: Option<String>| text.map(|text| format!("{}.000Z", text.replace(' ', "T")));
        json!({
            "schemaVersion": 3, "id": id, "title": facts.title, "slug": facts.slug, "description": facts.description, "notes": facts.notes,
            "tags": [], "createdAt": iso(facts.created_at), "updatedAt": iso(facts.updated_at), "patreonUrl": facts.link, "thumbnail": null,
            "assetCategories": facts.categories.iter().map(|category| json!({
                "displayName": category.name, "directorySlug": category.slug, "displayOrder": category.order, "enabled": category.enabled,
            })).collect::<Vec<_>>(),
        })
    }

    pub(super) fn write(&self, id: i64, name: &str, content: impl ToString) {
        std::fs::write(self.path(id).join(name), content.to_string()).unwrap();
    }

    pub(super) fn names(&self, id: i64) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(self.path(id)).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }
}

/// Puts something at a path of a project's directory.
type Prepare = fn(&Fixture, i64);

const ADOPTION: Lifecycle = Lifecycle::Adoption;
const CLEANUP: Lifecycle = Lifecycle::Cleanup;

#[test]
fn a_project_its_manifest_names_is_bound_to_a_new_marker_of_the_exact_format() {
    let fx = Fixture::new();
    let path = fx.project(3);
    // Everything but the id is stale, which proves nothing either way.
    fx.write(3, "project.json", json!({ "schemaVersion": 3, "id": 3, "slug": "old", "title": 9, "assetCategories": [], "more": true }));
    let manifest = std::fs::read(path.join("project.json")).unwrap();
    assert_eq!(run(&fx, ADOPTION, true), "whole");
    let (token, state) = fx.row(3).unwrap();
    assert_eq!(state, "bound");
    assert!(token.len() == 64 && token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{token}");
    assert_eq!(fx.marker(3).unwrap(), marker_text(&token));
    assert_eq!(fx.marker(3).unwrap().len(), 86);
    assert_eq!(std::fs::metadata(path.join(".creatorcrate-owner")).unwrap().permissions().mode() & 0o777 & !0o644, 0);
    assert_eq!(std::fs::read(path.join("project.json")).unwrap(), manifest, "it is not rewritten");
    assert_eq!(fx.db.text("SELECT title FROM projects WHERE id = 3").unwrap(), "Project 3", "nor imported");
    assert_eq!(fx.left(ADOPTION, 3), None);
    assert_eq!(fx.events(), ["info projects.ownership.adopted 3", "info projects.ownership.adoption_pass_completed -"]);
    let record = fx.meta(ADOPTION.key()).unwrap();
    assert_eq!((&record["phase"], &record["cursor"], &record["upperBound"]), (&json!("completed"), &json!(3), &json!(3)));
    assert_eq!(record["counts"], json!({ "bound": 0, "adopted": 1, "completed": 0, "notRequired": 0, "retryable": 0, "recoveryRequired": 0 }));
}

/// Every state a project can be found in without being adopted: what is told
/// of it, and that neither its row nor its files change.
#[test]
fn what_does_not_prove_whose_a_directory_is_stays_untouched() {
    let named = |id: i64| json!({ "schemaVersion": 3, "id": id, "slug": "s", "assetCategories": [] });
    let cases: &[(&str, Prepare)] = &[
        ("recovery-required manifest-missing", |_, _| {}),
        ("recovery-required manifest-malformed", |fx, id| fx.write(id, "project.json", "{")),
        ("recovery-required manifest-malformed", |fx, id| fx.write(id, "project.json", "x".repeat(manifest::LIMIT + 1))),
        ("recovery-required manifest-malformed", |fx, id| {
            fx.write(id, "project.json", json!({ "schemaVersion": 3, "id": id, "slug": "s", "assetCategories": [], "status": "tbd" }))
        }),
        ("recovery-required manifest-unsupported", |fx, id| fx.write(id, "project.json", json!({ "schemaVersion": 2, "id": id }))),
        ("recovery-required manifest-unsafe", |fx, id| symlink("elsewhere", fx.path(id).join("project.json")).unwrap()),
        ("recovery-required manifest-unsafe", |fx, id| std::fs::create_dir(fx.path(id).join("project.json")).unwrap()),
        ("recovery-required marker-malformed", |fx, id| fx.write(id, ".creatorcrate-owner", marker_text(&token(id)).to_uppercase())),
        ("recovery-required marker-malformed", |fx, id| fx.write(id, ".creatorcrate-owner", format!("{}\n", marker_text(&token(id))))),
        ("recovery-required marker-malformed", |fx, id| fx.write(id, ".creatorcrate-owner", "x".repeat(4096))),
        ("recovery-required marker-unsafe", |fx, id| symlink("nowhere", fx.path(id).join(".creatorcrate-owner")).unwrap()),
        ("recovery-required pending-marker-mismatch", |fx, id| {
            fx.own(id, &token(id), "pending");
            fx.write(id, ".creatorcrate-owner", marker_text(&token(9_000)));
        }),
        ("recovery-required pending-marker-malformed", |fx, id| {
            fx.own(id, &token(id), "pending");
            fx.write(id, ".creatorcrate-owner", "creatorcrate-owner/1 00");
        }),
        ("recovery-required manifest-missing", |fx, id| fx.own(id, &token(id), "pending")),
        ("recovery-required bound-marker-missing", |fx, id| fx.own(id, &token(id), "bound")),
        ("recovery-required bound-marker-mismatch", |fx, id| {
            fx.own(id, &token(id), "bound");
            fx.write(id, ".creatorcrate-owner", marker_text(&token(9_001)));
        }),
        ("recovery-required project-directory-unsafe", |fx, id| {
            std::fs::rename(fx.path(id), fx.path(id).with_extension("real")).unwrap();
            symlink(fx.path(id).with_extension("real"), fx.path(id)).unwrap();
        }),
        ("recovery-required project-directory-invalid", |fx, id| {
            fx.sql(&format!("UPDATE projects SET project_dir = 'nested/{id:06}-p{id}' WHERE id = {id}"))
        }),
        ("recovery-required project-directory-invalid", |fx, id| fx.sql(&format!("UPDATE projects SET project_dir = '000999-p' WHERE id = {id}"))),
        ("recovery-required binding-without-directory", |fx, id| {
            fx.own(id, &token(id), "bound");
            fx.sql(&format!("UPDATE projects SET project_dir = NULL WHERE id = {id}"));
        }),
        ("retryable project-directory-missing", |fx, id| std::fs::rename(fx.path(id), fx.path(id).with_extension("gone")).unwrap()),
    ];
    let fx = Fixture::new();
    let mut before = Vec::new();
    for (id, (_, prepare)) in (1..).zip(cases) {
        fx.project(id);
        prepare(&fx, id);
        before.push(fx.row(id));
    }
    let another = cases.len() as i64 + 1;
    fx.project(another);
    fx.write(another, "project.json", named(another + 1));
    // The marker of a project that is bound, found in another's directory.
    let taken = another + 1;
    fx.project(taken);
    fx.write(taken, "project.json", named(taken));
    fx.bound(taken + 1);
    fx.write(taken, ".creatorcrate-owner", marker_text(&token(taken + 1)));

    assert_eq!(run(&fx, ADOPTION, true), "whole, again");
    for (index, (expected, _)) in cases.iter().enumerate() {
        let id = index as i64 + 1;
        assert_eq!(fx.left(ADOPTION, id).as_deref(), Some(*expected), "case {id}");
        assert_eq!(fx.row(id), before[index], "case {id}");
    }
    assert_eq!(fx.left(ADOPTION, another).unwrap(), "recovery-required manifest-project-mismatch");
    assert_eq!(fx.left(ADOPTION, taken).unwrap(), "recovery-required marker-token-in-use");
    assert_eq!((fx.row(taken), fx.marker(taken).unwrap()), (None, marker_text(&token(taken + 1))));
    assert_eq!(fx.names(1), [] as [&str; 0]);
    let counts = &fx.meta(ADOPTION.key()).unwrap()["counts"];
    assert_eq!((counts["recoveryRequired"].as_i64(), counts["retryable"].as_i64(), counts["bound"].as_i64()), (Some(another), Some(1), Some(1)));
    assert!(crate::persistence::ownership::tests::adopted(&fx.db.path), "they do not keep the pass from being done");
}

/// Each state an interruption leaves is completed, and an existing marker is
/// taken over, never replaced.
#[test]
fn an_interrupted_binding_is_completed_and_an_existing_marker_is_kept() {
    let fx = Fixture::new();
    let named = |id: i64| json!({ "schemaVersion": 3, "id": id, "slug": "s", "assetCategories": [] });
    // Before the marker: only with the proof again.
    fx.project(1);
    fx.own(1, &token(1), "pending");
    fx.write(1, "project.json", named(1));
    // After it: no manifest is needed.
    fx.project(2);
    fx.own(2, &token(2), "pending");
    fx.write(2, ".creatorcrate-owner", marker_text(&token(2)));
    // A marker newer than the database.
    fx.project(3);
    fx.write(3, "project.json", named(3));
    fx.write(3, ".creatorcrate-owner", marker_text(&token(77)));
    fx.bound(4);
    fx.sql("INSERT INTO projects (id, title, slug, status, project_type) VALUES (5, 'only recorded', 'five', 'tbd', 'images')");
    fx.sql("UPDATE projects SET status = 'archived', archived_at = '2025-03-03 00:00:00' WHERE id = 1");
    assert_eq!(run(&fx, ADOPTION, true), "whole");
    for (id, expected) in [(1, token(1)), (2, token(2)), (3, token(77)), (4, token(4))] {
        assert_eq!(fx.row(id), Some((expected.clone(), "bound".to_owned())), "{id}");
        assert_eq!(fx.marker(id), Some(marker_text(&expected)), "{id}");
        assert_eq!(fx.left(ADOPTION, id), None);
    }
    assert_eq!(fx.row(5), None);
    let counts = json!({ "bound": 1, "adopted": 1, "completed": 2, "notRequired": 1, "retryable": 0, "recoveryRequired": 0 });
    assert_eq!(fx.meta(ADOPTION.key()).unwrap()["counts"], counts);
    // Repeated, nothing is left to do and nothing is looked at.
    let before = fx.events();
    assert_eq!(run(&fx, ADOPTION, false), "whole");
    assert_eq!(fx.events(), before);
}

/// The pass goes on where an earlier process, of whichever version, left it.
#[test]
fn a_pass_goes_on_from_its_record_and_begins_again_without_a_trustworthy_one() {
    let fx = Fixture::new();
    for id in 1..=4 {
        fx.project(id);
    }
    let counts = r#"{"bound":2,"adopted":0,"completed":0,"notRequired":0,"retryable":0,"recoveryRequired":0}"#;
    let store = |record: &str| fx.db.conn().execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", params![ADOPTION.key(), record]).unwrap();
    store(&format!(r#"{{"version":1,"phase":"running","cursor":2,"upperBound":3,"counts":{counts},"updatedAt":"2026-01-01T00:00:00.000Z"}}"#));
    assert_eq!(run(&fx, ADOPTION, true), "whole");
    assert_eq!((fx.left(ADOPTION, 1), fx.left(ADOPTION, 2), fx.left(ADOPTION, 4)), (None, None, None), "done before, or made later");
    assert_eq!(fx.left(ADOPTION, 3).unwrap(), "recovery-required manifest-missing");
    let record = fx.meta(ADOPTION.key()).unwrap();
    assert_eq!((&record["counts"]["bound"], &record["counts"]["recoveryRequired"]), (&json!(2), &json!(1)));
    for untrusted in ["{", "null", &format!(r#"{{"version":1,"phase":"running","cursor":9,"upperBound":3,"counts":{counts}}}"#), r#"{"version":1,"phase":"done"}"#] {
        store(untrusted);
        assert!(!crate::persistence::ownership::tests::adopted(&fx.db.path), "{untrusted}");
        assert_eq!(run(&fx, ADOPTION, true), "whole");
        assert_eq!(fx.meta(ADOPTION.key()).unwrap()["upperBound"], 4, "{untrusted}");
    }
}

// ─── Cleanup ───────────────────────────────────────────────────────

fn adopted(fx: &Fixture) {
    assert!(run(fx, ADOPTION, true).starts_with("whole"));
}

#[test]
fn only_a_manifest_that_says_exactly_what_is_recorded_is_removed() {
    let fx = Fixture::new();
    let duplicate = |fx: &Fixture, id: i64, change: &dyn Fn(&mut Value)| {
        let mut manifest = fx.manifest(id);
        change(&mut manifest);
        fx.write(id, "project.json", manifest);
    };
    type Change = (&'static str, fn(&mut Value));
    let cases: &[Change] = &[
        ("", |_| {}),
        ("", |m| m["updatedAt"] = "2025-02-03T04:05:05.999Z".into()),
        ("", |m| m["schemaVersion"] = 3.0.into()),
        ("retained manifest-divergent", |m| m["updatedAt"] = "2025-02-03T04:05:07.000Z".into()),
        ("retained manifest-divergent", |m| m["updatedAt"] = "2025-02-03T04:05:05Z".into()),
        ("retained manifest-divergent", |m| m["updatedAt"] = "2024-02-30T04:05:05.000Z".into()),
        ("retained manifest-divergent", |m| m["title"] = "Another".into()),
        ("retained manifest-divergent", |m| m["description"] = "".into()),
        ("retained manifest-divergent", |m| m["notes"] = Value::Null),
        ("retained manifest-divergent", |m| m["tags"] = json!(["a"])),
        ("retained manifest-divergent", |m| m["thumbnail"] = "a.png".into()),
        ("retained manifest-divergent", |m| m["patreonUrl"] = "https://example.com".into()),
        ("retained manifest-divergent", |m| m["extra"] = 1.into()),
        ("retained manifest-divergent", |m| drop(m.as_object_mut().unwrap().remove("notes"))),
        ("retained manifest-divergent", |m| m["assetCategories"][0]["enabled"] = false.into()),
        ("retained manifest-divergent", |m| m["assetCategories"][1]["displayName"] = "Drafts".into()),
        ("retained manifest-divergent", |m| drop(m["assetCategories"].as_array_mut().unwrap().pop())),
        ("retained manifest-malformed", |m| m["assetCategories"][1]["displayOrder"] = 0.into()),
        ("retained manifest-malformed", |m| m["assetCategories"][1]["directorySlug"] = "Art".into()),
        ("retained manifest-malformed", |m| m["status"] = "tbd".into()),
        ("retained manifest-malformed", |m| m["id"] = 1.5.into()),
        ("retained manifest-unsupported", |m| m["schemaVersion"] = 2.into()),
        ("retained manifest-project-mismatch", |m| m["id"] = 999.into()),
    ];
    for (id, (_, change)) in (1..).zip(cases) {
        fx.bound(id);
        fx.sql(&format!(
            "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
             VALUES ({id}, 'Sketches', 'sketches', 1, 0), ({id}, 'Art', 'art', 0, 1)"
        ));
        duplicate(&fx, id, change);
    }
    adopted(&fx);
    let before: Vec<Vec<u8>> = (1..).zip(cases).map(|(id, _)| std::fs::read(fx.path(id).join("project.json")).unwrap()).collect();
    assert_eq!(run(&fx, CLEANUP, false), "whole");
    for (index, (expected, _)) in cases.iter().enumerate() {
        let id = index as i64 + 1;
        assert_eq!(fx.left(CLEANUP, id).unwrap_or_default(), *expected, "case {id}");
        let now = std::fs::read(fx.path(id).join("project.json")).ok();
        assert_eq!(now.as_ref(), (!expected.is_empty()).then_some(&before[index]), "case {id}");
        assert_eq!(fx.names(id).len(), if expected.is_empty() { 1 } else { 2 }, "case {id}: nothing is left aside");
    }
    let record = fx.meta(CLEANUP.key()).unwrap();
    assert_eq!(record["counts"], json!({ "removed": 3, "tempRemoved": 0, "noManifest": 0, "notRequired": 0 }));
    let context: Value = serde_json::from_str(
        &fx.db.text("SELECT context_json FROM application_logs WHERE event = 'projects.legacy_manifest.cleanup_pass_completed'").unwrap(),
    )
    .unwrap();
    assert_eq!(context["current"], json!({ "retryable": 0, "ownershipNotReady": 0, "retainedDivergent": 14, "retainedInvalid": 6, "retainedUnsafe": 0 }));
    // What is kept for good is not looked at again.
    let before = fx.events();
    assert_eq!(run(&fx, CLEANUP, false), "whole");
    assert_eq!(fx.events(), before);
}

#[test]
fn cleanup_knows_three_names_and_follows_no_link() {
    let fx = Fixture::new();
    let path = fx.bound(1);
    let duplicate = fx.manifest(1);
    let quarantine = format!(".project.json.cleanup-mabc-{}", "0a".repeat(9));
    for name in ["project.json", ".0123456789ab.project.json.tmp", &quarantine, "project.json.bak", ".0123456789AB.project.json.tmp", "Project.json"] {
        fx.write(1, name, &duplicate);
    }
    std::fs::create_dir(path.join("art")).unwrap();
    fx.write(1, "art/project.json", &duplicate);
    fx.bound(2);
    std::fs::write(fx.roots.path.join("outside.json"), fx.manifest(2).to_string()).unwrap();
    symlink(fx.roots.path.join("outside.json"), fx.path(2).join("project.json")).unwrap();
    fx.bound(3);
    std::fs::create_dir(fx.path(3).join("project.json")).unwrap();
    fx.bound(4);
    adopted(&fx);
    assert_eq!(run(&fx, CLEANUP, false), "whole");
    assert_eq!(fx.names(1), [".0123456789AB.project.json.tmp", ".creatorcrate-owner", "Project.json", "art", "project.json.bak"]);
    assert!(path.join("art/project.json").exists());
    assert_eq!((fx.left(CLEANUP, 1), fx.left(CLEANUP, 4)), (None, None));
    for id in [2, 3] {
        assert_eq!(fx.left(CLEANUP, id).unwrap(), "retained manifest-unsafe");
    }
    assert!(fx.roots.path.join("outside.json").exists());
    assert_eq!(fx.meta(CLEANUP.key()).unwrap()["counts"], json!({ "removed": 1, "tempRemoved": 2, "noManifest": 1, "notRequired": 0 }));
}

#[test]
fn cleanup_waits_for_adoption_and_for_each_projects_ownership() {
    let fx = Fixture::new();
    for id in 1..=6 {
        fx.bound(id);
        fx.write(id, "project.json", fx.manifest(id));
    }
    assert_eq!(run(&fx, CLEANUP, true), "deferred", "adoption has not looked at them");
    assert!((1..=6).all(|id| fx.names(id).len() == 2));
    adopted(&fx);
    fx.sql("UPDATE project_directory_ownership SET state = 'pending' WHERE project_id = 1; DELETE FROM project_directory_ownership WHERE project_id = 2");
    fx.write(3, ".creatorcrate-owner", marker_text(&token(8_000)));
    std::fs::remove_file(fx.path(4).join(".creatorcrate-owner")).unwrap();
    fx.sql("INSERT INTO app_meta (key, value) VALUES ('project_ownership.adoption.v1.project.5', '{}')");
    std::fs::rename(fx.path(6), fx.path(6).with_extension("away")).unwrap();
    assert_eq!(run(&fx, CLEANUP, false), "whole, again");
    let expected = ["pending", "unbound", "marker-mismatch", "marker-missing", "ownership-retryable"];
    for (id, reason) in (1..).zip(expected) {
        assert_eq!(fx.left(CLEANUP, id).unwrap(), format!("ownership-not-ready {reason}"));
        assert!(fx.path(id).join("project.json").exists(), "{id}");
    }
    assert_eq!(fx.left(CLEANUP, 6).unwrap(), "retryable project-directory-missing");
    // Once it is established each is looked at again.
    fx.sql("UPDATE project_directory_ownership SET state = 'bound'");
    std::fs::rename(fx.path(6).with_extension("away"), fx.path(6)).unwrap();
    assert_eq!(run(&fx, CLEANUP, false), "whole, again");
    assert_eq!((fx.left(CLEANUP, 1), fx.left(CLEANUP, 6)), (None, None));
    assert_eq!((fx.names(1).len(), fx.names(6).len()), (1, 1));
    assert_eq!(fx.meta(CLEANUP.key()).unwrap()["counts"]["removed"], 2);
}

/// Nothing else has the project.
const FREE: cleanup::Claims<'static> = cleanup::Claims { take: &|_| true, give_up: &|| () };

/// A manifest is removed only under a claim of the project's files, which is
/// given up again whatever came of it.
#[test]
fn a_manifest_goes_only_while_nothing_else_has_the_projects_files() {
    let fx = Fixture::new();
    fx.bound(1);
    fx.write(1, "project.json", fx.manifest(1));
    adopted(&fx);
    let engaged = fx.engine.clone();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (started, running) = std::sync::mpsc::channel();
    let composition = Arc::clone(&fx.composition);
    let body = crate::jobs::Work::Test(Box::new(move |execution| {
        started.send(crate::projects::Whole::engage(execution, &composition, 1, "000001-p1")).unwrap();
        let _ = wait.recv();
        Ok(())
    }));
    let job = engaged.submit(1, "elsewhere", body).unwrap().id;
    assert!(running.recv().unwrap());
    assert_eq!(run(&fx, CLEANUP, true), "whole, again");
    assert_eq!((fx.left(CLEANUP, 1).as_deref(), fx.names(1).len()), (Some("retryable project-busy"), 2));
    drop(release);
    crate::category::tests::terminal(&fx.engine, job);
    assert_eq!(run(&fx, CLEANUP, false), "whole");
    assert_eq!((fx.left(CLEANUP, 1), fx.names(1)), (None, vec![".creatorcrate-owner".to_owned()]));

    // The claim is asked for with nothing left to judge but the last reading.
    let (taken, given) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
    fx.bound(2);
    fx.write(2, "project.json", "{}");
    let read = || {
        let store = Store::open_reader(&fx.db.path, GENERATION).unwrap();
        let subject = store.ownership_subject(2)?.unwrap();
        Ok(Some(cleanup::Recorded { subject, facts: store.manifest_facts(2)?.unwrap() }))
    };
    let claims = cleanup::Claims {
        take: &|_| {
            taken.set(taken.get() + 1);
            true
        },
        give_up: &|| given.set(given.get() + 1),
    };
    let recorded = read().unwrap().unwrap();
    cleanup::clean(fx.composition.projects(), &recorded, &mut { read }, &claims).unwrap();
    assert_eq!((taken.get(), given.get()), (0, 0), "a divergent one is judged without it");
    fx.write(2, "project.json", fx.manifest(2));
    assert_eq!(cleanup::clean(fx.composition.projects(), &recorded, &mut { read }, &claims).unwrap().removed, 1);
    assert_eq!((taken.get(), given.get()), (1, 1));
}

/// What a project records is read again before its manifest is removed.
#[test]
fn a_project_changed_since_it_was_read_keeps_its_manifest() {
    let fx = Fixture::new();
    fx.bound(1);
    fx.write(1, "project.json", fx.manifest(1));
    adopted(&fx);
    let read = || {
        let store = Store::open_reader(&fx.db.path, GENERATION).unwrap();
        let subject = store.ownership_subject(1)?.unwrap();
        Ok(Some(cleanup::Recorded { subject, facts: store.manifest_facts(1)?.unwrap() }))
    };
    let recorded = read().unwrap().unwrap();
    for (change, expected) in [
        ("UPDATE projects SET title = 'Renamed'", "retryable state-changed"),
        ("UPDATE projects SET title = 'Project 1'; UPDATE project_directory_ownership SET state = 'pending'", "ownership-not-ready pending"),
    ] {
        fx.sql(change);
        let cleaned = cleanup::clean(fx.composition.projects(), &recorded, &mut { read }, &FREE).unwrap();
        let left = cleaned.unresolved.unwrap();
        assert_eq!(format!("{} {}", left.status, left.reason()), expected);
        assert_eq!(fx.names(1), [".creatorcrate-owner", "project.json"]);
    }
    fx.sql("UPDATE project_directory_ownership SET state = 'bound'");
    let cleaned = cleanup::clean(fx.composition.projects(), &recorded, &mut { read }, &FREE).unwrap();
    assert_eq!((cleaned.removed, cleaned.unresolved), (1, None));
}

// ─── One entry ─────────────────────────────────────────────────────

fn seen(directory: &ContainedRoot, name: &str) -> entry::Evidence {
    match entry::inspect(directory.dir(), name, 64) {
        Entry::File(_, evidence) => evidence,
        other => panic!("{name}: {other:?}"),
    }
}

#[test]
fn an_entry_that_is_not_the_one_seen_goes_back_and_never_over_another() {
    let scratch = Scratch::new();
    let path = scratch.subdir("d");
    let root = ContainedRoot::open_ambient(&path).unwrap();
    let names = || {
        let mut names: Vec<_> = std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    std::fs::write(path.join("a"), "one").unwrap();
    let evidence = seen(&root, "a");
    // Replaced since.
    std::fs::remove_file(path.join("a")).unwrap();
    std::fs::write(path.join("a"), "two").unwrap();
    assert_eq!(entry::set_aside(root.dir(), "a", ".q-", &evidence, 64), Err(Unmoved::Changed { kept: false }));
    assert_eq!((names(), std::fs::read_to_string(path.join("a")).unwrap()), (vec!["a".to_owned()], "two".to_owned()));
    // The one seen; its place is taken before it is put back.
    let evidence = seen(&root, "a");
    let aside = entry::set_aside(root.dir(), "a", ".q-", &evidence, 64).unwrap();
    assert!(aside.starts_with(".q-") && names() == [aside.as_str()], "{aside}");
    std::fs::write(path.join("a"), "three").unwrap();
    assert_eq!(entry::put_back(root.dir(), &aside, "a", 64), Returned::Occupied);
    assert_eq!(std::fs::read_to_string(path.join("a")).unwrap(), "three");
    std::fs::remove_file(path.join("a")).unwrap();
    assert_eq!(entry::put_back(root.dir(), &aside, "a", 64), Returned::Back);
    assert_eq!((names(), std::fs::read_to_string(path.join("a")).unwrap()), (vec!["a".to_owned()], "two".to_owned()));
    // Only what was seen is discarded.
    let aside = entry::set_aside(root.dir(), "a", ".q-", &seen(&root, "a"), 64).unwrap();
    std::fs::write(path.join(&aside), "four").unwrap();
    assert!(!entry::discard(root.dir(), &aside, &evidence, 64));
    assert!(path.join(&aside).exists());
    assert_eq!(entry::set_aside(root.dir(), "gone", ".q-", &evidence, 64), Err(Unmoved::Gone));
}

#[test]
fn the_names_cleanup_knows_are_exact() {
    for (name, kind) in [
        ("project.json", Some(Kind::Manifest)),
        (".0123456789ab.project.json.tmp", Some(Kind::Temp)),
        (".project.json.cleanup-m1-0123456789abcdef01", Some(Kind::Quarantine)),
        ("PROJECT.JSON", None),
        ("project.json.tmp", None),
        (".0123456789a.project.json.tmp", None),
        (".project.json.cleanup-m1", None),
        (".project.json.cleanup--0123456789abcdef01", None),
        (".project.json.cleanup-M1-0123456789abcdef01", None),
        (".project.json.cleanup-m1-0123456789abcdef0", None),
        (".creatorcrate-owner", None),
    ] {
        assert_eq!(Kind::of(name), kind, "{name}");
    }
}

// ─── Storage that fails ────────────────────────────────────────────

/// What cannot be looked at now is never evidence: nothing is written, and the
/// project is adopted once it answers.
#[test]
fn storage_that_does_not_answer_decides_nothing() {
    let fx = Fixture::new();
    let named = |id: i64| json!({ "schemaVersion": 3, "id": id, "slug": "s", "assetCategories": [] });
    let mode = |path: PathBuf, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    for id in 1..=4 {
        fx.project(id);
        fx.write(id, "project.json", named(id));
    }
    // An unreadable marker of a pending project, an unreadable manifest, a
    // marker that cannot be created, a directory that cannot be opened.
    fx.own(1, &token(1), "pending");
    fx.write(1, ".creatorcrate-owner", marker_text(&token(1)));
    mode(fx.path(1).join(".creatorcrate-owner"), 0);
    mode(fx.path(2).join("project.json"), 0);
    entry::fault::arm(&fx.path(3), "create", || true);
    mode(fx.path(4), 0);
    assert_eq!(run(&fx, ADOPTION, true), "whole, again");
    for (id, reason) in [(1, "marker-unavailable"), (2, "manifest-unavailable"), (3, "marker-write-failed"), (4, "project-directory-unavailable")] {
        assert_eq!(fx.left(ADOPTION, id).unwrap(), format!("retryable {reason}"));
    }
    assert_eq!((fx.row(2), fx.row(4), fx.marker(3)), (None, None, None));
    let pending = fx.row(3).unwrap();
    assert_eq!(pending.1, "pending", "what is recorded stays, to be completed");
    mode(fx.path(1).join(".creatorcrate-owner"), 0o644);
    mode(fx.path(2).join("project.json"), 0o644);
    entry::fault::clear(&fx.path(3));
    mode(fx.path(4), 0o755);
    assert_eq!(run(&fx, ADOPTION, false), "whole");
    for id in 1..=4 {
        let (now, state) = fx.row(id).unwrap();
        assert_eq!((state.as_str(), fx.marker(id)), ("bound", Some(marker_text(&now))), "{id}");
    }
    assert_eq!((fx.row(1).unwrap().0, fx.row(3).unwrap().0), (token(1), pending.0));
}

#[test]
fn a_projects_root_that_is_gone_is_unavailable_not_empty() {
    let fx = Fixture::new();
    fx.project(1);
    std::fs::remove_dir(fx.path(1)).unwrap();
    std::fs::remove_dir_all(fx.roots.path.join("projects")).unwrap();
    assert_eq!(run(&fx, ADOPTION, true), "whole, again");
    assert_eq!(fx.left(ADOPTION, 1).unwrap(), "retryable projects-root-unavailable");
}

/// A marker that was exposed and is not confirmed may be anybody's: it stays
/// exactly as it is, and its project is an operator's to decide.
#[test]
fn a_marker_that_cannot_be_confirmed_is_never_bound_or_written_again() {
    let fx = Fixture::new();
    let named = |id: i64| json!({ "schemaVersion": 3, "id": id, "slug": "s", "assetCategories": [] });
    for id in 1..=2 {
        fx.project(id);
        fx.write(id, "project.json", named(id));
    }
    entry::fault::arm(&fx.path(1), "written", || true);
    let replaced = fx.path(2).join(".creatorcrate-owner");
    entry::fault::arm(&fx.path(2), "written", move || {
        std::fs::remove_file(&replaced).unwrap();
        std::fs::write(&replaced, "somebody else's").unwrap();
        false
    });
    assert_eq!(run(&fx, ADOPTION, true), "whole");
    for id in 1..=2 {
        assert_eq!(fx.left(ADOPTION, id).unwrap(), "recovery-required marker-write-remnant");
        assert_eq!(fx.row(id).unwrap().1, "pending");
        entry::fault::clear(&fx.path(id));
    }
    let markers = (fx.marker(1).unwrap(), fx.marker(2).unwrap());
    assert_eq!(markers.1, "somebody else's");
    assert_eq!(run(&fx, ADOPTION, false), "whole");
    assert_eq!((fx.marker(1).unwrap(), fx.marker(2).unwrap()), markers);
}

/// Whatever takes the place of a proven duplicate before it is removed is put
/// back and judged by itself, with or without hard links.
#[test]
fn a_manifest_replaced_before_its_removal_survives() {
    for linked in [true, false] {
        let fx = Fixture::new();
        fx.bound(1);
        fx.write(1, "project.json", fx.manifest(1));
        adopted(&fx);
        let path = fx.path(1).join("project.json");
        entry::fault::arm(&fx.path(1), "aside", move || {
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, "an edit of somebody's").unwrap();
            false
        });
        if !linked {
            entry::fault::arm(&fx.path(1), "link", || true);
        }
        assert_eq!(run(&fx, CLEANUP, false), "whole, again");
        assert_eq!(fx.left(CLEANUP, 1).unwrap(), "retryable manifest-changed");
        entry::fault::clear(&fx.path(1));
        assert_eq!(fx.names(1), [".creatorcrate-owner", "project.json"]);
        assert_eq!(std::fs::read_to_string(fx.path(1).join("project.json")).unwrap(), "an edit of somebody's");
        assert_eq!(run(&fx, CLEANUP, false), "whole");
        assert_eq!(fx.left(CLEANUP, 1).unwrap(), "retained manifest-malformed");
    }
}

#[test]
fn a_removal_that_fails_deletes_nothing_unproven_and_is_finished_later() {
    let fx = Fixture::new();
    for id in 1..=4 {
        fx.bound(id);
        fx.write(id, "project.json", fx.manifest(id));
    }
    adopted(&fx);
    entry::fault::arm(&fx.path(1), "unlink", || true);
    entry::fault::arm(&fx.path(2), "aside", || true);
    // The move took place, but its answer was lost.
    entry::fault::arm(&fx.path(3), "aside-reply", || true);
    // And what was moved cannot go back, as its name is taken.
    let taken = fx.path(4).join("project.json");
    entry::fault::arm(&fx.path(4), "aside-reply", move || {
        std::fs::write(&taken, "another").unwrap();
        true
    });
    assert_eq!(run(&fx, CLEANUP, false), "whole, again");
    let expected = ["removal-incomplete", "manifest-unavailable", "manifest-unavailable", "quarantine-retained"];
    for (id, reason) in (1..).zip(expected) {
        assert_eq!(fx.left(CLEANUP, id).unwrap(), format!("retryable {reason}"));
        entry::fault::clear(&fx.path(id));
    }
    assert!(fx.names(1)[1].starts_with(".project.json.cleanup-"), "{:?}", fx.names(1));
    assert_eq!((fx.names(2), fx.names(3)), (fx.names(2), fx.names(2)), "both are where they were");
    assert_eq!(fx.names(4).len(), 3);
    assert_eq!(run(&fx, CLEANUP, false), "whole");
    assert!((1..=3).all(|id| fx.names(id) == [".creatorcrate-owner"]));
    assert_eq!(fx.names(4), [".creatorcrate-owner", "project.json"], "the proven one is gone, the other stays");
    assert_eq!(fx.left(CLEANUP, 4).unwrap(), "retained manifest-malformed");
}
