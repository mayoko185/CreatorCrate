//! A protocol invocation's diagnostics never hold up the worker
//! (A-C1-R1-NBF-1, D3-2-B-R1 B1). Each case runs the worker's own process
//! composition ([`crate::process`]) in a child copy of this test binary,
//! over the child's real stdin, stdout and stderr: stderr is an OS pipe that
//! nobody reads, full before the paths under test run and never drained
//! until the child has exited. The peer drives the protocol over the other
//! two pipes. The negative control runs the composition as it was before
//! the correction, over the same blocked stderr. Verification apparatus
//! only: it says nothing of connected Node supervision.

use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;
use serde_json::{Value, json};

use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::RETIREMENT_BUDGET;
use crate::persistence::tests::{GENERATION, database};

/// Selects the child's composition; unset, [`scenario`] does nothing.
const SCENARIO: &str = "CREATORCRATE_DIAGNOSTICS_SCENARIO";
const ARGUMENTS: &str = "CREATORCRATE_DIAGNOSTICS_ARGUMENTS";
const SEPARATOR: char = '\u{1f}';
/// Written by the child after the test harness's own lines, so the peer
/// knows where the protocol's frames begin.
const SENTINEL: &[u8] = b"\n=== creatorcrate protocol frames follow ===\n";
const WAIT: Duration = Duration::from_secs(30);
/// How long past the retirement budget a blocked child is given before it
/// is reported as held up.
const MARGIN: Duration = Duration::from_secs(2);

/// The child: the composition [`SCENARIO`] names, over the process's own
/// stdin, stdout and stderr, then exits with its status.
#[test]
fn scenario() {
    let Ok(scenario) = env::var(SCENARIO) else {
        return;
    };
    let args: Vec<OsString> = env::var(ARGUMENTS).unwrap().split(SEPARATOR).map(OsString::from).collect();
    let mut stdout = io::stdout();
    stdout.write_all(SENTINEL).unwrap();
    stdout.flush().unwrap();
    let code = match scenario.as_str() {
        // The worker process as `main` runs it.
        "worker" => crate::process(&args),
        // The composition before the correction: the same invocation over
        // the process's stderr as it is, blocking.
        "blocking" => crate::run(&args, &mut io::stdin().lock(), &mut io::stdout(), &mut io::stderr(), true),
        other => panic!("unknown scenario {other}"),
    };
    std::process::exit(code.map_or(1, i32::from));
}

/// Fills `pipe` until it takes nothing more, leaving the flags of its open
/// file description (which the child's stderr shares) as they were; the
/// number of bytes written.
fn fill(pipe: &io::PipeWriter) -> usize {
    let flags = fcntl_getfl(pipe.as_fd()).unwrap();
    fcntl_setfl(pipe.as_fd(), flags | OFlags::NONBLOCK).unwrap();
    let mut filled = 0;
    // Whole buffers, then single bytes into any buffer partly filled.
    for chunk in [&[b'#'; 4096][..], b"#"] {
        loop {
            match rustix::io::write(pipe.as_fd(), chunk) {
                Ok(n) => filled += n,
                Err(Errno::AGAIN) => break,
                Err(e) => panic!("filling the diagnostic pipe: {e}"),
            }
        }
    }
    fcntl_setfl(pipe.as_fd(), flags).unwrap();
    filled
}

/// Everything the pipe holds now.
fn drain(pipe: &io::PipeReader) -> Vec<u8> {
    let flags = fcntl_getfl(pipe.as_fd()).unwrap();
    fcntl_setfl(pipe.as_fd(), flags | OFlags::NONBLOCK).unwrap();
    let mut held = Vec::new();
    let mut chunk = vec![0u8; 65_536];
    loop {
        match rustix::io::read(pipe.as_fd(), &mut chunk[..]) {
            Ok(0) | Err(Errno::AGAIN) => break,
            Ok(n) => held.extend_from_slice(&chunk[..n]),
            Err(e) => panic!("draining the diagnostic pipe: {e}"),
        }
    }
    held
}

fn nonblocking(pipe: &io::PipeWriter) -> bool {
    fcntl_getfl(pipe.as_fd()).unwrap().contains(OFlags::NONBLOCK)
}

