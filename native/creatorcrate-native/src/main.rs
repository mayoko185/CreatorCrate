use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::process::ExitCode;

#[cfg(test)]
mod allocations;
#[cfg(target_os = "linux")]
mod archive;
#[cfg(target_os = "linux")]
mod assets;
#[cfg(target_os = "linux")]
mod backup;
#[cfg(target_os = "linux")]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "a fresh conversion and the web adoption of authentication have no composition yet")
)]
mod authentication;
#[cfg(target_os = "linux")]
mod catalogue;
#[cfg(target_os = "linux")]
mod category;
#[cfg(target_os = "linux")]
mod changes;
#[cfg(target_os = "linux")]
mod codec;
#[cfg(target_os = "linux")]
mod connected;
#[cfg(target_os = "linux")]
mod convert;
#[cfg(target_os = "linux")]
mod covers;
#[cfg(target_os = "linux")]
mod creations;
#[cfg(target_os = "linux")]
mod health;
#[cfg(target_os = "linux")]
mod helper;
mod notifications;
#[cfg(target_os = "linux")]
mod observations;
#[cfg(target_os = "linux")]
mod publications;
#[cfg(target_os = "linux")]
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until native effects are recorded"))]
mod durable;
#[cfg(target_os = "linux")]
mod effects_qualification;
#[cfg(target_os = "linux")]
mod elevation;
#[cfg(target_os = "linux")]
mod filesystem;
#[cfg(target_os = "linux")]
mod fs_qualification;
#[cfg(target_os = "linux")]
mod generated;
#[cfg(target_os = "linux")]
mod installation_ownership;
// Off Linux the job engine has no workload, so parts of it are unused.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod jobs;
#[cfg(target_os = "linux")]
mod issuance;
#[cfg(target_os = "linux")]
mod krita;
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "borrowing through the root (`serve`) awaits its web adoption")]
mod lifecycle;
#[cfg(target_os = "linux")]
mod migration;
#[cfg(target_os = "linux")]
mod ownership;
#[cfg(target_os = "linux")]
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until native effects are recorded"))]
mod persistence;
mod presets;
#[cfg(target_os = "linux")]
mod projects;
mod protocol;
#[cfg(target_os = "linux")]
mod read_qualification;
#[cfg(target_os = "linux")]
mod reads;
#[cfg(target_os = "linux")]
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until native effects are recorded"))]
mod recovery;
#[cfg(target_os = "linux")]
mod restore;
#[cfg(target_os = "linux")]
mod scan;
#[cfg(target_os = "linux")]
mod reports;
#[cfg(target_os = "linux")]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "its accounting is used only by the resumable Archive staging, which is not activated")
)]
mod specification;
#[cfg(target_os = "linux")]
mod staging;
#[cfg(target_os = "linux")]
mod text;
#[cfg(target_os = "linux")]
mod watermark;
#[cfg(all(test, target_os = "linux"))]
mod diagnostics_tests;

const NAME: &str = "creatorcrate-native-worker";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGET: &str = env!("CREATORCRATE_NATIVE_TARGET");
const RUSTC: &str = env!("CREATORCRATE_NATIVE_RUSTC");
const PROFILE: &str = env!("CREATORCRATE_NATIVE_PROFILE");
/// Private mode for CreatorCrate's own Node.js process; deliberately absent
/// from the usage text because it is not an operator interface.
const PROTOCOL_FLAG: &str = "--protocol-stdio";
/// Follows the protocol flag, with an input root and a workspace root, to
/// compose the explicit job-qualification session: a job engine with the
/// initial qualification limits and the private staging workload, authorized
/// for those two disposable directories only. Not an operator interface, so
/// absent from the usage text; ordinary protocol sessions have no job engine.
#[cfg(target_os = "linux")]
const JOBS_FLAG: &str = "--qualify-jobs";
/// Optionally follows the two job roots, with the Node.js executable and the
/// codec adapter script, to add the codec and the `archive` and `watermark`
/// workloads to that session. Not an operator interface either.
#[cfg(target_os = "linux")]
const CODEC_FLAG: &str = "--codec";
/// Follows the job roots (and the codec, when present), with the application
/// database and the database generation the session is started for, to give
/// that session the native effect store. The store is opened before the
/// handshake and closed only after the job engine has settled; the session's
/// exit, which its client confirms, is what proves that no native connection
/// to that database remains. Not an operator interface either.
#[cfg(target_os = "linux")]
const DATABASE_FLAG: &str = "--database";
/// Follows the database and its generation, with the projects root, the
/// native workspace area and the root label of project directories, to
/// compose the recovery qualification session: the `recovery` capability
/// over that database and those roots only. Not an operator interface either.
#[cfg(target_os = "linux")]
const RECOVERY_FLAG: &str = "--recovery";
/// Follows the protocol flag, with the application database, its generation,
/// the projects root, the Node.js executable and the codec adapter script, to
/// compose the production worker: the approved production limits, every job
/// gated, the recovery capability over the reserved native workspace of the
/// projects root that the database owns, and the codec. No qualification workload. Dormant: nothing
/// in the application starts it. Not an operator interface either.
#[cfg(target_os = "linux")]
const PRODUCTION_FLAG: &str = "--production";
/// The Rust-led deployment entrypoint (NAA-R11-02-DEP-01 Option T2), with
/// the Node.js executable, the web frontend's script, the codec adapter
/// script and the application's migration directory, all absolute, and
/// configured by the environment the web frontend reads: `APP_DATA_ROOT`,
/// `DATABASE_PATH` and `PROJECTS_ROOT` (absolute) and `SESSION_TTL_HOURS`
/// (24 when unset, as the frontend's default). It owns the installation,
/// establishes authentication, composes the production worker with the
/// native authentication authority and launches the frontend covered by its
/// ownership (`connected`). It is the application's only launcher, and its
/// composition adopts the legacy recovery records.
#[cfg(target_os = "linux")]
const SERVE_FLAG: &str = "--serve";
/// The operator's explicit one-time initialization of a genuinely new
/// installation (NAA-R11-02-DEP-03), kept for administrative use: ordinary
/// startup initializes a fresh installation itself through the same
/// initialization (DBF-L4-WP2B-C-C2). Followed by the installation root it is
/// meant for, which must be the configured `APP_DATA_ROOT`, and the
/// application's migration directory, both absolute; configured by the same
/// environment as [`SERVE_FLAG`] (`APP_DATA_ROOT`, `DATABASE_PATH`,
/// `PROJECTS_ROOT`). It owns the installation, creates the application
/// database and provisions authentication (disabled, a fresh pepper), or
/// completes an interrupted initialization, and refuses anything else
/// (`authentication::initialization`), as startup does.
#[cfg(target_os = "linux")]
const INITIALIZE_INSTALLATION_FLAG: &str = "--initialize-installation";
/// The operator's explicit one-time offline conversion of an existing
/// installation (NAA-R11-02-DEP-04 Option A), followed by the installation
/// root it is meant for, which must be the configured `APP_DATA_ROOT`, and
/// the operator's three confirmations (`authentication::handoff`), in any
/// order: the outgoing deployment has terminated, its automatic or competing
/// restart is prevented, and the installation is exclusively available.
/// Configured by the same environment as [`SERVE_FLAG`]. It owns the
/// installation, examines and accounts the outgoing authority and converts
/// it, or recovers an interrupted conversion, verifies the native authority,
/// and refuses anything else. Startup never runs it.
#[cfg(target_os = "linux")]
const CONVERT_INSTALLATION_FLAG: &str = "--convert-installation";
/// The operator's offline migration of an existing installation's
/// application data to the approved storage (NAA-QUAL-D02), followed by the
/// existing installation root, the new installation root, which must be the
/// configured `APP_DATA_ROOT` and must not exist yet, and the same three
/// confirmations as [`CONVERT_INSTALLATION_FLAG`], in any order; configured
/// by the same environment as [`SERVE_FLAG`], the application database
/// located within each root as `DATABASE_PATH` is within `APP_DATA_ROOT`.
/// It owns the existing installation, qualifies the destination storage,
/// copies and verifies the complete installation and publishes it in one
/// no-replace rename (`migration`). The existing installation is never
/// changed. Startup never runs it.
#[cfg(target_os = "linux")]
const MIGRATE_INSTALLATION_FLAG: &str = "--migrate-installation";
/// The operator's offline pepper recovery export (NAA-WP7-A-D06), followed by
/// the installation root it is for, which must be the configured
/// `APP_DATA_ROOT`, then the export file and the key file to create, all
/// absolute; configured by the same environment as [`SERVE_FLAG`]. It owns
/// the installation, reads the pepper through the checked store opening,
/// migrates version-1 lifecycle evidence to version 2, publishes the key and
/// then the export exclusively, verifies both independently and reports one
/// nonsecret JSON line (`authentication::recovery::export`). Startup never
/// runs it.
#[cfg(target_os = "linux")]
const EXPORT_RECOVERY_FLAG: &str = "--export-pepper-recovery";
/// The operator's read-only emergency recovery examination (NAA-WP7-B-D01),
/// followed by the installation root (the configured `APP_DATA_ROOT`), the
/// export file and the key file, all absolute; configured by the same
/// environment as [`SERVE_FLAG`]. It owns the installation, classifies it,
/// opens the material against the trusted lifecycle evidence and reports
/// one nonsecret JSON line: for eligible damaged authority the consequences
/// and the reconstruction reference, for healthy authority whether the
/// material recovers exactly the operational pepper
/// (`authentication::reconstruction`). Nothing is changed. Startup never
/// runs it.
#[cfg(target_os = "linux")]
const EXAMINE_RECOVERY_FLAG: &str = "--examine-authentication-recovery";
/// The operator's emergency authentication reconstruction (NAA-WP7-B-D01 to
/// D08), followed by the same three paths and the options of
/// [`RECONSTRUCTION_OPTIONS`]; it repeats the examination, requires every
/// supplied reference to equal the one recomputed, and replaces damaged
/// authority with a fresh one holding the recovered original pepper, or
/// resumes an interrupted reconstruction. Startup never runs it, and it
/// restarts nothing.
#[cfg(target_os = "linux")]
const RECONSTRUCT_FLAG: &str = "--reconstruct-authentication";
#[cfg(target_os = "linux")]
const RECONSTRUCTION_OPTIONS: &str = "--mode <enabled|disabled> --acknowledge-authority-loss <reference> --confirm-reconstruction <reference> [--confirm-disabled-authentication <reference>] [--operator-username <name>]";
/// The operator's read-only emergency credential reset examination
/// (NAA-WP7-B2-D04), followed by the installation root (the configured
/// `APP_DATA_ROOT`, absolute); configured by the same environment as
/// [`SERVE_FLAG`]. It owns the installation, examines it strictly read-only
/// and reports one nonsecret JSON line: for healthy enabled authority the
/// retained operator username, the consequences and the reset reference
/// (`authentication::reset`). Nothing is changed. Startup never runs it.
#[cfg(target_os = "linux")]
const EXAMINE_RESET_FLAG: &str = "--examine-authentication-reset";
/// The operator's emergency credential reset (NAA-WP7-B2-D01 to D06),
/// followed by the installation root and the options of [`RESET_OPTIONS`];
/// it repeats the examination, requires both references to equal the one
/// recomputed, reads the new password from the controlling terminal and
/// replaces the credential, the session-signing secret and every session in
/// one transaction, authentication staying enabled. Startup never runs it,
/// and it restarts nothing.
#[cfg(target_os = "linux")]
const RESET_FLAG: &str = "--reset-authentication-credentials";
#[cfg(target_os = "linux")]
const RESET_OPTIONS: &str = "--acknowledge-session-invalidation <reference> --confirm-credential-reset <reference>";
/// The operator's read-only irrecoverable-pepper examination
/// (NAA-WP7-C-D01), followed by the installation root (the configured
/// `APP_DATA_ROOT`, absolute); configured by the same environment as
/// [`SERVE_FLAG`]. It owns the installation, examines its authority strictly
/// read-only and the application database read-only and immutable, and
/// reports one nonsecret JSON line: the observed condition, the aggregate
/// creation-operation accounting, the consequences and, where eligible, the
/// replacement reference (`authentication::pepper_loss`). Nothing is
/// changed. Startup never runs it.
#[cfg(target_os = "linux")]
const EXAMINE_PEPPER_LOSS_FLAG: &str = "--examine-pepper-loss";
/// The operator's irrecoverable-pepper replacement (NAA-WP7-C-D01 to D10),
/// followed by the installation root and the options of
/// [`PEPPER_REPLACEMENT_OPTIONS`] in any order; it repeats the examination,
/// requires every supplied reference to equal the one recomputed, and
/// replaces damaged authority whose pepper the operator declares
/// irrecoverable with fresh authority under a fresh pepper, or resumes an
/// interrupted replacement. Startup never runs it, and it restarts nothing.
#[cfg(target_os = "linux")]
const REPLACE_PEPPER_FLAG: &str = "--replace-lost-pepper";
/// The installation operator commands, which never run with root privileges
/// ([`elevation::operator`]).
#[cfg(target_os = "linux")]
const OPERATOR_FLAGS: [&str; 10] = [
    INITIALIZE_INSTALLATION_FLAG,
    CONVERT_INSTALLATION_FLAG,
    MIGRATE_INSTALLATION_FLAG,
    EXPORT_RECOVERY_FLAG,
    EXAMINE_RECOVERY_FLAG,
    RECONSTRUCT_FLAG,
    EXAMINE_RESET_FLAG,
    RESET_FLAG,
    EXAMINE_PEPPER_LOSS_FLAG,
    REPLACE_PEPPER_FLAG,
];
#[cfg(target_os = "linux")]
const PEPPER_REPLACEMENT_OPTIONS: &str = "--mode <enabled|disabled> --declare-pepper-irrecoverable <reference> --acknowledge-ownership-loss <reference> --confirm-pepper-replacement <reference> [--confirm-disabled-authentication <reference>] [--operator-username <name>] [--close-unexecuted-creation-operations <reference>]";
/// Followed by the application database, the migration directory, `create`
/// or `existing` (whether a missing database may be created) and
/// `install-candidate` or `existing-candidate` (whether an absent candidate
/// schema may be installed), initializes the database
/// (`persistence::initialize`) and reports the outcome as one JSON line on
/// stdout: exit status 0 once the Store admits the initialized database, 1
/// otherwise, with a failure line bounded by `initialize::report`. Its
/// caller owns the installation exclusively while it runs.
/// Dormant: nothing in the application starts it. Not an operator interface,
/// so absent from the usage text.
#[cfg(target_os = "linux")]
const INITIALIZE_FLAG: &str = "--initialize-database";
/// Native effect write adapter for the mixed-process SQLite qualification;
/// not an operator interface, so absent from the usage text.
#[cfg(target_os = "linux")]
const EFFECTS_FLAG: &str = "--qualify-effects";
/// The native Convert and prompt edit against disposable storage (`convert::qualification`);
/// not an operator interface, so absent from the usage text. No session of the
/// application reaches it.
#[cfg(target_os = "linux")]
const QUALIFY_CONVERT_FLAG: &str = "--qualify-convert";
#[cfg(target_os = "linux")]
const QUALIFY_FS_FLAG: &str = "--qualify-filesystem";
#[cfg(target_os = "linux")]
const LARGE_FILE_FLAG: &str = "--large-file-bytes";
/// Controlled blocking operation used only by the Node responsiveness
/// qualification; not an operator interface, so absent from the usage text.
#[cfg(target_os = "linux")]
const BLOCKING_READ_FLAG: &str = "--qualify-blocking-read";
/// Ranged-read and decoder-input feasibility adapters for the Node
/// qualification suite; not operator interfaces, so absent from the usage text.
#[cfg(target_os = "linux")]
const RANGE_READ_FLAG: &str = "--qualify-range-read";
#[cfg(target_os = "linux")]
const DECODER_INPUT_FLAG: &str = "--qualify-decoder-input";
const IDENTITY: protocol::Identity = protocol::Identity {
    name: NAME,
    version: VERSION,
    target: TARGET,
    profile: PROFILE,
};

fn version_line() -> String {
    format!("{NAME} {VERSION}")
}

fn build_info() -> String {
    format!(
        "{}\ntarget: {TARGET}\nprofile: {PROFILE}\nrustc: {RUSTC}\n",
        version_line()
    )
}

fn usage() -> String {
    #[cfg(target_os = "linux")]
    let qualify = format!(
        " | {INITIALIZE_INSTALLATION_FLAG} <app-data-root> <migrations> | {CONVERT_INSTALLATION_FLAG} <app-data-root> {0} | {MIGRATE_INSTALLATION_FLAG} <existing-app-data-root> <app-data-root> {0} | {EXPORT_RECOVERY_FLAG} <app-data-root> <export-file> <key-file> | {EXAMINE_RECOVERY_FLAG} <app-data-root> <export-file> <key-file> | {RECONSTRUCT_FLAG} <app-data-root> <export-file> <key-file> {RECONSTRUCTION_OPTIONS} | {EXAMINE_RESET_FLAG} <app-data-root> | {RESET_FLAG} <app-data-root> {RESET_OPTIONS} | {EXAMINE_PEPPER_LOSS_FLAG} <app-data-root> | {REPLACE_PEPPER_FLAG} <app-data-root> {PEPPER_REPLACEMENT_OPTIONS} | {QUALIFY_FS_FLAG} <disposable-directory> [{LARGE_FILE_FLAG} <n>]",
        authentication::handoff::CONFIRMATIONS.join(" ")
    );
    #[cfg(not(target_os = "linux"))]
    let qualify = "";
    format!("usage: {NAME} --version | --build-info{qualify}\n")
}

/// Parses the optional large-file size, a positive decimal byte count.
#[cfg(target_os = "linux")]
fn large_file_bytes(size: &OsString) -> Option<u64> {
    size.to_str()?.parse::<u64>().ok().filter(|n| *n > 0)
}

/// The managed Backups kept after each Backup (`BACKUP_RETENTION_COUNT`), as
/// the web frontend accepts it: a canonical non-negative decimal integer
/// (`0` or no leading zero) within JavaScript's safe integers; zero keeps
/// all.
#[cfg(target_os = "linux")]
fn backup_retention(count: &OsString) -> Option<u64> {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    let count = count.to_str()?;
    let canonical = count == "0" || (count.bytes().all(|b| b.is_ascii_digit()) && !count.starts_with('0') && !count.is_empty());
    count.parse::<u64>().ok().filter(|n| canonical && *n <= MAX_SAFE_INTEGER)
}

