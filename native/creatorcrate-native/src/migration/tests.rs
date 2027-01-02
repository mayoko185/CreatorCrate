//! Focused tests of the installation migration (`migration::migrate`, the
//! function `--migrate-installation` runs) over real installations: an
//! established one with a verified recovery export, one whose damaged
//! authority was reconstructed (retired material and its record), and an
//! unconverted outgoing one, each with an application database left as a
//! crash leaves it (its write-ahead log not checkpointed), Recovery Report
//! evidence, Backup and preview storage. The source must stay byte for byte
//! and inode for inode unchanged in every case; the destination must either
//! not exist or be the complete installation.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::json;

use super::{Custody, DatabaseStanding, Failure, Fault, Kind, Party, Progress, Report, Request, Resumed, Stop, Work, hooks, migrate};
use crate::authentication::handoff::{self, Affirmation, CONFIRMATIONS};
use crate::authentication::reconstruction::{self, Mode};
use crate::authentication::recovery::export::{self, Disposition};
use crate::authentication::service_tests::{PASSWORD as OLD_PASSWORD, USERNAME as OLD_USER, heavy_hash, program};
use crate::authentication::{AuthError, InitialAuthority, Installation, ProvisioningAuthority, Standing};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::persistence::identity::DatabaseIdentity;
use crate::persistence::tests::GENERATION;

const SCHEMA: &str = include_str!("../../schema/effects.sql");
const DATABASE: &str = "creatorcrate.db";
const PEPPER: &str = "5e7a1c0d9b8f4e3a2c1b0d9e8f7a6b5c4d3e2f1a0b9c8d7e6f5a4b3c2d1e0f9a";
const SECRET: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";

/// An installation root, the operator's recovery media beside it (never
/// inside it) and a projects root.
struct Site {
    _scratch: Scratch,
    root: PathBuf,
    out: PathBuf,
    projects: PathBuf,
}

fn site() -> Site {
    let scratch = Scratch::new();
    let (root, out, projects) = (scratch.path.join("app"), scratch.path.join("media"), scratch.path.join("projects"));
    for dir in [&root, &out, &projects] {
        fs::create_dir(dir).unwrap();
    }
    Site { _scratch: scratch, root, out, projects }
}

impl Site {
    /// Provisions enabled authority (version-2 evidence) and exports and
    /// verifies its recovery material to `out/a.export` and `out/a.key`.
    fn exported(&self) {
        let installation = own(&self.root);
        let initial = InitialAuthority {
            enabled: true,
            operator_username: Some(OLD_USER.to_owned()),
            password_hash: Some(heavy_hash(1 << 14, 8, 1, OLD_PASSWORD)),
            session_secret: Some(SECRET.to_owned()),
            csrf_pepper: PEPPER.to_owned(),
        };
        installation.provision(ProvisioningAuthority::affirmed(), initial).unwrap();
        assert!(installation.release().is_ok());
        let installation = own(&self.root);
        let report = export::export(&installation, export::Request { export: &self.out.join("a.export"), key: &self.out.join("a.key"), configured: &[] });
        assert!(installation.release().is_ok());
        assert_eq!(report.publication, Disposition::Verified, "{report:?}");
    }

    fn authentication_database(&self) -> PathBuf {
        self.root.join("authentication").join("authority.sqlite3")
    }
}

/// The Recovery Report evidence tables of migration 045, as the application
/// creates them (foreign keys to its project tables are not enforced here).
const RECOVERY_DDL: &str = "
CREATE TABLE processing_recovery_mutation_groups (
    group_id TEXT PRIMARY KEY, project_id INTEGER NOT NULL, operation TEXT NOT NULL,
    run_id TEXT NOT NULL, item_key TEXT, checkpoint TEXT, checkpoint_at TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE (group_id, project_id));
CREATE TABLE processing_recovery_evidence (
    evidence_id TEXT PRIMARY KEY, project_id INTEGER NOT NULL, mutation_group_id TEXT NOT NULL,
    asset_id INTEGER, artifact_role TEXT NOT NULL, retention_reason TEXT NOT NULL,
    artifact_path TEXT NOT NULL, identity_dev TEXT, identity_ino TEXT, expected_sha256 TEXT,
    lifecycle TEXT NOT NULL);
