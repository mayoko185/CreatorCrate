//! What Companion remembers about its installation. Never a username or password.

use std::path::Path;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::files::{self, Access};
use crate::origin::InstallOrigin;

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigFile {
    version: u32,
    install_origin: String,
    #[serde(default)]
    auto_login_paused: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    saved_login_origins: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub origin: InstallOrigin,
    /// The user logged out and hasn't signed in by hand since.
    pub auto_login_paused: bool,
    /// The servers for which the vault may contain a login. More than one if the address has
    /// changed. A reset needs this to leave nothing behind.
    pub saved_logins: Vec<InstallOrigin>,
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
            }),
            Err(_) => Loaded::Unusable,
        },
        _ => Loaded::Unusable,
    }
}

/// Replaces the config in one step, so an interrupted save leaves the old file intact.
pub fn save(path: &Path, config: &Config) -> io::Result<()> {
    let contents = serde_json::to_vec_pretty(&ConfigFile {
        version: VERSION,
        install_origin: config.origin.to_string(),
        auto_login_paused: config.auto_login_paused,
        saved_login_origins: config.saved_logins.iter().map(InstallOrigin::to_string).collect(),
    })?;

    files::replace(path, &contents, Access::Default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn config(origin: &str) -> Config {
        Config {
            origin: InstallOrigin::parse(origin).unwrap(),
            auto_login_paused: false,
            saved_logins: Vec::new(),
        }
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
