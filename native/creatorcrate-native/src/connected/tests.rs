//! Focused tests of the connected composition itself (`connected::serve`,
//! the function the `--serve` entrypoint runs): installation ownership
//! before examination and mutation, authority establishment (an interrupted
//! conversion rolled forward, a fresh installation initialized directly and
//! an interrupted initialization completed, other unestablished
//! installations refused unchanged), the startup examination and the installation-specific ledger,
//! readiness and the refusal of premature operation, competing authority,
//! retirement during partial establishment, ordinary failure settlement and
//! checked, confirmed release, the release and its confirmation governed by
//! the one retirement deadline on every path. The covered frontend runs as a real child
//! process (a shell script): its inherited ownership, its descriptors and
//! group, its exit ending the session, the killing of what remains of its
//! group at the drain, and a surviving holder outside its group that keeps
//! the installation owned. Credential computations run in real child
//! processes.

use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::json;

use super::{Client, Configuration, FrontendProgram, Generation, hook, reset_stop, serve};
use crate::Ends;
use crate::authentication::allocation::{self, Allocation};
use crate::authentication::conversion::stop::Stop;
use crate::authentication::service::Settings;
use crate::authentication::service_tests::{Harness, heavy_hash, program, settle};
use crate::authentication::{Installation, Origin, Standing};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};
use crate::jobs::resources::Resource;
use crate::jobs::{self, Limits};
use crate::lifecycle;
use crate::persistence::tests::{GENERATION, database};
use crate::recovery::legacy::adoption::LegacyAdoption;

const SCHEMA: &str = include_str!("../../schema/effects.sql");

/// The process root's turn, with the stop state of an earlier composition
/// cleared.
fn turn() -> MutexGuard<'static, ()> {
    let turn = lifecycle::exclusive();
    reset_stop();
    turn
}

/// An installation root with an application database and a projects root
/// beside it.
struct Site {
    harness: Option<Harness>,
    root: PathBuf,
    scratch: Scratch,
    database: PathBuf,
    projects: PathBuf,
    codec: PathBuf,
}

impl Site {
    fn over(harness: Harness) -> Site {
        let root = harness.root().to_owned();
        Site::with(Some(harness), root)
    }

    fn with(harness: Option<Harness>, root: PathBuf) -> Site {
        let scratch = Scratch::new();
        let database = database(&scratch, "app.db", Some(SCHEMA));
        let projects = scratch.subdir("projects");
        // The codec is never run here; any absolute regular file names it.
        let codec = std::env::current_exe().unwrap();
        Site { harness, root, scratch, database, projects, codec }
    }

    fn configuration(&self, generation: &'static str) -> Configuration<'_> {
        Configuration {
            installation: &self.root,
            database: &self.database,
            generation: Generation::Expected(generation),
            projects: &self.projects,
            managed: Vec::new(),
            codec: (&self.codec, &self.codec),
            settings: Settings::default(),
            backup_retention: 10,
            debug_logs: false,
            scan_interval: None,
            prepared: None,
            legacy_adoption: LegacyAdoption::Dormant,
        }
    }

    /// One composition over `input` for `generation`: its exit status, its
    /// protocol output and its diagnostics.
    fn run_for(&self, generation: &'static str, mut input: impl Read) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let client = Client::Ends(Ends { input: &mut input, out: &mut out, stdio: false });
        let code = serve(self.configuration(generation), program(), client, &mut err);
        (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
    }

    fn run(&self, input: impl Read) -> (u8, String, String) {
        self.run_for(GENERATION, input)
    }

    /// One composition whose frontend is the shell `script`: its exit
    /// status and its diagnostics.
    fn run_frontend(&self, script: &str) -> (u8, String) {
        self.run_frontend_with(Path::new("/bin/sh"), script)
    }

    /// [`Site::run_frontend`] with the frontend's program `node`.
    fn run_frontend_with(&self, node: &Path, script: &str) -> (u8, String) {
        // As the deployment is: orphaned members of the frontend's group
        // become this process's children, which the composition reaps.
        // SAFETY: prctl with integer arguments only.
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1 as libc::c_ulong) }, 0);
        let path = self.scratch.path.join("frontend.sh");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut err = Vec::new();
        let client = Client::<io::Empty, io::Sink>::Frontend(FrontendProgram { node, script: &path });
        let code = serve(self.configuration(GENERATION), program(), client, &mut err);
        (code, String::from_utf8_lossy(&err).into_owned())
    }

    /// Whether the database holds a reserved workspace binding: the
    /// composition's one startup mutation.
    fn bound(&self) -> bool {
        let store = crate::persistence::Store::open(&self.database).unwrap();
        let token = store.workspace_token().unwrap();
        store.close().unwrap();
        token.is_some()
    }

    fn authentication_database(&self) -> PathBuf {
        self.root.join("authentication").join("authority.sqlite3")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.scratch.path.join(name)
    }
}

fn contended(root: &Path) -> bool {
    matches!(InstallationOwnership::acquire(root), Err(OwnershipError::Contended))
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn frame(value: &serde_json::Value) -> Vec<u8> {
    let payload = serde_json::to_vec(value).unwrap();
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend(payload);
    frame
}

fn hello() -> Vec<u8> {
    frame(&json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "recovery", "correlated", "authentication"] }))
}

fn standing(root: &Path) -> Standing {
    Installation::establish(root, &[]).unwrap().standing().unwrap()
}

/// The facts the startup examination establishes, under ownership taken and
/// released here.
fn examined(root: &Path) -> allocation::InstallationFacts {
    let installation = Installation::establish(root, &[]).unwrap();
    let facts = allocation::examine(&installation).unwrap();
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })), "examination changes nothing");
    facts
}

#[test]
fn installation_ownership_precedes_examination_and_every_mutation() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let held = InstallationOwnership::acquire(&site.root).unwrap();
    let (code, out, err) = site.run(io::empty());
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("cannot own the installation") && err.contains("owned by another holder"), "{err}");
    assert!(out.is_empty() && !site.bound(), "nothing examined, opened, bound or served");
    assert_eq!(site.harness.as_ref().unwrap().sessions(), 0);
    drop(held);
    assert!(!contended(&site.root));
}

/// A composition that cannot initialize (no migrations) never creates the
/// installation root: an absent `APP_DATA_ROOT` is refused, nothing created,
/// with the migration command named.
#[test]
fn an_absent_installation_root_without_migrations_is_refused_naming_migration() {
    let _turn = turn();
    let scratch = Scratch::new();
    let root = scratch.path.join("app");
    let site = Site::with(None, root.clone());
    let (code, out, err) = site.run(io::empty());
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("cannot own the installation") && err.contains("cannot initialize a new installation"), "{err}");
    assert!(err.contains("--migrate-installation"), "{err}");
    assert!(out.is_empty() && !root.exists(), "nothing created or served");
    // A root that exists but cannot be owned keeps the ownership refusal alone.
    let site = Site::over(Harness::new(true));
    let held = InstallationOwnership::acquire(&site.root).unwrap();
    let (code, _, err) = site.run(io::empty());
    assert!(code == 1 && !err.contains("cannot initialize"), "{err}");
    drop(held);
}

#[test]
fn an_installation_without_established_authentication_is_refused_unchanged() {
    let _turn = turn();
    let scratch = Scratch::new();
    let root = scratch.subdir("app");
    let site = Site::with(None, root.clone());
    let (code, _, err) = site.run(io::empty());
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("no authentication authority and this composition cannot initialize a new installation") && err.contains("nothing was provisioned"), "{err}");
    assert!(std::fs::read_dir(&root).unwrap().next().is_none(), "nothing provisioned or created");
    assert!(!site.bound() && !contended(&root), "no mutation; ownership released");

    // No frontend is launched for a refused installation.
    let marker = site.path("launched");
    let (code, err) = site.run_frontend(&format!("#!/bin/sh\ntouch {}\n", marker.display()));
    assert_eq!(code, 1, "{err}");
    assert!(!marker.exists() && !err.contains("frontend launched"), "{err}");
    assert!(std::fs::read_dir(&root).unwrap().next().is_none() && !contended(&root));
}

#[test]
fn a_conversion_interrupted_after_its_exchange_is_rolled_forward_before_examination() {
    let _turn = turn();
    let (_fixture, root, _) = crate::authentication::conversion::tests::interrupted_at(Stop::AfterExchange);
    assert_eq!(standing(&root), Standing::InterruptedPreparation(Origin::Conversion));
    let site = Site::with(None, root.clone());
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run(reader));
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        drop(writer);
        let (code, _, err) = first.join().unwrap();
        assert_eq!(code, 0, "{err}");
        assert!(err.contains("interrupted conversion was rolled forward"), "{err}");
        assert!(err.contains("authentication was ready") && err.contains("installation released"), "{err}");
    });
    assert!(matches!(standing(&root), Standing::Established { .. }));
}

#[test]
fn a_conversion_interrupted_before_its_exchange_is_refused_unchanged() {
    let _turn = turn();
    let (_fixture, root, _) = crate::authentication::conversion::tests::interrupted_at(Stop::AfterValidation);
    let site = Site::with(None, root.clone());
    let (code, _, err) = site.run(io::empty());
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("interrupted before its exchange") && err.contains("--convert-installation"), "{err}");
    assert_eq!(standing(&root), Standing::InterruptedPreparation(Origin::Conversion), "nothing changed");
    assert!(!site.bound() && !contended(&root));
}

/// Ordinary startup never converts: an installation awaiting conversion is
/// refused unchanged with the operator's command named, and no frontend is
/// launched.
#[test]
fn an_installation_awaiting_conversion_is_refused_unchanged() {
    let _turn = turn();
    let (_fixture, root) = crate::authentication::conversion::tests::unconverted();
    assert!(matches!(standing(&root), Standing::Unconverted | Standing::UnexaminedLegacy));
    let site = Site::with(None, root.clone());
    let marker = site.path("launched");
    let (code, err) = site.run_frontend(&format!("#!/bin/sh\ntouch {}\n", marker.display()));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("awaits conversion") && err.contains("--convert-installation"), "{err}");
    assert!(!marker.exists() && !site.bound() && !contended(&root));
    assert!(matches!(standing(&root), Standing::Unconverted | Standing::UnexaminedLegacy), "nothing converted");
}

/// An installation the operator's offline command converted is served by
/// ordinary startup with no further confirmation, conversion or recovery,
/// under the identities the conversion established.
#[test]
fn an_operator_converted_installation_is_served_without_further_confirmation() {
    use crate::authentication::handoff::{self, Affirmation, CONFIRMATIONS};
    let _turn = turn();
    let (_fixture, root) = crate::authentication::conversion::tests::unconverted();
    let installation = Installation::establish(&root, &[]).unwrap();
    let affirmation = Affirmation::confirmed(CONFIRMATIONS.map(std::ffi::OsStr::new)).unwrap();
    let now = i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let completed = handoff::convert(&installation, affirmation, &root.join("data/app/creatorcrate.db"), now).unwrap();
    drop(installation);
    let converted = completed.exclusive.converted;
    let established = Standing::Established { installation: converted.installation, store: converted.store };
    assert_eq!(standing(&root), established);

    let site = Site::with(None, root.clone());
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run(reader));
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        drop(writer);
        let (code, out, err) = first.join().unwrap();
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("\"authentication\""), "{out}");
        assert!(!err.contains("rolled forward"), "nothing recovered: {err}");
        assert!(err.contains("authentication was ready") && err.contains("installation released"), "{err}");
    });
    assert_eq!(standing(&root), established, "the same authority");
}

