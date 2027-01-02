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
//! leaves it, and restricts nothing. An exclusive direct-child creation
//! ([`create_exclusive`]) is different: it never accepts an existing entry,
//! tells a directory it created apart from a collision, a definite refusal
//! and an outcome it cannot know, and is the physical half of the durable
//! `create_directory` effect, whose only undo is the empty-only removal of
//! the directory it created ([`remove_empty_child`]). Containment, links and the root itself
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

/// What an exclusive direct-child creation established
/// ([`create_exclusive`]). Only `Created` says the directory now at the name
/// is one this call made.
#[derive(Debug)]
pub enum Exclusive {
    /// This call's own `mkdirat` created the directory.
    Created,
    /// Another entry already holds the name, or a name the storage may take
    /// for it: nothing was created (`Occupied`, or `Link`/`WrongType` where
    /// the colliding entry is one).
    Occupied(FsError),
    /// Definitely not created: refused before the `mkdirat`, or by it in a
    /// way that establishes it did nothing.
    Refused(FsError),
    /// `decide` stopped before the `mkdirat`; nothing was attempted.
    Stopped,
    /// The `mkdirat` was issued and failed in a way that does not establish
    /// whether it created the directory.
    Uncertain(FsError),
}

/// Exclusively creates the directory `name`, one plain component, directly
/// beneath `root`, never accepting an existing entry. With `folded`, any
/// existing entry whose name equals `name` after lowercase mapping collides
/// first, as the application's category destination preflight compares
/// names (`preflightCategoryDestination`); the enumeration is incremental
/// and stops at the first such entry, keeping no listing. `decide` is
/// consulted once, right before the `mkdirat`.
///
/// Nothing is ever removed or replaced, and nothing is followed: an entry at
/// the name, whatever it is, is reported and left as it is. A failure of the
/// `mkdirat` itself is definite (`Refused`) only where the system call's own
/// answer establishes nothing was created: denied, read-only storage, no
/// space, the parent gone, or the name too long. A failure classified as
/// unreachable storage or any other error is `Uncertain`, as a network
/// filesystem may have created the directory before failing to report it.
pub fn create_exclusive(
    root: &ContainedRoot,
    name: &str,
    folded: bool,
    decide: impl FnOnce() -> Flow,
) -> Exclusive {
    let what = format!("create directory {name}");
    if let Err(error) = super::workspace::plain_name(name) {
        return Exclusive::Refused(error);
    }
    if folded {
        let wanted = name.to_lowercase();
        let entries = match root.entries() {
            Ok(entries) => entries,
            Err(error) => return Exclusive::Refused(missing_parent(root, error)),
        };
        for entry in entries {
            match entry {
                Ok(entry) if entry.name().to_string_lossy().to_lowercase() == wanted => {
                    return Exclusive::Occupied(FsError::new(
                        FsErrorKind::Occupied,
                        format!("{what}: an existing entry {:?} already takes the name", entry.name()),
                    ));
                }
                Ok(_) => {}
                Err(error) => return Exclusive::Refused(error),
            }
        }
    }
    if decide() == Flow::Stop {
        return Exclusive::Stopped;
    }
    match rustix::fs::mkdirat(&root.dir, name, Mode::from_raw_mode(DIRECTORY_MODE)) {
        Ok(()) => {
            #[cfg(test)]
            crate::allocations::issued(name);
            Exclusive::Created
        }
        Err(Errno::EXIST) => {
            let kind = match rustix::fs::statat(&root.dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Symlink => {
                    FsErrorKind::Link
                }
                Ok(stat) if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::Directory => {
                    FsErrorKind::WrongType
                }
                _ => FsErrorKind::Occupied,
            };
            Exclusive::Occupied(FsError::new(kind, format!("{what}: an entry already exists there")))
        }
        Err(errno @ (Errno::ACCESS | Errno::PERM | Errno::ROFS | Errno::NOSPC | Errno::DQUOT | Errno::NAMETOOLONG)) => {
            Exclusive::Refused(classify(&what, errno.into()))
        }
        Err(Errno::NOENT) => Exclusive::Refused(missing_parent(
            root,
            FsError::new(FsErrorKind::Missing, format!("{what}: its parent is gone")),
        )),
        Err(errno) => {
            let mut error = classify(&what, errno.into());
            error.kind = match error.kind {
                FsErrorKind::Unavailable => FsErrorKind::Unavailable,
                _ => FsErrorKind::Uncertain,
            };
            Exclusive::Uncertain(error)
        }
    }
}

