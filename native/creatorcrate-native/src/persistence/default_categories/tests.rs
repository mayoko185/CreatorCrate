use super::*;
use crate::persistence::creation::tests::Db;

/// The categories in their order, with their positions.
fn listed(db: &Db) -> String {
    db.text("SELECT group_concat(directory_slug || display_order || enabled) FROM (SELECT * FROM asset_category_defaults ORDER BY display_order, id)")
        .unwrap()
}

fn id_of(db: &Db, slug: &str) -> i64 {
    db.number(&format!("SELECT id FROM asset_category_defaults WHERE directory_slug = '{slug}'"))
}

fn fields(refusal: &Refusal) -> Vec<(&str, &str)> {
    refusal.fields.iter().map(|field| (field.field, field.message.as_str())).collect()
}

#[test]
fn a_category_is_added_last_with_a_slug_no_other_has() {
    let mut db = Db::new();
    // A gap in the positions is not a place.
    db.conn().execute("DELETE FROM asset_category_defaults WHERE directory_slug = 'wip'", []).unwrap();
    let added = db.write(|w| w.add_default_category("  Line art ", "line-art", false)).unwrap();
    assert_eq!((added.display_name.as_str(), added.directory_slug.as_deref(), added.enabled), ("Line art", Some("line-art"), false));
    assert_eq!(listed(&db), "final01,krz21,wm31,wm-lq41,line-art50");
    let taken = db.write(|w| w.add_default_category("Again", "final", true)).unwrap_err();
    assert_eq!((taken.code, fields(&taken)), (CATEGORY_SLUG_TAKEN, vec![("directorySlug", SLUG_TAKEN_MESSAGE)]));
    let invalid = db.write(|w| w.add_default_category(" ", "con", true)).unwrap_err();
    let expected = vec![("displayName", "Display name is required."), ("directorySlug", "Directory slug must not be a reserved device name.")];
    assert_eq!((invalid.code, fields(&invalid)), (CATEGORY_INVALID, expected));
    db.conn().execute("DELETE FROM asset_category_defaults", []).unwrap();
    db.write(|w| w.add_default_category("First", "first", true)).unwrap();
    assert_eq!(listed(&db), "first01");
}

#[test]
fn an_edit_applies_only_to_the_details_it_was_made_from() {
    let mut db = Db::new();
    let id = id_of(&db, "wip");
    let mut edit = |id: i64, name: &str, slug: &str, reviewed: [&str; 2]| db.write(|w| w.edit_default_category(id, name, slug, reviewed));
    assert_eq!(edit(id, "Work", "work", ["WIP", "wip"]), Ok(()));
    // Someone else's edit came first, also one of case alone.
    assert_eq!(edit(id, "Other", "other", ["WIP", "wip"]).unwrap_err().code, STALE);
    assert_eq!(edit(id, "Other", "other", ["work", "work"]).unwrap_err().code, STALE);
    assert_eq!(edit(id, "Work", "final", ["Work", "work"]).unwrap_err().code, CATEGORY_SLUG_TAKEN);
    assert_eq!(edit(999, "Work", "none", ["Work", "work"]).unwrap_err().code, NOT_FOUND);
    assert_eq!(edit(id, "", "work", ["Work", "work"]).unwrap_err().code, CATEGORY_INVALID);
    assert_eq!(db.text(&format!("SELECT display_name || directory_slug FROM asset_category_defaults WHERE id = {id}")).as_deref(), Some("Workwork"));
    assert_eq!(db.write(|w| w.enable_default_category(id, false)), Ok(()));
    assert_eq!(listed(&db), "final01,work10,krz21,wm31,wm-lq41");
    assert_eq!(db.write(|w| w.enable_default_category(999, true)).unwrap_err().code, NOT_FOUND);
}

#[test]
fn an_order_names_every_category_exactly_once() {
    let mut db = Db::new();
    let mut ids: Vec<i64> = ["final", "wip", "krz", "wm", "wm-lq"].map(|slug| id_of(&db, slug)).into();
    ids.reverse();
    assert_eq!(db.write(|w| w.reorder_default_categories(&ids)), Ok(5));
    assert_eq!(listed(&db), "wm-lq01,wm11,krz21,wip31,final41");
    let twice = [&ids[..4], &ids[..1]].concat();
    let foreign = [&ids[..4], &[999]].concat();
    for (order, message) in [
        (&ids[..4], "Global category order must contain every current global category exactly once."),
        (&foreign, "Global category order must contain every current global category exactly once."),
        (&twice, "Global category order must not contain duplicate IDs."),
        (&[ids.as_slice(), &[999]].concat(), "Global category order must contain every current global category exactly once."),
    ] {
        let refusal = db.write(|w| w.reorder_default_categories(order)).unwrap_err();
        assert_eq!((refusal.code, fields(&refusal)), (ORDER_INVALID, vec![("orderedCategoryIds", message)]));
    }
    assert_eq!(listed(&db), "wm-lq01,wm11,krz21,wip31,final41");
}

/// Only the default goes: no project's category, and no setting naming it.
#[test]
fn a_deletion_tells_which_settings_named_the_category() {
    let mut db = Db::new();
    db.conn()
        .execute_batch(
            "INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled) VALUES (7, 'WIP', 'wip', 0, 1);
             UPDATE app_meta SET value = 'wip' WHERE key = 'asset_browser.default_category';
             INSERT INTO app_meta (key, value) VALUES ('preview.default_category', 'krz') ON CONFLICT(key) DO UPDATE SET value = 'krz';",
        )
        .unwrap();
    for (slug, browser_default, preview_category) in [("wip", true, false), ("krz", false, true), ("wm", false, false)] {
        let id = id_of(&db, slug);
        let deleted = db.write(|w| w.delete_default_category(id)).unwrap();
        assert_eq!((deleted.category.id, deleted.category.directory_slug.as_deref()), (id, Some(slug)));
        assert_eq!((deleted.browser_default, deleted.preview_category), (browser_default, preview_category), "{slug}");
        assert_eq!(db.write(|w| w.delete_default_category(id)).unwrap_err().code, NOT_FOUND);
    }
    assert_eq!(listed(&db), "final01,wm-lq41");
    assert_eq!(db.number("SELECT COUNT(*) FROM project_asset_categories WHERE directory_slug = 'wip'"), 1);
    assert_eq!(db.text("SELECT value FROM app_meta WHERE key = 'asset_browser.default_category'").as_deref(), Some("wip"));
    // Without a setting of its own nothing names the category.
    db.conn().execute("DELETE FROM app_meta WHERE key IN ('asset_browser.default_category', 'preview.default_category')", []).unwrap();
    let id = id_of(&db, "final");
    let deleted = db.write(|w| w.delete_default_category(id)).unwrap();
    assert_eq!((deleted.browser_default, deleted.preview_category), (false, false));
}

#[test]
fn a_slug_no_directory_can_have_is_not_repeated() {
    let mut db = Db::new();
    let long = "a".repeat(SLUG_BYTES + 1);
    let added = db.write(|w| w.add_default_category("Long", &long, true)).unwrap();
    assert_eq!(added.directory_slug, None);
    assert_eq!(db.number("SELECT MAX(LENGTH(directory_slug)) FROM asset_category_defaults"), SLUG_BYTES as i64 + 1);
}
