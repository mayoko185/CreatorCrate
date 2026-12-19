//! One-time initialization of a genuinely new installation
//! (NAA-R11-02-DEP-03 Option A, MS-DEP03-R1 and R2, as amended by
//! DBF-L4-WP2B-C-C1 and the user-approved direct automatic initialization
//! of DBF-L4-WP2B-C-C2).
//!
//! [`initialize`] is the only production constructor of a
//! [`ProvisioningAuthority`]. Its callers are ordinary startup
//! (`connected`), which initializes a fresh installation directly, with no
//! operator step, and completes an interrupted initialization; and the
//! operator's `--initialize-installation` command, kept for administrative
//! use. The authority is exercised only where everything examinable under
//! the installation's ownership shows no evidence of a previous
//! installation ([`examine`]). A complete loss of every such evidence
//! cannot be told from a new installation, and is accepted as one:
//!
//! - no other process holds the application database (the supplementary
//!   probe);
//! - the standing is [`Standing::Absent`]: no lifecycle evidence, publication
//!   remnant, authentication storage or outgoing authentication file;
//! - the installation root holds nothing but the projects root, when that is
//!   directly beneath it (and, when completing an interrupted
//!   initialization, what that attempt itself created); a projects root
//!   beside or elsewhere outside the installation root is examined where it
//!   is, under the same rule below;
//! - no application database, journal, write-ahead log or shared memory
//!   exists;
//! - the projects root is absent, or a directory holding no content an
//!   installation manages (no `.creatorcrate` entry, no project directory
//!   with an ownership marker): an existing artwork library is legitimate,
//!   but an installation whose application data was lost or not mounted is
//!   never initialized over its projects.
//!
//! Every other standing is refused unchanged: an established installation,
//! an outgoing authority awaiting conversion, ambiguity and damaged or lost
//! authority (whose reconstruction is NAA-WP7's, never initialization's).
//!
//! **Consumption.** The authority is consumed durably by the provisioning's
//! own `Preparing(Provisioning)` evidence, published first: from then on the
//! installation is no longer absent. The application database is created
//! next (the native initializer, `Creation::Authorized`), then the
//! authentication store is established and verified, and `Active` evidence
//! completes the installation, after which ordinary startup proceeds as for
//! any established installation and initialization refuses. An interruption leaves
//! `InterruptedPreparation(Provisioning)`, which ordinary startup and the
//! operator's command both complete, and nothing else does: under the same
//! identities, once the root still holds nothing but what the attempt itself
//! creates, the attempt's own authentication storage (positively identified)
//! is removed and established again with a fresh pepper (no frontend ran, so
//! nothing derived from the earlier one exists), and the initializer
//! validates or completes the application database it created.
//!
//! **Resources.** Before anything is materialized, the connection and the
//! new authority's standing bytes are reserved in a ledger carrying the
//! approved allocation of that authority (as the startup examination does),
//! and held until the store is verified. The application database
//! initializer runs before the store is opened, never beside it, with its
//! accepted unaccounted footprint (DBF-L4-WP1).

use std::fmt;
use std::path::{Path, PathBuf};

use rustix::fs::AtFlags;
use rustix::io::Errno;

use super::allocation::{self, CONNECTION_BYTES, InstallationFacts};
use super::conversion::ConversionError;
use super::evidence::{self, Evidence, Identity, Origin};
use super::layout::{self, DATABASE, DIRECTORY, EVIDENCE, EVIDENCE_TEMPORARY_PREFIX, JOURNAL};
use super::service::{ServiceError, standing_bytes};
use super::store::{Authority, Shape, Sizes};
use super::{AuthError, Installation, Object, Provisioned, ProvisioningAuthority, Standing, secrets};

/// What the operator's initialization is for.
pub(crate) struct Request<'a> {
    /// The application database (`DATABASE_PATH`), absolute.
    pub(crate) database: &'a Path,
    /// The projects root (`PROJECTS_ROOT`), absolute.
    pub(crate) projects: &'a Path,
    /// Creates, or validates and completes, the application database:
    /// the native initializer with creation authorized. Its error is a
    /// bounded failure line.
    pub(crate) create_database: &'a mut dyn FnMut() -> Result<(), String>,
}

/// A completed initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Initialized {
    pub(crate) installation: Identity,
    pub(crate) store: Identity,
    /// Whether an interrupted initialization was completed.
    pub(crate) completed: bool,
}

