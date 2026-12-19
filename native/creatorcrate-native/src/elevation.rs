//! The deployment's narrowly bounded elevated startup phase
//! (DBF-L4-WP2B-DEP-F03-C1).
//!
//! The container starts with root privileges only so that the internal
//! application root (`APP_DATA_ROOT`) can be prepared for the non-root runtime
//! account where its storage would otherwise refuse that account, as an empty
//! root-owned host directory with mode `0755` bind-mounted there does. Before
//! any thread, database, job engine or child process exists, [`serve`]
//! prepares at most that one directory and then irrevocably reduces the
//! process to the runtime account ([`reduce`]). A failure of either ends the
//! process: nothing ever continues elevated. Installation operator commands
//! started with root privileges are only reduced ([`operator`]). A process
//! started without root privileges is left exactly as it is.
//!
//! The reduced process keeps the non-root supplementary groups it was started
//! with ([`retained`]), as the same container started directly as the runtime
//! account would hold them: project storage on a host directory or SMB share
//! may be usable only through a group the deployment adds (Compose
//! `group_add`, `docker run --group-add`).
//!
//! Preparation changes only the owner, group and mode of the root directory
//! itself, never anything in it and never recursively, and only where the root
//! exists, is a directory the runtime account cannot use, is empty, is reached
//! from `/` without following any symbolic link, does not overlap the projects
//! root, and is held under installation ownership acquired through the
//! ordinary primitive. That ownership is handed to ordinary startup
//! (`connected::Configuration::prepared`), so no other CreatorCrate process can
//! adopt or initialize the prepared root in between. An absent root is never
//! created here: ordinary startup creates it only where nothing shows a
//! previous installation or a migration in progress. A root the runtime
//! account can already use is never changed.

use std::ffi::{CStr, CString, OsStr};
use std::fmt;
use std::io::{self, Write};
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::{Component, Path};

use rustix::fs::{AtFlags, FileType, FlockOperation, Mode, OFlags, Stat};
use rustix::io::Errno;

use crate::NAME;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};

/// The non-root account the image creates for the application (Dockerfile).
pub(crate) const RUNTIME_ACCOUNT: &str = "creatorcrate";
/// The prepared root's mode: the mode ordinary startup gives a root it
/// creates, and the image gives the application volume's mount point.
const PREPARED_MODE: u32 = 0o750;

/// The runtime account's identities, and the supplementary groups the reduced
/// process holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Account {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    /// Sorted, without duplicates, holding `gid` and never group 0.
    pub(crate) groups: Vec<u32>,
}

impl Account {
    /// Looks up [`RUNTIME_ACCOUNT`] in the account database and determines
    /// the supplementary groups it keeps from the process's own
    /// ([`retained`]). A privileged account (uid or gid 0) is refused:
    /// reducing to it would reduce nothing. Any lookup failure is a refusal.
    fn runtime() -> Result<Account, String> {
        let name = CString::new(RUNTIME_ACCOUNT).map_err(|e| e.to_string())?;
        let what = format!("the runtime account {RUNTIME_ACCOUNT}");
        // SAFETY: getpwnam_r with a valid name and the storage `lookup` lends.
        let found = lookup(&what, |entry, buffer, found| unsafe {
            libc::getpwnam_r(name.as_ptr(), entry, buffer.as_mut_ptr(), buffer.len(), found)
        })?;
        let Some((_, uid, gid)) = found else {
            return Err(format!("{what} does not exist"));
        };
        if uid == 0 || gid == 0 {
            return Err(format!("{what} is privileged (uid {uid}, gid {gid})"));
        }
        let own = memberships(&name, gid)?;
        // SAFETY: getpwuid_r with the storage `lookup` lends.
        let root = lookup("the account of user identity 0", |entry, buffer, found| unsafe {
            libc::getpwuid_r(0, entry, buffer.as_mut_ptr(), buffer.len(), found)
        })?;
        let privileged = match root {
            Some((root, _, root_gid)) => memberships(&root, root_gid)?,
            None => Vec::new(),
        };
        Ok(Account { uid, gid, groups: retained(&current_groups()?, &privileged, &own, gid) })
    }
}

