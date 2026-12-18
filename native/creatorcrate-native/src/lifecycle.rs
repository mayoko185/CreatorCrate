//! One execution root for the process. No session, request, diagnostic or
//! control client owns it. Only checked release empties it. The protocol
//! driver can disappear between any two calls, including during opening.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::authentication::Installation;
use crate::authentication::owner::{AuthenticationOwner, Clock, Custody, Program, Submitter};
use crate::authentication::service::{Allowances, ServiceError, Settings, Settlement};
use crate::jobs::{Engine, Retirement};

static ROOT: Mutex<Option<Execution>> = Mutex::new(None);

fn root() -> MutexGuard<'static, Option<Execution>> {
    ROOT.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Execution {
    constructing: bool,
    installation: Option<Installation>,
    engine: Option<Arc<Engine>>,
    authentication: Option<AuthenticationOwner>,
    installed: bool,
    retirement: Option<Retirement>,
    database: Database,
    eligible: bool,
}

/// The application database's closure standing, which release requires.
/// Only the composition that holds the database's services can confirm a
/// closure: dropping an owner or a service, a reference count, an exit
/// status or an ended frontend never does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Database {
    /// The root holds no application database services.
    Absent,
    /// Held, or its closure not yet reported.
    Open,
    /// The write owner ended with its store closed, and every read thread
    /// was joined with every connection it held closed, all without failure.
    Closed,
    /// Closure was not confirmed. Final: the installation stays owned until
    /// the process exits.
    Unconfirmed,
}

#[derive(Debug)]
pub(crate) enum Failure {
    Occupied,
    Installation(crate::authentication::AuthError),
    Engine(io::Error),
    Authentication(ServiceError),
    Retiring,
}

pub(crate) const STANDING: usize = size_of::<Mutex<Option<Execution>>>()
    + size_of::<Engine>() + 2 * size_of::<usize>();

/// The factory constructs the engine over its configured ledger. No
/// authentication database access occurs until the root enables it.
/// `database` is [`Database::Open`] when the caller holds application
/// database services whose closure release must wait for
/// ([`database_closed`]).
pub(crate) fn start(
    acquire: impl FnOnce() -> Result<Installation, crate::authentication::AuthError>,
    construct: impl FnOnce() -> io::Result<Engine>,
    program: Program,
    allowances: impl FnOnce(Arc<crate::jobs::resources::Ledger>) -> Allowances,
    clock: Clock,
    settings: Settings,
    database: Database,
) -> Result<(), Failure> {
    let mut slot = root();
    if slot.is_some() {
        return Err(Failure::Occupied);
    }
    *slot = Some(Execution {
        constructing: true,
        installation: None,
        engine: None,
        authentication: None,
        installed: false,
        retirement: None,
        database,
        eligible: false,
    });
    drop(slot);

    // No caller code runs under the control lock. Construction pins the
    // slot until the installation and any new engine have been accounted for.
    let installation = acquire().map_err(|error| {
        *root() = None;
        Failure::Installation(error)
    })?;
    let mut slot = root();
    let execution = slot.as_mut().unwrap();
    execution.installation = Some(installation);
    if execution.retirement.is_some() {
        execution.constructing = false;
        return Err(Failure::Retiring);
    }
    drop(slot);
    let built = construct().map(|engine| {
        let limits = allowances(Arc::clone(engine.resources()));
        (engine, limits)
    });
    let mut slot = root();
    let execution = slot.as_mut().unwrap();
    execution.constructing = false;
    let (engine, limits) = built.map_err(Failure::Engine)?;
    // Either side may have begun retiring while the other did not watch:
    // the root during construction, or the engine before it was handed
    // over. Authentication is never opened under a boundary missing or
    // later than either.
    let timing = match (execution.retirement, engine.retirement()) {
        (Some(root), Some(engine)) => Some(root.earliest(engine)),
        (root, engine) => root.or(engine),
    };
    let engine = execution.engine.insert(Arc::new(engine));
    if let Some(timing) = timing {
        engine.retire_within(timing);
        execution.retirement = Some(timing);
        return Err(Failure::Retiring);
    }
    AuthenticationOwner::launch(execution, program, limits, clock, settings).map_err(Failure::Authentication)
}

