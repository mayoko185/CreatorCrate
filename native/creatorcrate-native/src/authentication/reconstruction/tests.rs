//! Emergency reconstruction (NAA-WP7-B-RESUME-01) over real disposable
//! installations: examination and eligibility with every refusal class, the
//! reference and its confirmation, complete enabled and disabled
//! reconstruction, interruption at every durable boundary and uncertain
//! publication with explicit resumption, the measured working set, and the
//! actual worker executable reading the password through a pseudo-terminal.
//! NAA-WP7-B-C1 adds: read-only examination of genuine hot rollback journals
//! (B1), resumption only from the retirement-completion record with the
//! actual durable outcome of every interruption (B2, D09), inconsistent
//! retirement evidence, and `^Z` under job control (B4).

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::*;
use crate::authentication::credentials::{Hasher, Verified, Verifier};
use crate::authentication::evidence::{Origin, Record};
use crate::authentication::layout::EVIDENCE;
use crate::authentication::recovery::export::{self, Disposition};
use crate::authentication::security::{CreationOwner, Security};
use crate::authentication::service::ResolvedSession;
use crate::authentication::tests::fault::{self as faults, Fault};
use crate::authentication::{InitialAuthority, ProvisioningAuthority};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::OwnershipError;

pub(crate) const PEPPER: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const OTHER_PEPPER: &str = "aa1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
pub(crate) const SECRET: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
pub(crate) const OLD_USER: &str = "operator.one";
pub(crate) const OLD_PASSWORD: &str = "former password 1";
pub(crate) const NEW_PASSWORD: &str = "replacement passphrase 2";

pub(crate) fn text(value: &str) -> CredentialText {
    CredentialText::from_str(value)
}

/// The computation program: the fixture's release worker.
pub(crate) fn program() -> Program {
    let worker = std::env::var_os("CREATORCRATE_CONNECTED_WORKER")
        .or_else(|| std::env::var_os("CREATORCRATE_AUTH_WORKER"))
        .expect("the release worker (CREATORCRATE_CONNECTED_WORKER)");
    let worker = PathBuf::from(worker);
    Program::new(&worker, &[worker.as_os_str(), std::ffi::OsStr::new(computation::COMPUTE_FLAG)]).unwrap()
}

pub(crate) fn worker() -> PathBuf {
    PathBuf::from(std::env::var_os("CREATORCRATE_CONNECTED_WORKER").expect("the release worker"))
}

pub(crate) struct Site {
    _scratch: Scratch,
    pub(crate) root: PathBuf,
    pub(crate) out: PathBuf,
    pub(crate) projects: PathBuf,
}

pub(crate) fn site() -> Site {
    let scratch = Scratch::new();
    let root = scratch.path.join("app");
    let out = scratch.path.join("media");
    let projects = scratch.path.join("projects");
    for dir in [&root, &out, &projects] {
        fs::create_dir(dir).unwrap();
    }
    Site { _scratch: scratch, root, out, projects }
}

/// Establishes ownership, waiting out a released descriptor another test's
/// child may still hold (NAA-OWN-01-R05).
pub(crate) fn own(root: &Path) -> Installation {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match Installation::establish(root, &[]) {
            Err(AuthError::Ownership(OwnershipError::Contended)) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other.unwrap(),
        }
    }
}

impl Site {
    /// A provisioned installation (enabled with the old operator, or
    /// disabled), with version-2 evidence and a verified export `a`.
    pub(crate) fn exported(&self, enabled: bool) -> Identity {
        let installation = own(&self.root);
        let hash = Hasher::new(text(OLD_PASSWORD)).hash().unwrap();
        let initial = InitialAuthority {
            enabled,
            operator_username: enabled.then(|| OLD_USER.to_owned()),
            password_hash: enabled.then(|| String::from(hash.as_str())),
            session_secret: enabled.then(|| SECRET.to_owned()),
            csrf_pepper: PEPPER.to_owned(),
        };
        let provisioned = installation.provision(ProvisioningAuthority::affirmed(), initial).unwrap();
        assert!(installation.release().is_ok());
        let report = self.export("a.export", "a.key");
        assert_eq!(report.publication, Disposition::Verified, "{report:?}");
        // The application's own data, which reconstruction never touches.
        fs::write(self.root.join("creatorcrate.db"), b"application database bytes").unwrap();
        fs::write(self.projects.join("artwork.png"), b"artwork bytes").unwrap();
        provisioned.installation
    }

    pub(crate) fn export(&self, export: &str, key: &str) -> export::Report {
        let installation = own(&self.root);
        let report = export::export(&installation, export::Request { export: &self.out.join(export), key: &self.out.join(key), configured: &[] });
        assert!(installation.release().is_ok());
        report
    }

    pub(crate) fn database(&self) -> PathBuf {
        self.root.join(DIRECTORY).join(DATABASE)
    }

    pub(crate) fn sql(&self, statement: &str) {
        let conn = rusqlite::Connection::open(self.database()).unwrap();
        conn.execute_batch(statement).unwrap();
        conn.close().unwrap();
    }

    pub(crate) fn record(&self) -> Record {
        Record::decode(&fs::read(self.root.join(EVIDENCE)).unwrap()).unwrap()
    }

    fn examine(&self) -> Examination {
        self.examine_with("a.export", "a.key")
    }

    fn examine_with(&self, export: &str, key: &str) -> Examination {
        let installation = own(&self.root);
        let examination = super::examine(&installation, &self.out.join(export), &self.out.join(key));
        assert!(installation.release().is_ok(), "settled after {examination:?}");
        examination
    }

    fn reconstruct(&self, mode: Mode, reference: &str, password: Option<(&str, &str)>) -> Report {
        self.reconstruct_with(mode, [reference, reference, reference], password)
    }

    fn reconstruct_with(&self, mode: Mode, [acknowledgement, confirmation, disabled]: [&str; 3], password: Option<(&str, &str)>) -> Report {
        let installation = own(&self.root);
        let program = program();
        let (first, second) = password.unwrap_or((NEW_PASSWORD, NEW_PASSWORD));
        let mut entry = || Ok((text(first), text(second)));
        let is_disabled = mode == Mode::Disabled;
        let request = Request {
            export: &self.out.join("a.export"),
            key: &self.out.join("a.key"),
            mode,
            acknowledgement,
            confirmation,
            disabled: is_disabled.then_some(disabled),
            entry: &mut entry,
            program: &program,
        };
        let report = super::reconstruct(&installation, request);
        if installation.release().is_err() {
            panic!("not settled after {report:?}");
        }
        report
    }

    /// Every object under the root and the projects with its type, mode,
    /// inode and contents.
    pub(crate) fn snapshot(&self) -> Vec<(String, u32, u64, Vec<u8>)> {
        let mut found = Vec::new();
        for base in [&self.root, &self.projects] {
            walk(base, base, &mut found);
        }
        found.sort();
        found
    }

    fn retired(&self, store: Identity) -> PathBuf {
        self.root.join(RETIRED).join(store.hex()).join(DIRECTORY)
    }

    fn attempt(&self, store: Identity) -> PathBuf {
        self.root.join(RETIRED).join(store.hex())
    }

    fn completion(&self, store: Identity) -> PathBuf {
        self.attempt(store).join(completion::NAME)
    }

    pub(crate) fn journal(&self) -> PathBuf {
        self.root.join(DIRECTORY).join(JOURNAL)
    }

    /// The `reconstructing` evidence's replacement store.
    fn pending(&self) -> Identity {
        match self.record().evidence {
            Evidence::Reconstructing { store, .. } => store,
            other => panic!("not reconstructing: {other:?}"),
        }
    }
}

/// Leaves the database at `path` with a genuine hot rollback journal, as a
/// crash during a write transaction would: a transaction on it spills pages
/// beyond a tiny cache into the file, both files are copied while it is
/// open, it is rolled back, and the copies are put in place (each 0600,
/// single-linked). Whatever was in the file before the transaction is what
/// rolling the journal back restores.
pub(crate) fn hot_journal(path: &Path) {
    let journal = PathBuf::from(format!("{}-journal", path.display()));
    let (copy, copy_journal) = (path.with_extension("hot-copy"), path.with_extension("hot-copy-journal"));
    let conn = rusqlite::Connection::open(path).unwrap();
    // SQLite's default journal mode is DELETE, the store's own.
    conn.execute_batch("PRAGMA cache_size = 1; BEGIN; CREATE TABLE crash_filler (x BLOB);").unwrap();
    for _ in 0..200 {
        conn.execute("INSERT INTO crash_filler VALUES (zeroblob(4000))", []).unwrap();
    }
    assert!(journal.exists(), "the transaction's journal");
    fs::copy(path, &copy).unwrap();
    fs::copy(&journal, &copy_journal).unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    conn.close().unwrap();
    assert!(!journal.exists());
    for (from, to) in [(&copy, path), (&copy_journal, &journal)] {
        fs::set_permissions(from, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(from, to).unwrap();
    }
    assert_ne!(fs::read(&journal).unwrap()[0], 0, "hot: the journal header is written");
}

/// The bytes of the database and its journal at `directory`.
pub(crate) fn pair(directory: &Path) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    (fs::read(directory.join(DATABASE)).ok(), fs::read(directory.join(JOURNAL)).ok())
}

