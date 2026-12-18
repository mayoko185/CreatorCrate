//! Focused tests of the authentication authority and service (NAA-WP3,
//! NAA-WP3-C1): credential and cryptographic compatibility (known vectors
//! here; the outgoing runtime's own verdicts in the ignored `differential`
//! test, which reads the Node.js reference of
//! `tests/native-qualification/authentication-reference.mjs` through
//! `CREATORCRATE_AUTH_REFERENCE`), persistent sessions with transaction-time
//! expiry, transactional mutations and their races, uncertain outcomes,
//! their private identities and single delivery, surviving custody across
//! service loss, accepted-operation ownership and abandonment, identity-bound
//! nonblocking throttle claims, ledger-backed admission, and settlement.
//! Credential computations run in real child processes
//! ([`super::computation::tests::program`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

pub(crate) use super::computation::tests::program;
use super::credentials::{
    Cost, CredentialText, Encoded, Hasher, Inspected, ParameterRefusal, PasswordProblem, Verified, Verifier, decode, inspect,
    js_whitespace, lower_units, new_password_problems, node_base64, normalize_username, utf8_bytes, utf8_len, valid_username,
};
use super::secrets::{self, pepper};
use super::service::{
    Accepted, Allowances, AuthenticationAuthority, AuthenticationService, Begun, CLEANUP_INTERVAL_MS, Completion, Headroom, Maintained,
    MutationKind, Poll, Refusal, Resolution, ServiceError, SessionRef, Settings, iso_timestamp, parse_iso_timestamp,
};
use super::tests::fault as storage_fault;
use super::throttle::{Claimed, Clock, Key, LoginThrottle, client_address, is_ip};
use super::{AuthError, InitialAuthority, Installation, ProvisioningAuthority, Standing};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::jobs::resources::{Capacities, Capacity, Class, Ledger, Need, Reservation, Resource};

/// Test-only fault points of the service, armed per thread.
pub(crate) mod fault {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Fault {
        /// The next mutation body fails after its writes, before commit.
        BodyFails,
        /// The next expired-session sweep fails before deleting.
        CleanupFails,
        /// The next kernel randomness request fails.
        RandomFails,
    }

    thread_local! {
        static ARMED: Cell<Option<Fault>> = const { Cell::new(None) };
    }

    pub(crate) fn arm(fault: Fault) {
        ARMED.with(|armed| armed.set(Some(fault)));
    }

    pub(crate) fn take(fault: Fault) -> bool {
        ARMED.with(|armed| {
            if armed.get() == Some(fault) {
                armed.set(None);
                true
            } else {
                false
            }
        })
    }
}

use fault::Fault;

pub(crate) const PEPPER: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
pub(crate) const SECRET: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
pub(crate) const USERNAME: &str = "operator.one";
pub(crate) const PASSWORD: &str = "correct horse battery staple";
const ADDRESS: &str = "192.0.2.7";
pub(crate) const T0: i64 = 1_700_000_000_000;
/// Fixture capacities (NAA-WP3-C1-R04: verification only, never production
/// values): room for the largest credential Node accepts.
const FIXTURE_OPERATIONS: usize = 8;
const FIXTURE_OPERATION_BYTES: u64 = 64 * 1024 * 1024;
const FIXTURE_CHILDREN: usize = 4;
const FIXTURE_CHILD_BYTES: u64 = 4 * 96 * 1024 * 1024;
/// A fixture per-child process allowance, measured separately.
const FIXTURE_PROCESS_BYTES: u64 = 8 * 1024 * 1024;
/// A fixture allowance of the authority's SQLite connection.
pub(crate) const FIXTURE_CONNECTION_BYTES: u64 = 4 * 1024 * 1024;

/// Fixture allowances over `ledger`, without short-operation headroom.
pub(crate) fn fixture_allowances(ledger: Arc<Ledger>, process_bytes: u64) -> Allowances {
    Allowances { ledger, process_bytes, connection_bytes: FIXTURE_CONNECTION_BYTES, headroom: Default::default() }
}

pub(crate) fn text(value: &str) -> CredentialText {
    CredentialText::from_str(value)
}

fn hash(password: &str) -> String {
    String::from(Hasher::new(text(password)).hash().unwrap().as_str())
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn contended(root: &Path) -> bool {
    matches!(InstallationOwnership::acquire(root), Err(OwnershipError::Contended))
}

/// A ledger with fixture capacities for the three authentication
/// dimensions only.
pub(crate) fn fixture_ledger(children: usize) -> Arc<Ledger> {
    Arc::new(Ledger::new(
        Capacities::new([
            (
                Resource::Authentication,
                Capacity { total: Need::new(FIXTURE_OPERATIONS, FIXTURE_OPERATIONS as u64 * FIXTURE_OPERATION_BYTES), protected: Need::default() },
            ),
            (Resource::CredentialComputations, Capacity { total: Need::new(children, FIXTURE_CHILD_BYTES), protected: Need::default() }),
            (
                Resource::AuthenticationSettlement,
                Capacity { total: Need::new(FIXTURE_OPERATIONS, 1024 * 1024), protected: Need::default() },
            ),
        ]),
        || {},
    ))
}

/// A provisioned installation and a controllable clock.
pub(crate) struct Harness {
    _scratch: Scratch,
    root: PathBuf,
    time: Arc<AtomicI64>,
    clock: Clock,
}

impl Harness {
    pub(crate) fn new(enabled: bool) -> Harness {
        Harness::with_hash(enabled, hash(PASSWORD))
    }

    /// A harness whose stored credential is `password_hash`.
    fn with_hash(enabled: bool, password_hash: String) -> Harness {
        let scratch = Scratch::new();
        let root = scratch.path.join("app");
        std::fs::create_dir(&root).unwrap();
        let time = Arc::new(AtomicI64::new(T0));
        let source = time.clone();
        let clock: Clock = Arc::new(move || source.load(Ordering::SeqCst));
        let harness = Harness { _scratch: scratch, root, time, clock };
        let installation = harness.establish();
        let initial = InitialAuthority {
            enabled,
            operator_username: Some(USERNAME.to_owned()),
            password_hash: Some(password_hash),
            session_secret: enabled.then(|| SECRET.to_owned()),
            csrf_pepper: PEPPER.to_owned(),
        };
        installation.provision(ProvisioningAuthority::affirmed(), initial).unwrap();
        harness
    }

    /// Establishes ownership, waiting out the bounded fork-to-exec window in
    /// which a concurrently created process still holds a released
    /// descriptor (NAA-OWN-01-R05).
    fn establish(&self) -> Installation {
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

    fn authority_with(&self, children: usize) -> AuthenticationAuthority {
        let allowances = fixture_allowances(fixture_ledger(children), FIXTURE_PROCESS_BYTES);
        AuthenticationAuthority::establish(self.establish(), program(), allowances, self.clock.clone()).map_err(|(_, e)| e).unwrap()
    }

    pub(crate) fn authority(&self) -> AuthenticationAuthority {
        self.authority_with(FIXTURE_CHILDREN)
    }

    /// An authority over `ledger`, keeping `headroom` for short operations.
    fn authority_in(&self, ledger: Arc<Ledger>, headroom: Headroom) -> Result<AuthenticationAuthority, (Installation, ServiceError)> {
        let mut allowances = fixture_allowances(ledger, FIXTURE_PROCESS_BYTES);
        allowances.headroom = headroom;
        AuthenticationAuthority::establish(self.establish(), program(), allowances, self.clock.clone())
    }

    pub(crate) fn at(&self, ms: i64) {
        self.time.store(ms, Ordering::SeqCst);
    }

    /// An authentication owner over `ledger` (an engine's), keeping
    /// `headroom` for short operations, on this harness's clock: for the
    /// connected communication tests.
    pub(crate) fn owner(&self, ledger: Arc<Ledger>, headroom: Headroom) -> super::owner::AuthenticationOwner {
        let mut allowances = fixture_allowances(ledger, FIXTURE_PROCESS_BYTES);
        allowances.headroom = headroom;
        super::owner::AuthenticationOwner::start(self.establish(), program(), allowances, self.clock.clone(), Settings::default())
            .map_err(|(_, error)| error)
            .unwrap()
    }

    /// The provisioned installation's root.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// A harness whose stored credential is `password_hash`, for callers
    /// outside the authentication module.
    pub(crate) fn hashed(password_hash: String) -> Harness {
        Harness::with_hash(true, password_hash)
    }

    /// The sessions the installation's store holds, read directly.
    pub(crate) fn sessions(&self) -> i64 {
        let database = self.root.join("authentication").join("authority.sqlite3");
        let connection = rusqlite::Connection::open(database).unwrap();
        connection.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap()
    }

    pub(crate) fn service<'h>(&self, authority: &'h AuthenticationAuthority, settings: Settings) -> AuthenticationService<'h> {
        AuthenticationService::open(authority, settings).unwrap()
    }

    pub(crate) fn login(&self, service: &mut AuthenticationService<'_>, username: &str, password: &str) -> Completion {
        let begun = service.begin_login(text(username), text(password), ADDRESS);
        run(service, begun)
    }
}

/// Polls an accepted operation until it is ready, bounded.
pub(crate) fn complete<'h>(service: &mut AuthenticationService<'h>, accepted: &Accepted<'h>) -> Result<Completion, ServiceError> {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        match service.poll(accepted)? {
            Poll::Ready(completion) => return Ok(completion),
            Poll::Pending => {
                assert!(Instant::now() < until, "an operation settled within a minute");
                service.wait(accepted, Duration::from_millis(5));
            }
        }
    }
}

pub(crate) fn run<'h>(service: &mut AuthenticationService<'h>, begun: Result<Begun<'h>, ServiceError>) -> Completion {
    match begun.unwrap() {
        Begun::Done(completion) => completion,
        Begun::Accepted(accepted) => complete(service, &accepted).unwrap(),
    }
}

pub(crate) fn accepted<'h>(begun: Result<Begun<'h>, ServiceError>) -> Accepted<'h> {
    match begun.unwrap() {
        Begun::Accepted(accepted) => accepted,
        Begun::Done(other) => panic!("accepted expected: {other:?}"),
    }
}

pub(crate) fn token(completion: Completion) -> String {
    match completion {
        Completion::SessionIssued(issued) => issued.token.expose().to_owned(),
        other => panic!("no session issued: {other:?}"),
    }
}

pub(crate) fn session(service: &mut AuthenticationService<'_>, token: &str) -> SessionRef {
    service.resolve_session(token).unwrap().expect("a valid session").session
}

fn count(service: &AuthenticationService<'_>, sql: &str) -> i64 {
    service.raw().query_row(sql, [], |row| row.get(0)).unwrap()
}

