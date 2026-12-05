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
//! **Records-only requests** run on the protocol session's own connection and
//! never open project storage ([`Session`]): the Recovery Details projection
//! (`recovery_view`), the obligations a legacy Keep or "Accept current
//! situation" would relinquish (`recovery_obligations`), and the pages of a
//! reconciliation request that a recovery job retained (`recovery_result`).
//!
//! **Recovery jobs** ([`run`]) are jobs of their project, so the engine's
//! project grant keeps every other job of the project out for their whole
//! duration. Each opens its own connection for the session's database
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
//! scans. A settlement job then settles exactly that retained request with
//! the scan's coverage, one code per requested path in request order, and
//! `legacy::settle_reconciled` validates it against the records once more.
//! Node releases the hold (`job_release`) once the request is settled or
//! abandoned; an unreleased hold ends with the session. A request with more
//! paths than one settlement frame carries is refused before anything is
//! scanned.
//!
//! **Registration.** A registration round is delivered by the job that holds
//! its operation's project grant ([`register`]): the job presents the round's
//! authority at its gate and waits, holding its grants, for Node to attempt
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
    Attempt, Engine, Execution, Registration, RegistrationWait, Retained, UnknownJob,
};
use crate::persistence::records::{ItemRecord, OperationId, OperationRecord, Origin, Phase};
use crate::persistence::registration::{RegistrationRequest, RoundSettlement};
use crate::persistence::{PersistenceError, Store, is_workspace_token};

