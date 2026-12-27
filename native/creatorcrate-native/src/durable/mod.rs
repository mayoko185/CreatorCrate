//! Durable physical effects: the shared filesystem operations executed under
//! the native operation records.
//!
//! **Order.** An operation is owned by the job preparing it
//! (`crate::jobs::Ownership`) before it is first recorded, so a record whose
//! owner is live is never taken for an interrupted one. It is recorded in
//! `preparing` before its private
//! directory exists (`prepare`), so an interrupted preparation names the only
//! place it could have created; the record alone never establishes that the
//! directory exists or is the operation's. Once its exclusive `mkdir`
//! succeeded, and before anything else is written there, `prepare` binds the
//! directory to the operation with a marker naming the record's generation
//! and identifier ([`OPERATION_MARKER`]): only that binding lets recovery
//! remove an interrupted preparation's private staging
//! ([`clear_preparation`]). Private staging needs no further records.
//! Before the first consequential public mutation the operation
//! records its complete intent, every item `planned` and not yet pending, and
//! enters `executing` in the same transaction (`Prepared::begin`): only an
//! [`Executing`] operation can issue mutations, so a failed intent leaves the
//! public namespace untouched, and the recorded plan protects no path. Each
//! shared filesystem call then executes the next item or items in ordinal
//! order: immediately before it is issued, those items alone are admitted
//! against the pending effects of the scope's other operations in one short
//! transaction ([`admission`]), becoming pending, or refused with nothing
//! attempted; and its typed outcome is recorded before anything else is
//! issued. No transaction is held across a filesystem call.
//!
//! **Outcomes.** Recorded states come only from the typed results of the
//! shared operations, never from an error's text or a success flag:
//! `applied` is a completed effect, `not_applied` an effect that was refused,
//! stopped or never attempted, and `uncertain` a mutation issued with an
//! unknown outcome. Nonessential residue is kept in `detail` without making
//! an applied effect fail. A public replacement is two items, the capture of
//! the incumbent and the publication of the replacement, so a captured but
//! unpublished replacement keeps its actual partial state. An ordered
//! movement is one item per hop, and its completed prefix is recorded as it
//! returned.
//!
//! **Interruption.** Because each call's outcome is recorded before the next
//! is admitted, the `planned` items of an `executing` operation are at most
//! the admitted call that was in flight, which may have reached any of its
//! mutations, followed by items never attempted ([`statuses`]). A planned
//! item that is not pending was never admitted, so never issued. A record
//! written before admission existed has every planned item pending, and is
//! still read by execution order alone.
//!
//! **Settlement.** A typed outcome is the authoritative physical result, so
//! a database that cannot take it yet only delays its recording, as it does
//! an admission or the intent's completion ([`settle`]): the owning job keeps
//! the outcome, its ownership and the items' pending protection, parked
//! without an execution slot, and records it as soon as the database allows,
//! however many attempts that takes; nothing is issued again. Every such
//! step is replay-safe, so a commit whose confirmation was lost is recognized
//! rather than repeated. The kept outcome lives only in memory: if the
//! worker ends first, or the session's retirement drain ends before an
//! attempt succeeds, the record still shows the call admitted and unrecorded, and
//! recovery takes it as possibly issued, keeping its paths protected and its
//! data. Any other recording failure halts the operation in memory with its
//! record unchanged, so the same inference holds; nothing is compensated or
//! issued again.
//!
//! **Authority.** The composition grants each recorded scope as one
//! [`Scope`]: the project and root label, the root, and the native workspace
//! area on its filesystem. An operation records its scope from the grant it
//! is prepared under, executes beneath that grant's root only, and is
//! reopened only under a grant of the scope its record names, so the
//! recorded scope and the filesystem it changes cannot diverge. It works
//! only with private data of its own [`OperationDir`]: the directory itself
//! and the workspaces of its area. Only `prepare` and `reopen_operation`
//! produce an `OperationDir`, each for one operation under one grant, so a
//! stage, workspace, area or item record of another operation is refused
//! before anything is attempted; names alone never associate them.
//!
//! **Retained data.** Every private directory of an operation lies inside its
//! recorded operation directory, including the retention slots of its
//! captures and the workspaces of its copies and replacement candidates
//! ([`OperationDir::area`]). A kept stage is recorded by its location
//! relative to the operation directory, checked to fit its column before
//! the mutation that may keep it. After a restart, only a slot that an item
//! record of the same operation names is reattached as a retained
//! capability ([`reattach`]), settled only if the record says the capture
//! completed. Anything else in the directory is left as it is for the
//! recovery pass.
//!
//! Observing the filesystem after a restart, reconciliation, recovery
//! actions and cleanup belong to `crate::recovery`, which works through the
//! same scope, operation directory and reattached capabilities.

mod admission;
pub(crate) use admission::{Relation, relation};
pub mod resumable;

use std::fmt;

pub use admission::{Conflict, Names};
pub(crate) use admission::observed_conflict;
use admission::Mutation;

use crate::filesystem::directory::{Exclusive, create_directories};
use crate::filesystem::movement::{self, Capture, Checked, Ending, Hop, OrderedMoves, Retained};
use crate::filesystem::publish::{self, Publication, Published, Uncopied, Unpublished};
use crate::filesystem::read::EntryKind;
use crate::filesystem::replacement::{self, Authority, Replacement};
use crate::filesystem::removal::{self, Outcome};
use crate::filesystem::workspace::{
    ContainedRoot, Flow, FsError, FsErrorKind, Stage, Workspace, WorkspaceArea, classify,
    flush_directory, generated_name_bytes,
};
use crate::persistence::records::{
    Effect, ItemOutcome, ItemRecord, ItemState, OperationFields, OperationId, OperationRecord,
    Origin, Phase, PlannedItem, RetainedKind, Write,
};
use crate::jobs::{Ownership, Retry, Settler};
use crate::persistence::registration::RegistrationRequest;
use crate::persistence::{PersistenceError, Store};
use rustix::fs::Stat;

/// Prefix of the private workspaces allocated inside an operation directory.
const OPERATION_AREA_PREFIX: &str = "work";
/// The item columns' limits (`schema/effects.sql`).
pub(crate) const MAX_DETAIL_BYTES: usize = 1024;
pub(crate) const MAX_STAGE_NAME_BYTES: usize = 255;
/// The most memory one recorded item outcome holds: the value itself and
/// its text, each within its column's limit, a detail being bounded where it
/// is made (`fact`) and a kept stage's location checked against its column
/// before the mutation (`Kept::new`); a retention slot's name is a generated
/// workspace name, far shorter. The outcome reservation of a member of a
/// physical call (AR-01) is this much.
pub const RECORDED_ITEM_BYTES: u64 =
    (std::mem::size_of::<ItemOutcome>() + MAX_DETAIL_BYTES + 2 * MAX_STAGE_NAME_BYTES) as u64;
/// The most items an operation records for one affected path: a
/// replacement records the capture of the incumbent and the publication of
/// its replacement on the same path ([`check_intent`]); every other effect
/// records one item for the paths it affects. An operation's outcome
/// capacity (AR-01) is therefore sized in items, this many per declared
/// path, so a replacement's two items never make a supported operation
/// unreservable.
pub const MAX_ITEMS_PER_PATH: usize = 2;
// A copy stages in a workspace that it allocates in the operation area, so
// the location of a kept copy stage always fits its column.
const _: () = assert!(
    generated_name_bytes(OPERATION_AREA_PREFIX) + 1 + publish::COPY_STAGE.len()
        <= MAX_STAGE_NAME_BYTES
);
/// Recorded when an operation directory was never attempted, so nothing of
/// the operation exists.
const NOT_PREPARED: &str = "not_prepared";
/// Recorded when a preparation ended before it began, with nothing of it
/// left.
pub(crate) const ABANDONED: &str = "abandoned";
const NOT_ATTEMPTED: &str = "not attempted";

/// The operation marker: a direct child of an operation directory that
/// `prepare` creates exclusively, right after the directory itself and before
/// any private data, holding [`MARKER_PREFIX`], the record's database
/// generation, a space, its operation identifier and one LF. It binds the
/// directory to the one operation that created it, which its name alone
/// cannot: a `mkdir` refused or replayed on network storage leaves a record
/// in `preparing` beside a directory of the same name that may be another's.
/// It is evidence for that one decision only ([`clear_preparation`]); the
/// workspace-level ownership marker of the reserved native workspace says
/// nothing about any operation. Its leading dot keeps it apart from every
/// name `WorkspaceArea` gives a workspace.
pub(crate) const OPERATION_MARKER: &str = ".creatorcrate-operation";
const MARKER_PREFIX: &str = "creatorcrate-native-operation/1 ";

#[derive(Debug)]
pub enum DurableError {
    Persistence(PersistenceError),
    Filesystem(FsError),
    /// The request does not match the operation's records, or an earlier
    /// outcome of the operation could not be recorded. Nothing was attempted.
    Refused(String),
}

impl fmt::Display for DurableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Persistence(error) => write!(f, "{error}"),
            Self::Filesystem(error) => write!(f, "{error}"),
            Self::Refused(detail) => write!(f, "durable operation refused: {detail}"),
        }
    }
}

impl std::error::Error for DurableError {}

impl From<PersistenceError> for DurableError {
    fn from(error: PersistenceError) -> Self {
        Self::Persistence(error)
    }
}

/// The name of an operation's private directory in its native workspace
/// area, as `private_dir` records it. It is derived from the operation, so
/// the record names it before it exists.
pub fn private_dir(id: &OperationId) -> String {
    format!("op-{}", id.as_str())
}

/// The filesystem authority of one recorded scope, as the composition grants
/// it: the project and root label that operation records name, the root
/// that their item paths are relative to, and the native workspace area on
/// that root's filesystem that holds their private directories.
///
/// Only the composition grants a scope, from the root it resolved for that
/// project and label; the scope then owns both capabilities, so nothing can
/// pair the recorded labels with another root or area afterwards. An
/// operation records its scope from the grant it is prepared under, executes
/// beneath that grant's root only, and is reopened only under a grant of the
/// same recorded scope.
///
/// The grant also says how the binding's storage compares names
/// ([`Names`]): `Folded` unless the composition establishes `Exact` with
/// [`Scope::with_names`] (RC02-D4a). Different scopes are never compared:
/// a project's scope is its own directory, a direct child of the projects
/// root named with its unique identifier and bound to it by its ownership
/// marker, so no other project's directory is it or lies inside it.
pub struct Scope {
    project_id: Option<i64>,
    root_label: String,
    root: ContainedRoot,
    native: WorkspaceArea,
    names: Names,
    /// The project directory beneath the projects root that `root` was
    /// opened as, where the composition granted the scope from a catalogue
    /// project: the storage binding its live write claims are compared in
    /// (EA-14). `None` for a scope granted without one.
    directory: Option<String>,
}

impl Scope {
    pub fn grant(
        project_id: Option<i64>,
        root_label: String,
        root: ContainedRoot,
        native: WorkspaceArea,
    ) -> Scope {
        Scope {
            project_id,
            root_label,
            root,
            native,
            names: Names::default(),
            directory: None,
        }
    }

    /// The composition's explicit naming grant for the binding.
    pub fn with_names(mut self, names: Names) -> Scope {
        self.names = names;
        self
    }

    /// The project directory the composition opened the root as.
    pub fn with_directory(mut self, directory: String) -> Scope {
        self.directory = Some(directory);
        self
    }

    /// How the binding's storage compares names.
    pub(crate) fn names(&self) -> Names {
        self.names
    }

    /// The project directory the root was opened as, where granted so.
    pub(crate) fn directory(&self) -> Option<&str> {
        self.directory.as_deref()
    }

    /// The root the scope's item paths are relative to, such as for
    /// restoring a reattached capture.
    pub fn root(&self) -> &ContainedRoot {
        &self.root
    }

    pub(crate) fn project_id(&self) -> Option<i64> {
        self.project_id
    }

    pub(crate) fn root_label(&self) -> &str {
        &self.root_label
    }

    /// The native workspace area, for observing the directory name a record
    /// names without reopening it as the operation's.
    pub(crate) fn native(&self) -> &WorkspaceArea {
        &self.native
    }

