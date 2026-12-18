//! Protected legacy retirement (NAA-WP4-D03) and the downgrade sentinel
//! (NAA-WP4-D04, R3).
//!
//! `APP_DATA_ROOT/authentication-retired/` (mode 0700) holds one directory
//! per conversion attempt, named by the attempt's store identity (mode
//! 0700). Before retirement it holds the attempt's manifest
//! (`conversion.json`, 0600) and the prepared directory sentinel at
//! `auth-enablement.json` (a 0700 directory holding only `NOTICE`, 0400,
//! naming the attempt). Before an attempt is published, the primitive
//! qualification briefly uses a directory of its own there ([`qualify`]).
//! Retirement exchanges that sentinel with the outgoing
//! enablement file in one `renameat2(RENAME_EXCHANGE)`, so the operational
//! name always holds one of them, and then moves the credential file in
//! with `RENAME_NOREPLACE`. Both renames keep the files' bytes, inode and
//! metadata. Retired files are never removed, rewritten or read as
//! authority; only conversion recovery confirms them against the manifest.
//!
//! Every object is reached relative to a descriptor without following a
//! final symbolic link and accepted only as exactly what it must be: of the
//! expected type and mode, owned by the effective user, single-linked if a
//! file. Nothing questionable is repaired or removed.
//!
//! The outgoing implementation (from Phase 13, `7bd2bd54`) refuses a
//! non-regular `auth-enablement.json` at startup, in `auth:reset` and in
//! every transition (`assertUsableExistingFile`), so the sentinel stops it
//! from treating the installation as an uninitialized disabled one. Older
//! executables, deliberate removal of the sentinel and unsupported
//! executables are outside that protection.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd, AsRawFd as _, BorrowedFd, OwnedFd};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, Stat, StatxFlags};
use rustix::io::Errno;

use super::super::evidence::{Identity, rename_definite};
use super::super::layout::{FileId, RETIRED};
use super::legacy::{CREDENTIAL, ENABLEMENT, SourceFile};
use super::{Artifact, ConversionError, Primitive, RetirementDefect, Step};

const DIRECTORY_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;
const NOTICE_MODE: u32 = 0o400;
pub(super) const MANIFEST: &str = "conversion.json";
const NOTICE: &str = "NOTICE";
/// A primitive qualification's own directory in the namespace is this
/// prefix and a fresh random identity; inside it the qualification creates
/// only these names, and in its inner directory only `EXCHANGED` and
/// `MOVED`.
pub(super) const QUALIFICATION_PREFIX: &str = ".qualification-";
const EXCHANGED: &str = "exchanged";
const INNER: &str = "inner";
const MOVED: &str = "moved";
const MANIFEST_FORMAT: &str = "creatorcrate-authentication-conversion";
const MANIFEST_LIMIT: u64 = 4096;

fn access(object: Artifact) -> impl Fn(Errno) -> ConversionError {
    move |errno| ConversionError::Retirement(RetirementDefect::Access(object, errno))
}

fn questionable(object: Artifact) -> ConversionError {
    ConversionError::Retirement(RetirementDefect::Questionable(object))
}

/// Whether `stat` is exactly a `kind` object of `mode`, owned by the
/// effective user (and single-linked if a file).
fn exact(stat: &Stat, kind: FileType, mode: u32) -> bool {
    FileType::from_raw_mode(stat.st_mode) == kind
        && (kind == FileType::Directory || stat.st_nlink == 1)
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o7777 == mode
}

fn lookup(dir: impl AsFd, name: &str, object: Artifact) -> Result<Option<Stat>, ConversionError> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(errno) => Err(access(object)(errno)),
    }
}

/// Opens the exact directory `name` in `dir`; `None` when absent.
fn open_directory(dir: impl AsFd, name: &str, object: Artifact) -> Result<Option<OwnedFd>, ConversionError> {
    let dir = dir.as_fd();
    let Some(found) = lookup(dir, name, object)? else {
        return Ok(None);
    };
    if !exact(&found, FileType::Directory, DIRECTORY_MODE) {
        return Err(questionable(object));
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, name, flags, Mode::empty()).map_err(access(object))?;
    let stat = rustix::fs::fstat(&fd).map_err(access(object))?;
    if FileId::of(&stat) != FileId::of(&found) || !exact(&stat, FileType::Directory, DIRECTORY_MODE) {
        return Err(questionable(object));
    }
    Ok(Some(fd))
}