/// Whether the application's log keeps records of the level `debug`
/// (`PERSIST_DEBUG_LOGS`), as the web frontend reads it: `true` or `false`,
/// whatever their case and the space around them.
#[cfg(target_os = "linux")]
fn persist_debug_logs(value: &OsString) -> Option<bool> {
    match persistence::category::management::js_trim(value.to_str()?).to_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The most minutes between two scans the session does by itself: what the web
/// frontend's own timer, which scans the projects, can wait.
#[cfg(target_os = "linux")]
const MAX_SCAN_MINUTES: u64 = i32::MAX as u64 / 60_000;

/// How often the session scans by itself (`AUTO_SCAN_INTERVAL_MINUTES`), as the
/// web frontend reads it: never where nothing is said, and `None` for what is
/// no whole number of minutes it accepts.
#[cfg(target_os = "linux")]
fn scan_interval(value: Option<&OsString>) -> Option<Option<std::time::Duration>> {
    let Some(value) = value else { return Some(None) };
    let digits = value.to_str().filter(|text| !text.starts_with('0') && text.bytes().all(|byte| byte.is_ascii_digit()))?;
    let minutes = digits.parse::<u64>().ok().filter(|minutes| (1..=MAX_SCAN_MINUTES).contains(minutes))?;
    Some(Some(std::time::Duration::from_secs(minutes * 60)))
}

/// The session lifetime of [`CONNECTED_FLAG`]: whole hours within the
/// range `SESSION_TTL_HOURS` accepts.
#[cfg(target_os = "linux")]
fn session_settings(hours: &OsString) -> Option<authentication::service::Settings> {
    let hours = hours.to_str()?;
    if hours.is_empty() || !hours.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    authentication::service::Settings::new(hours.parse().ok()?)
}

/// Runs the deployment entrypoint ([`SERVE_FLAG`]) with the paths
/// `[node, script, adapter, migrations]` and the configuration `variable`
/// reads. An unusable configuration is a usage error (2) before anything is
/// owned or started. Started with root privileges, the process then prepares
/// the internal application root and irrevocably reduces itself to the
/// runtime account ([`elevation::serve`]) while it is still single-threaded;
/// nothing below ever runs elevated. Termination signals are blocked on the
/// calling (main) thread before any other thread exists, so every thread
/// inherits the block, and one thread receives them and begins the governed
/// stop ([`connected::stop`]).
#[cfg(target_os = "linux")]
fn deployment(
    [node, script, adapter, migrations]: [&Path; 4],
    variable: &dyn Fn(&str) -> Option<OsString>,
    err: &mut (impl Write + Send),
) -> u8 {
    let configured = |name: &str| variable(name).filter(|value| !value.is_empty());
    let absolute = |name: &str| configured(name).map(std::path::PathBuf::from).filter(|path| path.is_absolute());
    let (Some(root), Some(database), Some(projects)) = (absolute("APP_DATA_ROOT"), absolute("DATABASE_PATH"), absolute("PROJECTS_ROOT")) else {
        let _ = writeln!(err, "{NAME}: APP_DATA_ROOT, DATABASE_PATH and PROJECTS_ROOT must be absolute paths");
        return 2;
    };
    let hours = configured("SESSION_TTL_HOURS").unwrap_or_else(|| OsString::from("24"));
    let Some(settings) = session_settings(&hours) else {
        let _ = writeln!(err, "{NAME}: SESSION_TTL_HOURS must be a whole number of hours from 1 to 720");
        return 2;
    };
    let retention = configured("BACKUP_RETENTION_COUNT").unwrap_or_else(|| OsString::from("10"));
    let Some(backup_retention) = backup_retention(&retention) else {
        let _ = writeln!(err, "{NAME}: BACKUP_RETENTION_COUNT must be a non-negative integer (0 disables automatic pruning)");
        return 2;
    };
    let debug = configured("PERSIST_DEBUG_LOGS").unwrap_or_else(|| OsString::from("false"));
    let Some(debug_logs) = persist_debug_logs(&debug) else {
        let _ = writeln!(err, "{NAME}: PERSIST_DEBUG_LOGS must be true or false");
        return 2;
    };
    let Some(scan_interval) = scan_interval(configured("AUTO_SCAN_INTERVAL_MINUTES").as_ref()) else {
        let _ = writeln!(err, "{NAME}: AUTO_SCAN_INTERVAL_MINUTES must be empty or a positive whole number of minutes no greater than {MAX_SCAN_MINUTES}");
        return 2;
    };
    if ![node, script, adapter, migrations].iter().all(|path| path.is_absolute()) {
        let _ = write!(err, "{}", usage());
        return 2;
    }
    let prepared = match elevation::serve(&root, &projects, err) {
        Ok(prepared) => prepared,
        Err(code) => return code,
    };
    let managed = managed_paths(&root);
    if let Err(e) = receive_termination() {
        let _ = writeln!(err, "{NAME}: cannot receive termination signals: {e}");
        return 1;
    }
    // Orphaned members of the frontend's process group become this
    // process's children (as they would of PID 1 in a container), so their
    // exit can be confirmed and reaped (`installation_ownership::frontend`).
    // SAFETY: prctl with integer arguments only.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1 as libc::c_ulong) } != 0 {
        let _ = writeln!(err, "{NAME}: cannot become the frontend's reaper: {}", io::Error::last_os_error());
        return 1;
    }
    let program = match authentication::service::worker_program() {
        Ok(program) => program,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot name the credential computation program: {e}");
            return 1;
        }
    };
    let configuration = connected::Configuration {
        installation: &root,
        database: &database,
        generation: connected::Generation::Initialized(migrations),
        projects: &projects,
        managed,
        codec: (node, adapter),
        settings,
        backup_retention,
        debug_logs,
        scan_interval,
        prepared,
        // The application presents adopted records and hands over what its
        // finished processing writers leave.
        legacy_adoption: recovery::legacy::adoption::LegacyAdoption::Active,
    };
    let frontend = connected::FrontendProgram { node, script };
    connected::serve(configuration, program, connected::Client::<io::Empty, io::Sink>::Frontend(frontend), err)
}

/// The installation's other configured storage locations, as the web
/// frontend derives them from `APP_DATA_ROOT` (`root`), and the temporary
/// directory: kept away from the reserved authentication names.
#[cfg(target_os = "linux")]
fn managed_paths(root: &Path) -> Vec<authentication::ManagedPath> {
    [
        (authentication::ManagedRole::Backups, root.join("backups")),
        (authentication::ManagedRole::Previews, root.join("previews")),
        (authentication::ManagedRole::ManagedAssets, root.join("assets")),
        (authentication::ManagedRole::Temporary, env::temp_dir()),
    ]
    .into_iter()
    .map(|(role, path)| authentication::ManagedPath { role, path })
    .collect()
}

/// The installation an operator command is for.
#[cfg(target_os = "linux")]
struct OperatorConfiguration {
    root: std::path::PathBuf,
    database: std::path::PathBuf,
    projects: std::path::PathBuf,
    /// Every configured storage location, kept away from the reserved
    /// authentication names.
    paths: Vec<authentication::ManagedPath>,
}

/// The configuration `variable` reads for an operator command whose
/// `arguments` must be absolute and whose `named` installation root must be
/// the configured `APP_DATA_ROOT` exactly, so the operator's authority is for
/// the storage the deployment uses. `None` once the usage error is reported,
/// `what` naming what was not done.
#[cfg(target_os = "linux")]
fn operator_configuration(
    arguments: &[&Path],
    named: &Path,
    what: &str,
    variable: &dyn Fn(&str) -> Option<OsString>,
    err: &mut impl Write,
) -> io::Result<Option<OperatorConfiguration>> {
    let configured = |name: &str| variable(name).filter(|value| !value.is_empty());
    let absolute = |name: &str| configured(name).map(std::path::PathBuf::from).filter(|path| path.is_absolute());
    let (Some(root), Some(database), Some(projects)) = (absolute("APP_DATA_ROOT"), absolute("DATABASE_PATH"), absolute("PROJECTS_ROOT")) else {
        writeln!(err, "{NAME}: APP_DATA_ROOT, DATABASE_PATH and PROJECTS_ROOT must be absolute paths")?;
        return Ok(None);
    };
    if !arguments.iter().all(|path| path.is_absolute()) {
        write!(err, "{}", usage())?;
        return Ok(None);
    }
    if named != root {
        writeln!(err, "{NAME}: the named installation root is not the configured APP_DATA_ROOT ({}); nothing was {what}", root.display())?;
        return Ok(None);
    }
    let mut paths = vec![
        authentication::ManagedPath { role: authentication::ManagedRole::ApplicationDatabase, path: database.clone() },
        authentication::ManagedPath { role: authentication::ManagedRole::Projects, path: projects.clone() },
    ];
    paths.extend(managed_paths(&root));
    Ok(Some(OperatorConfiguration { root, database, projects, paths }))
}

/// Runs the operator's offline conversion ([`CONVERT_INSTALLATION_FLAG`]) of
/// the installation root `named` under the operator's `confirmations`, as
/// configured by `variable`. Reports on `out`: exit status 0 once converted
/// (or an interrupted conversion recovered) and verified, 1 when refused or
/// failed, with the installation's standing as it then is, 2 for an
/// unusable invocation, configuration or confirmation.
#[cfg(target_os = "linux")]
fn installation_conversion(
    named: &Path,
    confirmations: [&OsString; 3],
    variable: &dyn Fn(&str) -> Option<OsString>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use authentication::handoff::{Affirmation, CONFIRMATIONS};
    let Some(affirmation) = Affirmation::confirmed(confirmations.map(OsString::as_os_str)) else {
        writeln!(
            err,
            "{NAME}: offline conversion needs the operator's explicit confirmation of each condition, once: {} (the outgoing deployment has terminated, its automatic or competing restart is prevented, and the installation is exclusively available); nothing was converted",
            CONFIRMATIONS.join(" ")
        )?;
        return Ok(2);
    };
    let Some(configuration) = operator_configuration(&[named], named, "converted", variable, err)? else {
        return Ok(2);
    };
    convert_installation(&configuration, affirmation, out)
}

/// The operator's disposition of a conversion refused because the stored
/// operator credential needs more than the installation's approved
/// allocation (limitation A).
#[cfg(target_os = "linux")]
const LIMITATION_A_NEXT: &str = "next: nothing was converted and the installation is unchanged; its stored operator credential cannot be converted within this installation's approved allocation, which conversion never enlarges. Do not start this installation. Replace the credential through the outgoing deployment's Settings > Security password change (it stores an ordinary credential), stop that deployment again and convert again; for a migrated copy, return to the preserved original only as the cutover policy permits, replace the credential there and migrate again into a new installation root (docs/native/DEPLOYMENT.md)";

/// The conversion of [`installation_conversion`] for its usable
/// `configuration` under the operator's `affirmation`.
#[cfg(target_os = "linux")]
fn convert_installation(
    OperatorConfiguration { root, database, paths, .. }: &OperatorConfiguration,
    affirmation: authentication::handoff::Affirmation,
    out: &mut impl Write,
) -> io::Result<u8> {
    use authentication::conversion::Disposition;
    use authentication::handoff;
    let installation = match authentication::Installation::establish(root, paths) {
        Ok(installation) => installation,
        Err(e) => {
            writeln!(out, "not converted: cannot own the installation: {e}")?;
            return Ok(1);
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX));
    let outcome = handoff::convert(&installation, affirmation, database, now);
    let standing = outcome.is_err().then(|| handoff::standing_now(&installation));
    // Ownership ends only after the owner's checked closure settlement.
    drop(installation);
    let completed = match outcome {
        Ok(completed) => completed,
        Err(e) => {
            writeln!(out, "not converted: {e}")?;
            writeln!(out, "standing: {}", standing.unwrap_or_default())?;
            if let handoff::HandoffError::Conversion(authentication::conversion::ConversionError::Unsupported {
                resource: jobs::resources::Resource::CredentialComputations,
                ..
            }) = &e
            {
                // Limitation A: the stored credential's own computation does
                // not fit the installation's approved allocation, which
                // conversion never enlarges.
                writeln!(out, "{LIMITATION_A_NEXT}")?;
            }
            return Ok(1);
        }
    };
    let converted = &completed.exclusive.converted;
    writeln!(
        out,
        "converted: installation {:?}; authentication {}; sessions: {} rows examined, {} imported; {}",
        converted.installation,
        if converted.enabled { "enabled" } else { "disabled" },
        converted.sessions.rows,
        converted.sessions.imported,
        match completed.exclusive.disposition {
            Disposition::Converted => "the outgoing authority was converted and retired",
            Disposition::Repeated => "a conversion interrupted before its exchange was repeated as the same attempt",
            Disposition::RolledForward => "a conversion interrupted after its exchange was rolled forward",
        },
    )?;
    let sizing = converted.sizing;
    match completed.exclusive.accounting {
        Some(accounting) => writeln!(
            out,
            "examination: legacy files {} + {} bytes; bounded pre-examination reservation {} bytes in the sizing allocation ({} bytes); installed credential computation {}; reservation {} bytes, held first in the examination allocation ({} bytes), then in the conversion allocation ({} bytes)",
            sizing.enablement,
            sizing.credential,
            accounting.scan,
            accounting.sizing.total_bytes().unwrap_or(u64::MAX),
            accounting.installed.map_or_else(|| "not established by the pre-examination".to_owned(), |bytes| format!("{bytes} bytes")),
            sizing.reserved,
            accounting.examination.total_bytes().unwrap_or(u64::MAX),
            accounting.conversion.total_bytes().unwrap_or(u64::MAX),
        )?,
        None => writeln!(out, "examination: none (roll-forward); reservation {} bytes as the attempt's manifest sizes it", sizing.reserved)?,
    }
    let production = completed.established.apply(jobs::capacities(&jobs::Limits::production()));
    let ledger = jobs::resources::Resource::ALL.iter().map(|resource| production.get(*resource).total.bytes).fold(0u64, u64::saturating_add);
    writeln!(
        out,
        "verified: native authentication established; its allocation {} bytes; the operational ledger with the approved production capacities {} bytes (ledger capacities, not the deployment's complete memory requirement); ordinary startup may now proceed",
        completed.established.total_bytes().unwrap_or(u64::MAX),
        ledger,
    )?;
    Ok(0)
}

/// Runs the operator's migration ([`MIGRATE_INSTALLATION_FLAG`]) of the
/// installation at `existing` to the new installation root `named` under the
/// operator's `confirmations`, as configured by `variable`. Reports one
/// nonsecret JSON line on `out` (see [`migration_report`]): exit status 0
/// once the destination is published, verified, its evidence removed and
/// both installations' custody settled and released; 1 when not migrated
/// (nothing of this migration was published and the existing installation
/// is unchanged); 2 for an unusable invocation, configuration or
/// confirmation (nothing owned or changed); 3 when the destination was
/// published (or its commitment says so) but its durability, verification,
/// cleanup or either installation's custody settlement did not complete.
#[cfg(target_os = "linux")]
fn installation_migration(
    existing: &Path,
    named: &Path,
    confirmations: [&OsString; 3],
    variable: &dyn Fn(&str) -> Option<OsString>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use authentication::handoff::{Affirmation, CONFIRMATIONS};
    let Some(affirmation) = Affirmation::confirmed(confirmations.map(OsString::as_os_str)) else {
        writeln!(
            err,
            "{NAME}: migration needs the operator's explicit confirmation of each condition, once: {} (the outgoing deployment has terminated, its automatic or competing restart is prevented, and the installation is exclusively available); nothing was migrated",
            CONFIRMATIONS.join(" ")
        )?;
        return Ok(2);
    };
    let Some(OperatorConfiguration { root, database, projects, paths }) =
        operator_configuration(&[existing, named], named, "migrated", variable, err)?
    else {
        return Ok(2);
    };
    let Some(relative) = database.strip_prefix(&root).ok().filter(|relative| !relative.as_os_str().is_empty()) else {
        writeln!(err, "{NAME}: DATABASE_PATH must lie within APP_DATA_ROOT, as the application requires; nothing was migrated")?;
        return Ok(2);
    };
    let request = migration::Request { source: existing, destination: &root, database: relative, projects: &projects, configured: &paths, affirmation };
    let report = migration::migrate(request);
    let (line, code) = migration_report(existing, &root, &report);
    writeln!(out, "{line}")?;
    Ok(code)
}

/// The migration's one report line, a JSON object in a fixed field order
/// naming identities, paths, counts and dispositions only, and its exit
/// status. A completed migration whose existing installation's custody did
/// not settle is `unsettled` (3), as an export's is; a custody failure is
/// reported beside the operation's own failure, never in its place.
#[cfg(target_os = "linux")]
fn migration_report(existing: &Path, destination: &Path, report: &migration::Report) -> (String, u8) {
    use migration::{Custody, DatabaseStanding, Failure, Kind, Progress};
    use serde_json::Value;
    let text = |value: &str| Value::String(value.to_owned());
    let path = |value: &Path| text(&value.to_string_lossy());
    let settlement = |custody: &Custody| match custody {
        Custody::Retained(error) => text(&error.to_string()),
        Custody::NotAcquired | Custody::Released => Value::Null,
    };
    let uncertain = matches!(report.failure, Some(Failure::PublicationUncertain(_)));
    let unsettled = matches!(report.source, Custody::Retained(_));
    let (outcome, code) = match (&report.failure, report.progress) {
        (None, Progress::Completed) if !unsettled => ("migrated", 0),
        (None, Progress::Completed) => ("unsettled", 3),
        (_, Progress::Published | Progress::Completed) if uncertain => ("uncertain", 3),
        (_, Progress::Published | Progress::Completed) => ("incomplete", 3),
        (_, Progress::Unchanged | Progress::Staged) => ("not-migrated", 1),
    };
    // Retrying completes what remains only where nothing needs resolving
    // first; otherwise the evidence is kept for the operator's disposition.
    let retryable = matches!(
        report.failure,
        Some(Failure::PublicationUncertain(_) | Failure::Cleanup(_) | Failure::DestinationOwnership(_) | Failure::WorkContended)
    );
    let (installation, store) = match report.kind {
        Some(Kind::Established { installation, store }) => (text(&installation.hex()), text(&store.hex())),
        _ => (Value::Null, Value::Null),
    };
    let database = match report.database {
        Some(DatabaseStanding::Established(identity)) => text(identity.hex().as_str()),
        Some(DatabaseStanding::Absent) => text("absent"),
        Some(DatabaseStanding::Invalid) => text("invalid (carried unchanged)"),
        None => Value::Null,
    };
    // Only a verified destination (`migrated` or `unsettled`) is ever named
    // as the one to start, and then only after its remaining activation
    // prerequisites; an unconverted installation is converted first. A
    // failure after publication keeps its own guidance whatever the existing
    // installation's custody: `unsettled` describes a completed migration
    // only.
    let activation = match report.kind {
        Some(Kind::Unconverted | Kind::UnexaminedLegacy) => {
            "convert the migrated installation with --convert-installation, then create and verify an independent recovery export, configure the deployment with APP_DATA_ROOT at the destination only and start it when activation is authorized"
        }
        _ => "create and verify an independent recovery export unless one already verifies against it, configure the deployment with APP_DATA_ROOT at the destination only and start it when activation is authorized",
    };
    let next = match outcome {
        "migrated" => format!("{activation}; never start the existing installation again: it is retained recovery material, not a rollback target"),
        "unsettled" => format!(
            "the destination is published and verified, but this process kept the existing installation's ownership unsettled until it ended; do not run this command again (it refuses the existing destination); resolve the reason, then {activation}; never start the existing installation again"
        ),
        _ if code == 3 && retryable => {
            "run the same command again to verify the destination and complete the migration; start neither installation until it reports migrated".to_owned()
        }
        _ if code == 3 => {
            "the migration cannot complete automatically: keep the destination, the work directory and the publication commitment as they are, start neither installation, and resolve the reason before running the same command again".to_owned()
        }
        _ => "nothing of this migration was published and the existing installation is unchanged; resolve the reason and run the same command again".to_owned(),
    };
    let fields = [
        ("outcome", text(outcome)),
        ("source", path(existing)),
        ("destination", path(destination)),
        ("source_standing", report.kind.map_or(Value::Null, |kind| text(kind.name()))),
        ("installation", installation),
        ("store", store),
        ("application_database_identity", database),
        (
            "inventory",
            serde_json::json!({
                "directories": report.totals.directories,
                "files": report.totals.files,
                "bytes": report.totals.bytes,
            }),
        ),
        ("destination_filesystem", report.filesystem.map_or(Value::Null, |magic| text(&format!("0x{magic:x}")))),
        ("progress", text(report.progress.name())),
        ("resumed", text(report.resumed.name())),
        ("work_directory", text(report.work.name())),
        ("source_copy", text(if report.source_unchanged { "unchanged-throughout" } else { "not-copied" })),
        ("source_ownership", text(report.source.name())),
        ("source_settlement_failure", settlement(&report.source)),
        ("destination_ownership", text(report.destination.name())),
        ("destination_settlement_failure", settlement(&report.destination)),
        ("refusal", report.failure.as_ref().map_or(Value::Null, |failure| text(failure.name()))),
        (
            "reason",
            match (&report.failure, &report.source) {
                (Some(failure), _) => text(&failure.to_string()),
                (None, Custody::Retained(error)) => text(&format!("the existing installation's custody was not settled: {error}")),
                (None, _) => Value::Null,
            },
        ),
        ("next", text(&next)),
    ];
    (json_line(&fields), code)
}

/// Runs the operator's initialization ([`INITIALIZE_INSTALLATION_FLAG`]) of
/// the installation root `named` with the application's `migrations`, as
/// configured by `variable`. The named root must be the configured
/// `APP_DATA_ROOT` exactly, so the operator's authority is for the storage
/// the deployment uses. Reports one line on `out`: exit status 0 once
/// initialized, 1 when refused or failed (nothing changed before its
/// preparing evidence; an interrupted initialization afterwards, which the
/// same command completes), 2 for an unusable invocation or configuration.
#[cfg(target_os = "linux")]
fn installation_initialization(
    named: &Path,
    migrations: &Path,
    variable: &dyn Fn(&str) -> Option<OsString>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use authentication::initialization::{self, Request};
    use persistence::initialize::{self, Creation, Installation as Candidate};
    let Some(OperatorConfiguration { root, database, projects, paths }) =
        operator_configuration(&[named, migrations], named, "initialized", variable, err)?
    else {
        return Ok(2);
    };
    let installation = match authentication::Installation::establish(&root, &paths) {
        Ok(installation) => installation,
        Err(e) => {
            writeln!(out, "not initialized: cannot own the installation: {e}")?;
            return Ok(1);
        }
    };
    let mut create_database = || {
        initialize::initialize(&database, migrations, Creation::Authorized, Candidate::Authorized)
            .map(drop)
            .map_err(|error| initialize::report::failure_line(&error))
    };
    let request = Request { database: &database, projects: &projects, create_database: &mut create_database };
    let outcome = initialization::initialize(&installation, request);
    // Ownership ends only after the owner's checked closure settlement.
    drop(installation);
    match outcome {
        Ok(initialized) => {
            writeln!(
                out,
                "initialized: installation {:?}{}; authentication disabled; ordinary startup may now proceed",
                initialized.installation,
                if initialized.completed { " (an interrupted initialization completed)" } else { "" },
            )?;
            Ok(0)
        }
        Err(e) => {
            writeln!(out, "not initialized: {e}")?;
            Ok(1)
        }
    }
}

/// Runs the operator's pepper recovery export ([`EXPORT_RECOVERY_FLAG`]) of
/// the installation root `named` to the `[export, key]` files, as configured
/// by `variable`. Reports one nonsecret JSON line on `out` (see
/// [`export_recovery`]); 2 for an unusable invocation or configuration.
#[cfg(target_os = "linux")]
fn recovery_export(
    named: &Path,
    [export, key]: [&Path; 2],
    variable: &dyn Fn(&str) -> Option<OsString>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    let Some(configuration) = operator_configuration(&[named, export, key], named, "exported", variable, err)? else {
        return Ok(2);
    };
    export_recovery(&configuration, [export, key], out)
}