fn authority_row(service: &AuthenticationService<'_>) -> (i64, Option<String>, Option<String>, Option<String>, String, i64) {
    service
        .raw()
        .query_row(
            "SELECT enabled, operator_username, password_hash, session_secret, csrf_pepper, generation FROM authority",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn heavy_hash(n: u64, r: u32, p: u32, password: &str) -> String {
    let cost = Cost::admit(n, u64::from(r), u64::from(p)).unwrap();
    let salt = [7u8; 16];
    let mut key = [0u8; 64];
    let params = scrypt::Params::new(n.trailing_zeros() as u8, r, p).unwrap();
    scrypt::scrypt(password.as_bytes(), &salt, &params, &mut key).unwrap();
    String::from(super::credentials::encode(cost, &salt, &key).as_str())
}

/// Settles `authority` and asserts that settlement left nothing.
pub(crate) fn settle(mut authority: AuthenticationAuthority) {
    let settlement = authority.settle(deadline());
    assert!(settlement.complete(), "{settlement:?}");
    assert!(authority.release().is_ok(), "releasable once settled");
}

// ---------------------------------------------------------------------------
// Credentials and cryptographic primitives (no storage).

#[test]
fn known_vectors() {
    // RFC 7914 section 12.
    let mut out = [0u8; 64];
    let params = scrypt::Params::new(4, 1, 1).unwrap();
    scrypt::scrypt(b"", b"", &params, &mut out).unwrap();
    assert!(hex(&out).starts_with("77d6576238657b203b19ca42c18a0497f16b4844e3074ae8dfdffa3fede21442"));
    let params = scrypt::Params::new(10, 8, 16).unwrap();
    scrypt::scrypt(b"password", b"NaCl", &params, &mut out).unwrap();
    assert!(hex(&out).starts_with("fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b373162"));
    // RFC 4231 test case 2.
    assert_eq!(
        hex(secrets::hmac_sha256(b"Jefe", b"what do ya want for nothing?").as_slice()),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // RFC 5869 test case 1.
    let ikm = [0x0bu8; 22];
    let salt: Vec<u8> = (0x00..=0x0c).collect();
    let info: Vec<u8> = (0xf0..=0xf9).collect();
    let mut okm = [0u8; 42];
    secrets::hkdf_sha256(&ikm, &salt, &info, &mut okm).unwrap();
    assert_eq!(hex(&okm), "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865");
    assert!(secrets::hkdf_sha256(&ikm, &salt, &info, &mut vec![0u8; 255 * 32 + 1]).is_err());
}

#[test]
fn writer_hashes_round_trip_and_keep_the_encoded_form() {
    let encoded = hash(PASSWORD);
    let fields: Vec<&str> = encoded.split('$').collect();
    assert_eq!(&fields[..4], ["scrypt", "16384", "8", "1"]);
    assert_eq!((fields[4].len(), fields[5].len()), (24, 88));
    let Encoded::Usable { cost, salt, key } = decode(&encoded) else { panic!("usable") };
    assert_eq!((cost, salt.len(), key.len()), (Cost::WRITER, 16, 64));
    assert_ne!(hash(PASSWORD), encoded, "a fresh salt each time");
    let verify = |password: &str| Verifier::new(text(password), &encoded).verify();
    assert_eq!(verify(PASSWORD), Verified::Match);
    assert_eq!(verify(" correct horse battery staple"), Verified::Mismatch);
    assert_eq!(Verifier::new(CredentialText::Absent, &encoded).verify(), Verified::Unusable);
}

#[test]
fn zero_decoded_keys_and_refused_parameters_never_verify() {
    // Node derives and compares zero bytes for these, accepting any
    // password (the reference records it); they are refused here.
    for encoded in ["scrypt$16$1$1$AAAA$!!!!", "scrypt$16$1$1$AAAA$====", "scrypt$16$1$1$AAAA$Q"] {
        assert!(matches!(decode(encoded), Encoded::EmptyKey), "{encoded}");
        assert_eq!(Verifier::new(text("anything"), encoded).verify(), Verified::Unusable);
    }
    // RustCrypto alone would accept these or overflow on them.
    assert_eq!(Cost::admit(65536, 1, 1), Err(ParameterRefusal::Memory), "N < 2^(16 r)");
    assert_eq!(Cost::admit(65536, 8, 1), Err(ParameterRefusal::Memory), "maxmem: 128 r (N + p + 2) > 64 MiB");
    assert!(Cost::admit(65536, 7, 1).is_ok() && Cost::admit(16384, 8, 4).is_ok());
    assert_eq!(Cost::admit(16, 65536, 65536), Err(ParameterRefusal::Memory), "r * p beyond 32 bits");
    assert_eq!(Cost::admit(u64::MAX, u64::MAX, u64::MAX), Err(ParameterRefusal::NotUint32));
    assert_eq!(Cost::admit(16000, 8, 1), Err(ParameterRefusal::Cost));
    assert!(Cost::admit(131072, 3, 1).is_ok());
    assert!(matches!(decode("scrypt$16384$8$99999999999999999999999$AAAA$AAAA"), Encoded::Refused(ParameterRefusal::NotUint32)));
    assert!(matches!(decode("scrypt$016384$8$1$AAAA$AAAA"), Encoded::Invalid));
}

#[test]
fn usernames_and_new_passwords_follow_javascript() {
    let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    assert_eq!(normalize_username(&text("  Operator.One\u{3000}")), units("operator.one"));
    assert_eq!(normalize_username(&text("\u{212A}elvin")), units("kelvin"));
    assert_eq!(normalize_username(&text("\u{0391}\u{03A3}")), units("\u{03B1}\u{03C2}"), "Final_Sigma");
    assert_eq!(normalize_username(&CredentialText::from_units(vec![0x03A3, 0xD800, 0x03A3])), vec![0x03C3, 0xD800, 0x03C3]);
    assert_eq!(normalize_username(&CredentialText::Absent), Vec::<u16>::new());
    assert!(!valid_username(&text("\u{0085}abc")), "U+0085 is not JavaScript whitespace");
    assert!(valid_username(&text("\u{FEFF}abc")));
    for (name, valid) in [("a", true), ("ab", false), ("abc", true), ("a-", false), ("a_b", true)] {
        assert_eq!(valid_username(&text(name)), valid, "{name}");
    }
    assert!(valid_username(&text(&"a".repeat(64))) && !valid_username(&text(&"a".repeat(65))));
    let problems = |p: CredentialText, c: CredentialText| new_password_problems(&p, &c);
    assert_eq!(problems(text(&"\u{1F600}".repeat(6)), text(&"\u{1F600}".repeat(6))), vec![], "twelve code units");
    assert_eq!(problems(text(" eleven+one!"), text(" eleven+one!")), vec![PasswordProblem::EdgeWhitespace]);
    assert_eq!(problems(text("short"), text("shorT")), vec![PasswordProblem::TooShort, PasswordProblem::Mismatch]);
    assert_eq!(problems(CredentialText::Absent, CredentialText::Absent), vec![PasswordProblem::TooShort]);
    assert_eq!(problems(CredentialText::Other, CredentialText::Other), vec![PasswordProblem::TooShort, PasswordProblem::Mismatch]);
    let lone = CredentialText::from_units(vec![0x61, 0xD800, 0x62]);
    assert_eq!(utf8_bytes(lone.units().unwrap()).as_slice(), b"a\xEF\xBF\xBDb");
    assert_eq!(utf8_len(lone.units().unwrap()), 5);
    assert_eq!(node_base64(&"QU JD\nRA==".encode_utf16().collect::<Vec<_>>()).as_slice(), b"ABCD");
}

#[test]
fn secret_representations() {
    let token = secrets::session_token().unwrap();
    let csrf = secrets::csrf_secret().unwrap();
    let secret = secrets::session_secret().unwrap();
    let url = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    assert!(token.expose().len() == 43 && url(token.expose()));
    assert!(csrf.expose().len() == 43 && url(csrf.expose()) && csrf != token);
    assert!(secret.expose().len() == 64 && secret.expose().bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    let id = secrets::session_id(token.expose(), secret.expose());
    assert_eq!(id.len(), 64);
    assert_eq!(pepper::text_key(PEPPER), PEPPER.as_bytes());
    assert_eq!(hex(pepper::decoded(PEPPER).unwrap().as_slice()), PEPPER);
    assert!(pepper::decoded(&PEPPER.to_uppercase()).is_none());
    fault::arm(Fault::RandomFails);
    assert!(secrets::session_token().is_err(), "no fallback when the kernel source fails");
}

#[test]
fn diagnostics_reveal_no_secret() {
    let encoded = hash(PASSWORD);
    let token = secrets::session_token().unwrap();
    let rendered = [
        format!("{:?}", text(PASSWORD)),
        format!("{:?}", Verifier::new(text(PASSWORD), &encoded)),
        format!("{:?}", decode(&encoded)),
        format!("{token:?}"),
        format!("{:?}", Hasher::new(text(PASSWORD))),
    ];
    let salt = encoded.split('$').nth(4).unwrap();
    for line in &rendered {
        for secret in [PASSWORD, encoded.as_str(), salt, token.expose()] {
            assert!(!line.contains(secret), "{line}");
        }
    }
}

#[test]
fn inspection_sizes_what_decoding_holds_without_allocating() {
    let encoded = hash(PASSWORD);
    let Inspected::Usable { cost, salt, key } = inspect(&encoded) else { panic!("usable") };
    assert_eq!((cost, salt, key), (Cost::WRITER, 16, 64));
    for encoded in [
        "scrypt$16$1$1$AAAA$!!!!",
        "scrypt$16$1$1$AAAA$====",
        "scrypt$16$1$1$AAAA$Q",
        "scrypt$16$1$1$QU JD\nRA==$QU JD\nRA=",
        "scrypt$16$1$1$\u{e9}=$A=B=",
        "scrypt$16384$8$99999999999999999999999$AAAA$AAAA",
        "scrypt$016384$8$1$AAAA$AAAA",
        "scrypt$16$1$1$AAAA",
        "scrypt$16$1$1$AAAA$AAAA$",
        "",
    ] {
        let agrees = match (inspect(encoded), decode(encoded)) {
            (Inspected::Usable { cost: a, salt, key, .. }, Encoded::Usable { cost: b, salt: s, key: k }) => {
                a == b && salt == s.len() && key == k.len()
            }
            (Inspected::Invalid, Encoded::Invalid) | (Inspected::EmptyKey, Encoded::EmptyKey) => true,
            (Inspected::Refused(a), Encoded::Refused(b)) => a == b,
            _ => false,
        };
        assert!(agrees, "{encoded:?}");
    }
}

// ---------------------------------------------------------------------------
// Throttling: identity-bound, nonblocking claims.

#[test]
fn throttle_delays_resets_and_evicts() {
    let time = Arc::new(AtomicI64::new(T0));
    let source = time.clone();
    let mut throttle = LoginThrottle::new(Arc::new(move || source.load(Ordering::SeqCst)));
    let key = |name: &str| Key::new(&text(name), ADDRESS);
    let limited = |throttle: &mut LoginThrottle, name: &str| match throttle.claim(&key(name), 1) {
        Claimed::Held { limited } => limited,
        Claimed::Contended => panic!("uncontended"),
    };
    let mut delays = Vec::new();
    for _ in 0..7 {
        assert_eq!(limited(&mut throttle, "Operator"), None);
        delays.push(throttle.fail(&key("operator"), 1).unwrap().0);
        time.fetch_add(30_000, Ordering::SeqCst);
    }
    assert_eq!(delays, [1000, 2000, 4000, 8000, 16000, 30000, 30000]);
    assert_eq!(limited(&mut throttle, " operator "), None);
    throttle.fail(&key("operator"), 1).unwrap();
    assert_eq!(limited(&mut throttle, "OPERATOR"), Some(30_000), "limited attempts add no failure");
    assert!(throttle.abandon(&key("operator"), 1));
    assert_eq!(limited(&mut throttle, "OPERATOR"), Some(30_000));
    assert!(throttle.abandon(&key("operator"), 1));
    time.fetch_add(30_000, Ordering::SeqCst);
    assert_eq!(limited(&mut throttle, "operator"), None);
    assert!(throttle.succeed(&key("operator"), 1));
    assert_eq!(throttle.size(), 0, "success resets");
    for i in 0..600 {
        let name = format!("user{i}");
        limited(&mut throttle, &name);
        throttle.fail(&key(&name), 1).unwrap();
    }
    assert_eq!(throttle.size(), 512);
    assert_eq!(limited(&mut throttle, "user87"), None, "oldest evicted");
    throttle.abandon(&key("user87"), 1);
    assert!(limited(&mut throttle, "user88").is_some());
    throttle.abandon(&key("user88"), 1);
    time.fetch_add(10 * 60 * 1000, Ordering::SeqCst);
    assert_eq!(throttle.size(), 0, "records expire ten minutes after their last failure");
    assert_eq!(throttle.claims(), 0);
}

#[test]
fn claims_are_bound_to_their_operation_and_never_wait() {
    let mut throttle = LoginThrottle::new(Arc::new(|| T0));
    let key = Key::new(&text("operator"), ADDRESS);
    assert_eq!(throttle.claim(&key, 1), Claimed::Held { limited: None });
    assert_eq!(throttle.claim(&Key::new(&text("someone"), ADDRESS), 2), Claimed::Held { limited: None }, "independent keys proceed");
    let started = Instant::now();
    assert_eq!(throttle.claim(&Key::new(&text("OPERATOR"), ADDRESS), 3), Claimed::Contended, "answered at once");
    assert!(started.elapsed() < Duration::from_millis(50));
    // Only the holder can settle the claim.
    assert_eq!(throttle.fail(&key, 3), None);
    assert!(!throttle.succeed(&key, 3) && !throttle.abandon(&key, 3));
    assert!(throttle.holds(&key, 1));
    assert_eq!(throttle.fail(&key, 1), Some((1000, 1)));
    assert_eq!(throttle.claim(&key, 3), Claimed::Held { limited: Some(1000) }, "it checks after the earlier failure");
    assert!(throttle.abandon(&key, 3) && throttle.abandon(&Key::new(&text("someone"), ADDRESS), 2));
    assert_eq!(throttle.claims(), 0);
}

// ---------------------------------------------------------------------------
// The service.

#[test]
fn sessions_persist_across_reopening_until_their_fixed_expiry() {
    let h = Harness::new(true);
    let authority = h.authority();
    let settings = Settings::new(1).unwrap();
    let mut service = h.service(&authority, settings);
    let issued = token(h.login(&mut service, " Operator.One ", PASSWORD));
    let resolved = service.resolve_session(&issued).unwrap().unwrap();
    assert_eq!(resolved.operator_username, USERNAME);
    assert_eq!(resolved.csrf_secret.expose().len(), 43, "an independent Base64url CSRF secret");
    assert_ne!(resolved.csrf_secret.expose(), issued);
    assert!((super::throttle::system_clock())() > T0, "the production clock is Date.now's");
    let expiry = T0 + 60 * 60 * 1000;
    assert_eq!(resolved.expires_at, iso_timestamp(expiry).unwrap());
    service.close().unwrap();
    settle(authority);

    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    h.at(expiry - 1);
    assert!(service.resolve_session(&issued).unwrap().is_some(), "persistent, and never renewed");
    assert_eq!(service.resolve_session(&issued).unwrap().unwrap().expires_at, iso_timestamp(expiry).unwrap());
    h.at(expiry);
    assert!(service.resolve_session(&issued).unwrap().is_none(), "refused once expires_at <= now");
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 0, "an expired session found is removed");
    assert!(service.resolve_session("").unwrap().is_none());
    assert!(service.resolve_session("not-a-token").unwrap().is_none());
    assert!(Settings::new(0).is_none() && Settings::new(721).is_none() && Settings::new(720).is_some());
    service.close().unwrap();
    settle(authority);
}

#[test]
fn cleanup_runs_on_cadence_and_expiry_never_depends_on_it() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::new(1).unwrap());
    let a = token(h.login(&mut service, USERNAME, PASSWORD));
    let b = token(h.login(&mut service, USERNAME, PASSWORD));
    // A malformed expiry is never valid.
    service.raw().execute("UPDATE sessions SET expires_at = 'not a timestamp' WHERE id = (SELECT max(id) FROM sessions)", []).unwrap();
    let valid = [a.as_str(), b.as_str()].map(|t| service.resolve_session(t).unwrap().is_some());
    assert_eq!(valid.iter().filter(|v| **v).count(), 1);
    let fresh = token(h.login(&mut service, USERNAME, PASSWORD));
    h.at(T0 + 2 * 60 * 60 * 1000);
    fault::arm(Fault::CleanupFails);
    assert!(service.resolve_session(&fresh).unwrap().is_none(), "expired despite a failed sweep");
    // The failed sweep did not advance the schedule: it is still due, and
    // the owner's driving does not retry it before the next command.
    service.raw().execute("UPDATE sessions SET expires_at = '2000-01-01T00:00:00.000Z'", []).unwrap();
    assert_eq!(service.maintain(), Maintained::Deferred);
    assert!(count(&service, "SELECT count(*) FROM sessions") > 0);
    // The next command attempts it again and removes every expired row;
    // only then does the schedule advance.
    assert!(service.resolve_session("other").unwrap().is_none());
    assert_eq!(count(&service, "SELECT count(*) FROM sessions WHERE expires_at <= '2000-01-01T00:00:00.000Z'"), 0);
    assert_eq!(service.maintain(), Maintained::NotDue);
    h.at(T0 + 2 * 60 * 60 * 1000 + CLEANUP_INTERVAL_MS);
    assert_eq!(service.maintain(), Maintained::Swept(0));
    service.close().unwrap();
    settle(authority);
}

/// What the ledger holds of the two authentication dimensions.
fn held(authority: &AuthenticationAuthority) -> [Need; 2] {
    [authority.ledger().in_use(Resource::Authentication), authority.ledger().in_use(Resource::AuthenticationSettlement)]
}

/// Takes every ordinary unit of both dimensions still free.
fn exhaust(authority: &AuthenticationAuthority) -> Vec<Reservation> {
    let mut taken = Vec::new();
    for resource in [Resource::Authentication, Resource::AuthenticationSettlement] {
        while let Ok(reservation) = authority.ledger().reserve(Class::Ordinary, &[(resource, Need::new(1, 1))]) {
            taken.push(reservation);
        }
    }
    taken
}

/// R3-F04: due cleanup under ordinary saturation, its standing maintenance
/// reservation, no advancement without an established removal, and the
/// uncertain sweep's settlement.
#[test]
fn due_cleanup_removes_expired_rows_within_standing_maintenance_while_ordinary_capacity_is_exhausted() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::new(1).unwrap());
    // Established: one unit of each dimension is the standing maintenance
    // reservation.
    let standing = held(&authority);
    assert_eq!((standing[0].count, standing[1].count), (1, 1), "{standing:?}");
    for _ in 0..3 {
        drop(h.login(&mut service, USERNAME, PASSWORD));
    }
    let live = token(h.login(&mut service, USERNAME, PASSWORD));
    // The first sweep is due from the start; nothing has expired yet.
    assert_eq!(service.maintain(), Maintained::Swept(0));
    assert_eq!(service.maintain(), Maintained::NotDue);
    // Two hours later every session has expired; a sweep is due.
    h.at(T0 + 2 * 60 * 60 * 1000);
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 4);
    // Every ordinary unit of both dimensions is taken.
    let taken = exhaust(&authority);
    assert!(!taken.is_empty());
    let saturated = held(&authority);
    assert!(authority.ledger().reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(1, 1))]).is_err());
    // The owner's driving sweeps within the standing reservation: the
    // expired rows are actually removed, and nothing more is reserved.
    assert_eq!(service.maintain(), Maintained::Swept(4));
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 0);
    assert_eq!(held(&authority), saturated, "no fresh admission");
    assert_eq!(service.maintain(), Maintained::NotDue, "established: the schedule advanced");
    // A lookup is still refused for capacity: only the sweep progressed.
    assert!(matches!(service.resolve_session(&live), Err(ServiceError::Capacity { never: false, .. })));
    // A failed sweep leaves it due: not advanced, deferred until a command,
    // whose own sweep then removes the rows even though the command itself
    // is refused for capacity.
    h.at(T0 + 2 * 60 * 60 * 1000 + CLEANUP_INTERVAL_MS);
    let expire = |service: &AuthenticationService<'_>| {
        service
            .raw()
            .execute(
                "INSERT INTO sessions (id, operator_username, csrf_secret, created_at, expires_at, generation)
                 SELECT printf('%064x', n + abs(random() % 1000000) * 16), ?1, 'csrf', '2000-01-01T00:00:00.000Z', '2000-01-01T00:00:00.000Z', 1
                 FROM (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3)",
                [USERNAME],
            )
            .unwrap()
    };
    assert_eq!(expire(&service), 3);
    fault::arm(Fault::CleanupFails);
    assert_eq!(service.maintain(), Maintained::Failed);
    assert_eq!(service.maintain(), Maintained::Deferred);
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 3, "nothing removed, schedule not advanced");
    assert!(matches!(service.resolve_session("absent"), Err(ServiceError::Capacity { never: false, .. })));
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 0, "the command's due sweep removed them");
    assert_eq!(held(&authority), saturated);
    // An uncertain sweep: its settlement is lent from the maintenance
    // reservation into custody, reconciled before further use, and returned;
    // the schedule advances only once the removal is established.
    h.at(T0 + 2 * 60 * 60 * 1000 + 2 * CLEANUP_INTERVAL_MS);
    assert_eq!(expire(&service), 3);
    fault::arm(Fault::BodyFails);
    storage_fault::arm(storage_fault::Fault::RollbackFails);
    assert_eq!(service.maintain(), Maintained::Uncertain);
    assert_eq!(authority.uncertain(), 1);
    assert_eq!(held(&authority), saturated, "the uncertain sweep holds the standing settlement, nothing fresh");
    // Still due: reconciliation establishes the outcome, then the sweep
    // runs again if the removal did not apply.
    let swept = service.maintain();
    assert!(matches!(swept, Maintained::Swept(_)), "{swept:?}");
    assert_eq!(authority.uncertain(), 0);
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 0);
    assert_eq!(held(&authority), saturated);
    assert_eq!(service.maintain(), Maintained::NotDue);
    drop(taken);
    assert_eq!(held(&authority), standing);
    service.close().unwrap();
    settle(authority);
}