pub(crate) fn walk(base: &Path, dir: &Path, found: &mut Vec<(String, u32, u64, Vec<u8>)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        let name = path.strip_prefix(base).unwrap().to_string_lossy().into_owned();
        if meta.is_dir() {
            found.push((name, meta.mode(), meta.ino(), Vec::new()));
            if meta.mode() & 0o700 == 0o700 {
                walk(base, &path, found);
            }
        } else {
            found.push((name, meta.mode(), meta.ino(), fs::read(&path).unwrap_or_default()));
        }
    }
}

fn enabled() -> Mode {
    Mode::Enabled { username: OLD_USER.to_owned() }
}

/// Damages the installation into one eligible condition.
fn damage(site: &Site, condition: Condition) {
    match condition {
        Condition::AuthorityLost => fs::remove_dir_all(site.root.join(DIRECTORY)).unwrap(),
        Condition::Corrupt => {
            let file = fs::OpenOptions::new().write(true).open(site.database()).unwrap();
            file.set_len(50).unwrap();
        }
        Condition::Inconsistent => site.sql("DELETE FROM authority"),
        Condition::MismatchedPepper => site.sql(&format!("UPDATE authority SET csrf_pepper = '{OTHER_PEPPER}'")),
        Condition::MismatchedStore => site.sql(&format!("UPDATE authority SET store = '{}'", "ab".repeat(16))),
        Condition::RetiredStore => site.sql("UPDATE authority SET activation = 'retired'"),
        Condition::Interrupted => unreachable!(),
    }
}

const ELIGIBLE: [Condition; 6] = [
    Condition::AuthorityLost,
    Condition::Corrupt,
    Condition::Inconsistent,
    Condition::MismatchedPepper,
    Condition::MismatchedStore,
    Condition::RetiredStore,
];

/// A. Healthy authority: the export verifies exactly the operational pepper,
/// nothing is eligible and nothing changes; a reconstruction refuses.
#[test]
fn healthy_authority_verifies_its_export_and_is_never_reconstructed() {
    let site = site();
    site.exported(true);
    let before = site.snapshot();
    let examination = site.examine();
    assert_eq!(examination.failure, Some(Failure::Healthy));
    assert!(examination.verified && examination.material && examination.reference.is_none());
    assert_eq!(examination.version, Some(2));
    assert!(!examination.reconstructed);
    // A second, independent export verifies too.
    assert_eq!(site.export("b.export", "b.key").publication, Disposition::Verified);
    let after_export = site.snapshot();
    assert_eq!(site.examine_with("b.export", "b.key").failure, Some(Failure::Healthy));
    assert_eq!(site.snapshot(), after_export);
    let report = site.reconstruct(enabled(), &"0".repeat(64), None);
    assert_eq!((report.failure, report.progress), (Some(Failure::Healthy), Progress::Unchanged));
    assert_eq!(site.snapshot(), after_export);
    assert_eq!(before, after_export, "a second export of version-2 evidence changes nothing in the installation");
}

/// A. Every approved eligible condition is examined without any change,
/// with a reference and the material opened.
#[test]
fn every_eligible_condition_is_examined_without_change() {
    for condition in ELIGIBLE {
        let site = site();
        site.exported(true);
        damage(&site, condition);
        let before = site.snapshot();
        let examination = site.examine();
        assert_eq!(examination.failure, None, "{condition:?}");
        assert_eq!(examination.condition, Some(condition));
        assert!(examination.material);
        let reference = examination.reference.clone().unwrap();
        assert_eq!(reference.len(), 64);
        assert_eq!(site.snapshot(), before, "{condition:?}: examination changed nothing");
        assert_eq!(site.examine().reference.as_deref(), Some(reference.as_str()), "{condition:?}: stable reference");
        println!("eligible {}: reference {}…", condition.name(), &reference[..12]);
    }
}

/// A. Refused standings: foreign store, unsupported schema, temporary
/// access failure, damaged and missing evidence, version 1, another
/// operation's interrupted preparation; all unchanged.
#[test]
fn ineligible_installations_are_refused_unchanged() {
    let cases: [(&str, fn(&Site)); 7] = [
        ("foreign store", |site| site.sql(&format!("UPDATE authority SET installation = '{}'", "cd".repeat(16)))),
        ("unsupported schema", |site| site.sql("PRAGMA user_version = 2")),
        ("temporary access failure", |site| fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o000)).unwrap()),
        ("damaged evidence", |site| fs::write(site.root.join(EVIDENCE), b"{}\n").unwrap()),
        ("missing evidence", |site| fs::remove_file(site.root.join(EVIDENCE)).unwrap()),
        ("version 1", |site| {
            let record = site.record();
            fs::write(site.root.join(EVIDENCE), Record { evidence: record.evidence, binding: None }.encode()).unwrap();
            fs::remove_dir_all(site.root.join(DIRECTORY)).unwrap();
        }),
        ("interrupted preparation", |site| {
            let record = site.record();
            let Evidence::Active { installation, store } = record.evidence else { unreachable!() };
            let preparing = Evidence::Preparing { installation, store, origin: Origin::Provisioning };
            fs::write(site.root.join(EVIDENCE), Record { evidence: preparing, binding: record.binding }.encode()).unwrap();
        }),
    ];
    for (name, prepare) in cases {
        let site = site();
        site.exported(true);
        prepare(&site);
        let before = site.snapshot();
        let examination = site.examine();
        let failure = examination.failure.clone().unwrap();
        let expected = match name {
            "foreign store" => matches!(failure, Failure::Standing(Standing::ForeignStore)),
            "unsupported schema" => failure == Failure::Storage(AuthError::UnsupportedSchema),
            "temporary access failure" => matches!(failure, Failure::Storage(AuthError::Access { .. })),
            "damaged evidence" => matches!(failure, Failure::Storage(AuthError::Evidence(_))),
            "missing evidence" => matches!(failure, Failure::Standing(Standing::Ambiguous(_))),
            "version 1" => failure == Failure::Version1,
            "interrupted preparation" => matches!(failure, Failure::Standing(Standing::InterruptedPreparation(_))),
            _ => false,
        };
        assert!(expected, "{name}: {failure:?}");
        assert!(examination.reference.is_none());
        let report = site.reconstruct(Mode::Disabled, &"0".repeat(64), None);
        assert_eq!(report.progress, Progress::Unchanged, "{name}");
        assert_eq!(site.snapshot(), before, "{name}: unchanged");
        if name == "temporary access failure" {
            fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o700)).unwrap();
        }
        println!("refused {name}: {failure}");
    }
}

/// A. Material refusals: foreign export, incorrect binding, wrong key,
/// modified export (one class with a wrong key), unavailable key.
#[test]
fn recovery_material_is_validated_against_trusted_evidence_only() {
    let site = site();
    let identity = site.exported(true);
    let other = self::site();
    other.exported(true);
    fs::copy(other.out.join("a.export"), site.out.join("foreign.export")).unwrap();
    fs::copy(other.out.join("a.key"), site.out.join("foreign.key")).unwrap();
    // Another pepper sealed for this installation: authentic, wrong binding.
    let key = recovery::RecoveryKey::generate().unwrap();
    fs::write(site.out.join("bound.export"), recovery::seal(OTHER_PEPPER, identity, &key).unwrap().encode()).unwrap();
    fs::write(site.out.join("bound.key"), key.file().as_slice()).unwrap();
    let mut modified = fs::read(site.out.join("a.export")).unwrap();
    let at = modified.len() - 10;
    modified[at] = if modified[at] == b'0' { b'1' } else { b'0' };
    fs::write(site.out.join("modified.export"), modified).unwrap();
    damage(&site, Condition::AuthorityLost);
    let before = site.snapshot();
    for (export, key, expected) in [
        ("foreign.export", "foreign.key", Failure::Recovery(MaterialRefusal::Foreign)),
        ("bound.export", "bound.key", Failure::Recovery(MaterialRefusal::IncorrectBinding)),
        ("a.export", "foreign.key", Failure::Recovery(MaterialRefusal::Authentication)),
        ("modified.export", "a.key", Failure::Recovery(MaterialRefusal::Authentication)),
        ("a.export", "absent.key", Failure::Material { material: Material::Key, errno: Errno::NOENT }),
    ] {
        let examination = site.examine_with(export, key);
        assert_eq!(examination.failure, Some(expected.clone()), "{export} {key}");
        assert!(examination.reference.is_none());
    }
    assert_eq!(site.snapshot(), before);
}