/// The export of [`recovery_export`] for its usable `configuration`. Exit
/// status 0 only once both files are published and independently verified,
/// the installation's custody is settled with no authentication connection
/// left and its ownership released; 1 when refused or failed with no
/// recovery file published and no publication temporary left; 3 when
/// recovery material may exist (a published, uncertain or unverified file,
/// or a temporary that could not be removed) but the export is incomplete,
/// uncertain or unverified, or the installation could not be settled after
/// it. Independent storage is always unconfirmed.
#[cfg(target_os = "linux")]
fn export_recovery(OperatorConfiguration { root, paths, .. }: &OperatorConfiguration, [export, key]: [&Path; 2], out: &mut impl Write) -> io::Result<u8> {
    use authentication::recovery::export::{self as recovery, Disposition, EvidenceOutcome, Report, Request};
    let installation = match authentication::Installation::establish(root, paths) {
        Ok(installation) => installation,
        Err(e) => {
            let report = Report {
                installation: None,
                binding: None,
                evidence: EvidenceOutcome::Unchanged,
                publication: Disposition::Nothing,
                remnants: Vec::new(),
                closed: false,
                failure: None,
            };
            let reason = format!("cannot own the installation: {e}");
            writeln!(out, "{}", recovery_report("not-exported", &report, [export, key], "not-opened", "not-acquired", Some(&reason)))?;
            return Ok(1);
        }
    };
    let report = recovery::export(&installation, Request { export, key, configured: paths });
    let settled = match installation.release() {
        Ok(()) => Ok(()),
        // Dropped unsettled, it keeps its custody and ownership for the rest
        // of this process (`Installation`'s drop), which ends next.
        Err((_, error)) => Err(error),
    };
    let reason = match (&report.failure, &settled) {
        (Some(failure), _) => Some(failure.to_string()),
        (None, Err(error)) => Some(format!("the installation's custody was not settled: {error}")),
        (None, Ok(())) => None,
    };
    let (outcome, code) = match (&report.failure, &settled, report.publication) {
        (None, Ok(()), Disposition::Verified) => ("exported", 0),
        (None, _, _) => ("unsettled", 3),
        (Some(_), _, Disposition::KeyUncertain | Disposition::ExportUncertain) => ("uncertain", 3),
        (Some(_), _, Disposition::KeyUnverified | Disposition::VerificationFailed) => ("unverified", 3),
        (Some(_), _, Disposition::KeyOnly) => ("incomplete", 3),
        // A temporary that could not be removed holds key material: nothing
        // was published, but recovery material exists.
        (Some(_), _, Disposition::Nothing | Disposition::Verified) if !report.remnants.is_empty() => ("incomplete", 3),
        (Some(_), _, Disposition::Nothing | Disposition::Verified) => ("not-exported", 1),
    };
    let (database, ownership) = if settled.is_ok() { ("closed", "released") } else { ("unconfirmed", "retained") };
    writeln!(out, "{}", recovery_report(outcome, &report, [export, key], database, ownership, reason.as_deref()))?;
    Ok(code)
}

/// The export's one report line: a JSON object in a fixed field order. It
/// names identities, the nonsecret binding, dispositions and paths only.
#[cfg(target_os = "linux")]
fn recovery_report(
    outcome: &str,
    report: &authentication::recovery::export::Report,
    [export, key]: [&Path; 2],
    database: &str,
    ownership: &str,
    reason: Option<&str>,
) -> String {
    let text = |value: &str| serde_json::Value::String(value.to_owned());
    let path = |value: &Path| text(&value.to_string_lossy());
    let fields = [
        ("outcome", text(outcome)),
        ("installation", report.installation.map_or(serde_json::Value::Null, |identity| text(&identity.hex()))),
        ("pepper_binding", report.binding.map_or(serde_json::Value::Null, |binding| text(&binding.hex()))),
        ("evidence", text(report.evidence.name())),
        ("publication", text(report.publication.name())),
        ("export", path(export)),
        ("key", path(key)),
        ("remnants", serde_json::Value::Array(report.remnants.iter().map(|remnant| path(remnant)).collect())),
        ("database", text(database)),
        ("ownership", text(ownership)),
        ("independent_storage", text("unconfirmed")),
        ("reason", reason.map_or(serde_json::Value::Null, text)),
    ];
    let body: Vec<String> = fields.iter().map(|(name, value)| format!("\"{name}\":{value}")).collect();
    format!("{{{}}}", body.join(","))
}

/// What the operator acknowledges before a reconstruction (NAA-WP7-B-D03),
/// stated by every eligible examination. `mode` adds the disabled-mode
/// exposure when it is known.
#[cfg(target_os = "linux")]
const RECONSTRUCTION_CONSEQUENCES: [&str; 8] = [
    "existing operator credentials will not be restored",
    "existing sessions will not be restored, and session-specific Page Undo ownership is lost",
    "the damaged authentication authority is retired and preserved under authentication-retired/, never deleted",
    "the application database, projects and artwork are outside this operation and are not changed or restored",
    "the original pepper is preserved: pepper-derived application ownership and disabled-mode visitor ownership stay valid",
    "operator-owned creation operations stay resolvable only under the same operator username; another username does not inherit them, and nothing is manufactured to compensate",
    "disabled mode gives operator access to anyone who can reach the frontend until authentication is enabled",
    "the deployment is not restarted: start it explicitly after a successful reconstruction",
];

/// One report line of the reconstruction commands: a JSON object in a fixed
/// field order, nothing secret.
#[cfg(target_os = "linux")]
fn json_line(fields: &[(&str, serde_json::Value)]) -> String {
    let body: Vec<String> = fields.iter().map(|(name, value)| format!("\"{name}\":{value}")).collect();
    format!("{{{}}}", body.join(","))
}

/// The examination's own fields of a report line.
#[cfg(target_os = "linux")]
fn examination_fields(examination: &authentication::reconstruction::Examination) -> Vec<(&'static str, serde_json::Value)> {
    use authentication::reconstruction::Found;
    use serde_json::Value;
    let text = |value: &str| Value::String(value.to_owned());
    let phase = examination.phase.as_ref().map_or(Value::Null, |phase| {
        serde_json::json!({
            "former_store": phase.former.hex(),
            "store": phase.store.hex(),
            "attempt": phase.attempt,
            "retired": phase.retired,
            "retirement_completion": phase.completion.map(|disposition| disposition.name()),
            "replacement": match (&phase.found, phase.completion.is_some()) {
                (Found::Absent, _) => "absent",
                (Found::Replacement { .. }, _) => "complete",
                (Found::Incomplete, _) => "incomplete",
                (Found::IncompleteJournal, _) => "incomplete-with-journal",
                // Before the completion record, `authentication/` is the
                // original authority, still to be retired.
                (Found::Other, false) => "none-original-authority",
                (Found::Other, true) => "unidentified",
            },
        })
    });
    vec![
        ("installation", examination.installation.map_or(Value::Null, |identity| text(&identity.hex()))),
        ("standing", examination.standing.as_deref().map_or(Value::Null, text)),
        ("evidence_version", examination.version.map_or(Value::Null, Value::from)),
        ("condition", examination.condition.map_or(Value::Null, |condition| text(condition.name()))),
        ("phase", phase),
        ("pepper_binding", examination.binding.map_or(Value::Null, |binding| text(&binding.hex()))),
    ]
}

/// Runs the operator's examination ([`EXAMINE_RECOVERY_FLAG`]). Exit status
/// 0 when the installation is eligible or resumable and the material opened
/// (a reference is reported), or when the authority is healthy and the
/// material recovers exactly its operational pepper; 1 when refused; 2 for an
/// unusable invocation or configuration; 3 when the installation's custody
/// could not be settled afterwards. Nothing is changed in any case.
#[cfg(target_os = "linux")]
fn recovery_examination(
    named: &Path,
    [export, key]: [&Path; 2],
    variable: &dyn Fn(&str) -> Option<OsString>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use authentication::reconstruction::{self, Condition, Failure};
    use serde_json::Value;
    let Some(OperatorConfiguration { root, paths, .. }) = operator_configuration(&[named, export, key], named, "examined", variable, err)? else {
        return Ok(2);
    };
    let text = |value: &str| Value::String(value.to_owned());
    let installation = match authentication::Installation::establish(&root, &paths) {
        Ok(installation) => installation,
        Err(e) => {
            let reason = format!("cannot own the installation: {e}");
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("ownership", text("not-acquired")), ("reason", text(&reason))]))?;
            return Ok(1);
        }
    };
    let examination = reconstruction::examine(&installation, export, key);
    let settled = installation.release().map_err(|(_, error)| error);
    let healthy = matches!(examination.failure, Some(Failure::Healthy)) && examination.verified;
    let (outcome, code) = match (&examination.failure, &settled) {
        (_, Err(_)) => ("unsettled", 3),
        (None, Ok(())) if examination.condition == Some(Condition::Interrupted) => ("resumable", 0),
        (None, Ok(())) => ("eligible", 0),
        (Some(_), Ok(())) if healthy => ("healthy-export-verified", 0),
        (Some(_), Ok(())) => ("refused", 1),
    };
    let material = match (&examination.failure, examination.material) {
        (_, true) if healthy => "recovers-operational-pepper",
        (Some(Failure::Different), true) => "recovers-another-pepper",
        (_, true) => "valid",
        (Some(Failure::Recovery(_) | Failure::Material { .. }), false) => "refused",
        (_, false) => "not-examined",
    };
    let reason = match (&examination.failure, &settled) {
        (_, Err(error)) => Some(format!("the installation's custody was not settled: {error}")),
        (Some(Failure::Healthy), Ok(())) if healthy => Some(
            "healthy authority is never reconstructed; the material verifies cryptographically only, never independent storage or production activation".to_owned(),
        ),
        (Some(failure), Ok(())) => Some(failure.to_string()),
        (None, Ok(())) => None,
    };
    let eligible = examination.reference.is_some() && examination.failure.is_none();
    let mut fields = vec![("outcome", text(outcome))];
    fields.extend(examination_fields(&examination));
    fields.extend([
        ("material", text(material)),
        ("reference", examination.reference.as_deref().filter(|_| eligible).map_or(Value::Null, text)),
        ("previously_reconstructed", Value::Bool(examination.reconstructed)),
        ("consequences", if eligible { Value::Array(RECONSTRUCTION_CONSEQUENCES.iter().map(|line| text(line)).collect()) } else { Value::Null }),
        ("changed", text("nothing")),
        ("database", text(if settled.is_ok() { "closed" } else { "unconfirmed" })),
        ("ownership", text(if settled.is_ok() { "released" } else { "retained" })),
        ("reason", reason.as_deref().map_or(Value::Null, text)),
    ]);
    writeln!(out, "{}", json_line(&fields))?;
    Ok(code)
}

/// The reconstruction's options, parsed: each at most once, every value
/// valid UTF-8. `Err` carries the usage problem.
#[cfg(target_os = "linux")]
fn reconstruction_options(options: &[OsString]) -> Result<(authentication::reconstruction::Mode, [String; 2], Option<String>), String> {
    const NAMES: [&str; 5] = [
        "--mode",
        "--acknowledge-authority-loss",
        "--confirm-reconstruction",
        "--confirm-disabled-authentication",
        "--operator-username",
    ];
    let mut values: [Option<String>; 5] = Default::default();
    let mut rest = options;
    while let [name, value, tail @ ..] = rest {
        let index = NAMES.iter().position(|known| name == known).ok_or_else(|| format!("unknown option {}", name.to_string_lossy()))?;
        let value = value.to_str().ok_or_else(|| format!("{} needs a text value", NAMES[index]))?;
        if values[index].replace(value.to_owned()).is_some() {
            return Err(format!("{} is given more than once", NAMES[index]));
        }
        rest = tail;
    }
    if let [name] = rest {
        return Err(format!("{} has no value", name.to_string_lossy()));
    }
    let [mode, acknowledgement, confirmation, disabled, username] = values;
    let mode = mode.ok_or("--mode enabled|disabled is required: there is no default authentication mode")?;
    let mode = authentication::reconstruction::Mode::parse(&mode, username.as_deref()).map_err(str::to_owned)?;
    let acknowledgement = acknowledgement.ok_or("--acknowledge-authority-loss <reference> is required")?;
    let confirmation = confirmation.ok_or("--confirm-reconstruction <reference> is required")?;
    match (&mode, &disabled) {
        (authentication::reconstruction::Mode::Disabled, None) => {
            return Err("disabled mode requires --confirm-disabled-authentication <reference>: anyone who can reach the frontend has operator access until authentication is enabled".to_owned());
        }
        (authentication::reconstruction::Mode::Enabled { .. }, Some(_)) => {
            return Err("--confirm-disabled-authentication applies to disabled mode only".to_owned());
        }
        _ => {}
    }
    Ok((mode, [acknowledgement, confirmation], disabled))
}

/// Runs the operator's reconstruction ([`RECONSTRUCT_FLAG`]). Exit status 0
/// once the replacement is published active, re-examined as established and
/// the installation settled and released; 1 when refused with nothing changed
/// by this invocation; 2 for an unusable invocation, option or configuration
/// (nothing owned or changed); 3 when the reconstruction committed but did
/// not complete, an outcome is uncertain, or the installation could not be
/// settled: the installation then refuses ordinary startup until an explicit
/// examination and resumption complete it.
#[cfg(target_os = "linux")]
fn authentication_reconstruction(
    named: &Path,
    [export, key]: [&Path; 2],
    options: &[OsString],
    variable: &dyn Fn(&str) -> Option<OsString>,
    entry: &mut dyn FnMut() -> Result<(authentication::CredentialText, authentication::CredentialText), authentication::reconstruction::terminal::EntryError>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use authentication::reconstruction::{self, Failure, Mode, Progress, Request};
    use serde_json::Value;
    let (mode, [acknowledgement, confirmation], disabled) = match reconstruction_options(options) {
        Ok(parsed) => parsed,
        Err(problem) => {
            // Refused whether or not the explanation can be written.
            let _ = writeln!(err, "{NAME}: {problem}; nothing was reconstructed");
            let _ = write!(err, "{}", usage());
            return Ok(2);
        }
    };
    let Some(OperatorConfiguration { root, paths, .. }) = operator_configuration(&[named, export, key], named, "reconstructed", variable, err)? else {
        return Ok(2);
    };
    let text = |value: &str| Value::String(value.to_owned());
    let program = match authentication::service::worker_program() {
        Ok(program) => program,
        Err(e) => {
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("reason", text(&format!("the credential computation program is unavailable: {e}")))]))?;
            return Ok(1);
        }
    };
    let installation = match authentication::Installation::establish(&root, &paths) {
        Ok(installation) => installation,
        Err(e) => {
            let reason = format!("cannot own the installation: {e}");
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("progress", text(Progress::Unchanged.name())), ("ownership", text("not-acquired")), ("reason", text(&reason))]))?;
            return Ok(1);
        }
    };
    let username = match &mode {
        Mode::Enabled { username } => Some(username.clone()),
        Mode::Disabled => None,
    };
    let request = Request {
        export,
        key,
        mode: mode.clone(),
        acknowledgement: &acknowledgement,
        confirmation: &confirmation,
        disabled: disabled.as_deref(),
        entry,
        program: &program,
    };
    let report = reconstruction::reconstruct(&installation, request);
    let settled = installation.release().map_err(|(_, error)| error);
    let uncertain = matches!(report.progress, Progress::CommitmentUncertain | Progress::CompletionUncertain)
        || matches!(
            report.failure,
            Some(Failure::RetirementUncertain(_) | Failure::RecordUncertain(_) | Failure::Establishment(authentication::AuthError::UncertainCommit))
        );
    let (outcome, code) = match (&report.failure, &settled, report.progress) {
        (None, Ok(()), Progress::Confirmed) => ("reconstructed", 0),
        (None, _, _) => ("unsettled", 3),
        (Some(_), _, _) if uncertain => ("uncertain", 3),
        (Some(_), _, Progress::Unchanged) if settled.is_ok() => ("refused", 1),
        (Some(_), _, _) => ("interrupted", 3),
    };
    let reason = match (&report.failure, &settled) {
        (Some(failure), _) => Some(failure.to_string()),
        (None, Err(error)) => Some(format!("the installation's custody was not settled: {error}")),
        (None, Ok(())) => None,
    };
    let next = match outcome {
        "reconstructed" => "restart the deployment explicitly; nothing was restarted",
        "refused" => "nothing was changed",
        _ => "ordinary startup is refused until the reconstruction is completed: examine the installation again and resume with its new reference",
    };
    let mut fields = vec![("outcome", text(outcome))];
    fields.extend(reconstruction_fields(&report.examination, &mode, username.as_deref()));
    fields.extend([
        ("store", report.store.map_or(Value::Null, |store| text(&store.hex()))),
        ("progress", text(report.progress.name())),
        ("retired_authority", report.retired.as_ref().map_or(Value::Null, |path| text(&path.to_string_lossy()))),
        ("replacement", text(if report.kept { "kept-from-interrupted-attempt" } else if report.progress >= Progress::Established { "established" } else { "none" })),
        ("database", text(if settled.is_ok() { "closed" } else { "unconfirmed" })),
        ("ownership", text(if settled.is_ok() { "released" } else { "retained" })),
        ("next", text(next)),
        ("reason", reason.as_deref().map_or(Value::Null, text)),
    ]);
    writeln!(out, "{}", json_line(&fields))?;
    Ok(code)
}

/// The examination and request fields of a reconstruction's report line.
#[cfg(target_os = "linux")]
fn reconstruction_fields(
    examination: &authentication::reconstruction::Examination,
    mode: &authentication::reconstruction::Mode,
    username: Option<&str>,
) -> Vec<(&'static str, serde_json::Value)> {
    let text = |value: &str| serde_json::Value::String(value.to_owned());
    let mut fields = examination_fields(examination);
    fields.push(("mode", text(mode.name())));
    fields.push(("operator_username", username.map_or(serde_json::Value::Null, text)));
    fields
}

/// What the emergency credential reset does (NAA-WP7-B2-D01, D06), stated
/// by every eligible examination.
#[cfg(target_os = "linux")]
const RESET_CONSEQUENCES: [&str; 8] = [
    "every existing authenticated session is invalidated, on every device, and session-specific Page Undo ownership is lost",
    "the current operator password stops working; the new password entered at this terminal replaces it",
    "a fresh session-signing secret replaces the current one",
    "authentication stays enabled throughout; the operator username is kept unchanged",
    "the installation identity, store, pepper and lifecycle evidence are unchanged: existing recovery exports stay valid and creation operations owned by the operator username stay resolvable",
    "the application database, projects and artwork are outside this operation and are not changed",
    "no recovery export, key or old password is used",
    "the deployment is not restarted: start it explicitly after a successful reset",
];

/// The examination's own fields of a reset report line.
#[cfg(target_os = "linux")]
fn reset_fields(examination: &authentication::reset::Examination, failure: Option<&authentication::reset::Failure>) -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::Value;
    let text = |value: &str| Value::String(value.to_owned());
    vec![
        ("standing", examination.standing.as_deref().map_or(Value::Null, text)),
        ("refusal", failure.map_or(Value::Null, |failure| text(failure.class()))),
        ("installation", examination.installation.map_or(Value::Null, |identity| text(&identity.hex()))),
        ("store", examination.store.map_or(Value::Null, |identity| text(&identity.hex()))),
        ("evidence_version", examination.version.map_or(Value::Null, Value::from)),
        ("pepper_binding", examination.binding.map_or(Value::Null, |binding| text(&binding.hex()))),
        ("generation", examination.generation.map_or(Value::Null, Value::from)),
        ("operator_username", examination.username.as_deref().map_or(Value::Null, text)),
        ("sessions", examination.sessions.map_or(Value::Null, Value::from)),
    ]
}

/// Runs the operator's reset examination ([`EXAMINE_RESET_FLAG`]). Exit
/// status 0 when the authority is eligible (a reference is reported), 1 when
/// refused, 2 for an unusable invocation or configuration, 3 when the
/// installation's custody could not be settled afterwards. Nothing is
/// changed in any case.
#[cfg(target_os = "linux")]
fn reset_examination(named: &Path, variable: &dyn Fn(&str) -> Option<OsString>, out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    use serde_json::Value;
    let Some(OperatorConfiguration { root, paths, .. }) = operator_configuration(&[named], named, "examined", variable, err)? else {
        return Ok(2);
    };
    let text = |value: &str| Value::String(value.to_owned());
    let installation = match authentication::Installation::establish(&root, &paths) {
        Ok(installation) => installation,
        Err(e) => {
            let reason = format!("cannot own the installation: {e}");
            let next = "stop whatever holds the installation (the deployment, another operator command) and examine again";
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("refusal", text("ownership")), ("changed", text("nothing")), ("ownership", text("not-acquired")), ("next", text(next)), ("reason", text(&reason))]))?;
            return Ok(1);
        }
    };
    let examination = authentication::reset::examine(&installation);
    let settled = installation.release().map_err(|(_, error)| error);
    let eligible = examination.failure.is_none() && examination.reference.is_some();
    let (outcome, code) = match (&settled, eligible) {
        (Err(_), _) => ("unsettled", 3),
        (Ok(()), true) => ("eligible", 0),
        (Ok(()), false) => ("refused", 1),
    };
    let reason = match (&examination.failure, &settled) {
        (_, Err(error)) => Some(format!("the installation's custody was not settled: {error}")),
        (Some(failure), Ok(())) => Some(failure.to_string()),
        (None, Ok(())) => None,
    };
    let next = match (&examination.failure, outcome) {
        (Some(failure), _) => failure.next(),
        (None, "eligible") => "confirm with --reset-authentication-credentials, passing this reference to both options, from an interactive terminal with the deployment stopped",
        (None, _) => "examine again",
    };
    let mut fields = vec![("outcome", text(outcome))];
    fields.extend(reset_fields(&examination, examination.failure.as_ref()));
    fields.extend([
        ("reference", examination.reference.as_deref().filter(|_| eligible).map_or(Value::Null, text)),
        ("consequences", if eligible { Value::Array(RESET_CONSEQUENCES.iter().map(|line| text(line)).collect()) } else { Value::Null }),
        ("changed", text("nothing")),
        ("database", text(if settled.is_ok() { "closed" } else { "unconfirmed" })),
        ("ownership", text(if settled.is_ok() { "released" } else { "retained" })),
        ("next", text(next)),
        ("reason", reason.as_deref().map_or(Value::Null, text)),
    ]);
    writeln!(out, "{}", json_line(&fields))?;
    Ok(code)
}

