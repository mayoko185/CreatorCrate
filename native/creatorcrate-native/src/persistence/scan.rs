//! What a project scan (`crate::scan`) reads of the database before and while
//! it observes the files, and the one transaction that makes the catalogue
//! what was observed.
//!
//! **Protection.** What a scan sees at a path something unsettled still acts
//! on is no settled fact, so such a path is neither inserted, updated,
//! restored nor marked missing. Protected are the paths of the native pending
//! items (`records`) and of the outgoing processing writers' recovery evidence
//! (`processing_recovery_evidence`), themselves, everything beneath them and
//! each directory above them: those protected when the scan began, those
//! protected as the transaction runs, and those that came to be protected in
//! between ([`super::holds`], and what is recorded since [`Marks`]). Evidence
//! that is `dispensable` belongs to a mutation already resolved and protects
//! nothing, unless it was recorded since the scan began.
//!
//! **Observed again.** The outgoing writers delete their evidence once a
//! mutation is resolved, and SQLite gives the row's id to the next one, so
//! nothing recorded tells of a mutation that began and ended while the files
//! were being observed. A recorded file is therefore only marked missing,
//! restored or taken for another source if it was observed again, still so,
//! while no other connection changed the database (`crate::scan::verify`), and
//! its row is still the one that was compared then. A row that is not is left
//! as it is, to the next scan.
//!
//! **New files.** A file without a row is recorded from the one observation,
//! unless the project's rows ([`AssetsStamp`]) or the records of protection
//! ([`Marks`]) changed since the scan began: a path may then be the old name of
//! a file whose row has moved, and is recorded only if it was observed again.
//! Rows that changed after the files were compared with them send the scan back
//! to compare them once more ([`Decided::Changed`]). Rows changed and changed
//! back in between are not told from unchanged ones.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::ControlFlow;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::holds::Watch;
use super::logs::Record;
use super::obligations::{ProjectStanding, read_standing};
use super::records::Write;
use super::settings::PREVIEW_CATEGORY_KEY;
use super::{PersistenceError, Store, covers, now_ms};
use crate::authentication::service::iso_timestamp;
use crate::durable::{DurableError, Names};
use crate::recovery::legacy::{self, Granted, ProjectCoverage, ReconciliationRequest};
use crate::scan::set::{CONFIRMED, DIRECTORY, Found, HELD, Outgrown, Paths, Set, UNRECORDED};
use crate::scan::verify::FOUND;
use crate::scan::walk;

/// The application's setting that no category supplies primary images.
const PREVIEW_DISABLED: &str = "__disabled__";
/// The provenance of a primary image a scan chose.
const AUTOMATIC: &str = "automatic";

/// Where the records stood when a scan began: whatever has a later row was
/// recorded since. A deleted row's id may be given out again, so an earlier
/// row alone proves nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Marks {
    operations: i64,
    groups: i64,
    evidence: i64,
}

fn marks(conn: &Connection) -> rusqlite::Result<Marks> {
    conn.query_row(
        "SELECT (SELECT coalesce(max(rowid), 0) FROM native_operations),
                (SELECT coalesce(max(rowid), 0) FROM processing_recovery_mutation_groups),
                (SELECT coalesce(max(rowid), 0) FROM processing_recovery_evidence)",
        [],
        |row| Ok(Marks { operations: row.get(0)?, groups: row.get(1)?, evidence: row.get(2)? }),
    )
}

/// Which assets a project has and where: another after any of them was added,
/// removed, renamed or exchanged with another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AssetsStamp {
    count: u64,
    hash: u64,
}

/// The query [`assets_stamp`] reads, from the index alone. The order is part
/// of the stamp, and `updated_at`, in whole seconds, could not replace it.
pub(crate) const ASSETS_STAMP: &str =
    "SELECT id, relative_path FROM assets INDEXED BY idx_assets_project_path WHERE project_id = ?1 ORDER BY relative_path";

pub(crate) fn assets_stamp(conn: &Connection, project: i64) -> Result<AssetsStamp, PersistenceError> {
    let mut statement = conn.prepare(ASSETS_STAMP)?;
    let mut rows = statement.query([project])?;
    let (mut count, mut hasher) = (0, DefaultHasher::new());
    while let Some(row) = rows.next()? {
        count += 1;
        (row.get::<_, i64>(0)?, row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?).hash(&mut hasher);
    }
    Ok(AssetsStamp { count, hash: hasher.finish() })
}

/// The items that protect paths of project `?1` recorded under label `?2`,
/// as `item`: those pending of every operation not settled, of any database
/// generation.
pub(super) const PENDING_ITEMS: &str = "native_operation_items AS item
         JOIN native_operations AS operation ON operation.operation_id = item.operation_id
         WHERE item.pending = 1 AND operation.phase <> 'settled'
           AND operation.project_id = ?1 AND operation.root_label = ?2";