/// A ledger of the three authentication dimensions with these totals and
/// no protected share.
fn ledger_of(authentication: Need, computations: Need, settlement: Need) -> Arc<Ledger> {
    let capacity = |total| Capacity { total, protected: Need::default() };
    Arc::new(Ledger::new(
        Capacities::new([
            (Resource::Authentication, capacity(authentication)),
            (Resource::CredentialComputations, capacity(computations)),
            (Resource::AuthenticationSettlement, capacity(settlement)),
        ]),
        || {},
    ))
}

/// A valid historical credential's encoded form with `salt_bytes` of salt;
/// its key is not derived (nothing here verifies it).
fn historical(n: u64, r: u32, salt_bytes: usize) -> String {
    let cost = Cost::admit(n, u64::from(r), 1).unwrap();
    String::from(super::credentials::encode(cost, &vec![0x5a; salt_bytes], &[0x3c; 64]).as_str())
}

/// R3-F03: refusals are classified against complete unavoidable
/// simultaneous demand: operation demand beyond what can ever fit beside the
/// standing and kept headroom is a resource limit even when the increment
/// alone fits; only releasable occupancy is reported as in use; an
/// installation whose authority or stored credential cannot be served is
/// refused as its incompatibility and preserved unchanged.
#[test]
fn refusals_are_classified_against_complete_simultaneous_demand() {
    const MIB: u64 = 1024 * 1024;
    let h = Harness::new(true);
    // The standing this installation keeps, measured on an ample ledger.
    let probe = h.authority();
    let standing = probe.standing_beside();
    settle(probe);
    // One MiB beside the standing; credential work keeps 512 KiB free.
    let headroom = Headroom { operations: Need::new(1, MIB / 2), settlement: Need::new(1, 4096) };
    let ledger = ledger_of(Need::new(8, standing.bytes + MIB), Need::new(2, FIXTURE_CHILD_BYTES), Need::new(8, MIB));
    let authority = h.authority_in(Arc::clone(&ledger), headroom).map_err(|(_, e)| e).unwrap();
    let mut service = h.service(&authority, Settings::default());
    let idle = held(&authority);
    // A 175,000-unit password: its parent need (about 700 KB) fits the
    // capacity on its own and beside the standing, but never beside the
    // standing and the kept headroom: a resource limit of this operation,
    // not contention. The same bytes for a short operation are served.
    let long = "p".repeat(175_000);
    assert!(ledger.check(Class::Ordinary, &[(Resource::Authentication, Need::new(1, 700_000))]).is_ok(), "the increment alone fits");
    let refused = service.begin_login(text(USERNAME), text(&long), ADDRESS).unwrap_err();
    assert_eq!(refused, ServiceError::Capacity { resource: Resource::Authentication, never: true });
    assert_eq!(held(&authority), idle, "nothing taken");
    assert!(service.resolve_session(&"t".repeat(700_000)).unwrap().is_none(), "a short operation of those bytes is served");
    // Releasable occupancy: the same small login is in use while unrelated
    // work holds the rest, and admitted once it is released.
    let unrelated = ledger.reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(1, MIB - 32 * 1024))]).unwrap();
    let busy = service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS).unwrap_err();
    assert_eq!(busy, ServiceError::Capacity { resource: Resource::Authentication, never: false });
    drop(unrelated);
    assert!(matches!(h.login(&mut service, USERNAME, PASSWORD), Completion::SessionIssued(_)));
    assert_eq!(held(&authority), idle);
    service.close().unwrap();
    settle(authority);
    // An installation whose smallest credential operation can never keep
    // the headroom beside its standing: its required operations cannot fit,
    // so it is refused normal establishment as its incompatibility (C4-D03),
    // distinct from an operation's own limit, and handed back unchanged.
    let tight = ledger_of(Need::new(8, standing.bytes + MIB / 4), Need::new(2, FIXTURE_CHILD_BYTES), Need::new(8, MIB));
    let (installation, error) = h.authority_in(tight, headroom).map(|_| ()).unwrap_err();
    assert_eq!(error, ServiceError::Unsupported { resource: Resource::Authentication });
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })));
    drop(installation);
    // An installation whose standing cannot be held at all: refused at
    // establishment, the installation handed back unchanged.
    let starved = ledger_of(Need::new(8, standing.bytes / 2), Need::new(2, FIXTURE_CHILD_BYTES), Need::new(8, MIB));
    let (installation, error) = h.authority_in(starved, Headroom::default()).map(|_| ()).unwrap_err();
    assert_eq!(error, ServiceError::Unsupported { resource: Resource::Authentication });
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })));
    drop(installation);
}