/// Exclusively creates the directory `name` in `dir` with its exact mode,
/// synchronized into `dir`.
fn create_directory(dir: &OwnedFd, name: &str, object: Artifact) -> Result<OwnedFd, ConversionError> {
    rustix::fs::mkdirat(dir, name, Mode::from_raw_mode(DIRECTORY_MODE)).map_err(access(object))?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, name, flags, Mode::empty()).map_err(access(object))?;
    // The creation mode is narrowed by the umask; the exact mode is set on
    // the object just created.
    rustix::fs::fchmod(&fd, Mode::from_raw_mode(DIRECTORY_MODE)).map_err(access(object))?;
    rustix::fs::fsync(&fd).map_err(access(object))?;
    rustix::fs::fsync(dir).map_err(access(object))?;
    Ok(fd)
}

/// Exclusively creates the file `name` in `dir` holding `contents` with
/// `mode`, synchronized; returns the identity of the file created.
fn create_file(dir: &OwnedFd, name: &str, contents: &[u8], mode: u32, object: Artifact) -> Result<FileId, ConversionError> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, name, flags, Mode::from_raw_mode(FILE_MODE)).map_err(access(object))?;
    let created = FileId::of(&rustix::fs::fstat(&fd).map_err(access(object))?);
    let mut file = File::from(fd);
    let io = |error: std::io::Error| access(object)(Errno::from_io_error(&error).unwrap_or(Errno::IO));
    file.write_all(contents).map_err(io)?;
    rustix::fs::fchmod(&file, Mode::from_raw_mode(mode)).map_err(access(object))?;
    file.sync_all().map_err(io)?;
    Ok(created)
}

/// Opens the regular file `name` in `dir`, examined as `found`, and confirms
/// that the descriptor reached that same object and that it is still
/// `acceptable`; otherwise `refused`.
fn open_examined(
    dir: impl AsFd,
    name: &str,
    found: &Stat,
    acceptable: impl Fn(&Stat) -> bool,
    refused: ConversionError,
    object: Artifact,
) -> Result<File, ConversionError> {
    #[cfg(test)]
    super::stop::opening_examined(name);
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, name, flags, Mode::empty()).map_err(access(object))?;
    let opened = rustix::fs::fstat(&fd).map_err(access(object))?;
    if FileId::of(&opened) != FileId::of(found) || !acceptable(&opened) {
        return Err(refused);
    }
    Ok(File::from(fd))
}

fn sync(dir: &OwnedFd, object: Artifact) -> Result<(), ConversionError> {
    rustix::fs::fsync(dir).map_err(access(object))
}

/// The retirement namespace, created if `create` and absent.
pub(in crate::authentication) fn namespace(root: &OwnedFd, create: bool) -> Result<Option<OwnedFd>, ConversionError> {
    match open_directory(root, RETIRED, Artifact::Namespace)? {
        Some(fd) => Ok(Some(fd)),
        None if create => {
            let fd = create_directory(root, RETIRED, Artifact::Namespace)?;
            Ok(Some(fd))
        }
        None => Ok(None),
    }
}

/// The attempt's directory in `namespace`, created if `create` and absent.
pub(in crate::authentication) fn attempt(namespace: &OwnedFd, store: Identity, create: bool) -> Result<Option<OwnedFd>, ConversionError> {
    let name = store.hex();
    match open_directory(namespace, &name, Artifact::Attempt)? {
        Some(fd) => Ok(Some(fd)),
        None if create => create_directory(namespace, &name, Artifact::Attempt).map(Some),
        None => Ok(None),
    }
}

/// Where the attempt stands with respect to irreversible retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// The outgoing enablement file has not been exchanged.
    Before,
    /// The exchange happened: the attempt holds the outgoing enablement file.
    Retired,
}

/// Classifies the attempt `store` by what its directory holds at the
/// enablement name: the outgoing file only once the exchange happened.
pub(super) fn phase(root: &OwnedFd, store: Identity) -> Result<Phase, ConversionError> {
    let Some(namespace) = namespace(root, false)? else { return Ok(Phase::Before) };
    let Some(attempt) = attempt(&namespace, store, false)? else { return Ok(Phase::Before) };
    match lookup(&attempt, ENABLEMENT, Artifact::Sentinel)? {
        None => Ok(Phase::Before),
        Some(stat) => match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => Ok(Phase::Before),
            FileType::RegularFile => Ok(Phase::Retired),
            _ => Err(questionable(Artifact::Sentinel)),
        },
    }
}

/// The text of the sentinel's notice, naming the attempt.
fn notice(store: Identity) -> String {
    format!(
        "This directory replaced the outgoing CreatorCrate authentication enablement record\n\
         when its authentication authority was converted to native storage (store {}).\n\
         The original record is retained at authentication-retired/{}/auth-enablement.json.\n\
         It is not an operational authority. Do not remove or replace this directory.\n",
        store.hex(),
        store.hex()
    )
}

