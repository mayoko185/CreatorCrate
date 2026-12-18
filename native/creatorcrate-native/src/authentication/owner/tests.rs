//! Focused tests of the authentication owner (NAA-WP3-C1-D03, C1-D04,
//! C2-D01 to C2-D04): typed commands served independently of their callers,
//! reserved from declared sizes before their inputs exist, rejections that
//! hand everything back, short-operation headroom kept at the reservation,
//! completion of accepted work under computation saturation, results that
//! keep their reservations until received, retirement within the session's
//! deadline with every lock wait bounded, custody that its one handle keeps
//! through installation, rejection and the session's destruction, and job
//! continuations waiting for the owner through the engine. The ignored
//! tests measure the parent's allocations and the aggregate consumption
//! under saturation for the numerical checkpoint.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::super::computation::tests::{program, status_kib};
use super::super::credentials::{Cost, CredentialText, Hasher, encode};
use super::super::service::{
    Accepted, Allowances, AuthenticationAuthority, AuthenticationService, Begun, Completion, Headroom, MutationKind, Poll, Refusal,
    ServiceError, SessionRef, Settings,
};
use super::super::service_tests::{FIXTURE_CONNECTION_BYTES, fixture_allowances};
use super::super::store::Interruption;
use super::super::tests::fault as storage_fault;
use super::super::throttle::Clock;
use super::super::{AuthError, InitialAuthority, Installation, ProvisioningAuthority, Standing};
use super::{Admitted, Answer, AuthenticationOwner, Command, Custody, Finished, Recipient, Rejection, Reply, Resolved, Sizing, Slot, Ticket};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::jobs::resources::{Capacities, Capacity, Class, Ledger, Need, Resource};
use crate::jobs::{Authenticated, Completion as Resumed, Continuation, Engine, Execution, Identity, Next, Wait, Work};

const PEPPER: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const SECRET: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const USERNAME: &str = "operator.one";
const PASSWORD: &str = "correct horse battery staple";
const ADDRESS: &str = "192.0.2.7";
/// Fixture values (NAA-WP3-C1-R04: verification only, never production).
const OPERATION_BYTES: u64 = 64 * 1024 * 1024;
const CHILD_BYTES: u64 = 4 * 96 * 1024 * 1024;
const PROCESS_BYTES: u64 = 8 * 1024 * 1024;
const SETTLEMENT_BYTES: u64 = 1024 * 1024;
/// The units of each dimension an established authority keeps for its
/// standing maintenance reservation.
const MAINTENANCE_UNITS: usize = 1;

fn writer_hash(password: &str) -> String {
    String::from(Hasher::new(CredentialText::from_str(password)).hash().unwrap().as_str())
}

fn heavy_hash(n: u64, r: u32, p: u32, password: &str) -> String {
    salted_hash(n, r, p, &[7u8; 16], password)
}

/// A legitimate historical credential with `salt` (any length Node accepts).
fn salted_hash(n: u64, r: u32, p: u32, salt: &[u8], password: &str) -> String {
    let cost = Cost::admit(n, u64::from(r), u64::from(p)).unwrap();
    let mut key = [0u8; 64];
    let params = scrypt::Params::new(n.trailing_zeros() as u8, r, p).unwrap();
    scrypt::scrypt(password.as_bytes(), salt, &params, &mut key).unwrap();
    String::from(encode(cost, salt, &key).as_str())
}

/// Capacities for `operations` operations: each dimension's count also
/// holds the authority's standing maintenance unit, which the authority
/// keeps reserved for as long as it lives.
fn capacities(operations: usize, children: usize) -> [(Resource, Capacity); 3] {
    let units = operations + 1;
    [
        (Resource::Authentication, Capacity { total: Need::new(units, operations as u64 * OPERATION_BYTES), protected: Need::default() }),
        (Resource::CredentialComputations, Capacity { total: Need::new(children, CHILD_BYTES), protected: Need::default() }),
        (Resource::AuthenticationSettlement, Capacity { total: Need::new(units, SETTLEMENT_BYTES), protected: Need::default() }),
    ]
}

fn ledger(operations: usize, children: usize) -> Arc<Ledger> {
    Arc::new(Ledger::new(Capacities::new(capacities(operations, children)), || {}))
}

/// A ledger of `operations` Authentication units of which `protected` (one
/// MiB each) are kept for settlement, with settlement units protected alike.
fn protected_ledger(operations: usize, protected: usize, children: usize) -> Arc<Ledger> {
    let mut all = capacities(operations, children);
    all[0].1.protected = Need::new(protected, protected as u64 * 1024 * 1024);
    all[2].1.protected = Need::new(protected, protected as u64 * 4096);
    Arc::new(Ledger::new(Capacities::new(all), || {}))
}

fn allowances(ledger: Arc<Ledger>, headroom: Headroom) -> Allowances {
    let mut allowances = fixture_allowances(ledger, PROCESS_BYTES);
    allowances.headroom = headroom;
    allowances
}

fn contended(root: &Path) -> bool {
    matches!(InstallationOwnership::acquire(root), Err(OwnershipError::Contended))
}

fn clock() -> Clock {
    Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64)
}

struct Fixture {
    _scratch: Option<Scratch>,
    root: PathBuf,
}

impl Fixture {
    /// A provisioned, enabled installation whose credential is `hash`.
    fn new(hash: String) -> Fixture {
        let scratch = Scratch::new();
        let root = scratch.path.join("app");
        std::fs::create_dir(&root).unwrap();
        let fixture = Fixture { _scratch: Some(scratch), root };
        let initial = InitialAuthority {
            enabled: true,
            operator_username: Some(USERNAME.to_owned()),
            password_hash: Some(hash),
            session_secret: Some(SECRET.to_owned()),
            csrf_pepper: PEPPER.to_owned(),
        };
        fixture.installation().provision(ProvisioningAuthority::affirmed(), initial).unwrap();
        fixture
    }

    /// Establishes ownership, waiting out a concurrent fork-to-exec window
    /// (NAA-OWN-01-R05).
    fn installation(&self) -> Installation {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match Installation::establish(&self.root, &[]) {
                Err(AuthError::Ownership(OwnershipError::Contended)) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                other => return other.unwrap(),
            }
        }
    }

    fn start(&self, ledger: Arc<Ledger>, headroom: Headroom) -> AuthenticationOwner {
        AuthenticationOwner::start(self.installation(), program(), allowances(ledger, headroom), clock(), Settings::default())
            .map_err(|(_, error)| error)
            .unwrap()
    }

    fn database(&self) -> PathBuf {
        self.root.join("authentication").join("authority.sqlite3")
    }

    /// Another connection's exclusive lock on the database, held until it is
    /// dropped.
    fn lock(&self) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(self.database()).unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        conn
    }

    fn sessions(&self) -> i64 {
        let conn = rusqlite::Connection::open(self.database()).unwrap();
        conn.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap()
    }
}

fn units(text: &str) -> u64 {
    text.encode_utf16().count() as u64
}

/// `text` as a receiver materializes it once reserved: a buffer of exactly
/// its length, filled from what was received.
fn exact(text: &str) -> CredentialText {
    let received: Vec<u16> = text.encode_utf16().collect();
    CredentialText::collect_exact(received.iter().copied())
}

/// A command as a receiver handles one: its sizes declared first, the
/// command built only after its reservation.
struct Ask {
    sizing: Sizing,
    build: Box<dyn FnOnce() -> Command + Send>,
}

impl Ask {
    fn login(password: &str) -> Ask {
        Ask::login_from(password, ADDRESS)
    }

    fn login_from(password: &str, address: &str) -> Ask {
        let (password, address) = (password.to_owned(), address.to_owned());
        Ask {
            sizing: Sizing::login(units(USERNAME), units(&password), address.len() as u64),
            build: Box::new(move || Command::Login { username: exact(USERNAME), password: exact(&password), address: String::from(address.as_str()) }),
        }
    }

    fn lookup(token: &str) -> Ask {
        let token = token.to_owned();
        Ask { sizing: Sizing::lookup(token.len() as u64), build: Box::new(move || Command::Lookup { token: Zeroizing::new(String::from(token.as_str())) }) }
    }

    fn logout(token: &str) -> Ask {
        let token = token.to_owned();
        Ask { sizing: Sizing::logout(token.len() as u64), build: Box::new(move || Command::Logout { token: Zeroizing::new(String::from(token.as_str())) }) }
    }

    fn invalidate() -> Ask {
        Ask { sizing: Sizing::invalidate(), build: Box::new(|| Command::Invalidate) }
    }

    fn resolve(ticket: Ticket) -> Ask {
        Ask { sizing: Sizing::resolve(), build: Box::new(move || Command::Resolve(ticket)) }
    }

    fn change(session: SessionRef, current: &str, new: &str) -> Ask {
        let (current, new) = (current.to_owned(), new.to_owned());
        Ask {
            sizing: Sizing::change_password(session.id_bytes(), units(&current), units(&new), units(&new)),
            build: Box::new(move || Command::ChangePassword { session, current: exact(&current), new: exact(&new), confirmation: exact(&new) }),
        }
    }

    fn disable(session: SessionRef, current: &str) -> Ask {
        let current = current.to_owned();
        Ask {
            sizing: Sizing::disable(session.id_bytes(), units(USERNAME), units(&current)),
            build: Box::new(move || Command::Disable { session, username: exact(USERNAME), current: exact(&current) }),
        }
    }

    fn enable(password: &str) -> Ask {
        let password = password.to_owned();
        Ask {
            sizing: Sizing::enable(units(USERNAME), units(&password), units(&password)),
            build: Box::new(move || Command::Enable { username: exact(USERNAME), password: exact(&password), confirmation: exact(&password) }),
        }
    }
}

/// Reserves for `ask`, then builds its command.
fn admit(owner: &AuthenticationOwner, ask: Ask) -> (Command, Admitted) {
    let admitted = owner.reserve(&ask.sizing).expect("reserved");
    let command = (ask.build)();
    assert!(command.held_bytes() <= admitted.bytes(), "the materialized inputs fit what was reserved");
    (command, admitted)
}

fn ask(owner: &AuthenticationOwner, ask: Ask) -> Slot {
    let (command, admitted) = admit(owner, ask);
    let (slot, recipient) = Slot::new();
    owner.submit(command, admitted, recipient).unwrap();
    slot
}

fn answer(slot: &Slot) -> Answer {
    slot.wait_until(Instant::now() + Duration::from_secs(60)).expect("answered within a minute")
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What the ledger holds of the three dimensions.
fn in_use(ledger: &Ledger) -> [Need; 3] {
    [Resource::Authentication, Resource::CredentialComputations, Resource::AuthenticationSettlement].map(|r| ledger.in_use(r))
}

/// Retires `owner` and asserts that it settled, released the installation
/// and ended within the deadline.
fn retire_and_release(owner: &AuthenticationOwner, root: &Path) {
    let begun = Instant::now();
    owner.retire(begun + Duration::from_millis(1500), begun + Duration::from_secs(2));
    assert!(owner.join_by(begun + Duration::from_secs(3)), "joined: {:?}", owner.report());
    let (custody, report) = owner.report();
    assert_eq!(custody, Custody::Released);
    assert!(report.unwrap().complete(), "{report:?}");
    let installation = owner.take_released().expect("released to the owner's slot");
    assert!(contended(root), "exclusion is held by the released installation");
    drop(installation);
    wait_for("exclusion ended", || !contended(root));
}

/// A recipient that no longer exists: it hands every answer back.
struct Gone;

impl Recipient for Gone {
    fn receive(self: Box<Self>, answer: Answer) -> Result<(), Answer> {
        Err(answer)
    }
}

fn ask_gone(owner: &AuthenticationOwner, ask: Ask) {
    let (command, admitted) = admit(owner, ask);
    owner.submit(command, admitted, Box::new(Gone)).unwrap();
}

#[test]
fn the_owner_answers_typed_commands_and_hands_rejections_back() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let owner = fx.start(ledger(8, 2), Headroom::default());
    let idle = in_use(owner.ledger());
    assert!(idle[0].bytes >= FIXTURE_CONNECTION_BYTES && idle[0].count == MAINTENANCE_UNITS, "the standing reservation: {idle:?}");
    assert_eq!(idle[2].count, MAINTENANCE_UNITS, "the standing maintenance settlement unit");
    let Reply::Finished(Finished::SessionIssued(issued)) = answer(&ask(&owner, Ask::login(PASSWORD))).reply else { panic!("a session") };
    let token = issued.token.expose().to_owned();
    match answer(&ask(&owner, Ask::lookup(&token))).reply {
        Reply::Session(Some(session)) => assert_eq!(session.operator_username, USERNAME),
        other => panic!("{other:?}"),
    }
    assert!(matches!(answer(&ask(&owner, Ask::login("wrong"))).reply, Reply::Finished(Finished::Refused(Refusal::LoginFailed))));
    assert!(matches!(answer(&ask(&owner, Ask::logout(&token))).reply, Reply::Finished(Finished::LoggedOut(true))));
    assert!(matches!(answer(&ask(&owner, Ask::lookup(&token))).reply, Reply::Session(None)));
    // A password change, disablement and re-enablement by an initiating
    // session, each as one command. Another client address: the failed
    // login above keeps its own key throttled.
    let other = "198.51.100.9";
    let session = |owner: &AuthenticationOwner, password: &str| {
        let issued = match answer(&ask(owner, Ask::login_from(password, other))).reply {
            Reply::Finished(Finished::SessionIssued(issued)) => issued,
            reply => panic!("a session: {reply:?}"),
        };
        let Reply::Session(Some(resolved)) = answer(&ask(owner, Ask::lookup(issued.token.expose()))).reply else { panic!("valid") };
        resolved.session
    };
    let replacement = "an entirely new passphrase";
    let changed = answer(&ask(&owner, Ask::change(session(&owner, PASSWORD), PASSWORD, replacement)));
    assert!(changed.request > 0 && changed.reservation.holds(Resource::Authentication) == Need::default());
    assert!(matches!(changed.reply, Reply::Finished(Finished::PasswordChanged)), "{changed:?}");
    drop(changed);
    assert!(matches!(answer(&ask(&owner, Ask::disable(session(&owner, replacement), replacement))).reply, Reply::Finished(Finished::Disabled)));
    assert!(matches!(answer(&ask(&owner, Ask::enable(PASSWORD))).reply, Reply::Finished(Finished::Enabled)));
    assert!(matches!(answer(&ask(&owner, Ask::login_from(PASSWORD, other))).reply, Reply::Finished(Finished::SessionIssued(_))));
    // A reservation that does not cover the inputs, or made for another
    // kind of command, is refused, everything handed back.
    let token = || Command::Lookup { token: Zeroizing::new("some token".to_owned()) };
    for sizing in [Sizing::lookup(0), Sizing::logout(64)] {
        let admitted = owner.reserve(&sizing).unwrap();
        let (_slot, recipient) = Slot::new();
        let rejected = owner.submit(token(), admitted, recipient).unwrap_err();
        assert_eq!(rejected.rejection, Rejection::Unreserved);
        assert!(matches!(rejected.command, Command::Lookup { .. }));
        assert_eq!(rejected.reservation.holds(Resource::Authentication).count, 1, "the reservation is handed back");
        let _recipient = rejected.recipient;
    }
    // A declared size that cannot even be counted is refused before
    // anything is reserved.
    let unbounded = owner.reserve(&Sizing::login(u64::MAX, 1, 1)).unwrap_err();
    assert_eq!(unbounded, ServiceError::Capacity { resource: Resource::Authentication, never: true });
    // The change, disablement and re-enablement end at an authority no
    // larger than the one established, so no entitlement stayed with the
    // standing (C4-D02): everything is returned.
    assert_eq!(in_use(owner.ledger()), idle, "everything returned once the answers were dropped");
    retire_and_release(&owner, &fx.root);
}

