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
mod category;
#[cfg(target_os = "linux")]
mod codec;
#[cfg(target_os = "linux")]
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until native effects are recorded"))]
mod durable;
#[cfg(target_os = "linux")]
mod effects_qualification;
#[cfg(target_os = "linux")]
mod filesystem;
#[cfg(target_os = "linux")]
mod fs_qualification;
#[cfg(target_os = "linux")]
mod generated;
// Off Linux the job engine has no workload, so parts of it are unused.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod jobs;
#[cfg(target_os = "linux")]
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until native effects are recorded"))]
mod persistence;
mod protocol;
#[cfg(target_os = "linux")]
mod read_qualification;
#[cfg(target_os = "linux")]
mod reads;
#[cfg(target_os = "linux")]
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until native effects are recorded"))]
mod recovery;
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
/// Native effect write adapter for the mixed-process SQLite qualification;
/// not an operator interface, so absent from the usage text.
#[cfg(target_os = "linux")]
const EFFECTS_FLAG: &str = "--qualify-effects";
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
    let qualify = format!(" | {QUALIFY_FS_FLAG} <disposable-directory> [{LARGE_FILE_FLAG} <n>]");
    #[cfg(not(target_os = "linux"))]
    let qualify = "";
    format!("usage: {NAME} --version | --build-info{qualify}\n")
}

/// Parses the optional large-file size, a positive decimal byte count.
#[cfg(target_os = "linux")]
fn large_file_bytes(size: &OsString) -> Option<u64> {
    size.to_str()?.parse::<u64>().ok().filter(|n| *n > 0)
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
    let engine = match jobs::Engine::new(jobs::Limits::QUALIFICATION) {
        Ok(engine) => engine,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot start job engine: {e}");
            let _ = store.map(|store| close_store(store, err));
            return Ok(1);
        }
    };
    let database = match (database, store) {
        (Some((path, generation)), Some(store)) => match own_database(&engine, path, generation, store, err) {
            Some(reads) => Some(reads),
            None => {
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
/// thread.
#[cfg(target_os = "linux")]
fn own_database(
    engine: &jobs::Engine,
    database: &Path,
    generation: &str,
    store: persistence::Store,
    err: &mut impl Write,
) -> Option<reads::Reads> {
    let reads = match reads::Reads::start(database, generation, std::sync::Arc::clone(engine.resources())) {
        Ok(reads) => reads,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: cannot start the read service: {e}");
            close_store(store, err);
            return None;
        }
    };
    if let Err(e) = engine.start_writer_with(store) {
        let _ = writeln!(err, "{NAME}: cannot start the database write owner: {e}");
        reads.join();
        return None;
    }
    Some(reads)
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
    if retired.complete() && closed {
        code
    } else if !retired.complete() || !readers_joined {
        let _ = writeln!(err, "{NAME}: retirement incomplete");
        if code == 0 { INCOMPLETE_RETIREMENT } else { code.max(1) }
    } else {
        1
    }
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
    let composition =
        match recovery::job::Composition::open_production(&mut store, database, projects_root) {
            // Recovery after a restart or registration retry disposes of what
            // a job's own cleanup pass would have.
            Ok(composition) => std::sync::Arc::new(composition.with_dispositions(|record, item| {
                generated::disposition(record, item).or_else(|| category::disposition(record, item))
            })),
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
    let Some(reads) = own_database(&engine, database, generation, store, err) else {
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
    // A protocol invocation's diagnostics are advisory and never waited for:
    // stderr is non-blocking from before its first diagnostic until after
    // its retirement's last, then restored, so an unread stderr holds up no
    // request, communication thread, retirement or exit
    // (`protocol::wire::Diagnostics`).
    #[cfg(target_os = "linux")]
    if args.first().is_some_and(|flag| flag == PROTOCOL_FLAG) {
        let mut diagnostics = protocol::wire::Diagnostics::over(io::stderr(), NAME);
        return run(args, &mut io::stdin().lock(), &mut io::stdout(), &mut diagnostics, true);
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
            &["serve"],
        ] {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let mut out = Vec::new();
            let code = run(&args, &mut io::empty(), &mut out, &mut Refusing, false);
            assert_eq!(code.ok(), Some(2), "{args:?}");
            assert!(out.is_empty());
            assert_usage_error(invoke_os(&args));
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
