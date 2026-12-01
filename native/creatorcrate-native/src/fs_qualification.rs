//! Explicitly invoked filesystem capability qualification.
//!
//! The checks exercise established primitives against a disposable root:
//! `cap-std` directory capabilities for containment, `O_CREAT | O_EXCL`
//! creation, `linkat` publication of a closed staged file,
//! `renameat2(RENAME_NOREPLACE)` and standard streaming I/O. Each check reports
//! what the operating system actually did. They are qualification evidence,
//! not CreatorCrate's production filesystem operations, which belong to later
//! migration stages.
//!
//! Every effect stays inside one fresh run directory, a private workspace
//! created exclusively under the supplied root and removed afterwards; nothing
//! else under the root is read or changed. The run directory, escape
//! classification and streaming use the shared `workspace` functions.

use std::ffi::OsStr;
use std::fmt::Display;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path};
use std::time::Instant;

use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions, Permissions, PermissionsExt};
use rustix::fs::RenameFlags;
use rustix::io::Errno;

use crate::workspace::{self, CHUNK_BYTES, Flow, WorkspaceArea, describe};

/// 512 MiB: slightly larger than the 509,519,333-byte archive in the observed
/// production incident, without needing multi-gigabyte fixtures.
pub const DEFAULT_LARGE_FILE_BYTES: u64 = 512 * 1024 * 1024;
const RUN_PREFIX: &str = "creatorcrate-fs-qualification";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    /// The capability could not be established here, for example permission
    /// denial under an identity that bypasses permission checks, or a primitive
    /// the filesystem does not support. Reported separately from a failure so
    /// it is never mistaken for qualification.
    NotEstablished,
}

impl Outcome {
    fn label(self) -> &'static str {
        match self {
            Outcome::Pass => "PASS",
            Outcome::Fail => "FAIL",
            Outcome::NotEstablished => "NOT ESTABLISHED",
        }
    }
}

#[derive(Debug)]
pub enum Finding {
    Fail(String),
    NotEstablished(String),
}

pub type CheckResult = Result<String, Finding>;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub large_file_bytes: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            large_file_bytes: DEFAULT_LARGE_FILE_BYTES,
        }
    }
}

type Check = fn(&Dir, &Options) -> CheckResult;

/// The qualification checks in run order: a stable directory name, a label for
/// the report and the check itself. Each check receives its own empty
/// directory.
pub const CHECKS: &[(&str, &str, Check)] = &[
    ("access", "contained file and directory access", |d, _| {
        contained_access(d)
    }),
    ("escape", "containment escape rejection", |d, _| {
        escape_rejection(d)
    }),
    ("symlink", "symlink containment", |d, _| {
        symlink_containment(d)
    }),
    ("files", "ordinary file operations", |d, _| {
        file_operations(d)
    }),
    ("dirs", "ordinary directory operations", |d, _| {
        directory_operations(d)
    }),
    ("exclusive", "exclusive destination creation", |d, _| {
        exclusive_creation(d)
    }),
    (
        "exclusive-symlink",
        "exclusive creation over a dangling symlink",
        |d, _| exclusive_over_dangling_symlink(d),
    ),
    (
        "publish",
        "hard-link publication of a staged file",
        |d, _| hard_link_publication(d),
    ),
    ("noreplace", "no-replace rename", |d, _| {
        no_replace_rename(d)
    }),
    ("large", "large-file streaming copy", |d, o| {
        large_file_copy(d, o.large_file_bytes)
    }),
    ("missing", "missing and unavailable paths", |d, _| {
        missing_and_unavailable(d)
    }),
    ("permission", "permission denial", |d, _| {
        permission_denial(d)
    }),
];

fn fail(message: impl Into<String>) -> Finding {
    Finding::Fail(message.into())
}

macro_rules! ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err(fail(format!($($arg)+)));
        }
    };
}

/// An operation the check needs to succeed.
fn step<T>(result: io::Result<T>, what: impl Display) -> Result<T, Finding> {
    result.map_err(|e| fail(format!("{what}: {}", describe(&e))))
}

/// An operation the check needs to fail with an expected error. Returns the
/// observed error for the report.
fn refused<T>(
    result: io::Result<T>,
    what: impl Display,
    expected: impl Fn(&io::Error) -> bool,
) -> Result<String, Finding> {
    match result {
        Ok(_) => Err(fail(format!("{what}: unexpectedly succeeded"))),
        Err(e) if expected(&e) => Ok(format!("{what} -> {}", describe(&e))),
        Err(e) => Err(fail(format!("{what}: unexpected error {}", describe(&e)))),
    }
}

fn kind(expected: ErrorKind) -> impl Fn(&io::Error) -> bool {
    move |e| e.kind() == expected
}

/// cap-std's report of a path that would leave the directory capability:
/// `PermissionDenied` "a path led outside of the filesystem".
fn escape(e: &io::Error) -> bool {
    workspace::is_containment_escape(e)
}

fn errno(expected: Errno) -> impl Fn(&io::Error) -> bool {
    move |e| e.raw_os_error() == Some(expected.raw_os_error())
}

/// Symbolic links are optional: an SMB share without POSIX extensions refuses
/// them with `EOPNOTSUPP`. Only that explicit refusal means the capability is
/// absent; any other error is a failure.
fn create_first_symlink(result: io::Result<()>, what: impl Display) -> Result<(), Finding> {
    match result {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(Errno::OPNOTSUPP.raw_os_error()) => {
            Err(Finding::NotEstablished(format!(
                "{what}: this filesystem does not support symbolic links: {}",
                describe(&e)
            )))
        }
        Err(e) => Err(fail(format!("{what}: {}", describe(&e)))),
    }
}