#[test]
fn inputs_are_reserved_before_they_exist() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let owner = fx.start(ledger(4, 1), Headroom::default());
    let idle = in_use(owner.ledger());
    // What a receiver holds: the received units of a long password. Its
    // command does not exist yet; the reservation is made from the sizes.
    let received: Vec<u16> = "p".repeat(50_000).encode_utf16().collect();
    let sizing = Sizing::login(units(USERNAME), received.len() as u64, ADDRESS.len() as u64);
    let (admitted, peak, _) = crate::allocations::measure(|| owner.reserve(&sizing).unwrap());
    assert_eq!(peak, 0, "reservation allocates nothing");
    assert_eq!(admitted.bytes(), sizing.held_bytes().unwrap());
    assert_eq!(owner.ledger().in_use(Resource::Authentication), idle[0].plus(Need::new(1, admitted.bytes())));
    // Materialized after it, at exactly the reserved sizes.
    let (command, allocated, _) = crate::allocations::measure(|| Command::Login {
        username: CredentialText::collect_exact(USERNAME.encode_utf16().collect::<Vec<_>>().into_iter()),
        password: CredentialText::collect_exact(received.iter().copied()),
        address: String::from(ADDRESS),
    });
    eprintln!("OWNER reserved {} bytes; the inputs hold {}; materialization allocated {allocated} at most", admitted.bytes(), command.held_bytes());
    assert_eq!(command.held_bytes(), admitted.bytes(), "the inputs hold exactly what was reserved");
    let slot = ask_with(&owner, command, admitted);
    assert!(matches!(answer(&slot).reply, Reply::Finished(Finished::Refused(Refusal::LoginFailed))));
    // A need that can never fit is refused before anything exists.
    let (refused, peak, _) = crate::allocations::measure(|| owner.reserve(&Sizing::login(1, 1 << 40, 1)).unwrap_err());
    assert_eq!((refused, peak), (ServiceError::Capacity { resource: Resource::Authentication, never: true }, 0));
    assert_eq!(in_use(owner.ledger()), idle);
    retire_and_release(&owner, &fx.root);
}

fn ask_with(owner: &AuthenticationOwner, command: Command, admitted: Admitted) -> Slot {
    let (slot, recipient) = Slot::new();
    owner.submit(command, admitted, recipient).unwrap();
    slot
}

/// R3-F03 at admission: a command whose declared inputs fit the capacity
/// alone but never beside what the owner and its authority keep standing is
/// a resource limit; one refused only because of releasable occupancy is
/// in use, and admitted once it is released.
#[test]
fn admission_is_classified_beside_the_standing() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let owner = fx.start(ledger(2, 1), Headroom::default());
    let idle = in_use(owner.ledger());
    let free = 2 * OPERATION_BYTES - idle[0].bytes;
    // Never beside the standing, though less than the whole capacity.
    let units = free / 2 + 1;
    let alone = owner.ledger().check(Class::Ordinary, &[(Resource::Authentication, Need::new(1, 2 * units))]).unwrap_err();
    assert!(!alone.never, "the increment alone could fit the capacity");
    for sizing in [Sizing::login(0, units, 0), Sizing::lookup(2 * units)] {
        assert_eq!(owner.reserve(&sizing).unwrap_err(), ServiceError::Capacity { resource: Resource::Authentication, never: true });
    }
    // Beside the standing it fits; unrelated occupancy makes it wait.
    let fits = free / 2 - 1024;
    let unrelated = owner.ledger().reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(0, 4096))]).unwrap();
    assert_eq!(owner.reserve(&Sizing::login(0, fits, 0)).unwrap_err(), ServiceError::Capacity { resource: Resource::Authentication, never: false });
    drop(unrelated);
    drop(owner.reserve(&Sizing::login(0, fits, 0)).unwrap());
    assert_eq!(in_use(owner.ledger()), idle);
    retire_and_release(&owner, &fx.root);
}

#[test]
fn short_operations_progress_while_a_computation_runs() {
    let fx = Fixture::new(heavy_hash(1024, 1, 2000, PASSWORD));
    let owner = fx.start(ledger(8, 1), Headroom::default());
    let pending = ask(&owner, Ask::login(PASSWORD));
    wait_for("the login accepted", || owner.stats().accepted == 1);
    let asked = Instant::now();
    assert!(matches!(answer(&ask(&owner, Ask::lookup("absent"))).reply, Reply::Session(None)));
    let lookup_ms = asked.elapsed().as_secs_f64() * 1000.0;
    assert!(pending.try_take().is_none(), "the lookup was answered while the login computed");
    let Reply::Finished(Finished::SessionIssued(_)) = answer(&pending).reply else { panic!("a session") };
    eprintln!("OWNER lookup during computation {lookup_ms:.2} ms; login {:.1} ms", asked.elapsed().as_secs_f64() * 1000.0);
    retire_and_release(&owner, &fx.root);
}

/// The short-operation headroom of the saturation tests: two operations
/// and their bytes, two settlement units.
fn headroom() -> Headroom {
    Headroom { operations: Need::new(2, 2 * 1024 * 1024), settlement: Need::new(2, 2 * 4096) }
}

#[test]
fn credential_saturation_is_refused_at_reservation_keeping_short_operation_headroom() {
    let fx = Fixture::new(heavy_hash(1024, 1, 500, PASSWORD));
    let owner = fx.start(ledger(8, 1), headroom());
    let idle = in_use(owner.ledger());
    // Bytes: credential work that would leave less than the headroom's
    // bytes free is refused while the same bytes for a short operation are
    // not. With only the standing held, nothing releasable could ever make
    // room for it: a resource limit (R3-F03), not contention.
    let free = 8 * OPERATION_BYTES - idle[0].bytes;
    let large = free - headroom().operations.bytes + 2;
    let refused = owner.reserve(&Sizing::login(0, large / 2, 0)).unwrap_err();
    assert_eq!(refused, ServiceError::Capacity { resource: Resource::Authentication, never: true });
    drop(owner.reserve(&Sizing::lookup(large)).unwrap());
    // Counts: six logins are admitted; the seventh is refused at its
    // reservation, before any input exists, with two units still free.
    let accepted: Vec<Slot> = (0..6).map(|_| ask(&owner, Ask::login(PASSWORD))).collect();
    wait_for("six logins accepted", || owner.stats().accepted == 6);
    let seventh = owner.reserve(&Ask::login(PASSWORD).sizing).unwrap_err();
    assert_eq!(seventh, ServiceError::Capacity { resource: Resource::Authentication, never: false });
    assert_eq!(owner.ledger().in_use(Resource::Authentication).count, 6 + MAINTENANCE_UNITS, "the refusal took nothing");
    // Lookups, logouts and an invalidation progress meanwhile, each from
    // the kept headroom; the first lookup's due session cleanup uses the
    // standing maintenance reservation, never the lookup's.
    let mut lookups = Vec::new();
    for _ in 0..5 {
        let asked = Instant::now();
        let answered = answer(&ask(&owner, Ask::lookup("absent")));
        assert!(matches!(answered.reply, Reply::Session(None)), "{answered:?}");
        assert_eq!(answered.result.holds(Resource::Authentication).count, 1, "the lookup's reservation travels with its result");
        lookups.push(asked.elapsed().as_secs_f64() * 1000.0);
    }
    assert!(matches!(answer(&ask(&owner, Ask::logout("absent"))).reply, Reply::Finished(Finished::LoggedOut(false))));
    // Every accepted login completes, one computation at a time, without
    // fresh admission; each result holds its operation's reservations
    // until it is dropped.
    let started = Instant::now();
    let answers: Vec<Answer> = accepted.iter().map(answer).collect();
    for answered in &answers {
        assert!(matches!(answered.reply, Reply::Finished(Finished::SessionIssued(_))));
        assert_eq!(answered.result.holds(Resource::AuthenticationSettlement).count, 1);
    }
    assert_eq!(owner.ledger().in_use(Resource::AuthenticationSettlement).count, 6 + MAINTENANCE_UNITS, "held until received");
    drop(answers);
    eprintln!("OWNER saturation lookups {lookups:.2?} ms; six logins completed {:?} after; {:?}", started.elapsed(), owner.stats());
    assert_eq!(in_use(owner.ledger()), idle, "released once the results were dropped");
    retire_and_release(&owner, &fx.root);
}

#[test]
fn protected_settlement_and_cleanup_progress_while_ordinary_capacity_is_exhausted() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    // Eight operation units and the maintenance unit, one kept for
    // settlement: seven ordinary units free once established.
    let owner = fx.start(protected_ledger(8, 1, 1), headroom());
    // An uncertain invalidation (its commit reported unconfirmed; it
    // applied), its ticket held.
    owner.on_thread(Box::new(|| storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1)));
    let Reply::Finished(Finished::Uncertain(ticket)) = answer(&ask(&owner, Ask::invalidate())).reply else { panic!("uncertain") };
    // Every ordinary unit taken: short reservations held unsubmitted.
    let mut held = Vec::new();
    while let Ok(admitted) = owner.reserve(&Sizing::lookup(8)) {
        held.push(admitted);
    }
    assert_eq!(held.len(), 7);
    assert!(owner.reserve(&Ask::login(PASSWORD).sizing).is_err(), "no credential work");
    // The resolution is protected settlement: it reserves and completes.
    let resolved = answer(&ask(&owner, Ask::resolve(ticket)));
    assert!(matches!(resolved.reply, Reply::Resolved(Resolved::Applied(Finished::Invalidated))), "{resolved:?}");
    assert_eq!(resolved.result.holds(Resource::AuthenticationSettlement).count, 1, "the reconciled outcome's settlement travels with it");
    drop(resolved);
    // With exactly one unit free, a lookup that takes it completes: the
    // due cleanup uses the standing maintenance reservation, never the
    // lookup's own.
    let last = held.pop().unwrap();
    drop(last);
    let looked = answer(&ask(&owner, Ask::lookup("absent")));
    assert!(matches!(looked.reply, Reply::Session(None)), "{looked:?}");
    drop((looked, held));
    retire_and_release(&owner, &fx.root);
}

/// The ISO text of `ms` as sessions store it.
fn iso(ms: i64) -> String {
    super::super::service::iso_timestamp(ms).unwrap()
}

