//! Where covers are kept: the staging area, the published images and what is
//! staged between two requests.
//!
//! **Places.** Beneath the managed root (`<installation>/assets`) an image is
//! staged as `.staging/cover-<id>/source` and published as
//! `book-covers/<id>/source.<extension>`. The id is made here and is the
//! record's own, so what is found under it can belong to nothing else. No name
//! a client sends is ever part of a path.
//!
//! **The staging directory outlasts the publication.** The file moves out of
//! it, and it stays, empty, until the records say whose the image is. So a
//! published image whose records may be missing always has one, and only such
//! an image is ever taken away ([`recover`]): one that was recorded, and lost
//! its last use since, never is.
//!
//! **Between requests** what is staged belongs to whoever sent it and to the
//! one operation it was sent for ([`Covers::take`]). Without its operation it
//! goes: when that is discarded, after [`UNUSED`], with a Restore and with the
//! session.

use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use rustix::fs::{AtFlags, Mode, OFlags};
use sha2::{Digest as _, Sha256};

use crate::assets::storage::{Discarded, Found, Moved, discard, look, relocate};
use crate::authentication::{fill_random, lower_hex};
use crate::filesystem::directory::remove_empty_child;
use crate::filesystem::workspace::{ContainedRoot, flush_directory};
use crate::jobs::{DeletedPagesOwner, Reservation};
use crate::persistence::assets::Facts;
use crate::persistence::covers::Managed;
#[cfg(test)]
use crate::projects::storage::fault;

/// The managed root beneath the installation's.
pub const DIRECTORY: &str = "assets";
const STAGING: &str = ".staging";
const PUBLISHED: &str = "book-covers";
const SOURCE: &str = "source";
const STAGED_PREFIX: &str = "cover-";
/// What the application staged itself before Core did.
const FORMER_PREFIX: &str = "operation-";

/// The most one cover has.
pub const COVER_BYTES: u64 = 10 * 1024 * 1024;
/// The most side of one, and the most pixels.
const SIDE: i64 = 16_384;
const PIXELS: i64 = 40_000_000;
/// The most covers of one operation, one for each Book of an archive, and the
/// most all of them have, as the archive itself may.
pub const OPERATION_COVERS: usize = crate::persistence::transfer::BOOKS;
pub const OPERATION_BYTES: u64 = 64 * 1024 * 1024;
/// The most of every operation together.
const EVERY_COVERS: usize = 1024;
const EVERY_BYTES: u64 = 512 * 1024 * 1024;
/// How long an operation keeps what it staged last without going on.
pub const UNUSED: Duration = Duration::from_secs(15 * 60);

/// Characters of base64 decoded at a time, a multiple of four.
const PART: usize = 64 * 1024;

/// A format a cover can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Webp,
}

impl Format {
    const EVERY: [Format; 3] = [Format::Png, Format::Jpeg, Format::Webp];

    pub fn media_type(self) -> &'static str {
        match self {
            Format::Png => "image/png",
            Format::Jpeg => "image/jpeg",
            Format::Webp => "image/webp",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg => "jpg",
            Format::Webp => "webp",
        }
    }

    /// The format a media type and an extension both name.
    fn declared(media_type: &str, extension: &str) -> Option<Format> {
        Format::EVERY.into_iter().find(|format| format.media_type() == media_type && format.extension() == extension)
    }

    /// Whether a file that begins with `first` is one of this format.
    fn begins(self, first: &[u8]) -> bool {
        match self {
            Format::Png => first.starts_with(b"\x89PNG\r\n\x1a\n"),
            Format::Jpeg => first.starts_with(&[0xff, 0xd8, 0xff]),
            Format::Webp => first.starts_with(b"RIFF") && first.get(8..12) == Some(b"WEBP"),
        }
    }
}

/// What is told of a cover's bytes before they are read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub format: Format,
    pub size: u64,
    pub width: i64,
    pub height: i64,
    pub sha256: String,
}

impl Declared {
    pub fn of(media_type: &str, extension: &str, size: i64, [width, height]: [i64; 2], sha256: String) -> Option<Declared> {
        let format = Format::declared(media_type, extension)?;
        let size = u64::try_from(size).ok().filter(|size| (1..=COVER_BYTES).contains(size))?;
        let sides = [width, height].iter().all(|side| (1..=SIDE).contains(side)) && width * height <= PIXELS;
        let digest = sha256.len() == 64 && sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        (sides && digest).then_some(Declared { format, size, width, height, sha256 })
    }
}

