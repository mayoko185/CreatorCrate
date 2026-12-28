use std::fs;
use std::path::Path;

use super::*;
use crate::activation::Activations;
use crate::config::{self, Config, Loaded, WindowSize};
use crate::guard::MAIN;
use crate::origin::InstallOrigin;
use crate::settings_entry::SettingsEntry;
use crate::shell::addressed;
use crate::test_dir::TempDir;
use crate::vault::Vault;
use crate::vault::fake::FakeStore;

fn origin() -> InstallOrigin {
    InstallOrigin::parse("https://cc.example").unwrap()
}

fn launched(dir: &TempDir) -> Shell {
    Shell::new(dir.paths(), Vault::new(FakeStore::default()))
}

fn configured(dir: &TempDir) -> Shell {
    dir.paths().create().unwrap();
    let config = Config {
        saved_logins: vec![origin()],
        main_window: Some(WindowSize { width: 1000, height: 700, maximized: false }),
        ..Config::new(origin())
    };
    config::save(&dir.paths().config_file(), &config).unwrap();
    launched(dir)
}

fn on_disk(path: &Path) -> Config {
    match config::load(path) {
        Loaded::Configured(config) => config,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_choice_is_saved_and_the_next_launch_knows_it() {
    let dir = TempDir::new("dialogs-saved");
    let file = dir.paths().config_file();
    let shell = configured(&dir);
    let before = on_disk(&file);
    assert_eq!(shell.dialogs(), DialogsState { enabled: true, revision: 0 });
    for (step, enabled) in [false, true, false].into_iter().enumerate() {
        assert_eq!(shell.switch_dialogs(enabled), Ok(()));
        assert_eq!(shell.detached_dialogs_enabled(), enabled);
        assert_eq!(shell.dialogs().revision, step as u64 + 1);
        // And nothing else has changed.
        assert_eq!(on_disk(&file), Config { detached_dialogs_enabled: enabled, ..before.clone() });
        assert_eq!(launched(&dir).detached_dialogs_enabled(), enabled);
    }
    // Two windows have asked for the same.
    assert_eq!(shell.switch_dialogs(false), Ok(()));
    assert_eq!(shell.dialogs(), DialogsState { enabled: false, revision: 3 });
}

#[test]
fn a_choice_that_cannot_be_saved_does_not_count() {
    let dir = TempDir::new("dialogs-unsaved");
    let file = dir.paths().config_file();
    let shell = configured(&dir);
    shell.switch_dialogs(false).unwrap();
    let before = (shell.dialogs(), shell.state().config());
    // A directory in the file's place fails the save on every platform.
    let aside = file.with_extension("aside");
    fs::rename(&file, &aside).unwrap();
    fs::create_dir_all(file.join("occupied")).unwrap();

    assert_eq!(shell.switch_dialogs(true), Err(NOT_SAVED));
    assert_eq!((shell.dialogs(), shell.state().config()), before);
    // Nothing waits to be saved, so nobody has to hear about that later, or in another section.
    assert!(!shell.state().config_unsaved);
    assert!(!dir.paths().login_pause().exists());
    assert!(NOT_SAVED.contains("data folder, then try again"), "what the user can do");

    fs::remove_dir_all(&file).unwrap();
    fs::rename(&aside, &file).unwrap();
    assert!(!on_disk(&file).detached_dialogs_enabled);
    assert_eq!(shell.switch_dialogs(true), Ok(()));
    assert!(on_disk(&file).detached_dialogs_enabled);
}

/// A logout that also couldn't be saved still waits for the next chance.
#[test]
fn a_failed_choice_takes_nothing_else_back() {
    let dir = TempDir::new("dialogs-logout");
    let file = dir.paths().config_file();
    let shell = configured(&dir);
    fs::remove_file(&file).unwrap();
    fs::create_dir_all(file.join("occupied")).unwrap();
    let logout = "https://cc.example/logout".parse().unwrap();
    shell.update_login(|login, origin| login.submitted(MAIN, origin, &logout));
    assert_eq!(shell.switch_dialogs(false), Err(NOT_SAVED));
    assert!(shell.state().config_unsaved && shell.state().login.is_paused());
    assert!(dir.paths().login_pause().exists());
    fs::remove_dir_all(&file).unwrap();
    assert_eq!(shell.switch_dialogs(false), Ok(()));
    let saved = on_disk(&file);
    assert!(saved.auto_login_paused && !saved.detached_dialogs_enabled);
    assert!(!dir.paths().login_pause().exists());
}

#[test]
fn a_reset_turns_it_on_again_and_refuses_changes() {
    let dir = TempDir::new("dialogs-reset");
    let file = dir.paths().config_file();
    let shell = configured(&dir);
    shell.switch_dialogs(false).unwrap();
    let before = shell.dialogs().revision;
    shell.begin_reset(&Activations::default()).unwrap();
    fs::remove_file(&file).unwrap();
    for enabled in [false, true] {
        assert_eq!(shell.switch_dialogs(enabled), Err(RESETTING));
    }
    assert!(shell.detached_dialogs_enabled() && shell.dialogs().revision > before);
    assert!(!file.exists());
}

/// There is no page that could ask for it then, but a file would look like an installation.
#[test]
fn without_an_install_url_nothing_is_saved() {
    let dir = TempDir::new("dialogs-unconfigured");
    dir.paths().create().unwrap();
    let shell = launched(&dir);
    assert_eq!(shell.switch_dialogs(false), Err(NOT_SAVED));
    assert!(shell.detached_dialogs_enabled());
    assert!(!dir.paths().config_file().exists());
}

#[test]
fn every_window_hears_of_a_change_but_only_one_how_it_went() {
    let state = DialogsState { enabled: false, revision: 7 };
    let failed = DialogsResult { ok: false, text: NOT_SAVED };
    let message = Message::DetachedDialogs(DialogsView { state, result: Some(failed) });
    let mains = ["main-3", MAIN, "main-2"].map(str::to_owned).to_vec();
    let told: Vec<_> = addressed(mains, Some(MAIN), message)
        .into_iter()
        .map(|(label, message)| (label, serde_json::to_value(message).unwrap()))
        .collect();
    let expected = |result: serde_json::Value| {
        serde_json::json!({ "type": "detachedDialogs", "enabled": false, "revision": 7, "result": result })
    };
    assert_eq!(
        told,
        [
            ("main-3".to_owned(), expected(serde_json::Value::Null)),
            ("main-2".to_owned(), expected(serde_json::Value::Null)),
            // The last one, because its page then says so.
            (MAIN.to_owned(), expected(serde_json::json!({ "ok": false, "text": NOT_SAVED }))),
        ]
    );
}

/// A new page starts with what was known when its window opened, and then hears what is true.
#[test]
fn every_page_learns_the_choice_at_its_start_and_once_it_is_there() {
    let entry = SettingsEntry::new();
    for (enabled, revision) in [(true, 0), (false, 3)] {
        let script = entry.script(MAIN, &origin(), false, DialogsState { enabled, revision });
        let known = format!(r#""detachedDialogs":{{"enabled":{enabled},"revision":{revision}}}"#);
        assert_eq!(script.matches(&known).count(), 1);
    }
    let shell = include_str!("../../shell.rs").split("#[cfg(test)]\nmod tests").next().unwrap();
    let ready = shell.split_once("Event::Ready => {").unwrap().1.split_once("\n            }\n").unwrap().0;
    assert!(ready.contains("dialogs::show_in(&self.app, &self.label);"));
    let refresh = shell.split_once("Request::Refresh => {").unwrap().1.split_once("vec![").unwrap().0;
    assert!(refresh.contains("dialogs::show_in(app, &own_label);"));
    assert_eq!(shell.matches("dialogs::").count(), 4, "with `switch` and what is exported");
}

/// Saved before what a page has asked for is taken back, and without a word to the windows that are open.
#[test]
fn turning_it_off_closes_nothing() {
    let source = include_str!("../dialogs.rs");
    let switch = source.split_once("\npub(super) fn switch(").unwrap().1.split_once("\n}\n").unwrap().0;
    let at = |part: &str| switch.find(part).unwrap_or_else(|| panic!("{part}"));
    let saved = at("switch_dialogs(enabled)");
    assert!(saved < at("if switched.is_ok() && !enabled {"));
    assert!(at("if switched.is_ok() && !enabled {") < at("detached::disarm(app);"));
    assert!(at("detached::disarm(app);") < at("media::disarm(app);"));
    assert!(at("on_main_thread(app, ") < at("tell_everyone("));
    for never in ["close", "destroy", "retire", "forget"] {
        assert!(!source.contains(never), "{never}");
    }
}
