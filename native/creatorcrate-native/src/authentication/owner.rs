//! The authentication owner (NAA-WP3-C1-D03, C1-D04, C2-D01 to C2-D04): the
//! native execution session's independently serviced holder of the
//! [`AuthenticationAuthority`], built on the write owner's pattern
//! (`crate::jobs::writer`).
//!
//! **Ownership.** One thread per session, independent of the execution
//! workers and of the application write owner, establishes the authority
//! from the [`Installation`] it is handed and owns it, its one private
//! authentication connection and every outstanding obligation, until the
//! authority is released. The authority never leaves this thread (it is not
//! `Send`): callers reach it only through typed [`Command`]s and receive
//! typed [`Answer`]s through a [`Recipient`], both `Send + 'static`, so a
//! job continuation can wait for one holding no worker
//! (`crate::jobs::Wait::Authenticate`). An uncertain mutation's private
//! identity stays here; its caller holds a [`Ticket`] bound to this owner,
//! which can be neither copied nor forged, and which [`Command::Resolve`]
//! consumes once an outcome is established.
//!
//! **Custody (C2-D01).** Settlement custody is the enclosing authority's,
//! not the thread's: [`AuthenticationOwner`] is its one handle, neither
//! copied nor shared, which alone can request another settlement
//! ([`AuthenticationOwner::resettle`]), join the thread and take the released
//! installation. The thread holds only the shared state it serves from,
//! never a reference to that handle, so nothing it holds keeps custody
//! alive. The execution root stores the handle before enabling establishment.
//! Startup and settlement outcomes stay in shared slots across caller loss.
//! Only the root can join and recover the installation in production.
//!
//! **Bounds (C2-D03, C2-D04).** A command is accepted only under an
//! [`Admitted`] reservation that [`AuthenticationOwner::reserve`] made in the
//! authority's ledger from the command's declared [`Sizing`], before its
//! inputs are materialized: one [`Resource::Authentication`] unit and the
//! exact bytes the inputs will hold, checked, never computed from an
//! already built command. Credential work is reserved only while the
//! short-operation headroom ([`super::service::Headroom`]) stays free, count
//! and bytes, so it can never take what lookups, logouts and invalidation
//! need; a resolution is reserved protected. The queue and the tables of
//! accepted operations and tickets are allocated once, for every unit there
//! is, under a reservation of their own. An operation tops its reservation
//! up to its whole parent need instead of taking a second unit
//! (`AuthenticationService::admit_input`).
//!
//! **Results (C2-D02).** A completed operation's reservations travel with
//! its consequential result ([`Answer::result`]): an issued token, a resolved
//! session or a reconciled outcome is never held without the capacity that
//! counts it, from computation through delivery to the receiver, whose
//! taking the answer over is what ends the owner's part. A receiver that no
//! longer exists hands the answer back ([`Recipient::receive`]); the owner
//! then disposes of it explicitly: a committed change stays committed (no
//! security change is reversed), its token is cleared, a returned ticket's
//! mutation stays in custody for reconciliation with no outcome kept for
//! delivery, the loss is counted ([`Stats::unreceived`]) and only then is the
//! capacity returned.
//!
//! **Service.** The owner drives every accepted operation itself, without
//! blocking: claims, preparation, launch, communication, reaping and the
//! short completion transaction. Completion of accepted work uses only what
//! its acceptance reserved, so it never waits for admission while
//! computations saturate their capacity. While a child is in custody the
//! owner looks at it again every [`CHILD_PACE`], an internal observation
//! interval, not a limit; otherwise it sleeps until a command, a
//! retirement or the drain's end wakes it.
//!
//! **Retirement (RET-01).** Retirement is the session's, with its single
//! deadline ([`AuthenticationOwner::retire`]): every lock wait of every
//! connection the authority opens, from its first statement on, ends at the
//! drain's end (also one already under way); admission closes; every
//! accepted operation, pure work before any mutation is issued, is
//! interrupted and answered [`Reply::Interrupted`], its child killed
//! (`SIGKILL` at once, the strongest escalation) before any further command
//! is processed, and reaped from then on, its reservations held until it is
//! reaped; until the drain ends only [`Command::Resolve`] is still
//! accepted, so once no ticket is out, the session has closed or the drain
//! has ended, the authority settles by the deadline: children confirmed
//! reaped, uncertain mutations reconciled, undelivered results discarded,
//! connection closure confirmed. A complete settlement releases the
//! installation to the owner's slot ([`AuthenticationOwner::take_released`])
//! and the thread ends.
//!
//! **Retained custody.** A settlement that does not complete by the deadline
//! is reported ([`AuthenticationOwner::report`]) and the authority is kept,
//! never dropped: it still owns the installation exclusion, every unreaped
//! child, unresolved mutation and reservation. It continues to reap
//! every [`RETAINED_PACE`] while a child is
//! unreaped, and releases once nothing is outstanding and standing is
//! established. The root can request resettlement within the original deadline
//! ([`AuthenticationOwner::resettle`]). Nothing about this is a settlement
//! claim: the session's retirement reports the authority unreleased.
//!
//! **Failure containment.** A failure of the owner's thread outside the
//! authority's own handling stops the process, as the write owner's does
//! (`crate::jobs::fail_stop`); the authority is neither dropped nor
//! unwound into its destructor's residual.

use std::collections::VecDeque;
use std::fmt;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::Installation;
use super::credentials::CredentialText;
pub(crate) use super::launch::Program;
use super::admission::{Authorization, Gate};
use super::security::CreationTicket;
use super::service::fixed::{self, FixedAnswer, FixedDenied, FixedRequest};
use super::service::ticket::{self, TicketRequest};
use super::service::{
    Denied, Evidence,
    Accepted, Allowances, AuthenticationAuthority, AuthenticationService, Begun, Completion, Enablement, Headroom, IssuedSession, Maintained,
    MutationKind, Poll, Refusal, Resolution, ResolvedSession, ServiceError, SessionRef, Settings, Settlement, Uncertain,
};
use super::store::Interruption;
pub(crate) use super::throttle::{Clock, system_clock};
use crate::jobs::resources::{Class, Exhausted, Ledger, Need, Reservation, Resource};
use crate::specification::ALLOCATION_OVERHEAD;

/// How often the owner looks again at children in custody while nothing
/// else wakes it. An internal observation interval within the existing
/// bounds; it ends and extends nothing.
pub(crate) const CHILD_PACE: Duration = Duration::from_millis(1);
/// How often retained custody looks again at an unreaped child.
pub(crate) const RETAINED_PACE: Duration = Duration::from_millis(50);

/// What a command asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandKind {
    Login,
    ChangePassword,
    Enable,
    Disable,
    Invalidate,
    Lookup,
    Logout,
    Standing,
    Resolve,
    /// One request's own authority, for its acceptance (NAA-WP5-C).
    Authorize,
    /// One fixed-purpose security derivation (NAA-WP5-C-C1).
    Fixed,
    /// One creation ticket of a ledger decision (NAA-WP5-C-C2).
    Ticket,
}