/// The reset's options, parsed: both required, each exactly once, each value
/// a well-formed reference. `Err` carries the usage problem.
#[cfg(target_os = "linux")]
fn reset_options(options: &[OsString]) -> Result<[String; 2], String> {
    const NAMES: [&str; 2] = ["--acknowledge-session-invalidation", "--confirm-credential-reset"];
    let mut values: [Option<String>; 2] = Default::default();
    let mut rest = options;
    while let [name, value, tail @ ..] = rest {
        let index = NAMES.iter().position(|known| name == known).ok_or_else(|| format!("unknown option or operand {}", name.to_string_lossy()))?;
        let value = value.to_str().filter(|value| authentication::reset::well_formed(value)).ok_or_else(|| format!("{} needs the 64-hex-digit reference of --examine-authentication-reset", NAMES[index]))?;
        if values[index].replace(value.to_owned()).is_some() {
            return Err(format!("{} is given more than once", NAMES[index]));
        }
        rest = tail;
    }
    if let [name] = rest {
        return Err(format!("{} has no value", name.to_string_lossy()));
    }
    let [acknowledgement, confirmation] = values;
    let acknowledgement = acknowledgement.ok_or("--acknowledge-session-invalidation <reference> is required: there is no default confirmation")?;
    let confirmation = confirmation.ok_or("--confirm-credential-reset <reference> is required: there is no default confirmation")?;
    Ok([acknowledgement, confirmation])
}

/// Runs the operator's emergency credential reset ([`RESET_FLAG`]). Exit
/// status 0 once the transition is applied, verified by a checked reopening,
/// and the installation settled and released; 1 when refused before any
/// transaction, or when the transaction is definitively not applied, with
/// the installation settled; 2 for an unusable invocation, option or
/// configuration (nothing owned or changed); 3 when whether it applied is
/// not established, the applied result is not verified, or the installation
/// could not be settled.
#[cfg(target_os = "linux")]
fn credential_reset(
    named: &Path,
    options: &[OsString],
    variable: &dyn Fn(&str) -> Option<OsString>,
    entry: &mut dyn FnMut() -> Result<(authentication::CredentialText, authentication::CredentialText), authentication::reconstruction::terminal::EntryError>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use authentication::reset::{self, Request, Transition};
    use serde_json::Value;
    let [acknowledgement, confirmation] = match reset_options(options) {
        Ok(parsed) => parsed,
        Err(problem) => {
            // Refused whether or not the explanation can be written.
            let _ = writeln!(err, "{NAME}: {problem}; nothing was reset");
            let _ = write!(err, "{}", usage());
            return Ok(2);
        }
    };
    let Some(OperatorConfiguration { root, paths, .. }) = operator_configuration(&[named], named, "reset", variable, err)? else {
        return Ok(2);
    };
    let text = |value: &str| Value::String(value.to_owned());
    let program = match authentication::service::worker_program() {
        Ok(program) => program,
        Err(e) => {
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("refusal", text("unavailable")), ("transition", text("none")), ("reason", text(&format!("the credential computation program is unavailable: {e}")))]))?;
            return Ok(1);
        }
    };
    let installation = match authentication::Installation::establish(&root, &paths) {
        Ok(installation) => installation,
        Err(e) => {
            let reason = format!("cannot own the installation: {e}");
            let next = "stop whatever holds the installation (the deployment, another operator command), examine again and reset with the new reference";
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("refusal", text("ownership")), ("transition", text("none")), ("ownership", text("not-acquired")), ("next", text(next)), ("reason", text(&reason))]))?;
            return Ok(1);
        }
    };
    let request = Request { acknowledgement: &acknowledgement, confirmation: &confirmation, entry, program: &program };
    let report = reset::reset(&installation, request);
    let settled = installation.release().map_err(|(_, error)| error);
    let (outcome, code) = match (&report.failure, &settled, report.transition) {
        (None, Ok(()), Transition::Applied) => ("reset", 0),
        (_, Err(_), _) => ("unsettled", 3),
        (Some(_), Ok(()), Transition::None) => ("refused", 1),
        (Some(_), Ok(()), Transition::RolledBack | Transition::Superseded | Transition::NotApplied) => ("not-applied", 1),
        (_, Ok(()), _) => ("uncertain", 3),
    };
    let reason = match (&report.failure, &settled) {
        (Some(failure), _) => Some(failure.to_string()),
        (None, Err(error)) => Some(format!("the installation's custody was not settled: {error}")),
        (None, Ok(())) => None,
    };
    let next = match (outcome, &report.failure) {
        ("reset", _) => "restart the deployment explicitly (nothing was restarted) and sign in with the same username and the new password",
        ("unsettled", _) => "the installation's custody was not settled: examine the installation again before anything else",
        (_, Some(failure)) => failure.next(),
        (_, None) => "examine the installation again",
    };
    let mut fields = vec![("outcome", text(outcome))];
    fields.extend(reset_fields(&report.examination, report.failure.as_ref()));
    fields.extend([
        ("reference", report.examination.reference.as_deref().map_or(Value::Null, text)),
        ("transition", text(report.transition.name())),
        ("generation_after", report.generation_after.filter(|_| report.transition == Transition::Applied).map_or(Value::Null, Value::from)),
        ("sessions_invalidated", report.sessions_invalidated.filter(|_| report.transition == Transition::Applied).map_or(Value::Null, Value::from)),
        // The mode the examined authority holds; the reset never changes it.
        ("authentication", match (&report.failure, &report.examination.username) {
            (Some(reset::Failure::Disabled), _) => text("disabled"),
            (_, Some(_)) => text("enabled"),
            (_, None) => Value::Null,
        }),
        ("database", text(if settled.is_ok() { "closed" } else { "unconfirmed" })),
        ("ownership", text(if settled.is_ok() { "released" } else { "retained" })),
        ("next", text(next)),
        ("reason", reason.as_deref().map_or(Value::Null, text)),
    ]);
    writeln!(out, "{}", json_line(&fields))?;
    Ok(code)
}

/// What the operator declares, acknowledges and authorizes before an
/// irrecoverable-pepper replacement (NAA-WP7-C-D03, D05, D07, D09), stated by
/// every eligible examination: consequences of the declared loss, as
/// distinct from the facts the accounting establishes.
#[cfg(target_os = "linux")]
const PEPPER_LOSS_CONSEQUENCES: [&str; 12] = [
    "irrecoverability is your declaration: nothing observed proves that the original pepper cannot be recovered, and missing or wrong recovery material does not; if a verified export may exist, use --examine-authentication-recovery instead",
    "the declaration is permanent: the original pepper never returns to operation in this installation, and recovery exports of it are refused afterwards as pepper-declared-lost",
    "every existing creation operation's owner key becomes permanently unreproducible: historical ownership is lost, also under the same operator username, and nothing manufactures it",
    "every outstanding creation ticket and recovery ticket fails closed and none is reissued",
    "no stored payload fingerprint can be compared with re-delivered content again, and none is recomputed",
    "disabled-mode visitor ownership, outstanding Page Undo receipts and existing sessions and credentials are lost",
    "accepted unresolved creation operations are preserved unresolved unless their separate no-effect closure is confirmed; completed results and receipts are preserved",
    "native durable operations keep their own recovery and settlement; the creation generation is not rotated",
    "the damaged authentication authority is retired and preserved under authentication-retired/, never deleted; the application database, projects and artwork are otherwise unchanged",
    "a fresh pepper, store and binding replace the former ones; the installation identity is kept",
    "disabled mode gives operator access to anyone who can reach the frontend until authentication is enabled",
    "the deployment is not restarted: create and verify a new independent recovery export first, then start it explicitly",
];

/// The aggregate accounting of a pepper-loss report: the ledger's own
/// terms, counts only.
#[cfg(target_os = "linux")]
fn pepper_loss_accounting(accounting: &persistence::pepper_loss::Accounting) -> serde_json::Value {
    serde_json::json!({
        "issued_unused": accounting.issued,
        "issued_expired": accounting.issued_expired,
        "accepted_unresolved": accounting.accepted_closable + accounting.accepted_preserved,
        "accepted_closable_no_effect": accounting.accepted_closable,
        "accepted_requiring_preservation": accounting.accepted_preserved,
        "committed_with_durable_results": accounting.committed,
        "rejected": accounting.rejected,
        "closed": accounting.closed,
        "closed_after_pepper_loss": accounting.closed_after_loss,
        "earlier_generation": accounting.historical,
        "native_operations_independently_recoverable": accounting.native_unsettled,
        "page_undo_outstanding": accounting.undo_outstanding,
        "ownership_unreproducible_after_replacement": accounting.total,
        "fingerprints_unverifiable_after_replacement": accounting.fingerprinted,
    })
}

/// The examination's own fields of a pepper-loss report line.
#[cfg(target_os = "linux")]
fn pepper_loss_fields(examination: &authentication::pepper_loss::Examination, failure: Option<&authentication::pepper_loss::Failure>) -> Vec<(&'static str, serde_json::Value)> {
    use authentication::pepper_loss::Found;
    use persistence::pepper_loss::Examined;
    use serde_json::Value;
    let text = |value: &str| Value::String(value.to_owned());
    let phase = examination.phase.as_ref().map_or(Value::Null, |phase| {
        serde_json::json!({
            "former_store": phase.former.hex(),
            "store": phase.store.hex(),
            "former_pepper_binding": phase.former_binding.map(|binding| binding.hex()),
            "intent": "committed",
            "condition": phase.record.condition.name(),
            "retired": phase.retired,
            "retirement": phase.completion.map_or("incomplete", |disposition| disposition.name()),
            "mode": phase.record.mode.name(),
            "closure": matches!(phase.record.closure, authentication::pepper_loss::record::Closure::Close { .. }),
            "replacement": match (&phase.found, phase.completion.is_some()) {
                (Found::Absent, _) => "absent",
                (Found::Replacement { .. }, _) => "complete",
                (Found::Incomplete, _) => "incomplete",
                (Found::IncompleteJournal, _) => "incomplete-with-journal",
                (Found::Other, false) => "none-original-authority",
                (Found::Other, true) => "unidentified",
            },
        })
    });
    let logical = |standing: persistence::identity::Standing, source: &str| match standing {
        persistence::identity::Standing::Established(identity) => serde_json::json!({ "standing": "established", "identity": identity.hex().as_str(), "read_from": source }),
        persistence::identity::Standing::Absent => serde_json::json!({ "standing": "enrollment-required", "identity": null, "read_from": source }),
    };
    let application = match &examination.application {
        None => Value::Null,
        Some(Examined::Pending { main, .. }) => serde_json::json!({
            "database": "write-ahead-log-pending",
            "logical_identity": logical(*main, "main-file-only"),
            "generation": null,
            "accounting": null,
        }),
        Some(Examined::Settled { identity, generation, accounting, .. }) => serde_json::json!({
            "database": "settled",
            "logical_identity": logical(*identity, "settled-database"),
            "generation": generation,
            "accounting": pepper_loss_accounting(accounting),
        }),
    };
    let completed = examination.completed.as_ref().map_or(Value::Null, |record| {
        serde_json::json!({
            "former_store": record.former.hex(),
            "former_evidence_version": if record.former_binding.is_some() { 2 } else { 1 },
            "former_pepper_binding": record.former_binding.map(|binding| binding.hex()),
            "declaration": "operator",
            "condition": record.condition.name(),
            "mode": record.mode.name(),
            "closure": matches!(record.closure, authentication::pepper_loss::record::Closure::Close { .. }),
            "retirement": examination.completed_retirement.map(|disposition| disposition.name()),
        })
    });
    vec![
        ("refusal", failure.map_or(Value::Null, |failure| text(failure.class()))),
        ("installation", examination.installation.map_or(Value::Null, |identity| text(&identity.hex()))),
        ("standing", examination.standing.as_deref().map_or(Value::Null, text)),
        ("evidence_version", examination.version.map_or(Value::Null, Value::from)),
        ("trusted_pepper_binding", examination.binding.map_or(Value::Null, |binding| text(&binding.hex()))),
        ("observed_condition", examination.condition.map_or(Value::Null, |condition| text(condition.name()))),
        ("resumable", Value::Bool(examination.resumable)),
        ("prepared_uncommitted_attempts", Value::from(examination.prepared)),
        ("phase", phase),
        ("application", application),
        ("completed_replacement", completed),
    ]
}

/// Runs the operator's pepper-loss examination ([`EXAMINE_PEPPER_LOSS_FLAG`]).
/// Exit status 0 when the installation is eligible or resumable (a
/// reference is reported), 1 when refused, 2 for an unusable invocation or
/// configuration, 3 when the installation's custody could not be settled
/// afterwards. Nothing is changed in any case.
#[cfg(target_os = "linux")]
fn pepper_loss_examination(named: &Path, variable: &dyn Fn(&str) -> Option<OsString>, out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    use serde_json::Value;
    let Some(OperatorConfiguration { root, database, paths, .. }) = operator_configuration(&[named], named, "examined", variable, err)? else {
        return Ok(2);
    };
    let text = |value: &str| Value::String(value.to_owned());
    let installation = match authentication::Installation::establish(&root, &paths) {
        Ok(installation) => installation,
        Err(e) => {
            let reason = format!("cannot own the installation: {e}");
            let next = "stop whatever holds the installation (the deployment, another operator command) and examine again";
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("refusal", text("ownership")), ("changed", text("nothing")), ("ownership", text("not-acquired")), ("next", text(next)), ("reason", text(&reason))]))?;
            return Ok(1);
        }
    };
    let now = persistence_now();
    let examination = authentication::pepper_loss::examine(&installation, &database, now);
    let settled = installation.release().map_err(|(_, error)| error);
    let eligible = examination.failure.is_none() && examination.reference.is_some();
    let (outcome, code) = match (&settled, eligible) {
        (Err(_), _) => ("unsettled", 3),
        (Ok(()), true) if examination.resumable => ("resumable", 0),
        (Ok(()), true) => ("eligible", 0),
        (Ok(()), false) => ("refused", 1),
    };
    let reason = match (&examination.failure, &settled) {
        (_, Err(error)) => Some(format!("the installation's custody was not settled: {error}")),
        (Some(failure), Ok(())) => Some(failure.to_string()),
        (None, Ok(())) => None,
    };
    let next = match (outcome, examination.failure.as_ref().map(authentication::pepper_loss::Failure::class)) {
        ("resumable", _) if matches!(examination.application, Some(persistence::pepper_loss::Examined::Pending { .. })) => "resume with --replace-lost-pepper and the same mode, operator and closure selection, passing this reference to every confirmation: the attempt's own interrupted closure left the write-ahead log, which only the resumed closure session settles",
        ("eligible", _) if examination.version == Some(2) => "if a verified recovery export may exist, use --examine-authentication-recovery instead; otherwise declare the loss with --replace-lost-pepper, passing this reference to every confirmation, from an interactive terminal for enabled mode with the deployment stopped",
        ("eligible", _) => "version-1 authority binds no pepper and has no recovery export: declare the loss with --replace-lost-pepper, passing this reference to every confirmation, from an interactive terminal for enabled mode with the deployment stopped",
        ("resumable", _) => "resume with --replace-lost-pepper and the same mode, operator and closure selection, passing this reference to every confirmation",
        ("unsettled", _) => "the installation's custody was not settled: examine the installation again before anything else",
        (_, Some("healthy-authority")) => "nothing is lost: forgotten credentials are the emergency reset (--examine-authentication-reset); a pepper is never replaced while its authority is healthy",
        (_, Some("application-journal-pending" | "application-journal-unresolved")) => "the application database's journal is unresolved: this procedure never settles it to make an installation eligible; resolve why it was left and settle it through the application's ordinary database opening, then examine again",
        (_, Some("application-database-identity-mismatch")) => "the configured application database does not hold the logical identity the committed replacement binds (another database, or none): nothing is adopted, overridden or enrolled; configure the database the replacement was confirmed against and examine again, or seek support",
        (_, Some("application-database-identity-invalid")) => "the application database's logical identity is malformed or contradictory: it is never treated as absent or replaced; leave the database as it is and seek support",
        (_, Some("missing-intent" | "ambiguous-replacement")) => "the committed replacement's durable records are missing, inconsistent or ambiguous: nothing proceeds and nothing is manufactured; leave the installation as it is and seek support",
        (_, Some("unresolved-journal")) => "the authority depends on a hot rollback journal that examination does not settle: resolve it before anything else",
        (_, Some("interrupted-reconstruction")) => "an emergency reconstruction is interrupted: resume it with --examine-authentication-recovery and --reconstruct-authentication",
        (_, Some("legacy-unconverted")) => "the installation's outgoing authority is not converted: convert it with --convert-installation",
        (_, Some("missing-trusted-evidence" | "damaged-evidence")) => "trusted installation identity evidence is missing or damaged: that is a separate condition, not a pepper loss",
        _ => "resolve the reported condition and examine again; nothing authorizes a replacement meanwhile",
    };
    let mut fields = vec![("outcome", text(outcome))];
    fields.extend(pepper_loss_fields(&examination, examination.failure.as_ref()));
    fields.extend([
        ("reference", examination.reference.as_deref().filter(|_| eligible).map_or(Value::Null, text)),
        ("consequences", if eligible { Value::Array(PEPPER_LOSS_CONSEQUENCES.iter().map(|line| text(line)).collect()) } else { Value::Null }),
        ("changed", text("nothing")),
        ("database", text(if settled.is_ok() { "closed" } else { "unconfirmed" })),
        ("ownership", text(if settled.is_ok() { "released" } else { "retained" })),
        ("next", text(next)),
        ("reason", reason.as_deref().map_or(Value::Null, text)),
    ]);
    writeln!(out, "{}", json_line(&fields))?;
    Ok(code)
}

/// The clock of the pepper-loss commands: epoch milliseconds.
#[cfg(target_os = "linux")]
fn persistence_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// The replacement's options, parsed: each at most once, in any order, every
/// reference well formed (64 lowercase hex digits). `Err` carries the usage
/// problem.
#[cfg(target_os = "linux")]
struct PepperReplacementOptions {
    mode: authentication::reconstruction::Mode,
    /// Declaration, acknowledgement and confirmation.
    references: [String; 3],
    disabled: Option<String>,
    closure: Option<String>,
}

#[cfg(target_os = "linux")]
fn pepper_replacement_options(options: &[OsString]) -> Result<PepperReplacementOptions, String> {
    use authentication::reconstruction::Mode;
    const NAMES: [&str; 7] = [
        "--mode",
        "--declare-pepper-irrecoverable",
        "--acknowledge-ownership-loss",
        "--confirm-pepper-replacement",
        "--confirm-disabled-authentication",
        "--operator-username",
        "--close-unexecuted-creation-operations",
    ];
    let mut values: [Option<String>; 7] = Default::default();
    let mut rest = options;
    while let [name, value, tail @ ..] = rest {
        let index = NAMES.iter().position(|known| name == known).ok_or_else(|| format!("unknown option or operand {}", name.to_string_lossy()))?;
        let value = value.to_str().ok_or_else(|| format!("{} needs a text value", NAMES[index]))?;
        if ![0, 5].contains(&index) && !authentication::reset::well_formed(value) {
            return Err(format!("{} needs the 64-hex-digit reference of --examine-pepper-loss", NAMES[index]));
        }
        if values[index].replace(value.to_owned()).is_some() {
            return Err(format!("{} is given more than once", NAMES[index]));
        }
        rest = tail;
    }
    if let [name] = rest {
        return Err(format!("{} has no value", name.to_string_lossy()));
    }
    let [mode, declaration, acknowledgement, confirmation, disabled, username, closure] = values;
    let mode = mode.ok_or("--mode enabled|disabled is required: there is no default authentication mode")?;
    let mode = Mode::parse(&mode, username.as_deref()).map_err(str::to_owned)?;
    let declaration = declaration.ok_or("--declare-pepper-irrecoverable <reference> is required: the operator's declaration that the original pepper is irrecoverable")?;
    let acknowledgement = acknowledgement.ok_or("--acknowledge-ownership-loss <reference> is required: the acknowledgement of permanent historical ownership and capability loss")?;
    let confirmation = confirmation.ok_or("--confirm-pepper-replacement <reference> is required: the authorization of replacement authority")?;
    match (&mode, &disabled) {
        (Mode::Disabled, None) => {
            return Err("disabled mode requires --confirm-disabled-authentication <reference>: anyone who can reach the frontend has operator access until authentication is enabled".to_owned());
        }
        (Mode::Enabled { .. }, Some(_)) => return Err("--confirm-disabled-authentication applies to disabled mode only".to_owned()),
        _ => {}
    }
    Ok(PepperReplacementOptions { mode, references: [declaration, acknowledgement, confirmation], disabled, closure })
}