fn sorted_names(dir: &Dir) -> Result<Vec<String>, Finding> {
    let mut names = Vec::new();
    for entry in step(dir.entries(), "list directory")? {
        let entry = step(entry, "read directory entry")?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

fn create_new(dir: &Dir, name: &str, contents: &[u8]) -> io::Result<()> {
    let mut file = dir.open_with(name, OpenOptions::new().write(true).create_new(true))?;
    file.write_all(contents)?;
    file.sync_all()
}

fn contained_access(work: &Dir) -> CheckResult {
    step(work.create_dir_all("a/b/c"), "create a/b/c")?;
    step(
        create_new(work, "a/b/c/file.txt", b"contained"),
        "create a/b/c/file.txt",
    )?;
    let read = step(work.read("a/b/c/file.txt"), "read a/b/c/file.txt")?;
    ensure!(read == b"contained", "a/b/c/file.txt read back {read:?}");

    let nested = step(work.open_dir("a/b"), "open directory a/b")?;
    let read = step(nested.read("c/file.txt"), "read c/file.txt through a/b")?;
    ensure!(
        read == b"contained",
        "c/file.txt through a/b read back {read:?}"
    );
    step(
        create_new(&nested, "c/second.txt", b"via nested"),
        "create c/second.txt through a/b",
    )?;
    let read = step(work.read("a/b/c/second.txt"), "read a/b/c/second.txt")?;
    ensure!(read == b"via nested", "a/b/c/second.txt read back {read:?}");

    let names = sorted_names(&step(nested.open_dir("c"), "open c through a/b")?)?;
    ensure!(names == ["file.txt", "second.txt"], "a/b/c lists {names:?}");
    Ok("created a/b/c; wrote, read and listed files through the root and a nested directory capability".into())
}

const SECRET: &[u8] = b"outside the capability";

/// Lays out `work/outside/secret.txt` next to the `work/contained` capability
/// under test, so escape attempts target a path that really exists.
fn escape_fixture(work: &Dir) -> Result<Dir, Finding> {
    step(work.create_dir("outside"), "create outside")?;
    step(
        create_new(work, "outside/secret.txt", SECRET),
        "create outside/secret.txt",
    )?;
    step(work.create_dir("contained"), "create contained")?;
    step(work.open_dir("contained"), "open contained")
}

fn outside_unchanged(work: &Dir) -> Result<(), Finding> {
    let names = sorted_names(&step(work.open_dir("outside"), "open outside")?)?;
    ensure!(names == ["secret.txt"], "outside now lists {names:?}");
    let read = step(work.read("outside/secret.txt"), "read outside/secret.txt")?;
    ensure!(read == SECRET, "outside/secret.txt changed to {read:?}");
    Ok(())
}

fn escape_rejection(work: &Dir) -> CheckResult {
    let root = escape_fixture(work)?;
    step(root.create_dir("inner"), "create inner")?;
    step(create_new(&root, "own.txt", b"own"), "create own.txt")?;

    let opts = OpenOptions::new().write(true).create_new(true).clone();
    let observed = [
        refused(
            root.read("../outside/secret.txt"),
            "read ../outside/secret.txt",
            escape,
        )?,
        refused(
            root.read("inner/../../outside/secret.txt"),
            "read inner/../../outside/secret.txt",
            escape,
        )?,
        refused(root.read("/etc/passwd"), "read /etc/passwd", escape)?,
        refused(root.open_dir(".."), "open directory ..", escape)?,
        refused(
            root.open_with("../outside/created.txt", &opts),
            "create ../outside/created.txt",
            escape,
        )?,
        refused(
            root.create_dir("../outside/dir"),
            "create directory ../outside/dir",
            escape,
        )?,
        refused(
            root.rename("inner", &root, "../outside/moved"),
            "rename inner to ../outside/moved",
            escape,
        )?,
        refused(
            root.hard_link("own.txt", &root, "../outside/linked"),
            "hard-link own.txt to ../outside/linked",
            escape,
        )?,
        refused(
            root.remove_file("../outside/secret.txt"),
            "remove ../outside/secret.txt",
            escape,
        )?,
    ];
    ensure!(root.is_dir("inner"), "inner disappeared");
    outside_unchanged(work)?;
    Ok(format!(
        "{}; outside directory unchanged",
        observed.join("; ")
    ))
}

fn symlink_containment(work: &Dir) -> CheckResult {
    let root = escape_fixture(work)?;
    step(root.create_dir("inner"), "create inner")?;
    step(
        create_new(&root, "inner/file.txt", b"inner"),
        "create inner/file.txt",
    )?;
    step(create_new(&root, "top.txt", b"top"), "create top.txt")?;
    // Links planted by anyone with access to the directory; cap-std's
    // `symlink` refuses an absolute target, so those use `symlink_contents`.
    create_first_symlink(
        root.symlink("../outside/secret.txt", "up-link"),
        "link up-link",
    )?;
    step(root.symlink("../outside", "dir-link"), "link dir-link")?;
    step(
        root.symlink_contents("/etc/passwd", "abs-link"),
        "link abs-link",
    )?;
    step(
        root.symlink_contents("/", "abs-dir-link"),
        "link abs-dir-link",
    )?;
    step(root.symlink("inner/file.txt", "in-link"), "link in-link")?;
    step(
        root.symlink("../top.txt", "inner/back-link"),
        "link inner/back-link",
    )?;

    let opts = OpenOptions::new().write(true).create_new(true).clone();
    let mut observed = vec![
        refused(
            root.read("up-link"),
            "read up-link -> ../outside/secret.txt",
            escape,
        )?,
        refused(
            root.read("abs-link"),
            "read abs-link -> /etc/passwd",
            escape,
        )?,
        refused(
            root.read("dir-link/secret.txt"),
            "read dir-link/secret.txt (dir-link -> ../outside)",
            escape,
        )?,
        refused(root.open_dir("dir-link"), "open directory dir-link", escape)?,
        refused(
            root.open_dir("abs-dir-link"),
            "open directory abs-dir-link -> /",
            escape,
        )?,
        refused(
            root.open_with("dir-link/planted.txt", &opts),
            "create dir-link/planted.txt",
            escape,
        )?,
    ];

    let read = step(root.read("in-link"), "read in-link -> inner/file.txt")?;
    ensure!(read == b"inner", "in-link read back {read:?}");
    let read = step(
        root.read("inner/back-link"),
        "read inner/back-link -> ../top.txt",
    )?;
    ensure!(read == b"top", "inner/back-link read back {read:?}");
    observed.push("in-link and inner/back-link (targets inside the capability) read".into());

    let meta = step(root.symlink_metadata("up-link"), "symlink_metadata up-link")?;
    ensure!(
        meta.file_type().is_symlink(),
        "up-link is not reported as a symlink"
    );
    step(root.remove_file("up-link"), "remove up-link")?;
    ensure!(!root.exists("up-link"), "up-link still present");
    observed.push("up-link inspected and removed as a link, not followed".into());

    outside_unchanged(work)?;
    Ok(format!(
        "{}; outside directory unchanged",
        observed.join("; ")
    ))
}

fn file_operations(work: &Dir) -> CheckResult {
    step(create_new(work, "file.txt", b"first"), "create file.txt")?;
    let read = step(work.read("file.txt"), "read file.txt")?;
    ensure!(read == b"first", "file.txt read back {read:?}");

    let mut file = step(
        work.open_with("file.txt", OpenOptions::new().write(true).truncate(true)),
        "open file.txt for rewrite",
    )?;
    step(file.write_all(b"second"), "rewrite file.txt")?;
    drop(file);
    let mut file = step(
        work.open_with("file.txt", OpenOptions::new().append(true)),
        "open file.txt for append",
    )?;
    step(file.write_all(b"+tail"), "append to file.txt")?;
    drop(file);
    let read = step(work.read("file.txt"), "read rewritten file.txt")?;
    ensure!(
        read == b"second+tail",
        "file.txt after rewrite and append {read:?}"
    );

    let copied = step(
        work.copy("file.txt", work, "copy.txt"),
        "copy file.txt to copy.txt",
    )?;
    ensure!(copied == 11, "copy reported {copied} bytes");
    let read = step(work.read("copy.txt"), "read copy.txt")?;
    ensure!(read == b"second+tail", "copy.txt read back {read:?}");

    step(work.create_dir("sub"), "create sub")?;
    let sub = step(work.open_dir("sub"), "open sub")?;
    step(
        work.rename("copy.txt", &sub, "renamed.txt"),
        "rename copy.txt to sub/renamed.txt",
    )?;
    ensure!(
        !work.exists("copy.txt"),
        "copy.txt still present after rename"
    );
    let read = step(sub.read("renamed.txt"), "read sub/renamed.txt")?;
    ensure!(read == b"second+tail", "sub/renamed.txt read back {read:?}");

    step(sub.remove_file("renamed.txt"), "remove sub/renamed.txt")?;
    ensure!(!sub.exists("renamed.txt"), "sub/renamed.txt still present");
    let read = step(work.read("file.txt"), "read file.txt after copy")?;
    ensure!(read == b"second+tail", "copy source changed to {read:?}");

    let failures = [
        refused(
            work.read("missing.txt"),
            "read missing.txt",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.copy("missing.txt", work, "out.txt"),
            "copy missing.txt",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.rename("file.txt", work, "no-dir/file.txt"),
            "rename file.txt into missing no-dir",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.remove_file("missing.txt"),
            "remove missing.txt",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.remove_file("sub"),
            "remove_file on directory sub",
            errno(Errno::ISDIR),
        )?,
    ];
    ensure!(!work.exists("out.txt"), "failed copy left out.txt");
    Ok(format!(
        "created, read, rewrote, appended, copied (source intact), renamed into a subdirectory and removed a file; {}",
        failures.join("; ")
    ))
}

fn directory_operations(work: &Dir) -> CheckResult {
    step(work.create_dir("d"), "create d")?;
    let exists = refused(
        work.create_dir("d"),
        "create existing d",
        kind(ErrorKind::AlreadyExists),
    )?;
    step(work.create_dir_all("d/e/f"), "create d/e/f")?;
    step(create_new(work, "d/e/f/x.txt", b"x"), "create d/e/f/x.txt")?;
    step(create_new(work, "d/y.txt", b"y"), "create d/y.txt")?;

    let d = step(work.open_dir("d"), "open d")?;
    let mut listing = Vec::new();
    for entry in step(d.entries(), "list d")? {
        let entry = step(entry, "read d entry")?;
        let file_type = step(entry.file_type(), "entry file type")?;
        let tag = if file_type.is_dir() {
            "dir"
        } else if file_type.is_file() {
            "file"
        } else {
            "other"
        };
        listing.push(format!("{}:{tag}", entry.file_name().to_string_lossy()));
    }
    listing.sort();
    ensure!(listing == ["e:dir", "y.txt:file"], "d lists {listing:?}");

    step(
        work.rename("d/e", work, "d/e2"),
        "rename directory d/e to d/e2",
    )?;
    let read = step(work.read("d/e2/f/x.txt"), "read d/e2/f/x.txt")?;
    ensure!(read == b"x", "d/e2/f/x.txt read back {read:?}");

    let failures = [
        exists,
        refused(
            work.remove_dir("d"),
            "remove non-empty d",
            kind(ErrorKind::DirectoryNotEmpty),
        )?,
        refused(
            work.rename("d", work, "d/e2/inside"),
            "rename d into its own subdirectory",
            kind(ErrorKind::InvalidInput),
        )?,
        refused(
            work.open_dir("d/y.txt"),
            "open file d/y.txt as directory",
            kind(ErrorKind::NotADirectory),
        )?,
        refused(
            work.create_dir("missing/child"),
            "create missing/child",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.remove_dir("missing"),
            "remove missing directory",
            kind(ErrorKind::NotFound),
        )?,
    ];
    ensure!(
        work.is_dir("d/e2/f"),
        "d/e2/f disappeared after refused operations"
    );

    step(work.create_dir("empty"), "create empty")?;
    step(work.remove_dir("empty"), "remove empty")?;
    ensure!(!work.exists("empty"), "empty still present");
    step(work.remove_dir_all("d"), "remove tree d")?;
    ensure!(!work.exists("d"), "d still present");
    Ok(format!(
        "created nested directories, listed entries with types, renamed a directory, removed an empty directory and a disposable tree; {}",
        failures.join("; ")
    ))
}

fn exclusive_creation(work: &Dir) -> CheckResult {
    step(
        create_new(work, "dest.txt", b"incumbent"),
        "create dest.txt",
    )?;
    let collision = refused(
        create_new(work, "dest.txt", b"intruder"),
        "exclusive create of existing dest.txt",
        kind(ErrorKind::AlreadyExists),
    )?;
    let read = step(work.read("dest.txt"), "read dest.txt")?;
    ensure!(read == b"incumbent", "dest.txt changed to {read:?}");

    step(
        create_new(work, "fresh.txt", b"fresh"),
        "exclusive create of fresh.txt",
    )?;
    let read = step(work.read("fresh.txt"), "read fresh.txt")?;
    ensure!(read == b"fresh", "fresh.txt read back {read:?}");

    // Recorded so nobody mistakes the convenience calls for protection: both
    // replace an existing destination.
    step(
        create_new(work, "victim.txt", b"incumbent"),
        "create victim.txt",
    )?;
    step(
        work.copy("fresh.txt", work, "victim.txt"),
        "plain copy onto victim.txt",
    )?;
    let read = step(work.read("victim.txt"), "read victim.txt")?;
    ensure!(read == b"fresh", "plain copy onto victim.txt left {read:?}");
    Ok(format!(
        "{collision}, incumbent preserved; free name created; observed: plain Dir::copy replaced an existing destination (overwrite-capable)"
    ))
}

/// Separate from `exclusive_creation` so that a filesystem without symbolic
/// links leaves ordinary collision protection qualified on its own.
fn exclusive_over_dangling_symlink(work: &Dir) -> CheckResult {
    create_first_symlink(
        work.symlink("nowhere.txt", "dangling"),
        "link dangling -> nowhere.txt",
    )?;
    let dangling = refused(
        create_new(work, "dangling", b"intruder"),
        "exclusive create over dangling symlink",
        kind(ErrorKind::AlreadyExists),
    )?;
    ensure!(
        !work.exists("nowhere.txt"),
        "exclusive create followed the dangling symlink"
    );
    let meta = step(
        work.symlink_metadata("dangling"),
        "symlink_metadata dangling",
    )?;
    ensure!(
        meta.file_type().is_symlink(),
        "dangling is no longer a symlink"
    );
    Ok(format!("{dangling}, link kept and target not created"))
}

/// Hard links are optional on some filesystems; these errors mean the
/// primitive is unavailable here rather than that it misbehaved.
fn link_unsupported(e: &io::Error) -> bool {
    [Errno::PERM, Errno::OPNOTSUPP, Errno::XDEV, Errno::MLINK]
        .iter()
        .any(|n| e.raw_os_error() == Some(n.raw_os_error()))
}

fn hard_link_publication(work: &Dir) -> CheckResult {
    step(work.create_dir("staging"), "create staging")?;
    step(work.create_dir("public"), "create public")?;
    let staging = step(work.open_dir("staging"), "open staging")?;
    let public = step(work.open_dir("public"), "open public")?;

    let content: Vec<u8> = (0..64 * 1024u32).map(|i| (i % 251) as u8).collect();
    step(
        create_new(&staging, "item.part", &content),
        "write and close staged item.part",
    )?;
    ensure!(
        !public.exists("item.bin"),
        "public/item.bin exists before publication"
    );

    match staging.hard_link("item.part", &public, "item.bin") {
        Ok(()) => {}
        Err(e) if link_unsupported(&e) => {
            return Err(Finding::NotEstablished(format!(
                "hard link refused by this filesystem: {}",
                describe(&e)
            )));
        }
        Err(e) => {
            return Err(fail(format!(
                "publish item.part as item.bin: {}",
                describe(&e)
            )));
        }
    }
    let read = step(public.read("item.bin"), "read published item.bin")?;
    ensure!(
        read == content,
        "published item.bin differs from the staged content"
    );
    step(
        staging.remove_file("item.part"),
        "remove staging name item.part",
    )?;
    let read = step(
        public.read("item.bin"),
        "read item.bin after removing staging name",
    )?;
    ensure!(
        read == content,
        "item.bin changed after removing the staging name"
    );

    step(
        create_new(&public, "taken.bin", b"incumbent"),
        "create public/taken.bin",
    )?;
    step(
        create_new(&staging, "other.part", b"candidate"),
        "write staged other.part",
    )?;
    let collision = refused(
        staging.hard_link("other.part", &public, "taken.bin"),
        "publish other.part onto existing taken.bin",
        kind(ErrorKind::AlreadyExists),
    )?;
    let read = step(public.read("taken.bin"), "read taken.bin")?;
    ensure!(read == b"incumbent", "taken.bin changed to {read:?}");
    let read = step(staging.read("other.part"), "read staged other.part")?;
    ensure!(
        read == b"candidate",
        "staged other.part changed to {read:?}"
    );
    Ok(format!(
        "closed 65,536-byte staged file linked to a free public name with complete content, which survived removal of the staging name; {collision}, incumbent and staged file preserved"
    ))
}

/// Renames `from` in `from_dir` to `to` in `to_dir` without replacing an
/// existing `to`. Both names must be single plain components: the directory
/// capabilities provide containment, and a single component cannot leave them
/// (a final-component symlink is renamed itself, not followed).
pub fn rename_no_replace(from_dir: &Dir, from: &str, to_dir: &Dir, to: &str) -> io::Result<()> {
    for name in [from, to] {
        let mut components = Path::new(name).components();
        let plain = matches!(components.next(), Some(Component::Normal(c)) if c == OsStr::new(name))
            && components.next().is_none();
        if !plain {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("{name:?} is not a single plain file name"),
            ));
        }
    }
    rustix::fs::renameat_with(from_dir, from, to_dir, to, RenameFlags::NOREPLACE)
        .map_err(io::Error::from)
}