/// R3-F03 with exceptional valid historical credentials: an authority whose
/// settlement or computation can never fit is the installation's resource
/// incompatibility (never damage, an invalid credential or contention), the
/// stored authority is preserved, and an envelope that fits serves it.
#[test]
fn exceptional_historical_authorities_are_classified_and_preserved() {
    // A 100,000-byte salt: about 133 KB of stored text, so one settlement
    // (four authorities) needs about 534 KB.
    let large = historical(16, 1, 100_000);
    let h = Harness::with_hash(true, large.clone());
    let narrow = ledger_of(Need::new(8, 64 * 1024 * 1024), Need::new(2, FIXTURE_CHILD_BYTES), Need::new(8, 256 * 1024));
    let (installation, error) = h.authority_in(narrow, Headroom::default()).map(|_| ()).unwrap_err();
    assert_eq!(error, ServiceError::Unsupported { resource: Resource::AuthenticationSettlement });
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })), "neither damaged nor discarded");
    drop(installation);
    let wide = ledger_of(Need::new(8, 64 * 1024 * 1024), Need::new(2, FIXTURE_CHILD_BYTES), Need::new(8, 4 * 1024 * 1024));
    let authority = h.authority_in(wide, Headroom::default()).map_err(|(_, e)| e).unwrap();
    let mut service = h.service(&authority, Settings::default());
    assert_eq!(authority_row(&service).2.as_deref(), Some(large.as_str()), "the stored credential is unchanged");
    let (text_bytes, _, _) = service.sizing();
    assert!(text_bytes > 133_000, "{text_bytes}");
    service.close().unwrap();
    settle(authority);
    // A historical credential whose KDF working set (N=65536, r=7: 56 MiB)
    // exceeds the computation capacity: computation alone is incompatible,
    // and the installation is refused normal establishment (C4-D03) before
    // any child starts, its credential kept; see
    // `incompatible_installations_are_refused_normal_establishment_and_keep_recovery`.
    let costly = Harness::with_hash(true, historical(65_536, 7, 16));
    let small = ledger_of(Need::new(8, 64 * 1024 * 1024), Need::new(2, 32 * 1024 * 1024), Need::new(8, 1024 * 1024));
    let (installation, error) = costly.authority_in(small, Headroom::default()).map(|_| ()).unwrap_err();
    assert_eq!(error, ServiceError::Unsupported { resource: Resource::CredentialComputations });
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })));
    drop(installation);
}

pub(crate) const NEW_PASSWORD: &str = "an entirely new passphrase";

/// Takes every ordinary unit and every ordinary byte of both dimensions
/// still free: nothing at all is left to fresh admission.
fn exhaust_all(authority: &AuthenticationAuthority) -> Vec<Reservation> {
    let mut taken = exhaust(authority);
    let ledger = authority.ledger();
    for resource in [Resource::Authentication, Resource::AuthenticationSettlement] {
        let capacity = ledger.capacities().get(resource);
        let free = capacity.total.bytes - capacity.protected.bytes - ledger.in_use(resource).bytes;
        taken.push(ledger.reserve(Class::Ordinary, &[(resource, Need::new(0, free))]).unwrap());
        assert!(ledger.reserve(Class::Ordinary, &[(resource, Need::new(0, 1))]).is_err());
    }
    taken
}

/// C4-D01 (R4-F01): operations accepted before an authority-changing
/// operation that grows the authority complete after it commits, with every
/// ordinary unit of both dimensions taken and no fresh admission: their
/// covers were raised, with their reservations, before the transition was
/// accepted, and the transition's entitlement joins the standing. Concurrent
/// accepted operations, an uncertain logout's protected settlement and the
/// maintenance reservation coexist with them.
#[test]
fn accepted_operations_complete_after_the_authority_grows_with_ordinary_capacity_exhausted() {
    // A valid historical credential two characters shorter than the
    // writer's: the change grows the stored authority.
    let h = Harness::with_hash(true, heavy_hash(1024, 1, 1, PASSWORD));
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::new(1).unwrap());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &issued);
    let revoked = token(h.login(&mut service, USERNAME, PASSWORD));
    let (opening, before) = (authority.standing().1, service.sizing().0);
    // Two logins of one key: the first computes, the second waits for the
    // key without having read anything. The second presents the new
    // password, which only the changed authority holds.
    let first = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    let second = accepted(service.begin_login(text(USERNAME), text(NEW_PASSWORD), ADDRESS));
    let unread = held(&authority);
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD)));
    let accepted_all = held(&authority);
    assert!(accepted_all[0].bytes > unread[0].bytes && accepted_all[1].bytes > unread[1].bytes);
    // An uncertain logout: its settlement is in custody.
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(logout) = service.logout(&revoked).unwrap() else { panic!("uncertain") };
    // Every ordinary unit and byte of both dimensions still free is taken.
    let taken = exhaust_all(&authority);
    let saturated = held(&authority);
    // Protected settlement first: the logout's outcome is established from
    // its own settlement.
    assert!(matches!(service.resolve(&logout).unwrap(), Resolution::Applied(Completion::LoggedOut(true))));
    // The change commits the writer's credential: the authority grows, and
    // its entitlement joins the standing, which now holds room for it.
    assert!(matches!(complete(&mut service, &change).unwrap(), Completion::PasswordChanged));
    let after = service.sizing().0;
    assert!(after > before && opening == before, "the authority grew: {before} -> {after}");
    assert_eq!(authority.standing().1, after, "the standing holds the grown authority, from the change's entitlement");
    assert!(held(&authority)[0].bytes <= saturated[0].bytes, "no fresh admission");
    // The first, prepared against the old authority, is superseded; the
    // second reads the grown authority within its raised cover and its
    // credential verifies: a session is issued.
    assert!(matches!(complete(&mut service, &first).unwrap(), Completion::Refused(Refusal::Superseded)));
    // Past the throttle's delay for the superseded attempt.
    h.at(T0 + 2_000);
    assert!(matches!(complete(&mut service, &second).unwrap(), Completion::SessionIssued(_)));
    assert!(held(&authority)[0].bytes <= saturated[0].bytes && held(&authority)[1].bytes <= saturated[1].bytes, "no fresh admission");
    drop((first, second, change, taken));
    // The standing keeps the entitlement for as long as the authority lives.
    let idle = held(&authority);
    assert_eq!(idle[0], authority.standing_beside(), "everything but the standing returned");
    service.close().unwrap();
    settle(authority);
}

/// C4-D01: admission never promises more completion capacity than it holds.
/// A transition is accepted only together with the top-ups every
/// outstanding unread operation needs for its growth; when they do not fit,
/// it is refused as new work and the outstanding operations keep exactly
/// what they hold.
#[test]
fn transitions_reserve_the_growth_of_outstanding_operations_before_acceptance() {
    let h = Harness::with_hash(true, heavy_hash(1024, 1, 1, PASSWORD));
    // What the change reserves alone, measured on its own.
    let probe = h.authority();
    let mut service = h.service(&probe, Settings::default());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &issued);
    let idle = held(&probe);
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD)));
    let alone = held(&probe);
    let own = [alone[0].bytes - idle[0].bytes, alone[1].bytes - idle[1].bytes];
    drop(change);
    service.close().unwrap();
    settle(probe);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let initiating = session(&mut service, &issued);
    let first = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    let second = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    let outstanding = held(&authority);
    // Exactly what the change needs alone stays free in both dimensions.
    let ledger = authority.ledger();
    let free = |resource: Resource, index: usize| {
        let capacity = ledger.capacities().get(resource).total;
        Need::new(0, capacity.bytes - outstanding[index].bytes - own[index])
    };
    let unrelated =
        ledger.reserve(Class::Ordinary, &[(Resource::Authentication, free(Resource::Authentication, 0)), (Resource::AuthenticationSettlement, free(Resource::AuthenticationSettlement, 1))]).unwrap();
    let refused = service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD)).unwrap_err();
    assert!(matches!(refused, ServiceError::Capacity { never: false, .. }), "{refused:?}");
    assert_eq!(held(&authority), [outstanding[0].plus(unrelated.holds(Resource::Authentication)), outstanding[1].plus(unrelated.holds(Resource::AuthenticationSettlement))], "nothing taken, nothing promised");
    drop(unrelated);
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD)));
    let with = held(&authority);
    assert!(with[0].bytes > outstanding[0].bytes + own[0], "the change reserved the second's top-up beside its own");
    assert!(with[1].bytes > outstanding[1].bytes + own[1]);
    assert!(matches!(complete(&mut service, &change).unwrap(), Completion::PasswordChanged));
    drop(first);
    assert!(matches!(complete(&mut service, &second).unwrap(), Completion::Refused(Refusal::LoginFailed)), "the old password no longer verifies");
    drop((second, change));
    service.close().unwrap();
    settle(authority);
}