/// Adds the paths protected now to `into`, and with `since` those recorded
/// since then whatever became of them. The items `exempt` names are not
/// protected from the scan it was made for; another item's protection of the
/// same path is.
fn protected(
    conn: &Connection,
    project: i64,
    root_label: &str,
    since: Option<&Marks>,
    exempt: Option<&ReconciliationRequest>,
    into: &mut Paths,
) -> Result<Result<(), Outgrown>, PersistenceError> {
    let exempted = |row: &Row<'_>| -> rusqlite::Result<bool> {
        let Some(request) = exempt else { return Ok(false) };
        let ordinal: u32 = row.get(1)?;
        Ok(row.get_ref(0)?.as_str()? == request.operation_id.as_str()
            && request.items.binary_search_by_key(&ordinal, |item| item.ordinal).is_ok())
    };
    let mut add = |row: &Row<'_>, columns: std::ops::Range<usize>| -> rusqlite::Result<Result<(), Outgrown>> {
        for column in columns {
            if let Some(path) = row.get_ref(column)?.as_str_or_null()?
                && into.add(path).is_err()
            {
                return Ok(Err(Outgrown));
            }
        }
        Ok(Ok(()))
    };
    let mut pending = conn.prepare(&format!("SELECT item.operation_id, item.ordinal, item.path, item.source_path FROM {PENDING_ITEMS}"))?;
    let mut rows = pending.query(params![project, root_label])?;
    while let Some(row) = rows.next()? {
        if !exempted(row)? && add(row, 2..4)?.is_err() {
            return Ok(Err(Outgrown));
        }
    }
    let later = since.copied().unwrap_or(Marks { operations: i64::MAX, groups: i64::MAX, evidence: i64::MAX });
    if since.is_some() {
        // An item still planned and not pending was never admitted.
        let mut recorded = conn.prepare(
            "SELECT item.operation_id, item.ordinal, item.path, item.source_path
             FROM native_operations AS operation
             JOIN native_operation_items AS item ON item.operation_id = operation.operation_id
             WHERE operation.rowid > ?1 AND operation.project_id = ?2 AND operation.root_label = ?3
               AND NOT (item.state = 'planned' AND item.pending = 0)",
        )?;
        let mut rows = recorded.query(params![later.operations, project, root_label])?;
        while let Some(row) = rows.next()? {
            if !exempted(row)? && add(row, 2..4)?.is_err() {
                return Ok(Err(Outgrown));
            }
        }
    }
    let mut evidence = conn.prepare(
        "SELECT evidence.artifact_path, evidence.source_path, evidence.destination_path
         FROM processing_recovery_evidence AS evidence
         JOIN processing_recovery_mutation_groups AS mutation ON mutation.group_id = evidence.mutation_group_id
         WHERE evidence.project_id = ?1
           AND (evidence.lifecycle <> 'dispensable' OR evidence.rowid > ?2 OR mutation.rowid > ?3)",
    )?;
    let mut rows = evidence.query(params![project, later.evidence, later.groups])?;
    while let Some(row) = rows.next()? {
        if add(row, 0..3)?.is_err() {
            return Ok(Err(Outgrown));
        }
    }
    Ok(Ok(()))
}

/// Why a project is not scanned, in the application's codes.
pub(crate) const PROJECT_NOT_FOUND: &str = "PROJECT_NOT_FOUND";
pub(crate) const ARCHIVED_SCAN: &str = "ARCHIVED_SCAN";
pub(crate) const UNBOUND: &str = "UNBOUND";
pub(crate) const PROJECT_DIRECTORY_INVALID: &str = "PROJECT_DIRECTORY_INVALID";
pub(crate) const IDENTITY_CHANGED: &str = "IDENTITY_CHANGED";
pub(crate) const RECONCILIATION_REFUSED: &str = "RECONCILIATION_REFUSED";

/// The project's directory and the token of its established ownership, or
/// why there is none to scan.
fn bound(standing: Option<ProjectStanding>) -> Result<(String, String), &'static str> {
    let ProjectStanding { directory, archived, owner } = standing.ok_or(PROJECT_NOT_FOUND)?;
    if archived {
        return Err(ARCHIVED_SCAN);
    }
    let owner = owner.ok_or(UNBOUND)?;
    Ok((directory.ok_or(PROJECT_DIRECTORY_INVALID)?, owner))
}

/// What a scan begins from.
#[derive(Debug)]
pub(crate) struct Opening {
    pub(crate) directory: String,
    pub(crate) owner: String,
    pub(crate) marks: Marks,
    pub(crate) assets: AssetsStamp,
}

/// What the files were compared with ([`Store::examine_scan`]).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Compared {
    pub(crate) assets: AssetsStamp,
    /// The project's rows or the records of protection are not those the scan
    /// began from.
    pub(crate) disturbed: bool,
}

/// Why a scan does not begin, or not with what it was given.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unopened {
    Refused(&'static str, Option<String>),
    Outgrown,
}

fn granted(project: i64, root_label: &str) -> Granted<'_> {
    Granted { project_id: Some(project), root_label }
}

/// Whether the records still ask for `request`; the reason where they do not.
fn requested(checked: Result<(), DurableError>) -> Result<Option<String>, PersistenceError> {
    match checked {
        Ok(()) => Ok(None),
        Err(DurableError::Persistence(error)) => Err(error),
        Err(refused) => Ok(Some(refused.to_string())),
    }
}

