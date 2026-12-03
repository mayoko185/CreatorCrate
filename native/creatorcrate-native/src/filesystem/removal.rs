//! Authorized removal of one regular file, one empty directory or one
//! directory tree beneath an authorized root.
//!
//! Each removal reaches its entry through the shared no-follow parent
//! traversal, checks the entry's type with a no-follow lookup on that parent,
//! consults the final stop decision, then issues one descriptor-relative
//! `unlinkat`. A symbolic link is never followed: as a requested entry it is
//! refused, and inside an authorized tree it is removed as an entry while its
//! target is left alone. Paths are validated relative paths, so an authorized
//! root itself can never be named for removal.
//!
//! A missing entry is reported as absent, never as removed: whether absence
//! satisfies a request is the caller's decision. An empty directory is
//! removed by `rmdir` alone, so a directory that is not empty keeps its
//! contents and nothing is removed recursively in its place.
//!
//! A tree is removed by one depth-first traversal that opens every directory,
//! the tree's own included, with `openat2(RESOLVE_NO_XDEV |
//! RESOLVE_NO_SYMLINKS)`, so a mount point is never entered and nothing on
//! another mount is removed. The first boundary, refusal or failure ends the
//! traversal with the remainder kept and the removed entries counted; nothing
//! is retried or verified again afterwards. Which entries may be removed, and
//! whether they need capture and durable recovery first, is the caller's
//! decision; the caller holds the resource grants for the whole call.

use std::ffi::OsStr;
use std::io;

use cap_std::fs::Dir;
use rustix::fs::{AtFlags, Mode, OFlags, ResolveFlags, Stat};
use rustix::io::Errno;

use super::movement::{self, Parent, Unmoved};
use super::read::EntryKind;
use super::workspace::{
    ContainedRoot, Flow, FsError, FsErrorKind, classify, failure, is_not_empty, relative_path,
};

/// What a removal did.
#[derive(Debug)]
pub struct Removal {
    /// Entries removed, the requested entry included when it was: at most 1
    /// for a file or an empty directory. Removed entries stay removed
    /// whatever the outcome.
    pub removed: u64,
    pub outcome: Outcome,
}

#[derive(Debug)]
pub enum Outcome {
    /// The requested entry, and everything in it, was removed.
    Complete,
    /// The entry's own lookup, in a parent shown to be present, found
    /// nothing there; no removal was attempted.
    Absent(FsError),
    /// A stop was decided before the next removal; nothing more was removed.
    Stopped,
    /// Ended at a refusal or failure, with nothing further attempted. Unless
    /// the error is `Uncertain`, the entry it names was not removed; if it
    /// is, whether it was is unknown, and it is never retried.
    Failed(FsError),
}

/// Removes the regular file at `path` beneath `root`.
pub fn remove_file(root: &ContainedRoot, path: &str, decide: impl FnOnce() -> Flow) -> Removal {
    remove_file_checked(root, path, |_| Ok(()), decide)
}

/// `remove_file`, where `check` also receives the entry's no-follow lookup
/// once every preliminary step has succeeded, before `decide`, and may refuse
/// the removal, as in `move_entry_checked`: the caller's operation-time
/// authorization of the entry, taken on the same prepared parent and name
/// that the `unlinkat` then uses.
pub(crate) fn remove_file_checked(
    root: &ContainedRoot,
    path: &str,
    check: impl FnOnce(&Stat) -> Result<(), FsError>,
    decide: impl FnOnce() -> Flow,
) -> Removal {
    let what = format!("remove {} {path}", movement::noun(EntryKind::File));
    let prepared = prepare(root, path, EntryKind::File, &what).and_then(|(parent, name, found)| {
        check(&found)?;
        Ok((parent, name))
    });
    settle_entry(prepared, EntryKind::File, &what, decide)
}

/// Removes the directory at `path` beneath `root` only if it is empty; the
/// operating system's `rmdir` decides. A directory that is not empty is
/// refused as `NotEmpty` with its contents intact.
pub fn remove_empty_directory(
    root: &ContainedRoot,
    path: &str,
    decide: impl FnOnce() -> Flow,
) -> Removal {
    remove_entry(root, path, EntryKind::Directory, decide)
}

