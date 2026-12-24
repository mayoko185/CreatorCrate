//! Finds the file or folder a path stands for and makes sure that it is what was asked for.
//!
//! Only existing folders and regular files get through, because the operating system would
//! run a program or script that is "opened" like a folder.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{fs, io};

use super::failure::Failure;
use super::mappings::{MappingError, Mappings};
use super::request::Mode;
use super::windows_path::{WindowsPath, same_name};

/// On Windows the path is used as it is.
#[cfg(windows)]
pub fn on_windows(path: &WindowsPath, mode: Mode) -> Result<PathBuf, Failure> {
    // Windows drops these characters, which would open something with another name.
    if path.segments().iter().any(|name| name.ends_with(['.', ' '])) {
        return Err(Failure::AmbiguousPath);
    }
    let target = PathBuf::from(path.to_string());
    check_type(&target, mode)?;
    Ok(target)
}

/// On Linux the user's mappings tell where the path is.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn on_linux(mappings_file: &Path, path: &WindowsPath, mode: Mode) -> Result<PathBuf, Failure> {
    if path.has_repeated_separators() {
        return Err(Failure::AmbiguousPath);
    }
    let mappings = Mappings::load(mappings_file).map_err(|error| match error {
        MappingError::Overlap => Failure::MappingsOverlap,
        _ => Failure::MappingsUnusable,
    })?;
    let (mount, names) = mappings.find(path).ok_or(Failure::NoMapping)?;
    below_mount(mount, names, mode)
}

/// Returns the canonical path of what `names` lead to. It is always inside `mount`, whatever
/// symbolic links there are.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn below_mount(mount: &Path, names: &[String], mode: Mode) -> Result<PathBuf, Failure> {
    let mount = fs::canonicalize(mount)
        .ok()
        .filter(|mount| mount.is_dir())
        .ok_or(Failure::MountUnavailable)?;
    let mut target = mount.clone();
    target.extend(names);
    match fs::canonicalize(&target) {
        Ok(found) if !found.starts_with(&mount) => Err(Failure::OutsideMount),
        Ok(found) => {
            check_type(&found, mode)?;
            Ok(found)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(why_missing(&mount, names)),
        Err(error) => Err(classify(&error)),
    }
}

/// Follows `names` as far as they exist. Doesn't look at anything outside `mount`.
fn why_missing(mount: &Path, names: &[String]) -> Failure {
    let mut folder = mount.to_owned();
    for name in names {
        match fs::canonicalize(folder.join(name)) {
            Ok(found) if found.starts_with(mount) => folder = found,
            Ok(_) => return Failure::OutsideMount,
            Err(_) => {
                let Ok(entries) = fs::read_dir(&folder) else {
                    return Failure::NotFound;
                };
                let siblings: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
                // The folder a drive gets mounted on usually exists all the time.
                if siblings.is_empty() && folder == mount {
                    return Failure::MountUnavailable;
                }
                return if has_other_case(name, &siblings) {
                    Failure::DifferentCase
                } else {
                    Failure::NotFound
                };
            }
        }
    }
    Failure::NotFound
}

fn has_other_case(name: &str, siblings: &[OsString]) -> bool {
    siblings
        .iter()
        .filter_map(|sibling| sibling.to_str())
        .any(|sibling| sibling != name && same_name(sibling, name))
}

fn check_type(target: &Path, mode: Mode) -> Result<(), Failure> {
    let metadata = fs::metadata(target).map_err(|error| classify(&error))?;
    match mode {
        Mode::OpenFolder if !metadata.is_dir() => Err(Failure::NotAFolder),
        Mode::SelectFile if !metadata.is_file() => Err(Failure::NotAFile),
        _ => Ok(()),
    }
}

