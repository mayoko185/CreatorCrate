//! Focused conversion verification (NAA-WP4): compatibility and import,
//! structural and resource refusals, every interruption boundary, fail-closed
//! recovery after retirement, permanent refusal of reimport, the foreign
//! holder probe and measured resource coverage. The tests marked
//! `outgoing` run the actual outgoing Node.js modules (`tests::outgoing`).

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use rusqlite::types::Value;
use rusqlite::{Connection, params};

use super::super::allocation::{Allocation, CONNECTION_BYTES, InstallationFacts};
use super::super::computation::tests::program;
use super::super::credentials::{CredentialText, Hasher, Verified, Verifier};
use super::super::evidence::{Evidence, Identity, Origin};
use super::super::layout::{DATABASE, DIRECTORY, EVIDENCE, JOURNAL, RETIRED};
use super::super::secrets;
use super::super::service::{AuthenticationAuthority, AuthenticationService, Begun, Completion, Credential, Poll, Settings};
use super::super::service_tests::fixture_allowances;
use super::super::store::Sizes;
use super::super::{AuthError, Installation, Standing};
use super::legacy::{CREDENTIAL, ENABLEMENT};
use super::stop::{self, Stop};
use super::{
    Artifact, ConversionError, Converted, Counts, FIXED_BYTES, LegacyFile, LegacyHandoff, PreparedDefect, Primitive, Sizing, SourceDefect,
    SourceObject, Sources, authority_bound, probe, reservation_bytes, retirement,
};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::jobs::resources::{Capacities, Capacity, Class, Ledger, Need, Resource};

const PEPPER: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const SECRET: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const USERNAME: &str = "operator.one";
const PASSWORD: &str = "correct horse battery staple";
/// The conversion's "now": 2027-01-01T00:00:00.000Z.
const NOW: i64 = 1_798_761_600_000;
const DAY: i64 = 86_400_000;
const SESSIONS_DDL: &str = "CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    csrf_secret TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at);";

fn iso(ms: i64) -> String {
    super::super::service::iso_timestamp(ms).unwrap()
}

fn hash(password: &str) -> String {
    String::from(Hasher::new(CredentialText::from_str(password)).hash().unwrap().as_str())
}

/// A legacy record as the outgoing implementation writes it
/// (`JSON.stringify(record, null, 2)` and a line feed).
fn enablement_record(enabled: bool) -> String {
    if enabled {
        format!(
            "{{\n  \"enabled\": true,\n  \"sessionSecret\": \"{SECRET}\",\n  \"csrfPepper\": \"{PEPPER}\",\n  \"updatedAt\": \"2026-12-14T10:00:00.000Z\"\n}}\n"
        )
    } else {
        format!("{{\n  \"enabled\": false,\n  \"csrfPepper\": \"{PEPPER}\"\n}}\n")
    }
}

fn credential_record(hash: &str) -> String {
    format!("{{\n  \"username\": \"{USERNAME}\",\n  \"passwordHash\": \"{hash}\"\n}}\n")
}

fn write_private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// What identifies a file for the retention checks: inode, size, mode,
/// modification time and bytes.
fn identity_of(path: &Path) -> (u64, u64, u32, i64, i64, Vec<u8>) {
    let meta = fs::symlink_metadata(path).unwrap();
    (meta.ino(), meta.size(), meta.mode() & 0o7777, meta.mtime(), meta.mtime_nsec(), fs::read(path).unwrap())
}

/// One historical session row, by value (any storage class).
struct Row {
    id: Value,
    username: Value,
    created: Value,
    expires: Value,
    csrf: Value,
}

fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