/// Every preliminary step runs first; then `decide` is consulted once, and a
/// stop wins even over a preliminary failure, as in `move_entry`.
fn remove_entry(
    root: &ContainedRoot,
    path: &str,
    kind: EntryKind,
    decide: impl FnOnce() -> Flow,
) -> Removal {
    let what = format!("remove {} {path}", movement::noun(kind));
    let prepared = prepare(root, path, kind, &what).map(|(parent, name, _)| (parent, name));
    settle_entry(prepared, kind, &what, decide)
}

fn settle_entry(
    prepared: Result<(Parent<'_>, &str), Unmoved>,
    kind: EntryKind,
    what: &str,
    decide: impl FnOnce() -> Flow,
) -> Removal {
    if decide() == Flow::Stop {
        return ended(0, Outcome::Stopped);
    }
    match prepared {
        Ok((parent, name)) => match unlink(&parent, OsStr::new(name), kind, what) {
            Ok(()) => ended(1, Outcome::Complete),
            Err(error) => ended(0, Outcome::Failed(error)),
        },
        Err(unmoved) => ended(0, refused(unmoved)),
    }
}

/// Removes the directory tree at `path` beneath `root`: the directory and
/// everything in it, on the directory's own mount only.
///
/// The tree's directory is opened before anything is removed, so a tree that
/// is itself a mount point, or that cannot be opened with the guarded
/// primitive at all, is refused untouched. `decide` is consulted before each
/// entry's removal, after that entry's own preliminary steps, and once on a
/// refusal, of the tree or of anything in it, before any removal was
/// attempted. An entry is removed only after everything in it, so the tree's
/// directory is removed last.
pub fn remove_tree(
    root: &ContainedRoot,
    path: &str,
    mut decide: impl FnMut() -> Flow,
) -> Removal {
    let what = format!("remove directory tree {path}");
    let prepared =
        prepare(root, path, EntryKind::Directory, &what).and_then(|(parent, name, _)| {
            let tree = open_same_mount(&parent, OsStr::new(name), &what)?;
            Ok((parent, name, tree))
        });
    let (parent, name, tree) = match prepared {
        Ok(prepared) => prepared,
        Err(unmoved) => {
            let outcome = match decide() {
                Flow::Stop => Outcome::Stopped,
                Flow::Continue => refused(unmoved),
            };
            return ended(0, outcome);
        }
    };
    let mut removed = 0;
    let mut attempted = false;
    let contents = remove_contents(&tree, path, &mut removed, &mut attempted, &mut decide);
    // Released before its removal: an SMB server may refuse to delete a
    // directory this client still holds open.
    drop(tree);
    let finished = contents.and_then(|()| {
        let name = OsStr::new(name);
        removal_step(&parent, name, EntryKind::Directory, &what, &mut attempted, &mut decide)
    });
    let outcome = match finished {
        Ok(()) => {
            removed += 1;
            Outcome::Complete
        }
        // An enumeration or guarded open refused before any removal was
        // attempted is still a preparation refusal, so a stop wins over it.
        // Once a removal has been attempted, even one that failed or whose
        // outcome is unknown, its own result stands.
        Err(Outcome::Failed(error)) if !attempted => match decide() {
            Flow::Stop => Outcome::Stopped,
            Flow::Continue => Outcome::Failed(error),
        },
        Err(halt) => halt,
    };
    ended(removed, outcome)
}

fn ended(removed: u64, outcome: Outcome) -> Removal {
    Removal { removed, outcome }
}

fn refused(unmoved: Unmoved) -> Outcome {
    match unmoved {
        Unmoved {
            error,
            absent: true,
        } => Outcome::Absent(error),
        Unmoved { error, .. } => Outcome::Failed(error),
    }
}

/// The parent of `path`, the entry's name in it and the no-follow lookup
/// there that showed the entry to be a `kind` entry.
fn prepare<'a>(
    root: &'a ContainedRoot,
    path: &'a str,
    kind: EntryKind,
    what: &str,
) -> Result<(Parent<'a>, &'a str, Stat), Unmoved> {
    relative_path(path)?;
    let (parent, name) = movement::parent(root, path, what)?;
    let found = movement::check_source(&parent, name, kind, what)?;
    Ok((parent, name, found))
}