fn classify(error: &io::Error) -> Failure {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Failure::NotFound,
        _ => Failure::Inaccessible,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn names(path: &str) -> Vec<String> {
        path.split('/').filter(|name| !name.is_empty()).map(str::to_owned).collect()
    }

    /// `mount/Item/Final.png` and, next to `mount`, `outside/secret.txt`.
    fn projects(dir: &TempDir) -> (PathBuf, PathBuf) {
        let mount = dir.path().join("mount");
        let outside = dir.path().join("outside");
        fs::create_dir_all(mount.join("Item")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(mount.join("Item/Final.png"), "x").unwrap();
        fs::write(outside.join("secret.txt"), "x").unwrap();
        (mount, outside)
    }

    /// A junction on Windows, because symbolic links need special rights there.
    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .args([link, target])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_must_exist_and_have_the_requested_type() {
        let dir = TempDir::new("target-windows");
        let (mount, _) = projects(&dir);
        fs::write(mount.join("run.exe"), "MZ").unwrap();
        fs::write(mount.join("run.lnk"), "x").unwrap();
        let resolve = |name: &str, mode| {
            let path = format!(r"{}\{name}", mount.display());
            on_windows(&WindowsPath::parse(&path).unwrap(), mode)
        };
        use Mode::*;
        assert_eq!(resolve("Item", OpenFolder), Ok(mount.join("Item")));
        let file = Ok(mount.join(r"Item\Final.png"));
        assert_eq!(resolve(r"Item\Final.png", SelectFile), file);
        assert_eq!(resolve("Item", SelectFile), Err(Failure::NotAFile));
        for name in [r"Item\Final.png", "run.exe", "run.lnk"] {
            assert_eq!(resolve(name, OpenFolder), Err(Failure::NotAFolder), "{name}");
        }
        for name in ["Missing", r"Missing\a", r"Item\Final.png\a"] {
            for mode in [OpenFolder, SelectFile] {
                assert_eq!(resolve(name, mode), Err(Failure::NotFound), "{name}");
            }
        }
        // Windows would open `Item` for all of these.
        for name in ["Item.", "Item ", "Item. ."] {
            assert_eq!(resolve(name, OpenFolder), Err(Failure::AmbiguousPath), "{name}");
        }
    }

    #[test]
    fn mapped_paths_must_exist_and_have_the_requested_type() {
        let dir = TempDir::new("target-mapped");
        let (mount, _) = projects(&dir);
        let canonical = fs::canonicalize(&mount).unwrap();
        let resolve = |path: &str, mode| below_mount(&mount, &names(path), mode);
        use Mode::*;
        assert_eq!(resolve("", OpenFolder), Ok(canonical.clone()));
        assert_eq!(resolve("Item", OpenFolder), Ok(canonical.join("Item")));
        assert_eq!(
            resolve("Item/Final.png", SelectFile),
            Ok(canonical.join("Item").join("Final.png"))
        );
        assert_eq!(resolve("Item", SelectFile), Err(Failure::NotAFile));
        assert_eq!(resolve("Item/Final.png", OpenFolder), Err(Failure::NotAFolder));
        for path in ["Missing", "Missing/a", "Item/other.png"] {
            assert_eq!(resolve(path, SelectFile), Err(Failure::NotFound), "{path}");
        }
        assert_eq!(resolve("Item/Final.png/a", SelectFile), Err(Failure::NotFound));
    }

    #[test]
    fn an_absent_or_empty_mount_is_told_apart_from_a_missing_file() {
        let dir = TempDir::new("target-unmounted");
        let (mount, _) = projects(&dir);
        let item = names("Item");
        for unusable in [mount.join("absent"), mount.join("Item/Final.png")] {
            assert_eq!(
                below_mount(&unusable, &item, Mode::OpenFolder),
                Err(Failure::MountUnavailable)
            );
        }
        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert_eq!(
            below_mount(&empty, &item, Mode::OpenFolder),
            Err(Failure::MountUnavailable)
        );
        assert!(below_mount(&empty, &[], Mode::OpenFolder).is_ok());
    }

    #[test]
    fn links_may_not_lead_out_of_the_mount() {
        let dir = TempDir::new("target-links");
        let (mount, outside) = projects(&dir);
        // A name that starts like the mount isn't inside it.
        let similar = dir.path().join("mount-other");
        fs::create_dir(&similar).unwrap();
        link_folder(&outside, &mount.join("escape"));
        link_folder(&similar, &mount.join("similar"));
        link_folder(&mount.join("Item"), &mount.join("inside"));
        let resolve = |path: &str, mode| below_mount(&mount, &names(path), mode);
        for (path, mode) in [
            ("escape", Mode::OpenFolder),
            ("escape", Mode::SelectFile),
            ("similar", Mode::OpenFolder),
            ("escape/secret.txt", Mode::SelectFile),
            // Doesn't reveal what exists out there.
            ("escape/missing.txt", Mode::SelectFile),
        ] {
            assert_eq!(resolve(path, mode), Err(Failure::OutsideMount), "{path}");
        }
        let item = fs::canonicalize(mount.join("Item")).unwrap();
        assert_eq!(resolve("inside", Mode::OpenFolder), Ok(item.clone()));

        // The mount itself may be a link.
        let linked = dir.path().join("linked");
        link_folder(&mount, &linked);
        assert_eq!(below_mount(&linked, &names("Item"), Mode::OpenFolder), Ok(item));
    }

    #[test]
    fn a_name_in_other_case_is_mentioned_but_not_opened() {
        let siblings = ["final.PNG", "other.png"].map(OsString::from);
        assert!(has_other_case("Final.png", &siblings));
        assert!(!has_other_case("other.png", &siblings));
        assert!(!has_other_case("Final.jpg", &siblings));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_in_other_case_is_reported_on_a_case_sensitive_file_system() {
        let dir = TempDir::new("target-case");
        let (mount, _) = projects(&dir);
        for path in ["item", "ITEM/Final.png", "Item/final.png"] {
            assert_eq!(
                below_mount(&mount, &names(path), Mode::SelectFile),
                Err(Failure::DifferentCase),
                "{path}"
            );
        }
    }

    #[test]
    fn mappings_decide_where_a_path_is() {
        let dir = TempDir::new("target-mappings");
        let file = dir.paths().open_locally_mappings();
        let resolve = |path: &str| {
            let path = WindowsPath::parse(path).unwrap();
            on_linux(&file, &path, Mode::OpenFolder)
        };
        assert_eq!(resolve(r"D:\Projects\Item"), Err(Failure::NoMapping));

        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{").unwrap();
        assert_eq!(resolve(r"D:\Projects\Item"), Err(Failure::MappingsUnusable));
        fs::write(
            &file,
            r#"{"schemaVersion":1,"mappings":[
                {"windowsRoot":"D:\\Proj","linuxMount":"/companion-test-absent/a"},
                {"windowsRoot":"d:\\proj\\x","linuxMount":"/companion-test-absent/b"}]}"#,
        )
        .unwrap();
        assert_eq!(resolve(r"D:\Proj\Item"), Err(Failure::MappingsOverlap));
        fs::write(
            &file,
            r#"{"schemaVersion":1,"mappings":[
                {"windowsRoot":"D:\\Proj","linuxMount":"/companion-test-absent/a"}]}"#,
        )
        .unwrap();
        assert_eq!(resolve(r"D:\Projects\Item"), Err(Failure::NoMapping));
        assert_eq!(resolve(r"d:\proj\Item"), Err(Failure::MountUnavailable));
        assert_eq!(resolve(r"D:\Proj\\Item"), Err(Failure::AmbiguousPath));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_mapped_path_is_translated_from_end_to_end() {
        let dir = TempDir::new("target-end-to-end");
        let (mount, _) = projects(&dir);
        let file = dir.paths().open_locally_mappings();
        let text = super::super::mappings::MappingText {
            windows_root: r"D:\Projects\".into(),
            linux_mount: mount.to_str().unwrap().into(),
        };
        Mappings::parse(&[text]).unwrap().save(&file).unwrap();
        let path = WindowsPath::parse(r"d:\PROJECTS\Item\Final.png").unwrap();
        assert_eq!(
            on_linux(&file, &path, Mode::SelectFile),
            Ok(fs::canonicalize(mount.join("Item/Final.png")).unwrap())
        );
    }
}