/// R3-F04 on the owner: with every ordinary unit taken, credential
/// computations saturated, an uncertain logout awaiting reconciliation and
/// consequential results retained, the owner's own driving removes the
/// expired sessions within the standing maintenance reservation; then
/// protected resolution, lookup and logout progress, and the computations
/// complete.
#[test]
fn due_cleanup_removes_expired_sessions_while_ordinary_capacity_is_exhausted() {
    const HOUR: i64 = 60 * 60 * 1000;
    let fx = Fixture::new(writer_hash(PASSWORD));
    let offset = Arc::new(AtomicI64::new(0));
    let shift = Arc::clone(&offset);
    let shifted: Clock = Arc::new(move || clock()() + shift.load(Ordering::SeqCst));
    let now = |offset: &AtomicI64| clock()() + offset.load(Ordering::SeqCst);
    let owner = AuthenticationOwner::start(fx.installation(), program(), allowances(protected_ledger(8, 1, 1), headroom()), shifted, Settings::default())
        .map_err(|(_, error)| error)
        .unwrap();
    let idle = in_use(owner.ledger());
    assert_eq!((idle[0].count, idle[2].count), (MAINTENANCE_UNITS, MAINTENANCE_UNITS), "{idle:?}");
    let token = |answered: &Answer| match &answered.reply {
        Reply::Finished(Finished::SessionIssued(issued)) => issued.token.expose().to_owned(),
        other => panic!("a session: {other:?}"),
    };
    // Two sessions now (24-hour lifetime), two more twenty hours later.
    let a = token(&answer(&ask(&owner, Ask::login_from(PASSWORD, "198.51.100.11"))));
    let b = token(&answer(&ask(&owner, Ask::login_from(PASSWORD, "198.51.100.12"))));
    offset.store(20 * HOUR, Ordering::SeqCst);
    let c = token(&answer(&ask(&owner, Ask::login_from(PASSWORD, "198.51.100.13"))));
    // A consequential result retained, unreceived, with its reservations.
    let retained = answer(&ask(&owner, Ask::login_from(PASSWORD, "198.51.100.14")));
    let _ = token(&retained);
    assert_eq!(fx.sessions(), 4);
    // Credential computation saturated: its one unit is taken (as by a
    // computation of other work), so two accepted logins wait for it, in
    // flight, driven by the owner without children of their own (other
    // tests count this process's children).
    let computation = owner.ledger().reserve(Class::Ordinary, &[(Resource::CredentialComputations, Need::new(1, 1))]).unwrap();
    let computing: Vec<Slot> = ["198.51.100.21", "198.51.100.22"].iter().map(|from| ask(&owner, Ask::login_from(PASSWORD, from))).collect();
    wait_for("two logins in flight", || owner.stats().accepted >= 6);
    // An uncertain logout of `b` awaiting reconciliation (its commit
    // reported unconfirmed; it applied), its ticket held.
    owner.on_thread(Box::new(|| storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1)));
    let Reply::Finished(Finished::Uncertain(ticket)) = answer(&ask(&owner, Ask::logout(&b))).reply else { panic!("uncertain") };
    // Every ordinary unit taken.
    let mut held = Vec::new();
    while let Ok(admitted) = owner.reserve(&Sizing::lookup(64)) {
        held.push(admitted);
    }
    assert!(matches!(owner.reserve(&Sizing::lookup(64)), Err(ServiceError::Capacity { never: false, .. })));
    assert!(owner.reserve(&Ask::login(PASSWORD).sizing).is_err(), "no credential work");
    let saturated = in_use(owner.ledger());
    let before = owner.stats();
    // Twenty-five hours on, `a` has expired: the sweep is due.
    offset.store(25 * HOUR, Ordering::SeqCst);
    wait_for("the owner's own sweep", || owner.stats().sweeps > before.sweeps);
    let cutoff = iso(now(&offset));
    let conn = rusqlite::Connection::open(fx.database()).unwrap();
    let expired: i64 = conn.query_row("SELECT count(*) FROM sessions WHERE expires_at <= ?1", [&cutoff], |row| row.get(0)).unwrap();
    assert_eq!(expired, 0, "every expired session actually removed");
    assert!(owner.stats().swept_rows > before.swept_rows, "{:?}", owner.stats());
    assert!(owner.stats().accepted == before.accepted, "the sweep needed no command");
    assert_eq!(in_use(owner.ledger())[0].count, saturated[0].count, "no fresh Authentication admission");
    assert!(owner.reserve(&Sizing::lookup(64)).is_err(), "ordinary capacity still exhausted");
    // Protected control: the ticket's outcome, reconciled before the sweep,
    // is delivered once with its settlement.
    let resolved = answer(&ask(&owner, Ask::resolve(ticket)));
    assert!(matches!(resolved.reply, Reply::Resolved(Resolved::Applied(Finished::LoggedOut(true)))), "{resolved:?}");
    drop(resolved);
    // Independent lookups and logout, each from a released unit.
    drop(held.pop());
    assert!(matches!(answer(&ask(&owner, Ask::lookup(&c))).reply, Reply::Session(Some(_))));
    drop(held.pop());
    assert!(matches!(answer(&ask(&owner, Ask::lookup(&a))).reply, Reply::Session(None)));
    drop(held.pop());
    assert!(matches!(answer(&ask(&owner, Ask::logout(&c))).reply, Reply::Finished(Finished::LoggedOut(true))));
    // Once the computation capacity is free, the waiting logins compute
    // and complete without fresh Authentication admission.
    assert!(computing.iter().all(|slot| slot.try_take().is_none()), "still waiting for computation");
    drop(computation);
    for slot in &computing {
        assert!(matches!(answer(slot).reply, Reply::Finished(Finished::SessionIssued(_))));
    }
    drop((held, retained));
    assert_eq!(in_use(owner.ledger()), idle, "everything but the standing returned");
    eprintln!("OWNER due cleanup under saturation: {:?}", owner.stats());
    retire_and_release(&owner, &fx.root);
}

#[test]
fn consequential_results_keep_their_reservations_until_received_or_disposed() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let owner = fx.start(ledger(8, 2), Headroom::default());
    let idle = in_use(owner.ledger());
    // An issued session's token is held with its operation's reservations.
    let issued = answer(&ask(&owner, Ask::login(PASSWORD)));
    let Reply::Finished(Finished::SessionIssued(session)) = &issued.reply else { panic!("issued") };
    let token = session.token.expose().to_owned();
    assert_eq!(issued.result.holds(Resource::Authentication).count, 1);
    assert_eq!(issued.result.holds(Resource::AuthenticationSettlement).count, 1);
    assert_eq!(in_use(owner.ledger())[2].count, 1 + MAINTENANCE_UNITS, "nothing released before the answer is dropped");
    drop(issued);
    assert_eq!(in_use(owner.ledger()), idle);
    // A reconciled issuance: its outcome is delivered once, with its
    // settlement reservation.
    owner.on_thread(Box::new(|| storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1)));
    let Reply::Finished(Finished::Uncertain(ticket)) = answer(&ask(&owner, Ask::login_from(PASSWORD, "203.0.113.5"))).reply else {
        panic!("uncertain")
    };
    assert_eq!(in_use(owner.ledger())[2].count, 1 + MAINTENANCE_UNITS, "the uncertain mutation keeps its settlement");
    let resolved = answer(&ask(&owner, Ask::resolve(ticket)));
    let Reply::Resolved(Resolved::Applied(Finished::SessionIssued(reconciled))) = &resolved.reply else { panic!("{resolved:?}") };
    assert_eq!(resolved.result.holds(Resource::AuthenticationSettlement).count, 1);
    let Reply::Session(Some(_)) = answer(&ask(&owner, Ask::lookup(reconciled.token.expose()))).reply else { panic!("valid") };
    drop(resolved);
    // Receivers that no longer exist: each answer is disposed of
    // explicitly. A committed session stays committed; a returned ticket's
    // mutation is reconciled without an outcome kept; only then is the
    // capacity returned.
    let before = fx.sessions();
    ask_gone(&owner, Ask::login_from(PASSWORD, "203.0.113.6"));
    wait_for("the issuance disposed of", || owner.stats().unreceived == 1);
    assert_eq!(fx.sessions(), before + 1, "the committed session is not reversed");
    ask_gone(&owner, Ask::lookup(&token));
    // Armed only once the lookup's own commit is behind it.
    wait_for("the lookup disposed of", || owner.stats().unreceived == 2);
    owner.on_thread(Box::new(|| storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1)));
    ask_gone(&owner, Ask::invalidate());
    wait_for("three disposed of", || owner.stats().unreceived == 3);
    assert_eq!(in_use(owner.ledger())[2].count, 1 + MAINTENANCE_UNITS, "the abandoned ticket's mutation keeps its settlement until reconciled");
    assert!(matches!(answer(&ask(&owner, Ask::lookup(&token))).reply, Reply::Session(None)), "reconciled: invalidated");
    assert_eq!(in_use(owner.ledger()), idle, "no outcome kept for an abandoned ticket");
    // Nothing is left for retirement to discard.
    let begun = Instant::now();
    owner.retire(begun + Duration::from_millis(500), begun + Duration::from_secs(1));
    assert!(owner.join_by(begun + Duration::from_secs(2)));
    let report = owner.report().1.unwrap();
    assert!(report.complete() && report.undelivered == 0, "{report:?}");
    drop(owner.take_released());
}

#[test]
fn retirement_interrupts_accepted_work_and_settles_within_the_deadline() {
    let fx = Fixture::new(heavy_hash(1024, 1, 2000, PASSWORD));
    let owner = fx.start(ledger(8, 2), Headroom::default());
    let idle = in_use(owner.ledger());
    let first = ask(&owner, Ask::login(PASSWORD));
    let second = ask(&owner, Ask::login(PASSWORD));
    wait_for("both accepted", || owner.stats().accepted == 2);
    std::thread::sleep(Duration::from_millis(20));
    let begun = Instant::now();
    owner.retire(begun + Duration::from_millis(750), begun + Duration::from_secs(1));
    for slot in [&first, &second] {
        assert!(matches!(answer(slot).reply, Reply::Interrupted));
    }
    let interrupted = begun.elapsed();
    // Ordinary work is refused at once: as retired while the owner still
    // serves, or as ended once it has left serving for settlement, which it
    // may already have done with no ticket outstanding (`submit_with`).
    let (command, admitted) = admit(&owner, Ask::lookup("absent"));
    let (_slot, recipient) = Slot::new();
    let rejection = owner.submit(command, admitted, recipient).unwrap_err().rejection;
    assert!(matches!(rejection, Rejection::Retired | Rejection::Ended), "{rejection:?}");
    assert!(owner.join_by(begun + Duration::from_secs(1)));
    let released = begun.elapsed();
    let (custody, report) = owner.report();
    assert_eq!(custody, Custody::Released);
    assert!(report.unwrap().complete());
    eprintln!("OWNER retirement: interrupted {interrupted:?}, settled and released {released:?}; {report:?}");
    let left = in_use(owner.ledger());
    assert!(left[1] == Need::default() && left[2] == Need::default() && left[0].count == 0 && left[0].bytes < idle[0].bytes, "{left:?}");
    drop(owner.take_released());
}

/// Resident set of this process's children whose command line is the
/// computation mode or test entry, in KiB, and how many there are.
fn children_rss() -> (u64, usize) {
    let mut total = 0;
    let mut count = 0;
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return (0, 0) };
    for task in tasks.flatten() {
        let children = std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
        for pid in children.split_whitespace().filter_map(|p| p.parse::<libc::pid_t>().ok()) {
            let executed = std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|line| line.split(|b| *b == 0).any(|a| a == super::super::COMPUTE_FLAG.as_bytes() || a.ends_with(b"child_entry")));
            if executed && let Some(kib) = status_kib(pid, "VmRSS:") {
                total += kib;
                count += 1;
            }
        }
    }
    (total, count)
}

/// An uncertain invalidation whose outcome a later reconciliation can
/// establish: its commit is reported unconfirmed, and it applied.
fn uncertain_invalidation(owner: &AuthenticationOwner) -> Ticket {
    owner.on_thread(Box::new(|| storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1)));
    let Reply::Finished(Finished::Uncertain(ticket)) = answer(&ask(owner, Ask::invalidate())).reply else { panic!("uncertain") };
    assert_eq!(ticket.kind(), MutationKind::Invalidation);
    ticket
}

#[test]
fn retirement_kills_running_children_before_processing_a_command_that_waits_for_a_lock() {
    let fx = Fixture::new(heavy_hash(1024, 1, 8000, PASSWORD));
    let owner = fx.start(ledger(8, 2), Headroom::default());
    let login = ask(&owner, Ask::login(PASSWORD));
    wait_for("the computation running", || children_rss().1 == 1);
    // Created after the login's admission, so nothing has reconciled it: its
    // resolution reads the database.
    let ticket = uncertain_invalidation(&owner);
    // Another connection holds the database: the resolution below waits
    // for its lock until the drain ends.
    let lock = fx.lock();
    let begun = Instant::now();
    let drain = begun + Duration::from_millis(1200);
    owner.retire(drain, begun + Duration::from_millis(1500));
    let resolution = ask(&owner, Ask::resolve(ticket));
    assert!(matches!(answer(&login).reply, Reply::Interrupted));
    wait_for("the child killed and reaped", || children_rss().1 == 0);
    let reaped = begun.elapsed();
    std::thread::sleep(Duration::from_millis(100));
    assert!(resolution.try_take().is_none(), "the resolution still waits for the lock");
    drop(lock);
    let resolved = answer(&resolution);
    let answered = begun.elapsed();
    eprintln!("OWNER kill before blocked processing: child reaped after {reaped:?}; locked resolution answered after {answered:?}: {:?}", resolved.reply);
    assert!(reaped < Duration::from_millis(500) && answered > reaped, "{reaped:?} {answered:?}");
    assert!(matches!(resolved.reply, Reply::Resolved(Resolved::Applied(Finished::Invalidated))), "{resolved:?}");
    drop(resolved);
    assert!(owner.join_by(begun + Duration::from_secs(3)), "{:?}", owner.report());
    drop(owner.take_released());
}

#[test]
fn reconciliation_meeting_a_lock_retains_custody_that_its_handle_settles_later() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let owner = fx.start(ledger(8, 2), Headroom::default());
    let _ticket = uncertain_invalidation(&owner);
    let lock = fx.lock();
    let begun = Instant::now();
    owner.retire(begun + Duration::from_millis(300), begun + Duration::from_millis(500));
    assert!(!owner.join_by(begun + Duration::from_millis(900)), "not released while the lock prevents reconciliation");
    let settled = begun.elapsed();
    let (custody, report) = owner.report();
    eprintln!("OWNER locked settlement: retained after {settled:?}: {report:?}");
    assert_eq!(custody, Custody::Retained);
    assert_eq!(report.unwrap().unresolved, 1, "{report:?}");
    assert!(contended(&fx.root), "custody keeps the installation exclusion");
    drop(lock);
    let again = Instant::now();
    owner.resettle(again + Duration::from_secs(2));
    assert!(owner.join_by(again + Duration::from_secs(3)), "{:?}", owner.report());
    let installation = owner.take_released().unwrap();
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })), "closure confirmed: standing is established");
    drop(installation);
    wait_for("exclusion ended", || !contended(&fx.root));
}