/// Removes everything in `dir`, which is at `at` relative to the removal's
/// root, counting each removed entry in `removed` and setting `attempted`
/// once any removal is issued. A halt is `Stopped` or `Failed`.
fn remove_contents(
    dir: &ContainedRoot,
    at: &str,
    removed: &mut u64,
    attempted: &mut bool,
    decide: &mut impl FnMut() -> Flow,
) -> Result<(), Outcome> {
    // Listed completely before anything in it is removed: on the reference
    // SMB topology an enumeration interleaved with removals in the same
    // directory has been observed to omit entries.
    let entries = dir
        .entries()
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|mut error| {
            error.append(&format!(" (directory {at})"));
            Outcome::Failed(error)
        })?;
    for entry in entries {
        let shown = format!("{at}/{}", entry.name().display());
        let what = format!("remove {shown}");
        if entry.kind() == EntryKind::Directory {
            let child = open_same_mount(dir, entry.name(), &what).map_err(Outcome::Failed)?;
            remove_contents(&child, &shown, removed, attempted, decide)?;
        }
        removal_step(dir, entry.name(), entry.kind(), &what, attempted, decide)?;
        *removed += 1;
    }
    Ok(())
}

/// The final stop decision, then the removal of one prepared entry.
fn removal_step(
    parent: &ContainedRoot,
    name: &OsStr,
    kind: EntryKind,
    what: &str,
    attempted: &mut bool,
    decide: &mut impl FnMut() -> Flow,
) -> Result<(), Outcome> {
    if decide() == Flow::Stop {
        return Err(Outcome::Stopped);
    }
    *attempted = true;
    unlink(parent, name, kind, what).map_err(Outcome::Failed)
}

/// One `unlinkat` of `name` in `parent`: `rmdir` for a directory. A symbolic
/// link or special file is removed as the entry itself.
fn unlink(
    parent: &ContainedRoot,
    name: &OsStr,
    kind: EntryKind,
    what: &str,
) -> Result<(), FsError> {
    let flags = match kind {
        EntryKind::Directory => AtFlags::REMOVEDIR,
        _ => AtFlags::empty(),
    };
    rustix::fs::unlinkat(&parent.dir, name, flags).map_err(|errno| removal_failure(errno, what))
}

/// Opens directory `name` in `parent` for enumeration, refusing a symbolic
/// link and any mount crossing. `RESOLVE_NO_XDEV` refuses a name that is a
/// mount point, so the entry and everything on the other mount are kept.
/// Without `openat2` the removal is refused rather than continued unguarded.
fn open_same_mount(
    parent: &ContainedRoot,
    name: &OsStr,
    what: &str,
) -> Result<ContainedRoot, FsError> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let resolve = ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
    let errno = match rustix::fs::openat2(&parent.dir, name, flags, Mode::empty(), resolve) {
        Ok(fd) => return Ok(ContainedRoot::from_dir(Dir::from_std_file(fd.into()))),
        Err(errno) => errno,
    };
    let what = format!("{what}: open {}", name.display());
    let (kind, meaning) = match errno {
        Errno::XDEV => (
            FsErrorKind::Denied,
            "it is a mount point, so it and everything on its mount are kept",
        ),
        Errno::LOOP => (FsErrorKind::Link, "it is a symbolic link"),
        Errno::NOSYS | Errno::INVAL | Errno::TOOBIG => (
            FsErrorKind::Unsupported,
            "the kernel cannot open it without crossing mounts (openat2), so nothing is removed unguarded",
        ),
        _ => return Err(classify(what, errno.into())),
    };
    Err(failure(kind, what, meaning, errno.into()))
}

