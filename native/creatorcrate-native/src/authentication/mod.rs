//! Independent authentication storage (dormant).
//!
//! The installation's authentication authority lives in its own SQLite
//! database, `APP_DATA_ROOT/authentication/authority.sqlite3`, and the
//! non-secret lifecycle evidence that names the installation and its one
//! eligible store lives beside it, at
//! `APP_DATA_ROOT/authentication-lifecycle.json`. Neither depends on the
//! application database, its connections, migrations or lifecycle.
//!
//! [`Installation`] is the private enclosing owner: it holds installation
//! ownership and the validated installation location together, and every
//! fallible operation borrows it, so no error, early return or store closure
//! ends ownership. Ownership is established before any authentication
//! storage is examined, opened, recovered or published, and is released
//! only when the owner itself is dropped, after every store it lent out and
//! only once every authentication connection is confirmed closed.
//!
//! [`Installation::standing`] classifies the installation from its evidence
//! and storage; [`Installation::open`] admits only an established
//! installation whose store matches its active evidence and, where that
//! evidence binds a pepper (version 2), whose stored pepper yields exactly
//! that binding;
//! [`Installation::provision`] initializes a new installation only with an
//! affirmative [`ProvisioningAuthority`], which only the operator's explicit
//! initialization command constructs ([`initialization`], NAA-R11-02-DEP-03):
//! missing files never authorize initialization.
//! [`Installation::convert`] ([`conversion`], NAA-WP4) transfers the
//! outgoing implementation's authority once, only under an affirmative
//! handoff authority, which only the operator's explicit offline conversion
//! command constructs ([`handoff`], NAA-R11-02-DEP-04). Nothing here
//! reconstructs lost authority, replaces credentials or authorizes requests;
//! under their own ownership, the operator's offline commands reconstruct
//! damaged authority ([`reconstruction`]), reset the forgotten
//! credentials of healthy enabled authority, authentication kept enabled
//! ([`reset`]), and replace damaged authority whose pepper the operator
//! declares irrecoverable ([`pepper_loss`]).
//!
//! The authentication authority ([`service`], NAA-WP3, NAA-WP3-C1) takes
//! ownership of the owner and holds every outstanding authentication
//! obligation; its service borrows it and the store it opens: credentials
//! ([`credentials`]), secrets ([`secrets`]), persistent sessions, login
//! throttling ([`throttle`]) and the transactional security mutations.
//! Expensive credential work runs isolated in one-shot child processes of
//! this executable ([`computation`]), created and held in custody by the
//! launch boundary ([`launch`]). The execution session's authentication
//! owner ([`owner`]) holds the authority on its own thread, serves typed
//! commands independently of the execution workers and retains custody of
//! whatever a retirement could not settle. The fixed-purpose CSRF and
//! application-ownership derivations ([`security`], NAA-WP5-A) are keyed
//! from the authority's pepper and decide no request by themselves.
//!
//! Exclusion is that of [`InstallationOwnership`]: advisory, for the opened
//! root directory object, among cooperating executables. Pathnames are not
//! stable object identities, and the installation state must stay in place
//! while owned; the binding checks here detect a root that no longer
//! resolves to the owned object at establishment, not arbitrary later
//! external replacement.

pub(crate) mod admission;
pub(crate) mod allocation;
mod computation;
pub(crate) mod conversion;
mod credentials;
mod evidence;
pub(crate) mod handoff;
pub(crate) mod initialization;
mod launch;
mod layout;
pub(crate) mod owner;
pub(crate) mod pepper_loss;
pub(crate) mod reconstruction;
pub(crate) mod recovery;
pub(crate) mod reset;
mod secrets;
pub(crate) mod security;
pub(crate) mod service;
mod store;
mod throttle;

pub(crate) use computation::{COMPUTE_FLAG, child_main as computation_main};
pub(crate) use secrets::{fill_random, lower_hex};
pub(crate) use credentials::{CredentialText, PasswordProblem};

use std::cell::{Cell, RefCell};
use std::fmt;
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;
use rustix::fs::{FlockOperation, Mode, OFlags};
use rustix::io::Errno;

use crate::installation_ownership::{InstallationOwnership, OwnershipError};

pub(crate) use evidence::{Damage, Evidence, Identity, Origin, PublicationError};
#[cfg(test)]
pub(crate) use evidence::{Operation as EvidenceOperation, fault as evidence_fault};
pub(crate) use layout::{Defect, ManagedPath, ManagedRole};
pub(crate) use store::{AuthenticationStore, Authority, Outcome};

use layout::{DATABASE, DIRECTORY, FileId};

/// The storage object a failure concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Object {
    Root,
    Directory,
    Database,
    Journal,
    Evidence,
    /// An entry of the authentication directory other than the database
    /// and its journal.
    Entry,
    Legacy,
    RandomSource,
}