/// One account database entry's name, uid and gid, or `None` where there is
/// none, as `find` (getpwnam_r or getpwuid_r with its key bound) reports it
/// into the entry, buffer and result pointer it is lent.
fn lookup(
    what: &str,
    find: impl FnOnce(&mut libc::passwd, &mut [libc::c_char], &mut *mut libc::passwd) -> libc::c_int,
) -> Result<Option<(CString, u32, u32)>, String> {
    // SAFETY: a zeroed passwd is valid storage that the lookup fills.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let status = find(&mut entry, &mut buffer, &mut found);
    if status != 0 {
        return Err(format!("{what} could not be looked up: {}", io::Error::from_raw_os_error(status)));
    }
    if found.is_null() {
        return Ok(None);
    }
    // SAFETY: a successful lookup leaves pw_name pointing at a NUL-terminated
    // string in `buffer`, which is still alive; it is copied before return.
    let name = unsafe { CStr::from_ptr(entry.pw_name) }.to_owned();
    Ok(Some((name, entry.pw_uid, entry.pw_gid)))
}

/// The groups the account database gives the account `name` whose group is
/// `gid`: `gid` and every group listing `name` as a member, as a process
/// Docker starts as that account holds them.
fn memberships(name: &CStr, gid: u32) -> Result<Vec<u32>, String> {
    let refused = || format!("the groups of the account {} could not be looked up", name.to_string_lossy());
    let mut capacity: libc::c_int = 64;
    for _ in 0..4 {
        let mut groups = vec![0 as libc::gid_t; usize::try_from(capacity).map_err(|_| refused())?];
        let mut count = capacity;
        // SAFETY: a valid name and an array of `count` group identities.
        let status = unsafe { libc::getgrouplist(name.as_ptr(), gid, groups.as_mut_ptr(), &mut count) };
        if status >= 0 && (0..=capacity).contains(&count) {
            groups.truncate(usize::try_from(count).map_err(|_| refused())?);
            return Ok(groups);
        }
        // A failure that reports no larger count is not a short array.
        if count <= capacity {
            return Err(refused());
        }
        capacity = count;
    }
    Err(refused())
}

/// The process's current supplementary groups.
fn current_groups() -> Result<Vec<u32>, String> {
    let refused = |e: io::Error| format!("its supplementary groups cannot be read (getgroups): {e}");
    // SAFETY: a zero count with a null array only reports the count.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    let size = usize::try_from(count).map_err(|_| refused(io::Error::last_os_error()))?;
    let mut groups = vec![0 as libc::gid_t; size];
    // SAFETY: an array of `count` group identities. The process is
    // single-threaded, so its groups cannot change between the two calls.
    let filled = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    groups.truncate(usize::try_from(filled).map_err(|_| refused(io::Error::last_os_error()))?);
    Ok(groups)
}

/// The supplementary groups the reduced process keeps, from those it was
/// started with (`initial`): every one except group 0 and the groups the
/// account database gives the root account (`privileged`), together with the
/// runtime account's own groups (`own`) and its group `gid`. Started as root,
/// a container holds group 0, the root account's groups and the groups the
/// deployment adds; started as the runtime account, it holds that account's
/// groups and the same added groups. The result is the latter, so storage
/// usable through an added group stays usable while no group the image gives
/// root is ever kept. Sorted, without duplicates.
pub(crate) fn retained(initial: &[u32], privileged: &[u32], own: &[u32], gid: u32) -> Vec<u32> {
    let mut groups: Vec<u32> = initial
        .iter()
        .filter(|group| !privileged.contains(group))
        .chain(own)
        .chain([&gid])
        .copied()
        .filter(|group| *group != 0)
        .collect();
    groups.sort_unstable();
    groups.dedup();
    groups
}

/// Whether the process holds root privileges: a real, effective or saved user
/// identity of 0. An unreadable identity counts as elevated, so the reduction
/// is attempted and verified rather than skipped.
pub(crate) fn elevated() -> bool {
    let (mut real, mut effective, mut saved) = (0, 0, 0);
    // SAFETY: three valid out-pointers.
    if unsafe { libc::getresuid(&mut real, &mut effective, &mut saved) } != 0 {
        return true;
    }
    real == 0 || effective == 0 || saved == 0
}

