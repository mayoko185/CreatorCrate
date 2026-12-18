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
//!    rolled forward; every other standing is refused unchanged. Startup
//!    never provisions: a new installation, and an interrupted
//!    initialization, are established only by the operator's explicit
//!    initialization command (`authentication::initialization`,
//!    NAA-R11-02-DEP-03). Likewise a fresh conversion, and the repetition of
//!    one interrupted before its exchange, run only in the operator's
//!    offline conversion command (`authentication::handoff`,
//!    NAA-R11-02-DEP-04), never in serving startup.
//! 4. Pre-ledger examination ([`allocation::examine`]) and the
//!    installation-specific allocation ([`Allocation::selected`]) beside the
//!    approved production capacities, in the engine's one ledger.
//! 5. The application database's generation (the native initializer, which
//!    runs while this process owns the installation and no frontend exists),
//!    the codec, the store and the reserved native workspace.
//! 6. The frontend ([`Client::Frontend`]): launched with the installation's
//!    locked description inherited and its end of the protocol channel.
//! 7. The execution root ([`lifecycle::start`]), the write owner and read
//!    service, and the protocol session over the channel, served at once.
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
//! whatever frontend process survives) until it exits. Nothing is
//! restarted, and no deadline is added.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd as _, FromRawFd as _, OwnedFd};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::authentication::allocation::{self, Allocation};
use crate::authentication::conversion::ConversionError;
use crate::authentication::owner::{Custody, Program, system_clock};
use crate::authentication::service::Settings;
use crate::authentication::{Installation, ManagedPath, ManagedRole, Origin, Standing};
use crate::installation_ownership::frontend::{self, Exit, Frontend};
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::jobs::{self, Retirement, envelope::Envelope};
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
    /// An installation whose application database closed unconfirmed before
    /// the execution root took it: owned until the process exits.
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
/// under confirmation; otherwise the installation stays owned until the
/// process exits.
fn refuse(installation: Installation, store: crate::persistence::Store, err: &mut impl Write) -> u8 {
    if close_store(store, err) {
        drop(installation);
    } else {
        let _ = writeln!(
            err,
            "{NAME}: the application database's closure was not confirmed; the installation stays owned until this process exits; retirement incomplete"
        );
        governed().retained = Some(installation);
    }
    1
}

/// Runs the connected composition for `client` with the credential
/// computation `program`; returns the process's exit status.
pub(crate) fn serve<R: Read, W: Write + Send>(
    configuration: Configuration<'_>,
    program: Program,
    client: Client<'_, R, W>,
    err: &mut (impl Write + Send),
) -> u8 {
    let Configuration { installation: root, database, generation, projects, managed, codec: (node, adapter), settings } = configuration;
    let mut configured = vec![
        ManagedPath { role: ManagedRole::ApplicationDatabase, path: database.to_owned() },
        ManagedPath { role: ManagedRole::Projects, path: projects.to_owned() },
    ];
    configured.extend(managed);
    let installation = match Installation::establish(root, &configured) {
        Ok(installation) => installation,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot own the installation: {e}");
            return 1;
        }
    };
    // From here until the root takes it, a failure drops the installation:
    // its checked closure settlement, then its ownership's release.
    if let Err(e) = establish_authority(&installation, database, err) {
        let _ = writeln!(err, "{NAME}: {e}");
        return 1;
    }
    let facts = match allocation::examine(&installation) {
        Ok(facts) => facts,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot examine the installation's authentication: {e}");
            return 1;
        }
    };
    let allocation = match Allocation::selected(facts, Envelope::detect(), None) {
        Ok(allocation) => allocation,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: the installation's authentication cannot be allocated: {e}");
            return 1;
        }
    };
    let limits = jobs::Limits::production();
    let capacities = allocation.apply(jobs::capacities(&limits));

    let generation = match generation {
        Generation::Expected(generation) => generation.to_owned(),
        Generation::Initialized(migrations) => {
            use crate::persistence::initialize::{self, Creation, Installation as Candidate};
            match initialize::initialize(database, migrations, Creation::Refused, Candidate::Authorized) {
                Ok(initialized) => initialized.generation,
                Err(e) => {
                    let _ = writeln!(err, "{NAME}: cannot initialize the application database: {}", initialize::report::failure_line(&e));
                    return 1;
                }
            }
        }
    };
    let codec = match crate::codec::Codec::node(node, adapter, None) {
        Ok(codec) => Arc::new(codec),
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot use the codec: {e}");
            return 1;
        }
    };
    let mut store = match crate::persistence::Store::open_expecting(database, &generation) {
        Ok(store) => store,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot open the native database: {e}");
            return 1;
        }
    };
    let composition = match crate::reserved_workspace(&mut store, database, projects) {
        Ok(composition) => composition,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot compose the reserved native workspace: {e}");
            return refuse(installation, store, err);
        }
    };
    #[cfg(test)]
    hook::before_execution();

    // The frontend is launched last before the root, while this process
    // still holds the installation itself: nothing it can reach exists before.
    let channel = match client {
        Client::Ends(ends) => Channel::Ends(ends),
        Client::Frontend(program) => {
            if recorded().is_some() {
                let _ = writeln!(err, "{NAME}: stopped before the frontend was launched");
                return refuse(installation, store, err);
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
                    return refuse(installation, store, err);
                }
            }
        }
    };
    let covered = matches!(channel, Channel::Frontend { .. });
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
    let reads = match crate::own_database(&engine, database, &generation, store, err) {
        Ok(reads) => reads,
        Err(closed) => {
            drop(channel);
            let (timing, _) = begin(proposed(Some(&engine)));
            end_frontend(covered);
            return retire(engine, None, closed, timing, 1, Ending { root, covered, requested: true }, err);
        }
    };
    observe_readiness(covered, err);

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
    retire(engine, Some(reads), true, timing, code, Ending { root, covered, requested: !first }, err)
}