/// Why the installation location was not established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocationError {
    NotAbsolute,
    ConfiguredNotAbsolute(ManagedRole),
    /// The root path does not resolve to the directory object that is owned.
    Unbound,
    /// The root path could not be resolved.
    Unresolvable(Errno),
    /// A configured storage location could not be resolved through its
    /// symbolic links, so its reach is not known.
    ConfiguredUnresolvable(ManagedRole),
    /// The process's mount table could not be read or interpreted, so
    /// mounted aliases of the reserved storage are not known.
    MountTable(Errno),
}

/// Why further use is refused until the installation's standing is
/// established again ([`Installation::standing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fence {
    /// An evidence publication's outcome or durability is not known.
    EvidencePublication,
    /// A transaction's outcome is not known (an issued commit, or a rollback
    /// that was not confirmed), or the store's authority changed.
    Commit,
    /// A connection's closure is not confirmed; the connection is in the
    /// installation's custody until a closure of it succeeds.
    Closure,
}

/// What the installation's evidence and storage establish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// No authentication evidence, storage, publication remnant or legacy
    /// authentication file. Initialization is eligible only with affirmative
    /// provisioning authority: absence alone proves nothing.
    Absent,
    /// The outgoing implementation's authentication files, positively
    /// verified, and no native evidence, storage or publication remnant: an
    /// existing installation awaiting conversion. Verification establishes
    /// the files' type and structure only; conversion validates and
    /// transfers their authority.
    Unconverted,
    /// The outgoing implementation's authentication files, each a safe
    /// regular file, at least one beyond the bounded inspection that
    /// standing performs, and no native evidence, storage or publication
    /// remnant. Size alone is no defect (NAA-WP4-R4): only conversion's
    /// accounted examination establishes whether they are valid.
    UnexaminedLegacy,
    /// Absence that something contradicts.
    Ambiguous(Ambiguity),
    /// A provisioning or conversion preparation that did not complete.
    InterruptedPreparation(Origin),
    /// Active evidence and its matching, eligible store.
    Established { installation: Identity, store: Identity },
    /// Active evidence and no store: established authority was lost.
    AuthorityLost { installation: Identity },
    /// A store of another installation, or another kind of database.
    ForeignStore,
    /// A store of this installation other than the one its evidence names.
    MismatchedStore,
    /// The evidence's store, durably retired.
    RetiredStore,
    /// Version-2 evidence and its matching, eligible store whose stored
    /// pepper does not yield the evidence's pepper binding: the store holds
    /// a pepper other than the one bound to the installation. Matching
    /// identities never conceal it. Never repaired, rebound or replaced.
    MismatchedPepper,
    /// A reconstruction that did not complete.
    InterruptedReconstruction,
    /// An irrecoverable-pepper replacement that was committed and did not
    /// complete ([`pepper_loss`]): only its explicit resumption proceeds.
    InterruptedPepperReplacement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ambiguity {
    /// Authentication storage exists without lifecycle evidence.
    StorageWithoutEvidence,
    /// An evidence publication temporary exists without evidence.
    PublicationRemnant,
    /// Something exists under an outgoing implementation's authentication
    /// filename that is not verified: an installation exists, and nothing
    /// establishes that it is eligible for conversion.
    UnverifiedLegacy,
}