#[test]
fn unsettled_custody_is_retained_never_dropped_and_released_once_settled() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let owner = fx.start(ledger(8, 2), Headroom::default());
    assert!(matches!(answer(&ask(&owner, Ask::lookup("absent"))).reply, Reply::Session(None)));
    let ticket = uncertain_invalidation(&owner);
    // Another writer leaves a state matching neither outcome.
    let shift = |by: i64| {
        let conn = rusqlite::Connection::open(fx.database()).unwrap();
        conn.execute("UPDATE authority SET generation = generation + ?1", [by]).unwrap();
    };
    shift(5);
    let Reply::Resolved(Resolved::Unresolved(ticket)) = answer(&ask(&owner, Ask::resolve(ticket))).reply else { panic!("unresolved") };
    let begun = Instant::now();
    owner.retire(begun + Duration::from_millis(400), begun + Duration::from_millis(500));
    assert!(!owner.join_by(begun + Duration::from_millis(900)), "not joined while custody is unsettled");
    // A join that timed out does not establish that the transition to
    // retained custody has completed: under load it may still be settling.
    wait_for("custody retained", || owner.report().0 == Custody::Retained);
    let (custody, report) = owner.report();
    assert_eq!(custody, Custody::Retained);
    assert_eq!(report.unwrap().unresolved, 1, "{report:?}");
    assert!(contended(&fx.root), "the retained authority keeps the installation exclusion");
    assert!(owner.take_released().is_none());
    // The ticket is handed back by a refusal; nothing is lost.
    let (command, admitted) = admit(&owner, Ask::resolve(ticket));
    let (_slot, recipient) = Slot::new();
    let rejected = owner.submit(command, admitted, recipient).unwrap_err();
    assert_eq!(rejected.rejection, Rejection::Ended);
    assert!(matches!(rejected.command, Command::Resolve(_)));
    // Once the state is the mutation's own again, a later settlement
    // establishes it and releases.
    shift(-5);
    let again = Instant::now();
    owner.resettle(again + Duration::from_secs(2));
    assert!(owner.join_by(again + Duration::from_secs(3)), "{:?}", owner.report());
    assert_eq!(owner.report().0, Custody::Released);
    let installation = owner.take_released().unwrap();
    drop(installation);
    wait_for("exclusion ended", || !contended(&fx.root));
}

/// A continuation that reserves its command through the session's
/// submitter from the command's sizes, builds it, waits for the owner and
/// records the reply.
struct Authenticate {
    submitter: super::Submitter,
    ask: Option<Ask>,
    /// Reserves for no input bytes, so the owner refuses it.
    undersized: bool,
    record: Arc<Mutex<Vec<String>>>,
}

fn describe(answer: &Answer) -> String {
    match &answer.reply {
        Reply::Finished(Finished::SessionIssued(_)) => format!("issued, result units {}", answer.result.holds(Resource::Authentication).count),
        Reply::Session(session) => format!("session:{}", session.is_some()),
        Reply::Interrupted => "interrupted".to_owned(),
        Reply::Resolved(Resolved::Failed(error, ticket)) => format!("resolution failed: {error} ({:?})", ticket.kind()),
        Reply::Resolved(Resolved::Applied(finished)) => format!("resolved: {finished:?}"),
        Reply::Failed(error) => format!("failed: {error}"),
        other => format!("{other:?}"),
    }
}

impl Continuation for Authenticate {
    fn kind(&self) -> &'static str {
        "authentication-test"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, _execution: &Execution<'_>, completion: Resumed) -> Next {
        match completion {
            Resumed::Started => {
                let ask = self.ask.take().expect("a command");
                let sizing = if self.undersized { Sizing::lookup(0) } else { ask.sizing };
                match self.submitter.reserve(&sizing) {
                    Ok(reservation) => {
                        let command = (ask.build)();
                        Next::Await(self, Wait::Authenticate { command, reservation })
                    }
                    Err(error) => {
                        self.record.lock().unwrap().push(format!("busy {error}"));
                        Next::Done(Ok(()))
                    }
                }
            }
            Resumed::Authenticated(Authenticated::Answered(answer)) => {
                self.record.lock().unwrap().push(describe(&answer));
                Next::Done(Ok(()))
            }
            Resumed::Authenticated(Authenticated::Refused { rejection, command, reservation }) => {
                let handed = reservation.holds(Resource::Authentication).count;
                self.record.lock().unwrap().push(format!("refused {rejection:?} {command:?} units {handed}"));
                Next::Done(Ok(()))
            }
            other => {
                self.record.lock().unwrap().push(format!("other {other:?}"));
                Next::Done(Err("unexpected completion".to_owned()))
            }
        }
    }
}

fn engine() -> Engine {
    let mut all = Capacities::provisional(16, 1, 1024, 1, 0);
    for (resource, capacity) in capacities(8, 2) {
        all = all.with(resource, capacity);
    }
    Engine::with_capacities(crate::jobs::Limits::QUALIFICATION, Arc::new(Instant::now), all).unwrap()
}

fn start_over(fx: &Fixture, engine: &Engine) -> AuthenticationOwner {
    AuthenticationOwner::start(fx.installation(), program(), allowances(engine.ledger(), Headroom::default()), clock(), Settings::default())
        .map_err(|(_, error)| error)
        .unwrap()
}

#[test]
fn continuations_wait_for_the_owner_and_it_retires_with_the_session() {
    let fx = Fixture::new(heavy_hash(1024, 1, 2000, PASSWORD));
    let engine = engine();
    let owner = start_over(&fx, &engine);
    engine.install_authentication(&owner).unwrap();
    assert!(engine.install_authentication(&owner).is_err(), "one owner per session");
    let record = Arc::new(Mutex::new(Vec::new()));
    let submit_as = |submission: u64, ask: Ask, undersized: bool| {
        let step = Authenticate { submitter: owner.submitter(), ask: Some(ask), undersized, record: Arc::clone(&record) };
        engine.submit(submission, "project", Work::Continuation(Box::new(step))).unwrap();
    };
    let submit = |submission: u64, ask: Ask| submit_as(submission, ask, false);
    submit(1, Ask::lookup("absent"));
    submit(2, Ask::login(PASSWORD));
    submit_as(3, Ask::lookup("absent"), true);
    wait_for("three answered", || record.lock().unwrap().len() == 3);
    {
        let mut seen = record.lock().unwrap().clone();
        seen.sort();
        assert_eq!(seen, ["issued, result units 1", "refused Unreserved Command { kind: \"lookup\", .. } units 1", "session:false"]);
    }
    // A login in flight when the session retires is interrupted, answered,
    // and the authority settles and is released by the session's deadline.
    submit(4, Ask::login(PASSWORD));
    wait_for("the second login accepted", || owner.stats().accepted == 2);
    let begun = Instant::now();
    let retired = engine.join_by(begun + Duration::from_secs(2));
    let elapsed = begun.elapsed();
    let authentication = retired.authentication.expect("the session's owner");
    eprintln!("OWNER session retirement {elapsed:?}: {authentication:?}; workers joined {}", retired.workers_joined);
    assert!(authentication.released && authentication.custody == Custody::Released, "{authentication:?}");
    assert!(authentication.report.is_some_and(|report| report.complete()));
    assert_eq!(record.lock().unwrap().last().map(String::as_str), Some("interrupted"));
    assert!(retired.complete(), "{retired:?}");
    // The handle, never the session, joins and takes the installation.
    assert!(owner.join_by(Instant::now() + Duration::from_secs(1)));
    drop(owner.take_released());
}

#[test]
fn custody_survives_installation_rejection_and_the_sessions_destruction() {
    let fx = Fixture::new(heavy_hash(1024, 1, 4000, PASSWORD));
    // A session already retiring refuses the installation; the owner stays
    // with its holder, fully usable.
    let retiring = engine();
    let owner = start_over(&fx, &retiring);
    let _summary = retiring.retire();
    assert!(retiring.install_authentication(&owner).is_err(), "refused while retiring");
    assert!(engine().install_authentication(&owner).is_err(), "refused for another ledger");
    assert!(matches!(answer(&ask(&owner, Ask::lookup("absent"))).reply, Reply::Session(None)));
    retire_and_release(&owner, &fx.root);
    drop(owner);
    // A session destroyed with a login in flight: its retirement reaches
    // the owner, and the holder's handle settles and releases.
    let session = engine();
    let owner = start_over(&fx, &session);
    session.install_authentication(&owner).unwrap();
    let record = Arc::new(Mutex::new(Vec::new()));
    let step = Authenticate { submitter: owner.submitter(), ask: Some(Ask::login(PASSWORD)), undersized: false, record: Arc::clone(&record) };
    session.submit(1, "project", Work::Continuation(Box::new(step))).unwrap();
    wait_for("the login accepted", || owner.stats().accepted == 1);
    drop(session);
    assert!(owner.join_by(Instant::now() + Duration::from_secs(10)), "settled after the session's destruction: {:?}", owner.report());
    let stats = owner.stats();
    eprintln!("OWNER after session destruction: {stats:?}; {:?}", owner.report());
    assert_eq!(stats.delivered + stats.unreceived, stats.accepted, "every accepted command answered or disposed of");
    let installation = owner.take_released().expect("released to the holder");
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })));
    drop(installation);
    wait_for("exclusion ended", || !contended(&fx.root));
}

#[test]
fn an_incomplete_session_retirement_leaves_an_accessible_settlement_capability() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let session = engine();
    let owner = start_over(&fx, &session);
    session.install_authentication(&owner).unwrap();
    let ticket = uncertain_invalidation(&owner);
    let shift = |by: i64| {
        let conn = rusqlite::Connection::open(fx.database()).unwrap();
        conn.execute("UPDATE authority SET generation = generation + ?1", [by]).unwrap();
    };
    shift(3);
    let Reply::Resolved(Resolved::Unresolved(_ticket)) = answer(&ask(&owner, Ask::resolve(ticket))).reply else { panic!("unresolved") };
    let retired = session.join_by(Instant::now() + Duration::from_millis(500));
    let authentication = retired.authentication.expect("the session's owner");
    assert!(!authentication.released && authentication.custody == Custody::Retained, "{authentication:?}");
    assert!(!retired.complete());
    drop(session);
    // The session is gone; the handle still settles.
    assert_eq!(owner.report().0, Custody::Retained);
    shift(-3);
    owner.resettle(Instant::now() + Duration::from_secs(2));
    assert!(owner.join_by(Instant::now() + Duration::from_secs(3)), "{:?}", owner.report());
    let installation = owner.take_released().unwrap();
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })), "checked closure: standing established");
    drop(installation);
    wait_for("exclusion ended", || !contended(&fx.root));
}

fn begin_execution(fx: &Fixture, construct: impl FnOnce() -> std::io::Result<Engine>) -> Result<(), crate::lifecycle::Failure> {
    begin_holding(fx, construct, crate::lifecycle::Database::Absent)
}

fn begin_holding(
    fx: &Fixture,
    construct: impl FnOnce() -> std::io::Result<Engine>,
    database: crate::lifecycle::Database,
) -> Result<(), crate::lifecycle::Failure> {
    crate::lifecycle::start(
        || Ok(fx.installation()), construct, program(),
        |ledger| allowances(ledger, Headroom::default()), clock(), Settings::default(), database,
    )
}

/// The process has one execution root: tests that use it take turns.
fn exclusive_root() -> std::sync::MutexGuard<'static, ()> {
    crate::lifecycle::exclusive()
}

fn boundaries(retirement: crate::jobs::Retirement) -> (Instant, Instant) {
    (retirement.drain, retirement.deadline)
}

fn finish_execution(fx: &Fixture, deadline: Instant) {
    use crate::lifecycle as life;
    wait_for("checked settlement", || {
        let report = life::retire(deadline).unwrap();
        assert_eq!(report.retirement.deadline, deadline);
        assert!(!report.expired, "{report:?}");
        report.eligible
    });
    let installation = life::release().unwrap();
    assert!(contended(&fx.root), "transfer keeps exclusion");
    drop(installation);
    wait_for("checked release", || !contended(&fx.root));
    assert!(life::release().is_none());
}

/// Release waits for the application database's confirmed closure: a
/// settled root whose database is open or whose closure was not confirmed
/// keeps the installation owned, and an unconfirmed closure is final.
#[test]
fn release_requires_the_application_database_closure_confirmed() {
    use crate::lifecycle::{self as life, Database};
    let _root = exclusive_root();
    let fx = Fixture::new(heavy_hash(1024, 1, 1, PASSWORD));
    let failing = || Err(std::io::Error::other("construction"));

    assert!(begin_holding(&fx, failing, Database::Open).is_err());
    let deadline = Instant::now() + Duration::from_secs(3);
    wait_for("settled but for the database", || {
        let report = life::retire(deadline).unwrap();
        report.engine_ended && report.unsettled.is_none()
    });
    let report = life::retire(deadline).unwrap();
    assert!(report.database == Database::Open && !report.eligible && !report.unreleasable(), "{report:?}");
    assert!(life::release().is_none() && contended(&fx.root));
    assert_eq!(life::database_closed(false), Some(Database::Unconfirmed));
    assert_eq!(life::database_closed(true), Some(Database::Unconfirmed), "an unconfirmed closure is final");
    let report = life::retire(deadline).unwrap();
    assert!(report.unreleasable() && !report.eligible, "{report:?}");
    assert!(life::release().is_none() && contended(&fx.root));
    // The process's exit, which a test cannot take, is what ends it.
    drop(life::discard().unwrap());
    wait_for("exclusion ended with the root", || !contended(&fx.root));

    assert!(begin_holding(&fx, failing, Database::Open).is_err());
    assert_eq!(life::database_closed(true), Some(Database::Closed));
    finish_execution(&fx, Instant::now() + Duration::from_secs(3));
}