/// An initialization interrupted after its preparing evidence is completed
/// by ordinary startup under the attempt's own identities, before the
/// frontend is launched; a composition that cannot create the application
/// database (no migrations) refuses it unchanged. An initialized
/// installation is then served with nothing initialized or completed.
#[test]
fn an_interrupted_initialization_is_completed_by_startup_and_then_served() {
    use crate::authentication::initialization::{self, Request, stop};
    use crate::persistence::initialize::{self as database_initialize, Creation, Installation as Candidate};
    let _turn = turn();
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let initialize = |root: &Path, database: &Path, projects: &Path| {
        let installation = Installation::establish(root, &[]).unwrap();
        let mut create_database = || {
            database_initialize::initialize(database, &migrations, Creation::Authorized, Candidate::Authorized)
                .map(drop)
                .map_err(|error| database_initialize::report::failure_line(&error))
        };
        initialization::initialize(&installation, Request { database, projects, create_database: &mut create_database })
    };
    for interruption in [stop::Stop::AfterIntent, stop::Stop::AfterDatabase] {
        let scratch = Scratch::new();
        let root = scratch.subdir("app");
        let site = Site::with(None, root.clone());
        let database = root.join("creatorcrate.db");
        stop::arm(interruption);
        assert!(initialize(&root, &database, &site.projects).is_err());
        assert_eq!(standing(&root), Standing::InterruptedPreparation(Origin::Provisioning));
        let listing = |root: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(root).unwrap().map(|entry| entry.unwrap().file_name()).collect();
            names.sort();
            names
        };
        let before = listing(&root);

        // Without migrations: refused unchanged.
        let (code, _, err) = Site::with(None, root.clone()).run(io::empty());
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("cannot complete it") && err.contains("nothing was changed"), "{err}");
        assert_eq!(listing(&root), before, "nothing changed");
        assert_eq!(standing(&root), Standing::InterruptedPreparation(Origin::Provisioning));

        // Ordinary startup completes it, then launches the frontend.
        reset_stop();
        let marker = site.path("launched");
        let script = site.path("frontend.sh");
        std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        // As the deployment is: the composition reaps the frontend's group.
        // SAFETY: prctl with integer arguments only.
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1 as libc::c_ulong) }, 0);
        let mut err = Vec::new();
        let client = Client::<io::Empty, io::Sink>::Frontend(FrontendProgram { node: Path::new("/bin/sh"), script: &script });
        let served = Configuration {
            installation: &root,
            database: &database,
            generation: Generation::Initialized(&migrations),
            projects: &site.projects,
            managed: Vec::new(),
            codec: (&site.codec, &site.codec),
            settings: Settings::default(),
            backup_retention: 10,
            debug_logs: false,
            scan_interval: None,
            prepared: None,
            legacy_adoption: LegacyAdoption::Dormant,
        };
        let code = serve(served, program(), client, &mut err);
        let err = String::from_utf8_lossy(&err).into_owned();
        // The frontend exits without its handshake, so whether authentication
        // became ready first is a race; the native side settles either way.
        assert!(code == 0 || code == 1, "{code} {err}");
        assert!(err.contains("the interrupted initialization was completed") && err.contains("frontend launched"), "{err}");
        assert!(err.contains("installation released"), "{err}");
        assert!(!err.contains("initializing a new installation"), "{err}");
        assert!(marker.exists() && database.exists() && !contended(&root));
        assert!(matches!(standing(&root), Standing::Established { .. }));
        reset_stop();
    }

    // An initialized installation is served with nothing initialized again.
    let scratch = Scratch::new();
    let root = scratch.subdir("app");
    let site = Site::with(None, root.clone());
    let database = root.join("creatorcrate.db");
    let initialized = initialize(&root, &database, &site.projects).unwrap();
    assert!(!initialized.completed);
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut input = reader;
            let client = Client::Ends(Ends { input: &mut input, out: &mut out, stdio: false });
            let configuration = Configuration {
                installation: &root,
                database: &database,
                generation: Generation::Initialized(&migrations),
                projects: &site.projects,
                managed: Vec::new(),
                codec: (&site.codec, &site.codec),
                settings: Settings::default(),
                backup_retention: 10,
            debug_logs: false,
            scan_interval: None,
                prepared: None,
                legacy_adoption: LegacyAdoption::Dormant,
            };
            let code = serve(configuration, program(), client, &mut err);
            (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
        });
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        drop(writer);
        let (code, out, err) = first.join().unwrap();
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("\"authentication\""), "{out}");
        assert!(err.contains("authentication was ready") && err.contains("installation released"), "{err}");
    });
    assert!(matches!(standing(&root), Standing::Established { .. }) && !contended(&root));
}

/// A deployment's paths for a fresh installation: the installation root
/// (absent unless created), its application database and a projects root
/// beside it.
struct Fresh {
    _scratch: Scratch,
    root: PathBuf,
    database: PathBuf,
    projects: PathBuf,
    migrations: PathBuf,
    codec: PathBuf,
}

impl Fresh {
    fn new() -> Fresh {
        let scratch = Scratch::new();
        let root = scratch.path.join("volume").join("app");
        std::fs::create_dir(root.parent().unwrap()).unwrap();
        Fresh {
            database: root.join("creatorcrate.db"),
            projects: scratch.subdir("projects"),
            migrations: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations"),
            codec: std::env::current_exe().unwrap(),
            root,
            _scratch: scratch,
        }
    }

    /// One composition as the deployment composes it, able to initialize.
    fn run(&self, input: impl Read) -> (u8, String, String) {
        self.run_prepared(input, None)
    }

    /// [`Fresh::run`] with the root's ownership held by its preparation.
    fn run_prepared(&self, mut input: impl Read, prepared: Option<InstallationOwnership>) -> (u8, String, String) {
        let configuration = Configuration {
            installation: &self.root,
            database: &self.database,
            generation: Generation::Initialized(&self.migrations),
            projects: &self.projects,
            managed: Vec::new(),
            codec: (&self.codec, &self.codec),
            settings: Settings::default(),
            backup_retention: 10,
            debug_logs: false,
            scan_interval: None,
            prepared,
            legacy_adoption: LegacyAdoption::Dormant,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let client = Client::Ends(Ends { input: &mut input, out: &mut out, stdio: false });
        let code = serve(configuration, program(), client, &mut err);
        (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
    }

    /// Serves one session over a connected client that ends it once
    /// authentication is ready: the exit status and diagnostics.
    fn serve_session(&self) -> (u8, String) {
        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(&hello()).unwrap();
        std::thread::scope(|scope| {
            let first = scope.spawn(|| self.run(reader));
            wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
            drop(writer);
            let (code, out, err) = first.join().unwrap();
            assert!(code != 0 || out.contains("\"authentication\""), "{out}");
            (code, err)
        })
    }

    /// Whatever exists beneath the volume and the projects root.
    fn listing(&self) -> Vec<PathBuf> {
        let mut names = Vec::new();
        let mut pending = vec![self.root.parent().unwrap().to_owned(), self.projects.clone()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else { continue };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path.clone());
                }
                names.push(path);
            }
        }
        names.sort();
        names
    }
}

/// A fresh installation is initialized directly by ordinary startup, with
/// no operator step, and served at once: over an absent root (a new
/// application volume, created `0750`) and over an existing empty one.
/// Existing artwork in the projects root is no evidence of a previous
/// installation and is left as it is. A later start (a recreated container)
/// serves the same authority and initializes nothing.
#[test]
fn a_fresh_installation_is_initialized_directly_and_then_served() {
    for existing in [false, true] {
        let _turn = turn();
        let fresh = Fresh::new();
        if existing {
            std::fs::create_dir(&fresh.root).unwrap();
        }
        std::fs::create_dir(fresh.projects.join("artwork")).unwrap();
        std::fs::write(fresh.projects.join("artwork/sketch.png"), b"artwork").unwrap();
        std::fs::write(fresh.projects.join("cover.png"), b"cover").unwrap();

        let (code, err) = fresh.serve_session();
        assert_eq!(code, 0, "{err}");
        assert!(err.contains("initializing a new installation") && err.contains("initialized; authentication disabled"), "{err}");
        assert!(err.contains("authentication was ready") && err.contains("installation released"), "{err}");
        let established = standing(&fresh.root);
        assert!(matches!(established, Standing::Established { .. }), "{established:?}");
        assert!(fresh.database.exists() && !contended(&fresh.root));
        if !existing {
            assert_eq!(std::fs::metadata(&fresh.root).unwrap().permissions().mode() & 0o777, 0o750);
        }
        assert_eq!(std::fs::read(fresh.projects.join("artwork/sketch.png")).unwrap(), b"artwork");
        assert_eq!(std::fs::read(fresh.projects.join("cover.png")).unwrap(), b"cover");

        reset_stop();
        let (code, err) = fresh.serve_session();
        assert_eq!(code, 0, "{err}");
        assert!(!err.contains("new installation"), "nothing initialized again: {err}");
        assert_eq!(standing(&fresh.root), established, "the same authority");
    }
}

/// A root the deployment's elevated phase prepared (`elevation`) is
/// initialized and served under the ownership that preparation acquired,
/// so no other holder can own it in between; startup acquires none of its
/// own. A handed ownership that does not hold the root is refused and
/// nothing is initialized.
#[test]
fn a_prepared_root_is_initialized_under_the_ownership_its_preparation_held() {
    let _turn = turn();
    let fresh = Fresh::new();
    std::fs::create_dir(&fresh.root).unwrap();
    let elsewhere = InstallationOwnership::acquire(&fresh.projects).unwrap();
    let (code, _, err) = fresh.run_prepared(io::empty(), Some(elsewhere));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("cannot own the installation") && !err.contains("initializing"), "{err}");
    assert_eq!(standing(&fresh.root), Standing::Absent, "nothing was initialized");
    assert_eq!(std::fs::read_dir(&fresh.root).unwrap().count(), 0);

    reset_stop();
    let prepared = InstallationOwnership::acquire(&fresh.root).unwrap();
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();
    let (code, err) = std::thread::scope(|scope| {
        let first = scope.spawn(|| fresh.run_prepared(reader, Some(prepared)));
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        assert!(contended(&fresh.root), "owned throughout");
        drop(writer);
        let (code, out, err) = first.join().unwrap();
        assert!(code != 0 || out.contains("\"authentication\""), "{out}");
        (code, err)
    });
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("initializing a new installation") && err.contains("initialized; authentication disabled"), "{err}");
    assert!(err.contains("installation released") && !contended(&fresh.root), "{err}");
    assert!(matches!(standing(&fresh.root), Standing::Established { .. }));
    reset_stop();
}