/// A failure, reported by its kind and the object concerned, with no
/// secret, SQL, value or record contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AuthError {
    Ownership(OwnershipError),
    Location(LocationError),
    /// A configured storage location reaches a reserved authentication name.
    Collision(ManagedRole),
    Questionable { object: Object, defect: Defect },
    Access { object: Object, errno: Errno },
    /// Malformed or unsupported lifecycle evidence.
    Evidence(Damage),
    Corrupt(Object),
    /// A later authentication schema version than this build supports.
    UnsupportedSchema,
    /// An authority record that is not exactly one consistent, eligible row.
    Inconsistent,
    /// SQLite did not take the required connection configuration.
    Configuration,
    Busy,
    Sqlite { object: Object, code: i32 },
    Fenced(Fence),
    /// The installation's one authentication connection is open.
    Connected,
    /// Ordinary opening of an installation that is not established.
    NotAdmitted(Standing),
    /// Provisioning of an installation that is not [`Standing::Absent`].
    ProvisioningRefused(Standing),
    /// The supplied initial authority is not a consistent record.
    InvalidAuthority,
    Publication(PublicationError),
    /// A transaction's outcome is not known: its commit was issued without
    /// a confirmed result, or its rollback was not confirmed.
    UncertainCommit,
    /// The stored authority's text holds more bytes once read than its
    /// holder reserved for it ([`Installation::limit_opening`]): a resource
    /// limit, never damage or an invalid credential. Nothing was read.
    Oversized { bytes: u64 },
    /// An exceptional conversion probe descriptor in the installation's
    /// custody could not be closed safely yet: `BUSY` when another
    /// descriptor of its file is open in the process, otherwise the errno
    /// of its identification or of reading the descriptor table. It stays in
    /// custody and the installation stays owned.
    ProbeCustody(Errno),
    #[cfg(test)]
    Simulated,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::Ownership(error) => write!(f, "installation ownership: {error}"),
            AuthError::Location(error) => write!(f, "installation location not established: {error:?}"),
            AuthError::Collision(role) => write!(f, "configured {role:?} storage reaches reserved authentication storage"),
            AuthError::Questionable { object, defect } => write!(f, "{object:?} refused as it is: {defect:?}"),
            AuthError::Access { object, errno } => write!(f, "{object:?} not accessible: {errno}"),
            AuthError::Evidence(damage) => write!(f, "lifecycle evidence {damage:?}"),
            AuthError::Corrupt(object) => write!(f, "{object:?} damaged"),
            AuthError::UnsupportedSchema => f.write_str("unsupported authentication schema version"),
            AuthError::Inconsistent => f.write_str("inconsistent authentication authority"),
            AuthError::Configuration => f.write_str("authentication database configuration refused"),
            AuthError::Busy => f.write_str("authentication database busy"),
            AuthError::Sqlite { object, code } => write!(f, "{object:?} SQLite failure (extended code {code})"),
            AuthError::Fenced(fence) => write!(f, "refused until standing is re-established ({fence:?})"),
            AuthError::Connected => f.write_str("the authentication connection is already open"),
            AuthError::NotAdmitted(standing) => write!(f, "not admitted: {}", standing_name(standing)),
            AuthError::ProvisioningRefused(standing) => write!(f, "provisioning refused: {}", standing_name(standing)),
            AuthError::InvalidAuthority => f.write_str("initial authority is not a consistent record"),
            AuthError::Publication(error) => write!(f, "lifecycle evidence publication: {error}"),
            AuthError::UncertainCommit => f.write_str("authentication transaction outcome unknown"),
            AuthError::Oversized { bytes } => write!(f, "the authentication authority needs {bytes} bytes beyond its reservation"),
            AuthError::ProbeCustody(errno) => write!(f, "a withheld probe descriptor cannot be closed safely yet: {errno}"),
            #[cfg(test)]
            AuthError::Simulated => f.write_str("simulated interruption"),
        }
    }
}

impl std::error::Error for AuthError {}

/// The standing's name, without identities.
fn standing_name(standing: &Standing) -> &'static str {
    match standing {
        Standing::Absent => "absent",
        Standing::Unconverted => "unconverted",
        Standing::UnexaminedLegacy => "unexamined legacy",
        Standing::Ambiguous(_) => "ambiguous",
        Standing::InterruptedPreparation(_) => "interrupted preparation",
        Standing::Established { .. } => "established",
        Standing::AuthorityLost { .. } => "authority lost",
        Standing::ForeignStore => "foreign store",
        Standing::MismatchedStore => "mismatched store",
        Standing::RetiredStore => "retired store",
        Standing::MismatchedPepper => "mismatched pepper",
        Standing::InterruptedReconstruction => "interrupted reconstruction",
        Standing::InterruptedPepperReplacement => "interrupted pepper replacement",
    }
}

/// Affirmative, trusted authority to provision a new installation. It is
/// neither an option nor a flag: in production only
/// [`initialization::initialize`] constructs it, and only over an
/// installation examined as showing no evidence of a previous one (by
/// ordinary startup or the explicit initialization command) or to complete
/// an initialization whose authority was already consumed durably.
pub(crate) struct ProvisioningAuthority {
    _affirmed: (),
}

impl ProvisioningAuthority {
    #[cfg(test)]
    pub(crate) fn affirmed() -> ProvisioningAuthority {
        ProvisioningAuthority { _affirmed: () }
    }
}

/// The validated initial authority a provisioning establishes, in the
/// existing representations. Its `Debug` output names nothing secret.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct InitialAuthority {
    pub(crate) enabled: bool,
    pub(crate) operator_username: Option<String>,
    pub(crate) password_hash: Option<String>,
    pub(crate) session_secret: Option<String>,
    pub(crate) csrf_pepper: String,
}

impl fmt::Debug for InitialAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitialAuthority").field("enabled", &self.enabled).finish_non_exhaustive()
    }
}

/// The identities a completed provisioning established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Provisioned {
    pub(crate) installation: Identity,
    pub(crate) store: Identity,
}

/// What the database header says before SQLite reads the file.
enum Header {
    Authentication,
    Foreign,
}

