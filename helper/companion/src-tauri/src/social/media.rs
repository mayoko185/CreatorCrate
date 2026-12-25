//! Where the files of a post are, and the originals among them.
//!
//! Originals belong to the user. Nothing in Social Poster ever changes or deletes them, and
//! this module only opens them for reading.

use std::fs;
use std::path::{Path, PathBuf};

use super::api::Asset;
use super::failure::MediaFailure;
use super::trust::Folder;
#[cfg(target_os = "linux")]
use super::trust::is_mounted_path;
use crate::open_locally::failure::Failure as OpenFailure;
use crate::open_locally::request::Mode;
use crate::open_locally::resolve;
use crate::open_locally::windows_path::WindowsPath;
use crate::paths::Paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaProvenance {
    /// The user's original file.
    Local,
    /// A download that belongs to Companion.
    Staged,
}

/// A file that was there and complete when this was created.
#[derive(Clone, PartialEq, Eq)]
pub struct Media {
    pub path: PathBuf,
    pub provenance: MediaProvenance,
}

/// Paths must not end up in diagnostic messages.
impl std::fmt::Debug for Media {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Media({:?}, [redacted])", self.provenance)
    }
}

/// An original file and the folder of its project. The user hasn't necessarily allowed it.
#[derive(Clone, PartialEq, Eq)]
pub struct Original {
    pub folder: Folder,
    pub path: PathBuf,
}

impl std::fmt::Debug for Original {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Original([redacted])")
    }
}

impl Original {
    /// Looks for `asset` on this computer, on Linux with the mappings of Open locally.
    pub fn find(paths: &Paths, asset: &Asset) -> Result<Self, MediaFailure> {
        let named = asset.windows_path.as_deref().ok_or(MediaFailure::Missing)?;
        let file = WindowsPath::parse(named)
            .ok()
            .filter(|file| !file.has_repeated_separators())
            .ok_or(MediaFailure::Unsafe)?;
        // The server sends both. Together they tell which folder the project is in.
        let folder = file.without_end(&asset.relative_path).ok_or(MediaFailure::Unsafe)?;
        let path = resolve(paths, &file, Mode::SelectFile).map_err(reason)?;
        let folder = locate(paths, folder)?;
        check_inside(Path::new(&folder.location()), &path)?;
        check_file(&path, asset.size)?;
        Ok(Self { folder, path })
    }
}

/// Looks for a folder on this computer, on Linux with the mappings of Open locally.
fn locate(paths: &Paths, windows: WindowsPath) -> Result<Folder, MediaFailure> {
    let root = resolve(paths, &windows, Mode::OpenFolder).map_err(reason)?;
    // On Linux the links have been followed. On Windows the folder itself mustn't be one.
    let metadata = fs::symlink_metadata(&root).map_err(|error| missing(&error))?;
    if is_redirected(&metadata) {
        return Err(MediaFailure::Unsafe);
    }
    Ok(Folder {
        mounted: mounted(&root)?,
        windows,
    })
}

/// The folder that the folder of a project is in, which usually has all the projects. The user
/// can allow it instead of asking for each of them.
///
/// `None` if that would be a whole drive or, on Linux, more than the user has mapped. Also if a
/// link leads to the project, because trust in the folder around it wouldn't cover that.
pub fn folder_around(paths: &Paths, project: &Folder) -> Option<Folder> {
    let around = locate(paths, project.windows.parent()?).ok()?;
    around.covers(project).then_some(around)
}

/// Whether this is still where the name of the folder leads.
pub fn is_unchanged(paths: &Paths, folder: &Folder) -> bool {
    locate(paths, folder.windows.clone()).is_ok_and(|now| now == *folder)
}

fn reason(failure: OpenFailure) -> MediaFailure {
    match failure {
        OpenFailure::NotFound
        | OpenFailure::DifferentCase
        | OpenFailure::MountUnavailable
        | OpenFailure::NoMapping => MediaFailure::Missing,
        _ => MediaFailure::Unsafe,
    }
}