    fn records(&self, record: &OperationRecord) -> bool {
        record.project_id == self.project_id && record.root_label == self.root_label
    }
}

pub struct OperationSpec {
    pub id: OperationId,
    pub label: String,
    pub registration_context: Option<String>,
}

pub struct ItemSpec {
    pub effect: Effect,
    /// The affected path, relative to the operation's root: the destination
    /// of a publication, copy or movement hop, and the incumbent's path for a
    /// capture and its replacement.
    pub path: String,
    /// The source of a copy or movement hop.
    pub source_path: Option<String>,
    pub registration_context: Option<String>,
}

/// An operation recorded in `preparing` whose private directory exists.
pub struct Prepared<'s, 'a> {
    store: &'s mut Store,
    scope: &'a Scope,
    id: OperationId,
    settler: Settler,
}

/// An operation's private directory, held open, and the area in which the
/// operation allocates its other private workspaces: retention slots, copy
/// workspaces and replacement candidates. Anything in the directory belongs
/// to the operation's authority, whether or not a record names it.
///
/// Only [`prepare`], which created the directory, and [`reopen_operation`],
/// from a record that establishes it, produce one, so it is bound to its
/// operation and to the scope it was created or reopened under by
/// construction. The directory is retained: it is never removed
/// recursively.
pub struct OperationDir<'a> {
    id: OperationId,
    scope: &'a Scope,
    workspace: Workspace<'a>,
    area: WorkspaceArea,
}

impl<'a> OperationDir<'a> {
    fn bind(
        id: OperationId,
        scope: &'a Scope,
        workspace: Workspace<'a>,
        workspace_bytes: u64,
        marker_bound: bool,
    ) -> Result<OperationDir<'a>, FsError> {
        let dir = workspace.dir().try_clone().map_err(|e| {
            classify(
                format_args!("open operation directory {}", workspace.name()),
                e,
            )
        })?;
        let area = WorkspaceArea::new(
            dir,
            workspace.location(),
            OPERATION_AREA_PREFIX,
            workspace_bytes,
        );
        // Only a directory this process has just created and bound with its
        // marker accounts for residue left at a verified name in it; a
        // reopened one keeps the generic latch.
        let area = if marker_bound { area.expendable_residue() } else { area };
        Ok(OperationDir {
            id,
            scope,
            workspace,
            area,
        })
    }

    /// The scope the operation was prepared, or reopened, under.
    pub fn scope(&self) -> &'a Scope {
        self.scope
    }

    /// The operation directory itself, for stages kept directly in it.
    pub fn workspace(&self) -> &Workspace<'a> {
        &self.workspace
    }

    /// The area inside the operation directory, for the operation's other
    /// private workspaces.
    pub fn area(&self) -> &WorkspaceArea {
        &self.area
    }

    /// Removes the operation directory only if nothing but its marker is
    /// left in it: the marker is removed only then, and the operating
    /// system's `rmdir` decides, so nothing else in it, recorded or not, is
    /// ever removed. A directory that still holds entries is kept as
    /// `Changed`.
    pub(crate) fn remove_if_empty(self) -> Result<(), FsError> {
        let OperationDir {
            workspace, area, ..
        } = self;
        drop(area);
        if only_marker(&workspace) {
            let what = format!("remove {OPERATION_MARKER} of {}", workspace.name());
            match workspace.dir().remove_file(OPERATION_MARKER) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(classify(what, e)),
            }
        }
        workspace.remove_empty()
    }

    /// Holds the directory beyond the borrow of its scope, for an operation
    /// that waits between steps (`resumable`): its directory handle and its
    /// area are kept, so it is never reopened by name.
    pub(crate) fn hold(self) -> Result<HeldDir, DurableError> {
        self.held().map_err(|id| {
            DurableError::Refused(format!(
                "{}: the private directory is not a retained, open workspace",
                id.as_str()
            ))
        })
    }

    /// [`OperationDir::hold`] without a report: a refusal hands back only
    /// the operation's identifier. A resumable operation holds its directory
    /// again right after an issued call, where a refusal only halts it, so
    /// nothing is allocated for that.
    pub(crate) fn held(self) -> Result<HeldDir, OperationId> {
        let OperationDir {
            id,
            scope,
            workspace,
            area,
        } = self;
        let scope_area = scope.native.id();
        // Only `prepare` and `reopen_operation` make one, and both make its
        // workspace retained and open; a refused one stays retained.
        let Ok(workspace) = workspace.hold() else {
            return Err(id);
        };
        Ok(HeldDir {
            id,
            scope_area,
            workspace,
            area,
        })
    }

    /// Where `stage` of `workspace` is, relative to the operation directory,
    /// if `workspace` is the operation directory or a workspace of its area,
    /// `stage` is that workspace's own, and the location fits the record.
    fn locate(&self, workspace: &Workspace<'_>, stage: &Stage) -> Result<Kept, String> {
        let path = if workspace.area_id() == self.area.id() {
            format!("{}/{}", workspace.name(), stage.name())
        } else if workspace.area_id() == self.workspace.area_id()
            && workspace.name() == self.workspace.name()
        {
            stage.name().to_owned()
        } else {
            return Err(format!(
                "the workspace {} is not the operation's own",
                workspace.name()
            ));
        };
        workspace.check_owns(stage).map_err(|e| e.to_string())?;
        Kept::new(path, stage.len())
    }
}

/// An operation's private directory held between the steps of a resumable
/// operation ([`OperationDir::hold`]): attached again only to the scope
/// grant it was opened under.
pub struct HeldDir {
    id: OperationId,
    /// The scope grant's native area, which the directory belongs to.
    scope_area: u64,
    workspace: crate::filesystem::workspace::HeldWorkspace,
    area: WorkspaceArea,
}

impl HeldDir {
    /// The area inside the held operation directory, for the operation's
    /// private staging while the directory waits between steps: a
    /// workspace created or held there is attached again only to this very
    /// area value, which attaching the directory keeps.
    pub(crate) fn area(&self) -> &WorkspaceArea {
        &self.area
    }

    /// The directory again, under `scope`, which must be the scope grant
    /// it was held from; otherwise it is handed back unchanged.
    pub(crate) fn attach(self, scope: &Scope) -> Result<OperationDir<'_>, HeldDir> {
        let HeldDir {
            id,
            scope_area,
            workspace,
            area,
        } = self;
        if scope.native.id() != scope_area {
            return Err(HeldDir {
                id,
                scope_area,
                workspace,
                area,
            });
        }
        match workspace.attach(&scope.native) {
            Ok(workspace) => Ok(OperationDir {
                id,
                scope,
                workspace,
                area,
            }),
            Err(workspace) => Err(HeldDir {
                id,
                scope_area,
                workspace,
                area,
            }),
        }
    }
}

/// Records the operation in `preparing` under `scope`, then creates its
/// private directory in the scope's native workspace area. `owned` must be
/// the preparing job's ownership of exactly this operation of the store's
/// generation, taken before anything is recorded, so the record never
/// exists without its live owner and recovery cannot mistake it for an
/// interrupted preparation while that job can still act on it. The recorded
/// project and root label are the scope's own, and the operation executes
/// beneath the scope's root only. The directory is created exclusively and
/// retained: it is never removed recursively, so effects recorded against it
/// are kept. Each workspace allocated in its area may stage
/// `workspace_bytes`.
///
/// If the record cannot be committed, nothing is created. If the directory
/// cannot be created, the record stays in `preparing`, because a failed
/// `mkdir` on network storage does not establish that nothing was created;
/// only a refusal before any attempt settles it as `not_prepared`. Once the
/// directory exists its marker is created and flushed, with the directory's
/// entry for it, before the directory is handed out; if that fails, the
/// record stays in `preparing` too, and the unbound directory is never
/// cleared while it holds anything.
pub fn prepare<'s, 'a>(
    store: &'s mut Store,
    scope: &'a Scope,
    spec: OperationSpec,
    workspace_bytes: u64,
    owned: &Ownership<'_>,
) -> Result<(Prepared<'s, 'a>, OperationDir<'a>), DurableError> {
    if !owned.covers(store.generation(), spec.id.as_str()) {
        return Err(DurableError::Refused(format!(
            "{}: the preparation does not own this operation",
            spec.id.as_str()
        )));
    }
    let marker = marker_text(store.generation(), &spec.id);
    store.write(|w| record_preparation(w, scope, &spec))?;
    let created = create_operation_dir(scope, &spec.id, &marker, workspace_bytes);
    match created {
        Ok(dir) => Ok((
            Prepared {
                store,
                scope,
                id: spec.id,
                settler: owned.settler(),
            },
            dir,
        )),
        Err(error) => {
            if matches!(error.kind, FsErrorKind::Residue | FsErrorKind::InvalidPath) {
                // Settling is a convenience: a record left in `preparing`
                // is reconciled like any other interrupted preparation.
                let _ = store.write(|w| w.settle(&spec.id, Phase::Preparing, NOT_PREPARED));
            }
            Err(DurableError::Filesystem(error))
        }
    }
}

/// Records the operation of `spec` in `preparing` under `scope`, or
/// recognizes the record this very preparation already committed, as a
/// replay after a lost confirmation finds it: a record of the same identity
/// that is no longer preparing, or records anything else, is refused.
///
/// Every field is bound borrowed from `spec` and `scope`, and a replay
/// compares the stored record with them in SQLite (`Write::recorded_as`):
/// neither path copies the operation's registration context.
pub(crate) fn record_preparation(
    w: &Write<'_>,
    scope: &Scope,
    spec: &OperationSpec,
) -> Result<(), PersistenceError> {
    let name = private_dir(&spec.id);
    let operation = OperationFields {
        id: &spec.id,
        label: &spec.label,
        project_id: scope.project_id,
        root_label: &scope.root_label,
        private_dir: &name,
        registration_context: spec.registration_context.as_deref(),
    };
    match w.recorded_as(&operation)? {
        None => w.insert_native_operation(&operation),
        Some((Phase::Preparing, true)) => Ok(()),
        Some((phase, _)) => Err(PersistenceError::Conflict(format!(
            "{} is already recorded in {} as another preparation",
            spec.id.as_str(),
            phase.as_str()
        ))),
    }
}

/// Creates the private directory of operation `id`, whose preparation is
/// recorded, in the scope's native area, and binds it with its marker
/// (see [`prepare`]).
fn create_operation_dir<'a>(
    scope: &'a Scope,
    id: &OperationId,
    marker: &str,
    workspace_bytes: u64,
) -> Result<OperationDir<'a>, FsError> {
    let name = private_dir(id);
    scope.native.create_recorded(&name).and_then(|workspace| {
        write_marker(&workspace, marker)?;
        OperationDir::bind(id.clone(), scope, workspace, workspace_bytes, true)
    })
}

/// Records the complete intent `items` of operation `id` and moves it to
/// `executing` (see [`Prepared::begin`]), or recognizes the intent this very
/// call already committed: an operation already executing with exactly these
/// items. Anything else is refused.
///
/// The operation's phase is read once, without its registration context;
/// the items are inserted through one prepared statement with their fields
/// bound borrowed from `items`, and the phase transition records the
/// operation's update time once for all of them. A replay compares the
/// stored rows with `items` one by one as it reads them (`Write::plan_matches`),
/// never materializing the stored plan.
pub(crate) fn record_intent(
    w: &Write<'_>,
    id: &OperationId,
    items: &[ItemSpec],
) -> Result<(), PersistenceError> {
    let planned = || {
        items.iter().map(|item| PlannedItem {
            effect: item.effect,
            path: &item.path,
            source_path: item.source_path.as_deref(),
            registration_context: item.registration_context.as_deref(),
        })
    };
    let record = w
        .phase_record(id)?
        .ok_or_else(|| PersistenceError::Conflict(format!("{} does not exist", id.as_str())))?;
    match record.phase {
        Phase::Preparing => {
            w.insert_plan(id, planned())?;
            w.advance(id, Phase::Preparing, Phase::Executing)
        }
        Phase::Executing => {
            if w.plan_matches(id, planned())? {
                Ok(())
            } else {
                Err(PersistenceError::Conflict(format!(
                    "{} is executing another intent",
                    id.as_str()
                )))
            }
        }
        phase => Err(PersistenceError::Conflict(format!(
            "{} is in {}, not preparing",
            id.as_str(),
            phase.as_str()
        ))),
    }
}

