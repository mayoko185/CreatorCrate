//! The scan of the global Watermarks: every PNG file beneath the directory
//! `watermarks` of the projects root, whichever application put it there, and
//! the records that follow them. Nothing else writes those records.
//!
//! **Discovery.** A directory's entries are visited in the order of their
//! names, and its directories where they stand among them. A symbolic link is
//! neither followed nor listed; anything else whose name ends in `.png` is
//! read, hidden or not. A file is known by its path alone: its name, its
//! record and whether it is the chosen default outlive its content and its
//! absence.
//!
//! **What fails alone.** A file that is no PNG is not there as a Watermark
//! ([`png`]). One that cannot be read or changes meanwhile is reported and its
//! record left as it is, unless it is confirmed to be gone. **What fails the
//! whole scan:** a directory that cannot be listed and a name no record can
//! hold, as what was not seen would otherwise be taken for missing. Nothing is
//! recorded then.
//!
//! **Order of scans.** A session has two kinds: those it does by itself
//! (`ownership::background`) and those an operator asks for, as a job of the
//! request. What they see is recorded in one short transaction that reads no
//! file. It is refused if another scan was recorded since this one began to
//! look ([`Scans`]), which then looks again: so what is recorded was always
//! seen after everything recorded before it, no scan waits for another, and
//! one of any two always ends. Operators' scans also take turns under a grant
//! of their own, [`GRANT`], which is no project's.
//!
//! **Bounds.** A scan gives up its worker once [`SLICE`] is over, within a file
//! too, whatever is left to look at; only a single directory is listed in one
//! go. It looks for a stop between two parts of a file and within a listing. It
//! holds the paths
//! of what it found and no content, in memory reserved as it grows
//! (`crate::scan::set`).

mod png;