struct Fixture {
    _scratch: Option<Scratch>,
    root: PathBuf,
    database: PathBuf,
    /// Tokens of the rows that must be imported, with their CSRF secrets
    /// and the canonical expiration each must keep.
    eligible: Vec<(String, String, String)>,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let root = scratch.path.join("app");
        fs::create_dir(&root).unwrap();
        Fixture::at(Some(scratch), root)
    }

    /// An installation root that exists already.
    fn at(scratch: Option<Scratch>, root: PathBuf) -> Fixture {
        let database = root.join("data").join("app").join("creatorcrate.db");
        fs::create_dir_all(database.parent().unwrap()).unwrap();
        Fixture { _scratch: scratch, root, database, eligible: Vec::new() }
    }

    /// An enabled outgoing installation with the given credential and the
    /// mixed historical rows of [`Fixture::historical_rows`].
    fn enabled(password_hash: &str) -> Fixture {
        Fixture::new().populated(password_hash)
    }

    fn populated(self, password_hash: &str) -> Fixture {
        let mut fx = self;
        write_private(&fx.root.join(ENABLEMENT), enablement_record(true).as_bytes());
        write_private(&fx.root.join(CREDENTIAL), credential_record(password_hash).as_bytes());
        let rows = fx.historical_rows();
        fx.database_with(&rows);
        fx
    }

    fn disabled(with_credential: bool) -> Fixture {
        let mut fx = Fixture::new();
        write_private(&fx.root.join(ENABLEMENT), enablement_record(false).as_bytes());
        if with_credential {
            write_private(&fx.root.join(CREDENTIAL), credential_record(&hash("inert password")).as_bytes());
        }
        let rows = fx.historical_rows();
        fx.database_with(&rows);
        fx
    }

    fn database_with(&self, rows: &[Row]) {
        let conn = Connection::open(&self.database).unwrap();
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)).unwrap();
        assert_eq!(mode, "wal");
        conn.execute_batch(SESSIONS_DDL).unwrap();
        for row in rows {
            conn.execute(
                "INSERT INTO sessions (id, username, created_at, expires_at, csrf_secret) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![row.id, row.username, row.created, row.expires, row.csrf],
            )
            .unwrap();
        }
    }

    /// Valid sessions in three representations, and one row of every
    /// exclusion; the eligible tokens are recorded.
    fn historical_rows(&mut self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut session = |token: &str, username: &str, created: Value, expires: Value, csrf: Value| {
            let id = secrets::session_id(token, SECRET);
            rows.push(Row { id: text(&id), username: text(username), created, expires, csrf });
        };
        let valid = |n: u8| String::from(secrets::base64url(&[n; 32]).as_str());
        let expiry = iso(NOW + DAY);
        for (n, expires) in [
            (1, expiry.clone()),
            (2, "2027-01-02T01:00:00+01:00".to_owned()),
            (3, "Sat, 02 Jan 2027 00:00:00 GMT".to_owned()),
        ] {
            let token = format!("token-{n}");
            session(&token, USERNAME, text("2026-12-31"), text(&expires), text(&valid(n)));
            self.eligible.push((token, valid(n), expiry.clone()));
        }
        session("expired", USERNAME, text(&iso(NOW - DAY)), text(&iso(NOW - 1)), text(&valid(4)));
        session("at-now", USERNAME, text(&iso(NOW - DAY)), text(&iso(NOW)), text(&valid(5)));
        session("malformed", USERNAME, text(&iso(NOW)), text("never"), text(&valid(6)));
        session("local", USERNAME, text(&iso(NOW)), text("2027-01-02T00:00:00"), text(&valid(7)));
        session("long-expiry", USERNAME, text(&iso(NOW)), text(&"9".repeat(1000)), text(&valid(8)));
        session("no-csrf", USERNAME, text(&iso(NOW)), text(&expiry), text(""));
        session("bad-csrf", USERNAME, text(&iso(NOW)), text(&expiry), text("short"));
        session("other-user", "other", text(&iso(NOW)), text(&expiry), text(&valid(9)));
        session("blob", USERNAME, text(&iso(NOW)), Value::Blob(expiry.clone().into_bytes()), text(&valid(10)));
        // An integer would be stored as text under the column's TEXT
        // affinity; a BLOB keeps its own storage class.
        session("blob-csrf", USERNAME, text(&iso(NOW)), text(&expiry), Value::Blob(valid(14).into_bytes()));
        session("created", USERNAME, text("garbage"), text(&expiry), text(&valid(11)));
        rows.push(Row { id: text("ABCDEF"), username: text(USERNAME), created: text(&iso(NOW)), expires: text(&expiry), csrf: text(&valid(12)) });
        rows.push(Row {
            id: text(&"a".repeat(100_000)),
            username: text(USERNAME),
            created: text(&iso(NOW)),
            expires: text(&expiry),
            csrf: text(&valid(13)),
        });
        rows
    }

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

    fn sources(&self) -> Sources<'_> {
        Sources { application_database: &self.database }
    }

    fn convert_with(&self, handoff: bool, ledger: &Arc<Ledger>) -> Result<Converted, ConversionError> {
        let assertion = LegacyHandoff::fixture_assertion();
        let installation = self.establish();
        installation.convert(handoff.then_some(&assertion), &self.sources(), ledger, NOW)
    }

    fn standing(&self) -> Standing {
        self.establish().standing().unwrap()
    }

    /// Every application session row, quoted, in order: the application
    /// database is never changed by conversion.
    fn application_rows(&self) -> Vec<String> {
        let conn = Connection::open_with_flags(&self.database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut statement = conn
            .prepare("SELECT quote(id) || quote(username) || quote(created_at) || quote(expires_at) || quote(csrf_secret) FROM sessions ORDER BY rowid")
            .unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    fn retired(&self, store: Identity) -> PathBuf {
        self.root.join(RETIRED).join(store.hex())
    }

    /// The native store's session rows.
    fn native_sessions(&self) -> Vec<(String, String, String, String, i64)> {
        let conn = Connection::open_with_flags(self.root.join(DIRECTORY).join(DATABASE), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
        let mut statement =
            conn.prepare("SELECT id, operator_username, csrf_secret, expires_at, generation FROM sessions ORDER BY id").unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

/// A ledger whose three authentication dimensions hold `bytes` each, with
/// one computation.
fn ledger_of(authentication: u64, settlement: u64, computations: Need) -> Arc<Ledger> {
    Arc::new(Ledger::new(
        Capacities::new([
            (Resource::Authentication, Capacity { total: Need::new(17, authentication), protected: Need::default() }),
            (Resource::AuthenticationSettlement, Capacity { total: Need::new(17, settlement), protected: Need::default() }),
            (Resource::CredentialComputations, Capacity { total: computations, protected: Need::default() }),
        ]),
        || {},
    ))
}

fn generous() -> Arc<Ledger> {
    ledger_of(1 << 34, 1 << 34, Need::new(1, 1 << 34))
}

/// The deployment's ledger as the approved contract allocates it for the
/// converted authority (computed here independently of the conversion), with
/// `children` computations.
fn approved(enabled: bool, hash: &str, children: usize) -> (Arc<Ledger>, Allocation) {
    let operator = if enabled { USERNAME.len() as u64 } else { 0 };
    let authority = 32 + 32 + 8 + 64 + if enabled { 64 + operator + hash.len() as u64 } else { 0 };
    let session = if enabled { 64 + operator + 43 + 54 } else { 0 };
    let sizes = Sizes { authority, session, utf16: false, operator };
    let credential = if enabled { Credential::Stored(hash) } else { Credential::Disabled };
    let allocation = Allocation::calculate(InstallationFacts::examined(sizes, credential), children).unwrap();
    (Arc::new(Ledger::new(allocation.apply(Capacities::new([])), || {})), allocation)
}

/// An enabled installation whose conversion stopped at `stop`, for the
/// connected composition's recovery: its scratch storage, its root and the
/// operator's password.
pub(crate) fn interrupted_at(stop: Stop) -> (Scratch, PathBuf, &'static str) {
    let password_hash = hash(PASSWORD);
    let fx = Fixture::enabled(&password_hash);
    let (ledger, _) = approved(true, &password_hash, 1);
    stop::arm(stop);
    assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), ConversionError::Interrupted(stop));
    let Fixture { _scratch, root, .. } = fx;
    (_scratch.unwrap(), root, PASSWORD)
}

/// An installation whose enabled outgoing authority awaits conversion: its
/// scratch storage and root.
pub(crate) fn unconverted() -> (Scratch, PathBuf) {
    let fx = Fixture::enabled(&hash(PASSWORD));
    let Fixture { _scratch, root, .. } = fx;
    (_scratch.unwrap(), root)
}

/// What a completed enabled conversion must have established.
fn assert_converted(fx: &Fixture, converted: &Converted, password_hash: &str, before: &[String], originals: &[(String, (u64, u64, u32, i64, i64, Vec<u8>))]) {
    assert!(converted.enabled);
    assert_eq!(fx.standing(), Standing::Established { installation: converted.installation, store: converted.store });
    let installation = fx.establish();
    let store = installation.open().unwrap();
    let authority = store.opened_authority().clone();
    store.close().unwrap();
    assert_eq!(authority.operator_username.as_deref(), Some(USERNAME));
    assert_eq!(authority.password_hash.as_deref(), Some(password_hash), "credential kept exactly");
    assert_eq!(authority.session_secret.as_deref(), Some(SECRET), "signing authority kept");
    assert_eq!(authority.csrf_pepper, PEPPER, "pepper kept");
    assert_eq!(authority.generation, 1);
    drop(installation);
    let sessions = fx.native_sessions();
    let mut expected: Vec<(String, String, String, String, i64)> = fx
        .eligible
        .iter()
        .map(|(token, csrf, expires)| (secrets::session_id(token, SECRET), USERNAME.to_owned(), csrf.clone(), expires.clone(), 1))
        .collect();
    expected.sort();
    assert_eq!(sessions, expected, "exactly the eligible sessions, identifiers, CSRF secrets and instants kept");
    assert_eq!(fx.application_rows(), before, "application sessions unchanged");
    // The operational enablement name holds the sentinel; the originals are
    // retained with their bytes, inode and metadata.
    let sentinel = fs::symlink_metadata(fx.root.join(ENABLEMENT)).unwrap();
    assert!(sentinel.is_dir());
    assert!(!fx.root.join(CREDENTIAL).exists());
    for (name, original) in originals {
        assert_eq!(&identity_of(&fx.retired(converted.store).join(name)), original, "{name} retained exactly");
    }
    assert_eq!(fs::symlink_metadata(fx.root.join(RETIRED)).unwrap().mode() & 0o7777, 0o700);
    assert_eq!(fs::symlink_metadata(fx.retired(converted.store)).unwrap().mode() & 0o7777, 0o700);
}

fn originals(fx: &Fixture, names: &[&str]) -> Vec<(String, (u64, u64, u32, i64, i64, Vec<u8>))> {
    names.iter().map(|name| (name.to_string(), identity_of(&fx.root.join(name)))).collect()
}

fn counts_of_historical() -> Counts {
    Counts {
        rows: 16,
        imported: 3,
        expired: 2,
        expiration: 3,
        missing_csrf: 1,
        invalid_csrf: 1,
        username: 1,
        identifier: 2,
        representation: 3,
    }
}

// ---------------------------------------------------------------------------
// Compatibility and import.

#[test]
fn enabled_installation_converts_with_exact_authority_and_eligible_sessions() {
    let password_hash = hash(PASSWORD);
    let fx = Fixture::enabled(&password_hash);
    let before = fx.application_rows();
    let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
    assert_eq!(fx.standing(), Standing::Unconverted);
    let (ledger, _) = approved(true, &password_hash, 1);
    let converted = fx.convert_with(true, &ledger).unwrap();
    assert_eq!(converted.sessions, counts_of_historical());
    assert_converted(&fx, &converted, &password_hash, &before, &originals);
    assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default(), "the reservation is released");
    let (e, k) = (originals[0].1.1, originals[1].1.1);
    assert_eq!(converted.sizing.reserved, reservation_bytes(e, k, 32 + 32 + 8 + 64 + 64 + k).unwrap());
}

#[test]
fn converted_authority_serves_the_original_credential_and_sessions() {
    let password_hash = hash(PASSWORD);
    let fx = Fixture::enabled(&password_hash);
    fx.convert_with(true, &generous()).unwrap();
    // The native verifier accepts the original password with the kept hash.
    assert_eq!(Verifier::new(CredentialText::from_str(PASSWORD), &password_hash).verify(), Verified::Match);
    // The accepted WP3 service resolves every original cookie token, with
    // its CSRF secret and absolute expiration, and logs in with the
    // original password.
    let time = Arc::new(AtomicI64::new(NOW));
    let source = time.clone();
    let clock: super::super::throttle::Clock = Arc::new(move || source.load(Ordering::SeqCst));
    let allowances = fixture_allowances(super::super::service_tests::fixture_ledger(1), 8 * 1024 * 1024);
    let authority = AuthenticationAuthority::establish(fx.establish(), program(), allowances, clock).map_err(|(_, e)| e).unwrap();
    {
        let mut service = AuthenticationService::open(&authority, Settings::default()).unwrap();
        for (token, csrf, expires) in &fx.eligible {
            let resolved = service.resolve_session(token).unwrap().expect("the original session continues");
            assert_eq!(resolved.operator_username, USERNAME);
            assert_eq!(resolved.csrf_secret.expose(), csrf.as_str());
            assert_eq!(&resolved.expires_at, expires);
        }
        for excluded in ["expired", "malformed", "local", "no-csrf", "other-user"] {
            assert!(service.resolve_session(excluded).unwrap().is_none(), "{excluded}");
        }
        time.store(NOW + DAY, Ordering::SeqCst);
        assert!(service.resolve_session(&fx.eligible[0].0).unwrap().is_none(), "the original absolute expiration holds");
        let begun = service.begin_login(CredentialText::from_str(USERNAME), CredentialText::from_str(PASSWORD), "192.0.2.7");
        let completion = match begun.unwrap() {
            Begun::Done(completion) => completion,
            Begun::Accepted(accepted) => {
                let until = Instant::now() + Duration::from_secs(60);
                loop {
                    match service.poll(&accepted).unwrap() {
                        Poll::Ready(completion) => break completion,
                        Poll::Pending => {
                            assert!(Instant::now() < until);
                            service.wait(&accepted, Duration::from_millis(5));
                        }
                    }
                }
            }
        };
        assert!(matches!(completion, Completion::SessionIssued(_)), "{completion:?}");
    }
    let mut authority = authority;
    let settlement = authority.settle(Instant::now() + Duration::from_secs(5));
    assert!(settlement.complete(), "{settlement:?}");
    assert!(authority.release().is_ok());
}

/// NAA-WP5-A: an imported authority keys the fixed-purpose derivations with
/// the outgoing pepper exactly, and its converted sessions with their own
/// CSRF secrets and operator.
#[test]
fn converted_authority_keeps_the_outgoing_security_derivations() {
    use super::super::security::tests::{VISITOR, assert_fixture_pepper_vectors, expected};
    use super::super::security::{CreationOwner, PageUndoOwner, pre_login_csrf_token, session_csrf_token};
    let password_hash = hash(PASSWORD);
    let fx = Fixture::enabled(&password_hash);
    fx.convert_with(true, &generous()).unwrap();
    let clock: super::super::throttle::Clock = Arc::new(|| NOW);
    let allowances = fixture_allowances(super::super::service_tests::fixture_ledger(1), 8 * 1024 * 1024);
    let authority = AuthenticationAuthority::establish(fx.establish(), program(), allowances, clock).map_err(|(_, e)| e).unwrap();
    {
        let mut service = AuthenticationService::open(&authority, Settings::default()).unwrap();
        let security = service.security().unwrap();
        assert_fixture_pepper_vectors(&security);
        let fixture = super::super::service::ResolvedSession::fixture(USERNAME, VISITOR);
        assert!(!fx.eligible.is_empty());
        for (token, csrf, _) in &fx.eligible {
            let resolved = service.resolve_session(token).unwrap().expect("the original session continues");
            assert_eq!(session_csrf_token(&resolved), pre_login_csrf_token(csrf), "keyed by its own imported CSRF secret");
            let operator = security.creation_owner_key(CreationOwner::Operator(&resolved)).unwrap();
            assert_eq!(operator.as_str(), expected::OPERATOR, "operator continuity across conversion");
            let imported = security.page_undo_owner(PageUndoOwner::Session(&resolved)).unwrap();
            let same_secret = super::super::service::ResolvedSession::fixture(USERNAME, csrf);
            assert_eq!(Some(imported), security.page_undo_owner(PageUndoOwner::Session(&same_secret)));
            assert_ne!(security.page_undo_owner(PageUndoOwner::Session(&fixture)), security.page_undo_owner(PageUndoOwner::Session(&resolved)));
        }
    }
    let mut authority = authority;
    let settlement = authority.settle(Instant::now() + Duration::from_secs(5));
    assert!(settlement.complete(), "{settlement:?}");
    assert!(authority.release().is_ok());
}

#[test]
fn disabled_installation_converts_without_sessions_or_credential() {
    let fx = Fixture::disabled(true);
    let before = fx.application_rows();
    let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
    let (ledger, _) = approved(false, "", 1);
    let converted = fx.convert_with(true, &ledger).unwrap();
    assert!(!converted.enabled);
    assert_eq!(converted.sessions, Counts::default(), "no historical session is examined or imported");
    let installation = fx.establish();
    let store = installation.open().unwrap();
    let authority = store.opened_authority().clone();
    store.close().unwrap();
    assert!(!authority.enabled);
    assert_eq!(authority.csrf_pepper, PEPPER, "the pepper is kept");
    assert_eq!((authority.operator_username, authority.password_hash, authority.session_secret), (None, None, None));
    drop(installation);
    assert!(fx.native_sessions().is_empty());
    assert_eq!(fx.application_rows(), before);
    for (name, original) in &originals {
        assert_eq!(&identity_of(&fx.retired(converted.store).join(name)), original, "{name} retained exactly");
    }
    assert!(fs::symlink_metadata(fx.root.join(ENABLEMENT)).unwrap().is_dir());
    // Without a credential file only the enablement record is retired.
    let fx = Fixture::disabled(false);
    let converted = fx.convert_with(true, &generous()).unwrap();
    let mut names: Vec<String> =
        fs::read_dir(fx.retired(converted.store)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, [ENABLEMENT, retirement::MANIFEST]);
}

/// A legitimate historical credential larger than the 16 KiB inspection
/// (a long salt Node accepts) converts under its own reservation.
#[test]
fn credential_over_the_inspection_limit_converts() {
    let salt = secrets::base64url(&[7u8; 24 * 1024]).replace('-', "+").replace('_', "/");
    let password_hash = format!("scrypt$16384$8$1${salt}$ZGVyaXZlZGtleWRlcml2ZWRrZXk=");
    let fx = Fixture::enabled(&password_hash);
    assert!(fs::metadata(fx.root.join(CREDENTIAL)).unwrap().len() > 16 * 1024);
    assert_eq!(fx.standing(), Standing::UnexaminedLegacy, "size alone is no defect");
    let before = fx.application_rows();
    let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
    let (ledger, _) = approved(true, &password_hash, 1);
    let converted = fx.convert_with(true, &ledger).unwrap();
    assert!(converted.sizing.credential > 16 * 1024);
    assert_converted(&fx, &converted, &password_hash, &before, &originals);
}

// ---------------------------------------------------------------------------
// Refusals before anything durable changes.

/// Every file name under the root with its identity, recursively, beside
/// SQLite's own associated files of the application database (a reading
/// connection may create or remove its WAL index).
fn snapshot(root: &Path) -> Vec<(PathBuf, u64, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.to_string_lossy();
            if name.ends_with(".db-shm") || name.ends_with(".db-wal") {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                pending.push(path.clone());
                out.push((path, meta.ino(), Vec::new()));
            } else {
                out.push((path.clone(), meta.ino(), fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn structural_refusals_change_nothing() {
    let refused = |prepare: &dyn Fn(&Fixture), expected: ConversionError| {
        let fx = Fixture::enabled(&hash(PASSWORD));
        prepare(&fx);
        let before = snapshot(&fx.root);
        assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), expected);
        assert_eq!(snapshot(&fx.root), before, "{expected:?}: nothing changed");
    };
    refused(&|fx| fs::remove_file(fx.root.join(CREDENTIAL)).unwrap(), ConversionError::Source(SourceDefect::MissingCredential));
    for unsupported in ["scrypt$16384$8$1$c2FsdA==$=", "scrypt$16385$8$1$c2FsdA==$a2V5", "scrypt$1099511627776$8$1$c2FsdA==$a2V5"] {
        refused(
            &|fx| write_private(&fx.root.join(CREDENTIAL), credential_record(unsupported).as_bytes()),
            ConversionError::Source(SourceDefect::UnsupportedCredential),
        );
    }
    // Oversized material that is not the outgoing record.
    let padded = format!("{}{}", enablement_record(true).trim_end(), "x".repeat(17 * 1024));
    refused(&|fx| write_private(&fx.root.join(ENABLEMENT), padded.as_bytes()), ConversionError::Source(SourceDefect::Malformed(LegacyFile::Enablement)));
    // An application database without the session representation.
    refused(
        &|fx| {
            let conn = Connection::open(&fx.database).unwrap();
            conn.execute_batch("DROP TABLE sessions; CREATE TABLE sessions (id TEXT PRIMARY KEY, username TEXT)").unwrap();
        },
        ConversionError::Source(SourceDefect::SessionTable),
    );
    // Ambiguous material is not convertible at all.
    let fx = Fixture::enabled(&hash(PASSWORD));
    write_private(&fx.root.join(ENABLEMENT), b"not json");
    let before = snapshot(&fx.root);
    assert!(matches!(fx.convert_with(true, &generous()), Err(ConversionError::Refused(Standing::Ambiguous(_)))));
    assert_eq!(snapshot(&fx.root), before);
}

#[test]
fn conversion_requires_the_handoff_authority() {
    let fx = Fixture::enabled(&hash(PASSWORD));
    let before = snapshot(&fx.root);
    assert_eq!(fx.convert_with(false, &generous()).unwrap_err(), ConversionError::HandoffRequired);
    assert_eq!(snapshot(&fx.root), before);
    // Nothing exists either: absence never authorizes conversion.
    let empty = Fixture::new();
    assert_eq!(empty.convert_with(true, &generous()).unwrap_err(), ConversionError::Refused(Standing::Absent));
}

#[test]
fn historical_resource_incompatibility_is_reported_before_intent() {
    // A legitimate but very large historical credential (a 3 MiB salt):
    // more than one approved computation holds, within two.
    let salt = secrets::base64url(&vec![3u8; 3 * 1024 * 1024]).replace('-', "+").replace('_', "/");
    let password_hash = format!("scrypt$16384$8$1${salt}$ZGVyaXZlZGtleWRlcml2ZWRrZXk=");
    let fx = Fixture::enabled(&password_hash);
    let before = snapshot(&fx.root);
    let k = fs::metadata(fx.root.join(CREDENTIAL)).unwrap().len();
    let e = fs::metadata(fx.root.join(ENABLEMENT)).unwrap().len();
    let required = reservation_bytes(e, k, 32 + 32 + 8 + 64 + 64 + k).unwrap();
    // The approved allocation with one computation cannot hold the
    // conversion: the concrete requirement is returned, nothing changes.
    let (one, allocation) = approved(true, &password_hash, 1);
    assert!(allocation.computations.total.bytes < required);
    assert_eq!(
        fx.convert_with(true, &one).unwrap_err(),
        ConversionError::Unsupported {
            resource: Resource::CredentialComputations,
            required,
            available: allocation.computations.total.bytes
        }
    );
    assert_eq!(snapshot(&fx.root), before);
    // An adequate envelope (two computations) resolves it.
    let (two, allocation) = approved(true, &password_hash, 2);
    println!("one computation {} < required {required} <= two {}", one.capacities().get(Resource::CredentialComputations).total.bytes, allocation.computations.total.bytes);
    assert!(required <= allocation.computations.total.bytes);
    let converted = fx.convert_with(true, &two).unwrap();
    assert_eq!(converted.sizing.reserved, required);

    // An allocation smaller than the converted authority's own needs stops
    // first too, with that dimension's requirement.
    let fx = Fixture::enabled(&hash(PASSWORD));
    let before = snapshot(&fx.root);
    let (_, allocation) = approved(true, &hash(PASSWORD), 1);
    let small = ledger_of(allocation.authentication.total.bytes - 1, 1 << 34, Need::new(1, 1 << 34));
    assert_eq!(
        fx.convert_with(true, &small).unwrap_err(),
        ConversionError::Unsupported {
            resource: Resource::Authentication,
            required: allocation.authentication.total.bytes,
            available: allocation.authentication.total.bytes - 1
        }
    );
    // Capacity in use is not idle: refused, not waited for.
    let ledger = generous();
    let held = ledger.reserve(Class::Ordinary, &[(Resource::CredentialComputations, Need::new(1, 1))]).unwrap();
    assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), ConversionError::InUse(Resource::CredentialComputations));
    drop(held);
    assert_eq!(snapshot(&fx.root), before);
}

#[test]
fn reservation_formula_is_checked() {
    assert_eq!(reservation_bytes(0, 0, 0), Some(2 * 2_359_296 + 65_536));
    assert_eq!(reservation_bytes(100, 200, 1000), Some(2 * 2_359_296 + 4 * 300 + 5 * 1000 + 65_536));
    assert_eq!(reservation_bytes(u64::MAX, 1, 0), None);
    assert_eq!(reservation_bytes(0, 0, u64::MAX / 4), None);
    assert_eq!(authority_bound(u64::MAX), None);
}

// ---------------------------------------------------------------------------
// Interruption at every consequential boundary.

/// Asserts the invariants of an interrupted conversion: the enablement name
/// is never absent; before the exchange the outgoing record is intact and
/// operational, after it the sentinel holds the name; native authentication
/// is never operational before activation.
fn assert_interrupted(fx: &Fixture, stop: Stop, original: &(u64, u64, u32, i64, i64, Vec<u8>)) -> Option<(Identity, Identity)> {
    let enablement = fs::symlink_metadata(fx.root.join(ENABLEMENT)).expect("the enablement name is never absent");
    let retired = matches!(stop, Stop::AfterExchange | Stop::AfterCredential | Stop::AfterActivation);
    if retired {
        assert!(enablement.is_dir(), "{stop:?}: the sentinel holds the name");
    } else {
        assert_eq!(&identity_of(&fx.root.join(ENABLEMENT)), original, "{stop:?}: the outgoing record is untouched");
        assert!(fx.root.join(CREDENTIAL).exists());
    }
    let installation = fx.establish();
    match installation.standing().unwrap() {
        Standing::InterruptedPreparation(Origin::Conversion) => {
            assert!(matches!(installation.open(), Err(AuthError::NotAdmitted(_))), "{stop:?}: native not operational");
            let found = super::super::evidence::read(&installation.root).unwrap();
            match found {
                Some((Evidence::Preparing { installation, store, .. }, _)) => Some((installation, store)),
                other => panic!("{stop:?}: {other:?}"),
            }
        }
        Standing::Established { installation, store } => {
            assert_eq!(stop, Stop::AfterActivation);
            Some((installation, store))
        }
        // Qualification precedes B1: nothing durable was published.
        Standing::Unconverted if matches!(stop, Stop::DuringQualification | Stop::AfterQualification) => None,
        other => panic!("{stop:?}: {other:?}"),
    }
}

#[test]
fn interruption_at_every_boundary_recovers_deterministically() {
    for stop in [
        Stop::AfterQualification,
        Stop::AfterIntent,
        Stop::DuringPreparation,
        Stop::DuringImport,
        Stop::AfterCommit,
        Stop::AfterValidation,
        Stop::BeforeRetirement,
        Stop::AfterExchange,
        Stop::AfterCredential,
        Stop::AfterActivation,
    ] {
        let password_hash = hash(PASSWORD);
        let fx = Fixture::enabled(&password_hash);
        let before = fx.application_rows();
        let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
        let untouched = snapshot(&fx.root);
        let ledger = generous();
        stop::arm(stop);
        assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), ConversionError::Interrupted(stop), "{stop:?}");
        assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default(), "{stop:?}: nothing held after an interruption");
        let interrupted = assert_interrupted(&fx, stop, &originals[0].1);
        if stop == Stop::AfterQualification {
            // Qualification precedes B1 and leaves nothing behind, the
            // namespace it created included: the repetition is a fresh attempt.
            assert_eq!(interrupted, None);
            assert_eq!(snapshot(&fx.root), untouched, "nothing durable changed before B1");
            assert_eq!(fx.convert_with(false, &ledger).unwrap_err(), ConversionError::HandoffRequired);
            let converted = fx.convert_with(true, &ledger).unwrap();
            assert_converted(&fx, &converted, &password_hash, &before, &originals);
            continue;
        }
        let attempt = interrupted.unwrap();
        let converted = match stop {
            Stop::AfterExchange | Stop::AfterCredential => {
                // Roll-forward needs no handoff: the outgoing authority can
                // no longer operate.
                fx.convert_with(false, &ledger).unwrap()
            }
            Stop::AfterActivation => {
                assert_eq!(
                    fx.convert_with(true, &ledger).unwrap_err(),
                    ConversionError::Established { installation: attempt.0, store: attempt.1 },
                    "established: never converted again"
                );
                Converted { installation: attempt.0, store: attempt.1, enabled: true, sessions: Counts::default(), sizing: Sizing::default() }
            }
            _ => {
                // Before retirement the repetition needs a new handoff.
                assert_eq!(fx.convert_with(false, &ledger).unwrap_err(), ConversionError::HandoffRequired, "{stop:?}");
                fx.convert_with(true, &ledger).unwrap()
            }
        };
        assert_eq!((converted.installation, converted.store), attempt, "{stop:?}: the exact attempt identity completes");
        assert_converted(&fx, &converted, &password_hash, &before, &originals);
        assert_eq!(
            fx.convert_with(true, &ledger).unwrap_err(),
            ConversionError::Established { installation: attempt.0, store: attempt.1 },
            "{stop:?}"
        );
    }
}