/// A fresh installation whose preparing evidence cannot be published is
/// refused, its ordinary startup output naming the publication's phase, the
/// failed operation and its target, the operating system's error and what
/// became of the temporary. With nothing left behind, the next start
/// initializes it; a temporary that could not be removed keeps the next
/// start from initializing over it.
#[test]
fn a_failed_evidence_publication_is_reported_by_operation_at_startup() {
    use crate::authentication::{Ambiguity, EvidenceOperation as Operation, evidence_fault as fault};
    use rustix::io::Errno;
    let _turn = turn();

    let fresh = Fresh::new();
    fault::fail(Operation::CreateTemporary, Errno::ACCESS);
    let (code, out, err) = fresh.run(io::empty());
    assert!(code == 1 && out.is_empty() && !fault::armed(), "{err}");
    let expected = "creatorcrate-native-worker: the installation was not initialized: authentication storage: \
                    lifecycle evidence publication: first publication of preparing evidence not published, the evidence name is unchanged: \
                    exclusive creation (openat O_CREAT|O_EXCL) of the evidence temporary .authentication-lifecycle.json.<random>.tmp \
                    in the installation root failed: Permission denied (os error 13); no temporary was created";
    assert!(err.lines().any(|line| line == expected), "{err}");
    assert_eq!(standing(&fresh.root), Standing::Absent, "nothing was published");
    reset_stop();
    let (code, err) = fresh.serve_session();
    assert_eq!(code, 0, "{err}");
    assert!(matches!(standing(&fresh.root), Standing::Established { .. }));

    let fresh = Fresh::new();
    fault::fail(Operation::WriteTemporary, Errno::ACCESS);
    fault::fail_cleanup(Errno::BUSY);
    let (code, _, err) = fresh.run(io::empty());
    assert!(code == 1 && !fault::armed(), "{err}");
    let line = err.lines().find(|line| line.contains("lifecycle evidence publication")).unwrap_or_else(|| panic!("{err}"));
    assert!(line.contains("first publication of preparing evidence not published"), "{line}");
    assert!(line.contains("writing (write) the evidence temporary") && line.contains("failed: Permission denied (os error 13)"), "{line}");
    assert!(
        line.ends_with("the temporary could not be removed (Device or resource busy (os error 16)) and may remain in the installation root"),
        "{line}"
    );
    let remnant = Standing::Ambiguous(Ambiguity::PublicationRemnant);
    assert_eq!(standing(&fresh.root), remnant);
    reset_stop();
    let (code, _, err) = fresh.run(io::empty());
    assert!(code == 1 && err.contains("not admitted: ambiguous") && !err.contains("initializing a new installation"), "{err}");
    assert_eq!(standing(&fresh.root), remnant, "never initialized over");
    reset_stop();
}

/// Only a fresh installation is initialized. Missing authority beside an
/// application database, another installation's projects, a migration in
/// progress, unmounted storage, an outgoing installation and lost authority
/// are each refused unchanged, with their guidance, and nothing initialized.
#[test]
fn an_installation_that_is_not_fresh_is_never_initialized() {
    let refused = |fresh: &Fresh, expected: &[&str]| {
        let before = fresh.listing();
        let (code, out, err) = fresh.run(io::empty());
        assert_eq!(code, 1, "{err}");
        assert!(out.is_empty() && !err.contains("initializing a new installation"), "{err}");
        for text in expected {
            assert!(err.contains(text), "{text}: {err}");
        }
        assert_eq!(fresh.listing(), before, "nothing changed");
        reset_stop();
    };
    let _turn = turn();

    // An application database without authentication authority.
    let fresh = Fresh::new();
    std::fs::create_dir(&fresh.root).unwrap();
    std::fs::write(&fresh.database, b"").unwrap();
    refused(&fresh, &["not a new installation", "creatorcrate.db", "restore or mount it"]);

    // Another installation's projects beside an absent (lost) root.
    let fresh = Fresh::new();
    std::fs::create_dir(fresh.projects.join("000001-alpha")).unwrap();
    std::fs::write(fresh.projects.join("000001-alpha/.creatorcrate-owner"), b"{}").unwrap();
    refused(&fresh, &["not a new installation", "000001-alpha", "missing or not mounted"]);
    let fresh = Fresh::new();
    std::fs::create_dir(fresh.projects.join(".creatorcrate-native")).unwrap();
    refused(&fresh, &["another installation's projects"]);
    // The same beside an existing empty root.
    let fresh = Fresh::new();
    std::fs::create_dir(&fresh.root).unwrap();
    std::fs::create_dir(fresh.projects.join("000001-alpha")).unwrap();
    std::fs::write(fresh.projects.join("000001-alpha/.creatorcrate-owner"), b"{}").unwrap();
    refused(&fresh, &["not a new installation", "000001-alpha"]);
    assert_eq!(standing(&fresh.root), Standing::Absent, "nothing provisioned");

    // A migration into the root in progress or interrupted.
    let fresh = Fresh::new();
    std::fs::create_dir(fresh.root.parent().unwrap().join(".app.migration")).unwrap();
    refused(&fresh, &["migration into APP_DATA_ROOT", "--migrate-installation"]);

    // Storage not mounted: the root's parent is missing.
    let fresh = Fresh::new();
    std::fs::remove_dir(fresh.root.parent().unwrap()).unwrap();
    refused(&fresh, &["not mounted", "nothing was created"]);

    // An outgoing installation awaiting conversion.
    let (_fixture, root) = crate::authentication::conversion::tests::unconverted();
    let mut fresh = Fresh::new();
    fresh.database = root.join("data/app/creatorcrate.db");
    fresh.root = root;
    let (code, _, err) = fresh.run(io::empty());
    assert!(code == 1 && err.contains("awaits conversion") && !err.contains("initializing a new installation"), "{err}");
    assert!(matches!(standing(&fresh.root), Standing::Unconverted | Standing::UnexaminedLegacy), "nothing converted");
    reset_stop();

    // Established authority lost.
    let site = Site::over(Harness::new(true));
    std::fs::remove_dir_all(site.root.join("authentication")).unwrap();
    let lost = standing(&site.root);
    assert!(matches!(lost, Standing::AuthorityLost { .. }), "{lost:?}");
    let mut fresh = Fresh::new();
    fresh.root = site.root.clone();
    fresh.database = site.database.clone();
    let (code, _, err) = fresh.run(io::empty());
    assert!(code == 1 && err.contains("not admitted") && err.contains("authentication recovery procedures"), "{err}");
    assert!(!err.contains("initializing a new installation"), "{err}");
    assert_eq!(standing(&site.root), lost, "never replaced");
}

#[test]
fn startup_examination_establishes_what_the_authority_itself_examines() {
    let _turn = turn();
    let harness = Harness::new(true);
    let facts = examined(harness.root());
    let authority = harness.authority();
    assert_eq!(authority.examined(), Some(facts), "the same facts as an authority opened over the installation");
    settle(authority);

    // A heavier installed credential is this installation's own requirement.
    let heavy = Harness::hashed(heavy_hash(1 << 15, 8, 1, crate::authentication::service_tests::PASSWORD));
    let heavier = examined(heavy.root());
    assert!(heavier.installed > facts.installed, "{heavier:?} {facts:?}");
    let (light, weighty) = (Allocation::calculate(facts, 1).unwrap(), Allocation::calculate(heavier, 1).unwrap());
    assert!(weighty.computations.total.bytes > light.computations.total.bytes);
    eprintln!("CONNECTED facts writer={facts:?} heavy={heavier:?}");
    eprintln!("CONNECTED allocation writer total={:?} terms={:?}", light.total_bytes(), light.terms);
}

#[test]
fn connected_execution_serves_within_its_installation_allocation_and_releases() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let facts = examined(&site.root);
    let expected = Allocation::calculate(facts, 1).unwrap();
    let production = jobs::capacities(&Limits::production());
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();

    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run(reader));
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        let capacities = lifecycle::serve(|engine, _| engine.resources().capacities()).unwrap();
        assert_eq!(capacities.get(Resource::Authentication), expected.authentication);
        assert_eq!(capacities.get(Resource::AuthenticationSettlement), expected.settlement);
        assert_eq!(capacities.get(Resource::CredentialComputations), expected.computations);
        for resource in Resource::ALL {
            if ![Resource::Authentication, Resource::AuthenticationSettlement, Resource::CredentialComputations].contains(&resource) {
                assert_eq!(capacities.get(resource), production.get(resource), "{resource:?}: the approved production capacity");
            }
        }
        // The composed ledger's aggregate: every dimension the engine and the
        // authority may hold at once, beside which nothing else is reserved.
        let total = |capacities: &crate::jobs::resources::Capacities| {
            Resource::ALL.iter().map(|resource| capacities.get(*resource).total.bytes).fold(0u64, u64::saturating_add)
        };
        eprintln!(
            "CONNECTED aggregate ledger bytes={} production_beside={} authentication={:?}",
            total(&capacities),
            total(&production) - [Resource::Authentication, Resource::AuthenticationSettlement, Resource::CredentialComputations]
                .iter()
                .map(|resource| production.get(*resource).total.bytes)
                .sum::<u64>(),
            expected.total_bytes(),
        );
        assert!(lifecycle::engine().unwrap().authentication().is_some(), "installed in the session's engine");
        assert!(site.bound(), "the reserved workspace bound under ownership");

        // A competing composition is refused before it examines anything.
        let (code, out, err) = site.run(io::empty());
        assert!(code == 1 && out.is_empty() && err.contains("owned by another holder"), "{err}");
        assert!(lifecycle::serve(|_, _| ()).is_some(), "the first is unaffected");

        drop(writer);
        let (code, out, err) = first.join().unwrap();
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("\"authentication\"") && out.contains("\"correlated\""), "{out}");
        assert!(err.contains("job engine settled") && err.contains("native database closed"), "{err}");
        assert!(err.contains("authentication was ready") && err.contains("installation released"), "{err}");
        eprintln!("CONNECTED diagnostics:\n{err}");
    });
    assert!(lifecycle::engine().is_none() && lifecycle::release().is_none());
    assert!(!contended(&site.root), "released after checked settlement");
    assert!(matches!(standing(&site.root), Standing::Established { .. }));
}

#[test]
fn authentication_is_refused_until_ready_and_retirement_settles_a_pending_opening() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    // Another holder locks the store after the startup examination, so the
    // owner's opening waits.
    let lock: Arc<Mutex<Option<rusqlite::Connection>>> = Arc::default();
    let (held, path) = (Arc::clone(&lock), site.authentication_database());
    hook::arm(move || {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        *held.lock().unwrap() = Some(conn);
    });
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();

    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run(reader));
        wait_for("the execution root constructed", || lifecycle::engine().is_some() && lock.lock().unwrap().is_some());
        std::thread::sleep(Duration::from_millis(300));
        assert!(lifecycle::serve(|_, _| ()).is_none(), "not served while opening");
        assert!(lifecycle::engine().unwrap().authentication().is_none(), "authentication requests are answered unavailable");
        assert!(contended(&site.root));

        let ended = Instant::now();
        drop(writer);
        let (code, _, err) = first.join().unwrap();
        let took = ended.elapsed();
        assert!(took <= jobs::RETIREMENT_BUDGET + Duration::from_secs(1), "within the one deadline: {took:?}");
        // Never reported as a successful startup.
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("authentication did not open") && err.contains("installation released"), "{err}");
        assert!(err.contains("authentication did not become ready") && !err.contains("authentication was ready"), "{err}");
        eprintln!("CONNECTED pending opening settled in {took:?}:\n{err}");
    });
    assert!(!contended(&site.root));
    drop(lock.lock().unwrap().take());
    assert!(matches!(standing(&site.root), Standing::Established { .. }));
    assert_eq!(site.harness.as_ref().unwrap().sessions(), 0);
}

#[test]
fn an_ordinary_startup_failure_releases_ownership_without_mutation() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (code, out, err) = site.run_for("fedcba9876543210fedcba9876543210", io::empty());
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("cannot open the native database") && out.is_empty(), "{err}");
    assert!(!site.bound() && !contended(&site.root) && lifecycle::engine().is_none());
}