/// Why the installation was not initialized. Before the preparing evidence
/// nothing changed; after it the installation stays an interrupted
/// initialization that this command completes.
#[derive(Debug)]
pub(crate) enum InitializationError {
    Storage(AuthError),
    /// The supplementary probe found another holder of the application
    /// database, or could not inspect it.
    Holder(ConversionError),
    /// The installation is not new, nor an interrupted initialization.
    Standing(Standing),
    /// Something a genuinely new installation does not hold.
    NotPristine(Obstacle),
    /// The interrupted attempt's authentication storage is not positively
    /// its own: left as it is.
    Unidentified,
    /// The application database initializer refused or failed.
    Database(String),
    Resources(ServiceError),
    Random(Errno),
    #[cfg(test)]
    Interrupted(stop::Stop),
}

/// What contradicts a genuinely new installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Obstacle {
    /// An entry of the installation root (its name, bounded).
    RootEntry(String),
    /// The application database or one of its companions exists.
    Database(PathBuf),
    /// The projects root is neither absent nor a readable directory.
    Projects,
    /// An entry of the projects root that an earlier installation manages
    /// (its name, bounded).
    ApplicationContent(String),
}

impl fmt::Display for InitializationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InitializationError::Storage(error) => write!(f, "authentication storage: {error}"),
            InitializationError::Holder(error) => write!(f, "the application database is not exclusively available: {error}"),
            InitializationError::Standing(standing) => {
                write!(f, "the installation is not new: {}", super::standing_name(standing))?;
                match standing {
                    Standing::Established { .. } => f.write_str(" (already initialized; nothing to do)"),
                    Standing::Unconverted | Standing::UnexaminedLegacy => {
                        f.write_str(" (an outgoing authentication authority exists; it is converted, never initialized over)")
                    }
                    _ => f.write_str(" (initialization never repairs or reconstructs authority)"),
                }
            }
            InitializationError::NotPristine(Obstacle::RootEntry(name)) => {
                write!(f, "the installation root is not empty: it holds {name:?}")
            }
            InitializationError::NotPristine(Obstacle::Database(path)) => {
                write!(f, "an application database already exists: {}", path.display())
            }
            InitializationError::NotPristine(Obstacle::Projects) => {
                f.write_str("the projects root is neither absent nor a readable directory")
            }
            InitializationError::NotPristine(Obstacle::ApplicationContent(name)) => write!(
                f,
                "the projects root holds content an earlier installation manages ({name:?}): an installation is never initialized over another installation's projects"
            ),
            InitializationError::Unidentified => {
                f.write_str("the interrupted initialization's authentication storage is not positively its own; left as it is")
            }
            InitializationError::Database(line) => write!(f, "the application database was not initialized: {line}"),
            InitializationError::Resources(error) => write!(f, "the new authority cannot be accommodated: {error:?}"),
            InitializationError::Random(errno) => write!(f, "the kernel's random source failed: {errno}"),
            #[cfg(test)]
            InitializationError::Interrupted(stop) => write!(f, "interrupted at {stop:?}"),
        }
    }
}

impl From<AuthError> for InitializationError {
    fn from(error: AuthError) -> InitializationError {
        InitializationError::Storage(error)
    }
}

/// Test-only interruption points of the initialization, armed per thread.
#[cfg(test)]
pub(crate) mod stop {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Stop {
        /// After the preparing evidence, before the application database.
        AfterIntent,
        /// After the application database, before authentication storage.
        AfterDatabase,
    }

    thread_local! {
        static ARMED: Cell<Option<Stop>> = const { Cell::new(None) };
    }

    pub(crate) fn arm(stop: Stop) {
        ARMED.with(|armed| armed.set(Some(stop)));
    }

    pub(super) fn point(stop: Stop) -> Result<(), super::InitializationError> {
        if ARMED.with(Cell::get) == Some(stop) {
            ARMED.with(|armed| armed.set(None));
            return Err(super::InitializationError::Interrupted(stop));
        }
        Ok(())
    }
}

/// What [`examine`] found eligible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Eligible {
    /// A genuinely new installation: no evidence of a previous one.
    New,
    /// An interrupted initialization of these identities, whose authority
    /// its preparing evidence already consumed.
    Interrupted { installation: Identity, store: Identity },
}

/// Examines, changing nothing, whether `installation` may be initialized for
/// the application database `database` and the projects root `projects`:
/// exactly the conditions [`initialize`] establishes before it acts.
pub(crate) fn examine(installation: &Installation, database: &Path, projects: &Path) -> Result<Eligible, InitializationError> {
    installation.admissible()?;
    installation.refuse_foreign_database_holders(database).map_err(InitializationError::Holder)?;
    let eligible = match installation.standing()? {
        Standing::Absent => Eligible::New,
        Standing::InterruptedPreparation(Origin::Provisioning) => match evidence::read(&installation.root)? {
            Some((Evidence::Preparing { installation, store, origin: Origin::Provisioning }, _)) => {
                Eligible::Interrupted { installation, store }
            }
            _ => return Err(InitializationError::Unidentified),
        },
        other => return Err(InitializationError::Standing(other)),
    };
    pristine(installation, database, projects, eligible != Eligible::New)?;
    Ok(eligible)
}

