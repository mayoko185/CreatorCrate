//! Focused tests of the connected composition itself (`connected::serve`,
//! the function the `--serve` entrypoint runs): installation ownership
//! before examination and mutation, authority establishment (an interrupted
//! conversion rolled forward, unestablished installations refused
//! unchanged), the startup examination and the installation-specific ledger,
//! readiness and the refusal of premature operation, competing authority,
//! retirement during partial establishment, ordinary failure settlement and
//! checked, confirmed release. The covered frontend runs as a real child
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

#[test]
fn an_installation_without_established_authentication_is_refused_unchanged() {
    let _turn = turn();
    let scratch = Scratch::new();
    let root = scratch.subdir("app");
    let site = Site::with(None, root.clone());
    let (code, _, err) = site.run(io::empty());
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("established only by the operator's explicit initialization command") && err.contains("nothing was provisioned"), "{err}");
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

/// An installation the operator's command initialized is served by
/// ordinary startup with no further confirmation, its application database
/// the one the command created; an interrupted initialization is refused
/// unchanged, launching no frontend.
#[test]
fn an_operator_initialized_installation_is_served_and_an_interrupted_one_refused() {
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
    // Interrupted: refused, nothing changed, no frontend.
    let scratch = Scratch::new();
    let root = scratch.subdir("app");
    let site = Site::with(None, root.clone());
    let database = root.join("creatorcrate.db");
    stop::arm(stop::Stop::AfterIntent);
    assert!(initialize(&root, &database, &scratch.path.join("none")).is_err());
    assert_eq!(standing(&root), Standing::InterruptedPreparation(Origin::Provisioning));
    let marker = site.path("launched");
    let script = site.path("frontend.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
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
    };
    let code = serve(served, program(), client, &mut err);
    let err = String::from_utf8_lossy(&err).into_owned();
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("initialization was interrupted") && err.contains("nothing was changed"), "{err}");
    assert!(!marker.exists() && !database.exists() && !contended(&root));
    assert_eq!(standing(&root), Standing::InterruptedPreparation(Origin::Provisioning));

    // Completed by the command, then served without confirmation.
    let completed = initialize(&root, &database, &scratch.path.join("none")).unwrap();
    assert!(completed.completed);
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

/// Prepares the installation of the Rust-led deployment qualification
/// (`tests/native-qualification/rust-led-deployment.mjs`) in this process's
/// temporary directory and leaves it there: an enabled installation whose
/// credential has the outgoing writer's parameters, the application
/// database initialized from the repository's migrations inside the
/// installation root, and a projects root. Prints one `DEPLOYMENT_SITE`
/// JSON line.
#[test]
#[ignore = "prepares the Rust-led deployment qualification's installation"]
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