/// The admission of the items `start..start + count` of operation `id`, in
/// this transaction (see [`Executing::admit`]): `None` once they are
/// admitted, pending; otherwise the refusal recorded for them, `not_applied`.
/// A replay after a lost confirmation finds the decision the committed
/// attempt recorded and returns it without deciding again, so the decision
/// always comes from the authoritative records: the refusal of a business
/// precondition is recorded as `not authorized: <why>`.
pub(crate) fn decide_admission(
    w: &Write<'_>,
    scope: &Scope,
    id: &OperationId,
    start: usize,
    footprint: &[(Mutation, &str)],
    count: usize,
    precondition: Option<Precondition<'_>>,
) -> Result<Option<String>, PersistenceError> {
    if !matches!(w.operation(id)?, Some(record) if record.phase == Phase::Executing) {
        return Err(PersistenceError::Conflict(format!(
            "{} is no longer executing",
            id.as_str()
        )));
    }
    // Only this call's own admission makes its items pending or records
    // them refused, and its owner issues nothing until it is confirmed.
    let current = w.items_in(id, start as u32, (start + count) as u32)?;
    if current.len() == count {
        if current
            .iter()
            .all(|item| item.state == ItemState::Planned && item.pending)
        {
            return Ok(None);
        }
        if current
            .iter()
            .all(|item| item.state == ItemState::NotApplied && !item.pending)
        {
            return Ok(Some(current[0].detail.clone().unwrap_or_default()));
        }
    }
    let refusal = match admission::conflict(w, scope, id, footprint)? {
        Some(conflict) => Some(conflict.to_string()),
        None => match precondition {
            Some(precondition) => precondition(w)?
                .err()
                .map(|why| format!("{NOT_AUTHORIZED}{why}")),
            None => None,
        },
    };
    let refusal = refusal.map(bounded);
    for ordinal in start..start + count {
        match &refusal {
            Some(refusal) => w.record_item(id, ordinal as u32, &not_applied(refusal.clone()))?,
            None => w.admit_item(id, ordinal as u32)?,
        }
    }
    Ok(refusal)
}

/// How a refused business precondition's reason is recorded.
pub const NOT_AUTHORIZED: &str = "not authorized: ";

/// Records `outcomes` for the items from `start` of operation `id`, each
/// only from `planned` (`Write::record_outcome`), so a replay after a lost
/// confirmation changes nothing and a different outcome is never
/// overwritten.
pub(crate) fn record_outcomes(
    w: &Write<'_>,
    id: &OperationId,
    start: usize,
    outcomes: &[ItemOutcome],
) -> Result<(), PersistenceError> {
    for (ordinal, item) in (start..).zip(outcomes) {
        w.record_outcome(id, ordinal as u32, item)?;
    }
    Ok(())
}

/// Completes the execution of operation `id` (see [`Executing::finish`]):
/// records the `unattempted` items, the runs of items the execution never
/// admitted (one run from the first not executed on for a sequential
/// execution; any runs for one that admitted independent items out of order,
/// EA-12), as never attempted and fixes the first registration round, or
/// moves it to `after`. A replay finds what the committed transaction
/// established.
///
/// Only a plan never admitted is recorded as never attempted: an item that
/// is admitted (pending, not yet recorded), so possibly issued, or already
/// holds an outcome refuses the completion as a conflict, changing nothing,
/// so no caller can release the protection of an effect that may have run.
/// Every run is checked before any is recorded, each reading at most one
/// row (`Write::first_attempted`); each is then recorded by one guarded
/// statement (`Write::record_items`). Nothing is inferred from an ordinal's
/// position: only the records say an item was never attempted.
pub(crate) fn record_completion<I>(
    w: &Write<'_>,
    id: &OperationId,
    after: Phase,
    unattempted: I,
) -> Result<Option<RegistrationRequest>, PersistenceError>
where
    I: IntoIterator<Item = std::ops::Range<usize>>,
    I::IntoIter: Clone,
{
    let unattempted = unattempted.into_iter();
    let record = w
        .phase_record(id)?
        .ok_or_else(|| PersistenceError::Conflict(format!("{} does not exist", id.as_str())))?;
    if record.phase != Phase::Executing {
        // Nothing but this transaction moves an owned operation out of
        // `executing`, so it committed already.
        return match (record.phase, record.permit_token) {
            (Phase::Registering, Some(permit_token)) => Ok(Some(RegistrationRequest {
                operation_id: id.clone(),
                generation: record.generation,
                round: record.registration_round,
                permit_token,
            })),
            (phase, _) if phase == after => Ok(None),
            (phase, _) => Err(PersistenceError::Conflict(format!(
                "{} left executing for {}",
                id.as_str(),
                phase.as_str()
            ))),
        };
    }
    let ordinals = |index: usize| {
        u32::try_from(index)
            .map_err(|_| PersistenceError::Conflict(format!("{}: item {index} is out of range", id.as_str())))
    };
    for run in unattempted.clone() {
        let range = ordinals(run.start)?..ordinals(run.end)?;
        if let Some((ordinal, state, pending)) = w.first_attempted(id, range)? {
            return Err(PersistenceError::Conflict(format!(
                "{}: item {ordinal} is {}{}, so it is not recorded as never attempted",
                id.as_str(),
                state.as_str(),
                if pending { " and pending" } else { "" }
            )));
        }
    }
    for run in unattempted {
        let range = ordinals(run.start)?..ordinals(run.end)?;
        if !range.is_empty() {
            w.record_items(id, range, &not_applied(NOT_ATTEMPTED.to_owned()))?;
        }
    }
    let request = w.issue_registration(id)?;
    if request.is_none() {
        w.advance(id, Phase::Executing, after)?;
    }
    Ok(request)
}

/// [`prepare`] under an ownership granted without an engine, for tests of
/// the durable and recovery layers that run outside a job.
#[cfg(test)]
pub(crate) fn prepare_unsupervised<'s, 'a>(
    store: &'s mut Store,
    scope: &'a Scope,
    spec: OperationSpec,
    workspace_bytes: u64,
) -> Result<(Prepared<'s, 'a>, OperationDir<'a>), DurableError> {
    use crate::jobs::Owners as _;
    let owners = crate::jobs::Unsupervised;
    let owned = owners
        .own(store.generation(), spec.id.as_str())
        .expect("an unsupervised ownership is always granted");
    prepare(store, scope, spec, workspace_bytes, &owned)
}

impl<'s, 'a> Prepared<'s, 'a> {
    /// Ends a preparation that will not begin, once its private work in
    /// `dir` is removed: the directory is removed if nothing but its marker
    /// is left, and the record is then settled `abandoned`. Otherwise the
    /// record stays in `preparing` for recovery ([`clear_preparation`]).
    pub fn abandon(self, dir: OperationDir<'_>) -> Result<(), DurableError> {
        if dir.id != self.id || !std::ptr::eq(dir.scope, self.scope) {
            return Err(DurableError::Refused(format!(
                "{}: the private directory is not this preparation's",
                self.id.as_str()
            )));
        }
        dir.remove_if_empty().map_err(DurableError::Filesystem)?;
        self.store
            .write(|w| w.settle(&self.id, Phase::Preparing, ABANDONED))?;
        Ok(())
    }

    /// Records the complete intent, every item `planned` and not yet
    /// admitted, so protecting no path, and moves the operation to
    /// `executing`, in one transaction. The plan keeps the order and the
    /// items that required-output accounting, recovery and registration
    /// rely on; each call's items are admitted only when it is issued. A replacement
    /// is a `Replace` item immediately preceded by the `Capture` of the same
    /// path. If the transaction fails, the operation stays in `preparing`
    /// without items, and no `Executing` exists to issue a mutation.
    ///
    /// Every item is executed beneath the root of the scope the operation
    /// was prepared under, which its record names.
    pub fn begin(self, items: Vec<ItemSpec>) -> Result<Executing<'s, 'a>, DurableError> {
        check_intent(&items)?;
        let id = self.id;
        self.store.write(|w| record_intent(w, &id, &items))?;
        Ok(Executing {
            store: self.store,
            scope: self.scope,
            settler: self.settler,
            id,
            items: items
                .into_iter()
                .map(|item| Intended {
                    effect: item.effect,
                    path: item.path,
                    source_path: item.source_path,
                    state: ItemState::Planned,
                })
                .collect(),
            next: 0,
            halted: false,
        })
    }
}

fn check_intent(items: &[ItemSpec]) -> Result<(), DurableError> {
    if items.is_empty() || u32::try_from(items.len()).is_err() {
        return Err(DurableError::Refused(
            "an operation records at least one item".to_owned(),
        ));
    }
    for (index, item) in items.iter().enumerate() {
        let paired = index
            .checked_sub(1)
            .and_then(|previous| items.get(previous))
            .is_some_and(|capture| capture.effect == Effect::Capture && capture.path == item.path);
        if item.effect == Effect::Replace && !paired {
            return Err(DurableError::Refused(format!(
                "item {index}: a replacement must follow the capture of {}",
                item.path
            )));
        }
        let needs_source = matches!(item.effect, Effect::Copy | Effect::Move);
        if needs_source != item.source_path.is_some() {
            return Err(DurableError::Refused(format!(
                "item {index}: only a copy or movement, and each of them, names a source"
            )));
        }
    }
    Ok(())
}

struct Intended {
    effect: Effect,
    path: String,
    source_path: Option<String>,
    state: ItemState,
}

/// An operation in `executing`: the only value that issues its mutations.
pub struct Executing<'s, 'a> {
    store: &'s mut Store,
    id: OperationId,
    /// The scope the operation was prepared under: its root is the only one
    /// the operation mutates beneath.
    scope: &'a Scope,
    /// The database settlement waits of the job that owns the operation.
    settler: Settler,
    items: Vec<Intended>,
    /// The first item not yet executed.
    next: usize,
    /// Set when an outcome or an admission could not be recorded at all:
    /// nothing further runs, so the unrecorded call stays the first planned
    /// one.
    halted: bool,
}

/// What a shared filesystem call did, and whether that was recorded.
pub struct Executed<T> {
    /// The shared operation's own typed result, returned whatever happened
    /// to the record: it may hold retained data or a stage.
    pub outcome: T,
    /// Contention delays the recording ([`settle`]); it fails only once the
    /// session retires. After a failure the record still shows the call's
    /// items as planned, the operation is halted, and the outcome is left to
    /// reconciliation; a persistence failure is not evidence about the
    /// filesystem.
    pub recorded: Result<(), PersistenceError>,
}

/// Runs `write`, a replay-safe database-only step of an operation the
/// caller owns, in its own short transaction until it settles. Ordinary
/// contention only delays it: after its first attempt the job is parked
/// while it attempts again ([`Settler::settle`]), however long the database
/// takes, so it never occupies an execution slot meanwhile and never turns a
/// known physical outcome into a failure. Any other error is returned, but
/// only after one more attempt: a commit that reported an error need not
/// have rolled back, and `write` establishes from the records what is
/// already there before it changes anything. So `write` must recognize its
/// own committed effect, never repeat a transition and never overwrite a
/// different outcome. The error of a wait the session's retirement ended is
/// the last contention seen; nothing was then established.
pub(crate) fn settle<T>(
    store: &mut Store,
    settler: &Settler,
    mut write: impl FnMut(&Write<'_>) -> Result<T, PersistenceError>,
) -> Result<T, PersistenceError> {
    let mut last = match store.write(&mut write) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if !last.transient() {
        last = match store.write(&mut write) {
            Ok(value) => return Ok(value),
            Err(error) if error.transient() => error,
            Err(error) => return Err(error),
        };
    }
    settler
        .settle(|| match store.write(&mut write) {
            Ok(value) => Retry::Done(Ok(value)),
            Err(error) if error.transient() => {
                last = error;
                Retry::Again
            }
            Err(error) => Retry::Done(Err(error)),
        })
        .unwrap_or(Err(last))
}

/// A caller's business precondition of an admission, evaluated on the rows
/// the admission transaction itself reads, after the physical compatibility
/// check and before anything is recorded: `Ok(Ok(()))` lets the call be
/// admitted, `Ok(Err(why))` is a definite refusal recorded as the items'
/// `not_applied` outcome, and a database error fails the transaction, which
/// is no refusal. It may only read, and it runs inside the transaction, so it
/// must never reach the filesystem, hash, run a codec or wait on IPC. The
/// durable layer does not interpret it: business rules stay with the caller.
pub type Precondition<'c> = &'c dyn Fn(&Write<'_>) -> Result<Result<(), String>, PersistenceError>;

/// A call the durable layer did not admit ([`Executing::admit`]): nothing
/// of it was attempted. Each operation hands its inputs back in its own
/// typed refusal holding `error` (`FsErrorKind::NotAdmitted`), with
/// `recorded` as for any executed call.
struct NotAdmitted {
    error: FsError,
    recorded: Result<(), PersistenceError>,
}

/// A replacement refused before anything was attempted or recorded: the
/// candidate workspace and its stage are handed back as they were. The
/// candidate stays retained, so dropping it, or this error, removes nothing.
pub struct ReplaceRefused<'a> {
    pub error: DurableError,
    pub candidate: Workspace<'a>,
    pub stage: Stage,
}

impl fmt::Debug for ReplaceRefused<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplaceRefused")
            .field("error", &self.error)
            .field("candidate", &self.candidate.name())
            .field("stage", &self.stage)
            .finish()
    }
}