INSERT INTO processing_recovery_mutation_groups VALUES
    ('group-1', 7, 'watermark', 'run-1', 'item-1', 'replace', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
INSERT INTO processing_recovery_evidence VALUES
    ('evidence-1', 7, 'group-1', NULL, 'original', 'replace-recovery', 'art/one.png', '66306', '123456789',
     'aa00000000000000000000000000000000000000000000000000000000000000', 'retained');
";

fn affirmation() -> Affirmation {
    Affirmation::confirmed(CONFIRMATIONS.map(OsStr::new)).unwrap()
}

/// One migration; a hook it never reached is not left armed for the next.
fn run(source: &Path, destination: &Path, database: &Path, projects: &Path) -> Report {
    let report = migrate(Request { source, destination, database, projects, configured: &[], affirmation: affirmation() });
    hooks::clear();
    report
}

/// An application database at `root/<relative>` as a crash leaves it: the
/// database file and its write-ahead log, every committed change only in the
/// log, no shared memory. Holds the generation, the logical identity (when
/// given), the native effect schema and Recovery Report evidence, and
/// returns the logical contents.
fn crashed_database(root: &Path, relative: &Path, identity: Option<&str>) -> Vec<String> {
    let build = Scratch::new();
    let path = build.path.join(DATABASE);
    let conn = Connection::open(&path).unwrap();
    // The table is created in the database file itself; everything after
    // the switch to the log stays in the log.
    conn.execute_batch("CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)).unwrap();
    assert_eq!(mode, "wal");
    conn.execute_batch("PRAGMA wal_autocheckpoint = 0;").unwrap();
    conn.execute("INSERT INTO app_meta (key, value) VALUES ('creation_operation_generation', ?1)", [GENERATION]).unwrap();
    if let Some(identity) = identity {
        conn.execute("INSERT INTO app_meta (key, value) VALUES ('application_database_identity', ?1)", [identity]).unwrap();
    }
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(RECOVERY_DDL).unwrap();
    let target = root.join(relative);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    // Copied while the connection is open: the log holds every frame.
    fs::copy(&path, &target).unwrap();
    fs::copy(build.path.join(format!("{DATABASE}-wal")), wal(&target)).unwrap();
    drop(conn);
    logical(&target)
}

fn wal(database: &Path) -> PathBuf {
    PathBuf::from(format!("{}-wal", database.display()))
}

/// The logical contents of the database at `path` (every table's rows and
/// the user version), read from a copy so that nothing at `path` changes.
fn logical(path: &Path) -> Vec<String> {
    let copy = Scratch::new();
    let target = copy.path.join("copy.db");
    fs::copy(path, &target).unwrap();
    if wal(path).exists() {
        fs::copy(wal(path), wal(&target)).unwrap();
    }
    let conn = Connection::open(&target).unwrap();
    let mut out = vec![format!("user_version {}", conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap())];
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for table in tables {
        let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns = statement.column_count();
        let mut rows: Vec<String> = statement
            .query_map([], |row| {
                let values: Vec<String> =
                    (0..columns).map(|i| row.get::<_, rusqlite::types::Value>(i).map(|value| format!("{value:?}"))).collect::<Result<_, _>>()?;
                Ok(format!("{table}: {}", values.join(" | ")))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.sort();
        out.push(format!("{table}: {} rows", rows.len()));
        out.extend(rows);
    }
    drop(conn);
    out
}

/// Every object under `root`: relative path, whether a directory, mode,
/// device, inode, size, modification and change time, and contents.
type Snapshot = Vec<(String, bool, u32, u64, u64, u64, (i64, i64), (i64, i64), Vec<u8>)>;

fn snapshot(root: &Path) -> Snapshot {
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found.sort();
    found
}

fn walk(base: &Path, dir: &Path, found: &mut Snapshot) {
    let meta = fs::symlink_metadata(dir).unwrap();
    found.push((
        dir.strip_prefix(base).unwrap().display().to_string(),
        true,
        meta.mode() & 0o7777,
        meta.dev(),
        meta.ino(),
        0,
        (meta.mtime(), meta.mtime_nsec()),
        (meta.ctime(), meta.ctime_nsec()),
        Vec::new(),
    ));
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            walk(base, &path, found);
        } else {
            let contents = if meta.is_file() { fs::read(&path).unwrap() } else { b"<other>".to_vec() };
            found.push((
                path.strip_prefix(base).unwrap().display().to_string(),
                false,
                meta.mode() & 0o7777,
                meta.dev(),
                meta.ino(),
                meta.size(),
                (meta.mtime(), meta.mtime_nsec()),
                (meta.ctime(), meta.ctime_nsec()),
                contents,
            ));
        }
    }
}

/// What must travel unchanged: every object's path, type, mode, file
/// modification time and contents, the application database and its log
/// excepted (compared logically).
fn portable(snapshot: &Snapshot, database: &Path) -> Vec<(String, bool, u32, Option<(i64, i64)>, Vec<u8>)> {
    let database = database.display().to_string();
    let excluded = [database.clone(), format!("{database}-wal"), format!("{database}-shm")];
    snapshot
        .iter()
        .filter(|entry| !excluded.contains(&entry.0))
        .map(|(path, directory, mode, _, _, _, mtime, _, contents)| (path.clone(), *directory, *mode, (!directory).then_some(*mtime), contents.clone()))
        .collect()
}

/// Application data beside the database: Backup and preview storage.
fn application_files(root: &Path) {
    for (path, contents) in [("backups/creatorcrate-2026-12-01.db", &b"backup bytes"[..]), ("previews/projects/7/1/large.webp", b"preview"), ("assets/a.bin", b"asset")] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
}

/// Establishes ownership, waiting out a released descriptor another test's
/// child may still hold for the bounded fork-to-exec window
/// (NAA-OWN-01-R05).
fn own(root: &Path) -> Installation {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match Installation::establish(root, &[]) {
            Err(AuthError::Ownership(OwnershipError::Contended)) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other.unwrap(),
        }
    }
}

/// The authority as ordinary opening admits it: username, credential,
/// signing secret, pepper, mode and generation.
fn authority(root: &Path) -> (bool, Option<String>, Option<String>, Option<String>, String, i64) {
    let installation = own(root);
    let store = installation.open().unwrap();
    let a = store.opened_authority().clone();
    store.close().unwrap();
    assert!(installation.release().is_ok());
    (a.enabled, a.operator_username, a.password_hash, a.session_secret, a.csrf_pepper, a.generation)
}

fn standing(root: &Path) -> Standing {
    let installation = own(root);
    installation.inspect_only(true);
    let standing = installation.standing().unwrap();
    assert!(installation.release().is_ok());
    standing
}

fn contended(root: &Path) -> bool {
    matches!(InstallationOwnership::acquire(root), Err(OwnershipError::Contended))
}

fn work_of(destination: &Path) -> PathBuf {
    destination.with_file_name(format!(".{}.migration", destination.file_name().unwrap().to_string_lossy()))
}

fn commitment_of(destination: &Path) -> PathBuf {
    destination.with_file_name(format!(".{}.migration-publication.json", destination.file_name().unwrap().to_string_lossy()))
}

/// Everything in the destination's containing directory: the destination,
/// the work directory and the commitment, inode for inode.
fn beside(destination: &Path) -> Snapshot {
    snapshot(destination.parent().unwrap())
}

/// The operator command's outcome and exit status for `report`.
fn outcome(source: &Path, destination: &Path, report: &Report) -> (String, u8) {
    let (line, code) = crate::migration_report(source, destination, report);
    let line: serde_json::Value = serde_json::from_str(&line).unwrap();
    (line["outcome"].as_str().unwrap().to_owned(), code)
}

/// The established source: provisioned enabled authority with version-2
/// evidence, a verified recovery export kept outside the installation, and
/// the application's own data.
struct Native {
    site: Site,
    identity: DatabaseIdentity,
    logical: Vec<String>,
    destination: PathBuf,
    _volume: Scratch,
}

fn native_site() -> Native {
    let site = site();
    site.exported();
    let identity = DatabaseIdentity::generate().unwrap();
    let logical = crashed_database(&site.root, Path::new(DATABASE), Some(identity.hex().as_str()));
    application_files(&site.root);
    let volume = Scratch::new();
    let destination = volume.path.join("app");
    Native { site, identity, logical, destination, _volume: volume }
}

impl Native {
    fn migrate(&self) -> Report {
        run(&self.site.root, &self.destination, Path::new(DATABASE), &self.site.projects)
    }

    /// The source is exactly as it was; the destination does not exist and
    /// no work directory remains.
    fn assert_untouched(&self, before: &Snapshot) {
        assert_eq!(&snapshot(&self.site.root), before, "the source is unchanged, inode for inode");
        assert!(!self.destination.exists(), "no destination");
        assert!(!contended(&self.site.root), "the source's ownership is released");
    }

    /// The destination is the complete source installation, the work
    /// directory this attempt found removed.
    fn assert_migrated(&self, before: &Snapshot, report: &Report) {
        assert_eq!(report.work, Work::Removed, "{report:?}");
        self.assert_completed(before, report);
    }

    /// The destination is the complete source installation and nothing of
    /// the migration remains beside it.
    fn assert_completed(&self, before: &Snapshot, report: &Report) {
        assert!(report.failure.is_none(), "{report:?}");
        assert_eq!(report.progress, Progress::Completed, "{report:?}");
        assert_eq!((&report.source, &report.destination), (&Custody::Released, &Custody::Released), "{report:?}");
        let (line, code) = crate::migration_report(&self.site.root, &self.destination, report);
        assert_eq!(code, 0, "{report:?}");
        let next = serde_json::from_str::<serde_json::Value>(&line).unwrap()["next"].as_str().unwrap().to_owned();
        assert!(next.contains("when activation is authorized") && next.contains("not a rollback target"), "{next}");
        assert!(!commitment_of(&self.destination).exists(), "the commitment is removed");
        assert_eq!(report.database, Some(DatabaseStanding::Established(self.identity)), "the logical identity is the source's");
        assert_eq!(&snapshot(&self.site.root), before, "the source is unchanged, inode for inode");
        let after = snapshot(&self.destination);
        assert_eq!(portable(&after, Path::new(DATABASE)), portable(before, Path::new(DATABASE)), "every other object is the same");
        assert_eq!(logical(&self.destination.join(DATABASE)), self.logical, "the application database's contents are the same");
        assert!(!wal(&self.destination.join(DATABASE)).exists(), "its log was consolidated at the destination only: {report:?}");
        assert!(wal(&self.site.root.join(DATABASE)).exists(), "the source's log is untouched");
        assert!(!work_of(&self.destination).exists(), "the work directory is removed");
        assert!(!contended(&self.destination) && !contended(&self.site.root));
        assert_eq!(standing(&self.destination), standing(&self.site.root), "the same authority, installation and store");
        // Device and inode differ: logical identity never relied on them.
        let (a, b) = (fs::metadata(self.site.root.join(DATABASE)).unwrap(), fs::metadata(self.destination.join(DATABASE)).unwrap());
        assert_ne!((a.dev(), a.ino()), (b.dev(), b.ino()));
    }

    /// The migrated authority opens as ordinary startup opens it, holding
    /// exactly the source's credential, signing secret, pepper, mode and
    /// generation.
    fn assert_authority(&self) {
        let migrated = authority(&self.destination);
        assert_eq!(migrated, authority(&self.site.root));
        assert!(migrated.0);
        assert_eq!(migrated.1.as_deref(), Some(OLD_USER));
        assert_eq!(migrated.2, Some(heavy_hash(1 << 14, 8, 1, OLD_PASSWORD)));
        assert_eq!((migrated.3.as_deref(), migrated.4.as_str()), (Some(SECRET), PEPPER));
    }

    /// The recovery export kept outside the installation still recovers
    /// exactly the migrated installation's pepper.
    fn assert_export(&self, reconstructed: bool) {
        let installation = own(&self.destination);
        let examination = reconstruction::examine(&installation, &self.site.out.join("a.export"), &self.site.out.join("a.key"));
        assert!(installation.release().is_ok());
        assert_eq!(examination.failure, Some(reconstruction::Failure::Healthy), "{examination:?}");
        assert!(examination.verified, "the export recovers the operational pepper");
        assert_eq!(examination.reconstructed, reconstructed);
    }
}

/// An outgoing installation awaiting conversion, as a running outgoing
/// deployment leaves it (its database's log not checkpointed), with
/// Recovery Report evidence and the application's files.
struct Outgoing {
    _fixture: Scratch,
    root: PathBuf,
    relative: &'static Path,
    projects: PathBuf,
    destination: PathBuf,
    expected: Vec<String>,
    _scratch: Scratch,
    _volume: Scratch,
}

fn outgoing_site() -> Outgoing {
    let (fixture, root) = crate::authentication::conversion::tests::unconverted();
    let relative = Path::new("data/app/creatorcrate.db");
    // The conversion fixture's database has been closed; add the crash-state
    // log and Recovery Report evidence of a running outgoing deployment.
    let conn = Connection::open(root.join(relative)).unwrap();
    conn.execute_batch("PRAGMA wal_autocheckpoint = 0;").unwrap();
    let scratch = Scratch::new();
    conn.execute_batch(RECOVERY_DDL).unwrap();
    fs::copy(root.join(relative), scratch.path.join("db")).unwrap();
    fs::copy(wal(&root.join(relative)), scratch.path.join("wal")).unwrap();
    drop(conn);
    fs::copy(scratch.path.join("db"), root.join(relative)).unwrap();
    fs::copy(scratch.path.join("wal"), wal(&root.join(relative))).unwrap();
    let expected = logical(&root.join(relative));
    application_files(&root);
    let projects = scratch.path.join("projects");
    fs::create_dir(&projects).unwrap();
    let volume = Scratch::new();
    let destination = volume.path.join("app");
    Outgoing { _fixture: fixture, root, relative, projects, destination, expected, _scratch: scratch, _volume: volume }
}

impl Outgoing {
    fn migrate(&self) -> Report {
        run(&self.root, &self.destination, self.relative, &self.projects)
    }
}

/// The supported migration of an established installation: everything is
/// carried exactly, the identities included, and the migrated installation
/// is served by the connected composition.
#[test]
fn an_established_installation_is_migrated_with_its_identities_and_state() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    let report = native.migrate();
    let Standing::Established { installation, store } = standing(&native.site.root) else { panic!("established") };
    assert_eq!(report.kind, Some(Kind::Established { installation, store }));
    assert!(report.source_unchanged && report.resumed == Resumed::Fresh);
    assert!(report.totals.files >= 7 && report.totals.directories >= 6, "{:?}", report.totals);
    assert_eq!(report.filesystem.is_some(), true);
    native.assert_migrated(&before, &report);
    native.assert_authority();
    native.assert_export(false);
    let (code, err) = serve(&native.destination, &native.destination.join(DATABASE), &native.site.projects);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("authentication was ready") && err.contains("installation released"), "{err}");
    assert_eq!(logical(&native.site.root.join(DATABASE)), native.logical, "the source database still holds what it held");
}