/// The private enclosing owner: installation ownership bound to the
/// validated installation location.
pub(crate) struct Installation {
    root: OwnedFd,
    /// The resolved root's authentication directory, for SQLite.
    directory_path: PathBuf,
    fence: Cell<Option<Fence>>,
    /// Whether an authentication connection may be open: a lent store's, or
    /// one in `unclosed`.
    connected: Cell<bool>,
    /// Connections whose checked closure failed, in the owner's custody:
    /// never used again, only closed (by [`Installation::standing`] or the
    /// owner's drop). While any is held the installation stays connected
    /// and fenced.
    unclosed: RefCell<Vec<Connection>>,
    /// The retirement deadline every connection's lock waits observe, from
    /// its opening on ([`Installation::bind_interruption`]).
    interruption: RefCell<Option<Arc<store::Interruption>>>,
    /// The most bytes validation may materialize of the authority's text
    /// ([`Installation::limit_opening`]); `None` reads it whatever its size.
    opening_limit: Cell<Option<u64>>,
    /// Whether databases are opened strictly read-only
    /// ([`Installation::inspect_only`]).
    inspecting: Cell<bool>,
    /// An application database descriptor a conversion probe could not
    /// close safely ([`conversion::ProbeCustody`]); settled with the
    /// connections in custody ([`Installation::settle_closure`]).
    probe_custody: conversion::ProbeCustody,
    /// Released when the owner is dropped, after every other field, unless
    /// closure settlement still fails then ([`Drop`]).
    ownership: Option<InstallationOwnership>,
}

impl Installation {
    /// Acquires ownership of the installation root `root` (absolute) and
    /// binds it to the validated location: the root path must still resolve
    /// to the owned directory object, and no configured storage location
    /// may reach the reserved authentication names. A failure releases
    /// nothing anyone else holds and changes nothing.
    pub(crate) fn establish(root: &Path, configured: &[ManagedPath]) -> Result<Installation, AuthError> {
        Self::bind(root, configured, None)
    }

    /// [`Installation::establish`] with the root's ownership already held:
    /// the ownership the deployment's storage preparation acquired before it
    /// prepared the root (`elevation`), so no other holder can own the
    /// prepared root in between. It is bound exactly as an acquired one is;
    /// a failure releases it.
    pub(crate) fn establish_owned(
        root: &Path,
        configured: &[ManagedPath],
        ownership: InstallationOwnership,
    ) -> Result<Installation, AuthError> {
        Self::bind(root, configured, Some(ownership))
    }