impl Executing<'_, '_> {
    fn refused(&self, why: impl fmt::Display) -> DurableError {
        DurableError::Refused(format!("{}: {why}", self.id.as_str()))
    }

    /// Refuses the private directory of another operation, and this
    /// operation's directory as opened under another scope grant.
    fn check_dir(&self, dir: &OperationDir<'_>) -> Result<(), DurableError> {
        if dir.id != self.id {
            return Err(self.refused(format_args!(
                "the private directory of {} is not this operation's",
                dir.id.as_str()
            )));
        }
        if !std::ptr::eq(dir.scope, self.scope) {
            return Err(self.refused("the private directory was opened under another scope"));
        }
        Ok(())
    }

    /// The next `effects.len()` items, which the call about to be issued
    /// executes, if they have exactly these effects.
    fn take(&self, effects: &[Effect]) -> Result<&[Intended], DurableError> {
        if self.halted {
            return Err(DurableError::Refused(format!(
                "{}: an earlier outcome could not be recorded",
                self.id.as_str()
            )));
        }
        let items = self
            .items
            .get(self.next..self.next + effects.len())
            .filter(|items| items.iter().zip(effects).all(|(item, e)| item.effect == *e))
            .ok_or_else(|| {
                DurableError::Refused(format!(
                    "{}: the next recorded item is not {effects:?}",
                    self.id.as_str()
                ))
            })?;
        Ok(items)
    }

    /// Admits the next `count` items, the call about to be issued, in one
    /// transaction ([`admission`]): the operation must still be executing,
    /// no pending effect of another unsettled operation of its scope may be
    /// incompatible with them, and the caller's `precondition`, if any, must
    /// hold on the rows this same transaction reads. Admitted items become
    /// pending, so they stay protected and count as possibly issued from here
    /// on. A conflict or an unmet precondition records them `not_applied`
    /// instead, with its reason, and the operation goes on with its next
    /// items; nothing of them was attempted. Contention only delays the
    /// admission ([`settle`]), and a replay finds the decision a commit whose
    /// confirmation was lost already made. If the transaction fails for any
    /// other reason, a precondition's read included, nothing is attempted,
    /// and the operation halts as when an outcome cannot be recorded: that is
    /// no definite refusal.
    fn admit(&mut self, count: usize, precondition: Option<Precondition<'_>>) -> Result<(), NotAdmitted> {
        let start = self.next;
        let intended = &self.items[start..start + count];
        let footprint: Vec<(Mutation, &str)> = intended
            .iter()
            .flat_map(|item| {
                admission::footprint(item.effect, &item.path, item.source_path.as_deref())
            })
            .collect();
        let (id, scope) = (&self.id, self.scope);
        let decided = settle(self.store, &self.settler, |w| {
            decide_admission(w, scope, id, start, &footprint, count, precondition)
        });
        match decided {
            Ok(None) => Ok(()),
            Ok(Some(refusal)) => {
                for item in &mut self.items[start..start + count] {
                    item.state = ItemState::NotApplied;
                }
                self.next = start + count;
                Err(NotAdmitted {
                    error: FsError::new(FsErrorKind::NotAdmitted, refusal),
                    recorded: Ok(()),
                })
            }
            Err(error) => {
                self.halted = true;
                Err(NotAdmitted {
                    error: FsError::new(
                        FsErrorKind::NotAdmitted,
                        format!("not attempted: its admission could not be recorded: {error}"),
                    ),
                    recorded: Err(error),
                })
            }
        }
    }

    /// Records the typed outcomes of the call just issued, from its first
    /// item on. They are the authoritative physical result, so contention
    /// only delays their recording ([`settle`]) and the call is never issued
    /// again: the job keeps them, and its ownership and the items' pending
    /// protection, parked until the database takes them. Each item is
    /// recorded only from `planned` (`Write::record_outcome`), so a replay
    /// after a lost confirmation changes nothing.
    fn record<T>(&mut self, outcome: T, outcomes: Vec<ItemOutcome>) -> Executed<T> {
        let start = self.next;
        let id = &self.id;
        let recorded = settle(self.store, &self.settler, |w| record_outcomes(w, id, start, &outcomes));
        match &recorded {
            Ok(()) => {
                for (item, recorded) in self.items[start..].iter_mut().zip(&outcomes) {
                    item.state = recorded.state;
                }
                self.next = start + outcomes.len();
            }
            Err(_) => self.halted = true,
        }
        Executed { outcome, recorded }
    }

    /// Publishes the completed `stage` of `workspace` at the next item's
    /// path beneath the operation's root (`Workspace::publish`).
    /// `workspace` is the operation directory of `dir` or a workspace of its
    /// area, and `stage` is that workspace's own.
    pub fn publish(
        &mut self,
        dir: &OperationDir<'_>,
        workspace: &Workspace<'_>,
        stage: Stage,
    ) -> Result<Executed<Result<Published, Unpublished>>, DurableError> {
        let executed = self.publish_unless_stopped(dir, workspace, stage, || Flow::Continue)?;
        Ok(Executed {
            outcome: executed.outcome.map(|publication| match publication {
                Publication::Published(published) => published,
                Publication::Stopped(_) => unreachable!("publish never stops"),
            }),
            recorded: executed.recorded,
        })
    }

    /// `publish`, with the shared publication's final stop decision
    /// (`Workspace::publish_unless_stopped`): `decide` is consulted before
    /// each missing directory is created, after the destination lookup,
    /// which may block on a network filesystem, and immediately before the
    /// link attempt. A stop hands the stage back and records the item as not
    /// applied.
    ///
    /// The path's missing directories are created only once the item is
    /// admitted (`create_directories`), never earlier: while it is pending,
    /// its creation protects its ancestors from another operation's capture,
    /// movement or removal, and its admission was refused while another
    /// operation holds one of them captured or moved away, awaiting
    /// restoration. A directory therefore never takes a name another
    /// operation must restore. The directories stay, as ordinary empty
    /// directories, whatever the publication's outcome, and are no durable
    /// effect of their own.
    pub fn publish_unless_stopped(
        &mut self,
        dir: &OperationDir<'_>,
        workspace: &Workspace<'_>,
        stage: Stage,
        decide: impl FnMut() -> Flow,
    ) -> Result<Executed<Result<Publication, Unpublished>>, DurableError> {
        self.publish_if(dir, workspace, stage, None, decide)
    }

    /// `publish_unless_stopped`, admitted only if `precondition` holds in the
    /// admission transaction ([`Precondition`]); otherwise the item is
    /// recorded `not_applied`, nothing is attempted and the stage is handed
    /// back with `NotAdmitted`.
    pub fn publish_if(
        &mut self,
        dir: &OperationDir<'_>,
        workspace: &Workspace<'_>,
        stage: Stage,
        precondition: Option<Precondition<'_>>,
        mut decide: impl FnMut() -> Flow,
    ) -> Result<Executed<Result<Publication, Unpublished>>, DurableError> {
        self.check_dir(dir)?;
        let path = self.take(&[Effect::Publish])?[0].path.clone();
        let kept = dir
            .locate(workspace, &stage)
            .map_err(|why| self.refused(why))?;
        if let Err(NotAdmitted { error, recorded }) = self.admit(1, precondition) {
            return Ok(Executed {
                outcome: Err(Unpublished {
                    error,
                    stage: Some(stage),
                }),
                recorded,
            });
        }
        let root = &self.scope.root;
        let (directory, name) = split(&path);
        let created = directory
            .map(|directory| create_directories(root, directory, &mut decide))
            .transpose();
        let published = match created {
            Ok(Some(Some(opened))) => workspace.publish_unless_stopped(stage, &opened, name, decide),
            Ok(Some(None)) => Ok(Publication::Stopped(stage)),
            Ok(None) => workspace.publish_unless_stopped(stage, root, name, decide),
            Err(error) => Err(Unpublished {
                error,
                stage: Some(stage),
            }),
        };
        let recorded = publication(&published, kept);
        Ok(self.record(published, vec![recorded]))
    }

    /// Copies the next item's source to its path beneath the operation's
    /// root (`publish::copy_file`), staging it in a workspace of the area of
    /// `dir`.
    pub fn copy(
        &mut self,
        dir: &OperationDir<'_>,
        progress: impl FnMut(u64) -> Flow,
    ) -> Result<Executed<Result<Option<Published>, Uncopied>>, DurableError> {
        self.check_dir(dir)?;
        let item = &self.take(&[Effect::Copy])?[0];
        let (path, source) = (
            item.path.clone(),
            item.source_path.clone().unwrap_or_default(),
        );
        if let Err(NotAdmitted { error, recorded }) = self.admit(1, None) {
            return Ok(Executed {
                outcome: Err(error.into()),
                recorded,
            });
        }
        let (root, area) = (&self.scope.root, dir.area());
        let (directory, name) = split(&path);
        let copied = match open_directory(root, directory) {
            Ok(Some(opened)) => publish::copy_file(root, &source, area, &opened, name, progress),
            Ok(None) => publish::copy_file(root, &source, area, root, name, progress),
            Err(error) => Err(error.into()),
        };
        let recorded = copy_outcome(&copied);
        Ok(self.record(copied, vec![recorded]))
    }