#[cfg(windows)]
fn mounted(_: &Path) -> Result<Option<String>, MediaFailure> {
    Ok(None)
}

/// `root` is canonical here. The whole file system can't be a folder of projects, even if a
/// link on the way leads there.
#[cfg(target_os = "linux")]
fn mounted(root: &Path) -> Result<Option<String>, MediaFailure> {
    let root = root.to_str().filter(|root| is_mounted_path(root));
    root.map(|root| Some(root.to_owned())).ok_or(MediaFailure::Unsafe)
}

/// No part of the way from `root` to `path` may be a link of any kind, not even one that stays
/// inside, as in the older helper.
#[cfg(windows)]
pub fn check_inside(root: &Path, path: &Path) -> Result<(), MediaFailure> {
    let below = path.strip_prefix(root).map_err(|_| MediaFailure::Unsafe)?;
    let mut current = root.to_owned();
    if is_link(&current)? {
        return Err(MediaFailure::Unsafe);
    }
    for name in below {
        current.push(name);
        if is_link(&current)? {
            return Err(MediaFailure::Unsafe);
        }
    }
    let canonical = |path: &Path| fs::canonicalize(path).map_err(|_| MediaFailure::Unsafe);
    if canonical(path)?.starts_with(canonical(root)?) {
        Ok(())
    } else {
        Err(MediaFailure::Unsafe)
    }
}

/// Both are canonical here, so links have already been followed.
#[cfg(target_os = "linux")]
pub fn check_inside(root: &Path, path: &Path) -> Result<(), MediaFailure> {
    if path != root && path.starts_with(root) {
        Ok(())
    } else {
        Err(MediaFailure::Unsafe)
    }
}

/// Whether this is a link, a junction or something else that Windows may redirect.
#[cfg(windows)]
fn is_link(path: &Path) -> Result<bool, MediaFailure> {
    let metadata = fs::symlink_metadata(path).map_err(|error| missing(&error))?;
    Ok(is_redirected(&metadata))
}

#[cfg(windows)]
pub fn is_redirected(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & REPARSE_POINT != 0
}

#[cfg(target_os = "linux")]
pub fn is_redirected(metadata: &fs::Metadata) -> bool {
    metadata.is_symlink()
}

fn missing(error: &std::io::Error) -> MediaFailure {
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => MediaFailure::Missing,
        _ => MediaFailure::Unsafe,
    }
}