use std::io::{self, Read as _, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::fs::{FileType, Mode};
use rustix::io::Errno;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::{ContainedRoot, FsErrorKind, InputFile};
use crate::jobs::{
    Class, Completion, Continuation, Decision, Execution, Identity, Need, Next, Reservation, Resource, Retained, Wait, WriteClass, WriteOutcome,
    Written,
};
use crate::ownership::background::Ran;
use crate::persistence::PersistenceError;
use crate::persistence::records::Write;
use crate::persistence::watermarks::{Found, Reconciled};
use crate::recovery::job::Composition;
use crate::scan::set::{Budget, CHUNK_BYTES, Capacity, Full};
use crate::specification::ALLOCATION_OVERHEAD;

/// The job kind, and the key of its retained result's summary.
pub(crate) const KIND: &str = "watermark_scan";
/// The engine's grant key of operators' scans. No other work takes it.
pub(crate) const GRANT: &str = "watermark-scan";
/// Where the Watermarks are, in the projects root.
const DIRECTORY: &str = "watermarks";
const DIRECTORY_MODE: u32 = 0o700;

/// How long a scan goes on before it gives other work its turn.
const SLICE: Duration = Duration::from_millis(25);
/// How much of a file is read at once.
const PART_BYTES: usize = 256 * 1024;
/// The largest file there is a Watermark of: what the application, which reads
/// it whole, can.
const FILE_BYTES: u64 = i32::MAX as u64;
/// How many entries are listed between two looks for a stop.
const ENTRIES: usize = 256;
/// What the failures a scan tells one by one may take of its reply; how many
/// there were is always told.
const TOLD_BYTES: usize = 32 * 1024;
/// What a scan holds beside what it found: a part of a file, the buffers of a
/// listing, itself and its result.
const HELD_BYTES: u64 = (PART_BYTES + 64 * 1024 + 2 * TOLD_BYTES) as u64;

const INVALID_PNG: &str = "INVALID_WATERMARK_PNG";
const UNSAFE: &str = "WATERMARK_SOURCE_UNSAFE";

/// Why a scan ended with nothing recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Refused(&'static str, &'static str);

const UNAVAILABLE: Refused = Refused("WATERMARK_STORAGE_UNAVAILABLE", "Global Watermark source storage is unavailable.");
const UNLISTED: Refused = Refused("WATERMARK_STORAGE_UNAVAILABLE", "Global Watermark sources could not be enumerated.");
const CHANGED: Refused = Refused("WATERMARK_SCAN_RACE", "Global Watermark source changed during scan.");
const UNSAFE_PATH: Refused = Refused(UNSAFE, "Watermark source path is invalid.");
const TOO_MANY: Refused = Refused("WATERMARK_SCAN_TOO_LARGE", "There are more Watermark sources than one scan can hold.");
const BUSY: Refused = Refused("WATERMARK_SCAN_BUSY", "Too much is under way to scan the Watermarks now. Try again.");
const STOPPED: Refused = Refused("WATERMARK_SCAN_INTERRUPTED", "The Watermark scan was interrupted.");
const UNRECORDED: Refused = Refused("WATERMARK_SCAN_FAILED", "The Watermark scan could not be recorded.");

impl From<Full> for Refused {
    fn from(full: Full) -> Refused {
        if full == Full::Scan { TOO_MANY } else { BUSY }
    }
}

/// How many scans a session has recorded, which tells one that began before
/// the last of them.
#[derive(Debug, Default)]
pub(crate) struct Scans(AtomicU64);

/// Something left to look at, by its path beneath the Watermark directory.
struct Left {
    path: String,
    directory: bool,
}

/// A file being read.
struct Reading {
    path: String,
    file: InputFile,
    /// The file as it was named before it was opened: device, number and size.
    before: (u64, u64, i64),
    offset: u64,
    digest: Sha256,
    check: png::Check,
    valid: bool,
}

/// What a scan saw so far.
struct Seen {
    root: ContainedRoot,
    /// What is next is last.
    left: Vec<Left>,
    reading: Option<Reading>,
    part: Vec<u8>,
    found: Vec<Found>,
    /// Files that could not be read, whose records stay as they are.
    retained: Vec<String>,
    failed: u64,
    failures: Vec<(String, &'static str)>,
    told: usize,
    /// How much of what was reserved is spoken for.
    used: usize,
    chunks: usize,
    budget: Budget,
}

fn kept(path: &str, entry: usize) -> usize {
    // In storage that may have grown to twice what it holds, out of half that.
    path.len() + 3 * entry + ALLOCATION_OVERHEAD as usize
}

/// A path as it is recorded; `None` for one no record can name.
fn recorded(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let drive = path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && path.as_bytes().get(1) == Some(&b':');
    let named = path.split('/').all(|name| !matches!(name, "" | "." | ".."));
    (named && !drive && !path.bytes().any(|byte| byte < 0x20 || byte == 0x7f)).then_some(path)
}

fn is_png(name: &str) -> bool {
    name.len().checked_sub(4).is_some_and(|at| name.as_bytes()[at..].eq_ignore_ascii_case(b".png"))
}

impl Seen {
    /// Opens the Watermark directory beneath `projects`, made if there is none.
    fn begin(projects: &ContainedRoot) -> Result<Seen, Refused> {
        match rustix::fs::mkdirat(projects.dir(), DIRECTORY, Mode::from_raw_mode(DIRECTORY_MODE)) {
            Ok(()) | Err(Errno::EXIST) => {}
            // Where it is there already, it need not be allowed to be made.
            Err(_) if matches!(projects.observe_listed(DIRECTORY), Ok(Some(_))) => {}
            Err(_) => return Err(UNAVAILABLE),
        }
        let root = projects.open_directory_nofollow(DIRECTORY).map_err(|_| UNAVAILABLE)?;
        Ok(Seen {
            root,
            left: vec![Left { path: String::new(), directory: true }],
            reading: None,
            part: Vec::new(),
            found: Vec::new(),
            retained: Vec::new(),
            failed: 0,
            failures: Vec::new(),
            told: 0,
            used: 0,
            chunks: 0,
            budget: Budget::default(),
        })
    }

    fn hold(&mut self, bytes: usize, capacity: &dyn Capacity) -> Result<(), Refused> {
        self.used += bytes;
        while self.used > self.chunks * CHUNK_BYTES {
            self.budget.grow(capacity, 1)?;
            self.chunks += 1;
        }
        Ok(())
    }

    /// Goes on for a [`SLICE`]; whether everything was looked at.
    fn advance(&mut self, capacity: &dyn Capacity, stop: &dyn Fn() -> bool) -> Result<bool, Refused> {
        let until = Instant::now() + SLICE;
        loop {
            if stop() {
                return Err(STOPPED);
            }
            if self.reading.is_some() {
                self.read(capacity)?;
            } else {
                let Some(left) = self.left.pop() else { return Ok(true) };
                if left.directory { self.list(&left.path, capacity, stop)? } else { self.open(left.path, capacity)? }
            }
            if Instant::now() >= until {
                return Ok(false);
            }
        }
    }

    fn list(&mut self, path: &str, capacity: &dyn Capacity, stop: &dyn Fn() -> bool) -> Result<(), Refused> {
        let opened = if path.is_empty() { self.root.open_same() } else { self.root.open_listed_directory(path) };
        let directory = opened.map_err(|error| match error.kind {
            FsErrorKind::Missing | FsErrorKind::Link | FsErrorKind::WrongType => CHANGED,
            _ => UNLISTED,
        })?;
        let mut names: Vec<Left> = Vec::new();
        for (count, entry) in directory.entries().map_err(|_| UNLISTED)?.enumerate() {
            if count % ENTRIES == 0 && stop() {
                return Err(STOPPED);
            }
            let entry = entry.map_err(|_| UNLISTED)?;
            // What cannot be named cannot be told from what is gone.
            let name = entry.name().to_str().ok_or(CHANGED)?;
            let directory = match entry.kind() {
                EntryKind::Directory => true,
                EntryKind::File if is_png(name) => false,
                _ => continue,
            };
            let path = if path.is_empty() { name.to_owned() } else { format!("{path}/{name}") };
            self.hold(2 * kept(&path, size_of::<Left>()), capacity)?;
            names.push(Left { path, directory });
        }
        // The order of the names as the application compares text, last first.
        names.sort_unstable_by(|a, b| b.path.encode_utf16().cmp(a.path.encode_utf16()));
        self.left.append(&mut names);
        Ok(())
    }

    fn fail(&mut self, path: String, code: &'static str, retained: bool, capacity: &dyn Capacity) -> Result<(), Refused> {
        self.failed += 1;
        // Each character of a path takes at most twice its bytes in a reply.
        let told = 2 * path.len() + 96;
        if self.told + told <= TOLD_BYTES {
            self.told += told;
            self.failures.push((path.clone(), code));
        }
        if retained {
            self.hold(kept(&path, size_of::<String>()), capacity)?;
            self.retained.push(path);
        }
        Ok(())
    }

    /// The file at `path` by its name, or whether it is not confirmed to be
    /// gone.
    fn named(&self, path: &str) -> Result<(u64, u64, i64), bool> {
        match self.root.observe_listed(path) {
            Ok(Some(stat)) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => Ok((stat.st_dev, stat.st_ino, stat.st_size)),
            Ok(Some(_)) => Err(true),
            Ok(None) => Err(false),
            Err(error) => Err(error.kind != FsErrorKind::Missing),
        }
    }

    fn open(&mut self, path: String, capacity: &dyn Capacity) -> Result<(), Refused> {
        let Some(named) = recorded(&path) else { return Err(UNSAFE_PATH) };
        if named != path {
            // Nothing is where its record would say it is.
            return self.fail(named, UNSAFE, false, capacity);
        }
        let before = match self.named(&path) {
            Ok(before) if u64::try_from(before.2).is_ok_and(|size| size <= FILE_BYTES) => before,
            Ok(_) => return self.fail(path, UNSAFE, true, capacity),
            Err(retained) => return self.fail(path, UNSAFE, retained, capacity),
        };
        match self.root.open_listed_file(&path) {
            Ok(file) => {
                self.reading = Some(Reading { path, file, before, offset: 0, digest: Sha256::new(), check: png::Check::new(), valid: true });
                Ok(())
            }
            Err(error) => self.fail(path, UNSAFE, error.kind != FsErrorKind::Missing, capacity),
        }
    }

    /// Reads the next part of the file at hand.
    fn read(&mut self, capacity: &dyn Capacity) -> Result<(), Refused> {
        let Some(mut reading) = self.reading.take() else { return Ok(()) };
        let len = (reading.file.len() - reading.offset).min(PART_BYTES as u64);
        if len > 0 {
            self.part.resize(PART_BYTES, 0);
            let part = &mut self.part[..len as usize];
            let read = reading.file.window(reading.offset, len).is_ok_and(|mut window| window.read_exact(part).is_ok());
            if !read {
                return self.fail(reading.path, UNSAFE, true, capacity);
            }
            reading.digest.update(&*part);
            reading.valid = reading.valid && reading.check.feed(part).is_ok();
            reading.offset += len;
            self.reading = Some(reading);
            return Ok(());
        }
        // The bytes are of the file that is there, and of all of it.
        match self.named(&reading.path) {
            Ok(after) if after == reading.before && u64::try_from(after.2) == Ok(reading.offset) => {}
            Ok(_) => return self.fail(reading.path, UNSAFE, true, capacity),
            Err(retained) => return self.fail(reading.path, UNSAFE, retained, capacity),
        }
        let Some((width, height)) = reading.check.finish().ok().filter(|_| reading.valid) else {
            return self.fail(reading.path, INVALID_PNG, false, capacity);
        };
        // With its place among the sorted paths as it is recorded.
        self.hold(kept(&reading.path, size_of::<Found>() + size_of::<&str>()), capacity)?;
        self.found.push(Found { path: reading.path, sha256: reading.digest.finalize().into(), width, height });
        Ok(())
    }
}

/// Who asked for a scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The request its job belongs to.
    Operator,
    /// The session itself: whether it is the first of its database, which is
    /// recorded in the application's log, and whether one before it failed,
    /// which is recorded once.
    Session { first: bool, failed: bool },
}

/// What is recorded of a scan.
enum Command {
    Reconcile,
    /// Why the first scan of a database failed.
    Report(Refused),
}

/// How a scan ended, as its job tells it.
#[derive(Debug)]
struct Outcome {
    done: Result<Reconciled, Refused>,
    failed: u64,
    failures: Vec<(String, &'static str)>,
    /// Held for its release alone.
    _coverage: Option<Reservation>,
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub(crate) fn summary(retained: &Retained) -> Option<Value> {
    let Outcome { done, failed, failures, .. } = retained.0.downcast_ref()?;
    let told = match done {
        Ok(Reconciled { added, updated, restored, removed, total }) => {
            let errors: Vec<Value> = failures.iter().map(|(path, code)| json!({ "relativePath": path, "code": code })).collect();
            json!({ "scan": {
                "added": added, "updated": updated, "restored": restored, "removed": removed, "total": total, "failed": failed, "errors": errors,
            } })
        }
        Err(Refused(code, message)) => json!({ "scan": null, "code": code, "message": message }),
    };
    let mut under = Map::new();
    under.insert(KIND.to_owned(), told);
    Some(under.into())
}

/// One scan, as a job.
pub(crate) struct Scanning {
    composition: Arc<Composition>,
    generation: Arc<str>,
    origin: Origin,
    /// How many scans were recorded when this one began to look.
    began: u64,
    seen: Option<Box<Seen>>,
    command: Option<Command>,
    held: Option<Reservation>,
    /// What a test does between a look and its record.
    #[cfg(test)]
    before: Option<Box<dyn FnMut() + Send>>,
}

impl Scanning {
    pub(crate) fn new(composition: Arc<Composition>, generation: Arc<str>, origin: Origin) -> Scanning {
        Scanning {
            composition,
            generation,
            origin,
            began: 0,
            seen: None,
            command: None,
            held: None,
            #[cfg(test)]
            before: None,
        }
    }

    /// Looks at everything, from the beginning.
    fn look(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        // What an earlier look reserved goes first.
        self.seen = None;
        self.began = self.composition.watermark_scans().0.load(Ordering::Acquire);
        match Seen::begin(self.composition.projects()) {
            Ok(seen) => {
                self.seen = Some(Box::new(seen));
                self.advance(execution)
            }
            Err(refused) => self.refuse(execution, refused),
        }
    }

    fn advance(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Some(seen) = &mut self.seen else { return self.refuse(execution, UNRECORDED) };
        match seen.advance(execution, &|| execution.stop_requested()) {
            Ok(false) => Next::Await(self, Wait::Yield),
            Ok(true) => {
                #[cfg(test)]
                if let Some(before) = &mut self.before {
                    before();
                }
                self.record(Command::Reconcile)
            }
            Err(refused) => self.refuse(execution, refused),
        }
    }

    fn record(mut self: Box<Self>, command: Command) -> Next {
        self.command = Some(command);
        Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1))] })
    }

    fn refuse(mut self: Box<Self>, execution: &Execution<'_>, refused: Refused) -> Next {
        self.seen = None;
        let unreported = self.origin == Origin::Session { first: true, failed: false };
        // A database that could not be written takes no report either.
        if unreported && ![STOPPED, BUSY, UNRECORDED].contains(&refused) {
            return self.record(Command::Report(refused));
        }
        self.end(execution, Err(refused))
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, outcome: WriteOutcome) -> Next {
        let decision = if let WriteOutcome::Committed(decision) = outcome { Some(decision) } else { None };
        match self.command.take() {
            Some(Command::Report(refused)) => self.end(execution, Err(refused)),
            Some(Command::Reconcile) => match decision.and_then(Decision::take::<Option<Reconciled>>) {
                Some(Some(done)) => self.end(execution, Ok(done)),
                // Another scan was recorded meanwhile.
                Some(None) if execution.stop_requested() => self.refuse(execution, STOPPED),
                Some(None) => self.look(execution),
                None => self.refuse(execution, UNRECORDED),
            },
            None => self.end(execution, Err(UNRECORDED)),
        }
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>, done: Result<Reconciled, Refused>) -> Next {
        let (failed, failures) = self.seen.take().map_or((0, Vec::new()), |seen| (seen.failed, seen.failures));
        match self.origin {
            Origin::Operator => {
                // Only the failures outlive the job, in storage that may have
                // grown to twice what it holds.
                let kept: u64 = failures.iter().map(|(path, _)| path.capacity() as u64 + ALLOCATION_OVERHEAD).sum();
                let kept = kept + (failures.capacity() * size_of::<(String, &str)>()) as u64;
                let coverage = self.held.as_mut().filter(|_| kept > 0).and_then(|held| held.split(Resource::Structures, Need::new(0, kept)).ok());
                let settled = execution.settle_processing("the scan of the Watermarks", true, None, || None);
                execution.retain_held(Arc::new(Outcome { done, failed, failures, _coverage: coverage }));
                Next::Done(settled)
            }
            Origin::Session { first, .. } => {
                if done.is_ok() {
                    execution.complete();
                }
                execution.retain(Arc::new(match &done {
                    Ok(done) => {
                        tell(first, done, failed);
                        Ran::Whole { again: false }
                    }
                    Err(STOPPED | BUSY) => Ran::Stopped,
                    Err(_) => Ran::Failed,
                }));
                Next::Done(Ok(()))
            }
        }
    }
}

