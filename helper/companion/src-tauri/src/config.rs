//! What Companion remembers about its installation. Never a username or password.

use std::path::Path;
use std::{fs, io};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::files::{self, Access};
use crate::origin::InstallOrigin;

const VERSION: u32 = 1;

/// How large the user has made a window of CreatorCrate, in CSS pixels, and without what surrounds the
/// page. `maximized` says whether it covers the screen instead, and the other two what it goes back to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maximized: bool,
}

impl WindowSize {
    /// Of a window that the user hasn't changed.
    pub const DEFAULT: Self = Self { width: 1280, height: 860, maximized: false };
    /// No window of CreatorCrate can be smaller.
    pub const MIN: (u32, u32) = (480, 400);
    /// Larger than any screen.
    const MAX: u32 = 16_384;

    /// `None` if no window ever had this size. One that is only too small becomes as small as possible.
    pub fn usable(self) -> Option<Self> {
        let is_possible = |length: u32| (1..=Self::MAX).contains(&length);
        (is_possible(self.width) && is_possible(self.height)).then(|| Self {
            width: self.width.max(Self::MIN.0),
            height: self.height.max(Self::MIN.1),
            maximized: self.maximized,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigFile {
    version: u32,
    install_origin: String,
    #[serde(default)]
    auto_login_paused: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    saved_login_origins: Vec<String>,
    /// These two are only preferences. They are read apart from the rest, see [`preference`].
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    main_window: Option<WindowSize>,
    #[serde(skip_deserializing, default = "default_true", skip_serializing_if = "is_true")]
    detached_dialogs_enabled: bool,
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub origin: InstallOrigin,
    /// The user logged out and hasn't signed in by hand since.
    pub auto_login_paused: bool,
    /// The servers for which the vault may contain a login. More than one if the address has
    /// changed. A reset needs this to leave nothing behind.
    pub saved_logins: Vec<InstallOrigin>,
    /// `None` until the user has changed the size of a window.
    pub main_window: Option<WindowSize>,
    /// Whether some of CreatorCrate's dialogs open in windows of their own, see
    /// [`detached`](crate::detached) and [`media`](crate::media).
    pub detached_dialogs_enabled: bool,
}

#[cfg(test)]
impl Config {
    /// What a new installation has.
    pub fn new(origin: InstallOrigin) -> Self {
        Self {
            origin,
            auto_login_paused: false,
            saved_logins: Vec::new(),
            main_window: None,
            detached_dialogs_enabled: true,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    Configured(Config),
    Missing,
    /// The file exists but cannot be read or trusted.
    Unusable,
}

pub fn load(path: &Path) -> Loaded {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Loaded::Missing,
        Err(_) => return Loaded::Unusable,
    };
    match serde_json::from_slice::<ConfigFile>(&bytes) {
        Ok(file) if file.version == VERSION => match InstallOrigin::parse(&file.install_origin) {
            Ok(origin) => Loaded::Configured(Config {
                origin,
                auto_login_paused: file.auto_login_paused,
                saved_logins: file
                    .saved_login_origins
                    .iter()
                    .filter_map(|origin| InstallOrigin::parse(origin).ok())
                    .collect(),
                main_window: main_window(&bytes),
                detached_dialogs_enabled: detached_dialogs_enabled(&bytes),
            }),
            Err(_) => Loaded::Unusable,
        },
        _ => Loaded::Unusable,
    }
}

/// Reads a part of the file on its own. If that is damaged, only the preference in it is lost, and
/// everything else counts as before. Not even a number that no type can hold gets in the way, because
/// whoever doesn't ask for it skips it.
fn preference<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    serde_json::from_slice(bytes).ok()
}

fn main_window(bytes: &[u8]) -> Option<WindowSize> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Part {
        // An object. A list of numbers could stand for a `WindowSize` as well.
        main_window: Map<String, Value>,
    }
    let Part { main_window } = preference(bytes)?;
    serde_json::from_value::<WindowSize>(main_window.into()).ok()?.usable()
}

fn detached_dialogs_enabled(bytes: &[u8]) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Part {
        detached_dialogs_enabled: bool,
    }
    preference(bytes).is_none_or(|part: Part| part.detached_dialogs_enabled)
}

/// Replaces the config in one step, so an interrupted save leaves the old file intact.
pub fn save(path: &Path, config: &Config) -> io::Result<()> {
    let contents = serde_json::to_vec_pretty(&ConfigFile {
        version: VERSION,
        install_origin: config.origin.to_string(),
        auto_login_paused: config.auto_login_paused,
        saved_login_origins: config.saved_logins.iter().map(InstallOrigin::to_string).collect(),
        main_window: config.main_window,
        detached_dialogs_enabled: config.detached_dialogs_enabled,
    })?;

    files::replace(path, &contents, Access::Default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn config(origin: &str) -> Config {
        Config::new(InstallOrigin::parse(origin).unwrap())
    }

    fn size(width: u32, height: u32, maximized: bool) -> Option<WindowSize> {
        Some(WindowSize { width, height, maximized })
    }

    /// What Companion makes of a file with this text.
    fn read(dir: &TempDir, text: &str) -> Loaded {
        let path = dir.paths().config_file();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        load(&path)
    }

    fn written(dir: &TempDir) -> Value {
        serde_json::from_slice(&fs::read(dir.paths().config_file()).unwrap()).unwrap()
    }

    #[test]
    fn saves_replaces_and_reloads_without_leftovers() {
        let dir = TempDir::new("roundtrip");
        let path = dir.paths().config_file();
        assert_eq!(load(&path), Loaded::Missing);

        for value in ["https://first.example", "http://second.example:3000"] {
            save(&path, &config(value)).unwrap();
            assert_eq!(load(&path), Loaded::Configured(config(value)));
        }
        let files: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(files.len(), 1, "temporary files must not remain");
    }

    #[test]
    fn files_of_earlier_versions_are_read_and_every_field_is_kept() {
        let dir = TempDir::new("config-fields");
        let path = dir.paths().config_file();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, br#"{"version":1,"installOrigin":"https://cc.example"}"#).unwrap();
        assert_eq!(load(&path), Loaded::Configured(config("https://cc.example")));

        let full = Config {
            auto_login_paused: true,
            saved_logins: vec![InstallOrigin::parse("https://old.example").unwrap()],
            ..config("https://cc.example")
        };
        save(&path, &full).unwrap();
        assert_eq!(load(&path), Loaded::Configured(full));
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            written,
            serde_json::json!({
                "version": 1,
                "installOrigin": "https://cc.example",
                "autoLoginPaused": true,
                "savedLoginOrigins": ["https://old.example"],
            })
        );
    }

    /// 0.10.0 and 0.11.0 wrote these files, and can read the new ones.
    #[test]
    fn files_without_preferences_have_the_usual_ones_and_stay_as_they_are() {
        let dir = TempDir::new("config-legacy");
        let legacy = serde_json::json!({
            "version": 1,
            "installOrigin": "https://cc.example",
            "autoLoginPaused": true,
            "savedLoginOrigins": ["https://cc.example"],
        });
        let Loaded::Configured(config) = read(&dir, &legacy.to_string()) else { panic!() };
        assert_eq!((config.main_window, config.detached_dialogs_enabled), (None, true));
        assert!(config.auto_login_paused);
        assert_eq!(config.saved_logins, [InstallOrigin::parse("https://cc.example").unwrap()]);
        save(&dir.paths().config_file(), &config).unwrap();
        assert_eq!(written(&dir), legacy);
    }

    #[test]
    fn preferences_are_kept_and_the_usual_ones_are_not_written() {
        let dir = TempDir::new("config-preferences");
        let path = dir.paths().config_file();
        for (main_window, detached_dialogs_enabled, expected) in [
            (None, true, serde_json::json!({})),
            (
                size(1000, 700, false),
                false,
                serde_json::json!({
                    "mainWindow": { "width": 1000, "height": 700 },
                    "detachedDialogsEnabled": false,
                }),
            ),
            (
                size(480, 16_384, true),
                true,
                serde_json::json!({ "mainWindow": { "width": 480, "height": 16_384, "maximized": true } }),
            ),
        ] {
            let config = Config { main_window, detached_dialogs_enabled, ..config("https://cc.example") };
            save(&path, &config).unwrap();
            assert_eq!(load(&path), Loaded::Configured(config));
            let mut file = written(&dir);
            for field in ["version", "installOrigin", "autoLoginPaused"] {
                assert!(file.as_object_mut().unwrap().remove(field).is_some(), "{field}");
            }
            assert_eq!(file, expected);
        }
    }

    /// The rest of the file has nothing to do with it.
    #[test]
    fn a_damaged_window_size_costs_nothing_but_itself() {
        let dir = TempDir::new("config-window");
        let read = |window: &str| {
            let text = format!(
                r#"{{"version":1,"installOrigin":"https://cc.example","autoLoginPaused":true,"mainWindow":{window},"savedLoginOrigins":["https://old.example"],"detachedDialogsEnabled":false}}"#
            );
            let Loaded::Configured(config) = read(&dir, &text) else { panic!("{window}") };
            assert_eq!(config.origin.to_string(), "https://cc.example", "{window}");
            assert_eq!(config.saved_logins.len(), 1, "{window}");
            assert!(config.auto_login_paused && !config.detached_dialogs_enabled, "{window}");
            config.main_window
        };
        for damaged in [
            "null",
            "true",
            "7",
            "1e999",
            r#""1280x860""#,
            "[]",
            "[1000,700,true]",
            "{}",
            r#"{"width":1000}"#,
            r#"{"width":"1000","height":700}"#,
            r#"{"width":1000.5,"height":700}"#,
            r#"{"width":-1000,"height":700}"#,
            r#"{"width":null,"height":700}"#,
            r#"{"width":1e999,"height":700}"#,
            r#"{"width":4294967296,"height":700}"#,
            r#"{"width":0,"height":700}"#,
            r#"{"width":1000,"height":0}"#,
            r#"{"width":16385,"height":700}"#,
            r#"{"width":1000,"height":4294967295}"#,
            r#"{"width":1000,"height":700,"maximized":1}"#,
            r#"{"width":1000,"height":700,"maximized":null}"#,
        ] {
            assert_eq!(read(damaged), None, "{damaged}");
        }
        for (window, expected) in [
            (r#"{"width":1000,"height":700}"#, size(1000, 700, false)),
            (r#"{"width":1000,"height":700,"maximized":true}"#, size(1000, 700, true)),
            (r#"{"width":1000,"height":700,"x":-5}"#, size(1000, 700, false)),
            (r#"{"width":1,"height":399}"#, size(480, 400, false)),
            (r#"{"width":16384,"height":16384}"#, size(16_384, 16_384, false)),
        ] {
            assert_eq!(read(window), expected, "{window}");
        }
    }

    #[test]
    fn a_damaged_switch_for_dialogs_is_on_and_costs_nothing_else() {
        let dir = TempDir::new("config-dialogs");
        for (value, expected) in
            [("true", true), ("false", false), ("0", true), ("null", true), (r#""false""#, true), ("1e999", true)]
        {
            let text = format!(
                r#"{{"version":1,"installOrigin":"https://cc.example","mainWindow":{{"width":1000,"height":700}},"detachedDialogsEnabled":{value}}}"#
            );
            let Loaded::Configured(config) = read(&dir, &text) else { panic!("{value}") };
            assert_eq!(config.detached_dialogs_enabled, expected, "{value}");
            assert_eq!(config.main_window, size(1000, 700, false), "{value}");
        }
    }

    #[test]
    fn untrustworthy_files_are_reported_and_can_be_replaced() {
        let dir = TempDir::new("corrupt");
        let path = dir.paths().config_file();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for contents in [
            &b""[..],
            b"{\"version\":1,\"installOrigin\":\"https://cc.exa",
            b"[]",
            b"\xff\xfe\x00",
            br#"{"version":1}"#,
            br#"{"version":2,"installOrigin":"https://cc.example"}"#,
            br#"{"version":1,"installOrigin":"javascript:alert(1)"}"#,
            br#"{"version":1,"installOrigin":"https://user:pass@cc.example"}"#,
            br#"{"version":1,"installOrigin":"file:///C:/secret"}"#,
        ] {
            fs::write(&path, contents).unwrap();
            assert_eq!(load(&path), Loaded::Unusable, "{contents:?}");
        }
        save(&path, &config("https://cc.example")).unwrap();
        assert_eq!(
            load(&path),
            Loaded::Configured(config("https://cc.example"))
        );
    }

    #[test]
    fn unreadable_file_is_unusable_and_failed_save_cleans_up() {
        let dir = TempDir::new("unreadable");
        let path = dir.paths().config_file();
        // A directory in the file's place fails both reading and renaming on every platform.
        fs::create_dir_all(path.join("occupied")).unwrap();
        assert_eq!(load(&path), Loaded::Unusable);
        assert!(save(&path, &config("https://cc.example")).is_err());
        let files: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(files.len(), 1, "temporary files must not remain");
    }
}