impl CommandKind {
    /// Credential work: verification or derivation in a computation.
    fn credential(self) -> bool {
        matches!(self, CommandKind::Login | CommandKind::ChangePassword | CommandKind::Enable | CommandKind::Disable)
    }

    /// The class its reservation is of: settlement of work already
    /// accepted is protected.
    fn class(self) -> Class {
        match self {
            CommandKind::Resolve => Class::Protected,
            _ => Class::Ordinary,
        }
    }
}

/// The declared sizes of a command's inputs, known before any of them is
/// materialized: the UTF-16 units of each credential field and the bytes of
/// its other inputs. A receiver (WP5's transport) declares them from what
/// it has received, reserves ([`AuthenticationOwner::reserve`]) and only
/// then materializes the inputs, at exactly these sizes
/// ([`CredentialText::collect_exact`]); a field that is not a string
/// declares no units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sizing {
    kind: CommandKind,
    units: [u64; 3],
    bytes: u64,
}

impl Sizing {
    fn session(id_bytes: u64) -> u64 {
        id_bytes.saturating_add(std::mem::size_of::<SessionRef>() as u64)
    }

    pub(crate) fn login(username_units: u64, password_units: u64, address_bytes: u64) -> Sizing {
        Sizing { kind: CommandKind::Login, units: [username_units, password_units, 0], bytes: address_bytes }
    }

    pub(crate) fn change_password(session_id_bytes: u64, current_units: u64, new_units: u64, confirmation_units: u64) -> Sizing {
        Sizing {
            kind: CommandKind::ChangePassword,
            units: [current_units, new_units, confirmation_units],
            bytes: Sizing::session(session_id_bytes),
        }
    }

    pub(crate) fn enable(username_units: u64, password_units: u64, confirmation_units: u64) -> Sizing {
        Sizing { kind: CommandKind::Enable, units: [username_units, password_units, confirmation_units], bytes: 0 }
    }

    pub(crate) fn disable(session_id_bytes: u64, username_units: u64, current_units: u64) -> Sizing {
        Sizing { kind: CommandKind::Disable, units: [username_units, current_units, 0], bytes: Sizing::session(session_id_bytes) }
    }

    pub(crate) fn invalidate() -> Sizing {
        Sizing { kind: CommandKind::Invalidate, units: [0; 3], bytes: 0 }
    }

    pub(crate) fn lookup(token_bytes: u64) -> Sizing {
        Sizing { kind: CommandKind::Lookup, units: [0; 3], bytes: token_bytes }
    }

    pub(crate) fn logout(token_bytes: u64) -> Sizing {
        Sizing { kind: CommandKind::Logout, units: [0; 3], bytes: token_bytes }
    }

    pub(crate) fn standing() -> Sizing {
        Sizing { kind: CommandKind::Standing, units: [0; 3], bytes: 0 }
    }

    pub(crate) fn resolve() -> Sizing {
        Sizing { kind: CommandKind::Resolve, units: [0; 3], bytes: 0 }
    }

    /// The bytes of the received evidence ([`Evidence::held_bytes`]), its
    /// boxed holder and the boxed authorization it may produce, each box
    /// with its allocation overhead. The retained answer keeps them all
    /// until the request is released.
    pub(crate) fn authorize(evidence_bytes: u64) -> Sizing {
        let boxed = (std::mem::size_of::<Evidence>() + std::mem::size_of::<Authorization>()) as u64 + 2 * ALLOCATION_OVERHEAD;
        Sizing { kind: CommandKind::Authorize, units: [0; 3], bytes: evidence_bytes.saturating_add(boxed) }
    }

    /// A fixed-purpose request's received inputs ([`FixedRequest::held_bytes`]),
    /// its boxed holder and the answer it may produce ([`fixed::ANSWER_BYTES`]).
    pub(crate) fn fixed(input_bytes: u64) -> Sizing {
        let boxed = std::mem::size_of::<FixedRequest>() as u64 + ALLOCATION_OVERHEAD + fixed::ANSWER_BYTES;
        Sizing { kind: CommandKind::Fixed, units: [0; 3], bytes: input_bytes.saturating_add(boxed) }
    }

    /// A creation ticket's request texts ([`TicketRequest::declared_bytes`]),
    /// its boxed holder, the boxed ticket it produces
    /// ([`ticket::ANSWER_BYTES`]) and the signing's complete working
    /// allocation ([`ticket::SIGNING_BYTES`]): reserved before the issuance
    /// is accepted, its signing never reserves more.
    pub(crate) fn ticket(input_bytes: u64) -> Sizing {
        let boxed = std::mem::size_of::<TicketRequest>() as u64 + ALLOCATION_OVERHEAD + ticket::ANSWER_BYTES + ticket::SIGNING_BYTES;
        Sizing { kind: CommandKind::Ticket, units: [0; 3], bytes: input_bytes.saturating_add(boxed) }
    }

    /// The bytes the materialized inputs hold, checked: `None` if they
    /// cannot even be counted.
    pub(crate) fn held_bytes(&self) -> Option<u64> {
        let units = self.units.iter().try_fold(0u64, |sum, units| sum.checked_add(units.checked_mul(2)?))?;
        units.checked_add(self.bytes)
    }
}

/// A command's reservation: made by [`AuthenticationOwner::reserve`] from the
/// command's [`Sizing`] before its inputs exist, of its class, and for
/// credential work only while the short-operation headroom stays free.
/// Only this is accepted with a command; nothing else can construct one.
#[derive(Debug)]
pub(crate) struct Admitted {
    reservation: Reservation,
    kind: CommandKind,
    bytes: u64,
}

impl Admitted {
    pub(crate) fn holds(&self, resource: Resource) -> Need {
        self.reservation.holds(resource)
    }

