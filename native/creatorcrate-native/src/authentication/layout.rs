//! Names, validation and reservation of the authentication storage beneath
//! the installation root.
//!
//! Every object is reached relative to a descriptor without following a
//! final symbolic link, and is accepted only as what it must be: the
//! authentication directory a real directory with mode 0700, each file a
//! regular file with mode 0600 and a single link, all owned by the effective
//! user. Nothing found here is ever repaired: a questionable object is
//! reported and left as it is.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use super::{AuthError, Object};

/// The authentication directory, a child of the installation root.
pub(super) const DIRECTORY: &str = "authentication";
/// The authentication database, a child of [`DIRECTORY`].
pub(super) const DATABASE: &str = "authority.sqlite3";
/// The database's rollback journal, which SQLite creates beside it.
pub(super) const JOURNAL: &str = "authority.sqlite3-journal";
/// Associated files of write-ahead logging, which this store never uses.
const WRITE_AHEAD: [&str; 2] = ["authority.sqlite3-wal", "authority.sqlite3-shm"];
/// The lifecycle evidence, a child of the installation root kept outside
/// [`DIRECTORY`] so that it survives the loss or replacement of the store.
pub(super) const EVIDENCE: &str = "authentication-lifecycle.json";
/// The namespace of the evidence's temporary publication siblings:
/// `.authentication-lifecycle.json.<random>.tmp` in the installation root.
pub(super) const EVIDENCE_TEMPORARY_PREFIX: &str = ".authentication-lifecycle.json.";
pub(super) const EVIDENCE_TEMPORARY_SUFFIX: &str = ".tmp";
/// The outgoing Node implementation's authentication files. Their presence
/// is evidence of an existing installation; only their positive verification
/// ([`legacy`]) establishes an unconverted one. They are never changed here.
pub(super) const LEGACY: [&str; 2] = ["auth-enablement.json", "operator-credential.json"];
/// The protected retirement namespace of converted legacy authority
/// ([`super::conversion`]): `authentication-retired/<store identity>/`.
/// Reserved like [`DIRECTORY`]; nothing in it is an operational authority.
pub(super) const RETIRED: &str = "authentication-retired";

pub(super) const DIRECTORY_MODE: u32 = 0o700;
pub(super) const FILE_MODE: u32 = 0o600;

/// Why an existing storage object is not accepted as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Defect {
    SymbolicLink,
    /// Not the expected kind of object: a directory where a file belongs,
    /// or a device, FIFO or socket.
    WrongType,
    /// A file with more than one link: another name reaches the same data.
    HardLinked,
    /// Not owned by the effective user.
    ForeignOwner,
    /// Permission bits other than the required ones (the found bits).
    Permissions(u32),
    /// A write-ahead log or shared-memory file, which this store never
    /// creates and SQLite would otherwise read.
    WriteAheadLog,
    /// An entry the authentication directory never holds.
    Unexpected,
    /// A rollback journal a read-only inspection may not settle: the
    /// database's standing depends on it, unresolved (never damage).
    HotJournal,
}

/// Device and inode of an object, to confirm that two lookups reached the
/// same one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    pub(super) fn of(stat: &Stat) -> FileId {
        FileId { dev: u64::from(stat.st_dev), ino: u64::from(stat.st_ino) }
    }

    /// The identity of the object with device `dev` and inode `ino`.
    pub(super) fn from_parts(dev: u64, ino: u64) -> FileId {
        FileId { dev, ino }
    }

    /// The device and inode numbers, for durable records of an object.
    pub(super) fn parts(self) -> (u64, u64) {
        (self.dev, self.ino)
    }
}

fn questionable(object: Object, defect: Defect) -> AuthError {
    AuthError::Questionable { object, defect }
}

/// Confirms that `stat` describes an acceptable `object`.
pub(super) fn check(stat: &Stat, object: Object) -> Result<(), AuthError> {
    let directory = object == Object::Directory;
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Symlink => return Err(questionable(object, Defect::SymbolicLink)),
        FileType::Directory if directory => {}
        FileType::RegularFile if !directory => {}
        _ => return Err(questionable(object, Defect::WrongType)),
    }
    if !directory && stat.st_nlink != 1 {
        return Err(questionable(object, Defect::HardLinked));
    }
    if stat.st_uid != rustix::process::geteuid().as_raw() {
        return Err(questionable(object, Defect::ForeignOwner));
    }
    let bits = stat.st_mode & 0o7777;
    let required = if directory { DIRECTORY_MODE } else { FILE_MODE };
    if bits != required {
        return Err(questionable(object, Defect::Permissions(bits)));
    }
    Ok(())
}