    fn bind(root: &Path, configured: &[ManagedPath], held: Option<InstallationOwnership>) -> Result<Installation, AuthError> {
        if !root.is_absolute() {
            return Err(AuthError::Location(LocationError::NotAbsolute));
        }
        let object = Object::Root;
        let fd = rustix::fs::open(root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
            .map_err(|errno| AuthError::Access { object, errno })?;
        let ownership = match held {
            Some(ownership) => ownership,
            None => InstallationOwnership::acquire(root).map_err(AuthError::Ownership)?,
        };
        // The owned object is locked, so a lock request through another
        // open description of the same object is refused. One that succeeds
        // reached another object; closing `fd` on return releases it.
        match rustix::fs::flock(&fd, FlockOperation::NonBlockingLockExclusive) {
            Err(errno) if errno == Errno::WOULDBLOCK || errno == Errno::AGAIN => {}
            Ok(()) => return Err(AuthError::Location(LocationError::Unbound)),
            Err(errno) => return Err(AuthError::Access { object, errno }),
        }
        let canonical = std::fs::canonicalize(root).map_err(|error| {
            AuthError::Location(LocationError::Unresolvable(Errno::from_io_error(&error).unwrap_or(Errno::IO)))
        })?;
        let held = FileId::of(&rustix::fs::fstat(&fd).map_err(|errno| AuthError::Access { object, errno })?);
        for path in [root, canonical.as_path()] {
            match rustix::fs::stat(path) {
                Ok(stat) if FileId::of(&stat) == held => {}
                _ => return Err(AuthError::Location(LocationError::Unbound)),
            }
        }
        layout::reserve(root, &canonical, &fd, configured)?;
        Ok(Installation {
            root: fd,
            directory_path: canonical.join(DIRECTORY),
            fence: Cell::new(None),
            connected: Cell::new(false),
            unclosed: RefCell::new(Vec::new()),
            interruption: RefCell::new(None),
            opening_limit: Cell::new(None),
            inspecting: Cell::new(false),
            probe_custody: conversion::ProbeCustody::default(),
            ownership: Some(ownership),
        })
    }

    /// Binds every connection this installation opens from now on, its
    /// first statement included, to `interruption`'s deadline (`None`
    /// unbinds): the authority that owns the installation binds it before it
    /// opens anything, so a retirement reaches every lock wait of opening,
    /// validation, standing and reconciliation.
    pub(crate) fn bind_interruption(&self, interruption: Option<Arc<store::Interruption>>) {
        *self.interruption.borrow_mut() = interruption;
    }

    /// Limits what validation materializes of the authority's text to
    /// `limit` bytes (`None`: no limit): a larger authority is refused as
    /// [`AuthError::Oversized`] before it is read, by opening and standing
    /// alike, so its holder can reserve for it first.
    pub(crate) fn limit_opening(&self, limit: Option<u64>) {
        self.opening_limit.set(limit);
    }

    /// While `on`, every database [`Installation::standing`] and identification
    /// open is opened strictly read-only ([`store::inspect`]): a hot rollback
    /// journal is never rolled back or deleted and is reported as
    /// [`AuthError::Questionable`] `{ Journal, HotJournal }`, the standing
    /// unresolved. Ordinary opening ([`Installation::open`]) never inspects.
    pub(crate) fn inspect_only(&self, on: bool) {
        self.inspecting.set(on);
    }

    pub(crate) fn fenced(&self) -> Option<Fence> {
        self.fence.get()
    }

    /// Launches the deployment's frontend covered by this installation's
    /// ownership ([`InstallationOwnership::launch_frontend`]).
    pub(crate) fn launch_frontend(
        &self,
        program: &crate::installation_ownership::frontend::Program,
        channel: std::os::fd::BorrowedFd<'_>,
    ) -> Result<crate::installation_ownership::frontend::Frontend, crate::installation_ownership::frontend::LaunchError> {
        let ownership = self.ownership.as_ref().expect("held until the owner is dropped");
        ownership.launch_frontend(program, channel)
    }

    fn fence(&self, fence: Fence) {
        if self.fence.get().is_none() {
            self.fence.set(Some(fence));
        }
    }

    /// Checked settlement of everything in the owner's custody, which the
    /// enclosing lifecycle requires before it releases the installation:
    /// every connection whose closure failed, and an exceptional conversion
    /// probe descriptor. Each is attempted; whatever does not settle stays in
    /// custody, and the first failure is reported. Nothing is released here.
    pub(crate) fn settle_closure(&self) -> Result<(), AuthError> {
        let connections = self.settle_connections();
        let probe = self.probe_custody.settle().map_err(AuthError::ProbeCustody);
        connections.and(probe)
    }

    /// Settles everything in the owner's custody and only then, with no
    /// authentication connection left, releases installation ownership. On
    /// failure nothing is released: the owner is returned, still owning the
    /// installation, with the failure.
    pub(crate) fn release(self) -> Result<(), (Installation, AuthError)> {
        if let Err(error) = self.settle_closure() {
            return Err((self, error));
        }
        if self.connected.get() {
            return Err((self, AuthError::Connected));
        }
        // Settled: the drop's own settlement finds nothing and releases.
        drop(self);
        Ok(())
    }

    /// Closes every connection in custody. Each that still does not close
    /// stays in custody and the first failure is reported; once none
    /// remains, the installation is no longer connected.
    fn settle_connections(&self) -> Result<(), AuthError> {
        let mut unclosed = self.unclosed.borrow_mut();
        if unclosed.is_empty() {
            return Ok(());
        }
        let mut failure = None;
        for conn in std::mem::take(&mut *unclosed) {
            if let Err((conn, error)) = store::close(conn) {
                unclosed.push(conn);
                failure.get_or_insert(error);
            }
        }
        match failure {
            Some(error) => Err(error),
            None => {
                self.connected.set(false);
                Ok(())
            }
        }
    }

    fn admissible(&self) -> Result<(), AuthError> {
        if let Some(fence) = self.fence.get() {
            return Err(AuthError::Fenced(fence));
        }
        if self.connected.get() {
            return Err(AuthError::Connected);
        }
        Ok(())
    }

    /// Establishes the installation's actual standing from its evidence and
    /// storage (rolling back a hot journal of an active store if there is
    /// one, except in inspection, which reports it unresolved instead), and
    /// lifts a fence once it has. Refused while the installation's
    /// connection is open.
    ///
    /// A fence is lifted only once what it guards is settled: an uncertain
    /// evidence publication by synchronizing the evidence and its directory
    /// (reading it back proves nothing durable), which every examination
    /// does, an unconfirmed closure by closing the retained connection.
    /// Standing establishes the storage's validity, not whether a particular
    /// uncertain mutation committed: that reconciliation belongs to the
    /// mutation's owner before any reliance on it or retry.
    pub(crate) fn standing(&self) -> Result<Standing, AuthError> {
        // A probe descriptor in custody concerns the application database,
        // not this storage; only the lifecycle's release awaits it.
        self.settle_connections()?;
        if self.connected.get() {
            return Err(AuthError::Connected);
        }
        let (standing, opened) = self.examine()?;
        if let Some((conn, _)) = opened {
            self.close_checked(conn)?;
        }
        self.fence.set(None);
        Ok(standing)
    }

    /// Ordinary validated opening: admits only an established installation,
    /// whose active evidence names the store found, eligible, with a valid
    /// schema and consistent authority whose pepper agrees with the
    /// evidence's binding. Never creates anything. Never in inspection.
    pub(crate) fn open(&self) -> Result<AuthenticationStore<'_>, AuthError> {
        self.admissible()?;
        if self.inspecting.get() {
            return Err(AuthError::Configuration);
        }
        match self.examine()? {
            (_, Some((conn, authority))) => {
                self.connected.set(true);
                Ok(AuthenticationStore::new(self, conn, authority))
            }
            (standing, None) => Err(AuthError::NotAdmitted(standing)),
        }
    }