    /// Captures the `kind` entry at the next item's path beneath the
    /// operation's root into a slot of the area of `dir`
    /// (`movement::capture`).
    pub fn capture<'a>(
        &mut self,
        dir: &'a OperationDir<'_>,
        kind: EntryKind,
        decide: impl FnOnce() -> Flow,
    ) -> Result<Executed<Capture<'a>>, DurableError> {
        self.check_dir(dir)?;
        let path = self.take(&[Effect::Capture])?[0].path.clone();
        if let Err(NotAdmitted { error, recorded }) = self.admit(1, None) {
            return Ok(Executed {
                outcome: Capture::Refused {
                    error,
                    cleanup: None,
                },
                recorded,
            });
        }
        let captured = movement::capture(&self.scope.root, &path, kind, dir.area(), decide);
        let recorded = capture_outcome(&captured);
        Ok(self.record(captured, vec![recorded]))
    }

    /// `capture`, admitted only if `precondition` holds in the admission
    /// transaction ([`Precondition`]), with `check` as the capture's
    /// operation-time authorization of the entry (`movement::capture_checked`):
    /// it receives the scope's root, the item's path and the entry's no-follow
    /// lookup once the capture's preliminary steps have succeeded, immediately
    /// before its stop decision and rename, and its refusal moves nothing.
    /// From admission the path and everything beneath it are protected, so no
    /// other operation's effect can change the entry between the check and
    /// the rename. `Checked::Absent` reports that the capture's own lookup
    /// established that nothing is at the path: nothing was moved, so it is
    /// recorded `not_applied`, but, unlike a refusal, it keeps its admitted
    /// protection. That records-only removal is a member of the operation's
    /// next registration round (`persistence::registration`), so the path
    /// stays protected until the removal's records are registered, or the
    /// round is closed, and the operation's settlement releases it.
    pub fn capture_if<'a>(
        &mut self,
        dir: &'a OperationDir<'_>,
        kind: EntryKind,
        precondition: Option<Precondition<'_>>,
        check: impl FnOnce(&ContainedRoot, &str, &Stat) -> Result<(), FsError>,
        decide: impl FnOnce() -> Flow,
    ) -> Result<Executed<Checked<'a>>, DurableError> {
        self.check_dir(dir)?;
        let path = self.take(&[Effect::Capture])?[0].path.clone();
        if let Err(NotAdmitted { error, recorded }) = self.admit(1, precondition) {
            return Ok(Executed {
                outcome: Checked::Capture(Capture::Refused {
                    error,
                    cleanup: None,
                }),
                recorded,
            });
        }
        let scope = self.scope;
        let checked = movement::capture_checked(
            &scope.root,
            &path,
            kind,
            dir.area(),
            |found| check(&scope.root, &path, found),
            decide,
        );
        let recorded = checked_outcome(&checked);
        Ok(self.record(checked, vec![recorded]))
    }

    /// Replaces the regular file at the path of the next two items, a
    /// capture and its replacement, with the completed `stage` of
    /// `candidate` (`replacement::replace`). `candidate` is a workspace of
    /// the area of `dir`, which also holds the retention slot.
    ///
    /// The candidate is retained from the start, as the shared replacement
    /// retains it, so no outcome removes it recursively, however the caller
    /// handles the result. A refusal before the shared replacement runs
    /// hands `candidate` and `stage` back, with nothing attempted, recorded
    /// or removed. If the destination's parent cannot be opened, the
    /// replacement is settled as the shared replacement settles its own
    /// refusals (`replacement::refuse`), so nothing else in the candidate
    /// workspace is removed.
    pub fn replace<'a>(
        &mut self,
        dir: &'a OperationDir<'_>,
        candidate: Workspace<'a>,
        stage: Stage,
        authority: Authority<'_>,
        decide: impl FnMut() -> Flow,
    ) -> Result<Executed<Replacement<'a>>, ReplaceRefused<'a>> {
        self.replace_if(dir, candidate, stage, authority, None, decide)
    }

    /// `replace`, its capture and replacement admitted as one group only if
    /// `precondition` holds in the admission transaction ([`Precondition`]):
    /// otherwise both items are recorded `not_applied`, nothing is captured,
    /// and the incumbent is neither read nor touched.
    pub fn replace_if<'a>(
        &mut self,
        dir: &'a OperationDir<'_>,
        candidate: Workspace<'a>,
        stage: Stage,
        authority: Authority<'_>,
        precondition: Option<Precondition<'_>>,
        decide: impl FnMut() -> Flow,
    ) -> Result<Executed<Replacement<'a>>, ReplaceRefused<'a>> {
        // Before any refusal can hand the candidate back: a refused
        // candidate may be another operation's or hold sibling stages, so
        // dropping it, or an error holding it, must never remove it
        // recursively.
        replacement::retain_candidate(&candidate);
        let checked = self.check_dir(dir).and_then(|()| {
            let path = self.take(&[Effect::Capture, Effect::Replace])?[0]
                .path
                .clone();
            if candidate.area_id() != dir.area().id() {
                return Err(self.refused(format_args!(
                    "the candidate {} is not a workspace of the operation's area",
                    candidate.name()
                )));
            }
            let kept = dir
                .locate(&candidate, &stage)
                .map_err(|why| self.refused(why))?;
            Ok((path, kept))
        });
        let (path, kept) = match checked {
            Ok(checked) => checked,
            Err(error) => {
                return Err(ReplaceRefused {
                    error,
                    candidate,
                    stage,
                });
            }
        };
        // The capture and its replacement are admitted as one group: the
        // path stays protected from the capture until the replacement's
        // outcome, its registration and any restoration are settled.
        if let Err(NotAdmitted { error, recorded }) = self.admit(2, precondition) {
            return Ok(Executed {
                outcome: replacement::refuse(candidate, stage, &authority, error),
                recorded,
            });
        }
        let (root, retention) = (&self.scope.root, dir.area());
        let (directory, name) = split(&path);
        let replaced = match open_directory(root, directory) {
            Ok(Some(opened)) => replacement::replace(
                candidate, stage, &opened, name, authority, retention, decide,
            ),
            Ok(None) => {
                replacement::replace(candidate, stage, root, name, authority, retention, decide)
            }
            Err(error) => replacement::refuse(candidate, stage, &authority, error),
        };
        let recorded = replacement_outcomes(&replaced, kept);
        Ok(self.record(replaced, recorded))
    }

    /// Executes `hops` beneath the operation's root
    /// (`movement::move_ordered`). They must be exactly the next items: one
    /// movement item per hop, with the hop's source and destination. A
    /// single Move or Rename is a plan of one hop.
    pub fn move_ordered(
        &mut self,
        hops: &[Hop],
        decide: impl FnMut() -> Flow,
    ) -> Result<Executed<Result<OrderedMoves, FsError>>, DurableError> {
        let items = self.take(&vec![Effect::Move; hops.len()])?;
        let mismatch = items.iter().zip(hops).position(|(item, hop)| {
            item.path != hop.destination || item.source_path.as_deref() != Some(hop.source.as_str())
        });
        if hops.is_empty() || mismatch.is_some() {
            return Err(DurableError::Refused(format!(
                "{}: the plan does not match the recorded movement items",
                self.id.as_str()
            )));
        }
        // One ordered plan, its intermediate names included, is admitted as
        // one group; a caller keeps independent movements apart by issuing
        // them as separate plans.
        if let Err(NotAdmitted { error, recorded }) = self.admit(hops.len(), None) {
            return Ok(Executed {
                outcome: Err(error),
                recorded,
            });
        }
        let moved = movement::move_ordered(&self.scope.root, hops, decide);
        let recorded = movement_outcomes(&moved, hops.len());
        Ok(self.record(moved, recorded))
    }

    /// Records every item still `planned` as never attempted, then fixes the
    /// first registration round of the eligible applied items and moves the
    /// operation to `registering`; with nothing eligible it moves to
    /// `attention` or `cleanup` instead ([`Finished::after_registration`]).
    /// All of that is one transaction, which contention only delays
    /// ([`settle`]); a replay after a lost confirmation reads what the
    /// committed transaction established. Refused once halted.
    pub fn finish(self) -> Result<Finished, DurableError> {
        if self.halted {
            return Err(DurableError::Refused(format!(
                "{}: an earlier outcome could not be recorded, so the operation is left to reconciliation",
                self.id.as_str()
            )));
        }
        let unattempted = self.next..self.items.len();
        let after = next_phase(self.items.iter().enumerate().map(|(index, item)| {
            let state = if index >= self.next {
                ItemState::NotApplied
            } else {
                item.state
            };
            (item.effect, item.path.as_str(), state)
        }));
        let id = &self.id;
        let registration = settle(self.store, &self.settler, |w| {
            record_completion(w, id, after, [unattempted.clone()])
        })?;
        Ok(Finished {
            phase: if registration.is_some() {
                Phase::Registering
            } else {
                after
            },
            registration,
            after_registration: after,
        })
    }
}

#[cfg(test)]
impl Executing<'_, '_> {
    /// Admits the next `count` items without issuing them, as a call
    /// interrupted right after its admission leaves its records.
    pub(crate) fn admit_next(&mut self, count: usize) {
        assert!(self.admit(count, None).is_ok(), "the next items are admitted");
    }

    /// The operation's store, to arrange what its next writes meet.
    pub(crate) fn store(&mut self) -> &mut Store {
        self.store
    }
}

pub struct Finished {
    pub phase: Phase,
    /// The registration round to request, if any applied item was eligible.
    /// Its delivery belongs to the job protocol.
    pub registration: Option<RegistrationRequest>,
    /// Where the operation goes once its rounds are committed: `attention`
    /// while an item is uncertain or a captured incumbent was not replaced,
    /// otherwise `cleanup`.
    pub after_registration: Phase,
}

/// `attention` if an item is uncertain or a capture is withheld from
/// registration because its replacement was not applied; otherwise
/// `cleanup`. `items` are the operation's items in order, as `(effect,
/// path, state)`; one pass compares each with the one before it, so the
/// facts are never collected.
fn next_phase<'p>(items: impl IntoIterator<Item = (Effect, &'p str, ItemState)>) -> Phase {
    let mut previous: Option<(Effect, &str, ItemState)> = None;
    for (effect, path, state) in items {
        let withheld = matches!(
            previous,
            Some((Effect::Capture, captured_path, ItemState::Applied))
                if effect == Effect::Replace && captured_path == path && state != ItemState::Applied
        );
        if withheld || state == ItemState::Uncertain {
            return Phase::Attention;
        }
        previous = Some((effect, path, state));
    }
    Phase::Cleanup
}

fn split(path: &str) -> (Option<&str>, &str) {
    match path.rsplit_once('/') {
        Some((directory, name)) => (Some(directory), name),
        None => (None, path),
    }
}

/// The item's parent directory beneath `root`, opened without following
/// links; `None` when it is the root itself.
fn open_directory(
    root: &ContainedRoot,
    directory: Option<&str>,
) -> Result<Option<ContainedRoot>, FsError> {
    directory
        .map(|directory| root.open_directory_nofollow(directory))
        .transpose()
}

fn bounded(mut text: String) -> String {
    if text.len() > MAX_DETAIL_BYTES {
        let mut end = MAX_DETAIL_BYTES - 3;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}

fn joined(parts: impl IntoIterator<Item = String>) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().collect();
    (!parts.is_empty()).then(|| bounded(parts.join("; ")))
}

/// A kept stage's location relative to the operation directory, and its
/// length. It always fits the item's `stage_name` column.
pub(crate) struct Kept {
    path: String,
    len: u64,
}

impl Kept {
    fn new(path: String, len: u64) -> Result<Kept, String> {
        if path.is_empty() || path.len() > MAX_STAGE_NAME_BYTES {
            return Err(format!(
                "the stage location {path:?} does not fit the record's {MAX_STAGE_NAME_BYTES} bytes"
            ));
        }
        Ok(Kept { path, len })
    }
}

/// An item outcome. It stays pending unless nothing happened to its paths
/// and it keeps no private data.
fn fact(
    state: ItemState,
    stage: Option<&Kept>,
    retained: Option<&Retained<'_>>,
    detail: Option<String>,
) -> ItemOutcome {
    let (stage_name, stage_length) = match stage {
        Some(kept) => (Some(kept.path.clone()), Some(kept.len)),
        None => (None, None),
    };
    let (retained_slot, retained_kind) = match retained {
        Some(retained) => {
            let location = retained.relative_path();
            let slot = location
                .split_once('/')
                .map_or(location.as_str(), |(slot, _)| slot);
            let kind = match retained.kind() {
                EntryKind::Directory => RetainedKind::Directory,
                _ => RetainedKind::File,
            };
            (Some(slot.to_owned()), Some(kind))
        }
        None => (None, None),
    };
    let pending = state != ItemState::NotApplied || stage_name.is_some() || retained_slot.is_some();
    ItemOutcome {
        state,
        stage_name,
        stage_length,
        retained_slot,
        retained_kind,
        pending,
        detail: detail.map(bounded),
    }
}

fn not_applied(detail: String) -> ItemOutcome {
    fact(ItemState::NotApplied, None, None, Some(detail))
}

fn residue(residue: &Option<FsError>) -> Option<String> {
    residue
        .as_ref()
        .map(|e| format!("completed; private residue: {e}"))
}

fn publication(published: &Result<Publication, Unpublished>, kept: Kept) -> ItemOutcome {
    match published {
        Ok(Publication::Published(published)) => {
            fact(ItemState::Applied, None, None, residue(&published.residue))
        }
        Ok(Publication::Stopped(_)) => not_applied("stopped before publication".to_owned()),
        // The workspace keeps the stage; the error names it.
        Err(Unpublished { error, stage: None }) => fact(
            ItemState::Uncertain,
            Some(&kept),
            None,
            Some(error.to_string()),
        ),
        Err(Unpublished { error, .. }) => not_applied(error.to_string()),
    }
}

