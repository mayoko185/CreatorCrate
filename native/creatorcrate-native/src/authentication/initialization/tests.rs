//! Initialization: positive authority over a genuinely new installation
//! only, durable consumption, accurate classification and completion of an
//! interrupted initialization, refusal of everything else unchanged, and
//! (ignored unless the fixture names the release worker) the actual command
//! and the deployment entrypoint's direct initialization across process
//! boundaries.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::stop::{self, Stop};
use super::{InitializationError, Initialized, Obstacle, Request, initialize};
use crate::authentication::evidence::{self, Evidence};
use crate::authentication::tests::fault::{self, Fault};
use crate::authentication::{AuthError, Installation, Origin, Standing, allocation};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::InstallationOwnership;
use crate::persistence::initialize::{self, Creation, Installation as Candidate};

fn migrations() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations")
}

/// An installation root, its application database inside it and a projects
/// root beside it, none of which exists beyond the empty root.
struct Site {
    scratch: Scratch,
    root: PathBuf,
    database: PathBuf,
    projects: PathBuf,
}

impl Site {
    fn new() -> Site {
        let scratch = Scratch::new();
        let root = scratch.subdir("app");
        let database = root.join("creatorcrate.db");
        let projects = scratch.path.join("projects");
        Site { scratch, root, database, projects }
    }

    fn initialize(&self) -> Result<Initialized, InitializationError> {
        let installation = Installation::establish(&self.root, &[]).unwrap();
        let mut create_database = || {
            initialize::initialize(&self.database, &migrations(), Creation::Authorized, Candidate::Authorized)
                .map(drop)
                .map_err(|error| initialize::report::failure_line(&error))
        };
        let request = Request { database: &self.database, projects: &self.projects, create_database: &mut create_database };
        initialize(&installation, request)
    }

    fn standing(&self) -> Standing {
        Installation::establish(&self.root, &[]).unwrap().standing().unwrap()
    }

    /// Every name beneath the root and the projects root, sorted.
    fn listing(&self) -> Vec<String> {
        let mut names = Vec::new();
        for directory in [&self.root, &self.projects] {
            if let Ok(entries) = std::fs::read_dir(directory) {
                names.extend(entries.map(|entry| entry.unwrap().path().display().to_string()));
            }
        }
        names.sort();
        names
    }

    fn preparing(&self) -> (crate::authentication::Identity, crate::authentication::Identity) {
        let installation = Installation::establish(&self.root, &[]).unwrap();
        match evidence::read(&installation.root).unwrap() {
            Some((Evidence::Preparing { installation, store, origin: Origin::Provisioning }, _)) => (installation, store),
            other => panic!("not a provisioning's preparing evidence: {other:?}"),
        }
    }
}