#[test]
fn enclosing_execution_keeps_custody_across_failure_interruption_and_resettlement() {
    use crate::lifecycle::{self as life, Failure};
    let _root = exclusive_root();
    let fx = Fixture::new(heavy_hash(1024, 1, 1, PASSWORD));
    let deadline = || Instant::now() + Duration::from_secs(3);
    eprintln!("LIFECYCLE standing {} core {} interruption {} owner {}", life::STANDING,
        size_of::<super::Core>(), size_of::<Interruption>(), size_of::<AuthenticationOwner>());

    assert!(matches!(begin_execution(&fx, || Err(std::io::Error::other("construction"))), Err(Failure::Engine(_))));
    assert!(contended(&fx.root) && life::release().is_none());
    finish_execution(&fx, deadline());

    let failed = begin_execution(&fx, || {
        Engine::with_capacities(crate::jobs::Limits::QUALIFICATION, Arc::new(Instant::now), Capacities::provisional(16, 1, 1024, 1, 0))
    });
    assert!(matches!(failed, Err(Failure::Authentication(ServiceError::Capacity { .. }))));
    assert!(contended(&fx.root) && life::release().is_none());
    finish_execution(&fx, deadline());

    // A connection whose checked closure failed remains with the
    // installation even if the next construction step fails.
    let failed = life::start(|| {
        let installation = fx.installation();
        let store = installation.open().unwrap();
        storage_fault::arm(storage_fault::Fault::CloseFails);
        assert_eq!(store.close(), Err(AuthError::Busy));
        Ok(installation)
    }, || Err(std::io::Error::other("construction")), program(),
        |ledger| allowances(ledger, Headroom::default()), clock(), Settings::default(), life::Database::Absent);
    assert!(matches!(failed, Err(Failure::Engine(_))));
    let end = deadline();
    storage_fault::arm(storage_fault::Fault::CloseFails);
    let report = life::retire(end).unwrap();
    assert!(report.unsettled == Some(AuthError::Busy) && !report.eligible && life::release().is_none());
    assert!(contended(&fx.root));
    finish_execution(&fx, end);

    let lock = fx.lock();
    begin_execution(&fx, || Ok(engine())).unwrap();
    wait_for("SQLite already waiting", || life::inspect(|owner| owner.core.interruption.waiting.load(Ordering::Acquire)));
    assert!(!life::ready().unwrap());
    let at = Instant::now();
    let end = at + Duration::from_millis(600);
    let control = life::retire(end).unwrap();
    assert_eq!(control.authentication.unwrap().0, Custody::Opening);
    assert!(control.opening.is_none() && !control.eligible && contended(&fx.root));
    let drain = control.retirement.drain;
    assert!(drain > at && drain < end);
    assert_eq!(life::inspect(|owner| owner.core.interruption.deadline()), Some(drain));
    wait_for("opening refused under the original lock", || {
        let report = life::retire(deadline()).unwrap();
        assert_eq!((report.retirement.drain, report.retirement.deadline), (drain, end));
        assert!(!report.expired, "{report:?}");
        report.eligible
    });
    assert!(Instant::now() >= drain);
    assert!(matches!(life::ready(), Err(Failure::Authentication(ServiceError::Storage(AuthError::Busy)))));
    eprintln!("LIFECYCLE live opening {:?} drain {:?}", at.elapsed(), drain - at);
    assert!(contended(&fx.root));
    drop(lock);
    finish_execution(&fx, end);

    begin_execution(&fx, || Ok(engine())).unwrap();
    wait_for("installed", || life::ready().unwrap());
    let ledger = life::inspect(|owner| Arc::clone(owner.ledger()));
    life::inspect(|owner| ask_gone(owner, Ask::lookup("absent")));
    wait_for("unavailable recipient accounted for", || life::inspect(|owner| owner.stats().unreceived == 1));
    let issued = life::inspect(|owner| ask(owner, Ask::login(PASSWORD)));
    wait_for("consequential reply awaiting collection", || life::inspect(|owner| owner.stats().delivered == 1));
    assert_eq!(in_use(&ledger)[2].count, 1 + MAINTENANCE_UNITS);
    let ticket = life::inspect(uncertain_invalidation);
    let shift = |by: i64| {
        rusqlite::Connection::open(fx.database()).unwrap().execute("UPDATE authority SET generation = generation + ?1", [by]).unwrap();
    };
    shift(5);
    assert!(matches!(answer(&life::inspect(|owner| ask(owner, Ask::resolve(ticket)))).reply, Reply::Resolved(Resolved::Unresolved(_))));
    fn disconnected() -> std::io::Result<()> {
        life::serve(|_, _| Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))).unwrap()?;
        Ok(())
    }
    assert!(disconnected().is_err());
    let end = deadline();
    wait_for("retained after engine destruction", || {
        let report = life::retire(end).unwrap();
        assert!(!report.expired && !report.eligible, "{report:?}");
        report.engine_ended && matches!(report.authentication, Some((Custody::Retained, Some(s))) if s.unresolved == 1)
    });
    assert!(contended(&fx.root) && life::release().is_none());
    assert!(in_use(&ledger)[2].count >= 2);
    assert!(matches!(answer(&issued).reply, Reply::Finished(Finished::SessionIssued(_))));
    shift(-5);
    assert!(life::resettle());
    finish_execution(&fx, end);
    assert_eq!(in_use(&ledger), [Need::default(); 3]);

    eprintln!("LIFECYCLE retained mutation reconciled and released");
    // Only the running computation matters. Its expected key is never used.
    let fx = Fixture::new(String::from(encode(Cost::admit(1024, 1, 8000).unwrap(), &[7; 16], &[0; 64]).as_str()));
    begin_execution(&fx, || Ok(engine())).unwrap();
    wait_for("installed", || life::ready().unwrap());
    let record = Arc::new(Mutex::new(Vec::new()));
    life::serve(|engine, submitter| {
        let step = Authenticate { submitter, ask: Some(Ask::login(PASSWORD)), undersized: false, record: Arc::clone(&record) };
        engine.submit(1, "project", Work::Continuation(Box::new(step))).unwrap();
    }).unwrap();
    wait_for("running credential child", || life::inspect(|owner| owner.stats().accepted == 1) && children_rss().1 > 0);
    let ledger = life::inspect(|owner| Arc::clone(owner.ledger()));
    assert_eq!(in_use(&ledger)[1].count, 1);
    finish_execution(&fx, deadline());
    assert_eq!(in_use(&ledger), [Need::default(); 3]);
    assert_eq!(*record.lock().unwrap(), ["interrupted"]);

    begin_execution(&fx, || Ok(engine())).unwrap();
    wait_for("installed", || life::ready().unwrap());
    let end = Instant::now();
    life::serve(|_, _| {
        let report = life::retire(end).unwrap();
        assert!(report.escalation_due() && !report.eligible && !report.engine_ended);
        assert!(life::release().is_none() && contended(&fx.root));
    }).unwrap();
    wait_for("late verified settlement", || {
        let report = life::retire(deadline()).unwrap();
        assert!(report.expired && report.retirement.deadline == end);
        report.eligible
    });
    drop(life::release().unwrap());
    wait_for("late release", || !contended(&fx.root));
}

#[test]
fn enclosing_execution_keeps_the_earliest_retirement_boundaries() {
    use crate::lifecycle::{self as life, Failure};
    let _root = exclusive_root();
    let fx = Fixture::new(heavy_hash(1024, 1, 1, PASSWORD));
    // Below four settle margins, a drain computed once construction has
    // finished would be later than the one computed when retirement began.
    let budget = Duration::from_millis(900);
    let construction = Duration::from_millis(300);
    let unextended = |expected: (Instant, Instant)| {
        // Nothing is released before a poll has checked settlement.
        assert!(life::release().is_none());
        for requested in [expected.1, expected.1 + Duration::from_secs(1), Instant::now() + Duration::from_secs(5)] {
            let report = life::retire(requested).unwrap();
            assert_eq!(boundaries(report.retirement), expected);
            assert!(report.authentication.is_none() && report.opening.is_none() && !report.expired, "{report:?}");
        }
        assert!(contended(&fx.root), "the root keeps the installation until checked release");
    };

    // Retirement begins while the engine is being constructed.
    let mut original = None;
    let cancelled = begin_execution(&fx, || {
        let report = life::retire(Instant::now() + budget).unwrap();
        assert!(!report.engine_ended && !report.eligible && life::release().is_none());
        original = Some(boundaries(report.retirement));
        std::thread::sleep(construction);
        Ok(engine())
    });
    assert!(matches!(cancelled, Err(Failure::Retiring)));
    let original = original.unwrap();
    assert!(original.0 < original.1);
    assert_eq!(life::engine_retirement().map(boundaries), Some(original), "the engine keeps the root's drain");
    unextended(original);
    finish_execution(&fx, original.1);

    // An engine already retiring when handed over: authentication is
    // never launched, so nothing can wait on the held database.
    let lock = fx.lock();
    let mut inherited = None;
    let refused = begin_execution(&fx, || {
        let engine = engine();
        engine.retire_by(Instant::now() + budget);
        inherited = engine.retirement().map(boundaries);
        Ok(engine)
    });
    assert!(matches!(refused, Err(Failure::Retiring)));
    let inherited = inherited.unwrap();
    assert!(matches!(life::ready(), Err(Failure::Retiring)));
    unextended(inherited);
    drop(lock);
    finish_execution(&fx, inherited.1);

    // Both retiring, the engine later: the engine is held to the root.
    let mut root = None;
    let refused = begin_execution(&fx, || {
        root = Some(boundaries(life::retire(Instant::now() + budget).unwrap().retirement));
        std::thread::sleep(construction);
        let engine = engine();
        engine.retire_by(Instant::now() + Duration::from_secs(5));
        Ok(engine)
    });
    assert!(matches!(refused, Err(Failure::Retiring)));
    let root = root.unwrap();
    assert_eq!(life::engine_retirement().map(boundaries), Some(root), "the engine was tightened");
    unextended(root);
    finish_execution(&fx, root.1);

    // Both retiring, the engine earlier: the root adopts the engine's.
    let mut both = None;
    let refused = begin_execution(&fx, || {
        let end = Instant::now() + budget;
        let root = boundaries(life::retire(end).unwrap().retirement);
        std::thread::sleep(construction);
        let engine = engine();
        engine.retire_by(end - Duration::from_millis(200));
        both = Some((root, boundaries(engine.retirement().unwrap())));
        Ok(engine)
    });
    assert!(matches!(refused, Err(Failure::Retiring)));
    let (root, engine) = both.unwrap();
    let earlier = (root.0.min(engine.0), engine.1);
    assert!(engine.1 < root.1);
    assert_eq!(life::engine_retirement().map(boundaries), Some(earlier));
    unextended(earlier);
    finish_execution(&fx, earlier.1);
    eprintln!("LIFECYCLE retirement boundaries kept: construction drain {:?} before deadline", original.1 - original.0);
}

#[test]
fn a_released_owner_drops_cleanly() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    // A released owner whose installation was never taken drops without
    // ending anything, releasing the installation.
    let owner = fx.start(ledger(4, 1), Headroom::default());
    let begun = Instant::now();
    owner.retire(begun, begun + Duration::from_secs(1));
    assert!(owner.join_by(begun + Duration::from_secs(2)));
    drop(owner);
    wait_for("exclusion ended", || !contended(&fx.root));
}

#[test]
fn opening_reserves_the_stored_authority_before_reading_it() {
    // A legitimate historical credential far larger than the writer's: a
    // 100,000-byte salt (about 133 KB encoded).
    let salt = vec![0x5au8; 100_000];
    let hash = salted_hash(16, 1, 1, &salt, PASSWORD);
    let fx = Fixture::new(hash.clone());
    let fixed = AuthenticationAuthority::fixed_bytes(4, 4) + FIXTURE_CONNECTION_BYTES;
    let sized = |authentication_bytes: u64| {
        let mut all = capacities(4, 1);
        all[0].1.total = Need::new(4, authentication_bytes);
        all[2].1.total = Need::new(4, 4 * 1024 * 1024);
        Arc::new(Ledger::new(Capacities::new(all), || {}))
    };
    // Too little capacity for the stored authority: the installation's
    // resource incompatibility, refused before it is read, the
    // installation handed back unchanged.
    let small = sized(fixed + 50_000);
    let refused = AuthenticationAuthority::establish(fx.installation(), program(), fixture_allowances(Arc::clone(&small), PROCESS_BYTES), clock());
    let (installation, error) = refused.map(|_| ()).unwrap_err();
    assert_eq!(error, ServiceError::Unsupported { resource: Resource::Authentication });
    assert_eq!(small.in_use(Resource::Authentication), Need::default());
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })), "neither damaged nor discarded");
    drop(installation);
    // Enough: the standing reservation holds the authority as stored.
    let ample = sized(64 * 1024 * 1024);
    let authority =
        AuthenticationAuthority::establish(fx.installation(), program(), fixture_allowances(Arc::clone(&ample), PROCESS_BYTES), clock())
            .map_err(|(_, e)| e)
            .unwrap();
    let (standing, opened) = authority.standing();
    eprintln!("OWNER standing {standing:?}, of it the authority {opened} bytes (hash {} bytes)", hash.len());
    assert!(opened >= hash.len() as u64 && standing.bytes >= fixed + opened);
    // A validated reopening finds the authority grown: the standing grows
    // before it is read.
    let conn = rusqlite::Connection::open(fx.database()).unwrap();
    conn.execute("UPDATE authority SET operator_username = ?1", [&"o".repeat(200_000)]).unwrap();
    drop(conn);
    let service = AuthenticationService::open(&authority, Settings::default()).unwrap();
    let (grown, reopened) = authority.standing();
    let longer = 200_000 - USERNAME.len() as u64;
    // The standing grows by the larger text's standing bytes: its Rust copy
    // and SQLite's own copies of it.
    let expected = standing.bytes + super::super::service::standing_bytes(longer);
    assert!(reopened == opened + longer && grown.bytes == expected, "{grown:?} {reopened}");
    drop(service);
    let mut authority = authority;
    assert!(authority.settle(Instant::now() + Duration::from_secs(5)).complete());
    drop(authority.release().unwrap());
    assert_eq!(ample.in_use(Resource::Authentication), Need::default(), "the standing is returned at release");
}