/// Confirms that `name` in `dir` is the attempt's sentinel: a 0700
/// directory of the effective user holding exactly `NOTICE`, a single-linked
/// 0400 file naming the attempt.
fn confirm_sentinel(dir: &OwnedFd, name: &str, store: Identity) -> Result<bool, ConversionError> {
    let object = Artifact::Sentinel;
    let Some(sentinel) = open_directory(dir, name, object)? else { return Ok(false) };
    let listing = rustix::fs::Dir::read_from(&sentinel).map_err(access(object))?;
    for entry in listing {
        let entry = entry.map_err(access(object))?;
        let entry = entry.file_name().to_bytes();
        if entry != b"." && entry != b".." && entry != NOTICE.as_bytes() {
            return Err(questionable(object));
        }
    }
    let Some(found) = lookup(&sentinel, NOTICE, object)? else { return Err(questionable(object)) };
    let notice_file = |stat: &Stat| exact(stat, FileType::RegularFile, NOTICE_MODE);
    if !notice_file(&found) {
        return Err(questionable(object));
    }
    let file = open_examined(&sentinel, NOTICE, &found, notice_file, questionable(object), object)?;
    let expected = notice(store);
    let mut bytes = Vec::new();
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| access(object)(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    if bytes != expected.as_bytes() {
        return Err(questionable(object));
    }
    Ok(true)
}

/// Confirms that the operational enablement name holds the attempt's
/// sentinel.
pub(super) fn confirm_installed_sentinel(root: &OwnedFd, store: Identity) -> Result<(), ConversionError> {
    if confirm_sentinel(root, ENABLEMENT, store)? {
        Ok(())
    } else {
        Err(ConversionError::Retirement(RetirementDefect::SentinelMissing))
    }
}

/// The largest fdinfo record read.
const FDINFO_LIMIT: u64 = 64 * 1024;

/// The identity of the mount `name` in `dir` is reached through (of `dir`
/// itself when `name` is empty); `None` when absent.
///
/// `statx` reports it where the kernel offers `STATX_MNT_ID`. Where it does
/// not, or `statx` is missing or denied (`ENOSYS`, or `EPERM` from a
/// container's system-call policy), the identity is read for a descriptor of
/// the object itself from procfs (`/proc/thread-self/fdinfo`, its
/// `mnt_id`). Both give the kernel's identity of the mount, the one
/// mountinfo lists, which differs between two mounts of one filesystem
/// where the device number does not. An identity neither gives refuses the
/// placement; nothing is assumed from the device number.
pub(in crate::authentication) fn mount_of(dir: impl AsFd, name: &str) -> Result<Option<u64>, ConversionError> {
    let dir = dir.as_fd();
    match statx_mount(dir, name) {
        Ok(Some(mount)) => return Ok(Some(mount)),
        Ok(None) | Err(Errno::NOSYS | Errno::PERM) => {}
        Err(Errno::NOENT) => return Ok(None),
        Err(errno) => return Err(access(Artifact::Qualification)(errno)),
    }
    mount_through_descriptor(dir, name)
}

/// The mount identity `statx` reports, if it reports one.
fn statx_mount(dir: BorrowedFd<'_>, name: &str) -> Result<Option<u64>, Errno> {
    #[cfg(test)]
    let substitute = super::stop::statx();
    #[cfg(test)]
    if let Some(super::stop::Statx::Unavailable(errno)) = substitute {
        return Err(errno);
    }
    let flags = if name.is_empty() { AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW } else { AtFlags::SYMLINK_NOFOLLOW };
    let found = rustix::fs::statx(dir, name, flags, StatxFlags::MNT_ID)?;
    #[cfg(test)]
    if substitute == Some(super::stop::Statx::WithoutMountId) {
        return Ok(None);
    }
    Ok((found.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(found.stx_mnt_id))
}

/// The mount identity of `name` in `dir` read for a descriptor of it: the
/// object is looked up, opened without following a final link (`O_PATH`,
/// no access to its contents), and accepted only as the object looked up,
/// so the identity read is that of the object examined.
fn mount_through_descriptor(dir: BorrowedFd<'_>, name: &str) -> Result<Option<u64>, ConversionError> {
    let unidentified = |errno| ConversionError::Primitive { primitive: Primitive::Placement, errno };
    if name.is_empty() {
        return mount_id(dir).map(Some).map_err(unidentified);
    }
    let Some(found) = lookup(dir, name, Artifact::Qualification)? else {
        return Ok(None);
    };
    #[cfg(test)]
    super::stop::opening_examined(name);
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, name, flags, Mode::empty()).map_err(|errno| match errno {
        // Gone since it was looked up.
        Errno::NOENT => unidentified(Errno::AGAIN),
        errno => access(Artifact::Qualification)(errno),
    })?;
    let opened = rustix::fs::fstat(&fd).map_err(access(Artifact::Qualification))?;
    if FileId::of(&opened) != FileId::of(&found) {
        return Err(unidentified(Errno::AGAIN));
    }
    mount_id(fd.as_fd()).map(Some).map_err(unidentified)
}

/// The `mnt_id` of this thread's descriptor `fd` from its fdinfo record. The
/// descriptor stays open while it is read, so its number names it. A record
/// without exactly one well-formed `mnt_id` is not an identity (`ENOTSUP`).
fn mount_id(fd: BorrowedFd<'_>) -> Result<u64, Errno> {
    let record = fdinfo(fd)?;
    let mut found = None;
    for line in record.split(|&byte| byte == b'\n') {
        let Some(value) = line.strip_prefix(b"mnt_id:") else { continue };
        let value = std::str::from_utf8(value).map_err(|_| Errno::NOTSUP)?.trim_matches(|c| c == ' ' || c == '\t');
        let parsed = (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.parse::<u64>().ok())
            .flatten()
            .ok_or(Errno::NOTSUP)?;
        if found.replace(parsed).is_some() {
            return Err(Errno::NOTSUP);
        }
    }
    found.ok_or(Errno::NOTSUP)
}

fn fdinfo(fd: BorrowedFd<'_>) -> Result<Vec<u8>, Errno> {
    #[cfg(test)]
    if let Some(substitute) = super::stop::fdinfo() {
        return substitute;
    }
    let path = format!("/proc/thread-self/fdinfo/{}", fd.as_raw_fd());
    let record = rustix::fs::open(path.as_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    let mut bytes = Vec::new();
    File::from(record)
        .take(FDINFO_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| Errno::from_io_error(&error).unwrap_or(Errno::IO))?;
    if bytes.len() as u64 > FDINFO_LIMIT {
        return Err(Errno::FBIG);
    }
    Ok(bytes)
}

/// Confirms the retirement placement: the legacy files, and each of
/// `directories` (the namespace, and the attempt's directory once it
/// exists), on the root's own mount. A rename between mounts fails with
/// `EXDEV` even within one filesystem, and a legacy file mounted on its own
/// cannot be renamed at all; the device number alone does not show either.
pub(super) fn placement(root: &OwnedFd, directories: &[&OwnedFd]) -> Result<(), ConversionError> {
    let misplaced = || ConversionError::Primitive { primitive: Primitive::Placement, errno: Errno::XDEV };
    let here = mount_of(root, "")?.ok_or_else(misplaced)?;
    for name in [ENABLEMENT, CREDENTIAL] {
        if mount_of(root, name)?.is_some_and(|mount| mount != here) {
            return Err(misplaced());
        }
    }
    for directory in directories {
        if mount_of(directory, "")? != Some(here) {
            return Err(misplaced());
        }
    }
    Ok(())
}

/// Qualifies retirement before anything durable is published (NAA-WP4-D02,
/// R2, R3): the placement, then the primitives exercised on the root's own
/// mount inside the retirement namespace, in the topology retirement uses.
/// `RENAME_EXCHANGE` must trade a file and a directory between two
/// directories, and `RENAME_NOREPLACE` must refuse an existing name and move
/// a file to a free one. No non-atomic substitute exists.
///
/// The objects are the qualification's own: created exclusively in a fresh
/// directory named by a random identity, each identified by the identity it
/// was created with, and removed on every return, success or refusal, only
/// where found with that identity. Anything else is left as it is, and so is
/// the qualification's directory then. The namespace, if this qualification
/// created it, is removed again when empty, so a refusal leaves the root as
/// it was. Nothing durable records the objects: an abrupt termination while
/// they exist leaves them, inert, unidentifiable and never removed, and they
/// are never read as authority.
pub(super) fn qualify(root: &OwnedFd) -> Result<(), ConversionError> {
    let (namespace, created) = match open_directory(root, RETIRED, Artifact::Namespace)? {
        Some(namespace) => (namespace, None),
        None => {
            let namespace = create_directory(root, RETIRED, Artifact::Namespace)?;
            let id = FileId::of(&rustix::fs::fstat(&namespace).map_err(access(Artifact::Namespace))?);
            (namespace, Some(id))
        }
    };
    let result = placement(root, &[&namespace]).and_then(|()| exercise(&namespace));
    let removed = match created {
        Some(id) => remove_created_namespace(root, id),
        None => Ok(()),
    };
    result.and(removed)
}

/// Removes the namespace this qualification created, when it is still that
/// object and empty; otherwise leaves it.
fn remove_created_namespace(root: &OwnedFd, created: FileId) -> Result<(), ConversionError> {
    let object = Artifact::Namespace;
    if lookup(root, RETIRED, object)?.is_none_or(|stat| FileId::of(&stat) != created) {
        return Err(ConversionError::Unidentified(object));
    }
    match rustix::fs::unlinkat(root, RETIRED, AtFlags::REMOVEDIR) {
        Ok(()) => sync(root, object),
        Err(Errno::NOTEMPTY | Errno::EXIST) => Err(ConversionError::Unidentified(object)),
        Err(errno) => Err(access(object)(errno)),
    }
}

/// The objects one qualification created, by identity.
struct Created {
    ids: Vec<FileId>,
    inner: Option<OwnedFd>,
}

fn exercise(namespace: &OwnedFd) -> Result<(), ConversionError> {
    let object = Artifact::Qualification;
    let name = format!("{QUALIFICATION_PREFIX}{}", Identity::generate().map_err(ConversionError::Storage)?.hex());
    let directory = create_directory(namespace, &name, object)?;
    let mut created = Created { ids: vec![FileId::of(&rustix::fs::fstat(&directory).map_err(access(object))?)], inner: None };
    let result = exchange_and_move(&directory, &mut created);
    let removed = remove_created(namespace, &name, &directory, &created);
    result.and(removed)
}

/// The primitives, as retirement uses them: a file of one directory
/// exchanged with a directory of another, then a file moved into the other
/// without replacing what is there.
fn exchange_and_move(directory: &OwnedFd, created: &mut Created) -> Result<(), ConversionError> {
    let object = Artifact::Qualification;
    let file = create_file(directory, EXCHANGED, b"", FILE_MODE, object)?;
    created.ids.push(file);
    let inner: &OwnedFd = created.inner.insert(create_directory(directory, INNER, object)?);
    created.ids.push(FileId::of(&rustix::fs::fstat(inner).map_err(access(object))?));
    let exchanged = create_directory(inner, EXCHANGED, object)?;
    let swapped = FileId::of(&rustix::fs::fstat(&exchanged).map_err(access(object))?);
    created.ids.push(swapped);
    drop(exchanged);
    let moving = create_file(directory, MOVED, b"", FILE_MODE, object)?;
    created.ids.push(moving);
    let id = |dir: &OwnedFd, name| lookup(dir, name, object).map(|stat| stat.map(|stat| FileId::of(&stat)));
    let refused = |primitive, errno| ConversionError::Primitive { primitive, errno };

    if let Err(errno) = rename(directory, EXCHANGED, inner, EXCHANGED, RenameFlags::EXCHANGE, Primitive::Exchange) {
        return Err(refused(Primitive::Exchange, errno));
    }
    #[cfg(test)]
    super::stop::point(super::Stop::DuringQualification)?;
    if id(directory, EXCHANGED)? != Some(swapped) || id(inner, EXCHANGED)? != Some(file) {
        return Err(refused(Primitive::Exchange, Errno::NOTSUP));
    }
    match rename(directory, MOVED, inner, EXCHANGED, RenameFlags::NOREPLACE, Primitive::NoReplace) {
        Err(Errno::EXIST) => {}
        Ok(()) => return Err(refused(Primitive::NoReplace, Errno::NOTSUP)),
        Err(errno) => return Err(refused(Primitive::NoReplace, errno)),
    }
    if id(inner, EXCHANGED)? != Some(file) || id(directory, MOVED)? != Some(moving) {
        return Err(refused(Primitive::NoReplace, Errno::NOTSUP));
    }
    if let Err(errno) = rename(directory, MOVED, inner, MOVED, RenameFlags::NOREPLACE, Primitive::NoReplace) {
        return Err(refused(Primitive::NoReplace, errno));
    }
    if id(inner, MOVED)? != Some(moving) || id(directory, MOVED)?.is_some() {
        return Err(refused(Primitive::NoReplace, Errno::NOTSUP));
    }
    Ok(())
}

/// One qualifying rename (a test may make the kernel's refusal of
/// `primitive` happen here).
fn rename(from: &OwnedFd, old: &str, to: &OwnedFd, new: &str, flags: RenameFlags, primitive: Primitive) -> rustix::io::Result<()> {
    #[cfg(test)]
    if let Some(errno) = super::stop::refusal(primitive) {
        return Err(errno);
    }
    #[cfg(not(test))]
    let _ = primitive;
    rustix::fs::renameat_with(from, old, to, new, flags)
}

/// Removes what the qualification created, wherever its renames left it:
/// each name it uses is removed only when it holds an object of the
/// qualification's own identity, its inner directory first, then its
/// directory. Anything else stays, and with it the directory holding it.
fn remove_created(namespace: &OwnedFd, name: &str, directory: &OwnedFd, created: &Created) -> Result<(), ConversionError> {
    let object = Artifact::Qualification;
    let remove = |dir: &OwnedFd, entry: &str| -> Result<(), ConversionError> {
        let Some(found) = lookup(dir, entry, object)? else { return Ok(()) };
        if !created.ids.contains(&FileId::of(&found)) {
            return Err(ConversionError::Unidentified(object));
        }
        let flags = if FileType::from_raw_mode(found.st_mode) == FileType::Directory { AtFlags::REMOVEDIR } else { AtFlags::empty() };
        rustix::fs::unlinkat(dir, entry, flags).map_err(|errno| match errno {
            // A directory of its own holding something else.
            Errno::NOTEMPTY | Errno::EXIST => ConversionError::Unidentified(object),
            other => access(object)(other),
        })
    };
    let inner = created.inner.as_ref();
    // Every removal is attempted; the first failure is reported.
    let removals = [
        inner.map_or(Ok(()), |inner| remove(inner, EXCHANGED)),
        inner.map_or(Ok(()), |inner| remove(inner, MOVED)),
        remove(directory, EXCHANGED),
        remove(directory, MOVED),
        remove(directory, INNER),
        remove(namespace, name),
    ];
    removals.into_iter().collect::<Result<(), _>>()?;
    sync(namespace, Artifact::Namespace)
}

/// What the attempt durably records before retirement, so that recovery
/// confirms the retired files and the prepared authority against it and
/// never against anything reread from live sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Manifest {
    pub(super) installation: Identity,
    pub(super) store: Identity,
    pub(super) enabled: bool,
    pub(super) enablement: SourceFile,
    pub(super) credential: Option<SourceFile>,
    /// The session rows examined, and imported.
    pub(super) rows: u64,
    pub(super) imported: u64,
    /// SHA-256 of what the session acquisition measured and read.
    pub(super) acquired: [u8; 32],
    /// SHA-256 of the prepared authority and its sessions as stored.
    pub(super) prepared: [u8; 32],
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn file_json(file: &SourceFile) -> String {
    format!(
        "{{\"device\":{},\"inode\":{},\"size\":{},\"mode\":{},\"owner\":{},\"modified\":[{},{}],\"sha256\":\"{}\"}}",
        file.device,
        file.inode,
        file.size,
        file.mode,
        file.owner,
        file.modified.0,
        file.modified.1,
        hex(&file.sha256)
    )
}

impl Manifest {
    /// The canonical encoding: fixed field order, no insignificant
    /// whitespace, one terminating line feed.
    pub(super) fn encode(&self) -> String {
        format!(
            "{{\"format\":\"{MANIFEST_FORMAT}\",\"version\":1,\"installation\":\"{}\",\"store\":\"{}\",\"enabled\":{},\
             \"enablement\":{},\"credential\":{},\"sessions\":{{\"rows\":{},\"imported\":{},\"acquired\":\"{}\"}},\
             \"prepared\":\"{}\"}}\n",
            self.installation.hex(),
            self.store.hex(),
            self.enabled,
            file_json(&self.enablement),
            self.credential.as_ref().map_or_else(|| "null".to_owned(), file_json),
            self.rows,
            self.imported,
            hex(&self.acquired),
            hex(&self.prepared)
        )
    }

    /// Decodes strictly: exactly the canonical encoding of a manifest.
    fn decode(bytes: &[u8]) -> Option<Manifest> {
        let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let digest = |value: &serde_json::Value| -> Option<[u8; 32]> {
            let text = value.as_str()?;
            if text.len() != 64 {
                return None;
            }
            let mut out = [0u8; 32];
            for (i, byte) in out.iter_mut().enumerate() {
                *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
            }
            Some(out)
        };
        let file = |value: &serde_json::Value| -> Option<SourceFile> {
            let modified = value.get("modified")?.as_array()?;
            Some(SourceFile {
                device: value.get("device")?.as_u64()?,
                inode: value.get("inode")?.as_u64()?,
                size: value.get("size")?.as_u64()?,
                mode: u32::try_from(value.get("mode")?.as_u64()?).ok()?,
                owner: u32::try_from(value.get("owner")?.as_u64()?).ok()?,
                modified: (modified.first()?.as_i64()?, modified.get(1)?.as_i64()?),
                sha256: digest(value.get("sha256")?)?,
            })
        };
        let sessions = value.get("sessions")?;
        let manifest = Manifest {
            installation: Identity::parse(value.get("installation")?.as_str()?)?,
            store: Identity::parse(value.get("store")?.as_str()?)?,
            enabled: value.get("enabled")?.as_bool()?,
            enablement: file(value.get("enablement")?)?,
            credential: match value.get("credential")? {
                serde_json::Value::Null => None,
                other => Some(file(other)?),
            },
            rows: sessions.get("rows")?.as_u64()?,
            imported: sessions.get("imported")?.as_u64()?,
            acquired: digest(sessions.get("acquired")?)?,
            prepared: digest(value.get("prepared")?)?,
        };
        (manifest.encode().as_bytes() == bytes).then_some(manifest)
    }
}

/// Prepares the attempt's retirement before the exchange: the manifest and
/// the sentinel (`NOTICE` first, so the directory is never seen empty by a
/// confirmation), each synchronized, then the attempt, the namespace and
/// the root.
pub(super) fn prepare(
    root: &OwnedFd,
    namespace: &OwnedFd,
    attempt: &OwnedFd,
    manifest: &Manifest,
) -> Result<(), ConversionError> {
    create_file(attempt, MANIFEST, manifest.encode().as_bytes(), FILE_MODE, Artifact::Manifest)?;
    let sentinel = create_directory(attempt, ENABLEMENT, Artifact::Sentinel)?;
    create_file(&sentinel, NOTICE, notice(manifest.store).as_bytes(), NOTICE_MODE, Artifact::Sentinel)?;
    sync(&sentinel, Artifact::Sentinel)?;
    sync(attempt, Artifact::Attempt)?;
    sync(namespace, Artifact::Namespace)?;
    sync(root, Artifact::Namespace)
}

/// Reads the attempt's manifest; `None` when it has none.
pub(super) fn manifest(attempt: &OwnedFd) -> Result<Option<Manifest>, ConversionError> {
    let object = Artifact::Manifest;
    let Some(found) = lookup(attempt, MANIFEST, object)? else { return Ok(None) };
    let manifest_file = |stat: &Stat| exact(stat, FileType::RegularFile, FILE_MODE);
    if !manifest_file(&found) {
        return Err(questionable(object));
    }
    let file = open_examined(attempt, MANIFEST, &found, manifest_file, questionable(object), object)?;
    let mut bytes = Vec::new();
    file.take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| access(object)(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    Manifest::decode(&bytes).map(Some).ok_or(questionable(object))
}

/// Whether `stat` is an object a preparation of this module may have left
/// at any of its steps: a single-linked regular file or a directory, of the
/// effective user, accessible to no one else (a creation interrupted before
/// its exact mode was set has the umask's narrowing of it).
fn preparation_object(stat: &Stat) -> bool {
    let kind = FileType::from_raw_mode(stat.st_mode);
    (kind == FileType::Directory || (kind == FileType::RegularFile && stat.st_nlink == 1))
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o077 == 0
}

/// Opens the attempt's sentinel as a preparation may have left it, and
/// confirms it holds nothing or only a notice whose bytes begin the
/// attempt's notice. `true` when the notice exists.
fn prepared_sentinel(attempt: &OwnedFd, store: Identity) -> Result<(OwnedFd, bool), ConversionError> {
    let object = Artifact::Sentinel;
    let unidentified = || ConversionError::Unidentified(object);
    let found = lookup(attempt, ENABLEMENT, object)?.ok_or_else(unidentified)?;
    if FileType::from_raw_mode(found.st_mode) != FileType::Directory || !preparation_object(&found) {
        return Err(unidentified());
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let sentinel = rustix::fs::openat(attempt, ENABLEMENT, flags, Mode::empty()).map_err(access(object))?;
    if FileId::of(&rustix::fs::fstat(&sentinel).map_err(access(object))?) != FileId::of(&found) {
        return Err(unidentified());
    }
    for entry in rustix::fs::Dir::read_from(&sentinel).map_err(access(object))? {
        let entry = entry.map_err(access(object))?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." && name != NOTICE.as_bytes() {
            return Err(unidentified());
        }
    }
    let Some(stat) = lookup(&sentinel, NOTICE, object)? else { return Ok((sentinel, false)) };
    let notice_file = |stat: &Stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile && preparation_object(stat);
    if !notice_file(&stat) {
        return Err(unidentified());
    }
    let expected = notice(store);
    let file = open_examined(&sentinel, NOTICE, &stat, notice_file, unidentified(), object)?;
    let mut bytes = Vec::new();
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| access(object)(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    if !expected.as_bytes().starts_with(&bytes) {
        return Err(unidentified());
    }
    Ok((sentinel, true))
}

/// Removes the attempt's own preparation before retirement, in whatever
/// step it was interrupted: only the objects this module creates in the
/// attempt's own directory (the manifest, the sentinel and its notice),
/// each confirmed as such; anything else stops
/// the removal and is left as it is. The attempt's directory is named by
/// the store identity of the conversion's own preparing evidence, inside
/// the reserved namespace, and is created only after that evidence. Never
/// called once the exchange happened.
pub(super) fn dispose(root: &OwnedFd, store: Identity) -> Result<(), ConversionError> {
    let Some(namespace) = namespace(root, false)? else { return Ok(()) };
    let Some(attempt) = attempt(&namespace, store, false)? else { return Ok(()) };
    let listing = rustix::fs::Dir::read_from(&attempt).map_err(access(Artifact::Attempt))?;
    let mut names = Vec::new();
    for entry in listing {
        let entry = entry.map_err(access(Artifact::Attempt))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        let known = name == MANIFEST || name == ENABLEMENT;
        let stat = lookup(&attempt, &name, Artifact::Attempt)?.ok_or(questionable(Artifact::Attempt))?;
        if !known || !preparation_object(&stat) || (name == MANIFEST && FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile) {
            return Err(ConversionError::Unidentified(Artifact::Attempt));
        }
        names.push(name);
    }
    let sentinel = if names.iter().any(|name| name == ENABLEMENT) { Some(prepared_sentinel(&attempt, store)?) } else { None };
    if let Some((sentinel, true)) = &sentinel {
        rustix::fs::unlinkat(sentinel, NOTICE, AtFlags::empty()).map_err(access(Artifact::Sentinel))?;
        sync(sentinel, Artifact::Sentinel)?;
    }
    for name in &names {
        let stat = lookup(&attempt, name, Artifact::Attempt)?.ok_or(questionable(Artifact::Attempt))?;
        let flags = if FileType::from_raw_mode(stat.st_mode) == FileType::Directory { AtFlags::REMOVEDIR } else { AtFlags::empty() };
        rustix::fs::unlinkat(&attempt, name.as_str(), flags).map_err(access(Artifact::Attempt))?;
    }
    sync(&attempt, Artifact::Attempt)?;
    rustix::fs::unlinkat(&namespace, store.hex(), AtFlags::REMOVEDIR).map_err(access(Artifact::Attempt))?;
    sync(&namespace, Artifact::Namespace)?;
    sync(root, Artifact::Namespace)
}

/// Classifies a failed rename of an irreversible step: definitely not
/// performed, or of unknown outcome.
fn renamed(result: rustix::io::Result<()>, primitive: Primitive, step: Step) -> Result<(), ConversionError> {
    match result {
        Ok(()) => Ok(()),
        Err(errno) if rename_definite(errno) => Err(ConversionError::Primitive { primitive, errno }),
        Err(_) => Err(ConversionError::Uncertain(step)),
    }
}

/// B3, first step: exchanges the outgoing enablement file with the prepared
/// sentinel in one atomic rename, then makes both directories durable. A
/// failure whose outcome is not definite is uncertain: recovery classifies
/// the attempt by what its directory then holds ([`phase`]).
pub(super) fn exchange(root: &OwnedFd, attempt: &OwnedFd) -> Result<(), ConversionError> {
    renamed(
        rustix::fs::renameat_with(root, ENABLEMENT, attempt, ENABLEMENT, RenameFlags::EXCHANGE),
        Primitive::Exchange,
        Step::Exchange,
    )?;
    rustix::fs::fsync(attempt).map_err(|_| ConversionError::Uncertain(Step::Exchange))?;
    rustix::fs::fsync(root).map_err(|_| ConversionError::Uncertain(Step::Exchange))
}

/// B3, second step: moves the credential file into the attempt without
/// replacing anything there, then makes both directories durable.
pub(super) fn retire_credential(root: &OwnedFd, attempt: &OwnedFd) -> Result<(), ConversionError> {
    match rustix::fs::renameat_with(root, CREDENTIAL, attempt, CREDENTIAL, RenameFlags::NOREPLACE) {
        Err(Errno::EXIST) => return Err(ConversionError::Retirement(RetirementDefect::Collision)),
        result => renamed(result, Primitive::NoReplace, Step::Credential)?,
    }
    rustix::fs::fsync(attempt).map_err(|_| ConversionError::Uncertain(Step::Credential))?;
    rustix::fs::fsync(root).map_err(|_| ConversionError::Uncertain(Step::Credential))
}

/// Confirms what the attempt holds once retirement completed: the manifest,
/// the outgoing enablement file and, exactly when the manifest names one,
/// the credential file, each as recorded; nothing else.
pub(super) fn confirm_retired(attempt: &OwnedFd, manifest: &Manifest) -> Result<(), ConversionError> {
    use super::LegacyFile;
    let listing = rustix::fs::Dir::read_from(attempt).map_err(access(Artifact::Attempt))?;
    for entry in listing {
        let entry = entry.map_err(access(Artifact::Attempt))?;
        let name = entry.file_name().to_bytes();
        let expected = name == b"." || name == b".." || name == MANIFEST.as_bytes() || name == ENABLEMENT.as_bytes()
            || (name == CREDENTIAL.as_bytes() && manifest.credential.is_some());
        if !expected {
            return Err(ConversionError::Retirement(RetirementDefect::Unexpected));
        }
    }
    if !super::legacy::confirm(attempt, ENABLEMENT, LegacyFile::Enablement, &manifest.enablement)? {
        return Err(ConversionError::Retirement(RetirementDefect::Missing(LegacyFile::Enablement)));
    }
    if let Some(credential) = &manifest.credential
        && !super::legacy::confirm(attempt, CREDENTIAL, LegacyFile::Credential, credential)?
    {
        return Err(ConversionError::Retirement(RetirementDefect::Missing(LegacyFile::Credential)));
    }
    Ok(())
}