    /// Initializes a new installation's authentication storage with
    /// `initial`, under the affirmative `authority`: only where the
    /// installation is [`Standing::Absent`], publishing preparing evidence
    /// with fresh identities, exclusively creating the database and
    /// establishing its schema and authority in one transaction, reopening
    /// and verifying it, then publishing active evidence. Any failure leaves
    /// what was done in place, recognizable as an interrupted preparation;
    /// nothing is removed or repaired.
    pub(crate) fn provision(
        &self,
        authority: ProvisioningAuthority,
        initial: InitialAuthority,
    ) -> Result<Provisioned, AuthError> {
        let ProvisioningAuthority { _affirmed: () } = authority;
        self.admissible()?;
        let installation = Identity::generate()?;
        let store = Identity::generate()?;
        let record = Authority {
            installation,
            store,
            retired: false,
            enabled: initial.enabled,
            operator_username: initial.operator_username,
            password_hash: initial.password_hash,
            session_secret: initial.session_secret,
            csrf_pepper: initial.csrf_pepper,
            generation: 1,
        };
        if !record.consistent() {
            return Err(AuthError::InvalidAuthority);
        }
        match self.examine()? {
            (Standing::Absent, None) => {}
            (standing, opened) => {
                if let Some((conn, _)) = opened {
                    self.close_checked(conn)?;
                }
                return Err(AuthError::ProvisioningRefused(standing));
            }
        }
        let preparing = Evidence::Preparing { installation, store, origin: Origin::Provisioning };
        self.published(evidence::publish_first(&self.root, &preparing))?;
        #[cfg(test)]
        if tests::fault::take(tests::fault::Fault::StopAfterPreparing) {
            return Err(AuthError::Simulated);
        }
        self.establish_prepared(&record, &preparing)
    }

    /// Completes a provisioning whose preparing evidence names `record`'s
    /// identities: exclusively creates the storage, establishes the schema
    /// and authority in one transaction, reopens and verifies it, then
    /// publishes active evidence. Any failure leaves what was done in place,
    /// recognizable as an interrupted preparation.
    fn establish_prepared(&self, record: &Authority, preparing: &Evidence) -> Result<Provisioned, AuthError> {
        let (installation, store) = (record.installation, record.store);
        let directory = self.create_storage()?;
        let mut conn = store::connect(&self.directory_path.join(DATABASE), self.interruption.borrow().as_ref())?;
        match store::establish(&mut conn, record) {
            Outcome::Committed(()) => self.close_checked(conn)?,
            Outcome::RolledBack(error) => {
                self.close_checked(conn)?;
                return Err(error);
            }
            Outcome::Uncertain(_) => {
                self.fence(Fence::Commit);
                self.close_checked(conn)?;
                return Err(AuthError::UncertainCommit);
            }
        }
        #[cfg(test)]
        if tests::fault::take(tests::fault::Fault::StopAfterEstablishing) {
            return Err(AuthError::Simulated);
        }
        let contents = layout::contents(&directory)?;
        let (conn, shape) = self.open_database(&directory, &contents)?;
        let verified = matches!(&shape, store::Shape::Authentication(found) if found == record);
        if let Some(conn) = conn {
            self.close_checked(conn)?;
        }
        if !verified {
            return Err(AuthError::Inconsistent);
        }
        let active = Evidence::Active { installation, store };
        self.published(evidence::replace(&self.root, preparing, &active))?;
        Ok(Provisioned { installation, store })
    }

    /// Maps a publication result, fencing the installation when its
    /// outcome is uncertain.
    fn published(&self, result: Result<(), PublicationError>) -> Result<(), AuthError> {
        result.map_err(|error| {
            if matches!(error, PublicationError::Uncertain(_)) {
                self.fence(Fence::EvidencePublication);
            }
            AuthError::Publication(error)
        })
    }

