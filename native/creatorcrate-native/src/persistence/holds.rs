//! The paths native operations come to protect while a project's files are
//! being observed (`crate::scan`).
//!
//! An observation takes time, and what a pending item protects (`records`,
//! [`super::records::PendingPath`]) is a transient state of the files. The
//! records tell what is protected now; once an item is released nothing in
//! them says when it was, so a protection that both began and ended during
//! an observation cannot be read back afterwards. The log therefore tells
//! each observation of every admission committed after it began. Every write
//! that makes an item pending is such an admission, a protection renewed
//! after its release like a first one.
//!
//! **Order.** A [`Watch`] is registered before its observation reads the
//! records, and an admission is published only once its transaction has
//! committed. An admission the first reading did not see therefore commits
//! after the watch was registered, and is published to it. Publishing before
//! the commit would leave one that commits between the two unseen by both.
//!
//! **Reach.** Every connection of this process publishes, the session's
//! write owner's and a job's own alike, to the watches of the database file
//! it is open on. Only this process admits native items.
//!
//! **Bound.** A watch holds its paths in storage its observation reserved and
//! allocated beforehand. One that does not fit marks the watch incomplete,
//! which ends the observation rather than losing a protection.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use rusqlite::{Connection, params};

use super::records::OperationId;

/// The admissions of this process, by the epoch each was published in.
struct HoldEpochLog {
    epoch: AtomicU64,
    watches: Mutex<Vec<Weak<Watch>>>,
}

static LOG: HoldEpochLog = HoldEpochLog { epoch: AtomicU64::new(0), watches: Mutex::new(Vec::new()) };

/// What one observation of a project's files is told of. It leaves the log
/// when the next one enters: dropping it takes no lock, as a publication may
/// be what drops it, holding the log's.
pub(crate) struct Watch {
    database: String,
    project: i64,
    root_label: String,
    began: u64,
    seen: Mutex<Seen>,
}

struct Seen {
    /// Each path ended by a NUL, which no path holds.
    paths: Vec<u8>,
    complete: bool,
}

impl Watch {
    /// Watches project `project` under `root_label` in the database `conn` is
    /// open on, holding at most `bytes` of paths. `None` where their storage
    /// cannot be allocated, or the database has no file.
    pub(super) fn begin(conn: &Connection, project: i64, root_label: &str, bytes: usize) -> Option<Arc<Watch>> {
        let mut paths = Vec::new();
        paths.try_reserve_exact(bytes).ok()?;
        let database = conn.path().filter(|path| !path.is_empty())?.to_owned();
        let mut watches = LOG.watches.lock().unwrap_or_else(PoisonError::into_inner);
        let watch = Arc::new(Watch {
            database,
            project,
            root_label: root_label.to_owned(),
            began: LOG.epoch.load(Ordering::Acquire),
            seen: Mutex::new(Seen { paths, complete: true }),
        });
        watches.retain(|watch| watch.strong_count() > 0);
        watches.push(Arc::downgrade(&watch));
        Some(watch)
    }

    /// Hands `each` every path protected since the watch began, until it
    /// answers false. Whether the watch was told of all of them.
    pub(crate) fn visit(&self, mut each: impl FnMut(&str) -> bool) -> bool {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        for path in seen.paths.split(|byte| *byte == 0).filter(|path| !path.is_empty()) {
            match std::str::from_utf8(path) {
                Ok(path) if each(path) => {}
                Ok(_) => break,
                Err(_) => return false,
            }
        }
        seen.complete
    }

    fn add(&self, path: &str) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.paths.capacity() - seen.paths.len() > path.len() {
            seen.paths.extend_from_slice(path.as_bytes());
            seen.paths.push(0);
        } else {
            seen.complete = false;
        }
    }

    fn lose(&self) {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).complete = false;
    }
}

/// The items a transaction admitted, to be published once it committed.
#[derive(Default)]
pub(super) struct Admitted(RefCell<Vec<(OperationId, u32, u32)>>);

impl Admitted {
    /// Notes item `ordinal` of `id`, a run of consecutive items as one entry.
    pub(super) fn note(&self, id: &OperationId, ordinal: u32) {
        let mut runs = self.0.borrow_mut();
        match runs.last_mut() {
            Some((last, _, end)) if last == id && *end == ordinal => *end = ordinal.saturating_add(1),
            _ => runs.push((id.clone(), ordinal, ordinal.saturating_add(1))),
        }
    }

    /// Publishes what was noted to the watches of the database `conn` is open
    /// on. Called once the transaction committed, or may have: a protection
    /// that never took effect only withholds paths from an observation.
    pub(super) fn publish(self, conn: &Connection) {
        let runs = self.0.into_inner();
        if runs.is_empty() {
            return;
        }
        // The epoch advances in the watches' lock, so that a watch beginning
        // now either is published to or began after this admission.
        let watches: Vec<Arc<Watch>> = {
            let watches = LOG.watches.lock().unwrap_or_else(PoisonError::into_inner);
            LOG.epoch.fetch_add(1, Ordering::AcqRel);
            let database = conn.path().unwrap_or_default();
            watches.iter().filter_map(Weak::upgrade).filter(|watch| watch.database == database).collect()
        };
        if watches.is_empty() {
            return;
        }
        for (id, start, end) in &runs {
            if tell(conn, &watches, id, *start, *end).is_err() {
                // The paths are not known, so no watch may take itself for
                // complete.
                watches.iter().for_each(|watch| watch.lose());
            }
        }
    }
}

fn tell(conn: &Connection, watches: &[Arc<Watch>], id: &OperationId, start: u32, end: u32) -> rusqlite::Result<()> {
    let mut items = conn.prepare(
        "SELECT operation.project_id, operation.root_label, item.path, item.source_path
         FROM native_operation_items AS item
         JOIN native_operations AS operation ON operation.operation_id = item.operation_id
         WHERE item.operation_id = ?1 AND item.ordinal >= ?2 AND item.ordinal < ?3",
    )?;
    let mut rows = items.query(params![id.as_str(), start, end])?;
    while let Some(row) = rows.next()? {
        let project: Option<i64> = row.get(0)?;
        let label = row.get_ref(1)?.as_str()?;
        for watch in watches {
            if project == Some(watch.project) && label == watch.root_label {
                watch.add(row.get_ref(2)?.as_str()?);
                if let Some(source) = row.get_ref(3)?.as_str_or_null()? {
                    watch.add(source);
                }
            }
        }
    }
    Ok(())
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch").field("project", &self.project).field("began", &self.began).finish_non_exhaustive()
    }
}