/// Why a cover was not staged or published.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The bytes are not what was declared of them.
    Mismatch,
    Storage(String),
}

impl From<io::Error> for Refused {
    fn from(error: io::Error) -> Refused {
        Refused::Storage(error.to_string())
    }
}

/// How far a cover has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Staged,
    /// Its directory among the published ones was made for it.
    Published,
    /// Likewise, and its records are being written: only their writer's answer
    /// tells whether it may still be taken away.
    Recording,
    /// Nothing is owed to it here any more.
    Settled,
}

/// One cover and its files. Dropped before its records are being written, it
/// goes with them; dropped while they are, it stays for the next start.
#[derive(Debug)]
pub struct Staged {
    root: PathBuf,
    id: String,
    declared: Declared,
    file: Facts,
    place: Place,
    /// Held for its release alone.
    coverage: Option<Reservation>,
}

/// Opens the managed root, a directory and no link; `None` while there is none.
fn open(root: &Path) -> io::Result<Option<ContainedRoot>> {
    match std::fs::symlink_metadata(root) {
        Ok(found) if found.is_dir() => ContainedRoot::open_ambient(root).map(Some),
        Ok(_) => Err(io::Error::other("the managed root is not a directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn required(root: &Path) -> io::Result<ContainedRoot> {
    open(root)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the managed root is gone"))
}

/// The directory `name` of `parent`, which nobody but the application enters.
fn make(parent: &ContainedRoot, name: &str) -> rustix::io::Result<()> {
    #[cfg(test)]
    if fault::at(parent, "make", name) {
        return Err(rustix::io::Errno::NOSPC);
    }
    rustix::fs::mkdirat(parent.dir(), name, Mode::from_raw_mode(0o700))
}

/// One of the two directories of the managed root, made if there is none.
fn area(root: &ContainedRoot, name: &str) -> io::Result<ContainedRoot> {
    match make(root, name) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(error) => return Err(error.into()),
    }
    root.open_listed_directory(name).map_err(|error| io::Error::other(error.to_string()))
}

/// A version 4 UUID.
pub(crate) fn uuid() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes).map_err(|_| io::Error::other("no random bytes could be had"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = lower_hex(&bytes);
    Ok([&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-"))
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

/// Whether `digest` is the one `sha256` tells in hexadecimal.
fn is(digest: Sha256, sha256: &str) -> bool {
    lower_hex(&digest.finalize()).as_str() == sha256
}

/// Writes what `data` encodes to `output`, once every byte is what `declared`
/// tells.
fn write(output: &mut File, declared: &Declared, data: &str) -> Result<(), Refused> {
    let mut digest = Sha256::new();
    let mut written = 0u64;
    let mut buffer = vec![0u8; PART / 4 * 3];
    for part in data.as_bytes().chunks(PART) {
        let decoded = base64::engine::general_purpose::STANDARD.decode_slice(part, &mut buffer).map_err(|_| Refused::Mismatch)?;
        let bytes = &buffer[..decoded];
        if written == 0 && !declared.format.begins(bytes) {
            return Err(Refused::Mismatch);
        }
        written += decoded as u64;
        if written > declared.size {
            return Err(Refused::Mismatch);
        }
        digest.update(bytes);
        output.write_all(bytes)?;
    }
    if written != declared.size || !is(digest, &declared.sha256) {
        return Err(Refused::Mismatch);
    }
    output.sync_all()?;
    Ok(())
}

impl Staged {
    /// Stages the image `data` encodes in base64, if it is what `declared`
    /// tells of it. Nothing is left of one that is not.
    pub fn stage(root: &Path, declared: Declared, data: &str, coverage: Option<Reservation>) -> Result<Staged, Refused> {
        // As long as `size` bytes are in base64, before anything is made.
        if data.len() as u64 != declared.size.div_ceil(3) * 4 {
            return Err(Refused::Mismatch);
        }
        match std::fs::DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let managed = required(root)?;
        let staging = area(&managed, STAGING)?;
        let id = uuid()?;
        let name = format!("{STAGED_PREFIX}{id}");
        make(&staging, &name).map_err(io::Error::from)?;
        // From here on the directory goes with what is returned or dropped.
        let mut staged = Staged {
            root: root.to_owned(),
            id,
            declared,
            file: Facts::default(),
            place: Place::Staged,
            coverage,
        };
        let directory = staging.open_listed_directory(&name).map_err(|error| Refused::Storage(error.to_string()))?;
        #[cfg(test)]
        if fault::at(&managed, "stage", &name) {
            return Err(Refused::Storage("the stage was refused".to_owned()));
        }
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let output = rustix::fs::openat(directory.dir(), SOURCE, flags, Mode::from_raw_mode(0o600)).map_err(io::Error::from)?;
        write(&mut File::from(output), &staged.declared, data)?;
        // Flushing narrows a crash window only, and storage may refuse it.
        let _ = flush_directory(directory.dir());
        let _ = flush_directory(staging.dir());
        match look(&managed, &staged.source()) {
            Found::File(file) if file.size == staged.declared.size as i64 => staged.file = file,
            _ => return Err(Refused::Storage("the staged image is not there".to_owned())),
        }
        Ok(staged)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn bytes(&self) -> u64 {
        self.declared.size
    }

    fn source(&self) -> String {
        format!("{STAGING}/{STAGED_PREFIX}{}/{SOURCE}", self.id)
    }

    fn storage_key(&self) -> String {
        format!("{PUBLISHED}/{}/{SOURCE}.{}", self.id, self.declared.format.extension())
    }

    /// The image as it is recorded.
    pub fn record(&self) -> Managed {
        Managed {
            id: self.id.clone(),
            storage_key: self.storage_key(),
            media_type: self.declared.format.media_type(),
            size: self.declared.size as i64,
            width: self.declared.width,
            height: self.declared.height,
            sha256: self.declared.sha256.clone(),
        }
    }

    /// Whether the staged file still is what was verified.
    fn unchanged(&self, managed: &ContainedRoot) -> Result<(), Refused> {
        let mut input = managed.open_listed_file(&self.source()).map_err(|error| Refused::Storage(error.to_string()))?;
        let mut digest = Sha256::new();
        let mut left = self.declared.size;
        let mut buffer = vec![0u8; PART];
        loop {
            let read = match input.read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                read => read?,
            };
            if read == 0 || read as u64 > left {
                left = left.wrapping_sub(read as u64);
                break;
            }
            left -= read as u64;
            digest.update(&buffer[..read]);
        }
        if left != 0 || !is(digest, &self.declared.sha256) {
            return Err(Refused::Storage("the staged image was changed".to_owned()));
        }
        Ok(())
    }

    /// Moves the image to its own place among the published ones, where nothing
    /// may be. One that could not be is still to be withdrawn.
    pub fn publish(&mut self) -> Result<(), Refused> {
        let managed = required(&self.root)?;
        self.unchanged(&managed)?;
        let published = area(&managed, PUBLISHED)?;
        make(&published, &self.id).map_err(io::Error::from)?;
        self.place = Place::Published;
        match relocate(&managed, &self.source(), &self.storage_key(), &self.file) {
            Moved::There(now) if now.size == self.file.size => {
                self.file = now;
                let _ = flush_directory(published.dir());
                Ok(())
            }
            moved => Err(Refused::Storage(format!("the image could not be published: {moved:?}"))),
        }
    }

    /// Its records are about to be written.
    pub fn record_now(&mut self) {
        self.place = Place::Recording;
    }

    /// The image is recorded: only its staging directory goes. What is left of
    /// that, the next start takes away.
    pub fn settle(mut self) {
        self.place = Place::Settled;
        if let Ok(Some(managed)) = open(&self.root) {
            let _ = clear_stage(&managed, &self.id);
        }
    }

    /// Whether the image is recorded cannot be told: everything stays where it
    /// is for the next start, which can tell.
    pub fn leave(mut self) {
        self.place = Place::Settled;
    }

    /// Takes the image away wherever it is; whether nothing is left of it. What
    /// is left keeps its staging directory, by which the next start finds it.
    pub fn withdraw(mut self) -> bool {
        self.clear()
    }

    fn clear(&mut self) -> bool {
        let place = std::mem::replace(&mut self.place, Place::Settled);
        let managed = match open(&self.root) {
            Ok(Some(managed)) => managed,
            Ok(None) => return true,
            Err(_) => return false,
        };
        if place == Place::Settled {
            return true;
        }
        if matches!(place, Place::Published | Place::Recording) {
            let gone = discard(&managed, &self.storage_key(), &self.file) == Discarded::Gone;
            if !gone || !remove_child(&managed, PUBLISHED, &self.id) {
                return false;
            }
        }
        clear_stage(&managed, &self.id)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if self.place != Place::Recording {
            self.clear();
        }
        drop(self.coverage.take());
    }
}

/// Removes the empty directory `name` of `area`; whether it is gone.
fn remove_child(managed: &ContainedRoot, area: &str, name: &str) -> bool {
    match look(managed, area) {
        Found::Absent => true,
        Found::Directory => {
            managed.open_listed_directory(area).is_ok_and(|area| remove_empty_child(&area, name).is_ok() && look(&area, name) == Found::Absent)
        }
        _ => false,
    }
}

/// Removes the regular file at `path`, whatever it holds; whether nothing is
/// there.
fn remove_file(managed: &ContainedRoot, path: &str) -> bool {
    match look(managed, path) {
        Found::Absent => return true,
        Found::File(_) => {}
        _ => return false,
    }
    if let Some((parent, name)) = path.rsplit_once('/')
        && let Ok(parent) = managed.open_listed_directory(parent)
    {
        let _ = rustix::fs::unlinkat(parent.dir(), name, AtFlags::empty());
    }
    look(managed, path) == Found::Absent
}

/// Removes the staging directory of `id` with what may still be in it.
fn clear_stage(managed: &ContainedRoot, id: &str) -> bool {
    let name = format!("{STAGED_PREFIX}{id}");
    remove_file(managed, &format!("{STAGING}/{name}/{SOURCE}")) && remove_child(managed, STAGING, &name)
}

/// What a start found of earlier sessions.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Staging directories taken away, with whatever was not recorded.
    pub cleared: usize,
    /// Those that could not be; the next start tries again.
    pub left: usize,
}

/// Takes away what earlier sessions staged, and what they published without
/// recording it: `recorded` tells whether an image is. Runs before anything of
/// this session can stage.
pub fn recover(root: &Path, mut recorded: impl FnMut(&str) -> io::Result<bool>) -> io::Result<Recovered> {
    let mut told = Recovered::default();
    let Some(managed) = open(root)? else { return Ok(told) };
    let names = match look(&managed, STAGING) {
        Found::Absent => return Ok(told),
        Found::Directory => {
            let staging = managed.open_listed_directory(STAGING).map_err(|error| io::Error::other(error.to_string()))?;
            let mut names = Vec::new();
            for entry in staging.entries().map_err(|error| io::Error::other(error.to_string()))? {
                let entry = entry.map_err(|error| io::Error::other(error.to_string()))?;
                names.extend(entry.name().to_str().map(str::to_owned));
            }
            names
        }
        _ => return Err(io::Error::other("the staging area is not a directory")),
    };
    for name in names {
        let cleared = if let Some(id) = name.strip_prefix(STAGED_PREFIX).filter(|id| is_uuid(id)) {
            // A record is what decides; without its answer nothing is touched.
            let unpublished = recorded(id)? || {
                let there = format!("{PUBLISHED}/{id}");
                look(&managed, &there) == Found::Absent
                    || (Format::EVERY.iter().all(|format| remove_file(&managed, &format!("{there}/{SOURCE}.{}", format.extension())))
                        && remove_child(&managed, PUBLISHED, id))
            };
            unpublished && clear_stage(&managed, id)
        } else if name.strip_prefix(FORMER_PREFIX).is_some_and(|rest| rest.len() == 6 && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())) {
            // Whether it was published is not known, so only this name goes.
            remove_file(&managed, &format!("{STAGING}/{name}/{SOURCE}")) && remove_child(&managed, STAGING, &name)
        } else {
            continue;
        };
        if cleared { told.cleared += 1 } else { told.left += 1 }
    }
    Ok(told)
}

/// Whose a staged cover is, and for which operation: the requester as the
/// session's authority derived it, a name the operation gave itself that no one
/// else is told, and the database it was staged beside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    /// None only where the session has no authentication owner.
    pub owner: Option<DeletedPagesOwner>,
    pub operation: String,
    pub generation: String,
}

struct Entry {
    claim: Claim,
    staged: Staged,
    since: Instant,
}

/// Why a staged cover is not kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unkept {
    /// The operation has as much as one may.
    TooMuch,
    /// Every operation together has.
    Full,
    /// The session is ending.
    Closed,
}

/// The managed root of an installation and what is staged there between
/// requests.
#[derive(Debug)]
pub struct Covers {
    root: PathBuf,
    /// `None` once the session ends.
    staged: Mutex<Option<Vec<Entry>>>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry").field("id", &self.staged.id).finish_non_exhaustive()
    }
}