/// B. Authorization: mismatched, stale and incomplete confirmations,
/// refused passwords and a cancelled entry change nothing.
#[test]
fn destructive_authorization_is_refused_without_mutation() {
    let site = site();
    site.exported(true);
    damage(&site, Condition::MismatchedPepper);
    let reference = site.examine().reference.unwrap();
    let before = site.snapshot();
    let wrong = "f".repeat(64);
    for (mode, supplied) in [
        (enabled(), [wrong.as_str(), reference.as_str(), reference.as_str()]),
        (enabled(), [reference.as_str(), wrong.as_str(), reference.as_str()]),
        (Mode::Disabled, [reference.as_str(), reference.as_str(), wrong.as_str()]),
    ] {
        let report = site.reconstruct_with(mode, supplied, None);
        assert_eq!((report.failure, report.progress), (Some(Failure::Reference), Progress::Unchanged));
    }
    for (password, problem) in [
        ((NEW_PASSWORD, "replacement passphrase 3"), PasswordProblem::Mismatch),
        (("short", "short"), PasswordProblem::TooShort),
        ((" edge whitespace pass", " edge whitespace pass"), PasswordProblem::EdgeWhitespace),
    ] {
        let report = site.reconstruct(enabled(), &reference, Some(password));
        assert_eq!(report.progress, Progress::Unchanged);
        assert!(matches!(&report.failure, Some(Failure::Password(problems)) if problems.contains(&problem)), "{:?}", report.failure);
    }
    let installation = own(&site.root);
    let program = program();
    let mut entry = || Err(terminal::EntryError::Cancelled);
    let report = super::reconstruct(
        &installation,
        Request {
            export: &site.out.join("a.export"),
            key: &site.out.join("a.key"),
            mode: enabled(),
            acknowledgement: &reference,
            confirmation: &reference,
            disabled: None,
            entry: &mut entry,
            program: &program,
        },
    );
    assert!(installation.release().is_ok());
    assert_eq!((report.failure, report.progress), (Some(Failure::Entry(terminal::EntryError::Cancelled)), Progress::Unchanged));
    assert_eq!(site.snapshot(), before);
    // A changed condition after examination: the reference is stale.
    site.sql(&format!("UPDATE authority SET csrf_pepper = '{}'", "bb".repeat(32)));
    let changed = site.snapshot();
    let report = site.reconstruct(Mode::Disabled, &reference, None);
    assert_eq!((report.failure, report.progress), (Some(Failure::Reference), Progress::Unchanged));
    assert_eq!(site.snapshot(), changed);
    fs::remove_dir_all(site.root.join(DIRECTORY)).unwrap();
    let report = site.reconstruct(Mode::Disabled, &reference, None);
    assert_eq!(report.failure, Some(Failure::Reference), "a different condition needs a new reference");
}

/// What a completed reconstruction must establish.
fn assert_reconstructed(site: &Site, identity: Identity, former: Identity, report: &Report, mode: &Mode, former_database: Option<&[u8]>) {
    assert_eq!((report.failure.as_ref(), report.progress), (None, Progress::Confirmed), "{report:?}");
    let store = report.store.unwrap();
    assert_ne!(store, former);
    let record = site.record();
    assert_eq!(record.evidence, Evidence::Active { installation: identity, store });
    assert_eq!(record.binding, Some(Binding::compute(PEPPER, identity).unwrap()));
    let installation = own(&site.root);
    assert_eq!(installation.standing().unwrap(), Standing::Established { installation: identity, store });
    let opened = installation.open().unwrap();
    let authority = opened.opened_authority().clone();
    let sessions: i64 = opened.raw().query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
    opened.close().unwrap();
    assert!(installation.release().is_ok());
    assert_eq!((authority.installation, authority.store, authority.retired), (identity, store, false));
    assert_eq!(authority.csrf_pepper, PEPPER, "the exact original pepper");
    assert_eq!((authority.generation, sessions), (1, 0), "fresh generation, no session");
    match mode {
        Mode::Enabled { username } => {
            assert!(authority.enabled);
            assert_eq!(authority.operator_username.as_deref(), Some(username.as_str()));
            assert_ne!(authority.session_secret.as_deref(), Some(SECRET), "fresh session signing secret");
            let hash = authority.password_hash.clone().unwrap();
            assert_eq!(Verifier::new(text(NEW_PASSWORD), &hash).verify(), Verified::Match);
            assert_eq!(Verifier::new(text(OLD_PASSWORD), &hash).verify(), Verified::Mismatch, "old credential refused");
        }
        Mode::Disabled => {
            assert!(!authority.enabled);
            assert_eq!((authority.operator_username, authority.password_hash, authority.session_secret), (None, None, None));
        }
    }
    let retired = site.retired(store);
    assert!(site.root.join(RETIRED).join(store.hex()).is_dir(), "the attempt's retirement directory");
    if let Some(bytes) = former_database {
        assert_eq!(report.retired.as_deref(), Some(retired.as_path()));
        assert_eq!(fs::read(retired.join(DATABASE)).unwrap(), bytes, "the damaged authority preserved byte for byte");
    }
    assert_eq!(fs::read(site.root.join("creatorcrate.db")).unwrap(), b"application database bytes");
    assert_eq!(fs::read(site.projects.join("artwork.png")).unwrap(), b"artwork bytes");
}

/// C. Complete enabled and disabled reconstruction of every eligible
/// condition, then ownership continuity and subsequent startup.
#[test]
fn every_eligible_condition_is_reconstructed_in_both_modes() {
    for (index, condition) in ELIGIBLE.into_iter().enumerate() {
        let mode = if index % 2 == 0 { enabled() } else { Mode::Disabled };
        let site = site();
        let identity = site.exported(true);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, condition);
        let former_database = fs::read(site.database()).ok();
        let reference = site.examine().reference.unwrap();
        let report = site.reconstruct(mode.clone(), &reference, None);
        assert_reconstructed(&site, identity, former, &report, &mode, former_database.as_deref());
        // The recovery material verifies the operational pepper, now healthy
        // and marked as produced by a completed reconstruction.
        let examination = site.examine();
        assert_eq!(examination.failure, Some(Failure::Healthy));
        assert!(examination.verified && examination.reconstructed);
        // A new export of the reconstructed installation verifies too.
        assert_eq!(site.export("after.export", "after.key").publication, Disposition::Verified);
        println!("reconstructed {} {}: store {:?}", condition.name(), mode.name(), report.store.unwrap());
    }
    // Both modes from the same condition.
    for mode in [enabled(), Mode::Disabled] {
        let site = site();
        let identity = site.exported(false);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, Condition::Corrupt);
        let reference = site.examine().reference.unwrap();
        let report = site.reconstruct(mode.clone(), &reference, None);
        assert_reconstructed(&site, identity, former, &report, &mode, None);
    }
}

/// C. Username-derived creation ownership: the same operator username keeps
/// it (the pepper is preserved), another username does not inherit it;
/// session-specific Page Undo ownership does not survive (no session does).
#[test]
fn ownership_continues_only_under_the_same_operator_username() {
    let session = ResolvedSession::fixture(OLD_USER, "visitor-csrf-secret-value");
    let before = Security::derive_uncovered(PEPPER).unwrap().creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    for (username, keeps) in [(OLD_USER, true), ("operator.two", false)] {
        let site = site();
        site.exported(true);
        damage(&site, Condition::AuthorityLost);
        let reference = site.examine().reference.unwrap();
        let report = site.reconstruct(Mode::Enabled { username: username.to_owned() }, &reference, None);
        assert_eq!(report.progress, Progress::Confirmed);
        let installation = own(&site.root);
        let opened = installation.open().unwrap();
        let authority = opened.opened_authority().clone();
        opened.close().unwrap();
        assert!(installation.release().is_ok());
        let security = Security::derive_uncovered(&authority.csrf_pepper).unwrap();
        let operator = ResolvedSession::fixture(authority.operator_username.as_deref().unwrap(), "new-session-csrf-secret");
        let after = security.creation_owner_key(CreationOwner::Operator(&operator)).unwrap();
        assert_eq!(after == before, keeps, "{username}");
        println!("ownership under {username}: {}", if keeps { "continued" } else { "not inherited" });
    }
}

