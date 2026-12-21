//! The recovery capability of the recovery qualification composition: what
//! the trusted Node.js composition may ask of native recovery over the
//! private protocol, and the recovery job that carries it out.
//!
//! **Authority.** The composition grants one projects root, one native
//! workspace area and one root label ([`Composition`]). The area is either a
//! separate directory or, in the production composition only, the reserved
//! workspace [`RESERVED_WORKSPACE`], the one direct child of the projects root
//! the composition may claim, and only while its ownership marker holds the
//! token the database holds; no project directory, and so no project scope,
//! restoration destination or scan, can name it. A request
//! names its project ([`Project`]) by identity, its directory beneath that
//! root (one plain path component) and whether it is archived, as the
//! application read them from its own project record; nothing a browser
//! supplies is authority. A request about an operation is refused unless the
//! record belongs to that project under the composition's root label; the
//! accepted recovery functions then decide everything else, and nothing here
//! decides eligibility on their behalf.
//!
//! **Records-only requests** never open project storage ([`Session`]). The
//! Recovery Details projection (`recovery_view`) and the obligations a legacy
//! Keep or "Accept current situation" would relinquish
//! (`recovery_obligations`) read the database, so the protocol thread only
//! validates them and hands them to the session's read service
//! (`crate::reads`), which answers them later on a read-only connection of
//! its own; the pages of a reconciliation request that a recovery job
//! retained (`recovery_result`) are answered at once from the engine.
//!
//! **Acknowledgement** is a database-only decision ([`Acknowledgement`]):
//! its job owns the operation, then the session's write owner attempts the
//! decision and its write in one transaction (`super::acknowledge_in`),
//! holding no execution worker while it waits. A committed attempt's decision
//! is the outcome, an attempt after one whose commit was uncertain recognizes
//! that commit from the records, and a request that did not commit reports
//! whether it certainly did not, may have, or was refused for its authority
//! ([`Outcome::Unsettled`]), never as a business refusal. Every other action
//! still runs as a synchronous body with its own connection.
//!
//! **Recovery jobs** ([`run`]) act on an operation only once they own it
//! (`crate::jobs::Ownership`): an action about one operation takes its
//! ownership before it reads the record it decides from, and a pass takes
//! each operation's in turn (`super::recover`). An operation another job
//! owns is answered at once with that job ([`Outcome::InProgress`]), never
//! waited for, and nothing else is refused. They are also still jobs of
//! their project, so the engine's project grant keeps every other job of the
//! project out for their whole duration. Each opens its own connection for the session's database
//! generation and closes it before it returns, so no connection is shared
//! between threads and every write stays generation-checked; no transaction
//! is held across storage or IPC. On an archived project every mutation, scan
//! and native recovery pass is refused here, at dispatch, whatever a
//! projection offered: its adopted legacy records are only observed, while
//! records-only decisions and acknowledgement stay available. The job retains
//! its [`Outcome`] and its terminal state follows it: a refusal fails the job
//! with the refusal retained, a stop that interrupted a pass cancels it with
//! what the pass did, and only what the records say is reported as settled.
//!
//! **Bounded confirmation.** The obligations of a legacy Keep or acceptance
//! are delivered in pages, each carrying the digest of the complete list as
//! derived at that moment. A confirmation names only that digest; the job
//! derives the list again and proceeds only while the digest still matches,
//! handing the accepted functions the list they themselves compare, so a
//! stale or changed list relinquishes nothing and no confirmation needs a
//! frame as large as its list. The digest binds a confirmation to the list
//! as this worker build derives it; it is not a security mechanism, because
//! only the trusted composition speaks this protocol.
//!
//! **Reconciliation.** The request of a plain reconciliation, "Accept current
//! files" or "Accept current situation" is retained held by its job, so
//! neither expiry nor eviction removes it during a long scan, and paged to
//! Node, which validates it against the records under its project lock and
//! scans. The request job hands its ownership of the operation to that held
//! request (`Ownership::hand_off`), so between the request and its
//! settlement no other decision about the operation can act, while every
//! other operation stays free. A settlement job then takes that ownership
//! over and settles exactly that retained request with the scan's coverage,
//! one code per requested path in request order, and
//! `legacy::settle_reconciled` validates it against the records once more.
//! Node releases the hold (`job_release`) once the request is settled or
//! abandoned, which ends the ownership it carried; an unreleased hold ends
//! with the session. A request with more
//! paths than one settlement frame carries is refused before anything is
//! scanned.
//!
//! **Registration.** A registration round is delivered by the job that owns
//! its operation ([`register`]): the job presents the round's
//! authority at its gate and waits, parked but holding its project grant and
//! the operation, for Node to attempt
//! the existing registration transaction, which writes the business rows and
//! the receipt atomically, and report how the attempt ended. The job then
//! settles the round from the persisted receipt alone, so a lost reply, a
//! failure reported after a commit or the end of the session during the wait
//! settles exactly what was committed, and only a definite refusal without a
//! receipt moves the operation to `attention`. A stop does not end the wait:
//! the attempt may be outstanding, so the job keeps its grants until it is
//! reported. "Check again" delivers every round its pass finds due, each at
//! most once per job, and passes again; the retry of a refused round makes it
//! due unchanged under its permit and then passes that operation alone, so
//! nothing physical is replayed to register again and no other operation of
//! the project is acted on. After a commit, the pass
//! disposes of retained originals only as the composition's disposal
//! authority covers them ([`Composition::with_dispositions`]).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use serde_json::{Map, Value, json};

use crate::durable::{DurableError, Scope};
use crate::filesystem::movement::DisposalMode;
use crate::filesystem::workspace::{
    ContainedRoot, Flow, InputFile, WorkspaceArea, classify, flush_directory, relative_path,
};
use crate::jobs::{
    Attempt, Authority, Class, Completion, Continuation, Decision as WriteDecision, Disposition,
    Engine, Execution,
    Identity, Need, Next, Ownership, OwnershipRefused, Refusal, Registration, RegistrationWait,
    Resource, Retained, UnknownJob, Wait, Work, WriteClass, WriteOutcome,
};
use crate::persistence::records::Write as Transaction;
use crate::persistence::records::{ItemRecord, OperationId, OperationRecord, Origin, Phase};
use crate::reads::Read;
use crate::persistence::generated::{Registered, Unregistered, registers_natively};
use crate::persistence::registration::{RegistrationRequest, RoundSettlement};
use crate::persistence::{Failure, PersistenceError, Store, is_workspace_token};

use super::legacy::{
    self, Access, Coverage, DisposalTarget, ProjectCoverage, ReconciliationRequest, Relinquished,
    Settlement,
};
use super::generated::{Checking, Disposing, Entries, Refusing, Retrying};
use super::projection::{self, Cursor};
use super::{Condition, Presence, Report};

/// Recovery only reopens recorded directories and never stages new data, so
/// the workspaces it binds may write nothing.
const RECOVERY_WORKSPACE_BYTES: u64 = 0;
const NATIVE_AREA_PREFIX: &str = "native";
/// What one records-only page may hold, as for the projection.
const PAGE_BUDGET: usize = projection::DEFAULT_BUDGET;
/// Requested paths one settlement frame can carry, one coverage code each,
/// with room for its envelope and a maximal escaped project directory.
pub const MAX_SETTLEMENT_PATHS: usize = 60_000;
const MAX_DIRECTORY_BYTES: usize = 255;
/// Request ids, job ids and project ids share JavaScript's exact range.
const MAX_INTEGER: u64 = (1 << 53) - 1;
/// Conditions a disposal result lists; the rest are counted.
const MAX_CONDITIONS: usize = 16;
const MAX_MESSAGE_BYTES: usize = 256;

const NOT_OWNED: &str = "the record does not belong to the requested project root";
const ARCHIVED_MUTATION: &str = "mutations are withheld while the project is archived";
const ARCHIVED_SCAN: &str = "scans are withheld while the project is archived";
const STALE: &str = "the obligations changed since they were presented; review them again";

/// The reserved native workspace: exactly one direct child of the projects
/// root. Project directories are named `<zero-padded id>-<slug>`
/// (`formatProjectDirName`, src/storage/project-storage.js), so no project
/// takes this name, and `Project::parse` refuses it in any letter case for
/// storage that ignores case.
pub const RESERVED_WORKSPACE: &str = ".creatorcrate-native";
/// The root label of project directories in the production composition.
pub const PRODUCTION_ROOT_LABEL: &str = "projects";
/// The managed Watermark root, the direct child of the projects root that
/// holds the global Watermark library (src/services/watermark-service.js).
pub const WATERMARK_ROOT: &str = "watermarks";
/// The ownership marker of the reserved workspace, a direct child of it that
/// holds the token the database holds under
/// [`crate::persistence::WORKSPACE_TOKEN_KEY`]. As the
/// project ownership marker (src/storage/project-ownership-marker.js) does for
/// a project, it witnesses which database owns the workspace as a whole; it
/// says nothing about any entry in it. Its leading dot keeps it apart from
/// every name `WorkspaceArea` gives a workspace or retention slot.
pub const WORKSPACE_MARKER: &str = ".creatorcrate-owner";
/// The marker is exactly this prefix, the token and one LF: 97 ASCII bytes.
/// The prefix differs from a project marker's, so neither is taken for the
/// other.
const MARKER_PREFIX: &str = "creatorcrate-native-workspace/1 ";
const MARKER_BYTES: usize = MARKER_PREFIX.len() + 64 + 1;

/// The disposal authority a composition holds, shared by its jobs.
type Disposals = Box<dyn Fn(&OperationRecord, &ItemRecord) -> Option<DisposalMode> + Send + Sync>;

/// What a recovery composition grants: the database and the generation the
/// session was started for, the projects root, the native workspace area on
/// the same storage, the root label of project directories and the disposal
/// authority of its business dispositions.
pub struct Composition {
    database: PathBuf,
    /// The generation the composition serves; a managed Restore replaces it
    /// when it installs a database (`crate::restore`).
    generation: std::sync::RwLock<String>,
    projects: ContainedRoot,
    native: Dir,
    native_location: PathBuf,
    root_label: String,
    dispositions: Disposals,
    /// The managed application database Backup authority over this
    /// composition's database (`crate::backup`), where the composition grants
    /// one: only the connected deployment does.
    backups: Option<Arc<crate::backup::Managed>>,
    /// The Restore authority over this composition's database
    /// (`crate::restore`), granted with the managed Backups.
    restoration: Option<Arc<crate::restore::Authority>>,
}

/// No business disposition: every retained original stays for an explicit
/// decision.
fn no_dispositions() -> Disposals {
    Box::new(|_, _| None)
}

impl Composition {
    /// Binds the projects root and a separate native workspace area: an
    /// existing directory that neither contains nor lies inside the projects
    /// root, so the area is never part of a project and no project is part of
    /// it. The reserved workspace is never granted here, under any path, link
    /// or letter case, only by [`Composition::open_production`].
    pub fn open(
        database: &Path,
        generation: &str,
        projects_root: &Path,
        native_root: &Path,
        root_label: &str,
    ) -> io::Result<Composition> {
        let invalid =
            |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
        if !valid_root_label(root_label) {
            return Err(invalid("the root label is not a recorded root label"));
        }
        let reserved = |path: &Path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(RESERVED_WORKSPACE))
        };
        let reserved_refusal = || {
            invalid("the reserved native workspace is granted only by the production composition")
        };
        if reserved(native_root) {
            return Err(reserved_refusal());
        }
        let projects = std::fs::canonicalize(projects_root)?;
        let native = std::fs::canonicalize(native_root)?;
        // A link of another name can resolve to the reserved workspace of a
        // projects root other than this one, which the containment check below
        // does not see, so the resolved target is refused by name as well.
        if reserved(&native) {
            return Err(reserved_refusal());
        }
        if projects.starts_with(&native) || native.starts_with(&projects) {
            return Err(invalid(
                "the projects root and the native workspace area must not contain each other",
            ));
        }
        Ok(Composition {
            database: database.to_owned(),
            generation: std::sync::RwLock::new(generation.to_owned()),
            projects: ContainedRoot::open_ambient(&projects)?,
            native: Dir::open_ambient_dir(&native, ambient_authority())?,
            native_location: native,
            root_label: root_label.to_owned(),
            dispositions: no_dispositions(),
            backups: None,
            restoration: None,
        })
    }

    /// The production composition over the database of `store`, at
    /// `database`, for the store's generation: the reserved workspace of
    /// `projects_root` under the production root label, granted only as the
    /// workspace that database is bound to ([`bound_workspace`]).
    pub fn open_production(
        store: &mut Store,
        database: &Path,
        projects_root: &Path,
    ) -> io::Result<Composition> {
        let (projects, projects_dir) = std::fs::canonicalize(projects_root)
            .and_then(|projects| {
                let dir = Dir::open_ambient_dir(&projects, ambient_authority())?;
                Ok((projects, dir))
            })
            .map_err(|e| {
                io::Error::new(e.kind(), format!("the projects root cannot be opened: {e}"))
            })?;
        let native = bound_workspace(store, &projects_dir)?;
        Ok(Composition {
            database: database.to_owned(),
            generation: std::sync::RwLock::new(store.generation().to_owned()),
            projects: ContainedRoot::from_dir(projects_dir),
            native,
            native_location: projects.join(RESERVED_WORKSPACE),
            root_label: PRODUCTION_ROOT_LABEL.to_owned(),
            dispositions: no_dispositions(),
            backups: None,
            restoration: None,
        })
    }

    /// Grants the composition's jobs the managed Backup authority `managed`
    /// over its database (`crate::backup`).
    pub fn with_backups(mut self, managed: crate::backup::Managed) -> Composition {
        self.backups = Some(Arc::new(managed));
        self
    }

    /// The managed Backup authority, if the composition grants one.
    pub(crate) fn backups(&self) -> Option<&Arc<crate::backup::Managed>> {
        self.backups.as_ref()
    }

    /// Grants the composition's Backup jobs the Restore authority
    /// `restoration` over its database (`crate::restore`).
    pub(crate) fn with_restoration(mut self, restoration: Arc<crate::restore::Authority>) -> Composition {
        self.restoration = Some(restoration);
        self
    }

    /// The Restore authority, if the composition grants one.
    pub(crate) fn restoration(&self) -> Option<&Arc<crate::restore::Authority>> {
        self.restoration.as_ref()
    }

    /// Serves `generation` from now on: only a managed Restore's verified
    /// installation, or its recovery of the original, sets it.
    pub(crate) fn set_generation(&self, generation: &str) {
        generation.clone_into(&mut self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner));
    }

    /// The reserved workspace, through the composition's own handle.
    pub(crate) fn workspace(&self) -> &Dir {
        &self.native
    }

    /// The token the reserved workspace's ownership marker holds, if it is
    /// an intact marker.
    pub(crate) fn workspace_marker(&self) -> io::Result<Option<String>> {
        Ok(match read_marker(&self.native)? {
            Marker::Token(token) => Some(token),
            Marker::Missing | Marker::Invalid(_) => None,
        })
    }

    /// The application database the composition was opened for.
    pub(crate) fn database(&self) -> &Path {
        &self.database
    }

    /// Gives the composition the disposal authority of its business
    /// dispositions ([`super::Dispositions`]): for an applied capture whose
    /// registration round has committed, the removal of the retained
    /// original that the operation's business disposition authorizes, if
    /// any. The recovery pass consults it only where its own rules already
    /// allow a disposal, so it can withhold a disposal but never widen one;
    /// a committed receipt alone authorizes nothing. Without it, every
    /// retained original stays for an explicit disposal.
    pub fn with_dispositions(
        mut self,
        dispositions: impl Fn(&OperationRecord, &ItemRecord) -> Option<DisposalMode>
        + Send
        + Sync
        + 'static,
    ) -> Composition {
        self.dispositions = Box::new(dispositions);
        self
    }

    /// The scope grant of `project`: its directory, opened beneath the
    /// projects root without following a link, and the native workspace
    /// area. Opening it is the only storage access a job makes before the
    /// recovery functions act.
    fn scope(&self, project: &Project) -> Result<Scope, String> {
        self.project_scope(project, RECOVERY_WORKSPACE_BYTES)
    }

    /// The same scope grant, for a processing job of `project` whose private
    /// workspaces may each stage `workspace_bytes`.
    pub(crate) fn project_scope(
        &self,
        project: &Project,
        workspace_bytes: u64,
    ) -> Result<Scope, String> {
        let root = self
            .projects
            .open_directory_nofollow(&project.directory)
            .map_err(|e| format!("the project directory cannot be opened: {e}"))?;
        let native = self
            .native
            .try_clone()
            .map_err(|e| format!("the native workspace area cannot be opened: {e}"))?;
        Ok(Scope::grant(
            Some(project.id),
            self.root_label.clone(),
            root,
            WorkspaceArea::new(
                native,
                self.native_location.clone(),
                NATIVE_AREA_PREFIX,
                workspace_bytes,
            ),
        )
        .with_directory(project.directory.clone()))
    }

    /// Opens the managed Watermark at `path`, relative to the managed
    /// Watermark root [`WATERMARK_ROOT`] beneath the projects root, for
    /// reading: a regular file reached without following a link at any
    /// component, as Scan discovers them. Nothing else of the projects root
    /// is named or opened, and nothing is created or changed.
    pub(crate) fn open_watermark(&self, path: &str) -> Result<InputFile, String> {
        relative_path(path).map_err(|e| format!("the Watermark path is refused: {e}"))?;
        self.projects
            .open_regular_file_nofollow(&format!("{WATERMARK_ROOT}/{path}"))
            .map_err(|e| format!("the managed Watermark cannot be opened: {e}"))
    }

    /// The database generation the composition serves: the one it was opened
    /// for, or the one a managed Restore adopted since (`set_generation`).
    pub(crate) fn generation(&self) -> String {
        self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The label of the projects root every project scope is granted under
    /// ([`Composition::project_scope`]).
    pub(crate) fn root_label(&self) -> &str {
        &self.root_label
    }

    /// How the storage of every project scope it grants compares names: the
    /// grant's own ([`Scope::grant`]), not established, so folded.
    pub(crate) fn names(&self) -> crate::durable::Names {
        crate::durable::Names::default()
    }

    /// A connection of the job's own, for the session's generation.
    pub(crate) fn store(&self) -> Result<Store, String> {
        Store::open_expecting(&self.database, &self.generation())
            .map_err(|e| format!("the native database cannot be opened: {e}"))
    }

    /// The composition's business dispositions, as the shared cleanup
    /// consults them (`generated::cleanup::Disposals`).
    pub(crate) fn disposals(self: &Arc<Self>) -> crate::generated::cleanup::Disposals {
        let composition = Arc::clone(self);
        Arc::new(move |record, item| (composition.dispositions)(record, item))
    }
}

/// Opens the reserved workspace of `projects` as the workspace the database
/// of `store` is bound to: its ownership marker must hold the token the
/// database holds. That is checked once, here; afterwards the composition's
/// handle, not the name, is the workspace, and an entry in it is reopened
/// only as a durable record names it (`WorkspaceArea::reopen_recorded`), so
/// the binding gives no entry of it any authority.
///
/// Only a database that holds no token binds, and only to a workspace that
/// is confirmed absent and that this call then creates ([`bind`]). Everything
/// else is refused without adopting, creating, replacing or changing anything:
/// an existing workspace the database is not bound to, even an empty one; a
/// marker that is missing, malformed or holds another token; a bound workspace
/// that is gone. Storage that cannot be inspected is reported as such, never
/// taken for absence. Re-binding is never done here: it belongs to an
/// explicitly authorized lifecycle such as a managed Restore.
fn bound_workspace(store: &mut Store, projects: &Dir) -> io::Result<Dir> {
    let token = match database_token(store)? {
        Some(token) => token,
        None => {
            bind(store, projects)?;
            database_token(store)?
                .ok_or_else(|| refused("the database holds no token after binding"))?
        }
    };
    let workspace = open_reserved(projects)?;
    match read_marker(&workspace)? {
        Marker::Token(found) if found == token => Ok(workspace),
        Marker::Token(_) => Err(refused(
            "its ownership marker holds the token of another database",
        )),
        Marker::Missing => Err(refused("it has no ownership marker")),
        Marker::Invalid(why) => Err(refused(format_args!("its ownership marker {why}"))),
    }
}

/// Binds the database to a new reserved workspace, in this order: confirm
/// the workspace is absent, persist a new token (refused if the database
/// holds one or has native operations that used a workspace), create the
/// workspace exclusively and flush the projects root's entry for it, then
/// create its marker exclusively and durably and flush the workspace's entry
/// for it. A storage failure at any step is reported and grants nothing.
/// SQLite and the filesystem share no transaction, so an interruption leaves
/// a persisted token with no workspace, an unmarked one, or one with an
/// incomplete marker. Every later start refuses that: nothing repairs,
/// re-binds or removes it, and nothing in it gains authority.
fn bind(store: &mut Store, projects: &Dir) -> io::Result<()> {
    use rustix::fs::{AtFlags, Mode};
    use rustix::io::Errno;

    match rustix::fs::statat(projects, RESERVED_WORKSPACE, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => {
            return Err(refused(
                "it exists, but the database holds no token; an existing workspace is never adopted, even an empty one",
            ));
        }
        Err(Errno::NOENT) => present(projects, "the projects root")?,
        Err(e) => {
            return Err(storage(format_args!("inspect {RESERVED_WORKSPACE}"), e.into()));
        }
    }
    let token = store.bind_workspace(PRODUCTION_ROOT_LABEL).map_err(|e| match e {
        PersistenceError::Conflict(detail) => {
            refused(format_args!("the database cannot be bound: {detail}"))
        }
        e => io::Error::other(format!(
            "the native workspace ownership token cannot be persisted: {e}"
        )),
    })?;
    let incomplete = |e: io::Error| {
        io::Error::new(
            e.kind(),
            format!(
                "the first binding of the reserved native workspace is incomplete, and later starts refuse it until it is resolved explicitly: {e}"
            ),
        )
    };
    match rustix::fs::mkdirat(projects, RESERVED_WORKSPACE, Mode::RWXU) {
        Ok(()) => {}
        Err(Errno::EXIST) => {
            return Err(incomplete(refused(
                "it appeared while the binding was made, and is not adopted",
            )));
        }
        Err(e) => {
            return Err(incomplete(storage(
                format_args!("create {RESERVED_WORKSPACE}"),
                e.into(),
            )));
        }
    }
    // A failed flush may leave entries that are complete in memory but not
    // on storage. Later starts grant the workspace only if the token and an
    // intact marker are both found, as for any other start.
    let unconfirmed = |e: io::Error| {
        io::Error::new(
            e.kind(),
            format!(
                "the first binding of the reserved native workspace was not confirmed durable, so no authority is granted; nothing repairs or re-binds it, and a later start grants it only if the persisted token and an intact marker are both found: {e}"
            ),
        )
    };
    sync_directory(projects, "the projects root").map_err(unconfirmed)?;
    let workspace = open_reserved(projects).map_err(incomplete)?;
    write_marker(&workspace, &token)
        .map_err(|e| incomplete(storage(format_args!("create {WORKSPACE_MARKER}"), e)))?;
    sync_directory(&workspace, RESERVED_WORKSPACE).map_err(unconfirmed)?;
    Ok(())
}