    /// Exclusively creates the authentication directory and an empty
    /// database file, each with its required mode and synchronized into its
    /// directory.
    fn create_storage(&self) -> Result<OwnedFd, AuthError> {
        let access = |object| move |errno| AuthError::Access { object, errno };
        rustix::fs::mkdirat(&self.root, DIRECTORY, Mode::from_raw_mode(layout::DIRECTORY_MODE))
            .map_err(access(Object::Directory))?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let directory = rustix::fs::openat(&self.root, DIRECTORY, flags, Mode::empty()).map_err(access(Object::Directory))?;
        // The creation modes are narrowed by the umask; the required modes
        // are set exactly, on objects this operation just created.
        rustix::fs::fchmod(&directory, Mode::from_raw_mode(layout::DIRECTORY_MODE)).map_err(access(Object::Directory))?;
        rustix::fs::fsync(&self.root).map_err(access(Object::Root))?;
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = rustix::fs::openat(&directory, DATABASE, flags, Mode::from_raw_mode(layout::FILE_MODE))
            .map_err(access(Object::Database))?;
        rustix::fs::fchmod(&file, Mode::from_raw_mode(layout::FILE_MODE)).map_err(access(Object::Database))?;
        rustix::fs::fsync(&file).map_err(access(Object::Database))?;
        drop(file);
        rustix::fs::fsync(&directory).map_err(access(Object::Directory))?;
        Ok(directory)
    }

    /// Closes a connection of this installation, the lent store's or one it
    /// opened itself. If closure is not confirmed the connection passes into
    /// custody and the installation stays connected and fenced.
    fn close_checked(&self, conn: Connection) -> Result<(), AuthError> {
        match store::close(conn) {
            Ok(()) => {
                self.connected.set(!self.unclosed.borrow().is_empty());
                Ok(())
            }
            Err((conn, error)) => {
                self.unclosed.borrow_mut().push(conn);
                self.connected.set(true);
                self.fence(Fence::Closure);
                Err(error)
            }
        }
    }

    /// Classifies the installation. An established installation's open
    /// connection and validated authority are returned with it.
    ///
    /// Whatever the evidence name holds is first made durable. A publication
    /// can be visible without being durable, and an owner that saw it fail
    /// may be gone (dropped, or its process ended) before settling it: an
    /// in-memory fence cannot reach the next owner, and the failure that left
    /// it unsettled can also prevent recording anything durable about it. So
    /// no owner relies on visible evidence it has not itself synchronized; a
    /// failed synchronization refuses and fences this owner.
    fn examine(&self) -> Result<(Standing, Option<(Connection, Authority)>), AuthError> {
        self.published(evidence::confirm_durable(&self.root))?;
        // The whole record: a version-2 binding is checked against the
        // store's pepper below.
        let found = evidence::read_record(&self.root)?.map(|(record, _)| record);
        let remnants = layout::evidence_remnants(&self.root)?;
        let legacy = layout::legacy(&self.root)?;
        let directory = layout::open_directory(&self.root)?;
        let contents = match &directory {
            Some((fd, _)) => Some(layout::contents(fd)?),
            None => None,
        };
        let (installation, store, binding) = match found {
            None if directory.is_some() => return Ok((Standing::Ambiguous(Ambiguity::StorageWithoutEvidence), None)),
            None if remnants => return Ok((Standing::Ambiguous(Ambiguity::PublicationRemnant), None)),
            None => {
                let standing = match legacy {
                    layout::Legacy::Absent => Standing::Absent,
                    layout::Legacy::Verified => Standing::Unconverted,
                    layout::Legacy::Oversized => Standing::UnexaminedLegacy,
                    layout::Legacy::Unverified => Standing::Ambiguous(Ambiguity::UnverifiedLegacy),
                };
                return Ok((standing, None));
            }
            Some(evidence::Record { evidence: Evidence::Preparing { origin, .. }, .. }) => {
                return Ok((Standing::InterruptedPreparation(origin), None));
            }
            Some(evidence::Record { evidence: Evidence::Reconstructing { .. }, .. }) => {
                return Ok((Standing::InterruptedReconstruction, None));
            }
            Some(evidence::Record { evidence: Evidence::Replacing { .. }, .. }) => {
                return Ok((Standing::InterruptedPepperReplacement, None));
            }
            Some(evidence::Record { evidence: Evidence::Active { installation, store }, binding }) => (installation, store, binding),
        };
        let (Some((directory, _)), Some(contents)) = (directory, contents) else {
            return Ok((Standing::AuthorityLost { installation }, None));
        };
        if contents.database.is_none() {
            return Ok((Standing::AuthorityLost { installation }, None));
        }
        let (conn, shape) = self.open_database(&directory, &contents)?;
        let outcome = match shape {
            store::Shape::Foreign => Ok(Standing::ForeignStore),
            store::Shape::Unsupported => Err(AuthError::UnsupportedSchema),
            store::Shape::Authentication(authority) => {
                if authority.installation != installation {
                    Ok(Standing::ForeignStore)
                } else if authority.store != store {
                    Ok(Standing::MismatchedStore)
                } else if authority.retired {
                    Ok(Standing::RetiredStore)
                } else if !evidence::agrees(binding.as_ref(), &authority.csrf_pepper, installation) {
                    Ok(Standing::MismatchedPepper)
                } else if let Some(conn) = conn {
                    return Ok((Standing::Established { installation, store }, Some((conn, authority))));
                } else {
                    Err(AuthError::Inconsistent)
                }
            }
        };
        if let Some(conn) = conn {
            self.close_checked(conn)?;
        }
        outcome.map(|standing| (standing, None))
    }