fn rename_unsupported(e: &io::Error) -> bool {
    [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP]
        .iter()
        .any(|n| e.raw_os_error() == Some(n.raw_os_error()))
}

fn no_replace_rename(work: &Dir) -> CheckResult {
    step(work.create_dir("a"), "create a")?;
    step(work.create_dir("b"), "create b")?;
    let a = step(work.open_dir("a"), "open a")?;
    let b = step(work.open_dir("b"), "open b")?;
    step(create_new(&a, "src.txt", b"payload"), "create a/src.txt")?;
    step(
        create_new(&b, "occupied.txt", b"incumbent"),
        "create b/occupied.txt",
    )?;

    match rename_no_replace(&a, "src.txt", &b, "new.txt") {
        Ok(()) => {}
        Err(e) if rename_unsupported(&e) => {
            return Err(Finding::NotEstablished(format!(
                "RENAME_NOREPLACE refused by this filesystem: {}",
                describe(&e)
            )));
        }
        Err(e) => {
            return Err(fail(format!(
                "rename a/src.txt to b/new.txt: {}",
                describe(&e)
            )));
        }
    }
    ensure!(!a.exists("src.txt"), "a/src.txt still present");
    let read = step(b.read("new.txt"), "read b/new.txt")?;
    ensure!(read == b"payload", "b/new.txt read back {read:?}");

    step(
        create_new(&a, "second.txt", b"second"),
        "create a/second.txt",
    )?;
    let file_collision = refused(
        rename_no_replace(&a, "second.txt", &b, "occupied.txt"),
        "no-replace rename onto existing b/occupied.txt",
        kind(ErrorKind::AlreadyExists),
    )?;
    let read = step(b.read("occupied.txt"), "read b/occupied.txt")?;
    ensure!(read == b"incumbent", "b/occupied.txt changed to {read:?}");
    let read = step(a.read("second.txt"), "read a/second.txt")?;
    ensure!(read == b"second", "a/second.txt changed to {read:?}");

    step(a.create_dir("dir"), "create a/dir")?;
    step(
        create_new(&a, "dir/inner.txt", b"inner"),
        "create a/dir/inner.txt",
    )?;
    step(
        rename_no_replace(&a, "dir", &b, "dir-moved"),
        "no-replace rename directory a/dir to b/dir-moved",
    )?;
    let read = step(b.read("dir-moved/inner.txt"), "read b/dir-moved/inner.txt")?;
    ensure!(read == b"inner", "b/dir-moved/inner.txt read back {read:?}");
    step(a.create_dir("dir2"), "create a/dir2")?;
    step(b.create_dir("taken-dir"), "create b/taken-dir")?;
    let dir_collision = refused(
        rename_no_replace(&a, "dir2", &b, "taken-dir"),
        "no-replace rename directory onto existing empty b/taken-dir",
        kind(ErrorKind::AlreadyExists),
    )?;
    ensure!(a.is_dir("dir2"), "a/dir2 disappeared");

    let invalid = refused(
        rename_no_replace(&a, "second.txt", &a, "../escaped.txt"),
        "no-replace rename to ../escaped.txt",
        kind(ErrorKind::InvalidInput),
    )?;
    ensure!(!work.exists("escaped.txt"), "escaped.txt created outside a");

    // Contrast: the plain rename replaces the incumbent.
    step(
        a.rename("second.txt", &b, "occupied.txt"),
        "plain rename onto b/occupied.txt",
    )?;
    let read = step(
        b.read("occupied.txt"),
        "read b/occupied.txt after plain rename",
    )?;
    ensure!(
        read == b"second",
        "plain rename left b/occupied.txt as {read:?}"
    );
    Ok(format!(
        "renameat2(RENAME_NOREPLACE) moved a file and a directory to free names; {file_collision}; {dir_collision}; incumbents and sources preserved; {invalid} (rejected before any system call); observed: plain rename replaced an existing file (overwrite-capable)"
    ))
}