/// Looks `name` up in `dir` without following a final symbolic link.
/// `None` when nothing has that name.
pub(super) fn lookup(dir: impl AsFd, name: &str, object: Object) -> Result<Option<Stat>, AuthError> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(errno) => Err(AuthError::Access { object, errno }),
    }
}

/// Opens the existing file `name` in `dir` for reading, never following a
/// symbolic link and never blocking on a FIFO, and accepts it only as an
/// acceptable `object`. `None` when nothing has that name.
pub(super) fn open_file(dir: impl AsFd, name: &str, object: Object) -> Result<Option<(File, FileId)>, AuthError> {
    open_file_traced(dir, name, object).map_err(|(_, error)| error)
}

/// The step of [`open_file`] an error came from, for diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Opening {
    /// Opening the name.
    Open,
    /// Identifying and checking the opened object.
    Inspect,
}

/// [`open_file`], naming the step each error came from.
pub(super) fn open_file_traced(dir: impl AsFd, name: &str, object: Object) -> Result<Option<(File, FileId)>, (Opening, AuthError)> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = match rustix::fs::openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err((Opening::Open, questionable(object, Defect::SymbolicLink))),
        Err(errno) => return Err((Opening::Open, AuthError::Access { object, errno })),
    };
    let inspect = |error| (Opening::Inspect, error);
    let stat = rustix::fs::fstat(&fd).map_err(|errno| inspect(AuthError::Access { object, errno }))?;
    check(&stat, object).map_err(inspect)?;
    Ok(Some((File::from(fd), FileId::of(&stat))))
}

/// Opens the authentication directory beneath `root`. `None` when it does
/// not exist.
pub(super) fn open_directory(root: &OwnedFd) -> Result<Option<(OwnedFd, FileId)>, AuthError> {
    let object = Object::Directory;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rustix::fs::openat(root, DIRECTORY, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(questionable(object, Defect::SymbolicLink)),
        // Linux reports a final symbolic link as ENOTDIR under O_DIRECTORY,
        // so the entry itself tells which it is.
        Err(Errno::NOTDIR) => {
            return Err(match lookup(root, DIRECTORY, object)? {
                Some(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
                    questionable(object, Defect::SymbolicLink)
                }
                _ => questionable(object, Defect::WrongType),
            });
        }
        Err(errno) => return Err(AuthError::Access { object, errno }),
    };
    let stat = rustix::fs::fstat(&fd).map_err(|errno| AuthError::Access { object, errno })?;
    check(&stat, object)?;
    Ok(Some((fd, FileId::of(&stat))))
}

/// What the authentication directory holds, once every entry is accepted.
#[derive(Debug)]
pub(super) struct Contents {
    pub(super) database: Option<FileId>,
    pub(super) journal: bool,
}

/// Lists the authentication directory, accepting only the database and its
/// rollback journal, each an acceptable file. A write-ahead log, shared
/// memory or any other entry refuses the whole directory.
pub(super) fn contents(directory: &OwnedFd) -> Result<Contents, AuthError> {
    let object = Object::Directory;
    let listing = rustix::fs::Dir::read_from(directory).map_err(|errno| AuthError::Access { object, errno })?;
    let mut contents = Contents { database: None, journal: false };
    for entry in listing {
        let entry = entry.map_err(|errno| AuthError::Access { object, errno })?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if WRITE_AHEAD.iter().any(|known| known.as_bytes() == name) {
            return Err(questionable(Object::Entry, Defect::WriteAheadLog));
        }
        if name == DATABASE.as_bytes() {
            let stat = lookup(directory, DATABASE, Object::Database)?
                .ok_or(AuthError::Access { object: Object::Database, errno: Errno::NOENT })?;
            check(&stat, Object::Database)?;
            contents.database = Some(FileId::of(&stat));
        } else if name == JOURNAL.as_bytes() {
            let stat = lookup(directory, JOURNAL, Object::Journal)?
                .ok_or(AuthError::Access { object: Object::Journal, errno: Errno::NOENT })?;
            check(&stat, Object::Journal)?;
            contents.journal = true;
        } else {
            return Err(questionable(Object::Entry, Defect::Unexpected));
        }
    }
    Ok(contents)
}