/// Where the records have a project's directory, for one who has it at a name
/// where it is not.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Whereabouts {
    /// At that very name.
    There,
    /// At another, which a move gave it since.
    At(String),
    /// An operation that moves it is not finished; its id.
    Moving(String),
}

impl Store {
    /// Where the directory of `project` is that its owner `owner` had at
    /// `directory`, or why there is none to scan any more.
    pub(crate) fn whereabouts(&self, project: i64, directory: &str, owner: &str) -> Result<Result<Whereabouts, &'static str>, PersistenceError> {
        let (now, owned) = match bound(read_standing(&self.conn, project)?) {
            Ok(bound) => bound,
            Err(code @ (PROJECT_NOT_FOUND | ARCHIVED_SCAN)) => return Ok(Err(code)),
            Err(_) => return Ok(Err(IDENTITY_CHANGED)),
        };
        if owned != owner {
            return Ok(Err(IDENTITY_CHANGED));
        }
        if now != directory {
            return Ok(Ok(Whereabouts::At(now)));
        }
        Ok(Ok(self.moving_project(project)?.map_or(Whereabouts::There, Whereabouts::Moving)))
    }

    /// Watches what comes to be protected in `project`
    /// ([`Watch::begin`]); to be called before [`Store::open_scan`].
    pub(crate) fn watch_holds(&self, project: i64, root_label: &str, bytes: usize) -> Option<std::sync::Arc<Watch>> {
        Watch::begin(&self.conn, project, root_label, bytes)
    }

    /// What a scan of `project` begins from, with the paths protected now in
    /// `held`, in one snapshot ([`Store::read`]).
    pub(crate) fn open_scan(
        &self,
        project: i64,
        root_label: &str,
        request: Option<&ReconciliationRequest>,
        held: &mut Paths,
    ) -> Result<Result<Opening, Unopened>, PersistenceError> {
        let (directory, owner) = match bound(read_standing(&self.conn, project)?) {
            Ok(bound) => bound,
            Err(code) => return Ok(Err(Unopened::Refused(code, None))),
        };
        if let Some(request) = request
            && let Some(why) = requested(legacy::still_asked(self, granted(project, root_label), request))?
        {
            return Ok(Err(Unopened::Refused(RECONCILIATION_REFUSED, Some(why))));
        }
        let marks = marks(&self.conn)?;
        if protected(&self.conn, project, root_label, None, request, held)?.is_err() {
            return Ok(Err(Unopened::Outgrown));
        }
        let assets = assets_stamp(&self.conn, project)?;
        Ok(Ok(Opening { directory, owner, marks, assets }))
    }

    /// The paths protected now, in `held`, and the version of the database
    /// they were read in ([`Store::data_version`]).
    pub(crate) fn protected_now(
        &self,
        project: i64,
        root_label: &str,
        request: Option<&ReconciliationRequest>,
        held: &mut Paths,
    ) -> Result<Result<i64, Outgrown>, PersistenceError> {
        if protected(&self.conn, project, root_label, None, request, held)?.is_err() {
            return Ok(Err(Outgrown));
        }
        Ok(Ok(self.data_version()?))
    }

    /// SQLite's count of what other connections committed, as this one sees
    /// it: the same value twice on one connection says that none did in
    /// between. Values of different connections mean nothing together.
    pub(crate) fn data_version(&self) -> Result<i64, PersistenceError> {
        Ok(self.conn.query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    /// Hands `note` each file to be observed again, by the order of its path,
    /// with its flags and what its row is recognized by ([`Recorded::mark`]):
    /// the recorded ones that `set` would mark missing, restore or take for
    /// another source, and, where the records are not `began` any more, those
    /// without a row, whose mark is 0. Ends early with what `note` ends with.
    /// To be read in one snapshot ([`Store::read`]).
    pub(crate) fn examine_scan<B>(
        &self,
        project: i64,
        set: &Set,
        held: &Paths,
        began: (&Marks, &AssetsStamp),
        mut note: impl FnMut(&str, u16, i64) -> ControlFlow<B>,
    ) -> Result<Result<Compared, B>, PersistenceError> {
        let assets = assets_stamp(&self.conn, project)?;
        let disturbed = (&marks(&self.conn)?, &assets) != began;
        let mut key = String::new();
        let ended = each_path(&self.conn, project, set, |recorded, found| {
            let Some(recorded) = recorded else {
                return Ok(match found {
                    Some((path, _)) if disturbed && !held.touches(path, &mut key) => note(path, FOUND | UNRECORDED, 0),
                    _ => ControlFlow::Continue(()),
                });
            };
            let changes = match found {
                Some((_, found)) => recorded.another_source(found),
                None => recorded.present,
            };
            if !changes || held.touches(recorded.path, &mut key) {
                return Ok(ControlFlow::Continue(()));
            }
            Ok(note(recorded.path, if found.is_some() { FOUND } else { 0 }, recorded.mark()))
        })?;
        Ok(match ended {
            ControlFlow::Break(ended) => Err(ended),
            ControlFlow::Continue(()) => Ok(Compared { assets, disturbed }),
        })
    }
}

/// An asset row, its texts borrowed from it.
struct Recorded<'r> {
    id: i64,
    category: Option<i64>,
    nested: &'r str,
    path: &'r str,
    filename: &'r str,
    extension: &'r str,
    media_type: &'r str,
    size: i64,
    modified: Option<&'r str>,
    animated: Option<bool>,
    present: bool,
    generation: i64,
}