/// C4-D02 (R4-F02): an authority-changing operation commits only an
/// authority that can operate within the envelope. A disabled authority is
/// enabled with native credentials and a smaller historical credential
/// replaced by the writer's, both reopened and used afterwards; a resulting
/// authority whose standing or credential computation could not fit is
/// refused before acceptance with the durable authority kept; an uncertain
/// replacement keeps its entitlement until reconciliation establishes it.
#[test]
fn authority_changes_commit_only_authorities_that_can_operate() {
    const MIB: u64 = 1024 * 1024;
    // Disabled to native credentials.
    let h = Harness::new(false);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let opening = authority.standing().1;
    let begun = service.begin_enable(text("New.Operator"), text(NEW_PASSWORD), text(NEW_PASSWORD));
    assert!(matches!(run(&mut service, begun), Completion::Enabled));
    let enabled = service.sizing().0;
    assert!(enabled > opening, "the session secret joined the authority");
    assert_eq!(authority.standing().1, enabled, "the standing holds room for the enabled authority");
    service.close().unwrap();
    settle(authority);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let row = authority_row(&service);
    assert_eq!((row.0, row.1.as_deref()), (1, Some("new.operator")));
    assert!(matches!(h.login(&mut service, "new.operator", NEW_PASSWORD), Completion::SessionIssued(_)));
    service.close().unwrap();
    settle(authority);
    // A smaller historical credential to the writer's.
    let h = Harness::with_hash(true, heavy_hash(1024, 1, 1, PASSWORD));
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &issued);
    let begun = service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD));
    assert!(matches!(run(&mut service, begun), Completion::PasswordChanged));
    service.close().unwrap();
    settle(authority);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    assert!(authority_row(&service).2.unwrap().starts_with("scrypt$16384$8$1$"));
    // Repeated changes keep the standing where it is: it follows the
    // largest authority, never the number of changes.
    let kept = (authority.standing_beside(), authority.standing().1);
    for (current, next) in [(NEW_PASSWORD, PASSWORD), (PASSWORD, NEW_PASSWORD)] {
        let issued = token(h.login(&mut service, USERNAME, current));
        let initiating = session(&mut service, &issued);
        let begun = service.begin_password_change(&initiating, text(current), text(next), text(next));
        assert!(matches!(run(&mut service, begun), Completion::PasswordChanged));
        assert_eq!((authority.standing_beside(), authority.standing().1), kept);
    }
    let issued = token(h.login(&mut service, USERNAME, NEW_PASSWORD));
    let initiating = session(&mut service, &issued);
    let (text_bytes, _, operation) = service.sizing();
    let standing = authority.standing_beside();
    service.close().unwrap();
    settle(authority);
    // Insufficient resulting standing: the installation operates (its
    // standing, a short operation and its smallest login fit), but the
    // standing and smallest login of the authority a change could produce
    // do not. Refused before acceptance as that change's limit; nothing
    // taken; the durable credential kept and still served.
    let smallest = super::service::login_bytes(0, 0, Key::bound(&CredentialText::Absent, ""), 0, text_bytes).unwrap() + operation;
    let tight = ledger_of(Need::new(8, standing.bytes + smallest + 600), Need::new(2, FIXTURE_CHILD_BYTES), Need::new(8, MIB));
    let authority = h.authority_in(Arc::clone(&tight), Headroom::default()).map_err(|(_, e)| e).unwrap();
    let mut service = h.service(&authority, Settings::default());
    let stored = authority_row(&service);
    let idle = held(&authority);
    let refused = service.begin_password_change(&initiating, text(NEW_PASSWORD), text(PASSWORD), text(PASSWORD)).unwrap_err();
    assert_eq!(refused, ServiceError::Capacity { resource: Resource::Authentication, never: true });
    assert_eq!(held(&authority), idle);
    assert_eq!(authority_row(&service), stored, "the durable authority is kept");
    assert!(service.resolve_session(&issued).unwrap().is_some(), "and still served");
    service.close().unwrap();
    settle(authority);
    // Insufficient resulting computation: a cheap historical credential the
    // computation capacity verifies, the writer's it never could. Logins
    // are served; a change to the writer's credential is refused.
    let cheap = Harness::with_hash(true, heavy_hash(16, 1, 1, PASSWORD));
    let narrow = ledger_of(Need::new(8, 64 * MIB), Need::new(2, FIXTURE_PROCESS_BYTES + 4 * MIB), Need::new(8, MIB));
    let authority = cheap.authority_in(narrow, Headroom::default()).map_err(|(_, e)| e).unwrap();
    let mut service = cheap.service(&authority, Settings::default());
    let issued = token(cheap.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &issued);
    let stored = authority_row(&service);
    let refused = service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD)).unwrap_err();
    assert_eq!(refused, ServiceError::Capacity { resource: Resource::CredentialComputations, never: true });
    assert_eq!(authority_row(&service), stored);
    assert_eq!(authority.children(), 0);
    service.close().unwrap();
    settle(authority);
    // An uncertain replacement: its entitlement joins the standing at once
    // (the outcome may be applied) and stays; reconciliation establishes
    // the outcome; settlement completes and the authority reopens.
    let h = Harness::with_hash(true, heavy_hash(1024, 1, 1, PASSWORD));
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let issued = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &issued);
    let opening = authority.standing().1;
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(NEW_PASSWORD), text(NEW_PASSWORD)));
    storage_fault::arm(storage_fault::Fault::CommitUnconfirmed);
    let Completion::Uncertain(uncertain) = complete(&mut service, &change).unwrap() else { panic!("uncertain") };
    let entitled = authority.standing().1;
    assert!(entitled > opening, "what the result needs is kept while the outcome is uncertain");
    assert!(matches!(service.resolve(&uncertain).unwrap(), Resolution::Applied(Completion::PasswordChanged)));
    assert_eq!(authority.standing().1, entitled);
    assert_eq!(entitled, service.sizing().0, "exactly the applied authority");
    drop(change);
    service.close().unwrap();
    settle(authority);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    assert!(matches!(h.login(&mut service, USERNAME, NEW_PASSWORD), Completion::SessionIssued(_)));
    service.close().unwrap();
    settle(authority);
}

/// C4-D03 (R4-F03): an installation whose required authentication
/// operations cannot fit is refused normal establishment, computation-only
/// incompatibility included, with its credentials, sessions and
/// configuration kept and its installation custody handed back; disabled
/// authentication is distinct from enabled authentication with an
/// incompatible credential. An established authority that is found unable
/// to operate on reopening serves recovery, settlement and revocation, never
/// a credential operation or a session resolution.
#[test]
fn incompatible_installations_are_refused_normal_establishment_and_keep_recovery() {
    const MIB: u64 = 1024 * 1024;
    let costly = historical(65_536, 7, 16);
    let small = || ledger_of(Need::new(8, 64 * MIB), Need::new(2, 32 * MIB), Need::new(8, MIB));
    let wide = || ledger_of(Need::new(8, 64 * MIB), Need::new(2, FIXTURE_CHILD_BYTES), Need::new(8, MIB));
    // Computation-only incompatibility: standing, short operations and
    // settlement fit; verifying the stored credential never can.
    let h = Harness::with_hash(true, costly.clone());
    let authority = h.authority_in(wide(), Headroom::default()).map_err(|(_, e)| e).unwrap();
    let service = h.service(&authority, Settings::default());
    service
        .raw()
        .execute(
            "INSERT INTO sessions (id, operator_username, csrf_secret, created_at, expires_at, generation)
             VALUES (printf('%064x', 7), ?1, 'csrf', '2026-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z', 1)",
            [USERNAME],
        )
        .unwrap();
    let stored = authority_row(&service);
    service.close().unwrap();
    settle(authority);
    let ledger = small();
    let (installation, error) = h.authority_in(Arc::clone(&ledger), Headroom::default()).map(|_| ()).unwrap_err();
    assert_eq!(error, ServiceError::Unsupported { resource: Resource::CredentialComputations });
    assert_eq!(ledger.in_use(Resource::Authentication), Need::default(), "nothing held");
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })), "custody handed back, recoverable");
    drop(installation);
    let authority = h.authority_in(wide(), Headroom::default()).map_err(|(_, e)| e).unwrap();
    let service = h.service(&authority, Settings::default());
    assert_eq!(authority_row(&service), stored, "credential, generation and configuration kept, nothing disabled");
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 1, "sessions kept");
    service.close().unwrap();
    settle(authority);
    // Disabled authentication with the same stored credential operates
    // normally: nothing verifies it, enablement derives at the writer's cost.
    let disabled = Harness::with_hash(false, costly.clone());
    let authority = disabled.authority_in(small(), Headroom::default()).map_err(|(_, e)| e).unwrap();
    let mut service = disabled.service(&authority, Settings::default());
    assert!(matches!(disabled.login(&mut service, USERNAME, PASSWORD), Completion::Refused(Refusal::AuthenticationDisabled)));
    service.close().unwrap();
    settle(authority);
    // An established, compatible authority whose stored credential becomes
    // one it cannot verify outside it, with an uncertain logout in custody.
    let h = Harness::new(true);
    let authority = h.authority_in(small(), Headroom::default()).map_err(|(_, e)| e).unwrap();
    let mut service = h.service(&authority, Settings::default());
    let revoked = token(h.login(&mut service, USERNAME, PASSWORD));
    let other = token(h.login(&mut service, USERNAME, PASSWORD));
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(uncertain) = service.logout(&revoked).unwrap() else { panic!("uncertain") };
    service.raw().execute("UPDATE authority SET password_hash = ?1", [&costly]).unwrap();
    drop(service);
    // Reopened: recovery only.
    let mut service = h.service(&authority, Settings::default());
    let unsupported = ServiceError::Unsupported { resource: Resource::CredentialComputations };
    assert!(matches!(service.resolve(&uncertain).unwrap(), Resolution::Applied(Completion::LoggedOut(true))), "reconciliation and delivery");
    assert_eq!(service.maintain(), Maintained::Swept(0), "maintenance");
    assert_eq!(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS).unwrap_err(), unsupported);
    assert_eq!(service.resolve_session(&other).unwrap_err(), unsupported, "never presented as usable");
    assert!(matches!(service.logout(&other).unwrap(), Completion::LoggedOut(true)), "revocation");
    assert!(matches!(service.invalidate_sessions().unwrap(), Completion::Invalidated), "invalidation");
    assert_eq!(authority_row(&service).2.as_deref(), Some(costly.as_str()), "nothing disabled or discarded");
    service.close().unwrap();
    settle(authority);
}

/// The writer's sample credential is sized as every credential the writer
/// derives.
#[test]
fn the_writer_sample_is_sized_as_a_derived_credential() {
    use super::computation::{Request, WRITER_SAMPLE};
    assert_eq!(WRITER_SAMPLE.len(), super::credentials::encoded_len());
    let Inspected::Usable { cost, salt, key } = inspect(WRITER_SAMPLE) else { panic!("usable") };
    assert_eq!((cost, salt, key), (Cost::WRITER, 16, 64));
    let derived = hash(PASSWORD);
    let units: Vec<u16> = PASSWORD.encode_utf16().collect();
    let need = |encoded: &str| Request::Verify { password: &units, encoded }.child_need().total();
    assert_eq!(need(WRITER_SAMPLE), need(&derived));
}

/// C4-D04: every connection configures and verifies the page cache the
/// connection allowance counts (2,048,000 bytes) and cache spilling.
#[test]
fn connections_configure_the_page_cache_explicitly() {
    let h = Harness::new(true);
    let authority = h.authority();
    let service = h.service(&authority, Settings::default());
    let cache: i64 = service.raw().query_row("PRAGMA cache_size", [], |row| row.get(0)).unwrap();
    assert_eq!(cache, -2000);
    assert_eq!(-cache * 1024, 2_048_000);
    let spill: i64 = service.raw().query_row("PRAGMA cache_spill", [], |row| row.get(0)).unwrap();
    assert!(spill > 0, "spilling enabled ({spill} pages)");
    let page: i64 = service.raw().query_row("PRAGMA page_size", [], |row| row.get(0)).unwrap();
    eprintln!("SQLITE cache_size={cache} cache_spill={spill} page_size={page}");
    service.close().unwrap();
    settle(authority);
}

/// The demand formulas' arithmetic is checked: a demand too large to count
/// is never satisfiable, never wrapped.
#[test]
fn demand_arithmetic_is_checked() {
    use super::service::{login_bytes, request_bound, settlement_bytes, times, total};
    assert_eq!(total(&[u64::MAX, 1]), Err(ServiceError::Capacity { resource: Resource::Authentication, never: true }));
    assert_eq!(times(4, u64::MAX / 2), u64::MAX);
    assert_eq!(request_bound(&[u64::MAX], 1), u64::MAX);
    assert_eq!(settlement_bytes(u64::MAX / 3, 0), u64::MAX);
    assert!(login_bytes(0, 0, 0, u64::MAX / 2, 0).is_err());
    // The exact formulas at ordinary sizes.
    assert_eq!(request_bound(&[24], 342), 21 + 342 + 8 + 24);
    assert_eq!(settlement_bytes(342, 100), 4 * 342 + 2 * 256);
    assert_eq!(settlement_bytes(342, 300), 4 * 342 + 2 * 300);
}

#[test]
fn logins_fail_generically_and_verify_even_for_wrong_usernames() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let intruder = accepted(service.begin_login(text("intruder"), text(PASSWORD), ADDRESS));
    assert_eq!(authority.children(), 1, "the password is verified whatever the username");
    assert!(matches!(complete(&mut service, &intruder).unwrap(), Completion::Refused(Refusal::LoginFailed)));
    let observed = authority.observations();
    assert!(observed[0].child_bytes >= Cost::WRITER.working_bytes() + FIXTURE_PROCESS_BYTES, "the KDF working set is reserved");
    drop(intruder);
    assert!(matches!(h.login(&mut service, USERNAME, "wrong password!"), Completion::Refused(Refusal::LoginFailed)));
    assert!(matches!(
        h.login(&mut service, USERNAME, PASSWORD),
        Completion::Refused(Refusal::Throttled { retry_after_ms: 1000 })
    ));
    h.at(T0 + 1000);
    token(h.login(&mut service, USERNAME, PASSWORD));
    let done = service.begin_login(text(USERNAME), CredentialText::Other, ADDRESS).unwrap();
    assert!(matches!(done, Begun::Done(Completion::Refused(Refusal::LoginFailed))), "a non-string fails without derivation");
    drop(done);
    service.close().unwrap();
    settle(authority);
}