/// The installation the command established: its evidence names its
/// store, whose authority is disabled with a fresh pepper, and the startup
/// examination admits it with no further confirmation.
fn assert_initialized(site: &Site, initialized: Initialized) {
    assert_eq!(site.standing(), Standing::Established { installation: initialized.installation, store: initialized.store });
    let installation = Installation::establish(&site.root, &[]).unwrap();
    let store = installation.open().unwrap();
    let authority = store.opened_authority();
    assert!(!authority.enabled && authority.operator_username.is_none() && authority.session_secret.is_none());
    assert!(authority.csrf_pepper.len() == 64 && authority.csrf_pepper.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    store.close().unwrap();
    allocation::examine(&installation).expect("ordinary startup examination admits it");
    drop(installation);
    let store = crate::persistence::Store::open(&site.database).expect("the application database exists and is admitted");
    store.close().unwrap();
}

#[test]
fn an_explicitly_authorized_new_installation_is_initialized_once() {
    let site = Site::new();
    assert_eq!(site.standing(), Standing::Absent);
    let initialized = site.initialize().unwrap();
    assert!(!initialized.completed);
    assert_initialized(&site, initialized);

    // The authority was consumed: a repetition changes nothing.
    let before = site.listing();
    let refused = site.initialize().unwrap_err();
    assert!(matches!(refused, InitializationError::Standing(Standing::Established { .. })), "{refused}");
    assert!(refused.to_string().contains("already initialized"), "{refused}");
    assert_eq!(site.listing(), before);

    // Two initializations of different installations have their own identities and peppers.
    let other = Site::new();
    let second = other.initialize().unwrap();
    assert_ne!(second.installation, initialized.installation);
}

#[test]
fn an_empty_projects_root_beneath_or_beside_the_root_is_pristine() {
    let site = Site::new();
    std::fs::create_dir(&site.projects).unwrap();
    assert_initialized(&site, site.initialize().unwrap());

    let scratch = Scratch::new();
    let root = scratch.subdir("app");
    let inside = Site { database: root.join("c.db"), projects: root.join("projects"), root, scratch };
    std::fs::create_dir(&inside.projects).unwrap();
    assert_initialized(&inside, inside.initialize().unwrap());
}

/// A new installation may use an existing artwork library: files and
/// directories no installation manages, beside or beneath the root, are
/// left exactly as they were.
#[test]
fn an_existing_artwork_library_is_initialized_over_unchanged() {
    let library = |site: &Site| {
        std::fs::create_dir_all(site.projects.join("Comic One").join("pages")).unwrap();
        std::fs::write(site.projects.join("Comic One").join("pages").join("001.png"), b"png").unwrap();
        std::fs::write(site.projects.join("cover.jpg"), b"jpg").unwrap();
        std::fs::write(site.projects.join(".DS_Store"), b"").unwrap();
    };
    let contents = |site: &Site| {
        let mut found = Vec::new();
        let mut pending = vec![site.projects.clone()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path.clone());
                    found.push((path, Vec::new()));
                } else {
                    found.push((path.clone(), std::fs::read(&path).unwrap()));
                }
            }
        }
        found.sort();
        found
    };
    let site = Site::new();
    library(&site);
    let before = contents(&site);
    assert_initialized(&site, site.initialize().unwrap());
    assert_eq!(contents(&site), before, "the library is left as it was");

    let scratch = Scratch::new();
    let root = scratch.subdir("app");
    let inside = Site { database: root.join("c.db"), projects: root.join("projects"), root, scratch };
    library(&inside);
    let before = contents(&inside);
    assert_initialized(&inside, inside.initialize().unwrap());
    assert_eq!(contents(&inside), before);
}