#[test]
fn unidentified_preparation_is_left_as_it_is() {
    // A foreign entry in the attempt's directory.
    let fx = Fixture::enabled(&hash(PASSWORD));
    stop::arm(Stop::AfterValidation);
    assert!(fx.convert_with(true, &generous()).is_err());
    let (_, store) = assert_interrupted(&fx, Stop::AfterValidation, &identity_of(&fx.root.join(ENABLEMENT))).unwrap();
    write_private(&fx.retired(store).join("foreign"), b"x");
    let before = snapshot(&fx.root);
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), ConversionError::Unidentified(Artifact::Attempt));
    assert_eq!(snapshot(&fx.root), before);

    // A prepared store of other identities.
    let fx = Fixture::enabled(&hash(PASSWORD));
    stop::arm(Stop::AfterValidation);
    assert!(fx.convert_with(true, &generous()).is_err());
    let conn = Connection::open(fx.root.join(DIRECTORY).join(DATABASE)).unwrap();
    conn.execute("UPDATE authority SET store = ?1", ["00112233445566778899aabbccddeeff"]).unwrap();
    drop(conn);
    let before = snapshot(&fx.root);
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), ConversionError::Unidentified(Artifact::Store));
    assert_eq!(snapshot(&fx.root), before);
}

#[test]
fn sources_changed_before_retirement_stop_and_repeat_from_live_sources() {
    let fx = Fixture::enabled(&hash(PASSWORD));
    stop::arm(Stop::AfterValidation);
    assert!(fx.convert_with(true, &generous()).is_err());
    // The outgoing implementation changed the password meanwhile (it can,
    // before retirement): the repetition prepares the live authority.
    let replaced = hash("another password");
    write_private(&fx.root.join(CREDENTIAL), credential_record(&replaced).as_bytes());
    let converted = fx.convert_with(true, &generous()).unwrap();
    let installation = fx.establish();
    let store = installation.open().unwrap();
    assert_eq!(store.opened_authority().password_hash.as_deref(), Some(replaced.as_str()));
    store.close().unwrap();
    drop(installation);
    assert!(converted.enabled);
}