/// The deployment's elevated phase for the internal application root `root`
/// and the projects root `projects` (both absolute, as configured). Without
/// root privileges it does nothing and returns `Ok(None)`. Otherwise it closes
/// every inherited descriptor beyond the standard three, prepares `root`
/// ([`prepare`]) and reduces the process to the runtime account ([`reduce`]),
/// returning the prepared root's ownership for ordinary startup, or the exit
/// status (1) once the refusal is reported.
pub(crate) fn serve(root: &Path, projects: &Path, err: &mut impl Write) -> Result<Option<InstallationOwnership>, u8> {
    if !elevated() {
        return Ok(None);
    }
    let started = close_inherited().and_then(|closed| Account::runtime().map(|account| (account, closed)));
    let (account, closed) = match started {
        Ok(started) => started,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: storage preparation refused: {e}; the server never runs with elevated privileges, and nothing was changed");
            return Err(1);
        }
    };
    let prepared = match prepare(root, projects, &account) {
        Ok(Preparation::Unchanged(why)) => {
            let _ = writeln!(err, "{NAME}: storage preparation: APP_DATA_ROOT {}: {why}; nothing was changed", root.display());
            None
        }
        Ok(Preparation::Ineligible(why)) => {
            let _ = writeln!(
                err,
                "{NAME}: storage preparation: APP_DATA_ROOT {} is not eligible for automatic preparation ({why}); nothing was changed, and startup continues without elevated privileges: if the runtime account (uid {}, groups {}) cannot use it, make it usable by that account or use an empty directory",
                root.display(),
                account.uid,
                listed(&account.groups)
            );
            None
        }
        Ok(Preparation::Prepared { ownership, before }) => {
            let _ = writeln!(
                err,
                "{NAME}: storage preparation: prepared the empty APP_DATA_ROOT {} for the runtime account {RUNTIME_ACCOUNT}: owner uid {} gid {} mode {:04o} changed to uid {} gid {} mode {PREPARED_MODE:04o}; nothing else was changed",
                root.display(),
                before.uid,
                before.gid,
                before.mode,
                account.uid,
                account.gid
            );
            Some(ownership)
        }
        Err(refusal) => {
            let _ = writeln!(err, "{NAME}: storage preparation refused: APP_DATA_ROOT {}: {refusal}", root.display());
            return Err(1);
        }
    };
    if let Err(e) = reduce(&account) {
        let _ = writeln!(err, "{NAME}: privilege reduction failed: {e}; the server does not start");
        return Err(1);
    }
    let _ = writeln!(err, "{NAME}: {}{}", reduced(&account), inherited(closed));
    Ok(prepared)
}

/// Reduces an installation operator command started with root privileges to
/// the runtime account before it begins, as if the image's runtime user had
/// started it: it never runs elevated. Without root privileges it does
/// nothing. `Err` carries the exit status (1) once the refusal is reported.
pub(crate) fn operator(err: &mut impl Write) -> Result<(), u8> {
    if !elevated() {
        return Ok(());
    }
    let reduction = close_inherited().and_then(|closed| {
        let account = Account::runtime()?;
        reduce(&account)?;
        Ok((account, closed))
    });
    match reduction {
        Ok((account, closed)) => {
            let _ = writeln!(err, "{NAME}: started with root privileges: {}{}", reduced(&account), inherited(closed));
            Ok(())
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: operator commands never run with elevated privileges, and the privileges could not be reduced: {e}; nothing was done");
            Err(1)
        }
    }
}

fn reduced(account: &Account) -> String {
    format!(
        "privileges reduced to the runtime account {RUNTIME_ACCOUNT}: real, effective, saved and filesystem identities uid {} gid {}, supplementary groups {} (never group 0), no capabilities, no new privileges",
        account.uid,
        account.gid,
        listed(&account.groups)
    )
}

fn listed(groups: &[u32]) -> String {
    groups.iter().map(u32::to_string).collect::<Vec<_>>().join(" ")
}

fn inherited(closed: usize) -> String {
    if closed == 0 { String::new() } else { format!("; {closed} inherited descriptor(s) closed") }
}

/// Closes every open descriptor above the standard three, so nothing the
/// elevated process inherited survives into the reduced one. Returns how many
/// were closed. Called only before any descriptor of this process's own is
/// opened.
fn close_inherited() -> Result<usize, String> {
    let listing = std::fs::read_dir("/proc/self/fd").map_err(|e| format!("its descriptors cannot be listed (/proc/self/fd): {e}"))?;
    let listed: Vec<libc::c_int> =
        listing.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok()).filter(|fd| *fd > 2).collect();
    // The listing's own descriptor is closed with it and is refused below
    // (EBADF) without being counted.
    // SAFETY: closes descriptors no Rust owner in this process holds.
    Ok(listed.into_iter().filter(|fd| unsafe { libc::close(*fd) } == 0).count())
}