/// Whether this is a readable file of exactly this size. The path itself may not be a link.
pub fn check_file(path: &Path, size: u64) -> Result<(), MediaFailure> {
    let metadata = fs::symlink_metadata(path).map_err(|error| missing(&error))?;
    if is_redirected(&metadata) || !metadata.is_file() {
        return Err(MediaFailure::Unsafe);
    }
    // What was opened counts, not what the name led to before.
    let opened = fs::File::open(path).map_err(|error| missing(&error))?;
    let metadata = opened.metadata().map_err(|_| MediaFailure::Unsafe)?;
    if !metadata.is_file() {
        return Err(MediaFailure::Unsafe);
    }
    if metadata.len() != size {
        return Err(MediaFailure::SizeMismatch);
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::social::api::Role;
    use crate::test_dir::{TempDir, link_folder};

    pub fn asset(id: u64, name: &str, size: u64) -> Asset {
        Asset {
            id,
            role: Role::Primary,
            name: name.into(),
            extension: ".png".into(),
            mime_type: "image/png".into(),
            size,
            relative_path: format!("final/{name}"),
            windows_path: None,
        }
    }

    /// A project folder below `dir`, and how a server would name it. On Linux a mapping leads
    /// from there to the folder.
    pub fn project(dir: &TempDir, name: &str) -> (PathBuf, String) {
        let projects = dir.path().join("projects");
        let folder = projects.join(name);
        fs::create_dir_all(folder.join("final")).unwrap();
        #[cfg(windows)]
        let named = folder.to_str().unwrap().to_owned();
        #[cfg(target_os = "linux")]
        let named = {
            map(dir, &projects);
            format!(r"D:\Projects\{name}")
        };
        (folder, named)
    }

    #[cfg(target_os = "linux")]
    pub fn map(dir: &TempDir, mount: &Path) {
        use crate::open_locally::mappings::{MappingText, Mappings};

        let mapping = MappingText {
            windows_root: r"D:\Projects".into(),
            linux_mount: mount.to_str().unwrap().into(),
        };
        let mappings = Mappings::parse(&[mapping]).unwrap();
        mappings.save(&dir.paths().open_locally_mappings()).unwrap();
    }

    fn at(folder: &str, name: &str, size: u64) -> Asset {
        Asset {
            windows_path: Some(format!(r"{folder}\final\{name}")),
            ..asset(1, name, size)
        }
    }

    #[test]
    fn an_original_is_found_with_the_folder_of_its_project() {
        let dir = TempDir::new("media-find");
        let (folder, named) = project(&dir, "Größe 猫");
        fs::write(folder.join("final/a.png"), "12345").unwrap();
        let found = Original::find(&dir.paths(), &at(&named, "a.png", 5)).unwrap();
        assert_eq!(fs::read(&found.path).unwrap(), b"12345");
        assert!(found.folder.windows.to_string().ends_with(r"\Größe 猫"));
        assert!(found.folder.location().ends_with("Größe 猫"));
        assert!(!format!("{found:?}").contains("Größe"), "paths aren't for messages");
    }

    #[test]
    fn whatever_is_not_exactly_the_described_file_is_refused() {
        use MediaFailure::*;
        let dir = TempDir::new("media-refuse");
        let (folder, named) = project(&dir, "Item");
        fs::write(folder.join("final/a.png"), "12345").unwrap();
        fs::create_dir_all(folder.join("final/folder.png")).unwrap();
        fs::write(folder.join("outside.png"), "12345").unwrap();
        let find = |asset: &Asset| Original::find(&dir.paths(), asset).unwrap_err();
        assert_eq!(find(&at(&named, "a.png", 4)), SizeMismatch);
        assert_eq!(find(&at(&named, "missing.png", 5)), Missing);
        assert_eq!(find(&at(&named, "folder.png", 0)), Unsafe);
        assert_eq!(find(&asset(1, "a.png", 5)), Missing);
        for path in [
            format!(r"{named}\final\..\outside.png"),
            format!(r"{named}\outside.png"),
            format!(r"{named}\\final\a.png"),
            r"\\nas\share\final\a.png".into(),
            r"\\?\D:\Projects\final\a.png".into(),
            r"final\a.png".into(),
            r"D:\final\a.png".into(),
            String::new(),
        ] {
            let mut asset = asset(1, "a.png", 5);
            asset.windows_path = Some(path.clone());
            assert_eq!(find(&asset), Unsafe, "{path}");
        }
        for relative in ["", "../final/a.png", "/final/a.png", "final/b.png"] {
            let mut asset = at(&named, "a.png", 5);
            asset.relative_path = relative.into();
            assert_eq!(find(&asset), Unsafe, "{relative}");
        }
    }

    #[test]
    fn links_do_not_lead_out_of_the_project() {
        let dir = TempDir::new("media-links");
        let (folder, named) = project(&dir, "Item");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("a.png"), "12345").unwrap();
        fs::remove_dir(folder.join("final")).unwrap();
        link_folder(&outside, &folder.join("final"));
        let found = Original::find(&dir.paths(), &at(&named, "a.png", 5));
        assert_eq!(found, Err(MediaFailure::Unsafe));

        // A project that is somewhere else as a whole.
        let elsewhere = dir.path().join("projects").join("Linked");
        fs::create_dir_all(outside.join("final")).unwrap();
        fs::write(outside.join("final/a.png"), "12345").unwrap();
        link_folder(&outside, &elsewhere);
        let named = named.replace("Item", "Linked");
        let found = Original::find(&dir.paths(), &at(&named, "a.png", 5));
        assert_eq!(found, Err(MediaFailure::Unsafe));
    }

    #[test]
    fn the_folder_around_a_project_is_found_unless_a_link_leads_to_the_project() {
        let dir = TempDir::new("media-around");
        let (folder, named) = project(&dir, "000006-slug");
        fs::write(folder.join("final/a.png"), "12345").unwrap();
        let own = Original::find(&dir.paths(), &at(&named, "a.png", 5)).unwrap().folder;
        let around = folder_around(&dir.paths(), &own).unwrap();
        let expected = named.strip_suffix(r"\000006-slug").unwrap();
        assert_eq!(around.windows, WindowsPath::parse(expected).unwrap());
        assert!(around.location().ends_with("projects"));
        assert!(around.covers(&own) && !own.covers(&around));
        assert!(is_unchanged(&dir.paths(), &around));

        // The project is somewhere else, so the folder around its name has nothing to do with it.
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        link_folder(&outside, &dir.path().join("projects").join("Linked"));
        let linked = WindowsPath::parse(&named.replace("000006-slug", "Linked")).unwrap();
        let linked = locate(&dir.paths(), linked);
        assert!(linked.map_or(true, |linked| folder_around(&dir.paths(), &linked).is_none()));
    }

    #[cfg(windows)]
    #[test]
    fn a_whole_drive_is_never_the_folder_around_a_project() {
        let dir = TempDir::new("media-drive");
        // It exists on every computer. Nothing in it is looked at.
        let windows = WindowsPath::parse(&std::env::var("SystemRoot").unwrap()).unwrap();
        let project = locate(&dir.paths(), windows).unwrap();
        assert_eq!(folder_around(&dir.paths(), &project), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_folder_around_a_project_is_never_above_the_mapped_one() {
        use crate::open_locally::mappings::{MappingText, Mappings};

        let dir = TempDir::new("media-mount");
        let projects = dir.path().join("mnt/projects");
        fs::create_dir_all(projects.join("Item")).unwrap();
        let canonical = fs::canonicalize(&projects).unwrap().to_str().unwrap().to_owned();
        let around = |windows: &str, linux: &Path| {
            let mapping = MappingText {
                windows_root: windows.into(),
                linux_mount: linux.to_str().unwrap().into(),
            };
            let mappings = Mappings::parse(&[mapping]).unwrap();
            mappings.save(&dir.paths().open_locally_mappings()).unwrap();
            let item = WindowsPath::parse(r"D:\All\Projects\Item").unwrap();
            let project = locate(&dir.paths(), item).unwrap();
            folder_around(&dir.paths(), &project).map(|folder| folder.location())
        };
        // Equal to the mapped folder, or inside it.
        assert_eq!(around(r"D:\All\Projects", &projects), Some(canonical.clone()));
        fs::rename(&projects, dir.path().join("mnt/Projects")).unwrap();
        let inside = around(r"D:\All", &dir.path().join("mnt")).unwrap();
        assert!(inside.ends_with("/mnt/Projects"));
        // The project is the mapped folder itself.
        let item = dir.path().join("mnt/Projects/Item");
        assert_eq!(around(r"D:\All\Projects\Item", &item), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_whole_file_system_is_no_folder_of_projects() {
        assert_eq!(mounted(Path::new("/")), Err(MediaFailure::Unsafe));
        assert_eq!(mounted(Path::new("/mnt")), Ok(Some("/mnt".into())));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_changed_mapping_leads_to_another_folder() {
        let dir = TempDir::new("media-remapped");
        let (folder, named) = project(&dir, "Item");
        fs::write(folder.join("final/a.png"), "12345").unwrap();
        let before = Original::find(&dir.paths(), &at(&named, "a.png", 5)).unwrap();
        let other = dir.path().join("other");
        fs::create_dir_all(other.join("Item/final")).unwrap();
        fs::write(other.join("Item/final/a.png"), "54321").unwrap();
        map(&dir, &other);
        let after = Original::find(&dir.paths(), &at(&named, "a.png", 5)).unwrap();
        assert_ne!(before.folder, after.folder);
        assert_eq!(before.folder.windows, after.folder.windows);
    }
}