/// A source changed between preparation and retirement is detected by the
/// re-verification; nothing is retired, and the repetition prepares again.
#[test]
fn source_changes_during_preparation_stop_before_retirement() {
    let cases: [(&str, fn(&Path, &Path), SourceObject); 3] = [
        (
            "credential rewritten",
            |root, _| write_private(&root.join(CREDENTIAL), credential_record(&hash("changed")).as_bytes()),
            SourceObject::Credential,
        ),
        (
            "enablement replaced by an identical record",
            |root, _| {
                let bytes = fs::read(root.join(ENABLEMENT)).unwrap();
                fs::remove_file(root.join(ENABLEMENT)).unwrap();
                write_private(&root.join(ENABLEMENT), &bytes);
            },
            SourceObject::Enablement,
        ),
        (
            "session issued",
            |_, database| {
                let conn = Connection::open(database).unwrap();
                conn.execute(
                    "INSERT INTO sessions (id, username, created_at, expires_at, csrf_secret) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![secrets::session_id("late", SECRET), USERNAME, iso(NOW), iso(NOW + DAY), String::from(secrets::base64url(&[42; 32]).as_str())],
                )
                .unwrap();
            },
            SourceObject::Sessions,
        ),
    ];
    for (name, change, object) in cases {
        let fx = Fixture::enabled(&hash(PASSWORD));
        let (root, database) = (fx.root.clone(), fx.database.clone());
        stop::before_reverification(move || change(&root, &database));
        assert_eq!(
            fx.convert_with(true, &generous()).unwrap_err(),
            ConversionError::Source(SourceDefect::Changed(object)),
            "{name}"
        );
        assert!(fs::symlink_metadata(fx.root.join(ENABLEMENT)).unwrap().is_file(), "{name}: nothing retired");
        assert_eq!(fx.standing(), Standing::InterruptedPreparation(Origin::Conversion), "{name}");
        let converted = fx.convert_with(true, &generous()).unwrap();
        assert_eq!(converted.sessions.imported, if object == SourceObject::Sessions { 4 } else { 3 }, "{name}");
    }
}

// ---------------------------------------------------------------------------
// After retirement: roll forward only, fail closed.

#[test]
fn post_retirement_recovery_fails_closed_without_the_exact_prepared_authority() {
    let cases: [(&str, &dyn Fn(&Path), PreparedDefect); 4] = [
        ("missing", &|db| fs::remove_file(db).unwrap(), PreparedDefect::Missing),
        (
            "damaged",
            &|db| {
                let mut bytes = fs::read(db).unwrap();
                bytes[0..16].copy_from_slice(b"not a database!!");
                fs::write(db, bytes).unwrap();
            },
            PreparedDefect::Damaged,
        ),
        (
            "foreign",
            &|db| {
                Connection::open(db).unwrap().execute("UPDATE authority SET installation = ?1", ["00112233445566778899aabbccddeeff"]).unwrap();
            },
            PreparedDefect::Foreign,
        ),
        (
            "inconsistent",
            &|db| {
                Connection::open(db).unwrap().execute("DELETE FROM sessions WHERE id = (SELECT min(id) FROM sessions)", []).unwrap();
            },
            PreparedDefect::Inconsistent,
        ),
    ];
    for (name, damage, defect) in cases {
        let fx = Fixture::enabled(&hash(PASSWORD));
        let before = fx.application_rows();
        stop::arm(Stop::AfterExchange);
        assert!(fx.convert_with(true, &generous()).is_err());
        damage(&fx.root.join(DIRECTORY).join(DATABASE));
        let snapshot_before = snapshot(&fx.root);
        for handoff in [false, true] {
            assert_eq!(fx.convert_with(handoff, &generous()).unwrap_err(), ConversionError::PreparedAuthority(defect), "{name}");
        }
        assert_eq!(snapshot(&fx.root), snapshot_before, "{name}: nothing reconstructed, removed or restored");
        assert!(fs::symlink_metadata(fx.root.join(ENABLEMENT)).unwrap().is_dir(), "{name}: the outgoing authority stays retired");
        assert_eq!(fx.standing(), Standing::InterruptedPreparation(Origin::Conversion), "{name}: fail closed");
        assert_eq!(fx.application_rows(), before, "{name}: no historical session deleted or reread");
    }
}

#[test]
fn reappearing_legacy_material_never_restores_or_reconverts() {
    let fx = Fixture::enabled(&hash(PASSWORD));
    let converted = fx.convert_with(true, &generous()).unwrap();
    // Copies of the retired records reappear at the outgoing names (the
    // sentinel deliberately removed, which no protection claims to stop).
    let retired = fx.retired(converted.store);
    fs::remove_file(fx.root.join(ENABLEMENT).join("NOTICE")).unwrap();
    fs::remove_dir(fx.root.join(ENABLEMENT)).unwrap();
    for name in [ENABLEMENT, CREDENTIAL] {
        write_private(&fx.root.join(name), &fs::read(retired.join(name)).unwrap());
    }
    let before = snapshot(&fx.root);
    assert_eq!(
        fx.convert_with(true, &generous()).unwrap_err(),
        ConversionError::Established { installation: converted.installation, store: converted.store }
    );
    assert_eq!(snapshot(&fx.root), before);
    assert_eq!(fx.standing(), Standing::Established { installation: converted.installation, store: converted.store });
}

#[test]
fn retirement_namespace_is_reserved_against_managed_storage() {
    let fx = Fixture::new();
    for path in [fx.root.join(RETIRED), fx.root.join(RETIRED).join("x"), fx.root.join(EVIDENCE)] {
        let configured = [super::super::ManagedPath { role: super::super::ManagedRole::Backups, path }];
        assert!(
            matches!(Installation::establish(&fx.root, &configured), Err(AuthError::Collision(_))),
            "{configured:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The foreign holder probe.

const HOLDER_ENV: &str = "CREATORCRATE_CONVERSION_HOLDER";

/// Child entry: holds the database `HOLDER_ENV` names in a read transaction
/// until its standard input closes (`hold`), or reports whether another
/// process holds a lock of it (`probe`).
#[test]
#[ignore = "child process entry of the probe tests"]
fn lock_holder_child() {
    let Some(spec) = std::env::var_os(HOLDER_ENV) else { return };
    let spec = spec.to_string_lossy().into_owned();
    let (mode, path) = spec.split_once(':').unwrap();
    let mut out = std::io::stdout();
    match mode {
        "hold" => {
            let conn = Connection::open(path).unwrap();
            conn.execute_batch("BEGIN").unwrap();
            let _: i64 = conn.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
            writeln!(out, "ready").unwrap();
            out.flush().unwrap();
            let mut rest = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut rest);
            conn.execute_batch("COMMIT").unwrap();
        }
        // An idle WAL connection: no transaction, the shared memory open
        // (SQLite unlinks it when the last connection closes).
        "idle" => {
            let conn = Connection::open(path).unwrap();
            let _: i64 = conn.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
            writeln!(out, "ready").unwrap();
            out.flush().unwrap();
            let mut rest = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut rest);
            drop(conn);
        }
        _ => match probe::refuse_foreign_holders(&probe::Custody::default(), Path::new(path)) {
            Ok(()) => writeln!(out, "probe free").unwrap(),
            Err(ConversionError::ForeignHolder { object, .. }) => writeln!(out, "probe held {object:?}").unwrap(),
            Err(other) => writeln!(out, "probe failed {other:?}").unwrap(),
        },
    }
}

fn child(mode: &str, database: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "authentication::conversion::tests::lock_holder_child", "--nocapture", "--test-threads", "1"])
        .env(HOLDER_ENV, format!("{mode}:{}", database.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Waits for `marker` on the child's output (libtest writes the test's name
/// on the same line first); returns the rest of that line from the marker.
fn await_line(child: &mut Child, marker: &str) -> String {
    let stdout = child.stdout.as_mut().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "child ended before {marker}");
        if let Some(at) = line.find(marker) {
            return line[at..].trim().to_owned();
        }
    }
}

fn probe_from_another_process(database: &Path) -> String {
    let mut prober = child("probe", database);
    let line = await_line(&mut prober, "probe ");
    drop(prober.stdin.take());
    prober.wait().unwrap();
    line
}

#[test]
fn foreign_holder_is_detected_and_refused_before_anything_changes() {
    let fx = Fixture::enabled(&hash(PASSWORD));
    let mut holder = child("hold", &fx.database);
    await_line(&mut holder, "ready");
    let before = snapshot(&fx.root);
    let refusal = fx.convert_with(true, &generous()).unwrap_err();
    assert!(
        matches!(refusal, ConversionError::ForeignHolder { pid, .. } if pid == holder.id() as i32),
        "{refusal:?}"
    );
    assert_eq!(snapshot(&fx.root), before, "nothing changed while held");
    drop(holder.stdin.take());
    assert!(holder.wait().unwrap().success());
    fx.convert_with(true, &generous()).unwrap();
}

#[test]
fn probing_never_releases_this_process_locks() {
    let fx = Fixture::enabled(&hash(PASSWORD));
    let conn = Connection::open(&fx.database).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let _: i64 = conn.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
    let held = "probe held Database";
    assert_eq!(probe_from_another_process(&fx.database), held, "this process's read lock is visible");
    // An in-process holder is outside the handoff's affirmation: the probe
    // refuses without opening (and so without closing) anything.
    let before = descriptors_under(&fx.root);
    let refused = ConversionError::Unprobeable { object: super::Held::Database, errno: rustix::io::Errno::BUSY };
    assert_eq!(probe::refuse_foreign_holders(&probe::Custody::default(), &fx.database).unwrap_err(), refused);
    assert_eq!(probe::refuse_foreign_holders(&probe::Custody::default(), &fx.database).unwrap_err(), refused);
    // (A snapshot would read the database, and closing that read would
    // itself release the lock: what changed is checked by name instead.)
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), refused, "conversion refuses an in-process holder");
    for name in [EVIDENCE, DIRECTORY, RETIRED] {
        assert!(!fx.root.join(name).exists(), "{name}: nothing created");
    }
    assert!(fs::symlink_metadata(fx.root.join(ENABLEMENT)).unwrap().is_file() && fx.root.join(CREDENTIAL).is_file());
    assert_eq!(descriptors_under(&fx.root), before, "no probe descriptor opened or left");
    assert_eq!(probe_from_another_process(&fx.database), held, "probing released nothing");
    // Control: closing any other descriptor of a file releases this
    // process's locks of that file, which is why the probe never opens one
    // while this process holds the file.
    drop(fs::File::open(&fx.database).unwrap());
    assert_eq!(
        probe_from_another_process(&fx.database),
        "probe held SharedMemory",
        "an ordinary close released the database locks; the WAL index lock remains"
    );
    let mut shared = fx.database.clone().into_os_string();
    shared.push("-shm");
    drop(fs::File::open(&shared).unwrap());
    assert_eq!(probe_from_another_process(&fx.database), "probe free", "and closing one of the WAL index releases that one");
    drop(conn);
}