    /// What it reserved for the inputs.
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// What a caller asks of the authority. Inputs are owned, counted by the
/// [`Admitted`] reservation made before they were materialized.
pub(crate) enum Command {
    Login { username: CredentialText, password: CredentialText, address: String },
    ChangePassword { session: SessionRef, current: CredentialText, new: CredentialText, confirmation: CredentialText },
    Enable { username: CredentialText, password: CredentialText, confirmation: CredentialText },
    Disable { session: SessionRef, username: CredentialText, current: CredentialText },
    Invalidate,
    Lookup { token: Zeroizing<String> },
    Logout { token: Zeroizing<String> },
    /// The authority's enablement standing ([`Reply::Standing`]).
    Standing,
    /// The outcome of an uncertain mutation: settlement of work already
    /// accepted, so its reservation is protected and it is accepted until
    /// the drain ends.
    Resolve(Ticket),
    /// One request's own authority ([`Reply::Authorized`]); its evidence is
    /// never kept beyond its resolution.
    Authorize(Box<Evidence>),
    /// One fixed-purpose derivation ([`Reply::Fixed`]).
    Fixed(Box<FixedRequest>),
    /// One creation ticket ([`Reply::Ticket`]): only from a ledger decision.
    Ticket(Box<TicketRequest>),
}

impl Command {
    /// The bytes its inputs hold, which its reservation must cover.
    pub(crate) fn held_bytes(&self) -> u64 {
        let token = |token: &Zeroizing<String>| token.capacity() as u64;
        match self {
            Command::Login { username, password, address } => username.held_bytes() + password.held_bytes() + address.capacity() as u64,
            Command::ChangePassword { session, current, new, confirmation } => {
                session.held_bytes() + current.held_bytes() + new.held_bytes() + confirmation.held_bytes()
            }
            Command::Enable { username, password, confirmation } => {
                username.held_bytes() + password.held_bytes() + confirmation.held_bytes()
            }
            Command::Disable { session, username, current } => session.held_bytes() + username.held_bytes() + current.held_bytes(),
            Command::Invalidate | Command::Standing | Command::Resolve(_) => 0,
            Command::Lookup { token: value } | Command::Logout { token: value } => token(value),
            Command::Authorize(evidence) => evidence.held_bytes() + std::mem::size_of::<Evidence>() as u64 + ALLOCATION_OVERHEAD,
            Command::Fixed(request) => request.held_bytes() + std::mem::size_of::<FixedRequest>() as u64 + ALLOCATION_OVERHEAD,
            Command::Ticket(request) => request.held_bytes() + std::mem::size_of::<TicketRequest>() as u64 + ALLOCATION_OVERHEAD,
        }
    }

    pub(crate) fn kind(&self) -> CommandKind {
        match self {
            Command::Login { .. } => CommandKind::Login,
            Command::ChangePassword { .. } => CommandKind::ChangePassword,
            Command::Enable { .. } => CommandKind::Enable,
            Command::Disable { .. } => CommandKind::Disable,
            Command::Invalidate => CommandKind::Invalidate,
            Command::Lookup { .. } => CommandKind::Lookup,
            Command::Logout { .. } => CommandKind::Logout,
            Command::Standing => CommandKind::Standing,
            Command::Resolve(_) => CommandKind::Resolve,
            Command::Authorize(_) => CommandKind::Authorize,
            Command::Fixed(_) => CommandKind::Fixed,
            Command::Ticket(_) => CommandKind::Ticket,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Command::Login { .. } => "login",
            Command::ChangePassword { .. } => "password_change",
            Command::Enable { .. } => "enable",
            Command::Disable { .. } => "disable",
            Command::Invalidate => "invalidate",
            Command::Lookup { .. } => "lookup",
            Command::Logout { .. } => "logout",
            Command::Standing => "standing",
            Command::Resolve(_) => "resolve",
            Command::Authorize(_) => "authorize",
            Command::Fixed(_) => "fixed",
            Command::Ticket(_) => "ticket",
        }
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Command").field("kind", &self.name()).finish_non_exhaustive()
    }
}

/// The identity of one owner: its address is what tickets are bound to.
struct Mark;

/// An uncertain mutation's ticket: bound to its owner and the mutation's
/// private identity there; neither copied nor constructed elsewhere.
pub(crate) struct Ticket {
    mark: Arc<Mark>,
    id: u64,
    kind: MutationKind,
}

impl Ticket {
    pub(crate) fn kind(&self) -> MutationKind {
        self.kind
    }
}

impl fmt::Debug for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ticket").field("kind", &self.kind).finish_non_exhaustive()
    }
}

/// How an operation ended, as [`Completion`] but `Send`.
#[derive(Debug)]
pub(crate) enum Finished {
    SessionIssued(IssuedSession),
    LoggedOut(bool),
    Invalidated,
    PasswordChanged,
    Enabled,
    Disabled,
    Applied,
    Refused(Refusal),
    Uncertain(Ticket),
}

/// What a [`Command::Resolve`] found.
#[derive(Debug)]
pub(crate) enum Resolved {
    /// Applied: its completion, delivered once (an issued token with it).
    Applied(Finished),
    NotApplied,
    /// Still not established: the ticket is handed back.
    Unresolved(Ticket),
    /// Reconciliation failed, or the ticket is another owner's or settled;
    /// the ticket is handed back.
    Failed(ServiceError, Ticket),
}

/// The typed reply to one command.
#[derive(Debug)]
pub(crate) enum Reply {
    Finished(Finished),
    Session(Option<ResolvedSession>),
    Standing(Enablement),
    Resolved(Resolved),
    /// Accepted, then interrupted by the session's retirement before any
    /// mutation was issued: the reply is delivered at once; the
    /// computation's settlement (its child's reaping) and its reservations
    /// stay with the authority until it is reaped.
    Interrupted,
    Failed(ServiceError),
    /// A request's own authority, held for its one acceptance, or why it has
    /// none. Boxed: counted by the command's reservation.
    Authorized(Result<Box<Authorization>, Denied>),
    /// A fixed-purpose derivation, or why there is none. Boxed: counted by
    /// the command's reservation.
    Fixed(Result<Box<FixedAnswer>, FixedDenied>),
    /// A signed creation ticket. Boxed: counted by the command's reservation.
    Ticket(Option<Box<CreationTicket>>),
}

/// A reply, what remains of the command's own reservation and the
/// reservations of its consequential result.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) request: u64,
    pub(crate) reply: Reply,
    /// What remains of the command's [`Admitted`] reservation that no
    /// operation took over (an accepted operation merges it into its own).
    pub(crate) reservation: Reservation,
    /// The reservations of what the reply holds: a settled operation's
    /// parent and settlement reservations, a short operation's, a
    /// reconciled outcome's settlement. Held until the receiver drops or
    /// releases it, never returned before the reply is taken over.
    pub(crate) result: Reservation,
}

/// Receives one command's answer, once, on the owner's thread, holding
/// none of the owner's locks. It must not block or wait for the owner. A
/// receiver that no longer exists (an engine already gone) hands the
/// answer back, unchanged, for the owner's explicit disposition; one that
/// takes it over owns it and everything its reservations count.
pub(crate) trait Recipient: Send + 'static {
    fn receive(self: Box<Self>, answer: Answer) -> Result<(), Answer>;
}

impl Recipient for Box<dyn Recipient> {
    fn receive(self: Box<Self>, answer: Answer) -> Result<(), Answer> {
        (*self).receive(answer)
    }
}

/// What a rejected typed submission hands back, unchanged.
pub(crate) type HandedBack<R> = (Rejection, Command, Admitted, R);

/// Why a command was not accepted: everything is handed back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// The session's retirement began (ordinary work), or its drain ended.
    Retired,
    /// Its reservation is another owner's, of another command kind, or does
    /// not cover its inputs.
    Unreserved,
    /// The owner no longer serves (settling, retained or released).
    Ended,
}