impl Covers {
    pub fn new(installation: &Path) -> Covers {
        Covers { root: installation.join(DIRECTORY), staged: Mutex::new(Some(Vec::new())) }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock(&self) -> MutexGuard<'_, Option<Vec<Entry>>> {
        self.staged.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `bytes` more may be kept for `claim`.
    pub fn room(&self, claim: &Claim, bytes: u64) -> Result<(), Unkept> {
        Covers::fits(self.lock().as_deref(), claim, bytes)
    }

    fn fits(entries: Option<&[Entry]>, claim: &Claim, bytes: u64) -> Result<(), Unkept> {
        let entries = entries.ok_or(Unkept::Closed)?;
        let sum = |of: &mut dyn Iterator<Item = &Entry>| of.fold((0usize, 0u64), |(count, sum), entry| (count + 1, sum + entry.staged.bytes()));
        let (own, own_bytes) = sum(&mut entries.iter().filter(|entry| entry.claim == *claim));
        let (every, every_bytes) = sum(&mut entries.iter());
        if own >= OPERATION_COVERS || own_bytes + bytes > OPERATION_BYTES {
            Err(Unkept::TooMuch)
        } else if every >= EVERY_COVERS || every_bytes + bytes > EVERY_BYTES {
            Err(Unkept::Full)
        } else {
            Ok(())
        }
    }

    /// Keeps `staged` for `claim`, whose earlier covers then stay as long.
    pub fn keep(&self, claim: Claim, staged: Staged) -> Result<(), Unkept> {
        let now = Instant::now();
        let mut held = self.lock();
        let refused = Covers::fits(held.as_deref(), &claim, staged.bytes()).err();
        if let (None, Some(entries)) = (refused, held.as_mut()) {
            for entry in entries.iter_mut().filter(|entry| entry.claim == claim) {
                entry.since = now;
            }
            entries.push(Entry { claim, staged, since: now });
            return Ok(());
        }
        // Its files go without the lock.
        drop(held);
        drop(staged);
        Err(refused.unwrap_or(Unkept::Closed))
    }

    /// Hands over the covers `ids` of `claim`, in that order, or none: one that
    /// is not there, is another's, or is named twice refuses all.
    pub fn take(&self, claim: &Claim, ids: &[String]) -> Option<Vec<Staged>> {
        let mut held = self.lock();
        let entries = held.as_mut()?;
        let known = |id: &String| entries.iter().any(|entry| entry.claim == *claim && entry.staged.id == *id);
        if !ids.iter().enumerate().all(|(at, id)| known(id) && !ids[..at].contains(id)) {
            return None;
        }
        let mut taken = Vec::with_capacity(ids.len());
        for id in ids {
            let at = entries.iter().position(|entry| entry.staged.id == *id)?;
            taken.push(entries.swap_remove(at).staged);
        }
        Some(taken)
    }

    /// Takes away what `of` picks; how many. The files go without the lock.
    fn drop_where(&self, mut of: impl FnMut(&Entry) -> bool) -> usize {
        let gone: Vec<Entry> = match self.lock().as_mut() {
            Some(entries) => entries.extract_if(.., |entry| of(entry)).collect(),
            None => Vec::new(),
        };
        gone.len()
    }

    /// Takes away what is still staged for `claim`.
    pub fn discard(&self, claim: &Claim) -> usize {
        self.drop_where(|entry| entry.claim == *claim)
    }

    /// Takes away what no operation went on with.
    pub fn expire(&self, now: Instant) -> usize {
        self.drop_where(|entry| now.saturating_duration_since(entry.since) >= UNUSED)
    }

    /// Takes everything away: another database is served from now on.
    pub fn clear(&self) -> usize {
        self.drop_where(|_| true)
    }

    /// Takes everything away for good. What a job holds goes with the job.
    pub fn close(&self) {
        let entries = self.lock().take();
        drop(entries);
    }
}