/// Deterministic xorshift64 byte stream, so the copy can be verified against
/// the generator without keeping or hashing the whole file.
struct Pattern(u64);

impl Pattern {
    fn new() -> Self {
        Pattern(0x9E37_79B9_7F4A_7C15)
    }

    /// Fills `buf`, whose length must be a multiple of 8 except for the final
    /// chunk of a stream, so writer and verifier produce identical streams.
    fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            chunk.copy_from_slice(&self.0.to_le_bytes()[..chunk.len()]);
        }
    }
}

fn chunk_lengths(total: u64) -> impl Iterator<Item = usize> {
    let full = total / CHUNK_BYTES as u64;
    let tail = (total % CHUNK_BYTES as u64) as usize;
    (0..full)
        .map(|_| CHUNK_BYTES)
        .chain((tail > 0).then_some(tail))
}

fn peak_memory() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .map(|l| l["VmHWM:".len()..].trim().to_owned())
        })
        .unwrap_or_else(|| "unavailable".into())
}

fn rate(bytes: u64, started: Instant) -> String {
    let secs = started.elapsed().as_secs_f64();
    format!(
        "{secs:.2} s, {:.0} MiB/s",
        bytes as f64 / (1024.0 * 1024.0) / secs.max(1e-9)
    )
}

/// Writes `bytes` of the generator stream to a new file `name`, flushed and
/// closed.
fn write_pattern(dir: &Dir, name: &str, bytes: u64) -> Result<(), Finding> {
    let mut file = step(
        dir.open_with(name, OpenOptions::new().write(true).create_new(true)),
        format!("create {name}"),
    )?;
    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut pattern = Pattern::new();
    for len in chunk_lengths(bytes) {
        pattern.fill(&mut buf[..len]);
        step(file.write_all(&buf[..len]), format!("write {name}"))?;
    }
    step(file.sync_all(), format!("flush {name}"))
}