/// The frontend holds the locked description as descriptor 3 and its
/// channel as 4, nothing above, leads its own process group and receives
/// the channel's number; its exit ends the session, and release follows.
#[test]
fn the_frontend_is_launched_covered_by_ownership_and_its_exit_ends_the_composition() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let report = site.path("report");
    let script = format!(
        "#!/bin/sh\nr={}\n\
         echo \"fd3 $(readlink /proc/$$/fd/3)\" >> $r\n\
         echo \"fd4 $(readlink /proc/$$/fd/4 | cut -d: -f1)\" >> $r\n\
         for fd in 5 6 7 8 9; do [ -e /proc/$$/fd/$fd ] && echo \"open $fd\" >> $r; done\n\
         echo \"group $(cut -d' ' -f5 /proc/$$/stat) $$\" >> $r\n\
         echo \"channel $CREATORCRATE_NATIVE_CHANNEL_FD\" >> $r\n\
         exit 0\n",
        report.display()
    );
    let (code, err) = site.run_frontend(&script);
    let report = std::fs::read_to_string(&report).unwrap();
    let root = std::fs::canonicalize(&site.root).unwrap();
    assert!(report.contains(&format!("fd3 {}\n", root.display())), "{report}");
    assert!(report.contains("fd4 socket\n") && report.contains("channel 4\n") && !report.contains("open "), "{report}");
    let group: Vec<&str> = report.lines().find(|line| line.starts_with("group ")).unwrap().split(' ').collect();
    assert_eq!(group[1], group[2], "the frontend leads its own group: {report}");
    assert!(err.contains("frontend launched under installation ownership") && err.contains("frontend exited: exit status 0"), "{err}");
    assert!(err.contains("installation released") && !err.contains("ended unexpectedly"), "{err}");
    // It never completed the handshake, so authentication was never asked
    // for; the native side still settled and released.
    assert!(code == 0 || code == 1, "{code} {err}");
    assert!(!contended(&site.root) && lifecycle::engine().is_none());
}

/// A frontend that ends abnormally ends the composition as a failure.
#[test]
fn an_abnormal_frontend_exit_fails_the_composition_and_releases() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (code, err) = site.run_frontend("#!/bin/sh\nkill -9 $$\n");
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("frontend exited: signal 9") && err.contains("the frontend ended unexpectedly"), "{err}");
    assert!(err.contains("installation released") && !contended(&site.root), "{err}");
}

/// A frontend that cannot be executed ends the composition as a failed
/// startup, settled and released.
#[test]
fn a_frontend_that_cannot_be_executed_fails_startup_and_releases() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (code, err) = site.run_frontend_with(Path::new("/nonexistent/node"), "#!/bin/sh\n");
    assert_eq!(code, 1, "{err}");
    let status = crate::installation_ownership::frontend::EXIT_EXEC;
    assert!(err.contains(&format!("frontend exited: exit status {status}")) && err.contains("the frontend ended unexpectedly"), "{err}");
    assert!(err.contains("installation released") && !contended(&site.root), "{err}");
}

/// What remains of the frontend's group after its session ended, ignoring
/// the request to exit, is killed at the retirement's drain and reaped
/// before release.
#[test]
fn a_lingering_frontend_group_is_killed_at_the_drain_before_release() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let marker = site.path("lingering");
    let script = format!("#!/bin/sh\nsh -c 'trap \"\" TERM; touch {}; sleep 60' &\nwhile [ ! -e {} ]; do sleep 0.01; done\nsleep 1\nexit 0\n", marker.display(), marker.display());
    let began = Instant::now();
    let (code, err) = site.run_frontend(&script);
    let took = began.elapsed();
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("had not ended by the retirement's drain; it was killed") && err.contains("installation released"), "{err}");
    assert!(took <= jobs::RETIREMENT_BUDGET + Duration::from_secs(1), "within the one deadline: {took:?}");
    assert!(!contended(&site.root));
}

/// A descendant that left the frontend's group still holds the locked
/// description: the installation stays owned, release is not reported, and
/// retirement is incomplete until it ends.
#[test]
fn a_surviving_holder_outside_the_frontend_group_keeps_the_installation_owned() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let marker = site.path("escaped");
    let script = format!("#!/bin/sh\nsetsid sh -c 'touch {}; sleep 4' &\nwhile [ ! -e {} ]; do sleep 0.01; done\nsleep 1\nexit 0\n", marker.display(), marker.display());
    let (code, err) = site.run_frontend(&script);
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("installation release not confirmed: its ownership is still held by a holder this process cannot identify"), "{err}");
    assert!(!err.contains("descendant"), "the holder is not named without evidence: {err}");
    assert!(contended(&site.root), "the surviving holder keeps exclusion");
    wait_for("the surviving holder exits", || !contended(&site.root));
}

/// A frontend that ignores the request to exit, only the drain's kill ending
/// it; `marker` exists once it ignores it.
fn ignoring(marker: &Path) -> String {
    format!("#!/bin/sh\ntrap '' TERM\ntouch {}\nwhile :; do sleep 0.05; done\n", marker.display())
}

/// Holds the frontend's publication until it ignores the request to exit,
/// so a request sent at publication cannot reach it before its trap.
fn publish_once_ignoring(marker: PathBuf) {
    hook::arm_at(&hook::BEFORE_PUBLICATION, move || wait_for("the frontend ignores the request", || marker.exists()));
}

fn same(a: crate::jobs::Retirement, b: crate::jobs::Retirement) -> bool {
    a.deadline == b.deadline && a.drain == b.drain
}

/// Every settlement poll ran within the standing the stop recorded: no
/// second deadline was established.
fn settled_within_the_stop() -> crate::jobs::Retirement {
    let standing = super::standing().expect("the stop recorded the process's standing");
    match hook::settled() {
        Some(Some(settled)) => assert!(same(settled, standing), "{settled:?} {standing:?}"),
        other => panic!("settlement ran within more than one retirement, or none: {other:?}"),
    }
    standing
}

/// A termination signal immediately before the frontend's launch, or
/// between its launch and its publication, is not lost: the published
/// frontend is asked to exit, the recorded standing is the execution root's
/// construction-time retirement (no engine outside it, authentication never
/// opened), and the frontend that ignores the request is killed at that
/// standing's drain; settlement runs within it alone, and ownership is
/// released.
#[test]
fn a_stop_before_the_frontend_is_published_retires_once_and_escalates() {
    let _turn = turn();
    for name in ["before the launch", "before the publication"] {
        reset_stop();
        let site = Site::over(Harness::new(true));
        let marker = site.path("ignoring");
        let at: Arc<Mutex<Option<Instant>>> = Arc::default();
        let stopped = Arc::clone(&at);
        let stop = move || {
            *stopped.lock().unwrap() = Some(Instant::now());
            super::stop("test signal");
        };
        if name == "before the launch" {
            hook::arm_at(&hook::BEFORE_LAUNCH, stop);
            publish_once_ignoring(marker.clone());
        } else {
            let ready = marker.clone();
            hook::arm_at(&hook::BEFORE_PUBLICATION, move || {
                wait_for("the frontend ignores the request", || ready.exists());
                stop();
            });
        }
        let (code, err) = site.run_frontend(&ignoring(&marker));
        let took = at.lock().unwrap().expect("the stop arrived").elapsed();
        let standing = settled_within_the_stop();
        assert_eq!(code, 1, "{name}: {err}");
        assert!(err.contains("frontend launched under installation ownership") && err.contains("stopped before connected execution started"), "{name}: {err}");
        assert!(err.contains("authentication was not opened") && err.contains("frontend exited: signal 9"), "{name}: {err}");
        assert!(err.contains("had not ended by the retirement's drain; it was killed"), "{name}: {err}");
        assert!(err.contains("installation released") && !contended(&site.root), "{name}: {err}");
        assert!(took <= jobs::RETIREMENT_BUDGET + Duration::from_secs(1), "{name}: within the one deadline: {took:?}");
        assert!(Instant::now() >= standing.drain && lifecycle::engine().is_none(), "{name}");
        eprintln!("CONNECTED stop {name}: settled in {took:?}");
    }
}

/// A termination signal after the frontend's publication but before the
/// execution root exists: the signal's own stop asks the frontend and kills
/// it at the drain, and the same standing is the root's construction-time
/// retirement, so no second deadline is established.
#[test]
fn a_stop_before_the_execution_root_is_its_construction_time_retirement() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let marker = site.path("ignoring");
    publish_once_ignoring(marker.clone());
    let at: Arc<Mutex<Option<(Instant, std::thread::JoinHandle<()>)>>> = Arc::default();
    let stopped = Arc::clone(&at);
    hook::arm_at(&hook::BEFORE_ROOT, move || {
        let began = Instant::now();
        let stopper = std::thread::spawn(|| super::stop("test signal"));
        wait_for("the stop recorded", || super::standing().is_some());
        *stopped.lock().unwrap() = Some((began, stopper));
    });
    let (code, err) = site.run_frontend(&ignoring(&marker));
    let (began, stopper) = at.lock().unwrap().take().expect("the stop arrived");
    let took = began.elapsed();
    stopper.join().unwrap();
    settled_within_the_stop();
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("stopped before connected execution started") && err.contains("authentication was not opened"), "{err}");
    assert!(err.contains("frontend exited: signal 9") && err.contains("installation released"), "{err}");
    assert!(took <= jobs::RETIREMENT_BUDGET + Duration::from_secs(1), "within the one deadline: {took:?}");
    assert!(!contended(&site.root) && lifecycle::engine().is_none());
    eprintln!("CONNECTED stop before the root: settled in {took:?}");
}

/// A termination signal while authentication is opening tells the pending
/// owner the recorded standing at once, not when the protocol session later
/// ends; a frontend ignoring the request is killed at its drain, and
/// everything settles within that one standing.
#[test]
fn a_stop_during_a_pending_opening_retires_the_owner_at_once() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let marker = site.path("ignoring");
    publish_once_ignoring(marker.clone());
    let lock: Arc<Mutex<Option<rusqlite::Connection>>> = Arc::default();
    let (held, path) = (Arc::clone(&lock), site.authentication_database());
    hook::arm(move || {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        *held.lock().unwrap() = Some(conn);
    });
    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run_frontend(&ignoring(&marker)));
        // The engine is visible only once the owner was launched with it.
        wait_for("the opening pending", || lifecycle::engine().is_some() && lock.lock().unwrap().is_some());
        std::thread::sleep(Duration::from_millis(300));
        assert!(lifecycle::serve(|_, _| ()).is_none() && lifecycle::owner_retirement().is_none(), "opening, not retiring");
        let began = Instant::now();
        let stopper = scope.spawn(|| super::stop("test signal"));
        wait_for("the owner told", || lifecycle::owner_retirement().is_some());
        let told = began.elapsed();
        let standing = super::standing().unwrap();
        assert_eq!(lifecycle::owner_retirement(), Some((standing.drain, standing.deadline)));
        assert!(told < Duration::from_secs(1) && Instant::now() < standing.drain, "at once, not at the session's end: {told:?}");

        let (code, err) = first.join().unwrap();
        let took = began.elapsed();
        stopper.join().unwrap();
        settled_within_the_stop();
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("authentication did not open") && err.contains("authentication did not become ready"), "{err}");
        assert!(err.contains("frontend exited: signal 9") && err.contains("installation released"), "{err}");
        assert!(took <= jobs::RETIREMENT_BUDGET + Duration::from_secs(1), "within the one deadline: {took:?}");
        eprintln!("CONNECTED stop during the opening: owner told in {told:?}, settled in {took:?}");
    });
    assert!(!contended(&site.root));
    drop(lock.lock().unwrap().take());
    assert!(matches!(standing(&site.root), Standing::Established { .. }));
}