#[test]
fn logout_revokes_one_session_and_invalidation_all() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let a = token(h.login(&mut service, USERNAME, PASSWORD));
    let b = token(h.login(&mut service, USERNAME, PASSWORD));
    let generation = authority_row(&service).5;
    assert!(matches!(service.logout(&a).unwrap(), Completion::LoggedOut(true)));
    assert!(matches!(service.logout(&a).unwrap(), Completion::LoggedOut(false)));
    assert!(service.resolve_session(&a).unwrap().is_none());
    assert!(service.resolve_session(&b).unwrap().is_some(), "unrelated sessions stay");
    assert_eq!(authority_row(&service).5, generation, "the generation stays");
    assert!(matches!(service.invalidate_sessions().unwrap(), Completion::Invalidated));
    assert_eq!(authority_row(&service).5, generation + 1);
    assert!(service.resolve_session(&b).unwrap().is_none());
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 0);
    // Checked advancement: never wrapped or reset.
    service.raw().execute("UPDATE authority SET generation = 9223372036854775807", []).unwrap();
    let before = authority_row(&service);
    assert!(matches!(service.invalidate_sessions().unwrap(), Completion::Refused(Refusal::GenerationExhausted)));
    assert_eq!(authority_row(&service), before);
    service.close().unwrap();
    settle(authority);
}

#[test]
fn password_change_replaces_the_credential_and_invalidates_sessions() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let Completion::SessionIssued(issued) = h.login(&mut service, USERNAME, PASSWORD) else { panic!("issued") };
    let first = issued.token.expose().to_owned();
    let other = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = issued.session.clone();
    assert_eq!(session(&mut service, &first), initiating, "the issued session names itself");
    let change = |service: &mut AuthenticationService<'_>, current: &str, new: &str, confirm: &str| {
        let begun = service.begin_password_change(&initiating, text(current), text(new), text(confirm));
        run(service, begun)
    };
    let new = "an entirely new passphrase";
    assert!(matches!(change(&mut service, "wrong", new, new), Completion::Refused(Refusal::CurrentPasswordIncorrect)));
    match change(&mut service, PASSWORD, " short", "other") {
        Completion::Refused(Refusal::InvalidNewCredentials { username_invalid: false, password }) => assert_eq!(
            password,
            [PasswordProblem::TooShort, PasswordProblem::EdgeWhitespace, PasswordProblem::Mismatch]
        ),
        other => panic!("{other:?}"),
    }
    let before = authority_row(&service);
    assert!(matches!(change(&mut service, PASSWORD, new, new), Completion::PasswordChanged));
    let after = authority_row(&service);
    assert_eq!((after.0, &after.1, &after.3, &after.4, after.5), (before.0, &before.1, &before.3, &before.4, before.5 + 1));
    assert_ne!(after.2, before.2);
    for t in [&first, &other] {
        assert!(service.resolve_session(t).unwrap().is_none(), "every session invalidated");
    }
    assert!(matches!(h.login(&mut service, USERNAME, PASSWORD), Completion::Refused(Refusal::LoginFailed)));
    h.at(T0 + 2000);
    token(h.login(&mut service, USERNAME, new));
    service.close().unwrap();
    settle(authority);
}

#[test]
fn disablement_and_reenablement_preserve_the_pepper_and_need_new_credentials() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let t = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &t);
    let begun = service.begin_disable(&initiating, text("someone.else"), text(PASSWORD));
    assert!(matches!(run(&mut service, begun), Completion::Refused(Refusal::CurrentPasswordIncorrect)));
    let before = authority_row(&service);
    let begun = service.begin_disable(&initiating, text(" OPERATOR.ONE"), text(PASSWORD));
    assert!(matches!(run(&mut service, begun), Completion::Disabled));
    let disabled = authority_row(&service);
    assert_eq!(disabled, (0, before.1.clone(), before.2.clone(), None, PEPPER.to_owned(), before.5 + 1));
    assert!(service.resolve_session(&t).unwrap().is_none());
    assert!(matches!(h.login(&mut service, USERNAME, PASSWORD), Completion::Refused(Refusal::AuthenticationDisabled)));
    let begun = service.begin_disable(&initiating, text(USERNAME), text(PASSWORD));
    assert!(matches!(run(&mut service, begun), Completion::Refused(Refusal::AlreadyDisabled)));
    // Re-enablement always takes newly supplied, valid credentials.
    let begun = service.begin_enable(text("x!"), text("short"), text("short"));
    match run(&mut service, begun) {
        Completion::Refused(Refusal::InvalidNewCredentials { username_invalid: true, password }) => {
            assert_eq!(password, [PasswordProblem::TooShort])
        }
        other => panic!("{other:?}"),
    }
    let new = "a newly chosen passphrase";
    let begun = service.begin_enable(text(" New.Operator "), text(new), text(new));
    assert!(matches!(run(&mut service, begun), Completion::Enabled));
    let enabled = authority_row(&service);
    assert_eq!((enabled.0, enabled.1.as_deref(), &enabled.4, enabled.5), (1, Some("new.operator"), &disabled.4, disabled.5 + 1));
    assert!(enabled.3.as_deref().is_some_and(|s| s.len() == 64 && s != SECRET), "a fresh session secret");
    let begun = service.begin_enable(text("another"), text(new), text(new));
    assert!(matches!(run(&mut service, begun), Completion::Refused(Refusal::AlreadyEnabled)));
    token(h.login(&mut service, "new.operator", new));
    service.close().unwrap();
    settle(authority);
}

#[test]
fn stale_verifications_and_revoked_initiators_never_commit() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    // A login verified against authority superseded while it computes.
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    assert!(matches!(service.invalidate_sessions().unwrap(), Completion::Invalidated));
    assert!(matches!(complete(&mut service, &login).unwrap(), Completion::Refused(Refusal::Superseded)));
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), 0, "no session against superseded authority");
    // A password change whose initiating session is logged out meanwhile.
    h.at(T0 + 1000);
    let t = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &t);
    let new = "an entirely new passphrase";
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(new), text(new)));
    assert!(matches!(service.logout(&t).unwrap(), Completion::LoggedOut(true)));
    let before = authority_row(&service);
    assert!(matches!(complete(&mut service, &change).unwrap(), Completion::Refused(Refusal::InitiatingSessionInvalid)));
    assert_eq!(authority_row(&service), before);
    // A disablement whose snapshot another change superseded.
    let t = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &t);
    let disable = accepted(service.begin_disable(&initiating, text(USERNAME), text(PASSWORD)));
    service.raw().execute("UPDATE authority SET password_hash = 'scrypt$16$1$1$AAAA$AAAA'", []).unwrap();
    assert!(matches!(complete(&mut service, &disable).unwrap(), Completion::Refused(Refusal::Superseded)));
    drop((change, login, disable));
    service.close().unwrap();
    settle(authority);
}

#[test]
fn expiry_and_issuance_use_the_transaction_time() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::new(1).unwrap());
    // The clock moves between acceptance and completion: the session's
    // timestamps are the issuing transaction's own.
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    h.at(T0 + 5000);
    let Completion::SessionIssued(issued) = complete(&mut service, &login).unwrap() else { panic!("issued") };
    let expiry = T0 + 5000 + 60 * 60 * 1000;
    assert_eq!(issued.expires_at, iso_timestamp(expiry).unwrap());
    let created: String = service.raw().query_row("SELECT created_at FROM sessions", [], |row| row.get(0)).unwrap();
    assert_eq!(created, iso_timestamp(T0 + 5000).unwrap());
    // A change initiated while valid, completing after the initiating
    // session expired, is refused at its transaction's time.
    let initiating = issued.session.clone();
    let new = "an entirely new passphrase";
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(new), text(new)));
    h.at(expiry);
    let before = authority_row(&service);
    assert!(matches!(complete(&mut service, &change).unwrap(), Completion::Refused(Refusal::InitiatingSessionInvalid)));
    assert_eq!(authority_row(&service), before);
    drop((login, change));
    service.close().unwrap();
    settle(authority);
}

#[test]
fn uncertain_issuance_keeps_token_and_claim_until_reconciled_and_delivers_once() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    // Applied: committed, then reported unknown.
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    storage_fault::arm(storage_fault::Fault::CommitUnconfirmed);
    let Completion::Uncertain(uncertain) = complete(&mut service, &login).unwrap() else { panic!("uncertain") };
    assert_eq!(uncertain.kind(), MutationKind::Issuance);
    assert!(!format!("{uncertain:?}").contains('$'));
    assert_eq!((authority.uncertain(), authority.throttle_claims()), (1, 1), "facts and claim stay in custody");
    // The service is lost: the authority keeps everything.
    drop((login, service));
    let mut service = h.service(&authority, Settings::default());
    let Resolution::Applied(completion) = service.resolve(&uncertain).unwrap() else { panic!("applied") };
    let issued = token(completion);
    assert!(service.resolve_session(&issued).unwrap().is_some());
    assert_eq!(service.resolve(&uncertain).unwrap_err(), ServiceError::Settled, "delivered once");
    assert_eq!((authority.uncertain(), authority.throttle_claims()), (0, 0), "the claim recorded its success");
    // Not applied: the body fails and its rollback is not confirmed.
    h.at(T0 + 1000);
    let sessions = count(&service, "SELECT count(*) FROM sessions");
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    fault::arm(Fault::BodyFails);
    storage_fault::arm(storage_fault::Fault::RollbackFails);
    let Completion::Uncertain(second) = complete(&mut service, &login).unwrap() else { panic!("uncertain") };
    // The next operation reconciles first, and never duplicates.
    assert!(service.resolve_session(&issued).unwrap().is_some());
    assert!(matches!(service.resolve(&second).unwrap(), Resolution::NotApplied));
    assert_eq!(count(&service, "SELECT count(*) FROM sessions"), sessions);
    assert_eq!(authority.throttle_claims(), 0, "released without a record");
    drop(login);
    service.close().unwrap();
    settle(authority);
}