/// Checks that `name` holds exactly `bytes` of the generator stream.
fn verify_pattern(dir: &Dir, name: &str, bytes: u64) -> Result<(), Finding> {
    let len = step(dir.metadata(name), format!("stat {name}"))?.len();
    ensure!(len == bytes, "{name} is {len} bytes, expected {bytes}");
    let mut reader = step(dir.open(name), format!("open {name}"))?;
    let (mut actual, mut expected) = (vec![0u8; CHUNK_BYTES], vec![0u8; CHUNK_BYTES]);
    let mut pattern = Pattern::new();
    let mut offset = 0u64;
    for len in chunk_lengths(bytes) {
        pattern.fill(&mut expected[..len]);
        step(
            reader.read_exact(&mut actual[..len]),
            format!("read {name} at {offset}"),
        )?;
        ensure!(
            actual[..len] == expected[..len],
            "{name} differs within {len} bytes at offset {offset}"
        );
        offset += len as u64;
    }
    let trailing = step(
        reader.read(&mut actual[..1]),
        format!("read past end of {name}"),
    )?;
    ensure!(trailing == 0, "{name} has data past {bytes} bytes");
    Ok(())
}

fn large_file_copy(work: &Dir, bytes: u64) -> CheckResult {
    let started = Instant::now();
    write_pattern(work, "large.src", bytes)?;
    let wrote = rate(bytes, started);

    let started = Instant::now();
    let mut source = step(work.open("large.src"), "open large.src")?;
    let mut copy = step(
        work.open_with(
            "large.copy",
            OpenOptions::new().write(true).create_new(true),
        ),
        "create large.copy",
    )?;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let copied = workspace::stream(&mut source, "large.src", bytes, &mut buffer, |chunk| {
        copy.write_all(chunk)
            .map_err(|e| workspace::classify("write large.copy", e))?;
        Ok(Flow::Continue)
    })
    .map_err(|e| fail(format!("stream large.src to large.copy: {e}")))?
    .bytes;
    step(copy.sync_all(), "flush large.copy")?;
    drop(copy);
    ensure!(copied == bytes, "copy streamed {copied} of {bytes} bytes");
    let copied_rate = rate(bytes, started);

    let started = Instant::now();
    verify_pattern(work, "large.copy", bytes)?;
    let verified = rate(bytes, started);

    step(work.remove_file("large.src"), "remove large.src")?;
    step(work.remove_file("large.copy"), "remove large.copy")?;
    Ok(format!(
        "{bytes} bytes: write {wrote}; streaming copy through a {CHUNK_BYTES}-byte buffer {copied_rate}; length and byte-for-byte comparison of the copy with the generator {verified}; peak resident memory {}; both files removed",
        peak_memory()
    ))
}

fn missing_and_unavailable(work: &Dir) -> CheckResult {
    let mut observed = vec![
        refused(
            work.read("missing.txt"),
            "read missing.txt",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.open_dir("missing"),
            "open missing directory",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.read("missing/deeper/file.txt"),
            "read missing/deeper/file.txt",
            kind(ErrorKind::NotFound),
        )?,
        refused(
            work.metadata("missing.txt"),
            "stat missing.txt",
            kind(ErrorKind::NotFound),
        )?,
    ];

    // A directory that disappears while a capability to it is held, standing
    // in locally for storage that goes away under an operation.
    step(work.create_dir("vanishing"), "create vanishing")?;
    let held = step(work.open_dir("vanishing"), "open vanishing")?;
    step(work.remove_dir("vanishing"), "remove vanishing while held")?;
    observed.push(refused(
        create_new(&held, "new.txt", b"x"),
        "create file in removed held directory",
        kind(ErrorKind::NotFound),
    )?);
    observed.push(refused(
        held.create_dir("child"),
        "create directory in removed held directory",
        kind(ErrorKind::NotFound),
    )?);
    ensure!(!work.exists("vanishing"), "vanishing reappeared");
    Ok(observed.join("; "))
}

fn set_mode(dir: &Dir, name: &str, mode: u32) -> Result<(), Finding> {
    step(
        dir.set_permissions(name, Permissions::from_mode(mode)),
        format!("chmod {mode:o} {name}"),
    )
}

const CIFS_MAGIC: u64 = 0xFF53_4D42;
const SMB2_MAGIC: u64 = 0xFE53_4D42;

fn statfs_magic(dir: &Dir) -> io::Result<u64> {
    let stat = rustix::fs::fstatfs(dir)?;
    Ok(stat.f_type as u64 & 0xffff_ffff)
}

fn permission_denial(work: &Dir) -> CheckResult {
    let magic = step(statfs_magic(work), "statfs check directory")?;
    permission_denial_on(work, magic)
}

