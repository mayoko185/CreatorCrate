use super::*;

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::fs::{FileType, fstat};
use rustix::io::{FdFlags, fcntl_getfd};

/// A fresh, exclusively created directory under the test temporary
/// directory, removed on drop.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = env::temp_dir().join(format!(
            "creatorcrate-ownership-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Scratch { path }
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir(&path).unwrap();
        path
    }

    fn names(&self, sub: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path.join(sub))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Excludes process creation in this test process. Between fork and exec a
/// new child holds copies of every descriptor, close-on-exec ones included,
/// so a release during another test's spawn takes effect only at that exec.
/// Spawning holds this guard until `spawn` returns (after the exec), and a
/// test that checks acquisition right after a release holds it across both.
fn no_spawn() -> MutexGuard<'static, ()> {
    static SPAWNING: Mutex<()> = Mutex::new(());
    SPAWNING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(root: &Path) -> OwnershipError {
    match InstallationOwnership::acquire(root) {
        Ok(_) => panic!("acquisition of {} unexpectedly succeeded", root.display()),
        Err(e) => e,
    }
}

/// The kernel's own answer for an independently opened description of `root`,
/// bypassing the abstraction.
fn independent_flock(root: &Path) -> rustix::io::Result<()> {
    let fd = open(root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
    flock(&fd, FlockOperation::NonBlockingLockExclusive)
}

/// Descriptors of this process that refer to `root`'s directory, by
/// `/proc/self/fd`.
fn descriptors_referring_to(root: &Path) -> usize {
    let target = fs::canonicalize(root).unwrap();
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| fs::read_link(e.ok()?.path()).ok())
        .filter(|link| *link == target)
        .count()
}

// Child processes are this test executable, re-run for one ignored test that
// acts only when its mode variable is set. Child modes never spawn children.
const CHILD_TEST: &str = "installation_ownership::tests::child_process";
const CHILD_MODE: &str = "CREATORCRATE_OWNERSHIP_CHILD_MODE";
const CHILD_ROOT: &str = "CREATORCRATE_OWNERSHIP_CHILD_ROOT";
/// Marks the child's own lines among the test harness's output.
const CHILD_LINE: &str = "OWNERSHIP-CHILD ";
/// A child exits by itself after this long, whatever its parent does.
const CHILD_LIFETIME: Duration = Duration::from_secs(20);
/// The longest a parent waits for one child line or the child's exit.
const CHILD_WAIT: Duration = Duration::from_secs(10);
/// The longest one cleanup attempt waits for a killed child's status and for
/// its output reader to finish.
const SETTLE_WAIT: Duration = Duration::from_secs(2);
/// Linux's SIGKILL, the signal `Child::kill` sends.
const SIGKILL: i32 = 9;
/// The exit status of a test process that could not confirm a child's
/// cleanup, distinct from libtest's failure (101) and from an abort (134).
const UNRESOLVED_EXIT: i32 = 86;

/// Test-only faults injected at named steps of a child's custody, so that the
/// exceptional cleanup paths run deterministically rather than by exhausting
/// real resources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// Unwinds immediately after spawning, before any child I/O is taken.
    AfterSpawn,
    /// Reader-thread creation fails, as `thread::Builder::spawn` can.
    Reader,
    /// The kill request fails and no signal is sent.
    Kill,
    /// Every status query fails.
    Wait,
    /// The reader thread is not observed to finish.
    ReaderJoin,
}

fn injected(fault: Fault) -> io::Error {
    io::Error::other(format!("injected {fault:?} fault"))
}

/// Best-effort diagnostics. Unlike `eprintln!`, a failed write cannot panic,
/// so no cleanup or custody decision depends on whether it succeeds.
fn note(line: fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// How far a child's output reader is known to have ended. A join that
/// reports a panic stays `Panicked`, so a later attempt cannot mistake the
/// consumed handle for a completed reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReaderEnd {
    NotStarted,
    Unfinished,
    Joined,
    Panicked,
}

/// What one cleanup attempt established. Only a status returned by `waitpid`
/// (through `try_wait`) shows that the child is reaped; a kill request or a
/// closed output does not.
#[derive(Clone, Debug)]
struct Settlement {
    pid: u32,
    status: Option<ExitStatus>,
    kill: Option<Result<(), String>>,
    wait_error: Option<String>,
    reader: ReaderEnd,
}

impl Settlement {
    fn confirmed(&self) -> bool {
        self.status.is_some() && matches!(self.reader, ReaderEnd::Joined | ReaderEnd::NotStarted)
    }
}

impl fmt::Display for Settlement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(f, "reaped ({status})")?,
            None => write!(f, "NOT reaped")?,
        }
        match &self.kill {
            None => {}
            Some(Ok(())) => write!(f, ", kill requested")?,
            Some(Err(e)) => write!(f, ", kill failed: {e}")?,
        }
        if let Some(e) = &self.wait_error {
            write!(f, ", status query failed: {e}")?;
        }
        write!(f, ", reader {:?}", self.reader)
    }
}

/// Collects the settlements a `Spawned` records, for the custody tests.
type Witness = Arc<Mutex<Vec<Settlement>>>;