#[test]
fn mutation_identities_are_private_and_bound_to_their_authority() {
    let h = Harness::new(true);
    let other = Harness::new(true);
    let authority = h.authority();
    let foreign = other.authority();
    let mut service = h.service(&authority, Settings::default());
    let mut foreign_service = other.service(&foreign, Settings::default());
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(mine) = service.invalidate_sessions().unwrap() else { panic!() };
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(theirs) = foreign_service.invalidate_sessions().unwrap() else { panic!() };
    // Same kind, same operation number, different authorities: neither
    // resolves the other.
    assert_eq!(service.resolve(&theirs).unwrap_err(), ServiceError::Foreign);
    assert!(matches!(service.resolve(&mine).unwrap(), Resolution::Applied(Completion::Invalidated)));
    assert!(matches!(foreign_service.resolve(&theirs).unwrap(), Resolution::Applied(Completion::Invalidated)));
    // A handle of another authority cannot be polled here.
    let theirs_login = accepted(foreign_service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    assert_eq!(service.poll(&theirs_login).unwrap_err(), ServiceError::Foreign);
    drop(theirs_login);
    service.close().unwrap();
    foreign_service.close().unwrap();
    settle(authority);
    settle(foreign);
}

#[test]
fn uncertain_security_mutations_are_reconciled_by_their_postconditions() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let t = token(h.login(&mut service, USERNAME, PASSWORD));
    // Logout, applied (its lookup commits first).
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(uncertain) = service.logout(&t).unwrap() else { panic!() };
    assert!(matches!(service.resolve(&uncertain).unwrap(), Resolution::Applied(Completion::LoggedOut(true))));
    // Global invalidation, not applied.
    let before = authority_row(&service);
    fault::arm(Fault::BodyFails);
    storage_fault::arm(storage_fault::Fault::RollbackFails);
    let Completion::Uncertain(uncertain) = service.invalidate_sessions().unwrap() else { panic!() };
    assert!(matches!(service.resolve(&uncertain).unwrap(), Resolution::NotApplied));
    assert_eq!(authority_row(&service), before);
    // Password change, applied: replacement, generation and invalidation.
    h.at(T0 + 1000);
    let t = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = session(&mut service, &t);
    let new = "an entirely new passphrase";
    let change = accepted(service.begin_password_change(&initiating, text(PASSWORD), text(new), text(new)));
    storage_fault::arm(storage_fault::Fault::CommitUnconfirmed);
    let Completion::Uncertain(uncertain) = complete(&mut service, &change).unwrap() else { panic!() };
    assert!(matches!(service.resolve(&uncertain).unwrap(), Resolution::Applied(Completion::PasswordChanged)));
    assert_eq!(authority_row(&service).5, before.5 + 1);
    // Cleanup, not applied: the sweep's own rollback is not confirmed. It
    // has no caller ticket; it is reconciled before the next operation.
    h.at(T0 + CLEANUP_INTERVAL_MS + 2000);
    service.raw().execute("UPDATE sessions SET expires_at = '2000-01-01T00:00:00.000Z'", []).unwrap();
    let stale = token(h.login(&mut service, USERNAME, new));
    service.raw().execute("UPDATE sessions SET expires_at = '2000-01-01T00:00:00.000Z'", []).unwrap();
    fault::arm(Fault::BodyFails);
    storage_fault::arm(storage_fault::Fault::RollbackFails);
    let _ = service.resolve_session(&stale);
    assert!(authority.uncertain() <= 1);
    assert!(service.resolve_session("anything").unwrap().is_none());
    assert_eq!(authority.uncertain(), 0, "reconciled before the next operation");
    drop(change);
    service.close().unwrap();
    settle(authority);
}

#[test]
fn unresolvable_outcomes_fail_closed_and_survive_settlement() {
    let h = Harness::new(true);
    let mut authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(uncertain) = service.invalidate_sessions().unwrap() else { panic!() };
    // The actual state matches neither the pre- nor the postcondition.
    service.raw().execute("UPDATE authority SET generation = generation + 5", []).unwrap();
    assert!(matches!(service.resolve(&uncertain).unwrap(), Resolution::Unresolved));
    assert_eq!(service.resolve_session("anything").unwrap_err(), ServiceError::Unresolved);
    assert_eq!(service.invalidate_sessions().unwrap_err(), ServiceError::Unresolved);
    // A new service re-establishes storage standing, which does not
    // clear the mutation fence.
    drop(service);
    let mut service = h.service(&authority, Settings::default());
    assert_eq!(service.resolve_session("anything").unwrap_err(), ServiceError::Unresolved);
    drop(service);
    // Settlement reports it and does not consume the authority, which keeps
    // ownership and refuses release.
    let settlement = authority.settle(deadline());
    assert_eq!((settlement.unresolved, settlement.complete()), (1, false));
    assert!(contended(&h.root), "ownership is kept by the authority");
    let authority = authority.release().err().expect("release refused");
    assert!(contended(&h.root));
    // Only ending the process (here: the authority) ends it; a restart
    // establishes durable authority without replaying anything.
    drop(authority);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    assert!(service.resolve_session("anything").unwrap().is_none());
    service.close().unwrap();
    settle(authority);
}

#[test]
fn ownership_survives_construction_failures_and_closure_failures() {
    let scratch = Scratch::new();
    let root = scratch.path.join("app");
    std::fs::create_dir(&root).unwrap();
    let installation = Installation::establish(&root, &[]).unwrap();
    let clock: Clock = Arc::new(|| T0);
    let allowances = fixture_allowances(fixture_ledger(1), FIXTURE_PROCESS_BYTES);
    let (installation, refused) = AuthenticationAuthority::establish(installation, program(), allowances, clock).unwrap_err();
    assert!(matches!(refused, ServiceError::Storage(AuthError::NotAdmitted(Standing::Absent))));
    assert!(contended(&root), "a construction failure releases nothing");
    assert_eq!(installation.standing().unwrap(), Standing::Absent);
    drop(installation);

    let h = Harness::new(true);
    let mut authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    assert!(matches!(AuthenticationService::open(&authority, Settings::default()), Err(ServiceError::Storage(AuthError::Connected))));
    // A failed closure while reconciling keeps the connection in the
    // owner's custody; the next attempt settles it, then reconciles.
    storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1);
    let Completion::Uncertain(uncertain) = service.invalidate_sessions().unwrap() else { panic!() };
    storage_fault::arm(storage_fault::Fault::CloseFails);
    assert!(service.resolve(&uncertain).is_err());
    assert_eq!(authority.uncertain(), 1);
    assert!(matches!(service.resolve(&uncertain).unwrap(), Resolution::Applied(Completion::Invalidated)));
    // A closure failure of the service is settled through the owner's
    // standing at the authority's settlement.
    storage_fault::arm(storage_fault::Fault::CloseFails);
    assert!(service.close().is_err());
    let settlement = authority.settle(deadline());
    assert!(settlement.complete(), "{settlement:?}");
    assert!(contended(&h.root));
    // A settlement whose confirmation fails is reported; the authority
    // stays owner, and a later settlement completes.
    storage_fault::arm(storage_fault::Fault::RootSyncFails);
    assert!(authority.settle(deadline()).standing_failed);
    assert!(contended(&h.root));
    let installation = authority.release().unwrap();
    assert!(contended(&h.root));
    drop(installation);
    assert!(!contended(&h.root) || {
        std::thread::sleep(Duration::from_millis(200));
        !contended(&h.root)
    });
}

#[test]
fn accepted_operations_are_owned_until_settled_and_abandonment_interrupts() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    // A dropped handle abandons: the child is killed and reaped, the claim
    // released without a record, the reservations returned.
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    assert_eq!((authority.outstanding(), authority.children(), authority.throttle_claims()), (1, 1, 1));
    assert!(authority.ledger().in_use(Resource::CredentialComputations).count == 1);
    drop(login);
    let until = Instant::now() + Duration::from_secs(10);
    while authority.outstanding() > 0 {
        assert!(Instant::now() < until, "the abandoned child was reaped");
        assert!(service.resolve_session("anything").unwrap().is_none());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!((authority.children(), authority.throttle_claims(), authority.throttle_size()), (0, 0, 0));
    // Only the authority's standing and maintenance reservations remain.
    assert_eq!(authority.ledger().in_use(Resource::Authentication), authority.standing_beside(), "Authentication returned");
    assert_eq!(authority.ledger().in_use(Resource::AuthenticationSettlement), Need::new(1, 512), "only the maintenance unit");
    for resource in [Resource::CredentialComputations] {
        assert_eq!(authority.ledger().in_use(resource), Need::default(), "{resource:?} returned");
    }
    // Explicit abandonment, and a service lost meanwhile.
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    drop(service);
    login.abandon();
    let mut service = h.service(&authority, Settings::default());
    let until = Instant::now() + Duration::from_secs(10);
    while authority.outstanding() > 0 {
        assert!(Instant::now() < until);
        let _ = service.resolve_session("anything");
        std::thread::sleep(Duration::from_millis(2));
    }
    // Closed admission refuses new operations.
    authority.close_admission();
    assert_eq!(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS).unwrap_err(), ServiceError::AdmissionClosed);
    drop(service);
    drop(authority);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    assert!(super::service::worker_program().is_ok_and(|p| format!("{p:?}").contains("arguments: 2")));
    // A completed operation's handle is settled.
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    complete(&mut service, &login).unwrap();
    assert_eq!(service.poll(&login).unwrap_err(), ServiceError::Settled);
    drop(login);
    service.close().unwrap();
    settle(authority);
}

#[test]
fn same_key_logins_wait_as_owned_pending_operations() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    let first = accepted(service.begin_login(text(USERNAME), text("wrong password!"), ADDRESS));
    let second = accepted(service.begin_login(text(" OPERATOR.ONE "), text(PASSWORD), ADDRESS));
    let other = accepted(service.begin_login(text("someone.else"), text(PASSWORD), ADDRESS));
    assert_eq!(authority.children(), 2, "the contended login holds no child");
    // The contended one stays pending, without blocking anything.
    let started = Instant::now();
    assert!(matches!(service.poll(&second).unwrap(), Poll::Pending));
    assert!(started.elapsed() < Duration::from_millis(100));
    assert!(matches!(complete(&mut service, &other).unwrap(), Completion::Refused(Refusal::LoginFailed)));
    assert!(matches!(complete(&mut service, &first).unwrap(), Completion::Refused(Refusal::LoginFailed)));
    // It then checks the key the earlier failure limited.
    assert!(matches!(complete(&mut service, &second).unwrap(), Completion::Refused(Refusal::Throttled { retry_after_ms: 1000 })));
    assert_eq!(authority.throttle_claims(), 0);
    drop((first, second, other));
    service.close().unwrap();
    settle(authority);
}

#[test]
fn admission_is_ledger_backed_and_waits_hold_no_transaction() {
    let h = Harness::new(true);
    // No capacity for computations at all (as in production, where none is
    // approved): the stored credential can never be verified, so the
    // installation cannot operate normally and is refused establishment
    // (C4-D03), nothing held.
    let ledger = fixture_ledger(0);
    let refused = AuthenticationAuthority::establish(h.establish(), program(), fixture_allowances(Arc::clone(&ledger), FIXTURE_PROCESS_BYTES), h.clock.clone());
    let (installation, error) = refused.map(|_| ()).unwrap_err();
    assert_eq!(error, ServiceError::Unsupported { resource: Resource::CredentialComputations });
    assert_eq!(ledger.in_use(Resource::Authentication), Need::default(), "nothing held");
    drop(installation);
    // One child at a time: the second login waits, holding no child and no
    // transaction, and the store stays usable meanwhile.
    let one = h.authority_with(1);
    let mut service = h.service(&one, Settings::default());
    let first = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    let second = accepted(service.begin_login(text("someone.else"), text(PASSWORD), ADDRESS));
    assert_eq!(one.children(), 1);
    assert!(service.resolve_session("anything").unwrap().is_none(), "the store is not held");
    assert!(matches!(complete(&mut service, &first).unwrap(), Completion::SessionIssued(_)));
    assert!(matches!(complete(&mut service, &second).unwrap(), Completion::Refused(Refusal::LoginFailed)));
    // Production capacities admit nothing to the three dimensions.
    let production = Capacities::provisional(8, 8, 64, 2, 1024);
    for resource in [Resource::Authentication, Resource::CredentialComputations, Resource::AuthenticationSettlement] {
        assert_eq!(production.get(resource), Capacity::counted(0, 0), "{resource:?}");
    }
    drop((first, second));
    service.close().unwrap();
    settle(one);
}

#[test]
fn lock_waits_end_at_the_retirement_deadline() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut service = h.service(&authority, Settings::default());
    // Another connection holds the database's write lock.
    let blocker = rusqlite::Connection::open(h.root.join("authentication").join("authority.sqlite3")).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = Instant::now();
    authority.interrupt_at(started + Duration::from_millis(300));
    assert!(matches!(service.invalidate_sessions(), Err(ServiceError::Storage(_))));
    let waited = started.elapsed();
    eprintln!("MEASURE lock wait ended by the retirement deadline after {waited:?}");
    assert!(waited >= Duration::from_millis(250) && waited < Duration::from_secs(2), "{waited:?}");
    blocker.execute_batch("ROLLBACK").unwrap();
    drop(blocker);
    drop(service);
    settle(authority);
}