/// Classifies a failed `unlinkat` or `rmdir`. Only errors the kernel or a
/// server reports instead of removing establish that nothing was removed;
/// anything else, notably a network failure after the request may have
/// reached the server, is `Uncertain`. `ENOENT` is uncertain because the
/// preliminary lookup found the entry: a network client that replays a
/// removal whose first attempt succeeded and lost its reply sees exactly it.
fn removal_failure(errno: Errno, what: &str) -> FsError {
    let error = io::Error::from(errno);
    let (kind, meaning) = match errno {
        _ if is_not_empty(&error) => (
            FsErrorKind::NotEmpty,
            "the directory is not empty, so it is kept with its contents",
        ),
        Errno::BUSY => (FsErrorKind::Denied, "the entry is in use or is a mount point"),
        Errno::ACCESS
        | Errno::PERM
        | Errno::ROFS
        | Errno::NOTDIR
        | Errno::ISDIR
        | Errno::NAMETOOLONG
        | Errno::LOOP => return classify(what, error),
        _ => (
            FsErrorKind::Uncertain,
            "the outcome is unknown; the entry is left for reconciliation",
        ),
    };
    failure(kind, what, meaning, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use std::path::Path;

    fn go() -> Flow {
        Flow::Continue
    }

    fn failed(removal: Removal) -> FsError {
        match removal.outcome {
            Outcome::Failed(error) => error,
            other => panic!("not failed: {other:?}"),
        }
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// Whether the link could be created; SMB shares on the reference
    /// topology refuse them.
    fn symlink(target: &str, path: &Path) -> bool {
        std::os::unix::fs::symlink(target, path).is_ok()
    }

    #[test]
    fn authorized_files_and_empty_directories_are_removed_and_nothing_else() {
        let scratch = Scratch::new();
        let base = scratch.subdir("root");
        write(&scratch.path.join("outside"), b"outside");
        write(&base.join("project/asset.bin"), b"asset");
        write(&base.join("project/sibling.bin"), b"sibling");
        write(&base.join("project/full/keep"), b"keep");
        std::fs::create_dir(base.join("project/empty")).unwrap();
        let links = symlink("../../outside", &base.join("project/link"));
        let root = ContainedRoot::open_ambient(&base).unwrap();

        let stopped = remove_file(&root, "project/asset.bin", || Flow::Stop);
        assert!(matches!(stopped.outcome, Outcome::Stopped) && stopped.removed == 0);
        let removed = remove_file(&root, "project/asset.bin", go);
        assert!(matches!(removed.outcome, Outcome::Complete) && removed.removed == 1);
        // A missing entry is reported as absent, never as removed; a missing
        // parent does not even establish that.
        let Outcome::Absent(error) = remove_file(&root, "project/asset.bin", go).outcome else {
            panic!("a missing file was not reported as absent")
        };
        assert_eq!(error.kind, FsErrorKind::Missing, "{error}");
        assert_eq!(failed(remove_file(&root, "gone/asset.bin", go)).kind, FsErrorKind::Missing);

        let refusals = [
            (remove_file(&root, "project/empty", go), FsErrorKind::WrongType),
            (remove_empty_directory(&root, "project/sibling.bin", go), FsErrorKind::WrongType),
            (remove_file(&root, "project/../outside", go), FsErrorKind::InvalidPath),
            (remove_empty_directory(&root, "", go), FsErrorKind::InvalidPath),
            (remove_tree(&root, ".", go), FsErrorKind::InvalidPath),
        ];
        for (removal, kind) in refusals {
            let error = failed(removal);
            assert_eq!(error.kind, kind, "{error}");
        }
        if links {
            for removal in [
                remove_file(&root, "project/link", go),
                remove_empty_directory(&root, "project/link", go),
                remove_tree(&root, "project/link", go),
            ] {
                let error = failed(removal);
                assert_eq!(error.kind, FsErrorKind::Link, "{error}");
            }
        }

        // rmdir alone decides emptiness: a directory with contents keeps
        // them.
        let removed = remove_empty_directory(&root, "project/empty", go);
        assert!(matches!(removed.outcome, Outcome::Complete) && removed.removed == 1);
        let error = failed(remove_empty_directory(&root, "project/full", go));
        assert_eq!(error.kind, FsErrorKind::NotEmpty, "{error}");
        assert_eq!(std::fs::read(base.join("project/full/keep")).unwrap(), b"keep");
        let mut expected = vec!["full", "sibling.bin"];
        if links {
            expected.insert(1, "link");
        }
        assert_eq!(scratch.names("root/project"), expected);
        assert_eq!(std::fs::read(scratch.path.join("outside")).unwrap(), b"outside");
    }

    #[test]
    fn authorized_trees_are_removed_without_following_links_and_a_stop_keeps_the_rest() {
        let scratch = Scratch::new();
        let base = scratch.subdir("root");
        write(&scratch.path.join("outside/target.txt"), b"outside");
        write(&base.join("other/keep.txt"), b"keep");
        write(&base.join("project/a.txt"), b"a");
        write(&base.join("project/sub/b.txt"), b"b");
        write(&base.join("project/sub/deeper/c.txt"), b"c");
        std::fs::create_dir(base.join("project/empty")).unwrap();
        // The tree itself and its six entries, plus two links where the
        // storage allows them; the links are removed, never followed.
        let mut total = 7;
        if symlink("../../../outside", &base.join("project/sub/dir-link"))
            && symlink("../../outside/target.txt", &base.join("project/file-link"))
        {
            total += 2;
        }
        let root = ContainedRoot::open_ambient(&base).unwrap();

        // A stop after two removals is a partial outcome: they stay removed
        // and everything else, the tree's directory included, is kept.
        let mut decisions = 0;
        let partial = remove_tree(&root, "project", || {
            decisions += 1;
            if decisions > 2 {
                Flow::Stop
            } else {
                Flow::Continue
            }
        });
        assert!(matches!(partial.outcome, Outcome::Stopped), "{:?}", partial.outcome);
        assert_eq!(partial.removed, 2);
        assert!(base.join("project").is_dir());

        let rest = remove_tree(&root, "project", go);
        assert!(matches!(rest.outcome, Outcome::Complete), "{:?}", rest.outcome);
        assert_eq!(partial.removed + rest.removed, total);
        assert_eq!(scratch.names("root"), ["other"]);
        assert_eq!(std::fs::read(base.join("other/keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(scratch.path.join("outside/target.txt")).unwrap(), b"outside");

        assert!(matches!(remove_tree(&root, "project", go).outcome, Outcome::Absent(_)));
        let error = failed(remove_tree(&root, "other/keep.txt", go));
        assert_eq!(error.kind, FsErrorKind::WrongType, "{error}");
    }

    /// Needs a fixture that root prepared, named by
    /// `CREATORCRATE_TEST_MOUNT_TREE`: `tree/a.txt` beside the mount point
    /// `tree/mnt`, and the mount point `mounted`, both bind mounts of a
    /// directory holding `keep.txt`.
    #[test]
    fn tree_removal_never_enters_or_removes_a_mount() {
        let Some(fixture) = std::env::var_os("CREATORCRATE_TEST_MOUNT_TREE") else {
            eprintln!("skipped: CREATORCRATE_TEST_MOUNT_TREE is not set");
            return;
        };
        let fixture = Path::new(&fixture);
        let root = ContainedRoot::open_ambient(fixture).unwrap();

        // A tree that is itself a mount point is refused before any removal.
        let target = remove_tree(&root, "mounted", go);
        assert_eq!(target.removed, 0);
        let error = failed(target);
        eprintln!("mounted tree: {error}");
        assert_eq!(error.kind, FsErrorKind::Denied, "{error}");

        // A mount point inside the tree ends the traversal there.
        let nested = remove_tree(&root, "tree", go);
        assert!(nested.removed <= 1, "{}", nested.removed);
        let error = failed(nested);
        eprintln!("nested mount: {error}");
        assert_eq!(error.kind, FsErrorKind::Denied, "{error}");
        assert!(error.to_string().contains("tree/mnt"), "{error}");

        // With the mount point the tree's only entry, its guarded open is
        // refused before any removal is attempted: a pending stop wins over
        // that refusal, and without one the refusal stands.
        let _ = std::fs::remove_file(fixture.join("tree/a.txt"));
        let stopped = remove_tree(&root, "tree", || Flow::Stop);
        assert!(matches!(stopped.outcome, Outcome::Stopped), "{:?}", stopped.outcome);
        assert_eq!(stopped.removed, 0);
        let refused = remove_tree(&root, "tree", go);
        assert_eq!(refused.removed, 0);
        assert_eq!(failed(refused).kind, FsErrorKind::Denied);
        assert!(fixture.join("tree").is_dir());
        assert_eq!(std::fs::read(fixture.join("mounted/keep.txt")).unwrap(), b"keep\n");
        assert_eq!(std::fs::read(fixture.join("tree/mnt/keep.txt")).unwrap(), b"keep\n");
    }
}