/// The descriptors of this process whose files lie at or under `root`, as
/// the kernel names them (an unlinked file with " (deleted)"), sorted.
fn descriptors_under(root: &Path) -> Vec<String> {
    let root = root.to_string_lossy().into_owned();
    let within = format!("{root}/");
    let mut found: Vec<String> = fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
        .map(|target| target.to_string_lossy().into_owned())
        .filter(|target| *target == root || target.starts_with(&within))
        .collect();
    found.sort();
    found
}

#[test]
fn probe_descriptors_are_released_and_never_accumulate() {
    let fx = Fixture::enabled(&hash(PASSWORD));
    let mut shared = fx.database.clone().into_os_string();
    shared.push("-shm");
    let shared = PathBuf::from(shared);
    assert_eq!(descriptors_under(&fx.root), Vec::<String>::new());

    // Repeated WAL connection lifetimes of another process: each creates the
    // shared memory, which the probe opens and closes again, and unlinks it
    // when it ends.
    let mut objects = std::collections::BTreeSet::new();
    for cycle in 0..10 {
        let mut idle = child("idle", &fx.database);
        await_line(&mut idle, "ready");
        let object = fs::metadata(&shared).unwrap();
        objects.insert((object.ino(), object.ctime_nsec()));
        assert!(
            matches!(probe::refuse_foreign_holders(&probe::Custody::default(), &fx.database), Err(ConversionError::ForeignHolder { .. })),
            "cycle {cycle}: the idle holder is seen"
        );
        assert!(
            matches!(
                probe::refuse_foreign_shared_memory_holders(&probe::Custody::default(), &fx.database),
                Err(ConversionError::ForeignHolder { object: super::Held::SharedMemory, .. })
            ),
            "cycle {cycle}: the idle holder's WAL index lock is seen"
        );
        assert_eq!(descriptors_under(&fx.root), Vec::<String>::new(), "cycle {cycle}: no probe descriptor retained");
        drop(idle.stdin.take());
        assert!(idle.wait().unwrap().success());
        assert!(!shared.exists(), "cycle {cycle}: the shared memory is unlinked");
        assert_eq!(descriptors_under(&fx.root), Vec::<String>::new(), "cycle {cycle}: no unlinked object retained");
    }
    // And this process's own: the probe runs only between them.
    for _ in 0..20 {
        let conn = Connection::open(&fx.database).unwrap();
        let _: i64 = conn.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
        drop(conn);
        probe::refuse_foreign_holders(&probe::Custody::default(), &fx.database).unwrap();
        assert_eq!(descriptors_under(&fx.root), Vec::<String>::new());
    }

    // Repeated conversion attempts: refused after their probe, interrupted
    // after their probes, then the interrupted conversion recovered.
    let ledger = generous();
    let held = ledger.reserve(Class::Ordinary, &[(Resource::CredentialComputations, Need::new(1, 1))]).unwrap();
    for _ in 0..10 {
        assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), ConversionError::InUse(Resource::CredentialComputations));
        assert_eq!(descriptors_under(&fx.root), Vec::<String>::new());
    }
    drop(held);
    for _ in 0..5 {
        stop::arm(Stop::BeforeRetirement);
        assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), ConversionError::Interrupted(Stop::BeforeRetirement));
        assert_eq!(descriptors_under(&fx.root), Vec::<String>::new());
    }
    fx.convert_with(true, &ledger).unwrap();
    assert_eq!(descriptors_under(&fx.root), Vec::<String>::new());
    println!(
        "probe descriptors: 10 foreign WAL lifetimes ({} shared-memory objects), 20 own, 10 refused and 5 interrupted attempts, recovery: 0 descriptors and 0 unlinked objects retained",
        objects.len()
    );
}

#[test]
fn probe_identity_changes_between_lookup_and_opening_are_refused_and_released() {
    let scratch = Scratch::new();
    let path = scratch.path.join("app.db");
    let replacement = scratch.path.join("replacement");
    fs::write(&path, b"first").unwrap();
    fs::write(&replacement, b"second").unwrap();
    let (from, to) = (replacement.clone(), path.clone());
    probe::hooks::before_opening_once(move || fs::rename(&from, &to).unwrap());
    let changed = ConversionError::Unprobeable { object: super::Held::Database, errno: rustix::io::Errno::AGAIN };
    assert_eq!(probe::refuse_foreign_holders(&probe::Custody::default(), &path).unwrap_err(), changed);
    assert_eq!(descriptors_under(&scratch.path), Vec::<String>::new(), "released, neither retained nor duplicated");
    // Replacement by an object this process holds is exceptional custody,
    // which fences the process: see the probe fence tests.
    println!("probe identity change: replaced object refused and released");
}

// ---------------------------------------------------------------------------
// Exceptional probe descriptor custody. The fence is the process's, so each
// case runs in a child process of its own.

const FENCE_ENV: &str = "CREATORCRATE_PROBE_FENCE";

/// Opens `path` in this process and holds a read transaction on it.
fn read_transaction(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("CREATE TABLE IF NOT EXISTS sessions (id TEXT); BEGIN").unwrap();
    let _: i64 = conn.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
    conn
}

/// Child entry: one exceptional probe (`FENCE_ENV` names how it arises) and
/// everything after it, in a process of its own; it panics on any failed
/// expectation and reports `fence ...` when all held.
#[test]
#[ignore = "child process entry of the probe fence tests"]
fn probe_fence_child() {
    use rustix::io::Errno;
    let Some(mode) = std::env::var_os(FENCE_ENV) else { return };
    let mode = mode.to_string_lossy().into_owned();
    assert_eq!(probe::fence_state(), probe::ProbeFence::Open);
    match mode.as_str() {
        "competing" => return competing_exceptional_probes(),
        "lifecycle" => return lifecycle_settlement(false),
        "lifecycle-owner" => return lifecycle_settlement(true),
        _ => {}
    }
    let fx = Fixture::enabled(&hash(PASSWORD));
    let untouched = snapshot(&fx.root);
    let ledger = generous();
    let assertion = LegacyHandoff::fixture_assertion();
    let convert = |installation: &Installation| installation.convert(Some(&assertion), &fx.sources(), &ledger, NOW);
    let installation = fx.establish();

    // The exceptional probe.
    let mut holder = None;
    let mut held_by_holder = 0;
    let errno = match mode.as_str() {
        "identification" => {
            probe::hooks::fail_identification_once(Errno::IO);
            Errno::IO
        }
        "release" => {
            probe::hooks::fail_release_once(Errno::IO);
            Errno::IO
        }
        // The handoff's in-process exclusion broken: an object this process
        // holds replaces the database between lookup and opening, so the
        // probe's descriptor is not the only one of it.
        "holder" | "abandoned" => {
            let held_path = fx.root.join("held.db");
            holder = Some(read_transaction(&held_path));
            held_by_holder = probe::descriptors_of_path(&held_path);
            assert!(held_by_holder > 0);
            let (from, to) = (held_path, fx.database.clone());
            probe::hooks::before_opening_once(move || fs::rename(&from, &to).unwrap());
            Errno::BUSY
        }
        other => panic!("unknown mode {other}"),
    };
    assert_eq!(
        convert(&installation).unwrap_err(),
        ConversionError::ProbeWithheld { object: super::Held::Database, errno },
        "{mode}: withheld and fenced, not an ordinary refusal"
    );
    assert_eq!(probe::fence_state(), probe::ProbeFence::Custody);
    assert!(installation.probe_custody.holds(), "{mode}: the installation owner holds it");
    let withheld = probe::descriptors_of_path(&fx.database);
    let expected = if holder.is_some() { held_by_holder + 1 } else { 1 };
    assert_eq!(withheld, expected, "{mode}: exactly the one withheld descriptor beside the holder's");
    if holder.is_some() {
        assert_eq!(probe_from_another_process(&fx.database), "probe held Database", "{mode}: the in-process lock is kept");
        for name in [EVIDENCE, DIRECTORY, RETIRED] {
            assert!(!fx.root.join(name).exists(), "{mode}: {name}: nothing created");
        }
    } else {
        assert_eq!(snapshot(&fx.root), untouched, "{mode}: nothing changed");
    }
    assert_eq!(installation.standing().unwrap(), Standing::Unconverted, "{mode}: eligibility unchanged");
    assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default());

    // Fenced: no further probe opens anything, whoever asks.
    for _ in 0..5 {
        assert_eq!(convert(&installation).unwrap_err(), ConversionError::ProbeFenced);
    }
    assert_eq!(probe::refuse_foreign_holders(&probe::Custody::default(), &fx.database).unwrap_err(), ConversionError::ProbeFenced);
    let others: Vec<(Result<Converted, ConversionError>, Vec<String>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let other = Fixture::enabled(&hash(PASSWORD));
                    probe::hooks::fail_identification_once(Errno::IO);
                    let result = other.convert_with(true, &generous());
                    (result, descriptors_under(&other.root))
                })
            })
            .collect();
        workers.into_iter().map(|worker| worker.join().unwrap()).collect()
    });
    for (result, descriptors) in &others {
        assert_eq!(result.as_ref().unwrap_err(), &ConversionError::ProbeFenced, "{mode}: competing installations are fenced");
        assert_eq!(descriptors, &Vec::<String>::new(), "{mode}: nothing opened by a fenced probe");
    }
    assert_eq!(probe::descriptors_of_path(&fx.database), withheld, "{mode}: the bound is one descriptor");

    let disposition = if mode == "abandoned" {
        // Defensive backstop, not settlement: the owner is destroyed
        // contrary to settlement eligibility while the in-process holder
        // still holds the file. Closing would release its lock, so the
        // descriptor and the installation exclusion both stay.
        drop(installation);
        assert_eq!(probe::fence_state(), probe::ProbeFence::Abandoned);
        assert_eq!(probe::descriptors_of_path(&fx.database), withheld, "abandoned, never closed unchecked");
        assert_eq!(probe_from_another_process(&fx.database), "probe held Database", "the lock is still kept");
        assert!(contended(&fx.root), "installation exclusion kept with the abandoned descriptor");
        let conn = holder.take().unwrap();
        conn.execute_batch("COMMIT").unwrap();
        drop(conn);
        assert_eq!(probe::descriptors_of_path(&fx.database), 1, "only the abandoned descriptor remains");
        assert!(
            matches!(Installation::establish(&fx.root, &[]), Err(AuthError::Ownership(OwnershipError::Contended))),
            "the installation cannot be reacquired in the process"
        );
        assert_eq!(probe::refuse_foreign_holders(&probe::Custody::default(), &fx.database).unwrap_err(), ConversionError::ProbeFenced);
        String::from("owner destroyed unsettled: descriptor and installation exclusion kept for the process (fence Abandoned)")
    } else {
        // Checked settlement by the installation owner itself (the enclosing
        // lifecycle's is exercised by `lifecycle_settlement`).
        let mut refused = Vec::new();
        if holder.is_some() {
            assert_eq!(installation.settle_closure(), Err(AuthError::ProbeCustody(Errno::BUSY)), "{mode}: a competing holder");
            refused.push("BUSY (competing holder)");
        }
        if mode == "identification" {
            probe::hooks::fail_identification_once(Errno::IO);
            assert_eq!(installation.settle_closure(), Err(AuthError::ProbeCustody(Errno::IO)), "{mode}: identity unavailable");
            refused.push("IO (identity unavailable)");
        }
        probe::hooks::fail_release_once(Errno::IO);
        assert_eq!(installation.settle_closure(), Err(AuthError::ProbeCustody(Errno::IO)), "{mode}: release verification unavailable");
        refused.push("IO (release verification unavailable)");
        assert!(installation.probe_custody.holds(), "{mode}: still in custody");
        assert_eq!(probe::descriptors_of_path(&fx.database), withheld, "{mode}: neither closed nor lost");
        assert_eq!(probe::fence_state(), probe::ProbeFence::Custody);
        assert!(contended(&fx.root), "{mode}: exclusion held");
        if let Some(conn) = holder.take() {
            assert_eq!(probe_from_another_process(&fx.database), "probe held Database", "{mode}: the lock is kept");
            conn.execute_batch("COMMIT").unwrap();
            drop(conn);
        }
        assert_eq!(installation.settle_closure(), Ok(()), "{mode}: settles once safe");
        assert!(!installation.probe_custody.holds());
        assert_eq!(probe::fence_state(), probe::ProbeFence::Closed);
        assert_eq!(probe::descriptors_of_path(&fx.database), 0, "{mode}: closed by checked settlement");
        assert!(contended(&fx.root), "{mode}: settlement releases nothing");
        assert_eq!(installation.settle_closure(), Ok(()), "{mode}: settled stays settled");
        drop(installation);
        released(&fx.root);
        // Still fenced for the process: a new owner of the same installation.
        let again = fx.establish();
        assert_eq!(convert(&again).unwrap_err(), ConversionError::ProbeFenced, "{mode}: not repeatable");
        assert_eq!(probe::fence_state(), probe::ProbeFence::Closed, "{mode}: never reopened");
        format!("checked settlement refused {} keeping custody and exclusion, then closed it; released with the settled owner", refused.join(", "))
    };
    println!(
        "fence {mode}: ProbeWithheld({errno:?}); 1 withheld descriptor; 5 repeated, 1 direct and 4 competing attempts fenced without opening; {disposition}; still fenced"
    );
}