/// The protocol's peer over the child's stdin and stdout.
struct Peer {
    child: Child,
    requests: Option<ChildStdin>,
    replies: Option<ChildStdout>,
    buffered: Vec<u8>,
    framed: bool,
    next: u64,
}

impl Peer {
    fn spawn(scenario: &str, args: &[&str], stderr: io::PipeWriter) -> Peer {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "diagnostics_tests::scenario", "--nocapture", "--test-threads=1"])
            .env(SCENARIO, scenario)
            .env(ARGUMENTS, args.join(&SEPARATOR.to_string()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .unwrap();
        Peer {
            requests: child.stdin.take(),
            replies: child.stdout.take(),
            child,
            buffered: Vec::new(),
            framed: false,
            next: 0,
        }
    }

    fn send(&mut self, value: &Value) {
        let payload = serde_json::to_vec(value).unwrap();
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&payload);
        self.requests.as_mut().unwrap().write_all(&frame).unwrap();
    }

    /// Reads what is available by `until`; false at its end or at the end of
    /// the child's stdout.
    fn read_some(&mut self, until: Instant) -> bool {
        let replies = self.replies.as_mut().unwrap();
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let timeout = Timespec {
            tv_sec: i64::try_from(left.as_secs()).unwrap(),
            tv_nsec: i64::from(left.subsec_nanos()),
        };
        let mut fds = [PollFd::new(&*replies, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return false,
            Ok(_) => {}
            Err(Errno::INTR) => return true,
            Err(e) => panic!("{e}"),
        }
        let mut chunk = vec![0u8; 65_536];
        let n = replies.read(&mut chunk).unwrap();
        self.buffered.extend_from_slice(&chunk[..n]);
        n > 0
    }

    /// The next frame, if one arrives within `within`.
    fn receive(&mut self, within: Duration) -> Option<Value> {
        let until = Instant::now() + within;
        loop {
            if !self.framed {
                if let Some(at) = self.buffered.windows(SENTINEL.len()).position(|w| w == SENTINEL) {
                    self.buffered.drain(..at + SENTINEL.len());
                    self.framed = true;
                    continue;
                }
            } else if self.buffered.len() >= 4 {
                let len = u32::from_be_bytes(self.buffered[..4].try_into().unwrap()) as usize;
                if self.buffered.len() >= 4 + len {
                    let value = serde_json::from_slice(&self.buffered[4..4 + len]).unwrap();
                    self.buffered.drain(..4 + len);
                    return Some(value);
                }
            }
            if !self.read_some(until) {
                return None;
            }
        }
    }

    /// `request` with the next id, and its reply if one arrives within
    /// `within`.
    fn call_within(&mut self, mut request: Value, within: Duration) -> Option<Value> {
        self.next += 1;
        request["id"] = self.next.into();
        self.send(&request);
        let reply = self.receive(within)?;
        assert_eq!(reply["id"], self.next, "{reply}");
        Some(reply)
    }

    fn call(&mut self, request: Value) -> Value {
        self.call_within(request, WAIT).expect("a reply")
    }

    fn hello(&mut self) {
        self.send(&json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "correlated"] }));
        let hello = self.receive(WAIT).expect("the handshake's reply");
        assert_eq!(hello["type"], "hello", "{hello}");
    }

    /// A request its builder rejects, writing a diagnostic.
    fn rejected(&mut self, within: Duration) -> Option<Value> {
        let reply = self.call_within(json!({ "type": "job_query" }), within)?;
        assert_eq!(reply["code"], "malformed_message", "{reply}");
        Some(reply)
    }

    /// The child's exit status, if it exits within `within`.
    fn exit_within(&mut self, within: Duration) -> Option<ExitStatus> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            if start.elapsed() > within {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A job-qualification session with the native database: an engine that
/// owns its retirement, a database write owner and a read service.
fn qualification(scratch: &Scratch) -> (Vec<String>, std::path::PathBuf) {
    let (input, work) = (scratch.subdir("in"), scratch.subdir("work"));
    std::fs::create_dir(input.join("inputs")).unwrap();
    std::fs::write(input.join("inputs/a.bin"), b"diagnostics").unwrap();
    let db = database(scratch, "app.db", Some(include_str!("../schema/effects.sql")));
    let args = [
        "--protocol-stdio",
        "--qualify-jobs",
        input.to_str().unwrap(),
        work.to_str().unwrap(),
        "--database",
        db.to_str().unwrap(),
        GENERATION,
    ]
    .map(str::to_owned)
    .to_vec();
    (args, db)
}

fn integrity(db: &Path) -> String {
    let connection = rusqlite::Connection::open(db).unwrap();
    connection.query_row("PRAGMA quick_check", [], |row| row.get(0)).unwrap()
}

/// A, C, D, E, F: with stderr full from before the worker's first
/// diagnostic, communication builders reject requests and answer them,
/// work executes and settles, and once input ends the session ends, the
/// engine, read service and write owner retire and the database closes,
/// and the process exits 0, all within the one retirement budget. Nothing
/// reached stderr; its flags are restored only after retirement.
#[test]
fn a_full_stderr_holds_up_no_request_retirement_or_exit() {
    let scratch = Scratch::new();
    let (args, db) = qualification(&scratch);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (stderr, ours) = io::pipe().unwrap();
    let filled = fill(&ours);
    assert!(!nonblocking(&ours));
    let mut peer = Peer::spawn("worker", &args, ours.try_clone().unwrap());

    peer.hello();
    // Every rejection writes a diagnostic its builder cannot deliver.
    for _ in 0..32 {
        peer.rejected(WAIT).expect("a rejection is answered");
    }
    assert!(nonblocking(&ours), "stderr is non-blocking during the session");
    let submitted = peer.call(json!({
        "type": "job_submit", "submission": 1,
        "job": { "kind": "stage_file", "project": "p", "input": "inputs/a.bin" },
    }));
    assert_eq!(submitted["type"], "job", "{submitted}");
    let job = submitted["job_id"].as_u64().unwrap();
    let start = Instant::now();
    let state = loop {
        let status = peer.call(json!({ "type": "job_query", "job_id": job }));
        match status["state"].as_str() {
            Some("queued" | "running") => {
                assert!(start.elapsed() < WAIT, "{status}");
                thread::sleep(Duration::from_millis(5));
            }
            _ => break status["state"].clone(),
        }
    };
    assert_eq!(state, "succeeded");
    assert_eq!(peer.call(json!({ "type": "ping" }))["type"], "pong");

    // Input ends: the session ends and the worker retires and exits.
    drop(peer.requests.take());
    let ended = Instant::now();
    let status = peer.exit_within(RETIREMENT_BUDGET + MARGIN);
    let elapsed = ended.elapsed();
    assert_eq!(status.and_then(|status| status.code()), Some(0), "{status:?} after {elapsed:?}");
    assert!(elapsed < RETIREMENT_BUDGET, "{elapsed:?}");
    assert!(peer.receive(WAIT).is_none(), "nothing more was written");

    // The destination stayed full throughout: it holds exactly what filled
    // it, and its flags are restored.
    let held = drain(&stderr);
    assert_eq!(held.len(), filled);
    assert!(held.iter().all(|byte| *byte == b'#'));
    assert!(!nonblocking(&ours), "the flags are restored after retirement");
    assert_eq!(integrity(&db), "ok");
    println!("full stderr ({filled} bytes): exited 0 {elapsed:?} after input ended");
}

/// B, C, D, E: the production worker, stderr full from the start: its
/// output fails while input stays open, the failure is published and the
/// reader retires without waiting for input, the session ends, the worker
/// retires and closes its database, and the process exits 1 (the output
/// failure) within the retirement budget.
#[test]
fn an_output_failure_retires_the_production_worker_with_stderr_full() {
    let scratch = Scratch::new();
    let db = database(&scratch, "app.db", Some(include_str!("../schema/effects.sql")));
    let projects = scratch.subdir("projects");
    let adapter = scratch.path.join("adapter.js");
    std::fs::write(&adapter, b"").unwrap();
    let args = [
        "--protocol-stdio",
        "--production",
        db.to_str().unwrap(),
        GENERATION,
        projects.to_str().unwrap(),
        "/bin/sh",
        adapter.to_str().unwrap(),
    ];
    let (stderr, ours) = io::pipe().unwrap();
    let filled = fill(&ours);
    let mut peer = Peer::spawn("worker", &args, ours.try_clone().unwrap());

    peer.hello();
    peer.rejected(WAIT).expect("a rejection is answered");
    // The peer stops reading: the next reply fails to be written.
    drop(peer.replies.take());
    peer.next += 1;
    let id = peer.next;
    peer.send(&json!({ "type": "ping", "id": id }));
    let failed = Instant::now();
    let status = peer.exit_within(RETIREMENT_BUDGET + MARGIN);
    let elapsed = failed.elapsed();
    assert_eq!(status.and_then(|status| status.code()), Some(1), "{status:?} after {elapsed:?}");
    assert!(elapsed < RETIREMENT_BUDGET, "{elapsed:?}");
    drop(peer.requests.take());

    let held = drain(&stderr);
    assert_eq!(held.len(), filled);
    assert!(held.iter().all(|byte| *byte == b'#'));
    assert!(!nonblocking(&ours));
    assert!(projects.join(".creatorcrate-native/.creatorcrate-owner").is_file());
    assert_eq!(integrity(&db), "ok");
    println!("output failure with full stderr ({filled} bytes): exited 1 {elapsed:?} after the failing write");
}

/// What one run under a stderr filled after the handshake showed.
#[derive(Debug)]
struct Run {
    answered: bool,
    status: Option<ExitStatus>,
    elapsed: Duration,
    added: usize,
}

/// The qualification session of `scenario`: after the handshake, stderr is
/// filled; a request is rejected (its builder writes a diagnostic), then
/// input ends. A child still running past the retirement budget and its
/// margin is killed and reported as held up.
fn rejected_then_ended(scenario: &str) -> Run {
    let scratch = Scratch::new();
    let (args, _) = qualification(&scratch);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (stderr, ours) = io::pipe().unwrap();
    let mut peer = Peer::spawn(scenario, &args, ours.try_clone().unwrap());
    peer.hello();
    // The session's own start was written; then nothing more is taken.
    drain(&stderr);
    let filled = fill(&ours);
    let answered = peer.rejected(Duration::from_secs(3)).is_some();
    drop(peer.requests.take());
    let ended = Instant::now();
    let status = peer.exit_within(RETIREMENT_BUDGET + MARGIN);
    let elapsed = ended.elapsed();
    if status.is_none() {
        peer.child.kill().unwrap();
        peer.child.wait().unwrap();
    }
    let held = drain(&stderr);
    Run {
        answered,
        status,
        elapsed,
        added: held.len().saturating_sub(filled),
    }
}

/// The negative control: the same blocked stderr held up the composition as
/// it was before the correction (a builder blocked in its rejection
/// diagnostic, the session's end waiting for it, no exit by the retirement
/// budget), and holds up nothing of the worker's composition.
#[test]
fn a_blocking_stderr_held_up_the_preceding_composition_alone() {
    let blocking = rejected_then_ended("blocking");
    println!("negative control (blocking stderr): {blocking:?}");
    assert!(!blocking.answered, "{blocking:?}");
    assert!(blocking.status.is_none(), "{blocking:?}");

    let worker = rejected_then_ended("worker");
    println!("worker over the same stderr: {worker:?}");
    assert!(worker.answered, "{worker:?}");
    assert_eq!(worker.status.and_then(|status| status.code()), Some(0), "{worker:?}");
    assert!(worker.elapsed < RETIREMENT_BUDGET, "{worker:?}");
    assert_eq!(worker.added, 0, "{worker:?}");
}

/// While stderr takes what it is given, diagnostics are delivered whole, as
/// before: the drained session's start and its retirement's report.
#[test]
fn a_drained_stderr_receives_every_diagnostic() {
    let scratch = Scratch::new();
    let (args, _) = qualification(&scratch);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (mut stderr, ours) = io::pipe().unwrap();
    let mut peer = Peer::spawn("worker", &args, ours);
    peer.hello();
    peer.rejected(WAIT).expect("a rejection is answered");
    drop(peer.requests.take());
    let status = peer.exit_within(WAIT).expect("an exit");
    assert_eq!(status.code(), Some(0));
    let mut written = String::new();
    stderr.read_to_string(&mut written).unwrap();
    assert!(written.contains("protocol session started"), "{written}");
    assert!(written.contains("rejected message: malformed_message"), "{written}");
    assert!(written.contains("input ended; exiting"), "{written}");
    assert!(
        written.ends_with("job engine settled\ncreatorcrate-native-worker: native database closed\n"),
        "{written}"
    );
    assert!(!written.contains("not written"), "{written}");
}