impl Execution {
    pub(crate) fn enable(&mut self, owner: AuthenticationOwner) {
        let owner = self.authentication.insert(owner);
        owner.begin(self.installation.take().unwrap());
    }
}

/// Pending opening never blocks the control caller. Repeated observations
/// cannot install twice or admit work after retirement.
pub(crate) fn ready() -> Result<bool, Failure> {
    let mut slot = root();
    let execution = slot.as_mut().ok_or(Failure::Retiring)?;
    let owner = execution.authentication.as_ref().ok_or(Failure::Retiring)?;
    let Some(opening) = owner.opening() else { return Ok(false) };
    opening.map_err(Failure::Authentication)?;
    if execution.retirement.is_some() {
        return Err(Failure::Retiring);
    }
    if !execution.installed {
        execution.engine.as_ref().unwrap().install_authentication(owner).map_err(Failure::Engine)?;
        execution.installed = true;
    }
    Ok(true)
}

/// Borrowers may propagate any service or transport error. They never
/// hold the root lock during work. A live borrow prevents engine removal.
pub(crate) fn serve<T>(work: impl FnOnce(&Engine, Submitter) -> T) -> Option<T> {
    let (engine, submitter) = {
        let slot = root();
        let execution = slot.as_ref()?;
        if !execution.installed || execution.retirement.is_some() {
            return None;
        }
        (Arc::clone(execution.engine.as_ref()?), execution.authentication.as_ref()?.submitter())
    };
    Some(work(&engine, submitter))
}

/// The root's engine, for the composition that owns its protocol session and
/// database services from before authentication is ready. The composition
/// drops it before polling retirement for release: a live reference keeps
/// the engine, as a borrow does.
pub(crate) fn engine() -> Option<Arc<Engine>> {
    root().as_ref()?.engine.clone()
}

#[derive(Debug)]
pub(crate) struct Report {
    pub(crate) retirement: Retirement,
    pub(crate) engine_ended: bool,
    pub(crate) authentication: Option<(Custody, Option<Settlement>)>,
    pub(crate) opening: Option<Result<(), ServiceError>>,
    /// The first closure obligation of the retained installation that its
    /// checked settlement could not yet discharge: a connection, or a
    /// withheld conversion probe descriptor. Release waits for none.
    pub(crate) unsettled: Option<crate::authentication::AuthError>,
    pub(crate) database: Database,
    pub(crate) eligible: bool,
    pub(crate) expired: bool,
}

impl Report {
    /// The outer supervisor owns termination and exit confirmation. Even a
    /// later checked release cannot turn a missed deadline into timely retirement.
    pub(crate) fn escalation_due(&self) -> bool {
        self.expired && !self.eligible
    }

    /// Release can no longer become eligible in this process.
    pub(crate) fn unreleasable(&self) -> bool {
        self.database == Database::Unconfirmed
    }
}

/// Records the application database's closure standing as the composition
/// that held its services verified it. An unconfirmed closure is final.
pub(crate) fn database_closed(confirmed: bool) -> Option<Database> {
    let mut slot = root();
    let execution = slot.as_mut()?;
    execution.database = match (execution.database, confirmed) {
        (Database::Unconfirmed, _) | (_, false) => Database::Unconfirmed,
        (Database::Absent, true) => Database::Absent,
        (Database::Open | Database::Closed, true) => Database::Closed,
    };
    if execution.database == Database::Unconfirmed {
        execution.eligible = false;
    }
    Some(execution.database)
}

#[cfg(test)]
pub(crate) fn retire(deadline: Instant) -> Option<Report> {
    retire_within(Retirement::new(Instant::now(), deadline))
}