/// A read thread still serving at the retirement's deadline was not joined,
/// so its connection's closure is unconfirmed: the installation is never
/// made eligible, retirement is reported incomplete without a release, and
/// it stays owned until the process exits (here, until the test discards
/// the root), even after the read later ends.
#[test]
fn an_unjoined_read_thread_keeps_the_installation_owned() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let serving = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&serving);
    hook::arm_retirement(move |reads| {
        let started = Arc::clone(&flag);
        let read: crate::reads::Read = Box::new(move |_store| {
            started.store(true, Ordering::SeqCst);
            let _ = released.recv_timeout(Duration::from_secs(60));
            Ok(serde_json::Value::Null)
        });
        reads.submit("read_unavailable", read).unwrap();
        wait_for("the read being served", || flag.load(Ordering::SeqCst));
    });
    /// Empties the root however the test ends, as the process's exit would.
    struct Discard;
    impl Drop for Discard {
        fn drop(&mut self) {
            drop(lifecycle::discard());
        }
    }
    let _discard = Discard;
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run(reader));
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        drop(writer);
        let (code, _, err) = first.join().unwrap();
        eprintln!("CONNECTED unjoined read thread:\n{err}");
        assert!(serving.load(Ordering::SeqCst));
        assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
        assert!(err.contains("native database close not confirmed") && err.contains("read service still running"), "{err}");
        // The read service was waited for until the deadline.
        assert!(err.contains("connected retirement did not settle by its deadline") && err.contains("application database closure not confirmed"), "{err}");
        assert!(err.contains("authentication was ready") && !err.contains("installation released"), "{err}");
    });
    assert!(contended(&site.root), "the installation stays owned");
    let report = lifecycle::retire(Instant::now() + Duration::from_secs(1)).unwrap();
    assert!(report.engine_ended && report.unreleasable() && !report.eligible && lifecycle::release().is_none(), "{report:?}");

    // The read ends and its thread closes its connection, but nothing
    // confirms that closure to the root: the standing stays final.
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let report = lifecycle::retire(Instant::now() + Duration::from_secs(1)).unwrap();
    assert!(report.unreleasable() && !report.eligible && lifecycle::release().is_none() && contended(&site.root), "{report:?}");
    drop(lifecycle::discard().expect("the retained installation"));
    wait_for("exclusion ended with the root", || !contended(&site.root));
}

/// Empties the root however a test ends, as the process's exit would.
struct DiscardRoot;

impl Drop for DiscardRoot {
    fn drop(&mut self) {
        drop(lifecycle::discard());
    }
}

/// One composition over `site` whose session completes the handshake, waits
/// until authentication is installed, then ends: its status and diagnostics.
fn served_session(site: &Site) -> (u8, String) {
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run(reader));
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        drop(writer);
        let (code, _, err) = first.join().unwrap();
        (code, err)
    })
}

/// The installation stays owned by the root, which can never release it;
/// then the root is emptied as the process's exit would empty it.
fn retained_until_exit(root: &Path) {
    assert!(contended(root), "the installation stays owned");
    let report = lifecycle::retire(Instant::now() + Duration::from_secs(1)).unwrap();
    assert!(report.unreleasable() && !report.eligible && lifecycle::release().is_none(), "{report:?}");
    drop(lifecycle::discard().expect("the retained installation"));
    wait_for("exclusion ended with the root", || !contended(root));
}

/// C1-R1-O1 in the composition: the write owner's store failing to close at
/// its end leaves the application database's closure unconfirmed, so
/// retirement is incomplete (C1-R1-O2: status 3, not the ordinary failure
/// status), no release is reported, and the installation stays owned until
/// the process exits.
#[test]
fn a_write_owner_whose_store_fails_to_close_keeps_the_installation_owned() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    hook::arm_handover(|store| store.obstruct_close());
    let _discard = DiscardRoot;
    let (code, err) = served_session(&site);
    eprintln!("CONNECTED write owner close failure:\n{err}");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("job engine settled"), "{err}");
    assert!(err.contains("native database close not confirmed: write owner close failed, read service closed"), "{err}");
    assert!(err.contains("connected retirement is incomplete") && err.contains("application database closure not confirmed"), "{err}");
    assert!(err.contains("authentication was ready") && !err.contains("installation released"), "{err}");
    retained_until_exit(&site.root);
}

/// C1-R1-O2: a read thread that was joined but whose connection failed to
/// close leaves closure unconfirmed exactly as a thread never joined does:
/// the installation stays owned, no release is reported, and the status is
/// incomplete retirement (3), not the ordinary failure status (1).
#[test]
fn a_joined_read_thread_whose_close_fails_is_incomplete_retirement() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let served = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&served);
    hook::arm_retirement(move |reads| {
        let done = Arc::clone(&flag);
        let read: crate::reads::Read = Box::new(move |store| {
            store.obstruct_close();
            done.store(true, Ordering::SeqCst);
            Ok(serde_json::Value::Null)
        });
        reads.submit("read_unavailable", read).unwrap();
        wait_for("the read served", || flag.load(Ordering::SeqCst));
    });
    let _discard = DiscardRoot;
    let (code, err) = served_session(&site);
    eprintln!("CONNECTED joined read close failure:\n{err}");
    assert!(served.load(Ordering::SeqCst));
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("native database close not confirmed: write owner closed, read service close failed"), "{err}");
    assert!(err.contains("connected retirement is incomplete") && err.contains("application database closure not confirmed"), "{err}");
    assert!(!err.contains("did not settle by its deadline") && !err.contains("installation released"), "{err}");
    retained_until_exit(&site.root);
}

/// DBF-L4-WP3-WP1-R1 F03 in the composition: a Backup listing between its
/// scan steps when retirement begins observes the read service's retirement
/// and is interrupted; every read thread is joined, the application database's closure is confirmed and the
/// installation released within the one retirement deadline.
#[test]
fn a_backup_listing_at_retirement_is_interrupted_and_the_installation_released() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let backups = site.root.join(crate::backup::DIRECTORY);
    std::fs::create_dir_all(&backups).unwrap();
    for n in 0..2 * crate::backup::ENTRIES_PER_STEP {
        std::fs::write(backups.join(format!("creatorcrate-2026-01-05T000000Z-{n}.sqlite")), b"").unwrap();
    }
    let managed = Arc::new(crate::backup::Managed::new(&site.root, &site.database, 0));
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (go_tx, go) = std::sync::mpsc::channel::<()>();
    *managed.hold.listing.lock().unwrap() = Some((reached_tx, go));
    let retiring = Arc::new(Mutex::new(None));
    let began = Arc::clone(&retiring);
    hook::arm_retirement(move |reads| {
        let request = json!({ "limit": 1 });
        let read = crate::backup::read(managed, "backup_list", request.as_object().unwrap()).unwrap();
        reads.submit_backup(crate::backup::READ_FAILED, read).unwrap();
        reached.recv_timeout(Duration::from_secs(30)).expect("the listing held between its steps");
        *began.lock().unwrap() = Some(Instant::now());
        // Goes on only once the retirement that follows has begun.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(go_tx);
        });
    });
    let _discard = DiscardRoot;
    let (code, err) = served_session(&site);
    let took = retiring.lock().unwrap().expect("the hook ran").elapsed();
    eprintln!("CONNECTED Backup listing at retirement: settled {took:?} after the hold\n{err}");
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("native database closed") && err.contains("installation released"), "{err}");
    assert!(!err.contains("read service still running") && !err.contains("retirement incomplete"), "{err}");
    assert!(took <= jobs::RETIREMENT_BUDGET, "within the one deadline: {took:?}");
    assert!(!contended(&site.root));
}

/// R11-02-R1 N3: a launch that fails once its child exists (here, its exit
/// cannot be watched) keeps the child in custody, kills its group, and
/// confirms that the group ended, within the one retirement standing the
/// failed startup records, before ownership is released and the release
/// confirmed. The child is never dropped unconfirmed, and nothing waits
/// without a deadline.
#[test]
fn a_launch_failing_after_its_child_exists_ends_the_group_before_release() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let marker = site.path("started");
    hook::arm_unwatched();
    let began = Instant::now();
    let script = format!("#!/bin/sh\ntouch {}\nsleep 60 &\nsleep 60\n", marker.display());
    let (code, err) = site.run_frontend(&script);
    let took = began.elapsed();
    let standing = super::standing().expect("the failed startup recorded the process's one standing");
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("cannot launch the frontend: cannot watch the frontend") && err.contains("it was killed"), "{err}");
    assert!(err.contains("frontend exited: signal 9") && err.contains("installation released"), "{err}");
    assert!(!err.contains("retirement incomplete") && !err.contains("frontend launched under installation ownership"), "{err}");
    assert!(took <= jobs::RETIREMENT_BUDGET + Duration::from_secs(1) && Instant::now() < standing.deadline + Duration::from_secs(1), "{took:?}");
    assert!(!contended(&site.root) && lifecycle::engine().is_none());
    eprintln!("CONNECTED failed launch ended in {took:?} (child started: {})", marker.exists());
}

/// One composition over `site` whose session completes the handshake, waits
/// until authentication is installed, then fails as an ordinary runtime
/// failure (a truncated frame, status 1): its status and diagnostics.
fn failed_session(site: &Site) -> (u8, String) {
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&hello()).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| site.run(reader));
        wait_for("authentication installed", || lifecycle::serve(|_, _| ()).is_some());
        // Two of a frame header's four bytes, then the input's end.
        writer.write_all(&[0, 0]).unwrap();
        drop(writer);
        let (code, _, err) = first.join().unwrap();
        (code, err)
    })
}

/// The process identifier a frontend script wrote to `pidfile`, once written.
fn leader(pidfile: &Path) -> libc::pid_t {
    wait_for("the frontend recorded its identifier", || std::fs::read_to_string(pidfile).is_ok_and(|text| text.ends_with('\n')));
    std::fs::read_to_string(pidfile).unwrap().trim().parse().unwrap()
}

/// Whether `pid` has exited and is not yet reaped.
fn exited_unreaped(pid: libc::pid_t) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')))
}

/// How many processes, zombies included, belong to process group `group`.
fn members(group: libc::pid_t) -> usize {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path().join("stat")).ok())
        .filter(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().nth(2)?.parse::<libc::pid_t>().ok())
                == Some(group)
        })
        .count()
}

/// Whether no process of group `group` remains.
fn group_gone(group: libc::pid_t) -> bool {
    // SAFETY: signal 0 only tests whether the group has a member.
    unsafe { libc::kill(-group, 0) != 0 && *libc::__errno_location() == libc::ESRCH }
}

/// A standing whose deadline has already passed.
fn expired() -> crate::jobs::Retirement {
    let now = Instant::now();
    crate::jobs::Retirement::new(now.checked_sub(Duration::from_secs(2)).unwrap(), now.checked_sub(Duration::from_secs(1)).unwrap())
}

/// A frontend alone in its group that records its identifier in `pidfile`.
fn recording(pidfile: &Path) -> String {
    format!("#!/bin/sh\necho $$ > {}\nexec sleep 60\n", pidfile.display())
}

/// A-D01 control: an ordinary runtime failure whose governed retirement is
/// confirmed keeps the ordinary failure status (1), is settled and releases.
#[test]
fn an_ordinary_failure_with_confirmed_governed_retirement_exits_1() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (code, err) = failed_session(&site);
    eprintln!("CONNECTED ordinary failure, confirmed retirement:\n{err}");
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("protocol session failed: truncated_message") && err.contains("native database closed"), "{err}");
    assert!(err.contains("installation released") && !err.contains("retirement incomplete") && !err.contains("takes precedence"), "{err}");
    assert!(!contended(&site.root) && lifecycle::engine().is_none());
}