impl<'r> Recorded<'r> {
    fn of(row: &'r Row<'_>) -> rusqlite::Result<Recorded<'r>> {
        Ok(Recorded {
            id: row.get(0)?,
            category: row.get(1)?,
            nested: row.get_ref(2)?.as_str()?,
            path: row.get_ref(3)?.as_str()?,
            filename: row.get_ref(4)?.as_str()?,
            extension: row.get_ref(5)?.as_str()?,
            media_type: row.get_ref(6)?.as_str()?,
            size: row.get(7)?,
            modified: row.get_ref(8)?.as_str_or_null()?,
            animated: row.get(9)?,
            present: row.get(10)?,
            generation: row.get(11)?,
        })
    }

    /// Whether `found` is a new instance of the file rather than the one
    /// recorded: one that was missing, or whose contents changed. A file whose
    /// animation was unknown and is now known, or the reverse, is the same.
    fn another_source(&self, found: &Found) -> bool {
        !self.present
            || self.size != found.file_size
            || self.modified != iso_timestamp(found.file_mtime_ms).as_deref()
            || matches!((self.animated, found.animated()), (Some(old), Some(new)) if old != new)
    }

    /// What the row is recognized by as unchanged: everything a change of its
    /// file changes.
    fn mark(&self) -> i64 {
        let mut hasher = DefaultHasher::new();
        (self.id, self.generation, self.present, self.size, self.modified, self.animated).hash(&mut hasher);
        hasher.finish() as i64
    }
}

/// Hands `each` every path recorded of `project` or found in `set` once, in
/// the order of the paths' bytes, with its row and its file. Both are read in
/// that order side by side, so nothing is held of either, and `each` may write
/// the row it is given and rows before it.
fn each_path<B>(
    conn: &Connection,
    project: i64,
    set: &Set,
    mut each: impl FnMut(Option<&Recorded<'_>>, Option<(&str, &Found)>) -> Result<ControlFlow<B>, PersistenceError>,
) -> Result<ControlFlow<B>, PersistenceError> {
    // A path's bytes order its rows as they order the set: the column's
    // collation is binary.
    let mut statement = conn.prepare(
        "SELECT id, category_id, nested_path, relative_path, filename, extension, mime_type, size_bytes, modified_at,
                source_animated, is_present, source_generation
         FROM assets INDEXED BY idx_assets_project_path WHERE project_id = ?1 ORDER BY relative_path",
    )?;
    let mut rows = statement.query([project])?;
    let mut files = set.merge().filter(|(_, found)| found.is_file()).peekable();
    while let Some(row) = rows.next()? {
        let recorded = Recorded::of(row)?;
        while let Some(before) = files.next_if(|(path, _)| path.as_bytes() < recorded.path.as_bytes()) {
            if let ControlFlow::Break(ended) = each(None, Some(before))? {
                return Ok(ControlFlow::Break(ended));
            }
        }
        let same = files.next_if(|(path, _)| *path == recorded.path);
        if let ControlFlow::Break(ended) = each(Some(&recorded), same)? {
            return Ok(ControlFlow::Break(ended));
        }
    }
    for file in files {
        if let ControlFlow::Break(ended) = each(None, Some(file))? {
            return Ok(ControlFlow::Break(ended));
        }
    }
    Ok(ControlFlow::Continue(()))
}

struct Category {
    id: i64,
    slug: String,
    folded: String,
    enabled: bool,
}

/// The project's categories, disabled ones included: a file belongs where it
/// lies, whether or not the category can be chosen now.
pub(super) struct Categories(Vec<Category>);

impl Categories {
    pub(super) fn of(conn: &Connection, project: i64, bytes: usize) -> Result<Result<Categories, Outgrown>, PersistenceError> {
        let mut statement = conn.prepare(
            "SELECT id, directory_slug, enabled = 1 FROM project_asset_categories WHERE project_id = ?1 ORDER BY display_order ASC, id ASC",
        )?;
        let mut rows = statement.query([project])?;
        let (mut categories, mut used) = (Vec::new(), 0);
        while let Some(row) = rows.next()? {
            let slug: String = row.get(1)?;
            let folded = slug.to_lowercase();
            used += slug.len() + folded.len() + 2 * size_of::<Category>();
            if used > bytes {
                return Ok(Err(Outgrown));
            }
            categories.push(Category { id: row.get(0)?, slug, folded, enabled: row.get(2)? });
        }
        Ok(Ok(Categories(categories)))
    }

    /// The category of the directory `name` of the project: exactly named so,
    /// or else the only one that differs in case alone.
    fn named(&self, name: &str) -> Option<i64> {
        if let Some(exact) = self.0.iter().find(|category| category.slug == name) {
            return Some(exact.id);
        }
        let folded = name.to_lowercase();
        let mut alike = self.0.iter().filter(|category| category.folded == folded);
        match (alike.next(), alike.next()) {
            (Some(only), None) => Some(only.id),
            _ => None,
        }
    }
}

/// The category last asked for, by its directory: paths come in order, so
/// those of one directory come together.
#[derive(Default)]
pub(super) struct Placed {
    directory: String,
    category: Option<i64>,
}

impl Placed {
    /// The category `path` lies in, and its directory within that category,
    /// or within the project where it is in none.
    pub(super) fn place<'p>(&mut self, categories: &Categories, path: &'p str) -> (Option<i64>, Cow<'p, str>) {
        if path.contains('\\') {
            // Some storage holds names with a backslash, which separates
            // directories as far as the application is concerned.
            let separated = path.replace('\\', "/");
            let (category, nested) = self.place(categories, &separated);
            return (category, Cow::Owned(nested.into_owned()));
        }
        let Some((directories, _)) = path.rsplit_once('/') else { return (None, Cow::Borrowed("")) };
        let (first, nested) = directories.split_once('/').unwrap_or((directories, ""));
        if self.directory != first {
            first.clone_into(&mut self.directory);
            self.category = categories.named(first);
        }
        match self.category {
            Some(category) => (Some(category), Cow::Borrowed(nested)),
            None => (None, Cow::Borrowed(directories)),
        }
    }
}