/// Examines, changing nothing and owning nothing, what lies outside an
/// installation root that does not exist yet: the application database and
/// its companions must be absent, and the projects root absent or free of
/// another installation's content. Advisory only: [`initialize`] examines
/// everything again under the new root's ownership.
pub(crate) fn examine_outside(database: &Path, projects: &Path) -> Result<(), InitializationError> {
    database_absent(database)?;
    projects_eligible(projects)
}

/// Initializes the new installation `installation` owns for `request`, or
/// completes its interrupted initialization (see the module documentation).
/// Called only by the callers the module documentation names.
pub(crate) fn initialize(installation: &Installation, request: Request<'_>) -> Result<Initialized, InitializationError> {
    let attempt = match examine(installation, request.database, request.projects)? {
        Eligible::New => None,
        Eligible::Interrupted { installation, store } => Some((installation, store)),
    };

    let pepper = secrets::pepper().map_err(|error| InitializationError::Random(error.0))?;
    let (identity, store) = match attempt {
        Some(identities) => identities,
        None => (Identity::generate()?, Identity::generate()?),
    };
    let record = Authority {
        installation: identity,
        store,
        retired: false,
        enabled: false,
        operator_username: None,
        password_hash: None,
        session_secret: None,
        csrf_pepper: String::from(pepper.expose()),
        generation: 1,
    };
    drop(pepper);
    if !record.consistent() {
        return Err(InitializationError::Storage(AuthError::InvalidAuthority));
    }
    // The new authority's own allocation holds what opening and verifying it
    // materialize, from before anything is created until it is verified.
    let octets = authority_octets(&record);
    let facts = InstallationFacts { sizes: Sizes { authority: octets, ..Sizes::default() }, installed: 0 };
    let opening = standing_bytes(octets)
        .checked_add(CONNECTION_BYTES)
        .ok_or(InitializationError::Resources(ServiceError::Unsupported { resource: crate::jobs::resources::Resource::Authentication }))?;
    let reservation = allocation::held(facts, opening).map_err(InitializationError::Resources)?;

    // The operator's authority, consumed durably by the preparing evidence.
    let authority = ProvisioningAuthority { _affirmed: () };
    let preparing = Evidence::Preparing { installation: identity, store, origin: Origin::Provisioning };
    match attempt {
        None => installation.published(evidence::publish_first(&installation.root, &preparing))?,
        Some(_) => dispose(installation, identity, store)?,
    }
    #[cfg(test)]
    stop::point(stop::Stop::AfterIntent)?;
    (request.create_database)().map_err(InitializationError::Database)?;
    #[cfg(test)]
    stop::point(stop::Stop::AfterDatabase)?;
    let ProvisioningAuthority { _affirmed: () } = authority;
    let Provisioned { installation: identity, store } = installation.establish_prepared(&record, &preparing)?;
    drop(reservation);
    Ok(Initialized { installation: identity, store, completed: attempt.is_some() })
}

/// The authority's text as stored in UTF-8: two identities, the activation
/// and its values.
pub(super) fn authority_octets(record: &Authority) -> u64 {
    let text = |value: &Option<String>| value.as_ref().map_or(0, String::len);
    (32 + 32 + "eligible".len()
        + text(&record.operator_username)
        + text(&record.password_hash)
        + text(&record.session_secret)
        + record.csrf_pepper.len()) as u64
}

/// Confirms that the installation holds nothing a genuinely new
/// installation does not, beside what an interrupted initialization
/// (`interrupted`) itself creates.
fn pristine(installation: &Installation, database_path: &Path, projects_path: &Path, interrupted: bool) -> Result<(), InitializationError> {
    // The canonical root the installation was established at.
    let root = installation.directory_path.parent().map(Path::to_path_buf).unwrap_or_default();
    let beneath = |path: &Path| {
        let parent = path.parent().and_then(|parent| std::fs::canonicalize(parent).ok());
        match (parent, path.file_name()) {
            (Some(parent), Some(name)) if parent == root => name.to_str().map(str::to_owned),
            _ => None,
        }
    };
    let database = beneath(database_path);
    let projects = beneath(projects_path);

    let listing = rustix::fs::Dir::read_from(&installation.root).map_err(|errno| AuthError::Access { object: Object::Root, errno })?;
    for entry in listing {
        let entry = entry.map_err(|errno| AuthError::Access { object: Object::Root, errno })?;
        let name = entry.file_name().to_string_lossy();
        if name == "." || name == ".." || projects.as_deref() == Some(name.as_ref()) {
            continue;
        }
        let created = interrupted
            && (name == EVIDENCE
                || name == DIRECTORY
                || name.starts_with(EVIDENCE_TEMPORARY_PREFIX)
                || database.as_deref().is_some_and(|database| {
                    name.strip_prefix(database).is_some_and(|rest| ["", "-journal", "-wal", "-shm"].contains(&rest))
                }));
        if !created {
            return Err(InitializationError::NotPristine(Obstacle::RootEntry(name.chars().take(100).collect())));
        }
    }
    if !interrupted {
        database_absent(database_path)?;
    }
    projects_eligible(projects_path)
}

