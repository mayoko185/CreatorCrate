//! Persisted installation address.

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
}

#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    Configured(InstallOrigin),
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
            Ok(origin) => Loaded::Configured(origin),
            Err(_) => Loaded::Unusable,
        },
        _ => Loaded::Unusable,
    }
}

/// Replaces the config in one step, so an interrupted save leaves the old file intact.
pub fn save(path: &Path, origin: &InstallOrigin) -> io::Result<()> {
    let contents = serde_json::to_vec_pretty(&ConfigFile {
        version: VERSION,
        install_origin: origin.to_string(),
    })?;

    files::replace(path, &contents, Access::Default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn origin(value: &str) -> InstallOrigin {
        InstallOrigin::parse(value).unwrap()
    }

    #[test]
    fn saves_replaces_and_reloads_without_leftovers() {
        let dir = TempDir::new("roundtrip");
        let path = dir.paths().config_file();
        assert_eq!(load(&path), Loaded::Missing);

        for value in ["https://first.example", "http://second.example:3000"] {
            save(&path, &origin(value)).unwrap();
            assert_eq!(load(&path), Loaded::Configured(origin(value)));
        }
        let files: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(files.len(), 1, "temporary files must not remain");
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
        save(&path, &origin("https://cc.example")).unwrap();
        assert_eq!(
            load(&path),
            Loaded::Configured(origin("https://cc.example"))
        );
    }

    #[test]
    fn unreadable_file_is_unusable_and_failed_save_cleans_up() {
        let dir = TempDir::new("unreadable");
        let path = dir.paths().config_file();
        // A directory in the file's place fails both reading and renaming on every platform.
        fs::create_dir_all(path.join("occupied")).unwrap();
        assert_eq!(load(&path), Loaded::Unusable);
        assert!(save(&path, &origin("https://cc.example")).is_err());
        let files: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(files.len(), 1, "temporary files must not remain");
    }
}
