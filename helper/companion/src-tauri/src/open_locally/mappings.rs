//! Which Linux folder holds the files of which Windows folder.
//!
//! CreatorCrate only knows the Windows path of its projects. On Linux the user tells
//! Companion where the same projects are mounted.

use std::path::Path;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use super::windows_path::{PathError, WindowsPath};
use crate::files::{self, Access};

const SCHEMA_VERSION: u32 = 1;

/// One mapping as text, the way it is stored and shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MappingText {
    pub windows_root: String,
    pub linux_mount: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MappingsFile {
    schema_version: u32,
    mappings: Vec<MappingText>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    windows_root: WindowsPath,
    linux_mount: String,
}

/// Valid mappings, none of whose Windows folders contains another.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mappings(Vec<Mapping>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MappingError {
    WindowsRoot(PathError),
    LinuxMount,
    /// One Windows folder contains the other, so a path could belong to both.
    Overlap,
    /// The mapping to be changed doesn't exist.
    Unknown,
    /// The file exists but can't be read or trusted. It stays as it is until the user saves
    /// or clears the mappings.
    Unusable,
    /// Companion is being reset.
    Resetting,
    NotSaved,
}

impl MappingError {
    pub fn message(self) -> &'static str {
        match self {
            Self::WindowsRoot(PathError::DriveRoot) => {
                "Enter a folder on the Windows drive, not the drive itself. Example: D:\\Projects"
            }
            Self::WindowsRoot(PathError::NetworkPath) => {
                "Network paths can’t be used. Enter the Windows projects path from CreatorCrate’s Open locally settings. Example: D:\\Projects"
            }
            Self::WindowsRoot(_) => {
                "Enter the Windows projects path from CreatorCrate’s Open locally settings. Example: D:\\Projects"
            }
            Self::LinuxMount => {
                "Enter the full path of the folder on this computer, without “..”. Example: /mnt/projects"
            }
            Self::Overlap => {
                "Another mapping already covers this Windows folder, or a folder inside it. Change or remove that mapping first."
            }
            Self::Unknown => "This mapping no longer exists.",
            Self::Unusable => {
                "The saved folder mappings can’t be read. Clear them, then add them again."
            }
            Self::Resetting => "Finish resetting Companion first.",
            Self::NotSaved => {
                "The folder mappings couldn’t be saved. Check that this computer has free disk space, then try again."
            }
        }
    }
}

impl Mapping {
    pub fn parse(text: &MappingText) -> Result<Self, MappingError> {
        Ok(Self {
            windows_root: WindowsPath::parse(&text.windows_root)
                .map_err(MappingError::WindowsRoot)?,
            linux_mount: normalize_mount(&text.linux_mount).ok_or(MappingError::LinuxMount)?,
        })
    }

    fn text(&self) -> MappingText {
        MappingText {
            windows_root: self.windows_root.to_string(),
            linux_mount: self.linux_mount.clone(),
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.windows_root.below(&other.windows_root).is_some()
            || other.windows_root.below(&self.windows_root).is_some()
    }
}

/// `None` unless this is an absolute path below `/` without `..`. The rules are the same on
/// every operating system, so `std::path` can't be used.
fn normalize_mount(path: &str) -> Option<String> {
    if !path.starts_with('/') || path.contains(char::is_control) {
        return None;
    }
    let mut normalized = String::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => return None,
            _ => {
                normalized.push('/');
                normalized.push_str(segment);
            }
        }
    }
    // The whole file system isn't a projects folder.
    (!normalized.is_empty()).then_some(normalized)
}

impl Mappings {
    pub fn parse(texts: &[MappingText]) -> Result<Self, MappingError> {
        let mut mappings = Self::default();
        for text in texts {
            mappings.add(Mapping::parse(text)?)?;
        }
        Ok(mappings)
    }

    pub fn texts(&self) -> Vec<MappingText> {
        self.0.iter().map(Mapping::text).collect()
    }

    pub fn add(&mut self, mapping: Mapping) -> Result<(), MappingError> {
        if self.0.iter().any(|other| other.overlaps(&mapping)) {
            return Err(MappingError::Overlap);
        }
        self.0.push(mapping);
        Ok(())
    }

    /// Replaces the mapping of exactly `windows_root` and keeps its position.
    pub fn update(&mut self, windows_root: &str, mapping: Mapping) -> Result<(), MappingError> {
        let index = self.position(windows_root)?;
        let mut others = self.0.iter().enumerate().filter(|(i, _)| *i != index);
        if others.any(|(_, other)| other.overlaps(&mapping)) {
            return Err(MappingError::Overlap);
        }
        self.0[index] = mapping;
        Ok(())
    }

    pub fn remove(&mut self, windows_root: &str) -> Result<(), MappingError> {
        let index = self.position(windows_root)?;
        self.0.remove(index);
        Ok(())
    }