/// Runs the operator's irrecoverable-pepper replacement
/// ([`REPLACE_PEPPER_FLAG`]). Exit status 0 once the replacement is published
/// active with its new binding, re-examined as established and the
/// installation settled and released; 1 when refused, or not committed,
/// with nothing authoritative changed by this invocation (where reported,
/// an inert prepared attempt and its intent remain); 2 for an unusable invocation,
/// option or configuration (nothing owned or changed); 3 when the
/// replacement committed and did not complete, an outcome is uncertain, or
/// the installation could not be settled: the installation then refuses
/// ordinary startup until an explicit examination and resumption complete
/// it.
#[cfg(target_os = "linux")]
fn pepper_replacement(
    named: &Path,
    options: &[OsString],
    variable: &dyn Fn(&str) -> Option<OsString>,
    entry: &mut dyn FnMut() -> Result<(authentication::CredentialText, authentication::CredentialText), authentication::reconstruction::terminal::EntryError>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use authentication::pepper_loss::{self, Progress, Request};
    use authentication::reconstruction::Mode;
    use serde_json::Value;
    let parsed = match pepper_replacement_options(options) {
        Ok(parsed) => parsed,
        Err(problem) => {
            // Refused whether or not the explanation can be written.
            let _ = writeln!(err, "{NAME}: {problem}; nothing was replaced");
            let _ = write!(err, "{}", usage());
            return Ok(2);
        }
    };
    let Some(OperatorConfiguration { root, database, paths, .. }) = operator_configuration(&[named], named, "replaced", variable, err)? else {
        return Ok(2);
    };
    let text = |value: &str| Value::String(value.to_owned());
    let program = match authentication::service::worker_program() {
        Ok(program) => program,
        Err(e) => {
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("refusal", text("unavailable")), ("progress", text(Progress::Unchanged.name())), ("reason", text(&format!("the credential computation program is unavailable: {e}")))]))?;
            return Ok(1);
        }
    };
    let installation = match authentication::Installation::establish(&root, &paths) {
        Ok(installation) => installation,
        Err(e) => {
            let reason = format!("cannot own the installation: {e}");
            let next = "stop whatever holds the installation (the deployment, another operator command), examine again and confirm the new reference";
            writeln!(out, "{}", json_line(&[("outcome", text("refused")), ("refusal", text("ownership")), ("progress", text(Progress::Unchanged.name())), ("ownership", text("not-acquired")), ("next", text(next)), ("reason", text(&reason))]))?;
            return Ok(1);
        }
    };
    let [declaration, acknowledgement, confirmation] = &parsed.references;
    let username = match &parsed.mode {
        Mode::Enabled { username } => Some(username.clone()),
        Mode::Disabled => None,
    };
    let request = Request {
        database: &database,
        mode: parsed.mode.clone(),
        declaration,
        acknowledgement,
        confirmation,
        disabled: parsed.disabled.as_deref(),
        closure: parsed.closure.as_deref(),
        entry,
        program: &program,
        now: &persistence_now,
    };
    let report = pepper_loss::replace(&installation, request);
    let settled = installation.release().map_err(|(_, error)| error);
    // Before the commitment nothing authoritative changed: a prepared intent
    // beside `active` evidence authorizes nothing, whatever its publication.
    let uncertain = matches!(report.progress, Progress::EnrollmentUncertain | Progress::CommitmentUncertain | Progress::CompletionUncertain)
        || (report.progress >= Progress::Committed && report.failure.as_ref().is_some_and(pepper_loss::Failure::uncertain));
    let (outcome, code) = match (&report.failure, &settled, report.progress) {
        (None, Ok(()), Progress::Confirmed) => ("replaced", 0),
        (None, _, _) => ("unsettled", 3),
        (Some(_), _, _) if uncertain => ("uncertain", 3),
        (Some(_), Ok(()), Progress::Unchanged | Progress::Enrolled | Progress::Prepared) => ("refused", 1),
        (Some(_), _, _) => ("interrupted", 3),
    };
    let reason = match (&report.failure, &settled) {
        (Some(failure), _) => Some(failure.to_string()),
        (None, Err(error)) => Some(format!("the installation's custody was not settled: {error}")),
        (None, Ok(())) => None,
    };
    let next = match outcome {
        "replaced" => "do not restart yet: create a new recovery export with --export-pepper-recovery, verify it with --examine-authentication-recovery, store it independently of this installation, then start the deployment explicitly; nothing was restarted",
        "refused" if report.progress == Progress::Prepared => "nothing was committed: the original authority remains authoritative and the prepared attempt directory is inert and kept; examine the installation again (its reference changed) before another attempt",
        "refused" if report.progress == Progress::Enrolled => "nothing was committed: the application database's logical identity was durably enrolled (its one reserved metadata entry, reused by any later attempt) and nothing else changed; the original authority remains authoritative; examine the installation again (its reference changed) before another attempt",
        "refused" => "nothing was changed: examine the installation again before another attempt",
        "uncertain" if report.progress == Progress::EnrollmentUncertain => "nothing was committed and the original authority remains authoritative, but whether the application database's logical identity was enrolled is not established: examine the installation again, which reports the identity as established or still to be enrolled, before another attempt",
        _ => "ordinary startup is refused until the replacement is completed: examine the installation with --examine-pepper-loss and resume with --replace-lost-pepper, the same mode, operator and closure selection, and the new reference",
    };
    let closure = report.closure.map_or(Value::Null, |closure| match closure {
        pepper_loss::record::Closure::Preserve => text("preserve"),
        pepper_loss::record::Closure::Close { .. } => text("close-unexecuted"),
    });
    let mut fields = vec![("outcome", text(outcome))];
    fields.extend(pepper_loss_fields(&report.examination, report.failure.as_ref()));
    fields.extend([
        ("mode", text(parsed.mode.name())),
        ("operator_username", username.as_deref().map_or(Value::Null, text)),
        ("declaration", text("operator")),
        ("closure", closure),
        ("closed_after_pepper_loss", report.closed.map_or(Value::Null, |tally| serde_json::json!({ "rows": tally.invocation, "transactions": tally.pages }))),
        (
            "closure_accounting",
            report.closed.map_or(Value::Null, |tally| {
                serde_json::json!({
                    "previously_closed": tally.baseline,
                    "closed_by_this_attempt": tally.attempt,
                    "closed_by_this_invocation": tally.invocation,
                    "transactions": tally.pages,
                    "remaining": tally.remaining,
                    "cumulative_after_pepper_loss": tally.baseline + tally.attempt,
                })
            }),
        ),
        ("store", report.store.map_or(Value::Null, |store| text(&store.hex()))),
        ("new_pepper_binding", report.binding.map_or(Value::Null, |binding| text(&binding.hex()))),
        ("application_database_identity", report.database.map_or(Value::Null, |identity| text(identity.hex().as_str()))),
        (
            "identity_enrollment",
            text(match (report.enrolled, report.progress) {
                (Some(_), Progress::EnrollmentUncertain) => "uncertain",
                (Some(_), _) => "enrolled",
                (None, _) if report.database.is_some() => "existing",
                (None, _) => "none",
            }),
        ),
        ("progress", text(report.progress.name())),
        ("retired_authority", report.retired.as_ref().map_or(Value::Null, |path| text(&path.to_string_lossy()))),
        ("replacement", text(if report.kept { "kept-from-interrupted-attempt" } else if report.progress >= Progress::Established { "established" } else { "none" })),
        ("recovery_export", text(if outcome == "replaced" { "required-before-restart" } else { "not-applicable" })),
        ("database", text(if settled.is_ok() { "closed" } else { "unconfirmed" })),
        ("ownership", text(if settled.is_ok() { "released" } else { "retained" })),
        ("next", text(next)),
        ("reason", reason.as_deref().map_or(Value::Null, text)),
    ]);
    writeln!(out, "{}", json_line(&fields))?;
    Ok(code)
}

/// Blocks `SIGTERM`, `SIGINT` and `SIGHUP` for this thread and every thread
/// it starts, and starts the one thread that receives them: the first begins
/// the governed stop, later ones change nothing.
#[cfg(target_os = "linux")]
fn receive_termination() -> io::Result<()> {
    // SAFETY: a zeroed sigset_t is valid storage for sigemptyset, which
    // initializes it; the set is then only read.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: initializing and applying a set this function owns.
    unsafe {
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, signal);
        }
        let blocked = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        if blocked != 0 {
            return Err(io::Error::from_raw_os_error(blocked));
        }
    }
    std::thread::Builder::new().name("creatorcrate-signals".to_owned()).spawn(move || {
        loop {
            let mut received = 0;
            // SAFETY: waits for a signal of the set this thread owns.
            if unsafe { libc::sigwait(&set, &mut received) } == 0 {
                connected::stop(&format!("received signal {received}"));
            }
        }
    })?;
    Ok(())
}

/// Runs the database initializer for [`INITIALIZE_FLAG`]; an authority word
/// other than the four accepted is a usage error.
#[cfg(target_os = "linux")]
fn initialize_database(
    database: &Path,
    migrations: &Path,
    (creation, installation): (&OsString, &OsString),
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    use persistence::initialize::{self, Creation, Installation};
    let creation = match creation.to_str() {
        Some("create") => Some(Creation::Authorized),
        Some("existing") => Some(Creation::Refused),
        _ => None,
    };
    let installation = match installation.to_str() {
        Some("install-candidate") => Some(Installation::Authorized),
        Some("existing-candidate") => Some(Installation::Refused),
        _ => None,
    };
    let (Some(creation), Some(installation)) = (creation, installation) else {
        let _ = write!(err, "{}", usage());
        return Ok(2);
    };
    match initialize::initialize(database, migrations, creation, installation) {
        Ok(initialized) => {
            let report = serde_json::json!({
                "initialized": true,
                "generation": initialized.generation,
                "applied": initialized.applied,
                "candidate": initialized.candidate.name(),
            });
            writeln!(out, "{report}")?;
            Ok(0)
        }
        Err(error) => {
            writeln!(out, "{}", initialize::report::failure_line(&error))?;
            Ok(1)
        }
    }
}

/// Exit status 2 follows the conventional "usage error" code. The protocol
/// session starts only for the exact private flag, so any other invocation is
/// rejected rather than silently waiting on stdin. Arguments stay `OsString` so
/// a non-UTF-8 argument is an ordinary usage error instead of a panic.
fn run(
    args: &[OsString],
    input: &mut impl Read,
    out: &mut (impl Write + Send),
    err: &mut (impl Write + Send),
    stdio: bool,
) -> io::Result<u8> {
    let ends = Ends { input, out, stdio };
    match args {
        [flag] if flag == PROTOCOL_FLAG => Ok(ends.serve(err, None)),
        #[cfg(target_os = "linux")]
        [flag, jobs, input_root, workspace_root] if flag == PROTOCOL_FLAG && jobs == JOBS_FLAG => {
            serve_jobs(
                Path::new(input_root),
                Path::new(workspace_root),
                None,
                None,
                None,
                ends,
                err,
            )
        }
        #[cfg(target_os = "linux")]
        [flag, jobs, input_root, workspace_root, codec, node, adapter]
            if flag == PROTOCOL_FLAG && jobs == JOBS_FLAG && codec == CODEC_FLAG =>
        {
            serve_jobs(
                Path::new(input_root),
                Path::new(workspace_root),
                Some((Path::new(node), Path::new(adapter))),
                None,
                None,
                ends,
                err,
            )
        }
        #[cfg(target_os = "linux")]
        [flag, jobs, input_root, workspace_root, db_flag, database, generation]
            if flag == PROTOCOL_FLAG
                && jobs == JOBS_FLAG
                && db_flag == DATABASE_FLAG
                && generation.to_str().is_some() =>
        {
            serve_jobs(
                Path::new(input_root),
                Path::new(workspace_root),
                None,
                Some((Path::new(database), generation.to_str().unwrap_or_default())),
                None,
                ends,
                err,
            )
        }
        #[cfg(target_os = "linux")]
        [
            flag,
            jobs,
            input_root,
            workspace_root,
            db_flag,
            database,
            generation,
            recovery_flag,
            projects,
            native,
            label,
        ] if flag == PROTOCOL_FLAG
            && jobs == JOBS_FLAG
            && db_flag == DATABASE_FLAG
            && recovery_flag == RECOVERY_FLAG
            && generation.to_str().is_some()
            && label.to_str().is_some() =>
        {
            serve_jobs(
                Path::new(input_root),
                Path::new(workspace_root),
                None,
                Some((Path::new(database), generation.to_str().unwrap_or_default())),
                Some((
                    Path::new(projects),
                    Path::new(native),
                    label.to_str().unwrap_or_default(),
                )),
                ends,
                err,
            )
        }
        #[cfg(target_os = "linux")]
        [flag, jobs, input_root, workspace_root, codec, node, adapter, db_flag, database, generation]
            if flag == PROTOCOL_FLAG
                && jobs == JOBS_FLAG
                && codec == CODEC_FLAG
                && db_flag == DATABASE_FLAG
                && generation.to_str().is_some() =>
        {
            serve_jobs(
                Path::new(input_root),
                Path::new(workspace_root),
                Some((Path::new(node), Path::new(adapter))),
                Some((Path::new(database), generation.to_str().unwrap_or_default())),
                None,
                ends,
                err,
            )
        }
        #[cfg(target_os = "linux")]
        [flag, production, database, generation, projects, node, adapter]
            if flag == PROTOCOL_FLAG
                && production == PRODUCTION_FLAG
                && generation.to_str().is_some() =>
        {
            serve_production(
                Path::new(database),
                generation.to_str().unwrap_or_default(),
                Path::new(projects),
                (Path::new(node), Path::new(adapter)),
                ends,
                err,
            )
        }
        #[cfg(target_os = "linux")]
        [flag, node, script, adapter, migrations] if flag == SERVE_FLAG => {
            Ok(deployment([node, script, adapter, migrations].map(Path::new), &|name| env::var_os(name), err))
        }
        #[cfg(target_os = "linux")]
        [flag, named, migrations] if flag == INITIALIZE_INSTALLATION_FLAG => {
            installation_initialization(Path::new(named), Path::new(migrations), &|name| env::var_os(name), ends.out, err)
        }
        #[cfg(target_os = "linux")]
        [flag, named, first, second, third] if flag == CONVERT_INSTALLATION_FLAG => {
            installation_conversion(Path::new(named), [first, second, third], &|name| env::var_os(name), ends.out, err)
        }
        #[cfg(target_os = "linux")]
        [flag, existing, named, first, second, third] if flag == MIGRATE_INSTALLATION_FLAG => installation_migration(
            Path::new(existing),
            Path::new(named),
            [first, second, third],
            &|name| env::var_os(name),
            ends.out,
            err,
        ),
        #[cfg(target_os = "linux")]
        [flag, named, export, key] if flag == EXPORT_RECOVERY_FLAG => {
            recovery_export(Path::new(named), [Path::new(export), Path::new(key)], &|name| env::var_os(name), ends.out, err)
        }
        #[cfg(target_os = "linux")]
        [flag, named, export, key] if flag == EXAMINE_RECOVERY_FLAG => {
            recovery_examination(Path::new(named), [Path::new(export), Path::new(key)], &|name| env::var_os(name), ends.out, err)
        }
        #[cfg(target_os = "linux")]
        [flag, named, export, key, options @ ..] if flag == RECONSTRUCT_FLAG => authentication_reconstruction(
            Path::new(named),
            [Path::new(export), Path::new(key)],
            options,
            &|name| env::var_os(name),
            &mut authentication::reconstruction::terminal_entry,
            ends.out,
            err,
        ),
        #[cfg(target_os = "linux")]
        [flag, named] if flag == EXAMINE_RESET_FLAG => reset_examination(Path::new(named), &|name| env::var_os(name), ends.out, err),
        #[cfg(target_os = "linux")]
        [flag, named, options @ ..] if flag == RESET_FLAG => credential_reset(
            Path::new(named),
            options,
            &|name| env::var_os(name),
            &mut authentication::reset::terminal_entry,
            ends.out,
            err,
        ),
        #[cfg(target_os = "linux")]
        [flag, named] if flag == EXAMINE_PEPPER_LOSS_FLAG => pepper_loss_examination(Path::new(named), &|name| env::var_os(name), ends.out, err),
        #[cfg(target_os = "linux")]
        [flag, named, options @ ..] if flag == REPLACE_PEPPER_FLAG => pepper_replacement(
            Path::new(named),
            options,
            &|name| env::var_os(name),
            &mut authentication::pepper_loss::terminal_entry,
            ends.out,
            err,
        ),
        #[cfg(target_os = "linux")]
        [flag, database, migrations, creation, installation] if flag == INITIALIZE_FLAG => {
            initialize_database(
                Path::new(database),
                Path::new(migrations),
                (creation, installation),
                ends.out,
                err,
            )
        }
        #[cfg(target_os = "linux")]
        [flag, database, generation] if flag == EFFECTS_FLAG && generation.to_str().is_some() => {
            effects_qualification::writer(
                Path::new(database),
                generation.to_str().unwrap_or_default(),
                ends.input,
                ends.out,
            )
        }
        [flag] if flag == "--version" || flag == "-V" => {
            writeln!(ends.out, "{}", version_line())?;
            Ok(0)
        }
        [flag] if flag == "--build-info" => {
            write!(ends.out, "{}", build_info())?;
            Ok(0)
        }
        #[cfg(target_os = "linux")]
        [flag, database, generation, projects, native, node, adapter] if flag == QUALIFY_CONVERT_FLAG && generation.to_str().is_some() => {
            let qualified = convert::qualification::qualify(
                (Path::new(database), generation.to_str().unwrap_or_default()),
                (Path::new(projects), Path::new(native)),
                (Path::new(node), Path::new(adapter)),
                ends.input,
                ends.out,
            );
            match qualified {
                Ok(code) => Ok(code),
                Err(e) => {
                    writeln!(err, "{NAME}: the Convert qualification failed: {e}")?;
                    Ok(1)
                }
            }
        }
        #[cfg(target_os = "linux")]
        [flag, root] if flag == QUALIFY_FS_FLAG => {
            fs_qualification::qualify(Path::new(root), &Default::default(), ends.out)
        }
        #[cfg(target_os = "linux")]
        [flag, root, size_flag, size]
            if flag == QUALIFY_FS_FLAG
                && size_flag == LARGE_FILE_FLAG
                && large_file_bytes(size).is_some() =>
        {
            let options = fs_qualification::Options {
                large_file_bytes: large_file_bytes(size).unwrap_or_default(),
            };
            fs_qualification::qualify(Path::new(root), &options, ends.out)
        }
        #[cfg(target_os = "linux")]
        [flag, dir, name] if flag == BLOCKING_READ_FLAG && name.to_str().is_some() => {
            let name = name.to_str().unwrap_or_default();
            match fs_qualification::blocking_read(Path::new(dir), name, ends.out) {
                Ok(code) => Ok(code),
                Err(e) => {
                    writeln!(err, "{NAME}: blocking read failed: {e}")?;
                    Ok(1)
                }
            }
        }
        #[cfg(target_os = "linux")]
        [flag, root, path] if flag == RANGE_READ_FLAG && path.to_str().is_some() => {
            let path = path.to_str().unwrap_or_default();
            read_qualification::range_read(Path::new(root), path, ends.input, ends.out, err)
        }
        #[cfg(target_os = "linux")]
        [flag, root, path, node, adapter]
            if flag == DECODER_INPUT_FLAG && path.to_str().is_some() =>
        {
            let path = path.to_str().unwrap_or_default();
            read_qualification::decoder_input(
                Path::new(root),
                path,
                Path::new(node),
                Path::new(adapter),
                ends.out,
                err,
            )
        }
        _ => {
            // The usage text is advisory: a protocol invocation's stderr is
            // non-blocking, and a write that cannot complete must not turn
            // the usage error into a general failure.
            let _ = write!(err, "{}", usage());
            Ok(2)
        }
    }
}