/// Eight installations probe at once, each failing its identification: one
/// descriptor is withheld, every other attempt is fenced.
fn competing_exceptional_probes() {
    use rustix::io::Errno;
    let barrier = std::sync::Barrier::new(8);
    let attempts: Vec<(Fixture, Installation, Result<Converted, ConversionError>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let fx = Fixture::enabled(&hash(PASSWORD));
                    let installation = fx.establish();
                    let assertion = LegacyHandoff::fixture_assertion();
                    probe::hooks::fail_identification_once(Errno::IO);
                    barrier.wait();
                    let result = installation.convert(Some(&assertion), &fx.sources(), &generous(), NOW);
                    (fx, installation, result)
                })
            })
            .collect();
        workers.into_iter().map(|worker| worker.join().unwrap()).collect()
    });
    let withheld = attempts.iter().filter(|(_, _, result)| matches!(result, Err(ConversionError::ProbeWithheld { .. }))).count();
    let fenced = attempts.iter().filter(|(_, _, result)| matches!(result, Err(ConversionError::ProbeFenced))).count();
    assert_eq!((withheld, fenced), (1, 7), "exactly one withheld, every other fenced");
    let descriptors: usize = attempts.iter().map(|(fx, _, _)| probe::descriptors_of_path(&fx.database)).sum();
    assert_eq!(descriptors, 1, "one exceptional descriptor in the process");
    assert_eq!(attempts.iter().filter(|(_, installation, _)| installation.probe_custody.holds()).count(), 1);
    assert_eq!(probe::fence_state(), probe::ProbeFence::Custody);
    let (fixtures, installations): (Vec<Fixture>, Vec<Installation>) = attempts.into_iter().map(|(fx, installation, _)| (fx, installation)).unzip();
    drop(installations);
    assert_eq!(probe::fence_state(), probe::ProbeFence::Closed);
    assert_eq!(fixtures.iter().map(|fx| probe::descriptors_of_path(&fx.database)).sum::<usize>(), 0, "closed, the files still present");
    println!("fence competing: 8 concurrent exceptional probes: 1 withheld, 7 fenced; 1 descriptor in the process; closed with its owner");
}

/// Whether another owner of `root` is refused because it is owned.
fn contended(root: &Path) -> bool {
    matches!(InstallationOwnership::acquire(root), Err(OwnershipError::Contended))
}

/// Waits until `root` is no longer owned (a concurrent fork-to-exec window
/// may hold it briefly, NAA-OWN-01-R05).
fn released(root: &Path) {
    let until = Instant::now() + Duration::from_secs(3);
    while contended(root) {
        assert!(Instant::now() < until, "installation exclusion was not released");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// An engine with room for the authentication owner.
fn lifecycle_engine() -> std::io::Result<crate::jobs::Engine> {
    let mut all = Capacities::provisional(16, 1, 1024, 1, 0);
    for (resource, units, bytes) in [
        (Resource::Authentication, 9, 8 * (64 << 20)),
        (Resource::CredentialComputations, 2, 4 * (96 << 20)),
        (Resource::AuthenticationSettlement, 9, 1 << 20),
    ] {
        all = all.with(resource, Capacity { total: Need::new(units, bytes), protected: Need::default() });
    }
    crate::jobs::Engine::with_capacities(crate::jobs::Limits::QUALIFICATION, Arc::new(Instant::now), all)
}

/// The permanent enclosing lifecycle with a withheld descriptor in the
/// installation's custody: retirement reports the unsettled custody and
/// keeps release ineligible, attempted release keeps the installation in
/// the root with its exclusion, and a later retirement settles and releases
/// it once the competing holder is gone. `with_owner`: the installation
/// passes through the authentication owner (whose opening refuses the
/// unconverted installation) and returns to the root; otherwise engine
/// construction fails and the root keeps the installation directly.
fn lifecycle_settlement(with_owner: bool) {
    use crate::lifecycle::{self as life, Failure};
    use rustix::io::Errno;
    let mode = if with_owner { "lifecycle-owner" } else { "lifecycle" };
    let fx = Fixture::enabled(&hash(PASSWORD));
    let held_path = fx.root.join("held.db");
    let holder = read_transaction(&held_path);
    let held_by_holder = probe::descriptors_of_path(&held_path);
    let (from, to) = (held_path, fx.database.clone());
    let ledger = generous();
    let started = life::start(
        || {
            let installation = fx.establish();
            probe::hooks::before_opening_once(move || fs::rename(&from, &to).unwrap());
            let assertion = LegacyHandoff::fixture_assertion();
            let refused = installation.convert(Some(&assertion), &fx.sources(), &ledger, NOW).unwrap_err();
            assert_eq!(refused, ConversionError::ProbeWithheld { object: super::Held::Database, errno: Errno::BUSY });
            Ok(installation)
        },
        || if with_owner { lifecycle_engine() } else { Err(std::io::Error::other("construction")) },
        program(),
        |ledger| fixture_allowances(ledger, 8 << 20),
        Arc::new(|| NOW),
        Settings::default(),
        life::Database::Absent,
    );
    match &started {
        Err(Failure::Engine(_)) if !with_owner => {}
        Ok(()) if with_owner => {}
        other => panic!("{mode}: unexpected start {other:?}"),
    }
    assert_eq!(probe::fence_state(), probe::ProbeFence::Custody);
    let withheld = probe::descriptors_of_path(&fx.database);
    assert_eq!(withheld, held_by_holder + 1, "{mode}: one withheld descriptor beside the holder's");

    // Retirement: once the installation is back in the root, its checked
    // settlement refuses while the holder holds the file.
    let deadline = Instant::now() + Duration::from_secs(60);
    let until = Instant::now() + Duration::from_secs(20);
    let report = loop {
        let report = life::retire(deadline).unwrap();
        if report.unsettled.is_some() || Instant::now() > until {
            break report;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(report.unsettled, Some(AuthError::ProbeCustody(Errno::BUSY)), "{mode}: {report:?}");
    assert!(report.engine_ended && !report.eligible && !report.expired && !report.escalation_due(), "{mode}: {report:?}");
    let owner = format!("{:?}", report.authentication.as_ref().map(|(custody, _)| custody));
    for attempt in 0..3 {
        assert!(life::release().is_none(), "{mode}: release {attempt} refused");
        assert!(contended(&fx.root), "{mode}: exclusion held");
        assert_eq!(probe::descriptors_of_path(&fx.database), withheld, "{mode}: custody kept");
        assert_eq!(probe_from_another_process(&fx.database), "probe held Database", "{mode}: the holder's lock is kept");
        let report = life::retire(deadline).unwrap();
        assert_eq!(report.unsettled, Some(AuthError::ProbeCustody(Errno::BUSY)), "{mode}: still unsettled");
        assert!(!report.eligible);
    }
    // Still fenced, whoever asks, and still one exceptional descriptor.
    for _ in 0..3 {
        let other = Fixture::enabled(&hash(PASSWORD));
        assert_eq!(other.convert_with(true, &generous()).unwrap_err(), ConversionError::ProbeFenced);
        assert_eq!(descriptors_under(&other.root), Vec::<String>::new(), "{mode}: nothing opened by a fenced probe");
    }
    assert_eq!(probe::descriptors_of_path(&fx.database), withheld, "{mode}: the bound is one descriptor");

    // The holder ends; release verification unavailable still refuses.
    holder.execute_batch("COMMIT").unwrap();
    drop(holder);
    assert_eq!(probe::descriptors_of_path(&fx.database), 1, "{mode}: only the withheld descriptor remains");
    probe::hooks::fail_release_once(Errno::IO);
    let report = life::retire(deadline).unwrap();
    assert_eq!(report.unsettled, Some(AuthError::ProbeCustody(Errno::IO)), "{mode}: verification unavailable");
    assert!(!report.eligible && life::release().is_none() && contended(&fx.root));
    assert_eq!(probe::descriptors_of_path(&fx.database), 1, "{mode}: custody kept");
    assert_eq!(probe::fence_state(), probe::ProbeFence::Custody);

    // Subsequent checked settlement through the same lifecycle.
    let report = life::retire(deadline).unwrap();
    assert!(report.unsettled.is_none() && report.eligible && !report.expired, "{mode}: {report:?}");
    assert_eq!(probe::fence_state(), probe::ProbeFence::Closed);
    assert_eq!(probe::descriptors_of_path(&fx.database), 0, "{mode}: closed by checked settlement");
    assert!(contended(&fx.root), "{mode}: settlement releases nothing");
    let installation = life::release().expect("eligible release");
    assert!(contended(&fx.root), "{mode}: transfer keeps exclusion");
    drop(installation);
    released(&fx.root);
    assert!(life::release().is_none());
    let again = fx.establish();
    assert_eq!(again.convert(Some(&LegacyHandoff::fixture_assertion()), &fx.sources(), &generous(), NOW).unwrap_err(), ConversionError::ProbeFenced);
    assert_eq!(probe::fence_state(), probe::ProbeFence::Closed, "{mode}: never reopened");
    println!(
        "fence {mode}: ProbeWithheld(BUSY) in the root's installation (owner {owner}); retirement unsettled ProbeCustody(BUSY), ineligible; 3 refused releases kept custody, exclusion and the holder's lock; 3 fenced; release verification unavailable ProbeCustody(EIO); then settled, eligible, released; still fenced"
    );
}

#[test]
fn exceptional_probe_descriptors_stay_in_one_fenced_custody() {
    for mode in ["identification", "release", "holder", "abandoned", "competing", "lifecycle", "lifecycle-owner"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "authentication::conversion::tests::probe_fence_child", "--nocapture", "--test-threads", "1"])
            .env(FENCE_ENV, mode)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{mode}: {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
        let line = stdout.lines().find_map(|line| line.find("fence ").map(|at| &line[at..])).unwrap_or_else(|| panic!("{mode}: no report\n{stdout}"));
        println!("{line}");
    }
    assert_eq!(probe::fence_state(), probe::ProbeFence::Open, "this process never fenced");
}

// ---------------------------------------------------------------------------
// Mount identification.

#[test]
fn mount_identity_falls_back_to_the_descriptor_where_statx_cannot_report_it() {
    use rustix::io::Errno;
    use stop::Statx;
    let fx = Fixture::enabled(&hash(PASSWORD));
    let root = fs::File::open(&fx.root).unwrap();
    let mount = retirement::mount_of(&root, "").unwrap().expect("statx reports the mount here");
    assert_eq!(retirement::mount_of(&root, ENABLEMENT).unwrap(), Some(mount));
    let open = descriptors_under(&fx.root);
    for substitute in [Statx::WithoutMountId, Statx::Unavailable(Errno::NOSYS), Statx::Unavailable(Errno::PERM)] {
        stop::substitute_statx(Some(substitute));
        assert_eq!(retirement::mount_of(&root, "").unwrap(), Some(mount), "{substitute:?}: the same identity");
        assert_eq!(retirement::mount_of(&root, ENABLEMENT).unwrap(), Some(mount), "{substitute:?}");
        assert_eq!(retirement::mount_of(&root, "absent").unwrap(), None, "{substitute:?}");
        assert_eq!(descriptors_under(&fx.root), open, "{substitute:?}: no descriptor left");
    }
    stop::substitute_statx(None);
    drop(root);

    // Conversion through the fallback alone.
    for substitute in [Statx::Unavailable(Errno::NOSYS), Statx::WithoutMountId] {
        let password_hash = hash(PASSWORD);
        let fx = Fixture::enabled(&password_hash);
        let (before, originals) = (fx.application_rows(), originals(&fx, &[ENABLEMENT, CREDENTIAL]));
        stop::substitute_statx(Some(substitute));
        let converted = fx.convert_with(true, &generous()).unwrap();
        stop::substitute_statx(None);
        assert_converted(&fx, &converted, &password_hash, &before, &originals);
    }
    println!("mount identity: statx {mount}; the same through the descriptor without STATX_MNT_ID, with ENOSYS and with EPERM; conversion through the fallback");
}

#[test]
fn unidentifiable_mount_refuses_before_intent() {
    use rustix::io::Errno;
    use stop::Statx;
    let unidentified = |errno| ConversionError::Primitive { primitive: Primitive::Placement, errno };
    let cases: [(Result<Vec<u8>, Errno>, ConversionError); 4] = [
        (Err(Errno::NOENT), unidentified(Errno::NOENT)),
        (Ok(b"pos:\t0\nflags:\t02000000\n".to_vec()), unidentified(Errno::NOTSUP)),
        (Ok(b"pos:\t0\nmnt_id:\t31\nmnt_id:\t32\n".to_vec()), unidentified(Errno::NOTSUP)),
        (Ok(b"mnt_id:\t3x\n".to_vec()), unidentified(Errno::NOTSUP)),
    ];
    for (fdinfo, expected) in cases {
        let fx = Fixture::enabled(&hash(PASSWORD));
        let untouched = snapshot(&fx.root);
        let ledger = generous();
        stop::substitute_statx(Some(Statx::Unavailable(Errno::PERM)));
        stop::substitute_fdinfo(Some(fdinfo));
        assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), expected);
        stop::substitute_statx(None);
        stop::substitute_fdinfo(None);
        assert_eq!(snapshot(&fx.root), untouched, "{expected:?}: nothing changed, no namespace left");
        assert_eq!(fx.standing(), Standing::Unconverted);
        assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default());
    }

    // The object read through the descriptor must be the one looked up.
    let fx = Fixture::enabled(&hash(PASSWORD));
    let enablement = fx.root.join(ENABLEMENT);
    let copy = fx.root.join("enablement-copy");
    fs::copy(&enablement, &copy).unwrap();
    let (from, to) = (copy.clone(), enablement.clone());
    stop::before_opening_examined(ENABLEMENT, move || fs::rename(&from, &to).unwrap());
    stop::substitute_statx(Some(Statx::Unavailable(Errno::NOSYS)));
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), unidentified(Errno::AGAIN));
    stop::substitute_statx(None);
    for name in [EVIDENCE, DIRECTORY, RETIRED] {
        assert!(!fx.root.join(name).exists(), "{name}: nothing created");
    }
    assert_eq!(fx.standing(), Standing::Unconverted);
    println!("mount identity: procfs unavailable, mnt_id missing, duplicated or malformed, and an object replaced before opening: refused before B1");
}