/// What preparation found and did.
pub(crate) enum Preparation {
    /// Nothing needed preparing; why.
    Unchanged(String),
    /// The root needs preparation it is not eligible for; why. Nothing was
    /// changed.
    Ineligible(String),
    /// The empty root was given to the runtime account, from `before`; its
    /// ownership is held for ordinary startup.
    Prepared { ownership: InstallationOwnership, before: Before },
}

/// The prepared root's owner, group and mode before preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Before {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) mode: u32,
}

/// Why the root was not prepared and startup must not continue, and whether
/// the root's owner, group or mode had already been changed (never anything
/// else) when preparation stopped.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) kind: Kind,
    pub(crate) changed: bool,
}

#[derive(Debug)]
pub(crate) enum Kind {
    /// The root's identity is unsafe or ambiguous: a symbolic link, a path
    /// that is not normalized, a substituted directory or overlap with the
    /// projects root.
    Unsafe(String),
    /// Another holder owns the installation.
    Owned,
    /// A preparation operation failed.
    Failed { operation: &'static str, errno: Errno },
    /// The storage does not support what preparation needs, or did not keep
    /// the prepared ownership or mode.
    Unsupported(String),
}

impl Refusal {
    fn before(kind: Kind) -> Refusal {
        Refusal { kind, changed: false }
    }

    fn after(kind: Kind) -> Refusal {
        Refusal { kind, changed: true }
    }
}

fn failed(operation: &'static str) -> impl Fn(Errno) -> Kind {
    move |errno| Kind::Failed { operation, errno }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Unsafe(why) => write!(f, "unsafe or ambiguous storage identity: {why}")?,
            Kind::Owned => f.write_str("another CreatorCrate process owns this installation")?,
            Kind::Failed { operation, errno } => write!(
                f,
                "ownership or permission preparation failed: {operation}: {errno}; the deployment environment does not permit preparing it (for example a user namespace, or storage that refuses ownership changes): make it usable by the runtime account {RUNTIME_ACCOUNT}, or use the default named volume"
            )?,
            Kind::Unsupported(why) => write!(
                f,
                "unsupported storage behavior: {why}: make it usable by the runtime account {RUNTIME_ACCOUNT}, or use the default named volume"
            )?,
        }
        if self.changed {
            f.write_str("; only the directory's own owner, group or mode had been changed, for the runtime account")
        } else {
            f.write_str("; nothing was changed")
        }
    }
}

/// A directory's identity.
type Id = (u64, u64);

fn id_of(stat: &Stat) -> Id {
    (stat.st_dev, stat.st_ino)
}

/// Whether `account` can create, rename and list entries in a directory with
/// this owner, group and mode, as the ordinary permission bits decide for the
/// reduced process (owner bits for the owner, group bits for its group or any
/// supplementary group it keeps, other bits otherwise). The owner always
/// counts as able, and is never changed: it can set its own modes. Access
/// granted by ACLs is not seen, so such a directory is examined further and
/// changed only if it is empty.
pub(crate) fn usable(uid: u32, gid: u32, mode: u32, account: &Account) -> bool {
    if uid == account.uid {
        return true;
    }
    let bits = if gid == account.gid || account.groups.contains(&gid) { (mode >> 3) & 0o7 } else { mode & 0o7 };
    bits == 0o7
}

/// Prepares the internal application root `root` for `account` where it needs
/// and is eligible for it. `projects` is the projects root, never prepared and
/// never overlapping a prepared root.
pub(crate) fn prepare(root: &Path, projects: &Path, account: &Account) -> Result<Preparation, Refusal> {
    let observed = match rustix::fs::stat(root) {
        Ok(stat) => stat,
        Err(errno) if errno == Errno::NOENT => {
            return Ok(Preparation::Unchanged("it does not exist; startup creates it where nothing shows a previous installation".to_owned()));
        }
        Err(errno) => return Err(Refusal::before(failed("examining APP_DATA_ROOT (stat)")(errno))),
    };
    if FileType::from_raw_mode(observed.st_mode) != FileType::Directory {
        return Ok(Preparation::Ineligible("it is not a directory".to_owned()));
    }
    if usable(observed.st_uid, observed.st_gid, observed.st_mode, account) {
        return Ok(Preparation::Unchanged("the runtime account can already use it".to_owned()));
    }
    candidate(root, projects, account, id_of(&observed))
}

