//! Durable physical effects: the shared filesystem operations executed under
//! the native operation records.
//!
//! **Order.** An operation is recorded in `preparing` before its private
//! directory exists (`prepare`), so an interrupted preparation names the only
//! place it could have created; the record alone never establishes that the
//! directory exists or is the operation's. Once its exclusive `mkdir`
//! succeeded, and before anything else is written there, `prepare` binds the
//! directory to the operation with a marker naming the record's generation
//! and identifier ([`OPERATION_MARKER`]): only that binding lets recovery
//! remove an interrupted preparation's private staging
//! ([`clear_preparation`]). Private staging needs no further records.
//! Before the first consequential public mutation the operation
//! records its complete intent, every item `planned` and pending, and enters
//! `executing` in the same transaction (`Prepared::begin`): only an
//! [`Executing`] operation can issue mutations, so a failed intent leaves the
//! public namespace untouched. Each shared filesystem call then executes the
//! next item or items in ordinal order, and its typed outcome is recorded
//! before anything else is issued. No transaction is held across a
//! filesystem call.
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
//! is issued, the `planned` items of an `executing` operation are the call
//! that was in flight, which may have reached any of its mutations, followed
//! by items never attempted ([`statuses`]). A failure to record an outcome
//! halts the operation in memory with its record unchanged, so the same
//! inference holds; nothing is compensated or issued again.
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

use std::fmt;

use crate::filesystem::movement::{self, Capture, Ending, Hop, OrderedMoves, Retained};
use crate::filesystem::publish::{self, Publication, Published, Uncopied, Unpublished};
use crate::filesystem::read::EntryKind;
use crate::filesystem::replacement::{self, Authority, Replacement};
use crate::filesystem::removal::{self, Outcome};
use crate::filesystem::workspace::{
    ContainedRoot, Flow, FsError, FsErrorKind, Stage, Workspace, WorkspaceArea, classify,
    flush_directory, generated_name_bytes,
};
use crate::persistence::records::{
    Effect, ItemOutcome, ItemRecord, ItemState, NewItem, NewOperation, OperationId,
    OperationRecord, Origin, Phase, RetainedKind,
};
use crate::persistence::registration::RegistrationRequest;
use crate::persistence::{PersistenceError, Store};

/// Prefix of the private workspaces allocated inside an operation directory.
const OPERATION_AREA_PREFIX: &str = "work";
/// The item columns' limits (`schema/effects.sql`).
const MAX_DETAIL_BYTES: usize = 1024;
const MAX_STAGE_NAME_BYTES: usize = 255;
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
pub struct Scope {
    project_id: Option<i64>,
    root_label: String,
    root: ContainedRoot,
    native: WorkspaceArea,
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
        }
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