fn permission_denial_on(work: &Dir, magic: u64) -> CheckResult {
    let uid = rustix::process::geteuid();
    if uid.is_root() {
        return Err(Finding::NotEstablished(
            "running with effective uid 0, which bypasses permission checks; rerun as an unprivileged identity".into(),
        ));
    }
    // Decided before any fixture exists. On a CIFS mount without POSIX
    // extensions chmod sets or clears the server's DOS read-only attribute
    // instead of a mode the client enforces, and a restoring chmod issued
    // straight afterwards may not clear it, leaving fixtures the run cannot
    // remove. SMB permission evidence comes from a directory the server or
    // the mount already denies, not from this fixture.
    if magic == CIFS_MAGIC || magic == SMB2_MAGIC {
        return Err(Finding::NotEstablished(format!(
            "POSIX mode enforcement not exercised on SMB storage (statfs f_type 0x{magic:x}): no chmod was made; establish permission denial with a directory the server or mount already denies"
        )));
    }
    step(
        create_new(work, "locked.txt", b"locked"),
        "create locked.txt",
    )?;
    step(work.create_dir("read-only-dir"), "create read-only-dir")?;
    step(
        create_new(work, "read-only-dir/kept.txt", b"kept"),
        "create read-only-dir/kept.txt",
    )?;
    step(work.create_dir("sealed-dir"), "create sealed-dir")?;
    step(
        create_new(work, "sealed-dir/file.txt", b"sealed"),
        "create sealed-dir/file.txt",
    )?;

    set_mode(work, "locked.txt", 0o000)?;
    set_mode(work, "read-only-dir", 0o500)?;
    set_mode(work, "sealed-dir", 0o000)?;
    let denied = kind(ErrorKind::PermissionDenied);
    let attempts = [
        (
            work.read("locked.txt").map(drop),
            "read mode-000 locked.txt",
        ),
        (
            create_new(work, "read-only-dir/new.txt", b"x"),
            "create file in mode-500 read-only-dir",
        ),
        (
            work.remove_file("read-only-dir/kept.txt"),
            "remove file from mode-500 read-only-dir",
        ),
        (
            work.read("sealed-dir/file.txt").map(drop),
            "read file in mode-000 sealed-dir",
        ),
        (
            work.read_dir("sealed-dir").map(drop),
            "list mode-000 sealed-dir",
        ),
    ];
    // Restore before judging so the run directory can always be removed.
    let restored = [
        set_mode(work, "locked.txt", 0o600),
        set_mode(work, "read-only-dir", 0o700),
        set_mode(work, "sealed-dir", 0o700),
    ];
    for r in restored {
        r?;
    }

    let mut observed = Vec::new();
    for (result, what) in attempts {
        match result {
            Err(e) if denied(&e) => observed.push(format!("{what} -> {}", describe(&e))),
            Err(e) => return Err(fail(format!("{what}: unexpected error {}", describe(&e)))),
            Ok(()) => {
                return Err(Finding::NotEstablished(format!(
                    "{what} was allowed for uid {}: permission bits are not enforced for this identity or filesystem",
                    uid.as_raw()
                )));
            }
        }
    }
    let read = step(
        work.read("read-only-dir/kept.txt"),
        "read read-only-dir/kept.txt",
    )?;
    ensure!(
        read == b"kept",
        "read-only-dir/kept.txt changed to {read:?}"
    );
    ensure!(
        !work.exists("read-only-dir/new.txt"),
        "read-only-dir/new.txt was created"
    );
    Ok(format!("as uid {}: {}", uid.as_raw(), observed.join("; ")))
}

fn filesystem_type(dir: &Dir) -> String {
    match statfs_magic(dir) {
        Ok(magic) => {
            let name = match magic {
                0xEF53 => "ext2/3/4",
                0x0102_1994 => "tmpfs",
                0x794C_7630 => "overlayfs",
                0x5846_5342 => "xfs",
                0x9123_683E => "btrfs",
                CIFS_MAGIC => "cifs",
                SMB2_MAGIC => "smb2",
                0x6969 => "nfs",
                0x6573_5546 => "fuse",
                _ => "unrecognized",
            };
            format!("{name} (statfs f_type 0x{magic:x})")
        }
        Err(e) => format!("unavailable ({e})"),
    }
}

/// Runs every check inside a fresh run directory under `root` and writes a
/// report. Exit status 0 only when every check passes, the report is written
/// and the run directory is removed; 1 otherwise, including when a capability
/// could not be established. If the report cannot be written, the outcome goes
/// to stderr instead.
pub fn qualify(root: &Path, options: &Options, out: &mut impl Write) -> io::Result<u8> {
    qualify_reporting(root, options, out, &mut io::stderr())
}

fn qualify_reporting(
    root: &Path,
    options: &Options,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    writeln!(out, "filesystem qualification root: {}", root.display())?;
    let root_dir = match Dir::open_ambient_dir(root, ambient_authority()) {
        Ok(dir) => dir,
        Err(e) => {
            writeln!(out, "root: cannot open: {}", describe(&e))?;
            writeln!(out, "RESULT: FAIL")?;
            return Ok(1);
        }
    };
    // The checks write directly through the run directory's capability, so
    // its byte bound does not apply to them.
    let area = WorkspaceArea::new(root_dir, root.to_path_buf(), RUN_PREFIX, u64::MAX);
    let run = match area.create() {
        Ok(run) => run,
        Err(e) => {
            writeln!(out, "run directory: cannot create: {e}")?;
            writeln!(out, "RESULT: FAIL")?;
            return Ok(1);
        }
    };
    let name = run.name().to_owned();

    // From here the run directory exists and is ours, so every outcome,
    // including a report that can no longer be written, attempts its removal.
    let checks = run_checks(run.dir(), &name, options, out);
    let cleanup = match run.remove() {
        Ok(()) => Ok(format!("cleanup: removed {name}")),
        Err(e) => Err(match e.io_error() {
            Some(io) => format!(
                "cleanup: could not remove {}: {}; qualification fixtures may remain there",
                root.join(&name).display(),
                describe(io)
            ),
            // The run directory moved away from its name, so that path is
            // not where any fixtures are.
            None => format!("cleanup: {e}"),
        }),
    };
    let passed = matches!(checks, Ok(true)) && cleanup.is_ok();
    let cleanup_line = cleanup.unwrap_or_else(|line| line);
    let result_line = format!("RESULT: {}", if passed { "PASS" } else { "FAIL" });
    let reported = checks
        .and_then(|_| writeln!(out, "{cleanup_line}"))
        .and_then(|()| writeln!(out, "{result_line}"));
    if let Err(e) = reported {
        // stdout is unusable, so stderr is the only remaining diagnostic
        // channel; if it fails too there is nowhere left to report.
        let _ = writeln!(
            err,
            "creatorcrate-native-worker: filesystem qualification report could not be written: {}",
            describe(&e)
        );
        let _ = writeln!(err, "creatorcrate-native-worker: {cleanup_line}");
        let _ = writeln!(err, "creatorcrate-native-worker: RESULT: FAIL");
        return Ok(1);
    }
    Ok(if passed { 0 } else { 1 })
}

/// Reports the environment and runs every check in the run directory `name`.
/// Returns whether every check passed, or the error that stopped the report.
fn run_checks(
    run_dir: &Dir,
    name: &str,
    options: &Options,
    out: &mut impl Write,
) -> io::Result<bool> {
    writeln!(out, "run directory: {name}")?;
    writeln!(out, "filesystem: {}", filesystem_type(run_dir))?;
    writeln!(
        out,
        "identity: uid {} gid {}",
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw()
    )?;
    writeln!(
        out,
        "kernel: {}",
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|_| "unavailable".into())
    )?;

    let mut all_pass = true;
    for (slug, label, check) in CHECKS {
        let result = run_dir
            .create_dir(slug)
            .and_then(|()| run_dir.open_dir(slug))
            .map_err(|e| fail(format!("create check directory {slug}: {}", describe(&e))))
            .and_then(|dir| check(&dir, options));
        let (outcome, detail) = match result {
            Ok(detail) => (Outcome::Pass, detail),
            Err(Finding::Fail(detail)) => (Outcome::Fail, detail),
            Err(Finding::NotEstablished(detail)) => (Outcome::NotEstablished, detail),
        };
        all_pass &= outcome == Outcome::Pass;
        writeln!(out, "[{}] {label}: {detail}", outcome.label())?;
    }
    Ok(all_pass)
}