/// A-D01 (A-R1-F01): an ordinary runtime failure (status 1) whose
/// application database closure is then left unconfirmed is incomplete
/// governed retirement: status 3, the earlier failure's diagnostics kept,
/// and the installation owned until the process exits.
#[test]
fn an_ordinary_failure_with_an_unconfirmed_database_closure_exits_incomplete() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    hook::arm_handover(|store| store.obstruct_close());
    let _discard = DiscardRoot;
    let (code, err) = failed_session(&site);
    eprintln!("CONNECTED ordinary failure, unconfirmed closure:\n{err}");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("protocol session failed: truncated_message"), "the earlier failure is kept: {err}");
    assert!(err.contains("native database close not confirmed: write owner close failed"), "{err}");
    assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{err}");
    assert!(err.contains("connected retirement is incomplete") && !err.contains("installation released"), "{err}");
    retained_until_exit(&site.root);
}

/// A-D01 (A-R1-F01): a frontend that ends abnormally (status 1) and leaves
/// a holder of the locked description outside its group: the release cannot
/// be confirmed, so the status is incomplete retirement (3), the abnormal
/// exit still reported.
#[test]
fn an_abnormal_frontend_exit_whose_release_cannot_be_confirmed_exits_incomplete() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let marker = site.path("escaped");
    let script = format!("#!/bin/sh\nsetsid sh -c 'touch {}; sleep 4' &\nwhile [ ! -e {} ]; do sleep 0.01; done\nkill -9 $$\n", marker.display(), marker.display());
    let (code, err) = site.run_frontend(&script);
    eprintln!("CONNECTED abnormal exit, surviving holder:\n{err}");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("frontend exited: signal 9") && err.contains("the frontend ended unexpectedly"), "the earlier failure is kept: {err}");
    assert!(err.contains("installation release not confirmed: its ownership is still held by a holder this process cannot identify"), "{err}");
    assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{err}");
    assert!(contended(&site.root), "the surviving holder keeps exclusion");
    wait_for("the surviving holder exits", || !contended(&site.root));
}

/// R11-02-R1 N3 control: a launch that fails after its script has started
/// descendants in its group keeps the whole group in custody, kills it,
/// confirms its end in time, then releases with the launch failure's
/// status (1).
#[test]
fn a_failed_launch_whose_script_started_descendants_ends_its_whole_group_and_releases() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let pidfile = site.path("leader");
    let seen = Arc::new(AtomicUsize::new(0));
    let (path, count) = (pidfile.clone(), Arc::clone(&seen));
    hook::arm_unwatched();
    hook::arm_at(&hook::BEFORE_UNWATCH, move || {
        let group = leader(&path);
        count.store(members(group), Ordering::SeqCst);
    });
    let script = format!("#!/bin/sh\nsleep 60 &\nsleep 60 &\necho $$ > {}\nsleep 60\n", pidfile.display());
    let (code, err) = site.run_frontend(&script);
    eprintln!("CONNECTED failed launch with descendants:\n{err}");
    let group = leader(&pidfile);
    assert!(seen.load(Ordering::SeqCst) >= 3, "the script and its descendants ran in its group before the failure: {}", seen.load(Ordering::SeqCst));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("cannot launch the frontend: cannot watch the frontend") && err.contains("frontend exited: signal 9"), "{err}");
    assert!(err.contains("installation released") && !err.contains("retirement incomplete"), "{err}");
    assert!(group_gone(group), "no member of the frontend's group remains");
    assert_eq!(super::custody(), (false, false));
    assert!(!contended(&site.root) && lifecycle::engine().is_none());
}

/// A-D01 (A-R1-F01) in the failed launch's cleanup: its group ends in time,
/// but a holder it started outside its group keeps the release unconfirmed:
/// incomplete retirement (3), not the launch failure's status (1).
#[test]
fn a_failed_launch_whose_release_cannot_be_confirmed_exits_incomplete() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (marker, pidfile) = (site.path("escaped"), site.path("leader"));
    let path = pidfile.clone();
    hook::arm_unwatched();
    hook::arm_at(&hook::BEFORE_UNWATCH, move || {
        leader(&path);
    });
    let script = format!(
        "#!/bin/sh\nsetsid sh -c 'touch {}; sleep 4' &\nwhile [ ! -e {} ]; do sleep 0.01; done\necho $$ > {}\nsleep 60\n",
        marker.display(),
        marker.display(),
        pidfile.display()
    );
    let (code, err) = site.run_frontend(&script);
    eprintln!("CONNECTED failed launch, surviving holder:\n{err}");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("cannot launch the frontend: cannot watch the frontend"), "the earlier failure is kept: {err}");
    assert!(err.contains("frontend exited: signal 9") && !err.contains("only after the retirement's deadline"), "its group ended in time: {err}");
    assert!(err.contains("installation release not confirmed: its ownership is still held by a holder this process cannot identify"), "{err}");
    assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{err}");
    assert!(group_gone(leader(&pidfile)) && super::custody() == (false, false), "{err}");
    assert!(contended(&site.root), "the surviving holder keeps exclusion");
    wait_for("the surviving holder exits", || !contended(&site.root));
}

/// Runs a composition whose launch fails, as its exit cannot be watched,
/// once its frontend (alone in its group) has started, under `standing`
/// recorded just before the launch. The first observation of the failed
/// launch's cleanup is held until the killed leader has exited and the
/// standing's deadline has passed, as a cleanup thread delayed across the
/// deadline is. Returns the status, the diagnostics, and whether the cleanup
/// began before the deadline.
fn failed_launch_observed_late(site: &Site, standing: crate::jobs::Retirement) -> (u8, String, bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let pidfile = site.path("leader");
    let began_in_time = Arc::new(AtomicBool::new(false));
    let (path, flag) = (pidfile.clone(), Arc::clone(&began_in_time));
    hook::arm_at(&hook::BEFORE_LAUNCH, move || {
        super::record(standing);
    });
    hook::arm_unwatched();
    let unwatch = pidfile.clone();
    hook::arm_at(&hook::BEFORE_UNWATCH, move || {
        leader(&unwatch);
    });
    hook::arm_at(&hook::BEFORE_CLEANUP_OBSERVATION, move || {
        let deadline = super::standing().unwrap().deadline;
        flag.store(Instant::now() < deadline, Ordering::SeqCst);
        let pid = leader(&path);
        wait_for("the killed leader exited", || exited_unreaped(pid));
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let (code, err) = site.run_frontend(&recording(&pidfile));
    (code, err, began_in_time.load(Ordering::SeqCst))
}

/// The diagnostics and standing of a failed launch whose group was confirmed
/// ended only after the deadline: an eventual end, never a timely one; the
/// installation stays owned until the process exits with incomplete
/// retirement (3), the launch failure still reported; the one standing is
/// the recorded one.
fn assert_ended_late(site: &Site, standing: crate::jobs::Retirement, code: u8, err: &str) {
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("cannot launch the frontend: cannot watch the frontend"), "the earlier failure is kept: {err}");
    assert!(err.contains("frontend exited: signal 9"), "{err}");
    assert!(err.contains("the frontend's process group was confirmed ended only after the retirement's deadline: it ended eventually, not in time"), "{err}");
    assert!(err.contains("the frontend's end was not confirmed by the retirement's deadline; the installation stays owned until this process exits"), "{err}");
    assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{err}");
    assert!(!err.contains("installation released"), "{err}");
    assert!(same(super::standing().unwrap(), standing), "no second deadline");
    // The group ended, so it left custody; the installation did not.
    assert_eq!(super::custody(), (false, true));
    assert!(contended(&site.root), "the installation stays owned");
    reset_stop();
    wait_for("exclusion ended with the process", || !contended(&site.root));
}

/// RET-01 (A-R1-F02): a failed launch whose cleanup begins under a standing
/// that has already expired cannot end in time, however soon its group is
/// then confirmed ended.
#[test]
fn a_failed_launch_under_an_already_expired_standing_exits_incomplete_once_its_group_ends() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let standing = expired();
    let (code, err, began_in_time) = failed_launch_observed_late(&site, standing);
    eprintln!("CONNECTED failed launch, already expired standing:\n{err}");
    assert!(!began_in_time);
    assert_ended_late(&site, standing, code, &err);
}

/// RET-01 (A-R1-F02): a failed launch whose cleanup begins within its
/// standing but confirms its group's end only after the deadline (the
/// cleanup delayed across it) reports an eventual end, never a timely one.
#[test]
fn a_failed_launch_whose_group_end_is_confirmed_after_the_deadline_exits_incomplete() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let now = Instant::now();
    let standing = crate::jobs::Retirement::new(now, now + Duration::from_secs(3));
    let (code, err, began_in_time) = failed_launch_observed_late(&site, standing);
    eprintln!("CONNECTED failed launch, end confirmed late:\n{err}");
    assert!(began_in_time, "the cleanup began within the standing");
    assert_ended_late(&site, standing, code, &err);
}

/// RET-01: a failed launch whose group is never confirmed ended (as with a
/// member that cannot be ended) stays in custody with the installation
/// owned until the process exits: incomplete retirement (3).
#[test]
fn a_failed_launch_whose_group_end_cannot_be_confirmed_stays_in_custody() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let standing = expired();
    hook::arm_at(&hook::BEFORE_LAUNCH, move || {
        super::record(standing);
    });
    hook::arm_unwatched();
    hook::arm_unended();
    let (code, err) = site.run_frontend(&recording(&site.path("leader")));
    eprintln!("CONNECTED failed launch, end unconfirmed:\n{err}");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("cannot launch the frontend: cannot watch the frontend"), "{err}");
    assert!(err.contains("the frontend's process group had not ended by the retirement's deadline; it stays in custody"), "{err}");
    assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{err}");
    assert!(!err.contains("installation released") && !err.contains("frontend exited"), "{err}");
    assert_eq!(super::custody(), (true, true), "the frontend and the installation stay in custody");
    assert!(contended(&site.root));
    reset_stop();
    wait_for("exclusion ended with the process", || !contended(&site.root));
}

/// RET-01 (A-R1-F02) in ordinary settlement: a retirement whose settlement
/// is confirmed only by a poll made after the deadline (the composition
/// delayed across it) is reported as eventual, releases nothing, and exits
/// with incomplete retirement (3), never success.
#[test]
fn a_settlement_confirmed_only_after_the_deadline_exits_incomplete_and_releases_nothing() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    hook::arm_settlement(|timing| {
        while Instant::now() < timing.deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let _discard = DiscardRoot;
    let (code, err) = served_session(&site);
    eprintln!("CONNECTED settlement confirmed late:\n{err}");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("job engine settled") && err.contains("native database closed") && err.contains("authentication was ready"), "{err}");
    assert!(err.contains("connected retirement settled only after its deadline, eventually and not in time"), "{err}");
    assert!(!err.contains("installation released") && !err.contains("takes precedence"), "{err}");
    assert!(contended(&site.root), "the installation stays owned");
    drop(lifecycle::discard().expect("the installation kept by the root"));
    wait_for("exclusion ended with the root", || !contended(&site.root));
}

