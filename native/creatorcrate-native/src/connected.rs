//! The connected native composition (DBF-L4-WP2B, bounded by NAA-R11-02):
//! the Rust-led deployment process (NAA-R11-02-DEP-01 Option T2,
//! MS-R11-02-R1 to R5). This process is the deployment's entrypoint. It owns
//! the installation continuously from before anything of it is examined
//! until checked release, establishes the native authentication authority,
//! composes the production worker, and only then launches the web frontend
//! as its child, covered by the same ownership and connected over the
//! protocol 3 channel it is given. It supervises the frontend and governs
//! the retirement of both.
//!
//! Startup order:
//!
//! 1. Installation ownership ([`Installation::establish`]): the installation
//!    root's lock, bound to its validated location, with every configured
//!    storage location kept away from the reserved authentication names.
//!    Nothing of the installation is examined, opened or changed before it,
//!    and a contended installation is refused at once.
//! 2. Outgoing-authority exclusion: no other process may hold the
//!    application database (the conversion probe,
//!    [`Installation::refuse_foreign_database_holders`]); a surviving or
//!    nonparticipating web process is refused before anything is opened.
//! 3. Authority establishment ([`establish_authority`]): an established
//!    installation proceeds; a conversion interrupted after its exchange is
//!    rolled forward; an interrupted initialization, whose authority its
//!    preparing evidence already consumed, is completed by the accepted
//!    initialization (`authentication::initialization`); every other
//!    standing is refused unchanged. A fresh installation is initialized
//!    directly by the accepted initialization, with no operator step
//!    (DBF-L4-WP2B-C-C2), but only where everything it examines under the
//!    installation's ownership shows no evidence of a previous installation
//!    ([`initialization::examine`]): an empty application volume and a
//!    projects root holding nothing an installation manages (artwork alone
//!    is no such evidence). Damaged, lost or ambiguous authority, an
//!    application database without authority, another installation's
//!    projects, a migration in progress and unmounted storage are refused
//!    unchanged, never initialized over. A complete loss of every such
//!    evidence cannot be told from a new installation, and is accepted as
//!    one. An absent root (a new application volume) is examined outside
//!    first, then created empty, owned and examined again before anything
//!    is initialized. A fresh conversion, and the repetition of one
//!    interrupted before its exchange, run only in the operator's offline
//!    conversion command (`authentication::handoff`, NAA-R11-02-DEP-04),
//!    never in serving startup.
//! 4. Pre-ledger examination ([`allocation::examine`]) and the
//!    installation-specific allocation ([`Allocation::selected`]) beside the
//!    approved production capacities, in the engine's one ledger.
//! 5. The application database's generation (the native initializer, which
//!    runs while this process owns the installation and no frontend exists),
//!    the codec, the store and the reserved native workspace. A composition
//!    whose legacy adoption is active, as the deployment's is, then adopts the
//!    legacy recovery records (`recovery::legacy::adoption`): this process owns
//!    the installation and no frontend exists, so none of their writers does.
//!    A failure or a stop leaves the rest of them for the next start and never
//!    refuses this one.
//! 6. The frontend ([`Client::Frontend`]): launched with the installation's
//!    locked description inherited and its end of the protocol channel. A
//!    launch that fails once its child exists keeps that child in custody,
//!    killed; the installation is released only once its group is confirmed
//!    ended within the one retirement standing, and otherwise stays owned
//!    until this process exits ([`refuse`]).
//! 7. The execution root ([`lifecycle::start`]), the write owner and read
//!    service, the automatic recovery of what earlier sessions left
//!    (`recovery::automatic`), the adoption of older projects and the cleanup
//!    of their manifests (`ownership::background`), and the protocol session
//!    over the channel, served at once. Neither waits for the frontend or its
//!    readiness.
//!
//! Readiness: until [`lifecycle::ready`] installs the opened owner in the
//! engine, every typed authentication request is answered
//! `authentication_unavailable`; an opening that fails never installs it and
//! begins the governed stop. A process whose authentication never became
//! ready exits with a failure status, never as a successful startup.
//!
//! Retirement: the protocol session's end (the frontend closing its channel
//! or exiting), the client's `engine_shutdown`, a termination signal
//! ([`stop`]), a failed opening or a failed startup begins retirement within
//! the one deadline in force (RET-01). The first of them records the
//! process's one retirement standing ([`begin`]); every later stop changes
//! nothing, and the root's construction, the engine, authentication,
//! retirement, settlement and the frontend's escalation all consume that
//! standing. A stop before the execution root exists is its
//! construction-time retirement, so no engine is constructed outside it and
//! authentication is never opened; a stop while authentication is opening
//! interrupts the opening at the standing's drain at once. The frontend's
//! publication and the stop standing are one step, so whichever comes
//! second asks the frontend to exit and owns its escalation. A stop asks the
//! frontend to exit (`SIGTERM` to its process group); a frontend that ended
//! the session exits by itself. Whatever of its group remains at the
//! retirement's drain is killed, and it must be reaped and its group found
//! empty by the same deadline. The engine, its write owner and the read
//! service are waited for and reported, and the application database's
//! closure is recorded in the root as verified: confirmed only once the
//! write owner ended with its store closed and every read thread was joined
//! with its connections closed ([`lifecycle::Database`]). The root is polled
//! until checked settlement, which requires that confirmed closure, makes
//! the installation eligible, and only once the frontend's group has also
//! ended is it released ([`lifecycle::release`]). Release is then confirmed
//! by a fresh acquisition: a surviving holder of the description keeps the
//! installation owned, which is reported as incomplete retirement without
//! naming the holder. A closure left unconfirmed, or a retirement that does
//! not settle by the deadline, is reported and exits with the incomplete
//! retirement status, the installation still owned by this process (and by
//! whatever frontend process survives) until it exits. Settlement, and the
//! end of a frontend's group, count only when confirmed before the deadline:
//! one confirmed at or after it, however it came about, is reported as
//! eventual, not timely, and is incomplete retirement too. The same deadline
//! governs the installation's release itself, on every path that ends a
//! retirement standing ([`relinquish`]): it is read again at the release
//! boundary, after whatever ran since settlement was observed, and an
//! installation reached only at or after it is kept, not released late; and
//! a fresh acquisition that confirms the release only at or after it shows
//! the installation eventually available, never a timely retirement. Nothing
//! is restarted, and no deadline is added.
//!
//! Exit status (A-D01): 0 for a successful governed retirement; 1 for an
//! ordinary startup or runtime failure whose governed retirement was
//! confirmed; [`INCOMPLETE_RETIREMENT`] (3) for an incomplete governed
//! retirement, which takes precedence over an earlier ordinary failure,
//! whose diagnostics are kept.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::authentication::allocation::{self, Allocation};
use crate::authentication::conversion::ConversionError;
use crate::authentication::initialization::{self, Eligible, InitializationError, Initialized, Obstacle};
use crate::authentication::owner::{Custody, Program, system_clock};
use crate::authentication::service::Settings;
use crate::authentication::{Installation, ManagedPath, ManagedRole, Origin, Standing};
use crate::installation_ownership::frontend::{self, Exit, Frontend};
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::jobs::{self, Retirement, envelope::Envelope};
use crate::recovery::automatic::Automatic;
use crate::recovery::legacy::adoption::{self, LegacyAdoption};
use crate::{Ends, INCOMPLETE_RETIREMENT, NAME, close_store, lifecycle, protocol};

/// How often readiness, the frontend and retirement settlement are
/// observed: an observation cadence within the governing deadline, never a
/// deadline or an allowance of its own.
const OBSERVATION: Duration = Duration::from_millis(5);

