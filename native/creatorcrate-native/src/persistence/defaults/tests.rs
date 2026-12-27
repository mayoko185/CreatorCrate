use super::*;
use crate::persistence::creation::tests::Db;

const ASSETS: Page = Page::ProjectAssets;

/// Projects 7 and 9, an asset `a.png` and one of the archived project 8,
/// `old.zip`; no page default is saved.
fn db() -> Db {
    let db = Db::new();
    db.conn()
        .execute_batch(
            r##"DELETE FROM app_meta WHERE key LIKE 'page_defaults%';
               DELETE FROM project_page_default_scopes;
               INSERT INTO assets (project_id, relative_path, filename, extension, size_bytes, modified_at, is_present)
                   VALUES (8, 'old.ZIP', 'old.ZIP', 'ZIP', 1, '2026-01-01', 1);
               INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json)
                   VALUES (1, 'info', 'activity', 'scan', 'e', 'm', '{}');
               UPDATE app_meta SET value = '{"version":1,"entries":[{"value":"tbd","label":"TBD","color":"#111111"},{"value":"live","label":"Live","color":"#222222"}]}'
                   WHERE key = 'project_options.status_catalogue';"##,
        )
        .unwrap();
    db
}

fn one(value: &str) -> Option<Submitted> {
    Some(Submitted::One(value.to_owned()))
}

fn many(values: &[&str]) -> Option<Submitted> {
    Some(Submitted::Many(values.iter().map(|value| (*value).to_owned()).collect()))
}

/// Every option of `page` at its fallback, but for `chosen`.
fn values(page: Page, chosen: &[(&str, Option<Submitted>)]) -> Values {
    assert!(chosen.iter().all(|(name, _)| page.definitions().iter().any(|definition| definition.name == *name)));
    page.definitions()
        .iter()
        .map(|definition| match chosen.iter().find(|(name, _)| *name == definition.name) {
            Some((_, value)) => value.clone(),
            None => one(definition.fallback),
        })
        .collect()
}

fn meta(db: &Db, key: &str) -> Option<String> {
    db.text(&format!("SELECT value FROM app_meta WHERE key = '{key}'"))
}

/// Every row a change of page defaults could write.
fn rows(db: &Db) -> Option<String> {
    db.text(
        "SELECT COALESCE(group_concat(line, ' '), '') FROM (
             SELECT key || '=' || value AS line FROM app_meta WHERE key LIKE 'page_defaults%'
             UNION ALL SELECT project_id || page_key || option_key || '=' || value FROM project_page_defaults
             UNION ALL SELECT project_id || page_key || '=' || active_scope FROM project_page_default_scopes ORDER BY line)",
    )
}

fn refused(refusal: &Refusal) -> Vec<&'static str> {
    refusal.fields.iter().map(|field| field.field).collect()
}

#[test]
fn every_definition_is_named_once_and_its_fallback_is_a_value_it_can_have() {
    let mut db = db();
    let mut keys = Vec::new();
    for page in Page::EVERY {
        assert_eq!(Page::parse(page.name()), Some(page));
        assert!(page.definitions().len() <= OPTIONS);
        for definition in page.definitions() {
            assert_eq!(definition.path, format!("{}.{}", page.name(), definition.name));
            keys.push(definition.key);
        }
        if page != Page::NewProject {
            let checked = db.write(|w| w.checked(page, &values(page, &[]), false)).unwrap();
            assert!(checked.iter().zip(page.definitions()).all(|(value, definition)| value == definition.fallback), "{page:?}");
        }
    }
    let (count, generations) = (keys.len(), Page::EVERY.into_iter().filter_map(Page::generation_key).count());
    keys.sort_unstable();
    keys.dedup();
    assert_eq!((keys.len(), count, generations), (40, 40, 4));
}