/// D. Interruption at every durable boundary: ordinary opening refuses while
/// reconstructing; explicit examination and resumption complete forward
/// only, never rebuilding an established replacement; the retired authority
/// is never touched; the mode and operator never silently change.
#[test]
fn interrupted_reconstruction_resumes_forward_only() {
    use stop::Stop;
    for (point, expected) in [
        (Stop::BeforeCommitment, Progress::Unchanged),
        (Stop::AfterCommitment, Progress::Committed),
        (Stop::AfterRetirement, Progress::Retired),
        (Stop::AfterStorage, Progress::Retired),
        (Stop::AfterEstablishment, Progress::Established),
        (Stop::AfterCompletion, Progress::Active),
    ] {
        let site = site();
        let identity = site.exported(true);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, Condition::MismatchedStore);
        let former_database = fs::read(site.database()).unwrap();
        let reference = site.examine().reference.unwrap();
        stop::arm(point);
        let report = site.reconstruct(enabled(), &reference, None);
        assert_eq!((report.failure, report.progress), (Some(Failure::Stopped(point)), expected), "{point:?}");
        let installation = own(&site.root);
        let opened = installation.open().map(drop);
        assert!(installation.release().is_ok());
        match point {
            Stop::BeforeCommitment => {
                assert_eq!(opened, Err(AuthError::NotAdmitted(Standing::MismatchedStore)));
                let again = site.reconstruct(enabled(), &reference, None);
                assert_reconstructed(&site, identity, former, &again, &enabled(), Some(&former_database));
                continue;
            }
            Stop::AfterCompletion => {
                assert!(opened.is_ok(), "the replacement is operational once active");
                let examination = site.examine();
                assert_eq!(examination.failure, Some(Failure::Healthy));
                assert!(examination.reconstructed);
                let refused = site.reconstruct(enabled(), &reference, None);
                assert_eq!(refused.failure, Some(Failure::Healthy), "an operational replacement is never rebuilt");
                continue;
            }
            _ => assert_eq!(opened, Err(AuthError::NotAdmitted(Standing::InterruptedReconstruction)), "{point:?}"),
        }
        let examination = site.examine();
        assert_eq!(examination.condition, Some(Condition::Interrupted), "{point:?}");
        let phase = examination.phase.clone().unwrap();
        assert_eq!(phase.former, former);
        let resumed_reference = examination.reference.clone().unwrap();
        assert_ne!(resumed_reference, reference, "a resumption needs renewed confirmation");
        // The old reference is stale.
        let stale = site.reconstruct(enabled(), &reference, None);
        assert_eq!((stale.failure, stale.progress), (Some(Failure::Reference), Progress::Unchanged));
        if point == Stop::AfterEstablishment {
            assert!(matches!(phase.found, Found::Replacement { enabled: true, .. }));
            let replacement = fs::metadata(site.database()).unwrap().ino();
            let changed = site.reconstruct(Mode::Disabled, &resumed_reference, None);
            assert_eq!((changed.failure, changed.progress), (Some(Failure::ModeChanged), Progress::Unchanged));
            let other = site.reconstruct(Mode::Enabled { username: "operator.two".to_owned() }, &resumed_reference, None);
            assert_eq!(other.failure, Some(Failure::ModeChanged));
            let resumed = site.reconstruct(enabled(), &resumed_reference, Some(("ignored entry 12", "ignored entry 12")));
            assert!(resumed.kept, "the established replacement is kept, not rebuilt");
            assert_eq!(fs::metadata(site.database()).unwrap().ino(), replacement);
            assert_reconstructed(&site, identity, former, &resumed, &enabled(), Some(&former_database));
        } else {
            let resumed = site.reconstruct(enabled(), &resumed_reference, None);
            assert!(!resumed.kept);
            assert_reconstructed(&site, identity, former, &resumed, &enabled(), Some(&former_database));
        }
        println!("interrupted {point:?}: phase {phase:?}; resumed");
    }
}

/// D. Uncertain commitment and completion publications fence the owner and
/// are reconciled by the next examination before anything relies on them.
#[test]
fn uncertain_publications_are_fenced_and_reconciled() {
    for pass in [0, 1] {
        let site = site();
        let identity = site.exported(true);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, Condition::AuthorityLost);
        let reference = site.examine().reference.unwrap();
        let installation = own(&site.root);
        let program = program();
        let mut entry = || Ok((text(NEW_PASSWORD), text(NEW_PASSWORD)));
        faults::arm_after(Fault::TransitionUnconfirmed, pass);
        let report = super::reconstruct(
            &installation,
            Request {
                export: &site.out.join("a.export"),
                key: &site.out.join("a.key"),
                mode: enabled(),
                acknowledgement: &reference,
                confirmation: &reference,
                disabled: None,
                entry: &mut entry,
                program: &program,
            },
        );
        let expected = if pass == 0 { Progress::CommitmentUncertain } else { Progress::CompletionUncertain };
        assert_eq!(report.progress, expected);
        assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
        assert!(matches!(installation.open().map(drop), Err(AuthError::Fenced(Fence::EvidencePublication))));
        assert!(installation.release().is_ok());
        let examination = site.examine();
        if pass == 0 {
            assert_eq!(examination.condition, Some(Condition::Interrupted));
            let resumed = site.reconstruct(enabled(), &examination.reference.unwrap(), None);
            assert_reconstructed(&site, identity, former, &resumed, &enabled(), None);
        } else {
            assert_eq!(examination.failure, Some(Failure::Healthy));
            assert!(examination.reconstructed);
        }
        println!("uncertain publication {pass}: reconciled");
    }
}

/// D. Beside the retired authority, an unidentified `authentication/` is
/// ambiguous: refused unchanged by examination and reconstruction.
#[test]
fn an_ambiguous_directory_beside_the_retired_authority_is_never_touched() {
    let site = site();
    site.exported(true);
    damage(&site, Condition::RetiredStore);
    let reference = site.examine().reference.unwrap();
    stop::arm(stop::Stop::AfterRetirement);
    assert_eq!(site.reconstruct(Mode::Disabled, &reference, None).failure, Some(Failure::Stopped(stop::Stop::AfterRetirement)));
    fs::create_dir(site.root.join(DIRECTORY)).unwrap();
    fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(site.database(), b"not the attempt's own database, larger than a header .............................................................").unwrap();
    fs::set_permissions(site.database(), fs::Permissions::from_mode(0o600)).unwrap();
    let before = site.snapshot();
    let examination = site.examine();
    assert_eq!(examination.failure, Some(Failure::Ambiguous));
    assert!(examination.reference.is_none());
    let report = site.reconstruct(Mode::Disabled, &"0".repeat(64), None);
    assert_eq!((report.failure, report.progress), (Some(Failure::Ambiguous), Progress::Unchanged));
    assert_eq!(site.snapshot(), before);
}

/// D, E. Exclusive ownership: while another owner holds the installation
/// nothing is examined or reconstructed.
#[test]
fn reconstruction_requires_exclusive_ownership() {
    let site = site();
    site.exported(true);
    damage(&site, Condition::AuthorityLost);
    let held = own(&site.root);
    assert!(matches!(Installation::establish(&site.root, &[]), Err(AuthError::Ownership(_))));
    assert!(held.release().is_ok());
}