/// A child process of this test executable and its output reader, owned from
/// the moment `spawn` returns until a settlement confirms that the child is
/// reaped and the reader has ended. Custody never leaves this value: every
/// exit path, an unwinding one included, ends in `Drop`, which kills the child
/// and confirms it. If even that cannot be confirmed, `Drop` ends the whole
/// test process with `UNRESOLVED_EXIT` without releasing anything, so the run
/// fails and what is left is contained by the qualification's container,
/// never reported as cleaned up.
struct Spawned {
    pid: u32,
    child: Child,
    reader: Option<JoinHandle<()>>,
    reader_end: ReaderEnd,
    confirmed: bool,
    faults: Vec<Fault>,
    release: Option<ChildStdin>,
    lines: Option<Receiver<String>>,
    wait: Duration,
    witness: Option<Witness>,
}

impl Spawned {
    fn start(mode: &str, root: &Path) -> Spawned {
        Spawned::launch(mode, root, &[], None)
            .unwrap_or_else(|e| panic!("the {mode} child could not be started: {e}"))
    }

    fn launch(mode: &str, root: &Path, faults: &[Fault], witness: Option<Witness>) -> io::Result<Spawned> {
        let program = env::current_exe()?;
        let faults = faults.to_vec();
        let spawning = no_spawn();
        let child = Command::new(program)
            .args(["--exact", CHILD_TEST, "--ignored", "--nocapture", "--test-threads=1", "-q"])
            .env(CHILD_MODE, mode)
            .env(CHILD_ROOT, root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        // Custody begins before any other step can fail or unwind; building
        // the value moves what is already allocated and cannot fail.
        let mut spawned = Spawned {
            pid: child.id(),
            child,
            reader: None,
            reader_end: ReaderEnd::NotStarted,
            confirmed: false,
            faults,
            release: None,
            lines: None,
            wait: CHILD_WAIT,
            witness,
        };
        drop(spawning);
        if spawned.armed(Fault::AfterSpawn) {
            panic!("injected failure right after spawning child {}", spawned.pid);
        }
        let stdout = spawned
            .child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("the child's output is not piped"))?;
        let (sender, lines) = mpsc::channel();
        spawned.spawn_reader(stdout, sender)?;
        // The release signal is taken last, so that a child whose setup fails
        // is still blocked and so is ended by the kill, not by a release.
        spawned.release = spawned.child.stdin.take();
        spawned.lines = Some(lines);
        Ok(spawned)
    }

    fn armed(&self, fault: Fault) -> bool {
        self.faults.contains(&fault)
    }

    fn id(&self) -> u32 {
        self.pid
    }

    fn spawn_reader(&mut self, stdout: ChildStdout, sender: Sender<String>) -> io::Result<()> {
        if self.armed(Fault::Reader) {
            return Err(injected(Fault::Reader));
        }
        let reader = thread::Builder::new()
            .name(format!("child-{}-output", self.pid))
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Some(message) = line.strip_prefix(CHILD_LINE)
                        && sender.send(message.to_owned()).is_err()
                    {
                        break;
                    }
                }
            })?;
        self.reader = Some(reader);
        self.reader_end = ReaderEnd::Unfinished;
        Ok(())
    }

    /// `waitpid` without blocking: `Some` once the child is reaped. `Child`
    /// keeps a reaped status, so later queries return it again.
    fn poll(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.armed(Fault::Wait) {
            return Err(injected(Fault::Wait));
        }
        self.child.try_wait()
    }

    /// One bounded cleanup attempt, in place: kills the child if asked and it
    /// has not exited, then waits up to `wait` for its status and then for its
    /// reader, which ends once the reaped child's output is closed. It never
    /// panics and never waits without a deadline, so it is safe while
    /// unwinding; whatever it cannot confirm stays in this custody.
    fn settle(&mut self, kill: bool, wait: Duration) -> Settlement {
        let mut settlement = Settlement {
            pid: self.pid,
            status: None,
            kill: None,
            wait_error: None,
            reader: self.reader_end,
        };
        let deadline = Instant::now() + wait;
        let mut polled = self.poll();
        if kill && !matches!(polled, Ok(Some(_))) {
            if let Err(e) = &polled {
                settlement.wait_error = Some(e.to_string());
            }
            let request = if self.armed(Fault::Kill) {
                Err(injected(Fault::Kill))
            } else {
                self.child.kill()
            };
            settlement.kill = Some(request.map_err(|e| e.to_string()));
            polled = self.poll();
        }
        loop {
            match polled {
                Ok(Some(status)) => {
                    settlement.status = Some(status);
                    break;
                }
                Ok(None) => {}
                Err(e) => settlement.wait_error = Some(e.to_string()),
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(5));
            polled = self.poll();
        }
        if settlement.status.is_some() {
            let until = Instant::now() + wait;
            while self.reader.as_ref().is_some_and(|r| !r.is_finished()) && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
        }
        if self.reader.as_ref().is_some_and(JoinHandle::is_finished)
            && !self.armed(Fault::ReaderJoin)
            && let Some(reader) = self.reader.take()
        {
            self.reader_end = if reader.join().is_ok() { ReaderEnd::Joined } else { ReaderEnd::Panicked };
        }
        settlement.reader = self.reader_end;
        self.confirmed = settlement.confirmed();
        settlement
    }

    fn record(&self, settlement: &Settlement) {
        if let Some(witness) = &self.witness {
            witness.lock().unwrap_or_else(PoisonError::into_inner).push(settlement.clone());
        }
        note(format_args!("child {} custody: {settlement}", self.pid));
    }

    /// The child's next line; a child that does not answer fails the test.
    fn next(&self) -> String {
        let lines = self.lines.as_ref().expect("the child's output has no reader");
        match lines.recv_timeout(self.wait) {
            Ok(line) => {
                note(format_args!("child {} reported: {line}", self.pid));
                line
            }
            Err(RecvTimeoutError::Timeout) => panic!("child {} did not report within {:?}", self.pid, self.wait),
            Err(RecvTimeoutError::Disconnected) => panic!("child {} closed its output without reporting", self.pid),
        }
    }

    /// Whether the child has not exited, without reaping a running child.
    fn running(&mut self) -> bool {
        match self.poll() {
            Ok(status) => status.is_none(),
            Err(e) => panic!("the status of child {} could not be queried: {e}", self.pid),
        }
    }

    /// Closes the child's stdin, its release signal, and waits for it to exit
    /// by itself and be reaped; a child that does not fails the test, and
    /// `Drop` then kills it.
    fn finish(mut self) -> ExitStatus {
        drop(self.release.take());
        let wait = self.wait;
        let settlement = self.settle(false, wait);
        self.record(&settlement);
        match settlement.status {
            Some(status) if settlement.confirmed() => status,
            _ => panic!("child {} did not finish after its release: {settlement}", self.pid),
        }
    }
}