fn copy_outcome(copied: &Result<Option<Published>, Uncopied>) -> ItemOutcome {
    match copied {
        Ok(Some(published)) => fact(ItemState::Applied, None, None, residue(&published.residue)),
        Ok(None) => not_applied("stopped before publication".to_owned()),
        // The copy's workspace is retained in the operation area, so the
        // kept stage's location fits by construction; an uncertain item
        // stays pending in any case.
        Err(Uncopied { error, kept }) if error.kind == FsErrorKind::Uncertain => {
            let kept = kept
                .as_ref()
                .and_then(|k| Kept::new(format!("{}/{}", k.workspace, k.stage), k.len).ok());
            fact(
                ItemState::Uncertain,
                kept.as_ref(),
                None,
                Some(error.to_string()),
            )
        }
        Err(Uncopied { error, .. }) => not_applied(error.to_string()),
    }
}

fn stopped_or(error: &Option<FsError>, stopped: &str) -> String {
    error
        .as_ref()
        .map_or_else(|| stopped.to_owned(), ToString::to_string)
}

fn cleanup_detail(cleanup: &Option<FsError>) -> Option<String> {
    cleanup.as_ref().map(|e| format!("cleanup: {e}"))
}

/// The recorded outcome of a checked capture: an absent entry moved nothing
/// but keeps its admitted protection (see [`Executing::capture_if`]).
fn checked_outcome(checked: &Checked<'_>) -> ItemOutcome {
    match checked {
        Checked::Capture(captured) => capture_outcome(captured),
        Checked::Absent { error, cleanup } => {
            let mut absent = not_applied(
                joined(
                    [Some(format!("absent: {error}")), cleanup_detail(cleanup)]
                        .into_iter()
                        .flatten(),
                )
                .unwrap_or_default(),
            );
            absent.pending = true;
            absent
        }
    }
}

fn capture_outcome(captured: &Capture<'_>) -> ItemOutcome {
    match captured {
        Capture::Captured(retained) => fact(ItemState::Applied, None, Some(retained), None),
        Capture::Uncertain { error, retained } => fact(
            ItemState::Uncertain,
            None,
            Some(retained),
            Some(error.to_string()),
        ),
        Capture::Refused { error, cleanup } => not_applied(
            joined(
                [Some(error.to_string()), cleanup_detail(cleanup)]
                    .into_iter()
                    .flatten(),
            )
            .unwrap_or_default(),
        ),
        Capture::Stopped { cleanup } => not_applied(
            joined(
                [
                    Some("stopped before the capture".to_owned()),
                    cleanup_detail(cleanup),
                ]
                .into_iter()
                .flatten(),
            )
            .unwrap_or_default(),
        ),
    }
}

/// The capture item and the replacement item of one `replace`.
fn replacement_outcomes(replaced: &Replacement<'_>, kept: Kept) -> Vec<ItemOutcome> {
    let no_incumbent = || not_applied("no incumbent was captured".to_owned());
    let captured = |incumbent: &Option<Retained<'_>>| match incumbent {
        Some(retained) => fact(ItemState::Applied, None, Some(retained), None),
        None => no_incumbent(),
    };
    let cleanup = |cleanup: &[FsError]| -> Vec<String> {
        cleanup.iter().map(|e| format!("cleanup: {e}")).collect()
    };
    match replaced {
        Replacement::Unchanged {
            phase,
            error,
            cleanup: residue,
        } => {
            let (capture, replace) = match phase {
                replacement::Phase::Capture => (
                    stopped_or(error, "stopped before the capture"),
                    NOT_ATTEMPTED.to_owned(),
                ),
                replacement::Phase::Publication => (
                    "no incumbent was captured".to_owned(),
                    stopped_or(error, "stopped before publication"),
                ),
            };
            let replace = joined([replace].into_iter().chain(cleanup(residue.as_slice())))
                .unwrap_or_default();
            vec![not_applied(capture), not_applied(replace)]
        }
        Replacement::Published {
            published,
            incumbent,
            cleanup: residue,
        } => {
            let detail = joined(
                published
                    .residue
                    .iter()
                    .map(|e| format!("completed; private residue: {e}"))
                    .chain(cleanup(residue.as_slice())),
            );
            vec![
                captured(incumbent),
                fact(ItemState::Applied, None, None, detail),
            ]
        }
        Replacement::CapturedUnpublished {
            error, incumbent, ..
        } => vec![
            fact(ItemState::Applied, None, Some(incumbent), None),
            fact(
                ItemState::NotApplied,
                Some(&kept),
                None,
                Some(stopped_or(
                    error,
                    "stopped after the incumbent was captured",
                )),
            ),
        ],
        Replacement::Uncertain {
            phase: replacement::Phase::Capture,
            error,
            incumbent,
            ..
        } => vec![
            match incumbent {
                Some(retained) => fact(
                    ItemState::Uncertain,
                    None,
                    Some(retained),
                    Some(error.to_string()),
                ),
                None => fact(ItemState::Uncertain, None, None, Some(error.to_string())),
            },
            fact(
                ItemState::NotApplied,
                Some(&kept),
                None,
                Some(format!("{NOT_ATTEMPTED}: the capture's outcome is unknown")),
            ),
        ],
        Replacement::Uncertain {
            phase: replacement::Phase::Publication,
            error,
            incumbent,
            ..
        } => vec![
            captured(incumbent),
            fact(
                ItemState::Uncertain,
                Some(&kept),
                None,
                Some(error.to_string()),
            ),
        ],
    }
}

/// The outcome storage of one physical call, reserved before the call is
/// issued (AR-01, WP2-R1 F5): one outcome per member the call can return,
/// each with its texts allocated at their full bounded capacity (a stage
/// location and a slot name within [`MAX_STAGE_NAME_BYTES`], a detail within
/// [`MAX_DETAIL_BYTES`]). Recording what the issued call returned only
/// writes into this storage ([`Reserved::capture`], [`Reserved::movement`],
/// [`Reserved::publication`], [`Reserved::replacement`]) and so allocates
/// nothing: the conversion of an outcome is never what fails after its
/// effect. What the shared filesystem call itself allocates while it settles
/// is not covered here. Reserving it is what a member's outcome reservation
/// ([`RECORDED_ITEM_BYTES`]) accounts for.
pub(crate) struct Reserved {
    outcomes: Vec<ItemOutcome>,
}

/// Writes text into a string within `limit` bytes, never past its existing
/// capacity, so it never reallocates; text past the limit is cut at a
/// character boundary and the cut marked, as [`bounded`] marks it, however
/// the text arrives in fragments: a fragment that no longer fits cuts back
/// what earlier fragments wrote where the marker would not fit beside it.
struct Within<'s> {
    text: &'s mut String,
    limit: usize,
    cut: bool,
}

impl<'s> Within<'s> {
    fn new(text: &'s mut String, limit: usize) -> Within<'s> {
        let limit = limit.min(text.capacity());
        Within { text, limit, cut: false }
    }
}

impl fmt::Write for Within<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        const CUT: &str = "...";
        if self.cut {
            return Err(fmt::Error);
        }
        if text.len() <= self.limit.saturating_sub(self.text.len()) {
            self.text.push_str(text);
            return Ok(());
        }
        // Everything up to the marker's room, then the marker, then nothing.
        let keep = self.limit.saturating_sub(CUT.len());
        if self.text.len() > keep {
            let mut end = keep;
            while !self.text.is_char_boundary(end) {
                end -= 1;
            }
            self.text.truncate(end);
        } else {
            let mut end = (keep - self.text.len()).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.text.push_str(&text[..end]);
        }
        if self.limit >= CUT.len() {
            self.text.push_str(CUT);
        }
        self.cut = true;
        Err(fmt::Error)
    }
}

/// Appends `text` to `buffer` within `limit` bytes and the capacity it
/// already has, never reallocating ([`Within`]): what a consumer that must
/// not allocate after an effect writes into storage it reserved before
/// (`crate::generated::cleanup`).
pub(crate) fn write_within(buffer: &mut String, limit: usize, text: fmt::Arguments<'_>) {
    use std::fmt::Write as _;
    let _ = Within::new(buffer, limit).write_fmt(text);
}

/// An empty text with room for `capacity` bytes, or `None` where that much
/// cannot be allocated: the caller reserves it before an effect, so a
/// failure there issues nothing.
pub(crate) fn reserved_text(capacity: usize) -> Option<String> {
    let mut text = String::new();
    text.try_reserve_exact(capacity).ok()?;
    Some(text)
}

/// One recorded outcome's storage as [`Reserved`] allocates it, every text
/// at its column's bounded capacity, or `None` where it cannot be
/// allocated.
pub(crate) fn reserved_outcome() -> Option<ItemOutcome> {
    Some(ItemOutcome {
        state: ItemState::NotApplied,
        stage_name: Some(reserved_text(MAX_STAGE_NAME_BYTES)?),
        stage_length: None,
        retained_slot: Some(reserved_text(MAX_STAGE_NAME_BYTES)?),
        retained_kind: None,
        pending: false,
        detail: Some(reserved_text(MAX_DETAIL_BYTES)?),
    })
}

/// The detail of a reserved outcome, written as [`joined`] joins its parts,
/// into the outcome's reserved storage ([`Within`]).
struct Parts<'w, 's> {
    within: &'w mut Within<'s>,
    any: bool,
}

impl Parts<'_, '_> {
    fn part(&mut self, part: fmt::Arguments<'_>) {
        use std::fmt::Write as _;
        if self.any {
            let _ = self.within.write_str("; ");
        }
        self.any = true;
        let _ = self.within.write_fmt(part);
    }

    /// `error`, or `stopped` without one ([`stopped_or`]).
    fn stopped_or(&mut self, error: &Option<FsError>, stopped: &str) {
        match error {
            Some(error) => self.part(format_args!("{error}")),
            None => self.part(format_args!("{stopped}")),
        }
    }

    /// The private data a call could not remove ([`cleanup_detail`]).
    fn cleanup(&mut self, cleanup: &[FsError]) {
        for error in cleanup {
            self.part(format_args!("cleanup: {error}"));
        }
    }
}

impl Reserved {
    pub(crate) fn new(members: usize) -> Reserved {
        let outcomes = (0..members)
            .map(|_| ItemOutcome {
                state: ItemState::NotApplied,
                stage_name: Some(String::with_capacity(MAX_STAGE_NAME_BYTES)),
                stage_length: None,
                retained_slot: Some(String::with_capacity(MAX_STAGE_NAME_BYTES)),
                retained_kind: None,
                pending: false,
                detail: Some(String::with_capacity(MAX_DETAIL_BYTES)),
            })
            .collect();
        Reserved { outcomes }
    }

    /// Fills the next outcome slot as [`fact`] would make it, writing its
    /// texts into their reserved storage: the kept `stage`'s location, the
    /// `retained` slot's name and the parts `detail` writes, none of them a
    /// detail if it writes nothing. Fields left unused are dropped, which
    /// frees and never allocates.
    fn fill(
        slot: &mut ItemOutcome,
        state: ItemState,
        stage: Option<&Kept>,
        retained: Option<&Retained<'_>>,
        detail: impl FnOnce(&mut Parts<'_, '_>),
    ) {
        use std::fmt::Write as _;
        slot.state = state;
        match stage {
            Some(kept) => {
                if let Some(text) = slot.stage_name.as_mut() {
                    // `Kept::new` checked that it fits.
                    let _ = Within::new(text, MAX_STAGE_NAME_BYTES).write_str(&kept.path);
                }
                slot.stage_length = Some(kept.len);
            }
            None => {
                slot.stage_name = None;
                slot.stage_length = None;
            }
        }
        match retained {
            Some(retained) => {
                if let Some(text) = slot.retained_slot.as_mut() {
                    let _ = Within::new(text, MAX_STAGE_NAME_BYTES).write_str(retained.slot_name());
                }
                slot.retained_kind = Some(match retained.kind() {
                    EntryKind::Directory => RetainedKind::Directory,
                    _ => RetainedKind::File,
                });
            }
            None => {
                slot.retained_slot = None;
                slot.retained_kind = None;
            }
        }
        let written = match slot.detail.as_mut() {
            Some(text) => {
                let mut within = Within::new(text, MAX_DETAIL_BYTES);
                let mut parts = Parts {
                    within: &mut within,
                    any: false,
                };
                detail(&mut parts);
                parts.any
            }
            None => false,
        };
        if !written {
            slot.detail = None;
        }
        slot.pending =
            state != ItemState::NotApplied || slot.stage_name.is_some() || slot.retained_slot.is_some();
    }