/// What the transaction reconciles the catalogue with.
pub(crate) struct Reconciling<'s> {
    pub(crate) project: i64,
    pub(crate) root_label: &'s str,
    pub(crate) directory: &'s str,
    pub(crate) owner: &'s str,
    pub(crate) set: &'s Set,
    /// The files observed again ([`Store::examine_scan`]), by path.
    pub(crate) examined: &'s Set,
    pub(crate) compared: Compared,
    /// Whether the scan compares its files once more if the rows changed.
    pub(crate) can_reexamine: bool,
    /// The paths of what vanished while it was observed.
    pub(crate) vanished: &'s Paths,
    pub(crate) began: &'s Paths,
    pub(crate) marks: &'s Marks,
    pub(crate) watch: &'s Watch,
    /// The kind of the log record.
    pub(crate) kind: &'static str,
    pub(crate) request: Option<&'s ReconciliationRequest>,
    /// For each requested path the scan's rules exclude, what an inspection
    /// of it established ([`walk::inspect_excluded`]); 0 for any other.
    pub(crate) inspected: &'s [u8],
    /// The storage reserved for each set of paths the transaction holds.
    pub(crate) bytes: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reconciled {
    pub(crate) added: u64,
    pub(crate) updated: u64,
    pub(crate) removed: u64,
    /// Every asset row of the project, missing ones included.
    pub(crate) total: i64,
    /// Files and rows left as they are because their path is protected.
    pub(crate) held: u64,
    /// Rows left as they are because their change was not observed again
    /// undisturbed, and files not recorded for the same reason.
    pub(crate) unconfirmed: u64,
    pub(crate) coverage: Option<(String, ProjectCoverage)>,
}

/// What a reconciling transaction decided. Anything but `Done` wrote nothing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decided {
    Done(Reconciled),
    Refused(&'static str, Option<String>),
    /// The project's rows are not those the files were compared with.
    Changed,
    /// The project's directory has another name now.
    Moved,
    /// The paths protected now do not fit [`Reconciling::bytes`].
    Outgrown,
    /// What came to be protected during the scan is not known in full.
    Unwatched,
}

/// Why the rows were not all reconciled.
enum Unreconciled {
    Changed,
    /// The rows left as they are do not fit their storage.
    Outgrown,
}

/// The paths withheld from the scan.
struct Withheld<'s> {
    began: &'s Paths,
    now: Paths,
    key: String,
}

impl Withheld<'_> {
    fn holds(&mut self, path: &str) -> bool {
        self.began.touches(path, &mut self.key) || self.now.touches(path, &mut self.key)
    }
}

