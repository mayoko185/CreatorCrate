//! Persisted installation address.

use std::io::{self, Write};
use std::path::Path;
use std::{fs, process};

use serde::{Deserialize, Serialize};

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
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let contents = serde_json::to_vec_pretty(&ConfigFile {
        version: VERSION,
        install_origin: origin.to_string(),
    })?;

    let temporary = path.with_extension(format!("json.{}.tmp", process::id()));
    let result = write_synced(&temporary, &contents).and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Deletes the config and what interrupted saves left behind. Other files stay.
pub fn remove(path: &Path) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    let mut result = Ok(());
    for entry in entries {
        let found = entry?.path();
        if (found == path || is_temporary(path, &found))
            && let Err(error) = fs::remove_file(&found)
            && error.kind() != io::ErrorKind::NotFound
        {
            result = Err(error);
        }
    }
    result
}

/// Whether [`save`] of any process could have created `path` for `config`.
fn is_temporary(config: &Path, path: &Path) -> bool {
    let process = path
        .extension()
        .filter(|extension| *extension == "tmp")
        .and_then(|_| Path::new(path.file_stem()?).extension())
        .and_then(|process| process.to_str());
    process.is_some_and(|process| {
        process.bytes().all(|byte| byte.is_ascii_digit())
            && path == config.with_extension(format!("json.{process}.tmp"))
    })
}

fn write_synced(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(contents)?;
    file.sync_all()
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