/// An installation whose damaged authority was reconstructed carries its
/// retired authority and reconstruction record, and its recovery export
/// still verifies.
#[test]
fn retained_recovery_and_retirement_material_is_migrated_exactly() {
    let native = native_site();
    let file = fs::OpenOptions::new().write(true).open(native.site.authentication_database()).unwrap();
    file.set_len(50).unwrap();
    drop(file);
    let installation = own(&native.site.root);
    let reference = reconstruction::examine(&installation, &native.site.out.join("a.export"), &native.site.out.join("a.key")).reference.unwrap();
    assert!(installation.release().is_ok());
    let installation = own(&native.site.root);
    let program = program();
    // Disabled mode reads no password.
    let mut entry = || Err(reconstruction::terminal::EntryError::Cancelled);
    let report = reconstruction::reconstruct(
        &installation,
        reconstruction::Request {
            export: &native.site.out.join("a.export"),
            key: &native.site.out.join("a.key"),
            mode: Mode::Disabled,
            acknowledgement: &reference,
            confirmation: &reference,
            disabled: Some(&reference),
            entry: &mut entry,
            program: &program,
        },
    );
    assert!(installation.release().is_ok());
    assert!(report.failure.is_none(), "{report:?}");
    let retired = native.site.root.join("authentication-retired");
    assert!(retired.is_dir());

    let before = snapshot(&native.site.root);
    let report = native.migrate();
    native.assert_migrated(&before, &report);
    assert_eq!(snapshot(&retired).into_iter().map(|e| (e.0, e.2, e.8)).collect::<Vec<_>>(),
        snapshot(&native.destination.join("authentication-retired")).into_iter().map(|e| (e.0, e.2, e.8)).collect::<Vec<_>>(),
        "the retired authority and its record, exactly");
    native.assert_export(true);
}

/// An outgoing installation awaiting conversion is migrated as it is, never
/// converted; converting the migrated installation then transfers its
/// authority and sessions as conversion does in place.
#[test]
fn an_unconverted_installation_is_migrated_unconverted_and_then_converts() {
    let outgoing = outgoing_site();
    let Outgoing { root, relative, projects, destination, expected, .. } = &outgoing;
    let (root, relative, destination, expected) = (root.as_path(), *relative, destination.as_path(), expected.clone());

    let before = snapshot(root);
    let report = run(root, destination, relative, projects);
    assert!(report.failure.is_none(), "{report:?}");
    assert!(matches!(report.kind, Some(Kind::Unconverted | Kind::UnexaminedLegacy)));
    assert_eq!(report.database, Some(DatabaseStanding::Absent), "no identity is enrolled by a migration");
    assert_eq!(snapshot(&root), before, "the source is unchanged");
    assert_eq!(portable(&snapshot(&destination), relative), portable(&before, relative));
    assert_eq!(logical(&destination.join(relative)), expected);
    assert!(matches!(standing(&destination), Standing::Unconverted | Standing::UnexaminedLegacy), "never converted by a migration");

    let installation = own(&destination);
    let now = i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let completed = handoff::convert(&installation, affirmation(), &destination.join(relative), now).unwrap();
    assert!(installation.release().is_ok());
    let converted = completed.exclusive.converted;
    assert!(converted.enabled && converted.sessions.imported > 0, "the outgoing sessions transferred");
    assert_eq!(standing(&destination), Standing::Established { installation: converted.installation, store: converted.store });
    assert_eq!(snapshot(&root), before, "the source stays unconverted and unchanged");
}

/// Installations whose standing is not settled, that are owned or held, or
/// that hold what a migration does not copy are refused, nothing changed.
#[test]
fn unsettled_owned_or_held_sources_are_refused_unchanged() {
    // Interrupted conversion: settled by its own command first.
    let (_fixture, root, _) = crate::authentication::conversion::tests::interrupted_at(crate::authentication::conversion::stop::Stop::AfterValidation);
    let volume = Scratch::new();
    let destination = volume.path.join("app");
    let projects = volume.subdir("projects");
    let before = snapshot(&root);
    let report = run(&root, &destination, Path::new("data/app/creatorcrate.db"), &projects);
    assert!(matches!(report.failure, Some(Failure::SourceStanding(_))), "{report:?}");
    assert_eq!((report.progress, snapshot(&root) == before, destination.exists()), (Progress::Unchanged, true, false));

    // No installation at all.
    let empty = volume.subdir("empty");
    let report = run(&empty, &destination, Path::new(DATABASE), &projects);
    assert!(matches!(report.failure, Some(Failure::SourceStanding(_))), "{report:?}");

    let native = native_site();
    let before = snapshot(&native.site.root);
    // Owned by another holder.
    let held = InstallationOwnership::acquire(&native.site.root).unwrap();
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::SourceOwnership(_))), "{report:?}");
    drop(held);
    native.assert_untouched(&before);

    // Its application database held by another process's connection (an
    // outgoing deployment still running): the probe sees SQLite's locks.
    let database = native.site.root.join(DATABASE);
    let child_held = hold_in_child(&database);
    let report = native.migrate();
    drop(child_held);
    assert!(matches!(report.failure, Some(Failure::SourceHolder(_))), "{report:?}");
    assert!(!native.destination.exists() && !work_of(&native.destination).exists());

    // A rollback journal beside the logged database; a missing database; a
    // symbolic link.
    let native = native_site();
    let journal = native.site.root.join(format!("{DATABASE}-journal"));
    fs::write(&journal, b"journal").unwrap();
    let before = snapshot(&native.site.root);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::SourceDatabase(_))), "{report:?}");
    native.assert_untouched(&before);
    fs::remove_file(&journal).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", native.site.root.join("previews/link")).unwrap();
    let before = snapshot(&native.site.root);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::SourceObject { .. })), "{report:?}");
    native.assert_untouched(&before);
    fs::remove_file(native.site.root.join("previews/link")).unwrap();
    let report = run(&native.site.root, &native.destination, Path::new("elsewhere.db"), &native.site.projects);
    assert!(matches!(report.failure, Some(Failure::SourceDatabase(_))), "{report:?}");
}

/// A connection held by a child process: SQLite's shared lock and the WAL
/// dead-man switch held by another process, as a running outgoing
/// deployment holds them. Ends when dropped.
struct ChildHolder(std::process::Child);