/// The environment variable naming the frontend's channel descriptor.
pub(crate) const CHANNEL_VARIABLE: &str = "CREATORCRATE_NATIVE_CHANNEL_FD";
/// The environment variable carrying the application database's generation
/// the composition serves.
pub(crate) const GENERATION_VARIABLE: &str = "CREATORCRATE_NATIVE_GENERATION";

/// Where the application database's generation comes from.
pub(crate) enum Generation<'a> {
    /// Given by the caller (the in-process composition tests).
    #[cfg_attr(not(test), expect(dead_code, reason = "the deployment initializes its database itself"))]
    Expected(&'a str),
    /// The native initializer over this migration directory, which may
    /// install the native candidate schema but never creates the database.
    Initialized(&'a Path),
}

/// What the connected composition is started over.
pub(crate) struct Configuration<'a> {
    /// The installation root (`APP_DATA_ROOT`), absolute.
    pub(crate) installation: &'a Path,
    /// The application database and where its generation comes from.
    pub(crate) database: &'a Path,
    pub(crate) generation: Generation<'a>,
    /// The projects root whose reserved native workspace recovery uses.
    pub(crate) projects: &'a Path,
    /// Every other configured storage location of the installation (backups,
    /// previews, managed assets, temporary), kept away from the reserved
    /// authentication names with the database and the projects root.
    pub(crate) managed: Vec<ManagedPath>,
    /// The Node.js executable and the codec adapter script.
    pub(crate) codec: (&'a Path, &'a Path),
    pub(crate) settings: Settings,
    /// The managed Backups kept after each published Backup
    /// (`BACKUP_RETENTION_COUNT`; zero keeps all), applied by the managed
    /// Backup authority the composition grants (`crate::backup`).
    pub(crate) backup_retention: u64,
    /// Whether the application's log keeps records of the level `debug`
    /// (`PERSIST_DEBUG_LOGS`).
    pub(crate) debug_logs: bool,
    /// How often the session scans the Watermarks by itself
    /// (`AUTO_SCAN_INTERVAL_MINUTES`), as the application does the projects.
    pub(crate) scan_interval: Option<std::time::Duration>,
    /// The installation root's ownership, held since the deployment's storage
    /// preparation prepared the root (`elevation`): startup binds it instead
    /// of acquiring its own, so exclusion is continuous from preparation on.
    pub(crate) prepared: Option<InstallationOwnership>,
    /// Whether the composition takes over the legacy recovery records.
    pub(crate) legacy_adoption: LegacyAdoption,
}

/// The frontend program: the Node.js executable and its script.
pub(crate) struct FrontendProgram<'a> {
    pub(crate) node: &'a Path,
    pub(crate) script: &'a Path,
}

