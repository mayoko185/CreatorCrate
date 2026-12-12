//! Contained creation of missing directories beneath an authorized root, such
//! as an output directory a processing destination names.
//!
//! A path is created one plain component at a time beneath the root's handle:
//! an existing component must be a directory reached without following a
//! symbolic link, and a missing one is created with `mkdirat` in the parent
//! just opened, then opened the same way. A component that appears
//! concurrently is accepted only if it is such a directory. Nothing is ever
//! removed or replaced, so a link or another entry in the way is refused and
//! left as it is.
//!
//! Ordinary empty directories carry no durable effect: one created before a
//! later step fails, stops or is cancelled stays, as the existing application
//! leaves it, and restricts nothing. Containment, links and the root itself
//! are handled exactly as by the contained reads; a later consequential
//! operation keeps its own checks, such as the mount comparison before a
//! replacement's capture.

use std::os::fd::{AsFd, OwnedFd};

use cap_std::fs::Dir;
use rustix::fs::{Mode, Stat};
use rustix::io::Errno;

use super::read::{Component, open_component};
use super::workspace::{ContainedRoot, Flow, FsError, FsErrorKind, classify, relative_path};

/// Directories are created as the existing application creates them, with
/// the process umask applied.
const DIRECTORY_MODE: u32 = 0o777;

/// Opens the directory at relative `path` beneath `root`, creating each
/// missing component. Returns the directory as a root for paths beneath it,
/// or `None` if `decide` stopped before a creation; directories already
/// created stay. `decide` is consulted before each `mkdirat`, never when
/// every component exists.
///
/// Refusals carry the shared classifications: `InvalidPath` for a path
/// `relative_path` refuses, `Link` for a symbolic link at any component,
/// `WrongType` for a component that is not a directory, `Denied`, and
/// `Unavailable` when the directory being worked in is gone or its storage
/// does not answer.
pub fn create_directories(
    root: &ContainedRoot,
    path: &str,
    mut decide: impl FnMut() -> Flow,
) -> Result<Option<ContainedRoot>, FsError> {
    relative_path(path)?;
    let what = format!("create directory {path}");
    let mut held: Option<OwnedFd> = None;
    let mut components = path.split('/').peekable();
    while let Some(name) = components.next() {
        let parent = held.as_ref().map_or(root.dir.as_fd(), |fd| fd.as_fd());
        let component = if components.peek().is_none() {
            Component::Directory
        } else {
            Component::Traverse
        };
        let opened = match open_component(parent, name, component, &what) {
            Err(error) if error.kind == FsErrorKind::Missing => {
                if decide() == Flow::Stop {
                    return Ok(None);
                }
                match rustix::fs::mkdirat(parent, name, Mode::from_raw_mode(DIRECTORY_MODE)) {
                    // Created concurrently: accepted below only if it is a
                    // directory reached without following a link.
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(missing_parent(root, classify(&what, e.into()))),
                }
                open_component(parent, name, component, &what)
            }
            opened => opened,
        };
        held = Some(opened.map_err(|error| missing_parent(root, error))?);
    }
    let dir = held.expect("a validated path has at least one component");
    Ok(Some(ContainedRoot::from_dir(Dir::from_std_file(dir.into()))))
}

/// Requires the directory at relative `path` beneath `root`, opened without
/// following a link, to be the entry `found`, a no-follow lookup of that
/// path, and to hold no entries; it reads only. An emptiness check is valid
/// only where nothing else may add an entry until the directory is moved or
/// removed, such as immediately before an admitted capture's rename, so
/// `found` binds it to the entry that is then moved: another entry now at
/// `path` (a different device or inode) is `Changed`, and a directory that
/// holds anything is `NotEmpty`.
pub fn require_empty(root: &ContainedRoot, path: &str, found: &Stat) -> Result<(), FsError> {
    let opened = root.open_directory_nofollow(path)?;
    let stat = rustix::fs::fstat(&opened.dir)
        .map_err(|e| classify(format_args!("observe directory {path}"), e.into()))?;
    if stat.st_dev != found.st_dev || stat.st_ino != found.st_ino {
        return Err(FsError::new(
            FsErrorKind::Changed,
            format!("directory {path}: it is no longer the entry that was looked up"),
        ));
    }
    match opened.entries()?.next() {
        None => Ok(()),
        Some(Ok(_)) => Err(FsError::new(
            FsErrorKind::NotEmpty,
            format!("directory {path} is not empty"),
        )),
        Some(Err(error)) => Err(error),
    }
}