pub(crate) struct Rejected {
    pub(crate) rejection: Rejection,
    pub(crate) command: Command,
    pub(crate) reservation: Admitted,
    pub(crate) recipient: Box<dyn Recipient>,
}

impl fmt::Debug for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rejected").field("rejection", &self.rejection).field("command", &self.command).finish_non_exhaustive()
    }
}

/// Where the owner's custody stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Custody {
    Opening,
    /// The installation returned to the root for checked closure.
    NotEstablished,
    Serving,
    /// Settling within the retirement deadline.
    Settling,
    /// Settlement did not complete: the authority is kept, owning
    /// everything outstanding.
    Retained,
    /// Settled and released: the installation is in the owner's slot (or
    /// was taken from it) and the thread has ended or is ending.
    Released,
}

/// Counters for measurement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    pub(crate) accepted: u64,
    pub(crate) delivered: u64,
    pub(crate) interrupted: u64,
    /// Answers whose receiver no longer existed, disposed of explicitly.
    pub(crate) unreceived: u64,
    pub(crate) most_queued: usize,
    pub(crate) most_in_flight: usize,
    /// Session sweeps whose removal was committed by the owner's own
    /// maintenance pass, and the expired rows they removed.
    pub(crate) sweeps: u64,
    pub(crate) swept_rows: u64,
}

struct Submitted {
    request: u64,
    command: Command,
    admitted: Admitted,
    recipient: Box<dyn Recipient>,
}

struct State {
    // The thread cannot touch the installation until the root owns its handle.
    starting: Option<Installation>,
    opened: Option<Result<(), ServiceError>>,
    /// Allocated once for `capacity` commands.
    queue: VecDeque<Submitted>,
    next: u64,
    /// The drain's end and the deadline, once retirement began.
    retirement: Option<(Instant, Instant)>,
    /// Nothing more will be submitted.
    closing: bool,
    custody: Custody,
    report: Option<Settlement>,
    released: Option<Installation>,
    resettle: Option<Instant>,
    stats: Stats,
    /// Run on the owner's thread before its next commands (per-thread
    /// fault points).
    #[cfg(test)]
    inject: Option<Box<dyn FnOnce() + Send>>,
}

/// What the owner's thread and its submitters share: never custody.
struct Core {
    ledger: Arc<Ledger>,
    capacity: usize,
    headroom: Headroom,
    mark: Arc<Mark>,
    interruption: Arc<Interruption>,
    state: Mutex<State>,
    wake: Condvar,
    /// The fixed tables' reservation (queue, batch, flights, tickets),
    /// returned when the last holder of the shared state is gone.
    _tables: Reservation,
    /// What the owner and its authority keep standing in the Authentication
    /// dimension (these tables, the authority's standing and maintenance
    /// unit), published by the owner's thread: admission classifies a
    /// refusal beside it, so a command that can never fit beside the
    /// standing is a resource limit, not contention. Count and bytes.
    standing: (AtomicUsize, AtomicU64),
    /// The established authority's admission order ([`Gate`]), published
    /// once by the owner's thread; protected work is accepted only under it.
    gate: OnceLock<Arc<Gate>>,
}

/// The one custody handle of a session's authentication authority: see
/// the module documentation.
pub(crate) struct AuthenticationOwner {
    core: Arc<Core>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

/// What a session holds of its authentication owner: submission,
/// retirement and observation, never custody. Copies may outlive the owner
/// or be dropped freely.
#[derive(Clone)]
pub(crate) struct Submitter {
    core: Arc<Core>,
}

/// An accepted operation the owner drives, with whom it answers.
struct Flight<'a> {
    request: u64,
    accepted: Accepted<'a>,
    recipient: Box<dyn Recipient>,
}

fn exhausted(exhausted: Exhausted) -> ServiceError {
    ServiceError::Capacity { resource: exhausted.resource, never: exhausted.never }
}

/// The service of `slot`, opened on first use (and again after a failed
/// opening), its settled results' reservations passing with them.
fn open<'s, 'a>(
    slot: &'s mut Option<AuthenticationService<'a>>,
    authority: &'a AuthenticationAuthority,
    settings: Settings,
) -> Result<&'s mut AuthenticationService<'a>, ServiceError> {
    if slot.is_none() {
        let mut service = AuthenticationService::open(authority, settings)?;
        service.retain_output();
        *slot = Some(service);
    }
    Ok(slot.as_mut().expect("opened above"))
}

/// The serving state of the owner's thread.
struct Serving<'a, 'm> {
    authority: &'a AuthenticationAuthority,
    service: Option<AuthenticationService<'a>>,
    settings: Settings,
    mark: &'m Arc<Mark>,
    /// Allocated once for every settlement unit: each handed uncertain
    /// mutation holds one.
    tickets: Vec<(u64, Uncertain)>,
    next_ticket: u64,
}

impl Serving<'_, '_> {
    fn finished(&mut self, completion: Completion) -> Finished {
        match completion {
            Completion::SessionIssued(issued) => Finished::SessionIssued(issued),
            Completion::LoggedOut(revoked) => Finished::LoggedOut(revoked),
            Completion::Invalidated => Finished::Invalidated,
            Completion::PasswordChanged => Finished::PasswordChanged,
            Completion::Enabled => Finished::Enabled,
            Completion::Disabled => Finished::Disabled,
            Completion::Applied => Finished::Applied,
            Completion::Refused(refusal) => Finished::Refused(refusal),
            Completion::Uncertain(uncertain) => {
                let id = self.next_ticket;
                self.next_ticket += 1;
                let kind = uncertain.kind();
                self.tickets.push((id, uncertain));
                Finished::Uncertain(Ticket { mark: Arc::clone(self.mark), id, kind })
            }
        }
    }

    fn resolve(&mut self, ticket: Ticket) -> Resolved {
        if !Arc::ptr_eq(&ticket.mark, self.mark) {
            return Resolved::Failed(ServiceError::Foreign, ticket);
        }
        let Some(index) = self.tickets.iter().position(|(id, _)| *id == ticket.id) else {
            return Resolved::Failed(ServiceError::Settled, ticket);
        };
        let service = match open(&mut self.service, self.authority, self.settings) {
            Ok(service) => service,
            Err(error) => return Resolved::Failed(error, ticket),
        };
        match service.resolve(&self.tickets[index].1) {
            Ok(Resolution::Applied(completion)) => {
                self.tickets.swap_remove(index);
                Resolved::Applied(self.finished(completion))
            }
            Ok(Resolution::NotApplied) => {
                self.tickets.swap_remove(index);
                Resolved::NotApplied
            }
            Ok(Resolution::Unresolved) => Resolved::Unresolved(ticket),
            Err(ServiceError::Settled) => {
                self.tickets.swap_remove(index);
                Resolved::Failed(ServiceError::Settled, ticket)
            }
            Err(error) => Resolved::Failed(error, ticket),
        }
    }