/// Who the protocol session is served to.
pub(crate) enum Client<'a, R, W> {
    /// The frontend this composition launches, covered by its ownership.
    Frontend(FrontendProgram<'a>),
    /// Ends the caller serves (the in-process composition tests).
    #[cfg_attr(not(test), expect(dead_code, reason = "the deployment always launches its frontend"))]
    Ends(Ends<'a, R, W>),
}

/// The process's governed stop. The lock is held only to record or read the
/// standing and for the frontend's signals and non-blocking reaping, never
/// across a launch, an opening, protocol communication or a wait, and the
/// execution root's lock is never taken under it.
struct Governed {
    /// The one retirement this process's composition retires within,
    /// recorded at the first stop (a termination signal, a failed opening,
    /// a failed startup or the session's end) and never extended: every
    /// later stop, the root's construction, retirement, settlement and the
    /// frontend's escalation consume it.
    retirement: Option<Retirement>,
    /// The launched frontend, in custody until its group has ended.
    frontend: Option<Frontend>,
    /// An installation kept until the process exits: its application
    /// database closed unconfirmed or a failed launch's frontend was not
    /// confirmed ended in time before the execution root took it, or the
    /// retirement's deadline passed before it was relinquished.
    retained: Option<Installation>,
}

static GOVERNED: Mutex<Governed> = Mutex::new(Governed { retirement: None, frontend: None, retained: None });

fn governed() -> MutexGuard<'static, Governed> {
    GOVERNED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The recorded retirement standing, if a stop has begun.
fn recorded() -> Option<Retirement> {
    governed().retirement
}

/// Records `proposed` as the process's retirement standing unless one is
/// already recorded, then gives the standing in force to the execution
/// root: its engine and any pending or opened authentication owner retire
/// within it at once, and a root still being constructed takes it as its
/// construction-time retirement. Returns the standing and whether this call
/// recorded it.
fn begin(proposed: Retirement) -> (Retirement, bool) {
    let (timing, first) = {
        let mut governed = governed();
        match governed.retirement {
            Some(recorded) => (recorded, false),
            None => (*governed.retirement.insert(proposed), true),
        }
    };
    let _ = lifecycle::retire_within(timing);
    (timing, first)
}

/// The retirement a stop proposes: the one the engine is already retiring
/// within (its client's `engine_shutdown`), or the budget from now.
fn proposed(engine: Option<&jobs::Engine>) -> Retirement {
    let now = Instant::now();
    engine.and_then(jobs::Engine::retirement).unwrap_or_else(|| Retirement::new(now, now + jobs::RETIREMENT_BUDGET))
}

/// Begins the governed stop once (a termination signal, or a failed opening
/// of a composition with a frontend): records the process's retirement
/// standing and gives it to the execution root ([`begin`]), asks the
/// frontend to exit, then kills whatever of its group remains at that
/// retirement's drain. Runs on the caller's own thread, which it holds until
/// the drain at the latest; the composition's main thread reaps. A frontend
/// not yet published is asked and escalated by the composition instead:
/// publication finds the recorded standing ([`launch`]).
pub(crate) fn stop(why: &str) {
    let engine = lifecycle::engine();
    let (timing, first) = begin(proposed(engine.as_deref()));
    drop(engine);
    if !first {
        return;
    }
    let _ = writeln!(io::stderr(), "{NAME}: stopping: {why}");
    signal_frontend(libc::SIGTERM);
    while Instant::now() < timing.drain {
        if governed().frontend.as_mut().is_none_or(|frontend| frontend.observe().group_ended) {
            return;
        }
        thread::sleep(OBSERVATION);
    }
    signal_frontend(libc::SIGKILL);
}

fn signal_frontend(signal: libc::c_int) {
    if let Some(frontend) = governed().frontend.as_ref() {
        frontend.signal(signal);
    }
}

/// Ends a composition that failed before the execution root took the
/// installation: ownership is released, by the installation's own checked
/// closure settlement, only once the application database's store closed
/// under confirmation and any frontend whose launch failed was confirmed
/// ended by the standing's deadline ([`end_launched`]), and then as
/// [`abandon`] releases it: under the retirement standing a failed launch
/// or an earlier stop recorded, only within that standing's deadline and
/// confirmed by a fresh acquisition ([`relinquish`]). Otherwise the
/// installation stays owned until the process exits, and the status is
/// incomplete retirement ([`incomplete`]), never the ordinary failure's.
fn refuse(root: &Path, installation: Installation, store: crate::persistence::Store, err: &mut impl Write) -> u8 {
    let closed = close_store(store, err);
    let launched = governed().frontend.is_some();
    let ended = !launched || end_launched(err);
    if closed && ended {
        return abandon(root, installation, err);
    }
    let _ = writeln!(
        err,
        "{NAME}: {}; the installation stays owned until this process exits; retirement incomplete",
        match (closed, ended) {
            (false, false) => "the application database's closure and the frontend's timely end were not confirmed",
            (false, true) => "the application database's closure was not confirmed",
            _ => "the frontend's end was not confirmed by the retirement's deadline",
        }
    );
    governed().retained = Some(installation);
    incomplete(1, err)
}

/// Releases the installation of a startup that failed (status 1) before the
/// execution root took it, once nothing else of it is held. With no
/// retirement standing recorded this is an ordinary startup failure, which
/// dropping the installation releases. A recorded standing (a stop during
/// startup, or a failed launch's cleanup) governs the release as every
/// retirement's ([`relinquish`]): the failure's own success in closing the
/// store never erases that standing's expiry.
fn abandon(root: &Path, installation: Installation, err: &mut impl Write) -> u8 {
    match recorded() {
        Some(timing) => relinquish(root, installation, timing, 1, err),
        None => {
            drop(installation);
            1
        }
    }
}

/// Ends the frontend a failed launch left in custody, within the process's
/// one retirement standing ([`begin`]; a failed startup is a stop): it was
/// killed when its launch failed, whatever of its group remains at the drain
/// is killed again, and its members are reaped as they end. Returns whether
/// its group was confirmed ended by the standing's deadline. A group
/// confirmed ended leaves custody, even when confirmed only after the
/// deadline; one not confirmed ended stays in it. Never waits beyond that
/// deadline.
fn end_launched(err: &mut impl Write) -> bool {
    let (timing, _) = begin(proposed(None));
    let mut killed = false;
    loop {
        #[cfg(test)]
        hook::run(&hook::BEFORE_CLEANUP_OBSERVATION);
        let observed = governed().frontend.as_mut().map(Frontend::observe);
        #[cfg(test)]
        let observed = hook::unended(observed);
        // Read once the observation is complete: its confirmation shows only
        // that the group ended by now, so one made at or after the deadline
        // (a standing already expired, or this thread delayed across it)
        // establishes an eventual end, never a timely one (RET-01).
        let now = Instant::now();
        let late = now >= timing.deadline;
        if observed.is_none_or(|observed| observed.group_ended) {
            if let Some(exit) = observed.and_then(|observed| observed.exit) {
                let _ = writeln!(err, "{NAME}: frontend exited: {exit}");
            }
            governed().frontend = None;
            if late && observed.is_some() {
                let _ = writeln!(
                    err,
                    "{NAME}: the frontend's process group was confirmed ended only after the retirement's deadline: it ended eventually, not in time"
                );
                return false;
            }
            return true;
        }
        if late {
            let _ = writeln!(err, "{NAME}: the frontend's process group had not ended by the retirement's deadline; it stays in custody");
            return false;
        }
        if !killed && now >= timing.drain {
            killed = true;
            signal_frontend(libc::SIGKILL);
        }
        thread::sleep(OBSERVATION.min(timing.deadline.saturating_duration_since(now)));
    }
}

/// Runs the connected composition for `client` with the credential
/// computation `program`; returns the process's exit status.
pub(crate) fn serve<R: Read, W: Write + Send>(
    configuration: Configuration<'_>,
    program: Program,
    client: Client<'_, R, W>,
    err: &mut (impl Write + Send),
) -> u8 {
    let Configuration {
        installation: root,
        database,
        generation,
        projects,
        managed,
        codec: (node, adapter),
        settings,
        backup_retention,
        debug_logs,
        scan_interval,
        prepared,
        legacy_adoption,
    } = configuration;
    let mut configured = vec![
        ManagedPath { role: ManagedRole::ApplicationDatabase, path: database.to_owned() },
        ManagedPath { role: ManagedRole::Projects, path: projects.to_owned() },
    ];
    configured.extend(managed);
    let establishing = Establishing {
        root,
        database,
        projects,
        migrations: match generation {
            Generation::Initialized(migrations) => Some(migrations),
            Generation::Expected(_) => None,
        },
    };
    let established = match prepared {
        Some(ownership) => Installation::establish_owned(root, &configured, ownership),
        None => Installation::establish(root, &configured),
    };
    let installation = match established {
        Ok(installation) => installation,
        Err(e) => {
            let absent = std::fs::symlink_metadata(root).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            let Some(migrations) = establishing.migrations.filter(|_| absent) else {
                let _ = writeln!(err, "{NAME}: cannot own the installation: {e}");
                if absent {
                    let _ = writeln!(
                        err,
                        "{NAME}: APP_DATA_ROOT {} does not exist and this composition cannot initialize a new installation: for an existing installation run --migrate-installation into it; then start again",
                        root.display()
                    );
                }
                return 1;
            };
            match initialize_absent(&establishing, &configured, migrations, err) {
                Ok(installation) => installation,
                Err(e) => {
                    let _ = writeln!(err, "{NAME}: {e}");
                    return 1;
                }
            }
        }
    };
    // From here until the root takes it, a failure abandons the installation
    // ([`abandon`]): its checked closure settlement, then its ownership's
    // release, within any retirement standing a stop recorded meanwhile.
    if let Err(e) = establish_authority(&installation, &establishing, err) {
        let _ = writeln!(err, "{NAME}: {e}");
        return abandon(root, installation, err);
    }
    let facts = match allocation::examine(&installation) {
        Ok(facts) => facts,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot examine the installation's authentication: {e}");
            return abandon(root, installation, err);
        }
    };
    let allocation = match Allocation::selected(facts, Envelope::detect(), None) {
        Ok(allocation) => allocation,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: the installation's authentication cannot be allocated: {e}");
            return abandon(root, installation, err);
        }
    };
    let limits = jobs::Limits::production();
    let capacities = allocation.apply(jobs::capacities(&limits));

    // An unsettled managed Restore's retained original or set-aside
    // candidate is never opened, selected, repaired or removed here: the
    // installation's state is the operator's to resolve (`crate::restore`).
    match crate::restore::examine_material(database) {
        Ok((unsettled, residue)) => {
            for directory in residue {
                let _ = writeln!(err, "{NAME}: an unused Restore stage of an earlier process is left untouched in {}", directory.display());
            }
            if let Some(material) = unsettled.first() {
                let _ = writeln!(err, "{NAME}: {}", crate::restore::material_refusal(material));
                return abandon(root, installation, err);
            }
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: the application database's directory cannot be examined for Restore material: {e}");
            return abandon(root, installation, err);
        }
    }

    let generation = match generation {
        Generation::Expected(generation) => generation.to_owned(),
        Generation::Initialized(migrations) => {
            use crate::persistence::initialize::{self, Creation, Installation as Candidate};
            match initialize::initialize(database, migrations, Creation::Refused, Candidate::Authorized) {
                Ok(initialized) => initialized.generation,
                Err(e) => {
                    let _ = writeln!(err, "{NAME}: cannot initialize the application database: {}", initialize::report::failure_line(&e));
                    return abandon(root, installation, err);
                }
            }
        }
    };
    let codec = match crate::codec::Codec::node(node, adapter, None) {
        Ok(codec) => Arc::new(codec),
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot use the codec: {e}");
            return abandon(root, installation, err);
        }
    };
    let mut store = match crate::persistence::Store::open_expecting(database, &generation) {
        Ok(store) => store,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot open the native database: {e}");
            return abandon(root, installation, err);
        }
    };
    let backups = crate::backup::Managed::new(root, database, backup_retention);
    let restoration = Arc::new(crate::restore::Authority::new(database, establishing.migrations));
    let covers = Arc::new(crate::covers::storage::Covers::new(root));
    // Before anything of this session can stage or publish one.
    match crate::covers::storage::recover(covers.root(), |id| store.records_managed(id).map_err(std::io::Error::other)) {
        Ok(found) if found == crate::covers::storage::Recovered::default() => {}
        Ok(found) => {
            let _ = writeln!(err, "{NAME}: covers an earlier session left unrecorded: {} taken away, {} left for the next start", found.cleared, found.left);
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: covers an earlier session may have left unrecorded stay until the next start: {e}");
        }
    }
    let authorities = Some((backups, Arc::clone(&restoration), Arc::clone(&covers)));
    let composition = match crate::reserved_workspace(&mut store, database, projects, authorities, legacy_adoption, debug_logs, scan_interval) {
        Ok(composition) => composition,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot compose the reserved native workspace: {e}");
            return refuse(root, installation, store, err);
        }
    };
    if legacy_adoption == LegacyAdoption::Active {
        let (adopted, ended) = adoption::adopt_quiescent(&mut store, composition.root_label(), &mut || recorded().is_some());
        if adopted.found() {
            let _ = writeln!(err, "{NAME}: legacy recovery records: {adopted}");
        }
        if let Err(e) = ended {
            let _ = writeln!(err, "{NAME}: the remaining legacy recovery records stay under legacy ownership until the next start: {e}");
        }
    }
    #[cfg(test)]
    hook::before_execution();

    // The frontend is launched last before the root, while this process
    // still holds the installation itself: nothing it can reach exists before.
    let channel = match client {
        Client::Ends(ends) => Channel::Ends(ends),
        Client::Frontend(program) => {
            if recorded().is_some() {
                let _ = writeln!(err, "{NAME}: stopped before the frontend was launched");
                return refuse(root, installation, store, err);
            }
            #[cfg(test)]
            hook::run(&hook::BEFORE_LAUNCH);
            match launch(&installation, &program, &generation) {
                Ok(channel) => {
                    let _ = writeln!(err, "{NAME}: frontend launched under installation ownership");
                    channel
                }
                Err(e) => {
                    let _ = writeln!(err, "{NAME}: cannot launch the frontend: {e}");
                    return refuse(root, installation, store, err);
                }
            }
        }
    };
    let covered = matches!(channel, Channel::Frontend { .. });
    if let Some(group) = governed().frontend.as_ref().map(Frontend::group) {
        restoration.attach_frontend(group);
    }
    #[cfg(test)]
    hook::run(&hook::BEFORE_ROOT);

    let started = lifecycle::start(
        move || {
            // Read only once the root exists, being constructed: a stop
            // either finds the root or is found here, and is then the
            // root's construction-time retirement.
            if let Some(timing) = recorded() {
                let _ = lifecycle::retire_within(timing);
            }
            Ok(installation)
        },
        move || jobs::Engine::with_capacities(limits, Arc::new(Instant::now), capacities),
        program,
        move |ledger| allocation.allowances(ledger),
        system_clock(),
        settings,
        lifecycle::Database::Open,
    );
    let engine = match (started, lifecycle::engine()) {
        (Ok(()), Some(engine)) => engine,
        (outcome, engine) => {
            match outcome {
                Err(lifecycle::Failure::Retiring) => {
                    let _ = writeln!(err, "{NAME}: stopped before connected execution started");
                }
                outcome => {
                    let _ = writeln!(err, "{NAME}: cannot start connected execution: {:?}", outcome.err());
                }
            }
            let closed = close_store(store, err);
            drop(channel);
            let (timing, _) = begin(proposed(engine.as_deref()));
            drop(engine);
            end_frontend(covered);
            lifecycle::database_closed(closed);
            return settle(timing, 1, Ending { root, covered, requested: true }, err);
        }
    };
    #[cfg(test)]
    hook::before_handover(&store);
    let reads = match crate::own_database(&engine, database, &generation, store, err) {
        Ok(reads) => Arc::new(reads),
        Err(closed) => {
            drop(channel);
            let (timing, _) = begin(proposed(Some(&engine)));
            end_frontend(covered);
            return retire(engine, None, closed, timing, 1, Ending { root, covered, requested: true }, err);
        }
    };
    restoration.attach_engine(&engine);
    restoration.attach_reads(Arc::clone(&reads));
    if let Some(managed) = composition.backups()
        && let Err(e) = managed.attach_observations(engine.resources())
    {
        // Backups stay listed, created, deleted and restored; none can be
        // reported verified.
        let _ = writeln!(err, "{NAME}: Backup verifications cannot be recorded in this session: {e}");
    }
    observe_readiness(covered, err);
    let mut automatic = match Automatic::start(&engine, Arc::clone(&reads), Arc::clone(&composition)) {
        Ok(automatic) => Some(automatic),
        Err(e) => {
            // Every obligation stays recorded and protected, for a check.
            let _ = writeln!(err, "{NAME}: automatic recovery cannot start: {e}");
            None
        }
    };

    let mut ownership = match crate::ownership::background::start(&engine, Arc::clone(&composition)) {
        Ok(ownership) => Some(ownership),
        Err(e) => {
            // Projects that are not adopted stay as they are, refused alone.
            let _ = writeln!(err, "{NAME}: the adoption of project directories cannot start: {e}");
            None
        }
    };

    let jobs = protocol::Jobs {
        engine: &engine,
        staging: None,
        codec: Some(&codec),
        recovery: Some(protocol::Recovery { reads: &reads, composition: &composition }),
        gated: true,
        retires: true,
    };
    let code = channel.serve(err, &jobs);
    drop(jobs);
    // The session has ended, and a later signal begins nothing more. A
    // frontend that ended it, or exited, is not signalled: it exits by
    // itself, and whatever of its group remains at the drain is killed. A
    // stop that ended it has already asked the frontend to exit.
    let (timing, first) = begin(proposed(Some(&engine)));
    // What a job still holds goes with the job.
    covers.close();
    // They only enter work, which the engine's retirement settles; a schedule
    // that did not end is an incomplete retirement like any other thread's.
    let mut ended = true;
    for (schedule, what) in [(&mut automatic, "automatic recovery"), (&mut ownership, "the adoption of project directories")] {
        if !schedule.as_mut().is_none_or(|schedule| schedule.end_by(timing.deadline)) {
            let _ = writeln!(err, "{NAME}: {what} did not end by the retirement deadline");
            ended = false;
        }
    }
    retire(engine, Some(reads), ended, timing, code, Ending { root, covered, requested: !first }, err)
}