/// Prepares a root that the runtime account cannot use, whose path resolved to
/// the directory `observed`: only as described in the module documentation.
/// Every examination and change is made through one descriptor of the
/// directory reached without following symbolic links, never through the
/// path again, so no change can be redirected to another object.
fn candidate(root: &Path, projects: &Path, account: &Account, observed: Id) -> Result<Preparation, Refusal> {
    prepare_unusable(root, projects, account, observed, usable)
}

/// [`candidate`], deciding usability under ownership by `usable`.
fn prepare_unusable(
    root: &Path,
    projects: &Path,
    account: &Account,
    observed: Id,
    usable: fn(u32, u32, u32, &Account) -> bool,
) -> Result<Preparation, Refusal> {
    let identify = failed("identifying APP_DATA_ROOT (fstat)");
    let reached = reach(root).map_err(Refusal::before)?;
    let stat = rustix::fs::fstat(&reached.fd).map_err(&identify).map_err(Refusal::before)?;
    let held = id_of(&stat);
    if held != observed {
        return Err(Refusal::before(Kind::Unsafe(
            "the directory reached from / without following symbolic links is not the one APP_DATA_ROOT resolved to".to_owned(),
        )));
    }
    overlap(root, projects, held, &reached.ancestors).map_err(Refusal::before)?;
    let ownership = InstallationOwnership::acquire(root).map_err(owning).map_err(Refusal::before)?;
    // The owned object is locked, so a lock request through the reached
    // descriptor is refused only if it is that object.
    match rustix::fs::flock(&reached.fd, FlockOperation::NonBlockingLockExclusive) {
        Err(errno) if errno == Errno::WOULDBLOCK || errno == Errno::AGAIN => {}
        Ok(()) => return Err(Refusal::before(Kind::Unsafe("APP_DATA_ROOT changed while its ownership was acquired".to_owned()))),
        Err(errno) => return Err(Refusal::before(failed("confirming the owned directory (flock)")(errno))),
    }
    let stat = rustix::fs::fstat(&reached.fd).map_err(&identify).map_err(Refusal::before)?;
    let before = Before { uid: stat.st_uid, gid: stat.st_gid, mode: stat.st_mode & 0o7777 };
    if usable(before.uid, before.gid, before.mode, account) {
        return Ok(Preparation::Unchanged("the runtime account can already use it".to_owned()));
    }
    if !empty(&reached.fd).map_err(Refusal::before)? {
        return Ok(Preparation::Ineligible(format!(
            "it is not empty and is owned by uid {} gid {} with mode {:04o}; only an empty directory is prepared, and existing contents are never adopted",
            before.uid, before.gid, before.mode
        )));
    }
    let fd = reached.fd.as_raw_fd();
    // SAFETY: fchown on a descriptor this function owns.
    if unsafe { libc::fchown(fd, account.uid, account.gid) } != 0 {
        let errno = Errno::from_io_error(&io::Error::last_os_error()).unwrap_or(Errno::IO);
        return Err(Refusal::before(failed("changing its owner and group (fchown)")(errno)));
    }
    rustix::fs::fchmod(&reached.fd, Mode::from_raw_mode(PREPARED_MODE))
        .map_err(failed("setting mode 0750 (fchmod)"))
        .map_err(Refusal::after)?;
    rustix::fs::fsync(&reached.fd).map_err(failed("synchronizing it (fsync)")).map_err(Refusal::after)?;
    let after = rustix::fs::fstat(&reached.fd).map_err(&identify).map_err(Refusal::after)?;
    if (after.st_uid, after.st_gid, after.st_mode & 0o7777) != (account.uid, account.gid, PREPARED_MODE) {
        return Err(Refusal::after(Kind::Unsupported(format!(
            "after preparation the storage reports owner uid {} gid {} mode {:04o}, not uid {} gid {} mode {PREPARED_MODE:04o}",
            after.st_uid,
            after.st_gid,
            after.st_mode & 0o7777,
            account.uid,
            account.gid
        ))));
    }
    match rustix::fs::stat(root) {
        Ok(stat) if id_of(&stat) == held => Ok(Preparation::Prepared { ownership, before }),
        _ => Err(Refusal::after(Kind::Unsafe("APP_DATA_ROOT no longer resolves to the directory just prepared".to_owned()))),
    }
}