impl Drop for Spawned {
    fn drop(&mut self) {
        if self.confirmed {
            return;
        }
        drop(self.release.take());
        let settlement = self.settle(true, SETTLE_WAIT);
        self.record(&settlement);
        if !settlement.confirmed() {
            // Neither panicking (a second panic while unwinding aborts) nor
            // returning (which would drop the unconfirmed `Child`) keeps
            // custody honestly: ending the process leaves the child and
            // reader unreleased and fails the run, and the qualification's
            // container then contains them.
            note(format_args!(
                "child {} custody unresolved; ending the test process: {settlement}",
                self.pid
            ));
            std::process::exit(UNRESOLVED_EXIT);
        }
    }
}

fn report(line: &str) {
    let mut out = io::stdout().lock();
    writeln!(out, "{CHILD_LINE}{line}").unwrap();
    out.flush().unwrap();
}

fn wait_for_release() {
    let mut rest = Vec::new();
    let _ = io::stdin().read_to_end(&mut rest);
}

fn outcome(result: Result<InstallationOwnership, OwnershipError>) -> String {
    match result {
        Ok(_) => "acquired".to_owned(),
        Err(e) => format!("refused {e:?}"),
    }
}

/// The child process of the process-level tests. `hold` acquires and keeps
/// ownership until released; `probe` reports one acquisition attempt;
/// `unrelated` takes no ownership and reports how many of its descriptors
/// refer to the root, then waits until released; `silent` exits without
/// reporting.
#[test]
#[ignore = "run as a child process by the process-level ownership tests"]
fn child_process() {
    let (Some(mode), Some(root)) = (env::var_os(CHILD_MODE), env::var_os(CHILD_ROOT)) else {
        return;
    };
    thread::spawn(|| {
        thread::sleep(CHILD_LIFETIME);
        std::process::exit(3);
    });
    let root = PathBuf::from(root);
    match mode.to_str() {
        Some("hold") => {
            let owner = InstallationOwnership::acquire(&root).unwrap();
            report(&format!("ready {}", std::process::id()));
            wait_for_release();
            drop(owner);
            report("released");
        }
        Some("probe") => report(&outcome(InstallationOwnership::acquire(&root))),
        Some("unrelated") => {
            report(&format!(
                "ready {} {}",
                std::process::id(),
                descriptors_referring_to(&root)
            ));
            wait_for_release();
            report("done");
        }
        Some("silent") => {}
        _ => panic!("unknown child mode {mode:?}"),
    }
}