impl Drop for ChildHolder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn hold_in_child(database: &Path) -> ChildHolder {
    // The test executable itself holds the connection, in the ignored helper
    // test below, until it is killed.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "migration::tests::hold_database_until_killed", "--ignored", "--nocapture"])
        .env("MIGRATION_HOLD_DATABASE", database)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut holder = ChildHolder(child);
    let mut stdout = holder.0.stdout.take().unwrap();
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    let until = Instant::now() + Duration::from_secs(30);
    while !String::from_utf8_lossy(&seen).contains("HOLDING") {
        assert!(Instant::now() < until, "the holder started");
        if io::Read::read(&mut stdout, &mut byte).unwrap() == 0 {
            panic!("the holder exited: {}", String::from_utf8_lossy(&seen));
        }
        seen.push(byte[0]);
    }
    holder
}

#[test]
#[ignore = "helper process of hold_in_child"]
fn hold_database_until_killed() {
    let path = std::env::var_os("MIGRATION_HOLD_DATABASE").expect("the database to hold");
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let _: i64 = conn.query_row("SELECT count(*) FROM app_meta", [], |row| row.get(0)).unwrap();
    println!("HOLDING");
    io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

/// Destinations that exist, overlap the source or the projects, or whose
/// work directory is another's, are refused and left as they are.
#[test]
fn conflicting_destinations_are_refused_and_left_unchanged() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    // An existing destination, empty or not, is never merged into.
    for contents in [None, Some("creatorcrate.db")] {
        fs::create_dir(&native.destination).unwrap();
        if let Some(name) = contents {
            fs::write(native.destination.join(name), b"other").unwrap();
        }
        let existing = snapshot(&native.destination);
        let report = native.migrate();
        assert!(matches!(report.failure, Some(Failure::DestinationExists)), "{report:?}");
        assert_eq!(report.progress, Progress::Unchanged);
        assert_eq!(snapshot(&native.destination), existing, "left as it was");
        assert!(!work_of(&native.destination).exists());
        fs::remove_dir_all(&native.destination).unwrap();
    }
    // Overlapping locations.
    for (destination, projects) in [
        (native.site.root.join("nested"), native.site.projects.clone()),
        (native.destination.clone(), native.destination.join("projects")),
        (native.destination.clone(), native.site.root.join("projects")),
    ] {
        let report = run(&native.site.root, &destination, Path::new(DATABASE), &projects);
        assert!(matches!(report.failure, Some(Failure::Location(_))), "{report:?}");
    }
    let report = run(&native.site.root, &native.destination, Path::new("../escape.db"), &native.site.projects);
    assert!(matches!(report.failure, Some(Failure::Location(_))), "{report:?}");
    // Another migration's work directory, or one in progress.
    let work = work_of(&native.destination);
    fs::create_dir(&work).unwrap();
    fs::write(work.join("migration.json"), json!({ "format": "creatorcrate-installation-migration", "source": "/elsewhere" }).to_string()).unwrap();
    let foreign = snapshot(&work);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::WorkUnidentified)), "{report:?}");
    assert_eq!(snapshot(&work), foreign, "never touched");
    fs::remove_dir_all(&work).unwrap();
    fs::create_dir(&work).unwrap();
    let held = InstallationOwnership::acquire(&work).unwrap();
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::WorkContended)), "{report:?}");
    drop(held);
    fs::remove_dir(&work).unwrap();
    native.assert_untouched(&before);
    // Network storage is refused by type, whatever its capabilities.
    for magic in [super::SMB2_MAGIC, super::CIFS_MAGIC, super::NFS_MAGIC] {
        assert!(super::network(magic));
    }
    for magic in [0xEF53_u64, 0x0102_1994, 0x794C_7630, 0x0102_1997, 0x6573_5546] {
        assert!(!super::network(magic), "{magic:x}: decided by its capabilities");
    }
    // The empty work directory a refused attempt took over is not left.
    let report = native.migrate();
    native.assert_migrated(&before, &report);
}

/// An interruption at every stage leaves the source unchanged and no
/// destination, or a complete one; the same command then completes the
/// migration, discarding an incomplete staging or verifying a publication.
#[test]
fn interrupted_migrations_never_publish_a_partial_destination_and_are_retried() {
    for stop in [Stop::AfterRecord, Stop::DuringCopy, Stop::AfterCopy, Stop::BeforePublication, Stop::AfterCommitment] {
        let native = native_site();
        let before = snapshot(&native.site.root);
        hooks::stop_at(stop);
        let report = native.migrate();
        assert!(matches!(report.failure, Some(Failure::Interrupted(at)) if at == stop), "{report:?}");
        assert_eq!((report.progress, report.work), (Progress::Staged, Work::Retained), "{stop:?}");
        assert_eq!(outcome(&native.site.root, &native.destination, &report), ("not-migrated".to_owned(), 1), "{stop:?}");
        assert!(work_of(&native.destination).join("migration.json").exists(), "{stop:?}: the work directory is identified");
        assert_eq!(commitment_of(&native.destination).exists(), stop == Stop::AfterCommitment, "{stop:?}: committed only once examined");
        assert!(!native.destination.exists(), "{stop:?}: nothing is published");
        assert_eq!(snapshot(&native.site.root), before, "{stop:?}: the source is unchanged");
        assert!(Installation::establish(&native.destination, &[]).is_err(), "{stop:?}: nothing to start");

        let report = native.migrate();
        let resumed = if stop == Stop::AfterRecord { Resumed::Fresh } else { Resumed::StagingDiscarded };
        assert_eq!(report.resumed, resumed, "{stop:?} {report:?}");
        native.assert_migrated(&before, &report);
    }
    // Interrupted after publication: the destination is complete; the same
    // command verifies it and removes the work directory.
    let native = native_site();
    let before = snapshot(&native.site.root);
    hooks::stop_at(Stop::AfterPublication);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::Interrupted(Stop::AfterPublication))), "{report:?}");
    assert_eq!(report.progress, Progress::Published);
    assert_eq!(outcome(&native.site.root, &native.destination, &report), ("incomplete".to_owned(), 3));
    assert!(native.destination.is_dir() && work_of(&native.destination).exists() && commitment_of(&native.destination).exists());
    let report = native.migrate();
    assert_eq!(report.resumed, Resumed::PublicationCompleted, "{report:?}");
    native.assert_migrated(&before, &report);
    // A further run finds the published destination and no work directory:
    // refused, nothing changed.
    let published = snapshot(&native.destination);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::DestinationExists)), "{report:?}");
    assert_eq!(snapshot(&native.destination), published);
}

/// A staged copy that differs from its source (changed, missing or extra
/// object, a damaged database page), as a faulty write would leave it, is
/// detected before publication: nothing published, the staging discarded.
#[test]
fn a_staged_copy_that_differs_from_its_source_is_never_published() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    let staged = work_of(&native.destination).join("installation");
    for damage in ["flip", "remove", "add"] {
        let staged = staged.clone();
        hooks::at(Stop::AfterCopy, move || {
            let target = staged.join("previews/projects/7/1/large.webp");
            match damage {
                "flip" => fs::write(&target, b"PREVIEW").unwrap(),
                "remove" => fs::remove_file(&target).unwrap(),
                _ => fs::write(staged.join("previews/extra"), b"x").unwrap(),
            }
        });
        let report = native.migrate();
        assert!(matches!(report.failure, Some(Failure::Corrupted(_))), "{damage}: {report:?}");
        assert_eq!((report.progress, report.work), (Progress::Unchanged, Work::Removed), "{damage}");
        native.assert_untouched(&before);
        assert!(!work_of(&native.destination).exists());
    }
    // The staged database itself.
    let staged_database = staged.join(DATABASE);
    hooks::at(Stop::AfterCopy, move || {
        let mut bytes = fs::read(&staged_database).unwrap();
        bytes[100] ^= 0xff;
        fs::write(&staged_database, bytes).unwrap();
    });
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::Corrupted(_))), "{report:?}");
    native.assert_untouched(&before);
}

/// A source that changes during the copy, as a writer would change it,
/// whether in an object already copied or in one still to be copied: the
/// copy is not consistent and is never published.
#[test]
fn a_source_changed_during_the_copy_is_never_published() {
    let native = native_site();
    // `assets/a.bin` is the first file copied; the log is copied later.
    for (changed, name) in [("already copied", "assets/a.bin"), ("still to copy", "creatorcrate.db-wal")] {
        let path = native.site.root.join(name);
        let restore = fs::read(&path).unwrap();
        let target = path.clone();
        hooks::at(Stop::DuringCopy, move || {
            let mut file = fs::OpenOptions::new().append(true).open(&target).unwrap();
            file.write_all(&[0u8; 32]).unwrap();
        });
        let report = native.migrate();
        assert!(matches!(&report.failure, Some(Failure::SourceChanged(at)) if at == name), "{changed}: {report:?}");
        assert_eq!((report.progress, report.work), (Progress::Unchanged, Work::Removed), "{changed}");
        assert!(!native.destination.exists() && !work_of(&native.destination).exists(), "{changed}");
        fs::write(&path, restore).unwrap();
    }
    let before = snapshot(&native.site.root);
    let report = native.migrate();
    native.assert_migrated(&before, &report);
}