/// D08. The measured Rust heap of a whole enabled and disabled
/// reconstruction stays within the reservation made in the replacement's
/// approved allocation (SQLite and the computation child allocate outside
/// the counting allocator: their provisional allowances are reserved
/// beside).
#[test]
fn the_reconstruction_working_set_stays_within_its_reservation() {
    // Entries of the supported bound's maximal length, which the entry term
    // covers, prepared outside the measurement; inside it each is copied at
    // exact capacity, as the terminal entry decodes it.
    let maximal: Vec<u16> = "m".repeat(BODY_UNITS).encode_utf16().collect();
    let ordinary: Vec<u16> = NEW_PASSWORD.encode_utf16().collect();
    for (mode, units) in [(Mode::Disabled, &ordinary), (enabled(), &ordinary), (enabled(), &maximal)] {
        let site = site();
        site.exported(true);
        damage(&site, Condition::MismatchedPepper);
        let reference = site.examine().reference.unwrap();
        let installation = own(&site.root);
        let program = program();
        let (export, key) = (site.out.join("a.export"), site.out.join("a.key"));
        let mut entry = || Ok((CredentialText::collect_exact(units.iter().copied()), CredentialText::collect_exact(units.iter().copied())));
        let disabled = (mode == Mode::Disabled).then_some(reference.as_str());
        let request = Request { export: &export, key: &key, mode: mode.clone(), acknowledgement: &reference, confirmation: &reference, disabled, entry: &mut entry, program: &program };
        let (report, peak) = crate::allocations::measure_charged(|| super::reconstruct(&installation, request));
        assert!(installation.release().is_ok());
        assert_eq!(report.progress, Progress::Confirmed, "{report:?}");
        let enabled = matches!(mode, Mode::Enabled { .. });
        let octets = replacement_octets(&mode);
        let reserved = CONNECTION_BYTES + standing_bytes(octets) + working_bytes(enabled);
        assert!(peak <= reserved, "{}: measured {peak} > reserved {reserved}", mode.name());
        let facts = InstallationFacts { sizes: Sizes { authority: octets, ..Sizes::default() }, installed: 0 };
        let allocation = Allocation::calculate(facts, 1).unwrap();
        println!(
            "WP7B-RECONSTRUCTION-BYTES {} (password {} units): measured {peak}; reserved {reserved} (connection {CONNECTION_BYTES}, standing {}, recovery {RECOVERY_BYTES}, reference {REFERENCE_BYTES}, entry {}); beyond the connection allowance: measured-minus-terms {}; replacement authority {octets} bytes; allocation authentication {} computations {}",
            mode.name(),
            if enabled { units.len() } else { 0 },
            standing_bytes(octets),
            if enabled { ENTRY_BYTES } else { 0 },
            peak as i64 - (standing_bytes(octets) + working_bytes(enabled)) as i64,
            allocation.authentication.total.bytes,
            allocation.computations.total.bytes,
        );
    }
}

/// A pseudo-terminal pair: the master and the subordinate's path.
pub(crate) fn pty() -> (OwnedFd, PathBuf) {
    // SAFETY: opening, granting and unlocking a new pseudo-terminal master
    // this function owns; ptsname_r writes into the buffer given.
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(master >= 0);
        assert_eq!(libc::grantpt(master), 0);
        assert_eq!(libc::unlockpt(master), 0);
        let mut name = [0 as libc::c_char; 128];
        assert_eq!(libc::ptsname_r(master, name.as_mut_ptr(), name.len()), 0);
        let path = std::ffi::CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned();
        (OwnedFd::from_raw_fd(master), PathBuf::from(path))
    }
}

/// Reads the master until `wanted` appears (or the time runs out).
pub(crate) fn read_until(master: &OwnedFd, seen: &mut Vec<u8>, wanted: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if String::from_utf8_lossy(seen).contains(wanted) {
            return true;
        }
        let mut poll = libc::pollfd { fd: master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: polling one descriptor this function borrows.
        if unsafe { libc::poll(&mut poll, 1, 200) } > 0 {
            let mut buffer = [0u8; 512];
            // SAFETY: reading into a buffer this function owns.
            let n = unsafe { libc::read(master.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            if n <= 0 {
                break;
            }
            seen.extend_from_slice(&buffer[..n as usize]);
        }
    }
    String::from_utf8_lossy(seen).contains(wanted)
}

/// The terminal's local flags as the subordinate now has them.
pub(crate) fn local_flags(path: &Path) -> libc::tcflag_t {
    let slave = fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path).unwrap();
    // SAFETY: zeroed termios is valid storage that tcgetattr fills.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: an open terminal descriptor and valid storage.
    assert_eq!(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut termios) }, 0);
    termios.c_lflag
}

use std::os::unix::fs::OpenOptionsExt as _;

/// Runs the actual worker's `--reconstruct-authentication` with `site`'s
/// configuration, its controlling terminal the subordinate of a new
/// pseudo-terminal whose master `drive` answers.
pub(crate) fn run_worker(site: &Site, args: &[&str], drive: impl FnOnce(&OwnedFd, &mut Vec<u8>, u32)) -> (std::process::ExitStatus, String, String, String, libc::tcflag_t) {
    let (master, slave) = pty();
    let slave_for_child = slave.clone();
    let tmp = site.out.parent().unwrap().join("tmp");
    let _ = fs::create_dir(&tmp);
    let mut command = Command::new(worker());
    command
        .args(args)
        .env_clear()
        .env("APP_DATA_ROOT", &site.root)
        .env("DATABASE_PATH", site.root.join("creatorcrate.db"))
        .env("PROJECTS_ROOT", &site.projects)
        .env("TMPDIR", &tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: between fork and exec only async-signal-safe calls: a new
    // session, then the subordinate opened as its controlling terminal.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let path = std::ffi::CString::new(slave_for_child.as_os_str().as_encoded_bytes()).unwrap();
            let fd = libc::open(path.as_ptr(), libc::O_RDWR);
            if fd < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let pid = child.id();
    let mut seen = Vec::new();
    drive(&master, &mut seen, pid);
    let mut stdout = String::new();
    let mut stderr = String::new();
    child.stdout.take().unwrap().read_to_string(&mut stdout).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    let status = child.wait().unwrap();
    // Whatever remains on the terminal.
    let _ = read_until(&master, &mut seen, "\u{0}never");
    let flags = local_flags(&slave);
    (status, stdout, stderr, String::from_utf8_lossy(&seen).into_owned(), flags)
}

pub(crate) fn write_master(master: &OwnedFd, bytes: &[u8]) {
    let mut file = std::mem::ManuallyDrop::new(unsafe { fs::File::from_raw_fd(master.as_raw_fd()) });
    file.write_all(bytes).unwrap();
}

/// E. The actual worker executable: the password and its confirmation read
/// through a real (pseudo-)terminal with echo off, never echoed or reported;
/// a mismatch, an end of input and an interrupt refuse with nothing changed
/// and the terminal restored; then a successful enabled reconstruction.
#[test]
fn the_worker_reads_the_password_from_its_terminal_without_echo() {
    let site = site();
    site.exported(true);
    damage(&site, Condition::Inconsistent);
    let reference = site.examine().reference.unwrap();
    let root = site.root.to_string_lossy().into_owned();
    let export = site.out.join("a.export").to_string_lossy().into_owned();
    let key = site.out.join("a.key").to_string_lossy().into_owned();
    let args = [
        "--reconstruct-authentication", root.as_str(), export.as_str(), key.as_str(),
        "--mode", "enabled", "--operator-username", "  Operator.One ",
        "--acknowledge-authority-loss", reference.as_str(), "--confirm-reconstruction", reference.as_str(),
    ];
    let before = site.snapshot();
    let echo = libc::ECHO | libc::ICANON;

    // Mismatched confirmation.
    let (status, stdout, stderr, seen, flags) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, format!("{NEW_PASSWORD}\r").as_bytes());
        assert!(read_until(master, seen, "Confirm the new operator password: "));
        write_master(master, b"something else entirely\r");
    });
    assert_eq!(status.code(), Some(1), "{stdout} {stderr}");
    assert!(stdout.contains("\"outcome\":\"refused\"") && stdout.contains("Mismatch"), "{stdout}");
    assert!(!seen.contains(NEW_PASSWORD) && !stdout.contains(NEW_PASSWORD) && !stderr.contains(NEW_PASSWORD), "never echoed or reported");
    assert_eq!(flags & echo, echo, "terminal restored");
    assert_eq!(site.snapshot(), before);

    // End of input.
    let (status, stdout, _, _, flags) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, b"\x04");
    });
    assert_eq!(status.code(), Some(1));
    assert!(stdout.contains("cancelled"), "{stdout}");
    assert_eq!(flags & echo, echo);

    // An interrupt (^C through the terminal's signal generation).
    let (status, stdout, _, _, flags) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, b"partial\x03");
    });
    assert_eq!(status.signal(), Some(libc::SIGINT), "{stdout}");
    assert_eq!(flags & echo, echo, "terminal restored by the signal handler");
    assert_eq!(site.snapshot(), before);

    // Erase handling and success.
    let (status, stdout, stderr, seen, flags) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, format!("{NEW_PASSWORD}xx\x7f\x7f\r").as_bytes());
        assert!(read_until(master, seen, "Confirm the new operator password: "));
        write_master(master, format!("{NEW_PASSWORD}\r").as_bytes());
    });
    assert_eq!(status.code(), Some(0), "{stdout} {stderr}");
    for field in ["\"outcome\":\"reconstructed\"", "\"mode\":\"enabled\"", "\"operator_username\":\"operator.one\"", "\"progress\":\"confirmed\"", "\"ownership\":\"released\"", "restart the deployment explicitly"] {
        assert!(stdout.contains(field), "{field}: {stdout}");
    }
    assert!(!seen.contains(NEW_PASSWORD) && !stdout.contains(NEW_PASSWORD) && !stderr.contains(NEW_PASSWORD));
    assert!(!stdout.contains(PEPPER) && !stderr.contains(PEPPER));
    assert_eq!(flags & echo, echo);
    let installation = own(&site.root);
    let opened = installation.open().unwrap();
    let hash = opened.opened_authority().password_hash.clone().unwrap();
    opened.close().unwrap();
    assert!(installation.release().is_ok());
    assert_eq!(Verifier::new(text(NEW_PASSWORD), &hash).verify(), Verified::Match);
    println!("worker terminal: mismatch 1, end of input 1, interrupt SIGINT, success 0; report {}", &stdout[..stdout.len().min(400)]);
}