/// Begin or shorten retirement and poll it, within a retirement whose drain
/// is kept as given rather than recomputed from when this call runs. The
/// engine can disappear once its own work is joined, even while
/// authentication stays retained. Before the root has its engine this is
/// the root's construction-time retirement: the engine is then constructed
/// retiring, and authentication is never opened.
pub(crate) fn retire_within(requested: Retirement) -> Option<Report> {
    let mut slot = root();
    let execution = slot.as_mut()?;
    let mut timing = execution.retirement.map_or(requested, |current| current.earliest(requested));
    if let Some(engine) = &execution.engine {
        engine.retire_within(timing);
        let retired = engine.join_until(timing.deadline, false);
        timing = timing.earliest(engine.retirement().unwrap());
        if retired.settled() && retired.writer_joined && retired.abandoned.is_empty() && Arc::strong_count(engine) == 1 {
            execution.engine = None;
        }
    }
    execution.retirement = Some(timing);
    let owner = execution.authentication.as_ref();
    // Opening and rejected owners never received the engine's signal.
    if let Some(owner) = owner {
        owner.retire(timing.drain, timing.deadline);
    }
    if execution.engine.is_none() && execution.installation.is_none()
        && let Some(owner) = owner
        && owner.ended() && owner.join_by(timing.deadline)
    {
        execution.installation = owner.take_released();
    }
    let unsettled = execution.installation.as_ref().and_then(|installation| installation.settle_closure().err());
    let closed = matches!(execution.database, Database::Absent | Database::Closed);
    execution.eligible = !execution.constructing && execution.engine.is_none() && execution.installation.is_some() && unsettled.is_none() && closed;
    Some(Report {
        retirement: timing,
        engine_ended: !execution.constructing && execution.engine.is_none(),
        authentication: owner.map(AuthenticationOwner::report),
        opening: owner.and_then(AuthenticationOwner::opening),
        unsettled,
        database: execution.database,
        eligible: execution.eligible,
        expired: Instant::now() >= timing.deadline,
    })
}

pub(crate) fn resettle() -> bool {
    let slot = root();
    let Some(execution) = slot.as_ref() else { return false };
    let (Some(timing), Some(owner)) = (execution.retirement, &execution.authentication) else { return false };
    if Instant::now() >= timing.deadline || owner.report().0 != Custody::Retained {
        return false;
    }
    owner.resettle(timing.deadline);
    true
}

/// Transfer the still-locked installation only after checked settlement.
/// The caller remains responsible for any wider connected exclusions.
pub(crate) fn release() -> Option<Installation> {
    let mut slot = root();
    let execution = slot.as_mut()?;
    if !execution.eligible {
        return None;
    }
    let installation = execution.installation.take()?;
    *slot = None;
    Some(installation)
}

/// The process has one execution root: tests that use it take turns.
#[cfg(test)]
pub(crate) fn exclusive() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) fn engine_retirement() -> Option<Retirement> {
    root().as_ref()?.engine.as_ref()?.retirement()
}

#[cfg(test)]
pub(crate) fn inspect<T>(observe: impl FnOnce(&AuthenticationOwner) -> T) -> T {
    observe(root().as_ref().unwrap().authentication.as_ref().unwrap())
}

/// The root's authentication owner's retirement boundaries, if both exist.
#[cfg(test)]
pub(crate) fn owner_retirement() -> Option<(Instant, Instant)> {
    root().as_ref()?.authentication.as_ref()?.retirement()
}

/// Empties a root that can never become eligible, as the process's exit
/// would, so later tests can construct their own.
#[cfg(test)]
pub(crate) fn discard() -> Option<Installation> {
    let execution = root().take()?;
    let Execution { installation, engine, authentication, .. } = execution;
    drop(engine);
    installation.or_else(|| {
        let owner = authentication?;
        owner.join_by(Instant::now() + std::time::Duration::from_secs(10));
        owner.take_released()
    })
}