/// A destination that appears before publication, even an empty directory,
/// is never replaced: the publication is refused, the staging discarded.
#[test]
fn a_destination_appearing_before_publication_is_never_replaced() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    let destination = native.destination.clone();
    hooks::at(Stop::BeforePublication, move || fs::create_dir(&destination).unwrap());
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::Publication(errno)) if errno == rustix::io::Errno::EXIST), "{report:?}");
    assert_eq!((report.progress, report.work), (Progress::Unchanged, Work::Removed));
    assert_eq!(fs::read_dir(&native.destination).unwrap().count(), 0, "left empty, as it appeared");
    assert!(!work_of(&native.destination).exists(), "the staging is discarded");
    assert_eq!(snapshot(&native.site.root), before);
}

/// The operator command: confirmations, configuration and the one report
/// line, which names identities and dispositions and never credential
/// material.
#[test]
fn the_operator_command_reports_one_nonsecret_line() {
    let native = native_site();
    let destination = native.destination.clone();
    let projects = native.site.projects.clone();
    let environment = move |database: PathBuf| {
        let (destination, projects) = (destination.clone(), projects.clone());
        move |name: &str| -> Option<OsString> {
            match name {
                "APP_DATA_ROOT" => Some(destination.clone().into_os_string()),
                "DATABASE_PATH" => Some(database.clone().into_os_string()),
                "PROJECTS_ROOT" => Some(projects.clone().into_os_string()),
                _ => None,
            }
        }
    };
    let confirmations: Vec<OsString> = CONFIRMATIONS.iter().map(OsString::from).collect();
    let invoke = |named: &Path, database: PathBuf, confirmations: [&OsString; 3]| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let variable = environment(database);
        let code = crate::installation_migration(&native.site.root, named, confirmations, &variable, &mut out, &mut err).unwrap();
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    let all = [&confirmations[0], &confirmations[1], &confirmations[2]];
    let before = snapshot(&native.site.root);
    let wrong = OsString::from("--restart-allowed");
    for (named, database, confirmations) in [
        (native.destination.clone(), native.destination.join(DATABASE), [&confirmations[0], &confirmations[0], &confirmations[2]]),
        (native.destination.clone(), native.destination.join(DATABASE), [&confirmations[0], &wrong, &confirmations[2]]),
        (native.site.root.clone(), native.destination.join(DATABASE), all),
        (native.destination.clone(), PathBuf::from("/elsewhere/creatorcrate.db"), all),
    ] {
        let (code, out, err) = invoke(&named, database, confirmations);
        assert_eq!((code, out.as_str()), (2, ""), "{err}");
        native.assert_untouched(&before);
    }
    // The command configures the temporary directory as the deployment does;
    // this test's installations lie inside it, which every installation
    // command refuses: one line, exit 1, nothing owned or changed. (The
    // command's success is qualified with the worker in Docker.)
    let (code, out, err) = invoke(&native.destination, native.destination.join(DATABASE), all);
    assert_eq!(code, 1, "{out}{err}");
    let line: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!((line["outcome"].as_str(), line["refusal"].as_str()), (Some("not-migrated"), Some("source-ownership")), "{out}");
    assert!(line["reason"].as_str().unwrap().contains("Temporary"), "{out}");
    native.assert_untouched(&before);

    // The report line of a completed migration.
    let report = native.migrate();
    native.assert_migrated(&before, &report);
    let (out, code) = crate::migration_report(&native.site.root, &native.destination, &report);
    assert_eq!(code, 0, "{out}");
    let line: serde_json::Value = serde_json::from_str(&out).unwrap();
    let Standing::Established { installation, store } = standing(&native.destination) else { panic!("established") };
    assert_eq!(line["outcome"], "migrated");
    assert_eq!(line["source_standing"], "established");
    assert_eq!((line["installation"].as_str(), line["store"].as_str()), (Some(installation.hex().as_str()), Some(store.hex().as_str())));
    assert_eq!(line["application_database_identity"], native.identity.hex().as_str());
    assert_eq!((line["progress"].as_str(), line["work_directory"].as_str()), (Some("completed"), Some("removed")));
    assert_eq!((line["source_copy"].as_str(), line["source_ownership"].as_str()), (Some("unchanged-throughout"), Some("released")));
    assert_eq!((line["destination_ownership"].as_str(), line["source_settlement_failure"].is_null()), (Some("released"), true));
    assert!(line["destination_settlement_failure"].is_null() && line["reason"].is_null() && line["refusal"].is_null(), "{out}");
    assert_eq!(line["inventory"]["files"], report.totals.files);
    let authority = authority(&native.destination);
    for secret in [PEPPER, SECRET, OLD_PASSWORD, authority.2.unwrap().as_str()] {
        assert!(!out.contains(secret), "no credential material reported");
    }
    // Again: the destination exists, refused (1), nothing changed.
    let published = snapshot(&native.destination);
    let report = native.migrate();
    let (out, code) = crate::migration_report(&native.site.root, &native.destination, &report);
    let line: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((code, line["outcome"].as_str(), line["refusal"].as_str()), (1, Some("not-migrated"), Some("destination-exists")));
    assert_eq!(snapshot(&native.destination), published);
}

/// An existing destination is this migration's publication only through
/// its durable commitment. After an interruption before any staging, beside
/// a work directory without a record, or after a discard interrupted once
/// its staging was gone, a destination that appears, even an exact copy of
/// the source with its identities, is refused (1) and left as it is with
/// everything beside it, nothing written; once it is gone, the same command
/// completes the migration.
#[test]
fn an_uncommitted_destination_is_never_adopted() {
    for case in ["after-record", "record-less", "interrupted-discard"] {
        let native = native_site();
        let before = snapshot(&native.site.root);
        let work = work_of(&native.destination);
        match case {
            "after-record" => {
                hooks::stop_at(Stop::AfterRecord);
                let report = native.migrate();
                assert!(matches!(report.failure, Some(Failure::Interrupted(Stop::AfterRecord))), "{report:?}");
            }
            "record-less" => fs::create_dir(&work).unwrap(),
            _ => {
                let staged = work.join("installation");
                hooks::at(Stop::AfterCopy, move || fs::write(staged.join("assets/a.bin"), b"ASSEX").unwrap());
                hooks::stop_at(Stop::DuringDiscard);
                let report = native.migrate();
                assert!(matches!(report.failure, Some(Failure::Corrupted(_))), "{report:?}");
                assert_eq!(report.work, Work::Retained, "{report:?}");
                assert!(!work.join("installation").exists() && work.join("migration.json").exists(), "interrupted after the staging's removal");
            }
        }
        copy_tree(&native.site.root, &native.destination);
        let existing = beside(&native.destination);
        let report = native.migrate();
        assert!(matches!(report.failure, Some(Failure::DestinationUncommitted)), "{case}: {report:?}");
        assert_eq!((report.progress, report.resumed), (Progress::Unchanged, Resumed::Fresh), "{case}");
        assert_eq!(outcome(&native.site.root, &native.destination, &report), ("not-migrated".to_owned(), 1), "{case}");
        assert_eq!(beside(&native.destination), existing, "{case}: nothing adopted, written or removed");
        assert!(!commitment_of(&native.destination).exists(), "{case}: no publication evidence manufactured");
        assert_eq!(snapshot(&native.site.root), before, "{case}");
        assert!(!contended(&native.destination) && !contended(&native.site.root), "{case}");

        fs::remove_dir_all(&native.destination).unwrap();
        let report = native.migrate();
        native.assert_migrated(&before, &report);
    }
}