/// Writes `bytes` to the master, tolerating its subordinate's closure.
pub(crate) fn write_tolerant(master: &OwnedFd, bytes: &[u8]) {
    let mut written = 0;
    while written < bytes.len() {
        // SAFETY: writing from a buffer this function borrows.
        let n = unsafe { libc::write(master.as_raw_fd(), bytes[written..].as_ptr().cast(), (bytes.len() - written).min(4096)) };
        if n <= 0 {
            return;
        }
        written += n as usize;
    }
}

/// E. No length restriction beyond the supported credential-input bound:
/// an entry of exactly the bound passes through the real terminal intact
/// (no canonical-mode truncation) and verifies; one byte more is refused
/// as beyond the bound, with nothing changed.
#[test]
fn the_terminal_entry_takes_the_whole_supported_bound_and_refuses_beyond_it() {
    let site = site();
    site.exported(true);
    damage(&site, Condition::AuthorityLost);
    let reference = site.examine().reference.unwrap();
    let root = site.root.to_string_lossy().into_owned();
    let export = site.out.join("a.export").to_string_lossy().into_owned();
    let key = site.out.join("a.key").to_string_lossy().into_owned();
    let args = [
        "--reconstruct-authentication", root.as_str(), export.as_str(), key.as_str(),
        "--mode", "enabled", "--operator-username", OLD_USER,
        "--acknowledge-authority-loss", reference.as_str(), "--confirm-reconstruction", reference.as_str(),
    ];
    let before = site.snapshot();
    let beyond = "b".repeat(BODY_UNITS + 1);
    let (status, stdout, _, _, _) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_tolerant(master, beyond.as_bytes());
    });
    assert_eq!(status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("exceeds the supported credential input bound"), "{stdout}");
    assert_eq!(site.snapshot(), before);

    let maximal = "m".repeat(BODY_UNITS);
    let (status, stdout, stderr, _, _) = run_worker(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_tolerant(master, maximal.as_bytes());
        write_tolerant(master, b"\r");
        assert!(read_until(master, seen, "Confirm the new operator password: "));
        write_tolerant(master, maximal.as_bytes());
        write_tolerant(master, b"\r");
    });
    assert_eq!(status.code(), Some(0), "{stdout} {stderr}");
    let installation = own(&site.root);
    let opened = installation.open().unwrap();
    let hash = opened.opened_authority().password_hash.clone().unwrap();
    opened.close().unwrap();
    assert!(installation.release().is_ok());
    assert_eq!(Verifier::new(text(&maximal), &hash).verify(), Verified::Match, "the whole entry, untruncated");
    assert_eq!(Verifier::new(text(&maximal[..4095]), &hash).verify(), Verified::Mismatch);
    println!("worker terminal bound: {} bytes refused, {} bytes accepted and verified", BODY_UNITS + 1, BODY_UNITS);
}

/// NAA-WP7-B-C1 B1: examination of an active authority with a hot rollback
/// journal is strictly read-only. The healthy store, a damaged one and a
/// foreign one each with a genuine hot journal are reported unresolved
/// (never damage, never eligible), with the database, the journal and the
/// whole installation unchanged; a wrong key and a stale or invented
/// confirmation refuse with both files preserved; ordinary startup's
/// read/write classification, by contrast, settles the journal (the opening
/// candidate's examination used it).
#[test]
fn examination_never_settles_a_hot_journal() {
    let cases: [(&str, fn(&Site)); 3] = [
        ("healthy", |_| {}),
        ("damaged", |site| site.sql(&format!("UPDATE authority SET csrf_pepper = '{OTHER_PEPPER}'"))),
        ("foreign", |site| site.sql(&format!("UPDATE authority SET installation = '{}'", "cd".repeat(16)))),
    ];
    for (name, prepare) in cases {
        let site = site();
        site.exported(true);
        prepare(&site);
        let directory = site.root.join(DIRECTORY);
        hot_journal(&site.database());
        let files = pair(&directory);
        let before = site.snapshot();
        let examination = site.examine();
        assert_eq!(examination.failure, Some(Failure::Unresolved), "{name}");
        assert_eq!(examination.standing.as_deref(), Some("unresolved (hot rollback journal)"));
        assert!(examination.condition.is_none() && examination.reference.is_none() && !examination.material, "{name}: never eligible");
        assert_eq!(examination.version, Some(2), "the trusted evidence is still reported");
        assert_eq!(pair(&directory), files, "{name}: database and journal unchanged");
        assert_eq!(site.snapshot(), before, "{name}: installation unchanged");
        // A wrong key: refused before any material, both files preserved.
        assert_eq!(site.examine_with("a.export", "absent.key").failure, Some(Failure::Unresolved));
        for mode in [enabled(), Mode::Disabled] {
            let report = site.reconstruct(mode, &"e".repeat(64), None);
            assert_eq!((report.failure, report.progress), (Some(Failure::Unresolved), Progress::Unchanged), "{name}");
        }
        assert_eq!(site.snapshot(), before, "{name}: refused reconstruction changed nothing");
        // The ordinary read/write classification rolls the journal back.
        let installation = own(&site.root);
        let standing = installation.standing();
        assert!(installation.release().is_ok());
        assert!(!site.journal().exists(), "{name}: the read/write opening settles the journal");
        assert_ne!(pair(&directory).0, files.0, "{name}: and rewrites the database");
        println!("hot journal {name}: examination unresolved and unchanged; read/write classification afterwards {standing:?}");
    }
}

/// B1: a journal beside a zero-page database is journal-dependent too
/// (SQLite would read the empty file and, read/write, delete the journal);
/// unsupported schema and temporary access failures stay distinct.
#[test]
fn journal_dependent_standing_is_distinct_from_damage_and_infrastructure() {
    let site = site();
    site.exported(true);
    let directory = site.root.join(DIRECTORY);
    fs::write(site.database(), b"").unwrap();
    fs::write(site.journal(), b"\xd9\xd5\x05\xf9\x20\xa1\x63\xd7journal header bytes").unwrap();
    fs::set_permissions(site.journal(), fs::Permissions::from_mode(0o600)).unwrap();
    let files = pair(&directory);
    let before = site.snapshot();
    assert_eq!(site.examine().failure, Some(Failure::Unresolved));
    assert_eq!((pair(&directory), site.snapshot()), (files, before));
    fs::remove_file(site.journal()).unwrap();
    fs::remove_file(site.database()).unwrap();
    // Unsupported schema and access failure, each its own refusal.
    let other = self::site();
    other.exported(true);
    other.sql("PRAGMA user_version = 2");
    assert_eq!(other.examine().failure, Some(Failure::Storage(AuthError::UnsupportedSchema)));
    fs::set_permissions(other.root.join(DIRECTORY), fs::Permissions::from_mode(0o000)).unwrap();
    assert!(matches!(other.examine().failure, Some(Failure::Storage(AuthError::Access { .. }))));
    fs::set_permissions(other.root.join(DIRECTORY), fs::Permissions::from_mode(0o700)).unwrap();
}

/// What an interrupted attempt durably holds.
#[derive(Debug, PartialEq, Eq)]
struct Durable {
    attempt: bool,
    retired: bool,
    record: Option<String>,
    temporary: bool,
    directory: bool,
}

fn durable(site: &Site, store: Identity) -> Durable {
    Durable {
        attempt: site.attempt(store).is_dir(),
        retired: site.retired(store).is_dir(),
        record: fs::read_to_string(site.completion(store)).ok(),
        temporary: site.attempt(store).join(completion::TEMPORARY).exists(),
        directory: site.root.join(DIRECTORY).exists(),
    }
}