/// Establishes the installation's authentication authority before anything
/// else of the installation is used, or refuses unchanged.
fn establish_authority(installation: &Installation, database: &Path, err: &mut impl Write) -> Result<(), String> {
    installation
        .refuse_foreign_database_holders(database)
        .map_err(|e| format!("another process holds the application database, so this deployment does not start: {e}"))?;
    let standing = installation.standing().map_err(|e| format!("cannot establish the installation's standing: {e}"))?;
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
        Standing::Absent => Err(
            "the installation has no authentication authority; a new installation is established only by the operator's explicit initialization command (--initialize-installation), never by startup; nothing was provisioned"
                .to_owned(),
        ),
        Standing::InterruptedPreparation(Origin::Provisioning) => Err(
            "the installation's initialization was interrupted; complete it with the operator's initialization command (--initialize-installation); nothing was changed"
                .to_owned(),
        ),
        Standing::Unconverted | Standing::UnexaminedLegacy => Err(
            "the outgoing authentication authority awaits conversion, which only the operator's offline conversion command performs (--convert-installation), never startup; nothing was converted"
                .to_owned(),
        ),
        other => Err(format!("the installation's authentication is not admitted: {}", crate::authentication::AuthError::NotAdmitted(other))),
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
    let exited = launched.exited().try_clone_to_owned().map_err(|e| {
        // Dropping the frontend kills it.
        format!("cannot watch the frontend: {e}")
    });
    let exited = match exited {
        Ok(exited) => exited,
        Err(e) => {
            drop(launched);
            return Err(e);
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
    reads: Option<crate::reads::Reads>,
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
    let retired = crate::retire_services(&engine, reads.as_ref(), code, err);
    // Only what was verified above confirms closure. Dropping the read
    // service never does: a thread it could not join keeps its connection.
    lifecycle::database_closed(closed && retired.closed);
    drop(reads);
    drop(engine);
    settle(timing, retired.code, ending, err)
}

/// Polls the root's retirement within the recorded standing `timing` and the
/// frontend until the installation is eligible for release and the
/// frontend's group has ended, kills what remains of that group at the
/// drain, then releases the installation and confirms the release; or
/// reports why not, once the frontend's group has ended or by the deadline,
/// and keeps it owned until the process exits.
fn settle(timing: Retirement, code: u8, ending: Ending<'_>, err: &mut impl Write) -> u8 {
    let mut killed = false;
    loop {
        let Some(report) = lifecycle::retire_within(timing) else {
            let _ = writeln!(err, "{NAME}: connected execution had no root to settle");
            return code.max(1);
        };
        #[cfg(test)]
        hook::settling(report.retirement);
        let observed = ending.covered.then(|| governed().frontend.as_mut().map(Frontend::observe)).flatten();
        let ended = observed.is_none_or(|observed| observed.group_ended);
        if !ended && !killed && Instant::now() >= report.retirement.drain {
            killed = true;
            signal_frontend(libc::SIGKILL);
            let _ = writeln!(err, "{NAME}: the frontend's process group had not ended by the retirement's drain; it was killed");
        }
        if report.eligible && ended && let Some(installation) = lifecycle::release() {
            describe_opening(report.opening.as_ref(), err);
            let code = describe_frontend(observed.and_then(|observed| observed.exit), &ending, code, err);
            governed().frontend = None;
            drop(installation);
            return confirm_release(ending.root, readiness(report.opening.as_ref(), code, err), err);
        }
        let expired = report.escalation_due() || Instant::now() >= report.retirement.deadline;
        if expired || (report.unreleasable() && ended) {
            describe_opening(report.opening.as_ref(), err);
            let code = match observed.filter(|observed| observed.group_ended) {
                Some(observed) => describe_frontend(observed.exit, &ending, code, err),
                None => code,
            };
            let _ = writeln!(
                err,
                "{NAME}: connected retirement {}: engine {}, authentication {:?}, unsettled {:?}, application database {}, frontend {}; the installation stays owned until this process and every frontend process holding it have exited",
                if expired { "did not settle by its deadline" } else { "is incomplete" },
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
            return if code == 0 { INCOMPLETE_RETIREMENT } else { code.max(1) };
        }
        if matches!(report.authentication, Some((Custody::Retained, _))) {
            lifecycle::resettle();
        }
        thread::sleep(OBSERVATION.min(report.retirement.deadline.saturating_duration_since(Instant::now())));
    }
}

/// Confirms that dropping the last owner of this process released the
/// installation: a fresh acquisition succeeds only when no holder of the
/// locked description survives. Contention does not say who holds it.
fn confirm_release(root: &Path, code: u8, err: &mut impl Write) -> u8 {
    match InstallationOwnership::acquire(root) {
        Ok(confirmation) => {
            drop(confirmation);
            let _ = writeln!(err, "{NAME}: installation released");
            code
        }
        Err(OwnershipError::Contended) => {
            let _ = writeln!(
                err,
                "{NAME}: installation release not confirmed: its ownership is still held by a holder this process cannot identify; retirement incomplete"
            );
            if code == 0 { INCOMPLETE_RETIREMENT } else { code }
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: installation release not confirmed: {e}; retirement incomplete");
            if code == 0 { INCOMPLETE_RETIREMENT } else { code }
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
/// between its publication and the execution root; and observe the read
/// service before retirement and the retirement settlement polls.
#[cfg(test)]
pub(crate) mod hook {
    use std::sync::Mutex;

    use crate::jobs::Retirement;
    use crate::reads::Reads;

    type Work = Box<dyn FnOnce() + Send>;
    pub(crate) type Point = Mutex<Option<Work>>;
    static BEFORE_EXECUTION: Point = Mutex::new(None);
    pub(crate) static BEFORE_LAUNCH: Point = Mutex::new(None);
    pub(crate) static BEFORE_PUBLICATION: Point = Mutex::new(None);
    pub(crate) static BEFORE_ROOT: Point = Mutex::new(None);
    type Retiring = Box<dyn FnOnce(&Reads) + Send>;
    static BEFORE_RETIREMENT: Mutex<Option<Retiring>> = Mutex::new(None);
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
        for point in [&BEFORE_EXECUTION, &BEFORE_LAUNCH, &BEFORE_PUBLICATION, &BEFORE_ROOT] {
            *point.lock().unwrap() = None;
        }
        *BEFORE_RETIREMENT.lock().unwrap() = None;
        *SETTLED.lock().unwrap() = None;
    }
}

/// The recorded retirement standing, for tests.
#[cfg(test)]
pub(crate) fn standing() -> Option<Retirement> {
    recorded()
}

/// Clears the process's stop state between in-process compositions.
#[cfg(test)]
pub(crate) fn reset_stop() {
    let mut governed = governed();
    governed.retirement = None;
    governed.frontend = None;
    drop(governed);
    hook::reset();
}

#[cfg(test)]
mod tests;