/// Runs a job-qualification session whose staging work may read only beneath
/// `input_root` and allocate workspaces only beneath `workspace_root`. With
/// `codec` (the Node.js executable and the adapter script) the session also
/// runs `archive` and `watermark` jobs. With `database` (the application
/// database and the generation the session is for) the session also holds the
/// native effect store, and refuses to start against any other generation.
/// With `recovery` as well (the projects root, the native workspace area and
/// the root label) the session offers the `recovery` capability; each
/// recovery job opens and closes its own connection for the same generation.
/// When the session ends, for whatever reason, it retires within one deadline
/// ([`retire_session`]): queued jobs are cancelled, running bodies are asked
/// to stop and no new physical call starts, while known outcomes are still
/// recorded; the process exits once every body has returned and settled and
/// the store has closed, or at the deadline, reporting what had not.
#[cfg(target_os = "linux")]
fn serve_jobs(
    input_root: &Path,
    workspace_root: &Path,
    codec: Option<(&Path, &Path)>,
    database: Option<(&Path, &str)>,
    recovery: Option<(&Path, &Path, &str)>,
    ends: Ends<'_, impl Read, impl Write + Send>,
    err: &mut (impl Write + Send),
) -> io::Result<u8> {
    let staging =
        match staging::Staging::open(input_root, workspace_root, staging::Limits::QUALIFICATION) {
            Ok(staging) => std::sync::Arc::new(staging),
            Err(e) => {
                let _ = writeln!(err, "{NAME}: cannot open the staging roots: {e}");
                return Ok(1);
            }
        };
    let codec = match codec
        .map(|(node, adapter)| {
            codec::Codec::node(node, adapter, Some(codec::Codec::QUALIFICATION_DEADLINE))
        })
        .transpose()
    {
        Ok(codec) => codec.map(std::sync::Arc::new),
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot use the codec: {e}");
            return Ok(1);
        }
    };
    let store = match database
        .map(|(path, generation)| persistence::Store::open_expecting(path, generation))
        .transpose()
    {
        Ok(store) => store,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot open the native database: {e}");
            return Ok(1);
        }
    };
    let composition = match (database, recovery) {
        (Some((path, generation)), Some((projects, native, label))) => {
            match recovery::job::Composition::open(path, generation, projects, native, label) {
                Ok(composition) => Some(std::sync::Arc::new(composition)),
                Err(e) => {
                    // An undelivered diagnostic never skips the store's close.
                    let _ = writeln!(err, "{NAME}: cannot open the recovery roots: {e}");
                    let _ = store.map(|store| close_store(store, err));
                    return Ok(1);
                }
            }
        }
        _ => None,
    };
    let limits = if composition.is_some() { jobs::Limits::qualification_of_projects() } else { jobs::Limits::QUALIFICATION };
    let engine = match jobs::Engine::new(limits) {
        Ok(engine) => engine,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot start job engine: {e}");
            let _ = store.map(|store| close_store(store, err));
            return Ok(1);
        }
    };
    let database = match (database, store) {
        (Some((path, generation)), Some(store)) => match own_database(&engine, path, generation, store, err) {
            Ok(reads) => Some(reads),
            Err(_) => {
                retire_session(&engine, None, 1, err);
                return Ok(1);
            }
        },
        _ => None,
    };
    let jobs = protocol::Jobs {
        engine: &engine,
        staging: Some(&staging),
        codec: codec.as_ref(),
        recovery: database
            .as_ref()
            .zip(composition.as_ref())
            .map(|(reads, composition)| protocol::Recovery { reads, composition }),
        gated: false,
        retires: true,
    };
    let code = ends.serve(err, Some(&jobs));
    drop(jobs);
    Ok(retire_session(&engine, database.as_ref(), code, err))
}

/// Hands the session's store, opened and initialized before the handshake,
/// to the session's write owner, the only holder of a writable connection of
/// the session from then on, and starts the session's read service; returns
/// the read service. No connection of the session remains with the protocol
/// thread. On failure, returns whether every connection it held was
/// confirmed closed.
#[cfg(target_os = "linux")]
fn own_database(
    engine: &jobs::Engine,
    database: &Path,
    generation: &str,
    store: persistence::Store,
    err: &mut impl Write,
) -> Result<reads::Reads, bool> {
    let reads = match reads::Reads::start(database, generation, std::sync::Arc::clone(engine.resources())) {
        Ok(reads) => reads,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot start the read service: {e}");
            return Err(close_store(store, err));
        }
    };
    if let Err((e, store)) = engine.start_writer_returning(store) {
        let _ = writeln!(err, "{NAME}: cannot start the database write owner: {e}");
        reads.join();
        // A store the write owner consumed before failing was not closed
        // under confirmation.
        let closed = store.is_some_and(|store| close_store(store, err));
        return Err(closed && reads.closed_cleanly());
    }
    Ok(reads)
}

/// The exit status of a session whose retirement did not complete by its
/// deadline: work was still running or a known outcome was left unrecorded.
/// Distinct from 1 (a failure) so its client can report incomplete retirement.
#[cfg(target_os = "linux")]
const INCOMPLETE_RETIREMENT: u8 = 3;
/// The unfinished jobs and abandoned writes the retirement report names one
/// by one; it counts the rest, so it stays within the supervisor's bounded
/// diagnostic tail.
#[cfg(target_os = "linux")]
const REPORTED: usize = 16;

/// Retires the session once its protocol session has ended, within the one
/// deadline already in force: its client's (`engine_shutdown`) or the one
/// the protocol session's end began (`protocol::Jobs::retires`), and the
/// provisional default only when neither began one (a composition that
/// failed before serving); never a renewed one. Retires the engine and the
/// read service together,
/// waits for both no longer than the deadline, and reports what it verified.
/// "job engine settled" only once every job settled and every worker was
/// joined; "native database closed" only once the write owner ended with its
/// store closed and every read thread ended with its connections closed, all
/// without failure. Anything else is reported as such, with the jobs still
/// running and the writes ended unsettled, and the session exits with
/// [`INCOMPLETE_RETIREMENT`] (or 1 after another failure): a timed-out wait
/// proves nothing stopped, and only the process's exit, which its client
/// confirms, ends what is left. Returns the exit status.
#[cfg(target_os = "linux")]
fn retire_session(
    engine: &jobs::Engine,
    reads: Option<&reads::Reads>,
    code: u8,
    err: &mut impl Write,
) -> u8 {
    retire_services(engine, reads, code, err).code
}

/// What retiring a session's services verified.
#[cfg(target_os = "linux")]
struct ServicesRetired {
    /// The session's exit status.
    code: u8,
    /// The write owner ended with its store closed, and every read thread
    /// was joined with its connections closed, all without failure: the only
    /// confirmation of the application database's closure.
    closed: bool,
}

/// [`retire_session`], also returning the database's closure standing. A
/// close that failed on a joined thread fails a worker session (1), whose
/// exit releases its connections; the connected composition, whose
/// installation an unconfirmed closure keeps owned, classifies it as
/// incomplete retirement instead (`connected::retire`).
#[cfg(target_os = "linux")]
fn retire_services(
    engine: &jobs::Engine,
    reads: Option<&reads::Reads>,
    code: u8,
    err: &mut impl Write,
) -> ServicesRetired {
    let deadline = engine
        .retirement_deadline()
        .unwrap_or_else(|| std::time::Instant::now() + jobs::RETIREMENT_BUDGET);
    let summary = engine.retire_by(deadline);
    if let Some(reads) = reads {
        reads.retire();
    }
    if !summary.settled() {
        let _ = writeln!(
            err,
            "{NAME}: waiting for {} running job(s) to settle",
            summary.running
        );
    }
    let retired = engine.join_by(deadline);
    let readers_joined = reads.is_none_or(|reads| reads.join_by(deadline));
    let settled = retired.settled();
    if settled {
        let _ = writeln!(err, "{NAME}: job engine settled");
    } else {
        let _ = writeln!(
            err,
            "{NAME}: job engine did not settle by the retirement deadline: {} job(s) still running",
            retired.unfinished.len()
        );
        for job in retired.unfinished.iter().take(REPORTED) {
            let write = match job.write {
                None => "none".to_owned(),
                Some(jobs::WriteView::Accepted) => "accepted".to_owned(),
                Some(jobs::WriteView::Deferred {
                    reason,
                    uncertain,
                    reopening,
                }) => {
                    format!("deferred ({reason}, uncertain: {uncertain}, reopening: {reopening})")
                }
            };
            let _ = writeln!(
                err,
                "{NAME}: unfinished job {} ({}, project {}): issuing {}, write {write}, operations [{}]",
                job.id,
                job.kind,
                job.project,
                job.issuing,
                job.operations.join(", ")
            );
        }
    }
    for abandoned in retired.abandoned.iter().take(REPORTED) {
        let _ = writeln!(
            err,
            "{NAME}: write of job {} (operation {}, {}, {:?}) ended unsettled at the drain deadline: last failure {}, uncertain: {}, known physical outcome unrecorded: {}",
            abandoned.job,
            abandoned.operation.as_deref().unwrap_or("none"),
            abandoned.phase,
            abandoned.class,
            abandoned.last.map_or("none (not attempted)", |class| class.name()),
            abandoned.uncertain,
            abandoned.outcome
        );
    }
    let omitted = retired.unfinished.len().saturating_sub(REPORTED)
        + retired.abandoned.len().saturating_sub(REPORTED);
    if omitted > 0 {
        let _ = writeln!(err, "{NAME}: and {omitted} more not listed");
    }
    let closed = if reads.is_some() || !retired.writer_joined || !engine.writer_closed() {
        let writer = retired.writer_joined && engine.writer_closed();
        let readers = readers_joined && reads.is_none_or(|reads| reads.closed_cleanly());
        let closed = writer && readers;
        if closed {
            let _ = writeln!(err, "{NAME}: native database closed");
        } else {
            let _ = writeln!(
                err,
                "{NAME}: native database close not confirmed: write owner {}, read service {}",
                if writer { "closed" } else if retired.writer_joined { "close failed" } else { "still running" },
                if readers { "closed" } else if readers_joined { "close failed" } else { "still running" },
            );
        }
        closed
    } else {
        true
    };
    let code = if retired.complete() && closed {
        code
    } else if !retired.complete() || !readers_joined {
        let _ = writeln!(err, "{NAME}: retirement incomplete");
        if code == 0 { INCOMPLETE_RETIREMENT } else { code.max(1) }
    } else {
        1
    };
    ServicesRetired { code, closed }
}

/// Runs the production worker session: the session's store for the
/// generation it was started for, the recovery composition over the reserved
/// native workspace of `projects_root` under the production root label (bound
/// to the database on first use, and otherwise granted only while it carries
/// the database's ownership token), the
/// codec, and a job engine with the production limits whose every job waits
/// at its execution gate. Its lifecycle is that of `serve_jobs`: the process
/// retires within one deadline ([`retire_session`]).
#[cfg(target_os = "linux")]
fn serve_production(
    database: &Path,
    generation: &str,
    projects_root: &Path,
    (node, adapter): (&Path, &Path),
    ends: Ends<'_, impl Read, impl Write + Send>,
    err: &mut (impl Write + Send),
) -> io::Result<u8> {
    // No elapsed-time deadline: a healthy but slow production run must not
    // fail for its duration alone.
    let codec = match codec::Codec::node(node, adapter, None) {
        Ok(codec) => std::sync::Arc::new(codec),
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot use the codec: {e}");
            return Ok(1);
        }
    };
    let mut store = match persistence::Store::open_expecting(database, generation) {
        Ok(store) => store,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot open the native database: {e}");
            return Ok(1);
        }
    };
    // Only qualification starts this session. It owns no installation, so it
    // cannot prove that no legacy writer exists.
    let left = recovery::legacy::adoption::LegacyAdoption::Dormant;
    let composition = match reserved_workspace(&mut store, database, projects_root, None, left, false, None) {
        Ok(composition) => composition,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot compose the reserved native workspace: {e}");
            close_store(store, err);
            return Ok(1);
        }
    };
    let engine = match jobs::Engine::new(jobs::Limits::production()) {
        Ok(engine) => engine,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot start job engine: {e}");
            close_store(store, err);
            return Ok(1);
        }
    };
    // The workspace binding above was the exclusive startup initialization;
    // the store passes to the write owner before anything is admitted.
    let Ok(reads) = own_database(&engine, database, generation, store, err) else {
        retire_session(&engine, None, 1, err);
        return Ok(1);
    };
    let jobs = protocol::Jobs {
        engine: &engine,
        staging: None,
        codec: Some(&codec),
        recovery: Some(protocol::Recovery {
            reads: &reads,
            composition: &composition,
        }),
        gated: true,
        retires: true,
    };
    let code = ends.serve(err, Some(&jobs));
    drop(jobs);
    Ok(retire_session(&engine, Some(&reads), code, err))
}

/// The production recovery composition over the reserved native workspace of
/// `projects_root`, bound to the database of `store` on first use, granting
/// the managed Backup authority, the Restore authority over it and the managed
/// covers where the deployment has them, taking over legacy recovery records as
/// `legacy_adoption` says, and keeping log records of the level `debug` where
/// `debug_logs`, and scanning the Watermarks again each `scan_interval`.
#[cfg(target_os = "linux")]
fn reserved_workspace(
    store: &mut persistence::Store,
    database: &Path,
    projects_root: &Path,
    installation: Option<(backup::Managed, std::sync::Arc<restore::Authority>, std::sync::Arc<covers::storage::Covers>)>,
    legacy_adoption: recovery::legacy::adoption::LegacyAdoption,
    debug_logs: bool,
    scan_interval: Option<std::time::Duration>,
) -> io::Result<std::sync::Arc<recovery::job::Composition>> {
    let composition = recovery::job::Composition::open_production(store, database, projects_root)?;
    // Recovery after a restart or registration retry disposes of what a
    // job's own cleanup pass would have.
    let composition = composition.with_dispositions(|record, item| {
        generated::disposition(record, item).or_else(|| category::disposition(record, item))
    });
    let composition = composition.with_legacy_adoption(legacy_adoption).with_debug_logs(debug_logs).with_watermark_interval(scan_interval);
    Ok(std::sync::Arc::new(match installation {
        Some((backups, restoration, covers)) => composition.with_backups(backups).with_restoration(restoration).with_covers(covers),
        None => composition,
    }))
}

/// Closes the session's store. The process exits only after this returns, so
/// its exit is what confirms to Node.js that the connection is gone. A close
/// failure fails the session, although the exit still releases the connection.
#[cfg(target_os = "linux")]
fn close_store(store: persistence::Store, err: &mut impl Write) -> bool {
    match store.close() {
        Ok(()) => {
            let _ = writeln!(err, "{NAME}: native database closed");
            true
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: native database close failed: {e}");
            false
        }
    }
}

/// The ends a protocol session runs over: the given streams, or with
/// `stdio` the process's own stdin and stdout, whose waits for readiness the
/// session can interrupt at its retirement deadline (`protocol::wire`).
struct Ends<'a, R, W> {
    input: &'a mut R,
    out: &'a mut W,
    stdio: bool,
}

impl<R: Read, W: Write + Send> Ends<'_, R, W> {
    fn serve(self, err: &mut (impl Write + Send), jobs: Option<&protocol::Jobs>) -> u8 {
        #[cfg(target_os = "linux")]
        if self.stdio {
            let mut output = match protocol::wire::Stdout::new() {
                Ok(output) => output,
                Err(e) => {
                    let _ = writeln!(err, "{NAME}: cannot prepare stdout for the protocol session: {e}");
                    return 1;
                }
            };
            return protocol::serve(&mut protocol::wire::Stdin::new(), &mut output, err, &IDENTITY, jobs);
        }
        protocol::serve(self.input, self.out, err, &IDENTITY, jobs)
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    match process(&args) {
        Ok(code) => ExitCode::from(code),
        Err(_) => ExitCode::FAILURE,
    }
}