/// A committed publication interrupted at each later boundary is verified
/// against its commitment and completed by the same command: committed but
/// not published (the staging is discarded and the migration repeated),
/// published, and during its cleanup (the work directory already removed,
/// the commitment not).
#[test]
fn a_committed_publication_is_completed_after_every_later_interruption() {
    for stop in [Stop::AfterCommitment, Stop::AfterPublication, Stop::DuringCleanup] {
        let native = native_site();
        let before = snapshot(&native.site.root);
        hooks::stop_at(stop);
        let report = native.migrate();
        assert!(matches!(report.failure, Some(Failure::Interrupted(at)) if at == stop), "{report:?}");
        let published = stop != Stop::AfterCommitment;
        assert!(commitment_of(&native.destination).exists(), "{stop:?}");
        assert_eq!(native.destination.exists(), published, "{stop:?}");
        assert_eq!(work_of(&native.destination).exists(), stop != Stop::DuringCleanup, "{stop:?}");
        assert_eq!(outcome(&native.site.root, &native.destination, &report).1, if published { 3 } else { 1 }, "{stop:?}");

        let report = native.migrate();
        let resumed = if published { Resumed::PublicationCompleted } else { Resumed::StagingDiscarded };
        assert_eq!(report.resumed, resumed, "{stop:?} {report:?}");
        assert!(report.source_unchanged, "{stop:?}: the source is the content committed");
        if stop == Stop::DuringCleanup {
            assert_eq!(report.work, Work::None, "{report:?}");
            native.assert_completed(&before, &report);
        } else {
            native.assert_migrated(&before, &report);
        }
    }
    // An outgoing installation's committed publication, whose standing has no
    // identities, is completed by its content alone.
    let outgoing = outgoing_site();
    hooks::stop_at(Stop::AfterPublication);
    let _ = outgoing.migrate();
    let report = outgoing.migrate();
    assert!(report.failure.is_none() && report.progress == Progress::Completed, "{report:?}");
    assert_eq!((report.resumed, report.database), (Resumed::PublicationCompleted, Some(DatabaseStanding::Absent)));
    assert_eq!(logical(&outgoing.destination.join(outgoing.relative)), outgoing.expected);
    assert!(!commitment_of(&outgoing.destination).exists() && !work_of(&outgoing.destination).exists());
}

/// A destination changed after its publication, or replaced, is never
/// recognized: identities that still match authorize nothing. The refusal
/// (3) changes nothing (the destination, the work directory and the
/// commitment are kept for the operator's disposition) and opens nothing
/// through SQLite.
#[test]
fn a_destination_changed_after_publication_is_refused_unchanged() {
    for (change, stop) in [
        ("file", Stop::AfterPublication),
        ("mode", Stop::AfterPublication),
        ("database", Stop::AfterPublication),
        ("extra", Stop::DuringCleanup),
        ("replaced", Stop::DuringCleanup),
    ] {
        let native = native_site();
        let before = snapshot(&native.site.root);
        hooks::stop_at(stop);
        let _ = native.migrate();
        let destination = native.destination.clone();
        let _other;
        match change {
            "file" => fs::write(destination.join("previews/projects/7/1/large.webp"), b"PREVIEW").unwrap(),
            "mode" => fs::set_permissions(destination.join("assets/a.bin"), fs::Permissions::from_mode(0o640)).unwrap(),
            "database" => {
                // Changed as a started deployment would change it, its
                // identities kept and its log consolidated at closure.
                let conn = Connection::open(destination.join(DATABASE)).unwrap();
                conn.execute("UPDATE processing_recovery_evidence SET lifecycle = 'released'", []).unwrap();
                drop(conn);
                assert!(!wal(&destination.join(DATABASE)).exists());
            }
            "extra" => fs::write(destination.join("assets/b.bin"), b"b").unwrap(),
            _ => {
                let other = native_site();
                fs::remove_dir_all(&destination).unwrap();
                copy_tree(&other.site.root, &destination);
                fs::remove_file(wal(&destination.join(DATABASE))).unwrap();
                _other = other;
            }
        }
        if change != "replaced" {
            let Standing::Established { .. } = standing(&destination) else { panic!("{change}: still established") };
            assert_eq!(standing(&destination), standing(&native.site.root), "{change}: the same identities");
        }
        let existing = beside(&destination);
        let report = native.migrate();
        assert!(matches!(report.failure, Some(Failure::Verification(_))), "{change}: {report:?}");
        assert_eq!((report.progress, report.resumed), (Progress::Published, Resumed::PublicationCompleted), "{change}");
        assert_eq!(outcome(&native.site.root, &destination, &report), ("incomplete".to_owned(), 3), "{change}");
        assert_eq!(beside(&destination), existing, "{change}: refused unchanged");
        assert_eq!(report.destination, Custody::Released, "{change}: examined only under its ownership");
        assert!(!contended(&destination) && !contended(&native.site.root), "{change}");
        assert_eq!(snapshot(&native.site.root), before, "{change}");
    }
    // An outgoing installation: changed content, and an exact copy of its
    // source in place of the publication (the same standing, but not the
    // consolidated content committed).
    for change in ["file", "source-copy"] {
        let outgoing = outgoing_site();
        hooks::stop_at(Stop::AfterPublication);
        let _ = outgoing.migrate();
        match change {
            "file" => fs::write(outgoing.destination.join("assets/a.bin"), b"ASSEX").unwrap(),
            _ => {
                fs::remove_dir_all(&outgoing.destination).unwrap();
                copy_tree(&outgoing.root, &outgoing.destination);
                fs::remove_file(wal(&outgoing.destination.join(outgoing.relative))).unwrap();
            }
        }
        let existing = beside(&outgoing.destination);
        let report = outgoing.migrate();
        assert!(matches!(report.failure, Some(Failure::Verification(_))), "{change}: {report:?}");
        assert_eq!(outcome(&outgoing.root, &outgoing.destination, &report).1, 3, "{change}");
        assert_eq!(beside(&outgoing.destination), existing, "{change}: refused unchanged");
    }
}

/// After the publication, a source that changed is no longer the input the
/// commitment records: the completion is refused (3), nothing changed.
#[test]
fn a_source_changed_after_the_commitment_is_never_treated_as_its_input() {
    let native = native_site();
    hooks::stop_at(Stop::AfterPublication);
    let _ = native.migrate();
    fs::write(native.site.root.join("assets/a.bin"), b"ASSEX").unwrap();
    let existing = beside(&native.destination);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::SourceDiverged)), "{report:?}");
    assert_eq!(outcome(&native.site.root, &native.destination, &report), ("incomplete".to_owned(), 3));
    assert_eq!(beside(&native.destination), existing);
}

/// A write-ahead log, its shared-memory index or a rollback journal beside
/// the published database is another use of it: refused before anything
/// opens the database (no immutable reading past it), nothing created,
/// changed or removed; once it is gone the same command completes.
#[test]
fn a_published_database_with_a_log_or_journal_is_refused_without_opening_it() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    hooks::stop_at(Stop::AfterPublication);
    let _ = native.migrate();
    let database = native.destination.join(DATABASE);
    for (suffix, what) in [("-wal", "write-ahead log"), ("-shm", "shared-memory index"), ("-journal", "rollback journal")] {
        let companion = PathBuf::from(format!("{}{suffix}", database.display()));
        // The source's log holds frames a reading would apply.
        let contents = if suffix == "-wal" { fs::read(wal(&native.site.root.join(DATABASE))).unwrap() } else { vec![0u8; 32 * 1024] };
        fs::write(&companion, contents).unwrap();
        let existing = beside(&native.destination);
        let report = native.migrate();
        assert!(matches!(&report.failure, Some(Failure::Verification(detail)) if detail.contains(what)), "{suffix}: {report:?}");
        assert_eq!(outcome(&native.site.root, &native.destination, &report).1, 3, "{suffix}");
        assert_eq!(beside(&native.destination), existing, "{suffix}: nothing opened, created or removed");
        fs::remove_file(&companion).unwrap();
    }
    let report = native.migrate();
    native.assert_migrated(&before, &report);
}

/// A published destination owned by another holder is neither examined nor
/// completed (3, retryable); once released, the same command completes it.
#[test]
fn a_published_destination_owned_by_another_holder_is_not_examined() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    hooks::stop_at(Stop::AfterPublication);
    let _ = native.migrate();
    let held = InstallationOwnership::acquire(&native.destination).unwrap();
    let existing = beside(&native.destination);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::DestinationOwnership(AuthError::Ownership(OwnershipError::Contended)))), "{report:?}");
    assert_eq!(report.destination, Custody::NotAcquired);
    let (line, code) = crate::migration_report(&native.site.root, &native.destination, &report);
    let line: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!((code, line["outcome"].as_str(), line["destination_ownership"].as_str()), (3, Some("incomplete"), Some("not-acquired")));
    assert!(line["next"].as_str().unwrap().starts_with("run the same command again"), "{line}");
    assert_eq!(beside(&native.destination), existing, "nothing examined or changed");
    drop(held);
    let report = native.migrate();
    native.assert_migrated(&before, &report);
}