#[test]
fn settlement_interrupts_and_reaps_within_its_deadline() {
    let h = Harness::new(true);
    let mut authority = h.authority();
    // A historical credential whose cost is far above the writer's.
    {
        let service = h.service(&authority, Settings::default());
        service.raw().execute("UPDATE authority SET password_hash = ?1", [heavy_hash(1024, 1, 4000, PASSWORD)]).unwrap();
    }
    let mut service = h.service(&authority, Settings::default());
    let login = accepted(service.begin_login(text(USERNAME), text(PASSWORD), ADDRESS));
    std::mem::forget(login);
    drop(service);
    assert_eq!(authority.children(), 1);
    let started = Instant::now();
    let settlement = authority.settle(Instant::now() + Duration::from_secs(2));
    let elapsed = started.elapsed();
    assert_eq!((settlement.interrupted, settlement.unreaped), (1, 0), "{settlement:?}");
    assert!(settlement.complete());
    let observed = authority.observations();
    eprintln!("MEASURE settlement interrupting one computation: {elapsed:?} (child launch to reaping {:?})", observed.last().unwrap().elapsed);
    assert!(authority.throttle_claims() == 0 && authority.outstanding() == 0);
    let observed = authority.observations();
    assert!(observed.last().is_some_and(|o| o.reaped.is_some_and(|r| r.exit == super::launch::Exit::Signal(libc::SIGKILL))));
    assert!(authority.release().is_ok());
}

#[test]
fn timestamps_are_javascript_iso_strings() {
    assert_eq!(iso_timestamp(0).unwrap(), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_timestamp(-1).unwrap(), "1969-12-31T23:59:59.999Z");
    assert_eq!(iso_timestamp(253402300800000).unwrap(), "+010000-01-01T00:00:00.000Z");
    assert_eq!(iso_timestamp(8_640_000_000_000_001), None);
    for ms in [0, -1, T0, 951782400000, 253402300800000, -62167219200001] {
        assert_eq!(parse_iso_timestamp(&iso_timestamp(ms).unwrap()), Some(ms));
    }
    for bad in ["2026-02-30T00:00:00.000Z", "2026-01-01T24:00:00.000Z", "2026-01-01 00:00:00.000Z", "+002026-01-01T00:00:00.000Z", ""] {
        assert_eq!(parse_iso_timestamp(bad), None, "{bad}");
    }
}

// ---------------------------------------------------------------------------
// Differential qualification against the outgoing runtime.

fn reference_units(value: &serde_json::Value) -> CredentialText {
    match value.get("units") {
        Some(units) => {
            CredentialText::from_units(units.as_array().unwrap().iter().map(|u| u.as_u64().unwrap() as u16).collect())
        }
        None if value["kind"] == "absent" => CredentialText::Absent,
        None => CredentialText::Other,
    }
}

fn raw_units(value: &serde_json::Value) -> Vec<u16> {
    value.as_array().unwrap().iter().map(|u| u.as_u64().unwrap() as u16).collect()
}

#[test]
#[ignore = "needs the Node.js reference (CREATORCRATE_AUTH_REFERENCE)"]
fn differential() {
    use sha2::Digest as _;
    let dir = PathBuf::from(std::env::var_os("CREATORCRATE_AUTH_REFERENCE").expect("CREATORCRATE_AUTH_REFERENCE"));
    let reference: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("reference.json")).unwrap()).unwrap();
    let mut checked = Vec::new();
    let mut check = |section: &str, n: usize| checked.push(format!("{section} {n}"));

    let usernames = reference["usernames"].as_array().unwrap();
    for entry in usernames {
        let input = reference_units(&entry["input"]);
        assert_eq!(normalize_username(&input), raw_units(&entry["normalized"]), "{entry}");
        assert_eq!(valid_username(&input), entry["valid"].as_bool().unwrap(), "{entry}");
    }
    check("usernames", usernames.len());

    let mut lines = String::new();
    let mut changed = 0;
    for cp in (0..=0x10FFFFu32).filter_map(char::from_u32) {
        let units: Vec<u16> = cp.encode_utf16(&mut [0; 2]).to_vec();
        let lower = lower_units(&units);
        if lower != units {
            changed += 1;
            let mapped: Vec<String> = char::decode_utf16(lower).map(|c| format!("{:x}", u32::from(c.unwrap()))).collect();
            lines.push_str(&format!("{:x}:{}\n", u32::from(cp), mapped.join(" ")));
        }
    }
    assert_eq!(changed, reference["lowercase"]["count"].as_u64().unwrap() as usize, "lowercase count");
    assert_eq!(hex(&sha2::Sha256::digest(lines.as_bytes())), reference["lowercase"]["sha256"].as_str().unwrap());
    check("lowercase code points", changed);
    let whitespace: Vec<u16> = (0..=0xFFFF).filter(|u| js_whitespace(*u)).collect();
    assert_eq!(whitespace, raw_units(&reference["whitespace"]));
    check("whitespace units", whitespace.len());

    let passwords = reference["passwords"].as_array().unwrap();
    for entry in passwords {
        let problems = new_password_problems(&reference_units(&entry["password"]), &reference_units(&entry["confirmation"]));
        let names: Vec<String> = problems.iter().map(|p| format!("{p:?}")).collect();
        let expected: Vec<String> = entry["problems"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_owned()).collect();
        assert_eq!(names, expected, "{entry}");
    }
    check("passwords", passwords.len());

    for entry in reference["utf8"].as_array().unwrap() {
        let units = raw_units(&entry["units"]);
        assert_eq!(hex(&utf8_bytes(&units)), entry["hex"].as_str().unwrap());
        assert_eq!(utf8_len(&units) * 2, entry["hex"].as_str().unwrap().len());
    }
    let base64 = reference["base64"].as_array().unwrap();
    for entry in base64 {
        assert_eq!(hex(&node_base64(&raw_units(&entry["units"]))), entry["hex"].as_str().unwrap(), "{}", entry["units"]);
    }
    check("base64", base64.len());

    let hashes = reference["hashes"].as_array().unwrap();
    let (mut matched, mut discrepancies) = (0, 0);
    for entry in hashes {
        let encoded = entry["encoded"].as_str().unwrap();
        let node = entry["node"].as_bool().unwrap();
        let zero = entry["zeroKey"].as_bool().unwrap();
        let verified = Verifier::new(reference_units(&entry["password"]), encoded).verify();
        assert_eq!(matches!(decode(encoded), Encoded::EmptyKey), zero, "{encoded}");
        if zero && node {
            // The approved fail-closed disposition (NAA-WP3-D02/R02).
            assert_eq!(verified, Verified::Unusable, "{encoded}");
            discrepancies += 1;
        } else {
            assert_eq!(verified == Verified::Match, node, "{encoded}");
            matched += usize::from(node);
        }
    }
    check(&format!("hashes ({matched} verified, {discrepancies} zero-key refusals)"), hashes.len());

    let params = reference["params"].as_array().unwrap();
    for entry in params {
        let (n, r, p) = (entry["n"].as_u64().unwrap(), entry["r"].as_u64().unwrap(), entry["p"].as_u64().unwrap());
        assert_eq!(Cost::admit(n, r, p).is_ok(), entry["accepted"].as_bool().unwrap(), "N={n} r={r} p={p}");
    }
    check("scrypt parameters", params.len());

    for entry in reference["sessionIds"].as_array().unwrap() {
        let id = secrets::session_id(entry["token"].as_str().unwrap(), entry["secret"].as_str().unwrap());
        assert_eq!(id, entry["id"].as_str().unwrap());
    }
    for entry in reference["csrf"].as_array().unwrap() {
        assert_eq!(secrets::csrf_token(entry["secret"].as_str().unwrap()).as_str(), entry["token"].as_str().unwrap());
    }
    for entry in reference["disabledCsrf"].as_array().unwrap() {
        let key = pepper::text_key(entry["pepper"].as_str().unwrap());
        let mac = secrets::hmac_sha256(key, entry["visitor"].as_str().unwrap().as_bytes());
        assert_eq!(hex(mac.as_slice()), entry["token"].as_str().unwrap());
    }
    for entry in reference["hkdf"].as_array().unwrap() {
        let ikm = pepper::decoded(entry["pepper"].as_str().unwrap()).unwrap();
        let mut okm = vec![0u8; entry["length"].as_u64().unwrap() as usize];
        let (salt, info) = (entry["salt"].as_str().unwrap(), entry["info"].as_str().unwrap());
        secrets::hkdf_sha256(ikm.as_slice(), salt.as_bytes(), info.as_bytes(), &mut okm).unwrap();
        assert_eq!(hex(&okm), entry["hex"].as_str().unwrap());
    }
    let formats = &reference["formats"];
    assert_eq!(secrets::session_token().unwrap().expose().len(), formats["sessionToken"].as_str().unwrap().len());
    assert_eq!(secrets::csrf_secret().unwrap().expose().len(), formats["csrfSecret"].as_str().unwrap().len());
    assert_eq!(secrets::session_secret().unwrap().expose().len(), formats["sessionSecret"].as_str().unwrap().len());
    check("hmac, hkdf and secret formats", 4);

    let ips = reference["isIP"].as_array().unwrap();
    for entry in ips {
        assert_eq!(is_ip(entry["text"].as_str().unwrap()), entry["ip"].as_bool().unwrap(), "{entry}");
    }
    let addresses = reference["addresses"].as_array().unwrap();
    for entry in addresses {
        let address = client_address(
            entry["forwarded"].as_str(),
            entry["socket"].as_str(),
            entry["ip"].as_str(),
            entry["trustProxy"].as_bool().unwrap(),
        );
        assert_eq!(address, entry["address"].as_str().unwrap(), "{entry}");
    }
    check("addresses", ips.len() + addresses.len());

    let time = Arc::new(AtomicI64::new(0));
    let source = time.clone();
    let mut throttle = LoginThrottle::new(Arc::new(move || source.load(Ordering::SeqCst)));
    let steps = reference["throttle"].as_array().unwrap();
    for (i, step) in steps.iter().enumerate() {
        time.store(step["t"].as_i64().unwrap(), Ordering::SeqCst);
        let key = Key::new(&reference_units(&step["username"]), step["address"].as_str().unwrap());
        let Claimed::Held { limited } = throttle.claim(&key, 1) else { panic!("step {i}: uncontended") };
        assert_eq!(limited, step["retryAfterMs"].as_i64(), "step {i}");
        assert_eq!(limited.is_some(), step["limited"].as_bool().unwrap(), "step {i}");
        if limited.is_none() {
            if step["outcome"] == "fail" {
                throttle.fail(&key, 1).unwrap();
            } else {
                assert!(throttle.succeed(&key, 1));
            }
        } else {
            assert!(throttle.abandon(&key, 1));
        }
        assert_eq!(throttle.size() as u64, step["size"].as_u64().unwrap(), "step {i}");
    }
    check("throttle steps", steps.len());

    for entry in reference["timestamps"].as_array().unwrap() {
        let ms = entry["ms"].as_i64().unwrap();
        assert_eq!(iso_timestamp(ms).unwrap(), entry["iso"].as_str().unwrap());
        assert_eq!(parse_iso_timestamp(entry["iso"].as_str().unwrap()), Some(ms));
    }
    for entry in reference["expiry"].as_array().unwrap() {
        let ms = entry["now"].as_i64().unwrap() + entry["hours"].as_i64().unwrap() * 3_600_000;
        assert_eq!(iso_timestamp(ms).unwrap(), entry["iso"].as_str().unwrap());
    }

    // Native hashes for the reference's `verify` mode.
    let passwords = ["correct horse battery staple", "\u{1F600}\u{1F600} emoji pass", " padded password ", "caf\u{e9} au lait 12"];
    let mut native: Vec<serde_json::Value> = passwords
        .iter()
        .map(|p| serde_json::json!({ "password": p.encode_utf16().collect::<Vec<u16>>(), "encoded": hash(p) }))
        .collect();
    let lone = vec![0x6C, 0xD800, 0x6E, 0x65, 0x20, 0x73, 0x75, 0x72, 0x72, 0x6F, 0x67, 0x61, 0x74, 0x65];
    let encoded = String::from(Hasher::new(CredentialText::from_units(lone.clone())).hash().unwrap().as_str());
    native.push(serde_json::json!({ "password": lone, "encoded": encoded }));
    std::fs::write(dir.join("native-hashes.json"), serde_json::to_vec(&native).unwrap()).unwrap();
    eprintln!("DIFFERENTIAL node {}: {}; native hashes {}", reference["node"], checked.join("; "), native.len());
}