    /// The Windows folders whose mapping in `self` isn't in `other` exactly like that.
    pub fn roots_missing_in(&self, other: &Self) -> Vec<WindowsPath> {
        let missing = self.0.iter().filter(|mapping| !other.0.contains(mapping));
        missing.map(|mapping| mapping.windows_root.clone()).collect()
    }

    fn position(&self, windows_root: &str) -> Result<usize, MappingError> {
        let root = WindowsPath::parse(windows_root).map_err(|_| MappingError::Unknown)?;
        self.0
            .iter()
            .position(|mapping| root.below(&mapping.windows_root).is_some_and(<[_]>::is_empty))
            .ok_or(MappingError::Unknown)
    }

    /// The Linux folder that `path` is in, and the names that lead from there to `path`.
    pub fn find<'a>(&'a self, path: &'a WindowsPath) -> Option<(&'a Path, &'a [String])> {
        self.0.iter().find_map(|mapping| {
            let rest = path.below(&mapping.windows_root)?;
            Some((Path::new(&mapping.linux_mount), rest))
        })
    }

    /// A missing file means that there are no mappings yet. Never changes the file.
    pub fn load(path: &Path) -> Result<Self, MappingError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err(MappingError::Unusable),
        };
        match serde_json::from_slice::<MappingsFile>(&bytes) {
            Ok(file) if file.schema_version == SCHEMA_VERSION => {
                match Self::parse(&file.mappings) {
                    // Someone edited the file. The user has to decide which one is right.
                    Err(MappingError::Overlap) => Err(MappingError::Overlap),
                    mappings => mappings.map_err(|_| MappingError::Unusable),
                }
            }
            _ => Err(MappingError::Unusable),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let contents = serde_json::to_vec_pretty(&MappingsFile {
            schema_version: SCHEMA_VERSION,
            mappings: self.texts(),
        })?;
        files::replace(path, &contents, Access::Private)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn text(windows_root: &str, linux_mount: &str) -> MappingText {
        MappingText {
            windows_root: windows_root.into(),
            linux_mount: linux_mount.into(),
        }
    }

    fn mappings(entries: &[(&str, &str)]) -> Result<Mappings, MappingError> {
        let texts: Vec<_> = entries.iter().map(|(root, mount)| text(root, mount)).collect();
        Mappings::parse(&texts)
    }

    fn find(mappings: &Mappings, path: &str) -> Option<String> {
        let path = WindowsPath::parse(path).unwrap();
        let (mount, rest) = mappings.find(&path)?;
        Some(format!("{}|{}", mount.to_str().unwrap(), rest.join("/")))
    }

    #[test]
    fn entries_are_normalized() {
        for (root, mount) in [
            (r"D:\Projects", "/mnt/projects"),
            (r"d:\Projects\", "/mnt/projects/"),
            ("D:/Projects/", "//mnt/./projects//"),
        ] {
            assert_eq!(
                mappings(&[(root, mount)]).unwrap().texts(),
                [text(r"D:\Projects", "/mnt/projects")]
            );
        }
    }

    #[test]
    fn invalid_entries_are_refused() {
        for root in [
            "", "D:", r"D:\", r"D:Projects", r"\Projects", r"\\nas\projects", r"\\?\D:\Projects",
            r"D:\a\..\b", r"D:\a:b", "D:\\a\n", "/mnt/projects",
        ] {
            assert!(
                matches!(
                    Mapping::parse(&text(root, "/mnt/a")),
                    Err(MappingError::WindowsRoot(_))
                ),
                "{root:?}"
            );
        }
        for mount in [
            "", "/", "//", "/.", "mnt/a", "~/a", "./a", r"D:\a", "/mnt/../etc", "/mnt/a/..",
            "/mnt/a\0", "/mnt/a\n",
        ] {
            assert_eq!(
                Mapping::parse(&text(r"D:\a", mount)),
                Err(MappingError::LinuxMount),
                "{mount:?}"
            );
        }
    }

    #[test]
    fn a_refused_windows_folder_is_explained() {
        for (root, expected) in [
            (r"D:\", "not the drive itself"),
            (r"\\nas\projects", "Network paths"),
            ("projects", "Windows projects path"),
        ] {
            let error = Mapping::parse(&text(root, "/mnt/a")).unwrap_err();
            assert!(error.message().contains(expected), "{root}");
        }
    }

    #[test]
    fn overlapping_roots_are_refused_in_either_order() {
        for (a, b) in [
            (r"D:\Projects", r"d:\PROJECTS\"),
            (r"D:\Projects", r"D:\Projects\ClientA"),
            (r"D:\Projects\ClientA", r"D:\projects"),
        ] {
            assert_eq!(
                mappings(&[(a, "/mnt/a"), (b, "/mnt/b")]),
                Err(MappingError::Overlap)
            );
        }
        let separate = [
            (r"D:\Projects", "/mnt/a"),
            (r"D:\Projects2", "/mnt/b"),
            (r"D:\Proj", "/mnt/c"),
            (r"E:\Projects", "/mnt/a"),
        ];
        assert_eq!(mappings(&separate).unwrap().texts().len(), 4);
    }

    #[test]
    fn a_path_is_found_only_below_its_exact_root() {
        let mappings = mappings(&[(r"D:\Proj", "/mnt/short"), (r"E:\Art\Work", "/srv/art")]).unwrap();
        for (path, expected) in [
            (r"D:\Proj", Some("/mnt/short|")),
            (r"d:\PROJ\Item\Final.png", Some("/mnt/short|Item/Final.png")),
            (r"D:\Projects\Item", None),
            (r"D:\Pro", None),
            (r"e:/art/WORK/x", Some("/srv/art|x")),
            (r"E:\Art", None),
            (r"F:\Proj\Item", None),
        ] {
            assert_eq!(find(&mappings, path).as_deref(), expected, "{path}");
        }
        assert_eq!(find(&Mappings::default(), r"D:\Proj"), None);
    }

    #[test]
    fn entries_can_be_changed_and_removed() {
        let mapping = |root, mount| Mapping::parse(&text(root, mount)).unwrap();
        let mut mappings = mappings(&[(r"D:\A", "/a"), (r"D:\B", "/b")]).unwrap();

        // Its own old root doesn't get in the way of a new one.
        mappings.update(r"d:\a\", mapping(r"D:\A\Sub", "/a/sub")).unwrap();
        assert_eq!(
            mappings.update(r"D:\A\Sub", mapping(r"D:\B\x", "/x")),
            Err(MappingError::Overlap)
        );
        assert_eq!(
            mappings.update(r"D:\A", mapping(r"D:\C", "/c")),
            Err(MappingError::Unknown)
        );
        assert_eq!(
            mappings.texts(),
            [text(r"D:\A\Sub", "/a/sub"), text(r"D:\B", "/b")]
        );
        assert_eq!(mappings.remove(r"D:\B\x"), Err(MappingError::Unknown));
        assert_eq!(mappings.remove(r"D:\"), Err(MappingError::Unknown));
        mappings.remove("D:/b").unwrap();
        assert_eq!(mappings.texts(), [text(r"D:\A\Sub", "/a/sub")]);
    }

    #[test]
    fn saves_replaces_and_reloads_without_leftovers() {
        let dir = TempDir::new("mappings-roundtrip");
        let path = dir.paths().open_locally_mappings();
        assert_eq!(Mappings::load(&path), Ok(Mappings::default()));

        for entries in [&[(r"D:\A", "/mnt/Größe")][..], &[(r"D:\A", "/a"), (r"D:\B", "/b")]] {
            let mappings = mappings(entries).unwrap();
            mappings.save(&path).unwrap();
            assert_eq!(Mappings::load(&path), Ok(mappings));
        }
        let files: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(files.len(), 1, "temporary files must not remain");

        let stored: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            stored,
            serde_json::json!({
                "schemaVersion": 1,
                "mappings": [
                    { "windowsRoot": r"D:\A", "linuxMount": "/a" },
                    { "windowsRoot": r"D:\B", "linuxMount": "/b" },
                ],
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn untrustworthy_files_are_reported_and_left_alone() {
        let dir = TempDir::new("mappings-corrupt");
        let path = dir.paths().open_locally_mappings();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let entry = |root: &str, mount: &str| serde_json::to_string(&text(root, mount)).unwrap();
        let file = |entries: &[String]| {
            format!(r#"{{"schemaVersion":1,"mappings":[{}]}}"#, entries.join(","))
        };
        for (contents, expected) in [
            (String::new(), MappingError::Unusable),
            ("[]".into(), MappingError::Unusable),
            (r#"{"schemaVersion":1,"mapp"#.into(), MappingError::Unusable),
            (r#"{"schemaVersion":1}"#.into(), MappingError::Unusable),
            (r#"{"schemaVersion":2,"mappings":[]}"#.into(), MappingError::Unusable),
            (file(&[entry(r"\\nas\a", "/a")]), MappingError::Unusable),
            (file(&[entry(r"D:\a", "/a/../b")]), MappingError::Unusable),
            (
                file(&[entry(r"D:\a", "/a"), entry(r"D:\A\b", "/b")]),
                MappingError::Overlap,
            ),
        ] {
            fs::write(&path, &contents).unwrap();
            assert_eq!(Mappings::load(&path), Err(expected), "{contents}");
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        }
        // Saving explicitly recovers.
        mappings(&[(r"D:\A", "/a")]).unwrap().save(&path).unwrap();
        assert!(Mappings::load(&path).is_ok());
    }

    #[test]
    fn a_failed_save_is_reported_and_cleans_up() {
        let dir = TempDir::new("mappings-unwritable");
        let path = dir.paths().open_locally_mappings();
        fs::create_dir_all(path.join("occupied")).unwrap();
        assert_eq!(Mappings::load(&path), Err(MappingError::Unusable));
        assert!(Mappings::default().save(&path).is_err());
        let files: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(files.len(), 1, "temporary files must not remain");
    }
}