/// Drives `accepted` to its completion.
fn complete<'h>(service: &mut AuthenticationService<'h>, accepted: &Accepted<'h>) -> Completion {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        match service.poll(accepted).unwrap() {
            Poll::Ready(completion) => return completion,
            Poll::Pending => {
                assert!(Instant::now() < until, "completed within a minute");
                service.wait(accepted, Duration::from_millis(2));
            }
        }
    }
}

fn accepted<'h>(begun: Result<Begun<'h>, ServiceError>) -> Accepted<'h> {
    match begun.unwrap() {
        Begun::Accepted(accepted) => accepted,
        Begun::Done(completion) => panic!("not accepted: {completion:?}"),
    }
}

/// C4-D01: preparation never reserves. An authority larger than an accepted
/// operation's cover can only be a store changed outside the authority
/// (every growth of its own is reserved before the transition causing it is
/// accepted): the operation is refused as replaced, nothing of the larger
/// authority read and nothing reserved for it.
#[test]
fn preparation_never_reads_beyond_its_cover_nor_reserves() {
    let fx = Fixture::new(heavy_hash(1024, 1, 500, PASSWORD));
    let ledger = ledger(8, 2);
    let authority = AuthenticationAuthority::establish(fx.installation(), program(), allowances(Arc::clone(&ledger), Headroom::default()), clock())
        .map_err(|(_, e)| e)
        .unwrap();
    let mut service = AuthenticationService::open(&authority, Settings::default()).unwrap();
    // Two logins of one key: the second waits for the key, unprepared.
    let first = accepted(service.begin_login(CredentialText::from_str(USERNAME), CredentialText::from_str(PASSWORD), ADDRESS));
    let second = accepted(service.begin_login(CredentialText::from_str(USERNAME), CredentialText::from_str(PASSWORD), ADDRESS));
    // Outside the authority, the stored authority grows: a legitimate
    // historical credential of the same password with a 60,000-byte salt.
    let grown = salted_hash(16, 1, 1, &[0x33u8; 60_000], PASSWORD);
    let conn = rusqlite::Connection::open(fx.database()).unwrap();
    conn.execute("UPDATE authority SET password_hash = ?1", [&grown]).unwrap();
    drop(conn);
    // The first, prepared before the change, is abandoned (its claim
    // released without a record); the second then finds the authority
    // beyond its cover.
    drop(first);
    let held = ledger.in_use(Resource::Authentication).bytes;
    let mut most = 0;
    let result = loop {
        match service.poll(&second) {
            Ok(Poll::Ready(completion)) => break Ok(completion),
            Ok(Poll::Pending) => {
                most = most.max(ledger.in_use(Resource::Authentication).bytes);
                service.wait(&second, Duration::from_millis(2));
            }
            Err(error) => break Err(error),
        }
    };
    eprintln!("OWNER preparation: held {held}, most while pending {most}");
    assert_eq!(result.unwrap_err(), ServiceError::Replaced);
    assert!(most <= held, "nothing reserved after acceptance");
    assert_eq!(authority.children(), 0, "nothing computed over the larger authority");
    drop(second);
    service.close().unwrap();
    let mut authority = authority;
    assert!(authority.settle(Instant::now() + Duration::from_secs(5)).complete());
    drop(authority.release().unwrap());
}

#[test]
fn repeated_operations_keep_the_standing_state_bounded() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let ledger = ledger(4, 2);
    let authority = AuthenticationAuthority::establish(fx.installation(), program(), allowances(Arc::clone(&ledger), Headroom::default()), clock())
        .map_err(|(_, e)| e)
        .unwrap();
    let tables = authority.table_capacities();
    let mut service = AuthenticationService::open(&authority, Settings::default()).unwrap();
    // One round: a completed login, an interrupted one (abandoned and
    // reaped), a lookup and a logout.
    let round = |service: &mut AuthenticationService<'_>, i: usize| {
        let login = accepted(service.begin_login(CredentialText::from_str(USERNAME), CredentialText::from_str(PASSWORD), ADDRESS));
        let Completion::SessionIssued(issued) = complete(service, &login) else { panic!("issued") };
        drop(login);
        let interrupted = accepted(service.begin_login(CredentialText::from_str(USERNAME), CredentialText::from_str(PASSWORD), "198.51.100.77"));
        drop(interrupted);
        let until = Instant::now() + Duration::from_secs(10);
        while authority.outstanding() > 0 {
            assert!(Instant::now() < until, "reaped");
            let _ = service.resolve_session("absent").unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(service.resolve_session(issued.token.expose()).unwrap().is_some(), "round {i}");
        assert!(matches!(service.logout(issued.token.expose()).unwrap(), Completion::LoggedOut(true)));
    };
    // Warm: first-use allocations (statement cache, throttle) stay.
    for i in 0..3 {
        round(&mut service, i);
    }
    let mut retained = Vec::new();
    for i in 3..23 {
        let ((), _, kept) = crate::allocations::measure(|| round(&mut service, i));
        retained.push(kept);
    }
    eprintln!("OWNER standing per round (bytes retained, Rust): {retained:?}; tables {tables:?}");
    assert_eq!(authority.table_capacities(), tables, "no table grew");
    assert!(retained.iter().sum::<i64>() <= 0, "repeated activity retains nothing: {retained:?}");
    assert_eq!(ledger.in_use(Resource::Authentication), authority.standing_beside());
    service.close().unwrap();
    let mut authority = authority;
    assert!(authority.settle(Instant::now() + Duration::from_secs(5)).complete());
    drop(authority.release().unwrap());
}

#[test]
fn retirement_bounds_lock_waits_from_the_first_connection_on() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let lock = fx.lock();
    // Initial opening and validation under a retirement already past: the
    // lock ends the wait at once, never after the ordinary timeout.
    let interruption = Arc::new(Interruption::default());
    interruption.interrupt_at(Instant::now());
    let begun = Instant::now();
    let established = AuthenticationAuthority::establish_with(
        fx.installation(),
        program(),
        allowances(ledger(4, 1), Headroom::default()),
        clock(),
        interruption,
        0,
        0,
    );
    let refused = begun.elapsed();
    let (installation, error) = established.map(|_| ()).unwrap_err();
    eprintln!("OWNER opening under a past retirement and a lock: refused after {refused:?}: {error:?}");
    assert_eq!(error, ServiceError::Storage(AuthError::Busy));
    assert!(refused < Duration::from_secs(1), "{refused:?}");
    drop(installation);
    drop(lock);
    // Standing examination at settlement, under a lock, past the drain.
    let mut authority = AuthenticationAuthority::establish(fx.installation(), program(), allowances(ledger(4, 1), Headroom::default()), clock())
        .map_err(|(_, e)| e)
        .unwrap();
    let lock = fx.lock();
    authority.interrupt_at(Instant::now());
    let begun = Instant::now();
    let report = authority.settle(begun + Duration::from_millis(300));
    let examined = begun.elapsed();
    eprintln!("OWNER standing examination under a lock past the drain: {examined:?}: {report:?}");
    assert!(report.standing_failed && examined < Duration::from_secs(1), "{report:?} {examined:?}");
    drop(lock);
    assert!(authority.settle(Instant::now() + Duration::from_secs(2)).complete());
    drop(authority.release().unwrap());
}

#[test]
fn throttle_records_retain_a_fixed_size_key() {
    use super::super::throttle::{Claimed, Key, LoginThrottle};
    let mut throttle = LoginThrottle::new(clock());
    // Reserve the table's own storage first, so only the record is counted.
    let warm = Key::new(&CredentialText::from_str("warm"), ADDRESS);
    assert_eq!(throttle.claim(&warm, 1), Claimed::Held { limited: None });
    throttle.fail(&warm, 1);
    for units in [12usize, 100_000] {
        let name: String = "u".repeat(units);
        let key = Key::new(&CredentialText::from_str(&name), ADDRESS);
        let owner = units as u64;
        let (_, peak, retained) = crate::allocations::measure(|| {
            assert_eq!(throttle.claim(&key, owner), Claimed::Held { limited: None });
            throttle.fail(&key, owner)
        });
        eprintln!("THROTTLE username units {units}: record peak {peak} retained {retained} bytes");
        assert!(retained <= 256, "a record retains {retained} bytes for {units} units");
    }
    assert_eq!(Key::new(&CredentialText::from_str("Operator.One"), ADDRESS), Key::new(&CredentialText::from_str("operator.one"), ADDRESS));
    assert!(Key::new(&CredentialText::from_str("operator.one"), ADDRESS) != Key::new(&CredentialText::from_str("operator.one"), "192.0.2.8"));
}

// ---------------------------------------------------------------------------
// Measurements (ignored): the parent's own allocations and the aggregate
// consumption under saturation.

/// SQLite's own allocations (the C allocator, which the counting allocator
/// does not see): what is in use now and the most since the last reset.
fn sqlite_memory(reset: bool) -> (i64, i64) {
    // SAFETY: SQLite's process-wide memory statistics, safe at any time.
    unsafe { (rusqlite::ffi::sqlite3_memory_used(), rusqlite::ffi::sqlite3_memory_highwater(i32::from(reset))) }
}

fn drive<'h>(service: &mut AuthenticationService<'h>, begun: Result<Begun<'h>, ServiceError>, ledger: &Ledger) -> (Completion, u64) {
    match begun.unwrap() {
        Begun::Done(completion) => (completion, 0),
        Begun::Accepted(accepted) => {
            let held = ledger.in_use(Resource::Authentication).bytes;
            (complete(service, &accepted), held)
        }
    }
}

/// The parent's allocations per operation on the driving thread (Rust,
/// counted exactly) and SQLite's high-water mark, against what the
/// operation reserved; the authority's stored text sizes, its standing
/// reservation and the connection's own SQLite memory.
#[test]
#[ignore = "measurement"]
fn parent_allocations() {
    let fx = Fixture::new(writer_hash(PASSWORD));
    let ledger = ledger(8, 2);
    let idle_sqlite = sqlite_memory(true);
    let ((authority, service), establish_peak, _) = crate::allocations::measure(|| {
        let authority = AuthenticationAuthority::establish(fx.installation(), program(), allowances(Arc::clone(&ledger), Headroom::default()), clock())
            .map_err(|(_, e)| e)
            .unwrap();
        (authority, ())
    });
    let _ = service;
    let opened_sqlite = sqlite_memory(false);
    let mut service = AuthenticationService::open(&authority, Settings::default()).unwrap();
    let open_sqlite = sqlite_memory(false);
    eprintln!(
        "PARENT establish rust_peak={establish_peak} standing={:?} sqlite_used_idle={} sqlite_highwater_establish={} sqlite_used_open={} sqlite_highwater_open={}",
        authority.standing(),
        idle_sqlite.0,
        opened_sqlite.1,
        open_sqlite.0,
        open_sqlite.1
    );
    fn report<'h>(label: &str, service: &mut AuthenticationService<'h>, work: impl FnOnce(&mut AuthenticationService<'h>) -> (String, u64)) {
        let before = sqlite_memory(true);
        let started = Instant::now();
        let ((outcome, held), peak, retained) = crate::allocations::measure(|| work(service));
        let elapsed = started.elapsed();
        let after = sqlite_memory(false);
        eprintln!(
            "PARENT op={label} outcome={outcome} rust_peak={peak} rust_retained={retained} reserved_authentication={held} sqlite_used_before={} sqlite_highwater={} sqlite_used_after={} elapsed_ms={:.2}",
            before.0,
            after.1,
            after.0,
            elapsed.as_secs_f64() * 1000.0
        );
    }
    let long: String = "p".repeat(100_000);
    let mut token = String::new();
    for label in ["login-first", "login-steady"] {
        report(label, &mut service, |service| {
            let begun = service.begin_login(CredentialText::from_str(USERNAME), CredentialText::from_str(PASSWORD), ADDRESS);
            let (completion, held) = drive(service, begun, &ledger);
            let Completion::SessionIssued(issued) = completion else { panic!("issued") };
            token = issued.token.expose().to_owned();
            ("issued".to_owned(), held)
        });
    }
    let session = service.resolve_session(&token).unwrap().unwrap().session;
    report("login-100k-wrong", &mut service, |service| {
        let begun = service.begin_login(CredentialText::from_str(USERNAME), CredentialText::from_str(&long), "198.51.100.1");
        let (completion, held) = drive(service, begun, &ledger);
        (format!("{completion:?}"), held)
    });
    let (text, row, record) = service.sizing();
    let short = 2 * text + 2 * row + token.len() as u64 + record;
    eprintln!("PARENT sizing authority_text={text} largest_session_row={row} operation_record={record} short_reservation={short} invalidation_reservation={}", 4 * text + record);
    report("lookup", &mut service, |service| (format!("{}", service.resolve_session(&token).unwrap().is_some()), short));
    report("change", &mut service, |service| {
        let begun = service.begin_password_change(
            &session,
            CredentialText::from_str(PASSWORD),
            CredentialText::from_str("an entirely new passphrase"),
            CredentialText::from_str("an entirely new passphrase"),
        );
        let (completion, held) = drive(service, begun, &ledger);
        (format!("{completion:?}"), held)
    });
    report("logout", &mut service, |service| (format!("{:?}", service.logout(&token).unwrap()), short));
    report("invalidate", &mut service, |service| (format!("{:?}", service.invalidate_sessions().unwrap()), 4 * text + record));
    eprintln!(
        "PARENT fixed authority tables for 16 operations and 17 settlements: {} bytes; operation record {} bytes",
        AuthenticationAuthority::fixed_bytes(16, 17),
        std::mem::size_of::<Accepted<'_>>()
    );
    drop(service);
    let mut authority = authority;
    assert!(authority.settle(Instant::now() + Duration::from_secs(5)).complete());
    drop(authority.release());
}

/// The most UTF-16 units one field of a 102,400-byte JSON or URL-encoded
/// body can carry as one-byte characters (the field's name and the
/// surrounding syntax take the rest), and as two-byte UTF-8 characters.
const BODY_UNITS: usize = 102_380;
const BODY_TWO_BYTE_UNITS: usize = 51_190;