/// What startup establishes an installation for.
struct Establishing<'a> {
    root: &'a Path,
    database: &'a Path,
    projects: &'a Path,
    /// The application's migrations, with which an initialization creates
    /// the application database; `None` where the composition cannot
    /// initialize an installation.
    migrations: Option<&'a Path>,
}

impl Establishing<'_> {
    /// Runs the accepted initialization over `installation`: a fresh
    /// installation's, or the completion of an interrupted one.
    fn initialize(&self, installation: &Installation, migrations: &Path) -> Result<Initialized, InitializationError> {
        use crate::persistence::initialize::{self, Creation, Installation as Candidate};
        let mut create_database = || {
            initialize::initialize(self.database, migrations, Creation::Authorized, Candidate::Authorized)
                .map(drop)
                .map_err(|error| initialize::report::failure_line(&error))
        };
        initialization::initialize(
            installation,
            initialization::Request { database: self.database, projects: self.projects, create_database: &mut create_database },
        )
    }
}

/// The way forward for an installation whose authority is damaged, lost,
/// ambiguous or interrupted in recovery: startup never repairs or replaces
/// it, and never initializes over it (fresh initialization and established
/// recovery stay separate).
const RECOVERY_GUIDANCE: &str = "startup never repairs, replaces or initializes over it, and nothing was changed: restore the application volume, or follow the authentication recovery procedures (--examine-authentication-recovery and --reconstruct-authentication with the independent recovery export, or the command an interrupted recovery names) in docs/native/DEPLOYMENT.md";