/// Holds the calling thread until `deadline` has passed, as work delayed
/// across it would be.
fn past(deadline: Instant) {
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What a release hook saw: the standing it was given, whether it ran before
/// that standing's deadline, and whether this process still retained the
/// installation and its root was contended when it ran.
type Crossing = Arc<Mutex<Option<(crate::jobs::Retirement, bool, (bool, bool))>>>;

/// A release hook that records what it saw, then, if `delay`, holds the
/// composition until the standing's deadline has passed.
fn crossing(root: &Path, delay: bool) -> (Crossing, impl FnOnce(crate::jobs::Retirement) + Send + 'static) {
    let seen: Crossing = Arc::default();
    let (record, root) = (Arc::clone(&seen), root.to_owned());
    let work = move |timing: crate::jobs::Retirement| {
        let in_time = Instant::now() < timing.deadline;
        let held = (super::custody().1, contended(&root));
        if delay {
            past(timing.deadline);
        }
        *record.lock().unwrap() = Some((timing, in_time, held));
    };
    (seen, work)
}

fn crossed(seen: &Crossing) -> (crate::jobs::Retirement, bool, (bool, bool)) {
    seen.lock().unwrap().take().expect("the release hook ran")
}

const KEPT_LATE: &str = "the retirement's deadline passed before this process relinquished the installation; it is kept, not released late, and stays owned until this process exits; retirement incomplete";
const CONFIRMED_LATE: &str = "this process relinquished the installation, but a fresh acquisition confirmed it free only after the retirement's deadline: it became available eventually, not in time; retirement incomplete";

/// A-C1-R1-F01 (RET-01) in ordinary settlement: settlement is observed
/// eligible in time and the release branch entered, but the composition is
/// delayed across the deadline before it relinquishes the installation. The
/// installation is kept, not released late: still owned by this process
/// until it exits, and the status is incomplete retirement (3), not success.
#[test]
fn a_timely_settlement_whose_release_boundary_is_reached_late_keeps_the_installation_owned() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (seen, work) = crossing(&site.root, true);
    hook::arm_relinquishment(work);
    let _discard = DiscardRoot;
    let (code, err) = served_session(&site);
    eprintln!("CONNECTED release boundary reached late:\n{err}");
    let (timing, in_time, held) = crossed(&seen);
    assert!(in_time, "settlement was observed eligible before the deadline");
    assert_eq!(held, (false, true), "this process still held the installation at its release boundary");
    assert!(same(timing, super::standing().unwrap()), "the one recorded standing governs the release");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("job engine settled") && err.contains("native database closed") && err.contains("authentication was ready"), "{err}");
    assert!(!err.contains("settled only after its deadline") && !err.contains("did not settle"), "settlement itself was timely: {err}");
    assert!(err.contains(KEPT_LATE), "{err}");
    assert!(!err.contains("installation released") && !err.contains(CONFIRMED_LATE) && !err.contains("takes precedence"), "{err}");
    assert_eq!(super::custody(), (false, true), "the installation is retained by this process");
    assert!(contended(&site.root), "the installation stays owned");
    assert!(lifecycle::engine().is_none());
    reset_stop();
    wait_for("exclusion ended with the process", || !contended(&site.root));
}

/// A-C1-R1-F01 (RET-01): the installation is relinquished in time, but the
/// fresh acquisition confirming its release completes only after the
/// deadline. That shows the installation eventually available, never a
/// timely retirement: status 3, reported as a late confirmation, and never
/// as ownership this process still holds.
#[test]
fn a_release_confirmed_only_after_the_deadline_exits_incomplete_without_claiming_ownership() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (seen, work) = crossing(&site.root, true);
    hook::arm_confirmation(work);
    let _discard = DiscardRoot;
    let (code, err) = served_session(&site);
    eprintln!("CONNECTED release confirmed late:\n{err}");
    let (timing, in_time, held) = crossed(&seen);
    assert!(in_time, "the installation was relinquished before the deadline");
    assert_eq!(held, (false, false), "relinquished: neither retained nor held by anyone");
    assert!(same(timing, super::standing().unwrap()), "the one recorded standing governs the confirmation");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("native database closed") && err.contains("authentication was ready"), "{err}");
    assert!(err.contains(CONFIRMED_LATE), "{err}");
    assert!(!err.contains("installation released") && !err.contains("stays owned") && !err.contains(KEPT_LATE), "{err}");
    assert!(!err.contains("takes precedence"), "{err}");
    assert_eq!(super::custody(), (false, false), "nothing is retained: ownership was relinquished");
    assert!(!contended(&site.root) && lifecycle::engine().is_none(), "the installation is available");
}

/// A-D01 with A-C1-R1-F01: an ordinary runtime failure (status 1) whose
/// release is confirmed only after the deadline is incomplete retirement:
/// status 3 takes precedence, and the original failure's diagnostics stay.
#[test]
fn an_ordinary_failure_whose_release_is_confirmed_late_exits_incomplete() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let (seen, work) = crossing(&site.root, true);
    hook::arm_confirmation(work);
    let _discard = DiscardRoot;
    let (code, err) = failed_session(&site);
    eprintln!("CONNECTED ordinary failure, release confirmed late:\n{err}");
    let (timing, in_time, held) = crossed(&seen);
    assert!(in_time && held == (false, false), "relinquished in time");
    assert!(same(timing, super::standing().unwrap()));
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("protocol session failed: truncated_message"), "the earlier failure is kept: {err}");
    assert!(err.contains(CONFIRMED_LATE), "{err}");
    assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{err}");
    assert!(!err.contains("installation released") && !err.contains(KEPT_LATE), "{err}");
    assert_eq!(super::custody(), (false, false));
    assert!(!contended(&site.root));
}

/// A-C1-R1-F01 in the failed launch's cleanup: its frontend's group is
/// confirmed ended in time within the standing recorded before the launch,
/// but the release boundary, or the confirming acquisition, is reached only
/// after that standing's deadline. The same standing governs: status 3 over
/// the launch failure's 1, its diagnostics kept; an installation reached
/// late is kept owned, one relinquished in time but confirmed late is not
/// claimed as owned.
#[test]
fn a_failed_launch_ended_in_time_whose_release_crosses_the_deadline_exits_incomplete() {
    let _turn = turn();
    for at in ["release boundary", "confirmation"] {
        reset_stop();
        let site = Site::over(Harness::new(true));
        let pidfile = site.path("leader");
        let now = Instant::now();
        let standing = crate::jobs::Retirement::new(now, now + Duration::from_secs(5));
        hook::arm_at(&hook::BEFORE_LAUNCH, move || {
            super::record(standing);
        });
        hook::arm_unwatched();
        let unwatch = pidfile.clone();
        hook::arm_at(&hook::BEFORE_UNWATCH, move || {
            leader(&unwatch);
        });
        let (seen, work) = crossing(&site.root, true);
        if at == "release boundary" {
            hook::arm_relinquishment(work);
        } else {
            hook::arm_confirmation(work);
        }
        let (code, err) = site.run_frontend(&recording(&pidfile));
        eprintln!("CONNECTED failed launch, {at} reached late:\n{err}");
        let (timing, in_time, held) = crossed(&seen);
        assert!(in_time, "{at}: the cleanup ended the frontend in time");
        assert!(same(timing, standing) && same(super::standing().unwrap(), standing), "{at}: the one recorded standing governs");
        assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{at}: {err}");
        assert!(err.contains("cannot launch the frontend: cannot watch the frontend"), "{at}: the earlier failure is kept: {err}");
        assert!(err.contains("frontend exited: signal 9") && !err.contains("it ended eventually, not in time"), "{at}: its group ended in time: {err}");
        assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{at}: {err}");
        assert!(!err.contains("installation released"), "{at}: {err}");
        assert!(group_gone(leader(&pidfile)), "{at}: no member of the frontend's group remains");
        if at == "release boundary" {
            assert_eq!(held, (false, true), "{err}");
            assert!(err.contains(KEPT_LATE) && !err.contains(CONFIRMED_LATE), "{err}");
            assert_eq!(super::custody(), (false, true), "the installation is retained by this process");
            assert!(contended(&site.root), "the installation stays owned");
            reset_stop();
            wait_for("exclusion ended with the process", || !contended(&site.root));
        } else {
            assert_eq!(held, (false, false), "{err}");
            assert!(err.contains(CONFIRMED_LATE) && !err.contains(KEPT_LATE) && !err.contains("stays owned"), "{err}");
            assert_eq!(super::custody(), (false, false), "nothing is retained: ownership was relinquished");
            assert!(!contended(&site.root));
        }
    }
}

/// A-C1-R1-F01 in the interrupted startup: a stop whose standing has already
/// expired is found before the frontend is launched. The store closes under
/// confirmation, but that cannot erase the expiry: the installation is kept,
/// not released late, and the status is incomplete retirement (3), never the
/// ordinary startup failure's (1).
#[test]
fn a_startup_refused_before_the_launch_under_an_expired_standing_exits_incomplete() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let standing = expired();
    hook::arm(move || {
        super::record(standing);
    });
    let pidfile = site.path("leader");
    let (code, err) = site.run_frontend(&recording(&pidfile));
    eprintln!("CONNECTED startup refused under an expired standing:\n{err}");
    assert_eq!(code, crate::INCOMPLETE_RETIREMENT, "{err}");
    assert!(err.contains("stopped before the frontend was launched") && err.contains("native database closed"), "{err}");
    assert!(err.contains(KEPT_LATE), "{err}");
    assert!(err.contains("incomplete retirement takes precedence over the earlier failure (status 1)"), "{err}");
    assert!(!err.contains("frontend launched") && !err.contains("installation released") && !pidfile.exists(), "{err}");
    assert!(same(super::standing().unwrap(), standing), "no second deadline");
    assert_eq!(super::custody(), (false, true), "the installation is retained by this process");
    assert!(contended(&site.root), "the installation stays owned");
    reset_stop();
    wait_for("exclusion ended with the process", || !contended(&site.root));
}

/// A-D01 controls through the corrected release: a retirement released and
/// confirmed within its standing exits 0, and an ordinary runtime failure
/// whose governed retirement is so confirmed exits 1. Both release
/// boundaries ran in time.
#[test]
fn a_release_confirmed_within_the_standing_keeps_the_success_or_ordinary_failure_status() {
    let _turn = turn();
    for (name, expected) in [("served", 0), ("failed", 1)] {
        reset_stop();
        let site = Site::over(Harness::new(true));
        let (boundary, work) = crossing(&site.root, false);
        hook::arm_relinquishment(work);
        let (confirmation, work) = crossing(&site.root, false);
        hook::arm_confirmation(work);
        let _discard = DiscardRoot;
        let (code, err) = if name == "served" { served_session(&site) } else { failed_session(&site) };
        eprintln!("CONNECTED {name}, release confirmed in time:\n{err}");
        let ((at_boundary, in_time, held), (at_confirmation, confirmed_in_time, released)) = (crossed(&boundary), crossed(&confirmation));
        assert!(in_time && held == (false, true) && confirmed_in_time && released == (false, false), "{name}");
        assert!(same(at_boundary, at_confirmation) && same(at_boundary, super::standing().unwrap()), "{name}");
        assert_eq!(code, expected, "{name}: {err}");
        assert!(err.contains("installation released") && !err.contains("retirement incomplete") && !err.contains("takes precedence"), "{name}: {err}");
        assert_eq!(super::custody(), (false, false), "{name}");
        assert!(!contended(&site.root) && lifecycle::engine().is_none(), "{name}");
    }
}

/// A-D01 control in the interrupted startup: a stop whose standing is still
/// in force, found before the frontend is launched, is the ordinary startup
/// failure (1), released and confirmed within that standing.
#[test]
fn a_startup_refused_before_the_launch_within_its_standing_exits_1_and_releases() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    hook::arm(|| {
        let now = Instant::now();
        super::record(crate::jobs::Retirement::new(now, now + jobs::RETIREMENT_BUDGET));
    });
    let pidfile = site.path("leader");
    let (code, err) = site.run_frontend(&recording(&pidfile));
    eprintln!("CONNECTED startup refused within its standing:\n{err}");
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("stopped before the frontend was launched") && err.contains("native database closed"), "{err}");
    assert!(err.contains("installation released") && !err.contains("retirement incomplete") && !err.contains("takes precedence"), "{err}");
    assert!(!err.contains("frontend launched") && !pidfile.exists(), "{err}");
    assert_eq!(super::custody(), (false, false));
    assert!(!contended(&site.root) && lifecycle::engine().is_none());
}