/// Says what came of a scan nobody asked for: of the first of a database, and
/// of a later one only what went wrong.
fn tell(first: bool, done: &Reconciled, failed: u64) {
    let Reconciled { added, updated, restored, removed, total } = done;
    let line = match (first, failed) {
        (true, _) => format!(
            "initial global Watermark scan completed: {total} present, {added} added, {updated} updated, {restored} restored, {removed} removed, {failed} failed"
        ),
        (false, 0) => return,
        (false, _) => format!("automatic global Watermark scan completed with {failed} failed source read(s)"),
    };
    let _ = writeln!(io::stderr(), "creatorcrate-native-worker: {line}");
}

impl Continuation for Scanning {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// With the generation it looks for: the write owner records nothing of it
    /// in any other.
    fn identity(&self) -> Identity {
        let phase = if self.command.is_some() { "record" } else { "look" };
        let item = self.seen.as_ref().map(|seen| seen.found.len() as u64 + seen.failed);
        Identity { generation: Some(Arc::clone(&self.generation)), operation: None, phase, item }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Written(Written { outcome, reservation, .. }) => {
                drop(reservation);
                self.written(execution, outcome)
            }
            _ if execution.stop_requested() => self.refuse(execution, STOPPED),
            Completion::Started | Completion::Authorized(_) => {
                match execution.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, HELD_BYTES))]) {
                    Ok(held) => {
                        self.held = Some(held);
                        self.look(execution)
                    }
                    Err(_) => self.refuse(execution, BUSY),
                }
            }
            Completion::Resumed => self.advance(execution),
            Completion::Reserved(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation }),
            _ => self.refuse(execution, STOPPED),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let first = matches!(self.origin, Origin::Session { first: true, .. });
        match (&self.command, &self.seen) {
            (Some(Command::Reconcile), Some(seen)) => {
                let scans = &self.composition.watermark_scans().0;
                if scans.load(Ordering::Acquire) != self.began {
                    return Ok(Decision::new(None::<Reconciled>));
                }
                let done = w.reconcile_watermarks(&seen.found, &seen.retained)?;
                if first {
                    w.log_initial_watermark_scan(Ok((&done, seen.failed)));
                }
                // Before the commit: a scan that begins to look from here on
                // sees no less than this one did.
                scans.fetch_add(1, Ordering::AcqRel);
                Ok(Decision::new(Some(done)))
            }
            (Some(Command::Report(Refused(code, _))), _) => {
                w.log_initial_watermark_scan(Err(code));
                Ok(Decision::new(()))
            }
            _ => Err(PersistenceError::Conflict("the scan has nothing to record".to_owned())),
        }
    }
}

#[cfg(test)]
mod tests;