    /// A ticket whose holder can no longer use it: its mutation stays in
    /// the authority's custody and is reconciled as any other, with no
    /// outcome kept for delivery.
    fn abandon(&mut self, ticket: Ticket) {
        if !Arc::ptr_eq(&ticket.mark, self.mark) {
            return;
        }
        if let Some(index) = self.tickets.iter().position(|(id, _)| *id == ticket.id) {
            let (_, uncertain) = self.tickets.swap_remove(index);
            self.authority.abandon(uncertain);
        }
    }

    /// The reservations of the results produced since the last call.
    fn output(&mut self) -> Reservation {
        self.service.as_mut().and_then(AuthenticationService::take_output).unwrap_or_else(|| Reservation::empty(Class::Ordinary))
    }
}

/// What handling a command produced.
enum Handled<'a> {
    Reply(Reply),
    Accepted(Accepted<'a>),
}

impl AuthenticationOwner {
    #[cfg(test)]
    pub(crate) fn start(
        installation: Installation, program: Program, allowances: Allowances, clock: Clock, settings: Settings,
    ) -> Result<Self, super::service::NotEstablished> {
        let owner = match Self::prepare(program, allowances, clock, settings, 0) {
            Ok(owner) => owner,
            Err(error) => return Err((installation, error)),
        };
        owner.begin(installation);
        let mut state = owner.core.state();
        while state.opened.is_none() {
            state = owner.core.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        let result = state.opened.take().unwrap();
        drop(state);
        match result {
            Ok(()) => Ok(owner),
            Err(error) => {
                assert!(owner.join_by(Instant::now()));
                Err((owner.take_released().unwrap(), error))
            }
        }
    }

    pub(crate) fn launch(
        execution: &mut crate::lifecycle::Execution, program: Program, allowances: Allowances, clock: Clock, settings: Settings,
    ) -> Result<(), ServiceError> {
        let owner = Self::prepare(program, allowances, clock, settings, crate::lifecycle::STANDING)?;
        execution.enable(owner);
        Ok(())
    }

    fn prepare(
        program: Program, allowances: Allowances, clock: Clock, settings: Settings, enclosing: usize,
    ) -> Result<Self, ServiceError> {
        let ledger = Arc::clone(&allowances.ledger);
        let capacities = ledger.capacities();
        let capacity = capacities.get(Resource::Authentication).total.count;
        let tickets = capacities.get(Resource::AuthenticationSettlement).total.count;
        // The queue, the batch drained from it, the accepted operations and
        // the handed tickets are allocated once each, after reserving them.
        let fixed = capacity * (2 * std::mem::size_of::<Submitted>() + std::mem::size_of::<Flight<'static>>())
            + tickets * std::mem::size_of::<(u64, Uncertain)>()
            + std::mem::size_of::<Core>() + std::mem::size_of::<Interruption>()
            // Two reference counts each for Core, Interruption and Mark.
            + 6 * std::mem::size_of::<usize>() + enclosing;
        let tables = ledger.reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(0, fixed as u64))])
            .map_err(exhausted)?;
        let mut queue = VecDeque::new();
        queue.try_reserve_exact(capacity)
            .map_err(|_| ServiceError::Capacity { resource: Resource::Authentication, never: true })?;
        let core = Arc::new(Core {
            ledger,
            capacity,
            headroom: allowances.headroom,
            mark: Arc::new(Mark),
            interruption: Arc::new(Interruption::default()),
            state: Mutex::new(State {
                starting: None,
                opened: None,
                queue,
                next: 1,
                retirement: None,
                closing: false,
                custody: Custody::Opening,
                report: None,
                released: None,
                resettle: None,
                stats: Stats::default(),
                #[cfg(test)]
                inject: None,
            }),
            wake: Condvar::new(),
            _tables: tables,
            standing: (AtomicUsize::new(0), AtomicU64::new(fixed as u64)),
            gate: OnceLock::new(),
        });
        let serving = Arc::clone(&core);
        let spawned = thread::Builder::new().name("creatorcrate-authentication".to_owned()).spawn(move || {
            let installation = {
                let mut state = serving.state();
                while state.starting.is_none() {
                    state = serving.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                }
                state.starting.take().unwrap()
            };
            let interruption = Arc::clone(&serving.interruption);
            let authority = match AuthenticationAuthority::establish_with(installation, program, allowances, clock, interruption, 0, fixed as u64) {
                Ok(authority) => {
                    serving.publish_standing(&authority);
                    let _ = serving.gate.set(Arc::clone(authority.gate()));
                    authority
                }
                Err((installation, error)) => {
                    let mut state = serving.state();
                    state.opened = Some(Err(error));
                    state.released = Some(installation);
                    state.custody = Custody::NotEstablished;
                    serving.wake.notify_all();
                    return;
                }
            };
            {
                let mut state = serving.state();
                state.custody = Custody::Serving;
                state.opened = Some(Ok(()));
            }
            serving.wake.notify_all();
            // Borrowed, never moved, into the unwinding scope: a panic
            // unwinds the serving frames only, never the authority.
            let mut holder = Some(authority);
            if let Err(_payload) = panic::catch_unwind(AssertUnwindSafe(|| serving.serve(&mut holder, settings, tickets))) {
                std::mem::forget(holder);
                crate::jobs::fail_stop("the authentication owner failed outside its operations");
            }
        });
        let handle = spawned.map_err(|error| ServiceError::Owner(error.raw_os_error().unwrap_or(0)))?;
        Ok(AuthenticationOwner { core, handle: Mutex::new(Some(handle)) })
    }

    /// Called only once custody is installed in the execution root.
    pub(crate) fn begin(&self, installation: Installation) {
        self.core.state().starting = Some(installation);
        self.core.wake.notify_all();
    }

    pub(crate) fn opening(&self) -> Option<Result<(), ServiceError>> {
        self.core.state().opened.clone()
    }

    pub(crate) fn ended(&self) -> bool {
        self.handle.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// What a session is lent: submission, retirement and observation.
    pub(crate) fn submitter(&self) -> Submitter {
        Submitter { core: Arc::clone(&self.core) }
    }

    /// The ledger commands are reserved in.
    pub(crate) fn ledger(&self) -> &Arc<Ledger> {
        &self.core.ledger
    }

    pub(crate) fn reserve(&self, sizing: &Sizing) -> Result<Admitted, ServiceError> {
        self.core.reserve(sizing)
    }

    pub(crate) fn submit(&self, command: Command, admitted: Admitted, recipient: Box<dyn Recipient>) -> Result<u64, Rejected> {
        self.core.submit(command, admitted, recipient)
    }

    pub(crate) fn retire(&self, drain: Instant, deadline: Instant) {
        self.core.retire(drain, deadline);
    }

    /// Asks retained custody for another settlement by `deadline`.
    pub(crate) fn resettle(&self, deadline: Instant) {
        self.core.state().resettle = Some(deadline);
        self.core.wake.notify_all();
    }

    pub(crate) fn report(&self) -> (Custody, Option<Settlement>) {
        self.core.report()
    }

    /// The drain and deadline the owner was told to retire within.
    #[cfg(test)]
    pub(crate) fn retirement(&self) -> Option<(Instant, Instant)> {
        self.core.state().retirement
    }

    pub(crate) fn stats(&self) -> Stats {
        self.core.state().stats
    }

    /// Runs `work` on the owner's thread before its next commands.
    #[cfg(test)]
    pub(crate) fn on_thread(&self, work: Box<dyn FnOnce() + Send>) {
        self.core.state().inject = Some(work);
        self.core.wake.notify_all();
    }

    /// The installation, once released.
    pub(crate) fn take_released(&self) -> Option<Installation> {
        self.core.state().released.take()
    }

    /// Waits until `deadline` at the latest for the owner to release its
    /// installation and end, joining its thread if it did; returns whether
    /// it did. Retained custody is reported, not joined.
    pub(crate) fn join_by(&self, deadline: Instant) -> bool {
        if !self.core.released_by(deadline) {
            return false;
        }
        if let Some(handle) = self.handle.lock().unwrap_or_else(PoisonError::into_inner).take()
            && handle.join().is_err()
        {
            crate::jobs::fail_stop("the authentication owner terminated abnormally");
        }
        true
    }
}