/// NAA-WP7-C-D11 within connected lifecycle ownership: the application
/// database's logical identity is preserved exactly through the deployment's
/// startup (the native initializer over the repository's migrations, the
/// reserved workspace binding), service, retirement and a restart. Startup
/// never enrolls a missing identity (D11.3: only the confirmed replacement
/// preflight does) and never replaces or normalizes a malformed one.
#[test]
fn connected_lifecycle_preserves_the_logical_database_identity_and_never_enrolls() {
    use crate::persistence::identity::{self, DatabaseIdentity, IDENTITY_KEY, Standing as IdentityStanding};
    use crate::persistence::initialize::{self, Creation, Installation as Candidate};
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let stored = |database: &Path| -> (Result<IdentityStanding, identity::Invalid>, Option<String>) {
        let conn = rusqlite::Connection::open(database).unwrap();
        let standing = identity::read(&conn).unwrap();
        let text = conn
            .query_row("SELECT value FROM app_meta WHERE key = ?1", [IDENTITY_KEY], |row| row.get::<_, String>(0))
            .ok();
        (standing, text)
    };
    let established = DatabaseIdentity::generate().unwrap();
    let cases: [(&str, Option<String>); 3] = [
        ("established", Some(established.hex().as_str().to_owned())),
        ("absent", None),
        ("malformed", Some("not-an-identity".to_owned())),
    ];
    for (name, value) in cases {
        let database = site.path(&format!("{name}.db"));
        // A reserved workspace binds to one database.
        let projects = site.scratch.subdir(&format!("projects-{name}"));
        initialize::initialize(&database, &migrations, Creation::Authorized, Candidate::Authorized).unwrap();
        if let Some(value) = &value {
            let conn = rusqlite::Connection::open(&database).unwrap();
            conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", [IDENTITY_KEY, value.as_str()]).unwrap();
        }
        let before = stored(&database);
        let runs = if name == "established" { 2 } else { 1 };
        for run in 0..runs {
            // Each run is a new process in a deployment; here, one process
            // clears the stop state an earlier composition recorded.
            reset_stop();
            let (reader, mut writer) = io::pipe().unwrap();
            writer.write_all(&hello()).unwrap();
            let (code, err) = std::thread::scope(|scope| {
                let first = scope.spawn(|| {
                    let configuration = Configuration {
                        installation: &site.root,
                        database: &database,
                        generation: Generation::Initialized(&migrations),
                        projects: &projects,
                        managed: Vec::new(),
                        codec: (&site.codec, &site.codec),
                        settings: Settings::default(),
                        backup_retention: 10,
            debug_logs: false,
            scan_interval: None,
                        prepared: None,
                        legacy_adoption: LegacyAdoption::Dormant,
                    };
                    let (mut out, mut err) = (Vec::new(), Vec::new());
                    let mut input = reader;
                    let client = Client::Ends(Ends { input: &mut input, out: &mut out, stdio: false });
                    let code = serve(configuration, program(), client, &mut err);
                    (code, String::from_utf8_lossy(&err).into_owned())
                });
                // A composition that refuses startup ends by itself and says why.
                wait_for("authentication installed or startup ended", || {
                    first.is_finished() || lifecycle::serve(|_, _| ()).is_some()
                });
                drop(writer);
                first.join().unwrap()
            });
            assert_eq!(code, 0, "{name} run {run}: {err}");
            assert!(err.contains("native database closed") && err.contains("installation released"), "{name} run {run}: {err}");
            assert!(!contended(&site.root), "{name} run {run}");
            assert_eq!(stored(&database), before, "{name} run {run}: the identity is unchanged");
        }
        let expected = match name {
            "established" => (Ok(IdentityStanding::Established(established)), value),
            "absent" => (Ok(IdentityStanding::Absent), None),
            _ => (Err(identity::Invalid), value),
        };
        assert_eq!(stored(&database), expected, "{name}");
    }
}

/// Prepares the installation of the connected authentication qualification
/// (`tests/native-qualification/connected-authentication.mjs`) in this process's
/// temporary directory and leaves it there: an enabled installation whose
/// credential has the outgoing writer's parameters, the application
/// database initialized from the repository's migrations inside the
/// installation root, and a projects root. Prints one `DEPLOYMENT_SITE`
/// JSON line.
#[test]
#[ignore = "prepares the connected authentication qualification's installation"]
fn deployment_site() {
    use crate::persistence::initialize::{self, Creation, Installation as Candidate};
    let harness = Harness::hashed(heavy_hash(1 << 14, 8, 1, crate::authentication::service_tests::PASSWORD));
    let root = harness.root().to_owned();
    let database = root.join("creatorcrate.db");
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let initialized = initialize::initialize(&database, &migrations, Creation::Authorized, Candidate::Authorized).unwrap();
    let projects = root.parent().unwrap().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let described = json!({
        "root": root,
        "database": database,
        "generation": initialized.generation,
        "projects": projects,
        "migrations": migrations,
    });
    println!("DEPLOYMENT_SITE {described}");
    // The fixture's disposable storage, not this test, removes it.
    std::mem::forget(harness);
}

/// The deployment's composition starts with the legacy recovery records left
/// where the application reads them; one that takes them over does so once,
/// before it serves, and a later start finds nothing. A failure to adopt
/// never refuses a start.
#[test]
fn startup_adopts_legacy_records_only_where_the_composition_takes_them_over() {
    let _turn = turn();
    let mut site = Site::over(Harness::new(true));
    site.database = crate::persistence::tests::application_database(&site.scratch, "legacy.db", Some(SCHEMA));
    let query = |sql: &str| -> i64 { rusqlite::Connection::open(&site.database).unwrap().query_row(sql, [], |row| row.get(0)).unwrap() };
    let owned = || {
        (
            query("SELECT (SELECT count(*) FROM processing_recovery_mutation_groups) + (SELECT count(*) FROM app_meta WHERE key LIKE 'processing.recovery%')"),
            query("SELECT count(*) FROM native_operations WHERE origin = 'legacy'"),
        )
    };
    rusqlite::Connection::open(&site.database)
        .unwrap()
        .execute_batch(
            "INSERT INTO projects (id, title, slug, status, project_type) VALUES (5, 'p', 'p', 'tbd', 'images');
             INSERT INTO processing_recovery_mutation_groups
                 (group_id, project_id, operation, run_id, checkpoint, checkpoint_at, created_at, updated_at)
                 VALUES ('00000001-0000-4000-8000-000000000001', 5, 'convert', 'run', 'replace', '2026-11-20T10:00:00.000Z',
                         '2026-11-20T10:00:00.000Z', '2026-11-20T10:00:00.000Z');
             INSERT INTO app_meta (key, value) VALUES
                 ('processing.recovery_required.v1.project.5', '{\"version\":1,\"since\":\"2026-11-20T10:00:00.000Z\",\"hold\":\"h\"}');",
        )
        .unwrap();
    let run = |legacy_adoption: LegacyAdoption| {
        reset_stop();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let configuration = Configuration { legacy_adoption, ..site.configuration(GENERATION) };
        let client = Client::Ends(Ends { input: &mut io::empty(), out: &mut out, stdio: false });
        let code = serve(configuration, program(), client, &mut err);
        (code, String::from_utf8_lossy(&err).into_owned())
    };

    assert_eq!(site.configuration(GENERATION).legacy_adoption, LegacyAdoption::Dormant);
    let (_, err) = run(LegacyAdoption::Dormant);
    assert!(err.contains("native database closed") && !err.contains("legacy recovery records"), "{err}");
    assert_eq!(owned(), (2, 0), "a dormant start changes no legacy record");

    let fail = "CREATE TRIGGER fail BEFORE DELETE ON processing_recovery_mutation_groups BEGIN SELECT RAISE(ABORT, 'refused'); END";
    rusqlite::Connection::open(&site.database).unwrap().execute_batch(fail).unwrap();
    let (_, err) = run(LegacyAdoption::Active);
    assert!(err.contains("stay under legacy ownership until the next start") && err.contains("installation released"), "{err}");
    assert_eq!(owned(), (2, 0));
    rusqlite::Connection::open(&site.database).unwrap().execute_batch("DROP TRIGGER fail").unwrap();

    let (_, err) = run(LegacyAdoption::Active);
    assert!(err.contains("legacy recovery records: 1 groups and 0 gates adopted"), "{err}");
    assert_eq!(owned(), (0, 1));
    let (_, err) = run(LegacyAdoption::Active);
    assert!(!err.contains("legacy recovery records"), "{err}");
    assert_eq!(owned(), (0, 1));
}

/// An unsettled Restore's retained original beside the application database
/// refuses startup under the installation's ownership, which is then
/// released; nothing is opened, selected, repaired or removed. An unused
/// stage of an earlier process is only reported.
#[test]
fn unsettled_restore_material_refuses_startup_unchanged() {
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let parent = site.database.parent().unwrap();
    let residue = parent.join(format!("{}0001", crate::restore::DIRECTORY_PREFIX));
    std::fs::create_dir(&residue).unwrap();
    std::fs::write(residue.join("stage.sqlite"), b"stage").unwrap();
    let material = parent.join(format!("{}0002", crate::restore::DIRECTORY_PREFIX));
    std::fs::create_dir(&material).unwrap();
    std::fs::write(material.join("original.sqlite"), b"original").unwrap();
    let before = std::fs::read(&site.database).unwrap();
    let (code, out, err) = site.run(io::empty());
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("an unused Restore stage") && err.contains("an interrupted or unsettled database Restore") && out.is_empty(), "{err}");
    assert_eq!(std::fs::read(material.join("original.sqlite")).unwrap(), b"original");
    assert_eq!(std::fs::read(residue.join("stage.sqlite")).unwrap(), b"stage");
    assert_eq!(std::fs::read(&site.database).unwrap(), before);
    assert!(!site.bound() && !contended(&site.root) && lifecycle::engine().is_none());
}

/// A Restore directory whose contents cannot be examined may hold an
/// unsettled Restore's original: startup refuses it, never taking it for
/// residue, and leaves it and the database unchanged.
#[test]
fn unexaminable_restore_material_refuses_startup_unchanged() {
    use std::os::unix::fs::PermissionsExt as _;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: permissions do not bind the superuser");
        return;
    }
    let _turn = turn();
    let site = Site::over(Harness::new(true));
    let parent = site.database.parent().unwrap();
    let material = parent.join(format!("{}0003", crate::restore::DIRECTORY_PREFIX));
    std::fs::create_dir(&material).unwrap();
    std::fs::write(material.join("original.sqlite"), b"original").unwrap();
    std::fs::set_permissions(&material, std::fs::Permissions::from_mode(0o000)).unwrap();
    let before = std::fs::read(&site.database).unwrap();
    let (code, out, err) = site.run(io::empty());
    std::fs::set_permissions(&material, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("cannot be examined for Restore material") && !err.contains("an unused Restore stage") && out.is_empty(), "{err}");
    assert_eq!(std::fs::read(material.join("original.sqlite")).unwrap(), b"original");
    assert_eq!(std::fs::read(&site.database).unwrap(), before);
    assert!(!site.bound() && !contended(&site.root) && lifecycle::engine().is_none());
}