fn database_token(store: &Store) -> io::Result<Option<String>> {
    store.workspace_token().map_err(|e| {
        io::Error::other(format!(
            "the native workspace ownership token cannot be read: {e}"
        ))
    })
}

/// Opens the reserved workspace as a directory without following a link.
fn open_reserved(projects: &Dir) -> io::Result<Dir> {
    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;

    match rustix::fs::openat(
        projects,
        RESERVED_WORKSPACE,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Dir::from_std_file(fd.into())),
        Err(Errno::NOENT) => {
            present(projects, "the projects root")?;
            Err(refused(
                "it is missing although the database is bound to it, and a bound workspace is never recreated",
            ))
        }
        Err(e @ (Errno::LOOP | Errno::NOTDIR)) => Err(refused(format_args!(
            "it is not a directory that can be opened without following a link: {}",
            io::Error::from(e)
        ))),
        Err(e) => Err(storage(format_args!("open {RESERVED_WORKSPACE}"), e.into())),
    }
}

enum Marker {
    Token(String),
    Missing,
    Invalid(&'static str),
}

/// Reads the ownership marker without following a link or blocking on a
/// special file. Larger content than a marker's is never read whole.
fn read_marker(workspace: &Dir) -> io::Result<Marker> {
    use io::Read as _;
    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;

    let fd = match rustix::fs::openat(
        workspace,
        WORKSPACE_MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => {
            present(workspace, "the reserved native workspace")?;
            return Ok(Marker::Missing);
        }
        Err(Errno::LOOP) => return Ok(Marker::Invalid("is a symbolic link")),
        Err(e) => return Err(storage(format_args!("open {WORKSPACE_MARKER}"), e.into())),
    };
    let file = std::fs::File::from(fd);
    let what = format_args!("read {WORKSPACE_MARKER}");
    if !file.metadata().map_err(|e| storage(what, e))?.is_file() {
        return Ok(Marker::Invalid("is not a regular file"));
    }
    let mut bytes = Vec::with_capacity(MARKER_BYTES + 1);
    file.take(MARKER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| storage(what, e))?;
    Ok(parse_marker(&bytes).map_or(Marker::Invalid("is malformed"), |token| {
        Marker::Token(token.to_owned())
    }))
}

/// The application's project directory ownership marker: `creatorcrate-owner/1
/// <token>\n`, the token 64 lowercase hexadecimal digits
/// (`src/storage/project-ownership-marker.js`).
const PROJECT_MARKER_PREFIX: &str = "creatorcrate-owner/1 ";
const PROJECT_MARKER_BYTES: usize = PROJECT_MARKER_PREFIX.len() + 64 + 1;

/// The token of the ownership marker of `project`, a project directory
/// opened beneath the projects root (F5): `Ok(Err(why))` where it is
/// missing, a link, not a regular file or malformed, so it binds nothing.
/// Read through the opened directory, without following a link or blocking
/// on a special file, never more than a marker's bytes, in the application's
/// format ([`PROJECT_MARKER_PREFIX`]); no new format is made.
pub(crate) fn project_marker(project: &ContainedRoot) -> io::Result<Result<String, &'static str>> {
    use io::Read as _;
    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;

    let fd = match rustix::fs::openat(
        project.dir(),
        WORKSPACE_MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(Err("is missing")),
        Err(Errno::LOOP) => return Ok(Err("is a symbolic link")),
        Err(e) => return Err(e.into()),
    };
    let file = std::fs::File::from(fd);
    if !file.metadata()?.is_file() {
        return Ok(Err("is not a regular file"));
    }
    let mut bytes = [0u8; PROJECT_MARKER_BYTES + 1];
    let mut read = 0;
    let mut limited = file.take(PROJECT_MARKER_BYTES as u64 + 1);
    loop {
        match limited.read(&mut bytes[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        if read == bytes.len() {
            break;
        }
    }
    let token = bytes[..read]
        .strip_prefix(PROJECT_MARKER_PREFIX.as_bytes())
        .and_then(|rest| rest.strip_suffix(b"\n"))
        .filter(|token| token.len() == 64 && token.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)))
        .and_then(|token| std::str::from_utf8(token).ok());
    Ok(token.map(str::to_owned).ok_or("is malformed"))
}

fn parse_marker(bytes: &[u8]) -> Option<&str> {
    let token = bytes
        .strip_prefix(MARKER_PREFIX.as_bytes())?
        .strip_suffix(b"\n")?;
    let token = std::str::from_utf8(token).ok()?;
    is_workspace_token(token).then_some(token)
}

/// Creates the marker exclusively, so no existing entry of its name, a link
/// included, is followed or replaced, and flushes it before it is trusted.
fn write_marker(workspace: &Dir, token: &str) -> io::Result<()> {
    use io::Write as _;

    let mut file = workspace.open_with(
        WORKSPACE_MARKER,
        cap_std::fs::OpenOptions::new().write(true).create_new(true),
    )?;
    file.write_all(format!("{MARKER_PREFIX}{token}\n").as_bytes())?;
    file.sync_all()
}

/// Flushes the entries of `dir` ([`flush_directory`]). Storage without
/// directory flushing refusing the request is accepted, since a directory
/// entry a crash then loses leaves a binding that later starts refuse, never
/// authority. Every other failure, an I/O error included, is reported.
fn sync_directory(dir: &Dir, what: &str) -> io::Result<()> {
    flush_directory(dir).map_err(|e| storage(format_args!("flush {what}"), e))
}

/// Confirms that `dir` still exists and its storage answers, so that a name
/// missing beneath it is confirmed absence rather than unavailable storage.
fn present(dir: &Dir, what: &str) -> io::Result<()> {
    let dir = dir
        .try_clone()
        .map_err(|e| storage(format_args!("observe {what}"), e))?;
    ContainedRoot::from_dir(dir)
        .check_present()
        .map_err(|e| io::Error::other(format!("{what} cannot be relied on: {e}")))
}

/// Storage that cannot be inspected or changed: reported as it is.
fn storage(what: impl std::fmt::Display, error: io::Error) -> io::Error {
    let kind = error.kind();
    io::Error::new(
        kind,
        format!(
            "the native workspace ownership cannot be established: {}",
            classify(what, error)
        ),
    )
}

/// The workspace is not one this database owns.
fn refused(detail: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!(
        "the reserved native workspace {RESERVED_WORKSPACE} is refused: {detail}"
    ))
}

/// As `native_operations.root_label` admits it.
fn valid_root_label(label: &str) -> bool {
    let mut bytes = label.bytes();
    label.len() <= 64
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// The project a request concerns, as the trusted composition read it from
/// the project record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: i64,
    /// One plain path component beneath the projects root.
    pub directory: String,
    pub archived: bool,
}

impl Project {
    /// What [`Project::parse`] reads of the `scope` object.
    pub(crate) const SHAPE: crate::specification::json::Shape = {
        use crate::specification::json::Shape;
        Shape::Object(&[("project_id", Shape::Leaf), ("directory", Shape::Leaf), ("archived", Shape::Leaf)])
    };

    /// Parses the `scope` object a request or a specification names.
    pub(crate) fn parse(value: Option<&Value>) -> Result<Project, String> {
        let malformed = || {
            "\"scope\" must be { \"project_id\": a positive integer, \"directory\": one plain path component, \"archived\": a boolean }"
                .to_owned()
        };
        let scope = value.and_then(Value::as_object).ok_or_else(malformed)?;
        let id = scope
            .get("project_id")
            .and_then(Value::as_u64)
            .filter(|id| (1..=MAX_INTEGER).contains(id))
            .ok_or_else(malformed)?;
        let directory = scope
            .get("directory")
            .and_then(Value::as_str)
            .ok_or_else(malformed)?;
        let archived = scope
            .get("archived")
            .and_then(Value::as_bool)
            .ok_or_else(malformed)?;
        if !plain_component(directory) {
            return Err(format!(
                "the project directory {:?} is not one plain path component",
                crate::specification::shown(directory)
            ));
        }
        if directory.eq_ignore_ascii_case(RESERVED_WORKSPACE) {
            return Err(format!(
                "{directory:?} is the reserved native workspace, not a project directory"
            ));
        }
        Ok(Project {
            id: id as i64,
            directory: directory.to_owned(),
            archived,
        })
    }

    fn access(&self) -> Access {
        Access {
            archived: self.archived,
        }
    }

    /// The engine's project grant key: the project's identity, so no other
    /// spelling of a project can run beside its recovery.
    pub fn grant(&self) -> String {
        self.id.to_string()
    }
}

/// One component that names an entry of its parent: never empty, `.`, `..`
/// or a separator, and within a file name's length.
fn plain_component(name: &str) -> bool {
    name.len() <= MAX_DIRECTORY_BYTES
        && !name.contains(['/', '\\', '\0'])
        && relative_path(name).is_ok_and(|path| {
            let mut components = path.components();
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
        })
}

/// A validated recovery job: its project and what it is to do.
pub struct Request {
    project: Project,
    action: Action,
}

enum Action {
    /// "Check again": the native pass (not while archived), with the
    /// delivery of the registration rounds it finds due, and the legacy pass
    /// (observation only while archived).
    Check,
    /// The retry of a definitively refused registration round, followed by
    /// the native pass of that operation alone, which delivers it.
    RetryRegistration {
        id: OperationId,
    },
    /// A legacy Keep names the digest of the obligations it relinquishes.
    Keep {
        id: OperationId,
        obligations: Option<String>,
    },
    Acknowledge {
        id: OperationId,
    },
    /// A native disposal names its mode, a legacy one the copy it confirms.
    Dispose {
        id: OperationId,
        ordinal: u32,
        mode: Option<DisposalMode>,
        copy: Option<(String, String)>,
    },
    /// The scan request of a plain reconciliation, or of "Accept current
    /// files" when `accept_files`: the records say which it is, and this
    /// only refuses the other.
    Reconcile {
        id: OperationId,
        accept_files: bool,
    },
    AcceptSituation {
        id: OperationId,
        obligations: String,
    },
    Settle {
        /// The job whose held record carries the request.
        request_job: u64,
        request: Arc<ReconciliationRequest>,
        coverage: Vec<(String, Coverage)>,
        project: ProjectCoverage,
    },
}

/// What a recovery job established, retained with its terminal record.
pub enum Outcome {
    Checked {
        project: i64,
        reports: Vec<Report>,
        /// Whether the native pass ran; it is withheld while archived.
        native: bool,
        registrations: Registrations,
        /// The error that ended the check after a round committed, which
        /// fails the job: the committed rounds stay reported, and the
        /// reports are those of the last pass that completed.
        unfinished: Option<String>,
        /// What the check entered of this generation's generated
        /// operations (`super::generated`).
        entries: Entries,
    },
    Kept,
    Acknowledged,
    /// What the disposal attempt reported; the records say what it did.
    Disposal {
        conditions: Vec<Condition>,
    },
    Reconciliation {
        project: i64,
        request: Arc<ReconciliationRequest>,
    },
    Settled {
        settlement: Settlement,
        requested: usize,
    },
    Refused(String),
    /// A database-only decision that did not commit, with its write's
    /// disposition (`crate::jobs::Disposition`): certainly not applied, with
    /// the class of failure where one persists; uncertain until the records
    /// are read again; or refused for its authority. Never a business
    /// refusal, which is [`Outcome::Refused`].
    Unsettled {
        disposition: &'static str,
        reason: Option<&'static str>,
    },
    /// Job `job` owns the operation, so nothing was done: its producer is
    /// still running, or another decision about it is under way or carries
    /// an outstanding request. `same_request` when that request is this very
    /// one, whose job is then the reference to follow. Settles the job as a
    /// refusal.
    InProgress {
        operation_id: OperationId,
        job: u64,
        same_request: bool,
    },
}

/// The registration rounds a check delivered, and how many of them the
/// receipts show committed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registrations {
    pub delivered: usize,
    pub committed: usize,
}

/// Parses the recovery fields of a `job_submit` `job` object:
/// `{ "kind": "recovery", "project": "<project id>", "scope": { "project_id",
/// "directory", "archived" }, "action", ... }`, where `action` is `check`,
/// `retry_registration` (`operation_id`), `keep` (`operation_id`,
/// `obligations`? digest), `acknowledge`
/// (`operation_id`), `dispose` (`operation_id`, `ordinal`, `mode`? of
/// `file` | `empty_directory` | `tree`, or `path` and `stage`),
/// `reconcile` or `accept_current_files` (`operation_id`),
/// `accept_current_situation` (`operation_id`, `obligations` digest), or
/// `settle` (`request_job`, `coverage`, `project_coverage`).
///
/// `engine` supplies the request a settlement settles: the one an earlier
/// job of the same project retained.
pub fn parse(
    job: &Map<String, Value>,
    grant: &str,
    engine: &Engine,
) -> Result<Request, (&'static str, String)> {
    let malformed = |message: String| ("malformed_message", message);
    let project = Project::parse(job.get("scope")).map_err(malformed)?;
    if grant != project.grant() {
        return Err(malformed(
            "a recovery job's \"project\" must be its scope's project id".to_owned(),
        ));
    }
    let text = |name: &str| job.get(name).and_then(Value::as_str);
    let id = || {
        text("operation_id")
            .and_then(OperationId::parse)
            .ok_or_else(|| malformed("\"operation_id\" must be an operation id".to_owned()))
    };
    let digest = |required: bool| match job.get("obligations") {
        None if !required => Ok(None),
        Some(Value::String(digest)) if is_digest(digest) => Ok(Some(digest.clone())),
        _ => Err(malformed(
            "\"obligations\" must be the digest of the presented obligations".to_owned(),
        )),
    };
    let action = match text("action") {
        Some("check") => Action::Check,
        Some("retry_registration") => Action::RetryRegistration { id: id()? },
        Some("keep") => Action::Keep {
            id: id()?,
            obligations: digest(false)?,
        },
        Some("acknowledge") => Action::Acknowledge { id: id()? },
        Some("dispose") => {
            let ordinal = job
                .get("ordinal")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| malformed("\"ordinal\" must be an item ordinal".to_owned()))?;
            let mode = match text("mode") {
                None if !job.contains_key("mode") => None,
                Some("file") => Some(DisposalMode::File),
                Some("empty_directory") => Some(DisposalMode::EmptyDirectory),
                Some("tree") => Some(DisposalMode::Tree),
                _ => return Err(malformed("\"mode\" is not a disposal mode".to_owned())),
            };
            let copy = match (job.get("path"), job.get("stage")) {
                (None, None) => None,
                (Some(Value::String(path)), Some(Value::String(stage))) => {
                    Some((path.clone(), stage.clone()))
                }
                _ => {
                    return Err(malformed(
                        "\"path\" and \"stage\" name the confirmed copy together".to_owned(),
                    ));
                }
            };
            Action::Dispose {
                id: id()?,
                ordinal,
                mode,
                copy,
            }
        }
        Some(intent @ ("reconcile" | "accept_current_files")) => Action::Reconcile {
            id: id()?,
            accept_files: intent == "accept_current_files",
        },
        Some("accept_current_situation") => Action::AcceptSituation {
            id: id()?,
            obligations: digest(true)?.unwrap_or_default(),
        },
        Some("settle") => settlement(job, &project, engine)?,
        _ => return Err(malformed("\"action\" is not a recovery action".to_owned())),
    };
    Ok(Request { project, action })
}

/// A settlement of the request `request_job` retained, with one coverage
/// code per requested path, in the request's order: `r` reconciled, `m`
/// missing, `e` excluded, `h` held, `i` indeterminate.
fn settlement(
    job: &Map<String, Value>,
    project: &Project,
    engine: &Engine,
) -> Result<Action, (&'static str, String)> {
    let malformed = |message: &str| ("malformed_message", message.to_owned());
    let job_id = job
        .get("request_job")
        .and_then(Value::as_u64)
        .filter(|id| *id <= MAX_INTEGER)
        .ok_or_else(|| malformed("\"request_job\" must be a job id"))?;
    let request = match retained_request(engine, job_id)? {
        (owner, request) if owner == project.id => request,
        _ => {
            return Err(malformed(
                "the reconciliation request belongs to another project",
            ));
        }
    };
    let codes = job
        .get("coverage")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("\"coverage\" must be a string of coverage codes"))?;
    let paths: Vec<&String> = request.items.iter().flat_map(|item| &item.paths).collect();
    if codes.len() != paths.len() {
        return Err(malformed(
            "\"coverage\" must hold exactly one code per requested path",
        ));
    }
    let coverage = paths
        .into_iter()
        .zip(codes.bytes())
        .map(|(path, code)| {
            let coverage = match code {
                b'r' => Coverage::Reconciled,
                b'm' => Coverage::Missing,
                b'e' => Coverage::Excluded,
                b'h' => Coverage::Held,
                b'i' => Coverage::Indeterminate,
                _ => return None,
            };
            Some((path.clone(), coverage))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| malformed("\"coverage\" holds a code that is not a coverage code"))?;
    let project = match job.get("project_coverage").and_then(Value::as_str) {
        Some("complete") => ProjectCoverage::Complete,
        Some("incomplete") => ProjectCoverage::Incomplete,
        _ => {
            return Err(malformed(
                "\"project_coverage\" must be \"complete\" or \"incomplete\"",
            ));
        }
    };
    Ok(Action::Settle {
        request_job: job_id,
        request,
        coverage,
        project,
    })
}

/// The reconciliation request the job `job_id` retained, with its project.
fn retained_request(
    engine: &Engine,
    job_id: u64,
) -> Result<(i64, Arc<ReconciliationRequest>), (&'static str, String)> {
    let retained = retained_of(engine, job_id)?;
    match retained
        .as_ref()
        .and_then(|r| r.0.downcast_ref::<Outcome>())
    {
        Some(Outcome::Reconciliation { project, request }) => Ok((*project, Arc::clone(request))),
        _ => Err((
            "no_recovery_result",
            format!("job {job_id} retained no reconciliation request"),
        )),
    }
}

/// The job that carries out `request` with `composition`: an acknowledgement
/// is an [`Acknowledgement`], whose decision the session's write owner
/// attempts; every other action is a synchronous recovery body ([`run`]).
pub fn work(composition: &Arc<Composition>, request: Request) -> Work {
    let Request { project, action } = request;
    match action {
        Action::Acknowledge { id } => Work::Continuation(Box::new(Acknowledgement {
            project: project.id,
            root_label: composition.root_label.clone(),
            generation: composition.generation(),
            id,
            _authority: None,
        })),
        action => Work::Recovery {
            composition: Arc::clone(composition),
            request: Request { project, action },
        },
    }
}

/// The acknowledgement of one resolved notice, a database-only decision
/// (AP-07) executed as a continuation: its first step takes the ownership of
/// the operation, which it keeps across its waits, then it waits, holding no
/// worker, for a database request unit and for the session's write owner to
/// attempt [`Acknowledgement::write`]. The decision is made in that
/// transaction from the records it reads, so a rolled-back attempt decides
/// nothing; only the committed attempt's decision is the outcome.
pub struct Acknowledgement {
    project: i64,
    root_label: String,
    generation: String,
    id: OperationId,
    /// The ownership of the operation, taken by the first step and held, not
    /// read, until the job settles: the write owner attempts the write only
    /// for the job that owns it.
    _authority: Option<Authority>,
}

/// What a committed acknowledgement attempt decided.
enum Acknowledged {
    Now,
    /// The notice is already acknowledged: this request's own earlier
    /// attempt did it if that attempt's commit was uncertain, since nothing
    /// else acts on an owned operation, and otherwise a refusal.
    Already,
    Refused(String),
}

const NOT_A_NOTICE: &str = "it is not an unacknowledged resolved notice";

impl Acknowledgement {
    /// Retains `outcome` and ends the job, failed unless it acknowledged. A
    /// committed acknowledgement is the job's whole work, so it is declared
    /// complete: a stop or retirement accepted while its write waited, which
    /// interrupted nothing of it, never turns it into `cancelled` (WP3A-R1
    /// F1).
    fn end(execution: &Execution<'_>, outcome: Outcome) -> Next {
        if matches!(outcome, Outcome::Acknowledged) {
            execution.complete();
        }
        let failure = match &outcome {
            Outcome::Acknowledged => None,
            Outcome::Refused(why) => Some(format!("refused: {why}")),
            Outcome::InProgress { .. } => Some(format!("refused: {}", in_progress_reason(&outcome))),
            Outcome::Unsettled { disposition, reason } => Some(match (*disposition, reason) {
                ("uncertain", _) => {
                    "the acknowledgement may have been recorded; the records show whether it was"
                        .to_owned()
                }
                ("unauthorized", _) => {
                    "the acknowledgement's authority is no longer valid; nothing was recorded".to_owned()
                }
                (_, Some(reason)) => format!("the acknowledgement was not recorded ({reason})"),
                (_, None) => "the acknowledgement was not attempted".to_owned(),
            }),
            _ => None,
        };
        execution.retain(Arc::new(outcome));
        Next::Done(failure.map_or(Ok(()), Err))
    }

    fn unsettled(disposition: Disposition) -> Outcome {
        Outcome::Unsettled {
            disposition: disposition.name(),
            reason: match disposition {
                Disposition::NotApplied(class) => class.map(|class| class.name()),
                _ => None,
            },
        }
    }
}

