//! Small files that are always written as a whole.

use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::{fs, process};

/// Who may read a new file on Linux. On Windows the directory decides.
#[derive(Clone, Copy)]
pub enum Access {
    Default,
    /// Only the user.
    Private,
}

/// Replaces `path` in one step, so an interrupted save leaves the old file intact.
pub fn replace(path: &Path, contents: &[u8], access: Access) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let temporary = temporary(path, process::id()).ok_or(io::ErrorKind::InvalidInput)?;
    let result =
        write_synced(&temporary, contents, access).and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Deletes a file and what interrupted calls of [`replace`] left behind. Other files stay.
pub fn remove(path: &Path) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    let mut result = Ok(());
    for entry in entries {
        let found = entry?.path();
        if belongs_to(path, &found)
            && let Err(error) = fs::remove_file(&found)
            && error.kind() != io::ErrorKind::NotFound
        {
            result = Err(error);
        }
    }
    result
}

/// Whether [`remove`] would find anything. If that can't be told, it counts as found.
pub fn exists(path: &Path) -> bool {
    match path.parent().map(fs::read_dir) {
        Some(Ok(mut entries)) => {
            entries.any(|entry| entry.map_or(true, |entry| belongs_to(path, &entry.path())))
        }
        Some(Err(error)) => error.kind() != io::ErrorKind::NotFound,
        None => false,
    }
}

fn belongs_to(path: &Path, found: &Path) -> bool {
    found == path || is_temporary(path, found)
}

fn temporary(path: &Path, process: u32) -> Option<PathBuf> {
    let mut name = path.file_name()?.to_owned();
    name.push(format!(".{process}.tmp"));
    Some(path.with_file_name(name))
}

/// Whether [`replace`] in any process could have created `found` for `path`.
fn is_temporary(path: &Path, found: &Path) -> bool {
    let process = found
        .file_stem()
        .filter(|_| found.extension() == Some(OsStr::new("tmp")))
        .and_then(|stem| Path::new(stem).extension()?.to_str()?.parse().ok());
    process.is_some_and(|process| temporary(path, process).as_deref() == Some(found))
}

fn write_synced(path: &Path, contents: &[u8], access: Access) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    match access {
        Access::Default => {}
        Access::Private => {
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        }
    }
    // An interrupted earlier process with the same ID may have left one.
    let _ = fs::remove_file(path);
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}