impl fmt::Debug for AuthenticationOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticationOwner").field("capacity", &self.core.capacity).finish_non_exhaustive()
    }
}

impl Submitter {
    pub(crate) fn reserve(&self, sizing: &Sizing) -> Result<Admitted, ServiceError> {
        self.core.reserve(sizing)
    }

    /// The established authority's admission order; `None` until the
    /// authority is established (no protected work is accepted meanwhile).
    pub(crate) fn gate(&self) -> Option<Arc<Gate>> {
        self.core.gate.get().cloned()
    }

    pub(crate) fn submit_with<R: Recipient>(
        &self,
        command: Command,
        admitted: Admitted,
        recipient: R,
        bind: impl FnOnce(&mut R, u64),
    ) -> Result<u64, HandedBack<R>> {
        self.core.submit_with(command, admitted, recipient, bind)
    }

    pub(crate) fn retire(&self, drain: Instant, deadline: Instant) {
        self.core.retire(drain, deadline);
    }

    pub(crate) fn close(&self) {
        self.core.close();
    }

    pub(crate) fn report(&self) -> (Custody, Option<Settlement>) {
        self.core.report()
    }

    /// Waits until `deadline` at the latest for the authority to be
    /// released; joins nothing (the custody handle does).
    pub(crate) fn released_by(&self, deadline: Instant) -> bool {
        self.core.released_by(deadline)
    }
}

impl fmt::Debug for Submitter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Submitter").field("capacity", &self.core.capacity).finish_non_exhaustive()
    }
}

impl Core {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reserves for a command of `sizing` before its inputs exist: one
    /// Authentication unit and the bytes they will hold, checked; credential
    /// work only while the short-operation headroom stays free beside it.
    /// Refused at once, never waited for: a busy refusal (`never: false`)
    /// or a resource limit (`never: true`).
    fn reserve(&self, sizing: &Sizing) -> Result<Admitted, ServiceError> {
        let bytes = sizing.held_bytes().ok_or(ServiceError::Capacity { resource: Resource::Authentication, never: true })?;
        let needs = [(Resource::Authentication, Need::new(1, bytes))];
        let reservation = match sizing.kind.class() {
            Class::Ordinary => {
                let keep = if sizing.kind.credential() { self.headroom.keep() } else { Headroom::default().keep() };
                let beside = [(Resource::Authentication, self.standing())];
                self.ledger.reserve_beside(Class::Ordinary, &needs, &keep, &beside)
            }
            class => self.ledger.reserve(class, &needs),
        }
        .map_err(exhausted)?;
        Ok(Admitted { reservation, kind: sizing.kind, bytes })
    }

    /// The standing published by the owner's thread.
    fn standing(&self) -> Need {
        Need::new(self.standing.0.load(Ordering::Acquire), self.standing.1.load(Ordering::Acquire))
    }

    /// Publishes what the owner and `authority` keep standing.
    fn publish_standing(&self, authority: &AuthenticationAuthority) {
        let standing = authority.standing_beside();
        self.standing.0.store(standing.count, Ordering::Release);
        self.standing.1.store(standing.bytes, Ordering::Release);
    }

    /// Accepts `command` under `admitted`, answered through `recipient`, or
    /// hands everything back with the reason. Never blocks on the authority
    /// and never calls `recipient` itself.
    fn submit(&self, command: Command, admitted: Admitted, recipient: Box<dyn Recipient>) -> Result<u64, Rejected> {
        self.submit_with(command, admitted, recipient, |_, _| {})
            .map_err(|(rejection, command, reservation, recipient)| Rejected { rejection, command, reservation, recipient })
    }

    /// As [`Core::submit`], with a typed recipient that `bind` tells its
    /// request before it is queued, and that a rejection hands back as it
    /// was.
    fn submit_with<R: Recipient>(
        &self,
        command: Command,
        admitted: Admitted,
        mut recipient: R,
        bind: impl FnOnce(&mut R, u64),
    ) -> Result<u64, HandedBack<R>> {
        let covered =
            admitted.reservation.is_of(&self.ledger) && admitted.kind == command.kind() && command.held_bytes() <= admitted.bytes;
        let mut state = self.state();
        let now = Instant::now();
        let rejection = if !covered {
            Some(Rejection::Unreserved)
        } else if state.custody != Custody::Serving || state.closing {
            Some(Rejection::Ended)
        } else if state.retirement.is_some_and(|(drain, _)| now >= drain || command.kind().class() == Class::Ordinary) {
            Some(Rejection::Retired)
        } else if state.queue.len() >= self.capacity {
            // Every queued command holds a unit, and there are no more
            // units than this.
            Some(Rejection::Unreserved)
        } else {
            None
        };
        if let Some(rejection) = rejection {
            return Err((rejection, command, admitted, recipient));
        }
        let request = state.next;
        state.next += 1;
        bind(&mut recipient, request);
        state.queue.push_back(Submitted { request, command, admitted, recipient: Box::new(recipient) });
        state.stats.most_queued = state.stats.most_queued.max(state.queue.len());
        drop(state);
        self.wake.notify_all();
        Ok(request)
    }