impl Continuation for Acknowledgement {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.generation.as_str().into()),
            operation: Some(self.id.as_str().into()),
            phase: "acknowledge",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Authorized(_) => {
                if execution.stop_requested() {
                    return Next::Done(Ok(()));
                }
                match execution.own(&self.generation, self.id.as_str()) {
                    Ok(owned) => self._authority = Some(owned.into_authority()),
                    Err(OwnershipRefused::Held { job, .. }) => {
                        let outcome = Outcome::InProgress {
                            operation_id: self.id.clone(),
                            job,
                            same_request: false,
                        };
                        return Acknowledgement::end(execution, outcome);
                    }
                    Err(OwnershipRefused::Retired) => {
                        let outcome = Outcome::Refused(
                            "the worker session is ending; no recovery decision is taken".to_owned(),
                        );
                        return Acknowledgement::end(execution, outcome);
                    }
                }
                let needs = vec![(Resource::DatabaseRequests, Need::count(1))];
                Next::Await(
                    self,
                    Wait::Reserve {
                        class: Class::Ordinary,
                        needs,
                    },
                )
            }
            Completion::Reserved(reservation) => Next::Await(
                self,
                Wait::Write {
                    class: WriteClass::Ordinary,
                    reservation,
                },
            ),
            // Nothing was attempted: a stop, or the session's retirement,
            // ended the wait for a request unit, so it is known not applied
            // and the job settles cancelled.
            Completion::Stopped | Completion::Retired => {
                execution.retain(Arc::new(Acknowledgement::unsettled(Disposition::NotApplied(None))));
                Next::Done(Ok(()))
            }
            Completion::Unreservable(_)
            | Completion::Unauthorized
            | Completion::Claimed
            | Completion::Settled
            | Completion::Unowned
            | Completion::Authenticated(_) => Acknowledgement::end(
                execution,
                Acknowledgement::unsettled(Disposition::NotApplied(None)),
            ),
            // Retirement refused the write before any attempt, or ended it
            // unattempted at the drain deadline: known not applied, as when
            // it ended the wait for a request unit.
            Completion::Written(written)
                if !written.uncertain
                    && matches!(written.outcome, WriteOutcome::NotAttempted(Refusal::Retired)) =>
            {
                execution.retain(Arc::new(Acknowledgement::unsettled(Disposition::NotApplied(None))));
                Next::Done(Ok(()))
            }
            Completion::Written(written) => {
                let disposition = written.disposition();
                let uncertain = written.uncertain;
                let outcome = match written.outcome {
                    WriteOutcome::Committed(decision) => match decision.take::<Acknowledged>() {
                        Some(Acknowledged::Now) => Outcome::Acknowledged,
                        Some(Acknowledged::Already) if uncertain => Outcome::Acknowledged,
                        Some(Acknowledged::Already) => {
                            Outcome::Refused(format!("{}: {NOT_A_NOTICE}", self.id.as_str()))
                        }
                        Some(Acknowledged::Refused(why)) => Outcome::Refused(why),
                        None => return Next::Done(Err("the acknowledgement decided nothing".to_owned())),
                    },
                    _ => Acknowledgement::unsettled(disposition),
                };
                Acknowledgement::end(execution, outcome)
            }
            Completion::Resumed | Completion::Joined => {
                Next::Done(Err("the acknowledgement resumed unexpectedly".to_owned()))
            }
        }
    }

    fn write(&self, w: &Transaction<'_>) -> Result<WriteDecision, PersistenceError> {
        let mine = |record: &OperationRecord| {
            record.project_id == Some(self.project) && record.root_label == self.root_label
        };
        if w
            .operation(&self.id)?
            .is_some_and(|record| mine(&record) && record.acknowledged_at.is_some())
        {
            return Ok(WriteDecision::new(Acknowledged::Already));
        }
        let decided = super::acknowledge_in(w, Some(self.project), &self.root_label, &self.id)?;
        Ok(WriteDecision::new(match decided {
            Ok(()) => Acknowledged::Now,
            Err(DurableError::Refused(why)) => Acknowledged::Refused(why),
            Err(other) => Acknowledged::Refused(other.to_string()),
        }))
    }
}

/// What a recovery body established: its outcome, or the continuation its
/// job is handed over to (`super::generated`).
enum Handled {
    Done(Outcome),
    Continue(Box<dyn Continuation>),
}

/// Runs one recovery job's synchronous body and retains its outcome, or
/// hands the job over to the continuation that carries it on
/// (`jobs::Work::run`): "Check again" once its synchronous part is done, and
/// a retry or explicit disposal of this generation's generated operation
/// (`super::generated`).
pub fn run(
    composition: &Arc<Composition>,
    request: Request,
    execution: &Execution,
) -> Next {
    let mut decide = || {
        if execution.stop_requested() {
            Flow::Stop
        } else {
            Flow::Continue
        }
    };
    let mut store = match composition.store() {
        Ok(store) => store,
        Err(error) => return Next::Done(Err(error)),
    };
    let identity = request_identity(&request);
    let result = execute(
        composition,
        &mut store,
        request,
        identity.as_deref(),
        execution,
        &mut decide,
    );
    let closed = store
        .close()
        .map_err(|e| format!("the native database connection did not close: {e}"));
    let failure = match result {
        Ok((Handled::Continue(next), _)) => {
            return match closed {
                Ok(()) => Next::Await(next, Wait::Yield),
                Err(error) => Next::Done(Err(error)),
            };
        }
        Ok((Handled::Done(outcome), owned)) => {
            let refused = match &outcome {
                Outcome::Refused(why) => Some(format!("refused: {why}")),
                Outcome::InProgress { .. } => {
                    Some(format!("refused: {}", in_progress_reason(&outcome)))
                }
                Outcome::Checked {
                    unfinished: Some(error),
                    ..
                } => Some(error.clone()),
                _ => None,
            };
            // Node scans and settles a request after its job has settled, for
            // as long as the scan takes; it releases the hold once settled or
            // abandoned. The operation stays owned by the request meanwhile,
            // and by nothing else.
            if matches!(outcome, Outcome::Reconciliation { .. }) {
                execution.retain_held(Arc::new(outcome));
                if let (Some(owned), Some(identity)) = (owned, identity) {
                    owned.hand_off(identity);
                }
            } else {
                execution.retain(Arc::new(outcome));
            }
            refused
        }
        Err(error) => Some(error),
    };
    Next::Done(match (failure, closed) {
        (Some(failure), _) => Err(failure),
        (None, closed) => closed,
    })
}

/// What a decision of the accepted recovery functions establishes: its
/// outcome, a refusal the job retains, or a failure that established
/// nothing it can report.
fn decided<T>(
    result: Result<T, DurableError>,
    outcome: impl FnOnce(T) -> Outcome,
) -> Result<Outcome, String> {
    result.map_or_else(undecided, |value| Ok(outcome(value)))
}

fn undecided(error: DurableError) -> Result<Outcome, String> {
    match error {
        DurableError::Refused(why) => Ok(Outcome::Refused(why)),
        error => Err(error.to_string()),
    }
}

fn read<T>(result: Result<T, PersistenceError>) -> Result<T, String> {
    result.map_err(|e| e.to_string())
}

/// The record `id` if it belongs to `project` under the composition's root
/// label.
fn owned(
    store: &Store,
    root_label: &str,
    project: &Project,
    id: &OperationId,
) -> Result<Option<OperationRecord>, PersistenceError> {
    Ok(store
        .operation(id)?
        .filter(|record| record.project_id == Some(project.id) && record.root_label == root_label))
}

/// The identity of a request whose ownership outlives its job once handed
/// to its held record, so the same request made again is told apart from a
/// different decision about the same operation: the action, its arguments
/// and the access it was granted. Only reconciliation requests have one.
fn request_identity(request: &Request) -> Option<String> {
    let Request { project, action } = request;
    match action {
        Action::Reconcile { id, accept_files } => Some(format!(
            "{} project={} operation={} archived={}",
            if *accept_files {
                "accept_current_files"
            } else {
                "reconcile"
            },
            project.id,
            id.as_str(),
            project.archived
        )),
        Action::AcceptSituation { id, obligations } => Some(format!(
            "accept_current_situation project={} operation={} obligations={obligations} archived={}",
            project.id,
            id.as_str(),
            project.archived
        )),
        _ => None,
    }
}

/// Runs the request's action and returns its outcome with the ownership it
/// acted under, if it concerns one operation. That ownership is taken before
/// anything is read, so every record the action decides from is read under
/// it; it is not taken at all if another job owns the operation, which is
/// answered at once.
fn execute<'e>(
    composition: &Arc<Composition>,
    store: &mut Store,
    request: Request,
    identity: Option<&str>,
    execution: &'e Execution<'_>,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<(Handled, Option<Ownership<'e>>), String> {
    if matches!(request.action, Action::Check) {
        return check(composition, store, &request.project, execution, decide).map(|handled| (handled, None));
    }
    let owned = match owning(&request.action, store, identity, execution) {
        Ok(owned) => owned,
        Err(outcome) => return Ok((Handled::Done(outcome), None)),
    };
    let owned = match owned {
        Some(owned) => match handover(composition, store, &request, owned)? {
            Ok(next) => return Ok((Handled::Continue(next), None)),
            Err(owned) => Some(owned),
        },
        None => None,
    };
    let outcome = act(composition, store, request, owned.as_ref(), execution, decide)?;
    Ok((Handled::Done(outcome), owned))
}

/// The continuation a retry or a native disposal of this generation's
/// generated operation is handed over to (`super::generated`), under the
/// ownership the job took: only once the request passes the checks every
/// other path makes first (archived project, the operation's project and
/// root), so a refusal is still the synchronous body's. Any other request,
/// and every other operation, keeps its ownership and is acted on here.
fn handover<'e>(
    composition: &Arc<Composition>,
    store: &Store,
    request: &Request,
    owned: Ownership<'e>,
) -> Result<Result<Box<dyn Continuation>, Ownership<'e>>, String> {
    let Request { project, action } = request;
    let (id, target) = match action {
        Action::RetryRegistration { id } => (id, None),
        Action::Dispose {
            id,
            ordinal,
            mode: Some(mode),
            copy: None,
        } => (id, Some((*ordinal, *mode))),
        _ => return Ok(Err(owned)),
    };
    if project.archived {
        return Ok(Err(owned));
    }
    let Some(record) = read(self::owned(store, &composition.root_label, project, id))? else {
        return Ok(Err(owned));
    };
    // Malformed category evidence, on any member and whatever the label, is
    // neither retried nor disposed of (RC-02 Finding 3): refused here, before
    // any continuation could reach a registration or a disposal.
    if super::recovered_by_continuation(&record, store.generation())
        && let Some(crate::persistence::category::Identified::Malformed(why)) = read(store.identified(id))?
    {
        return Ok(Ok(Box::new(Refusing::new(format!("{}: {why}", id.as_str())))));
    }
    // A category creation of this generation retains nothing and its round
    // is registered or compensated only by its own settlement.
    if record.label == crate::category::creation::LABEL && super::recovered_by_continuation(&record, store.generation()) {
        return Ok(Ok(Box::new(Refusing::new(format!(
            "{}: a category creation is never retried or disposed of; Check again registers or compensates it",
            id.as_str()
        )))));
    }
    // A category deletion of this generation (any operation labelled one) is
    // never retried or disposed of through the synchronous path: its round
    // is never requested again, and its disposal is the shared targeted
    // cleanup, only under its verified binding.
    if record.label == crate::category::LABEL && super::recovered_by_continuation(&record, store.generation()) {
        let scope = Arc::new(composition.scope(project)?);
        let next: Box<dyn Continuation> = match target {
            None => Box::new(Refusing::new(format!(
                "{}: a category deletion's round is never requested again; Check again registers or restores it",
                id.as_str()
            ))),
            Some(target) => match read(crate::category::recovered_authority(store, &scope, id))? {
                Ok(()) => Box::new(Disposing::new(
                    Arc::clone(composition),
                    &crate::category::KIND,
                    owned.into_authority(),
                    scope,
                    target,
                )),
                Err(why) => Box::new(Refusing::new(why)),
            },
        };
        return Ok(Ok(next));
    }
    let Some(kind) = crate::generated::kind_of(&record.label)
        .filter(|_| super::recovered_by_continuation(&record, store.generation()))
    else {
        return Ok(Err(owned));
    };
    let scope = Arc::new(composition.scope(project)?);
    Ok(Ok(match target {
        None => {
            // Sized from the records under the job's ownership.
            let Some(sized) = read(store.extent(id))? else {
                return Ok(Err(owned));
            };
            Box::new(Retrying::new(
                Arc::clone(composition),
                project.id,
                kind,
                owned.into_authority(),
                scope,
                sized,
            ))
        }
        Some(target) => Box::new(Disposing::new(
            Arc::clone(composition),
            kind,
            owned.into_authority(),
            scope,
            target,
        )),
    }))
}

/// The ownership of the one operation `action` concerns, taken at once:
/// `None` for "Check again", whose passes take each operation's in turn; for
/// a settlement, the ownership its request's held record carries, taken
/// over. An operation another job owns is not waited for.
fn owning<'e>(
    action: &Action,
    store: &Store,
    identity: Option<&str>,
    execution: &'e Execution<'_>,
) -> Result<Option<Ownership<'e>>, Outcome> {
    let generation = store.generation();
    let (id, acquired) = match action {
        Action::Check => return Ok(None),
        Action::Settle {
            request_job,
            request,
            ..
        } => (
            &request.operation_id,
            execution.take_over(generation, request.operation_id.as_str(), *request_job),
        ),
        Action::RetryRegistration { id }
        | Action::Keep { id, .. }
        | Action::Acknowledge { id }
        | Action::Dispose { id, .. }
        | Action::Reconcile { id, .. }
        | Action::AcceptSituation { id, .. } => (id, execution.own(generation, id.as_str())),
    };
    match acquired {
        Ok(owned) => Ok(Some(owned)),
        Err(OwnershipRefused::Held { job, request }) => Err(Outcome::InProgress {
            operation_id: id.clone(),
            job,
            same_request: request.is_some() && request.as_deref() == identity,
        }),
        Err(OwnershipRefused::Retired) => Err(Outcome::Refused(
            "the worker session is ending; no recovery decision is taken".to_owned(),
        )),
    }
}

/// Why an [`Outcome::InProgress`] did nothing, for the job's failure.
fn in_progress_reason(outcome: &Outcome) -> String {
    match outcome {
        Outcome::InProgress {
            operation_id,
            job,
            same_request: true,
        } => format!(
            "{}: this request is already outstanding as job {job}",
            operation_id.as_str()
        ),
        Outcome::InProgress {
            operation_id, job, ..
        } => format!(
            "{}: job {job} is acting on this operation; nothing was done",
            operation_id.as_str()
        ),
        _ => String::new(),
    }
}

fn act(
    composition: &Composition,
    store: &mut Store,
    request: Request,
    ownership: Option<&Ownership<'_>>,
    execution: &Execution,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Outcome, String> {
    let Request { project, action } = request;
    let access = project.access();
    let label = composition.root_label.as_str();
    let refused = |why: &str| Ok(Outcome::Refused(why.to_owned()));
    let target = |store: &Store, id: &OperationId| read(owned(store, label, &project, id));
    match action {
        // Its body is `check`, which may hand its job over (`execute`).
        Action::Check => Err("a check is executed by its own body".to_owned()),
        Action::RetryRegistration { id } => {
            // A retry registers business rows and, once committed, lets the
            // native pass act, so it is withheld as every mutation is.
            if project.archived {
                return refused(ARCHIVED_MUTATION);
            }
            if target(store, &id)?.is_none() {
                return refused(NOT_OWNED);
            }
            match super::retry_registration(store, &id) {
                // Only the retried operation is passed again: the retry is a
                // decision about it alone, so no other operation's round is
                // delivered and no legacy recovery runs.
                Ok(_) => {
                    let scope = composition.scope(&project)?;
                    let (reports, registrations, unfinished) =
                        native_pass(composition, store, &scope, ownership, execution, decide)?;
                    Ok(Outcome::Checked {
                        project: project.id,
                        reports,
                        native: true,
                        registrations,
                        unfinished,
                        entries: Entries::default(),
                    })
                }
                // The records hold no refused round of this operation to retry.
                Err(DurableError::Persistence(PersistenceError::Conflict(why))) => {
                    Ok(Outcome::Refused(why))
                }
                Err(error) => undecided(error),
            }
        }
        Action::Keep { id, obligations } => {
            let Some(record) = target(store, &id)? else {
                return refused(NOT_OWNED);
            };
            match (record.origin, obligations) {
                (Origin::Native, None) => decided(super::keep(store, &id), |()| Outcome::Kept),
                (Origin::Native, Some(_)) => {
                    refused("keeping a native operation relinquishes no listed obligations")
                }
                (Origin::Legacy, None) => refused(
                    "keeping an adopted legacy operation confirms the obligations it relinquishes",
                ),
                (Origin::Legacy, Some(digest)) => {
                    let current = match legacy::keepable(store, &id) {
                        Ok(current) => current,
                        Err(error) => return undecided(error),
                    };
                    if obligations_digest(store, &record, Decision::Keep, &current) != digest {
                        return refused(STALE);
                    }
                    decided(legacy::keep(store, &id, &current), |()| Outcome::Kept)
                }
            }
        }
        // Its one execution path is the write owner's ([`work`]).
        Action::Acknowledge { .. } => {
            Err("an acknowledgement is attempted only by the session's write owner".to_owned())
        }
        Action::Dispose {
            id,
            ordinal,
            mode,
            copy,
        } => {
            if project.archived {
                return refused(ARCHIVED_MUTATION);
            }
            let Some(record) = target(store, &id)? else {
                return refused(NOT_OWNED);
            };
            let disposal = |conditions| Outcome::Disposal { conditions };
            match (record.origin, mode, copy) {
                (Origin::Native, Some(mode), None) => {
                    let scope = composition.scope(&project)?;
                    let result = super::dispose(
                        store,
                        &scope,
                        &id,
                        ordinal,
                        mode,
                        &*composition.dispositions,
                        RECOVERY_WORKSPACE_BYTES,
                        decide,
                    );
                    decided(result, disposal)
                }
                (Origin::Legacy, None, Some((path, stage))) => {
                    let scope = composition.scope(&project)?;
                    let target = DisposalTarget {
                        ordinal,
                        path,
                        stage,
                    };
                    let result = legacy::dispose(store, &scope, &id, &target, access, decide);
                    decided(result, disposal)
                }
                (Origin::Native, ..) => refused("a native disposal names only its disposal mode"),
                (Origin::Legacy, ..) => {
                    refused("a legacy disposal names only the copy it confirms, its path and stage")
                }
            }
        }
        Action::Reconcile { id, accept_files } => {
            if project.archived {
                return refused(ARCHIVED_SCAN);
            }
            if target(store, &id)?.is_none() {
                return refused(NOT_OWNED);
            }
            let scope = composition.scope(&project)?;
            let request = match legacy::reconciliation_request(store, &scope, &id, access) {
                Ok(request) => request,
                Err(error) => return undecided(error),
            };
            if request.acceptance != accept_files {
                return refused(if accept_files {
                    "only a checkpoint with no validated affected path is settled by accepting the current files"
                } else {
                    "this checkpoint is settled only by accepting the current files"
                });
            }
            reconciliation(project.id, request)
        }
        Action::AcceptSituation { id, obligations } => {
            if project.archived {
                return refused(ARCHIVED_SCAN);
            }
            let Some(record) = target(store, &id)? else {
                return refused(NOT_OWNED);
            };
            let current = match legacy::acceptable(store, &id, access) {
                Ok(current) => current,
                Err(error) => return undecided(error),
            };
            if obligations_digest(store, &record, Decision::Accept, &current) != obligations {
                return refused(STALE);
            }
            let scope = composition.scope(&project)?;
            match legacy::accept_current_situation(store, &scope, &id, &current, access) {
                Ok(request) => reconciliation(project.id, request),
                Err(error) => undecided(error),
            }
        }
        Action::Settle {
            request_job: _,
            request,
            coverage,
            project: covered,
        } => {
            if project.archived {
                return refused(ARCHIVED_SCAN);
            }
            let scope = composition.scope(&project)?;
            let requested = request.items.len();
            decided(
                legacy::settle_reconciled(store, &scope, &request, &coverage, covered),
                |settlement| Outcome::Settled {
                    settlement,
                    requested,
                },
            )
        }
    }
}

/// "Check again" of `project`. The native pass has no archived mode: it
/// restores, disposes of and removes what its records authorize, and it
/// registers, so it does not run on an archived project. The legacy pass
/// observes one read-only.
///
/// This body is the check's synchronous part: the native pass over every
/// native operation except this generation's generated ones
/// ([`super::recover_excluding_generated`]), with the delivery of the rounds
/// it finds due, then the legacy pass. The generated operations it leaves are
/// enumerated here and the job is then handed over to the coordinating
/// continuation that recovers them (`super::generated::Checking`), which
/// reports everything together. Nothing is handed over while archived, once
/// a stop was requested, or after the synchronous part could not finish.
fn check(
    composition: &Arc<Composition>,
    store: &mut Store,
    project: &Project,
    execution: &Execution,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Handled, String> {
    let scope = composition.scope(project)?;
    let (mut reports, registrations, mut unfinished) = if project.archived {
        (Vec::new(), Registrations::default(), None)
    } else {
        native_pass(composition, store, &scope, None, execution, decide)?
    };
    // The legacy pass also writes, so it does not run once the native pass
    // could not finish.
    if unfinished.is_none() {
        match legacy::recover_legacy(store, &scope, project.access(), decide, execution) {
            Ok(legacy) => reports.extend(legacy),
            Err(error) => {
                (reports, unfinished) = unfinished_after(reports, registrations, error)?;
            }
        }
    }
    if !project.archived && unfinished.is_none() && !execution.stop_requested() {
        let generation = store.generation().to_owned();
        let candidates: Vec<OperationId> = read(store.unsettled(Some(project.id), &composition.root_label))?
            .into_iter()
            .filter(|record| super::recovered_by_continuation(record, &generation))
            .map(|record| record.id)
            .collect();
        if !candidates.is_empty() {
            let checking = Checking::new(
                Arc::clone(composition),
                project.id,
                Arc::new(scope),
                candidates,
                (reports, registrations, unfinished),
            );
            return Ok(Handled::Continue(Box::new(checking)));
        }
    }
    Ok(Handled::Done(Outcome::Checked {
        project: project.id,
        reports,
        native: !project.archived,
        registrations,
        unfinished,
        entries: Entries::default(),
    }))
}

/// The native pass with the composition's disposal authority, delivering
/// each registration round it reports due once ([`register`]) and passing
/// again after a delivery, so the reports, and anything the receipts now
/// authorize, follow what was committed. Each pass and delivery is bounded,
/// and every round is delivered at most once, so the job ends; a round that
/// did not commit stays due for a later check. With `only`, the ownership of
/// one operation the job already holds, the passes cover that operation
/// alone ([`super::recover_operation`]). Otherwise every pass completes over
/// all the operations it can own before any round is delivered, and each
/// round is then delivered under its own operation's ownership alone, taken
/// again and with the round read again under it: no other operation stays
/// owned while it waits, and a round that another job owns or that is no
/// longer due is left for a later check.
///
/// A committed round whose operation could not then be moved on ends the
/// pass with that error as unfinished: passing again would only meet the
/// same blocked advance. The operation stays `registering`, protected, and a
/// later check settles it from the same receipt without registering again.
fn native_pass(
    composition: &Composition,
    store: &mut Store,
    scope: &Scope,
    only: Option<&Ownership<'_>>,
    execution: &Execution,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<(Vec<Report>, Registrations, Option<String>), String> {
    let dispositions: super::Dispositions<'_> = &*composition.dispositions;
    let mut delivered: Vec<(OperationId, u32)> = Vec::new();
    let mut registrations = Registrations::default();
    // The registration failures of single operations (REG-01), reported on
    // their operations in whatever reports the check ends with.
    let mut unresolved: Vec<(OperationId, Condition)> = Vec::new();
    let mut last = Vec::new();
    loop {
        let bytes = RECOVERY_WORKSPACE_BYTES;
        let pass = match only {
            Some(owned) => super::recover_operation(store, scope, bytes, dispositions, decide, owned),
            None => super::recover_excluding_generated(store, scope, bytes, dispositions, decide, execution),
        };
        let reports = match pass {
            Ok(reports) => annotated(reports, &unresolved),
            Err(error) => {
                let (reports, unfinished) = unfinished_after(annotated(last, &unresolved), registrations, error)?;
                return Ok((reports, registrations, unfinished));
            }
        };
        let due: Vec<RegistrationRequest> = reports
            .iter()
            .flat_map(|report| &report.conditions)
            .filter_map(|condition| match condition {
                Condition::RegistrationDue(request)
                    if !delivered.contains(&(request.operation_id.clone(), request.round)) =>
                {
                    Some(request.clone())
                }
                _ => None,
            })
            .collect();
        if due.is_empty() || execution.stop_requested() {
            return Ok((reports, registrations, None));
        }
        for request in due {
            delivered.push((request.operation_id.clone(), request.round));
            let acquired;
            let owned = match only {
                Some(owned) => owned,
                None => match execution.own(store.generation(), request.operation_id.as_str()) {
                    Ok(owned) => {
                        acquired = owned;
                        &acquired
                    }
                    Err(_) => continue,
                },
            };
            match still_due(store, &request) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) if super::shared_failure(&error) => {
                    let (reports, unfinished) = unfinished_after(reports, registrations, error)?;
                    return Ok((reports, registrations, unfinished));
                }
                Err(error) => {
                    unresolved.push(unresolved_registration(&request, &error, false));
                    continue;
                }
            }
            let registered = attempt_registration(store, execution, owned, &request, Phase::Attention);
            registrations.delivered += 1;
            match registered.map(|settled| settled.round) {
                Ok(RoundSettlement::Committed { unsettled, .. }) => {
                    registrations.committed += 1;
                    if unsettled.is_some() {
                        return Ok((annotated(reports, &unresolved), registrations, unsettled));
                    }
                }
                Ok(RoundSettlement::Uncommitted) => {}
                // The store, session or generation can no longer be relied
                // on: nothing further is decided through it.
                Err(failed) if super::shared_failure(&failed.error) => {
                    let (reports, unfinished) =
                        unfinished_after(annotated(reports, &unresolved), registrations, failed.error)?;
                    return Ok((reports, registrations, unfinished));
                }
                // This round's failure alone: it stays `registering` and
                // protected, never refused, and the other operations' rounds
                // are still delivered.
                Err(failed) => unresolved.push(unresolved_registration(&request, &failed.error, failed.may_have_committed)),
            }
            if execution.stop_requested() {
                return Ok((annotated(reports, &unresolved), registrations, None));
            }
        }
        last = reports;
    }
}

/// The condition of a round whose registration attempt failed for a
/// database reason ([`Condition::RegistrationUnresolved`]).
fn unresolved_registration(
    request: &RegistrationRequest,
    error: &PersistenceError,
    may_have_committed: bool,
) -> (OperationId, Condition) {
    let class = error.class();
    (
        request.operation_id.clone(),
        Condition::RegistrationUnresolved {
            round: request.round,
            failure: class.name(),
            recoverable: class.recoverable(),
            uncertain: may_have_committed,
            detail: error.to_string(),
        },
    )
}

/// `reports` with each unresolved registration reported on its operation, if
/// a report of it is there.
fn annotated(mut reports: Vec<Report>, unresolved: &[(OperationId, Condition)]) -> Vec<Report> {
    for (id, condition) in unresolved {
        let Condition::RegistrationUnresolved {
            round,
            failure,
            recoverable,
            uncertain,
            detail,
        } = condition
        else {
            continue;
        };
        if let Some(report) = reports.iter_mut().find(|report| &report.operation_id == id)
            && !report.conditions.contains(condition)
        {
            report.conditions.push(Condition::RegistrationUnresolved {
                round: *round,
                failure,
                recoverable: *recoverable,
                uncertain: *uncertain,
                detail: detail.clone(),
            });
        }
    }
    reports
}

/// What a failure leaves of a check: once a round has committed, the reports
/// of the last completed pass with the failure as unfinished, so the job
/// still retains what the receipts established. Before that, the check
/// established nothing to keep and fails as it is.
fn unfinished_after(
    reports: Vec<Report>,
    registrations: Registrations,
    error: PersistenceError,
) -> Result<(Vec<Report>, Option<String>), String> {
    if registrations.committed == 0 {
        return Err(error.to_string());
    }
    Ok((reports, Some(error.to_string())))
}

/// Whether the round `request` is still the one its operation's record is
/// registering, under the same permit.
fn still_due(store: &Store, request: &RegistrationRequest) -> Result<bool, PersistenceError> {
    Ok(store
        .operation(&request.operation_id)?
        .is_some_and(|record| {
            record.phase == Phase::Registering
                && record.generation == request.generation
                && record.registration_round == request.round
                && record.permit_token.as_deref() == Some(request.permit_token.as_str())
        }))
}

/// How [`register`] settled a round.
#[derive(Debug)]
pub struct Settled {
    pub round: RoundSettlement,
    /// Why the business registration refused a natively registered round.
    pub refusal: Option<String>,
}

/// Registers the round `request` of an operation this job owns (`owned`),
/// and settles it from its receipt: the shared seam of every job that
/// registers, live or recovery. A round of an operation the job does not own
/// is refused before anything is attempted.
///
/// A generated operation's round (Archive or Watermark) is registered here,
/// in one transaction with its business rows, its receipt and its settlement
/// (`Store::register_generated`, AP-08): committed, the operation moves on to
/// `next` (`executing`, `cleanup` or `attention`); refused by the business
/// registration, it moves to `attention` with the round unconfirmed; a
/// database failure is returned as an error, the round staying `registering`
/// for a later attempt. A stop does not withhold it: registering effects
/// already applied is their settlement.
///
/// A category deletion's round is refused here unattempted: it is registered
/// only by its writer-owned settlement (`crate::category::Settling`). Any
/// other round
/// (none in the production composition) is presented at the job's gate, and
/// the job waits, parked but holding its project grant, its
/// ownership and no transaction, for Node's report of its registration
/// attempt; a stop does not end the wait, only the session's retirement does.
/// Whatever the report, or with none, the round is then settled from the
/// receipt alone: not committed, it stays `registering` for the same round
/// under the same permit, unless Node reported a definite refusal, which
/// moves it to `attention` with the round unconfirmed, or, for a removal
/// round, closes the round and moves the operation to `cleanup` for the
/// restoration of what it captured (`Write::close_registration`).
///
/// Nothing about the round's physical effects, their protection or retained
/// data changes here.
pub fn register(
    store: &mut Store,
    execution: &Execution,
    owned: &Ownership<'_>,
    request: &RegistrationRequest,
    next: Phase,
) -> Result<Settled, PersistenceError> {
    attempt_registration(store, execution, owned, request, next).map_err(|unregistered| unregistered.error)
}

/// [`register`], telling a registration failure known not to have committed
/// apart from one whose commit may have applied (REG-01).
fn attempt_registration(
    store: &mut Store,
    execution: &Execution,
    owned: &Ownership<'_>,
    request: &RegistrationRequest,
    next: Phase,
) -> Result<Settled, Unregistered> {
    // Nothing is attempted for these, so nothing can have committed.
    let unattempted = |error| Unregistered {
        error,
        may_have_committed: false,
    };
    if !owned.belongs_to(execution)
        || !owned.covers(store.generation(), request.operation_id.as_str())
    {
        return Err(unattempted(PersistenceError::Conflict(format!(
            "{}: a registration round is delivered only by its operation's owner",
            request.operation_id.as_str()
        ))));
    }
    let label = store
        .operation(&request.operation_id)
        .map_err(unattempted)?
        .map(|record| record.label);
    // A category deletion's round is registered only by its writer-owned
    // settlement (`crate::category::Settling`); it never falls through to the
    // presented gate below.
    if label.as_deref() == Some(crate::category::LABEL) {
        return Err(unattempted(PersistenceError::Conflict(format!(
            "{}: a category deletion's round is registered only by its own settlement",
            request.operation_id.as_str()
        ))));
    }
    if label.as_deref() == Some(crate::category::creation::LABEL) {
        return Err(unattempted(PersistenceError::Conflict(format!(
            "{}: a category creation's round is registered only by its own settlement",
            request.operation_id.as_str()
        ))));
    }
    if label.as_deref().is_some_and(registers_natively) {
        return Ok(match store.attempt_generated(request, next)? {
            Registered::Committed { reply, .. } => Settled {
                round: RoundSettlement::Committed { reply, unsettled: None },
                refusal: None,
            },
            Registered::Refused(refusal) => Settled {
                round: RoundSettlement::Uncommitted,
                refusal: Some(refusal),
            },
        });
    }
    let wait = execution.await_registration(Registration {
        operation_id: request.operation_id.as_str().to_owned(),
        generation: request.generation.clone(),
        round: request.round,
        permit_token: request.permit_token.clone(),
    });
    let refused = wait == RegistrationWait::Reported(Attempt::Refused);
    // Settled through `Store::write`, whose failed commit does not say
    // whether it applied.
    let settled = store
        .settle_registration(&request.operation_id, request.round, next, refused)
        .map_err(|error| Unregistered {
            may_have_committed: !matches!(error.class(), Failure::Conflict | Failure::Generation),
            error,
        })?;
    Ok(Settled {
        round: settled,
        refusal: None,
    })
}

/// Retains a reconciliation request for Node to scan, unless its coverage
/// could not be returned in one settlement frame.
fn reconciliation(project: i64, request: ReconciliationRequest) -> Result<Outcome, String> {
    let paths = path_count(&request);
    if paths > MAX_SETTLEMENT_PATHS {
        return Ok(Outcome::Refused(format!(
            "{}: the reconciliation names {paths} paths, more than one settlement carries ({MAX_SETTLEMENT_PATHS})",
            request.operation_id.as_str()
        )));
    }
    Ok(Outcome::Reconciliation {
        project,
        request: Arc::new(request),
    })
}

fn path_count(request: &ReconciliationRequest) -> usize {
    request.items.iter().map(|item| item.paths.len()).sum()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Keep,
    Accept,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Decision::Keep => "keep",
            Decision::Accept => "accept",
        }
    }
}