/// Why an installation that has no authority is not initialized, with the
/// operator's way forward. Nothing was changed.
fn not_new(e: &InitializationError) -> String {
    let next = match e {
        InitializationError::NotPristine(Obstacle::ApplicationContent(_)) => {
            "this deployment's application data is missing or not mounted: restore or mount it; a new installation is never initialized over another installation's projects"
        }
        InitializationError::NotPristine(_) => {
            "if this deployment held CreatorCrate data, its application storage is incomplete, missing or not mounted: restore or mount it; to move an existing installation here use --migrate-installation"
        }
        _ => "resolve the reason above, then start again",
    };
    format!("the installation has no authentication authority but is not a new installation, so it is not initialized: {e}; {next}; nothing was changed")
}

/// Initializes a fresh installation at the absent installation root of
/// `establishing` (a new application volume): only where its parent exists,
/// no migration into it is in progress and nothing outside it shows a
/// previous installation. The root is then created empty, made durable and
/// owned, and the accepted initialization examines everything again under
/// that ownership before it acts. An interruption after the root's creation
/// leaves an empty root or an interrupted initialization, which the next
/// start initializes or completes. Returns the initialized installation, or
/// why it was not initialized.
fn initialize_absent(
    establishing: &Establishing<'_>,
    configured: &[ManagedPath],
    migrations: &Path,
    err: &mut impl Write,
) -> Result<Installation, String> {
    let root = establishing.root;
    let parent = root.parent().filter(|parent| std::fs::metadata(parent).is_ok_and(|metadata| metadata.is_dir())).ok_or_else(|| {
        format!(
            "APP_DATA_ROOT {} does not exist, nor does the directory meant to hold it: the application storage is not mounted; nothing was created",
            root.display()
        )
    })?;
    migration_remnant(root)?;
    initialization::examine_outside(establishing.database, establishing.projects).map_err(|e| not_new(&e))?;
    fresh(root, err);
    std::fs::DirBuilder::new()
        .mode(0o750)
        .create(root)
        .map_err(|e| format!("APP_DATA_ROOT {} could not be created: {e}; nothing was initialized", root.display()))?;
    // The root's entry is made durable before anything is published in it.
    std::fs::File::open(parent).and_then(|directory| directory.sync_all()).map_err(|e| {
        format!("the creation of APP_DATA_ROOT {} could not be made durable: {e}; nothing was initialized", root.display())
    })?;
    let installation =
        Installation::establish(root, configured).map_err(|e| format!("cannot own the new installation root: {e}; nothing was initialized"))?;
    let initialized = establishing.initialize(&installation, migrations).map_err(|e| format!("the installation was not initialized: {e}"))?;
    initialized_fresh(&initialized, err);
    Ok(installation)
}

/// Refuses initialization while a migration into `root` is in progress or
/// was interrupted: its work directory or publication commitment lies beside
/// the root, and only the migration command may complete it.
fn migration_remnant(root: &Path) -> Result<(), String> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else { return Ok(()) };
    for suffix in [".migration", ".migration-publication.json"] {
        let mut remnant = std::ffi::OsString::from(".");
        remnant.push(name);
        remnant.push(suffix);
        let path = parent.join(remnant);
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err(format!(
                "a migration into APP_DATA_ROOT {} is in progress or was interrupted ({} exists): complete it with --migrate-installation; nothing was initialized or created",
                root.display(),
                path.display()
            ));
        }
    }
    Ok(())
}

fn fresh(root: &Path, err: &mut impl Write) {
    let _ = writeln!(err, "{NAME}: no CreatorCrate installation exists at APP_DATA_ROOT {}: initializing a new installation", root.display());
}

fn initialized_fresh(initialized: &Initialized, err: &mut impl Write) {
    let _ = writeln!(err, "{NAME}: new installation {:?} initialized; authentication disabled", initialized.installation);
}

/// Establishes the installation's authentication authority before anything
/// else of the installation is used, or refuses unchanged. An installation
/// examined as fresh is initialized directly.
fn establish_authority(installation: &Installation, establishing: &Establishing<'_>, err: &mut impl Write) -> Result<(), String> {
    installation
        .refuse_foreign_database_holders(establishing.database)
        .map_err(|e| format!("another process holds the application database, so this deployment does not start: {e}"))?;
    let standing =
        installation.standing().map_err(|e| format!("cannot establish the installation's standing: {e}; {RECOVERY_GUIDANCE}"))?;
    match standing {
        Standing::Established { .. } => Ok(()),
        Standing::InterruptedPreparation(Origin::Conversion) => match installation.recover_conversion() {
            Ok(converted) => {
                let _ = writeln!(
                    err,
                    "{NAME}: the interrupted conversion was rolled forward ({} session rows, {} imported)",
                    converted.sessions.rows, converted.sessions.imported
                );
                Ok(())
            }
            Err(ConversionError::HandoffRequired) => Err(
                "the installation's conversion was interrupted before its exchange; it is repeated only by the operator's offline conversion command (--convert-installation) once the outgoing deployment is stopped and cannot restart; nothing was changed"
                    .to_owned(),
            ),
            Err(e) => Err(format!("the interrupted conversion could not be recovered: {e}")),
        },
        // Fresh only once the accepted examination finds no evidence of a
        // previous installation under this ownership.
        Standing::Absent => {
            let Some(migrations) = establishing.migrations else {
                return Err(
                    "the installation has no authentication authority and this composition cannot initialize a new installation; nothing was provisioned"
                        .to_owned(),
                );
            };
            match initialization::examine(installation, establishing.database, establishing.projects) {
                Ok(Eligible::New) => {}
                Ok(Eligible::Interrupted { .. }) => return Err("the installation's standing changed while it was examined; nothing was changed".to_owned()),
                Err(e) => return Err(not_new(&e)),
            }
            fresh(establishing.root, err);
            let initialized =
                establishing.initialize(installation, migrations).map_err(|e| format!("the installation was not initialized: {e}"))?;
            initialized_fresh(&initialized, err);
            Ok(())
        }
        // The initialization that began it consumed its authority durably
        // by its preparing evidence, and completes only the attempt's own
        // identities.
        Standing::InterruptedPreparation(Origin::Provisioning) => {
            let Some(migrations) = establishing.migrations else {
                return Err(
                    "the installation's initialization was interrupted and this composition cannot complete it; complete it with the operator's initialization command (--initialize-installation); nothing was changed"
                        .to_owned(),
                );
            };
            let initialized = establishing
                .initialize(installation, migrations)
                .map_err(|e| format!("the installation's interrupted initialization could not be completed: {e}"))?;
            let _ = writeln!(
                err,
                "{NAME}: the interrupted initialization was completed: installation {:?}; authentication disabled",
                initialized.installation
            );
            Ok(())
        }
        Standing::Unconverted | Standing::UnexaminedLegacy => Err(
            "the outgoing authentication authority awaits conversion, which only the operator's offline conversion command performs (--convert-installation), never startup; nothing was converted"
                .to_owned(),
        ),
        other => Err(format!(
            "the installation's authentication is not admitted: {}; {RECOVERY_GUIDANCE}",
            crate::authentication::AuthError::NotAdmitted(other)
        )),
    }
}

/// Where the protocol session runs.
enum Channel<'a, R, W> {
    Frontend { socket: OwnedFd, exited: OwnedFd },
    Ends(Ends<'a, R, W>),
}