/// Opens `name` inside `dir` and reads it to end of input. On a FIFO the open
/// and read block in the kernel until a writer connects and closes, giving a
/// genuinely blocked native filesystem call whose release the caller controls.
pub fn blocking_read(dir: &Path, name: &str, out: &mut impl Write) -> io::Result<u8> {
    let dir = Dir::open_ambient_dir(dir, ambient_authority())?;
    let mut file = dir.open(name)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    writeln!(out, "read {} bytes", bytes.len())?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh, exclusively created directory under the system temporary
    /// directory, removed on drop.
    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new() -> Scratch {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "creatorcrate-fsqual-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Scratch { path }
        }

        fn dir(&self) -> Dir {
            Dir::open_ambient_dir(&self.path, ambient_authority()).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn assert_pass(result: CheckResult) -> String {
        match result {
            Ok(detail) => {
                eprintln!("{detail}");
                detail
            }
            Err(finding) => panic!("check did not pass: {finding:?}"),
        }
    }

    #[test]
    fn contained_file_and_directory_access() {
        assert_pass(contained_access(&Scratch::new().dir()));
    }

    #[test]
    fn escapes_through_paths_are_rejected_without_side_effects() {
        let detail = assert_pass(escape_rejection(&Scratch::new().dir()));
        assert_eq!(
            detail
                .matches("a path led outside of the filesystem")
                .count(),
            9
        );
    }

    #[test]
    fn symlinks_resolve_only_within_the_capability() {
        let detail = assert_pass(symlink_containment(&Scratch::new().dir()));
        assert_eq!(
            detail
                .matches("a path led outside of the filesystem")
                .count(),
            6
        );
    }

    #[test]
    fn ordinary_file_operations_and_failures() {
        assert_pass(file_operations(&Scratch::new().dir()));
    }

    #[test]
    fn ordinary_directory_operations_and_failures() {
        assert_pass(directory_operations(&Scratch::new().dir()));
    }

    #[test]
    fn exclusive_creation_preserves_an_existing_destination() {
        assert_pass(exclusive_creation(&Scratch::new().dir()));
    }

    #[test]
    fn exclusive_creation_refuses_a_dangling_symlink_without_following_it() {
        assert_pass(exclusive_over_dangling_symlink(&Scratch::new().dir()));
    }

    #[test]
    fn only_an_explicit_symlink_refusal_is_not_established() {
        assert!(create_first_symlink(Ok(()), "link").is_ok());
        let unsupported = io::Error::from_raw_os_error(Errno::OPNOTSUPP.raw_os_error());
        assert!(matches!(
            create_first_symlink(Err(unsupported), "link"),
            Err(Finding::NotEstablished(m)) if m.contains("does not support symbolic links")
        ));
        for other in [Errno::ACCESS, Errno::PERM, Errno::IO, Errno::NOSPC] {
            let error = io::Error::from_raw_os_error(other.raw_os_error());
            assert!(
                matches!(
                    create_first_symlink(Err(error), "link"),
                    Err(Finding::Fail(_))
                ),
                "{other:?}"
            );
        }
    }

    /// Requires an unprivileged identity, like the local permission check.
    #[test]
    fn permission_check_makes_no_fixture_or_chmod_on_smb_storage() {
        for magic in [SMB2_MAGIC, CIFS_MAGIC] {
            let scratch = Scratch::new();
            let dir = scratch.dir();
            let mode_before = std::fs::metadata(&scratch.path).unwrap().permissions();
            match permission_denial_on(&dir, magic) {
                Err(Finding::NotEstablished(m)) => {
                    assert!(m.contains("POSIX mode enforcement not exercised"), "{m}");
                    assert!(m.contains(&format!("0x{magic:x}")), "{m}");
                }
                other => panic!("expected NOT ESTABLISHED, got {other:?}"),
            }
            assert!(sorted_names(&dir).unwrap().is_empty());
            assert_eq!(
                std::fs::metadata(&scratch.path).unwrap().permissions(),
                mode_before
            );
        }
    }

    #[test]
    fn hard_link_publishes_a_completed_file_without_overwriting() {
        assert_pass(hard_link_publication(&Scratch::new().dir()));
    }

    #[test]
    fn no_replace_rename_refuses_existing_destinations() {
        assert_pass(no_replace_rename(&Scratch::new().dir()));
    }

    #[test]
    fn no_replace_rename_requires_plain_names() {
        let scratch = Scratch::new();
        let dir = scratch.dir();
        create_new(&dir, "f", b"f").unwrap();
        for bad in ["", ".", "..", "a/b", "/abs", "../f", "f/"] {
            let err = rename_no_replace(&dir, "f", &dir, bad).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{bad:?}");
            let err = rename_no_replace(&dir, bad, &dir, "g").unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{bad:?}");
        }
        assert_eq!(dir.read("f").unwrap(), b"f");
    }

    #[test]
    fn large_file_copy_streams_and_verifies_a_non_chunk_aligned_size() {
        let bytes = 24 * CHUNK_BYTES as u64 + 12_345;
        let scratch = Scratch::new();
        let dir = scratch.dir();
        assert_pass(large_file_copy(&dir, bytes));
        assert!(sorted_names(&dir).unwrap().is_empty());
    }

    #[test]
    fn large_file_verification_detects_corruption_and_length_changes() {
        // The generator comparison is what establishes integrity, so it must
        // notice a single flipped byte, a missing byte and an extra byte.
        let scratch = Scratch::new();
        let dir = scratch.dir();
        let bytes = 3 * CHUNK_BYTES as u64 + 7;
        write_pattern(&dir, "f", bytes).unwrap();
        verify_pattern(&dir, "f", bytes).unwrap();
        let path = scratch.path.join("f");
        let mut data = std::fs::read(&path).unwrap();
        data[2 * CHUNK_BYTES + 3] ^= 1;
        std::fs::write(&path, &data).unwrap();
        assert!(
            matches!(verify_pattern(&dir, "f", bytes), Err(Finding::Fail(m)) if m.contains("at offset 2097152"))
        );
        data[2 * CHUNK_BYTES + 3] ^= 1;
        std::fs::write(&path, &data[..data.len() - 1]).unwrap();
        assert!(
            matches!(verify_pattern(&dir, "f", bytes), Err(Finding::Fail(m)) if m.contains("expected"))
        );
        data.push(0);
        std::fs::write(&path, &data).unwrap();
        assert!(
            matches!(verify_pattern(&dir, "f", bytes), Err(Finding::Fail(m)) if m.contains("expected"))
        );
    }

    #[test]
    fn missing_and_unavailable_paths_are_reported() {
        assert_pass(missing_and_unavailable(&Scratch::new().dir()));
    }

    /// Requires an unprivileged identity: as root the check reports
    /// NOT ESTABLISHED and this test fails rather than claiming denial.
    #[test]
    fn permission_denial_is_genuine_and_preserves_data() {
        let detail = assert_pass(permission_denial(&Scratch::new().dir()));
        assert_eq!(detail.matches("Permission denied (os error 13)").count(), 5);
    }

    #[test]
    fn qualify_reports_every_check_and_removes_its_run_directory() {
        let scratch = Scratch::new();
        std::fs::write(scratch.path.join("unrelated.txt"), b"keep").unwrap();
        let mut out = Vec::new();
        let options = Options {
            large_file_bytes: 2 * CHUNK_BYTES as u64 + 1,
        };
        let code = qualify(&scratch.path, &options, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        eprintln!("{out}");
        assert_eq!(code, 0);
        assert_eq!(out.matches("\n[PASS] ").count(), CHECKS.len());
        assert!(out.contains("\ncleanup: removed creatorcrate-fs-qualification-"));
        assert!(out.ends_with("RESULT: PASS\n"));
        let names: Vec<_> = std::fs::read_dir(&scratch.path)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["unrelated.txt"]);
        assert_eq!(
            std::fs::read(scratch.path.join("unrelated.txt")).unwrap(),
            b"keep"
        );
    }

    /// Report sink that runs `on_run_directory` once the run directory has
    /// been announced, then accepts or refuses later writes.
    struct AfterRunDirectory<F: FnMut()> {
        written: Vec<u8>,
        announced: bool,
        on_run_directory: F,
        refuse_after: bool,
    }

    impl<F: FnMut()> Write for AfterRunDirectory<F> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.announced && self.refuse_after {
                return Err(io::Error::from(ErrorKind::BrokenPipe));
            }
            self.written.extend_from_slice(buf);
            let text = String::from_utf8_lossy(&self.written);
            if !self.announced && text.contains("\nrun directory: ") && text.ends_with('\n') {
                self.announced = true;
                (self.on_run_directory)();
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn small_options() -> Options {
        Options {
            large_file_bytes: 2 * CHUNK_BYTES as u64 + 1,
        }
    }

    fn root_names(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn qualify_removes_its_run_directory_when_the_report_cannot_be_written() {
        let scratch = Scratch::new();
        std::fs::write(scratch.path.join("unrelated.txt"), b"keep").unwrap();
        let mut out = AfterRunDirectory {
            written: Vec::new(),
            announced: false,
            on_run_directory: || {},
            refuse_after: true,
        };
        let code = qualify(&scratch.path, &small_options(), &mut out).unwrap();
        let written = String::from_utf8(out.written).unwrap();
        assert!(out.announced, "{written}");
        assert_eq!(code, 1);
        assert!(!written.contains("RESULT: PASS"), "{written}");
        assert_eq!(root_names(&scratch.path), ["unrelated.txt"]);
        assert_eq!(
            std::fs::read(scratch.path.join("unrelated.txt")).unwrap(),
            b"keep"
        );
    }

    /// Requires an unprivileged identity: as root the denial cannot be
    /// arranged and this test fails.
    #[test]
    fn qualify_fails_when_its_run_directory_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = Scratch::new();
        std::fs::write(scratch.path.join("unrelated.txt"), b"keep").unwrap();
        let root = scratch.path.clone();
        let set_root_mode =
            |mode| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        // A read-only root denies unlinking the run directory's own entry.
        let mut out = AfterRunDirectory {
            written: Vec::new(),
            announced: false,
            on_run_directory: || set_root_mode(0o500),
            refuse_after: false,
        };
        let code = qualify(&scratch.path, &small_options(), &mut out);
        set_root_mode(0o700);
        let code = code.unwrap();
        let written = String::from_utf8(out.written).unwrap();
        eprintln!("{written}");
        assert_eq!(code, 1);
        assert_eq!(written.matches("\n[PASS] ").count(), CHECKS.len());
        let run = written
            .lines()
            .find_map(|l| l.strip_prefix("run directory: "))
            .unwrap()
            .to_owned();
        assert!(
            written.contains(&format!(
                "\ncleanup: could not remove {}: PermissionDenied: ",
                scratch.path.join(&run).display()
            )),
            "{written}"
        );
        assert!(!written.contains("RESULT: PASS"), "{written}");
        assert!(written.ends_with("\nRESULT: FAIL\n"), "{written}");
        assert_eq!(
            root_names(&scratch.path),
            [run.clone(), "unrelated.txt".into()]
        );
        assert!(root_names(&scratch.path.join(&run)).is_empty());
        assert_eq!(
            std::fs::read(scratch.path.join("unrelated.txt")).unwrap(),
            b"keep"
        );
    }

    #[test]
    fn a_run_directory_moved_away_fails_without_removing_its_replacement() {
        let scratch = Scratch::new();
        let root = scratch.path.clone();
        let mut out = AfterRunDirectory {
            written: Vec::new(),
            announced: false,
            on_run_directory: || {
                let run = root.join(&root_names(&root)[0]);
                std::fs::rename(&run, root.join("moved")).unwrap();
                std::fs::create_dir(&run).unwrap();
                std::fs::write(run.join("foreign.txt"), b"foreign").unwrap();
            },
            refuse_after: false,
        };
        let code = qualify(&scratch.path, &small_options(), &mut out).unwrap();
        let written = String::from_utf8(out.written).unwrap();
        assert_eq!(code, 1, "{written}");
        let run = written
            .lines()
            .find_map(|l| l.strip_prefix("run directory: "))
            .unwrap()
            .to_owned();
        assert!(
            written.contains(&format!("\ncleanup: remove workspace {run}: it moved away")),
            "{written}"
        );
        assert!(!written.contains("may remain there"), "{written}");
        assert!(written.ends_with("\nRESULT: FAIL\n"), "{written}");
        assert_eq!(
            std::fs::read(scratch.path.join(&run).join("foreign.txt")).unwrap(),
            b"foreign"
        );
        assert!(root_names(&scratch.path.join("moved")).is_empty());
    }

    #[test]
    fn qualify_fails_for_a_missing_or_non_directory_root() {
        let scratch = Scratch::new();
        std::fs::write(scratch.path.join("file"), b"").unwrap();
        for root in [scratch.path.join("missing"), scratch.path.join("file")] {
            let mut out = Vec::new();
            let code = qualify(&root, &Options::default(), &mut out).unwrap();
            let out = String::from_utf8(out).unwrap();
            assert_eq!(code, 1);
            assert!(out.contains("root: cannot open: "), "{out}");
            assert!(out.ends_with("RESULT: FAIL\n"));
        }
    }

    #[test]
    fn blocking_read_reads_a_contained_file() {
        let scratch = Scratch::new();
        std::fs::write(scratch.path.join("data"), b"twelve bytes").unwrap();
        let mut out = Vec::new();
        assert_eq!(blocking_read(&scratch.path, "data", &mut out).unwrap(), 0);
        assert_eq!(out, b"read 12 bytes\n");
        let err = blocking_read(&scratch.path, "../data", &mut Vec::new()).unwrap_err();
        assert!(escape(&err), "{err:?}");
    }
}