fn owning(e: OwnershipError) -> Kind {
    match e {
        OwnershipError::Contended => Kind::Owned,
        OwnershipError::Unsupported(errno) => Kind::Unsupported(format!("its filesystem does not support the installation ownership lock ({errno})")),
        OwnershipError::Missing | OwnershipError::NotDirectory => {
            Kind::Unsafe(format!("APP_DATA_ROOT changed while its ownership was acquired ({e})"))
        }
        OwnershipError::PermissionDenied(errno) | OwnershipError::Open(errno) | OwnershipError::Lock(errno) => {
            Kind::Failed { operation: "acquiring installation ownership (open, flock)", errno }
        }
    }
}

/// The root directory reached from `/` without following symbolic links, and
/// the identities of the directories on the way, `/` first.
pub(crate) struct Reached {
    pub(crate) fd: OwnedFd,
    pub(crate) ancestors: Vec<Id>,
}

/// Opens `root` (absolute) one component at a time from `/`, refusing any
/// symbolic link, `.` or `..` and the filesystem root itself. Mount points are
/// crossed as ordinary directories.
pub(crate) fn reach(root: &Path) -> Result<Reached, Kind> {
    let mut names = Vec::new();
    for (index, component) in root.components().enumerate() {
        match component {
            Component::RootDir if index == 0 => {}
            Component::Normal(name) => names.push(name),
            _ => return Err(Kind::Unsafe("APP_DATA_ROOT is not a normalized absolute path".to_owned())),
        }
    }
    if !root.has_root() {
        return Err(Kind::Unsafe("APP_DATA_ROOT is not a normalized absolute path".to_owned()));
    }
    let Some((last, parents)) = names.split_last() else {
        return Err(Kind::Unsafe("APP_DATA_ROOT is the filesystem root".to_owned()));
    };
    let identify =
        |dir: &OwnedFd| rustix::fs::fstat(dir).map(|stat| id_of(&stat)).map_err(failed("identifying a directory of APP_DATA_ROOT's path (fstat)"));
    let mut dir =
        rustix::fs::open("/", OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).map_err(failed("opening / (open)"))?;
    let mut ancestors = Vec::with_capacity(names.len());
    for name in parents {
        ancestors.push(identify(&dir)?);
        dir = step(&dir, name, OFlags::PATH)?;
    }
    ancestors.push(identify(&dir)?);
    let fd = step(&dir, last, OFlags::RDONLY)?;
    Ok(Reached { fd, ancestors })
}

fn step(dir: &OwnedFd, name: &OsStr, access: OFlags) -> Result<OwnedFd, Kind> {
    let opened = rustix::fs::openat(dir, name, access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty());
    opened.or_else(|errno| match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
            Err(Kind::Unsafe(format!("{} on APP_DATA_ROOT's path is a symbolic link", name.display())))
        }
        Ok(_) if errno == Errno::NOTDIR => Err(Kind::Unsafe(format!("{} on APP_DATA_ROOT's path is not a directory", name.display()))),
        _ => Err(Kind::Failed { operation: "opening APP_DATA_ROOT's path without following symbolic links (openat O_NOFOLLOW)", errno }),
    })
}

/// Refuses a root that is, contains or lies within the projects root, by
/// path or by identity (the same directory reached through another mount).
fn overlap(root: &Path, projects: &Path, held: Id, ancestors: &[Id]) -> Result<(), Kind> {
    let refused = || Kind::Unsafe("APP_DATA_ROOT and PROJECTS_ROOT overlap; project storage is never prepared".to_owned());
    if root.starts_with(projects) || projects.starts_with(root) {
        return Err(refused());
    }
    match rustix::fs::stat(projects) {
        Ok(stat) if id_of(&stat) == held || ancestors.contains(&id_of(&stat)) => Err(refused()),
        _ => Ok(()),
    }
}

