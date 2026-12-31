//! The authoritative catalogue and keyed-creation transactions against a
//! real SQLite database with the application's own schema (every
//! `migrations/*.sql`) and the native records.

use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, params};

use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::Store;
use crate::persistence::category::ledger::{
    self, CATEGORY_INVALID, CATEGORY_SLUG_TAKEN, Capability, Claims, CreationAdmission, CreationCompletion,
    CreationResult, Fingerprint, Intent, PROJECT_ARCHIVED, PROJECT_NOT_FOUND,
};
use crate::persistence::tests::{GENERATION, application_database};

const EFFECTS_SQL: &str = include_str!("../../../../schema/effects.sql");
const OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const OTHER_OWNER: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const FP_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FP_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OLD_GENERATION: &str = "00000000000000000000000000000001";
const DAY_MS: i64 = 86_400_000;

/// Project 7 (mutable, with no project directory at all: its storage is
/// unavailable) with categories 40 `final` and 41 `wip` enabled and 42 `old`
/// disabled; project 8 archived with category 60; project 9 with category 50
/// `final`; project 10 with none.
struct Db {
    _scratch: Scratch,
    path: PathBuf,
    store: Store,
}

impl Db {
    fn new() -> Db {
        let scratch = Scratch::new();
        let path = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO projects (id, title, slug, status, project_type) VALUES (7, 'p', 'p', 'tbd', 'images');
                 INSERT INTO projects (id, title, slug, status, project_type, archived_at)
                     VALUES (8, 'a', 'a', 'tbd', 'images', datetime('now'));
                 INSERT INTO projects (id, title, slug, status, project_type) VALUES (9, 'q', 'q', 'tbd', 'images');
                 INSERT INTO projects (id, title, slug, status, project_type) VALUES (10, 'e', 'e', 'tbd', 'images');
                 INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                     VALUES (40, 7, 'Final', 'final', 0, 1), (41, 7, 'WIP', 'wip', 1, 1), (42, 7, 'Old', 'old', 2, 0),
                            (60, 8, 'Final', 'final', 0, 1), (50, 9, 'Final', 'final', 0, 1);",
            )
            .unwrap();
        let store = Store::open(&path).unwrap();
        Db {
            _scratch: scratch,
            path,
            store,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    fn write<T>(&mut self, body: impl FnOnce(&Write<'_>) -> Result<T, PersistenceError>) -> T {
        self.store.write(body).unwrap()
    }

    /// Project `project`'s categories as `(id, display_order)`, in order.
    fn positions(&self, project: i64) -> Vec<(i64, i64)> {
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT id, display_order FROM project_asset_categories WHERE project_id = ?1 ORDER BY display_order, id")
            .unwrap();
        statement
            .query_map([project], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    fn slug(&self, id: i64) -> String {
        self.conn()
            .query_row("SELECT directory_slug FROM project_asset_categories WHERE id = ?1", [id], |row| row.get(0))
            .unwrap()
    }

    fn order(&self, project: i64) -> Vec<i64> {
        self.positions(project).into_iter().map(|(id, _)| id).collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn preference(&self, project: i64) -> Option<(String, Option<i64>)> {
        self.conn()
            .query_row(
                "SELECT default_category_mode, default_category_id FROM project_asset_browser_preferences WHERE project_id = ?1",
                [project],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .unwrap()
    }

    /// An issued keyed creation operation `id` of `owner` for `scope`.
    fn issue(&self, id: &str, owner: &str, scope: &str, generation: &str, deadline_offset: i64) {
        let now = super::super::super::now_ms();
        self.conn()
            .execute(
                "INSERT INTO creation_operations
                     (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'issued', ?6, ?7, ?6)",
                params![id, generation, owner, ledger::OPERATION_TYPE, scope, now - 1000, now + deadline_offset],
            )
            .unwrap();
    }

    fn ledger_row(&self, id: &str) -> (String, Option<String>, Option<String>, Option<i64>) {
        self.conn()
            .query_row(
                "SELECT state, result_refs, outcome_code, result_version FROM creation_operations WHERE operation_id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
    }
}

fn op(n: u8) -> String {
    format!("{n:02x}").repeat(16)
}

fn claims(id: &str, owner: &str, project: i64, generation: &str, capability: Capability) -> Claims {
    let deadline = super::super::super::now_ms() + DAY_MS;
    Claims::new(id, generation, owner, ledger::OPERATION_TYPE, &ledger::scope(project), deadline, capability).unwrap()
}

fn deliver(id: &str, project: i64) -> Claims {
    claims(id, OWNER, project, GENERATION, Capability::Deliver)
}

fn fp(digest: &str) -> Fingerprint {
    Fingerprint::new(1, digest).unwrap()
}

fn intent(name: &str, slug: &str) -> Intent {
    Intent {
        display_name: name.to_owned(),
        directory_slug: slug.to_owned(),
    }
}

fn invalid(field: &'static str, message: &'static str) -> Refused {
    Refused::Invalid(vec![FieldError { field, message }])
}

// ─── V02 naming and validation ──────────────────────────────────────────

/// Trimming and length are JavaScript's: `String.prototype.trim`'s code
/// points, and UTF-16 code units, not bytes or scalar values.
#[test]
fn display_names_are_trimmed_and_measured_as_the_application_does() {
    assert_eq!(validate_display_name("  Final  ").unwrap(), "Final");
    assert_eq!(validate_display_name("\u{FEFF}\u{3000}a\u{2028}\u{00A0}").unwrap(), "a");
    // U+0085 is Unicode White_Space but not JavaScript's: it stays.
    assert_eq!(validate_display_name("\u{0085}a").unwrap(), "\u{0085}a");
    assert_eq!(validate_display_name(" \t\n "), Err(DISPLAY_NAME_REQUIRED));
    assert_eq!(validate_display_name(""), Err(DISPLAY_NAME_REQUIRED));
    assert!(validate_display_name(&"x".repeat(100)).is_ok());
    assert_eq!(validate_display_name(&"x".repeat(101)), Err(DISPLAY_NAME_TOO_LONG));
    // 50 emoji: 200 UTF-8 bytes and 50 scalars, but 100 UTF-16 units.
    let emoji = "\u{1F600}".repeat(50);
    assert!(validate_display_name(&emoji).is_ok());
    assert_eq!(validate_display_name(&format!("{emoji}x")), Err(DISPLAY_NAME_TOO_LONG));
    // 100 three-byte characters (300 bytes) are 100 units.
    assert!(validate_display_name(&"\u{4E00}".repeat(100)).is_ok());
    assert_eq!(utf16_units("a\u{1F600}"), 3);
}

/// The slug checks run in the application's order, each with its message,
/// and impose no length limit of their own.
#[test]
fn directory_slugs_are_validated_in_the_applications_order() {
    for valid in ["a", "wm-lq", "a1-b2-c3", "0"] {
        assert_eq!(validate_directory_slug(valid), None, "{valid}");
    }
    assert_eq!(validate_directory_slug(&"a".repeat(10_000)), None);
    let cases: [(&str, &str); 15] = [
        ("", "Directory slug is required."),
        ("a\0b", "Directory slug must not contain NUL characters."),
        ("a\tb", "Directory slug must not contain control characters."),
        ("a/b", "Directory slug must not contain path separators."),
        ("C:\\x", "Directory slug must not contain path separators."),
        ("..", "Directory slug must not be \".\" or \"..\"."),
        (".", "Directory slug must not be \".\" or \"..\"."),
        (" a", "Directory slug must not have leading or trailing spaces."),
        ("a\u{3000}", "Directory slug must not have leading or trailing spaces."),
        ("a.", "Directory slug must not end with a dot."),
        ("Project.JSON", "Directory slug must not be \"project.json\"."),
        ("con", "Directory slug must not be a reserved device name."),
        ("Lpt9", "Directory slug must not be a reserved device name."),
        ("A", "Directory slug must be lowercase alphanumeric segments separated by single hyphens."),
        ("a--b", "Directory slug must be lowercase alphanumeric segments separated by single hyphens."),
    ];
    for (slug, message) in cases {
        assert_eq!(validate_directory_slug(slug), Some(message), "{slug:?}");
    }
    for refused in ["-a", "a-", "a_b", "é", "C:x"] {
        assert!(validate_directory_slug(refused).is_some(), "{refused:?}");
    }
    assert_eq!(
        ValidCategory::new(" ", "A"),
        Err(vec![
            FieldError {
                field: "displayName",
                message: DISPLAY_NAME_REQUIRED
            },
            FieldError {
                field: "directorySlug",
                message: "Directory slug must be lowercase alphanumeric segments separated by single hyphens."
            },
        ])
    );
    let valid = ValidCategory::new("  New  ", "new").unwrap();
    assert_eq!((valid.display_name(), valid.directory_slug()), ("New", "new"));
}

#[test]
fn preference_values_parse_as_the_application_parses_them() {
    assert_eq!(PreferenceValue::parse("inherit"), Ok(PreferenceValue::Inherit));
    assert_eq!(PreferenceValue::parse("all"), Ok(PreferenceValue::All));
    assert_eq!(PreferenceValue::parse("category:1"), Ok(PreferenceValue::Category(1)));
    assert_eq!(
        PreferenceValue::parse("category:9007199254740991"),
        Ok(PreferenceValue::Category(MAX_SAFE_INTEGER))
    );
    let id = FieldError {
        field: "categoryId",
        message: PREFERENCE_CATEGORY_ID,
    };
    for refused in ["category:9007199254740992", "category:01", "category:", "category:1.0", "category:-1"] {
        assert_eq!(PreferenceValue::parse(refused), Err(id.clone()), "{refused}");
    }
    assert_eq!(
        PreferenceValue::parse("Inherit"),
        Err(FieldError {
            field: "value",
            message: PREFERENCE_VALUE
        })
    );
}

// ─── V01, V03 exact authority and the authoritative append ─────────────

/// A disabled category is appended after the last position the inserting
/// statement finds, in a project with no directory at all, without a slug
/// another category of the project has in any case.
#[test]
fn a_disabled_category_is_appended_authoritatively_without_project_storage() {
    let mut db = Db::new();
    let new = ValidCategory::new(" Extra ", "extra").unwrap();
    let row = db.write(|w| w.append_disabled_category(7, &new)).unwrap();
    assert_eq!(
        (row.project_id, row.display_name.as_str(), row.display_order, row.enabled),
        (7, "Extra", 3, false)
    );
    assert_eq!(db.slug(row.id), "extra", "the slug exactly as submitted");
    assert_eq!(db.order(7), [40, 41, 42, row.id]);
    assert_eq!(db.positions(9), [(50, 0)], "another project is untouched");
    // The first category of a project is at 0; a gap is followed, not filled.
    let first = db.write(|w| w.append_disabled_category(10, &new)).unwrap();
    assert_eq!(first.display_order, 0);
    db.conn().execute("UPDATE project_asset_categories SET display_order = 9 WHERE id = ?1", [first.id]).unwrap();
    let after = db.write(|w| w.append_disabled_category(10, &ValidCategory::new("B", "b").unwrap())).unwrap();
    assert_eq!(after.display_order, 10);

    let taken = |db: &mut Db, project: i64, slug: &str| db.write(|w| w.append_disabled_category(project, &ValidCategory::new("X", slug).unwrap()));
    assert_eq!(taken(&mut db, 7, "final"), Err(Refused::SlugTaken));
    // Existing rows are compared in JavaScript lower case: a legacy
    // upper-case slug, and the Kelvin sign, which lower-cases to `k`.
    db.conn()
        .execute_batch(
            "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
             VALUES (7, 'L', 'Legacy', 5, 0), (7, 'K', char(8490), 6, 0);",
        )
        .unwrap();
    assert_eq!(taken(&mut db, 7, "legacy"), Err(Refused::SlugTaken));
    assert_eq!(taken(&mut db, 7, "k"), Err(Refused::SlugTaken));
    assert_eq!(taken(&mut db, 9, "wip").map(|row| row.project_id), Ok(9), "slugs are project-local");
    assert_eq!(taken(&mut db, 8, "new"), Err(Refused::ProjectArchived));
    assert_eq!(taken(&mut db, 99, "new"), Err(Refused::ProjectNotFound));
}

// ─── V01, V04 rename and disable ────────────────────────────────────────

#[test]
fn renaming_changes_only_the_name_of_exactly_the_projects_category() {
    let mut db = Db::new();
    let before = db.positions(7);
    let renamed = db.write(|w| w.rename_category(7, 40, "  Masters  ")).unwrap();
    assert!(renamed.changed);
    assert_eq!(
        (renamed.category.id, renamed.category.display_name.as_str(), renamed.category.enabled),
        (40, "Masters", true)
    );
    assert_eq!(db.slug(40), "final");
    assert_eq!(db.positions(7), before);
    let again = db.write(|w| w.rename_category(7, 40, "Masters")).unwrap();
    assert!(!again.changed);
    // Validation first, then the project, then the exact category.
    assert_eq!(db.write(|w| w.rename_category(99, 40, " ")), Err(invalid("displayName", DISPLAY_NAME_REQUIRED)));
    assert_eq!(db.write(|w| w.rename_category(99, 40, "x")), Err(Refused::ProjectNotFound));
    assert_eq!(db.write(|w| w.rename_category(8, 60, "x")), Err(Refused::ProjectArchived));
    assert_eq!(db.write(|w| w.rename_category(7, 50, "x")), Err(Refused::CategoryNotFound), "foreign");
    assert_eq!(db.write(|w| w.rename_category(7, 999, "x")), Err(Refused::CategoryNotFound), "stale");
    let name: String = db
        .conn()
        .query_row("SELECT display_name FROM project_asset_categories WHERE id = 50", [], |row| row.get(0))
        .unwrap();
    assert_eq!(name, "Final");
}

/// Disabling keeps a stored preference naming the category: the effective
/// fallback is its readers' (the application never clears it on disable).
#[test]
fn disabling_keeps_the_slug_order_and_a_stored_preference() {
    let mut db = Db::new();
    db.write(|w| w.set_project_preference(7, Ok(PreferenceValue::Category(41)))).unwrap();
    let disabled = db.write(|w| w.disable_category(7, 41)).unwrap();
    assert!(disabled.changed && !disabled.category.enabled);
    assert_eq!(db.slug(41), "wip");
    assert!(!db.write(|w| w.disable_category(7, 41)).unwrap().changed);
    assert_eq!(db.preference(7), Some(("category".to_owned(), Some(41))));
    assert_eq!(db.order(7), [40, 41, 42]);
    assert_eq!(db.write(|w| w.disable_category(8, 60)), Err(Refused::ProjectArchived));
    assert_eq!(db.write(|w| w.disable_category(7, 50)), Err(Refused::CategoryNotFound));
    assert_eq!(db.write(|w| w.disable_category(99, 40)), Err(Refused::ProjectNotFound));
}

// ─── V05 ordering ───────────────────────────────────────────────────────

#[test]
fn a_complete_reorder_is_validated_against_the_current_membership() {
    let mut db = Db::new();
    db.conn().execute("UPDATE project_asset_categories SET display_order = display_order * 5 WHERE project_id = 7", []).unwrap();
    let reordered = db.write(|w| w.reorder_categories(7, &[42, 40, 41])).unwrap();
    assert_eq!(reordered, Reordered { count: 3, changed: true });
    assert_eq!(db.positions(7), [(42, 0), (40, 1), (41, 2)]);
    assert!(!db.write(|w| w.reorder_categories(7, &[42, 40, 41])).unwrap().changed);
    let incomplete = invalid("orderedCategoryIds", REORDER_INCOMPLETE);
    assert_eq!(db.write(|w| w.reorder_categories(99, &[1, 1])), Err(invalid("orderedCategoryIds", REORDER_DUPLICATE)));
    assert_eq!(db.write(|w| w.reorder_categories(7, &[40, 41])), Err(incomplete.clone()), "missing");
    assert_eq!(db.write(|w| w.reorder_categories(7, &[40, 41, 50])), Err(incomplete.clone()), "foreign");
    assert_eq!(db.write(|w| w.reorder_categories(7, &[40, 41, 999])), Err(incomplete.clone()), "stale");
    assert_eq!(db.write(|w| w.reorder_categories(7, &[40, 41, 42, 50])), Err(incomplete.clone()), "longer");
    assert_eq!(db.write(|w| w.reorder_categories(8, &[60])), Err(Refused::ProjectArchived));
    assert_eq!(db.write(|w| w.reorder_categories(99, &[])), Err(Refused::ProjectNotFound));
    assert_eq!(db.write(|w| w.reorder_categories(10, &[])).unwrap(), Reordered { count: 0, changed: false });
    assert_eq!(db.positions(7), [(42, 0), (40, 1), (41, 2)], "a refusal writes nothing");
}

/// F-01: a move is one transaction deciding from the order it reads. Move
/// Up and Move Down exchange the category with its current neighbor; two
/// independent requests are two decisions, each from the order then
/// current; a move after a competing reorder decides from the reordered
/// catalogue; the boundary changes no position and rewrites the order
/// contiguously; equal order keys tie on the id, as the catalogue orders
/// them; `updated_at` is left as it is. Nothing here recognizes an earlier
/// request's effect, so its caller never repeats a move whose commit may
/// have applied.
#[test]
fn moves_are_one_decision_each_from_the_current_order() {
    let mut db = Db::new();
    db.conn().execute("UPDATE project_asset_categories SET updated_at = '2000-01-01 00:00:00'", []).unwrap();
    assert_eq!(db.write(|w| w.move_category(7, 41, Direction::Up)), Ok(Moved { changed: true, count: 3 }));
    assert_eq!(db.positions(7), [(41, 0), (40, 1), (42, 2)]);
    assert_eq!(db.write(|w| w.move_category(7, 41, Direction::Down)), Ok(Moved { changed: true, count: 3 }));
    assert_eq!(db.positions(7), [(40, 0), (41, 1), (42, 2)]);

    // Two independent requests both moving 42 up from the same order.
    assert_eq!(db.write(|w| w.move_category(7, 42, Direction::Up)), Ok(Moved { changed: true, count: 3 }));
    assert_eq!(db.write(|w| w.move_category(7, 42, Direction::Up)), Ok(Moved { changed: true, count: 3 }));
    assert_eq!(db.order(7), [42, 40, 41]);

    // A competing complete reorder commits first: the move decides from it.
    db.write(|w| w.reorder_categories(7, &[40, 41, 42])).unwrap();
    assert_eq!(db.write(|w| w.move_category(7, 42, Direction::Up)), Ok(Moved { changed: true, count: 3 }));
    assert_eq!(db.order(7), [40, 42, 41]);

    // The boundary changes no position but rewrites the order contiguously.
    db.conn().execute("UPDATE project_asset_categories SET display_order = display_order * 3 + 1 WHERE project_id = 7", []).unwrap();
    assert_eq!(db.write(|w| w.move_category(7, 40, Direction::Up)), Ok(Moved { changed: false, count: 3 }));
    assert_eq!(db.positions(7), [(40, 0), (42, 1), (41, 2)]);
    assert_eq!(db.write(|w| w.move_category(7, 41, Direction::Down)), Ok(Moved { changed: false, count: 3 }));
    assert_eq!(db.positions(7), [(40, 0), (42, 1), (41, 2)]);

    db.conn().execute("UPDATE project_asset_categories SET display_order = 0 WHERE project_id = 7", []).unwrap();
    assert_eq!(db.write(|w| w.move_category(7, 42, Direction::Up)), Ok(Moved { changed: true, count: 3 }));
    assert_eq!(db.positions(7), [(40, 0), (42, 1), (41, 2)]);
    assert_eq!(db.positions(9), [(50, 0)]);
    assert_eq!(
        db.count("SELECT COUNT(*) FROM project_asset_categories WHERE updated_at <> '2000-01-01 00:00:00'"),
        0
    );

    // The move route's order: the project, its membership, then archive.
    assert_eq!(db.write(|w| w.move_category(99, 40, Direction::Up)), Err(Refused::ProjectNotFound));
    assert_eq!(db.write(|w| w.move_category(7, 50, Direction::Up)), Err(Refused::CategoryNotFound));
    assert_eq!(db.write(|w| w.move_category(8, 999, Direction::Up)), Err(Refused::CategoryNotFound));
    assert_eq!(db.write(|w| w.move_category(8, 60, Direction::Up)), Err(Refused::ProjectArchived));
    assert_eq!(db.positions(7), [(40, 0), (42, 1), (41, 2)], "a refusal writes nothing");
}

/// F-04B: an existing disabled category's slug may be far longer than any
/// path; a small rename, disablement, preference or slug check over it
/// reads no copy of it, and the slug comparison keeps the application's
/// lower-casing of each existing slug (the Kelvin sign and upper case
/// included), found or not, however long the slug.
#[test]
fn small_requests_over_long_existing_slugs_read_no_copy_of_them() {
    const SMALL: u64 = 64 << 10;
    let mut db = Db::new();
    let stem = "a".repeat(1 << 20);
    let long = format!("{stem}-long");
    db.conn()
        .execute(
            "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
             VALUES (43, 7, 'Long', ?1, 3, 0), (44, 7, 'Upper', ?2, 4, 0)",
            params![long, format!("{}-\u{212a}", "A".repeat(1 << 20))],
        )
        .unwrap();
    let (renamed, peak, _) = crate::allocations::measure(|| db.write(|w| w.rename_category(7, 43, " Longer ")));
    assert_eq!(renamed.unwrap().category.display_name, "Longer");
    assert!(peak < SMALL, "a rename over a 1 MiB slug held {peak} bytes");
    let (disabled, peak, _) = crate::allocations::measure(|| db.write(|w| w.disable_category(7, 43)));
    assert!(!disabled.unwrap().changed);
    assert!(peak < SMALL, "a disablement over a 1 MiB slug held {peak} bytes");
    let (stored, peak, _) =
        crate::allocations::measure(|| db.write(|w| w.set_project_preference(7, Ok(PreferenceValue::Category(43)))));
    assert_eq!(stored, Err(invalid("categoryId", PREFERENCE_CATEGORY_DISABLED)));
    assert!(peak < SMALL, "a preference over a 1 MiB slug held {peak} bytes");

    // The comparison: exactly the existing slug; an upper-case one with a
    // Kelvin sign, which lower-cases to it; a slug none lower-cases to.
    for (slug, available) in [(long.clone(), false), (format!("{stem}-k"), false), (format!("{stem}-j"), true)] {
        let category = ValidCategory::new("x", &slug).unwrap();
        let (found, peak, _) = crate::allocations::measure(|| db.write(|w| w.category_slug_available(7, &category)));
        assert_eq!(found, available, "{}", &slug[slug.len() - 6..]);
        assert!(peak < SMALL, "the check over 2 MiB of existing slugs held {peak} bytes");
    }
    let (validated, peak, _) = crate::allocations::measure(|| validate_directory_slug(&long));
    assert_eq!(validated, None);
    assert!(peak < SMALL, "validating a 1 MiB slug held {peak} bytes");
    let appended = db.write(|w| w.append_disabled_category(7, &ValidCategory::new("J", &format!("{stem}-j")).unwrap()));
    assert!(appended.is_ok(), "{appended:?}");
    assert_eq!(db.slug(43), long, "the existing slug is unchanged");
}

// ─── V06 project preferences ────────────────────────────────────────────

#[test]
fn project_preferences_store_inherit_all_or_an_enabled_category_of_the_project() {
    let mut db = Db::new();
    assert_eq!(db.preference(7), None);
    let stored = db.write(|w| w.set_project_preference(7, Ok(PreferenceValue::All))).unwrap();
    assert_eq!(stored, StoredPreference { mode: "all".to_owned(), category_id: None });
    let stored = db.write(|w| w.set_project_preference(7, Ok(PreferenceValue::Category(40)))).unwrap();
    assert_eq!(stored, StoredPreference { mode: "category".to_owned(), category_id: Some(40) });
    let stored = db.write(|w| w.set_project_preference(7, Ok(PreferenceValue::Inherit))).unwrap();
    assert_eq!((stored.mode.as_str(), stored.category_id), ("inherit", None));
    db.write(|w| w.set_project_preference(7, Ok(PreferenceValue::Category(40)))).unwrap();
    let refusals = [
        (7, Ok(PreferenceValue::Category(42)), invalid("categoryId", PREFERENCE_CATEGORY_DISABLED)),
        (7, Ok(PreferenceValue::Category(50)), invalid("categoryId", PREFERENCE_CATEGORY_FOREIGN)),
        (7, Ok(PreferenceValue::Category(999)), invalid("categoryId", PREFERENCE_CATEGORY_FOREIGN)),
        (7, PreferenceValue::parse("x"), invalid("value", PREFERENCE_VALUE)),
        (8, PreferenceValue::parse("x"), Refused::ProjectArchived),
        (99, Ok(PreferenceValue::All), Refused::ProjectNotFound),
    ];
    for (project, value, refused) in refusals {
        assert_eq!(db.write(|w| w.set_project_preference(project, value)), Err(refused));
    }
    assert_eq!(db.preference(7), Some(("category".to_owned(), Some(40))), "a refusal keeps the previous value");
    assert_eq!(db.preference(8), None);
}

// ─── V07 keyed creation admission ───────────────────────────────────────

#[test]
fn admission_binds_only_an_issued_operation_of_exactly_its_identity() {
    let mut db = Db::new();
    let id = op(1);
    db.issue(&id, OWNER, &ledger::scope(7), GENERATION, DAY_MS);
    // A verification-only ticket never binds.
    let verify = claims(&id, OWNER, 7, GENERATION, Capability::Verify);
    assert_eq!(db.write(|w| w.admit_category_creation(&verify, &fp(FP_A))), CreationAdmission::Unverified);
    assert_eq!(db.ledger_row(&id).0, "issued");
    assert_eq!(
        db.write(|w| w.admit_category_creation(&deliver(&id, 7), &fp(FP_A))),
        CreationAdmission::Admitted { newly_bound: true }
    );
    assert_eq!(db.ledger_row(&id).0, "accepted");
    assert_eq!(
        db.write(|w| w.admit_category_creation(&deliver(&id, 7), &fp(FP_A))),
        CreationAdmission::Admitted { newly_bound: false }
    );
    assert_eq!(db.write(|w| w.admit_category_creation(&deliver(&id, 7), &fp(FP_B))), CreationAdmission::PayloadMismatch);
    assert_eq!(
        db.write(|w| w.admit_category_creation(&deliver(&id, 7), &Fingerprint::new(2, FP_A).unwrap())),
        CreationAdmission::PayloadMismatch,
        "a fingerprint is its version and digest"
    );
    // A verification ticket compares with the bound fingerprint.
    assert_eq!(db.write(|w| w.admit_category_creation(&verify, &fp(FP_A))), CreationAdmission::Admitted { newly_bound: false });
    // Another owner's operation is indistinguishable from an absent one.
    let foreign = claims(&id, OTHER_OWNER, 7, GENERATION, Capability::Deliver);
    assert_eq!(db.write(|w| w.admit_category_creation(&foreign, &fp(FP_A))), CreationAdmission::Missing);
    // Another scope of the same row.
    assert_eq!(db.write(|w| w.admit_category_creation(&deliver(&id, 9), &fp(FP_A))), CreationAdmission::NotFound);
    // A row of another type.
    let other = op(2);
    db.issue(&other, OWNER, &ledger::scope(7), GENERATION, DAY_MS);
    db.conn().execute("UPDATE creation_operations SET operation_type = 'notes.page.create' WHERE operation_id = ?1", [&other]).unwrap_err();
    // (identity is immutable by trigger, so a foreign type is inserted fresh)
    let typed = op(3);
    db.conn()
        .execute(
            "INSERT INTO creation_operations
                 (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
             VALUES (?1, ?2, ?3, 'notes.page.create', ?4, 'issued', 1, 9007199254740991, 1)",
            params![typed, GENERATION, OWNER, ledger::scope(7)],
        )
        .unwrap();
    assert_eq!(db.write(|w| w.admit_category_creation(&deliver(&typed, 7), &fp(FP_A))), CreationAdmission::NotFound);
    // Expired: issued past its deadline, or cleaned up afterwards.
    let expired = op(4);
    db.issue(&expired, OWNER, &ledger::scope(7), GENERATION, -1);
    assert_eq!(db.write(|w| w.admit_category_creation(&deliver(&expired, 7), &fp(FP_A))), CreationAdmission::Expired);
    assert_eq!(db.ledger_row(&expired).0, "issued");
    assert_eq!(db.write(|w| w.admit_category_creation(&deliver(&op(5), 7), &fp(FP_A))), CreationAdmission::Missing);
    let past = Claims::new(&op(5), GENERATION, OWNER, ledger::OPERATION_TYPE, &ledger::scope(7), 1, Capability::Deliver).unwrap();
    assert_eq!(db.write(|w| w.admit_category_creation(&past, &fp(FP_A))), CreationAdmission::Expired);
    // An earlier generation: evidence only.
    let old = claims(&op(6), OWNER, 7, OLD_GENERATION, Capability::Deliver);
    assert_eq!(db.write(|w| w.admit_category_creation(&old, &fp(FP_A))), CreationAdmission::Timeline(None));
    db.issue(&op(6), OWNER, &ledger::scope(7), OLD_GENERATION, DAY_MS);
    assert!(matches!(
        db.write(|w| w.admit_category_creation(&old, &fp(FP_A))),
        CreationAdmission::Timeline(Some(ref receipt)) if receipt.state == "issued"
    ));
    assert_eq!(db.ledger_row(&op(6)).0, "issued", "never written");
    // The claims' forms.
    for (id, generation, owner, kind, scope) in [
        ("xyz", GENERATION, OWNER, ledger::OPERATION_TYPE, "project:7:asset-categories"),
        (op(1).as_str(), GENERATION, &OWNER[1..], ledger::OPERATION_TYPE, "project:7:asset-categories"),
        (op(1).as_str(), GENERATION, OWNER, "notes.page.create", "project:7:asset-categories"),
        (op(1).as_str(), GENERATION, OWNER, ledger::OPERATION_TYPE, "project:07:asset-categories"),
        (op(1).as_str(), GENERATION, OWNER, ledger::OPERATION_TYPE, "project:9007199254740992:asset-categories"),
    ] {
        assert!(Claims::new(id, generation, owner, kind, scope, 1, Capability::Deliver).is_err(), "{id} {scope}");
    }
    assert!(Fingerprint::new(0, FP_A).is_err() && Fingerprint::new(1, &FP_A[1..]).is_err());
}

// ─── V08 keyed creation completion ──────────────────────────────────────

fn admitted(db: &mut Db, n: u8, project: i64, digest: &str) -> Claims {
    let id = op(n);
    db.issue(&id, OWNER, &ledger::scope(project), GENERATION, DAY_MS);
    let claims = deliver(&id, project);
    assert_eq!(
        db.write(|w| w.admit_category_creation(&claims, &fp(digest))),
        CreationAdmission::Admitted { newly_bound: true }
    );
    claims
}

/// One disabled category, its stable identity and the committed receipt,
/// atomically, appended after the last position, with nothing of the
/// project's storage.
#[test]
fn completion_commits_the_category_its_identity_and_the_receipt_together() {
    let mut db = Db::new();
    let claims = admitted(&mut db, 1, 7, FP_A);
    let completed = db.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent("  Extra ", "extra")));
    let CreationCompletion::Committed(row) = completed else {
        panic!("{completed:?}");
    };
    assert_eq!((row.display_name.as_str(), row.display_order, row.enabled), ("Extra", 3, false));
    let (state, refs, code, version) = db.ledger_row(claims.operation_id());
    assert_eq!((state.as_str(), code, version), ("committed", None, Some(1)));
    assert_eq!(
        refs.unwrap(),
        format!(r#"[{{"kind":"project_asset_category","id":{},"key":"{}"}}]"#, row.id, claims.operation_id())
    );
    let identity: String = db
        .conn()
        .query_row(
            "SELECT operation_id FROM project_asset_category_creation_operations WHERE category_id = ?1",
            [row.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(identity, claims.operation_id());
    // A second completion of the same admission (a concurrent delivery, in
    // the writer's order) replays the receipt: exactly one category.
    let again = db.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent("  Extra ", "extra")));
    assert!(matches!(
        &again,
        CreationCompletion::Terminal(receipt) if receipt.state == "committed"
            && receipt.result == Some(CreationResult::Available(row.clone()))
    ), "{again:?}");
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_categories WHERE directory_slug = 'extra'"), 1);
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_category_creation_operations"), 1);
    // Admission of the committed operation is its receipt too.
    assert!(matches!(
        db.write(|w| w.admit_category_creation(&claims, &fp(FP_A))),
        CreationAdmission::Terminal(receipt) if receipt.state == "committed"
    ));
    assert_eq!(
        db.write(|w| w.complete_category_creation(&claims, &fp(FP_B), &intent("Extra", "extra"))),
        CreationCompletion::PayloadMismatch
    );
}

/// A definitive refusal records the rejected receipt with nothing of the
/// category written; its field messages are this response's only.
#[test]
fn definitive_refusals_are_rejected_receipts_without_domain_writes() {
    let mut db = Db::new();
    let categories = db.count("SELECT COUNT(*) FROM project_asset_categories");
    let cases: [(u8, i64, Intent, &str, Vec<&str>); 5] = [
        (1, 7, intent("Dup", "final"), CATEGORY_SLUG_TAKEN, vec!["directorySlug"]),
        (2, 7, intent(" ", "UPPER"), CATEGORY_INVALID, vec!["displayName", "directorySlug"]),
        (3, 8, intent("A", "a"), PROJECT_ARCHIVED, vec![]),
        (4, 99, intent("A", "a"), PROJECT_NOT_FOUND, vec![]),
        // Validation precedes the project's checks.
        (5, 99, intent("A", "a/b"), CATEGORY_INVALID, vec!["directorySlug"]),
    ];
    for (n, project, intent, code, fields) in cases {
        let claims = admitted(&mut db, n, project, FP_A);
        let completed = db.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent));
        let CreationCompletion::Rejected { code: got, fields: got_fields } = completed else {
            panic!("{completed:?}");
        };
        assert_eq!(got, code);
        assert_eq!(got_fields.iter().map(|f| f.field).collect::<Vec<_>>(), fields);
        let (state, refs, outcome, _) = db.ledger_row(claims.operation_id());
        assert_eq!((state.as_str(), refs, outcome.as_deref()), ("rejected", None, Some(code)));
        // The replay reports the refusal without its field messages.
        assert!(matches!(
            db.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent)),
            CreationCompletion::Terminal(receipt) if receipt.state == "rejected" && receipt.outcome_code.as_deref() == Some(code)
        ));
    }
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_categories"), categories);
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_category_creation_operations"), 0);
}

/// An operational failure is no refusal: the transaction rolls back whole,
/// the operation stays accepted, and the same delivery completes later.
#[test]
fn an_operational_failure_leaves_the_operation_accepted_and_retryable() {
    let mut db = Db::new();
    let claims = admitted(&mut db, 1, 7, FP_A);
    db.conn()
        .execute_batch(
            "CREATE TRIGGER fail_identity BEFORE INSERT ON project_asset_category_creation_operations
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
    let failed = db.store.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent("Extra", "extra")));
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(db.ledger_row(claims.operation_id()).0, "accepted");
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_categories WHERE directory_slug = 'extra'"), 0);
    db.conn().execute_batch("DROP TRIGGER fail_identity;").unwrap();
    let completed = db.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent("Extra", "extra")));
    assert!(matches!(completed, CreationCompletion::Committed(_)), "{completed:?}");
}