#[test]
fn a_value_is_checked_against_the_catalogue_that_saves_it() {
    let mut db = db();
    let mut check = |page: Page, name: &'static str, value: Option<Submitted>| {
        let at = page.definitions().iter().position(|definition| definition.name == name).unwrap();
        db.write(|w| w.checked(page, &values(page, &[(name, value.clone())]), false)).map(|checked| checked[at].clone()).ok()
    };
    let stored = |text: &str| Some(text.to_owned());
    for (page, name, value, expected) in [
        (Page::Projects, "status", one("live"), stored(r#"["live"]"#)),
        (Page::Projects, "status", many(&["live", "archived", "live"]), stored(r#"["live","archived"]"#)),
        (Page::Projects, "status", many(&["all"]), stored("all")),
        (Page::Projects, "status", many(&["all", "live"]), None),
        (Page::Projects, "status", many(&[]), None),
        (Page::Projects, "status", one("gone"), None),
        (Page::Projects, "projectType", one("images"), stored(r#"["images"]"#)),
        (Page::Projects, "projectType", one("archived"), None),
        (Page::Projects, "tag", many(&["2", "1"]), stored(r#"["2","1"]"#)),
        (Page::Projects, "tag", one("01"), None),
        (Page::Projects, "tag", one("4"), None),
        (Page::Projects, "sort", one("title"), stored("title")),
        (Page::Projects, "sort", many(&["title"]), None),
        (Page::Projects, "sort", Some(Submitted::Unusable), None),
        (Page::Projects, "sort", None, None),
        // Archived projects have assets too, but the library shows none.
        (ASSETS, "extension", many(&["png", "zip"]), stored(r#"["png","zip"]"#)),
        (ASSETS, "extension", one("ZIP"), None),
        (Page::AssetViewer, "extension", one("png"), stored(r#"["png"]"#)),
        (Page::AssetViewer, "extension", one("zip"), None),
        (Page::AssetViewer, "category", many(&["uncategorized", "wip"]), stored(r#"["uncategorized","wip"]"#)),
        (Page::AssetViewer, "category", one("WIP"), None),
        (Page::Logs, "subsystem", one("scan"), stored("scan")),
        (Page::Logs, "subsystem", one("other"), None),
    ] {
        assert_eq!(check(page, name, value.clone()), expected, "{page:?} {name} {value:?}");
    }
    // Neither archived nor `all` is an option a new project is given here.
    for (value, allowed) in [("live", true), ("archived", false), ("all", false)] {
        let submitted: Values = vec![one(value), one("images")];
        assert_eq!(db.write(|w| w.checked(Page::NewProject, &submitted, false)).is_ok(), allowed, "{value}");
    }
}

#[test]
fn a_refused_save_names_each_option_and_writes_nothing() {
    let mut db = db();
    let before = rows(&db);
    let submitted = values(Page::Projects, &[("view", one("table")), ("status", one("gone")), ("tag", one("9"))]);
    let refusal = db.write(|w| w.save_page_defaults(Page::Projects, &submitted, Some(0), None)).unwrap_err();
    assert_eq!((refusal.code, refused(&refusal)), (INVALID, vec!["projects.view", "projects.status", "projects.tag"]));
    assert_eq!(rows(&db), before);
}

/// Of writes prepared from one generation one applies; the others are told
/// the current one. A reset fences and is fenced alike, also where it deletes
/// nothing.
#[test]
fn a_write_prepared_from_an_earlier_generation_is_refused_with_the_current_one() {
    let mut db = db();
    let page = Page::Calendar;
    let (list, grid) = (values(page, &[("view", one("list"))]), values(page, &[]));
    assert_eq!(db.write(|w| w.save_page_defaults(page, &list, Some(0), None)), Ok(Saved { generation: Some(1), changed: 1 }));
    let after = rows(&db);
    let conflict = |refusal: Refusal| (refusal.code, refusal.fields[0].field, refusal.fields[0].message.clone());
    let current = (CONFLICT, "generation", "1".to_owned());
    for expected in [Some(0), Some(2), None] {
        assert_eq!(conflict(db.write(|w| w.save_page_defaults(page, &grid, expected, None)).unwrap_err()), current);
        assert_eq!(conflict(db.write(|w| w.reset_page_defaults(page, expected)).unwrap_err()), current);
    }
    assert_eq!(rows(&db), after);
    let reset = db.write(|w| w.reset_page_defaults(page, Some(1))).unwrap();
    assert_eq!((reset.generation, reset.deleted, reset.changed), (Some(2), vec!["view", "status", "weekStart"], true));
    let again = db.write(|w| w.reset_page_defaults(page, Some(2))).unwrap();
    assert_eq!((again.generation, again.deleted.len(), again.changed), (Some(3), 0, false));
    assert_eq!(meta(&db, "page_defaults_generation.calendar").as_deref(), Some("3"));
    // The generations of other pages, and what is no generation at all.
    assert!(db.write(|w| w.save_page_defaults(Page::Releases, &values(Page::Releases, &[]), Some(0), None)).is_ok());
    db.conn().execute("UPDATE app_meta SET value = '1.5' WHERE key = 'page_defaults_generation.calendar'", []).unwrap();
    assert!(matches!(db.store.write(|w| w.reset_page_defaults(page, Some(1))), Err(PersistenceError::Conflict(_))));
}

/// Two writers from one generation, whichever the write owner takes first.
#[test]
fn of_a_concurrent_save_and_reset_exactly_one_applies() {
    for save_first in [true, false] {
        let mut db = db();
        let page = Page::AssetViewer;
        let mut other = crate::persistence::Store::open(&db.path).unwrap();
        let submitted = values(page, &[("order", one("desc"))]);
        let save = |store: &mut crate::persistence::Store| store.write(|w| w.save_page_defaults(page, &submitted, Some(0), None)).unwrap().is_ok();
        let reset = |store: &mut crate::persistence::Store| store.write(|w| w.reset_page_defaults(page, Some(0))).unwrap().is_ok();
        let applied = if save_first { [save(&mut db.store), reset(&mut other)] } else { [reset(&mut other), save(&mut db.store)] };
        assert_eq!(applied, [true, false]);
        assert_eq!(meta(&db, "page_defaults.asset_viewer.order").is_some(), save_first);
        assert_eq!(meta(&db, "page_defaults_generation.asset_viewer").as_deref(), Some("1"));
    }
}

/// A project's own values are the ones it uses only while its scope says so;
/// they outlast Global's use, and neither activation writes any.
#[test]
fn only_the_stored_scope_selects_whose_values_a_project_uses() {
    let mut db = db();
    db.conn()
        .execute("INSERT INTO project_page_defaults (project_id, page_key, option_key, value) VALUES (7, 'projectAssets', 'view', 'list')", [])
        .unwrap();
    // The row alone selects nothing.
    assert_eq!(
        db.write(|w| w.activate_page_scope(ASSETS, 7, Scope::Global)),
        Ok(Activated { previous: Scope::Global, active: Scope::Global })
    );
    assert_eq!(db.number("SELECT COUNT(*) FROM project_page_default_scopes"), 0, "a repeat writes nothing");
    let options = |db: &Db| db.text("SELECT group_concat(option_key || '=' || value) FROM project_page_defaults");
    assert_eq!(
        db.write(|w| w.activate_page_scope(ASSETS, 7, Scope::Project)),
        Ok(Activated { previous: Scope::Global, active: Scope::Project })
    );
    // The other eight stay without a row: they are Global's.
    assert_eq!(options(&db).as_deref(), Some("view=list"));
    // A Global save for a project uses Global from then on and keeps its rows.
    let submitted = values(ASSETS, &[("order", one("desc"))]);
    assert_eq!(
        db.write(|w| w.save_page_defaults(ASSETS, &submitted, None, Some((7, Scope::Global)))),
        Ok(Saved { generation: None, changed: 1 })
    );
    assert_eq!(options(&db).as_deref(), Some("view=list"));
    assert_eq!(db.text("SELECT active_scope FROM project_page_default_scopes WHERE project_id = 7").as_deref(), Some("global"));
    assert_eq!(db.write(|w| w.activate_page_scope(ASSETS, 70, Scope::Project)).unwrap_err().code, PROJECT_NOT_FOUND);
}

#[test]
fn a_projects_own_defaults_are_saved_and_reset_apart_from_every_other() {
    let mut db = db();
    let own = values(ASSETS, &[("view", one("list")), ("tag", many(&["1"]))]);
    for project in [7, 9] {
        let saved = db.write(|w| w.save_page_defaults(ASSETS, &own, None, Some((project, Scope::Project))));
        assert_eq!(saved, Ok(Saved { generation: None, changed: 9 }));
    }
    let global = values(ASSETS, &[("pageSize", one("all"))]);
    db.write(|w| w.save_page_defaults(ASSETS, &global, None, Some((9, Scope::Global)))).unwrap();
    db.write(|w| w.activate_page_scope(ASSETS, 9, Scope::Project)).unwrap();

    let reset = db.write(|w| w.reset_project_page_defaults(ASSETS, 7)).unwrap();
    let sorted = ["extension", "gridSize", "gridStyle", "listSize", "order", "pageSize", "sort", "tag", "view"];
    assert_eq!((reset.deleted.as_slice(), reset.changed, reset.previous), (&sorted[..], true, Some(Scope::Project)));
    let again = db.write(|w| w.reset_project_page_defaults(ASSETS, 7)).unwrap();
    assert_eq!((again.deleted.len(), again.changed, again.previous), (0, false, Some(Scope::Global)));
    // Global's and the other project's are as they were.
    assert_eq!(meta(&db, "page_defaults.project_assets.page_size").as_deref(), Some("all"));
    assert_eq!(db.number("SELECT COUNT(*) FROM project_page_defaults WHERE project_id = 9"), 9);
    assert_eq!(db.text("SELECT active_scope FROM project_page_default_scopes WHERE project_id = 9").as_deref(), Some("project"));
    // And a Global reset leaves every project's.
    let reset = db.write(|w| w.reset_page_defaults(ASSETS, None)).unwrap();
    assert_eq!((reset.generation, reset.deleted.len(), reset.previous), (None, 9, None));
    assert_eq!(db.number("SELECT COUNT(*) FROM project_page_defaults WHERE project_id = 9"), 9);
    assert_eq!(db.write(|w| w.reset_project_page_defaults(ASSETS, 70)).unwrap_err().code, PROJECT_NOT_FOUND);
}