#[test]
fn qualification_refusal_stops_before_intent_and_removes_only_its_own_objects() {
    use rustix::io::Errno;
    // Each primitive refused by the filesystem, and an interruption inside
    // the qualification after its exchange.
    for refusal in [Some(Primitive::Exchange), Some(Primitive::NoReplace), None] {
        let password_hash = hash(PASSWORD);
        let fx = Fixture::enabled(&password_hash);
        let before = fx.application_rows();
        let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
        let untouched = snapshot(&fx.root);
        let ledger = generous();
        let expected = match refusal {
            Some(primitive) => {
                stop::refuse(primitive, Errno::INVAL);
                ConversionError::Primitive { primitive, errno: Errno::INVAL }
            }
            None => {
                stop::arm(Stop::DuringQualification);
                ConversionError::Interrupted(Stop::DuringQualification)
            }
        };
        assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), expected);
        assert_eq!(snapshot(&fx.root), untouched, "{expected:?}: nothing published or retired, nothing left, the namespace it created removed");
        assert_eq!(fx.standing(), Standing::Unconverted, "{expected:?}: conversion eligibility unchanged");
        assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default());
        let converted = fx.convert_with(true, &ledger).unwrap();
        assert_converted(&fx, &converted, &password_hash, &before, &originals);
    }

    // An existing namespace holding something else is left as it is.
    let fx = Fixture::enabled(&hash(PASSWORD));
    let namespace = fx.root.join(RETIRED);
    fs::create_dir(&namespace).unwrap();
    fs::set_permissions(&namespace, fs::Permissions::from_mode(0o700)).unwrap();
    write_private(&namespace.join("unrelated"), b"kept");
    let untouched = snapshot(&fx.root);
    stop::refuse(Primitive::Exchange, Errno::INVAL);
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), ConversionError::Primitive { primitive: Primitive::Exchange, errno: Errno::INVAL });
    assert_eq!(snapshot(&fx.root), untouched);

    // A foreign object put into the qualification's directory while it
    // runs: the qualification's own objects are removed, the foreign one and
    // the directory holding it are left, and nothing is published.
    let planted = Rc::new(RefCell::new(None));
    let (watch, record) = (namespace.clone(), Rc::clone(&planted));
    stop::hold(Stop::DuringQualification, move || {
        let own = fs::read_dir(&watch)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().to_string_lossy().starts_with(retirement::QUALIFICATION_PREFIX))
            .unwrap();
        write_private(&own.join("foreign"), b"foreign");
        *record.borrow_mut() = Some(own);
    });
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), ConversionError::Unidentified(Artifact::Qualification));
    let own: PathBuf = planted.borrow_mut().take().unwrap();
    let left: Vec<String> = fs::read_dir(&own).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, vec!["foreign".to_owned()], "only the foreign object remains");
    assert_eq!(fs::read(own.join("foreign")).unwrap(), b"foreign");
    assert_eq!(fx.standing(), Standing::Unconverted);
    assert!(!fx.root.join(EVIDENCE).exists() && !fx.root.join(DIRECTORY).exists());
    fx.convert_with(true, &generous()).unwrap();
    assert_eq!(fs::read(own.join("foreign")).unwrap(), b"foreign", "still left after conversion");
}

#[test]
fn interrupted_preparation_is_examined_only_under_the_reservation() {
    use rustix::io::Errno;
    let password_hash = hash(PASSWORD);
    let fx = Fixture::enabled(&password_hash);
    let before = fx.application_rows();
    let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
    stop::arm(Stop::AfterValidation);
    assert!(fx.convert_with(true, &generous()).is_err());
    let attempt = assert_interrupted(&fx, Stop::AfterValidation, &originals[0].1).unwrap();
    let prepared = snapshot(&fx.root);

    // Capacity in use, a deployment that cannot hold the conversion, and a
    // refused qualification: each before the preparation is opened,
    // examined or removed.
    let ledger = generous();
    let held = ledger.reserve(Class::Ordinary, &[(Resource::CredentialComputations, Need::new(1, 1))]).unwrap();
    assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), ConversionError::InUse(Resource::CredentialComputations));
    drop(held);
    assert_eq!(snapshot(&fx.root), prepared, "in use: the preparation is kept");
    let small = ledger_of(1 << 34, 1 << 34, Need::new(1, 1024));
    assert!(matches!(
        fx.convert_with(true, &small).unwrap_err(),
        ConversionError::Unsupported { resource: Resource::CredentialComputations, .. }
    ));
    assert_eq!(snapshot(&fx.root), prepared, "unsupported: the preparation is kept");
    stop::refuse(Primitive::Exchange, Errno::INVAL);
    assert_eq!(fx.convert_with(true, &ledger).unwrap_err(), ConversionError::Primitive { primitive: Primitive::Exchange, errno: Errno::INVAL });
    assert_eq!(snapshot(&fx.root), prepared, "unqualified: the preparation is kept");
    assert_eq!(fx.standing(), Standing::InterruptedPreparation(Origin::Conversion));

    // The last step before the preparation is examined and removed sees
    // the conversion's reservation held and the preparation still there.
    let seen = Rc::new(Cell::new(None));
    let (watched, store_path, record) = (Arc::clone(&ledger), fx.root.join(DIRECTORY).join(DATABASE), Rc::clone(&seen));
    stop::hold(Stop::AfterQualification, move || {
        record.set(Some((watched.in_use(Resource::CredentialComputations), store_path.exists())));
    });
    let converted = fx.convert_with(true, &ledger).unwrap();
    assert_eq!(seen.take(), Some((Need::new(1, converted.sizing.reserved), true)));
    assert_eq!((converted.installation, converted.store), attempt, "the same attempt prepared again");
    assert_converted(&fx, &converted, &password_hash, &before, &originals);
}

#[test]
fn manifest_and_sentinel_are_confirmed_as_the_objects_examined() {
    // An identical copy put in place between examination and opening is
    // not the object examined: recovery refuses with nothing changed, and
    // completes once the name holds a stable object.
    for (name, artifact) in [(retirement::MANIFEST, Artifact::Manifest), ("NOTICE", Artifact::Sentinel)] {
        let password_hash = hash(PASSWORD);
        let fx = Fixture::enabled(&password_hash);
        let before = fx.application_rows();
        let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
        stop::arm(Stop::AfterExchange);
        assert!(fx.convert_with(true, &generous()).is_err());
        let (_, store) = assert_interrupted(&fx, Stop::AfterExchange, &originals[0].1).unwrap();
        let target = if name == "NOTICE" { fx.root.join(ENABLEMENT).join(name) } else { fx.retired(store).join(name) };
        let mode = fs::symlink_metadata(&target).unwrap().mode() & 0o7777;
        let copy = target.with_extension("copy");
        let swap = {
            let (target, copy) = (target.clone(), copy.clone());
            move || {
                fs::write(&copy, fs::read(&target).unwrap()).unwrap();
                fs::set_permissions(&copy, fs::Permissions::from_mode(mode)).unwrap();
                fs::rename(&copy, &target).unwrap();
            }
        };
        stop::before_opening_examined(name, swap);
        let examined = snapshot(&fx.root);
        assert_eq!(fx.convert_with(false, &generous()).unwrap_err(), ConversionError::Retirement(super::RetirementDefect::Questionable(artifact)));
        let after = snapshot(&fx.root);
        assert_eq!(after.len(), examined.len(), "{name}: nothing else changed");
        assert_eq!(fx.standing(), Standing::InterruptedPreparation(Origin::Conversion));
        let converted = fx.convert_with(false, &generous()).unwrap();
        assert_converted(&fx, &converted, &password_hash, &before, &originals);
    }
}