/// Whether the installation root holds an evidence publication temporary.
pub(super) fn evidence_remnants(root: &OwnedFd) -> Result<bool, AuthError> {
    let object = Object::Root;
    let listing = rustix::fs::Dir::read_from(root).map_err(|errno| AuthError::Access { object, errno })?;
    for entry in listing {
        let entry = entry.map_err(|errno| AuthError::Access { object, errno })?;
        if entry.file_name().to_bytes().starts_with(EVIDENCE_TEMPORARY_PREFIX.as_bytes()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What the outgoing implementation's authentication files establish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Legacy {
    /// Neither file exists.
    Absent,
    /// Present and positively verified: the enablement record exists and
    /// every present file is a safe regular file holding exactly the record
    /// the outgoing implementation writes and accepts.
    Verified,
    /// Present, the enablement record among them, each a safe regular file,
    /// and at least one larger than the inspection limit while every file
    /// within it is verified: size alone is not a defect (NAA-WP4-R4). Only
    /// conversion's accounted examination, under a reservation sized from
    /// the files' sizes, establishes whether the records are valid.
    Oversized,
    /// Something exists under a legacy name that is not verified: of another
    /// type, linked, foreign, writable by others, malformed, or a credential
    /// without an enablement record. It proves an installation exists, never
    /// that it is eligible for conversion.
    Unverified,
}

/// The most of a legacy record standing classification reads. It bounds an
/// unaccounted inspection only; it is not a limit on legitimate historical
/// records, which conversion examines under its own reservation.
const LEGACY_LIMIT: u64 = 16 * 1024;

/// What one legacy name holds.
enum Record {
    Absent,
    /// Not a safe regular file holding a JSON object.
    Unsafe,
    /// A safe regular file larger than [`LEGACY_LIMIT`], unread.
    Oversized,
    Object(serde_json::Map<String, serde_json::Value>),
}

/// Classifies the outgoing implementation's authentication files. They are
/// read through no-follow, non-blocking descriptors to verify their type and
/// structure, never changed, and their values are not retained; conversion
/// and the transfer of their authority belong to [`super::conversion`].
pub(super) fn legacy(root: &OwnedFd) -> Result<Legacy, AuthError> {
    let [enablement, credential] = LEGACY;
    let enablement = legacy_record(root, enablement)?;
    let credential = legacy_record(root, credential)?;
    Ok(match (enablement, credential) {
        (Record::Absent, Record::Absent) => Legacy::Absent,
        (Record::Object(record), Record::Absent) if enablement_valid(&record) => Legacy::Verified,
        (Record::Object(record), Record::Object(other)) if enablement_valid(&record) && credential_valid(&other) => {
            Legacy::Verified
        }
        (Record::Oversized, Record::Absent | Record::Oversized) => Legacy::Oversized,
        (Record::Oversized, Record::Object(other)) if credential_valid(&other) => Legacy::Oversized,
        (Record::Object(record), Record::Oversized) if enablement_valid(&record) => Legacy::Oversized,
        _ => Legacy::Unverified,
    })
}

/// Whether `stat` is a safe legacy record whatever its size: a regular file
/// with one link, of the effective user, writable by no one else.
pub(super) fn legacy_safe(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_nlink == 1
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o022 == 0
}

fn legacy_record(root: &OwnedFd, name: &str) -> Result<Record, AuthError> {
    let object = Object::Legacy;
    // The entry is examined before it is opened, so no device, FIFO or
    // socket is ever opened, and the opened object must be the one examined.
    let Some(found) = lookup(root, name, object)? else {
        return Ok(Record::Absent);
    };
    if !legacy_safe(&found) {
        return Ok(Record::Unsafe);
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = match rustix::fs::openat(root, name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT | Errno::LOOP | Errno::ACCESS | Errno::PERM) => return Ok(Record::Unsafe),
        Err(errno) => return Err(AuthError::Access { object, errno }),
    };
    let stat = rustix::fs::fstat(&fd).map_err(|errno| AuthError::Access { object, errno })?;
    if !legacy_safe(&stat) || FileId::of(&stat) != FileId::of(&found) {
        return Ok(Record::Unsafe);
    }
    if u64::try_from(stat.st_size).map_or(true, |size| size > LEGACY_LIMIT) {
        return Ok(Record::Oversized);
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(File::from(fd), LEGACY_LIMIT + 1), &mut bytes).map_err(
        |error| AuthError::Access { object, errno: Errno::from_io_error(&error).unwrap_or(Errno::IO) },
    )?;
    // Grown since it was examined: only an accounted examination reads it.
    if bytes.len() as u64 > LEGACY_LIMIT {
        return Ok(Record::Oversized);
    }
    Ok(match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(serde_json::Value::Object(map)) => Record::Object(map),
        _ => Record::Unsafe,
    })
}

fn has_keys(record: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> bool {
    record.len() == keys.len() && keys.iter().all(|key| record.contains_key(*key))
}

fn hex64(value: Option<&serde_json::Value>) -> bool {
    value
        .and_then(serde_json::Value::as_str)
        .is_some_and(|text| text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// The enablement record the outgoing implementation accepts: disabled with
/// a pepper, or enabled with a session secret, a pepper and the timestamp it
/// writes (`Date.prototype.toISOString`, the only form verified here).
pub(super) fn enablement_valid(record: &serde_json::Map<String, serde_json::Value>) -> bool {
    match record.get("enabled") {
        Some(serde_json::Value::Bool(false)) => has_keys(record, &["csrfPepper", "enabled"]) && hex64(record.get("csrfPepper")),
        Some(serde_json::Value::Bool(true)) => {
            has_keys(record, &["csrfPepper", "enabled", "sessionSecret", "updatedAt"])
                && hex64(record.get("csrfPepper"))
                && hex64(record.get("sessionSecret"))
                && record.get("updatedAt").and_then(serde_json::Value::as_str).is_some_and(iso_timestamp)
        }
        _ => false,
    }
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ` naming an actual instant, exactly as
/// `Date.prototype.toISOString` writes it for a four-digit year: a real
/// calendar date (leap years included) and a time of day from 00:00:00.000
/// to 23:59:59.999. `Date.parse` also accepts forms it never writes, such as
/// February 30 or 24:00, by rolling them over; those are not verified here.
pub(super) fn iso_timestamp(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() != 24 || !b.is_ascii() {
        return false;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let digits = &b[range];
        digits.iter().all(u8::is_ascii_digit).then(|| digits.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
    };
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':'), (19, b'.'), (23, b'Z')];
    if !separators.iter().all(|&(at, byte)| b[at] == byte) {
        return false;
    }
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second), Some(_)) =
        (number(0..4), number(5..7), number(8..10), number(11..13), number(14..16), number(17..19), number(20..23))
    else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60
}

/// The credential record the outgoing implementation accepts: a normalized
/// username of its pattern and an encoded scrypt hash of its shape.
pub(super) fn credential_valid(record: &serde_json::Map<String, serde_json::Value>) -> bool {
    if !has_keys(record, &["passwordHash", "username"]) {
        return false;
    }
    let Some(username) = record.get("username").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let Some(hash) = record.get("passwordHash").and_then(serde_json::Value::as_str) else {
        return false;
    };
    username_valid(username) && password_hash_valid(hash)
}

/// `^[a-z0-9](?:[a-z0-9_.-]{1,62}[a-z0-9])?$`.
pub(super) fn username_valid(username: &str) -> bool {
    let b = username.as_bytes();
    let edge = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    let inner = |c: &u8| edge(c) || matches!(c, b'_' | b'.' | b'-');
    match b.len() {
        1 => edge(&b[0]),
        3..=64 => edge(&b[0]) && edge(&b[b.len() - 1]) && b[1..b.len() - 1].iter().all(inner),
        _ => false,
    }
}

/// `scrypt$N$r$p$salt$hash`, each parameter a positive decimal without a
/// leading zero, salt and hash nonempty.
fn password_hash_valid(hash: &str) -> bool {
    let parts: Vec<&str> = hash.split('$').collect();
    let positive = |part: &str| {
        !part.is_empty() && !part.starts_with('0') && part.bytes().all(|c| c.is_ascii_digit())
    };
    parts.len() == 6
        && parts[0] == "scrypt"
        && parts[1..4].iter().all(|part| positive(part))
        && !parts[4].is_empty()
        && !parts[5].is_empty()
}

/// What kind of managed storage a configured path is, for reporting a
/// collision with the reserved authentication names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagedRole {
    ApplicationDatabase,
    Projects,
    Backups,
    Previews,
    ManagedAssets,
    Temporary,
    Other,
}

/// A configured storage location of the installation.
#[derive(Clone, Debug)]
pub(crate) struct ManagedPath {
    pub(crate) role: ManagedRole,
    pub(crate) path: PathBuf,
}

/// `path` made absolute-lexical: `.` removed and `..` applied, as Node's
/// `path.resolve` treats an absolute path. `None` for a relative path.
fn lexical(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// The most symbolic links one resolution follows, as Linux's own limit.
const LINK_LIMIT: usize = 40;

/// Pushes the components of `path` onto the stack `pending`, the first on
/// top.
fn push_components(pending: &mut Vec<OsString>, path: &Path) -> Option<()> {
    let start = pending.len();
    for component in path.components() {
        match component {
            Component::Normal(name) => pending.push(name.to_owned()),
            Component::ParentDir => pending.push(OsString::from("..")),
            Component::RootDir | Component::CurDir => {}
            Component::Prefix(_) => return None,
        }
    }
    pending[start..].reverse();
    Some(())
}

/// The absolute `path` resolved as the kernel would resolve it: every
/// existing component examined without following it, a symbolic link
/// replaced by its target whether or not that target exists, so a dangling
/// link resolves to where it points, and the missing rest applied lexically.
/// `None` when it cannot be resolved (too many links, or a component that
/// cannot be examined).
fn resolved(path: &Path) -> Option<PathBuf> {
    let mut pending = Vec::new();
    push_components(&mut pending, path)?;
    let mut out = PathBuf::from("/");
    let mut missing = false;
    let mut links = 0;
    while let Some(name) = pending.pop() {
        if name == ".." {
            // `out` holds no symbolic link, so its parent is lexical.
            out.pop();
            continue;
        }
        out.push(&name);
        if missing {
            continue;
        }
        match rustix::fs::lstat(&out) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
                links += 1;
                if links > LINK_LIMIT {
                    return None;
                }
                let target = rustix::fs::readlink(&out, Vec::new()).ok()?;
                let target = PathBuf::from(OsStr::from_bytes(target.as_bytes()));
                out.pop();
                if target.is_absolute() {
                    out = PathBuf::from("/");
                }
                push_components(&mut pending, &target)?;
            }
            Ok(_) => {}
            Err(Errno::NOENT | Errno::NOTDIR) => missing = true,
            Err(_) => return None,
        }
    }
    Some(out)
}

/// Whether the lexical `path` reaches a reserved name of the installation
/// root `root`: the authentication directory or the retirement namespace or
/// anything in either, the evidence, the evidence publication namespace, or
/// a directory containing the authentication directory (the root itself
/// included).
fn reaches_reserved(path: &Path, root: &Path) -> bool {
    for name in [DIRECTORY, RETIRED] {
        let directory = root.join(name);
        if path.starts_with(&directory) || directory.starts_with(path) {
            return true;
        }
    }
    if path == root.join(EVIDENCE) {
        return true;
    }
    path.parent() == Some(root)
        && path
            .file_name()
            .is_some_and(|name| name.as_bytes().starts_with(EVIDENCE_TEMPORARY_PREFIX.as_bytes()))
}

/// One mount of the process's mount table: the mounted filesystem's
/// device, the directory of that filesystem it shows, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Mount {
    pub(super) device: Vec<u8>,
    pub(super) root: PathBuf,
    pub(super) point: PathBuf,
}

/// A mount table field with its octal escapes (`\040` and the like)
/// decoded.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = field
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)))
            .and_then(|d| u8::try_from(d.iter().fold(0_u32, |n, c| n * 8 + u32::from(c - b'0'))).ok());
        match (field[i], octal) {
            (b'\\', Some(byte)) => {
                out.push(byte);
                i += 4;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Parses `/proc/self/mountinfo`. A mount whose root or point is not an
/// absolute path (a namespace file, for instance) exposes no directory
/// and is left out; a malformed line refuses the table.
pub(super) fn parse_mounts(table: &[u8]) -> Option<Vec<Mount>> {
    let mut mounts = Vec::new();
    for line in table.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let (device, root, point) = (fields.get(2)?, fields.get(3)?, fields.get(4)?);
        let path = |field: &[u8]| PathBuf::from(OsStr::from_bytes(&unescape(field)));
        let (root, point) = (path(root), path(point));
        if root.is_absolute() && point.is_absolute() {
            mounts.push(Mount { device: device.to_vec(), root, point });
        }
    }
    Some(mounts)
}

/// The largest mount table read.
const MOUNT_TABLE_LIMIT: u64 = 16 * 1024 * 1024;

fn mount_table() -> Result<Vec<Mount>, AuthError> {
    let unavailable = |errno| AuthError::Location(super::LocationError::MountTable(errno));
    let file = File::open("/proc/self/mountinfo")
        .map_err(|error| unavailable(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    let mut table = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, MOUNT_TABLE_LIMIT + 1), &mut table)
        .map_err(|error| unavailable(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
    if table.len() as u64 > MOUNT_TABLE_LIMIT {
        return Err(unavailable(Errno::FBIG));
    }
    parse_mounts(&table).ok_or(unavailable(Errno::INVAL))
}

/// Other locations the mount table gives reserved authentication storage.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Aliases {
    /// Other locations of the root, or of a directory containing it (given
    /// as the root's location there): its reserved names are reserved there
    /// as they are at the root.
    pub(super) roots: Vec<PathBuf>,
    /// Locations of a reserved object itself, or of part of it: a bind mount
    /// of the authentication directory or of a file in it, or the storage
    /// that a separately mounted reserved object shows, wherever its
    /// filesystem is also mounted.
    pub(super) objects: Vec<PathBuf>,
}

impl Aliases {
    /// Whether the resolved `path` reaches reserved storage through one of
    /// these locations: contains one, or lies within one.
    pub(super) fn reached_by(&self, path: &Path) -> bool {
        self.roots.iter().any(|alias| reaches_reserved(path, alias))
            || self.objects.iter().any(|alias| alias.starts_with(path) || path.starts_with(alias))
    }
}

/// The mount covering `path`: the latest of the longest mount points
/// containing it.
fn covering<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts.iter().filter(|mount| path.starts_with(&mount.point)).fold(None::<&Mount>, |best, mount| match best {
        Some(best) if best.point.as_os_str().len() > mount.point.as_os_str().len() => Some(best),
        _ => Some(mount),
    })
}

/// Adds to `found` every location at which the mounts of `device` show its
/// directory `within`, or part of it, other than `shown_at`.
fn exposures(mounts: &[Mount], device: &[u8], within: &Path, shown_at: &Path, found: &mut Vec<PathBuf>) {
    for mount in mounts.iter().filter(|mount| mount.device == device) {
        let location = match within.strip_prefix(&mount.root) {
            Ok(rest) => mount.point.join(rest),
            Err(_) if mount.root.starts_with(within) => mount.point.clone(),
            Err(_) => continue,
        };
        if location != shown_at && !found.contains(&location) {
            found.push(location);
        }
    }
}

/// Where else `mounts` show reserved authentication storage of the root
/// `canonical_root`. Mounts of one filesystem show the same device; an
/// object's own directory within its filesystem is the root of the mount
/// covering it joined with the rest of its path. `None` when no mount
/// covers the root.
///
/// The root's filesystem gives the aliases of the root and of reserved
/// objects on it. A reserved object can also be a mount of its own (the
/// authentication directory, the evidence, or a file mounted inside the
/// directory), whose storage other mounts of its filesystem show elsewhere,
/// possibly inside managed storage; those locations are reserved objects
/// too.
pub(super) fn aliases(mounts: &[Mount], canonical_root: &Path) -> Option<Aliases> {
    let covering_root = covering(mounts, canonical_root)?;
    let within = covering_root.root.join(canonical_root.strip_prefix(&covering_root.point).ok()?);
    let mut aliases = Aliases::default();
    for mount in mounts.iter().filter(|mount| mount.device == covering_root.device) {
        if let Ok(rest) = within.strip_prefix(&mount.root) {
            let location = mount.point.join(rest);
            if location != canonical_root && !aliases.roots.contains(&location) {
                aliases.roots.push(location);
            }
        } else if mount.root.starts_with(&within) && reaches_reserved(&mount.root, &within) {
            aliases.objects.push(mount.point.clone());
        }
    }
    for name in [DIRECTORY, RETIRED, EVIDENCE] {
        let object = canonical_root.join(name);
        if let Some(own) = covering(mounts, &object).filter(|mount| !std::ptr::eq(*mount, covering_root)) {
            let within = own.root.join(object.strip_prefix(&own.point).ok()?);
            exposures(mounts, &own.device, &within, &object, &mut aliases.objects);
        }
        for inner in mounts.iter().filter(|mount| mount.point.starts_with(&object) && mount.point != object) {
            exposures(mounts, &inner.device, &inner.root, &inner.point, &mut aliases.objects);
        }
    }
    Some(aliases)
}

/// Refuses every configured storage location that reaches a reserved
/// authentication name of the installation, existing or still to be
/// created:
///
/// - by its configured spelling, lexically;
/// - through symbolic links, dangling ones included;
/// - through another name of the root, of a directory containing it or of a
///   reserved object, found by object identity of an existing component of
///   the location (a hard link, or a bind mount the location passes
///   through);
/// - through a mount that shows the root, a directory containing it or a
///   reserved object elsewhere, inside or around the location (a bind mount
///   inside Backup storage, for instance), found in the mount table;
/// - through another mount of a reserved object's own filesystem, where the
///   object is itself mounted (the authentication directory mounted from
///   storage that a managed tree also contains, for instance).
///
/// These are the aliases that exist when the installation is established;
/// the stable installation contract keeps the installation's storage
/// arrangement in place while it is owned.
pub(super) fn reserve(
    root: &Path,
    canonical_root: &Path,
    root_fd: &OwnedFd,
    configured: &[ManagedPath],
) -> Result<(), AuthError> {
    let root = lexical(root).ok_or(AuthError::Location(super::LocationError::NotAbsolute))?;
    // Existing objects whose other names reach reserved storage, each with
    // the canonical location it has.
    let mut reserved: Vec<(FileId, PathBuf)> = Vec::new();
    for ancestor in canonical_root.ancestors() {
        if let Ok(stat) = rustix::fs::stat(ancestor) {
            reserved.push((FileId::of(&stat), ancestor.to_path_buf()));
        }
    }
    for name in [DIRECTORY, RETIRED, EVIDENCE] {
        if let Some(stat) = lookup(root_fd, name, Object::Root)? {
            reserved.push((FileId::of(&stat), canonical_root.join(name)));
        }
    }
    let aliases = aliases(&mount_table()?, canonical_root)
        .ok_or(AuthError::Location(super::LocationError::MountTable(Errno::NOENT)))?;
    for managed in configured {
        let collision = Err(AuthError::Collision(managed.role));
        let Some(path) = lexical(&managed.path) else {
            return Err(AuthError::Location(super::LocationError::ConfiguredNotAbsolute(managed.role)));
        };
        if reaches_reserved(&path, &root) || reaches_reserved(&path, canonical_root) {
            return collision;
        }
        let Some(path) = resolved(&path) else {
            return Err(AuthError::Location(super::LocationError::ConfiguredUnresolvable(managed.role)));
        };
        if reaches_reserved(&path, canonical_root) {
            return collision;
        }
        for ancestor in path.ancestors() {
            let Ok(stat) = rustix::fs::stat(ancestor) else { continue };
            let id = FileId::of(&stat);
            for (_, location) in reserved.iter().filter(|(reserved, _)| *reserved == id) {
                let rest = path.strip_prefix(ancestor).expect("an ancestor of the path");
                if reaches_reserved(&location.join(rest), canonical_root) {
                    return collision;
                }
            }
        }
        if aliases.reached_by(&path) {
            return collision;
        }
    }
    Ok(())
}