    /// The recorded outcome of a checked capture ([`checked_outcome`]) in the
    /// first reserved slot, the rest given back.
    pub(crate) fn capture(mut self, checked: &Checked<'_>) -> Vec<ItemOutcome> {
        self.outcomes.truncate(1);
        let Some(slot) = self.outcomes.first_mut() else {
            return self.outcomes;
        };
        match checked {
            Checked::Capture(Capture::Captured(retained)) => {
                Reserved::fill(slot, ItemState::Applied, None, Some(retained), |_| {});
            }
            Checked::Capture(Capture::Uncertain { error, retained }) => {
                Reserved::fill(slot, ItemState::Uncertain, None, Some(retained), |d| d.part(format_args!("{error}")));
            }
            // The texts of `capture_outcome` and `checked_outcome`.
            Checked::Capture(Capture::Stopped { cleanup }) => Reserved::fill(slot, ItemState::NotApplied, None, None, |d| {
                d.part(format_args!("stopped before the capture"));
                d.cleanup(cleanup.as_slice());
            }),
            Checked::Capture(Capture::Refused { error, cleanup }) => Reserved::fill(slot, ItemState::NotApplied, None, None, |d| {
                d.part(format_args!("{error}"));
                d.cleanup(cleanup.as_slice());
            }),
            Checked::Absent { error, cleanup } => {
                Reserved::fill(slot, ItemState::NotApplied, None, None, |d| {
                    d.part(format_args!("absent: {error}"));
                    d.cleanup(cleanup.as_slice());
                });
                // An absent entry keeps its admitted protection.
                slot.pending = true;
            }
        }
        self.outcomes
    }

    /// The recorded outcome of an exclusive directory creation
    /// (`filesystem::directory::create_exclusive`) in the first reserved
    /// slot: `applied` only for a directory its own `mkdir` created, which
    /// stays pending; a collision, refusal or stop before the `mkdir`
    /// `not_applied`, releasing nothing it never held; an outcome the call
    /// cannot know `uncertain`, pending.
    pub(crate) fn directory(mut self, created: &Exclusive) -> Vec<ItemOutcome> {
        self.outcomes.truncate(1);
        let Some(slot) = self.outcomes.first_mut() else {
            return self.outcomes;
        };
        match created {
            Exclusive::Created => Reserved::fill(slot, ItemState::Applied, None, None, |_| {}),
            Exclusive::Occupied(error) | Exclusive::Refused(error) => {
                Reserved::fill(slot, ItemState::NotApplied, None, None, |d| d.part(format_args!("{error}")));
            }
            Exclusive::Stopped => {
                Reserved::fill(slot, ItemState::NotApplied, None, None, |d| d.part(format_args!("{NOT_ATTEMPTED}")));
            }
            Exclusive::Uncertain(error) => {
                Reserved::fill(slot, ItemState::Uncertain, None, None, |d| d.part(format_args!("{error}")));
            }
        }
        self.outcomes
    }

    /// One outcome per hop of an ordered movement ([`movement_outcomes`]).
    pub(crate) fn movement(mut self, moved: &Result<OrderedMoves, FsError>, hops: usize) -> Vec<ItemOutcome> {
        self.outcomes.truncate(hops);
        let mut slots = self.outcomes.iter_mut();
        let not_attempted = |d: &mut Parts<'_, '_>| d.part(format_args!("{NOT_ATTEMPTED}"));
        match moved {
            Err(error) => {
                if let Some(slot) = slots.next() {
                    Reserved::fill(slot, ItemState::NotApplied, None, None, |d| d.part(format_args!("plan refused: {error}")));
                }
            }
            Ok(moved) => {
                for _ in &moved.completed {
                    if let Some(slot) = slots.next() {
                        Reserved::fill(slot, ItemState::Applied, None, None, |_| {});
                    }
                }
                if let Some(slot) = slots.next() {
                    match &moved.ending {
                        Ending::Complete => Reserved::fill(slot, ItemState::NotApplied, None, None, not_attempted),
                        Ending::Stopped => Reserved::fill(slot, ItemState::NotApplied, None, None, |d| {
                            d.part(format_args!("stopped before this hop"));
                        }),
                        Ending::Failed(error) if error.kind == FsErrorKind::Uncertain => {
                            Reserved::fill(slot, ItemState::Uncertain, None, None, |d| d.part(format_args!("{error}")));
                        }
                        Ending::Failed(error) => {
                            Reserved::fill(slot, ItemState::NotApplied, None, None, |d| d.part(format_args!("{error}")));
                        }
                    }
                }
            }
        }
        for slot in slots {
            Reserved::fill(slot, ItemState::NotApplied, None, None, not_attempted);
        }
        self.outcomes
    }

    /// The recorded outcome of a publication ([`publication`]) in the first
    /// reserved slot, the rest given back; an uncertain one records where
    /// its stage was kept (`kept`).
    pub(crate) fn publication(mut self, published: &Result<Publication, Unpublished>, kept: &Kept) -> Vec<ItemOutcome> {
        self.outcomes.truncate(1);
        let Some(slot) = self.outcomes.first_mut() else {
            return self.outcomes;
        };
        match published {
            Ok(Publication::Published(published)) => Reserved::fill(slot, ItemState::Applied, None, None, |d| {
                if let Some(residue) = &published.residue {
                    d.part(format_args!("completed; private residue: {residue}"));
                }
            }),
            Ok(Publication::Stopped(_)) => Reserved::fill(slot, ItemState::NotApplied, None, None, |d| {
                d.part(format_args!("stopped before publication"));
            }),
            Err(Unpublished { error, stage: None }) => {
                Reserved::fill(slot, ItemState::Uncertain, Some(kept), None, |d| d.part(format_args!("{error}")));
            }
            Err(Unpublished { error, .. }) => {
                Reserved::fill(slot, ItemState::NotApplied, None, None, |d| d.part(format_args!("{error}")));
            }
        }
        self.outcomes
    }

    /// The capture item and the replacement item of one replacement
    /// ([`replacement_outcomes`]) in the first two reserved slots.
    pub(crate) fn replacement(mut self, replaced: &Replacement<'_>, kept: &Kept) -> Vec<ItemOutcome> {
        self.outcomes.truncate(2);
        let [capture, replace] = self.outcomes.as_mut_slice() else {
            return self.outcomes;
        };
        let no_incumbent = |d: &mut Parts<'_, '_>| d.part(format_args!("no incumbent was captured"));
        let captured = |slot: &mut ItemOutcome, incumbent: &Option<Retained<'_>>| match incumbent {
            Some(retained) => Reserved::fill(slot, ItemState::Applied, None, Some(retained), |_| {}),
            None => Reserved::fill(slot, ItemState::NotApplied, None, None, no_incumbent),
        };
        match replaced {
            Replacement::Unchanged { phase, error, cleanup } => match phase {
                replacement::Phase::Capture => {
                    Reserved::fill(capture, ItemState::NotApplied, None, None, |d| {
                        d.stopped_or(error, "stopped before the capture");
                    });
                    Reserved::fill(replace, ItemState::NotApplied, None, None, |d| {
                        d.part(format_args!("{NOT_ATTEMPTED}"));
                        d.cleanup(cleanup);
                    });
                }
                replacement::Phase::Publication => {
                    Reserved::fill(capture, ItemState::NotApplied, None, None, no_incumbent);
                    Reserved::fill(replace, ItemState::NotApplied, None, None, |d| {
                        d.stopped_or(error, "stopped before publication");
                        d.cleanup(cleanup);
                    });
                }
            },
            Replacement::Published { published, incumbent, cleanup } => {
                captured(capture, incumbent);
                Reserved::fill(replace, ItemState::Applied, None, None, |d| {
                    if let Some(residue) = &published.residue {
                        d.part(format_args!("completed; private residue: {residue}"));
                    }
                    d.cleanup(cleanup);
                });
            }
            Replacement::CapturedUnpublished { error, incumbent, .. } => {
                Reserved::fill(capture, ItemState::Applied, None, Some(incumbent), |_| {});
                Reserved::fill(replace, ItemState::NotApplied, Some(kept), None, |d| {
                    d.stopped_or(error, "stopped after the incumbent was captured");
                });
            }
            Replacement::Uncertain {
                phase: replacement::Phase::Capture,
                error,
                incumbent,
                ..
            } => {
                Reserved::fill(capture, ItemState::Uncertain, None, incumbent.as_ref(), |d| {
                    d.part(format_args!("{error}"));
                });
                Reserved::fill(replace, ItemState::NotApplied, Some(kept), None, |d| {
                    d.part(format_args!("{NOT_ATTEMPTED}: the capture's outcome is unknown"));
                });
            }
            Replacement::Uncertain {
                phase: replacement::Phase::Publication,
                error,
                incumbent,
                ..
            } => {
                captured(capture, incumbent);
                Reserved::fill(replace, ItemState::Uncertain, Some(kept), None, |d| d.part(format_args!("{error}")));
            }
        }
        self.outcomes
    }
}

/// One outcome per hop of an ordered movement.
fn movement_outcomes(moved: &Result<OrderedMoves, FsError>, hops: usize) -> Vec<ItemOutcome> {
    let mut outcomes = Vec::with_capacity(hops);
    match moved {
        Err(error) => outcomes.push(not_applied(format!("plan refused: {error}"))),
        Ok(moved) => {
            outcomes.extend(
                moved
                    .completed
                    .iter()
                    .map(|_| fact(ItemState::Applied, None, None, None)),
            );
            match &moved.ending {
                Ending::Complete => {}
                Ending::Stopped => outcomes.push(not_applied("stopped before this hop".to_owned())),
                Ending::Failed(error) if error.kind == FsErrorKind::Uncertain => {
                    outcomes.push(fact(
                        ItemState::Uncertain,
                        None,
                        None,
                        Some(error.to_string()),
                    ));
                }
                Ending::Failed(error) => outcomes.push(not_applied(error.to_string())),
            }
        }
    }
    while outcomes.len() < hops {
        outcomes.push(not_applied(NOT_ATTEMPTED.to_owned()));
    }
    outcomes
}

/// What the records establish about an item, as of an interruption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Planned and, by the execution order, never attempted.
    NotAttempted,
    /// Planned, but part of the shared call that may have been in flight:
    /// any of its mutations may have been issued, with unknown outcome.
    PossiblyIssued,
    Applied,
    NotApplied,
    Uncertain,
}

/// Classifies the items of an operation in `phase` from the records alone.
///
/// Only an `executing` operation can have been interrupted inside a call.
/// Its first planned item, and the planned items the same shared call
/// executes with it, may have been issued: the replacement of a capture, and
/// conservatively every consecutive movement hop after a movement, since one
/// ordered plan executes many hops in one call and records them only when it
/// returns. A completed hop that was not recorded is therefore never treated
/// as completed or as unstarted.
///
/// A call's items are admitted together, becoming pending, before it is
/// issued, so a planned item that is not pending was never admitted and is
/// never taken as possibly issued, wherever it is in the plan. A record
/// written before admission existed has every planned item pending, so it
/// keeps the conservative classification by execution order alone: its
/// first planned call stays possibly issued.
///
/// Recovery classifies item by item ([`Classifier`]); this whole-list form
/// states the rule for the records' tests.
#[cfg(test)]
pub fn statuses(phase: Phase, items: &[ItemRecord]) -> Vec<Status> {
    let mut classifier = Classifier::new(phase);
    items.iter().map(|item| classifier.next(item)).collect()
}

/// [`statuses`] one item at a time, in ordinal order, holding only the
/// first planned call's lead: what a reading that walks an operation's items
/// rather than holding them all classifies them with (D2-READ01).
pub(crate) struct Classifier {
    phase: Phase,
    /// Whether the first planned item was met.
    met: bool,
    /// The first planned call's lead effect and path, while later items may
    /// still belong to that call.
    lead: Option<(Effect, String)>,
    in_flight: usize,
}

impl Classifier {
    pub(crate) fn new(phase: Phase) -> Classifier {
        Classifier {
            phase,
            met: false,
            lead: None,
            in_flight: 0,
        }
    }