impl<R: Read, W: Write + Send> Channel<'_, R, W> {
    fn serve(self, err: &mut (impl Write + Send), jobs: &protocol::Jobs) -> u8 {
        match self {
            Channel::Ends(ends) => ends.serve(err, Some(jobs)),
            Channel::Frontend { socket, exited } => {
                let output = socket.try_clone().and_then(|out| protocol::wire::FdOutput::over(out));
                let mut output = match output {
                    Ok(output) => output,
                    Err(e) => {
                        let _ = writeln!(err, "{NAME}: cannot prepare the frontend channel: {e}");
                        return 1;
                    }
                };
                let mut input = protocol::wire::WatchedInput { input: socket, watched: exited };
                // Both ends of this process close when the session returns,
                // which the frontend reads as the session's end.
                protocol::serve(&mut input, &mut output, err, &crate::IDENTITY, Some(jobs))
            }
        }
    }
}

/// Launches the frontend under the installation's ownership with its end of
/// a new protocol channel, and takes it into custody.
fn launch<'a, R, W>(installation: &Installation, program: &FrontendProgram<'_>, generation: &str) -> Result<Channel<'a, R, W>, String> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid array of two descriptors for socketpair to fill.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) } != 0 {
        return Err(format!("cannot create the protocol channel: {}", io::Error::last_os_error()));
    }
    // SAFETY: socketpair succeeded, so both are new descriptors owned here alone.
    let (socket, theirs) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let environment = std::env::vars_os()
        .filter(|(name, _)| name != CHANNEL_VARIABLE && name != GENERATION_VARIABLE)
        .chain([
            (OsString::from(CHANNEL_VARIABLE), OsString::from(frontend::CHANNEL_FD.to_string())),
            (OsString::from(GENERATION_VARIABLE), OsString::from(generation)),
        ]);
    let args = [program.node.as_os_str(), program.script.as_os_str()];
    let prepared = frontend::Program::new(program.node, &args, environment)
        .ok_or_else(|| "the frontend program, its arguments or the environment hold a NUL byte".to_owned())?;
    let launched = installation.launch_frontend(&prepared, theirs.as_fd()).map_err(|e| e.to_string())?;
    drop(theirs);
    #[cfg(test)]
    let mut launched = launched;
    #[cfg(test)]
    if hook::unwatched() {
        hook::run(&hook::BEFORE_UNWATCH);
        launched.lose_watch();
    }
    let exited = match launched.exited().and_then(|exited| exited.try_clone_to_owned()) {
        Ok(exited) => exited,
        Err(e) => {
            // The child exists and may hold the installation's locked
            // description: it stays in custody, killed, until its group is
            // confirmed ended ([`refuse`]), never dropped unconfirmed.
            launched.signal(libc::SIGKILL);
            governed().frontend = Some(launched);
            return Err(format!("cannot watch the frontend: {e}; it was killed"));
        }
    };
    #[cfg(test)]
    hook::run(&hook::BEFORE_PUBLICATION);
    // Publication and the stop standing are one step: a stop recorded after
    // it finds the frontend and escalates it itself; one recorded before it
    // found no frontend, so the frontend is asked here, and the recorded
    // standing then retires the execution root as it is constructed, whose
    // settlement kills what remains of the group at that standing's drain.
    let stopped = {
        let mut governed = governed();
        governed.frontend = Some(launched);
        governed.retirement.is_some()
    };
    if stopped {
        signal_frontend(libc::SIGTERM);
    }
    Ok(Channel::Frontend { socket, exited })
}

/// Asks the frontend's group to exit once the session has ended.
fn end_frontend(covered: bool) {
    if covered {
        signal_frontend(libc::SIGTERM);
    }
}

/// How the composition ends.
struct Ending<'a> {
    root: &'a Path,
    /// Whether a frontend was launched.
    covered: bool,
    /// Whether the stop was requested before the session ended (a signal, a
    /// failed opening, a failed startup), rather than the frontend ending it.
    requested: bool,
}

/// Installs the authentication owner once its opening succeeds; ends when
/// the opening has an outcome or retirement has begun. A failed opening of a
/// composition with a frontend begins the governed stop. Detached: it holds
/// nothing the root waits for.
fn observe_readiness(covered: bool, err: &mut impl Write) {
    let spawned = thread::Builder::new().name("creatorcrate-readiness".to_owned()).spawn(move || {
        loop {
            match lifecycle::ready() {
                Ok(false) => thread::sleep(OBSERVATION),
                Ok(true) => break,
                Err(lifecycle::Failure::Authentication(_)) if covered => {
                    stop("authentication did not open");
                    break;
                }
                Err(_) => break,
            }
        }
    });
    if let Err(e) = spawned {
        // Authentication then stays unavailable: refused, never unsafe.
        let _ = writeln!(err, "{NAME}: cannot observe authentication readiness: {e}");
    }
}

/// Retires the engine, its database services and authentication within the
/// recorded standing `timing` ([`begin`], which already told authentication,
/// so a pending opening or accepted operation is interrupted at the same
/// drain), records the application database's closure standing in the root,
/// then settles the root. `closed` is whether what was closed before the
/// services existed closed under confirmation.
fn retire(
    engine: Arc<jobs::Engine>,
    reads: Option<Arc<crate::reads::Reads>>,
    closed: bool,
    timing: Retirement,
    code: u8,
    ending: Ending<'_>,
    err: &mut impl Write,
) -> u8 {
    #[cfg(test)]
    if let Some(reads) = &reads {
        hook::before_retirement(reads);
    }
    let retired = crate::retire_services(&engine, reads.as_deref(), code, err);
    // Only what was verified above confirms closure. Dropping the read
    // service never does: a thread it could not join keeps its connection.
    let confirmed = closed && retired.closed;
    lifecycle::database_closed(confirmed);
    drop(reads);
    drop(engine);
    // An unconfirmed closure keeps the installation owned until this process
    // exits, whether a thread was never joined or a joined one failed to
    // close its connection: either is incomplete retirement, never the
    // ordinary failure `retire_services` reports for the latter to a
    // worker session, whose exit releases its connections.
    let code = if confirmed { retired.code } else { incomplete(code, err) };
    settle(timing, code, ending, err)
}

/// The status of a retirement left incomplete, its installation owned until
/// this process exits: always [`INCOMPLETE_RETIREMENT`] (A-D01), which takes
/// precedence over an earlier ordinary failure, so that failure can never
/// conceal it. The earlier failure was reported where it happened; its
/// status is named here too.
fn incomplete(code: u8, err: &mut impl Write) -> u8 {
    if code != 0 && code != INCOMPLETE_RETIREMENT {
        let _ = writeln!(err, "{NAME}: incomplete retirement takes precedence over the earlier failure (status {code})");
    }
    INCOMPLETE_RETIREMENT
}

