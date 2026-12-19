use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use rustix::fs::{FileType, Mode};
use rustix::io::Errno;

use super::evidence::{Cleanup, Evidence, Identity, Operation, Origin, Phase, Unpublished};
use super::layout::{DATABASE, DIRECTORY, EVIDENCE, JOURNAL};
use super::*;
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};

/// Test-only fault points, armed per thread so parallel tests stay apart.
pub(crate) mod fault {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Fault {
        /// The next publication's read-back reports an unconfirmed outcome.
        PublicationUnconfirmed,
        /// A transition renames into place and then reports uncertainty.
        TransitionUnconfirmed,
        /// The next commit succeeds and then reports an unknown outcome.
        CommitUnconfirmed,
        /// Provisioning stops after publishing preparing evidence.
        StopAfterPreparing,
        /// Provisioning stops after committing the new store.
        StopAfterEstablishing,
        /// A synchronization of the installation root directory fails.
        RootSyncFails,
        /// The explicit rollback of a failed transaction is not confirmed.
        RollbackFails,
        /// A connection's checked closure fails, leaving it open.
        CloseFails,
    }

    thread_local! {
        /// The armed fault and how many of its points pass before it hits.
        static ARMED: Cell<Option<(Fault, u32)>> = const { Cell::new(None) };
    }

    pub(crate) fn arm(fault: Fault) {
        arm_after(fault, 0);
    }

    /// Arms `fault` to hit at its point after `pass` earlier ones pass.
    pub(crate) fn arm_after(fault: Fault, pass: u32) {
        ARMED.with(|armed| armed.set(Some((fault, pass))));
    }

    pub(crate) fn armed() -> bool {
        ARMED.with(|armed| armed.get().is_some())
    }

    pub(crate) fn take(fault: Fault) -> bool {
        ARMED.with(|armed| match armed.get() {
            Some((armed_fault, 0)) if armed_fault == fault => {
                armed.set(None);
                true
            }
            Some((armed_fault, pass)) if armed_fault == fault => {
                armed.set(Some((armed_fault, pass - 1)));
                false
            }
            _ => false,
        })
    }
}

use fault::Fault;

const PEPPER: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const SECRET: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const USERNAME: &str = "operator.one";
const HASH: &str = "scrypt$16384$8$1$c2FsdHNhbHRzYWx0c2FsdA==$ZGVyaXZlZGtleWRlcml2ZWRrZXk=";

fn initial(enabled: bool) -> InitialAuthority {
    InitialAuthority {
        enabled,
        operator_username: Some(USERNAME.to_owned()),
        password_hash: Some(HASH.to_owned()),
        session_secret: enabled.then(|| SECRET.to_owned()),
        csrf_pepper: PEPPER.to_owned(),
    }
}

struct Fixture {
    _scratch: Scratch,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let scratch = Scratch::new();
    let root = scratch.path.join("app");
    fs::create_dir(&root).unwrap();
    Fixture { _scratch: scratch, root }
}