// ─── V09 replay and stable result identity ──────────────────────────────

/// A lost acknowledgement is followed by a replay of the same receipt; the
/// payload identity is the delivered fingerprint of the exact submitted
/// text, never the normalized values; the result is the original category
/// only while it exists, never another under a reused id or slug, and stays
/// available from history while its project is archived.
#[test]
fn replays_resolve_exactly_the_original_result() {
    let mut db = Db::new();
    let claims = admitted(&mut db, 1, 7, FP_A);
    db.store.lose_confirmations(&[true]);
    let lost = db.store.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent(" Extra ", "extra")));
    assert!(lost.is_err());
    let replay = db.write(|w| w.complete_category_creation(&claims, &fp(FP_A), &intent(" Extra ", "extra")));
    let CreationCompletion::Terminal(receipt) = replay else {
        panic!("{replay:?}");
    };
    let Some(CreationResult::Available(row)) = receipt.result else {
        panic!("{receipt:?}");
    };
    assert_eq!((row.display_name.as_str(), db.slug(row.id).as_str()), ("Extra", "extra"));
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_categories WHERE directory_slug = 'extra'"), 1);
    // The trimmed text with its own fingerprint is another payload.
    assert_eq!(
        db.write(|w| w.complete_category_creation(&claims, &fp(FP_B), &intent("Extra", "extra"))),
        CreationCompletion::PayloadMismatch
    );
    // Archived: the receipt still resolves, with no creation eligibility.
    db.conn().execute("UPDATE projects SET archived_at = datetime('now') WHERE id = 7", []).unwrap();
    assert!(matches!(
        db.write(|w| w.admit_category_creation(&claims, &fp(FP_A))),
        CreationAdmission::Terminal(receipt) if receipt.result == Some(CreationResult::Available(row.clone()))
    ));
    db.conn().execute("UPDATE projects SET archived_at = NULL WHERE id = 7", []).unwrap();
    // Deleted (its identity row cascades), then a new category under the
    // same id and slug: still the original result deleted.
    let conn = db.conn();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute("DELETE FROM project_asset_categories WHERE id = ?1", [row.id]).unwrap();
    conn.execute(
        "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
         VALUES (?1, 7, 'Extra', 'extra', 3, 0)",
        [row.id],
    )
    .unwrap();
    let resolved = db.write(|w| w.admit_category_creation(&claims, &fp(FP_A)));
    assert!(matches!(&resolved, CreationAdmission::Terminal(r) if r.result == Some(CreationResult::Deleted)), "{resolved:?}");
    // A result reference of another project's scope never resolves to it.
    let refs = format!(r#"[{{"kind":"project_asset_category","id":40,"key":"{}"}}]"#, claims.operation_id());
    assert_eq!(db.write(|w| w.category_creation_result(7, claims.operation_id(), &refs)), CreationResult::Deleted);
    assert_eq!(
        db.write(|w| w.category_creation_result(7, claims.operation_id(), "not json")),
        CreationResult::Unavailable
    );
    // The owner's history outlives the project.
    conn.execute("DELETE FROM projects WHERE id = 7", []).unwrap();
    assert!(matches!(
        db.write(|w| w.admit_category_creation(&claims, &fp(FP_A))),
        CreationAdmission::Terminal(r) if r.state == "committed" && r.result == Some(CreationResult::Deleted)
    ));
}