fn settled(witness: &Witness) -> Vec<Settlement> {
    witness.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The single settlement a test expects its witness to hold.
fn only_settlement(witness: &Witness) -> Settlement {
    let all = settled(witness);
    let [one] = &all[..] else { panic!("expected one settlement, got {all:?}") };
    one.clone()
}

/// Runs `body`, which must panic, and returns its panic message. A panic
/// raised again during that unwinding would abort the whole test process.
fn panics(body: impl FnOnce()) -> String {
    match panic::catch_unwind(AssertUnwindSafe(body)) {
        Ok(()) => panic!("the body was expected to panic"),
        Err(payload) => payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default(),
    }
}

/// Whether `pid` no longer names a process. Meaningful right after this
/// process reaped it, before the number can plausibly be reused.
fn vanished(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

// A failure right after spawning, before the child's I/O is set up, still
// kills the child and confirms that it is reaped.
#[test]
fn a_failure_right_after_spawn_kills_and_reaps_the_child() {
    let s = Scratch::new();
    let root = s.dir("root");
    let witness = Witness::default();
    let message = panics(|| {
        let _ = Spawned::launch("hold", &root, &[Fault::AfterSpawn], Some(Arc::clone(&witness)));
    });
    assert!(message.contains("injected failure right after spawning"), "{message}");
    let settled = only_settlement(&witness);
    assert!(settled.confirmed(), "{settled}");
    assert_eq!(settled.kill, Some(Ok(())), "{settled}");
    assert_eq!(settled.status.and_then(|s| s.signal()), Some(SIGKILL), "{settled}");
    assert_eq!(settled.reader, ReaderEnd::NotStarted, "{settled}");
    assert!(vanished(settled.pid), "{settled}");
    drop(InstallationOwnership::acquire(&root).unwrap());
}

// Reader-thread creation that fails is an early error return: the child is
// killed and reaped before the error reaches the caller.
#[test]
fn a_reader_thread_that_cannot_start_returns_an_error_after_reaping_the_child() {
    let s = Scratch::new();
    let root = s.dir("root");
    let witness = Witness::default();
    let error = match Spawned::launch("hold", &root, &[Fault::Reader], Some(Arc::clone(&witness))) {
        Ok(_) => panic!("the launch was expected to fail"),
        Err(e) => e,
    };
    assert!(error.to_string().contains("injected Reader fault"), "{error}");
    // The failed setup closed the child's output, so a child that reports
    // before the kill arrives can end by itself; only the reaping is certain.
    let settled = only_settlement(&witness);
    assert!(settled.confirmed(), "{settled}");
    assert_eq!(settled.reader, ReaderEnd::NotStarted, "{settled}");
    assert!(vanished(settled.pid), "{settled}");
}

// A child that exits before reporting readiness fails the readiness wait at
// once, and its own exit status is confirmed.
#[test]
fn a_child_that_exits_without_readiness_fails_the_test_and_is_reaped() {
    let s = Scratch::new();
    let root = s.dir("root");
    let witness = Witness::default();
    let message = panics(|| {
        let child = Spawned::launch("silent", &root, &[], Some(Arc::clone(&witness))).unwrap();
        child.next();
    });
    assert!(message.contains("closed its output without reporting"), "{message}");
    let settled = only_settlement(&witness);
    assert!(settled.confirmed(), "{settled}");
    assert!(settled.status.is_some_and(|s| s.success()), "{settled}");
    assert!(vanished(settled.pid), "{settled}");
}

// A parent assertion that rejects the readiness unwinds with the owning child
// alive; the child is ended and reaped, and so is its ownership.
#[test]
fn an_unexpected_readiness_unwinds_and_reaps_the_live_child() {
    let s = Scratch::new();
    let root = s.dir("root");
    let witness = Witness::default();
    let message = panics(|| {
        let holder = Spawned::launch("hold", &root, &[], Some(Arc::clone(&witness))).unwrap();
        assert_eq!(holder.next(), "ready elsewhere", "malformed readiness");
    });
    assert!(message.contains("malformed readiness"), "{message}");
    let settled = only_settlement(&witness);
    assert!(settled.confirmed(), "{settled}");
    assert_eq!(settled.reader, ReaderEnd::Joined, "{settled}");
    assert!(vanished(settled.pid), "{settled}");
    drop(InstallationOwnership::acquire(&root).unwrap());
}

// A report that does not arrive within its deadline unwinds and the child is
// reaped.
#[test]
fn a_report_that_does_not_arrive_in_time_unwinds_and_reaps_the_child() {
    let s = Scratch::new();
    let root = s.dir("root");
    let witness = Witness::default();
    let message = panics(|| {
        let mut holder = Spawned::launch("hold", &root, &[], Some(Arc::clone(&witness))).unwrap();
        assert!(holder.next().starts_with("ready "));
        holder.wait = Duration::from_millis(200);
        holder.next();
    });
    assert!(message.contains("did not report within"), "{message}");
    let settled = only_settlement(&witness);
    assert!(settled.confirmed(), "{settled}");
    assert!(vanished(settled.pid), "{settled}");
}

// A failed kill, failed status queries and an unjoined reader are each
// reported as unresolved, never as cleanup. Custody stays where it is through
// consecutive failed attempts, and a later attempt confirms the reaping.
#[test]
fn failed_termination_reaping_or_reader_shutdown_is_not_reported_as_cleanup() {
    let s = Scratch::new();
    let root = s.dir("root");
    let mut holder = Spawned::start("hold", &root);
    let pid = holder.id();
    assert_eq!(holder.next(), format!("ready {pid}"));

    holder.faults = vec![Fault::Kill];
    let failed_kill = holder.settle(true, Duration::from_millis(200));
    note(format_args!("child {pid} with a failing kill: {failed_kill}"));
    assert!(failed_kill.status.is_none() && !failed_kill.confirmed(), "{failed_kill}");
    assert!(matches!(&failed_kill.kill, Some(Err(e)) if e.contains("injected Kill")), "{failed_kill}");
    assert_eq!(failed_kill.reader, ReaderEnd::Unfinished, "{failed_kill}");
    assert!(holder.running(), "the child must still be running");

    // The reader stays unobserved here too, so that it is still held when
    // the child's status is next confirmed.
    holder.faults = vec![Fault::Wait, Fault::ReaderJoin];
    let failed_wait = holder.settle(true, Duration::from_millis(200));
    note(format_args!("child {pid} with failing status queries: {failed_wait}"));
    assert_eq!(failed_wait.kill, Some(Ok(())), "{failed_wait}");
    assert!(failed_wait.status.is_none() && !failed_wait.confirmed(), "{failed_wait}");
    assert!(failed_wait.wait_error.as_deref().is_some_and(|e| e.contains("injected Wait")), "{failed_wait}");
    assert_eq!(failed_wait.reader, ReaderEnd::Unfinished, "{failed_wait}");

    // A second consecutive failed attempt: reaped, but the reader unobserved.
    holder.faults = vec![Fault::ReaderJoin];
    let unjoined = holder.settle(true, SETTLE_WAIT);
    note(format_args!("child {pid} with an unobserved reader: {unjoined}"));
    assert_eq!(unjoined.status.and_then(|s| s.signal()), Some(SIGKILL), "{unjoined}");
    assert_eq!(unjoined.reader, ReaderEnd::Unfinished, "{unjoined}");
    assert!(!unjoined.confirmed() && !holder.confirmed, "{unjoined}");

    holder.faults.clear();
    let settled = holder.settle(true, SETTLE_WAIT);
    note(format_args!("child {pid} without faults: {settled}"));
    assert!(settled.confirmed() && holder.confirmed && settled.kill.is_none(), "{settled}");
    assert_eq!(settled.reader, ReaderEnd::Joined, "{settled}");
    assert!(vanished(pid), "{settled}");
}

const UNRESOLVED_MODE: &str = "CREATORCRATE_OWNERSHIP_UNRESOLVED";
/// Marks the parent's report of the child it is about to leave unresolved.
const UNRESOLVED_LINE: &str = "OWNERSHIP-UNRESOLVED-CHILD ";

// Custody that cannot be confirmed ends the test process with
// `UNRESOLVED_EXIT`, whether or not the test is already unwinding and whether
// or not diagnostics can be written. Run alone by the qualification wrapper,
// which checks the exit status and the left child: `unwinding` drops the
// custody during a parent panic, `dropped` drops it directly. Any other
// outcome is a libtest failure.
#[test]
#[ignore = "ends its process; run alone by the qualification wrapper"]
fn unresolved_custody_ends_the_test_process() {
    let Some(mode) = env::var_os(UNRESOLVED_MODE) else {
        return;
    };
    let s = Scratch::new();
    let root = s.dir("root");
    let mut holder = Spawned::start("hold", &root);
    let pid = holder.id();
    assert_eq!(holder.next(), format!("ready {pid}"));
    let mut out = io::stdout().lock();
    writeln!(out, "{UNRESOLVED_LINE}{pid}").unwrap();
    out.flush().unwrap();
    drop(out);
    holder.faults = vec![Fault::Kill, Fault::Wait];
    match mode.to_str() {
        Some("unwinding") => {
            let _held = holder;
            panic!("a parent failure with child {pid} in custody");
        }
        Some("dropped") => drop(holder),
        _ => panic!("unknown mode {mode:?}"),
    }
    panic!("unresolved custody of child {pid} did not end the test process");
}

fn probe(root: &Path) -> String {
    let child = Spawned::start("probe", root);
    let answer = child.next();
    assert!(child.finish().success());
    answer
}

// Acquisition creates nothing and needs no database.
#[test]
fn acquisition_of_an_empty_root_creates_nothing() {
    let s = Scratch::new();
    let root = s.dir("root");
    let owner = InstallationOwnership::acquire(&root).unwrap();
    assert_eq!(s.names("root"), Vec::<String>::new());
    assert_eq!(s.names(""), ["root"]);
    drop(owner);
    assert_eq!(s.names("root"), Vec::<String>::new());
    assert_eq!(s.names(""), ["root"]);
}

// An independent open of the same directory, directly or through an
// alias, is refused while owned.
#[test]
fn an_owned_root_refuses_independent_acquisition_through_any_alias() {
    let s = Scratch::new();
    let root = s.dir("root");
    let link = s.path.join("alias");
    std::os::unix::fs::symlink(&root, &link).unwrap();
    let owner = InstallationOwnership::acquire(&root).unwrap();

    assert_eq!(refused(&root), OwnershipError::Contended);
    assert_eq!(refused(&link), OwnershipError::Contended);
    assert_eq!(refused(&root.join(".")), OwnershipError::Contended);
    assert_eq!(refused(&s.path.join("alias/../root")), OwnershipError::Contended);
    assert_eq!(independent_flock(&root), Err(Errno::WOULDBLOCK));

    let quiet = no_spawn();
    drop(owner);
    assert_eq!(independent_flock(&link), Ok(()));
    drop(quiet);
}

// Contention and reacquisition across independent processes, with
// the original holder alive.
#[test]
fn another_process_is_refused_while_owned_and_acquires_after_release() {
    let s = Scratch::new();
    let root = s.dir("root");
    let owner = InstallationOwnership::acquire(&root).unwrap();
    assert_eq!(probe(&root), "refused Contended");
    drop(owner);
    assert_eq!(probe(&root), "acquired");
}

// The holder is another process.
#[test]
fn an_owning_process_refuses_this_one_until_it_releases() {
    let s = Scratch::new();
    let root = s.dir("root");
    let mut holder = Spawned::start("hold", &root);
    let ready = holder.next();
    assert_eq!(ready, format!("ready {}", holder.id()));

    assert_eq!(refused(&root), OwnershipError::Contended);
    assert!(holder.running());
    assert_eq!(refused(&root), OwnershipError::Contended);

    let released = holder.next_after_release();
    assert_eq!(released.0, "released");
    assert!(released.1.success());
    drop(InstallationOwnership::acquire(&root).unwrap());
}

impl Spawned {
    fn next_after_release(mut self) -> (String, ExitStatus) {
        drop(self.release.take());
        let line = self.next();
        (line, self.finish())
    }
}

// Distinct installations are independent.
#[test]
fn distinct_installations_are_owned_independently() {
    let s = Scratch::new();
    let a = s.dir("a");
    let b = s.dir("b");
    let owner_a = InstallationOwnership::acquire(&a).unwrap();
    let owner_b = InstallationOwnership::acquire(&b).unwrap();
    assert_eq!(refused(&a), OwnershipError::Contended);
    assert_eq!(refused(&b), OwnershipError::Contended);
    let quiet = no_spawn();
    drop(owner_b);
    assert_eq!(refused(&a), OwnershipError::Contended);
    drop(InstallationOwnership::acquire(&b).unwrap());
    drop(quiet);
    drop(owner_a);
}

// Missing and invalid roots are classified and nothing is created.
#[test]
fn missing_and_invalid_roots_are_refused_without_creating_storage() {
    let s = Scratch::new();
    fs::write(s.path.join("file"), b"content").unwrap();

    assert_eq!(refused(&s.path.join("absent")), OwnershipError::Missing);
    assert_eq!(refused(&s.path.join("absent/root")), OwnershipError::Missing);
    assert_eq!(refused(&s.path.join("file")), OwnershipError::NotDirectory);
    assert_eq!(refused(&s.path.join("file/root")), OwnershipError::NotDirectory);
    std::os::unix::fs::symlink(s.path.join("absent"), s.path.join("dangling")).unwrap();
    assert_eq!(refused(&s.path.join("dangling")), OwnershipError::Missing);

    assert_eq!(s.names(""), ["dangling", "file"]);
    assert_eq!(fs::read(s.path.join("file")).unwrap(), b"content");
}

// An actual permission refusal at the opening stage. Root bypasses
// directory permissions, so the fixture needs an unprivileged user.
#[test]
fn a_permission_refusal_is_not_contention() {
    assert!(
        !rustix::process::geteuid().is_root(),
        "the permission fixture needs an unprivileged user"
    );
    let s = Scratch::new();
    let closed = s.dir("closed");
    let root = closed.join("root");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let result = refused(&root);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(result, OwnershipError::PermissionDenied(Errno::ACCESS));
    drop(InstallationOwnership::acquire(&root).unwrap());
}

// Stage-specific classification. Only a lock-stage would-block is
// contention; an opening error never is.
#[test]
fn errors_are_classified_by_the_stage_that_failed() {
    assert_eq!(opening(Errno::NOENT), OwnershipError::Missing);
    assert_eq!(opening(Errno::NOTDIR), OwnershipError::NotDirectory);
    assert_eq!(opening(Errno::ACCESS), OwnershipError::PermissionDenied(Errno::ACCESS));
    assert_eq!(opening(Errno::PERM), OwnershipError::PermissionDenied(Errno::PERM));
    for e in [Errno::AGAIN, Errno::WOULDBLOCK, Errno::OPNOTSUPP, Errno::LOOP, Errno::INTR, Errno::MFILE] {
        assert_eq!(opening(e), OwnershipError::Open(e));
    }

    assert_eq!(locking(Errno::WOULDBLOCK), OwnershipError::Contended);
    assert_eq!(locking(Errno::AGAIN), OwnershipError::Contended);
    assert_eq!(locking(Errno::OPNOTSUPP), OwnershipError::Unsupported(Errno::OPNOTSUPP));
    assert_eq!(locking(Errno::NOTSUP), OwnershipError::Unsupported(Errno::NOTSUP));
    for e in [Errno::INTR, Errno::INVAL, Errno::NOLCK, Errno::BADF, Errno::ACCESS, Errno::NOENT] {
        assert_eq!(locking(e), OwnershipError::Lock(e));
    }
}

#[test]
fn errors_keep_their_operating_system_detail() {
    let shown = OwnershipError::Lock(Errno::NOLCK).to_string();
    assert!(shown.contains("lock could not be requested"), "{shown}");
    assert!(shown.contains(&Errno::NOLCK.to_string()), "{shown}");
    let shown = OwnershipError::PermissionDenied(Errno::ACCESS).to_string();
    assert!(shown.contains(&Errno::ACCESS.to_string()), "{shown}");
    assert_eq!(
        OwnershipError::Contended.to_string(),
        "the installation is owned by another holder"
    );
}

// The private descriptor is a read-only, close-on-exec directory
// descriptor carrying this process's exclusive flock.
#[test]
fn the_owned_descriptor_is_read_only_close_on_exec_and_flocked() {
    let s = Scratch::new();
    let root = s.dir("root");
    let owner = InstallationOwnership::acquire(&root).unwrap();

    assert!(fcntl_getfd(&owner.fd).unwrap().contains(FdFlags::CLOEXEC));
    let status = rustix::fs::fcntl_getfl(&owner.fd).unwrap();
    assert!(!status.intersects(OFlags::WRONLY | OFlags::RDWR));
    assert_eq!(FileType::from_raw_mode(fstat(&owner.fd).unwrap().st_mode), FileType::Directory);

    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", owner.fd.as_raw_fd())).unwrap();
    let lock = info.lines().find(|l| l.starts_with("lock:")).expect(&info);
    let fields: Vec<&str> = lock.split_whitespace().collect();
    assert_eq!(&fields[2..5], &["FLOCK", "ADVISORY", "WRITE"], "{lock}");
    assert_eq!(descriptors_referring_to(&root), 1);
}

// An unrelated child process, alive and blocked, does not inherit the
// descriptor and so does not keep the installation owned.
#[test]
fn an_unrelated_child_does_not_inherit_ownership() {
    let s = Scratch::new();
    let root = s.dir("root");
    let owner = InstallationOwnership::acquire(&root).unwrap();
    assert_eq!(descriptors_referring_to(&root), 1);

    let mut child = Spawned::start("unrelated", &root);
    assert_eq!(child.next(), format!("ready {} 0", child.id()));
    assert!(child.running());

    let quiet = no_spawn();
    drop(owner);
    assert!(child.running());
    let again = InstallationOwnership::acquire(&root).unwrap();
    assert!(child.running());
    note(format_args!("child {} still running after independent reacquisition", child.id()));
    drop(again);
    drop(quiet);

    let (line, status) = child.next_after_release();
    assert_eq!(line, "done");
    assert!(status.success());
}

// The control for the inheritance test: a lock taken on a descriptor opened
// without close-on-exec is inherited by the same kind of child and outlives
// the parent's reference, so the check above can detect inheritance.
#[test]
fn an_inheritable_descriptor_would_keep_the_lock_in_a_child() {
    let s = Scratch::new();
    let root = s.dir("root");
    let inheritable = open(&root, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
    flock(&inheritable, FlockOperation::NonBlockingLockExclusive).unwrap();

    let mut child = Spawned::start("unrelated", &root);
    let ready = child.next();
    let inherited: usize = ready.rsplit(' ').next().unwrap().parse().unwrap();
    assert!(inherited >= 1, "{ready}");

    drop(inheritable);
    assert!(child.running());
    assert_eq!(refused(&root), OwnershipError::Contended);
    note(format_args!("child {} keeps the inherited lock after the parent closed its reference", child.id()));

    let (line, status) = child.next_after_release();
    assert_eq!(line, "done");
    assert!(status.success());
}

// Shared ownership of one descriptor lasts until the last reference.
#[test]
fn shared_ownership_ends_with_the_last_reference() {
    let s = Scratch::new();
    let root = s.dir("root");
    let first = Arc::new(InstallationOwnership::acquire(&root).unwrap());
    let second = Arc::clone(&first);
    let third = Arc::clone(&first);

    drop(first);
    assert_eq!(refused(&root), OwnershipError::Contended);
    thread::spawn(move || drop(third)).join().unwrap();
    assert_eq!(refused(&root), OwnershipError::Contended);
    assert_eq!(descriptors_referring_to(&root), 1);
    let quiet = no_spawn();
    drop(second);
    drop(InstallationOwnership::acquire(&root).unwrap());
    drop(quiet);
}

#[derive(Debug)]
struct Failure;

fn subordinate(_owner: &InstallationOwnership) -> Result<(), Failure> {
    Err(Failure)
}

fn composed(owner: &Arc<InstallationOwnership>) -> Result<u32, Failure> {
    let held = Arc::clone(owner);
    subordinate(&held)?;
    Ok(1)
}

// An enclosing owner keeps exclusion through discarded errors, early
// propagation and the closure of subordinate references.
#[test]
fn an_enclosing_owner_survives_subordinate_failures() {
    let s = Scratch::new();
    let root = s.dir("root");
    let enclosing = Arc::new(InstallationOwnership::acquire(&root).unwrap());

    let _ = subordinate(&enclosing);
    assert_eq!(refused(&root), OwnershipError::Contended);

    assert!(composed(&enclosing).is_err());
    assert_eq!(Arc::strong_count(&enclosing), 1);
    assert_eq!(refused(&root), OwnershipError::Contended);

    let worker = Arc::clone(&enclosing);
    let panicked = thread::spawn(move || {
        let _held = worker;
        panic!("a subordinate failure");
    })
    .join();
    assert!(panicked.is_err());
    assert_eq!(refused(&root), OwnershipError::Contended);

    // An acquisition failure carries no ownership: dropping it changes nothing.
    let _ = refused(&root);
    assert_eq!(independent_flock(&root), Err(Errno::WOULDBLOCK));

    let quiet = no_spawn();
    drop(enclosing);
    drop(InstallationOwnership::acquire(&root).unwrap());
    drop(quiet);
}

/// Fails to compile if `$t` implements `$tr`: the item lookup is ambiguous
/// exactly when the second blanket implementation also applies.
macro_rules! assert_not_impl {
    ($t:ty: $tr:path) => {{
        trait AmbiguousIfImpl<A> {
            fn some_item() {}
        }
        impl<T: ?Sized> AmbiguousIfImpl<()> for T {}
        struct Invalid;
        impl<T: ?Sized + $tr> AmbiguousIfImpl<Invalid> for T {}
        let _ = <$t as AmbiguousIfImpl<_>>::some_item;
    }};
}

fn shareable<T: Send + Sync>() {}

// No explicit release, descriptor access, duplication, adoption or
// transfer is reachable through the type.
#[test]
fn the_ownership_type_exposes_no_descriptor_or_release_operation() {
    assert_not_impl!(InstallationOwnership: Clone);
    assert_not_impl!(InstallationOwnership: fmt::Debug);
    assert_not_impl!(InstallationOwnership: AsFd);
    assert_not_impl!(InstallationOwnership: AsRawFd);
    assert_not_impl!(InstallationOwnership: IntoRawFd);
    assert_not_impl!(InstallationOwnership: Into<OwnedFd>);
    assert_not_impl!(InstallationOwnership: From<OwnedFd>);
    assert_not_impl!(InstallationOwnership: FromRawFd);
    assert_not_impl!(InstallationOwnership: Default);
    assert_not_impl!(InstallationOwnership: serde::Serialize);
    assert_not_impl!(InstallationOwnership: serde::Deserialize<'static>);
    shareable::<InstallationOwnership>();
}

// A review of the module's code (comments excluded) for the
// only permitted functions, implementations and dependencies: acquisition,
// and the one approved custody extension (MS-R11-02-R2), launching the
// covered frontend with the locked description.
#[test]
fn the_module_source_has_only_the_acquisition_surface() {
    let code: Vec<&str> = include_str!("../installation_ownership.rs")
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .collect();
    let with = |needle: &str| -> Vec<&str> { code.iter().copied().filter(|l| l.contains(needle)).collect() };

    assert_eq!(
        with("fn "),
        [
            "pub(crate) fn acquire(root: &Path) -> Result<Self, OwnershipError> {",
            "pub(crate) fn launch_frontend(",
            "fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {",
            "fn opening(e: Errno) -> OwnershipError {",
            "fn locking(e: Errno) -> OwnershipError {",
        ]
    );
    // The descriptor leaves the owner only as the launch's borrowed source.
    assert_eq!(with("self.fd"), ["frontend::launch(program, self.fd.as_fd(), channel)"]);
    assert_eq!(with("mod "), ["pub(crate) mod frontend;", "mod tests;"]);
    assert_eq!(
        with("impl "),
        [
            "impl InstallationOwnership {",
            "impl fmt::Display for OwnershipError {",
            "impl std::error::Error for OwnershipError {}",
        ]
    );
    assert_eq!(
        with("use "),
        [
            "use std::fmt;",
            "use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};",
            "use std::path::Path;",
            "use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};",
            "use rustix::io::Errno;",
        ]
    );
    for forbidden in ["unsafe", "FlockOperation::Unlock", "dup", "Command", "static ", "rusqlite", "crate::"] {
        assert_eq!(with(forbidden), Vec::<&str>::new(), "{forbidden}");
    }
    assert_eq!(with("pub(crate) struct"), ["pub(crate) struct InstallationOwnership {"]);
    assert_eq!(with("pub(crate) enum"), ["pub(crate) enum OwnershipError {"]);
}

// The covered launch's code (comments excluded): the locked description is
// installed only at the child's exec, never locked, unlocked, sent or
// adopted, and the launch itself is reachable only through the owner.
#[test]
fn the_frontend_launch_never_unlocks_transfers_or_adopts() {
    let code: Vec<&str> = include_str!("frontend.rs").lines().map(str::trim).filter(|l| !l.starts_with("//")).collect();
    let with = |needle: &str| -> Vec<&str> { code.iter().copied().filter(|l| l.contains(needle)).collect() };
    for forbidden in ["flock", "Flock", "SCM_RIGHTS", "sendmsg", "pidfd_getfd", "F_SETFD", "static ", "crate::"] {
        assert_eq!(with(forbidden), Vec::<&str>::new(), "{forbidden}");
    }
    assert_eq!(with("fn launch("), ["pub(super) fn launch(program: &Program, ownership: BorrowedFd<'_>, channel: BorrowedFd<'_>) -> Result<Frontend, LaunchError> {"]);
    assert_eq!(with("OWNERSHIP_FD) < 0"), ["if libc::dup2(null, 0) < 0 || libc::dup2(ownership, OWNERSHIP_FD) < 0 || libc::dup2(channel, CHANNEL_FD) < 0 {"]);
}