/// What a direct child of `root` is, observed without following it
/// ([`inspect_child`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Child {
    /// A directory reached without following a link.
    Directory,
    /// Nothing has the name.
    Absent,
}

/// Observes the direct child `name` of `root` without following a link:
/// a directory or nothing; a symbolic link is `Link`, any other entry
/// `WrongType`, and storage that does not answer an error of its own. It
/// reads only.
pub fn inspect_child(root: &ContainedRoot, name: &str) -> Result<Child, FsError> {
    super::workspace::plain_name(name)?;
    let what = format!("observe directory {name}");
    match rustix::fs::statat(&root.dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => match rustix::fs::FileType::from_raw_mode(stat.st_mode) {
            rustix::fs::FileType::Directory => Ok(Child::Directory),
            rustix::fs::FileType::Symlink => {
                Err(FsError::new(FsErrorKind::Link, format!("{what}: it is a symbolic link")))
            }
            _ => Err(FsError::new(FsErrorKind::WrongType, format!("{what}: it is not a directory"))),
        },
        Err(Errno::NOENT) => match root.check_present() {
            Ok(()) => Ok(Child::Absent),
            Err(error) => Err(error),
        },
        Err(errno) => Err(classify(&what, errno.into())),
    }
}

/// Removes the directory `name`, a direct child of `root`, only while it is
/// empty and only as a directory (`unlinkat` with `AT_REMOVEDIR`, which
/// never follows a link and never removes anything inside): the shared
/// empty-only compensation of an exclusive creation. `Ok(true)` once it is
/// removed, `Ok(false)` where nothing has the name; `NotEmpty`, `WrongType`
/// or `Link` leave it as it is, and a failure that does not establish
/// whether it was removed is `Uncertain`.
pub fn remove_empty_child(root: &ContainedRoot, name: &str) -> Result<bool, FsError> {
    super::workspace::plain_name(name)?;
    let what = format!("remove empty directory {name}");
    match inspect_child(root, name)? {
        Child::Absent => return Ok(false),
        Child::Directory => {}
    }
    match rustix::fs::unlinkat(&root.dir, name, rustix::fs::AtFlags::REMOVEDIR) {
        Ok(()) => Ok(true),
        Err(Errno::NOTEMPTY | Errno::EXIST) => {
            Err(FsError::new(FsErrorKind::NotEmpty, format!("{what}: it is not empty")))
        }
        Err(Errno::NOTDIR) => Err(FsError::new(FsErrorKind::WrongType, format!("{what}: it is not a directory"))),
        Err(Errno::NOENT) => Ok(false),
        Err(errno @ (Errno::ACCESS | Errno::PERM | Errno::ROFS | Errno::BUSY)) => Err(classify(&what, errno.into())),
        Err(errno) => {
            let mut error = classify(&what, errno.into());
            if error.kind != FsErrorKind::Unavailable {
                error.kind = FsErrorKind::Uncertain;
            }
            Err(error)
        }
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
    fn exclusive_creation_tells_its_own_directory_from_every_collision() {
        let scratch = Scratch::new();
        let root = root(&scratch);
        let base = scratch.path.join("root");
        std::fs::create_dir(base.join("kept")).unwrap();
        std::fs::write(base.join("kept/page.png"), b"x").unwrap();
        std::fs::write(base.join("file"), "file").unwrap();
        std::os::unix::fs::symlink(scratch.subdir("outside"), base.join("link")).unwrap();
        std::fs::create_dir(base.join("Mixed")).unwrap();

        let created = |name: &str, folded: bool| create_exclusive(&root, name, folded, || Flow::Continue);
        assert!(matches!(created("new", true), Exclusive::Created));
        assert!(base.join("new").is_dir());
        // Every existing entry collides and is left exactly as it is.
        assert!(matches!(created("new", true), Exclusive::Occupied(e) if e.kind == FsErrorKind::Occupied));
        assert!(matches!(created("kept", false), Exclusive::Occupied(e) if e.kind == FsErrorKind::Occupied));
        assert!(matches!(created("file", false), Exclusive::Occupied(e) if e.kind == FsErrorKind::WrongType));
        assert!(matches!(created("link", false), Exclusive::Occupied(e) if e.kind == FsErrorKind::Link));
        assert_eq!(std::fs::read(base.join("kept/page.png")).unwrap(), b"x");
        assert_eq!(std::fs::read_to_string(base.join("file")).unwrap(), "file");
        assert!(std::fs::read_dir(scratch.path.join("outside")).unwrap().next().is_none());
        // Case-insensitive collision, as the application's preflight compares
        // names, even on this case-sensitive storage; exact comparison leaves
        // it to the storage.
        assert!(matches!(created("mixed", true), Exclusive::Occupied(e) if e.kind == FsErrorKind::Occupied));
        assert!(!base.join("mixed").exists());
        assert!(matches!(created("mixed", false), Exclusive::Created));
        // Only one plain component directly beneath the root.
        for name in ["", "a/b", "..", "/abs", "a\\b"] {
            assert!(matches!(created(name, true), Exclusive::Refused(e) if e.kind == FsErrorKind::InvalidPath), "{name:?}");
        }
        assert!(!base.join("a").exists());
        // A stop before the mkdir creates nothing.
        assert!(matches!(create_exclusive(&root, "stopped", true, || Flow::Stop), Exclusive::Stopped));
        assert!(!base.join("stopped").exists());
        // The existing helper still accepts existing directories.
        create_directories(&root, "kept", || panic!("nothing to create")).unwrap().unwrap();
    }

    #[test]
    fn exclusive_creation_beneath_a_removed_root_is_refused() {
        let scratch = Scratch::new();
        let gone = scratch.subdir("gone");
        let root = ContainedRoot::open_ambient(&gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();
        for folded in [true, false] {
            match create_exclusive(&root, "a", folded, || Flow::Continue) {
                Exclusive::Refused(error) => assert_eq!(error.kind, FsErrorKind::Unavailable, "{error}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn children_are_inspected_and_removed_empty_only_without_following() {
        let scratch = Scratch::new();
        let root = root(&scratch);
        let base = scratch.path.join("root");
        std::fs::create_dir(base.join("empty")).unwrap();
        std::fs::create_dir(base.join("full")).unwrap();
        std::fs::write(base.join("full/page.png"), b"x").unwrap();
        std::fs::write(base.join("file"), "file").unwrap();
        std::os::unix::fs::symlink("empty", base.join("link")).unwrap();

        assert_eq!(inspect_child(&root, "empty").unwrap(), Child::Directory);
        assert_eq!(inspect_child(&root, "missing").unwrap(), Child::Absent);
        assert_eq!(inspect_child(&root, "file").unwrap_err().kind, FsErrorKind::WrongType);
        assert_eq!(inspect_child(&root, "link").unwrap_err().kind, FsErrorKind::Link);

        assert_eq!(remove_empty_child(&root, "full").unwrap_err().kind, FsErrorKind::NotEmpty);
        assert_eq!(remove_empty_child(&root, "link").unwrap_err().kind, FsErrorKind::Link);
        assert_eq!(remove_empty_child(&root, "file").unwrap_err().kind, FsErrorKind::WrongType);
        assert!(remove_empty_child(&root, "empty").unwrap());
        assert!(!remove_empty_child(&root, "empty").unwrap());
        assert!(base.join("full/page.png").exists());
        assert_eq!(std::fs::read_to_string(base.join("file")).unwrap(), "file");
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