/// A failed synchronization after the publication's rename is reported as
/// uncertain (3); the same command then establishes its durability,
/// verifies and completes it. A failed synchronization of the commitment's
/// removal is reported incomplete (3), never migrated.
#[test]
fn an_uncertain_publication_is_reported_and_completed_by_the_same_command() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    hooks::fail(Fault::Publication);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::PublicationUncertain(rustix::io::Errno::IO))), "{report:?}");
    assert_eq!((report.progress, report.work), (Progress::Published, Work::Retained));
    let (line, code) = crate::migration_report(&native.site.root, &native.destination, &report);
    let line: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!((code, line["outcome"].as_str(), line["refusal"].as_str()), (3, Some("uncertain"), Some("publication-uncertain")));
    assert!(line["next"].as_str().unwrap().starts_with("run the same command again"), "{line}");
    assert!(native.destination.is_dir() && commitment_of(&native.destination).exists() && work_of(&native.destination).exists());
    let report = native.migrate();
    assert_eq!(report.resumed, Resumed::PublicationCompleted, "{report:?}");
    native.assert_migrated(&before, &report);

    let native = native_site();
    hooks::fail(Fault::Completion);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::Cleanup(rustix::io::Errno::IO))), "{report:?}");
    assert_eq!(report.progress, Progress::Published);
    assert_eq!(outcome(&native.site.root, &native.destination, &report), ("incomplete".to_owned(), 3));
}

/// A custody that does not settle is reported beside the operation's own
/// outcome, never in its place and never as a completed migration: the
/// existing installation's after a completion (3, unsettled), after a
/// publication's interruption (3, its failure kept) and before publication
/// (1, its failure kept); the published installation's (3). Each owner is
/// kept, still owning its installation, as an unsettled owner is.
#[test]
fn unsettled_custody_is_reported_beside_the_outcome_and_never_as_success() {
    let line_of = |source: &Path, destination: &Path, report: &Report| {
        let (line, code) = crate::migration_report(source, destination, report);
        (serde_json::from_str::<serde_json::Value>(&line).unwrap(), code)
    };
    let unsettled = Custody::Retained(AuthError::ProbeCustody(rustix::io::Errno::BUSY));

    // Completed; the existing installation's custody unsettled.
    let native = native_site();
    hooks::fail_release(Party::Source);
    let report = native.migrate();
    assert!(report.failure.is_none() && report.progress == Progress::Completed, "{report:?}");
    assert_eq!((&report.source, &report.destination), (&unsettled, &Custody::Released));
    assert!(contended(&native.site.root), "kept with its custody");
    let (line, code) = line_of(&native.site.root, &native.destination, &report);
    assert_eq!((code, line["outcome"].as_str(), line["source_ownership"].as_str()), (3, Some("unsettled"), Some("retained")), "{line}");
    assert!(line["source_settlement_failure"].is_string() && line["reason"].as_str().unwrap().contains("custody was not settled"), "{line}");
    let next = line["next"].as_str().unwrap();
    assert!(next.starts_with("the destination is published and verified") && next.contains("do not run this command again"), "{line}");
    assert!(next.contains("independent recovery export") && next.contains("when activation is authorized"), "{line}");
    assert!(next.contains("never start the existing installation again") && !next.contains("--convert-installation"), "{line}");
    // The same completion of an installation awaiting conversion keeps the
    // conversion prerequisite before anything is started.
    let awaiting = Report {
        kind: Some(Kind::Unconverted),
        progress: Progress::Completed,
        source: Custody::Retained(AuthError::ProbeCustody(rustix::io::Errno::BUSY)),
        ..Report::default()
    };
    let (line, code) = line_of(&native.site.root, &native.destination, &awaiting);
    assert_eq!((code, line["outcome"].as_str()), (3, Some("unsettled")), "{line}");
    assert!(line["next"].as_str().unwrap().contains("convert the migrated installation with --convert-installation, then"), "{line}");
    for kept in hooks::retained() {
        assert!(kept.release().is_ok());
    }
    assert!(!contended(&native.site.root));

    // Published and interrupted; the existing installation's custody
    // unsettled: the interruption stays the reason.
    let native = native_site();
    let before = snapshot(&native.site.root);
    hooks::stop_at(Stop::AfterPublication);
    hooks::fail_release(Party::Source);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::Interrupted(Stop::AfterPublication))), "{report:?}");
    assert_eq!(report.source, unsettled);
    let (line, code) = line_of(&native.site.root, &native.destination, &report);
    assert_eq!((code, line["outcome"].as_str(), line["refusal"].as_str()), (3, Some("incomplete"), Some("interrupted")), "{line}");
    assert!(line["reason"].as_str().unwrap().contains("simulated interruption") && line["source_settlement_failure"].is_string(), "{line}");
    // The unverified destination keeps the incomplete guidance; nothing
    // recommends starting it.
    let next = line["next"].as_str().unwrap();
    assert!(next.contains("start neither installation") && !next.contains("published and verified") && !next.contains("start it"), "{line}");
    // A retryable failure after publication beside the same unsettled custody
    // keeps its own retry guidance.
    let uncertain = Report {
        failure: Some(Failure::PublicationUncertain(rustix::io::Errno::IO)),
        progress: Progress::Published,
        source: Custody::Retained(AuthError::ProbeCustody(rustix::io::Errno::BUSY)),
        ..Report::default()
    };
    let (uncertain_line, uncertain_code) = line_of(&native.site.root, &native.destination, &uncertain);
    assert_eq!((uncertain_code, uncertain_line["outcome"].as_str()), (3, Some("uncertain")), "{uncertain_line}");
    let next = uncertain_line["next"].as_str().unwrap();
    assert!(next.starts_with("run the same command again") && next.contains("start neither installation"), "{uncertain_line}");
    for kept in hooks::retained() {
        assert!(kept.release().is_ok());
    }
    let report = native.migrate();
    native.assert_migrated(&before, &report);

    // Before publication: not migrated, its failure kept.
    let native = native_site();
    let before = snapshot(&native.site.root);
    let staged = work_of(&native.destination).join("installation");
    hooks::at(Stop::AfterCopy, move || fs::write(staged.join("assets/a.bin"), b"ASSEX").unwrap());
    hooks::fail_release(Party::Source);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::Corrupted(_))), "{report:?}");
    assert_eq!(report.source, unsettled);
    let (line, code) = line_of(&native.site.root, &native.destination, &report);
    assert_eq!((code, line["outcome"].as_str(), line["source_ownership"].as_str()), (1, Some("not-migrated"), Some("retained")), "{line}");
    assert!(line["reason"].as_str().unwrap().contains("staged copy") && line["source_settlement_failure"].is_string(), "{line}");
    for kept in hooks::retained() {
        assert!(kept.release().is_ok());
    }
    native.assert_untouched(&before);

    // The published installation's custody unsettled after its completion.
    let native = native_site();
    hooks::fail_release(Party::Destination);
    let report = native.migrate();
    assert!(matches!(report.failure, Some(Failure::DestinationCustody(_))), "{report:?}");
    assert_eq!((report.progress, &report.destination, &report.source), (Progress::Completed, &unsettled, &Custody::Released));
    assert!(contended(&native.destination), "kept with its custody");
    let (line, code) = line_of(&native.site.root, &native.destination, &report);
    assert_eq!((code, line["outcome"].as_str(), line["destination_ownership"].as_str()), (3, Some("incomplete"), Some("retained")), "{line}");
    assert!(line["next"].as_str().unwrap().contains("start neither installation"), "{line}");
    for kept in hooks::retained() {
        assert!(kept.release().is_ok());
    }
    assert!(!contended(&native.destination));
}

/// A projects root reached through an alias (a symbolic link to, or into,
/// an installation root or the destination's containing directory, existing
/// or not below it) is compared as the filesystem resolves it, and refused;
/// an ordinary projects root reached through an alias stays valid.
#[test]
fn a_projects_root_resolving_into_an_installation_is_refused() {
    let native = native_site();
    let before = snapshot(&native.site.root);
    let aliases = Scratch::new();
    let into_source = aliases.path.join("source");
    let into_volume = aliases.path.join("volume");
    std::os::unix::fs::symlink(&native.site.root, &into_source).unwrap();
    std::os::unix::fs::symlink(native.destination.parent().unwrap(), &into_volume).unwrap();
    for projects in [into_source.clone(), into_source.join("assets"), into_source.join("missing/projects"), into_volume.join("app/projects"), into_volume.clone()] {
        let report = run(&native.site.root, &native.destination, Path::new(DATABASE), &projects);
        assert!(matches!(&report.failure, Some(Failure::Location(detail)) if detail.contains("projects root")), "{}: {report:?}", projects.display());
        native.assert_untouched(&before);
    }
    let into_projects = aliases.path.join("projects");
    std::os::unix::fs::symlink(&native.site.projects, &into_projects).unwrap();
    let report = run(&native.site.root, &native.destination, Path::new(DATABASE), &into_projects);
    native.assert_migrated(&before, &report);
}