    /// The session's retirement began: until `drain` (or an earlier one
    /// already in force) only resolution is accepted and accepted
    /// operations are interrupted; then the authority settles by
    /// `deadline`. Every lock wait, also one under way, ends at `drain`.
    fn retire(&self, drain: Instant, deadline: Instant) {
        let mut state = self.state();
        let (drain, deadline) = state.retirement.map_or((drain, deadline), |(d, e)| (d.min(drain), e.min(deadline)));
        state.retirement = Some((drain, deadline));
        self.interruption.interrupt_at(drain);
        drop(state);
        self.wake.notify_all();
    }

    /// Nothing more will be submitted: the owner settles once it holds no
    /// accepted operation.
    fn close(&self) {
        self.state().closing = true;
        self.wake.notify_all();
    }

    fn report(&self) -> (Custody, Option<Settlement>) {
        let state = self.state();
        (state.custody, state.report)
    }

    fn released_by(&self, deadline: Instant) -> bool {
        let mut state = self.state();
        while !matches!(state.custody, Custody::Released | Custody::NotEstablished) {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self.wake.wait_timeout(state, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    fn serve(&self, holder: &mut Option<AuthenticationAuthority>, settings: Settings, tickets: usize) {
        self.operate(holder.as_ref().expect("established before serving"), settings, tickets);
        self.settle(holder);
    }

    /// Delivers one answer. An answer its receiver can no longer take is
    /// disposed of explicitly ([`Core::unreceived`]).
    fn deliver(&self, serving: &mut Serving<'_, '_>, recipient: Box<dyn Recipient>, answer: Answer) {
        match recipient.receive(answer) {
            Ok(()) => self.state().stats.delivered += 1,
            Err(answer) => self.unreceived(serving, answer),
        }
    }

    /// The terminal disposition of an answer no receiver can take: what it
    /// established stays established (a committed session or change is not
    /// reversed; a token is cleared with the answer), a ticket it carried
    /// is given up so its mutation is reconciled without an outcome kept
    /// for delivery, the loss is counted, and only then are its
    /// reservations returned.
    fn unreceived(&self, serving: &mut Serving<'_, '_>, answer: Answer) {
        let Answer { reply, reservation, result, .. } = answer;
        match reply {
            Reply::Finished(Finished::Uncertain(ticket))
            | Reply::Resolved(Resolved::Unresolved(ticket) | Resolved::Failed(_, ticket)) => serving.abandon(ticket),
            other => drop(other),
        }
        self.state().stats.unreceived += 1;
        drop((reservation, result));
    }

    /// Serves commands and drives accepted operations until nothing more
    /// can come and none is outstanding, or the drain has ended.
    fn operate(&self, authority: &AuthenticationAuthority, settings: Settings, ticket_capacity: usize) {
        let mut batch: Vec<Submitted> = Vec::with_capacity(self.capacity);
        let mut flights: Vec<Flight<'_>> = Vec::with_capacity(self.capacity);
        let mut serving = Serving {
            authority,
            service: None,
            settings,
            mark: &self.mark,
            tickets: Vec::with_capacity(ticket_capacity),
            next_ticket: 1,
        };
        let mut retiring = false;
        loop {
            let (retirement, closing) = {
                let mut state = self.state();
                #[cfg(test)]
                if let Some(inject) = state.inject.take() {
                    drop(state);
                    inject();
                    state = self.state();
                }
                batch.extend(state.queue.drain(..));
                (state.retirement, state.closing)
            };
            if let Some((drain, _)) = retirement
                && !retiring
            {
                retiring = true;
                authority.interrupt_at(drain);
                authority.close_admission();
                let interrupted = flights.len() as u64;
                for Flight { request, accepted, recipient } in flights.drain(..) {
                    // Abandoned: its child is killed below and reaped from
                    // then on; its reservations stay with the authority
                    // until then.
                    drop(accepted);
                    let answer = Answer {
                        request,
                        reply: Reply::Interrupted,
                        reservation: Reservation::empty(Class::Ordinary),
                        result: Reservation::empty(Class::Ordinary),
                    };
                    self.deliver(&mut serving, recipient, answer);
                }
                // Every child is killed before any queued command is
                // processed: a command may wait for a lock until the drain
                // ends, and no computation runs on meanwhile.
                authority.interrupt_abandoned();
                self.state().stats.interrupted += interrupted;
            }
            for submitted in batch.drain(..) {
                self.handle(&mut serving, submitted, &mut flights);
            }
            let mut index = 0;
            while index < flights.len() {
                let polled = match serving.service.as_mut() {
                    Some(service) => service.poll(&flights[index].accepted),
                    None => Err(ServiceError::Settled),
                };
                let reply = match polled {
                    Ok(Poll::Pending) => {
                        index += 1;
                        continue;
                    }
                    Ok(Poll::Ready(completion)) => Reply::Finished(serving.finished(completion)),
                    Err(error) => Reply::Failed(error),
                };
                let Flight { request, accepted, recipient } = flights.swap_remove(index);
                drop(accepted);
                let result = serving.output();
                let answer = Answer { request, reply, reservation: Reservation::empty(Class::Ordinary), result };
                self.deliver(&mut serving, recipient, answer);
            }
            // Due session maintenance runs on the owner's own driving,
            // within the authority's standing maintenance reservation: it
            // needs no admitted command, so saturated ordinary capacity
            // cannot hold it back. Not once retiring.
            if !retiring && let Some(service) = serving.service.as_mut() {
                if let Maintained::Swept(rows) = service.maintain() {
                    let mut state = self.state();
                    state.stats.sweeps += 1;
                    state.stats.swept_rows += rows as u64;
                }
                self.publish_standing(authority);
            }
            // Interrupted computations are killed and reaped from the
            // retirement's beginning, not left to settlement.
            let children = if retiring { authority.interrupt_abandoned() } else { 0 };
            let now = Instant::now();
            let mut state = self.state();
            state.stats.most_in_flight = state.stats.most_in_flight.max(flights.len());
            let drained = retirement.is_some_and(|(drain, _)| now >= drain);
            // Once retiring, only resolution is accepted: with no ticket out,
            // nothing more can come, so settlement need not wait for the drain.
            let ending = closing || drained || (retiring && serving.tickets.is_empty());
            if ending && flights.is_empty() && state.queue.is_empty() {
                break;
            }
            let unchanged = state.queue.is_empty() && state.closing == closing && state.retirement == retirement;
            if unchanged {
                let timeout = if flights.is_empty() && children == 0 {
                    retirement.map(|(drain, _)| drain.saturating_duration_since(now))
                } else {
                    Some(CHILD_PACE)
                };
                drop(match timeout {
                    Some(timeout) => self.wake.wait_timeout(state, timeout).unwrap_or_else(PoisonError::into_inner).0,
                    None => self.wake.wait(state).unwrap_or_else(PoisonError::into_inner),
                });
            }
        }
        if let Some(service) = serving.service.take() {
            // A closure failure passes into the installation's custody,
            // which settlement confirms through standing.
            let _ = service.close();
        }
    }

    fn handle<'a>(&self, serving: &mut Serving<'a, '_>, submitted: Submitted, flights: &mut Vec<Flight<'a>>) {
        let Submitted { request, command, admitted, recipient } = submitted;
        let reservation = admitted.reservation;
        let command = match command {
            Command::Resolve(ticket) => {
                let reply = Reply::Resolved(serving.resolve(ticket));
                let result = serving.output();
                return self.deliver(serving, recipient, Answer { request, reply, reservation, result });
            }
            other => other,
        };
        let authority = serving.authority;
        let service = match open(&mut serving.service, authority, serving.settings) {
            Ok(service) => service,
            Err(error) => {
                let answer = Answer { request, reply: Reply::Failed(error), reservation, result: Reservation::empty(Class::Ordinary) };
                return self.deliver(serving, recipient, answer);
            }
        };
        service.admit_input(reservation);
        let begun = |begun: Result<Begun<'a>, ServiceError>| match begun {
            Ok(Begun::Accepted(accepted)) => Ok(Handled::Accepted(accepted)),
            Ok(Begun::Done(completion)) => Err(Ok(completion)),
            Err(error) => Err(Err(error)),
        };
        let handled = match command {
            Command::Login { username, password, address } => begun(service.begin_login(username, password, &address)),
            Command::ChangePassword { session, current, new, confirmation } => {
                begun(service.begin_password_change(&session, current, new, confirmation))
            }
            Command::Enable { username, password, confirmation } => begun(service.begin_enable(username, password, confirmation)),
            Command::Disable { session, username, current } => begun(service.begin_disable(&session, username, current)),
            Command::Invalidate => Err(service.invalidate_sessions()),
            Command::Lookup { token } => Ok(Handled::Reply(match service.resolve_session(&token) {
                Ok(session) => Reply::Session(session),
                Err(error) => Reply::Failed(error),
            })),
            Command::Logout { token } => Err(service.logout(&token)),
            Command::Standing => Ok(Handled::Reply(match service.enablement() {
                Ok(enablement) => Reply::Standing(enablement),
                Err(error) => Reply::Failed(error),
            })),
            Command::Authorize(evidence) => Ok(Handled::Reply(match service.authorize(&evidence) {
                Ok(Ok(authorization)) => Reply::Authorized(Ok(Box::new(authorization))),
                Ok(Err(denied)) => Reply::Authorized(Err(denied)),
                Err(error) => Reply::Failed(error),
            })),
            Command::Fixed(request) => Ok(Handled::Reply(match service.fixed_purpose(&request) {
                Ok(Ok(answer)) => Reply::Fixed(Ok(Box::new(answer))),
                Ok(Err(denied)) => Reply::Fixed(Err(denied)),
                Err(error) => Reply::Failed(error),
            })),
            Command::Ticket(request) => Ok(Handled::Reply(match service.creation_ticket(&request) {
                Ok(ticket) => Reply::Ticket(ticket.map(Box::new)),
                Err(error) => Reply::Failed(error),
            })),
            Command::Resolve(_) => unreachable!("resolution is handled above"),
        };
        let back = service.take_input().unwrap_or_else(|| Reservation::empty(Class::Ordinary));
        let reply = match handled {
            Ok(Handled::Accepted(accepted)) => {
                self.state().stats.accepted += 1;
                flights.push(Flight { request, accepted, recipient });
                return;
            }
            Ok(Handled::Reply(reply)) => reply,
            Err(Ok(completion)) => Reply::Finished(serving.finished(completion)),
            Err(Err(error)) => Reply::Failed(error),
        };
        let result = serving.output();
        self.deliver(serving, recipient, Answer { request, reply, reservation: back, result });
    }

    /// Settles the authority by the retirement's deadline, releases it if
    /// settlement completed, and otherwise retains custody (see the module
    /// documentation).
    fn settle(&self, holder: &mut Option<AuthenticationAuthority>) {
        let (drain, deadline) = {
            let mut state = self.state();
            state.custody = Custody::Settling;
            let now = Instant::now();
            // An unexpected close without retirement grants no extra time.
            state.retirement.unwrap_or((now, now))
        };
        let Some(authority) = holder.as_mut() else { return };
        authority.interrupt_at(drain);
        let mut report = authority.settle(deadline);
        loop {
            if report.unreaped == 0 && report.unresolved == 0 {
                let authority = holder.take().expect("held until released");
                match authority.release() {
                    Ok(installation) => {
                        // Release rechecked standing after the settlement attempt.
                        report.standing_failed = false;
                        let mut state = self.state();
                        state.report = Some(report);
                        state.released = Some(installation);
                        state.custody = Custody::Released;
                        drop(state);
                        self.wake.notify_all();
                        return;
                    }
                    Err(authority) => {
                        *holder = Some(authority);
                        report.standing_failed = true;
                    }
                }
            }
            let resettle = {
                let mut state = self.state();
                state.report = Some(report);
                state.custody = Custody::Retained;
                self.wake.notify_all();
                loop {
                    if let Some(deadline) = state.resettle.take() {
                        break Some(deadline);
                    }
                    if report.unreaped > 0 {
                        state = self.wake.wait_timeout(state, RETAINED_PACE).unwrap_or_else(PoisonError::into_inner).0;
                        if state.resettle.is_none() {
                            break None;
                        }
                    } else {
                        state = self.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                    }
                }
            };
            let authority = holder.as_mut().expect("retained");
            report = match resettle {
                // Lock waits still end at once: the session's drain has
                // passed, and the interruption only ever moves earlier.
                Some(deadline) => authority.settle(deadline),
                None => authority.reap(),
            };
        }
    }
}

/// A recipient a synchronous caller waits on without holding the owner:
/// [`Slot::try_take`] never blocks, [`Slot::wait_until`] is bounded.
#[cfg(test)]
pub(crate) struct Slot {
    inner: Arc<(Mutex<Option<Answer>>, Condvar)>,
}

#[cfg(test)]
struct SlotRecipient(Arc<(Mutex<Option<Answer>>, Condvar)>);

#[cfg(test)]
impl Recipient for SlotRecipient {
    fn receive(self: Box<Self>, answer: Answer) -> Result<(), Answer> {
        let (slot, ready) = &*self.0;
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
        ready.notify_all();
        Ok(())
    }
}

#[cfg(test)]
impl Slot {
    pub(crate) fn new() -> (Slot, Box<dyn Recipient>) {
        let inner = Arc::new((Mutex::new(None), Condvar::new()));
        (Slot { inner: Arc::clone(&inner) }, Box::new(SlotRecipient(inner)))
    }

    pub(crate) fn try_take(&self) -> Option<Answer> {
        self.inner.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    pub(crate) fn wait_until(&self, deadline: Instant) -> Option<Answer> {
        let (slot, ready) = &*self.inner;
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(answer) = held.take() {
                return Some(answer);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            held = ready.wait_timeout(held, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

#[cfg(test)]
#[path = "owner/tests.rs"]
mod tests;