// ---------------------------------------------------------------------------
// Actual abrupt process termination (SIGKILL) at consequential boundaries,
// distinct from the simulated interruptions above (error returns that
// unwind) and from power loss (not exercised).

const CHILD_STOP: &str = "CREATORCRATE_CONVERSION_STOP";
const CHILD_ROOT: &str = "CREATORCRATE_CONVERSION_ROOT";
const CHILD_DATABASE: &str = "CREATORCRATE_CONVERSION_DATABASE";

/// Child entry: converts the installation the environment names and, at
/// the named boundary, reports and blocks until it is killed.
#[test]
#[ignore = "child process entry of the abrupt termination tests"]
fn conversion_child() {
    let (Some(stop), Some(root), Some(database)) =
        (std::env::var_os(CHILD_STOP), std::env::var_os(CHILD_ROOT), std::env::var_os(CHILD_DATABASE))
    else {
        return;
    };
    let stop = match stop.to_string_lossy().as_ref() {
        "DuringQualification" => Stop::DuringQualification,
        "DuringImport" => Stop::DuringImport,
        "AfterExchange" => Stop::AfterExchange,
        other => panic!("unknown boundary {other}"),
    };
    stop::hold(stop, move || {
        println!("held at {stop:?} by process {}", std::process::id());
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(120));
        std::process::exit(3);
    });
    let installation = Installation::establish(Path::new(&root), &[]).unwrap();
    let assertion = LegacyHandoff::fixture_assertion();
    let result = installation.convert(Some(&assertion), &Sources { application_database: Path::new(&database) }, &generous(), NOW);
    println!("not held: {result:?}");
}

/// Converts `fx` in a child process until it reaches `stop`, then kills it
/// with SIGKILL: nothing of the child runs after that point.
fn killed_at(fx: &Fixture, stop: &str) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "authentication::conversion::tests::conversion_child", "--nocapture", "--test-threads", "1"])
        .env(CHILD_STOP, stop)
        .env(CHILD_ROOT, &fx.root)
        .env(CHILD_DATABASE, &fx.database)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let line = await_line(&mut child, "held at ");
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(9), "{stop}: {status:?}");
    println!("abrupt termination: {line}; ended by signal {:?}", status.signal());
}

#[test]
fn abrupt_process_termination_recovers_from_durable_state() {
    let password_hash = hash(PASSWORD);

    // During qualification, before B1: nothing published; what the killed
    // qualification created is left as it is (nothing durable identifies
    // it) and does not prevent conversion.
    let fx = Fixture::enabled(&password_hash);
    let (before, kept) = (fx.application_rows(), originals(&fx, &[ENABLEMENT, CREDENTIAL]));
    killed_at(&fx, "DuringQualification");
    assert_eq!(assert_interrupted(&fx, Stop::DuringQualification, &kept[0].1), None);
    assert!(!fx.root.join(EVIDENCE).exists() && !fx.root.join(DIRECTORY).exists(), "nothing published");
    let left: Vec<PathBuf> = fs::read_dir(fx.root.join(RETIRED)).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(left.len(), 1);
    assert!(left[0].file_name().unwrap().to_string_lossy().starts_with(retirement::QUALIFICATION_PREFIX));
    let residue = snapshot(&left[0]);
    let converted = fx.convert_with(true, &generous()).unwrap();
    assert_converted(&fx, &converted, &password_hash, &before, &kept);
    assert_eq!(snapshot(&left[0]), residue, "the residue is left as it is");
    println!("abrupt during qualification: Unconverted, residue {} objects left untouched, converted afterwards", residue.len());

    // During the import transaction, before retirement: the original
    // authority is intact; the exact attempt is removed and prepared again.
    let fx = Fixture::enabled(&password_hash);
    let (before, kept) = (fx.application_rows(), originals(&fx, &[ENABLEMENT, CREDENTIAL]));
    killed_at(&fx, "DuringImport");
    let attempt = assert_interrupted(&fx, Stop::DuringImport, &kept[0].1).unwrap();
    let journal = fx.root.join(DIRECTORY).join(JOURNAL).exists();
    assert_eq!(fx.convert_with(false, &generous()).unwrap_err(), ConversionError::HandoffRequired);
    let converted = fx.convert_with(true, &generous()).unwrap();
    assert_eq!((converted.installation, converted.store), attempt);
    assert_converted(&fx, &converted, &password_hash, &before, &kept);
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), ConversionError::Established { installation: attempt.0, store: attempt.1 });
    println!("abrupt during import: hot journal left {journal}; preparation removed and repeated under the same attempt; established");

    // After the irreversible exchange, before Active: recovery rolls
    // forward without a handoff to the exact prepared authority.
    let fx = Fixture::enabled(&password_hash);
    let (before, kept) = (fx.application_rows(), originals(&fx, &[ENABLEMENT, CREDENTIAL]));
    killed_at(&fx, "AfterExchange");
    let attempt = assert_interrupted(&fx, Stop::AfterExchange, &kept[0].1).unwrap();
    let converted = fx.convert_with(false, &generous()).unwrap();
    assert_eq!((converted.installation, converted.store), attempt);
    assert_converted(&fx, &converted, &password_hash, &before, &kept);
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), ConversionError::Established { installation: attempt.0, store: attempt.1 });
    println!("abrupt after exchange: rolled forward to the exact prepared authority; established; reimport refused");

    // After the exchange with the prepared authority then missing: fail
    // closed, nothing reconstructed or restored.
    let fx = Fixture::enabled(&password_hash);
    let kept = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
    killed_at(&fx, "AfterExchange");
    let (_, store) = assert_interrupted(&fx, Stop::AfterExchange, &kept[0].1).unwrap();
    fs::remove_file(fx.root.join(DIRECTORY).join(DATABASE)).unwrap();
    let failed = snapshot(&fx.root);
    assert_eq!(fx.convert_with(true, &generous()).unwrap_err(), ConversionError::PreparedAuthority(PreparedDefect::Missing));
    assert_eq!(snapshot(&fx.root), failed, "nothing changed");
    assert!(fs::symlink_metadata(fx.root.join(ENABLEMENT)).unwrap().is_dir(), "the sentinel stays");
    assert_eq!(identity_of(&fx.retired(store).join(ENABLEMENT)), kept[0].1, "the retired record is kept");
    println!("abrupt after exchange, prepared authority missing: fails closed");
}

// ---------------------------------------------------------------------------
// Actual placement (fixture f05).

const PLACEMENT_ENV: &str = "CREATORCRATE_PLACEMENT_ROOT";

/// A root whose retirement namespace is a mount of its own, prepared by the
/// fixture (another filesystem, or a bind mount of the root's own
/// filesystem): retirement could not rename across it. Refused with the
/// mount identity from `statx` and from the descriptor alike.
#[test]
#[ignore = "needs a root whose retirement namespace is a separate mount (fixture f05)"]
fn retirement_placement_on_another_mount_stops_before_intent() {
    use rustix::io::Errno;
    use stop::Statx;
    let root = PathBuf::from(std::env::var_os(PLACEMENT_ENV).expect("the fixture names the prepared root"));
    let fx = Fixture::at(None, root).populated(&hash(PASSWORD));
    let same_device = fs::metadata(&fx.root).unwrap().dev() == fs::metadata(fx.root.join(RETIRED)).unwrap().dev();
    let untouched = snapshot(&fx.root);
    let ledger = generous();
    for substitute in [None, Some(Statx::WithoutMountId), Some(Statx::Unavailable(Errno::NOSYS)), Some(Statx::Unavailable(Errno::PERM))] {
        stop::substitute_statx(substitute);
        assert_eq!(
            fx.convert_with(true, &ledger).unwrap_err(),
            ConversionError::Primitive { primitive: Primitive::Placement, errno: Errno::XDEV },
            "{substitute:?}"
        );
        stop::substitute_statx(None);
        assert_eq!(snapshot(&fx.root), untouched, "{substitute:?}: nothing changed");
        assert_eq!(fx.standing(), Standing::Unconverted);
        assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default());
    }
    println!(
        "placement: separately mounted namespace (same device as the root: {same_device}) refused before B1 through statx and through the descriptor (no STATX_MNT_ID, ENOSYS, EPERM), nothing changed"
    );
}

// ---------------------------------------------------------------------------
// Measured resource coverage.

/// One large installation: a 40 KiB historical credential and 20,000
/// sessions. The conversion's own Rust allocations are measured on its
/// thread and SQLite's (both connections) by its process-wide high-water
/// mark; each must fit its share of the approved reservation.
#[test]
#[ignore = "measurement: run alone (SQLite's high-water mark is process-wide)"]
fn conversion_resources_are_measured_within_the_reservation() {
    let salt = secrets::base64url(&[9u8; 30 * 1024]).replace('-', "+").replace('_', "/");
    let password_hash = format!("scrypt$16384$8$1${salt}$ZGVyaXZlZGtleWRlcml2ZWRrZXk=");
    let mut fx = Fixture::new();
    write_private(&fx.root.join(ENABLEMENT), enablement_record(true).as_bytes());
    write_private(&fx.root.join(CREDENTIAL), credential_record(&password_hash).as_bytes());
    fx.database_with(&[]);
    {
        let conn = Connection::open(&fx.database).unwrap();
        conn.execute_batch("BEGIN").unwrap();
        for n in 0..20_000u32 {
            let token = format!("measured-{n}");
            let csrf = String::from(secrets::base64url(&n.to_le_bytes().repeat(8)).as_str());
            conn.execute(
                "INSERT INTO sessions (id, username, created_at, expires_at, csrf_secret) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![secrets::session_id(&token, SECRET), USERNAME, iso(NOW - DAY), iso(NOW + DAY), csrf],
            )
            .unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    fx.eligible.clear();
    let e = fs::metadata(fx.root.join(ENABLEMENT)).unwrap().len();
    let k = fs::metadata(fx.root.join(CREDENTIAL)).unwrap().len();
    let a = 32 + 32 + 8 + 64 + 64 + USERNAME.len() as u64 + password_hash.len() as u64;
    let rust_share = 4 * (e + k) + 5 * a + FIXED_BYTES;
    let sqlite_share = 2 * CONNECTION_BYTES;
    let (ledger, _) = approved(true, &password_hash, 1);
    let installation = fx.establish();
    let assertion = LegacyHandoff::fixture_assertion();
    // SAFETY: reads and resets SQLite's own process-wide counters.
    unsafe { rusqlite::ffi::sqlite3_memory_highwater(1) };
    let base = unsafe { rusqlite::ffi::sqlite3_memory_used() };
    let (result, rust_peak, _) =
        crate::allocations::measure(|| installation.convert(Some(&assertion), &fx.sources(), &ledger, NOW));
    let sqlite_peak = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) } - base;
    let converted = result.unwrap();
    drop(installation);
    println!(
        "measured: E={e} K={k} A={a} reserved={} rust_peak={rust_peak} rust_share={rust_share} sqlite_peak={sqlite_peak} sqlite_share={sqlite_share} imported={}",
        converted.sizing.reserved, converted.sessions.imported
    );
    assert_eq!(converted.sessions.imported, 20_000);
    // Reserved before reading, with A bounded from K; the exact A is no
    // larger.
    let bound = authority_bound(k).unwrap();
    assert!(a <= bound);
    assert_eq!(converted.sizing.reserved, reservation_bytes(e, k, bound).unwrap());
    println!("reserved with A bounded at {bound} (exact A {a})");
    assert!(rust_peak <= rust_share, "Rust peak {rust_peak} within {rust_share}");
    assert!((sqlite_peak.max(0) as u64) <= sqlite_share, "SQLite peak {sqlite_peak} within {sqlite_share}");
}

#[cfg(test)]
mod outgoing;

mod exclusive;

mod examination;