fn is_digest(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The digest of `obligations` as derived now for `decision` on `record`,
/// bound to the record's scope and generation and to the database
/// generation. Two independently prefixed SipHash passes over the canonical
/// encoding; `DefaultHasher::new` uses fixed keys, so the digest is the same
/// in every session of this worker build.
fn obligations_digest(
    store: &Store,
    record: &OperationRecord,
    decision: Decision,
    obligations: &[Relinquished],
) -> String {
    let canonical = json!([
        decision.as_str(),
        store.generation(),
        record.id.as_str(),
        record.generation,
        record.project_id,
        record.root_label,
        obligations
            .iter()
            .map(relinquished_json)
            .collect::<Vec<_>>(),
    ])
    .to_string();
    let half = |domain: &str| {
        let mut hasher = DefaultHasher::new();
        domain.hash(&mut hasher);
        canonical.hash(&mut hasher);
        hasher.finish()
    };
    format!(
        "{:016x}{:016x}",
        half("creatorcrate.recovery.obligations.0"),
        half("creatorcrate.recovery.obligations.1")
    )
}

fn relinquished_json(relinquished: &Relinquished) -> Value {
    match relinquished {
        Relinquished::KeptStage { ordinal, stage } => json!(["kept_stage", ordinal, stage]),
        Relinquished::Unauthorized { ordinal, path } => json!(["unauthorized", ordinal, path]),
        Relinquished::Uncertain { ordinal, path } => json!(["uncertain", ordinal, path]),
        Relinquished::Unreconciled { ordinal, path } => json!(["unreconciled", ordinal, path]),
    }
}

fn requested_item_json(item: &legacy::RequestedItem) -> Value {
    json!({ "ordinal": item.ordinal, "state": item.state.as_str(), "paths": item.paths })
}

/// The entries of `entries` from `offset` that fit one page, always at least
/// one while any remain, with the offset after them, if any remain.
fn paged(
    entries: impl Iterator<Item = Value>,
    offset: usize,
    total: usize,
) -> (Vec<Value>, Option<usize>) {
    let mut spent = 0;
    let mut page = Vec::new();
    for entry in entries.skip(offset) {
        let cost = serde_json::to_vec(&entry).map_or(usize::MAX, |bytes| bytes.len() + 1);
        if !page.is_empty() && spent + cost > PAGE_BUDGET {
            break;
        }
        spent += cost;
        page.push(entry);
    }
    let end = offset + page.len();
    (page, (end < total).then_some(end))
}

fn bounded(message: &str) -> String {
    if message.len() <= MAX_MESSAGE_BYTES {
        return message.to_owned();
    }
    let mut end = MAX_MESSAGE_BYTES - 3;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &message[..end])
}

fn condition_json(condition: &Condition) -> Value {
    match condition {
        Condition::Unavailable(error) => json!(["unavailable", bounded(error)]),
        Condition::UnadoptedDirectory => json!("unadopted_directory"),
        Condition::RegistrationDue(request) => json!(["registration_due", request.round]),
        Condition::RegistrationRefused { round } => json!(["registration_refused", round]),
        Condition::RegistrationUnresolved {
            round,
            failure,
            recoverable,
            uncertain,
            detail,
        } => json!(["registration_unresolved", round, failure, recoverable, uncertain, bounded(detail)]),
        Condition::Uncertain { ordinal, .. } => json!(["uncertain", ordinal]),
        Condition::Retained { ordinal, .. } => json!(["retained", ordinal]),
        Condition::RestorationRefused { ordinal, error, .. } => {
            json!(["restoration_refused", ordinal, bounded(error)])
        }
        Condition::KeptStage { ordinal, .. } => json!(["kept_stage", ordinal]),
        Condition::CompensationDue { ordinal, .. } => json!(["compensation_due", ordinal]),
        Condition::CandidateDue { ordinal, .. } => json!(["candidate_due", ordinal]),
        Condition::PrivateDataMissing => json!("private_data_missing"),
        Condition::OtherGeneration(presence) => json!([
            "other_generation",
            match presence {
                Presence::Present => "present",
                Presence::Absent => "absent",
                Presence::Unobservable(_) => "unobservable",
            }
        ]),
        Condition::Residue(message) => json!(["residue", bounded(message)]),
        Condition::Refused(message) => json!(["refused", bounded(message)]),
        Condition::ReconciliationDue(_) => json!("reconciliation_due"),
        Condition::AcceptanceRequired => json!("acceptance_required"),
        Condition::Unauthorized { ordinal, .. } => json!(["unauthorized", ordinal]),
        Condition::Archived => json!("archived"),
        Condition::InProgress { job } => json!(["in_progress", job]),
        Condition::DatabaseFailure {
            failure,
            recoverable,
            detail,
        } => json!(["database_failure", failure, recoverable, bounded(detail)]),
        Condition::Deferred { detail, never } => json!(["deferred", never, bounded(detail)]),
    }
}

/// The bounded summary a job reply carries for a retained recovery outcome.
/// Everything unbounded stays with the job: the reports enrich
/// `recovery_view`, and a reconciliation request is paged by
/// `recovery_result`.
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(match outcome {
        Outcome::Checked {
            reports,
            native,
            registrations,
            entries,
            ..
        } => json!({
            "entries": {
                "entered": entries.entered,
                "settled": entries.settled,
                "deferred": entries.deferred,
                "lost": entries.lost,
                "issued": entries.issued,
                "replayed": entries.replayed,
                "conditions_omitted": entries.omitted,
            },
            "status": "checked",
            "native_pass": if *native { "ran" } else { "withheld_archived" },
            "operations": reports.len(),
            "settled": reports.iter().filter(|report| report.phase == Phase::Settled).count(),
            "observed": reports.iter().filter(|report| report.observed).count(),
            "in_progress": reports
                .iter()
                .filter(|report| {
                    report
                        .conditions
                        .iter()
                        .any(|condition| matches!(condition, Condition::InProgress { .. }))
                })
                .count(),
            "registrations": {
                "delivered": registrations.delivered,
                "committed": registrations.committed,
            },
        }),
        Outcome::Kept => json!({ "status": "kept" }),
        Outcome::Acknowledged => json!({ "status": "acknowledged" }),
        Outcome::Disposal { conditions } => json!({
            "status": "disposal",
            "conditions": conditions.iter().take(MAX_CONDITIONS).map(condition_json).collect::<Vec<_>>(),
            "conditions_omitted": conditions.len().saturating_sub(MAX_CONDITIONS),
        }),
        Outcome::Reconciliation { request, .. } => json!({
            "status": "reconciliation",
            "operation_id": request.operation_id.as_str(),
            "acceptance": request.acceptance,
            "items": request.items.len(),
            "accepted": request.accepted.len(),
            "paths": path_count(request),
        }),
        Outcome::Settled {
            settlement,
            requested,
        } => json!({
            "status": "settled",
            "released": settlement.released.len(),
            "requested": requested,
            "outcome": settlement.outcome,
        }),
        Outcome::Refused(why) => json!({ "status": "refused", "reason": bounded(why) }),
        Outcome::Unsettled {
            disposition,
            reason,
        } => {
            let mut unsettled = json!({ "status": "unsettled", "write": disposition });
            if let Some(reason) = reason {
                unsettled["reason"] = (*reason).into();
            }
            unsettled
        }
        Outcome::InProgress {
            operation_id,
            job,
            same_request,
        } => json!({
            "status": "refused",
            "reason": bounded(&in_progress_reason(outcome)),
            "in_progress": {
                "operation_id": operation_id.as_str(),
                "job": job,
                "same_request": same_request,
            },
        }),
    })
}

pub const REQUESTS: [&str; 3] = ["recovery_view", "recovery_obligations", "recovery_result"];

/// The code a records-only read answers with when the database cannot be
/// read, as before the read service answered it.
pub const READ_FAILED: &str = "recovery_failed";

/// The records-only side of a recovery session, on the protocol thread: the
/// composition and the engine whose retained outcomes it reads. It never
/// reads the database itself.
pub struct Session<'a> {
    pub composition: &'a Arc<Composition>,
    pub engine: &'a Engine,
}

/// How a records-only request is answered.
pub enum Answer {
    /// At once, from the engine.
    Now(Value),
    /// By the session's read service, which runs the validated read later.
    Read(Read),
}

impl Session<'_> {
    /// Validates one records-only request and answers it, or hands its
    /// database read to the read service; `Err` holds the error code and
    /// message.
    pub fn respond(
        &self,
        kind: &str,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Answer, (&'static str, String)> {
        match kind {
            "recovery_view" => self.view(object).map(Answer::Read),
            "recovery_obligations" => self.obligations(object).map(Answer::Read),
            "recovery_result" => self.result(object, id).map(Answer::Now),
            other => Err((
                "unsupported_message",
                format!("unsupported message type \"{other}\""),
            )),
        }
    }

    /// `{ "scope", "after"?: cursor, "reports"?: job id }`: one projection
    /// page, enriched by the reports of the `check` job `reports` of the same
    /// project, if given. Which operations a job owns is read when the page
    /// is read, so live work is not shown as interrupted.
    pub(crate) fn view(&self, object: &Map<String, Value>) -> Result<Read, (&'static str, String)> {
        let malformed = |message: &str| ("malformed_message", message.to_owned());
        let project = Project::parse(object.get("scope")).map_err(|m| malformed(&m))?;
        let after = match object.get("after") {
            None | Some(Value::Null) => None,
            Some(cursor) => {
                Some(Cursor::parse(cursor).ok_or_else(|| malformed("\"after\" is not a cursor"))?)
            }
        };
        // The check job's outcome is shared with the read, not copied: it
        // stays charged once, to that job.
        let retained = match object.get("reports") {
            None | Some(Value::Null) => None,
            Some(job) => {
                let job_id = job
                    .as_u64()
                    .filter(|id| *id <= MAX_INTEGER)
                    .ok_or_else(|| malformed("\"reports\" must be a job id"))?;
                let retained = self.retained(job_id)?;
                match retained.0.downcast_ref::<Outcome>() {
                    Some(Outcome::Checked { project: of, .. }) if *of == project.id => {}
                    _ => {
                        return Err((
                            "no_recovery_result",
                            format!("job {job_id} retained no reports of this project"),
                        ));
                    }
                }
                Some(retained)
            }
        };
        let composition = Arc::clone(self.composition);
        let observer = self.engine.observer();
        Ok(Box::new(move |store: &Store| {
            let reports: &[Report] = match retained.as_ref().and_then(|r| r.0.downcast_ref::<Outcome>()) {
                Some(Outcome::Checked { reports, .. }) => reports,
                _ => &[],
            };
            // Read only: which operations a job owns now; nothing is owned
            // for the view.
            let live = observer.owned_operations(store.generation());
            let page = projection::project(
                store,
                Some(project.id),
                &composition.root_label,
                project.access(),
                reports,
                &live,
                after.as_ref(),
                PAGE_BUDGET,
            )
            .map_err(|e| (READ_FAILED, e.to_string()))?;
            Ok(json!({ "type": "recovery_view", "page": page.to_json() }))
        }))
    }

    /// `{ "scope", "operation_id", "decision": "keep" | "accept", "offset"? }`:
    /// a page of what keeping, or accepting the current situation of, the
    /// adopted operation would relinquish now, with the digest of the
    /// complete list a confirmation names.
    pub(crate) fn obligations(&self, object: &Map<String, Value>) -> Result<Read, (&'static str, String)> {
        let malformed = |message: &str| ("malformed_message", message.to_owned());
        let project = Project::parse(object.get("scope")).map_err(|m| malformed(&m))?;
        let operation = object
            .get("operation_id")
            .and_then(Value::as_str)
            .and_then(OperationId::parse)
            .ok_or_else(|| malformed("\"operation_id\" must be an operation id"))?;
        let decision = match object.get("decision").and_then(Value::as_str) {
            Some("keep") => Decision::Keep,
            Some("accept") => Decision::Accept,
            _ => return Err(malformed("\"decision\" must be \"keep\" or \"accept\"")),
        };
        let offset = offset(object)?;
        let composition = Arc::clone(self.composition);
        Ok(Box::new(move |store: &Store| {
            let failed = |e: PersistenceError| (READ_FAILED, e.to_string());
            let record = owned(store, &composition.root_label, &project, &operation)
                .map_err(failed)?
                .ok_or_else(|| ("recovery_refused", NOT_OWNED.to_owned()))?;
            let derived = match decision {
                Decision::Keep => legacy::keepable(store, &operation),
                Decision::Accept => legacy::acceptable(store, &operation, project.access()),
            };
            let obligations = match derived {
                Ok(obligations) => obligations,
                Err(DurableError::Refused(why)) => return Err(("recovery_refused", why)),
                Err(error) => return Err((READ_FAILED, error.to_string())),
            };
            let total = obligations.len();
            if offset > total {
                return Err((
                    "malformed_message",
                    "\"offset\" is beyond the obligations".to_owned(),
                ));
            }
            let digest = obligations_digest(store, &record, decision, &obligations);
            let (page, next) = paged(obligations.iter().map(relinquished_json), offset, total);
            Ok(json!({
                "type": "recovery_obligations",
                "operation_id": operation.as_str(),
                "decision": decision.as_str(),
                "digest": digest,
                "total": total,
                "offset": offset,
                "obligations": page,
                "next": next,
            }))
        }))
    }

    /// `{ "job_id", "offset"? }`: a page of the reconciliation request the
    /// job retained, its items followed by its accepted obligations.
    fn result(
        &self,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
        self.result_at(
            object.get("job_id").and_then(Value::as_number),
            object.get("offset").map(Value::as_number),
            id,
        )
    }

    /// [`Session::result`] of its members as any decoding of the request
    /// reads them: `job_id`, the number it is if it is one, and `offset`,
    /// absent (`None`) or present as the number it is if it is one.
    pub(crate) fn result_at(
        &self,
        job_id: Option<&serde_json::Number>,
        offset: Option<Option<&serde_json::Number>>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
        let job_id = job_id
            .and_then(serde_json::Number::as_u64)
            .filter(|id| *id <= MAX_INTEGER)
            .ok_or_else(|| {
                (
                    "malformed_message",
                    "\"job_id\" must be a job id".to_owned(),
                )
            })?;
        let offset = match offset {
            None => 0,
            Some(number) => number
                .and_then(serde_json::Number::as_u64)
                .and_then(|offset| usize::try_from(offset).ok())
                .ok_or_else(|| {
                    (
                        "malformed_message",
                        "\"offset\" must be a non-negative integer".to_owned(),
                    )
                })?,
        };
        let retained = self.retained(job_id)?;
        let Some(Outcome::Reconciliation { project, request }) =
            retained.0.downcast_ref::<Outcome>()
        else {
            return Err((
                "no_recovery_result",
                format!("job {job_id} retained no reconciliation request"),
            ));
        };
        let (items, accepted) = (request.items.len(), request.accepted.len());
        let total = items + accepted;
        if offset > total {
            return Err((
                "malformed_message",
                "\"offset\" is beyond the request".to_owned(),
            ));
        }
        let entries = request
            .items
            .iter()
            .map(requested_item_json)
            .chain(request.accepted.iter().map(relinquished_json));
        let (page, next) = paged(entries, offset, total);
        let split = items.saturating_sub(offset).min(page.len());
        let (page_items, page_accepted) = page.split_at(split);
        Ok(json!({
            "type": "recovery_result",
            "id": id,
            "job_id": job_id,
            "project_id": project,
            "request": {
                "operation_id": request.operation_id.as_str(),
                "project_id": request.project_id,
                "root_label": request.root_label,
                "generation": request.generation,
                "acceptance": request.acceptance,
                "items": items,
                "accepted": accepted,
                "paths": path_count(request),
            },
            "offset": offset,
            "items": page_items,
            "accepted": page_accepted,
            "next": next,
        }))
    }

    fn retained(&self, job_id: u64) -> Result<Retained, (&'static str, String)> {
        retained_of(self.engine, job_id)?.ok_or_else(|| {
            (
                "no_recovery_result",
                format!("job {job_id} retained no recovery outcome"),
            )
        })
    }
}