/// NAA-WP3-C3 sizing evidence: for each credential and short operation at
/// the supported input maxima, the Rust bytes the driving thread held at
/// its peak (inputs materialized inside the measurement) against the
/// Authentication bytes the operation reserved, with SQLite's high-water
/// mark; the same for a large historical authority; the standing; and
/// SQLite under a populated session table, its reopening and its sweep.
#[test]
#[ignore = "measurement"]
fn c3_resource_measurements() {
    fn run<'h>(service: &mut AuthenticationService<'h>, ledger: &Ledger, label: &str, work: impl FnOnce(&mut AuthenticationService<'h>) -> Result<Begun<'h>, ServiceError>) -> String {
        let base = ledger.in_use(Resource::Authentication).bytes;
        let base_settlement = ledger.in_use(Resource::AuthenticationSettlement).bytes;
        let before = sqlite_memory(true);
        let mut reserved = (0u64, 0u64);
        let (outcome, peak, retained) = crate::allocations::measure(|| match work(service) {
            Ok(Begun::Done(completion)) => format!("{completion:?}"),
            Ok(Begun::Accepted(accepted)) => {
                reserved = (
                    ledger.in_use(Resource::Authentication).bytes - base,
                    ledger.in_use(Resource::AuthenticationSettlement).bytes - base_settlement,
                );
                format!("{:?}", complete(service, &accepted))
            }
            Err(error) => format!("Err({error})"),
        });
        let after = sqlite_memory(false);
        let outcome: String = outcome.chars().take(60).collect();
        eprintln!(
            "C3 op={label} outcome={outcome} rust_peak={peak} rust_retained={retained} reserved_authentication={} reserved_settlement={} covered={} sqlite_used_before={} sqlite_highwater={}",
            reserved.0,
            reserved.1,
            reserved.0 >= peak,
            before.0,
            after.1
        );
        outcome
    }
    fn short<'h>(service: &mut AuthenticationService<'h>, label: &str, reserved: u64, work: impl FnOnce(&mut AuthenticationService<'h>) -> String) {
        let before = sqlite_memory(true);
        let (outcome, peak, retained) = crate::allocations::measure(|| work(service));
        let after = sqlite_memory(false);
        eprintln!(
            "C3 op={label} outcome={outcome} rust_peak={peak} rust_retained={retained} reserved_authentication={reserved} covered={} sqlite_used_before={} sqlite_highwater={}",
            reserved >= peak,
            before.0,
            after.1
        );
    }
    // Materialized as a receiver does once reserved: exactly `n` units, with
    // no scaffolding of the test's own beside them.
    let text = |c: char, n: usize| -> CredentialText { CredentialText::collect_exact(std::iter::repeat_n(c as u16, n)) };
    let fx = Fixture::new(writer_hash(PASSWORD));
    let ledger = ledger(8, 2);
    let idle_sqlite = sqlite_memory(true);
    let (authority, establish_peak, _) = crate::allocations::measure(|| {
        AuthenticationAuthority::establish(fx.installation(), program(), allowances(Arc::clone(&ledger), Headroom::default()), clock())
            .map_err(|(_, e)| e)
            .unwrap()
    });
    let established_sqlite = sqlite_memory(false);
    let mut service = AuthenticationService::open(&authority, Settings::default()).unwrap();
    let (a, s, record) = service.sizing();
    eprintln!(
        "C3 standing authority_text={a} largest_session_row={s} operation_record={record} establish_rust_peak={establish_peak} standing={:?} beside={:?} fixed_tables_16_17={} sqlite_idle={} sqlite_highwater_establish={}",
        authority.standing(),
        authority.standing_beside(),
        AuthenticationAuthority::fixed_bytes(16, 17),
        idle_sqlite.0,
        established_sqlite.1
    );
    let l = &ledger;
    run(&mut service, l, "login-writer", |s| s.begin_login(exact(USERNAME), exact(PASSWORD), ADDRESS));
    run(&mut service, l, "login-username-102380", |s| s.begin_login(text('u', BODY_UNITS), exact(PASSWORD), "198.51.100.31"));
    run(&mut service, l, "login-username-51190-expanding", |s| s.begin_login(text('\u{130}', BODY_TWO_BYTE_UNITS), exact(PASSWORD), "198.51.100.32"));
    run(&mut service, l, "login-password-102380", |s| s.begin_login(exact(USERNAME), text('p', BODY_UNITS), "198.51.100.33"));
    run(&mut service, l, "login-split-51190", |s| s.begin_login(text('u', BODY_UNITS / 2), text('p', BODY_UNITS / 2), "198.51.100.34"));
    let issued = run(&mut service, l, "login-for-session", |s| s.begin_login(exact(USERNAME), exact(PASSWORD), "198.51.100.35"));
    assert!(issued.contains("SessionIssued"), "{issued}");
    let Completion::SessionIssued(session) = h_login(&mut service) else { panic!("a session") };
    let token = session.token.expose().to_owned();
    let initiating = service.resolve_session(&token).unwrap().unwrap().session;
    let third = BODY_UNITS / 3;
    run(&mut service, l, "change-34126-each", |s| {
        s.begin_password_change(&initiating, text('c', third), text('n', third), text('n', third))
    });
    run(&mut service, l, "change-new-confirmation-51190", |s| {
        s.begin_password_change(&initiating, exact(PASSWORD), text('n', BODY_UNITS / 2), text('n', BODY_UNITS / 2))
    });
    // The credential is now the 51,190-unit replacement.
    let replacement = "n".repeat(BODY_UNITS / 2);
    let Completion::SessionIssued(session) = h_login_with(&mut service, &replacement) else { panic!("a session") };
    let token = session.token.expose().to_owned();
    let initiating = service.resolve_session(&token).unwrap().unwrap().session;
    run(&mut service, l, "disable-username-51190", |s| s.begin_disable(&initiating, text('u', BODY_UNITS / 2), text('n', BODY_UNITS / 2)));
    run(&mut service, l, "disable", |s| s.begin_disable(&initiating, exact(USERNAME), text('n', BODY_UNITS / 2)));
    run(&mut service, l, "enable-34126-each", |s| s.begin_enable(text('e', third), text('e', third), text('e', third)));
    run(&mut service, l, "enable-password-51190", |s| s.begin_enable(exact(USERNAME), text('e', BODY_UNITS / 2), text('e', BODY_UNITS / 2)));
    service.close().unwrap();
    populated(&fx, &authority, "writer");
    let mut authority = authority;
    assert!(authority.settle(Instant::now() + Duration::from_secs(5)).complete());
    drop(authority.release());

    // A large historical authority (100,000-byte salt, a 4,096-byte key)
    // and a populated session table.
    let salt = vec![0x5au8; 100_000];
    let cost = Cost::admit(16, 1, 1).unwrap();
    let mut key = vec![0u8; 4096];
    scrypt::scrypt(PASSWORD.as_bytes(), &salt, &scrypt::Params::new(4, 1, 1).unwrap(), &mut key).unwrap();
    let large = String::from(encode(cost, &salt, &key).as_str());
    let fx = Fixture::new(large);
    let wide = self::ledger(8, 2);
    let authority = AuthenticationAuthority::establish(fx.installation(), program(), allowances(Arc::clone(&wide), Headroom::default()), clock())
        .map_err(|(_, e)| e)
        .unwrap();
    let mut service = AuthenticationService::open(&authority, Settings::default()).unwrap();
    let l = &wide;
    let issued = run(&mut service, l, "large-authority-login", |s| s.begin_login(exact(USERNAME), exact(PASSWORD), ADDRESS));
    assert!(issued.contains("SessionIssued"), "{issued}");
    let token = match h_login(&mut service) {
        Completion::SessionIssued(session) => session.token.expose().to_owned(),
        other => panic!("{other:?}"),
    };
    let (a, s, record) = service.sizing();
    eprintln!("C3 large authority_text={a} largest_session_row={s} standing={:?} beside={:?}", authority.standing(), authority.standing_beside());
    let short_bytes = 2 * a + 2 * s + token.len() as u64 + record;
    short(&mut service, "large-lookup", short_bytes, |s| format!("{}", s.resolve_session(&token).unwrap().is_some()));
    short(&mut service, "large-logout", short_bytes, |s| format!("{:?}", s.logout(&token).unwrap()));
    short(&mut service, "large-invalidate", 4 * a + record, |s| format!("{:?}", s.invalidate_sessions().unwrap()));
    service.close().unwrap();
    populated(&fx, &authority, "large");
    let mut authority = authority;
    assert!(authority.settle(Instant::now() + Duration::from_secs(5)).complete());
    drop(authority.release());
}

/// Ten thousand sessions, then a reopening, a lookup and a sweep of all of
/// them once expired: SQLite's high-water mark for each.
fn populated(fx: &Fixture, authority: &AuthenticationAuthority, label: &str) {
    let conn = rusqlite::Connection::open(fx.database()).unwrap();
    conn.execute(
        "INSERT INTO sessions (id, operator_username, csrf_secret, created_at, expires_at, generation)
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10000)
         SELECT printf('%064x', i), ?1, printf('%064x', i * 7), '2026-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z',
                (SELECT generation FROM authority) FROM n",
        [USERNAME],
    )
    .unwrap();
    drop(conn);
    let before = sqlite_memory(true);
    let (opened, peak, _) = crate::allocations::measure(|| AuthenticationService::open(authority, Settings::default()).unwrap());
    let mut service = opened;
    let (a, s, record) = service.sizing();
    eprintln!(
        "C3 op={label}-populated-reopen sessions=10000 rust_peak={peak} sqlite_used_before={} sqlite_highwater={} authority_text={a} largest_session_row={s} standing={:?}",
        before.0,
        sqlite_memory(false).1,
        authority.standing()
    );
    let before = sqlite_memory(true);
    let (found, peak, _) = crate::allocations::measure(|| service.resolve_session("absent").unwrap().is_some());
    eprintln!(
        "C3 op={label}-populated-lookup outcome={found} rust_peak={peak} reserved_authentication={} sqlite_used_before={} sqlite_highwater={}",
        2 * a + 2 * s + 6 + record,
        before.0,
        sqlite_memory(false).1
    );
    // The lookup's sweep found nothing expired; ten thousand rows expire.
    let conn = rusqlite::Connection::open(fx.database()).unwrap();
    conn.execute("UPDATE sessions SET expires_at = '2000-01-01T00:00:00.000Z'", []).unwrap();
    drop(conn);
    service.close().unwrap();
    let mut service = AuthenticationService::open(authority, Settings::default()).unwrap();
    let before = sqlite_memory(true);
    let (swept, peak, _) = crate::allocations::measure(|| service.maintain());
    eprintln!("C3 op={label}-populated-sweep outcome={swept:?} rust_peak={peak} sqlite_used_before={} sqlite_highwater={}", before.0, sqlite_memory(false).1);
    service.close().unwrap();
    eprintln!("C3 {label} sqlite_used_after_close={}", sqlite_memory(false).0);
}

fn h_login(service: &mut AuthenticationService<'_>) -> Completion {
    h_login_with(service, PASSWORD)
}

fn h_login_with(service: &mut AuthenticationService<'_>, password: &str) -> Completion {
    match service.begin_login(exact(USERNAME), exact(password), "198.51.100.99").unwrap() {
        Begun::Done(completion) => completion,
        Begun::Accepted(accepted) => complete(service, &accepted),
    }
}

/// CPU seconds of this process's thread named `name` (as `comm` shows it,
/// truncated to 15 bytes).
fn thread_cpu_seconds(name: &str) -> f64 {
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return 0.0 };
    for task in tasks.flatten() {
        let comm = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        if comm.trim_end() != name {
            continue;
        }
        let stat = std::fs::read_to_string(task.path().join("stat")).unwrap_or_default();
        // Fields after the parenthesized name: state is the 3rd field, utime
        // and stime the 14th and 15th.
        let rest = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let field = |n: usize| fields.get(n - 3).and_then(|f| f.parse::<f64>().ok()).unwrap_or(0.0);
        return (field(14) + field(15)) / ticks;
    }
    0.0
}