/// Establishes an installation after an earlier owner of it was dropped.
/// A process that another test creates concurrently holds copies of every
/// descriptor between its fork and its exec, close-on-exec ones included,
/// so a release can take effect a little later (NAA-OWN-01-R05): only that
/// bounded window is waited out, never a contention that persists.
fn establish(root: &Path, configured: &[ManagedPath]) -> Result<Installation, AuthError> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match Installation::establish(root, configured) {
            Err(AuthError::Ownership(OwnershipError::Contended)) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

impl Fixture {
    fn establish(&self) -> Installation {
        establish(&self.root, &[]).unwrap()
    }

    fn provisioned(&self) -> (Installation, Provisioned) {
        let installation = self.establish();
        let provisioned = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).unwrap();
        (installation, provisioned)
    }

    fn directory(&self) -> PathBuf {
        self.root.join(DIRECTORY)
    }

    fn database(&self) -> PathBuf {
        self.directory().join(DATABASE)
    }

    fn evidence(&self) -> PathBuf {
        self.root.join(EVIDENCE)
    }

    /// The standing a fresh owner establishes.
    fn standing(&self) -> Result<Standing, AuthError> {
        self.establish().standing()
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn write_private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn identity(text: &str) -> Identity {
    Identity::parse(text).unwrap()
}

fn other_identity(than: Identity) -> Identity {
    let candidate = identity("00112233445566778899aabbccddeeff");
    if candidate == than { identity("ffeeddccbbaa99887766554433221100") } else { candidate }
}

/// Tolerates the bounded window in which a process concurrently created by
/// another test still holds a copy of a released descriptor.
fn acquirable(root: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match InstallationOwnership::acquire(root) {
            Ok(_) => return true,
            Err(OwnershipError::Contended) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return false,
        }
    }
}

fn contended(root: &Path) -> bool {
    matches!(InstallationOwnership::acquire(root), Err(OwnershipError::Contended))
}

#[test]
fn provisioning_establishes_private_validated_storage() {
    let fx = fixture();
    let (installation, provisioned) = fx.provisioned();
    assert_eq!(names(&fx.root), [DIRECTORY, EVIDENCE]);
    assert_eq!(names(&fx.directory()), [DATABASE]);
    assert_eq!(mode(&fx.directory()), 0o700);
    assert_eq!(mode(&fx.database()), 0o600);
    assert_eq!(mode(&fx.evidence()), 0o600);
    let evidence = fs::read(fx.evidence()).unwrap();
    let active = Evidence::Active { installation: provisioned.installation, store: provisioned.store };
    assert_eq!(evidence, active.encode().as_bytes());
    let text = String::from_utf8(evidence).unwrap();
    for secret in [PEPPER, SECRET, USERNAME, HASH] {
        assert!(!text.contains(secret), "the evidence holds no operational authority");
    }

    let store = installation.open().unwrap();
    let authority = store.authority().unwrap();
    assert_eq!(&authority, store.opened_authority());
    assert_eq!((authority.installation, authority.store), (provisioned.installation, provisioned.store));
    assert!(authority.enabled && !authority.retired);
    assert_eq!(authority.operator_username.as_deref(), Some(USERNAME));
    assert_eq!(authority.password_hash.as_deref(), Some(HASH));
    assert_eq!(authority.session_secret.as_deref(), Some(SECRET));
    assert_eq!(authority.csrf_pepper, PEPPER);
    assert_eq!(authority.generation, 1);
    let debug = format!("{authority:?}");
    for secret in [PEPPER, SECRET, USERNAME, HASH] {
        assert!(!debug.contains(secret));
    }
    let conn = store.raw();
    let pragma = |name: &str| conn.pragma_query_value(None, name, |row| row.get::<_, rusqlite::types::Value>(0)).unwrap();
    assert_eq!(pragma("application_id"), rusqlite::types::Value::Integer(i64::from(store::APPLICATION_ID)));
    assert_eq!(pragma("user_version"), rusqlite::types::Value::Integer(1));
    assert_eq!(pragma("journal_mode"), rusqlite::types::Value::Text("delete".to_owned()));
    assert_eq!(pragma("synchronous"), rusqlite::types::Value::Integer(3));
    let strict: i64 = conn
        .query_row("SELECT count(*) FROM pragma_table_list WHERE name IN ('authority', 'sessions') AND strict = 1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(strict, 2);
    let index: i64 = conn
        .query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'index' AND name = 'sessions_expiration'", [], |row| row.get(0))
        .unwrap();
    assert_eq!(index, 1);
    // The installation's one connection: no second store while it is open.
    assert_eq!(installation.open().err(), Some(AuthError::Connected));
    store.close().unwrap();
    assert_eq!(names(&fx.directory()), [DATABASE], "no journal or other file remains");
    assert_eq!(
        installation.standing().unwrap(),
        Standing::Established { installation: provisioned.installation, store: provisioned.store }
    );
    drop(installation);
    // Reopening with a fresh owner finds the same authority.
    let again = fx.establish();
    assert_eq!(again.open().unwrap().opened_authority(), &authority);
}

#[test]
fn stored_representations_are_preserved_for_each_mode() {
    let cases = [
        initial(true),
        initial(false),
        InitialAuthority { operator_username: None, password_hash: None, ..initial(false) },
    ];
    for case in cases {
        let fx = fixture();
        let installation = fx.establish();
        installation.provision(ProvisioningAuthority::affirmed(), case.clone()).unwrap();
        let store = installation.open().unwrap();
        let authority = store.authority().unwrap();
        assert_eq!(authority.enabled, case.enabled);
        assert_eq!(authority.operator_username, case.operator_username);
        assert_eq!(authority.password_hash, case.password_hash);
        assert_eq!(authority.session_secret, case.session_secret);
        assert_eq!(authority.csrf_pepper, case.csrf_pepper);
        let session = store
            .raw()
            .execute(
                "INSERT INTO sessions VALUES (?1, ?2, 'Zm9vYmFyYmF6cXV4', '2026-12-14T10:00:00.000Z', '2026-12-15T10:00:00.000Z', 1)",
                ["ab".repeat(32), USERNAME.to_owned()],
            )
            .unwrap();
        assert_eq!(session, 1);
        let row: (String, String, String) = store
            .raw()
            .query_row("SELECT csrf_secret, created_at, expires_at FROM sessions", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!(row, ("Zm9vYmFyYmF6cXV4".to_owned(), "2026-12-14T10:00:00.000Z".to_owned(), "2026-12-15T10:00:00.000Z".to_owned()));
        store.close().unwrap();
    }
}

#[test]
fn inconsistent_initial_authority_changes_nothing() {
    let cases = [
        InitialAuthority { session_secret: None, ..initial(true) },
        InitialAuthority { csrf_pepper: "short".to_owned(), ..initial(false) },
        InitialAuthority { csrf_pepper: PEPPER.to_uppercase(), ..initial(false) },
        InitialAuthority { password_hash: None, ..initial(false) },
        InitialAuthority { operator_username: Some(String::new()), ..initial(true) },
    ];
    for case in cases {
        let fx = fixture();
        let installation = fx.establish();
        let refused = installation.provision(ProvisioningAuthority::affirmed(), case).err();
        assert_eq!(refused, Some(AuthError::InvalidAuthority));
        assert!(names(&fx.root).is_empty());
    }
}

#[test]
fn absence_never_admits_and_provisioning_requires_it() {
    let fx = fixture();
    let installation = fx.establish();
    assert_eq!(installation.standing().unwrap(), Standing::Absent);
    assert_eq!(installation.open().err(), Some(AuthError::NotAdmitted(Standing::Absent)));
    assert!(names(&fx.root).is_empty(), "examination and refused opening create nothing");
    installation.provision(ProvisioningAuthority::affirmed(), initial(true)).unwrap();
    let refused = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
    assert!(matches!(refused, Some(AuthError::ProvisioningRefused(Standing::Established { .. }))));

    // Existing installation evidence of every kind contradicts provisioning.
    let legacy = fixture();
    write_private(&legacy.root.join(ENABLEMENT), legacy_disabled().as_bytes());
    let unverified = fixture();
    write_private(&unverified.root.join(ENABLEMENT), b"{}");
    let remnant = fixture();
    write_private(&remnant.root.join(".authentication-lifecycle.json.0011223344556677.tmp"), b"");
    let storage = fixture();
    fs::create_dir(storage.directory()).unwrap();
    fs::set_permissions(storage.directory(), fs::Permissions::from_mode(0o700)).unwrap();
    for (fx, standing) in [
        (&legacy, Standing::Unconverted),
        (&unverified, Standing::Ambiguous(Ambiguity::UnverifiedLegacy)),
        (&remnant, Standing::Ambiguous(Ambiguity::PublicationRemnant)),
        (&storage, Standing::Ambiguous(Ambiguity::StorageWithoutEvidence)),
    ] {
        let before = names(&fx.root);
        let installation = fx.establish();
        assert_eq!(installation.standing().unwrap(), standing);
        assert_eq!(installation.open().err(), Some(AuthError::NotAdmitted(standing.clone())));
        let refused = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
        assert_eq!(refused, Some(AuthError::ProvisioningRefused(standing)));
        assert_eq!(names(&fx.root), before, "nothing is created, removed or repaired");
    }
}

const ENABLEMENT: &str = "auth-enablement.json";
const CREDENTIAL: &str = "operator-credential.json";

/// The outgoing implementation's records, as it writes them.
fn legacy_disabled() -> String {
    format!("{{\n  \"enabled\": false,\n  \"csrfPepper\": \"{PEPPER}\"\n}}\n")
}

fn legacy_enabled() -> String {
    format!(
        "{{\n  \"enabled\": true,\n  \"sessionSecret\": \"{SECRET}\",\n  \"csrfPepper\": \"{PEPPER}\",\n  \"updatedAt\": \"2026-12-14T10:00:00.000Z\"\n}}\n"
    )
}

fn legacy_credential() -> String {
    format!("{{\n  \"username\": \"{USERNAME}\",\n  \"passwordHash\": \"{HASH}\"\n}}\n")
}

#[test]
fn legacy_files_establish_unconverted_only_when_verified() {
    fn classify(files: &[(&str, &[u8])]) -> Standing {
        let fx = fixture();
        for (name, bytes) in files {
            write_private(&fx.root.join(name), bytes);
        }
        let before: Vec<(String, Vec<u8>)> =
            names(&fx.root).into_iter().map(|n| { let b = fs::read(fx.root.join(&n)).unwrap(); (n, b) }).collect();
        let standing = fx.standing().unwrap();
        let after: Vec<(String, Vec<u8>)> =
            names(&fx.root).into_iter().map(|n| { let b = fs::read(fx.root.join(&n)).unwrap(); (n, b) }).collect();
        assert_eq!(before, after, "legacy files are never changed");
        standing
    }
    let (disabled, enabled, credential) = (legacy_disabled(), legacy_enabled(), legacy_credential());
    for files in [
        vec![(ENABLEMENT, disabled.as_bytes())],
        vec![(ENABLEMENT, enabled.as_bytes())],
        vec![(ENABLEMENT, disabled.as_bytes()), (CREDENTIAL, credential.as_bytes())],
        vec![(ENABLEMENT, enabled.as_bytes()), (CREDENTIAL, credential.as_bytes())],
    ] {
        assert_eq!(classify(&files), Standing::Unconverted);
    }

    let unverified = Standing::Ambiguous(Ambiguity::UnverifiedLegacy);
    let malformed: Vec<String> = vec![
        String::new(),
        "not json".to_owned(),
        "[]".to_owned(),
        "{}".to_owned(),
        disabled.replace("false", "\"false\""),
        disabled.replace(PEPPER, &PEPPER.to_uppercase()),
        disabled.replace(PEPPER, &PEPPER[..62]),
        disabled.replace("\n}", ",\n  \"extra\": 1\n}"),
        enabled.replace(&format!(",\n  \"sessionSecret\": \"{SECRET}\""), ""),
        enabled.replace("2026-12-14T10:00:00.000Z", "yesterday"),
        format!("\u{feff}{disabled}"),
    ];
    for bytes in &malformed {
        assert_eq!(classify(&[(ENABLEMENT, bytes.as_bytes())]), unverified, "{bytes:?}");
    }
    // Size alone is no defect (NAA-WP4-R4): a safe record beyond the bounded
    // inspection, valid or not, is left to conversion's accounted
    // examination; a malformed record within the limit beside it still is
    // unverified.
    let oversized = format!("{disabled}{}", " ".repeat(17 * 1024));
    let unexamined = Standing::UnexaminedLegacy;
    assert_eq!(classify(&[(ENABLEMENT, oversized.as_bytes())]), unexamined);
    assert_eq!(classify(&[(ENABLEMENT, format!("{}x", "y".repeat(17 * 1024)).as_bytes())]), unexamined);
    let large_credential = format!("{credential}{}", " ".repeat(17 * 1024));
    assert_eq!(classify(&[(ENABLEMENT, enabled.as_bytes()), (CREDENTIAL, large_credential.as_bytes())]), unexamined);
    assert_eq!(classify(&[(ENABLEMENT, oversized.as_bytes()), (CREDENTIAL, b"not json")]), unverified);
    assert_eq!(classify(&[(ENABLEMENT, b"not json"), (CREDENTIAL, large_credential.as_bytes())]), unverified);
    for bad in [
        credential.replace(USERNAME, "Operator.One"),
        credential.replace(USERNAME, "o."),
        credential.replace(HASH, "bcrypt$1$2$3$c2FsdA==$a2V5"),
        credential.replace(HASH, "scrypt$016384$8$1$c2FsdA==$a2V5"),
        credential.replace(HASH, "scrypt$16384$8$1$$a2V5"),
        credential.replace("\n}", ",\n  \"enabled\": true\n}"),
    ] {
        assert_eq!(classify(&[(ENABLEMENT, disabled.as_bytes()), (CREDENTIAL, bad.as_bytes())]), unverified, "{bad:?}");
    }
    // A credential without the enablement record the outgoing implementation
    // always establishes proves an installation, not its eligibility.
    assert_eq!(classify(&[(CREDENTIAL, credential.as_bytes())]), unverified);

    // A timestamp of the right shape must also name an actual instant.
    for valid in ["2024-02-29T23:59:59.999Z", "2000-02-29T00:00:00.000Z", "0000-01-01T00:00:00.000Z"] {
        let record = enabled.replace("2026-12-14T10:00:00.000Z", valid);
        assert_eq!(classify(&[(ENABLEMENT, record.as_bytes())]), Standing::Unconverted, "{valid}");
    }
    for invalid in [
        "2026-99-99T99:99:99.999Z",
        "2026-13-01T00:00:00.000Z",
        "2026-00-10T00:00:00.000Z",
        "2026-01-00T00:00:00.000Z",
        "2026-02-29T00:00:00.000Z",
        "1900-02-29T00:00:00.000Z",
        "2026-02-30T00:00:00.000Z",
        "2026-04-31T00:00:00.000Z",
        "2026-12-31T24:00:00.000Z",
        "2026-12-31T23:60:00.000Z",
        "2026-12-31T23:59:60.000Z",
        "2026-12-31T23:59:59.99Z ",
        "2026-12-31t23:59:59.999Z",
        "+026-12-31T23:59:59.999Z",
    ] {
        assert!(!layout::iso_timestamp(invalid), "{invalid}");
    }
    let record = enabled.replace("2026-12-14T10:00:00.000Z", "2026-99-99T99:99:99.999Z");
    assert_eq!(classify(&[(ENABLEMENT, record.as_bytes())]), unverified);

    // Unsafe objects under a legacy name, each left as it is.
    type Alteration = fn(&Fixture);
    let alterations: [Alteration; 6] = [
        |fx| symlink(fx.root.join("elsewhere.json"), fx.root.join(ENABLEMENT)).unwrap(),
        |fx| {
            write_private(&fx.root.join("elsewhere.json"), legacy_disabled().as_bytes());
            symlink(fx.root.join("elsewhere.json"), fx.root.join(ENABLEMENT)).unwrap();
        },
        |fx| fs::create_dir(fx.root.join(ENABLEMENT)).unwrap(),
        |fx| {
            let dir = rustix::fs::open(fx.root.as_path(), rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY, Mode::empty()).unwrap();
            rustix::fs::mknodat(&dir, ENABLEMENT, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
        },
        |fx| {
            write_private(&fx.root.join(ENABLEMENT), legacy_disabled().as_bytes());
            fs::hard_link(fx.root.join(ENABLEMENT), fx.root.join("second-name.json")).unwrap();
        },
        |fx| {
            write_private(&fx.root.join(ENABLEMENT), legacy_disabled().as_bytes());
            fs::set_permissions(fx.root.join(ENABLEMENT), fs::Permissions::from_mode(0o666)).unwrap();
        },
    ];
    for alter in alterations {
        let fx = fixture();
        alter(&fx);
        let before = names(&fx.root);
        let installation = fx.establish();
        assert_eq!(installation.standing().unwrap(), unverified);
        assert_eq!(installation.open().err(), Some(AuthError::NotAdmitted(unverified.clone())));
        assert_eq!(
            installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err(),
            Some(AuthError::ProvisioningRefused(unverified.clone())),
            "unverified legacy evidence still refuses initialization"
        );
        assert_eq!(names(&fx.root), before);
    }
}

#[test]
fn lost_authority_is_distinguished_from_absence() {
    let fx = fixture();
    let (installation, provisioned) = fx.provisioned();
    drop(installation);
    fs::remove_file(fx.database()).unwrap();
    let lost = Standing::AuthorityLost { installation: provisioned.installation };
    assert_eq!(fx.standing().unwrap(), lost);
    fs::remove_dir(fx.directory()).unwrap();
    assert_eq!(fx.standing().unwrap(), lost);
    let installation = fx.establish();
    assert_eq!(installation.open().err(), Some(AuthError::NotAdmitted(lost.clone())));
    assert_eq!(
        installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err(),
        Some(AuthError::ProvisioningRefused(lost))
    );
    assert_eq!(names(&fx.root), [EVIDENCE], "lost authority is never silently re-created");
}

#[test]
fn evidence_decoding_is_strict() {
    let a = "0123456789abcdef0123456789abcdef";
    let b = "fedcba9876543210fedcba9876543210";
    let c = "00000000000000000000000000000001";
    for evidence in [
        Evidence::Preparing { installation: identity(a), store: identity(b), origin: Origin::Provisioning },
        Evidence::Preparing { installation: identity(a), store: identity(b), origin: Origin::Conversion },
        Evidence::Active { installation: identity(a), store: identity(b) },
        Evidence::Reconstructing { installation: identity(a), former: identity(b), store: identity(c) },
    ] {
        assert_eq!(Evidence::decode(evidence.encode().as_bytes()), Ok(evidence));
    }
    let head = r#"{"format":"creatorcrate-authentication-lifecycle","version":1,"standing":"active""#;
    let valid = format!("{head},\"installation\":\"{a}\",\"store\":\"{b}\"}}\n");
    assert!(Evidence::decode(valid.as_bytes()).is_ok());
    let malformed = [
        String::new(),
        "not json".to_owned(),
        "[]".to_owned(),
        valid.trim_end().to_owned(),
        valid.replace(':', ": "),
        format!("{head},\"installation\":\"{a}\",\"store\":\"{b}\",\"store\":\"{b}\"}}\n"),
        format!("{head},\"installation\":\"{a}\",\"store\":\"{b}\",\"secret\":\"x\"}}\n"),
        format!("{head},\"installation\":\"{a}\"}}\n"),
        format!("{head},\"installation\":\"{}\",\"store\":\"{b}\"}}\n", a.to_uppercase()),
        format!("{head},\"installation\":\"{a}\",\"store\":\"{}\"}}\n", &b[..30]),
        valid.replace("\"version\":1", "\"version\":\"1\""),
        valid.replace("creatorcrate-authentication-lifecycle", "other"),
        valid.replace("\"active\"", "\"enabled\""),
        format!("{head},\"store\":\"{b}\",\"installation\":\"{a}\"}}\n"),
        format!(
            r#"{{"format":"creatorcrate-authentication-lifecycle","version":1,"standing":"reconstructing","installation":"{a}","former_store":"{b}","store":"{b}"}}"#
        ) + "\n",
        valid.clone() + " ".repeat(2000).as_str(),
    ];
    for bytes in malformed {
        assert_eq!(Evidence::decode(bytes.as_bytes()), Err(Damage::Malformed), "{bytes:?}");
    }
    // Version 2 carries the pepper binding (NAA-WP7-A-D04): without it, a
    // version-2 record is malformed. A later version is unsupported.
    let unbound = valid.replace("\"version\":1", "\"version\":2");
    assert_eq!(Evidence::decode(unbound.as_bytes()), Err(Damage::Malformed));
    let later = valid.replace("\"version\":1", "\"version\":3");
    assert_eq!(Evidence::decode(later.as_bytes()), Err(Damage::Unsupported));
}

#[test]
fn damaged_and_unsupported_evidence_is_refused_unrepaired() {
    let fx = fixture();
    let (installation, provisioned) = fx.provisioned();
    drop(installation);
    let good = fs::read(fx.evidence()).unwrap();
    let cases: [(Vec<u8>, Damage); 3] = [
        (b"{}\n".to_vec(), Damage::Malformed),
        ([good.as_slice(), b"x".as_slice()].concat(), Damage::Malformed),
        (String::from_utf8(good.clone()).unwrap().replace("\"version\":1", "\"version\":9").into_bytes(), Damage::Unsupported),
    ];
    for (bytes, damage) in cases {
        write_private(&fx.evidence(), &bytes);
        let installation = fx.establish();
        assert_eq!(installation.standing().err(), Some(AuthError::Evidence(damage)));
        assert_eq!(installation.open().err(), Some(AuthError::Evidence(damage)));
        assert_eq!(fs::read(fx.evidence()).unwrap(), bytes, "damaged evidence is left as it is");
    }
    write_private(&fx.evidence(), &good);
    assert!(matches!(fx.standing().unwrap(), Standing::Established { installation, .. } if installation == provisioned.installation));
}

#[test]
fn interrupted_and_reconstructing_evidence_is_classified() {
    let fx = fixture();
    let (installation, provisioned) = fx.provisioned();
    drop(installation);
    let (i, s) = (provisioned.installation, provisioned.store);
    let cases = [
        (Evidence::Preparing { installation: i, store: s, origin: Origin::Conversion }, Standing::InterruptedPreparation(Origin::Conversion)),
        (Evidence::Preparing { installation: i, store: s, origin: Origin::Provisioning }, Standing::InterruptedPreparation(Origin::Provisioning)),
        (Evidence::Reconstructing { installation: i, former: s, store: other_identity(s) }, Standing::InterruptedReconstruction),
        (Evidence::Active { installation: i, store: other_identity(s) }, Standing::MismatchedStore),
        (Evidence::Active { installation: other_identity(i), store: s }, Standing::ForeignStore),
    ];
    for (evidence, standing) in cases {
        write_private(&fx.evidence(), evidence.encode().as_bytes());
        let installation = fx.establish();
        assert_eq!(installation.standing().unwrap(), standing);
        assert_eq!(installation.open().err(), Some(AuthError::NotAdmitted(standing)));
    }
}

#[test]
fn foreign_retired_damaged_and_unsupported_stores_are_refused() {
    let fresh = || {
        let fx = fixture();
        drop(fx.provisioned());
        fx
    };
    // Another installation's store.
    let fx = fresh();
    let other = fresh();
    fs::copy(other.database(), fx.database()).unwrap();
    assert_eq!(fx.standing().unwrap(), Standing::ForeignStore);
    // Another kind of SQLite database.
    let fx = fresh();
    fs::remove_file(fx.database()).unwrap();
    Connection::open(fx.database()).unwrap().execute_batch("CREATE TABLE unrelated (x)").unwrap();
    fs::set_permissions(fx.database(), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fx.standing().unwrap(), Standing::ForeignStore);
    // Durably retired.
    let fx = fresh();
    Connection::open(fx.database()).unwrap().execute_batch("UPDATE authority SET activation = 'retired'").unwrap();
    assert_eq!(fx.standing().unwrap(), Standing::RetiredStore);
    // A later schema version.
    let fx = fresh();
    Connection::open(fx.database()).unwrap().execute_batch("PRAGMA user_version = 2").unwrap();
    assert_eq!(fx.standing().err(), Some(AuthError::UnsupportedSchema));
    assert_eq!(fx.establish().open().err(), Some(AuthError::UnsupportedSchema));
    // A changed schema.
    let fx = fresh();
    Connection::open(fx.database()).unwrap().execute_batch("CREATE TABLE extra (x)").unwrap();
    assert_eq!(fx.standing().err(), Some(AuthError::Corrupt(Object::Database)));
    // Inconsistent authority: a session of a later generation, or no row.
    let fx = fresh();
    Connection::open(fx.database())
        .unwrap()
        .execute_batch(&format!("INSERT INTO sessions VALUES ('{}', 'u', 's', 'c', 'e', 2)", "cd".repeat(32)))
        .unwrap();
    assert_eq!(fx.standing().err(), Some(AuthError::Inconsistent));
    let fx = fresh();
    Connection::open(fx.database()).unwrap().execute_batch("DELETE FROM authority").unwrap();
    assert_eq!(fx.standing().err(), Some(AuthError::Inconsistent));
    // Damaged bytes, truncation and an empty file.
    let fx = fresh();
    let mut bytes = fs::read(fx.database()).unwrap();
    bytes[..16].copy_from_slice(b"Not a database!\0");
    write_private(&fx.database(), &bytes);
    assert_eq!(fx.standing().err(), Some(AuthError::Corrupt(Object::Database)));
    write_private(&fx.database(), b"");
    assert_eq!(fx.standing().err(), Some(AuthError::Corrupt(Object::Database)));
    assert_eq!(fs::read(fx.database()).unwrap(), b"", "a damaged store is left as it is");
}

#[test]
fn questionable_storage_is_refused_and_left_unrepaired() {
    type Alteration = fn(&Fixture);
    let cases: [(Alteration, Object, Defect); 12] = [
        (|fx| fs::set_permissions(fx.database(), fs::Permissions::from_mode(0o644)).unwrap(), Object::Database, Defect::Permissions(0o644)),
        (|fx| fs::set_permissions(fx.directory(), fs::Permissions::from_mode(0o750)).unwrap(), Object::Directory, Defect::Permissions(0o750)),
        (|fx| fs::set_permissions(fx.evidence(), fs::Permissions::from_mode(0o644)).unwrap(), Object::Evidence, Defect::Permissions(0o644)),
        (
            |fx| {
                fs::rename(fx.database(), fx.root.join("elsewhere")).unwrap();
                symlink(fx.root.join("elsewhere"), fx.database()).unwrap();
            },
            Object::Database,
            Defect::SymbolicLink,
        ),
        (|fx| fs::hard_link(fx.database(), fx.root.join("second-name")).unwrap(), Object::Database, Defect::HardLinked),
        (
            |fx| {
                fs::rename(fx.directory(), fx.root.join("moved")).unwrap();
                symlink(fx.root.join("moved"), fx.directory()).unwrap();
            },
            Object::Directory,
            Defect::SymbolicLink,
        ),
        (
            |fx| {
                fs::rename(fx.evidence(), fx.root.join("evidence-elsewhere")).unwrap();
                symlink(fx.root.join("evidence-elsewhere"), fx.evidence()).unwrap();
            },
            Object::Evidence,
            Defect::SymbolicLink,
        ),
        (|fx| write_private(&fx.directory().join("authority.sqlite3-wal"), b""), Object::Entry, Defect::WriteAheadLog),
        (|fx| write_private(&fx.directory().join("authority.sqlite3-shm"), b""), Object::Entry, Defect::WriteAheadLog),
        (|fx| write_private(&fx.directory().join("notes.txt"), b""), Object::Entry, Defect::Unexpected),
        (
            |fx| {
                let path = fx.directory();
                let flags = rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY;
                let dir = rustix::fs::open(path.as_path(), flags, Mode::empty()).unwrap();
                rustix::fs::mknodat(&dir, JOURNAL, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
            },
            Object::Journal,
            Defect::WrongType,
        ),
        (|fx| fs::set_permissions(fx.directory().join(DATABASE), fs::Permissions::from_mode(0o400)).unwrap(), Object::Database, Defect::Permissions(0o400)),
    ];
    for (damage, object, defect) in cases {
        let fx = fixture();
        drop(fx.provisioned());
        damage(&fx);
        let before: Vec<(String, u32)> = names(&fx.root).into_iter().map(|n| { let m = mode(&fx.root.join(&n)); (n, m) }).collect();
        let installation = fx.establish();
        let expected = AuthError::Questionable { object, defect };
        assert_eq!(installation.standing().err(), Some(expected.clone()), "{object:?} {defect:?}");
        assert_eq!(installation.open().err(), Some(expected));
        let after: Vec<(String, u32)> = names(&fx.root).into_iter().map(|n| { let m = mode(&fx.root.join(&n)); (n, m) }).collect();
        assert_eq!(before, after, "nothing is repaired");
    }
}

#[test]
fn access_failure_is_distinguished() {
    let fx = fixture();
    let (installation, _) = fx.provisioned();
    fs::set_permissions(&fx.root, fs::Permissions::from_mode(0o300)).unwrap();
    let refused = installation.standing().err();
    fs::set_permissions(&fx.root, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(refused, Some(AuthError::Access { object: Object::Root, errno: rustix::io::Errno::ACCESS }));
    let fx = fixture();
    drop(fx.provisioned());
    fs::set_permissions(fx.directory(), fs::Permissions::from_mode(0o000)).unwrap();
    let refused = fx.establish().standing().err();
    fs::set_permissions(fx.directory(), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(refused, Some(AuthError::Access { object: Object::Directory, errno: rustix::io::Errno::ACCESS }));
}

#[test]
fn configured_storage_collisions_are_refused() {
    let fx = fixture();
    let base = fx.root.parent().unwrap().to_path_buf();
    let managed = |role, path: PathBuf| ManagedPath { role, path };
    let ordinary = [
        managed(ManagedRole::ApplicationDatabase, fx.root.join("creatorcrate.db")),
        managed(ManagedRole::Projects, base.join("projects")),
        managed(ManagedRole::Backups, fx.root.join("backups")),
        managed(ManagedRole::Previews, fx.root.join("previews")),
        managed(ManagedRole::ManagedAssets, fx.root.join("assets")),
        managed(ManagedRole::Temporary, fx.root.join("tmp")),
        managed(ManagedRole::Other, fx.root.join("authentication-lifecycle.json.bak")),
    ];
    assert!(establish(&fx.root, &ordinary).is_ok());
    drop(fx.provisioned());
    symlink(&fx.root, base.join("alias")).unwrap();
    let colliding = [
        managed(ManagedRole::ApplicationDatabase, fx.root.join("authentication/creatorcrate.db")),
        managed(ManagedRole::ApplicationDatabase, fx.root.join("authentication")),
        managed(ManagedRole::Backups, fx.root.join("authentication-lifecycle.json")),
        managed(ManagedRole::Temporary, fx.root.join(".authentication-lifecycle.json.1234.tmp")),
        managed(ManagedRole::Projects, fx.root.clone()),
        managed(ManagedRole::Projects, base.clone()),
        managed(ManagedRole::Projects, fx.root.join("x/../authentication/y")),
        managed(ManagedRole::Projects, base.join("alias")),
        managed(ManagedRole::Backups, base.join("alias/authentication")),
    ];
    for collision in colliding {
        let role = collision.role;
        let refused = establish(&fx.root, &[collision]).err();
        assert_eq!(refused, Some(AuthError::Collision(role)));
    }
    let relative = establish(&fx.root, &[managed(ManagedRole::Projects, PathBuf::from("data/projects"))]).err();
    assert_eq!(relative, Some(AuthError::Location(LocationError::ConfiguredNotAbsolute(ManagedRole::Projects))));
    assert_eq!(Installation::establish(Path::new("data/app"), &[]).err(), Some(AuthError::Location(LocationError::NotAbsolute)));
    assert!(acquirable(&fx.root), "a refused establishment keeps no ownership");
}

#[test]
fn dangling_and_identical_aliases_of_reserved_storage_are_refused() {
    let fx = fixture();
    let base = fx.root.parent().unwrap().to_path_buf();
    let managed = |role, path: PathBuf| ManagedPath { role, path };
    // Nothing reserved exists yet, so links to where it will be dangle.
    symlink(fx.root.join("authentication"), base.join("to-directory")).unwrap();
    symlink(fx.root.join("authentication/authority.sqlite3"), base.join("to-database")).unwrap();
    symlink(fx.root.join("authentication-lifecycle.json"), base.join("to-evidence")).unwrap();
    symlink(fx.root.join(".authentication-lifecycle.json.0011.tmp"), base.join("to-temporary")).unwrap();
    symlink("app/authentication", base.join("relative")).unwrap();
    symlink(base.join("relative"), base.join("chained")).unwrap();
    fs::create_dir(base.join("real")).unwrap();
    symlink("../app/./authentication", base.join("real/up")).unwrap();
    symlink(base.join("loop-b"), base.join("loop-a")).unwrap();
    symlink(base.join("loop-a"), base.join("loop-b")).unwrap();
    let colliding = [
        managed(ManagedRole::Backups, base.join("to-directory")),
        managed(ManagedRole::Backups, base.join("to-directory/archive")),
        managed(ManagedRole::ApplicationDatabase, base.join("to-database")),
        managed(ManagedRole::Other, base.join("to-evidence")),
        managed(ManagedRole::Temporary, base.join("to-temporary")),
        managed(ManagedRole::Projects, base.join("relative")),
        managed(ManagedRole::Projects, base.join("chained/sub")),
        managed(ManagedRole::Previews, base.join("real/up/previews")),
    ];
    for collision in colliding {
        let role = collision.role;
        assert_eq!(establish(&fx.root, &[collision]).err(), Some(AuthError::Collision(role)));
    }
    assert_eq!(
        establish(&fx.root, &[managed(ManagedRole::Projects, base.join("loop-a/x"))]).err(),
        Some(AuthError::Location(LocationError::ConfiguredUnresolvable(ManagedRole::Projects)))
    );
    // Dangling links to ordinary storage stay accepted.
    symlink(base.join("not-yet"), base.join("future-backups")).unwrap();
    symlink(fx.root.join("backups"), base.join("to-backups")).unwrap();
    let ordinary = [
        managed(ManagedRole::Backups, base.join("future-backups")),
        managed(ManagedRole::Backups, base.join("to-backups/daily")),
    ];
    assert!(establish(&fx.root, &ordinary).is_ok());
    assert!(names(&fx.root).is_empty(), "nothing reserved was created by the refusals");

    // Another name of an existing reserved object is the same object.
    drop(fx.provisioned());
    fs::hard_link(fx.evidence(), base.join("evidence-copy")).unwrap();
    assert_eq!(
        establish(&fx.root, &[managed(ManagedRole::Backups, base.join("evidence-copy"))]).err(),
        Some(AuthError::Collision(ManagedRole::Backups))
    );
    assert!(acquirable(&fx.root));
}

#[test]
fn mounted_aliases_of_reserved_storage_are_found() {
    let table = b"\
22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw
30 22 8:1 /srv/data /data rw,relatime - ext4 /dev/sda1 rw
31 30 8:1 /srv/data /data/backups/alias rw,relatime - ext4 /dev/sda1 rw
32 22 8:1 /srv /mnt/srv rw,relatime - ext4 /dev/sda1 rw
33 22 8:1 /srv/data/authentication /var/backups/auth\\040copy rw - ext4 /dev/sda1 rw
34 22 8:1 /srv/data/authentication-lifecycle.json /etc/evidence rw - ext4 /dev/sda1 rw
35 22 8:1 /srv/data/projects /projects rw - ext4 /dev/sda1 rw
36 22 9:2 /srv/data /other-device rw - ext4 /dev/sdb2 rw
37 22 0:4 net:[4026531840] /run/netns/x rw - nsfs nsfs rw
";
    let mounts = layout::parse_mounts(table).unwrap();
    assert_eq!(mounts.len(), 8, "a namespace file mount exposes no directory");
    assert_eq!(mounts[4].point, PathBuf::from("/var/backups/auth copy"));
    let aliases = layout::aliases(&mounts, Path::new("/data")).unwrap();
    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }
    assert_eq!(aliases.roots, paths(&["/srv/data", "/data/backups/alias", "/mnt/srv/data"]));
    assert_eq!(aliases.objects, paths(&["/var/backups/auth copy", "/etc/evidence"]));
    // Backup storage holding a mounted alias of the root, or of the
    // authentication directory, reaches reserved storage.
    for reached in [
        "/data/backups",
        "/data/backups/alias",
        "/data/backups/alias/authentication/x",
        "/mnt/srv/data/authentication-lifecycle.json",
        "/mnt",
        "/var/backups",
        "/var/backups/auth copy/authority.sqlite3",
        "/srv/data/.authentication-lifecycle.json.1.tmp",
    ] {
        assert!(aliases.reached_by(Path::new(reached)), "{reached}");
    }
    for clear in ["/data/backups/daily", "/data/backups/alias/projects", "/projects", "/other-device", "/var/backups-old", "/srv/other"] {
        assert!(!aliases.reached_by(Path::new(clear)), "{clear}");
    }
    // A separately mounted authentication directory: its own storage, on
    // another filesystem or elsewhere on the root's, is reserved wherever
    // it is shown, and a managed tree containing it reaches it. The root's
    // own filesystem stays as it was.
    let separate = b"\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
30 22 8:1 /srv/data /data rw - ext4 /dev/sda1 rw
40 30 9:2 /vault/auth /data/authentication rw - ext4 /dev/sdb2 rw
41 22 9:2 / /mnt/vault rw - ext4 /dev/sdb2 rw
42 22 9:2 /vault /backups/vault rw - ext4 /dev/sdb2 rw
43 22 9:2 /vault/auth/authority.sqlite3 /etc/db rw - ext4 /dev/sdb2 rw
44 22 9:2 /other /backups/other rw - ext4 /dev/sdb2 rw
45 22 8:1 /srv/keys /data/authentication-lifecycle.json rw - ext4 /dev/sda1 rw
46 22 8:1 /srv /backups/srv rw - ext4 /dev/sda1 rw
47 40 10:3 / /data/authentication/authority.sqlite3 rw - ext4 /dev/sdc3 rw
48 22 10:3 / /var/inner rw - ext4 /dev/sdc3 rw
";
    let aliases = layout::aliases(&layout::parse_mounts(separate).unwrap(), Path::new("/data")).unwrap();
    assert_eq!(aliases.roots, paths(&["/srv/data", "/backups/srv/data"]));
    assert_eq!(
        aliases.objects,
        paths(&["/mnt/vault/vault/auth", "/backups/vault/auth", "/etc/db", "/var/inner", "/srv/keys", "/backups/srv/keys"])
    );
    for reached in [
        "/backups",
        "/backups/vault",
        "/backups/vault/auth/authority.sqlite3",
        "/mnt/vault",
        "/mnt",
        "/etc",
        "/srv/keys",
        "/backups/srv",
        "/var/inner/x",
    ] {
        assert!(aliases.reached_by(Path::new(reached)), "{reached}");
    }
    for clear in ["/backups/other", "/backups/vault/other", "/mnt/vault/elsewhere", "/srv/other", "/var/inner-old"] {
        assert!(!aliases.reached_by(Path::new(clear)), "{clear}");
    }
    // Without the separate mount the same tree is ordinary storage.
    let plain = b"22 1 8:1 / / rw - ext4 a rw\n30 22 8:1 /srv/data /data rw - ext4 a rw\n41 22 9:2 / /mnt/vault rw - ext4 b rw\n";
    let aliases = layout::aliases(&layout::parse_mounts(plain).unwrap(), Path::new("/data")).unwrap();
    assert!(aliases.objects.is_empty() && !aliases.reached_by(Path::new("/mnt/vault")));

    // The latest of equally long mount points covers the root.
    let stacked =b"1 0 8:1 / / rw - ext4 a rw\n2 1 8:1 /x /data rw - ext4 a rw\n3 1 8:1 /y /data rw - ext4 a rw\n";
    let aliases = layout::aliases(&layout::parse_mounts(stacked).unwrap(), Path::new("/data")).unwrap();
    assert_eq!(aliases.roots, paths(&["/y"]));
    // A table that cannot be interpreted refuses.
    assert_eq!(layout::parse_mounts(b"1 2\n"), None);
    assert_eq!(layout::aliases(&layout::parse_mounts(b"1 0 8:1 / /other rw - ext4 a rw\n").unwrap(), Path::new("/data")), None);
}

#[test]
fn interrupted_provisioning_is_recognized_and_never_resumed() {
    for (stop, storage) in [(Fault::StopAfterPreparing, false), (Fault::StopAfterEstablishing, true)] {
        let fx = fixture();
        let installation = fx.establish();
        fault::arm(stop);
        let interrupted = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
        assert_eq!(interrupted, Some(AuthError::Simulated));
        assert_eq!(fx.directory().exists(), storage);
        let standing = Standing::InterruptedPreparation(Origin::Provisioning);
        assert_eq!(installation.standing().unwrap(), standing);
        assert_eq!(installation.open().err(), Some(AuthError::NotAdmitted(standing.clone())));
        assert_eq!(
            installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err(),
            Some(AuthError::ProvisioningRefused(standing))
        );
    }
}

#[test]
fn uncertain_publication_fences_until_standing_is_established() {
    // The preparing evidence's read-back is not confirmed.
    let fx = fixture();
    let installation = fx.establish();
    fault::arm(Fault::PublicationUnconfirmed);
    let failed = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
    assert_eq!(failed, Some(AuthError::Publication(PublicationError::Uncertain(rustix::io::Errno::IO))));
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    assert_eq!(installation.open().err(), Some(AuthError::Fenced(Fence::EvidencePublication)));
    assert_eq!(
        installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err(),
        Some(AuthError::Fenced(Fence::EvidencePublication))
    );
    assert!(!fx.directory().exists(), "nothing proceeds past an uncertain publication");
    assert_eq!(installation.standing().unwrap(), Standing::InterruptedPreparation(Origin::Provisioning));
    assert_eq!(installation.fenced(), None);

    // The active evidence was renamed into place, then reported uncertain
    // before its directory was synchronized: standing synchronizes it.
    let fx = fixture();
    let installation = fx.establish();
    fault::arm(Fault::TransitionUnconfirmed);
    let failed = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
    assert!(matches!(failed, Some(AuthError::Publication(PublicationError::Uncertain(_)))));
    assert_eq!(installation.open().err(), Some(AuthError::Fenced(Fence::EvidencePublication)));
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    installation.open().unwrap().close().unwrap();

    // A remnant beside active evidence authorizes nothing and changes nothing.
    write_private(&fx.root.join(".authentication-lifecycle.json.feedfacecafebeef.tmp"), b"{}");
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
}

#[test]
fn failed_directory_synchronization_is_settled_only_by_durability() {
    // The preparing evidence is renamed into place and readable, but its
    // directory synchronization fails: reading it back settles nothing.
    // (Provisioning's examination synchronizes first; its synchronization
    // passes.)
    let fx = fixture();
    let installation = fx.establish();
    fault::arm_after(Fault::RootSyncFails, 1);
    let failed = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
    assert_eq!(failed, Some(AuthError::Publication(PublicationError::Uncertain(rustix::io::Errno::IO))));
    assert!(!fault::armed(), "the failure was the publication's directory synchronization");
    assert!(fx.evidence().exists(), "the renamed record is visible");
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    // The durability confirmation fails again: the fence stays, nothing is
    // admitted and nothing proceeds.
    fault::arm(Fault::RootSyncFails);
    assert_eq!(
        installation.standing().err(),
        Some(AuthError::Publication(PublicationError::Uncertain(rustix::io::Errno::IO)))
    );
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    assert_eq!(installation.open().err(), Some(AuthError::Fenced(Fence::EvidencePublication)));
    assert_eq!(
        installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err(),
        Some(AuthError::Fenced(Fence::EvidencePublication))
    );
    assert!(!fx.directory().exists());
    // Once synchronized, the preparation's actual standing is established.
    assert_eq!(installation.standing().unwrap(), Standing::InterruptedPreparation(Origin::Provisioning));
    assert_eq!(installation.fenced(), None);

    // The same for the active evidence: the examination's and the preparing
    // record's directory synchronizations pass, the transition's fails.
    let fx = fixture();
    let installation = fx.establish();
    fault::arm_after(Fault::RootSyncFails, 2);
    let failed = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
    assert_eq!(failed, Some(AuthError::Publication(PublicationError::Uncertain(rustix::io::Errno::IO))));
    assert!(!fault::armed());
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    fault::arm(Fault::RootSyncFails);
    assert!(installation.standing().is_err());
    assert_eq!(installation.open().err(), Some(AuthError::Fenced(Fence::EvidencePublication)));
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    // Every examination synchronizes again, fence or none: a failure
    // refuses and fences.
    fault::arm(Fault::RootSyncFails);
    assert!(matches!(installation.standing().err(), Some(AuthError::Publication(PublicationError::Uncertain(_)))));
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    installation.open().unwrap().close().unwrap();
}

#[test]
fn replacement_owner_never_admits_unsynchronized_active_evidence() {
    // The active evidence is renamed into place and visible, its directory
    // synchronization fails, and the owner that saw it is gone before any
    // standing: its in-memory fence goes with it. A replacement owner, in
    // this process or after a restart, starts from the storage alone.
    let fx = fixture();
    let installation = fx.establish();
    fault::arm_after(Fault::RootSyncFails, 2);
    let failed = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
    assert!(matches!(failed, Some(AuthError::Publication(PublicationError::Uncertain(_)))));
    assert!(!fault::armed());
    let visible = fs::read(fx.evidence()).unwrap();
    assert!(visible.starts_with(br#"{"format":"creatorcrate-authentication-lifecycle","version":1,"standing":"active""#));
    drop(installation);

    // The replacement owner's own synchronization fails: the visible active
    // evidence is not admitted.
    let replacement = fx.establish();
    assert_eq!(replacement.fenced(), None, "nothing in memory carries over");
    fault::arm(Fault::RootSyncFails);
    assert_eq!(
        replacement.open().err(),
        Some(AuthError::Publication(PublicationError::Uncertain(rustix::io::Errno::IO)))
    );
    assert_eq!(replacement.fenced(), Some(Fence::EvidencePublication));
    assert_eq!(replacement.open().err(), Some(AuthError::Fenced(Fence::EvidencePublication)));
    // Once it has synchronized the evidence itself, it is established.
    assert!(matches!(replacement.standing().unwrap(), Standing::Established { .. }));
    replacement.open().unwrap().close().unwrap();
    drop(replacement);

    // Ordinary opening by another fresh owner synchronizes before admitting.
    let fresh = fx.establish();
    fault::arm(Fault::RootSyncFails);
    assert!(matches!(fresh.open().err(), Some(AuthError::Publication(PublicationError::Uncertain(_)))));
    assert!(!fault::armed());
    drop(fresh);
    let fresh = fx.establish();
    fresh.open().unwrap().close().unwrap();
}

#[test]
fn evidence_publication_never_replaces_unverified_evidence() {
    let fx = fixture();
    let (installation, provisioned) = fx.provisioned();
    let active = Evidence::Active { installation: provisioned.installation, store: provisioned.store };
    let before = fs::read(fx.evidence()).unwrap();
    let preparing = Evidence::Preparing {
        installation: provisioned.installation,
        store: provisioned.store,
        origin: Origin::Provisioning,
    };
    // The temporary written before the refused rename is removed again.
    assert_eq!(
        evidence::publish_first(&installation.root, &preparing),
        Err(PublicationError::NotPublished { phase: Phase::First, reason: Unpublished::Exists, cleanup: Cleanup::Removed })
    );
    // The present evidence is not the stated predecessor.
    assert_eq!(
        evidence::replace(&installation.root, &preparing, &active),
        Err(PublicationError::NotPublished {
            phase: Phase::Replacement,
            reason: Unpublished::PredecessorChanged,
            cleanup: Cleanup::NoTemporary
        })
    );
    // Only completion of a provisioning preparation is authorized here.
    assert_eq!(
        evidence::replace(&installation.root, &active, &preparing),
        Err(PublicationError::NotPublished {
            phase: Phase::Replacement,
            reason: Unpublished::Unauthorized,
            cleanup: Cleanup::NoTemporary
        })
    );
    assert_eq!(fs::read(fx.evidence()).unwrap(), before);
    assert_eq!(names(&fx.root), [DIRECTORY, EVIDENCE], "no temporary remains");
}

fn not_published(phase: Phase, operation: Operation, errno: Errno, cleanup: Cleanup) -> Result<(), PublicationError> {
    Err(PublicationError::NotPublished { phase, reason: Unpublished::Failed { operation, errno }, cleanup })
}

/// The evidence publication temporaries in `root`.
fn temporaries(root: &Path) -> Vec<String> {
    names(root).into_iter().filter(|name| name.starts_with(".authentication-lifecycle.json.")).collect()
}

/// Whether permission bits are enforced against this process (not root).
fn unprivileged() -> bool {
    !rustix::process::geteuid().is_root()
}

/// A first publication reports which operation failed and what became of
/// its temporary: none before it was created, removed after, and, when its
/// removal also fails, the original failure beside a temporary that remains
/// and keeps the installation's standing ambiguous.
#[test]
fn a_failed_first_publication_reports_its_operation_and_its_temporary() {
    let preparing = || Evidence::Preparing {
        installation: Identity::generate().unwrap(),
        store: Identity::generate().unwrap(),
        origin: Origin::Provisioning,
    };
    let first = Phase::First;

    // Before the temporary: nothing was created.
    let fx = fixture();
    let installation = fx.establish();
    for operation in [Operation::NameTemporary, Operation::CreateTemporary] {
        evidence::fault::fail(operation, Errno::ACCESS);
        let failed = evidence::publish_first(&installation.root, &preparing());
        assert_eq!(failed, not_published(first, operation, Errno::ACCESS, Cleanup::NoTemporary));
        assert!(names(&fx.root).is_empty(), "{operation:?}");
    }
    // The same for an installation root this user may not write.
    if unprivileged() {
        let mode = fs::metadata(&fx.root).unwrap().permissions();
        fs::set_permissions(&fx.root, fs::Permissions::from_mode(0o500)).unwrap();
        let failed = evidence::publish_first(&installation.root, &preparing());
        fs::set_permissions(&fx.root, mode).unwrap();
        assert_eq!(failed, not_published(first, Operation::CreateTemporary, Errno::ACCESS, Cleanup::NoTemporary));
        assert!(names(&fx.root).is_empty());
    }

    // After the temporary: it was removed again, and nothing changed.
    for operation in [
        Operation::ModeTemporary,
        Operation::WriteTemporary,
        Operation::SyncTemporary,
        Operation::InspectTemporary,
        Operation::RenameNoReplace,
    ] {
        evidence::fault::fail(operation, Errno::ACCESS);
        let failed = evidence::publish_first(&installation.root, &preparing());
        assert_eq!(failed, not_published(first, operation, Errno::ACCESS, Cleanup::Removed));
        assert!(names(&fx.root).is_empty(), "{operation:?}");
    }
    assert!(!evidence::fault::armed());
    assert_eq!(installation.standing().unwrap(), Standing::Absent);

    // Its removal fails too: the original failure is kept, the temporary
    // remains, and the next examination refuses the installation as an
    // ambiguous publication remnant, never as a new one.
    evidence::fault::fail(Operation::SyncTemporary, Errno::IO);
    evidence::fault::fail_cleanup(Errno::ACCESS);
    let failed = installation.published(evidence::publish_first(&installation.root, &preparing()));
    assert_eq!(
        failed.err(),
        Some(AuthError::Publication(PublicationError::NotPublished {
            phase: first,
            reason: Unpublished::Failed { operation: Operation::SyncTemporary, errno: Errno::IO },
            cleanup: Cleanup::NotRemoved(Errno::ACCESS),
        }))
    );
    assert!(!evidence::fault::armed());
    assert_eq!(installation.fenced(), None, "nothing was published: no uncertainty");
    assert_eq!(temporaries(&fx.root).len(), 1, "the temporary that could not be removed remains");
    assert!(!fx.evidence().exists());
    assert_eq!(installation.standing().unwrap(), Standing::Ambiguous(Ambiguity::PublicationRemnant));
    assert_eq!(
        installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err(),
        Some(AuthError::ProvisioningRefused(Standing::Ambiguous(Ambiguity::PublicationRemnant)))
    );

    // A rename whose outcome is not known stays uncertain and fences; the
    // temporary it may have consumed is not removed.
    let fx = fixture();
    let installation = fx.establish();
    evidence::fault::fail(Operation::RenameNoReplace, Errno::IO);
    let failed = installation.published(evidence::publish_first(&installation.root, &preparing()));
    assert_eq!(failed.err(), Some(AuthError::Publication(PublicationError::Uncertain(Errno::IO))));
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    assert_eq!(temporaries(&fx.root).len(), 1);
}

/// The same for a replacement of verified evidence, whose predecessor is
/// read first: the evidence is never changed by a failure that left the
/// name unchanged, and a remaining temporary beside it changes no standing.
#[test]
fn a_failed_replacement_reports_its_operation_and_its_temporary() {
    let fx = fixture();
    let installation = fx.establish();
    let (identity, store) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let preparing = Evidence::Preparing { installation: identity, store, origin: Origin::Provisioning };
    let active = Evidence::Active { installation: identity, store };
    evidence::publish_first(&installation.root, &preparing).unwrap();
    let before = fs::read(fx.evidence()).unwrap();
    let interrupted = Standing::InterruptedPreparation(Origin::Provisioning);
    let replacement = Phase::Replacement;
    let unchanged = |operation: Operation| {
        assert_eq!(fs::read(fx.evidence()).unwrap(), before, "{operation:?}");
        assert_eq!(names(&fx.root), [EVIDENCE], "{operation:?}");
    };

    // Before the temporary: the predecessor could not be read.
    for operation in [Operation::OpenPredecessor, Operation::ReadPredecessor] {
        evidence::fault::fail(operation, Errno::ACCESS);
        let failed = evidence::replace(&installation.root, &preparing, &active);
        assert_eq!(failed, not_published(replacement, operation, Errno::ACCESS, Cleanup::NoTemporary));
        unchanged(operation);
    }
    if unprivileged() {
        fs::set_permissions(fx.evidence(), fs::Permissions::from_mode(0o000)).unwrap();
        let failed = evidence::replace(&installation.root, &preparing, &active);
        fs::set_permissions(fx.evidence(), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(failed, not_published(replacement, Operation::OpenPredecessor, Errno::ACCESS, Cleanup::NoTemporary));
        unchanged(Operation::OpenPredecessor);
    }
    // A predecessor that is not acceptable as it is stays a changed one.
    fs::set_permissions(fx.evidence(), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        evidence::replace(&installation.root, &preparing, &active),
        Err(PublicationError::NotPublished {
            phase: replacement,
            reason: Unpublished::PredecessorChanged,
            cleanup: Cleanup::NoTemporary
        })
    );
    fs::set_permissions(fx.evidence(), fs::Permissions::from_mode(0o600)).unwrap();

    // After the temporary: it was removed again.
    for operation in [
        Operation::CreateTemporary,
        Operation::ModeTemporary,
        Operation::WriteTemporary,
        Operation::SyncTemporary,
        Operation::InspectTemporary,
        Operation::RenameReplace,
    ] {
        let cleanup = if operation == Operation::CreateTemporary { Cleanup::NoTemporary } else { Cleanup::Removed };
        evidence::fault::fail(operation, Errno::ACCESS);
        let failed = evidence::replace(&installation.root, &preparing, &active);
        assert_eq!(failed, not_published(replacement, operation, Errno::ACCESS, cleanup));
        unchanged(operation);
    }
    assert!(!evidence::fault::armed());

    // Its removal fails too: the original failure is kept and the
    // temporary remains beside the unchanged evidence, which stays the
    // interrupted preparation it was.
    evidence::fault::fail(Operation::WriteTemporary, Errno::NOSPC);
    evidence::fault::fail_cleanup(Errno::BUSY);
    assert_eq!(
        evidence::replace(&installation.root, &preparing, &active),
        not_published(replacement, Operation::WriteTemporary, Errno::NOSPC, Cleanup::NotRemoved(Errno::BUSY))
    );
    assert_eq!(fs::read(fx.evidence()).unwrap(), before);
    assert_eq!(temporaries(&fx.root).len(), 1);
    assert_eq!(installation.standing().unwrap(), interrupted);

    // A replacing rename whose outcome is not known stays uncertain.
    evidence::fault::fail(Operation::RenameReplace, Errno::IO);
    let failed = installation.published(evidence::replace(&installation.root, &preparing, &active));
    assert_eq!(failed.err(), Some(AuthError::Publication(PublicationError::Uncertain(Errno::IO))));
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    assert_eq!(installation.standing().unwrap(), interrupted);
    assert_eq!(installation.fenced(), None);

    // Once nothing fails, the replacement publishes and verifies.
    evidence::replace(&installation.root, &preparing, &active).unwrap();
    assert_eq!(evidence::read(&installation.root).unwrap().map(|(found, _)| found), Some(active));
}

/// A publication failure is one bounded line naming its phase, operation,
/// target, operating-system error and cleanup, with no identity or record
/// contents.
#[test]
fn a_publication_failure_names_its_phase_operation_and_cleanup() {
    let text = |error: PublicationError| AuthError::Publication(error).to_string();
    let created = text(PublicationError::NotPublished {
        phase: Phase::First,
        reason: Unpublished::Failed { operation: Operation::CreateTemporary, errno: Errno::ACCESS },
        cleanup: Cleanup::NoTemporary,
    });
    assert_eq!(
        created,
        "lifecycle evidence publication: first publication of preparing evidence not published, the evidence name is unchanged: \
         exclusive creation (openat O_CREAT|O_EXCL) of the evidence temporary .authentication-lifecycle.json.<random>.tmp \
         in the installation root failed: Permission denied (os error 13); no temporary was created"
    );
    let kept = text(PublicationError::NotPublished {
        phase: Phase::Replacement,
        reason: Unpublished::Failed { operation: Operation::SyncTemporary, errno: Errno::IO },
        cleanup: Cleanup::NotRemoved(Errno::ACCESS),
    });
    assert!(kept.starts_with("lifecycle evidence publication: replacement publication not published"), "{kept}");
    assert!(kept.contains("synchronizing (fsync) the evidence temporary") && kept.contains("Input/output error (os error 5)"), "{kept}");
    assert!(kept.ends_with("the temporary could not be removed (Permission denied (os error 13)) and may remain in the installation root"), "{kept}");
    let renamed = text(PublicationError::NotPublished {
        phase: Phase::Replacement,
        reason: Unpublished::Failed { operation: Operation::RenameReplace, errno: Errno::ACCESS },
        cleanup: Cleanup::Removed,
    });
    assert!(renamed.contains("renaming (renameat) the evidence temporary over the present evidence authentication-lifecycle.json"), "{renamed}");
    assert!(renamed.ends_with("; the temporary was removed"), "{renamed}");
    let uncertain = text(PublicationError::Uncertain(Errno::IO));
    assert!(uncertain.starts_with("lifecycle evidence publication: outcome uncertain (Input/output error (os error 5))"), "{uncertain}");
    for line in [created, kept, renamed, uncertain] {
        assert!(line.len() < 512 && !line.contains('\n') && !line.contains('{'), "{line}");
    }
}

#[test]
fn transaction_outcomes_are_distinguished_and_uncertainty_fences() {
    let fx = fixture();
    let (installation, _) = fx.provisioned();
    let insert = |tx: &rusqlite::Transaction<'_>, n: u32| {
        tx.execute(
            "INSERT INTO sessions VALUES (?1, 'operator.one', 'csrf', 'created', 'expires', 1)",
            [format!("{n:064x}")],
        )
        .map_err(|e| store::sqlite(Object::Database, e))
    };
    let count = |store: &AuthenticationStore<'_>| -> i64 {
        store.raw().query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap()
    };
    let mut store = installation.open().unwrap();
    // A failure before the commit is a verified rollback.
    let rolled = store.transact(|tx| {
        insert(tx, 1)?;
        Err::<(), _>(AuthError::Busy)
    });
    assert!(matches!(rolled, Outcome::RolledBack(AuthError::Busy)));
    assert_eq!(count(&store), 0);
    assert!(matches!(store.transact(|tx| insert(tx, 2)), Outcome::Committed(1)));
    assert_eq!(count(&store), 1);
    // A commit whose outcome is lost fences the store and the installation.
    fault::arm(Fault::CommitUnconfirmed);
    assert!(matches!(store.transact(|tx| insert(tx, 3)), Outcome::Uncertain(AuthError::Sqlite { .. })));
    assert!(matches!(store.transact(|tx| insert(tx, 4)), Outcome::RolledBack(AuthError::Fenced(_))));
    assert_eq!(store.authority().err(), Some(AuthError::Fenced(Fence::Commit)));
    store.close().unwrap();
    assert_eq!(installation.open().err(), Some(AuthError::Fenced(Fence::Commit)));
    // Validated reopening establishes what actually committed.
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    let store = installation.open().unwrap();
    assert_eq!(count(&store), 2, "the unconfirmed commit had committed; nothing was retried");
    store.close().unwrap();

    // A store whose authority is replaced underneath refuses to write.
    let mut store = installation.open().unwrap();
    Connection::open(fx.database())
        .unwrap()
        .execute_batch("UPDATE authority SET activation = 'retired'")
        .unwrap();
    assert!(matches!(store.transact(|tx| insert(tx, 5)), Outcome::RolledBack(AuthError::Inconsistent)));
    assert_eq!(store.authority().err(), Some(AuthError::Fenced(Fence::Commit)));
    store.close().unwrap();
    assert_eq!(installation.standing().unwrap(), Standing::RetiredStore);
}

#[test]
fn rollback_journal_is_recovered_under_ownership() {
    let source = fixture();
    let (installation, provisioned) = source.provisioned();
    drop(installation);
    let original = fs::read(source.database()).unwrap();
    let target = fixture();
    fs::create_dir(target.directory()).unwrap();
    fs::set_permissions(target.directory(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(source.evidence(), target.evidence()).unwrap();
    {
        // A transaction large enough to spill changed pages into the
        // database file, copied with its journal as a crash would leave it.
        let conn = Connection::open(source.database()).unwrap();
        conn.execute_batch("PRAGMA cache_size = 10; BEGIN IMMEDIATE; UPDATE authority SET generation = 7;").unwrap();
        let mut insert = conn.prepare("INSERT INTO sessions VALUES (?1, 'operator.one', ?2, 'c', 'e', 1)").unwrap();
        for n in 0..2000_u32 {
            insert.execute([format!("{n:064x}"), "s".repeat(400)]).unwrap();
        }
        drop(insert);
        fs::copy(source.database(), target.database()).unwrap();
        fs::copy(source.directory().join(JOURNAL), target.directory().join(JOURNAL)).unwrap();
        conn.execute_batch("ROLLBACK").unwrap();
    }
    for path in [target.database(), target.directory().join(JOURNAL), target.evidence()] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_ne!(fs::read(target.database()).unwrap(), original, "the interrupted transaction reached the file");

    let installation = target.establish();
    assert_eq!(
        installation.standing().unwrap(),
        Standing::Established { installation: provisioned.installation, store: provisioned.store }
    );
    assert_eq!(names(&target.directory()), [DATABASE], "the hot journal was rolled back and removed");
    let store = installation.open().unwrap();
    assert_eq!(store.authority().unwrap().generation, 1);
    let sessions: i64 = store.raw().query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
    assert_eq!(sessions, 0);
    store.close().unwrap();
}

#[test]
fn ownership_is_continuous_until_the_owner_is_dropped() {
    let fx = fixture();
    let installation = fx.establish();
    assert!(contended(&fx.root));
    assert!(matches!(
        Installation::establish(&fx.root, &[]).err(),
        Some(AuthError::Ownership(OwnershipError::Contended))
    ));
    assert!(names(&fx.root).is_empty(), "a contended establishment examines and creates nothing");
    // Failed operations borrow the owner and never end exclusion.
    assert!(installation.open().is_err());
    assert!(installation.provision(ProvisioningAuthority::affirmed(), initial(true).clone()).is_ok());
    let failed = installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err();
    assert!(failed.is_some());
    assert!(contended(&fx.root));
    let store = installation.open().unwrap();
    assert!(contended(&fx.root));
    store.close().unwrap();
    assert!(contended(&fx.root));
    drop(installation);
    assert!(acquirable(&fx.root));
}

#[test]
fn failed_closure_keeps_custody_until_closure_is_established() {
    let fx = fixture();
    let (installation, _) = fx.provisioned();
    let fenced = Some(AuthError::Fenced(Fence::Closure));
    // A failed closure consumes the store all the same: nothing can use its
    // connection, which stays in the owner's custody, connected and fenced.
    let store = installation.open().unwrap();
    fault::arm(Fault::CloseFails);
    assert_eq!(store.close().err(), Some(AuthError::Busy));
    assert_eq!(installation.fenced(), Some(Fence::Closure));
    assert_eq!(installation.open().err(), fenced);
    assert_eq!(installation.provision(ProvisioningAuthority::affirmed(), initial(true)).err(), fenced);
    assert!(contended(&fx.root));
    // Standing first closes the retained connection; while that fails,
    // nothing is examined, lifted or admitted.
    fault::arm(Fault::CloseFails);
    assert_eq!(installation.standing().err(), Some(AuthError::Busy));
    assert_eq!(installation.open().err(), fenced);
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    assert_eq!(installation.fenced(), None);

    // A store dropped without closing is closed the same checked way, and a
    // failure keeps custody likewise: dropping never admits another.
    let store = installation.open().unwrap();
    fault::arm(Fault::CloseFails);
    drop(store);
    assert!(!fault::armed());
    assert_eq!(installation.fenced(), Some(Fence::Closure));
    assert_eq!(installation.open().err(), fenced);
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    // A dropped store whose closure succeeds is simply closed.
    drop(installation.open().unwrap());
    assert_eq!(installation.fenced(), None);
    installation.open().unwrap().close().unwrap();

    // The owner's own examination connection is kept the same way.
    fault::arm(Fault::CloseFails);
    assert_eq!(installation.standing().err(), Some(AuthError::Busy));
    assert_eq!(installation.fenced(), Some(Fence::Closure));
    assert_eq!(installation.open().err(), fenced);
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    drop(installation);
    assert!(acquirable(&fx.root), "every connection closed, so ownership is released");

    // A connection in custody when its owner is dropped: the drop closes it
    // and only then releases ownership.
    let fx = fixture();
    let (installation, _) = fx.provisioned();
    fault::arm(Fault::CloseFails);
    assert!(installation.open().unwrap().close().is_err());
    assert!(contended(&fx.root));
    drop(installation);
    assert!(acquirable(&fx.root), "custody ended in established closure, then ownership was released");
    assert!(matches!(fx.standing().unwrap(), Standing::Established { .. }));

    // A statement left unfinalized (its destructor never ran) is the cause
    // for which SQLite refuses closure: nothing can use it, so the checked
    // closure finalizes it and closure is established, not lost.
    let fx = fixture();
    let (installation, _) = fx.provisioned();
    let store = installation.open().unwrap();
    store.obstruct_close();
    store.close().unwrap();
    assert_eq!(installation.fenced(), None);
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    // The same through a dropped store, with the owner dropped at once.
    let store = installation.open().unwrap();
    store.obstruct_close();
    drop(store);
    assert_eq!(installation.fenced(), None);
    assert!(contended(&fx.root));
    drop(installation);
    assert!(acquirable(&fx.root));
}

#[test]
fn unconfirmed_rollback_is_never_reported_as_rolled_back() {
    let fx = fixture();
    let (installation, _) = fx.provisioned();
    let insert = |tx: &rusqlite::Transaction<'_>, n: u32| {
        tx.execute(
            "INSERT INTO sessions VALUES (?1, 'operator.one', 'csrf', 'created', 'expires', 1)",
            [format!("{n:064x}")],
        )
        .map_err(|e| store::sqlite(Object::Database, e))
    };
    let count = |store: &AuthenticationStore<'_>| -> i64 {
        store.raw().query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap()
    };
    let fenced = Some(AuthError::Fenced(Fence::Commit));
    // The explicit rollback fails: the outcome is uncertain, and the store
    // and the installation are fenced.
    let mut store = installation.open().unwrap();
    fault::arm(Fault::RollbackFails);
    let outcome = store.transact(|tx| {
        insert(tx, 1)?;
        Err::<(), _>(AuthError::Busy)
    });
    assert!(matches!(outcome, Outcome::Uncertain(AuthError::Busy)));
    assert!(!fault::armed());
    assert!(matches!(store.transact(|tx| insert(tx, 2)), Outcome::RolledBack(AuthError::Fenced(Fence::Commit))));
    assert_eq!(store.authority().err(), fenced);
    assert_eq!(installation.fenced(), Some(Fence::Commit));
    store.close().unwrap();
    assert_eq!(installation.open().err(), fenced);
    // Standing establishes the storage's validity again; what the uncertain
    // mutation did is reconciled by its owner, not by standing.
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    let store = installation.open().unwrap();
    assert_eq!(count(&store), 0);
    store.close().unwrap();

    // The body ended the transaction itself, by committing, and then failed:
    // no transaction is open to roll back, and its mutation did commit.
    let mut store = installation.open().unwrap();
    let outcome = store.transact(|tx| {
        insert(tx, 3)?;
        tx.execute_batch("COMMIT").map_err(|e| store::sqlite(Object::Database, e))?;
        Err::<(), _>(AuthError::Busy)
    });
    assert!(matches!(outcome, Outcome::Uncertain(AuthError::Busy)));
    assert_eq!(installation.fenced(), Some(Fence::Commit));
    store.close().unwrap();
    assert!(matches!(installation.standing().unwrap(), Standing::Established { .. }));
    let store = installation.open().unwrap();
    assert_eq!(count(&store), 1, "reporting it as rolled back would have been false");
    store.close().unwrap();
}

#[test]
fn independent_of_the_application_database() {
    let fx = fixture();
    let database = fx.root.join("creatorcrate.db");
    let configured = [ManagedPath { role: ManagedRole::ApplicationDatabase, path: database.clone() }];
    let installation = establish(&fx.root, &configured).unwrap();
    installation.provision(ProvisioningAuthority::affirmed(), initial(true)).unwrap();
    installation.open().unwrap().close().unwrap();
    assert!(!database.exists(), "the application database is neither needed nor created");
    drop(installation);

    let application = Connection::open(&database).unwrap();
    application.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE sessions (id TEXT PRIMARY KEY)").unwrap();
    drop(application);
    let snapshot: Vec<(String, Vec<u8>)> = names(&fx.root)
        .into_iter()
        .filter(|name| name.starts_with("creatorcrate.db"))
        .map(|name| { let bytes = fs::read(fx.root.join(&name)).unwrap(); (name, bytes) })
        .collect();
    let installation = establish(&fx.root, &configured).unwrap();
    let store = installation.open().unwrap();
    let authority = store.authority().unwrap();
    store.close().unwrap();
    for (name, bytes) in &snapshot {
        assert_eq!(&fs::read(fx.root.join(name)).unwrap(), bytes, "{name} untouched");
    }
    // Replacing and then removing the application database changes nothing.
    for name in names(&fx.root).into_iter().filter(|name| name.starts_with("creatorcrate.db")) {
        fs::remove_file(fx.root.join(name)).unwrap();
    }
    Connection::open(&database).unwrap().execute_batch("CREATE TABLE replaced (x)").unwrap();
    let store = installation.open().unwrap();
    assert_eq!(store.opened_authority(), &authority);
    store.close().unwrap();
    fs::remove_file(&database).unwrap();
    let store = installation.open().unwrap();
    assert_eq!(store.opened_authority(), &authority);
    store.close().unwrap();
}