/// Absence alone authorizes nothing: whatever contradicts a genuinely new
/// installation refuses the command before anything changes.
#[test]
fn an_installation_that_is_not_genuinely_new_is_refused_unchanged() {
    let check = |site: &Site, expected: &dyn Fn(&InitializationError) -> bool| {
        let before = site.listing();
        let refused = site.initialize().unwrap_err();
        assert!(expected(&refused), "{refused:?}");
        assert_eq!(site.listing(), before, "nothing changed: {refused}");
        assert!(InstallationOwnership::acquire(&site.root).is_ok(), "ownership released");
    };

    // A stray entry of the root (also one a lost volume leaves behind).
    let site = Site::new();
    std::fs::write(site.root.join("notes.txt"), b"x").unwrap();
    check(&site, &|e| matches!(e, InitializationError::NotPristine(Obstacle::RootEntry(name)) if name == "notes.txt"));

    // An application database (outside the root too), or its companion.
    for name in ["elsewhere.db", "elsewhere.db-wal"] {
        let mut site = Site::new();
        site.database = site.scratch.path.join("elsewhere.db");
        std::fs::write(site.scratch.path.join(name), b"").unwrap();
        check(&site, &|e| matches!(e, InitializationError::NotPristine(Obstacle::Database(_))));
    }

    // Another installation's projects: its application data lost or not
    // mounted. An owned project directory, the reserved native workspace or
    // an application staging entry, whatever artwork lies beside them.
    for (entry, marker) in [("7-project", true), (".creatorcrate-native", false), (".CreatorCrate-watermark-x", false)] {
        let site = Site::new();
        std::fs::create_dir_all(site.projects.join(entry)).unwrap();
        std::fs::write(site.projects.join("artwork.png"), b"png").unwrap();
        if marker {
            std::fs::write(site.projects.join(entry).join(".creatorcrate-owner"), b"creatorcrate-owner/1 x\n").unwrap();
        }
        check(&site, &|e| matches!(e, InitializationError::NotPristine(Obstacle::ApplicationContent(name)) if name == entry));
    }
    let site = Site::new();
    std::fs::write(&site.projects, b"").unwrap();
    check(&site, &|e| matches!(e, InitializationError::NotPristine(Obstacle::Projects)));

    // An outgoing authentication file: never initialized over.
    let site = Site::new();
    std::fs::write(site.root.join("auth-enablement.json"), b"not the record").unwrap();
    check(&site, &|e| matches!(e, InitializationError::Standing(Standing::Ambiguous(_)) | InitializationError::Storage(_)));

    // Storage without evidence, and an evidence publication remnant.
    let site = Site::new();
    std::fs::create_dir(site.root.join("authentication")).unwrap();
    std::fs::set_permissions(site.root.join("authentication"), std::fs::Permissions::from_mode(0o700)).unwrap();
    check(&site, &|e| matches!(e, InitializationError::Standing(Standing::Ambiguous(_))));
    let site = Site::new();
    std::fs::write(site.root.join(".authentication-lifecycle.json.1.tmp"), b"").unwrap();
    check(&site, &|e| matches!(e, InitializationError::Standing(Standing::Ambiguous(_))));

    // Established authority that was lost is WP7's reconstruction, never this.
    let site = Site::new();
    site.initialize().unwrap();
    std::fs::remove_dir_all(site.root.join("authentication")).unwrap();
    assert!(matches!(site.standing(), Standing::AuthorityLost { .. }));
    check(&site, &|e| matches!(e, InitializationError::Standing(Standing::AuthorityLost { .. })));

    // Damaged evidence.
    let site = Site::new();
    std::fs::write(site.root.join("authentication-lifecycle.json"), b"{}").unwrap();
    std::fs::set_permissions(site.root.join("authentication-lifecycle.json"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let before = site.listing();
    assert!(matches!(site.initialize().unwrap_err(), InitializationError::Storage(_)));
    assert_eq!(site.listing(), before);

    // Another holder of the installation: refused before anything is examined.
    let site = Site::new();
    let held = InstallationOwnership::acquire(&site.root).unwrap();
    assert!(Installation::establish(&site.root, &[]).is_err());
    drop(held);
    assert_eq!(site.standing(), Standing::Absent);
}

/// Each interruption leaves an incomplete initialization that standing
/// classifies, that the command alone completes under the same identities,
/// and after which ordinary startup proceeds.
#[test]
fn an_interrupted_initialization_is_classified_and_completed_by_the_command() {
    let stops: [(&str, Box<dyn Fn()>); 3] = [
        ("after intent", Box::new(|| stop::arm(Stop::AfterIntent))),
        ("after database", Box::new(|| stop::arm(Stop::AfterDatabase))),
        ("after establishing", Box::new(|| fault::arm(Fault::StopAfterEstablishing))),
    ];
    for (at, arm) in stops {
        let site = Site::new();
        arm();
        let interrupted = site.initialize().unwrap_err();
        assert!(
            matches!(interrupted, InitializationError::Interrupted(_) | InitializationError::Storage(AuthError::Simulated)),
            "{at}: {interrupted:?}"
        );
        assert_eq!(site.standing(), Standing::InterruptedPreparation(Origin::Provisioning), "{at}");
        let (installation, store) = site.preparing();

        let completed = site.initialize().unwrap();
        assert!(completed.completed, "{at}");
        assert_eq!((completed.installation, completed.store), (installation, store), "{at}: the same attempt");
        assert_initialized(&site, completed);
    }
}

/// What the interrupted attempt did not create is never removed: an
/// unidentified store or a stray entry refuses its completion unchanged.
#[test]
fn an_interrupted_initialization_with_foreign_content_is_left_as_it_is() {
    let site = Site::new();
    fault::arm(Fault::StopAfterEstablishing);
    site.initialize().unwrap_err();
    // Replace the attempt's store by one that is not positively its own.
    let directory = site.root.join("authentication");
    std::fs::write(directory.join("authority.sqlite3"), vec![7u8; 4096]).unwrap();
    let before = site.listing();
    let bytes = std::fs::read(directory.join("authority.sqlite3")).unwrap();
    assert!(matches!(site.initialize().unwrap_err(), InitializationError::Unidentified));
    assert_eq!(site.listing(), before);
    assert_eq!(std::fs::read(directory.join("authority.sqlite3")).unwrap(), bytes, "left as it is");

    let site = Site::new();
    stop::arm(Stop::AfterIntent);
    site.initialize().unwrap_err();
    std::fs::write(site.root.join("operator-credential.json"), b"{}").unwrap();
    let before = site.listing();
    let refused = site.initialize().unwrap_err();
    assert!(matches!(&refused, InitializationError::NotPristine(Obstacle::RootEntry(name)) if name == "operator-credential.json"), "{refused:?}");
    assert_eq!(site.listing(), before);
    assert_eq!(site.standing(), Standing::InterruptedPreparation(Origin::Provisioning));
}

/// The new authority's reservation is that authority's own approved
/// allocation: the connection and its standing bytes fit it.
#[test]
fn the_initialization_reserves_within_the_new_authority_allocation() {
    use crate::authentication::service::standing_bytes;
    use crate::authentication::store::Sizes;
    let octets = 32 + 32 + 8 + 64;
    let facts = allocation::InstallationFacts { sizes: Sizes { authority: octets, ..Sizes::default() }, installed: 0 };
    let calculated = allocation::Allocation::calculate(facts, 1).unwrap();
    let opening = allocation::CONNECTION_BYTES + standing_bytes(octets);
    assert!(opening <= calculated.terms.standing, "{opening} within the standing term {}", calculated.terms.standing);
    let held = allocation::held(facts, opening).unwrap();
    drop(held);
    // The established installation examines to the same facts.
    let site = Site::new();
    site.initialize().unwrap();
    let installation = Installation::establish(&site.root, &[]).unwrap();
    let examined = allocation::examine(&installation).unwrap();
    assert_eq!(examined.sizes.authority, octets);
    assert_eq!(examined.installed, 0);
    eprintln!("INITIALIZATION reservation bytes={opening} allocation total={:?}", calculated.total_bytes());
}

/// The release worker's deployment entrypoint and operator command, as
/// separate processes. Ordinary startup initializes a fresh installation
/// directly, over an existing empty root and over an absent one, and
/// launches the frontend at once; a later start initializes nothing and
/// keeps the authority; and an interrupted initialization is completed by
/// ordinary startup. The operator command, kept for administrative use,
/// refuses a competing owner, initializes once and then refuses.
/// Needs `CREATORCRATE_CONNECTED_WORKER`.
#[test]
#[ignore = "runs the release worker; the fixture names it"]
fn the_operator_command_and_startup_across_processes() {
    let worker = PathBuf::from(std::env::var_os("CREATORCRATE_CONNECTED_WORKER").expect("CREATORCRATE_CONNECTED_WORKER"));
    let site = Site::new();
    std::fs::create_dir(&site.projects).unwrap();
    std::fs::write(site.projects.join("artwork.png"), b"artwork").unwrap();
    let marker = site.scratch.path.join("launched");
    let frontend = site.scratch.path.join("frontend.sh");
    std::fs::write(&frontend, format!("#!/bin/sh\ntouch {}\nsleep 2\nexit 0\n", marker.display())).unwrap();
    std::fs::set_permissions(&frontend, std::fs::Permissions::from_mode(0o755)).unwrap();
    let initialize = |site: &Site| worker_run(&worker, site, &["--initialize-installation".as_ref(), site.root.as_os_str(), migrations().as_os_str()]);
    let sh = Path::new("/bin/sh");
    let migrations = migrations();
    let serve_args = [OsStr::new("--serve"), sh.as_os_str(), frontend.as_os_str(), frontend.as_os_str(), migrations.as_os_str()];
    let serve = |site: &Site| worker_run(&worker, site, &serve_args);

    // A fresh installation is initialized by ordinary startup and served at once.
    let (code, text) = serve(&site);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("initializing a new installation") && text.contains("frontend launched"), "{text}");
    assert!(text.contains("authentication was ready") && text.contains("installation released"), "{text}");
    assert!(marker.exists(), "the frontend launched after establishment");
    let established = site.standing();
    assert!(matches!(established, Standing::Established { .. }));
    assert_eq!(std::fs::read(site.projects.join("artwork.png")).unwrap(), b"artwork");

    // A later start initializes nothing and keeps the authority; the command refuses.
    std::fs::remove_file(&marker).unwrap();
    let (code, text) = serve(&site);
    assert_eq!(code, Some(0), "{text}");
    assert!(marker.exists() && !text.contains("new installation"), "{text}");
    assert_eq!(site.standing(), established);
    let (code, text) = initialize(&site);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("already initialized"), "{text}");

    // An absent root (a new application volume) is created and initialized.
    let absent = Site::new();
    std::fs::remove_dir(&absent.root).unwrap();
    std::fs::create_dir(&absent.projects).unwrap();
    std::fs::remove_file(&marker).unwrap();
    let (code, text) = serve(&absent);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("initializing a new installation") && marker.exists(), "{text}");
    assert!(matches!(absent.standing(), Standing::Established { .. }));

    // The administrative command: a competing owner (this process) refuses
    // it unchanged; it initializes once and then refuses.
    let admin = Site::new();
    let held = InstallationOwnership::acquire(&admin.root).unwrap();
    let (code, text) = initialize(&admin);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("cannot own the installation"), "{text}");
    drop(held);
    assert!(admin.listing().is_empty());
    let (code, text) = initialize(&admin);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("initialized: installation"), "{text}");
    let (code, text) = initialize(&admin);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("already initialized"), "{text}");

    // An interrupted initialization is completed by ordinary startup.
    let interrupted = Site::new();
    std::fs::create_dir(&interrupted.projects).unwrap();
    std::fs::remove_file(&marker).unwrap();
    stop::arm(Stop::AfterDatabase);
    interrupted.initialize().unwrap_err();
    assert_eq!(interrupted.standing(), Standing::InterruptedPreparation(Origin::Provisioning));
    let (code, text) = serve(&interrupted);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("the interrupted initialization was completed") && !text.contains("initializing a new installation"), "{text}");
    assert!(marker.exists());
    assert!(matches!(interrupted.standing(), Standing::Established { .. }));
}

/// Runs the release worker with `args` in `site`'s configuration (its own
/// temporary directory, outside the installation root); its exit status and
/// output.
fn worker_run(worker: &Path, site: &Site, args: &[&OsStr]) -> (Option<i32>, String) {
    let temporary = site.scratch.path.join("tmp");
    std::fs::create_dir_all(&temporary).unwrap();
    let output = Command::new(worker)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("TMPDIR", &temporary)
        .env("APP_DATA_ROOT", &site.root)
        .env("DATABASE_PATH", &site.database)
        .env("PROJECTS_ROOT", &site.projects)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    eprintln!("PROCESS {:?} -> {:?}\n{text}", args.first(), output.status.code());
    (output.status.code(), text)
}