/// A name missing beneath a directory that is itself gone or unreachable says
/// nothing about the name.
fn missing_parent(root: &ContainedRoot, error: FsError) -> FsError {
    match error.kind {
        FsErrorKind::Missing => root.check_present().err().unwrap_or(error),
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;

    fn root(scratch: &Scratch) -> ContainedRoot {
        ContainedRoot::open_ambient(&scratch.subdir("root")).unwrap()
    }

    #[test]
    fn missing_directories_are_created_and_existing_ones_reused() {
        let scratch = Scratch::new();
        let root = root(&scratch);
        let base = scratch.path.join("root");
        std::fs::create_dir(base.join("out")).unwrap();
        std::fs::write(base.join("out/kept.txt"), "kept").unwrap();

        let mut decisions = 0;
        let created = create_directories(&root, "out/a/b", || {
            decisions += 1;
            Flow::Continue
        })
        .unwrap()
        .unwrap();
        // Consulted once per created component, never for the existing one.
        assert_eq!(decisions, 2);
        assert!(base.join("out/a/b").is_dir());
        // The result is the created directory itself.
        created.dir.write("x.txt", "x").unwrap();
        assert_eq!(std::fs::read_to_string(base.join("out/a/b/x.txt")).unwrap(), "x");

        // Existing directories are opened, not created again.
        create_directories(&root, "out/a/b", || panic!("nothing to create"))
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read_to_string(base.join("out/kept.txt")).unwrap(), "kept");

        // A stop before a creation creates nothing further; what exists stays.
        assert!(create_directories(&root, "out/c/d", || Flow::Stop).unwrap().is_none());
        assert!(!base.join("out/c").exists());
    }

    #[test]
    fn unsafe_paths_links_and_conflicting_entries_are_refused_and_kept() {
        let scratch = Scratch::new();
        let root = root(&scratch);
        let base = scratch.path.join("root");
        let outside = scratch.subdir("outside");
        std::fs::write(base.join("file"), "file").unwrap();
        std::os::unix::fs::symlink(&outside, base.join("link")).unwrap();
        std::fs::create_dir(base.join("inside")).unwrap();
        std::os::unix::fs::symlink("inside", base.join("relative")).unwrap();

        let refused = |path: &str| {
            create_directories(&root, path, || Flow::Continue)
                .err()
                .unwrap_or_else(|| panic!("{path} was accepted"))
                .kind
        };
        for path in ["", "/abs", "a/../b", "a//b", "./a", "a\\b"] {
            assert_eq!(refused(path), FsErrorKind::InvalidPath, "{path:?}");
        }
        assert_eq!(refused("link"), FsErrorKind::Link);
        assert_eq!(refused("link/new"), FsErrorKind::Link);
        assert_eq!(refused("relative/new"), FsErrorKind::Link);
        assert_eq!(refused("file"), FsErrorKind::WrongType);
        assert_eq!(refused("file/new"), FsErrorKind::WrongType);

        // Nothing was created through a link or in place of an entry.
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
        assert!(std::fs::read_dir(base.join("inside")).unwrap().next().is_none());
        assert_eq!(std::fs::read_to_string(base.join("file")).unwrap(), "file");
    }

    #[test]
    fn only_the_looked_up_empty_directory_is_accepted_as_empty() {
        let scratch = Scratch::new();
        let root = root(&scratch);
        let base = scratch.path.join("root");
        std::fs::create_dir(base.join("empty")).unwrap();
        std::fs::create_dir(base.join("full")).unwrap();
        std::fs::write(base.join("full/page.png"), b"x").unwrap();
        let lookup = |name: &str| {
            rustix::fs::statat(&root.dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW).unwrap()
        };

        let empty = lookup("empty");
        require_empty(&root, "empty", &empty).unwrap();
        let full = lookup("full");
        assert_eq!(require_empty(&root, "full", &full).unwrap_err().kind, FsErrorKind::NotEmpty);
        // The name now holds another directory than the one looked up, which
        // still exists elsewhere, so the two cannot share an inode.
        std::fs::rename(base.join("empty"), base.join("moved")).unwrap();
        std::fs::create_dir(base.join("empty")).unwrap();
        assert_eq!(require_empty(&root, "empty", &empty).unwrap_err().kind, FsErrorKind::Changed);
        assert!(base.join("full/page.png").exists());
    }

    #[test]
    fn a_root_whose_storage_is_gone_is_unavailable() {
        let scratch = Scratch::new();
        let gone = scratch.subdir("gone");
        let root = ContainedRoot::open_ambient(&gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();
        let Err(error) = create_directories(&root, "a/b", || Flow::Continue) else {
            panic!("created beneath a removed root");
        };
        assert_eq!(error.kind, FsErrorKind::Unavailable, "{error}");
    }
}