    /// Opens and validates the database the listing `contents` found in
    /// `directory`. Without a journal to roll back, the header is checked
    /// before SQLite reads the file, so a foreign or write-ahead-logged file
    /// is refused untouched. SQLite must reach the object that was found.
    fn open_database(
        &self,
        directory: &OwnedFd,
        contents: &layout::Contents,
    ) -> Result<(Option<Connection>, store::Shape), AuthError> {
        let expected = contents.database.ok_or(AuthError::Access { object: Object::Database, errno: Errno::NOENT })?;
        let inspecting = self.inspecting.get();
        if inspecting && contents.journal {
            // SQLite treats a journal beside a zero-page database as not hot
            // and reads the empty file: its standing still depends on that
            // journal.
            let size = layout::lookup(directory, DATABASE, Object::Database)?.map(|stat| stat.st_size);
            if size == Some(0) {
                return Err(AuthError::Questionable { object: Object::Journal, defect: Defect::HotJournal });
            }
        }
        if !contents.journal && matches!(header(directory)?, Header::Foreign) {
            return Ok((None, store::Shape::Foreign));
        }
        let path = self.directory_path.join(DATABASE);
        let interruption = self.interruption.borrow();
        let conn = if inspecting { store::inspect(&path, interruption.as_ref())? } else { store::connect(&path, interruption.as_ref())? };
        drop(interruption);
        let reached = rustix::fs::stat(&path).map(|stat| FileId::of(&stat));
        let named = layout::lookup(directory, DATABASE, Object::Database);
        if !matches!((reached, named), (Ok(a), Ok(Some(b))) if a == expected && FileId::of(&b) == expected) {
            self.close_checked(conn)?;
            return Err(AuthError::Location(LocationError::Unbound));
        }
        match store::validate(&conn, self.opening_limit.get()) {
            Ok(shape) => Ok((Some(conn), shape)),
            Err(error) => {
                self.close_checked(conn)?;
                Err(error)
            }
        }
    }
}

impl Drop for Installation {
    /// Ownership is released only once every authentication connection is
    /// confirmed closed. Closure of a connection in custody is retried here,
    /// and a checked closure finalizes statements nothing can reach, the only
    /// cause for which SQLite refuses closure in this build, so custody ends
    /// in established closure. Nothing waits here.
    ///
    /// An exceptional conversion probe descriptor in custody is settled the
    /// same checked way, while the installation is still owned.
    ///
    /// Ordinarily nothing unsettled reaches this drop: the enclosing
    /// lifecycle retains the installation, its exclusion held, until checked
    /// settlement succeeds, and only then releases it. Should settlement
    /// still fail here, the owner was destroyed contrary to that eligibility
    /// and nothing survives it to keep custody: releasing ownership would end
    /// exclusion while a connection or the probe descriptor may still hold
    /// locks, so the unsettled custody and ownership are kept for the rest of
    /// the process instead. This defensive backstop is not settlement.
    /// No designated surviving authority holder exists to receive them
    /// (NAA-WP1-R10, DBF-L4-WP2B).
    fn drop(&mut self) {
        if self.settle_closure().is_err() {
            std::mem::forget(std::mem::take(self.unclosed.get_mut()));
            self.probe_custody.abandon();
            std::mem::forget(self.ownership.take());
        }
    }
}

/// Reads the database header through a no-follow descriptor.
fn header(directory: &OwnedFd) -> Result<Header, AuthError> {
    let object = Object::Database;
    let (file, _) = layout::open_file(directory, DATABASE, object)?
        .ok_or(AuthError::Access { object, errno: Errno::NOENT })?;
    let mut bytes = Vec::with_capacity(100);
    file.take(100).read_to_end(&mut bytes).map_err(|error| AuthError::Access {
        object,
        errno: Errno::from_io_error(&error).unwrap_or(Errno::IO),
    })?;
    if bytes.len() < 100 || &bytes[..16] != b"SQLite format 3\0" {
        return Err(AuthError::Corrupt(object));
    }
    // File format write and read versions: 1 is rollback journaling, 2 WAL.
    match (bytes[18], bytes[19]) {
        (1, 1) => {}
        (2, _) | (_, 2) => return Err(AuthError::Questionable { object, defect: Defect::WriteAheadLog }),
        _ => return Err(AuthError::Corrupt(object)),
    }
    let application_id = i32::from_be_bytes([bytes[68], bytes[69], bytes[70], bytes[71]]);
    Ok(if application_id == store::APPLICATION_ID { Header::Authentication } else { Header::Foreign })
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
pub(crate) mod service_tests;
