//! Drags files out of a Companion window into other applications, always as a copy.
//!
//! The two platforms need different entry points:
//!
//! - Windows: the page reports that the pointer has moved far enough, and `run` then takes
//!   over until the drag has ended.
//! - Linux: Wayland only accepts a drag that starts from a live input event, which has
//!   passed by the time the page could report it. The page therefore only says what a press
//!   would drag, and `DragSource` starts the drag itself when GTK reports the movement.
//!
//! Pages never pass paths. Callers look up the files for the identifiers a page may use.

use std::path::{Path, PathBuf};
use std::{fmt, fs};

#[cfg(any(target_os = "linux", test))]
mod gesture;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::DragSource;
#[cfg(windows)]
pub use windows::run;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragOutcome {
    /// The target took a copy. An upload it started may still be running or fail.
    Copied,
    /// The user stopped the drag, or released the button before it began. Wayland doesn't tell
    /// this from a release where nothing accepts files.
    Cancelled,
    /// The files were released where nothing accepts them.
    Rejected,
    /// No drag was started.
    ValidationFailed(InvalidSelection),
    /// The operating system couldn't start or finish the drag.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidSelection {
    Empty,
    Unavailable { file: PathBuf, reason: Unavailable },
    /// The caller knows more about its files. This is what to tell the user.
    Refused(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    NotAbsolute,
    Missing,
    NotAFile,
    Unreadable,
}

impl fmt::Display for InvalidSelection {
    /// Contains the name of the file but not where it is.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (file, reason) = match self {
            Self::Empty => return f.write_str("Select at least one file, then drag again."),
            Self::Unavailable { file, reason } => (file, reason),
            Self::Refused(message) => return f.write_str(message),
        };
        let name = file.file_name().unwrap_or_default().display();
        match reason {
            Unavailable::NotAbsolute => write!(f, "The location of “{name}” is incomplete."),
            Unavailable::Missing => write!(
                f,
                "“{name}” is missing. Restore it or remove it from the selection, then drag again."
            ),
            Unavailable::NotAFile => write!(
                f,
                "“{name}” isn’t a file. Remove it from the selection, then drag again."
            ),
            Unavailable::Unreadable => write!(
                f,
                "“{name}” can’t be read. Check its permissions and whether another app is using it, then drag again."
            ),
        }
    }
}

/// Files in the order in which the target receives them. All of them could be read a moment
/// ago, so that a drag never offers only a part of the selection.
#[derive(Debug)]
pub struct ValidatedFiles(Vec<PathBuf>);

impl ValidatedFiles {
    /// Opens every file, so it may block.
    pub fn new(files: &[PathBuf]) -> Result<Self, InvalidSelection> {
        if files.is_empty() {
            return Err(InvalidSelection::Empty);
        }
        for file in files {
            check(file).map_err(|reason| InvalidSelection::Unavailable {
                file: file.clone(),
                reason,
            })?;
        }
        Ok(Self(files.to_vec()))
    }
}

fn check(file: &Path) -> Result<(), Unavailable> {
    if !file.is_absolute() {
        return Err(Unavailable::NotAbsolute);
    }
    let unavailable = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound => Unavailable::Missing,
        _ => Unavailable::Unreadable,
    };
    // Before opening it, because opening a named pipe would wait for a writer.
    if !fs::metadata(file).map_err(unavailable)?.is_file() {
        return Err(Unavailable::NotAFile);
    }
    fs::File::open(file).map(drop).map_err(unavailable)
}

/// The content of `CF_HDROP`: a `DROPFILES` header, then each path in UTF-16 with its
/// terminator, then one more terminator.
#[cfg(any(windows, test))]
fn drop_files(paths: impl IntoIterator<Item = Vec<u16>>) -> Vec<u8> {
    const HEADER_SIZE: u32 = 20;
    let header = [
        HEADER_SIZE, // pFiles: where the paths begin
        0,           // pt.x
        0,           // pt.y
        0,           // fNC
        1,           // fWide: UTF-16
    ];
    let mut content: Vec<u8> = header.into_iter().flat_map(u32::to_le_bytes).collect();
    for path in paths {
        content.extend(path.into_iter().chain([0]).flat_map(u16::to_le_bytes));
    }
    content.extend([0, 0]);
    content
}