/// Records the operation in `preparing` under `scope`, then creates its
/// private directory in the scope's native workspace area. The recorded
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
) -> Result<(Prepared<'s, 'a>, OperationDir<'a>), DurableError> {
    let name = private_dir(&spec.id);
    let marker = marker_text(store.generation(), &spec.id);
    store.write(|w| {
        w.insert_operation(&NewOperation {
            id: spec.id.clone(),
            label: spec.label,
            project_id: scope.project_id,
            root_label: scope.root_label.clone(),
            private_dir: name.clone(),
            registration_context: spec.registration_context,
        })
    })?;
    let created = scope.native.create_recorded(&name).and_then(|workspace| {
        write_marker(&workspace, &marker)?;
        OperationDir::bind(spec.id.clone(), scope, workspace, workspace_bytes)
    });
    match created {
        Ok(dir) => Ok((
            Prepared {
                store,
                scope,
                id: spec.id,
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

    /// Records the complete intent, every item `planned` and pending, and
    /// moves the operation to `executing`, in one transaction. A replacement
    /// is a `Replace` item immediately preceded by the `Capture` of the same
    /// path. If the transaction fails, the operation stays in `preparing`
    /// without items, and no `Executing` exists to issue a mutation.
    ///
    /// Every item is executed beneath the root of the scope the operation
    /// was prepared under, which its record names.
    pub fn begin(self, items: Vec<ItemSpec>) -> Result<Executing<'s, 'a>, DurableError> {
        check_intent(&items)?;
        let id = self.id;
        self.store.write(|w| {
            for (ordinal, item) in (0u32..).zip(&items) {
                w.insert_item(
                    &id,
                    &NewItem {
                        ordinal,
                        effect: item.effect,
                        path: item.path.clone(),
                        source_path: item.source_path.clone(),
                        registration_context: item.registration_context.clone(),
                    },
                )?;
            }
            w.advance(&id, Phase::Preparing, Phase::Executing)
        })?;
        Ok(Executing {
            store: self.store,
            scope: self.scope,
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
    items: Vec<Intended>,
    /// The first item not yet executed.
    next: usize,
    /// Set when an outcome could not be recorded: nothing further runs, so
    /// the unrecorded call stays the first planned one.
    halted: bool,
}

/// What a shared filesystem call did, and whether that was recorded.
pub struct Executed<T> {
    /// The shared operation's own typed result, returned whatever happened
    /// to the record: it may hold retained data or a stage.
    pub outcome: T,
    /// After a failure the record still shows the call's items as planned,
    /// the operation is halted, and the outcome is left to reconciliation; a
    /// persistence failure is not evidence about the filesystem.
    pub recorded: Result<(), PersistenceError>,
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

    fn record<T>(&mut self, outcome: T, outcomes: Vec<ItemOutcome>) -> Executed<T> {
        let start = self.next;
        let id = &self.id;
        let recorded = self.store.write(|w| {
            for (ordinal, item) in (start..).zip(&outcomes) {
                w.record_item(id, ordinal as u32, item)?;
            }
            Ok(())
        });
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
    /// (`Workspace::publish_unless_stopped`): `decide` is consulted after the
    /// destination lookup, which may block on a network filesystem, and
    /// immediately before the link attempt. A stop hands the stage back and
    /// records the item as not applied.
    pub fn publish_unless_stopped(
        &mut self,
        dir: &OperationDir<'_>,
        workspace: &Workspace<'_>,
        stage: Stage,
        decide: impl FnOnce() -> Flow,
    ) -> Result<Executed<Result<Publication, Unpublished>>, DurableError> {
        self.check_dir(dir)?;
        let path = self.take(&[Effect::Publish])?[0].path.clone();
        let kept = dir
            .locate(workspace, &stage)
            .map_err(|why| self.refused(why))?;
        let root = &self.scope.root;
        let (directory, name) = split(&path);
        let published = match open_directory(root, directory) {
            Ok(Some(opened)) => workspace.publish_unless_stopped(stage, &opened, name, decide),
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
        let captured = movement::capture(&self.scope.root, &path, kind, dir.area(), decide);
        let recorded = capture_outcome(&captured);
        Ok(self.record(captured, vec![recorded]))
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
        let moved = movement::move_ordered(&self.scope.root, hops, decide);
        let recorded = movement_outcomes(&moved, hops.len());
        Ok(self.record(moved, recorded))
    }

    /// Records every item still `planned` as never attempted, then fixes the
    /// first registration round of the eligible applied items and moves the
    /// operation to `registering`; with nothing eligible it moves to
    /// `attention` or `cleanup` instead ([`Finished::after_registration`]).
    /// All of that is one transaction. Refused once halted.
    pub fn finish(self) -> Result<Finished, DurableError> {
        if self.halted {
            return Err(DurableError::Refused(format!(
                "{}: an earlier outcome could not be recorded, so the operation is left to reconciliation",
                self.id.as_str()
            )));
        }
        let mut states: Vec<(Effect, &str, ItemState)> = self
            .items
            .iter()
            .map(|item| (item.effect, item.path.as_str(), item.state))
            .collect();
        let unattempted: Vec<usize> = (self.next..states.len()).collect();
        for &index in &unattempted {
            states[index].2 = ItemState::NotApplied;
        }
        let after = next_phase(&states);
        let id = &self.id;
        let registration = self.store.write(|w| {
            for &index in &unattempted {
                w.record_item(id, index as u32, &not_applied(NOT_ATTEMPTED.to_owned()))?;
            }
            let request = w.issue_registration(id)?;
            if request.is_none() {
                w.advance(id, Phase::Executing, after)?;
            }
            Ok(request)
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
/// `cleanup`.
fn next_phase(items: &[(Effect, &str, ItemState)]) -> Phase {
    let withheld = items.windows(2).any(|pair| {
        let [
            (capture, path, captured),
            (replace, replaced_path, replaced),
        ] = pair
        else {
            return false;
        };
        *capture == Effect::Capture
            && *captured == ItemState::Applied
            && *replace == Effect::Replace
            && path == replaced_path
            && *replaced != ItemState::Applied
    });
    let uncertain = items
        .iter()
        .any(|(_, _, state)| *state == ItemState::Uncertain);
    if withheld || uncertain {
        Phase::Attention
    } else {
        Phase::Cleanup
    }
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
struct Kept {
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
pub fn statuses(phase: Phase, items: &[ItemRecord]) -> Vec<Status> {
    let first = items
        .iter()
        .position(|item| item.state == ItemState::Planned);
    let mut in_flight = 0;
    if let (Phase::Executing, Some(first)) = (phase, first) {
        in_flight = 1;
        let lead = &items[first];
        for next in &items[first + 1..] {
            let same_call = next.state == ItemState::Planned
                && match lead.effect {
                    Effect::Capture => {
                        in_flight == 1 && next.effect == Effect::Replace && next.path == lead.path
                    }
                    Effect::Move => next.effect == Effect::Move,
                    _ => false,
                };
            if !same_call {
                break;
            }
            in_flight += 1;
        }
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item.state {
            ItemState::Planned
                if first.is_some_and(|first| (first..first + in_flight).contains(&index)) =>
            {
                Status::PossiblyIssued
            }
            ItemState::Planned => Status::NotAttempted,
            ItemState::Applied => Status::Applied,
            ItemState::NotApplied => Status::NotApplied,
            ItemState::Uncertain => Status::Uncertain,
        })
        .collect()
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
            OperationDir::bind(record.id.clone(), scope, workspace, workspace_bytes)
        })
        .map_err(DurableError::Filesystem)
}

fn marker_text(generation: &str, id: &OperationId) -> String {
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