/// The worker process: [`run`] over the process's own stdin, stdout and
/// stderr. stderr stays unlocked between writes so job engine threads can
/// report an internal failure while the protocol session is running. stdout
/// is not locked: a protocol session writes it from its writer thread.
fn process(args: &[OsString]) -> io::Result<u8> {
    // The private credential computation mode (NAA-WP3-C1-D01): before
    // anything else, so the child touches nothing but its two descriptors.
    #[cfg(target_os = "linux")]
    if args.first().is_some_and(|flag| flag == authentication::COMPUTE_FLAG) {
        return Ok(authentication::computation_main());
    }
    // A protocol invocation's diagnostics are advisory and never waited for:
    // stderr is non-blocking from before its first diagnostic until after
    // its retirement's last, then restored, so an unread stderr holds up no
    // request, communication thread, retirement or exit
    // (`protocol::wire::Diagnostics`).
    #[cfg(target_os = "linux")]
    if args.first().is_some_and(|flag| flag == PROTOCOL_FLAG || flag == SERVE_FLAG) {
        let mut diagnostics = protocol::wire::Diagnostics::over(io::stderr(), NAME);
        return run(args, &mut io::stdin().lock(), &mut io::stdout(), &mut diagnostics, true);
    }
    // The image starts processes with root privileges for the deployment's
    // storage preparation, so an installation operator command run in it
    // (`docker compose run`) first becomes the runtime account it ran as
    // before; it never runs elevated.
    #[cfg(target_os = "linux")]
    if args.first().is_some_and(|flag| OPERATOR_FLAGS.iter().any(|operator| flag == *operator)) {
        if let Err(code) = elevation::operator(&mut io::stderr()) {
            return Ok(code);
        }
    }
    run(
        args,
        &mut io::stdin().lock(),
        &mut io::stdout(),
        &mut io::stderr(),
        cfg!(target_os = "linux"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invoke_os(args: &[OsString]) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(args, &mut io::empty(), &mut out, &mut err, false).unwrap();
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn invoke(args: &[&str]) -> (u8, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        invoke_os(&args)
    }

    fn assert_usage_error((code, out, err): (u8, String, String)) {
        assert_eq!(code, 2);
        assert!(out.is_empty());
        assert_eq!(err, usage());
    }

    #[test]
    fn version_reports_name_and_package_version() {
        for flag in ["--version", "-V"] {
            let (code, out, err) = invoke(&[flag]);
            assert_eq!(code, 0);
            assert_eq!(out, format!("creatorcrate-native-worker {VERSION}\n"));
            assert!(err.is_empty());
        }
    }

    #[test]
    fn build_info_reports_target_profile_and_compiler() {
        let (code, out, err) = invoke(&["--build-info"]);
        assert_eq!(code, 0);
        assert!(err.is_empty());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], version_line());
        assert_eq!(lines[1], format!("target: {TARGET}"));
        assert!(TARGET.contains('-'));
        assert_eq!(lines[2], format!("profile: {PROFILE}"));
        assert!(PROFILE == "debug" || PROFILE == "release");
        assert!(lines[3].starts_with("rustc: rustc "));
        assert_eq!(lines.len(), 4);
    }

    /// A stderr that refuses every write, as a full non-blocking
    /// diagnostics pipe does.
    struct Refusing;

    impl Write for Refusing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        }
    }

    #[test]
    fn an_invalid_invocation_is_a_usage_error_whether_or_not_its_usage_is_written() {
        for args in [
            &["--protocol-stdio", "extra"][..],
            &["--protocol-stdio", "--qualify-jobs", "/in"],
            &["--protocol-stdio", "--production", "/db", "g", "/p", "/node"],
            &["--protocol-stdio", "--connected", "/app", "/db", "g", "/p", "/node", "/adapter", "24"],
            &["--serve", "/node", "/script", "/adapter"],
            &["--serve", "/node", "/script", "/adapter", "/migrations", "extra"],
            &["--protocol-stdio", "--serve", "/node", "/script", "/adapter", "/migrations"],
            &["serve"],
            &["--initialize-installation", "/data/app"],
            &["--initialize-installation", "/data/app", "/migrations", "yes"],
            &["--convert-installation", "/data/app"],
            &["--convert-installation", "/data/app", "--outgoing-terminated", "--restart-prevented"],
            &["--convert-installation", "/data/app", "--outgoing-terminated", "--restart-prevented", "--exclusive-access", "extra"],
            &["--migrate-installation", "/data/old", "/data/app"],
            &["--migrate-installation", "/data/old", "/data/app", "--outgoing-terminated", "--restart-prevented"],
            &["--migrate-installation", "/data/old", "/data/app", "--outgoing-terminated", "--restart-prevented", "--exclusive-access", "extra"],
            &["--export-pepper-recovery", "/data/app", "/media/export"],
            &["--export-pepper-recovery", "/data/app", "/media/export", "/media/key", "extra"],
            &["--examine-authentication-recovery", "/data/app", "/media/export"],
            &["--examine-authentication-recovery", "/data/app", "/media/export", "/media/key", "extra"],
            &["--reconstruct-authentication", "/data/app", "/e"],
            &["--examine-authentication-reset"],
            &["--examine-authentication-reset", "/data/app", "extra"],
            &["--reset-authentication-credentials"],
        ] {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let mut out = Vec::new();
            let code = run(&args, &mut io::empty(), &mut out, &mut Refusing, false);
            assert_eq!(code.ok(), Some(2), "{args:?}");
            assert!(out.is_empty());
            assert_usage_error(invoke_os(&args));
        }
    }

    /// The reconstruction's options are checked before anything is
    /// configured or owned: a missing or invalid mode (there is no default),
    /// a missing acknowledgement or confirmation, the disabled-mode
    /// confirmation missing or misplaced, an invalid or misplaced operator
    /// username, a repeated, valueless or unknown option: each a usage error
    /// naming the problem, nothing reconstructed.
    #[cfg(target_os = "linux")]
    #[test]
    fn reconstruction_options_are_refused_before_anything_is_owned() {
        for args in [
            &["--reconstruct-authentication", "/data/app", "/e", "/k"][..],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--acknowledge-authority-loss", "r", "--confirm-reconstruction", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "maybe", "--acknowledge-authority-loss", "r", "--confirm-reconstruction", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "disabled", "--acknowledge-authority-loss", "r", "--confirm-reconstruction", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "disabled", "--confirm-reconstruction", "r", "--confirm-disabled-authentication", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "disabled", "--acknowledge-authority-loss", "r", "--confirm-disabled-authentication", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "enabled", "--acknowledge-authority-loss", "r", "--confirm-reconstruction", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "enabled", "--operator-username", "not valid!", "--acknowledge-authority-loss", "r", "--confirm-reconstruction", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "enabled", "--operator-username", "operator", "--acknowledge-authority-loss", "r", "--confirm-reconstruction", "r", "--confirm-disabled-authentication", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "disabled", "--operator-username", "operator", "--acknowledge-authority-loss", "r", "--confirm-reconstruction", "r", "--confirm-disabled-authentication", "r"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode", "disabled", "--mode", "enabled"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--mode"],
            &["--reconstruct-authentication", "/data/app", "/e", "/k", "--password", "x"],
        ] {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let (code, out, err) = invoke_os(&args);
            assert_eq!(code, 2, "{args:?}");
            assert!(out.is_empty());
            assert!(err.contains("nothing was reconstructed") && err.ends_with(&usage()), "{err}");
            let mut out = Vec::new();
            assert_eq!(run(&args, &mut io::empty(), &mut out, &mut Refusing, false).ok(), Some(2));
        }
    }

    /// NAA-WP7-C-D01, D03: the pepper replacement's options are checked
    /// before anything is configured or owned: an explicit mode (no
    /// default), the three separate confirmation acts, the disabled-mode
    /// confirmation exactly for disabled mode, a username exactly for
    /// enabled mode, every reference well formed, each option at most once,
    /// no other option or operand; each a usage error, nothing replaced.
    #[cfg(target_os = "linux")]
    #[test]
    fn pepper_replacement_options_are_refused_before_anything_is_owned() {
        let owned = "0123456789abcdef".repeat(4);
        let r = owned.as_str();
        let flag = "--replace-lost-pepper";
        let (declare, ack, confirm, disabled, close) = (
            "--declare-pepper-irrecoverable",
            "--acknowledge-ownership-loss",
            "--confirm-pepper-replacement",
            "--confirm-disabled-authentication",
            "--close-unexecuted-creation-operations",
        );
        let acts = [declare, r, ack, r, confirm, r];
        let with = |head: &[&str], tail: &[&str]| -> Vec<String> {
            let mut args = vec![flag.to_owned(), "/data/app".to_owned()];
            args.extend(head.iter().chain(tail).map(|value| (*value).to_owned()));
            args
        };
        let mut cases: Vec<(Vec<String>, &str)> = vec![
            (with(&[], &acts), "there is no default authentication mode"),
            (with(&["--mode", "disabled"], &acts), "--confirm-disabled-authentication"),
            (with(&["--mode", "enabled"], &acts), "--operator-username"),
            (with(&["--mode", "enabled", "--operator-username", "operator", disabled, r], &acts), "disabled mode only"),
            (with(&["--mode", "maybe"], &acts), "--mode must be"),
            (with(&["--mode", "disabled", "--mode", "disabled"], &acts), "more than once"),
            (with(&["--mode", "enabled", "--operator-username", "not valid!"], &acts), "not valid"),
            (with(&["--mode", "enabled", "--operator-username", "operator", close, "short"], &acts), "64-hex-digit"),
            (with(&["--mode", "enabled", "--operator-username", "operator", "--password", "secret value"], &acts), "unknown option"),
            (with(&["--mode", "enabled", "--operator-username", "operator", "/extra"], &acts), "unknown option or operand"),
            (with(&["--mode", "enabled", "--operator-username", "operator", ack, r, confirm, r], &[declare]), "has no value"),
        ];
        for act in [declare, ack, confirm] {
            let mut args = vec!["--mode", "enabled", "--operator-username", "operator"];
            for pair in acts.chunks(2) {
                if pair[0] != act {
                    args.extend_from_slice(pair);
                }
            }
            cases.push((with(&args, &[]), "is required"));
        }
        for (args, problem) in cases {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let (code, out, err) = invoke_os(&args);
            assert_eq!(code, 2, "{args:?}");
            assert!(out.is_empty());
            assert!(err.contains(problem) && err.contains("nothing was replaced") && err.ends_with(&usage()), "{problem}: {err}");
            assert!(!err.contains("secret value"));
        }
        // Any order parses; closure is never selected unless confirmed.
        let parsed = pepper_replacement_options(&[confirm, r, "--mode", "disabled", disabled, r, ack, r, declare, r].map(OsString::from)).unwrap();
        assert_eq!((parsed.mode, parsed.closure), (authentication::reconstruction::Mode::Disabled, None));
        let parsed = pepper_replacement_options(&[close, r, "--operator-username", "Operator", "--mode", "enabled", declare, r, ack, r, confirm, r].map(OsString::from)).unwrap();
        assert_eq!(parsed.closure.as_deref(), Some(r));
        assert_eq!(parsed.mode, authentication::reconstruction::Mode::Enabled { username: "operator".to_owned() });
        // A relative root or an unconfigured installation is a usage error
        // before anything is owned.
        let args: Vec<OsString> = [flag, "data/app", "--mode", "disabled", disabled, r, declare, r, ack, r, confirm, r].iter().map(OsString::from).collect();
        assert_eq!(invoke_os(&args).0, 2);
        assert!(usage().contains("--examine-pepper-loss <app-data-root>"));
        assert!(usage().contains("--replace-lost-pepper <app-data-root> --mode <enabled|disabled> --declare-pepper-irrecoverable <reference> --acknowledge-ownership-loss <reference> --confirm-pepper-replacement <reference> [--confirm-disabled-authentication <reference>] [--operator-username <name>] [--close-unexecuted-creation-operations <reference>]"));
    }

    /// NAA-WP7-B2-D04: the reset's options are checked before anything is
    /// configured or owned: both confirmations required (there is no
    /// default), each exactly once with a well-formed 64-hex-digit
    /// reference; no username, password or other option or operand; each a
    /// usage error naming the problem, nothing reset.
    #[cfg(target_os = "linux")]
    #[test]
    fn reset_options_are_refused_before_anything_is_owned() {
        let owned = "0123456789abcdef".repeat(4);
        let upper_owned = owned.to_uppercase();
        let (r, upper, short) = (owned.as_str(), upper_owned.as_str(), &owned[..63]);
        let flag = "--reset-authentication-credentials";
        let (ack, confirm) = ("--acknowledge-session-invalidation", "--confirm-credential-reset");
        for (args, problem) in [
            (vec![flag, "/data/app"], "is required"),
            (vec![flag, "/data/app", ack, r], "--confirm-credential-reset <reference> is required"),
            (vec![flag, "/data/app", confirm, r], "--acknowledge-session-invalidation <reference> is required"),
            (vec![flag, "/data/app", ack, r, confirm, r, ack, r], "more than once"),
            (vec![flag, "/data/app", ack, r, confirm], "has no value"),
            (vec![flag, "/data/app", ack, upper, confirm, r], "64-hex-digit"),
            (vec![flag, "/data/app", ack, r, confirm, short], "64-hex-digit"),
            (vec![flag, "/data/app", ack, r, confirm, r, "--operator-username", "operator"], "unknown option"),
            (vec![flag, "/data/app", ack, r, confirm, r, "--password", "secret value"], "unknown option"),
            (vec![flag, "/data/app", "/extra", ack, r, confirm, r], "unknown option or operand"),
        ] {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let (code, out, err) = invoke_os(&args);
            assert_eq!(code, 2, "{args:?}");
            assert!(out.is_empty());
            assert!(err.contains(problem) && err.contains("nothing was reset") && err.ends_with(&usage()), "{problem}: {err}");
            assert!(!err.contains("secret value"));
            let mut out = Vec::new();
            assert_eq!(run(&args, &mut io::empty(), &mut out, &mut Refusing, false).ok(), Some(2));
        }
        // Options in either order parse; a relative root is a usage error
        // before anything is owned.
        assert_eq!(reset_options(&[confirm, r, ack, r].map(OsString::from)), Ok([r.to_owned(), r.to_owned()]));
        let args: Vec<OsString> = [flag, "data/app", ack, r, confirm, r].iter().map(OsString::from).collect();
        let (code, out, _) = invoke_os(&args);
        assert_eq!((code, out.is_empty()), (2, true));
    }

    /// The operator's initialization is for the configured installation
    /// only: an unusable configuration, or a named root that is not
    /// `APP_DATA_ROOT`, is refused before anything is owned or created.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_initialization_command_refuses_an_unusable_or_mismatched_configuration() {
        let scratch = filesystem::workspace::tests::Scratch::new();
        let root = scratch.subdir("app");
        let root_text = root.to_str().unwrap().to_owned();
        let database = format!("{root_text}/c.db");
        let projects = scratch.path.join("projects").to_str().unwrap().to_owned();
        let complete = [("APP_DATA_ROOT", root_text.clone()), ("DATABASE_PATH", database), ("PROJECTS_ROOT", projects)];
        let migrations = Path::new("/migrations");
        for (named, changed, value) in [
            (root.clone(), "APP_DATA_ROOT", Some("data/app")),
            (root.clone(), "DATABASE_PATH", None),
            (root.clone(), "PROJECTS_ROOT", Some("")),
            (scratch.path.join("other"), "", None),
            (std::path::PathBuf::from("app"), "", None),
        ] {
            let variable = |name: &str| {
                if name == changed {
                    return value.map(OsString::from);
                }
                complete.iter().find(|(known, _)| *known == name).map(|(_, value)| OsString::from(value))
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = installation_initialization(&named, migrations, &variable, &mut out, &mut err).unwrap();
            assert_eq!(code, 2, "{named:?} {changed}={value:?}");
            assert!(!err.is_empty() && out.is_empty());
            assert!(std::fs::read_dir(&root).unwrap().next().is_none(), "nothing created");
        }
    }

    /// The operator's offline conversion (NAA-R11-02-DEP-04): nothing without
    /// every confirmation, for the configured installation only, refused
    /// while another holder owns it, then converted once with its accounting
    /// reported, and refused for good afterwards with its standing reported.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_conversion_command_converts_once_under_explicit_confirmation() {
        use authentication::handoff::{CONFIRMATIONS, EXCLUSIVE_ACCESS, OUTGOING_TERMINATED, RESTART_PREVENTED};
        let (scratch, root) = authentication::conversion::tests::unconverted();
        let environment = [
            ("APP_DATA_ROOT", root.clone()),
            ("DATABASE_PATH", root.join("data/app/creatorcrate.db")),
            ("PROJECTS_ROOT", scratch.path.join("projects")),
        ];
        let variable = |name: &str| environment.iter().find(|(known, _)| *known == name).map(|(_, value)| value.clone().into_os_string());
        let run = |named: &Path, words: [&str; 3]| {
            let words = words.map(OsString::from);
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = installation_conversion(named, [&words[0], &words[1], &words[2]], &variable, &mut out, &mut err).unwrap();
            (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
        };
        let standing = || authentication::Installation::establish(&root, &[]).unwrap().standing().unwrap();
        let unconverted = || matches!(standing(), authentication::Standing::Unconverted);

        for words in [[OUTGOING_TERMINATED, RESTART_PREVENTED, "--yes"], [OUTGOING_TERMINATED, OUTGOING_TERMINATED, EXCLUSIVE_ACCESS]] {
            let (code, out, err) = run(&root, words);
            assert!(code == 2 && out.is_empty() && err.contains("explicit confirmation"), "{err}");
        }
        let (code, out, err) = run(&scratch.path.join("other"), CONFIRMATIONS);
        assert!(code == 2 && out.is_empty() && err.contains("not the configured APP_DATA_ROOT"), "{err}");
        assert!(unconverted(), "nothing converted without a usable invocation");

        // The conversion itself, with the configured locations other than the
        // temporary directory (the test's scratch lies within it).
        let configuration = OperatorConfiguration {
            root: root.clone(),
            database: environment[1].1.clone(),
            projects: environment[2].1.clone(),
            paths: vec![
                authentication::ManagedPath { role: authentication::ManagedRole::ApplicationDatabase, path: environment[1].1.clone() },
                authentication::ManagedPath { role: authentication::ManagedRole::Projects, path: environment[2].1.clone() },
            ],
        };
        let convert = || {
            let affirmation = authentication::handoff::Affirmation::confirmed(CONFIRMATIONS.map(std::ffi::OsStr::new)).unwrap();
            let mut out = Vec::new();
            let code = convert_installation(&configuration, affirmation, &mut out).unwrap();
            (code, String::from_utf8(out).unwrap())
        };
        let held = installation_ownership::InstallationOwnership::acquire(&root).unwrap();
        let (code, out) = convert();
        assert!(code == 1 && out.contains("cannot own the installation") && out.contains("owned by another holder"), "{out}");
        drop(held);
        assert!(unconverted(), "nothing examined while another holder owns the installation");

        let (code, out) = convert();
        assert_eq!(code, 0, "{out}");
        // The fixture's session instants are relative to its own clock, so
        // how many are eligible now is not asserted here.
        assert!(out.contains("authentication enabled; sessions: 16 rows examined") && out.contains("converted and retired"), "{out}");
        assert!(out.contains("examination: legacy files") && out.contains("then in the conversion allocation"), "{out}");
        assert!(out.contains("bounded pre-examination reservation") && out.contains("bytes, held first in the examination allocation"), "{out}");
        assert!(out.contains("installed credential computation ") && !out.contains("not established by the pre-examination"), "{out}");
        assert!(out.contains("not the deployment's complete memory requirement); ordinary startup may now proceed"), "{out}");
        eprintln!("COMMAND {out}");
        assert!(matches!(standing(), authentication::Standing::Established { .. }));

        let (code, out) = convert();
        assert!(code == 1 && out.contains("reconversion and historical reimport are refused") && out.contains("\nstanding: "), "{out}");
    }

    /// The operator's pepper recovery export (NAA-WP7-A-D06): for the
    /// configured installation only, refused while another holder owns it,
    /// then exported and verified with one nonsecret report, never over an
    /// existing destination, and incomplete or uncertain publications
    /// reported with their own exit status.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_recovery_export_command_exports_verifies_and_reports_without_secrets() {
        use authentication::recovery::{Material, fault};
        const PEPPER: &str = "5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b";
        let scratch = filesystem::workspace::tests::Scratch::new();
        let root = scratch.path.join("app");
        let media = scratch.path.join("media");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&media).unwrap();
        let installation = authentication::Installation::establish(&root, &[]).unwrap();
        let initial = authentication::InitialAuthority {
            enabled: true,
            operator_username: Some("operator.one".to_owned()),
            password_hash: Some("scrypt$16384$8$1$c2FsdHNhbHRzYWx0c2FsdA==$ZGVyaXZlZGtleWRlcml2ZWRrZXk=".to_owned()),
            session_secret: Some("a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90".to_owned()),
            csrf_pepper: PEPPER.to_owned(),
        };
        installation.provision(authentication::ProvisioningAuthority::affirmed(), initial).unwrap();
        assert!(installation.release().is_ok());
        let environment = [
            ("APP_DATA_ROOT", root.clone()),
            ("DATABASE_PATH", root.join("creatorcrate.db")),
            ("PROJECTS_ROOT", scratch.path.join("projects")),
        ];
        let variable = |name: &str| environment.iter().find(|(known, _)| *known == name).map(|(_, value)| value.clone().into_os_string());
        for (named, export) in [(scratch.path.join("other"), media.join("e")), (root.clone(), std::path::PathBuf::from("media/e"))] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = recovery_export(&named, [&export, &media.join("k")], &variable, &mut out, &mut err).unwrap();
            assert!(code == 2 && out.is_empty() && !err.is_empty());
        }
        // The configured locations other than the temporary directory (the
        // test's scratch lies within it).
        let configuration = OperatorConfiguration {
            root: root.clone(),
            database: environment[1].1.clone(),
            projects: environment[2].1.clone(),
            paths: vec![
                authentication::ManagedPath { role: authentication::ManagedRole::ApplicationDatabase, path: environment[1].1.clone() },
                authentication::ManagedPath { role: authentication::ManagedRole::Projects, path: environment[2].1.clone() },
            ],
        };
        let export = |name: &str| {
            let (export, key) = (media.join(format!("{name}.export")), media.join(format!("{name}.key")));
            let mut out = Vec::new();
            let code = export_recovery(&configuration, [&export, &key], &mut out).unwrap();
            let line = String::from_utf8(out).unwrap();
            assert!(line.ends_with('\n') && line.matches('\n').count() == 1, "one line: {line}");
            let report: serde_json::Value = serde_json::from_str(&line).unwrap();
            (code, report, line)
        };
        let field = |report: &serde_json::Value, name: &str| report[name].as_str().unwrap_or_default().to_owned();

        let held = installation_ownership::InstallationOwnership::acquire(&root).unwrap();
        let (code, report, _) = export("held");
        assert_eq!((code, field(&report, "outcome"), field(&report, "ownership")), (1, "not-exported".to_owned(), "not-acquired".to_owned()));
        assert!(field(&report, "reason").contains("cannot own the installation"), "{report}");
        drop(held);
        assert!(std::fs::read_dir(&media).unwrap().next().is_none(), "nothing while another holder owns it");

        let (code, report, line) = export("first");
        assert_eq!(code, 0, "{line}");
        for (name, value) in [
            ("outcome", "exported"),
            ("evidence", "version-2-established"),
            ("publication", "verified"),
            ("database", "closed"),
            ("ownership", "released"),
            ("independent_storage", "unconfirmed"),
        ] {
            assert_eq!(field(&report, name), value, "{line}");
        }
        assert!(report["reason"].is_null() && report["remnants"] == serde_json::json!([]), "{line}");
        assert_eq!(field(&report, "pepper_binding").len(), 64);
        let key = std::fs::read_to_string(media.join("first.key")).unwrap();
        assert!(!line.contains(PEPPER) && !line.contains(&key[29..93]), "no secret in the report");
        assert!(installation_ownership::InstallationOwnership::acquire(&root).is_ok(), "ownership released");
        eprintln!("COMMAND {line}");

        // Never over an existing destination; the earlier files stay.
        let before = (std::fs::read(media.join("first.export")).unwrap(), key.clone());
        let (code, report, line) = export("first");
        assert_eq!((code, field(&report, "outcome"), field(&report, "publication")), (1, "not-exported".to_owned(), "nothing-published".to_owned()), "{line}");
        assert!(field(&report, "reason").contains("already exists"), "{line}");
        assert_eq!((std::fs::read(media.join("first.export")).unwrap(), std::fs::read_to_string(media.join("first.key")).unwrap()), before);

        let (code, report, line) = export("second");
        assert_eq!((code, field(&report, "evidence")), (0, "version-2-verified".to_owned()), "{line}");
        assert_eq!(field(&report, "pepper_binding").len(), 64);

        // Incomplete and uncertain publications: material may exist (3).
        for (name, armed, outcome, publication) in [
            ("third", fault::Fault::RenameFails(Material::Export), "incomplete", "key-only"),
            ("fourth", fault::Fault::RenameUncertain(Material::Key), "uncertain", "key-uncertain"),
            ("fifth", fault::Fault::Tamper(Material::Export), "unverified", "verification-failed"),
        ] {
            fault::arm(armed);
            let (code, report, line) = export(name);
            fault::disarm();
            assert_eq!((code, field(&report, "outcome"), field(&report, "publication")), (3, outcome.to_owned(), publication.to_owned()), "{line}");
            assert_eq!((field(&report, "database"), field(&report, "ownership")), ("closed".to_owned(), "released".to_owned()));
            assert!(!line.contains(PEPPER));
        }
        // A key publication that failed but left its temporary: nothing is
        // published, yet key material remains (3), named and never removed.
        fault::arm(fault::Fault::KeepTemporary(Material::Key));
        fault::arm(fault::Fault::RenameFails(Material::Key));
        let (code, report, line) = export("sixth");
        fault::disarm();
        assert_eq!((code, field(&report, "outcome"), field(&report, "publication")), (3, "incomplete".to_owned(), "nothing-published".to_owned()), "{line}");
        let remnants = report["remnants"].as_array().unwrap();
        assert_eq!(remnants.len(), 1, "{line}");
        let remnant = std::path::PathBuf::from(remnants[0].as_str().unwrap());
        assert!(remnant.parent() == Some(media.as_path()) && remnant.exists(), "kept and named: {line}");
        assert!(!media.join("sixth.key").exists() && !media.join("sixth.export").exists());
        let kept = std::fs::read_to_string(&remnant).unwrap();
        assert!(kept.starts_with("creatorcrate-recovery-key-v1:") && !line.contains(&kept[29..93]), "the remnant holds the key; the report does not");
        // A key published but not verified, and no export.
        fault::arm(fault::Fault::Tamper(Material::Key));
        let (code, report, line) = export("seventh");
        fault::disarm();
        assert_eq!((code, field(&report, "outcome"), field(&report, "publication")), (3, "unverified".to_owned(), "key-unverified".to_owned()), "{line}");
        assert!(media.join("seventh.key").exists() && !media.join("seventh.export").exists());
        let standing = authentication::Installation::establish(&root, &[]).unwrap().standing().unwrap();
        assert!(matches!(standing, authentication::Standing::Established { .. }));
    }

    /// An unusable deployment configuration is refused before anything is
    /// owned, received or started.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_deployment_entrypoint_refuses_an_unusable_configuration() {
        let paths = ["/node", "/script", "/adapter", "/migrations"].map(Path::new);
        let complete = [("APP_DATA_ROOT", "/data/app"), ("DATABASE_PATH", "/data/app/c.db"), ("PROJECTS_ROOT", "/data/projects")];
        for (changed, value) in [
            ("APP_DATA_ROOT", Some("data/app")),
            ("DATABASE_PATH", None),
            ("PROJECTS_ROOT", Some("")),
            ("SESSION_TTL_HOURS", Some("0")),
            ("SESSION_TTL_HOURS", Some("+24")),
            ("SESSION_TTL_HOURS", Some("721")),
            ("BACKUP_RETENTION_COUNT", Some("-1")),
            ("BACKUP_RETENTION_COUNT", Some("05")),
            ("BACKUP_RETENTION_COUNT", Some("1.5")),
            ("BACKUP_RETENTION_COUNT", Some("9007199254740992")),
            ("PERSIST_DEBUG_LOGS", Some("yes")),
            ("PERSIST_DEBUG_LOGS", Some("1")),
        ] {
            let variable = |name: &str| {
                if name == changed {
                    return value.map(OsString::from);
                }
                complete.iter().find(|(known, _)| *known == name).map(|(_, value)| OsString::from(value))
            };
            let mut err = Vec::new();
            assert_eq!(deployment(paths, &variable, &mut err), 2, "{changed}={value:?}");
            assert!(!err.is_empty());
        }
        let relative = ["/node", "script", "/adapter", "/migrations"].map(Path::new);
        let variable = |name: &str| complete.iter().find(|(known, _)| *known == name).map(|(_, value)| OsString::from(value));
        assert_eq!(deployment(relative, &variable, &mut Vec::new()), 2);
    }

    /// `PERSIST_DEBUG_LOGS` is read as the web frontend reads it.
    #[cfg(target_os = "linux")]
    #[test]
    fn debug_logs_are_kept_only_where_the_deployment_says_so() {
        for (text, expected) in [("true", true), (" TRUE\t", true), ("False", false), ("\u{a0}false\n", false)] {
            assert_eq!(persist_debug_logs(&OsString::from(text)), Some(expected), "{text:?}");
        }
        for text in ["", " ", "1", "0", "yes", "true false", "tru"] {
            assert_eq!(persist_debug_logs(&OsString::from(text)), None, "{text:?}");
        }
    }

    /// `AUTO_SCAN_INTERVAL_MINUTES` is read as the web frontend reads it.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_scans_of_a_session_are_as_far_apart_as_the_deployment_says() {
        let read = |text: &str| scan_interval(Some(&OsString::from(text)));
        assert_eq!(scan_interval(None), Some(None));
        for (text, minutes) in [("1", 1), ("20", 20), ("35791", 35_791)] {
            assert_eq!(read(text), Some(Some(std::time::Duration::from_secs(60 * minutes))), "{text}");
        }
        for text in ["0", "020", "+5", "-1", " 5", "1.5", "5m", "35792", "99999999999999999999"] {
            assert_eq!(read(text), None, "{text:?}");
        }
    }

    /// `BACKUP_RETENTION_COUNT` is read as the web frontend reads it.
    #[cfg(target_os = "linux")]
    #[test]
    fn backup_retention_is_a_canonical_non_negative_safe_integer() {
        for (text, expected) in [("0", Some(0)), ("10", Some(10)), ("9007199254740991", Some(9_007_199_254_740_991))] {
            assert_eq!(backup_retention(&OsString::from(text)), expected, "{text}");
        }
        for text in ["", "00", "07", "+1", "-1", " 1", "1e3", "9007199254740992"] {
            assert_eq!(backup_retention(&OsString::from(text)), None, "{text}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn initialization_takes_exactly_its_two_authority_words() {
        for args in [
            &["--initialize-database", "/db", "/migrations"][..],
            &["--initialize-database", "/db", "/migrations", "create"],
            &["--initialize-database", "/db", "/migrations", "yes", "install-candidate"],
            &["--initialize-database", "/db", "/migrations", "create", "install"],
            &["--initialize-database", "/db", "/migrations", "existing-candidate", "create"],
            &["--initialize-database", "/db", "/migrations", "create", "install-candidate", "x"],
        ] {
            assert_usage_error(invoke(args));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn initialization_reports_its_outcome_as_one_json_line() {
        let scratch = filesystem::workspace::tests::Scratch::new();
        let database = scratch.path.join("missing.sqlite");
        let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        let args = |creation: &str| {
            [
                "--initialize-database".to_owned(),
                database.display().to_string(),
                migrations.display().to_string(),
                creation.to_owned(),
                "install-candidate".to_owned(),
            ]
        };
        let (code, out, err) = invoke(&args("existing").each_ref().map(String::as_str));
        assert_eq!((code, err.as_str()), (1, ""));
        let report: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(report["initialized"], false);
        assert_eq!(report["stage"], "database");
        assert!(!database.exists(), "a refused creation creates nothing");

        let (code, out, err) = invoke(&args("create").each_ref().map(String::as_str));
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        assert_eq!(out.lines().count(), 1);
        let report: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(report["initialized"], true);
        assert_eq!(report["candidate"], "installed");
        assert_eq!(report["applied"].as_array().unwrap().len(), 60);
        assert_eq!(report["generation"].as_str().unwrap().len(), 32);
    }

    /// The repository migrations copied into `dir`, `name`'s content
    /// followed by `appended`.
    #[cfg(target_os = "linux")]
    fn migrations_with(dir: &Path, name: &str, appended: &str) {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        for entry in std::fs::read_dir(&repository).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            let mut content = std::fs::read_to_string(repository.join(&file)).unwrap();
            if file == name {
                content.push_str(appended);
            }
            std::fs::write(dir.join(&file), content).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_initialization_failure_is_one_bounded_line_without_the_migration_sql() {
        let scratch = filesystem::workspace::tests::Scratch::new();
        let name = "050_add_note_creation_operations.sql";
        // A syntax error followed by about 1 MiB of SQL with quotes,
        // backslashes, control and multibyte characters: rusqlite's display
        // of the error would carry all of it.
        let filler = "-- filler \"é\\\u{1}😀\n".repeat(40_000);
        // A trigger's message of about 32 KiB that the report must cut.
        let message = "é\"\\\t😀 raised".repeat(2_000);
        let cases = [
            ("syntax", format!("\nSELEC 1;\n{filler}")),
            (
                "raise",
                format!(
                    "\nCREATE TABLE wp1_raise (n INTEGER);
                     CREATE TRIGGER wp1_raise_insert BEFORE INSERT ON wp1_raise BEGIN SELECT RAISE(ABORT, '{message}'); END;
                     INSERT INTO wp1_raise VALUES (1);\n"
                ),
            ),
        ];
        for (label, appended) in cases {
            let migrations = scratch.subdir(label);
            migrations_with(&migrations, name, &appended);
            let database = scratch.path.join(format!("{label}.sqlite"));
            let args = [
                "--initialize-database".to_owned(),
                database.display().to_string(),
                migrations.display().to_string(),
                "create".to_owned(),
                "install-candidate".to_owned(),
            ];
            let (code, out, err) = invoke(&args.each_ref().map(String::as_str));
            assert_eq!((code, err.as_str()), (1, ""), "{label}");
            assert_eq!(out.lines().count(), 1, "{label}");
            assert!(out.len() <= persistence::initialize::report::REPORT_BYTES, "{label}: {}", out.len());
            let report: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(report["initialized"], false, "{label}");
            assert_eq!(report["stage"], "migration", "{label}");
            assert_eq!(report["migration"], name, "{label}");
            assert!(!out.contains("filler") && !out.contains("wp1_raise"), "{label}: {out}");
            let detail = report["detail"].as_str().unwrap();
            assert!(detail.starts_with(&format!("migration \"{name}\" failed: ")), "{label}: {detail}");
            if label == "syntax" {
                assert!(detail.contains("near \"SELEC\": syntax error"), "{detail}");
                assert_eq!(report["sqlite"]["code"], 1);
                assert!(report["sqlite"]["offset"].as_i64().is_some_and(|offset| offset >= 0), "{out}");
                assert!(report.get("truncated").is_none());
            } else {
                assert!(detail.contains("é\"\\\t😀 raised"), "{detail}");
                assert!(detail.ends_with("..."));
                assert_eq!(report["truncated"], true);
                assert_eq!(report["sqlite"]["code"], 1811, "SQLITE_CONSTRAINT_TRIGGER");
            }
            // The failing file committed nothing; a retry completes it.
            let conn = rusqlite::Connection::open(&database).unwrap();
            let markers: i64 = conn.query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0)).unwrap();
            assert_eq!(markers, 49, "{label}");
            drop(conn);
            let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
            let retried = persistence::initialize::initialize(
                &database,
                &repository,
                persistence::initialize::Creation::Refused,
                persistence::initialize::Installation::Authorized,
            )
            .unwrap();
            assert_eq!(retried.applied.len(), 11, "{label}");
        }
    }

    #[test]
    fn other_invocations_are_usage_errors() {
        for args in [
            &[][..],
            &[""],
            &["--help"],
            &["serve"],
            &["--version", "extra"],
            &["-V", "--build-info"],
            &["--protocol-stdio", "extra"],
            &["--qualify-jobs"],
            &["--qualify-jobs", "--protocol-stdio"],
            // The job composition requires both authorized roots.
            &["--protocol-stdio", "--qualify-jobs"],
            &["--protocol-stdio", "--qualify-jobs", "/in"],
            &[
                "--protocol-stdio",
                "--qualify-jobs",
                "/in",
                "/work",
                "extra",
            ],
            &["--qualify-jobs", "/in", "/work"],
            // The database follows the roots and needs its generation.
            &["--protocol-stdio", "--qualify-jobs", "/in", "/work", "--database"],
            &["--protocol-stdio", "--qualify-jobs", "/in", "/work", "--database", "/db"],
            &["--protocol-stdio", "--qualify-jobs", "/in", "/work", "--db", "/db", "g"],
            &["--protocol-stdio", "--database", "/db", "g"],
            // The recovery composition follows the database with its two
            // roots and the root label.
            &[
                "--protocol-stdio",
                "--qualify-jobs",
                "/in",
                "/work",
                "--recovery",
                "/p",
                "/n",
                "projects",
            ],
            &[
                "--protocol-stdio",
                "--qualify-jobs",
                "/in",
                "/work",
                "--database",
                "/db",
                "g",
                "--recovery",
                "/p",
                "/n",
            ],
            &[
                "--protocol-stdio",
                "--qualify-jobs",
                "/in",
                "/work",
                "--database",
                "/db",
                "g",
                "--recovery",
                "/p",
                "/n",
                "projects",
                "extra",
            ],
            // The production composition takes exactly its five operands,
            // after the protocol flag only.
            &["--protocol-stdio", "--production", "/db", "g", "/p", "/node"],
            &["--protocol-stdio", "--production", "/db", "g", "/p", "/node", "/a", "x"],
            &["--production", "/db", "g", "/p", "/node", "/a"],
            &["--protocol-stdio", "--qualify-jobs", "--production", "/db", "g", "/p", "/node"],
            &["--qualify-effects"],
            &["--qualify-effects", "/db"],
            &["--qualify-effects", "/db", "g", "extra"],
            &["--version", "--protocol-stdio"],
            &["--protocol"],
            &["--qualify-filesystem"],
            &["--qualify-filesystem", "/tmp", "extra"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes", "0"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes", "-1"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes", "1k"],
            &["--qualify-filesystem", "/tmp", "--size", "1"],
            &["--qualify-blocking-read"],
            &["--qualify-blocking-read", "/tmp"],
            &["--qualify-blocking-read", "/tmp", "a", "b"],
            &["--qualify-range-read", "/tmp"],
            &["--qualify-range-read", "/tmp", "a", "b"],
            &["--qualify-decoder-input", "/tmp", "a", "/node"],
        ] {
            assert_usage_error(invoke(args));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn usage_names_the_filesystem_qualification() {
        assert!(
            usage()
                .contains("--qualify-filesystem <disposable-directory> [--large-file-bytes <n>]")
        );
        assert!(usage().contains("--initialize-installation <app-data-root> <migrations>"));
        assert!(usage().contains("--convert-installation <app-data-root> --outgoing-terminated --restart-prevented --exclusive-access"));
        assert!(usage().contains("--migrate-installation <existing-app-data-root> <app-data-root> --outgoing-terminated --restart-prevented --exclusive-access"));
        assert!(usage().contains("--export-pepper-recovery <app-data-root> <export-file> <key-file>"));
        assert!(usage().contains("--examine-authentication-recovery <app-data-root> <export-file> <key-file>"));
        assert!(usage().contains("--reconstruct-authentication <app-data-root> <export-file> <key-file> --mode <enabled|disabled> --acknowledge-authority-loss <reference> --confirm-reconstruction <reference> [--confirm-disabled-authentication <reference>] [--operator-username <name>]"));
        assert!(usage().contains("--examine-authentication-reset <app-data-root> | --reset-authentication-credentials <app-data-root> --acknowledge-session-invalidation <reference> --confirm-credential-reset <reference>"));
        assert!(!usage().contains("--initialize-database"));
        assert!(!usage().contains("--qualify-blocking-read"));
        assert!(!usage().contains("--qualify-range-read"));
        assert!(!usage().contains("--qualify-decoder-input"));
        assert!(!usage().contains("--qualify-effects"));
        assert!(!usage().contains("--database"));
        assert!(!usage().contains("--recovery"));
        assert!(!usage().contains("--production"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn production_session_composes_its_bound_workspace_and_closes_its_store_last() {
        use persistence::tests::{GENERATION, database};

        let scratch = filesystem::workspace::tests::Scratch::new();
        let db = database(&scratch, "app.db", Some(include_str!("../schema/effects.sql")));
        let projects = scratch.subdir("projects");
        let adapter = scratch.path.join("adapter.js");
        std::fs::write(&adapter, b"").unwrap();
        let session = |generation: &str, projects: &Path, node: &str| {
            invoke(&[
                "--protocol-stdio",
                "--production",
                db.to_str().unwrap(),
                generation,
                projects.to_str().unwrap(),
                node,
                adapter.to_str().unwrap(),
            ])
        };
        let node = "/bin/sh";

        let (code, out, err) = session(GENERATION, &projects, node);
        assert_eq!(code, 0, "{err}");
        assert!(out.is_empty());
        assert!(err.contains("protocol session started (protocol 3)"), "{err}");
        assert!(
            err.ends_with("job engine settled\ncreatorcrate-native-worker: native database closed\n"),
            "{err}"
        );
        assert!(projects.join(".creatorcrate-native/.creatorcrate-owner").is_file());
        // The bound workspace is reopened as it is.
        let (code, _, err) = session(GENERATION, &projects, node);
        assert_eq!(code, 0, "{err}");

        // An existing workspace without this database's marker is never adopted.
        let unbound = scratch.subdir("unbound");
        std::fs::create_dir(unbound.join(".creatorcrate-native")).unwrap();
        for (generation, projects, node, refusal) in [
            ("fedcba9876543210fedcba9876543210", projects.clone(), node, "cannot open the native database"),
            (GENERATION, scratch.path.join("missing"), node, "the projects root cannot be opened"),
            (GENERATION, unbound.clone(), node, "the reserved native workspace .creatorcrate-native is refused"),
            (GENERATION, projects.clone(), "relative-node", "cannot use the codec"),
        ] {
            let (code, out, err) = session(generation, &projects, node);
            assert_eq!(code, 1);
            assert!(out.is_empty());
            assert!(err.contains(refusal), "{err}");
            assert!(!err.contains("protocol session started"), "{err}");
        }
        // A session that had opened its store closes it again.
        let (_, _, err) = session(GENERATION, &scratch.path.join("missing"), node);
        assert!(err.ends_with("native database closed\n"), "{err}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn qualify_filesystem_reports_a_missing_root() {
        let (code, out, err) = invoke(&["--qualify-filesystem", "/nonexistent-creatorcrate-root"]);
        assert_eq!(code, 1);
        assert!(err.is_empty());
        assert!(out.contains("root: cannot open: NotFound"), "{out}");
        assert!(out.ends_with("RESULT: FAIL\n"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn blocking_read_reports_a_missing_file() {
        let (code, out, err) =
            invoke(&["--qualify-blocking-read", "/", "nonexistent-creatorcrate"]);
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert!(err.contains("blocking read failed"), "{err}");
    }

    #[test]
    fn protocol_flag_starts_a_session_that_ends_with_input() {
        let (code, out, err) = invoke(&["--protocol-stdio"]);
        assert_eq!(code, 0);
        assert!(out.is_empty());
        assert!(err.contains("protocol session started"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn job_qualification_session_settles_its_engine_when_input_ends() {
        let scratch = filesystem::workspace::tests::Scratch::new();
        let (input, work) = (scratch.subdir("in"), scratch.subdir("work"));
        let (input, work) = (input.to_str().unwrap(), work.to_str().unwrap());
        let (code, out, err) = invoke(&["--protocol-stdio", "--qualify-jobs", input, work]);
        assert_eq!(code, 0);
        assert!(out.is_empty());
        assert!(err.contains("protocol session started"));
        assert!(err.ends_with("job engine settled\n"), "{err}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn job_qualification_session_closes_its_store_only_after_settlement() {
        use persistence::tests::{GENERATION, database};

        let scratch = filesystem::workspace::tests::Scratch::new();
        let (input, work) = (scratch.subdir("in"), scratch.subdir("work"));
        let db = database(&scratch, "app.db", Some(include_str!("../schema/effects.sql")));
        let session = |generation: &str| {
            invoke(&[
                "--protocol-stdio",
                "--qualify-jobs",
                input.to_str().unwrap(),
                work.to_str().unwrap(),
                "--database",
                db.to_str().unwrap(),
                generation,
            ])
        };

        let (code, out, err) = session(GENERATION);
        assert_eq!(code, 0);
        assert!(out.is_empty());
        assert!(err.contains("protocol session started"));
        assert!(
            err.ends_with("job engine settled\ncreatorcrate-native-worker: native database closed\n"),
            "{err}"
        );

        // A session started for another database generation never starts.
        let (code, out, err) = session("fedcba9876543210fedcba9876543210");
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert!(err.contains("cannot open the native database"), "{err}");
        assert!(!err.contains("protocol session started"), "{err}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recovery_session_requires_separate_roots_and_a_root_label() {
        use persistence::tests::{GENERATION, database};

        let scratch = filesystem::workspace::tests::Scratch::new();
        let (input, work) = (scratch.subdir("in"), scratch.subdir("work"));
        let db = database(
            &scratch,
            "app.db",
            Some(include_str!("../schema/effects.sql")),
        );
        let (projects, native) = (scratch.subdir("projects"), scratch.subdir("native"));
        let nested = projects.join("native");
        std::fs::create_dir(&nested).unwrap();
        let session = |projects: &Path, native: &Path, label: &str| {
            invoke(&[
                "--protocol-stdio",
                "--qualify-jobs",
                input.to_str().unwrap(),
                work.to_str().unwrap(),
                "--database",
                db.to_str().unwrap(),
                GENERATION,
                "--recovery",
                projects.to_str().unwrap(),
                native.to_str().unwrap(),
                label,
            ])
        };
        let (code, out, err) = session(&projects, &native, "projects");
        assert_eq!(code, 0);
        assert!(out.is_empty());
        assert!(
            err.ends_with(
                "job engine settled\ncreatorcrate-native-worker: native database closed\n"
            ),
            "{err}"
        );
        for (projects, native, label) in [
            (&projects, &nested, "projects"),
            (&projects, &projects, "projects"),
            (&projects, &native, "Projects"),
            (&projects, &native, ""),
        ] {
            let (code, out, err) = session(projects, native, label);
            assert_eq!(code, 1);
            assert!(out.is_empty());
            assert!(err.contains("cannot open the recovery roots"), "{err}");
            assert!(!err.contains("protocol session started"), "{err}");
            // The database the session had opened is closed again.
            assert!(err.ends_with("native database closed\n"), "{err}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn job_qualification_session_requires_separate_existing_roots() {
        let scratch = filesystem::workspace::tests::Scratch::new();
        let input = scratch.subdir("in");
        let nested = input.join("work");
        std::fs::create_dir(&nested).unwrap();
        let missing = scratch.path.join("missing");
        for (a, b) in [(&input, &missing), (&missing, &input), (&input, &nested)] {
            let (code, out, err) = invoke(&[
                "--protocol-stdio",
                "--qualify-jobs",
                a.to_str().unwrap(),
                b.to_str().unwrap(),
            ]);
            assert_eq!(code, 1);
            assert!(out.is_empty());
            assert!(err.contains("cannot open the staging roots"), "{err}");
            assert!(!err.contains("protocol session started"), "{err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_arguments_are_usage_errors() {
        use std::os::unix::ffi::OsStringExt;

        let invalid = || OsString::from_vec(vec![b'-', b'-', 0xff, 0xfe]);
        assert!(invalid().to_str().is_none());
        for args in [
            vec![invalid()],
            vec![OsString::from("--version"), invalid()],
            vec![invalid(), OsString::from("--build-info")],
        ] {
            assert_usage_error(invoke_os(&args));
        }
    }
}