impl Write<'_> {
    /// Makes the project's catalogue what `scan` observed: inserts what is
    /// new, updates and restores what is recorded, marks missing what is no
    /// longer there, chooses the automatic primary image, and records the
    /// scan. Everything is decided against the records as they are now; a
    /// refusal is decided before anything is written.
    pub(crate) fn reconcile_scan(&self, scan: &Reconciling<'_>) -> Result<Decided, PersistenceError> {
        let conn = self.conn;
        #[cfg(test)]
        timed::began(scan.bytes);
        match bound(read_standing(conn, scan.project)?) {
            Ok((directory, owner)) if directory == scan.directory && owner == scan.owner => {}
            Ok((_, owner)) if owner == scan.owner => return Ok(Decided::Moved),
            Err(code @ (PROJECT_NOT_FOUND | ARCHIVED_SCAN)) => return Ok(Decided::Refused(code, None)),
            _ => return Ok(Decided::Refused(IDENTITY_CHANGED, None)),
        }
        if let Some(request) = scan.request
            && let Some(why) = requested(legacy::still_asked(self, granted(scan.project, scan.root_label), request))?
        {
            return Ok(Decided::Refused(RECONCILIATION_REFUSED, Some(why)));
        }
        let Ok(mut now) = Paths::within(Names::Folded, scan.bytes) else { return Ok(Decided::Outgrown) };
        if protected(conn, scan.project, scan.root_label, Some(scan.marks), scan.request, &mut now)?.is_err() {
            return Ok(Decided::Outgrown);
        }
        let mut outgrown = false;
        let watched = scan.watch.visit(|path| {
            outgrown = now.add(path).is_err();
            !outgrown
        });
        if outgrown {
            return Ok(Decided::Outgrown);
        }
        if !watched {
            return Ok(Decided::Unwatched);
        }
        now.seal();
        let Ok(categories) = Categories::of(conn, scan.project, scan.bytes / 4)? else { return Ok(Decided::Outgrown) };
        // Only a requested reconciliation asks which rows were left.
        let left_bytes = if scan.request.is_some() { scan.bytes } else { 0 };
        let Ok(mut left) = Paths::within(Names::Exact, left_bytes) else { return Ok(Decided::Outgrown) };
        let mut withheld = Withheld { began: scan.began, now, key: String::new() };

        let mut done = Reconciled::default();
        // Whether the rows changed is only asked for a file without one, after
        // others may have been written.
        conn.execute_batch("SAVEPOINT reconcile_scan")?;
        match self.reconcile_rows(scan, &categories, &mut withheld, &mut left, &mut done)? {
            ControlFlow::Continue(()) => conn.execute_batch("RELEASE reconcile_scan")?,
            ControlFlow::Break(Unreconciled::Changed) => {
                conn.execute_batch("ROLLBACK TO reconcile_scan; RELEASE reconcile_scan")?;
                return Ok(Decided::Changed);
            }
            ControlFlow::Break(Unreconciled::Outgrown) => {
                return Err(PersistenceError::Conflict("the rows a scan left do not fit what it reserved for them".to_owned()));
            }
        }
        done.total = conn.query_row("SELECT count(*) FROM assets WHERE project_id = ?1", [scan.project], |row| row.get(0))?;
        self.choose_primary_image(scan.project, &categories, &mut withheld)?;
        self.append_log(&Record {
            occurred_at_ms: now_ms(),
            level: "info",
            kind: scan.kind,
            subsystem: "projects".to_owned(),
            event: "project.scan.completed".to_owned(),
            message: "Project asset scan completed.".to_owned(),
            project: Some(scan.project),
            correlation: None,
            context: format!(
                r#"{{"discoveredCount":{},"addedCount":{},"updatedCount":{},"missingCount":{}}}"#,
                done.total, done.added, done.updated, done.removed
            ),
        })?;
        if let Some(request) = scan.request {
            left.seal();
            let codes = self.coverage(scan, request, &mut withheld, &left)?;
            let whole = scan.vanished.is_empty() && done.held == 0 && done.unconfirmed == 0;
            let project = if whole { ProjectCoverage::Complete } else { ProjectCoverage::Incomplete };
            done.coverage = Some((codes, project));
        }
        Ok(Decided::Done(done))
    }

    /// Reconciles every row and file, or ends with rows already written.
    fn reconcile_rows(
        &self,
        scan: &Reconciling<'_>,
        categories: &Categories,
        withheld: &mut Withheld<'_>,
        left: &mut Paths,
        done: &mut Reconciled,
    ) -> Result<ControlFlow<Unreconciled>, PersistenceError> {
        let conn = self.conn;
        let mut insert = conn.prepare(
            "INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes,
                 modified_at, source_animated, is_present, last_seen_at, missing_since)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, datetime('now'), NULL)",
        )?;
        let mut update = conn.prepare(
            "UPDATE assets SET category_id = ?1, nested_path = ?2, filename = ?3, extension = ?4, mime_type = ?5, size_bytes = ?6,
                 modified_at = ?7, source_animated = ?8, source_generation = source_generation + ?9, is_present = 1,
                 last_seen_at = datetime('now'), missing_since = NULL, updated_at = datetime('now')
             WHERE id = ?10",
        )?;
        // SQLite writes every index over a column an update names, changed or
        // not, and what a path says of its file rarely changes.
        let mut refresh = conn.prepare(
            "UPDATE assets SET size_bytes = ?1, modified_at = ?2, source_animated = ?3, source_generation = source_generation + ?4,
                 is_present = 1, last_seen_at = datetime('now'), missing_since = NULL, updated_at = datetime('now')
             WHERE id = ?5",
        )?;
        let mut miss = conn.prepare(
            "UPDATE assets SET is_present = 0, missing_since = coalesce(missing_since, datetime('now')), updated_at = datetime('now')
             WHERE id = ?1",
        )?;
        // An output only its artifact's record owns is not indexed, unless it
        // is a comic, whose row and record exist side by side.
        let generated: bool =
            conn.query_row("SELECT EXISTS (SELECT 1 FROM generated_artifacts WHERE project_id = ?1)", [scan.project], |row| row.get(0))?;
        let mut owned = conn.prepare("SELECT 1 FROM generated_artifacts WHERE project_id = ?1 AND relative_path = ?2")?;

        // Leaves `path` as it is recorded, or not recorded. A requested
        // reconciliation then knows nothing of it.
        let leave = |done: &mut Reconciled, left: &mut Paths, path: &str| {
            done.unconfirmed += 1;
            if scan.request.is_some() && left.add(path).is_err() {
                return ControlFlow::Break(Unreconciled::Outgrown);
            }
            ControlFlow::Continue(())
        };
        let mut placed = Placed::default();
        let mut examined = scan.examined.merge().peekable();
        // Whether a file without a row has to have been observed again, known
        // from the first of them on. Once one is inserted the rows are no
        // longer those that others left.
        let mut disturbed: Option<bool> = None;
        each_path(conn, scan.project, scan.set, |recorded, found| {
            self.check_interrupted()?;
            let path = match (&recorded, &found) {
                (Some(recorded), _) => recorded.path,
                (None, Some((path, _))) => path,
                (None, None) => return Ok(ControlFlow::Continue(())),
            };
            while examined.next_if(|(earlier, _)| earlier.as_bytes() < path.as_bytes()).is_some() {}
            let again = examined.next_if(|(same, _)| *same == path).map(|(_, again)| *again);
            if withheld.holds(path) || again.is_some_and(|again| again.flags & HELD != 0) {
                done.held += 1;
                return Ok(ControlFlow::Continue(()));
            }
            // Whether the change of a recorded file was observed again, and
            // its row is the one it was compared with.
            let confirmed = |recorded: &Recorded<'_>| {
                again.is_some_and(|again| again.flags & (CONFIRMED | UNRECORDED) == CONFIRMED && again.file_size == recorded.mark())
            };
            let Some((_, found)) = found else {
                let Some(recorded) = recorded.filter(|recorded| recorded.present) else {
                    return Ok(ControlFlow::Continue(()));
                };
                if confirmed(recorded) {
                    miss.execute([recorded.id])?;
                    done.removed += 1;
                    return Ok(ControlFlow::Continue(()));
                }
                return Ok(leave(done, left, path));
            };
            let filename = walk::name_of(path);
            let extension = walk::extension(filename);
            let media_type = walk::media_type(&extension);
            let modified = iso_timestamp(found.file_mtime_ms);
            let (category, nested) = placed.place(categories, path);
            let Some(recorded) = recorded else {
                if generated && !walk::is_comic(&extension) && owned.exists(params![scan.project, path])? {
                    return Ok(ControlFlow::Continue(()));
                }
                let disturbed = match disturbed {
                    Some(disturbed) => disturbed,
                    None => {
                        let changed = assets_stamp(conn, scan.project)? != scan.compared.assets;
                        if changed && scan.can_reexamine {
                            return Ok(ControlFlow::Break(Unreconciled::Changed));
                        }
                        *disturbed.insert(changed || scan.compared.disturbed)
                    }
                };
                const SEEN: u16 = UNRECORDED | CONFIRMED;
                if disturbed && again.is_none_or(|again| again.flags & SEEN != SEEN) {
                    return Ok(leave(done, left, path));
                }
                insert.execute(params![
                    scan.project, path, category, nested, filename, extension, media_type, found.file_size, modified,
                    found.animated()
                ])?;
                done.added += 1;
                return Ok(ControlFlow::Continue(()));
            };
            let another = recorded.another_source(found);
            if another && !confirmed(recorded) {
                return Ok(leave(done, left, path));
            }
            let elsewhere = recorded.category != category
                || recorded.nested != nested
                || recorded.filename != filename
                || recorded.extension != extension
                || recorded.media_type != media_type;
            if elsewhere {
                update.execute(params![
                    category, nested, filename, extension, media_type, found.file_size, modified, found.animated(), another,
                    recorded.id
                ])?;
            } else if another || recorded.animated != found.animated() {
                refresh.execute(params![found.file_size, modified, found.animated(), another, recorded.id])?;
            } else {
                return Ok(ControlFlow::Continue(()));
            }
            done.updated += 1;
            Ok(ControlFlow::Continue(()))
        })
    }

    /// Makes the first image of the configured category the project's primary
    /// one, where a scan may choose it: an image chosen by hand, or whose
    /// provenance is not recognized, stays, and so does the scan's own choice
    /// where the category holds no image.
    fn choose_primary_image(&self, project: i64, categories: &Categories, withheld: &mut Withheld<'_>) -> Result<(), PersistenceError> {
        let conn = self.conn;
        let configured: Option<String> =
            conn.query_row("SELECT value FROM app_meta WHERE key = ?1", [PREVIEW_CATEGORY_KEY], |row| row.get(0)).optional()?;
        let Some(slug) = configured.filter(|slug| !slug.is_empty() && slug != PREVIEW_DISABLED) else { return Ok(()) };
        let current = conn
            .query_row("SELECT asset_id, provenance FROM project_primary_images WHERE project_id = ?1", [project], |row| {
                Ok((row.get::<_, i64>(0)?, matches!(row.get_ref(1)?, ValueRef::Text(provenance) if provenance == AUTOMATIC.as_bytes())))
            })
            .optional()?;
        if matches!(current, Some((_, false))) {
            return Ok(());
        }
        let offered: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM asset_category_defaults WHERE directory_slug = ?1 COLLATE BINARY AND enabled = 1)",
            [&slug],
            |row| row.get(0),
        )?;
        let Some(category) = categories.0.iter().find(|category| offered && category.enabled && category.slug == slug) else {
            return Ok(());
        };
        let mut images = conn.prepare(
            "SELECT id, relative_path, extension, mime_type FROM assets
             WHERE project_id = ?1 AND category_id = ?2 AND is_present = 1 ORDER BY filename COLLATE NOCASE ASC, id ASC",
        )?;
        let mut rows = images.query([project, category.id])?;
        while let Some(row) = rows.next()? {
            self.check_interrupted()?;
            let (chosen, path, extension, media_type): (i64, String, String, String) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            if covers::eligible(true, &extension, &media_type).is_err() || withheld.holds(&path) {
                continue;
            }
            if current.is_none_or(|(asset, _)| asset != chosen) {
                conn.execute(
                    "INSERT INTO project_primary_images (project_id, asset_id, provenance) VALUES (?1, ?2, ?3)
                     ON CONFLICT(project_id) DO UPDATE SET asset_id = excluded.asset_id, provenance = excluded.provenance",
                    params![project, chosen, AUTOMATIC],
                )?;
            }
            break;
        }
        Ok(())
    }

    /// One code per requested path, in the request's order, saying what this
    /// scan established of it (`legacy::Coverage`), read back from the rows as
    /// they are now rather than taken from the scan having succeeded.
    fn coverage(
        &self,
        scan: &Reconciling<'_>,
        request: &ReconciliationRequest,
        withheld: &mut Withheld<'_>,
        left: &Paths,
    ) -> Result<String, PersistenceError> {
        let mut present = self.conn.prepare("SELECT is_present = 1 FROM assets WHERE project_id = ?1 AND relative_path = ?2")?;
        let mut codes = String::with_capacity(request.path_count());
        let mut key = String::new();
        let paths = request.items.iter().flat_map(|item| &item.paths);
        for (index, asked) in paths.enumerate() {
            self.check_interrupted()?;
            let path = walk::normalized(asked);
            let again = scan.examined.find(&path).map(|at| scan.examined.get(at).flags);
            if withheld.holds(&path) || again.is_some_and(|flags| flags & HELD != 0) {
                codes.push('h');
                continue;
            }
            let recorded: Option<bool> =
                present.query_row(params![scan.project, path.as_ref()], |row| row.get(0)).optional()?;
            let found = scan.set.find(&path).map(|at| *scan.set.get(at));
            codes.push(match (found, recorded) {
                _ if left.touches(&path, &mut key) => 'i',
                (Some(found), None) if found.is_file() => 'e',
                (Some(found), Some(true)) if found.is_file() => 'r',
                (Some(found), _) if found.is_file() || found.flags & DIRECTORY != 0 => 'i',
                _ if scan.vanished.touches(&path, &mut key) => 'i',
                // Below the root a directory is skipped for its leading dot
                // and a file of that name is indexed, so what was inspected
                // there only keeps a path from passing for missing.
                (_, recorded) => match scan.inspected.get(index).copied().unwrap_or(0) {
                    b'i' => 'i',
                    b'e' if walk::is_excluded(&path) => 'e',
                    _ if recorded == Some(true) => 'i',
                    _ => 'm',
                },
            });
        }
        Ok(codes)
    }
}