/// Confirms that neither the application database nor any of its companions
/// exists.
fn database_absent(database: &Path) -> Result<(), InitializationError> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut path = database.as_os_str().to_owned();
        path.push(suffix);
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(InitializationError::NotPristine(Obstacle::Database(PathBuf::from(path)))),
        }
    }
    Ok(())
}

/// Confirms that the projects root is absent, or a readable directory
/// holding no content another installation manages.
fn projects_eligible(projects: &Path) -> Result<(), InitializationError> {
    match std::fs::symlink_metadata(projects) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(metadata) if metadata.is_dir() => projects_without_application_content(projects),
        _ => Err(InitializationError::NotPristine(Obstacle::Projects)),
    }
}

/// Confirms that the existing projects root holds no content an application
/// installation manages (MS-DEP03-R1 as corrected by NAA-R11-02-RESUME-03):
/// a new installation may use an existing artwork library, but never one
/// whose content shows the authority of an earlier installation, whose
/// application data would then be lost or not mounted. Application content
/// is what only an installation creates in the projects root: a direct entry
/// whose name begins `.creatorcrate` (the reserved native workspace, staging
/// and operation directories) and a direct project directory carrying the
/// project ownership marker. Nothing is followed through a symbolic link,
/// and nothing below a project directory's marker is read.
fn projects_without_application_content(projects: &Path) -> Result<(), InitializationError> {
    let unreadable = |_| InitializationError::NotPristine(Obstacle::Projects);
    for entry in std::fs::read_dir(projects).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let name = entry.file_name();
        let managed = name.as_encoded_bytes().len() >= APPLICATION_PREFIX.len()
            && name.as_encoded_bytes()[..APPLICATION_PREFIX.len()].eq_ignore_ascii_case(APPLICATION_PREFIX.as_bytes());
        let owned = || -> Result<bool, InitializationError> {
            if !entry.file_type().map_err(unreadable)?.is_dir() {
                return Ok(false);
            }
            match std::fs::symlink_metadata(entry.path().join(PROJECT_MARKER)) {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(_) => Err(InitializationError::NotPristine(Obstacle::Projects)),
            }
        };
        if managed || owned()? {
            return Err(InitializationError::NotPristine(Obstacle::ApplicationContent(name.to_string_lossy().chars().take(100).collect())));
        }
    }
    Ok(())
}

/// The name prefix of every entry an installation creates in its projects
/// root.
const APPLICATION_PREFIX: &str = ".creatorcrate";
/// The project ownership marker an installation writes into each project
/// directory it creates or adopts (`src/storage/project-ownership-marker.js`).
const PROJECT_MARKER: &str = ".creatorcrate-owner";

/// Removes the interrupted attempt's own authentication storage: an absent
/// directory needs nothing; otherwise its database must be absent, empty, or
/// a never-activated store of the attempt's identities. Everything is
/// identified before anything is removed.
fn dispose(installation: &Installation, identity: Identity, store: Identity) -> Result<(), InitializationError> {
    let unidentified = |_| InitializationError::Unidentified;
    let Some((directory, _)) = layout::open_directory(&installation.root).map_err(unidentified)? else {
        return Ok(());
    };
    let contents = layout::contents(&directory).map_err(unidentified)?;
    if contents.database.is_some() {
        let empty = !contents.journal
            && layout::lookup(&directory, DATABASE, Object::Database)?.is_some_and(|stat| stat.st_size == 0);
        if !empty {
            let (conn, shape) = installation.open_database(&directory, &contents).map_err(unidentified)?;
            let ours = matches!(&shape, Shape::Authentication(found)
                if found.installation == identity && found.store == store && !found.retired);
            if let Some(conn) = conn {
                installation.close_checked(conn)?;
            }
            if !ours {
                return Err(InitializationError::Unidentified);
            }
        }
    }
    let removal = |errno| AuthError::Access { object: Object::Directory, errno };
    for name in [JOURNAL, DATABASE] {
        match rustix::fs::unlinkat(&directory, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(errno) => return Err(removal(errno).into()),
        }
    }
    rustix::fs::fsync(&directory).map_err(removal)?;
    drop(directory);
    rustix::fs::unlinkat(&installation.root, DIRECTORY, AtFlags::REMOVEDIR).map_err(removal)?;
    rustix::fs::fsync(&installation.root).map_err(removal)?;
    Ok(())
}

#[cfg(test)]
mod tests;