/// The space preflight counts every byte, an allocation block per object,
/// the objects the examination creates and the growth of consolidating the
/// database's log (the log's size and its shared-memory index).
#[test]
fn the_space_preflight_counts_the_log_consolidation_and_every_object() {
    let entry = |path: &str, directory: bool, size: u64| super::Entry {
        path: PathBuf::from(path),
        directory,
        mode: 0o600,
        size,
        dev: 0,
        ino: 0,
        mtime: (0, 0),
        ctime: (0, 0),
    };
    let inventory =
        [entry("", true, 0), entry(DATABASE, false, 8192), entry("creatorcrate.db-wal", false, 640 * 1024), entry("assets", true, 0), entry("assets/a.bin", false, 5)];
    let needed = super::needed(&inventory, Path::new(DATABASE));
    let objects = 5 + super::CREATED_OBJECTS;
    assert_eq!(needed.objects, objects);
    assert_eq!(needed.bytes, (8192 + 640 * 1024 + 5) + objects * 4096 + (640 * 1024 + 10 * 1024 + 32 * 1024));
    let without_log = super::needed(&inventory[..2], Path::new(DATABASE));
    assert_eq!(without_log.bytes, 8192 + (2 + super::CREATED_OBJECTS) * 4096 + 32 * 1024);
}

/// One connected composition over the migrated installation: its exit
/// status and diagnostics.
fn serve(root: &Path, database: &Path, projects: &Path) -> (u8, String) {
    use crate::Ends;
    use crate::authentication::service::Settings;
    use crate::connected::{Client, Configuration, Generation};
    let _turn = crate::lifecycle::exclusive();
    crate::connected::reset_stop();
    let codec = std::env::current_exe().unwrap();
    let configuration = Configuration {
        installation: root,
        database,
        generation: Generation::Expected(GENERATION),
        projects,
        managed: Vec::new(),
        codec: (&codec, &codec),
        settings: Settings::default(),
        backup_retention: 10,
        debug_logs: false,
        scan_interval: None,
        prepared: None,
        legacy_adoption: crate::recovery::legacy::adoption::LegacyAdoption::Dormant,
    };
    let (reader, mut writer) = io::pipe().unwrap();
    let payload = serde_json::to_vec(&json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "recovery", "correlated", "authentication"] })).unwrap();
    writer.write_all(&(payload.len() as u32).to_be_bytes()).unwrap();
    writer.write_all(&payload).unwrap();
    std::thread::scope(|scope| {
        let served = scope.spawn(move || {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut input = reader;
            let client = Client::Ends(Ends { input: &mut input, out: &mut out, stdio: false });
            let code = crate::connected::serve(configuration, program(), client, &mut err);
            (code, String::from_utf8_lossy(&err).into_owned())
        });
        let until = Instant::now() + Duration::from_secs(60);
        while crate::lifecycle::serve(|_, _| ()).is_none() && !served.is_finished() {
            assert!(Instant::now() < until, "authentication installed");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(writer);
        served.join().unwrap()
    })
}

/// Docker qualification helpers: run only explicitly, with their paths in
/// the environment, as the runtime user against disposable storage.
#[test]
#[ignore = "Docker qualification: prepares an unconverted installation at MIGRATION_FIXTURE_ROOT"]
fn docker_prepare_unconverted_installation() {
    let target = PathBuf::from(std::env::var_os("MIGRATION_FIXTURE_ROOT").expect("MIGRATION_FIXTURE_ROOT"));
    let (_fixture, root) = crate::authentication::conversion::tests::unconverted();
    let relative = Path::new("data/app/creatorcrate.db");
    let conn = Connection::open(root.join(relative)).unwrap();
    conn.execute_batch(RECOVERY_DDL).unwrap();
    drop(conn);
    application_files(&root);
    copy_tree(&root, &target);
    println!("PREPARED unconverted {}", logical(&target.join(relative)).len());
    print_digest(&target);
}

#[test]
#[ignore = "Docker qualification: prepares an established installation at MIGRATION_FIXTURE_ROOT"]
fn docker_prepare_established_installation() {
    let target = PathBuf::from(std::env::var_os("MIGRATION_FIXTURE_ROOT").expect("MIGRATION_FIXTURE_ROOT"));
    let native = native_site();
    copy_tree(&native.site.root, &target);
    // The export stays outside the installation, as the operator keeps it.
    let media = PathBuf::from(std::env::var_os("MIGRATION_FIXTURE_MEDIA").expect("MIGRATION_FIXTURE_MEDIA"));
    for name in ["a.export", "a.key"] {
        fs::copy(native.site.out.join(name), media.join(name)).unwrap();
        fs::set_permissions(media.join(name), fs::Permissions::from_mode(0o600)).unwrap();
    }
    println!("PREPARED established identity {}", native.identity.hex().as_str());
    print_digest(&target);
}

/// Verifies a destination the operator command migrated in Docker against
/// its source (MIGRATION_SOURCE, MIGRATION_DESTINATION, MIGRATION_DATABASE).
#[test]
#[ignore = "Docker qualification: verifies MIGRATION_DESTINATION against MIGRATION_SOURCE"]
fn docker_verify_migrated_installation() {
    let source = PathBuf::from(std::env::var_os("MIGRATION_SOURCE").expect("MIGRATION_SOURCE"));
    let destination = PathBuf::from(std::env::var_os("MIGRATION_DESTINATION").expect("MIGRATION_DESTINATION"));
    let database = PathBuf::from(std::env::var_os("MIGRATION_DATABASE").expect("MIGRATION_DATABASE"));
    let (a, b) = (snapshot(&source), snapshot(&destination));
    assert_eq!(portable(&b, &database), portable(&a, &database), "every object but the database, exactly");
    assert_eq!(logical(&destination.join(&database)), logical(&source.join(&database)), "the database's contents");
    assert_eq!(standing(&destination), standing(&source));
    if let Some(media) = std::env::var_os("MIGRATION_FIXTURE_MEDIA") {
        let media = PathBuf::from(media);
        let installation = own(&destination);
        let examination = reconstruction::examine(&installation, &media.join("a.export"), &media.join("a.key"));
        assert!(installation.release().is_ok());
        assert_eq!(examination.failure, Some(reconstruction::Failure::Healthy));
        assert!(examination.verified);
        println!("VERIFIED export recovers the migrated pepper");
    }
    println!("VERIFIED {} objects; standing {:?}", b.len(), standing(&destination));
}

/// Interrupts a migration of MIGRATION_SOURCE to MIGRATION_DESTINATION
/// (MIGRATION_DATABASE, MIGRATION_PROJECTS) at MIGRATION_STOP, as a crash
/// would, for the worker command to find.
#[test]
#[ignore = "Docker qualification: interrupts a migration at MIGRATION_STOP"]
fn docker_interrupt_migration() {
    let variable = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let stop = match std::env::var("MIGRATION_STOP").expect("MIGRATION_STOP").as_str() {
        "after-record" => Stop::AfterRecord,
        "after-publication" => Stop::AfterPublication,
        other => panic!("unknown stop {other}"),
    };
    hooks::stop_at(stop);
    let destination = variable("MIGRATION_DESTINATION");
    let report = run(&variable("MIGRATION_SOURCE"), &destination, &variable("MIGRATION_DATABASE"), &variable("MIGRATION_PROJECTS"));
    assert!(matches!(report.failure, Some(Failure::Interrupted(at)) if at == stop), "{report:?}");
    println!(
        "INTERRUPTED {stop:?} progress {} destination {} work {} commitment {}",
        report.progress.name(),
        destination.exists(),
        work_of(&destination).exists(),
        commitment_of(&destination).exists()
    );
}

fn copy_tree(from: &Path, to: &Path) {
    let meta = fs::symlink_metadata(from).unwrap();
    if meta.is_dir() {
        if !to.exists() {
            fs::create_dir(to).unwrap();
        }
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            copy_tree(&entry.path(), &to.join(entry.file_name()));
        }
    } else {
        fs::copy(from, to).unwrap();
    }
    fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o7777)).unwrap();
}

fn print_digest(root: &Path) {
    use sha2::{Digest as _, Sha256};
    let mut hasher = Sha256::new();
    for entry in snapshot(root) {
        hasher.update(entry.0.as_bytes());
        hasher.update(entry.2.to_le_bytes());
        hasher.update(&entry.8);
    }
    let digest: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    println!("TREE {} objects digest {digest}", snapshot(root).len());
}