/// B2 and D09: interruption at every durable boundary of retirement and
/// establishment, with the original directory present and with
/// `AuthorityLost` without one. Each interruption's actual durable outcome
/// is asserted; examination derives the phase from the completion record
/// and changes nothing; resumption needs a new reference, proceeds only
/// after durable retirement completion, never retires the attempt's own
/// replacement (no retired entry ever appears for `AuthorityLost`), never
/// overwrites the retired authority and keeps its bytes.
#[test]
fn interrupted_retirement_is_resumed_only_from_its_completion_record() {
    use stop::Stop;
    let points = [
        Stop::AfterCommitment,
        Stop::AfterAttempt,
        Stop::AfterRename,
        Stop::BeforeRecord,
        Stop::RecordTemporary,
        Stop::RecordUncertain,
        Stop::AfterRetirement,
        Stop::AfterStorage,
    ];
    for condition in [Condition::MismatchedStore, Condition::AuthorityLost] {
        let present = condition != Condition::AuthorityLost;
        for point in points {
            if !present && matches!(point, Stop::AfterRename) {
                continue;
            }
            let site = site();
            let identity = site.exported(true);
            let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
            damage(&site, condition);
            let former_database = fs::read(site.database()).ok();
            let reference = site.examine().reference.unwrap();
            stop::arm(point);
            let report = site.reconstruct(enabled(), &reference, None);
            match point {
                Stop::RecordTemporary => assert!(matches!(report.failure, Some(Failure::RecordUnpublished(_))), "{report:?}"),
                Stop::RecordUncertain => assert_eq!(report.failure, Some(Failure::RecordUncertain(Errno::IO))),
                _ => assert_eq!(report.failure, Some(Failure::Stopped(point))),
            }
            let store = site.pending();
            let found = durable(&site, store);
            let retired_now = present && !matches!(point, Stop::AfterCommitment | Stop::AfterAttempt);
            let recorded = matches!(point, Stop::RecordUncertain | Stop::AfterRetirement | Stop::AfterStorage);
            let expected_record = recorded.then(|| {
                let disposition = if present { completion::Disposition::Retired } else { completion::Disposition::Absent };
                completion::Completion { installation: identity, former, store, disposition }.encode()
            });
            let expected = Durable {
                attempt: point != Stop::AfterCommitment,
                retired: retired_now,
                record: expected_record,
                temporary: point == Stop::RecordTemporary,
                directory: (present && !retired_now) || point == Stop::AfterStorage,
            };
            assert_eq!(found, expected, "{condition:?} {point:?}: durable outcome");
            // Examination changes nothing and derives the phase.
            let before = site.snapshot();
            let examination = site.examine();
            assert_eq!(site.snapshot(), before, "{condition:?} {point:?}: examination unchanged");
            assert_eq!(examination.failure, None, "{condition:?} {point:?}: {examination:?}");
            let phase = examination.phase.clone().unwrap();
            assert_eq!((phase.retired, phase.completion.is_some()), (expected.retired, recorded), "{point:?}");
            let expected_found = match (recorded, point) {
                (true, Stop::AfterStorage) => Found::Incomplete,
                (true, _) => Found::Absent,
                (false, _) if expected.directory => Found::Other,
                (false, _) => Found::Absent,
            };
            assert_eq!(phase.found, expected_found, "{condition:?} {point:?}");
            assert_eq!(plan(&phase), Ok(if recorded { Plan::Establish } else { Plan::Retire }));
            let renewed = examination.reference.unwrap();
            let stale = site.reconstruct(enabled(), &reference, None);
            assert_eq!((stale.failure, stale.progress), (Some(Failure::Reference), Progress::Unchanged));
            assert_eq!(site.snapshot(), before, "a stale confirmation changes nothing");
            let resumed = site.reconstruct(enabled(), &renewed, None);
            assert_reconstructed(&site, identity, former, &resumed, &enabled(), former_database.as_deref().filter(|_| present));
            assert_eq!(site.retired(store).exists(), present, "{condition:?} {point:?}: the retired entry is the original's only");
            let disposition = if present { "\"retirement\":\"retired\"" } else { "\"retirement\":\"absent\"" };
            assert!(fs::read_to_string(site.completion(store)).unwrap().contains(disposition));
            assert!(!site.attempt(store).join(completion::TEMPORARY).exists(), "the remnant was removed");
            println!("C1 interrupted {} {point:?}: durable {found:?}; phase completion {:?} found {:?}; resumed", condition.name(), phase.completion, phase.found);
        }
    }
}

/// B2: an attempt-owned replacement's hot journal (an interrupted SQLite
/// establishment) is preserved by examination, by a wrong key and by a stale
/// confirmation, and settled only after the renewed confirmation; the
/// retired authority is untouched.
#[test]
fn an_attempt_owned_replacement_journal_is_settled_only_after_confirmation() {
    for condition in [Condition::MismatchedStore, Condition::AuthorityLost] {
        let site = site();
        let identity = site.exported(true);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, condition);
        let former_database = fs::read(site.database()).ok();
        let reference = site.examine().reference.unwrap();
        stop::arm(stop::Stop::AfterStorage);
        assert_eq!(site.reconstruct(enabled(), &reference, None).failure, Some(Failure::Stopped(stop::Stop::AfterStorage)));
        let store = site.pending();
        assert_eq!(fs::metadata(site.database()).unwrap().len(), 0, "the replacement's empty database");
        hot_journal(&site.database());
        let directory = site.root.join(DIRECTORY);
        let files = pair(&directory);
        let before = site.snapshot();
        let examination = site.examine();
        assert_eq!(site.snapshot(), before, "examination preserves the attempt's journal");
        let phase = examination.phase.clone().unwrap();
        assert_eq!(phase.found, Found::IncompleteJournal);
        assert_eq!(plan(&phase), Ok(Plan::Establish));
        assert!(matches!(site.examine_with("a.export", "absent.key").failure, Some(Failure::Material { .. })));
        let stale = site.reconstruct(enabled(), &reference, None);
        assert_eq!((stale.failure, stale.progress), (Some(Failure::Reference), Progress::Unchanged));
        assert_eq!((site.snapshot(), pair(&directory)), (before, files), "refusals preserve both files");
        let resumed = site.reconstruct(enabled(), &examination.reference.unwrap(), None);
        assert_reconstructed(&site, identity, former, &resumed, &enabled(), former_database.as_deref());
        assert!(!site.journal().exists());
        assert_eq!(site.retired(store).exists(), condition != Condition::AuthorityLost);
        println!("C1 attempt journal {}: preserved until confirmed, then settled and rebuilt", condition.name());
    }
}

/// B2 and D09: inconsistent or ambiguous retirement evidence refuses
/// without mutation: a malformed, unsupported, foreign or wrongly typed
/// record, one contradicting the retired entry, an unknown directory beside
/// a retired entry without a record, and the attempt's complete replacement
/// without a record (never retired as the original).
#[test]
fn inconsistent_retirement_evidence_refuses_unchanged() {
    use stop::Stop;
    let cases: [(&str, Condition, Stop, fn(&Site, Identity), Failure); 7] = [
        ("malformed", Condition::MismatchedStore, Stop::AfterRetirement, |site, store| {
            fs::write(site.completion(store), b"{\"format\":\"something else\"}\n").unwrap();
        }, Failure::RetirementRecord(completion::Defect::Malformed)),
        ("unsupported", Condition::MismatchedStore, Stop::AfterRetirement, |site, store| {
            let text = fs::read_to_string(site.completion(store)).unwrap().replace("\"version\":1", "\"version\":7");
            fs::write(site.completion(store), text).unwrap();
        }, Failure::RetirementRecord(completion::Defect::Unsupported)),
        ("foreign", Condition::AuthorityLost, Stop::AfterRetirement, |site, store| {
            let text = fs::read_to_string(site.completion(store)).unwrap();
            let Evidence::Reconstructing { former, .. } = site.record().evidence else { unreachable!() };
            fs::write(site.completion(store), text.replace(&former.hex(), &"9".repeat(32))).unwrap();
        }, Failure::RetirementRecord(completion::Defect::Foreign)),
        ("wrong object", Condition::AuthorityLost, Stop::AfterRetirement, |site, store| {
            fs::set_permissions(site.completion(store), fs::Permissions::from_mode(0o644)).unwrap();
        }, Failure::RetirementRecord(completion::Defect::Object)),
        ("contradicted", Condition::AuthorityLost, Stop::AfterRetirement, |site, store| {
            fs::create_dir(site.retired(store)).unwrap();
            fs::set_permissions(site.retired(store), fs::Permissions::from_mode(0o700)).unwrap();
        }, Failure::RetirementRecord(completion::Defect::Contradicted)),
        ("unknown beside retired entry", Condition::MismatchedStore, Stop::AfterRename, |site, _| {
            fs::create_dir(site.root.join(DIRECTORY)).unwrap();
            fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o700)).unwrap();
        }, Failure::Ambiguous),
        ("replacement without record", Condition::AuthorityLost, Stop::AfterEstablishment, |site, store| {
            fs::remove_file(site.completion(store)).unwrap();
        }, Failure::Ambiguous),
    ];
    for (name, condition, point, prepare, expected) in cases {
        let site = site();
        site.exported(true);
        damage(&site, condition);
        let reference = site.examine().reference.unwrap();
        stop::arm(point);
        assert_eq!(site.reconstruct(Mode::Disabled, &reference, None).failure, Some(Failure::Stopped(point)), "{name}");
        let store = site.pending();
        prepare(&site, store);
        let before = site.snapshot();
        let examination = site.examine();
        assert_eq!(examination.failure, Some(expected.clone()), "{name}");
        assert!(examination.reference.is_none());
        let report = site.reconstruct(Mode::Disabled, &"0".repeat(64), None);
        assert_eq!((report.failure, report.progress), (Some(expected), Progress::Unchanged), "{name}");
        assert_eq!(site.snapshot(), before, "{name}: unchanged");
        println!("C1 refused {name}");
    }
}