/// The application's commit statement (`recordCommitted`) for an accepted
/// operation `id` of project 7, with the given result version and text.
fn node_commit(db: &Db, id: &str, version: i64, refs: &str) -> usize {
    let now = super::super::super::now_ms();
    db.conn()
        .execute(
            "UPDATE creation_operations
             SET state = 'committed', resolved_at = ?1, updated_at = ?1, result_version = ?2, result_refs = ?3
             WHERE operation_id = ?4 AND state = 'accepted'",
            params![now, version, refs, id],
        )
        .unwrap()
}

/// F-05: a committed receipt resolves only from evidence of exactly its own
/// operation: result version 1 and the canonical single reference whose key
/// is the receipt's own operation id. A reference to another operation's
/// category, another version, another serialization or a malformed id is
/// unavailable, never another category; a reference to a category its
/// operation did not create is the original result deleted, as before. A
/// valid receipt the application's own adapter and statement wrote
/// resolves exactly, and once its category is gone, deleted.
#[test]
fn receipts_resolve_only_their_own_operations_version_1_reference() {
    let mut db = Db::new();
    let first = admitted(&mut db, 1, 7, FP_A);
    let CreationCompletion::Committed(created) =
        db.write(|w| w.complete_category_creation(&first, &fp(FP_A), &intent("One", "one")))
    else {
        panic!("not committed");
    };
    let canonical = |id: i64, key: &str| format!(r#"[{{"kind":"project_asset_category","id":{id},"key":"{key}"}}]"#);
    let resolved = |db: &mut Db, claims: &Claims| match db.write(|w| w.admit_category_creation(claims, &fp(FP_A))) {
        CreationAdmission::Terminal(receipt) if receipt.state == "committed" => receipt.result,
        other => panic!("{other:?}"),
    };
    let cases: [(u8, i64, Box<dyn Fn(&str) -> String>, Option<CreationResult>); 6] = [
        (2, 1, Box::new(|_| canonical(created.id, first.operation_id())), Some(CreationResult::Unavailable)),
        (3, 2, Box::new(|own| canonical(created.id, own)), Some(CreationResult::Unavailable)),
        (4, 1, Box::new(|own| canonical(created.id, own)), Some(CreationResult::Deleted)),
        (
            5,
            1,
            Box::new(|own| format!(r#"[{{"kind": "project_asset_category", "id": {}, "key": "{own}"}}]"#, created.id)),
            Some(CreationResult::Unavailable),
        ),
        (
            6,
            1,
            Box::new(|own| format!(r#"[{{"kind":"project_asset_category","id":{},"key":"{own}","x":1}}]"#, created.id)),
            Some(CreationResult::Unavailable),
        ),
        (
            7,
            1,
            Box::new(|own| canonical(MAX_SAFE_INTEGER + 1, own)),
            Some(CreationResult::Unavailable),
        ),
    ];
    for (n, version, refs, expected) in cases {
        let claims = admitted(&mut db, n, 7, FP_A);
        assert_eq!(node_commit(&db, claims.operation_id(), version, &refs(claims.operation_id())), 1);
        assert_eq!(resolved(&mut db, &claims), expected, "case {n}");
    }
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_categories WHERE directory_slug = 'one'"), 1);

    // The application's own adapter: its category, its identity row and
    // its canonical reference, committed by its statement.
    let claims = admitted(&mut db, 8, 7, FP_A);
    let conn = db.conn();
    conn.execute(
        "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
         VALUES (70, 7, 'Node', 'node', 9, 0)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_asset_category_creation_operations (category_id, operation_id) VALUES (70, ?1)",
        [claims.operation_id()],
    )
    .unwrap();
    assert_eq!(node_commit(&db, claims.operation_id(), 1, &canonical(70, claims.operation_id())), 1);
    let Some(CreationResult::Available(row)) = resolved(&mut db, &claims) else {
        panic!("not available");
    };
    assert_eq!((row.id, row.project_id, row.display_name.as_str(), row.enabled), (70, 7, "Node", false));
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute("DELETE FROM project_asset_categories WHERE id = 70", []).unwrap();
    assert_eq!(resolved(&mut db, &claims), Some(CreationResult::Deleted));
    assert_eq!(resolved(&mut db, &first), Some(CreationResult::Available(created)));
}

// ─── V10 retained generic ledger transitions ────────────────────────────

/// The application's generic Close statement (`close`,
/// `src/data/creation-operation-repository.js`), on its own connection.
fn node_close(db: &Db, id: &str, expected: &str) -> usize {
    let now = super::super::super::now_ms();
    db.conn()
        .execute(
            "UPDATE creation_operations
             SET state = 'closed', resolved_at = ?1, updated_at = ?1, outcome_code = 'CLOSED_BY_OWNER'
             WHERE operation_id = ?2 AND generation = ?3 AND owner_key = ?4 AND operation_type = ?5 AND target_scope = ?6
               AND state = ?7 AND issued_at <= ?1 AND (accepted_at IS NULL OR accepted_at <= ?1)
               AND generation = (SELECT value FROM app_meta WHERE key = 'creation_operation_generation')",
            params![now, id, GENERATION, OWNER, ledger::OPERATION_TYPE, ledger::scope(7), expected],
        )
        .unwrap()
}

/// The application's generic commit and reject statements, as the outgoing
/// completion would issue them.
fn node_resolve(db: &Db, id: &str, state: &str) -> usize {
    let now = super::super::super::now_ms();
    let (refs, version, code) = if state == "committed" { (Some("[]"), Some(1), None) } else { (None, None, Some("X")) };
    db.conn()
        .execute(
            "UPDATE creation_operations
             SET state = ?1, resolved_at = ?2, updated_at = ?2, result_version = ?3, result_refs = ?4, outcome_code = ?5
             WHERE operation_id = ?6 AND generation = ?7 AND owner_key = ?8 AND operation_type = ?9 AND target_scope = ?10
               AND state = 'accepted' AND fingerprint_version = 1 AND payload_fingerprint = ?11
               AND accepted_at <= ?2 AND generation = (SELECT value FROM app_meta WHERE key = 'creation_operation_generation')",
            params![state, now, version, refs, code, id, GENERATION, OWNER, ledger::OPERATION_TYPE, ledger::scope(7), FP_A],
        )
        .unwrap()
}

/// The retained generic Close, issuance, cleanup and outgoing resolution
/// are guarded by the same row state as the native transitions, so in
/// either order exactly one terminal state stands: Close before completion
/// fences it; a native commit before Close makes Close a replay; a native
/// receipt can never be resolved again by the outgoing statements; cleanup
/// takes only expired unused tickets.
#[test]
fn retained_generic_transitions_and_native_transitions_exclude_each_other() {
    let mut db = Db::new();
    // Close first: the completion finds the fence and creates nothing.
    let closed = admitted(&mut db, 1, 7, FP_A);
    assert_eq!(node_close(&db, closed.operation_id(), "accepted"), 1);
    let completed = db.write(|w| w.complete_category_creation(&closed, &fp(FP_A), &intent("A", "a")));
    assert!(matches!(&completed, CreationCompletion::Terminal(r) if r.state == "closed"), "{completed:?}");
    assert_eq!(db.count("SELECT COUNT(*) FROM project_asset_categories WHERE directory_slug = 'a'"), 0);
    // An issued operation closed by its owner is never admitted afterwards.
    let unused = op(2);
    db.issue(&unused, OWNER, &ledger::scope(7), GENERATION, DAY_MS);
    assert_eq!(node_close(&db, &unused, "issued"), 1);
    assert!(matches!(
        db.write(|w| w.admit_category_creation(&deliver(&unused, 7), &fp(FP_A))),
        CreationAdmission::Terminal(r) if r.state == "closed"
    ));
    // Native commit first: Close and the outgoing resolution match nothing.
    let committed = admitted(&mut db, 3, 7, FP_A);
    assert!(matches!(
        db.write(|w| w.complete_category_creation(&committed, &fp(FP_A), &intent("B", "b"))),
        CreationCompletion::Committed(_)
    ));
    assert_eq!(node_close(&db, committed.operation_id(), "accepted"), 0);
    assert_eq!(node_resolve(&db, committed.operation_id(), "committed"), 0);
    assert_eq!(node_resolve(&db, committed.operation_id(), "rejected"), 0);
    assert_eq!(db.ledger_row(committed.operation_id()).0, "committed");
    // An outgoing resolution first: the native completion replays it.
    let outgoing = admitted(&mut db, 4, 7, FP_A);
    assert_eq!(node_resolve(&db, outgoing.operation_id(), "rejected"), 1);
    assert!(matches!(
        db.write(|w| w.complete_category_creation(&outgoing, &fp(FP_A), &intent("C", "c"))),
        CreationCompletion::Terminal(r) if r.state == "rejected"
    ));
    // The generic cleanup statement removes only expired unused tickets;
    // an admitted or terminal row is never deleted.
    let expired = op(5);
    db.issue(&expired, OWNER, &ledger::scope(7), GENERATION, -1);
    let now = super::super::super::now_ms();
    let removed = db
        .conn()
        .execute(
            "DELETE FROM creation_operations WHERE state = 'issued' AND admission_deadline <= ?1
               AND operation_id IN (SELECT operation_id FROM creation_operations
                   WHERE state = 'issued' AND admission_deadline <= ?1 ORDER BY admission_deadline, operation_id LIMIT 25)",
            [now],
        )
        .unwrap();
    assert_eq!(removed, 1);
    let past = Claims::new(&expired, GENERATION, OWNER, ledger::OPERATION_TYPE, &ledger::scope(7), now - 1, Capability::Deliver).unwrap();
    assert_eq!(db.write(|w| w.admit_category_creation(&past, &fp(FP_A))), CreationAdmission::Expired);
    assert!(db.conn().execute("DELETE FROM creation_operations WHERE operation_id = ?1", [committed.operation_id()]).is_err());
    // Issuance of another operation for the same scope is independent.
    db.issue(&op(6), OWNER, &ledger::scope(7), GENERATION, DAY_MS);
    assert_eq!(db.ledger_row(committed.operation_id()).0, "committed");
}