/// Polls the root's retirement within the recorded standing `timing` and the
/// frontend until the installation is eligible for release and the
/// frontend's group has ended, kills what remains of that group at the
/// drain, then releases the installation and confirms the release within the
/// same standing ([`relinquish`]); or reports why not, once the frontend's
/// group has ended or by the deadline, and keeps it owned until the process
/// exits. Settlement and the group's end count only when both were confirmed
/// before the deadline: a poll that confirms them at or after it reports an
/// eventual, not a timely, settlement, which is incomplete retirement and
/// releases nothing.
fn settle(timing: Retirement, code: u8, ending: Ending<'_>, err: &mut impl Write) -> u8 {
    let mut killed = false;
    loop {
        #[cfg(test)]
        hook::before_settlement(timing);
        let Some(report) = lifecycle::retire_within(timing) else {
            // Whatever held the installation is gone already; that is timely
            // only before the deadline.
            let _ = writeln!(err, "{NAME}: connected execution had no root to settle");
            if Instant::now() >= timing.deadline {
                let _ = writeln!(err, "{NAME}: the retirement's deadline passed before it ended; retirement incomplete");
                return incomplete(code.max(1), err);
            }
            return code.max(1);
        };
        #[cfg(test)]
        hook::settling(report.retirement);
        let observed = ending.covered.then(|| governed().frontend.as_mut().map(Frontend::observe)).flatten();
        let ended = observed.is_none_or(|observed| observed.group_ended);
        // Read once both observations are complete: what they confirm holds
        // by now, which is timely only before the deadline.
        let late = Instant::now() >= report.retirement.deadline;
        if !ended && !killed && Instant::now() >= report.retirement.drain {
            killed = true;
            signal_frontend(libc::SIGKILL);
            let _ = writeln!(err, "{NAME}: the frontend's process group had not ended by the retirement's drain; it was killed");
        }
        // Eligibility observed in time only admits the release: the deadline
        // still governs the release itself ([`relinquish`]).
        if !late && report.eligible && ended && let Some(installation) = lifecycle::release() {
            describe_opening(report.opening.as_ref(), err);
            let code = describe_frontend(observed.and_then(|observed| observed.exit), &ending, code, err);
            governed().frontend = None;
            let code = readiness(report.opening.as_ref(), code, err);
            return relinquish(ending.root, installation, report.retirement, code, err);
        }
        let expired = late || report.escalation_due();
        if expired || (report.unreleasable() && ended) {
            describe_opening(report.opening.as_ref(), err);
            let code = match observed.filter(|observed| observed.group_ended) {
                Some(observed) => describe_frontend(observed.exit, &ending, code, err),
                None => code,
            };
            let _ = writeln!(
                err,
                "{NAME}: connected retirement {}: engine {}, authentication {:?}, unsettled {:?}, application database {}, frontend {}; the installation stays owned until this process and every frontend process holding it have exited",
                match (expired, report.eligible && ended) {
                    (false, _) => "is incomplete",
                    (true, true) => "settled only after its deadline, eventually and not in time",
                    (true, false) => "did not settle by its deadline",
                },
                if report.engine_ended { "ended" } else { "not ended" },
                report.authentication.as_ref().map(|(custody, _)| *custody),
                report.unsettled,
                match report.database {
                    lifecycle::Database::Absent => "absent",
                    lifecycle::Database::Open => "closure not reported",
                    lifecycle::Database::Closed => "closed",
                    lifecycle::Database::Unconfirmed => "closure not confirmed",
                },
                match observed {
                    None => "none".to_owned(),
                    Some(observed) if observed.group_ended => "ended".to_owned(),
                    Some(observed) => format!("not ended (leader {})", observed.exit.map_or("running".to_owned(), |exit| exit.to_string())),
                },
            );
            return incomplete(code, err);
        }
        if matches!(report.authentication, Some((Custody::Retained, _))) {
            lifecycle::resettle();
        }
        thread::sleep(OBSERVATION.min(report.retirement.deadline.saturating_duration_since(Instant::now())));
    }
}

/// Ends a retirement standing `timing` by releasing the installation this
/// process still holds, then confirming the release ([`confirm_release`]).
/// The deadline is read again here, at the release boundary, after whatever
/// ran since settlement or the frontend's end was observed (diagnostics,
/// custody updates, scheduling): an earlier observation made in time does
/// not make a later release timely (RET-01). An installation reached only at
/// or after the deadline is not relinquished: it is kept until the process
/// exits, and retirement is incomplete.
fn relinquish(root: &Path, installation: Installation, timing: Retirement, code: u8, err: &mut impl Write) -> u8 {
    #[cfg(test)]
    hook::before_relinquishment(timing);
    if Instant::now() >= timing.deadline {
        let _ = writeln!(
            err,
            "{NAME}: the retirement's deadline passed before this process relinquished the installation; it is kept, not released late, and stays owned until this process exits; retirement incomplete"
        );
        governed().retained = Some(installation);
        return incomplete(code, err);
    }
    drop(installation);
    #[cfg(test)]
    hook::before_confirmation(timing);
    confirm_release(root, timing, code, err)
}

/// Confirms that dropping the last owner of this process released the
/// installation: a fresh acquisition succeeds only when no holder of the
/// locked description survives. Contention does not say who holds it.
/// Confirmation counts only once complete before the deadline of `timing`:
/// one complete at or after it shows the installation eventually available,
/// which this process no longer owns, never a timely retirement.
fn confirm_release(root: &Path, timing: Retirement, code: u8, err: &mut impl Write) -> u8 {
    match InstallationOwnership::acquire(root) {
        Ok(confirmation) => {
            drop(confirmation);
            // Read once the acquisition and its own release are complete.
            if Instant::now() >= timing.deadline {
                let _ = writeln!(
                    err,
                    "{NAME}: this process relinquished the installation, but a fresh acquisition confirmed it free only after the retirement's deadline: it became available eventually, not in time; retirement incomplete"
                );
                return incomplete(code, err);
            }
            let _ = writeln!(err, "{NAME}: installation released");
            code
        }
        Err(OwnershipError::Contended) => {
            let _ = writeln!(
                err,
                "{NAME}: installation release not confirmed: its ownership is still held by a holder this process cannot identify; retirement incomplete"
            );
            incomplete(code, err)
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: installation release not confirmed: {e}; retirement incomplete");
            incomplete(code, err)
        }
    }
}

/// A composition whose authentication never became ready did not start
/// successfully, whatever the session's status.
fn readiness(opening: Option<&Result<(), crate::authentication::service::ServiceError>>, code: u8, err: &mut impl Write) -> u8 {
    if matches!(opening, Some(Ok(()))) {
        return code;
    }
    let _ = writeln!(err, "{NAME}: connected startup failed: authentication did not become ready");
    code.max(1)
}

/// Reports how the frontend ended. An exit the composition did not ask for,
/// other than a successful one, fails the process.
fn describe_frontend(exit: Option<Exit>, ending: &Ending<'_>, code: u8, err: &mut impl Write) -> u8 {
    let Some(exit) = exit else { return code };
    let _ = writeln!(err, "{NAME}: frontend exited: {exit}");
    if !ending.requested && exit != Exit::Code(0) {
        let _ = writeln!(err, "{NAME}: the frontend ended unexpectedly");
        return code.max(1);
    }
    code
}

fn describe_opening(opening: Option<&Result<(), crate::authentication::service::ServiceError>>, err: &mut impl Write) {
    let _ = match opening {
        Some(Ok(())) => writeln!(err, "{NAME}: authentication was ready"),
        Some(Err(e)) => writeln!(err, "{NAME}: authentication did not open: {e}"),
        None => writeln!(err, "{NAME}: authentication was not opened"),
    };
}

/// Lets a test act at the composition's startup points, where nothing else
/// can reach: between the startup examination and the frontend, just before
/// the frontend is launched, between its launch and its publication, and
/// between its publication and the execution root; make the launched
/// frontend's exit unwatchable, acting just before; act just before the
/// first observation of a failed launch's cleanup, or make its observations
/// never confirm the group's end, as a member that cannot be ended would;
/// act on the application store just before its handover to the write
/// owner; observe the read service before retirement and act before and
/// observe the retirement settlement polls; and act, with the governing
/// standing, just before the installation's release boundary and between
/// its release and the confirming acquisition, as delayed work would.
#[cfg(test)]
pub(crate) mod hook {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::installation_ownership::frontend::Observed;
    use crate::jobs::Retirement;
    use crate::persistence::Store;
    use crate::reads::Reads;