use super::legacy::{
    self, Access, Coverage, DisposalTarget, ProjectCoverage, ReconciliationRequest, Relinquished,
    Settlement,
};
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
    generation: String,
    projects: ContainedRoot,
    native: Dir,
    native_location: PathBuf,
    root_label: String,
    dispositions: Disposals,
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
            generation: generation.to_owned(),
            projects: ContainedRoot::open_ambient(&projects)?,
            native: Dir::open_ambient_dir(&native, ambient_authority())?,
            native_location: native,
            root_label: root_label.to_owned(),
            dispositions: no_dispositions(),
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
            generation: store.generation().to_owned(),
            projects: ContainedRoot::from_dir(projects_dir),
            native,
            native_location: projects.join(RESERVED_WORKSPACE),
            root_label: PRODUCTION_ROOT_LABEL.to_owned(),
            dispositions: no_dispositions(),
        })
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
        ))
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

    /// A connection of the job's own, for the session's generation.
    pub(crate) fn store(&self) -> Result<Store, String> {
        Store::open_expecting(&self.database, &self.generation)
            .map_err(|e| format!("the native database cannot be opened: {e}"))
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
                "the project directory {directory:?} is not one plain path component"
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

/// Runs one recovery job and retains its outcome.
pub fn run(
    composition: &Composition,
    request: Request,
    execution: &Execution,
) -> Result<(), String> {
    let mut decide = || {
        if execution.stop_requested() {
            Flow::Stop
        } else {
            Flow::Continue
        }
    };
    let mut store = composition.store()?;
    let result = execute(composition, &mut store, request, execution, &mut decide);
    let closed = store
        .close()
        .map_err(|e| format!("the native database connection did not close: {e}"));
    let failure = match result {
        Ok(outcome) => {
            let refused = match &outcome {
                Outcome::Refused(why) => Some(format!("refused: {why}")),
                Outcome::Checked {
                    unfinished: Some(error),
                    ..
                } => Some(error.clone()),
                _ => None,
            };
            // Node scans and settles a request after its job has settled, for
            // as long as the scan takes; it releases the hold once settled or
            // abandoned.
            if matches!(outcome, Outcome::Reconciliation { .. }) {
                execution.retain_held(Arc::new(outcome));
            } else {
                execution.retain(Arc::new(outcome));
            }
            refused
        }
        Err(error) => Some(error),
    };
    match (failure, closed) {
        (Some(failure), _) => Err(failure),
        (None, closed) => closed,
    }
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

fn execute(
    composition: &Composition,
    store: &mut Store,
    request: Request,
    execution: &Execution,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Outcome, String> {
    let Request { project, action } = request;
    let access = project.access();
    let label = composition.root_label.as_str();
    let refused = |why: &str| Ok(Outcome::Refused(why.to_owned()));
    let target = |store: &Store, id: &OperationId| read(owned(store, label, &project, id));
    match action {
        Action::Check => check(composition, store, &project, execution, decide),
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
                        native_pass(composition, store, &scope, Some(&id), execution, decide)?;
                    Ok(Outcome::Checked {
                        project: project.id,
                        reports,
                        native: true,
                        registrations,
                        unfinished,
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
        Action::Acknowledge { id } => decided(
            super::acknowledge(store, Some(project.id), label, &id),
            |()| Outcome::Acknowledged,
        ),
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
fn check(
    composition: &Composition,
    store: &mut Store,
    project: &Project,
    execution: &Execution,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Outcome, String> {
    let scope = composition.scope(project)?;
    let (mut reports, registrations, mut unfinished) = if project.archived {
        (Vec::new(), Registrations::default(), None)
    } else {
        native_pass(composition, store, &scope, None, execution, decide)?
    };
    // The legacy pass also writes, so it does not run once the native pass
    // could not finish.
    if unfinished.is_none() {
        match legacy::recover_legacy(store, &scope, project.access(), decide) {
            Ok(legacy) => reports.extend(legacy),
            Err(error) => {
                (reports, unfinished) = unfinished_after(reports, registrations, error)?;
            }
        }
    }
    Ok(Outcome::Checked {
        project: project.id,
        reports,
        native: !project.archived,
        registrations,
        unfinished,
    })
}

/// The native pass with the composition's disposal authority, delivering
/// each registration round it reports due once ([`register`]) and passing
/// again after a delivery, so the reports, and anything the receipts now
/// authorize, follow what was committed. Each pass and delivery is bounded,
/// and every round is delivered at most once, so the job ends; a round that
/// did not commit stays due for a later check. With `only`, the passes cover
/// that operation alone ([`super::recover_operation`]).
///
/// A committed round whose operation could not then be moved on ends the
/// pass with that error as unfinished: passing again would only meet the
/// same blocked advance. The operation stays `registering`, protected, and a
/// later check settles it from the same receipt without registering again.
fn native_pass(
    composition: &Composition,
    store: &mut Store,
    scope: &Scope,
    only: Option<&OperationId>,
    execution: &Execution,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<(Vec<Report>, Registrations, Option<String>), String> {
    let dispositions: super::Dispositions<'_> = &*composition.dispositions;
    let mut delivered: Vec<(OperationId, u32)> = Vec::new();
    let mut registrations = Registrations::default();
    let mut last = Vec::new();
    loop {
        let bytes = RECOVERY_WORKSPACE_BYTES;
        let pass = match only {
            Some(id) => super::recover_operation(store, scope, bytes, dispositions, decide, id),
            None => super::recover(store, scope, bytes, dispositions, decide),
        };
        let reports = match pass {
            Ok(reports) => reports,
            Err(error) => {
                let (reports, unfinished) = unfinished_after(last, registrations, error)?;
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
            let registered = register(store, execution, &request, Phase::Attention);
            registrations.delivered += 1;
            match registered {
                Ok((RoundSettlement::Committed { unsettled, .. }, _)) => {
                    registrations.committed += 1;
                    if unsettled.is_some() {
                        return Ok((reports, registrations, unsettled));
                    }
                }
                Ok((RoundSettlement::Uncommitted, _)) => {}
                Err(error) => {
                    let (reports, unfinished) = unfinished_after(reports, registrations, error)?;
                    return Ok((reports, registrations, unfinished));
                }
            }
            if execution.stop_requested() {
                return Ok((reports, registrations, None));
            }
        }
        last = reports;
    }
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

/// Delivers the registration round `request` of an operation this job holds
/// the project grant of, and settles it from its receipt: the shared seam of
/// every job that registers. The job presents the round at its gate and
/// waits, holding its grants and no transaction, for Node's report of its
/// registration attempt; a stop does not end the wait, only the session's
/// retirement does. Whatever the report, or with none, the
/// round is then settled from the receipt alone: committed, the operation
/// moves on to `next` (`executing`, `cleanup` or `attention`); not committed,
/// it stays `registering` for the same round under the same permit, unless
/// Node reported a definite refusal, which moves it to `attention` with the
/// round unconfirmed. Nothing about the round's physical effects, their
/// protection or retained data changes here. Also returns whether a stop
/// accepted before the presentation withheld the round, which the receipt
/// alone cannot tell from a failed attempt.
pub fn register(
    store: &mut Store,
    execution: &Execution,
    request: &RegistrationRequest,
    next: Phase,
) -> Result<(RoundSettlement, bool), PersistenceError> {
    let wait = execution.await_registration(Registration {
        operation_id: request.operation_id.as_str().to_owned(),
        generation: request.generation.clone(),
        round: request.round,
        permit_token: request.permit_token.clone(),
    });
    let refused = wait == RegistrationWait::Reported(Attempt::Refused);
    let settled =
        store.settle_registration(&request.operation_id, request.round, next, refused)?;
    Ok((settled, wait == RegistrationWait::Withheld))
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
        Condition::Uncertain { ordinal, .. } => json!(["uncertain", ordinal]),
        Condition::Retained { ordinal, .. } => json!(["retained", ordinal]),
        Condition::RestorationRefused { ordinal, error, .. } => {
            json!(["restoration_refused", ordinal, bounded(error)])
        }
        Condition::KeptStage { ordinal, .. } => json!(["kept_stage", ordinal]),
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
            ..
        } => json!({
            "status": "checked",
            "native_pass": if *native { "ran" } else { "withheld_archived" },
            "operations": reports.len(),
            "settled": reports.iter().filter(|report| report.phase == Phase::Settled).count(),
            "observed": reports.iter().filter(|report| report.observed).count(),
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
    })
}

pub const REQUESTS: [&str; 3] = ["recovery_view", "recovery_obligations", "recovery_result"];

/// The records-only side of a recovery session, on the protocol thread: the
/// session's own connection, the composition and the engine whose retained
/// outcomes it reads.
pub struct Session<'a> {
    pub store: &'a Store,
    pub composition: &'a Composition,
    pub engine: &'a Engine,
}

impl Session<'_> {
    /// Answers one records-only request; `Err` holds the error code and
    /// message.
    pub fn respond(
        &self,
        kind: &str,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
        match kind {
            "recovery_view" => self.view(object, id),
            "recovery_obligations" => self.obligations(object, id),
            "recovery_result" => self.result(object, id),
            other => Err((
                "unsupported_message",
                format!("unsupported message type \"{other}\""),
            )),
        }
    }

    /// `{ "scope", "after"?: cursor, "reports"?: job id }`: one projection
    /// page, enriched by the reports of the `check` job `reports` of the same
    /// project, if given.
    fn view(&self, object: &Map<String, Value>, id: u64) -> Result<Value, (&'static str, String)> {
        let malformed = |message: &str| ("malformed_message", message.to_owned());
        let project = Project::parse(object.get("scope")).map_err(|m| malformed(&m))?;
        let after = match object.get("after") {
            None | Some(Value::Null) => None,
            Some(cursor) => {
                Some(Cursor::parse(cursor).ok_or_else(|| malformed("\"after\" is not a cursor"))?)
            }
        };
        let retained;
        let reports: &[Report] = match object.get("reports") {
            None | Some(Value::Null) => &[],
            Some(job) => {
                let job_id = job
                    .as_u64()
                    .filter(|id| *id <= MAX_INTEGER)
                    .ok_or_else(|| malformed("\"reports\" must be a job id"))?;
                retained = self.retained(job_id)?;
                match retained.0.downcast_ref::<Outcome>() {
                    Some(Outcome::Checked {
                        project: of,
                        reports,
                        ..
                    }) if *of == project.id => reports,
                    _ => {
                        return Err((
                            "no_recovery_result",
                            format!("job {job_id} retained no reports of this project"),
                        ));
                    }
                }
            }
        };
        let page = projection::project(
            self.store,
            Some(project.id),
            &self.composition.root_label,
            project.access(),
            reports,
            after.as_ref(),
            PAGE_BUDGET,
        )
        .map_err(|e| ("recovery_failed", e.to_string()))?;
        Ok(json!({ "type": "recovery_view", "id": id, "page": page.to_json() }))
    }

    /// `{ "scope", "operation_id", "decision": "keep" | "accept", "offset"? }`:
    /// a page of what keeping, or accepting the current situation of, the
    /// adopted operation would relinquish now, with the digest of the
    /// complete list a confirmation names.
    fn obligations(
        &self,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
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
        let failed = |e: PersistenceError| ("recovery_failed", e.to_string());
        let record = owned(
            self.store,
            &self.composition.root_label,
            &project,
            &operation,
        )
        .map_err(failed)?
        .ok_or_else(|| ("recovery_refused", NOT_OWNED.to_owned()))?;
        let derived = match decision {
            Decision::Keep => legacy::keepable(self.store, &operation),
            Decision::Accept => legacy::acceptable(self.store, &operation, project.access()),
        };
        let obligations = match derived {
            Ok(obligations) => obligations,
            Err(DurableError::Refused(why)) => return Err(("recovery_refused", why)),
            Err(error) => return Err(("recovery_failed", error.to_string())),
        };
        let total = obligations.len();
        if offset > total {
            return Err(malformed("\"offset\" is beyond the obligations"));
        }
        let digest = obligations_digest(self.store, &record, decision, &obligations);
        let (page, next) = paged(obligations.iter().map(relinquished_json), offset, total);
        Ok(json!({
            "type": "recovery_obligations",
            "id": id,
            "operation_id": operation.as_str(),
            "decision": decision.as_str(),
            "digest": digest,
            "total": total,
            "offset": offset,
            "obligations": page,
            "next": next,
        }))
    }

    /// `{ "job_id", "offset"? }`: a page of the reconciliation request the
    /// job retained, its items followed by its accepted obligations.
    fn result(
        &self,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
        let job_id = object
            .get("job_id")
            .and_then(Value::as_u64)
            .filter(|id| *id <= MAX_INTEGER)
            .ok_or_else(|| {
                (
                    "malformed_message",
                    "\"job_id\" must be a job id".to_owned(),
                )
            })?;
        let offset = offset(object)?;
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
            let engine = Engine::new(Limits {
                execution_threads: threads,
                ..Limits::QUALIFICATION
            })
            .unwrap();
            Fixture {
                _scratch: scratch,
                db,
                composition: Arc::new(composition),
                engine,
                submission: 0,
            }
        }

        fn store(&self) -> Store {
            Store::open_expecting(&self.db, GENERATION).unwrap()
        }

        /// An interrupted native operation of `project`: `executing`, its
        /// items planned, nothing of it on storage.
        fn seed(&self, n: u8, project: i64, items: u32, path: &str) -> OperationId {
            let id = OperationId::parse(&format!("{n:032x}")).unwrap();
            let mut store = self.store();
            store
                .write(|w| {
                    w.insert_operation(&NewOperation {
                        id: id.clone(),
                        label: "Watermark".to_owned(),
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
            let work = Work::Recovery {
                composition: Arc::clone(&self.composition),
                request,
            };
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
            let work = Work::Recovery {
                composition: Arc::clone(&self.composition),
                request,
            };
            let admitted = self.engine.submit(self.submission, &grant, work).unwrap();
            assert!(self.engine.wait_settled(Duration::from_secs(30)).settled());
            Ok(self.engine.status(admitted.id).unwrap())
        }

        fn view(&self, fields: Value) -> Result<Value, (&'static str, String)> {
            let store = self.store();
            let session = Session {
                store: &store,
                composition: &self.composition,
                engine: &self.engine,
            };
            let Value::Object(object) = fields else {
                panic!("not an object");
            };
            let reply = session.respond("recovery_view", &object, 1);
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
        let store = fx.store();
        let jobs = Jobs {
            engine: &fx.engine,
            staging,
            codec,
            recovery: with_recovery.then(|| protocol::Recovery {
                store: &store,
                composition: &fx.composition,
            }),
            gated,
        };
        let input: Vec<u8> = frames.iter().flat_map(frame).collect();
        let mut out = Vec::new();
        let code = protocol::serve(
            &mut &input[..],
            &mut out,
            &mut io::sink(),
            &IDENTITY,
            Some(&jobs),
        );
        assert_eq!(code, 0);
        drop(jobs);
        store.close().unwrap();
        decode(&out)
    }

    /// Archive and Watermark plans arrive at the gate, so `archive_staging`,
    /// `archive_create` and `watermark_create` exist only where every job is
    /// gated and the composition grants the roots and the codec.
    #[test]
    fn archive_jobs_are_admitted_only_by_the_gated_composition_with_its_codec() {
        let codec = Arc::new(crate::codec::tests::script("exit 64", Duration::from_secs(30)));
        let hello = json!({ "type": "hello", "protocol": 2, "capabilities": ["jobs"] });
        for kind in ["archive_staging", "archive_create", "watermark_create"] {
            let fx = Fixture::new(0);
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
        }
    }

    #[test]
    fn recovery_is_offered_only_by_its_composition_and_only_with_jobs() {
        let fx = Fixture::new(0);
        fx.seed(1, 7, 2, "out/a");
        let hello = |capabilities: Value| json!({ "type": "hello", "protocol": 2, "capabilities": capabilities });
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

        let requests = [
            hello(json!(["recovery", "jobs"])),
            view(2, "no-such-directory"),
            view(4, ".."),
        ];
        let granted = session(&fx, true, &requests);
        assert_eq!(granted[0]["capabilities"], json!(["jobs", "recovery"]));
        let page = &granted[1]["page"];
        assert_eq!(granted[1]["type"], "recovery_view");
        assert_eq!(granted[1]["id"], 2);
        assert_eq!(page["entries"].as_array().unwrap().len(), 1);
        let entry = &page["entries"][0];
        assert_eq!(entry["storage"], json!({ "state": "not_observed" }));
        assert_eq!(entry["items"].as_array().unwrap().len(), 2);
        assert_eq!(granted[2]["code"], "malformed_message");
        assert_eq!(granted[2]["id"], 4);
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
                "operations": 1, "settled": 0, "observed": 1,
                "registrations": { "delivered": 0, "committed": 0 },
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

    #[test]
    fn a_gated_recovery_job_acts_only_once_it_is_proceeded() {
        let fx = Fixture::composed(1, true);
        let id = fx.seed(1, 7, 1, "out/a");
        let hello = json!({ "type": "hello", "protocol": 2, "capabilities": ["jobs", "recovery"] });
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
                    label: "Watermark".to_owned(),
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
}