fn offset(object: &Map<String, Value>) -> Result<usize, (&'static str, String)> {
    match object.get("offset") {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or_else(|| {
                (
                    "malformed_message",
                    "\"offset\" must be a non-negative integer".to_owned(),
                )
            }),
    }
}

/// What the terminal job `job_id` retained, if it is a recovery job.
fn retained_of(engine: &Engine, job_id: u64) -> Result<Option<Retained>, (&'static str, String)> {
    let job = engine.status(job_id).map_err(|UnknownJob { expired }| {
        let reason = if expired {
            "is no longer retained"
        } else {
            "was not issued by this worker session"
        };
        ("unknown_job", format!("job {job_id} {reason}"))
    })?;
    Ok(job
        .result
        .filter(|retained| job.kind == "recovery" && retained.0.is::<Outcome>()))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use super::*;

    /// The label of the fixture operations whose rounds are registered by the
    /// client at the job's gate (as a category deletion's are until L2): a
    /// generated operation's rounds are registered natively instead.
    const CLIENT_REGISTERED: &str = "Client-registered fixture";
    use crate::filesystem::workspace::tests::Scratch;
    use crate::jobs::{GateView, JobState, Limits, Snapshot, Work};
    use crate::persistence::records::{Effect, ItemOutcome, ItemState, NewItem, NewOperation, RetainedKind};
    use crate::persistence::WORKSPACE_TOKEN_KEY;
    use crate::persistence::tests::{GENERATION, database};
    use crate::protocol::{self, Identity, Jobs, MAX_MESSAGE_BYTES as FRAME_LIMIT};

    const SCHEMA: &str = include_str!("../../schema/effects.sql");
    const IDENTITY: Identity = Identity {
        name: "creatorcrate-native-worker",
        version: "0.1.0",
        target: "test-target",
        profile: "debug",
    };

    struct Fixture {
        _scratch: Scratch,
        db: PathBuf,
        composition: Arc<Composition>,
        engine: Engine,
        reads: crate::reads::Reads,
        submission: u64,
    }

    impl Fixture {
        /// Projects 7 and 8 with their directories, and an engine with
        /// `threads` execution threads.
        fn new(threads: usize) -> Fixture {
            Fixture::composed(threads, false)
        }

        /// With `production`, the composition's area is the reserved
        /// workspace of the projects root.
        fn composed(threads: usize, production: bool) -> Fixture {
            let fx = Fixture::unowned(threads, production);
            fx.engine.start_writer(&fx.db, GENERATION).unwrap();
            fx
        }

        /// As `new`, with an engine that admits gated specifications of up to
        /// 1 MiB, as the production composition's engine admits larger ones,
        /// so a gated continuation's specification claim can be selected.
        fn specified(threads: usize) -> Fixture {
            let limits = Limits {
                execution_threads: threads,
                specification_bytes: 1 << 20,
                affected_paths: 100,
                ..Limits::QUALIFICATION
            };
            let fx = Fixture::limited(false, limits);
            fx.engine.start_writer(&fx.db, GENERATION).unwrap();
            fx
        }

        /// As `composed`, without the write owner, which the test starts.
        fn unowned(threads: usize, production: bool) -> Fixture {
            Fixture::limited(
                production,
                Limits {
                    execution_threads: threads,
                    ..Limits::QUALIFICATION
                },
            )
        }

        fn limited(production: bool, limits: Limits) -> Fixture {
            let scratch = Scratch::new();
            let db = database(&scratch, "app.db", Some(SCHEMA));
            let projects = scratch.subdir("projects");
            for directory in ["7-p", "8-q"] {
                std::fs::create_dir(projects.join(directory)).unwrap();
            }
            let composition = if production {
                production_composition(&db, GENERATION, &projects).unwrap()
            } else {
                let native = scratch.subdir("native");
                Composition::open(&db, GENERATION, &projects, &native, "projects").unwrap()
            };
            let engine = Engine::new(limits).unwrap();
            // As the compositions do, the read service answers records-only
            // requests.
            let reads =
                crate::reads::Reads::start(&db, GENERATION, Arc::clone(engine.resources())).unwrap();
            Fixture {
                _scratch: scratch,
                db,
                composition: Arc::new(composition),
                engine,
                reads,
                submission: 0,
            }
        }

        fn store(&self) -> Store {
            Store::open_expecting(&self.db, GENERATION).unwrap()
        }

        /// An interrupted native operation of `project`: `executing`, its
        /// items planned and pending, as a record written before admission
        /// existed shows them, nothing of it on storage.
        fn seed(&self, n: u8, project: i64, items: u32, path: &str) -> OperationId {
            let id = OperationId::parse(&format!("{n:032x}")).unwrap();
            let mut store = self.store();
            store
                .write(|w| {
                    w.insert_operation(&NewOperation {
                        id: id.clone(),
                        label: CLIENT_REGISTERED.to_owned(),
                        project_id: Some(project),
                        root_label: "projects".to_owned(),
                        private_dir: crate::durable::private_dir(&id),
                        registration_context: None,
                    })?;
                    w.advance(&id, Phase::Preparing, Phase::Executing)?;
                    for ordinal in 0..items {
                        w.insert_item(
                            &id,
                            &NewItem {
                                ordinal,
                                effect: Effect::Publish,
                                path: format!("{path}{ordinal}"),
                                source_path: None,
                                registration_context: None,
                            },
                        )?;
                        w.admit_item(&id, ordinal)?;
                    }
                    Ok(())
                })
                .unwrap();
            store.close().unwrap();
            id
        }

        /// Records the items `ordinals` of `id` applied, as their calls returned.
        fn apply(&self, id: &OperationId, ordinals: std::ops::Range<u32>) {
            let mut store = self.store();
            store
                .write(|w| {
                    for ordinal in ordinals {
                        w.record_item(id, ordinal, &applied(None))?;
                    }
                    Ok(())
                })
                .unwrap();
            store.close().unwrap();
        }

        /// Admits a recovery job without waiting for it.
        fn start(&mut self, fields: Value) -> u64 {
            let Value::Object(job) = fields else {
                panic!("not an object");
            };
            let grant = job["project"].as_str().unwrap().to_owned();
            let request = parse(&job, &grant, &self.engine).unwrap();
            self.submission += 1;
            let work = work(&self.composition, request);
            self.engine.submit(self.submission, &grant, work).unwrap().id
        }

        /// The registration job `job` waits for, with its gate token.
        fn presented(&self, job: u64) -> (String, Registration) {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(GateView::Registration {
                    token,
                    registration,
                }) = self.engine.status(job).unwrap().gate
                {
                    return (token, registration);
                }
                assert!(std::time::Instant::now() < deadline, "job {job} presented nothing");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn settled(&self, job: u64) -> Snapshot {
            assert!(self.engine.wait_settled(Duration::from_secs(30)).settled());
            self.engine.status(job).unwrap()
        }

        /// Writes the round's receipt as the Node.js registration
        /// transaction does.
        fn commit(&self, registration: &Registration) {
            rusqlite::Connection::open(&self.db)
                .unwrap()
                .execute(
                    "INSERT INTO native_registration_receipts
                        (operation_id, registration_round, permit_token, reply, committed_at)
                     VALUES (?1, ?2, ?3, '{}', 1)",
                    rusqlite::params![
                        registration.operation_id,
                        registration.round,
                        registration.permit_token
                    ],
                )
                .unwrap();
        }

        /// Reports Node's attempt for the registration `job` waits for.
        fn report(&self, job: u64, attempt: Attempt) {
            let (token, registration) = self.presented(job);
            self.engine
                .registered(
                    job,
                    &token,
                    &registration.operation_id,
                    registration.round,
                    attempt,
                )
                .unwrap();
        }

        fn phase(&self, id: &OperationId) -> (Phase, Option<String>) {
            let record = self.store().operation(id).unwrap().unwrap();
            (record.phase, record.outcome)
        }

        /// Parses and admits a recovery job, then waits for it to settle.
        fn job(&mut self, fields: Value) -> Result<Snapshot, (&'static str, String)> {
            let Value::Object(job) = fields else {
                panic!("not an object");
            };
            let grant = job["project"].as_str().unwrap().to_owned();
            let request = parse(&job, &grant, &self.engine)?;
            self.submission += 1;
            let work = work(&self.composition, request);
            let admitted = self.engine.submit(self.submission, &grant, work).unwrap();
            assert!(self.engine.wait_settled(Duration::from_secs(30)).settled());
            Ok(self.engine.status(admitted.id).unwrap())
        }

        /// A `recovery_view`, validated as the protocol thread validates it
        /// and read here, as the read service reads it.
        fn view(&self, fields: Value) -> Result<Value, (&'static str, String)> {
            let session = Session {
                composition: &self.composition,
                engine: &self.engine,
            };
            let Value::Object(object) = fields else {
                panic!("not an object");
            };
            let read = session.view(&object)?;
            let store = Store::open_reader(&self.db, GENERATION).unwrap();
            let reply = store.read(read).unwrap();
            store.close().unwrap();
            reply
        }
    }

    fn applied(retained: Option<(&str, RetainedKind)>) -> ItemOutcome {
        ItemOutcome {
            state: ItemState::Applied,
            stage_name: None,
            stage_length: None,
            retained_slot: retained.map(|(slot, _)| slot.to_owned()),
            retained_kind: retained.map(|(_, kind)| kind),
            pending: true,
            detail: None,
        }
    }

    fn scope(project: i64, directory: &str, archived: bool) -> Value {
        json!({ "project_id": project, "directory": directory, "archived": archived })
    }

    fn recovery(project: i64, archived: bool, action: Value) -> Value {
        let directory = if project == 7 { "7-p" } else { "8-q" };
        let mut job = json!({
            "kind": "recovery",
            "project": project.to_string(),
            "scope": scope(project, directory, archived),
        });
        for (key, value) in action.as_object().unwrap() {
            job[key] = value.clone();
        }
        job
    }

    fn summary_of(job: &Snapshot) -> Value {
        summary(job.result.as_ref().expect("a retained outcome")).unwrap()
    }

    fn frame(value: &Value) -> Vec<u8> {
        let payload = serde_json::to_vec(value).unwrap();
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend(payload);
        frame
    }

    fn decode(mut out: &[u8]) -> Vec<Value> {
        let mut messages = Vec::new();
        while !out.is_empty() {
            let len = u32::from_be_bytes(out[..4].try_into().unwrap()) as usize;
            assert!(len <= FRAME_LIMIT);
            messages.push(serde_json::from_slice(&out[4..4 + len]).unwrap());
            out = &out[4 + len..];
        }
        messages
    }

    /// One protocol session over `frames`, with or without the recovery
    /// composition.
    fn session(fx: &Fixture, with_recovery: bool, frames: &[Value]) -> Vec<Value> {
        let roots = crate::staging::tests::Roots::new();
        serve_frames(fx, Some(&roots.staging), None, with_recovery, false, frames)
    }

    /// One session of the production shape: no staging, every job gated.
    fn production_session(fx: &Fixture, frames: &[Value]) -> Vec<Value> {
        serve_frames(fx, None, None, true, true, frames)
    }

    fn serve_frames(
        fx: &Fixture,
        staging: Option<&Arc<crate::staging::Staging>>,
        codec: Option<&Arc<crate::codec::Codec>>,
        with_recovery: bool,
        gated: bool,
        frames: &[Value],
    ) -> Vec<Value> {
        let frames = frames
            .iter()
            .map(|value| -> Box<dyn FnMut() -> Value + '_> { Box::new(|| value.clone()) })
            .collect();
        serve_paced(fx, staging, codec, with_recovery, gated, frames)
    }

    /// A session whose frames are built as they are delivered, each once the
    /// read service has served every read accepted before it, so a frame can
    /// wait for engine state and name what the session reported.
    fn serve_paced<'a>(
        fx: &'a Fixture,
        staging: Option<&Arc<crate::staging::Staging>>,
        codec: Option<&Arc<crate::codec::Codec>>,
        with_recovery: bool,
        gated: bool,
        frames: std::collections::VecDeque<Box<dyn FnMut() -> Value + 'a>>,
    ) -> Vec<Value> {
        let jobs = Jobs {
            engine: &fx.engine,
            staging,
            codec,
            recovery: with_recovery.then(|| protocol::Recovery {
                reads: &fx.reads,
                composition: &fx.composition,
            }),
            gated,
            retires: false,
        };
        let mut input = Paced {
            frames,
            current: Vec::new(),
            position: 0,
            reads: &fx.reads,
        };
        let mut out = Vec::new();
        let code = protocol::serve(&mut input, &mut out, &mut io::sink(), &IDENTITY, Some(&jobs));
        assert_eq!(code, 0);
        drop(jobs);
        decode(&out)
    }

    struct Paced<'a> {
        frames: std::collections::VecDeque<Box<dyn FnMut() -> Value + 'a>>,
        current: Vec<u8>,
        position: usize,
        reads: &'a crate::reads::Reads,
    }

    impl io::Read for Paced<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.position == self.current.len() {
                let Some(mut next) = self.frames.pop_front() else {
                    return Ok(0);
                };
                assert!(self.reads.wait_idle(Duration::from_secs(30)));
                self.current = frame(&next());
                self.position = 0;
            }
            let n = buf.len().min(self.current.len() - self.position);
            buf[..n].copy_from_slice(&self.current[self.position..self.position + n]);
            self.position += n;
            Ok(n)
        }
    }

    /// Archive and Watermark plans arrive at the gate, so `archive_staging`,
    /// `archive_create` and `watermark_create` exist only where every job is
    /// gated and the composition grants the roots and the codec. As this
    /// composition maps them, the private Archive staging
    /// executes as continuation steps, which wait for codec capacity holding
    /// no worker, while `archive_create` and `watermark_create` are still the
    /// outgoing synchronous bodies, which keep their workers while they wait:
    /// the composition is not yet one to accept with codec continuations.
    #[test]
    fn archive_jobs_are_admitted_only_by_the_gated_composition_with_its_codec() {
        let codec = Arc::new(crate::codec::tests::script("exit 64", Duration::from_secs(30)));
        let hello = json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs"] });
        for (kind, continuation) in [("archive_staging", true), ("archive_create", false), ("watermark_create", false)] {
            let fx = Fixture::specified(0);
            let submit = json!({
                "type": "job_submit", "id": 2, "submission": 1,
                "job": { "kind": kind, "project": "7" },
            });
            for (codec, with_recovery, gated) in [
                (Some(&codec), true, false),
                (None, true, true),
                (Some(&codec), false, true),
            ] {
                let replies = serve_frames(&fx, None, codec, with_recovery, gated, &[hello.clone(), submit.clone()]);
                assert_eq!(replies[1]["code"], "unsupported_job");
            }
            let replies = serve_frames(&fx, None, Some(&codec), true, true, &[hello.clone(), submit]);
            assert_eq!(replies[1]["state"], "queued");
            assert_eq!(fx.engine.status(1).unwrap().kind, kind);
            assert_eq!(fx.engine.executes_as_continuation(1), Some(continuation), "{kind}");
        }
    }

    /// A recovery request, view or obligations request refuses a long scope
    /// directory with its first bytes quoted, the truncation stated
    /// (`crate::specification::shown`) and its reason whole.
    #[test]
    fn a_long_scope_directory_is_quoted_bounded_in_each_refusal() {
        let fx = Fixture::new(0);
        let directory = format!("{}/x", "é".repeat(700));
        let hello = json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "recovery"] });
        let long = scope(7, &directory, false);
        let requests = [
            hello,
            json!({
                "type": "job_submit", "id": 2, "submission": 1,
                "job": recovery(7, false, json!({ "action": "check", "scope": long })),
            }),
            json!({ "type": "recovery_view", "id": 3, "scope": long }),
            json!({ "type": "recovery_obligations", "id": 4, "scope": long }),
        ];
        let replies = session(&fx, true, &requests);
        let expected = format!(
            "the project directory {:?} (truncated: the first 512 of 1402 bytes) is not one plain path component",
            "é".repeat(256)
        );
        for (reply, id) in replies[1..].iter().zip(2..) {
            assert_eq!(reply["type"], "error", "{reply}");
            assert_eq!(reply["id"], id);
            assert_eq!(reply["code"], "malformed_message");
            assert_eq!(reply["message"], expected);
        }
    }

    #[test]
    fn recovery_is_offered_only_by_its_composition_and_only_with_jobs() {
        let fx = Fixture::new(0);
        fx.seed(1, 7, 2, "out/a");
        let hello = |capabilities: Value| json!({ "type": "hello", "protocol": 3, "capabilities": capabilities });
        // A records-only view never opens the project directory.
        let view = |id: u64, directory: &str| json!({ "type": "recovery_view", "id": id, "scope": scope(7, directory, false) });
        let submit = json!({
            "type": "job_submit", "id": 3, "submission": 1,
            "job": recovery(7, false, json!({ "action": "check" })),
        });

        let requests = [
            hello(json!(["jobs", "recovery"])),
            view(2, "7-p"),
            submit.clone(),
        ];
        let without = session(&fx, false, &requests);
        assert_eq!(without[0]["capabilities"], json!(["jobs"]));
        assert_eq!(without[1]["code"], "unsupported_message");
        assert_eq!(without[2]["code"], "unsupported_job");

        let alone = session(
            &fx,
            true,
            &[hello(json!(["recovery"])), view(2, "7-p"), submit],
        );
        assert_eq!(alone[0]["capabilities"], json!([]));
        assert_eq!(alone[1]["code"], "unsupported_message");
        assert_eq!(alone[2]["code"], "unsupported_message");

        let read = |kind: &str, id: u64, read_id: u64| json!({ "type": kind, "id": id, "read_id": read_id });
        let requests = [
            hello(json!(["recovery", "jobs"])),
            view(2, "no-such-directory"),
            read("read_query", 3, 1),
            view(4, ".."),
            read("read_release", 5, 1),
            read("read_query", 6, 1),
            read("read_query", 7, 9),
        ];
        let granted = session(&fx, true, &requests);
        assert_eq!(granted[0]["capabilities"], json!(["jobs", "recovery"]));
        // Accepted at once; the page is the read's result.
        assert_eq!(
            granted[1],
            json!({ "type": "read", "id": 2, "read_id": 1, "state": "pending" })
        );
        assert_eq!(granted[2]["type"], "read");
        assert_eq!(granted[2]["id"], 3);
        assert_eq!(granted[2]["state"], "completed");
        assert_eq!(granted[2]["result"]["type"], "recovery_view");
        let page = &granted[2]["result"]["page"];
        assert_eq!(page["entries"].as_array().unwrap().len(), 1);
        let entry = &page["entries"][0];
        assert_eq!(entry["storage"], json!({ "state": "not_observed" }));
        assert_eq!(entry["items"].as_array().unwrap().len(), 2);
        // Validation still refuses at once, before any read is accepted.
        assert_eq!(granted[3]["code"], "malformed_message");
        assert_eq!(granted[3]["id"], 4);
        assert_eq!(
            granted[4],
            json!({ "type": "read", "id": 5, "read_id": 1, "state": "released" })
        );
        assert_eq!(granted[5]["code"], "read_expired");
        assert_eq!(granted[6]["code"], "unknown_read");
        assert_eq!(fx.engine.resources().in_use(crate::jobs::Resource::Reads), crate::jobs::Need::default());
    }

    #[test]
    fn a_check_reports_what_it_observed_and_its_reports_enrich_the_view() {
        let mut fx = Fixture::new(1);
        let id = fx.seed(1, 7, 2, "out/a");

        // Archived: the native pass is withheld, so the interrupted record is
        // not even classified.
        let archived = fx
            .job(recovery(7, true, json!({ "action": "check" })))
            .unwrap();
        assert_eq!(archived.state, JobState::Succeeded);
        assert_eq!(summary_of(&archived)["native_pass"], "withheld_archived");
        assert_eq!(fx.phase(&id), (Phase::Executing, None));

        let checked = fx
            .job(recovery(7, false, json!({ "action": "check" })))
            .unwrap();
        assert_eq!(checked.state, JobState::Succeeded);
        assert_eq!(
            summary_of(&checked),
            json!({
                "status": "checked", "native_pass": "ran",
                "operations": 1, "settled": 0, "observed": 1, "in_progress": 0,
                "registrations": { "delivered": 0, "committed": 0 },
                "entries": {
                    "entered": 0, "settled": 0, "deferred": 0, "lost": 0,
                    "issued": 0, "replayed": 0, "conditions_omitted": 0,
                },
            })
        );
        assert_eq!(fx.phase(&id), (Phase::Attention, None));

        let scope7 = scope(7, "7-p", false);
        let plain = fx.view(json!({ "scope": scope7 })).unwrap();
        let enriched = fx
            .view(json!({ "scope": scope7, "reports": checked.id }))
            .unwrap();
        let entry = |page: &Value| page["page"]["entries"][0].clone();
        assert_eq!(entry(&plain)["storage"], json!({ "state": "not_observed" }));
        // The pass's observation survives the transport.
        assert_eq!(entry(&enriched)["storage"], json!({ "state": "answered" }));
        assert_eq!(entry(&enriched)["standing"], "active");
        assert_eq!(entry(&enriched)["actions"], json!(["check_again", "keep"]));
        assert_eq!(
            entry(&enriched)["items"][0]["conditions"],
            json!(["uncertain"])
        );
        assert_eq!(entry(&enriched)["items"][0]["pending"], true);

        // Reports enrich only the project they were made for.
        let foreign = fx.view(json!({ "scope": scope(8, "8-q", false), "reports": checked.id }));
        assert_eq!(foreign.unwrap_err().0, "no_recovery_result");
        let unknown = fx.view(json!({ "scope": scope7, "reports": 999 }));
        assert_eq!(unknown.unwrap_err().0, "unknown_job");
    }

    #[test]
    fn dispatch_binds_the_trusted_scope_and_withholds_archived_mutations() {
        let mut fx = Fixture::new(1);
        let id = fx.seed(1, 7, 1, "out/a");
        fx.job(recovery(7, false, json!({ "action": "check" })))
            .unwrap();
        let op = id.as_str();

        // A directory that is not one plain component, or a grant other than
        // the scope's project, is refused before admission.
        for directory in ["", ".", "..", "../8-q", "7-p/x", "/7-p", "7-p\\x", "a\0b"] {
            let mut job = recovery(7, false, json!({ "action": "check" }));
            job["scope"]["directory"] = json!(directory);
            assert_eq!(
                fx.job(job).unwrap_err().0,
                "malformed_message",
                "{directory:?}"
            );
        }
        let mut job = recovery(7, false, json!({ "action": "check" }));
        job["project"] = json!("8");
        assert_eq!(fx.job(job).unwrap_err().0, "malformed_message");

        let refused = |job: &Snapshot, why: &str| {
            assert!(
                matches!(&job.state, JobState::Failed(message) if message.starts_with("refused:")),
                "{job:?}"
            );
            let summary = summary_of(job);
            assert_eq!(summary["status"], "refused");
            assert!(
                summary["reason"].as_str().unwrap().contains(why),
                "{summary}"
            );
        };
        // Another project's scope never reaches this project's record.
        let keep = json!({ "action": "keep", "operation_id": op });
        refused(
            &fx.job(recovery(8, false, keep.clone())).unwrap(),
            NOT_OWNED,
        );
        // An archived project is refused mutations and scans at dispatch.
        let dispose =
            json!({ "action": "dispose", "operation_id": op, "ordinal": 0, "mode": "file" });
        refused(
            &fx.job(recovery(7, true, dispose)).unwrap(),
            ARCHIVED_MUTATION,
        );
        let reconcile = json!({ "action": "reconcile", "operation_id": op });
        refused(
            &fx.job(recovery(7, true, reconcile.clone())).unwrap(),
            ARCHIVED_SCAN,
        );
        // The accepted functions decide the rest.
        let legacy_only = "not an adopted legacy operation";
        refused(&fx.job(recovery(7, false, reconcile)).unwrap(), legacy_only);
        let digest = json!({ "action": "keep", "operation_id": op, "obligations": "0".repeat(32) });
        let listed = "relinquishes no listed obligations";
        refused(&fx.job(recovery(7, false, digest)).unwrap(), listed);
        assert_eq!(fx.phase(&id), (Phase::Attention, None));

        // Records-only decisions stay available on an archived project.
        let kept = fx.job(recovery(7, true, keep)).unwrap();
        assert_eq!(kept.state, JobState::Succeeded);
        assert_eq!(summary_of(&kept), json!({ "status": "kept" }));
        assert_eq!(fx.phase(&id), (Phase::Settled, Some("kept".to_owned())));
        let acknowledge = json!({ "action": "acknowledge", "operation_id": op });
        let acknowledged = fx.job(recovery(7, true, acknowledge.clone())).unwrap();
        assert_eq!(
            summary_of(&acknowledged),
            json!({ "status": "acknowledged" })
        );
        let seen = "not an unacknowledged resolved notice";
        refused(&fx.job(recovery(7, true, acknowledge)).unwrap(), seen);

        // A settlement names a request a job retained, never another result.
        let settle = json!({
            "action": "settle", "request_job": kept.id, "coverage": "",
            "project_coverage": "complete",
        });
        let settle = fx.job(recovery(7, false, settle));
        assert_eq!(settle.unwrap_err().0, "no_recovery_result");
    }

    #[test]
    fn a_settlement_of_the_most_paths_still_fits_one_frame() {
        let mut job = recovery(
            7,
            false,
            json!({
                "action": "settle", "request_job": MAX_INTEGER,
                "coverage": "i".repeat(MAX_SETTLEMENT_PATHS), "project_coverage": "incomplete",
            }),
        );
        job["project"] = json!(MAX_INTEGER.to_string());
        job["scope"] = scope(
            MAX_INTEGER as i64,
            &"\u{1}".repeat(MAX_DIRECTORY_BYTES),
            false,
        );
        let request = json!({
            "type": "job_submit", "id": MAX_INTEGER, "submission": MAX_INTEGER, "job": job,
        });
        assert!(serde_json::to_vec(&request).unwrap().len() <= FRAME_LIMIT);
    }

    #[test]
    fn views_stay_within_one_message_and_resume_until_complete() {
        let fx = Fixture::new(0);
        let long = format!("{}/", "\u{1}".repeat(1000));
        for n in 1..=6 {
            fx.seed(n, 7, 40, &long);
        }
        let mut after = Value::Null;
        let mut seen = Vec::new();
        let mut pages = 0;
        loop {
            let reply = fx
                .view(json!({ "scope": scope(7, "7-p", false), "after": after }))
                .unwrap();
            assert!(serde_json::to_vec(&reply).unwrap().len() <= FRAME_LIMIT);
            pages += 1;
            for entry in reply["page"]["entries"].as_array().unwrap() {
                let operation = entry["operation_id"].as_str().unwrap().to_owned();
                for item in entry["items"].as_array().unwrap() {
                    seen.push((operation.clone(), item["ordinal"].as_u64().unwrap()));
                }
            }
            after = reply["page"]["next"].clone();
            if after.is_null() {
                break;
            }
        }
        assert!(pages > 1, "{pages}");
        let mut expected: Vec<(String, u64)> = (1..=6u8)
            .flat_map(|n| (0..40).map(move |ordinal| (format!("{n:032x}"), ordinal)))
            .collect();
        expected.sort();
        seen.sort();
        assert_eq!(seen, expected);
    }

    /// Every entry beneath `dir`, relative to it, with file contents.
    fn tree(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().to_owned();
            if path.is_dir() {
                entries.push((name.clone(), None));
                entries.extend(
                    tree(&path)
                        .into_iter()
                        .map(|(inner, bytes)| (name.join(inner), bytes)),
                );
            } else {
                entries.push((name, Some(std::fs::read(&path).unwrap())));
            }
        }
        entries.sort();
        entries
    }

    /// The production composition over a connection of its own.
    fn production_composition(
        db: &Path,
        generation: &str,
        projects: &Path,
    ) -> io::Result<Composition> {
        let mut store = Store::open_expecting(db, generation).unwrap();
        let composition = Composition::open_production(&mut store, db, projects);
        store.close().unwrap();
        composition
    }

    fn database_token(db: &Path) -> Option<String> {
        let store = Store::open(db).unwrap();
        let token = store.workspace_token().unwrap();
        store.close().unwrap();
        token
    }

    fn marker_of(token: &str) -> String {
        format!("{MARKER_PREFIX}{token}\n")
    }

    #[test]
    fn the_reserved_workspace_is_bound_once_and_reopened_only_by_its_token() {
        let scratch = Scratch::new();
        let db = database(&scratch, "app.db", Some(SCHEMA));
        let projects = scratch.subdir("projects");
        let reserved = projects.join(RESERVED_WORKSPACE);
        let open = |native: &Path| Composition::open(&db, GENERATION, &projects, native, "projects");

        // The first start binds: a token in the database, then the workspace,
        // created owner-only, with the same token in its marker.
        assert_eq!(database_token(&db), None);
        production_composition(&db, GENERATION, &projects).unwrap();
        let token = database_token(&db).expect("the binding persisted its token");
        assert!(is_workspace_token(&token));
        let metadata = std::fs::symlink_metadata(&reserved).unwrap();
        assert!(metadata.is_dir());
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o777,
            0o700
        );
        let marker = std::fs::read(reserved.join(WORKSPACE_MARKER)).unwrap();
        assert_eq!(marker, marker_of(&token).as_bytes());
        assert_eq!(marker.len(), MARKER_BYTES);

        // Later starts reopen it as it is, also after the generation rotated:
        // the binding is the database's, not its generation's.
        production_composition(&db, GENERATION, &projects).unwrap();
        let rotated = "fedcba9876543210fedcba9876543210";
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute(
                "UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'",
                [rotated],
            )
            .unwrap();
        production_composition(&db, rotated, &projects).unwrap();
        assert_eq!(database_token(&db).as_deref(), Some(token.as_str()));
        assert_eq!(std::fs::read(reserved.join(WORKSPACE_MARKER)).unwrap(), marker);

        // Only the production composition grants it, under no other name or
        // letter case; no other nesting is accepted either.
        std::fs::create_dir(projects.join("other")).unwrap();
        std::fs::create_dir(reserved.join("nested")).unwrap();
        for native in [
            reserved.clone(),
            projects.join("other/../.creatorcrate-native"),
            projects.join(".CreatorCrate-Native"),
            projects.join("other"),
            reserved.join("nested"),
            projects.clone(),
        ] {
            let error = open(&native).err().expect("unauthorized nesting is refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{native:?}");
        }
        std::fs::remove_dir(reserved.join("nested")).unwrap();
        // Nor through a link of another name, from a projects root the
        // reserved workspace does not belong to.
        let qualification = scratch.subdir("qualification");
        let alias = scratch.path.join("alias");
        std::os::unix::fs::symlink(&reserved, &alias).unwrap();
        let error = Composition::open(&db, GENERATION, &qualification, &alias, "projects")
            .err()
            .expect("a link to the reserved workspace is refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("only by the production composition"), "{error}");
        std::fs::remove_file(&alias).unwrap();

        // Unrecorded contents of the bound workspace, whatever their names,
        // stay untouched through a whole recovery pass.
        let unrecorded = reserved.join(format!("op-{:032x}", 0xabc));
        std::fs::create_dir(&unrecorded).unwrap();
        std::fs::write(unrecorded.join("kept"), b"original").unwrap();
        std::fs::create_dir(reserved.join("native-1-2")).unwrap();
        std::fs::write(reserved.join("unknown"), b"foreign").unwrap();
        let before = tree(&reserved);
        let composition = Arc::new(production_composition(&db, rotated, &projects).unwrap());
        let engine = Engine::new(Limits {
            execution_threads: 1,
            ..Limits::QUALIFICATION
        })
        .unwrap();
        std::fs::create_dir(projects.join("7-p")).unwrap();
        let check = recovery(7, false, json!({ "action": "check" }));
        let request = parse(check.as_object().unwrap(), "7", &engine).unwrap();
        engine
            .submit(1, "7", Work::Recovery { composition, request })
            .unwrap();
        assert!(engine.wait_settled(Duration::from_secs(30)).settled());
        assert_eq!(engine.status(1).unwrap().state, JobState::Succeeded);
        assert_eq!(tree(&reserved), before);

        // No project names the reserved workspace, in any letter case.
        for directory in [RESERVED_WORKSPACE, ".CreatorCrate-Native"] {
            let error = Project::parse(Some(&scope(7, directory, false))).unwrap_err();
            assert!(error.contains("reserved native workspace"), "{error}");
        }
    }

    /// The original defect: an existing `.creatorcrate-native` whose entries
    /// carry the names a record's private directory and retention slot would
    /// have. Without a binding to this database no composition is granted
    /// over it, so no recovery job can reattach, restore or remove anything
    /// in it, and nothing is adopted, created or changed while refusing.
    #[test]
    fn a_workspace_the_database_is_not_bound_to_is_refused_and_left_as_it_is() {
        let fx = Fixture::new(0);
        let projects = fx._scratch.path.join("projects");
        let reserved = projects.join(RESERVED_WORKSPACE);
        let id = fx.seed(1, 7, 1, "out/a");
        let refused_with = |generation: &str, expected: &str| {
            let error = production_composition(&fx.db, generation, &projects)
                .err()
                .expect("the workspace is refused");
            assert!(error.to_string().contains(expected), "{error}");
        };

        // No token, workspace absent, but a native operation of the production
        // root label exists: it could only have used an earlier workspace, so
        // nothing is bound and nothing is created.
        refused_with(GENERATION, "already exist");
        assert_eq!(database_token(&fx.db), None);
        assert!(std::fs::symlink_metadata(&reserved).is_err());

        // No token, workspace present, even empty: never adopted.
        std::fs::create_dir(&reserved).unwrap();
        refused_with(GENERATION, "never adopted, even an empty one");
        assert_eq!(std::fs::read_dir(&reserved).unwrap().count(), 0);
        // Namesake contents: the record's private directory and a slot name.
        let private = reserved.join(crate::durable::private_dir(&id));
        std::fs::create_dir(&private).unwrap();
        std::fs::write(private.join("out-a0"), b"unrelated").unwrap();
        std::fs::create_dir(reserved.join("native-1-2")).unwrap();
        std::fs::write(reserved.join("native-1-2/original"), b"unrelated").unwrap();
        let before = tree(&reserved);
        refused_with(GENERATION, "never adopted");
        assert_eq!(database_token(&fx.db), None);

        // A database bound to some workspace, and this one's marker missing,
        // malformed, a link, a project's marker, or another database's token.
        let token = "ab".repeat(32);
        rusqlite::Connection::open(&fx.db)
            .unwrap()
            .execute(
                "INSERT INTO app_meta (key, value) VALUES (?1, ?2)",
                [WORKSPACE_TOKEN_KEY, &token],
            )
            .unwrap();
        let marker = reserved.join(WORKSPACE_MARKER);
        let cases: [(&dyn Fn(), &str); 5] = [
            (&|| {}, "no ownership marker"),
            (&|| std::fs::write(&marker, format!("creatorcrate-owner/1 {token}\n")).unwrap(), "is malformed"),
            (&|| std::fs::write(&marker, &marker_of(&token)[..40]).unwrap(), "is malformed"),
            (&|| std::os::unix::fs::symlink(private.join("out-a0"), &marker).unwrap(), "symbolic link"),
            (&|| std::fs::write(&marker, marker_of(&"cd".repeat(32))).unwrap(), "another database"),
        ];
        for (setup, expected) in cases {
            setup();
            let before = tree(&reserved);
            refused_with(GENERATION, expected);
            assert_eq!(tree(&reserved), before, "{expected}");
            std::fs::remove_file(&marker).ok();
        }
        assert_eq!(tree(&reserved), before);
        assert_eq!(fx.phase(&id), (Phase::Executing, None));
        assert_eq!(database_token(&fx.db).as_deref(), Some(token.as_str()));

        // The matching marker grants it; the namesakes stay as they are.
        std::fs::write(&marker, marker_of(&token)).unwrap();
        production_composition(&fx.db, GENERATION, &projects).unwrap();
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(tree(&reserved), before);

        // A bound workspace that is gone, or replaced by a link or a file, is
        // neither recreated nor followed.
        std::fs::rename(&reserved, fx._scratch.path.join("set-aside")).unwrap();
        refused_with(GENERATION, "never recreated");
        assert!(std::fs::symlink_metadata(&reserved).is_err());
        let elsewhere = fx._scratch.subdir("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, &reserved).unwrap();
        refused_with(GENERATION, "without following a link");
        std::fs::remove_file(&reserved).unwrap();
        std::fs::write(&reserved, b"file").unwrap();
        refused_with(GENERATION, "without following a link");
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(fx.phase(&id), (Phase::Executing, None));
    }

    /// The first binding writes the database, then the workspace, then its
    /// marker. Whatever an interruption left, later starts refuse it and keep
    /// it: a token whose workspace was never created, a workspace without its
    /// marker, or a marker cut short.
    #[test]
    fn an_interrupted_first_binding_is_refused_and_kept() {
        let scratch = Scratch::new();
        let db = database(&scratch, "app.db", Some(SCHEMA));
        let projects = scratch.subdir("projects");
        let reserved = projects.join(RESERVED_WORKSPACE);
        let mut store = Store::open_expecting(&db, GENERATION).unwrap();
        let token = store.bind_workspace(PRODUCTION_ROOT_LABEL).unwrap();
        // A second binding of the same database is refused.
        assert!(matches!(
            store.bind_workspace(PRODUCTION_ROOT_LABEL),
            Err(PersistenceError::Conflict(_))
        ));
        store.close().unwrap();

        let refused_with = |expected: &str| {
            let error = production_composition(&db, GENERATION, &projects)
                .err()
                .expect("the incomplete binding is refused");
            assert!(error.to_string().contains(expected), "{error}");
            assert_eq!(database_token(&db).as_deref(), Some(token.as_str()));
        };
        refused_with("never recreated");
        assert!(std::fs::symlink_metadata(&reserved).is_err());
        std::fs::create_dir(&reserved).unwrap();
        refused_with("no ownership marker");
        std::fs::write(reserved.join(WORKSPACE_MARKER), &marker_of(&token)[..60]).unwrap();
        std::fs::write(reserved.join("partial"), b"kept").unwrap();
        let before = tree(&reserved);
        refused_with("is malformed");
        assert_eq!(tree(&reserved), before);
    }

    /// An admitted job executes and records through the session's write
    /// owner while nothing reads the session's stdout: its authorization
    /// reached the engine from a protected exchange, and neither its
    /// execution nor its database write waited for output.
    #[test]
    fn an_admitted_job_executes_and_records_while_the_session_output_is_stalled() {
        use crate::protocol::wire::{FdInput, FdOutput};
        use std::io::{Read as _, Write as _};
        let fx = Fixture::composed(1, true);
        let id = fx.seed(1, 7, 1, "out/a");
        let jobs = Jobs {
            engine: &fx.engine,
            staging: None,
            codec: None,
            recovery: Some(protocol::Recovery {
                reads: &fx.reads,
                composition: &fx.composition,
            }),
            gated: true,
            retires: false,
        };
        let (session_input, mut requests) = io::pipe().unwrap();
        let (mut replies, session_output) = io::pipe().unwrap();
        let send = |requests: &mut io::PipeWriter, value: Value| {
            let payload = serde_json::to_vec(&value).unwrap();
            requests.write_all(&(payload.len() as u32).to_be_bytes()).unwrap();
            requests.write_all(&payload).unwrap();
        };
        let mut receive = || {
            let mut header = [0u8; 4];
            replies.read_exact(&mut header).unwrap();
            let mut payload = vec![0u8; u32::from_be_bytes(header) as usize];
            replies.read_exact(&mut payload).unwrap();
            serde_json::from_slice::<Value>(&payload).unwrap()
        };
        std::thread::scope(|scope| {
            let session = scope.spawn(|| {
                let mut input = FdInput(session_input);
                let mut output = FdOutput::over(session_output).unwrap();
                protocol::serve(&mut input, &mut output, &mut io::sink(), &IDENTITY, Some(&jobs))
            });
            send(&mut requests, json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "recovery", "correlated"] }));
            assert_eq!(receive()["capabilities"], json!(["jobs", "recovery", "correlated"]));
            send(&mut requests, json!({
                "type": "job_submit", "id": 2, "submission": 1,
                "job": recovery(7, false, json!({ "action": "check" })),
            }));
            let admitted = receive();
            let owner = admitted["owner"].as_str().unwrap().to_owned();
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let token = loop {
                if let Some(crate::jobs::GateView::Waiting { token, .. }) = fx.engine.status(1).unwrap().gate {
                    break token;
                }
                assert!(std::time::Instant::now() < deadline, "job 1 never waited");
                std::thread::sleep(Duration::from_millis(1));
            };
            // Two replies that fill the pipe: the writer stalls in the second.
            for id in [3, 4] {
                send(&mut requests, json!({ "type": "ping", "id": id, "payload": "x".repeat(60_000) }));
            }
            std::thread::sleep(Duration::from_millis(200));
            send(&mut requests, json!({
                "type": "job_proceed", "id": 5, "job_id": 1, "owner": owner,
                "token": token, "offset": 0, "proceed": true,
            }));
            assert!(fx.engine.wait_settled(Duration::from_secs(30)).settled());
            assert_eq!(fx.engine.status(1).unwrap().state, JobState::Succeeded);
            assert_eq!(fx.phase(&id), (Phase::Attention, None), "recorded by the write owner");
            let summary = fx.engine.summary();
            assert_eq!((summary.running, summary.writing, summary.issuing), (0, 0, 0));
            // Only now is the output read: the stalled replies, then the
            // authorization's own reply. The two filling replies were built
            // side by side, so either may come first.
            let mut filling = [receive()["id"].as_u64(), receive()["id"].as_u64()];
            filling.sort_unstable();
            assert_eq!(filling, [Some(3), Some(4)]);
            let proceeded = receive();
            assert_eq!(proceeded["id"], 5);
            assert_eq!(proceeded["gate"], json!({ "state": "authorized" }));
            drop(requests);
            assert_eq!(session.join().unwrap(), 0);
        });
    }

    /// An owned recovery job's retained reconciliation request is paged as
    /// protected bulk while all eight ordinary exchanges are held (the next
    /// ordinary request is refused as overload), and its page is exactly
    /// the one the records-only answer gives; unowned paging stays
    /// ordinary, and another job's owner is refused.
    #[test]
    fn owned_recovery_paging_is_served_while_every_ordinary_exchange_is_held() {
        use crate::protocol::wire::{FdInput, FdOutput};
        use std::io::{Read as _, Write as _};
        let fx = Fixture::composed(1, true);
        let id = fx.seed(1, 7, 3, "out/a");
        // Recorded in another generation: a historical native operation,
        // which "accept current situation" reconciles.
        let other = "f".repeat(32);
        assert_ne!(other, GENERATION);
        rusqlite::Connection::open(&fx.db)
            .unwrap()
            .execute(
                "UPDATE native_operations SET generation = ?1 WHERE operation_id = ?2",
                rusqlite::params![other, id.as_str()],
            )
            .unwrap();
        let records = Session {
            composition: &fx.composition,
            engine: &fx.engine,
        };
        let obligations = json!({ "scope": scope(7, "7-p", false), "operation_id": id.as_str(), "decision": "accept" });
        let read = records.obligations(obligations.as_object().unwrap()).unwrap();
        let store = Store::open_reader(&fx.db, GENERATION).unwrap();
        let page = store.read(read).unwrap().unwrap();
        store.close().unwrap();
        let digest = page["digest"].as_str().unwrap().to_owned();

        let jobs = Jobs {
            engine: &fx.engine,
            staging: None,
            codec: None,
            recovery: Some(protocol::Recovery {
                reads: &fx.reads,
                composition: &fx.composition,
            }),
            gated: true,
            retires: false,
        };
        let (session_input, mut requests) = io::pipe().unwrap();
        let (mut replies, session_output) = io::pipe().unwrap();
        let send = |requests: &mut io::PipeWriter, value: Value| {
            let payload = serde_json::to_vec(&value).unwrap();
            requests.write_all(&(payload.len() as u32).to_be_bytes()).unwrap();
            requests.write_all(&payload).unwrap();
        };
        let mut receive = || {
            let mut header = [0u8; 4];
            replies.read_exact(&mut header).unwrap();
            let mut payload = vec![0u8; u32::from_be_bytes(header) as usize];
            replies.read_exact(&mut payload).unwrap();
            serde_json::from_slice::<Value>(&payload).unwrap()
        };
        std::thread::scope(|scope| {
            let session = scope.spawn(|| {
                let mut input = FdInput(session_input);
                let mut output = FdOutput::over(session_output).unwrap();
                protocol::serve(&mut input, &mut output, &mut io::sink(), &IDENTITY, Some(&jobs))
            });
            send(&mut requests, json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "recovery", "correlated"] }));
            assert_eq!(receive()["capabilities"], json!(["jobs", "recovery", "correlated"]));
            let accept = json!({ "action": "accept_current_situation", "operation_id": id.as_str(), "obligations": digest });
            send(&mut requests, json!({ "type": "job_submit", "id": 2, "submission": 1, "job": recovery(7, false, accept) }));
            let admitted = receive();
            let owner = admitted["owner"].as_str().unwrap().to_owned();
            let job = admitted["job_id"].as_u64().unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let token = loop {
                if let Some(GateView::Waiting { token, .. }) = fx.engine.status(job).unwrap().gate {
                    break token;
                }
                assert!(std::time::Instant::now() < deadline, "the job never waited");
                std::thread::sleep(Duration::from_millis(1));
            };
            send(&mut requests, json!({
                "type": "job_proceed", "id": 3, "job_id": job, "owner": owner,
                "token": token, "offset": 0, "proceed": true,
            }));
            assert_eq!(receive()["id"], 3);
            assert!(fx.engine.wait_settled(Duration::from_secs(30)).settled());
            assert_eq!(fx.engine.status(job).unwrap().state, JobState::Succeeded);
            let Answer::Now(expected) = records
                .respond("recovery_result", json!({ "job_id": job }).as_object().unwrap(), 30)
                .unwrap()
            else {
                panic!("answered at once")
            };
            assert_eq!(expected["type"], "recovery_result");
            assert!(expected["request"]["items"].as_u64().unwrap() > 0, "{expected}");

            // Hold every ordinary exchange: a filling reply is written, the
            // next stalls the writer inside it, seven more wait behind it.
            for id in [10, 11] {
                send(&mut requests, json!({ "type": "ping", "id": id, "payload": "x".repeat(60_000) }));
            }
            std::thread::sleep(Duration::from_millis(300));
            for id in 12..=18 {
                send(&mut requests, json!({ "type": "ping", "id": id }));
            }
            send(&mut requests, json!({ "type": "ping", "id": 19 }));
            std::thread::sleep(Duration::from_millis(200));
            send(&mut requests, json!({ "type": "recovery_result", "id": 30, "job_id": job, "owner": owner }));
            std::thread::sleep(Duration::from_millis(300));
            let mut order: Vec<Value> = (0..11).map(|_| receive()).collect();
            let mut filling = [order[0]["id"].as_u64(), order[1]["id"].as_u64()];
            filling.sort_unstable();
            assert_eq!(filling, [Some(10), Some(11)]);
            assert_eq!((&order[2]["code"], &order[2]["exchange"]), (&json!("exchange_capacity"), &json!(19)));
            assert_eq!(order[3], expected, "the protected page, exactly, before any held ordinary reply");
            let mut ordinary: Vec<u64> = order.drain(4..).map(|reply| reply["id"].as_u64().unwrap()).collect();
            ordinary.sort_unstable();
            assert_eq!(ordinary, (12..=18).collect::<Vec<_>>());

            // Unowned paging stays ordinary and answers the same page;
            // another job's owner is refused, never served.
            send(&mut requests, json!({ "type": "recovery_result", "id": 31, "job_id": job }));
            let mut unowned = receive();
            assert_eq!(unowned["id"], 31);
            unowned["id"] = json!(30);
            assert_eq!(unowned, expected);
            send(&mut requests, json!({ "type": "recovery_result", "id": 32, "job_id": job + 1, "owner": owner }));
            assert_eq!(receive()["code"], "owner_mismatch");
            drop(requests);
            assert_eq!(session.join().unwrap(), 0);
        });
    }

    #[test]
    fn a_gated_recovery_job_acts_only_once_it_is_proceeded() {
        let fx = Fixture::composed(1, true);
        let id = fx.seed(1, 7, 1, "out/a");
        let hello = json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "recovery"] });
        let submit = |request: u64, submission: u64, extra: Value| {
            let mut frame = json!({
                "type": "job_submit", "id": request, "submission": submission,
                "job": recovery(7, false, json!({ "action": "check" })),
            });
            for (key, value) in extra.as_object().unwrap() {
                frame[key] = value.clone();
            }
            frame
        };
        let token = |job: u64| {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(crate::jobs::GateView::Waiting { token, .. }) =
                    fx.engine.status(job).unwrap().gate
                {
                    break token;
                }
                assert!(std::time::Instant::now() < deadline, "job {job} never waited");
                std::thread::sleep(Duration::from_millis(1));
            }
        };

        let replies = production_session(
            &fx,
            &[
                hello.clone(),
                submit(2, 1, json!({ "specification": { "bytes": 1 } })),
                submit(3, 1, json!({})),
            ],
        );
        assert_eq!(replies[1]["code"], "malformed_message");
        assert_eq!(replies[2]["state"], "queued");
        // Selected and holding its project grant, the job has done nothing.
        let first = token(1);
        assert_eq!(fx.phase(&id), (Phase::Executing, None));
        let replies = production_session(
            &fx,
            &[
                hello.clone(),
                json!({ "type": "job_cancel", "id": 2, "job_id": 1 }),
                json!({ "type": "job_proceed", "id": 3, "job_id": 1, "token": first, "offset": 0, "proceed": true }),
            ],
        );
        assert_eq!(replies[1]["stop_requested"], true);
        assert_eq!(replies[2]["code"], "gate_unavailable");
        assert!(fx.engine.wait_settled(Duration::from_secs(30)).settled());
        let cancelled = fx.engine.status(1).unwrap();
        assert_eq!(cancelled.state, JobState::Cancelled);
        assert_eq!(cancelled.result, None);
        assert_eq!(fx.phase(&id), (Phase::Executing, None));

        // The project grant was released; the next job waits, then acts.
        production_session(&fx, &[hello.clone(), submit(2, 2, json!({}))]);
        let second = token(2);
        assert_eq!(fx.phase(&id), (Phase::Executing, None));
        let replies = production_session(
            &fx,
            &[
                hello,
                json!({ "type": "job_proceed", "id": 2, "job_id": 2, "token": first, "offset": 0, "proceed": true }),
                json!({
                    "type": "job_proceed", "id": 3, "job_id": 2, "token": second,
                    "specification": { "bytes": 1 }, "offset": 0, "data": "x", "proceed": true,
                }),
                json!({ "type": "job_proceed", "id": 4, "job_id": 2, "token": second, "offset": 0, "proceed": true }),
            ],
        );
        assert_eq!(replies[1]["code"], "gate_mismatch");
        // A recovery job carries no specification.
        assert_eq!(replies[2]["code"], "malformed_message");
        assert_eq!(replies[3]["gate"], json!({ "state": "authorized" }));
        assert!(fx.engine.wait_settled(Duration::from_secs(30)).settled());
        assert_eq!(fx.engine.status(2).unwrap().state, JobState::Succeeded);
        assert_eq!(fx.phase(&id), (Phase::Attention, None));
    }

    fn registrations(job: &Snapshot) -> (u64, u64) {
        let registrations = &summary_of(job)["registrations"];
        (
            registrations["delivered"].as_u64().unwrap(),
            registrations["committed"].as_u64().unwrap(),
        )
    }

    #[test]
    fn a_check_delivers_due_rounds_and_settles_them_from_the_receipt_alone() {
        // Two threads, so a queued job of the project waits for its grant
        // alone.
        let mut fx = Fixture::new(2);
        let check = || recovery(7, false, json!({ "action": "check" }));

        // Committed while a stop is requested: the stop does not end the
        // wait, since the attempt may be outstanding, so the project's next
        // job is not selected until the attempt is reported. The report says
        // nothing of the commit, as when its reply was lost; the receipt
        // settles the round all the same.
        let lost = fx.seed(1, 7, 2, "out/a");
        fx.apply(&lost, 0..2);
        let job = fx.start(check());
        let (_, registration) = fx.presented(job);
        assert_eq!(
            registration,
            Registration {
                operation_id: lost.as_str().to_owned(),
                generation: GENERATION.to_owned(),
                round: 1,
                permit_token: fx.store().operation(&lost).unwrap().unwrap().permit_token.unwrap(),
            }
        );
        // The job waits holding its project grant, and no transaction: the
        // registration transaction is free to commit.
        assert_eq!(fx.phase(&lost), (Phase::Registering, None));
        let next = fx.start(check());
        assert!(fx.engine.cancel(job).unwrap().stop_requested);
        fx.commit(&registration);
        assert!(!fx.engine.wait_settled(Duration::from_millis(50)).settled());
        assert_eq!(fx.engine.status(job).unwrap().state, JobState::Running);
        assert_eq!(fx.engine.status(next).unwrap().state, JobState::Queued);
        fx.report(job, Attempt::Failed);
        let stopped = fx.settled(job);
        assert_eq!(stopped.state, JobState::Cancelled);
        assert_eq!(registrations(&stopped), (1, 1));
        // The next check completes the operation without registering again.
        let checked = fx.engine.status(next).unwrap();
        assert_eq!(checked.state, JobState::Succeeded);
        assert_eq!(registrations(&checked), (0, 0));
        assert_eq!(fx.phase(&lost), (Phase::Settled, Some("resolved".to_owned())));

        // Committed, but the operation cannot then be moved on, persistently:
        // the check ends with that error and still retains the committed
        // round. The operation stays registering and protected, and once the
        // records can advance it, the next check settles it from the same
        // receipt without registering again.
        let blocked = fx.seed(3, 7, 1, "out/c");
        fx.apply(&blocked, 0..1);
        let job = fx.start(check());
        let (_, registration) = fx.presented(job);
        let database = rusqlite::Connection::open(&fx.db).unwrap();
        database
            .execute_batch(
                "CREATE TRIGGER refuse_advance BEFORE UPDATE OF phase ON native_operations
                 BEGIN SELECT RAISE(ABORT, 'advance refused'); END;",
            )
            .unwrap();
        fx.commit(&registration);
        fx.report(job, Attempt::Committed);
        let unfinished = fx.settled(job);
        assert!(
            matches!(&unfinished.state, JobState::Failed(message) if message.contains("advance refused")),
            "{unfinished:?}"
        );
        assert_eq!(summary_of(&unfinished)["status"], "checked");
        assert_eq!(registrations(&unfinished), (1, 1));
        // A store refuses to open on the foreign trigger.
        database.execute_batch("DROP TRIGGER refuse_advance").unwrap();
        assert_eq!(fx.phase(&blocked), (Phase::Registering, None));
        assert!(fx.store().items(&blocked).unwrap().iter().all(|item| item.pending));
        let checked = fx.job(check()).unwrap();
        assert_eq!(checked.state, JobState::Succeeded);
        assert_eq!(registrations(&checked), (0, 0));
        assert_eq!(fx.phase(&blocked), (Phase::Settled, Some("resolved".to_owned())));

        // A failed attempt commits nothing: the round stays due, unchanged,
        // and the next check delivers it again.
        let failed = fx.seed(2, 7, 1, "out/b");
        fx.apply(&failed, 0..1);
        let job = fx.start(check());
        let (_, first) = fx.presented(job);
        fx.report(job, Attempt::Failed);
        let done = fx.settled(job);
        assert_eq!(done.state, JobState::Succeeded);
        assert_eq!(registrations(&done), (1, 0));
        assert_eq!(fx.phase(&failed), (Phase::Registering, None));

        // A report of a commit that has no receipt settles nothing either.
        let job = fx.start(check());
        assert_eq!(fx.presented(job).1, first);
        fx.report(job, Attempt::Committed);
        assert_eq!(registrations(&fx.settled(job)), (1, 0));
        assert_eq!(fx.phase(&failed), (Phase::Registering, None));

        // A definite refusal without a receipt moves it to attention, where
        // only a retry requests the round again.
        let job = fx.start(check());
        fx.report(job, Attempt::Refused);
        assert_eq!(registrations(&fx.settled(job)), (1, 0));
        assert_eq!(fx.phase(&failed), (Phase::Attention, None));
        let view = fx.view(json!({ "scope": scope(7, "7-p", false) })).unwrap();
        assert_eq!(
            view["page"]["entries"][0]["actions"],
            json!(["check_again", "retry_registration"])
        );
        let checked = fx.job(check()).unwrap();
        assert_eq!(registrations(&checked), (0, 0));
        assert_eq!(fx.phase(&failed), (Phase::Attention, None));

        // The retry is withheld while archived and for another project.
        let retry = |project: i64, archived: bool| {
            recovery(project, archived, json!({ "action": "retry_registration", "operation_id": failed.as_str() }))
        };
        for (job, why) in [
            (fx.job(retry(7, true)).unwrap(), ARCHIVED_MUTATION),
            (fx.job(retry(8, false)).unwrap(), NOT_OWNED),
        ] {
            assert_eq!(summary_of(&job), json!({ "status": "refused", "reason": why }));
        }
        assert_eq!(fx.phase(&failed), (Phase::Attention, None));

        // Another operation of the project, whose round is due.
        let other = fx.seed(4, 7, 1, "out/d");
        fx.apply(&other, 0..1);
        let job = fx.start(check());
        fx.report(job, Attempt::Failed);
        fx.settled(job);
        assert_eq!(fx.phase(&other), (Phase::Registering, None));
        let records = |fx: &Fixture| {
            let store = fx.store();
            (store.operation(&other).unwrap(), store.items(&other).unwrap())
        };
        let untouched = records(&fx);

        // The retry requests the same round under the same permit; committed,
        // the receipt settles it whatever the report says, and the pass
        // completes the operation. It passes that operation alone: the other
        // one's due round is not delivered, nor is anything of it changed.
        let job = fx.start(retry(7, false));
        let (_, again) = fx.presented(job);
        assert_eq!(again, first);
        fx.commit(&again);
        fx.report(job, Attempt::Failed);
        let retried = fx.settled(job);
        assert_eq!(retried.state, JobState::Succeeded);
        assert_eq!(registrations(&retried), (1, 1));
        assert_eq!(summary_of(&retried)["operations"], 1);
        assert_eq!(fx.phase(&failed), (Phase::Settled, Some("resolved".to_owned())));
        assert_eq!(records(&fx), untouched);

        // Nothing is left to retry.
        let refused = fx.job(retry(7, false)).unwrap();
        assert!(
            summary_of(&refused)["reason"]
                .as_str()
                .unwrap()
                .contains("has no refused registration round"),
            "{}",
            summary_of(&refused)
        );

        // The end of the session ends a wait that no report ended, and the
        // round settles from its receipt; with admission closed, nothing
        // else is selected once the job releases its grants.
        let job = fx.start(check());
        let (_, registration) = fx.presented(job);
        assert_eq!(registration.operation_id, other.as_str());
        fx.commit(&registration);
        fx.engine.join();
        let retired = fx.engine.status(job).unwrap();
        assert_eq!(retired.state, JobState::Cancelled);
        assert_eq!(registrations(&retired), (1, 1));
        assert_eq!(fx.phase(&other), (Phase::Attention, None));
    }

    #[test]
    fn the_disposal_authority_is_consulted_only_for_a_committed_retained_original() {
        let mut fx = Fixture::new(1);
        let consulted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&consulted);
        let (projects, native) = (fx._scratch.path.join("projects"), fx._scratch.path.join("native"));
        let composition = Composition::open(&fx.db, GENERATION, &projects, &native, "projects")
            .unwrap()
            .with_dispositions(move |record, item| {
                seen.lock().unwrap().push((record.id.as_str().to_owned(), item.ordinal));
                None
            });
        fx.composition = Arc::new(composition);

        // A replacement whose capture and publication both applied.
        let id = OperationId::parse(&format!("{:032x}", 3)).unwrap();
        let mut store = fx.store();
        store
            .write(|w| {
                w.insert_operation(&NewOperation {
                    id: id.clone(),
                    label: CLIENT_REGISTERED.to_owned(),
                    project_id: Some(7),
                    root_label: "projects".to_owned(),
                    private_dir: crate::durable::private_dir(&id),
                    registration_context: None,
                })?;
                w.advance(&id, Phase::Preparing, Phase::Executing)?;
                for (ordinal, effect) in [(0, Effect::Capture), (1, Effect::Replace)] {
                    w.insert_item(
                        &id,
                        &NewItem {
                            ordinal,
                            effect,
                            path: "out/a.png".to_owned(),
                            source_path: None,
                            registration_context: None,
                        },
                    )?;
                }
                w.record_item(&id, 0, &applied(Some(("slot-0", RetainedKind::File))))?;
                w.record_item(&id, 1, &applied(None))
            })
            .unwrap();
        store.close().unwrap();
        std::fs::create_dir(native.join(crate::durable::private_dir(&id))).unwrap();

        // Refused: the original is never offered for disposal.
        let check = || recovery(7, false, json!({ "action": "check" }));
        let job = fx.start(check());
        fx.report(job, Attempt::Refused);
        fx.settled(job);
        fx.job(check()).unwrap();
        assert_eq!(fx.phase(&id), (Phase::Attention, None));
        assert!(consulted.lock().unwrap().is_empty());

        // Committed: the pass asks the authority about the retained original
        // only; declined, the original stays retained for a decision.
        let job = fx.start(recovery(
            7,
            false,
            json!({ "action": "retry_registration", "operation_id": id.as_str() }),
        ));
        let (_, registration) = fx.presented(job);
        fx.commit(&registration);
        fx.report(job, Attempt::Committed);
        let done = fx.settled(job);
        assert_eq!(registrations(&done), (1, 1));
        assert_eq!(*consulted.lock().unwrap(), vec![(id.as_str().to_owned(), 0)]);
        assert_eq!(fx.phase(&id), (Phase::Attention, None));
        let view = fx.view(json!({ "scope": scope(7, "7-p", false) })).unwrap();
        let entry = &view["page"]["entries"][0];
        assert_eq!(entry["actions"], json!(["check_again", "keep", "dispose"]));
        assert_eq!(entry["items"][0]["disposable"], true);
    }

    /// Polls until job `job` is terminal, without waiting for the engine's
    /// other jobs to settle.
    fn finished(engine: &Engine, job: u64) -> Snapshot {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let status = engine.status(job).unwrap();
            if !matches!(status.state, JobState::Queued | JobState::Running) {
                return status;
            }
            assert!(std::time::Instant::now() < deadline, "job {job} did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Admits `body` under the engine grant `grant`. The engine's project
    /// grant still keeps two jobs of one project apart, so a body that must
    /// run beside a recovery job of project 7 is granted under another label:
    /// a test seam, past that grant, for the ownership that does not rely on
    /// it.
    fn beside(fx: &mut Fixture, grant: &str, body: impl FnOnce(&Execution) -> Result<(), String> + Send + 'static) -> u64 {
        fx.submission += 1;
        fx.engine
            .submit(fx.submission, grant, Work::Test(Box::new(body)))
            .unwrap()
            .id
    }

    fn in_progress_of(job: &Snapshot) -> Value {
        assert!(
            matches!(&job.state, JobState::Failed(message) if message.starts_with("refused:")),
            "{job:?}"
        );
        summary_of(job)["in_progress"].clone()
    }

    #[test]
    fn recovery_leaves_a_live_preparation_alone_and_recovers_its_interrupted_sibling() {
        let mut fx = Fixture::new(3);
        let check = || recovery(7, false, json!({ "action": "check" }));
        let interrupted = fx.seed(1, 7, 1, "out/b");

        // A live producer owns its operation before recording it, then holds
        // it with its `preparing` record and bound private directory visible.
        let (prepared_tx, prepared_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let composition = Arc::clone(&fx.composition);
        let producer = beside(&mut fx, "producer", move |execution| {
            let project = Project {
                id: 7,
                directory: "7-p".to_owned(),
                archived: false,
            };
            let scope = composition.project_scope(&project, u64::MAX)?;
            let mut store = composition.store()?;
            let id = store
                .write(|w| w.random_operation_id())
                .map_err(|e| e.to_string())?;
            let owned = execution
                .own(store.generation(), id.as_str())
                .map_err(|e| format!("{e:?}"))?;
            let spec = crate::durable::OperationSpec {
                id: id.clone(),
                label: "Watermark".to_owned(),
                registration_context: None,
            };
            let (prepared, dir) = crate::durable::prepare(&mut store, &scope, spec, u64::MAX, &owned)
                .map_err(|e| e.to_string())?;
            prepared_tx.send(id).unwrap();
            go_rx.recv().unwrap();
            prepared.abandon(dir).map_err(|e| e.to_string())?;
            drop(owned);
            store.close().map_err(|e| e.to_string())
        });
        let live = prepared_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let private = fx._scratch.path.join("native").join(crate::durable::private_dir(&live));
        assert!(private.is_dir());

        // "Check again" passes over both: the live operation is reported in
        // progress and left exactly as it is, while its sibling is reconciled.
        let job = fx.start(check());
        let checked = finished(&fx.engine, job);
        assert_eq!(checked.state, JobState::Succeeded);
        let summary = summary_of(&checked);
        assert_eq!((&summary["operations"], &summary["in_progress"]), (&json!(2), &json!(1)));
        assert_eq!(fx.phase(&live), (Phase::Preparing, None));
        assert!(private.is_dir());
        assert_eq!(fx.phase(&interrupted), (Phase::Attention, None));
        let Some(Outcome::Checked { reports, .. }) = checked
            .result
            .as_ref()
            .and_then(|retained| retained.0.downcast_ref::<Outcome>())
        else {
            panic!("{checked:?}");
        };
        let report = reports.iter().find(|report| report.operation_id == live).unwrap();
        assert_eq!(report.conditions, [Condition::InProgress { job: producer }]);

        // Keeping an unfinished preparation is a decision its records support,
        // but not while its producer owns it: answered at once with that job,
        // and nothing changes.
        let keep = json!({ "action": "keep", "operation_id": live.as_str() });
        let job = fx.start(recovery(7, false, keep.clone()));
        let kept = finished(&fx.engine, job);
        assert_eq!(
            in_progress_of(&kept),
            json!({ "operation_id": live.as_str(), "job": producer, "same_request": false })
        );
        assert_eq!(fx.phase(&live), (Phase::Preparing, None));

        // Recovery Details shows it in progress, offering nothing, without
        // owning anything; the sibling keeps its decisions.
        let view = fx.view(json!({ "scope": scope(7, "7-p", false) })).unwrap();
        let entries = view["page"]["entries"].as_array().unwrap();
        let entry = |id: &OperationId| {
            entries
                .iter()
                .find(|entry| entry["operation_id"] == id.as_str())
                .unwrap()
                .clone()
        };
        assert_eq!(entry(&live)["conditions"], json!(["in_progress"]));
        assert_eq!(entry(&live)["actions"], json!([]));
        assert_eq!(entry(&interrupted)["actions"], json!(["check_again", "keep"]));

        // Once the producer is done, its operation is its own outcome, and
        // the same decision is no longer answered in progress.
        go_tx.send(()).unwrap();
        assert_eq!(finished(&fx.engine, producer).state, JobState::Succeeded);
        assert_eq!(fx.phase(&live), (Phase::Settled, Some("abandoned".to_owned())));
        assert!(!private.exists());
        let job = fx.start(recovery(7, false, keep));
        let kept = finished(&fx.engine, job);
        assert_eq!(summary_of(&kept)["status"], "refused");
        assert_eq!(summary_of(&kept)["in_progress"], Value::Null);
        let view = fx.view(json!({ "scope": scope(7, "7-p", false) })).unwrap();
        assert!(!view.to_string().contains("in_progress"), "{view}");
    }

    #[test]
    fn a_due_round_of_an_owned_operation_is_left_due_while_independent_rounds_are_delivered() {
        let mut fx = Fixture::new(3);
        let owned_op = fx.seed(1, 7, 1, "out/a");
        fx.apply(&owned_op, 0..1);
        let free = fx.seed(2, 7, 1, "out/b");
        fx.apply(&free, 0..1);

        let (owning_tx, owning_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let composition = Arc::clone(&fx.composition);
        let (owned_id, free_id) = (owned_op.clone(), free.clone());
        let owner = beside(&mut fx, "owner", move |execution| {
            let owned = execution
                .own(GENERATION, owned_id.as_str())
                .map_err(|e| format!("{e:?}"))?;
            // A round is presented only by its own operation's owner: never
            // under another operation's ownership, and nothing is presented.
            let mut store = composition.store()?;
            let foreign = RegistrationRequest {
                operation_id: free_id,
                generation: GENERATION.to_owned(),
                round: 1,
                permit_token: "0".repeat(64),
            };
            let refused = register(&mut store, execution, &owned, &foreign, Phase::Attention);
            assert!(matches!(refused, Err(PersistenceError::Conflict(_))), "{refused:?}");
            store.close().map_err(|e| e.to_string())?;
            owning_tx.send(()).unwrap();
            go_rx.recv().unwrap();
            Ok(())
        });
        owning_rx.recv_timeout(Duration::from_secs(30)).unwrap();

        // The check delivers the independent round and settles it; the owned
        // operation is neither reconciled nor presented, and nothing waits
        // for its owner.
        let job = fx.start(recovery(7, false, json!({ "action": "check" })));
        let (_, registration) = fx.presented(job);
        assert_eq!(registration.operation_id, free.as_str());
        fx.commit(&registration);
        fx.report(job, Attempt::Committed);
        let checked = finished(&fx.engine, job);
        assert_eq!(checked.state, JobState::Succeeded);
        assert_eq!(registrations(&checked), (1, 1));
        assert_eq!(summary_of(&checked)["in_progress"], 1);
        assert_eq!(fx.phase(&free), (Phase::Settled, Some("resolved".to_owned())));
        assert_eq!(fx.phase(&owned_op), (Phase::Executing, None));

        // Released, its round becomes due and is delivered by the next check.
        go_tx.send(()).unwrap();
        assert_eq!(finished(&fx.engine, owner).state, JobState::Succeeded);
        let job = fx.start(recovery(7, false, json!({ "action": "check" })));
        assert_eq!(fx.presented(job).1.operation_id, owned_op.as_str());
        fx.report(job, Attempt::Failed);
        assert_eq!(registrations(&finished(&fx.engine, job)), (1, 0));
        assert_eq!(fx.phase(&owned_op), (Phase::Registering, None));
    }

    #[test]
    fn a_request_handed_off_to_its_held_record_keeps_its_operation_until_released() {
        let mut fx = Fixture::new(3);
        let requested = fx.seed(1, 7, 1, "out/a");
        let sibling = fx.seed(2, 7, 1, "out/b");
        let check = fx.job(recovery(7, false, json!({ "action": "check" }))).unwrap();
        assert_eq!(check.state, JobState::Succeeded);
        assert_eq!(fx.phase(&requested), (Phase::Attention, None));

        // A terminal job whose held record carries an outstanding request
        // about the operation, exactly as a reconciliation request job hands
        // its ownership off.
        let identity = format!("reconcile project=7 operation={} archived=false", requested.as_str());
        let handed = identity.clone();
        let id = requested.clone();
        let request = beside(&mut fx, "request", move |execution| {
            let owned = execution
                .own(GENERATION, id.as_str())
                .map_err(|e| format!("{e:?}"))?;
            execution.retain_held(Arc::new(()));
            owned.hand_off(handed);
            Ok(())
        });
        assert_eq!(finished(&fx.engine, request).state, JobState::Succeeded);

        // A contradictory decision is answered at once with the request's job;
        // the same request again is told apart from it; and a decision about
        // another operation of the project is unaffected.
        let keep = |id: &OperationId| recovery(7, false, json!({ "action": "keep", "operation_id": id.as_str() }));
        let refused = fx.job(keep(&requested)).unwrap();
        assert_eq!(
            in_progress_of(&refused),
            json!({ "operation_id": requested.as_str(), "job": request, "same_request": false })
        );
        let again = recovery(7, false, json!({ "action": "reconcile", "operation_id": requested.as_str() }));
        assert_eq!(
            in_progress_of(&fx.job(again).unwrap()),
            json!({ "operation_id": requested.as_str(), "job": request, "same_request": true })
        );
        assert_eq!(fx.job(keep(&sibling)).unwrap().state, JobState::Succeeded);
        assert_eq!(fx.phase(&sibling), (Phase::Settled, Some("kept".to_owned())));
        assert_eq!(fx.phase(&requested), (Phase::Attention, None));

        // Releasing the record ends the ownership it carried.
        fx.engine.release(request).unwrap();
        assert_eq!(fx.job(keep(&requested)).unwrap().state, JobState::Succeeded);
        assert_eq!(fx.phase(&requested), (Phase::Settled, Some("kept".to_owned())));
    }

    /// Waits until `check` holds.
    fn until(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !check() {
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A native operation of project 7, checked into `attention` and kept:
    /// a resolved notice awaiting acknowledgement.
    fn kept_notice(fx: &mut Fixture, n: u8) -> OperationId {
        let id = fx.seed(n, 7, 1, &format!("out/kept{n}-"));
        fx.job(recovery(7, false, json!({ "action": "check" }))).unwrap();
        assert_eq!(fx.phase(&id), (Phase::Attention, None));
        let kept = fx
            .job(recovery(7, false, json!({ "action": "keep", "operation_id": id.as_str() })))
            .unwrap();
        assert_eq!(kept.state, JobState::Succeeded);
        id
    }

    fn acknowledge_job(id: &OperationId) -> Value {
        recovery(7, false, json!({ "action": "acknowledge", "operation_id": id.as_str() }))
    }

    fn acknowledged_at(fx: &Fixture, id: &OperationId) -> Option<i64> {
        fx.store().operation(id).unwrap().unwrap().acknowledged_at
    }

    /// Holds the database's write lock from another connection, as the
    /// application's own writers can, until dropped or released.
    struct Contender(rusqlite::Connection);

    impl Contender {
        fn hold(db: &Path) -> Contender {
            let connection = rusqlite::Connection::open(db).unwrap();
            connection.execute_batch("BEGIN IMMEDIATE").unwrap();
            Contender(connection)
        }

        fn release(self) {
            self.0.execute_batch("COMMIT").unwrap();
        }
    }

    /// The acknowledgement is a continuation whose decision the write owner
    /// attempts: under real contention from another connection it waits
    /// deferred, holding no worker; it commits while the only worker is
    /// occupied by another project's job, and its job settles once a worker
    /// is free.
    #[test]
    fn an_acknowledgement_commits_through_the_write_owner_while_every_worker_is_occupied() {
        let mut fx = Fixture::new(1);
        let id = kept_notice(&mut fx, 1);
        let contender = Contender::hold(&fx.db);
        let job = fx.start(acknowledge_job(&id));
        until("the write is deferred for contention", || {
            fx.engine.status(job).unwrap().write
                == Some(crate::jobs::WriteView::Deferred {
                    reason: "contention",
                    uncertain: false,
                    reopening: false,
                })
        });
        // The one worker runs another project's job meanwhile.
        let (started_tx, started) = std::sync::mpsc::channel();
        let (finish_tx, finish) = std::sync::mpsc::channel::<()>();
        fx.submission += 1;
        let occupying = fx
            .engine
            .submit(
                fx.submission,
                "9",
                Work::Test(Box::new(move |_| {
                    started_tx.send(()).unwrap();
                    let _ = finish.recv();
                    Ok(())
                })),
            )
            .unwrap()
            .id;
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(fx.engine.status(job).unwrap().state, JobState::Running);
        assert_eq!(acknowledged_at(&fx, &id), None);
        contender.release();
        // The write owner commits with no worker free.
        until("the acknowledgement commits", || acknowledged_at(&fx, &id).is_some());
        assert_eq!(fx.engine.status(job).unwrap().state, JobState::Running);
        assert_eq!(fx.engine.status(job).unwrap().write, None);
        finish_tx.send(()).unwrap();
        let settled = fx.settled(job);
        assert_eq!(settled.state, JobState::Succeeded);
        assert_eq!(summary_of(&settled), json!({ "status": "acknowledged" }));
        assert_eq!(fx.engine.status(occupying).unwrap().state, JobState::Succeeded);
        let stats = fx.engine.writer_stats().unwrap();
        assert!(stats.deferred >= 1 && stats.committed == 1, "{stats:?}");
        // Its request unit and started-continuation unit are back.
        for resource in [crate::jobs::Resource::DatabaseRequests, crate::jobs::Resource::Continuations] {
            assert_eq!(fx.engine.resources().in_use(resource), crate::jobs::Need::default());
        }
    }

    /// Over the production protocol, while the database is held by another
    /// connection: the gated acknowledgement is admitted, authorized and
    /// reported deferred, and status, control and a compatible read are all
    /// answered at once; once the database is free the job settles
    /// acknowledged.
    #[test]
    fn the_protocol_answers_at_once_while_an_acknowledgement_waits_for_the_database() {
        let mut fx = Fixture::composed(1, true);
        let id = kept_notice(&mut fx, 2);
        let contender = std::cell::RefCell::new(Some(Contender::hold(&fx.db)));
        let held_since = std::cell::Cell::new(None);
        let fx = &fx;
        let mut frames: std::collections::VecDeque<Box<dyn FnMut() -> Value + '_>> =
            std::collections::VecDeque::new();
        let fixed = |value: Value| -> Box<dyn FnMut() -> Value + '_> { Box::new(move || value.clone()) };
        frames.push_back(fixed(json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "recovery"] })));
        frames.push_back(fixed(json!({
            "type": "job_submit", "id": 2, "submission": 3, "job": acknowledge_job(&id),
        })));
        let token = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let gate = std::rc::Rc::clone(&token);
        frames.push_back(Box::new(move || {
            until("the job waits at its gate", || {
                matches!(fx.engine.status(3).unwrap().gate, Some(GateView::Waiting { .. }))
            });
            let Some(GateView::Waiting { token, .. }) = fx.engine.status(3).unwrap().gate else {
                unreachable!()
            };
            *gate.borrow_mut() = token.clone();
            json!({ "type": "job_proceed", "id": 3, "job_id": 3, "token": token, "offset": 0, "proceed": true })
        }));
        frames.push_back(Box::new(|| {
            until("the write is deferred", || {
                matches!(fx.engine.status(3).unwrap().write, Some(crate::jobs::WriteView::Deferred { .. }))
            });
            held_since.set(Some(std::time::Instant::now()));
            json!({ "type": "job_query", "id": 4, "job_id": 3 })
        }));
        frames.push_back(fixed(json!({ "type": "engine_query", "id": 5 })));
        frames.push_back(fixed(json!({ "type": "recovery_view", "id": 6, "scope": scope(7, "7-p", false) })));
        frames.push_back(fixed(json!({ "type": "read_query", "id": 7, "read_id": 1 })));
        frames.push_back(fixed(json!({ "type": "read_release", "id": 8, "read_id": 1 })));
        frames.push_back(Box::new(|| {
            // Everything above was answered while the database stayed held.
            let elapsed = held_since.get().unwrap().elapsed();
            assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
            contender.borrow_mut().take().unwrap().release();
            until("the job settles", || fx.engine.status(3).unwrap().state != JobState::Running);
            json!({ "type": "job_query", "id": 9, "job_id": 3 })
        }));
        let replies = serve_paced(fx, None, None, true, true, frames);
        assert_eq!(replies[1]["state"], "queued");
        assert_eq!(replies[2]["gate"], json!({ "state": "authorized" }));
        assert_eq!(replies[3]["state"], "running");
        assert_eq!(
            replies[3]["write"],
            json!({ "state": "deferred", "reason": "contention", "uncertain": false, "reopening": false })
        );
        assert_eq!(replies[4]["type"], "engine");
        assert_eq!(replies[5]["state"], "pending");
        assert_eq!(replies[6]["state"], "completed");
        assert_eq!(replies[6]["result"]["type"], "recovery_view");
        assert_eq!(replies[7]["state"], "released");
        assert_eq!(replies[8]["state"], "succeeded");
        assert_eq!(replies[8]["result"], json!({ "status": "acknowledged" }));
        assert!(replies[8].get("write").is_none());
        assert!(!token.borrow().is_empty());
        assert!(acknowledged_at(fx, &id).is_some());
    }

    /// A commit whose confirmation is lost is attempted again on a reopened
    /// store, and that attempt recognizes the committed acknowledgement as
    /// its own; a new request about the acknowledged notice is refused.
    #[test]
    fn a_lost_confirmation_is_replayed_as_the_commit_it_was() {
        let mut fx = Fixture::unowned(1, false);
        let id = kept_notice(&mut fx, 3);
        let mut store = Store::open_expecting(&fx.db, GENERATION).unwrap();
        store.lose_confirmations(&[true]);
        fx.engine.start_writer_with(store).unwrap();
        let acknowledged = fx.job(acknowledge_job(&id)).unwrap();
        assert_eq!(acknowledged.state, JobState::Succeeded);
        assert_eq!(summary_of(&acknowledged), json!({ "status": "acknowledged" }));
        let stats = fx.engine.writer_stats().unwrap();
        assert_eq!((stats.reopens, stats.committed), (1, 1), "{stats:?}");
        let again = fx.job(acknowledge_job(&id)).unwrap();
        assert!(matches!(&again.state, JobState::Failed(why) if why.starts_with("refused:")));
        assert_eq!(summary_of(&again)["status"], "refused");
    }

    /// A store that cannot be written (SQLITE_READONLY) and a database of
    /// another generation are infrastructure and authority failures, never
    /// business refusals, and nothing is attempted again blindly.
    #[test]
    fn read_only_storage_and_a_retired_generation_are_reported_as_such() {
        let mut fx = Fixture::unowned(1, false);
        let id = kept_notice(&mut fx, 4);
        // The write owner is handed a store SQLite refuses writes through.
        fx.engine
            .start_writer_with(Store::open_reader(&fx.db, GENERATION).unwrap())
            .unwrap();
        let read_only = fx.job(acknowledge_job(&id)).unwrap();
        assert!(matches!(&read_only.state, JobState::Failed(why) if why.contains("not recorded")));
        assert_eq!(
            summary_of(&read_only),
            json!({ "status": "unsettled", "write": "not_applied", "reason": "read_only" })
        );
        assert_eq!(fx.engine.writer_stats().unwrap().deferred, 0);
        assert_eq!(acknowledged_at(&fx, &id), None);

        let mut fx = Fixture::new(1);
        let id = kept_notice(&mut fx, 5);
        rusqlite::Connection::open(&fx.db)
            .unwrap()
            .execute(
                "UPDATE app_meta SET value = 'fedcba9876543210fedcba9876543210'
                 WHERE key = 'creation_operation_generation'",
                [],
            )
            .unwrap();
        let retired = fx.job(acknowledge_job(&id)).unwrap();
        assert!(matches!(&retired.state, JobState::Failed(why) if why.contains("authority")));
        assert_eq!(
            summary_of(&retired),
            json!({ "status": "unsettled", "write": "unauthorized" })
        );
    }

    /// A retirement whose database stays held by another connection past its
    /// drain: the acknowledgement held by the write owner is attempted
    /// throughout the drain, then ended unsettled and reported abandoned with
    /// its operation, never as done, cancelled or refused; the records show
    /// that it was not applied, and the retirement is incomplete, within its
    /// deadline.
    #[test]
    fn retirement_reports_a_waiting_acknowledgement_exactly() {
        let mut fx = Fixture::new(1);
        let id = kept_notice(&mut fx, 6);
        let contender = Contender::hold(&fx.db);
        let job = fx.start(acknowledge_job(&id));
        until("the write is deferred", || {
            matches!(fx.engine.status(job).unwrap().write, Some(crate::jobs::WriteView::Deferred { .. }))
        });
        let deferred = fx.engine.writer_stats().unwrap().deferred;
        let began = std::time::Instant::now();
        let retired = fx.engine.join_by(began + Duration::from_secs(1));
        assert!(began.elapsed() < Duration::from_millis(1400), "{:?}", began.elapsed());
        assert!(fx.engine.writer_stats().unwrap().deferred > deferred, "attempted during the drain");
        assert!(retired.settled() && !retired.complete(), "{retired:?}");
        assert_eq!(retired.abandoned.len(), 1);
        assert_eq!(retired.abandoned[0].operation.as_deref(), Some(id.as_str()));
        assert_eq!(retired.abandoned[0].phase, "acknowledge");
        assert_eq!(retired.abandoned[0].last, Some(crate::persistence::Failure::Contention));
        let settled = fx.engine.status(job).unwrap();
        assert!(matches!(&settled.state, JobState::Failed(why) if why.contains("not recorded")));
        assert_eq!(
            summary_of(&settled),
            json!({ "status": "unsettled", "write": "not_applied", "reason": "contention" })
        );
        contender.release();
        assert_eq!(acknowledged_at(&fx, &id), None);
    }

    /// WP3A-R1 F1: a stop, here the session's retirement and an explicit
    /// cancellation, accepted while the acknowledgement's write waited for a
    /// genuinely held database never overrides its authoritative commit: the
    /// write commits during the drain, and the job reports exactly what the
    /// records hold, acknowledged and succeeded, never cancelled.
    #[test]
    fn a_stop_while_the_write_waits_never_turns_its_commit_into_cancellation() {
        let mut fx = Fixture::new(1);
        let id = kept_notice(&mut fx, 7);
        let contender = Contender::hold(&fx.db);
        let job = fx.start(acknowledge_job(&id));
        until("the write is deferred", || {
            matches!(fx.engine.status(job).unwrap().write, Some(crate::jobs::WriteView::Deferred { .. }))
        });
        fx.engine.shutdown_within(Duration::from_secs(30));
        fx.engine.cancel(job).unwrap();
        let waiting = fx.engine.status(job).unwrap();
        assert!(waiting.stop_requested && waiting.state == JobState::Running);
        contender.release();
        until("the job settles", || fx.engine.status(job).unwrap().state != JobState::Running);
        let settled = fx.engine.status(job).unwrap();
        assert_eq!(settled.state, JobState::Succeeded);
        assert_eq!(summary_of(&settled), json!({ "status": "acknowledged" }));
        assert!(acknowledged_at(&fx, &id).is_some());
        assert!(fx.engine.join().complete());
    }

    /// An attempt whose commit is uncertain during the retirement's drain is
    /// reconciled from the records by the next attempt, on a reopened store,
    /// within the drain: its own commit is recognized, so the job reports it
    /// acknowledged, not cancelled, not refused and not uncertain.
    #[test]
    fn an_uncertain_attempt_during_retirement_is_reconciled_within_the_drain() {
        let mut fx = Fixture::unowned(1, false);
        let id = kept_notice(&mut fx, 8);
        let mut store = Store::open_expecting(&fx.db, GENERATION).unwrap();
        // The first attempt meets contention; the second commits and its
        // confirmation is lost.
        store.lose_confirmations(&[false, true]);
        fx.engine.start_writer_with(store).unwrap();
        let contender = Contender::hold(&fx.db);
        let job = fx.start(acknowledge_job(&id));
        until("the write is deferred", || {
            matches!(fx.engine.status(job).unwrap().write, Some(crate::jobs::WriteView::Deferred { .. }))
        });
        fx.engine.shutdown_within(Duration::from_secs(30));
        contender.release();
        until("the job settles", || fx.engine.status(job).unwrap().state != JobState::Running);
        let settled = fx.engine.status(job).unwrap();
        assert_eq!(settled.state, JobState::Succeeded);
        assert_eq!(summary_of(&settled), json!({ "status": "acknowledged" }));
        assert!(acknowledged_at(&fx, &id).is_some());
        let stats = fx.engine.writer_stats().unwrap();
        assert_eq!((stats.reopens, stats.committed), (1, 1), "{stats:?}");
        assert!(fx.engine.join().complete());
    }

    /// An accepted acknowledgement whose attempt retirement prevents, while
    /// it still waits for a database request unit, is known not applied:
    /// reported so, as a cancelled job, never as refused or done, and
    /// nothing is recorded.
    #[test]
    fn an_acknowledgement_retirement_prevents_is_known_not_applied() {
        let mut fx = Fixture::new(1);
        let id = kept_notice(&mut fx, 9);
        let ordinary = {
            let requests = fx.engine.resources().capacities().get(Resource::DatabaseRequests);
            requests.total.count - requests.protected.count
        };
        let held = fx
            .engine
            .resources()
            .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(ordinary))])
            .unwrap();
        let job = fx.start(acknowledge_job(&id));
        until("it waits for a request unit", || fx.engine.continuations().0 == 1);
        fx.engine.shutdown_within(Duration::from_secs(30));
        until("the job settles", || fx.engine.status(job).unwrap().state != JobState::Running);
        let settled = fx.engine.status(job).unwrap();
        assert_eq!(settled.state, JobState::Cancelled);
        assert_eq!(summary_of(&settled), json!({ "status": "unsettled", "write": "not_applied" }));
        assert_eq!(acknowledged_at(&fx, &id), None);
        drop(held);
        assert!(fx.engine.join().complete());
    }
}