/// The content of `text/uri-list` as in RFC 2483.
#[cfg(any(target_os = "linux", test))]
fn uri_list(files: &[PathBuf]) -> String {
    files
        .iter()
        .map(|file| crate::open_locally::file_uri(file) + "\r\n")
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn wide(path: &str) -> Vec<u16> {
        path.encode_utf16().collect()
    }

    #[test]
    fn the_windows_payload_has_the_documented_layout() {
        let content = drop_files([wide(r"C:\a")]);
        let mut expected = vec![20, 0, 0, 0];
        expected.extend([0; 12]);
        expected.extend([1, 0, 0, 0]);
        expected.extend(b"C\0:\0\\\0a\0");
        expected.extend([0, 0, 0, 0]);
        assert_eq!(content, expected);
    }

    #[test]
    fn the_windows_payload_keeps_order_and_unicode() {
        let paths = [
            r"C:\z\02-café-日本語-🎨.png",
            r"C:\a\01 first.png",
            r"\\server\share\e\u{301}.txt",
        ];
        let content = drop_files(paths.map(wide));
        let units: Vec<u16> = content[20..]
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect();
        // 🎨 needs a surrogate pair.
        assert!(units.windows(2).any(|pair| pair == [0xD83C, 0xDFA8]));
        let text = String::from_utf16(&units).unwrap();
        assert_eq!(text, paths.join("\0") + "\0\0");
    }

    #[test]
    fn the_uri_list_is_encoded_ordered_and_ends_every_line() {
        let files = [
            "/tmp/02-café-日本語-🎨.png",
            "/tmp/a b%20#1?.png",
            "/tmp/line\r\nbreak.txt",
        ]
        .map(PathBuf::from);
        assert_eq!(
            uri_list(&files),
            "file:///tmp/02-caf%C3%A9-%E6%97%A5%E6%9C%AC%E8%AA%9E-%F0%9F%8E%A8.png\r\n\
             file:///tmp/a%20b%2520%231%3F.png\r\n\
             file:///tmp/line%0D%0Abreak.txt\r\n"
        );
        assert_eq!(uri_list(&files[1..2]), "file:///tmp/a%20b%2520%231%3F.png\r\n");
    }

    #[test]
    fn one_unusable_file_stops_the_whole_drag() {
        let dir = TempDir::new("drag-validation");
        let good = dir.path().join("good.txt");
        let locked = dir.path().join("locked.txt");
        fs::write(&good, "x").unwrap();
        fs::write(&locked, "x").unwrap();
        let _lock = make_unreadable(&locked);

        assert_eq!(
            ValidatedFiles::new(&[]).unwrap_err(),
            InvalidSelection::Empty
        );
        for (file, reason) in [
            (dir.path().join("missing.txt"), Unavailable::Missing),
            (dir.path().to_path_buf(), Unavailable::NotAFile),
            (dir.path().join("nul\0.txt"), Unavailable::Unreadable),
            (PathBuf::from("good.txt"), Unavailable::NotAbsolute),
            (locked, Unavailable::Unreadable),
        ] {
            let error = ValidatedFiles::new(&[good.clone(), file.clone()]).unwrap_err();
            assert_eq!(error, InvalidSelection::Unavailable { file, reason });
            let text = error.to_string();
            assert!(!text.contains(dir.path().to_str().unwrap()), "{text}");
        }
        assert_eq!(
            ValidatedFiles::new(&[good.clone(), good.clone()]).unwrap().0,
            [good.clone(), good]
        );
    }

    /// Lasts until the result is dropped.
    #[cfg(windows)]
    fn make_unreadable(file: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(file)
            .unwrap()
    }

    /// Doesn't stop root, so the tests must run as another user.
    #[cfg(unix)]
    fn make_unreadable(file: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
    }
}