fn cpu_seconds(who: i32) -> f64 {
    // SAFETY: getrusage into storage owned here.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(who, &mut usage) };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

/// Saturates the owner's computations with `children` concurrent children
/// and `queued` accepted logins of credential `hash`, with the
/// short-operation headroom kept at the reservation, and samples the
/// parent's and children's resident sets, CPU, lookup latency and an
/// independent thread's progress.
fn saturate(label: &str, hash: String, children: usize, queued: usize) {
    let fx = Fixture::new(hash);
    let owner = fx.start(ledger(queued + 4, children), headroom());
    let self_rss = || {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        status.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()).unwrap_or(0)
    };
    let idle_rss = self_rss();
    let done = AtomicBool::new(false);
    let progress = AtomicUsize::new(0);
    let (cpu_self, cpu_children) = (cpu_seconds(libc::RUSAGE_SELF), cpu_seconds(libc::RUSAGE_CHILDREN));
    let cpu_owner = thread_cpu_seconds("creatorcrate-au");
    let started = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                progress.fetch_add(1, Ordering::SeqCst);
                std::thread::yield_now();
            }
        });
        let slots: Vec<Slot> = (0..queued).map(|i| ask(&owner, Ask::login_from(PASSWORD, &format!("198.51.100.{}", i + 1)))).collect();
        let mut lookups = Vec::new();
        let (mut peak_parent, mut peak_children, mut peak_combined, mut most_children) = (0u64, 0u64, 0u64, 0usize);
        let mut peak_ledger = [Need::default(); 3];
        let (mut answered, mut issued) = (0, 0);
        while answered < slots.len() {
            let (rss, count) = children_rss();
            let parent = self_rss();
            peak_parent = peak_parent.max(parent);
            peak_children = peak_children.max(rss);
            peak_combined = peak_combined.max(parent + rss);
            most_children = most_children.max(count);
            for (peak, now) in peak_ledger.iter_mut().zip(in_use(owner.ledger())) {
                *peak = Need::new(peak.count.max(now.count), peak.bytes.max(now.bytes));
            }
            let asked = Instant::now();
            assert!(matches!(answer(&ask(&owner, Ask::lookup("absent"))).reply, Reply::Session(None)));
            lookups.push(asked.elapsed().as_secs_f64() * 1000.0);
            // Outcomes, not merely answers: every login of the right
            // password must have issued a session.
            for taken in slots.iter().filter_map(Slot::try_take) {
                answered += 1;
                if matches!(taken.reply, Reply::Finished(Finished::SessionIssued(_))) {
                    issued += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(issued, queued, "every saturating login issued a session");
        let wall = started.elapsed().as_secs_f64();
        done.store(true, Ordering::SeqCst);
        lookups.sort_by(f64::total_cmp);
        let at = |q: f64| lookups[((lookups.len() - 1) as f64 * q) as usize];
        eprintln!(
            "SATURATION case={label} children={children} queued={queued} issued={issued} wall_s={wall:.2} owner_thread_cpu_cores={:.3} parent_cpu_cores={:.2} children_cpu_cores={:.2} idle_parent_rss_kib={idle_rss} peak_parent_rss_kib={peak_parent} peak_children_rss_kib={peak_children} peak_combined_rss_kib={peak_combined} most_children={most_children} peak_ledger={peak_ledger:?} lookups={} lookup_ms_p50={:.2} p95={:.2} max={:.2} independent_iterations={} stats={:?}",
            (thread_cpu_seconds("creatorcrate-au") - cpu_owner) / wall,
            (cpu_seconds(libc::RUSAGE_SELF) - cpu_self) / wall,
            (cpu_seconds(libc::RUSAGE_CHILDREN) - cpu_children) / wall,
            lookups.len(),
            at(0.5),
            at(0.95),
            at(1.0),
            progress.load(Ordering::SeqCst),
            owner.stats()
        );
    });
    retire_and_release(&owner, &fx.root);
}

#[test]
#[ignore = "measurement"]
fn saturation_measurements() {
    saturate("cpu N=1024 r=1 p=2000", heavy_hash(1024, 1, 2000, PASSWORD), 2, 6);
    saturate("memory N=65536 r=7", heavy_hash(65536, 7, 1, PASSWORD), 2, 6);
    saturate("writer", writer_hash(PASSWORD), 2, 12);
}

/// The same saturation with the computation count the deployment's
/// envelope selects (NAA-WP3-C4-D05), for the comparison with two: one
/// writer-maximal computation (K_max + R of the C3 proposal) beside the
/// container peak C3 measured.
#[test]
#[ignore = "measurement"]
fn saturation_measurements_selected() {
    use crate::jobs::envelope::{Envelope, credential_computations};
    let detected = Envelope::detect();
    let children = credential_computations(detected, 17_292_249 + 4_194_304, 142_618_624);
    eprintln!("SELECTED envelope={detected:?} computations={children}");
    saturate("cpu N=1024 r=1 p=2000", heavy_hash(1024, 1, 2000, PASSWORD), children, 6);
    saturate("memory N=65536 r=7", heavy_hash(65536, 7, 1, PASSWORD), children, 6);
    saturate("writer", writer_hash(PASSWORD), children, 12);
}

/// The approved allocation (NAA-WP3-F1) installed in an actual ledger: an
/// owner and authority established within it, calculated from what the
/// authority itself examined.
mod allocated {
    use super::super::super::allocation::{Allocation, BODY_UNITS, InstallationFacts, PROTECTED_UNITS, SHORT_UNITS};
    use super::super::super::computation::verification_bound;
    use super::super::super::service::Credential;
    use super::super::super::store;
    use super::*;

    /// What an authority established over fixture capacities examined of
    /// `fx`'s installation, within its accounted standing; released again.
    fn examined(fx: &Fixture) -> InstallationFacts {
        let mut authority =
            AuthenticationAuthority::establish(fx.installation(), program(), allowances(ledger(8, 2), Headroom::default()), clock())
                .map_err(|(_, error)| error)
                .unwrap();
        let facts = authority.examined().expect("examined at establishment");
        assert!(authority.settle(Instant::now() + Duration::from_secs(5)).complete());
        drop(authority.release());
        facts
    }

    /// An owner over a ledger carrying exactly `allocation`.
    fn start(fx: &Fixture, allocation: &Allocation) -> Result<AuthenticationOwner, ServiceError> {
        let ledger = Arc::new(Ledger::new(allocation.apply(Capacities::new([])), || {}));
        AuthenticationOwner::start(fx.installation(), program(), allocation.allowances(ledger), clock(), Settings::default())
            .map_err(|(installation, error)| {
                drop(installation);
                error
            })
    }

    fn body_maximal_disable(session: SessionRef) -> Ask {
        Ask {
            sizing: Sizing::disable(session.id_bytes(), BODY_UNITS as u64, units(PASSWORD)),
            build: Box::new(move || Command::Disable {
                session,
                username: CredentialText::collect_exact(std::iter::repeat_n(u16::from(b'u'), BODY_UNITS)),
                current: exact(PASSWORD),
            }),
        }
    }

    #[test]
    fn allocation_admits_a_maximal_operation_with_settlement_headroom_and_protected_progress() {
        let fx = Fixture::new(writer_hash(PASSWORD));
        let facts = examined(&fx);
        let allocation = Allocation::calculate(facts, 1).unwrap();
        let terms = allocation.terms;
        let owner = start(&fx, &allocation).expect("established within its own allocation");
        let ledger = Arc::clone(owner.ledger());
        let idle = in_use(&ledger);
        // The standing (owner and authority tables, the enclosing root's
        // share, the connection allowance, the authority's copies and the
        // maintenance unit) within T + C_sql + 5A + (64 + O).
        let standing = idle[0].bytes + crate::lifecycle::STANDING as u64;
        assert!(standing <= terms.standing, "standing {standing} within {}", terms.standing);
        assert_eq!((idle[0].count, idle[1], idle[2]), (MAINTENANCE_UNITS, Need::default(), Need::new(1, 512)));
        eprintln!("ALLOCATED writer-installation terms={terms:?} idle={idle:?} standing_with_enclosing={standing}");

        let Reply::Finished(Finished::SessionIssued(issued)) = answer(&ask(&owner, Ask::login(PASSWORD))).reply else { panic!("a session") };
        let session = issued.session.clone();
        drop(issued);
        wait_for("the login's reservations passed with its result", || in_use(&ledger) == idle);
        // Holding the computation unit keeps the maximal operation accepted
        // and its reservations observable.
        let computation = ledger.reserve(Class::Ordinary, &[(Resource::CredentialComputations, Need::new(1, 0))]).unwrap();
        let accepted = owner.stats().accepted;
        let maximal = ask(&owner, body_maximal_disable(session));
        wait_for("the maximal disablement accepted", || owner.stats().accepted == accepted + 1);
        let held = in_use(&ledger);
        let (parent, settlement) = (held[0].bytes - idle[0].bytes, held[2].bytes - idle[2].bytes);
        eprintln!("ALLOCATED maximal disablement parent={parent} P_max={} settlement={settlement} of {}", terms.maximal, terms.settlement);
        assert!(parent <= terms.maximal && held[0].count == idle[0].count + 1, "{held:?}");
        assert!(settlement <= terms.settlement && held[2].count == idle[2].count + 1, "{held:?}");
        // Bytes: nine ordinary credential operations and every entitlement
        // fit beside it while the short-operation headroom stays free.
        let nine = ledger
            .reserve_keeping(Class::Ordinary, &[(Resource::Authentication, Need::new(0, terms.ordinary + terms.entitlements))], &allocation.headroom.keep())
            .expect("nine ordinary credential operations beside the maximal one");
        drop(nine);
        // Units: nine more credential admissions; the tenth is refused as in
        // use, before any input exists, with the short headroom free.
        let logins: Vec<Admitted> = (0..9).map(|_| owner.reserve(&Ask::login(PASSWORD).sizing).expect("credential unit")).collect();
        assert_eq!(owner.reserve(&Ask::login(PASSWORD).sizing).unwrap_err(), ServiceError::Capacity { resource: Resource::Authentication, never: false });
        let short: Vec<Admitted> = (0..SHORT_UNITS).map(|_| owner.reserve(&Sizing::lookup(43)).expect("short headroom")).collect();
        assert_eq!(owner.reserve(&Sizing::lookup(43)).unwrap_err(), ServiceError::Capacity { resource: Resource::Authentication, never: false });
        // Protected progress beside exhausted ordinary capacity.
        let protected: Vec<Admitted> = (0..PROTECTED_UNITS).map(|_| owner.reserve(&Sizing::resolve()).expect("protected unit")).collect();
        assert!(owner.reserve(&Sizing::resolve()).is_err(), "every unit is taken");
        drop((logins, short, protected));
        // The maximal operation completes and settles without fresh admission.
        drop(computation);
        let finished = answer(&maximal);
        assert!(matches!(finished.reply, Reply::Finished(_)), "{finished:?}");
        assert_eq!(finished.result.holds(Resource::AuthenticationSettlement).count, 1, "its settlement travels with the result");
        drop(finished);
        wait_for("released once received", || in_use(&ledger) == idle);
        retire_and_release(&owner, &fx.root);
    }

    #[test]
    fn allocation_is_installation_specific_and_an_incompatible_one_is_refused_unchanged() {
        let cost = Cost::admit(65_536, 7, 1).unwrap();
        let historical = String::from(encode(cost, &[9u8; 100_000], &[1u8; 4_096]).as_str());
        let fx = Fixture::new(historical.clone());
        let facts = examined(&fx);
        let writer = Fixture::new(writer_hash(PASSWORD));
        let small = Allocation::calculate(examined(&writer), 1).unwrap();
        let own = Allocation::calculate(facts, 1).unwrap();
        // Calculated from the actual authority and credential, not a fixed
        // installation capacity.
        assert_eq!(own.terms.authority, facts.sizes.authority_bytes());
        assert_eq!(own.terms.computation, verification_bound(BODY_UNITS, BODY_UNITS as u64, &historical));
        assert!(own.total_bytes() > small.total_bytes());
        eprintln!("ALLOCATED historical facts={facts:?} one={:?} two={:?}", own.total_bytes(), Allocation::calculate(facts, 2).unwrap().total_bytes());
        // Beyond another installation's allocation: the installation's
        // incompatibility, refused before any credential work, with its
        // credentials and configuration unchanged.
        let refused = start(&fx, &small).unwrap_err();
        assert!(matches!(refused, ServiceError::Unsupported { .. }), "{refused:?}");
        assert_eq!(examined(&fx), facts, "unchanged");
        // Within its own allocation it is served: a verification of the
        // historical credential completes and settles.
        let owner = start(&fx, &own).expect("established within its own allocation");
        let refused = answer(&ask(&owner, Ask::login("not the password")));
        assert!(matches!(refused.reply, Reply::Finished(Finished::Refused(Refusal::LoginFailed))), "{refused:?}");
        drop(refused);
        retire_and_release(&owner, &fx.root);
    }

    #[test]
    fn allocation_sizes_an_actual_utf16_database_from_its_headers() {
        let fx = Fixture::new(writer_hash(PASSWORD));
        let narrow = rusqlite::Connection::open(fx.database()).unwrap();
        let schema: Vec<String> = narrow
            .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name IN ('authority', 'sessions')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(schema.len(), 2);
        let copy = fx.root.parent().unwrap().join("utf16.sqlite3");
        let wide = rusqlite::Connection::open(&copy).unwrap();
        wide.execute_batch("PRAGMA encoding = 'UTF-16le'").unwrap();
        for sql in &schema {
            wide.execute_batch(sql).unwrap();
        }
        // SQLite attaches only databases of one encoding: the rows pass
        // through their values.
        for table in ["authority", "sessions"] {
            let mut select = narrow.prepare(&format!("SELECT * FROM {table}")).unwrap();
            let columns = select.column_count();
            let rows: Vec<Vec<rusqlite::types::Value>> =
                select.query_map([], |row| (0..columns).map(|i| row.get(i)).collect()).unwrap().map(Result::unwrap).collect();
            let insert = format!("INSERT INTO {table} VALUES ({})", vec!["?"; columns].join(", "));
            for row in rows {
                wide.execute(&insert, rusqlite::params_from_iter(row)).unwrap();
            }
        }
        let (n, w) = (store::sizes(&narrow).unwrap(), store::sizes(&wide).unwrap());
        assert!(!n.utf16 && w.utf16, "{n:?} {w:?}");
        // ASCII text: twice the octets, materialized three times the bytes.
        assert_eq!((w.authority, w.operator), (2 * n.authority, 2 * n.operator));
        assert_eq!(w.authority_bytes(), 3 * n.authority_bytes());
        let hash = narrow.query_row("SELECT password_hash FROM authority", [], |row| row.get::<_, String>(0)).unwrap();
        let (a, b) = (
            Allocation::calculate(InstallationFacts::examined(n, Credential::Stored(&hash)), 1).unwrap(),
            Allocation::calculate(InstallationFacts::examined(w, Credential::Stored(&hash)), 1).unwrap(),
        );
        assert_eq!((a.terms.growth, b.terms.growth), (2_580, 7_740));
        assert_eq!((a.terms.session, b.terms.session), (320, 768 + 192));
        assert_eq!(a.terms.computation, b.terms.computation, "the computation does not depend on the database encoding");
        eprintln!("ALLOCATED utf8={n:?} {:?} utf16={w:?} {:?}", a.total_bytes(), b.total_bytes());
        assert!(b.authentication.total.bytes > a.authentication.total.bytes && b.settlement.total.bytes > a.settlement.total.bytes);
        drop((narrow, wide));
        std::fs::remove_file(&copy).unwrap();
    }
}