    type Work = Box<dyn FnOnce() + Send>;
    pub(crate) type Point = Mutex<Option<Work>>;
    static BEFORE_EXECUTION: Point = Mutex::new(None);
    pub(crate) static BEFORE_LAUNCH: Point = Mutex::new(None);
    pub(crate) static BEFORE_UNWATCH: Point = Mutex::new(None);
    pub(crate) static BEFORE_PUBLICATION: Point = Mutex::new(None);
    pub(crate) static BEFORE_ROOT: Point = Mutex::new(None);
    pub(crate) static BEFORE_CLEANUP_OBSERVATION: Point = Mutex::new(None);
    static UNWATCHED: AtomicBool = AtomicBool::new(false);
    static UNENDED: AtomicBool = AtomicBool::new(false);
    type Handing = Box<dyn FnOnce(&Store) + Send>;
    static BEFORE_HANDOVER: Mutex<Option<Handing>> = Mutex::new(None);
    type Retiring = Box<dyn FnOnce(&Reads) + Send>;
    static BEFORE_RETIREMENT: Mutex<Option<Retiring>> = Mutex::new(None);
    type Settling = Box<dyn FnOnce(Retirement) + Send>;
    static BEFORE_SETTLEMENT: Mutex<Option<Settling>> = Mutex::new(None);
    static BEFORE_RELINQUISHMENT: Mutex<Option<Settling>> = Mutex::new(None);
    static BEFORE_CONFIRMATION: Mutex<Option<Settling>> = Mutex::new(None);

    /// Runs `work` with the governing standing once, just before the
    /// installation's release boundary reads the deadline.
    pub(crate) fn arm_relinquishment(work: impl FnOnce(Retirement) + Send + 'static) {
        *BEFORE_RELINQUISHMENT.lock().unwrap() = Some(Box::new(work));
    }

    pub(super) fn before_relinquishment(timing: Retirement) {
        let work = BEFORE_RELINQUISHMENT.lock().unwrap().take();
        if let Some(work) = work {
            work(timing);
        }
    }

    /// Runs `work` with the governing standing once, after this process
    /// released the installation and before the confirming acquisition.
    pub(crate) fn arm_confirmation(work: impl FnOnce(Retirement) + Send + 'static) {
        *BEFORE_CONFIRMATION.lock().unwrap() = Some(Box::new(work));
    }

    pub(super) fn before_confirmation(timing: Retirement) {
        let work = BEFORE_CONFIRMATION.lock().unwrap().take();
        if let Some(work) = work {
            work(timing);
        }
    }

    /// The next launched frontend's exit cannot be watched, as when its
    /// pidfd cannot be opened.
    pub(crate) fn arm_unwatched() {
        UNWATCHED.store(true, Ordering::SeqCst);
    }

    pub(super) fn unwatched() -> bool {
        UNWATCHED.swap(false, Ordering::SeqCst)
    }

    /// No observation of a failed launch's cleanup confirms its group's end.
    pub(crate) fn arm_unended() {
        UNENDED.store(true, Ordering::SeqCst);
    }

    pub(super) fn unended(observed: Option<Observed>) -> Option<Observed> {
        match observed {
            Some(observed) if UNENDED.load(Ordering::SeqCst) => Some(Observed { group_ended: false, ..observed }),
            observed => observed,
        }
    }

    /// Runs `work` with the recorded standing once, just before the first
    /// settlement poll.
    pub(crate) fn arm_settlement(work: impl FnOnce(Retirement) + Send + 'static) {
        *BEFORE_SETTLEMENT.lock().unwrap() = Some(Box::new(work));
    }

    pub(super) fn before_settlement(timing: Retirement) {
        let work = BEFORE_SETTLEMENT.lock().unwrap().take();
        if let Some(work) = work {
            work(timing);
        }
    }

    pub(crate) fn arm_handover(work: impl FnOnce(&Store) + Send + 'static) {
        *BEFORE_HANDOVER.lock().unwrap() = Some(Box::new(work));
    }

    pub(super) fn before_handover(store: &Store) {
        let work = BEFORE_HANDOVER.lock().unwrap().take();
        if let Some(work) = work {
            work(store);
        }
    }
    /// The retirement every settlement poll of the last composition ran
    /// within, if they all agreed; `None` inside once two differed.
    static SETTLED: Mutex<Option<Option<Retirement>>> = Mutex::new(None);

    pub(crate) fn arm(work: impl FnOnce() + Send + 'static) {
        arm_at(&BEFORE_EXECUTION, work);
    }

    pub(crate) fn arm_at(point: &Point, work: impl FnOnce() + Send + 'static) {
        *point.lock().unwrap() = Some(Box::new(work));
    }

    pub(crate) fn arm_retirement(work: impl FnOnce(&Reads) + Send + 'static) {
        *BEFORE_RETIREMENT.lock().unwrap() = Some(Box::new(work));
    }

    pub(super) fn before_execution() {
        run(&BEFORE_EXECUTION);
    }

    pub(super) fn run(point: &Point) {
        let work = point.lock().unwrap().take();
        if let Some(work) = work {
            work();
        }
    }

    pub(super) fn before_retirement(reads: &Reads) {
        let work = BEFORE_RETIREMENT.lock().unwrap().take();
        if let Some(work) = work {
            work(reads);
        }
    }

    pub(super) fn settling(retirement: Retirement) {
        let mut settled = SETTLED.lock().unwrap();
        *settled = Some(match *settled {
            None => Some(retirement),
            Some(Some(seen)) if seen.deadline == retirement.deadline && seen.drain == retirement.drain => Some(seen),
            Some(_) => None,
        });
    }

    /// The one retirement the last composition's settlement ran within:
    /// `Some(None)` if its polls ran within different ones.
    pub(crate) fn settled() -> Option<Option<Retirement>> {
        *SETTLED.lock().unwrap()
    }

    pub(crate) fn reset() {
        for point in [&BEFORE_EXECUTION, &BEFORE_LAUNCH, &BEFORE_UNWATCH, &BEFORE_PUBLICATION, &BEFORE_ROOT, &BEFORE_CLEANUP_OBSERVATION] {
            *point.lock().unwrap() = None;
        }
        UNWATCHED.store(false, Ordering::SeqCst);
        UNENDED.store(false, Ordering::SeqCst);
        *BEFORE_HANDOVER.lock().unwrap() = None;
        *BEFORE_RETIREMENT.lock().unwrap() = None;
        *BEFORE_SETTLEMENT.lock().unwrap() = None;
        *BEFORE_RELINQUISHMENT.lock().unwrap() = None;
        *BEFORE_CONFIRMATION.lock().unwrap() = None;
        *SETTLED.lock().unwrap() = None;
    }
}

/// The recorded retirement standing, for tests.
#[cfg(test)]
pub(crate) fn standing() -> Option<Retirement> {
    recorded()
}

/// Records `standing` as the process's retirement standing, as a stop
/// would, for tests.
#[cfg(test)]
pub(crate) fn record(standing: Retirement) -> Retirement {
    begin(standing).0
}

/// Whether a launched frontend is still in custody, and whether an
/// installation is retained until the process exits, for tests.
#[cfg(test)]
pub(crate) fn custody() -> (bool, bool) {
    let governed = governed();
    (governed.frontend.is_some(), governed.retained.is_some())
}

/// Clears the process's stop state between in-process compositions, ending
/// what a composition kept until the process exits as that exit would.
#[cfg(test)]
pub(crate) fn reset_stop() {
    let mut governed = governed();
    governed.retirement = None;
    let frontend = governed.frontend.take();
    let retained = governed.retained.take();
    drop(governed);
    drop(frontend);
    drop(retained);
    hook::reset();
}

#[cfg(test)]
mod tests;