/// Whether the directory holds no entry but `.` and `..`.
fn empty(dir: &OwnedFd) -> Result<bool, Kind> {
    let listing = failed("listing APP_DATA_ROOT (getdents)");
    for entry in rustix::fs::Dir::read_from(dir).map_err(&listing)? {
        let entry = entry.map_err(&listing)?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Irrevocably reduces the single-threaded process to `account`: supplementary
/// groups to the ones it keeps ([`retained`]), then real, effective and saved
/// group and user identities (the filesystem identities follow), which clears
/// every capability; no new privileges for this process and everything it
/// starts; dumpable again, as a process started by that account is, so its own
/// `/proc` entries stay its own. Then verifies the result ([`verify`]).
pub(crate) fn reduce(account: &Account) -> Result<(), String> {
    if account.groups.contains(&0) || !account.groups.contains(&account.gid) {
        return Err(format!("the supplementary groups {:?} hold group 0 or lack group {}", account.groups, account.gid));
    }
    let status = std::fs::read_to_string("/proc/self/status").map_err(|e| format!("its status cannot be read (/proc/self/status): {e}"))?;
    if field(&status, "Threads") != Some("1") {
        return Err("the process is not single-threaded".to_owned());
    }
    let last = |what: &str| format!("{what}: {}", io::Error::last_os_error());
    let groups = &account.groups;
    // SAFETY: each call takes plain integers or a valid array of its length.
    unsafe {
        if libc::setgroups(groups.len(), groups.as_ptr()) != 0 {
            return Err(last("setgroups"));
        }
        if libc::setresgid(account.gid, account.gid, account.gid) != 0 {
            return Err(last("setresgid"));
        }
        if libc::setresuid(account.uid, account.uid, account.uid) != 0 {
            return Err(last("setresuid"));
        }
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) != 0 {
            return Err(last("prctl(PR_SET_NO_NEW_PRIVS)"));
        }
        if libc::prctl(libc::PR_SET_DUMPABLE, 1 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) != 0 {
            return Err(last("prctl(PR_SET_DUMPABLE)"));
        }
    }
    verify(account)
}

/// Verifies a completed reduction from the kernel's own account of the
/// process, and that root privileges cannot be reacquired.
fn verify(account: &Account) -> Result<(), String> {
    let status = std::fs::read_to_string("/proc/self/status").map_err(|e| format!("its status cannot be read (/proc/self/status): {e}"))?;
    check(&status, account)?;
    let root = [0 as libc::gid_t];
    // SAFETY: plain integer arguments or a valid array of its length; a
    // success is refused below.
    if unsafe { libc::setuid(0) } == 0 || unsafe { libc::setgid(0) } == 0 || unsafe { libc::setgroups(root.len(), root.as_ptr()) } == 0 {
        return Err("root privileges could be reacquired".to_owned());
    }
    Ok(())
}

/// Checks `/proc/self/status` text for a completely reduced process: every
/// user identity `account.uid`, every group identity `account.gid`, exactly
/// the supplementary groups it keeps (never group 0), no inheritable,
/// permitted, effective or ambient capability, and no new privileges.
pub(crate) fn check(status: &str, account: &Account) -> Result<(), String> {
    let all = |name: &str, expected: u32| match field(status, name) {
        Some(values) if values.split_whitespace().count() == 4 && values.split_whitespace().all(|v| v == expected.to_string()) => Ok(()),
        values => Err(format!("{name} is {values:?}, not {expected} throughout")),
    };
    all("Uid", account.uid)?;
    all("Gid", account.gid)?;
    let reported = field(status, "Groups");
    let mut groups = reported
        .map(|groups| groups.split_whitespace().map(str::parse).collect::<Result<Vec<u32>, _>>())
        .and_then(Result::ok)
        .ok_or_else(|| format!("the supplementary groups are {reported:?}, not a list of group identities"))?;
    groups.sort_unstable();
    if groups.contains(&0) || groups != account.groups {
        return Err(format!("the supplementary groups are {groups:?}, not {:?}", account.groups));
    }
    for name in ["CapInh", "CapPrm", "CapEff", "CapAmb"] {
        match field(status, name) {
            Some(value) if !value.is_empty() && value.bytes().all(|b| b == b'0') => {}
            value => return Err(format!("{name} is {value:?}, not empty")),
        }
    }
    match field(status, "NoNewPrivs") {
        Some("1") => Ok(()),
        value => Err(format!("NoNewPrivs is {value:?}, not 1")),
    }
}

fn field<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    status.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':')).map(str::trim)
}

#[cfg(test)]
mod tests;