    /// The status of `item`, the next item in ordinal order.
    pub(crate) fn next(&mut self, item: &ItemRecord) -> Status {
        let settled = match item.state {
            ItemState::Planned => None,
            ItemState::Applied => Some(Status::Applied),
            ItemState::NotApplied => Some(Status::NotApplied),
            ItemState::Uncertain => Some(Status::Uncertain),
        };
        if let Some(status) = settled {
            // Any item after the lead that is not of its call ends it.
            self.lead = None;
            return status;
        }
        if !self.met {
            self.met = true;
            if self.phase == Phase::Executing && item.pending {
                self.lead = Some((item.effect, item.path.clone()));
                self.in_flight = 1;
                return Status::PossiblyIssued;
            }
            return Status::NotAttempted;
        }
        let same_call = self.lead.as_ref().is_some_and(|(effect, path)| {
            item.pending
                && match effect {
                    Effect::Capture => self.in_flight == 1 && item.effect == Effect::Replace && item.path == *path,
                    Effect::Move => item.effect == Effect::Move,
                    _ => false,
                }
        });
        if same_call {
            self.in_flight += 1;
            return Status::PossiblyIssued;
        }
        self.lead = None;
        Status::NotAttempted
    }
}

/// The admission of a recovery restoration of `path` for operation `id`
/// under `scope` ([`admission`]): the conflict if a pending effect of
/// another unsettled operation of the scope is incompatible with creating
/// that entry. It is read in the caller's transaction `w`, which also
/// records the protection the restoration holds while it is issued, so no
/// other admission can grant a contradictory effect in between.
pub(crate) fn restoration_conflict(
    w: &Write<'_>,
    scope: &Scope,
    id: &OperationId,
    path: &str,
) -> Result<Option<Conflict>, PersistenceError> {
    admission::conflict(w, scope, id, &[(Mutation::Create, path)])
}

/// Reopens, after a restart, the private directory of `record` in the native
/// workspace area of `scope`, as `prepare` opened it. `scope` must grant the
/// project and root label the record names; otherwise a directory of the
/// same name in its area is not the operation's, and nothing is opened.
///
/// Only a record that `Prepared::begin` advanced establishes that this
/// operation created its directory: `executing`, `registering`, `cleanup`
/// or `attention`. A `preparing` record names only where the directory
/// would be: its creation may have failed, been refused because the name
/// was taken, or had an unknown outcome. A record settled `not_prepared`
/// never attempted the directory, so whatever has its name is not the
/// operation's, and no settled record authorizes further private work. A
/// record of another database generation is the recovery pass's to
/// classify.
pub fn reopen_operation<'a>(
    scope: &'a Scope,
    generation: &str,
    record: &OperationRecord,
    workspace_bytes: u64,
) -> Result<OperationDir<'a>, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", record.id.as_str()));
    if record.origin != Origin::Native {
        return Err(refused("an adopted legacy record has no native workspace"));
    }
    match record.phase {
        Phase::Executing | Phase::Registering | Phase::Cleanup | Phase::Attention => {}
        Phase::Preparing => {
            return Err(refused(
                "a preparing record does not establish its directory",
            ));
        }
        Phase::Settled if record.outcome.as_deref() == Some(NOT_PREPARED) => {
            return Err(refused(
                "its directory was never prepared, so nothing under its name is its own",
            ));
        }
        Phase::Settled => return Err(refused("a settled operation authorizes no private work")),
    }
    if record.generation != generation {
        return Err(DurableError::Refused(format!(
            "{}: the record belongs to another database generation",
            record.id.as_str()
        )));
    }
    if !scope.records(record) {
        return Err(refused("the record names another project or root scope"));
    }
    if record.private_dir != private_dir(&record.id) {
        return Err(refused("the record names an unexpected private directory"));
    }
    scope
        .native
        .reopen_recorded(&record.private_dir)
        .and_then(|workspace| {
            OperationDir::bind(record.id.clone(), scope, workspace, workspace_bytes, false)
        })
        .map_err(DurableError::Filesystem)
}

pub(crate) fn marker_text(generation: &str, id: &OperationId) -> String {
    format!("{MARKER_PREFIX}{generation} {}\n", id.as_str())
}

/// Creates the operation marker exclusively in the new operation directory
/// and flushes it and the directory's entry for it, so that staged data a
/// crash keeps is never found without it where the storage flushes.
fn write_marker(workspace: &Workspace<'_>, text: &str) -> Result<(), FsError> {
    use std::io::Write as _;

    let what = format!("create {OPERATION_MARKER} in {}", workspace.name());
    let mut file = workspace
        .dir()
        .open_with(
            OPERATION_MARKER,
            cap_std::fs::OpenOptions::new().write(true).create_new(true),
        )
        .map_err(|e| classify(&what, e))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| flush_directory(workspace.dir()))
        .map_err(|e| classify(&what, e))
}

/// Whether the operation marker is the only entry of `workspace`. Anything
/// unreadable counts as another entry.
fn only_marker(workspace: &Workspace<'_>) -> bool {
    let Ok(dir) = workspace.dir().try_clone() else {
        return false;
    };
    let root = ContainedRoot::from_dir(dir);
    let Ok(entries) = root.entries() else {
        return false;
    };
    let mut marker = false;
    for entry in entries {
        match entry {
            Ok(entry) if entry.name() == OPERATION_MARKER => marker = true,
            _ => return false,
        }
    }
    marker
}

/// Whether the marker in `workspace` binds it to the operation of `text`.
enum Binding {
    Bound,
    Unbound,
    Unavailable(FsError),
}

/// Reads the operation marker without following a link or blocking on a
/// special file; content longer than a marker's is never read whole.
fn binding(workspace: &Workspace<'_>, text: &str) -> Binding {
    use std::io::Read as _;
    use rustix::fs::{Mode, OFlags};

    let what = format!("read {OPERATION_MARKER} of {}", workspace.name());
    let opened = rustix::fs::openat(
        workspace.dir(),
        OPERATION_MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| classify(&what, e.into()));
    let file = match opened {
        Ok(fd) => std::fs::File::from(fd),
        Err(error) if error.kind == FsErrorKind::Unavailable => return Binding::Unavailable(error),
        // Missing, a link or anything else that cannot be opened as the
        // marker establishes no binding.
        Err(_) => return Binding::Unbound,
    };
    let mut bytes = Vec::with_capacity(text.len() + 1);
    let read = file
        .metadata()
        .and_then(|metadata| {
            if metadata.is_file() {
                (&file).take(text.len() as u64 + 1).read_to_end(&mut bytes)
            } else {
                Ok(0)
            }
        })
        .map_err(|e| classify(&what, e));
    match read {
        Ok(_) if bytes == text.as_bytes() => Binding::Bound,
        Ok(_) => Binding::Unbound,
        Err(error) if error.kind == FsErrorKind::Unavailable => Binding::Unavailable(error),
        Err(_) => Binding::Unbound,
    }
}

/// What [`clear_preparation`] did with an interrupted preparation's existing
/// private directory.
pub(crate) enum Cleared {
    /// The directory, and whatever this operation had staged in it, is
    /// removed.
    Removed,
    /// It holds data, and nothing binds it to this operation: it was left
    /// exactly as it is.
    Unbound,
    /// A stop was decided before the next removal; what is left stays bound.
    Stopped,
    /// Storage did not answer or a removal failed; what is left stays, and
    /// stays bound while its marker does.
    Failed(FsError),
}

/// Clears `workspace`, the reopened private directory of `record`, an
/// operation of this generation still in `preparing` that records no item.
/// Such an operation can have changed nothing public: `Prepared::begin`
/// records its items and leaves `preparing` in one transaction, and only an
/// `Executing` operation issues a public mutation or a capture.
///
/// An empty directory is removed: nothing can be lost. One that holds data
/// is removed only if its marker binds it to this record
/// ([`OPERATION_MARKER`]): every entry but the marker goes first, each
/// directory through the guarded tree removal and each file through the
/// shared file removal, beneath the native workspace area, then the marker,
/// then the directory, so an interrupted clearing leaves what is left still
/// bound and a later pass clears it again. A directory without that binding,
/// such as another's under the recorded name, is never touched.
pub(crate) fn clear_preparation(
    scope: &Scope,
    record: &OperationRecord,
    workspace: Workspace<'_>,
    decide: &mut dyn FnMut() -> Flow,
) -> Cleared {
    let text = marker_text(&record.generation, &record.id);
    match binding(&workspace, &text) {
        Binding::Bound => {}
        Binding::Unavailable(error) => return Cleared::Failed(error),
        Binding::Unbound => {
            return match workspace.remove_empty() {
                Ok(()) => Cleared::Removed,
                Err(error) if error.kind == FsErrorKind::Changed => Cleared::Unbound,
                Err(error) => Cleared::Failed(error),
            };
        }
    }
    let area = match scope.native.root() {
        Ok(area) => area,
        Err(error) => return Cleared::Failed(error),
    };
    let contents = workspace
        .dir()
        .try_clone()
        .map_err(|e| classify(format_args!("open {}", workspace.name()), e))
        .and_then(|dir| {
            ContainedRoot::from_dir(dir)
                .entries()?
                .map(|entry| entry.map(|entry| (entry.name().to_owned(), entry.kind())))
                .collect::<Result<Vec<_>, _>>()
        });
    let contents = match contents {
        Ok(contents) => contents,
        Err(error) => return Cleared::Failed(error),
    };
    for (name, kind) in contents {
        if name == OPERATION_MARKER {
            continue;
        }
        let Some(name) = name.to_str() else {
            return Cleared::Failed(FsError::new(
                FsErrorKind::InvalidPath,
                format!("{}: an entry's name is not UTF-8", workspace.name()),
            ));
        };
        let path = format!("{}/{name}", workspace.name());
        let removed = match kind {
            EntryKind::Directory => removal::remove_tree(&area, &path, &mut *decide),
            _ => removal::remove_file(&area, &path, &mut *decide),
        };
        match removed.outcome {
            Outcome::Complete | Outcome::Absent(_) => {}
            Outcome::Stopped => return Cleared::Stopped,
            Outcome::Failed(error) => return Cleared::Failed(error),
        }
    }
    if decide() == Flow::Stop {
        return Cleared::Stopped;
    }
    match workspace.dir().remove_file(OPERATION_MARKER) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Cleared::Failed(classify(
                format_args!("remove {OPERATION_MARKER} of {}", workspace.name()),
                e,
            ));
        }
    }
    match workspace.remove_empty() {
        Ok(()) => Cleared::Removed,
        Err(error) => Cleared::Failed(error),
    }
}

/// Reattaches the retained entry that the capture `item` recorded, from its
/// slot in the area of `dir`, the reopened directory of the item's own
/// operation. It is settled only if the capture is recorded as applied; a
/// capture recorded as uncertain reattaches unsettled. Any other item names
/// no retained entry. What the slot now holds is not consulted.
pub fn reattach<'a>(
    dir: &'a OperationDir<'_>,
    item: &ItemRecord,
) -> Result<Retained<'a>, DurableError> {
    if item.operation_id != dir.id {
        return Err(DurableError::Refused(format!(
            "item {} of {} is not an item of {}",
            item.ordinal,
            item.operation_id.as_str(),
            dir.id.as_str()
        )));
    }
    let refused =
        |why: &str| DurableError::Refused(format!("item {} retains nothing: {why}", item.ordinal));
    if item.effect != Effect::Capture {
        return Err(refused("it is not a capture"));
    }
    let settled = match item.state {
        ItemState::Applied => true,
        ItemState::Uncertain => false,
        _ => return Err(refused("the capture did not take place")),
    };
    let (Some(slot), Some(kind)) = (&item.retained_slot, item.retained_kind) else {
        return Err(refused("no retention slot is recorded"));
    };
    let kind = match kind {
        RetainedKind::File => EntryKind::File,
        RetainedKind::Directory => EntryKind::Directory,
    };
    let slot = dir
        .area()
        .reopen_recorded(slot)
        .map_err(DurableError::Filesystem)?;
    Retained::reattach(slot, kind, &item.path, settled).map_err(DurableError::Filesystem)
}

#[cfg(test)]
mod tests;