/// Prepares the installations the C1 discrimination script examines with
/// the opening (RESUME-01) and corrected workers, each on its own copy:
/// `hot`, a healthy active store with a genuine hot journal (B1);
/// `lost`, `AuthorityLost` without a directory interrupted after the
/// replacement's storage was created (B2); `journal`, a mismatched store
/// interrupted the same way with a hot journal in the replacement (B1, B2).
/// Prints one `C1_SITES` JSON line; the fixture's storage removes them.
#[test]
#[ignore = "prepares the C1 discrimination installations"]
fn discrimination_sites() {
    let mut described = serde_json::Map::new();
    for name in ["hot", "lost", "journal"] {
        let site = site();
        site.exported(true);
        match name {
            "hot" => hot_journal(&site.database()),
            _ => {
                damage(&site, if name == "lost" { Condition::AuthorityLost } else { Condition::MismatchedStore });
                let reference = site.examine().reference.unwrap();
                stop::arm(stop::Stop::AfterStorage);
                assert_eq!(site.reconstruct(Mode::Disabled, &reference, None).failure, Some(Failure::Stopped(stop::Stop::AfterStorage)));
                if name == "journal" {
                    hot_journal(&site.database());
                }
            }
        }
        let base = site.root.parent().unwrap().to_owned();
        described.insert(name.to_owned(), serde_json::json!({ "base": base, "store": if name == "hot" { None } else { Some(site.pending().hex()) } }));
        std::mem::forget(site);
    }
    println!("C1_SITES {}", serde_json::Value::Object(described));
}

/// The exit status a job-control session leader reports when the worker
/// was stopped (it then kills the worker).
pub(crate) const STOPPED_STATUS: i32 = 99;

/// Runs the actual worker as a shell with job control would: a session
/// leader owning the pseudo-terminal forks the worker into its own process
/// group, makes that group the terminal's foreground and waits for it,
/// reporting a stop as [`STOPPED_STATUS`]. Unlike a lone session leader,
/// whose group is orphaned (the kernel discards a terminal stop's default
/// action there), the worker's group is not orphaned, so `^Z` stops a worker
/// that does not handle it.
pub(crate) fn run_job(site: &Site, args: &[&str], drive: impl FnOnce(&OwnedFd, &mut Vec<u8>)) -> (std::process::ExitStatus, String, String, String, libc::tcflag_t) {
    let (master, slave) = pty();
    let slave_for_child = std::ffi::CString::new(slave.as_os_str().as_encoded_bytes()).unwrap();
    let tmp = site.out.parent().unwrap().join("tmp");
    let _ = fs::create_dir(&tmp);
    let mut command = Command::new(worker());
    command
        .args(args)
        .env_clear()
        .env("APP_DATA_ROOT", &site.root)
        .env("DATABASE_PATH", site.root.join("creatorcrate.db"))
        .env("PROJECTS_ROOT", &site.projects)
        .env("TMPDIR", &tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: between fork and exec only async-signal-safe calls. The
    // session leader never returns: it closes every inherited descriptor
    // above the standard ones but the terminal (the spawn's status pipe
    // among them, so the spawn completes at the worker's exec), waits and
    // exits; the worker's process returns to exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let tty = libc::open(slave_for_child.as_ptr(), libc::O_RDWR);
            if tty < 0 || libc::ioctl(tty, libc::TIOCSCTTY, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let pid = libc::fork();
            if pid < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if pid == 0 {
                libc::setpgid(0, 0);
                libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                libc::tcsetpgrp(tty, libc::getpid());
                libc::signal(libc::SIGTTOU, libc::SIG_DFL);
                libc::close(tty);
                return Ok(());
            }
            libc::setpgid(pid, pid);
            for fd in 3..4096 {
                if fd != tty {
                    libc::close(fd);
                }
            }
            let mut status = 0;
            loop {
                if libc::waitpid(pid, &mut status, libc::WUNTRACED) < 0 {
                    libc::_exit(98);
                }
                if libc::WIFSTOPPED(status) {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, &mut status, 0);
                    libc::_exit(STOPPED_STATUS);
                }
                if libc::WIFEXITED(status) {
                    libc::_exit(libc::WEXITSTATUS(status));
                }
                if libc::WIFSIGNALED(status) {
                    libc::_exit(128 + libc::WTERMSIG(status));
                }
            }
        });
    }
    let mut child = command.spawn().unwrap();
    let mut seen = Vec::new();
    drive(&master, &mut seen);
    let mut stdout = String::new();
    let mut stderr = String::new();
    child.stdout.take().unwrap().read_to_string(&mut stdout).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    let status = child.wait().unwrap();
    let _ = read_until(&master, &mut seen, "\u{0}never");
    let flags = local_flags(&slave);
    (status, stdout, stderr, String::from_utf8_lossy(&seen).into_owned(), flags)
}

/// B4: `^Z` during password entry through the actual worker's terminal,
/// under job control, cancels the entry: the worker is never stopped, exits
/// 1 with nothing changed, and the terminal's echo and canonical mode are
/// restored. Before the confirmation prompt too. Interrupt and end of input
/// keep their behaviour.
#[test]
fn a_stop_request_during_password_entry_cancels_it_with_the_terminal_restored() {
    let site = site();
    site.exported(true);
    damage(&site, Condition::Corrupt);
    let reference = site.examine().reference.unwrap();
    let root = site.root.to_string_lossy().into_owned();
    let export = site.out.join("a.export").to_string_lossy().into_owned();
    let key = site.out.join("a.key").to_string_lossy().into_owned();
    let args = [
        "--reconstruct-authentication", root.as_str(), export.as_str(), key.as_str(),
        "--mode", "enabled", "--operator-username", OLD_USER,
        "--acknowledge-authority-loss", reference.as_str(), "--confirm-reconstruction", reference.as_str(),
    ];
    let before = site.snapshot();
    let echo = libc::ECHO | libc::ICANON;
    for (prompt, typed) in [("New operator password: ", &b"partial secret\x1a"[..]), ("Confirm the new operator password: ", &b"second\x1a"[..])] {
        let (status, stdout, stderr, seen, flags) = run_job(&site, &args, |master, seen| {
            if prompt.starts_with("Confirm") {
                assert!(read_until(master, seen, "New operator password: "));
                write_master(master, format!("{NEW_PASSWORD}\r").as_bytes());
            }
            assert!(read_until(master, seen, prompt));
            write_master(master, typed);
        });
        assert_ne!(status.code(), Some(STOPPED_STATUS), "the worker was stopped by ^Z: {stdout} {stderr}");
        assert_eq!(status.code(), Some(1), "{stdout} {stderr}");
        assert!(stdout.contains("\"outcome\":\"refused\"") && stdout.contains("stop request"), "{stdout}");
        assert!(!seen.contains(NEW_PASSWORD) && !stdout.contains("partial secret") && !stderr.contains("partial secret"));
        assert_eq!(flags & echo, echo, "echo and canonical mode restored");
        assert_eq!(site.snapshot(), before, "nothing changed");
        println!("C1 ^Z at {prompt:?}: exit 1, terminal restored, unchanged");
    }
    // Under job control, an interrupt and an end of input keep their
    // behaviour, the terminal restored.
    let (status, _, _, _, flags) = run_job(&site, &args, |master, seen| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, b"partial\x03");
    });
    assert_eq!((status.code(), flags & echo), (Some(128 + libc::SIGINT), echo), "interrupt");
    let (status, stdout, _, _, flags) = run_job(&site, &args, |master, seen| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, b"\x04");
    });
    assert_eq!((status.code(), flags & echo), (Some(1), echo), "end of input: {stdout}");
    assert_eq!(site.snapshot(), before);
}