/// How long the last reconciling transaction held the writer, for the
/// measurements of `scan::tests::measures`, which run one at a time.
#[cfg(test)]
pub(crate) mod timed {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static LAST: Mutex<(Option<Instant>, Duration, usize)> = Mutex::new((None, Duration::ZERO, 0));

    pub(crate) fn clear() {
        *LAST.lock().unwrap() = (None, Duration::ZERO, 0);
    }

    pub(super) fn began(bytes: usize) {
        let mut last = LAST.lock().unwrap();
        (last.0, last.2) = (Some(Instant::now()), bytes);
    }

    /// Called once any transaction committed.
    pub(in crate::persistence) fn committed() {
        let mut last = LAST.lock().unwrap();
        if let Some(began) = last.0.take() {
            last.1 = began.elapsed();
        }
    }

    pub(crate) fn last() -> (Duration, usize) {
        let last = LAST.lock().unwrap();
        (last.1, last.2)
    }
}

#[cfg(test)]
pub(crate) fn placed_for_test(categories: &[(i64, &str)], path: &str) -> (Option<i64>, String) {
    let categories = Categories(
        categories
            .iter()
            .map(|(id, slug)| Category { id: *id, slug: (*slug).to_owned(), folded: slug.to_lowercase(), enabled: false })
            .collect(),
    );
    let (category, nested) = Placed::default().place(&categories, path);
    (category, nested.into_owned())
}
