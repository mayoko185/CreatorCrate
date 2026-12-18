//! Tests of the credential computation's process boundary (NAA-WP3-C1-D01,
//! C1-D02, C1-G3-D01/R01): real child processes, their descriptors,
//! identity, custody before exec, interruption, parent death, nonblocking
//! communication and measurements.
//!
//! The child program is this test executable running one ignored test as
//! its entry ([`child_entry`], [`probe_entry`]): the same computation code
//! the worker's `--credential-computation` mode runs. With
//! `CREATORCRATE_AUTH_WORKER` naming the built worker executable, the
//! computation children are that worker in its production mode instead.

use std::ffi::OsStr;
use std::fs::File;
use std::io::Write as _;
use std::os::fd::FromRawFd as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::super::credentials::{Cost, CredentialText, Hasher, Verified, encode};
use super::super::launch::{self, EXIT_EXEC, Exit, Program};
use super::{Answer, COMPUTE_FLAG, Failure, Job, Request, Step};

/// Whether `fd` is an open pipe.
fn is_pipe(fd: i32) -> bool {
    // SAFETY: fstat into a zeroed stat this function owns.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd, &mut stat) }) == 0 && (stat.st_mode & libc::S_IFMT) == libc::S_IFIFO
}

fn this_test(name: &str) -> Program {
    let exe = std::env::current_exe().unwrap();
    let filter = format!("authentication::computation::tests::{name}");
    let args: [&OsStr; 7] = [
        exe.as_os_str(),
        OsStr::new("--exact"),
        OsStr::new(&filter),
        OsStr::new("--ignored"),
        OsStr::new("--test-threads=1"),
        OsStr::new("--nocapture"),
        OsStr::new("-q"),
    ];
    Program::new(&exe, &args).unwrap()
}

/// The computation program tests use.
pub(crate) fn program() -> Program {
    match std::env::var_os("CREATORCRATE_AUTH_WORKER") {
        Some(worker) => {
            let worker = PathBuf::from(worker);
            Program::new(&worker, &[worker.as_os_str(), OsStr::new(COMPUTE_FLAG)]).unwrap()
        }
        None => this_test("child_entry"),
    }
}

/// The computation child's entry when run by [`program`]; does nothing
/// unless the request and response descriptors are pipes.
#[test]
#[ignore = "the entry of computation children"]
fn child_entry() {
    if is_pipe(launch::REQUEST_FD) && is_pipe(launch::RESPONSE_FD) {
        std::process::exit(i32::from(super::child_main()));
    }
}

/// A probe child: reports, on its response descriptor, its open descriptors,
/// parent, death signal, signal mask, environment and whether
/// `close_range` is permitted to it.
#[test]
#[ignore = "the entry of probe children"]
fn probe_entry() {
    if !(is_pipe(launch::REQUEST_FD) && is_pipe(launch::RESPONSE_FD)) {
        return;
    }
    let mut output = unsafe { File::from_raw_fd(launch::RESPONSE_FD) };
    let mut fds: Vec<String> = std::fs::read_dir("/proc/self/fd")
        .map(|dir| dir.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    fds.sort();
    let mut signal = 0;
    // SAFETY: PR_GET_PDEATHSIG into an int this function owns.
    unsafe { libc::prctl(libc::PR_GET_PDEATHSIG, &mut signal as *mut libc::c_int) };
    // SAFETY: reading this thread's own mask.
    let mut mask: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) };
    let blocked = (1..32).filter(|s| unsafe { libc::sigismember(&mask, *s) } == 1).count();
    // close_range on an empty high range: refused only by an older kernel or
    // a seccomp profile without it.
    let close_range = unsafe { libc::syscall(libc::SYS_close_range, 1_000_000u32, 1_000_001u32, 0u32) };
    let errno = if close_range == 0 { 0 } else { std::io::Error::last_os_error().raw_os_error().unwrap_or(-1) };
    let report = format!(
        "fds={} ppid={} main={} pdeathsig={} blocked={} env={} close_range_errno={}",
        fds.join(","),
        unsafe { libc::getppid() },
        // The death signal is a property of the thread exec ran on; threads
        // created later (the test harness's) start without one.
        i32::from(unsafe { libc::gettid() == libc::getpid() }),
        signal,
        blocked,
        std::env::vars_os().count(),
        errno
    );
    let _ = output.write_all(report.as_bytes());
    std::process::exit(0);
}

/// Runs a job to settlement, bounded.
fn settle(mut job: Job) -> super::Settled {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        match job.advance() {
            Step::Running => {
                assert!(Instant::now() < until, "settled within a minute");
                job.wait_ready(Duration::from_millis(5));
            }
            Step::Settled(settled) => return settled,
        }
    }
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn writer_hash(password: &str) -> String {
    String::from(Hasher::new(CredentialText::from_str(password)).hash().unwrap().as_str())
}

fn heavy_hash(n: u64, r: u32, p: u32, password: &str) -> String {
    let cost = Cost::admit(n, u64::from(r), u64::from(p)).unwrap();
    let salt = [7u8; 16];
    let mut key = [0u8; 64];
    let params = scrypt::Params::new(n.trailing_zeros() as u8, r, p).unwrap();
    scrypt::scrypt(password.as_bytes(), &salt, &params, &mut key).unwrap();
    String::from(encode(cost, &salt, &key).as_str())
}

fn verify(password: &[u16], encoded: &str) -> super::Settled {
    let request = Request::Verify { password, encoded };
    settle(Job::start(&program(), request.encode()).unwrap())
}

#[test]
fn children_verify_and_derive_with_the_approved_implementation() {
    let password = units("correct horse battery staple");
    let encoded = writer_hash("correct horse battery staple");
    let matched = verify(&password, &encoded);
    assert!(matches!(matched.result, Ok(Answer::Verified(Verified::Match))), "{matched:?}");
    assert_eq!(matched.reaped.unwrap().exit, Exit::Code(0));
    assert!(matches!(verify(&units("wrong"), &encoded).result, Ok(Answer::Verified(Verified::Mismatch))));
    assert!(matches!(verify(&password, "scrypt$16$1$1$AAAA$====").result, Ok(Answer::Verified(Verified::Unusable))));
    // Derivation: the child's credential verifies in this process, with the
    // writer's form.
    let derived = settle(Job::start(&program(), Request::Derive { password: &password }.encode()).unwrap());
    let Ok(Answer::Derived(hash)) = derived.result else { panic!("{derived:?}") };
    assert!(hash.starts_with("scrypt$16384$8$1$") && hash.len() == 17 + 24 + 1 + 88);
    let verifier = super::super::credentials::Verifier::new(CredentialText::from_units(password.clone()), &hash);
    assert_eq!(verifier.verify(), Verified::Match);
    // A change verifies first and derives only after a match.
    let new = units("an entirely new passphrase");
    let change = |current: &[u16]| {
        settle(Job::start(&program(), Request::Change { current, encoded: &encoded, new: &new }.encode()).unwrap()).result
    };
    assert!(matches!(change(&units("wrong")), Ok(Answer::CurrentIncorrect)));
    let Ok(Answer::Derived(replacement)) = change(&password) else { panic!("derived") };
    let verifier = super::super::credentials::Verifier::new(CredentialText::from_units(new.clone()), &replacement);
    assert_eq!(verifier.verify(), Verified::Match);
    // Unpaired surrogates and astral characters keep Node's representation.
    let lone = vec![0x6C, 0xD800, 0x6E, 0x65, 0xD83D, 0xDE00];
    let encoded = String::from(Hasher::new(CredentialText::from_units(lone.clone())).hash().unwrap().as_str());
    assert!(matches!(verify(&lone, &encoded).result, Ok(Answer::Verified(Verified::Match))));
}

#[test]
fn children_hold_only_their_allowlisted_descriptors_and_no_parent_state() {
    // A descriptor the parent leaves inheritable (no close-on-exec), as an
    // installation, database or communication descriptor might be.
    // SAFETY: opening descriptors this test closes below; the second is
    // above every descriptor the child installs.
    let (first, leaked) = unsafe { (libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY), libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY)) };
    assert!(first >= 0 && leaked > 3);
    let report = report(&this_test("probe_entry"), &[]);
    // SAFETY: closing the descriptors opened above.
    unsafe {
        libc::close(first);
        libc::close(leaked);
    }
    eprintln!("PROBE {report}");
    let field = |name: &str| report.split(' ').find_map(|f| f.strip_prefix(name)).unwrap_or_default().to_owned();
    // 0 to 3, and the probe's own handle on /proc/self/fd, the lowest free
    // descriptor: nothing inherited.
    let mut fds: Vec<i32> = field("fds=").split(',').map(|f| f.parse().unwrap()).collect();
    fds.sort_unstable();
    assert!(fds == [0, 1, 2, 3] || fds == [0, 1, 2, 3, 4], "{report}");
    assert_eq!(field("ppid=").parse::<i32>().unwrap(), unsafe { libc::getpid() });
    if field("main=") == "1" {
        assert_eq!(field("pdeathsig=").parse::<i32>().unwrap(), libc::SIGKILL);
    }
    assert_eq!(field("blocked=").parse::<i32>().unwrap(), 0, "no inherited signal mask");
    assert_eq!(field("env=").parse::<i32>().unwrap(), 0, "an empty environment");
}

#[test]
fn the_close_loop_fallback_leaves_only_the_allowlist() {
    // As above, with the child closing descriptors one by one, as it does
    // where the kernel or its seccomp profile refuses close_range; the
    // inheritable descriptor is placed high, near where the loop ends.
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit into storage owned here; dup2 onto a free descriptor
    // below the limit, closed below.
    let high = unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
        let target = (limit.rlim_cur.min(65_536) as libc::c_int) - 1;
        let source = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
        let high = libc::dup2(source, target);
        libc::close(source);
        high
    };
    assert!(high > 3);
    let started = Instant::now();
    let report = report_with(&this_test("probe_entry"), &[], launch::FORCE_CLOSE_LOOP);
    let elapsed = started.elapsed();
    // SAFETY: closing the descriptor opened above.
    unsafe { libc::close(high) };
    eprintln!("CLOSE-LOOP limit={} elapsed_ms={:.1} {report}", limit.rlim_cur, elapsed.as_secs_f64() * 1000.0);
    let field = |name: &str| report.split(' ').find_map(|f| f.strip_prefix(name)).unwrap_or_default().to_owned();
    let mut fds: Vec<i32> = field("fds=").split(',').map(|f| f.parse().unwrap()).collect();
    fds.sort_unstable();
    assert!(fds == [0, 1, 2, 3] || fds == [0, 1, 2, 3, 4], "{report}");
    assert_eq!(field("env=").parse::<i32>().unwrap(), 0);
}

/// A descriptor left open above a soft limit lowered since: the fallback
/// enumerates what is open, so it is closed whatever the limit. Ignored:
/// lowering the limit is process-wide, so it runs alone (`--exact`).
#[test]
#[ignore = "lowers this process's descriptor limit; run alone"]
fn the_enumerated_fallback_closes_descriptors_above_a_reduced_limit() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit into storage owned here; dup2 onto a free descriptor,
    // closed below; setrlimit lowers only the soft limit, restored below.
    let high = unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
        let target = (limit.rlim_cur.min(65_536) as libc::c_int) - 1;
        let source = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
        let high = libc::dup2(source, target);
        libc::close(source);
        assert!(high > 256, "a high descriptor");
        let lowered = libc::rlimit { rlim_cur: 64, rlim_max: limit.rlim_max };
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &lowered), 0);
        high
    };
    let started = Instant::now();
    let report = report_with(&this_test("probe_entry"), &[], launch::FORCE_CLOSE_LOOP);
    let elapsed = started.elapsed();
    // SAFETY: restoring the limit and closing the descriptor opened above.
    unsafe {
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
        libc::close(high);
    }
    eprintln!("CLOSE-ENUMERATED descriptor {high} above a soft limit of 64: elapsed_ms={:.1} {report}", elapsed.as_secs_f64() * 1000.0);
    let field = |name: &str| report.split(' ').find_map(|f| f.strip_prefix(name)).unwrap_or_default().to_owned();
    let mut fds: Vec<i32> = field("fds=").split(',').map(|f| f.parse().unwrap()).collect();
    fds.sort_unstable();
    assert!(fds == [0, 1, 2, 3] || fds == [0, 1, 2, 3, 4], "{report}");
    assert_eq!(field("env=").parse::<i32>().unwrap(), 0);
}

/// Runs the child's side in this process for `request`, as the child
/// receives it, and measures what it allocates at most: that peak must be
/// within [`Request::child_need`], every overlapping capacity included.
fn child_peak(request: &Request<'_>) -> (u64, u64, u8) {
    let encoded = request.encode();
    let need = request.child_need().total();
    let ((_, code), peak, _) = crate::allocations::measure(|| {
        let received = super::read_request(&mut std::io::Cursor::new(encoded.as_slice())).expect("a well-formed request");
        let answered = super::answer(&received);
        // The child frames its body in a response of its own beside it.
        let mut response = Vec::with_capacity(4 + answered.0.len());
        response.extend_from_slice(b"CCA1");
        response.extend_from_slice(&answered.0);
        drop(received);
        drop(response);
        answered
    });
    (peak, need, code)
}

#[test]
fn the_child_need_covers_maximal_decoding_and_overlapping_capacities() {
    let password = units("correct horse battery staple");
    let long = units(&"p".repeat(100_000));
    let new = units(&"n".repeat(50_000));
    let writer = writer_hash("correct horse battery staple");
    // Historical forms Node accepts: a long salt, and fields of mostly
    // skipped units whose encoded bound far exceeds what they decode to.
    let long_salt = {
        let cost = Cost::admit(16, 1, 1).unwrap();
        String::from(encode(cost, &[9u8; 150_000], &[1u8; 64]).as_str())
    };
    let skipped = format!("scrypt$16$1$1${}AAAA${}{}", "!".repeat(120_000), "?".repeat(120_000), "QUJD".repeat(16));
    // A 102,400-byte request body carries at most about 102,380 units in
    // one field, or about 34,126 in each of three.
    let body = units(&"p".repeat(102_380));
    let third = units(&"t".repeat(34_126));
    let long_key = {
        let cost = Cost::admit(16, 1, 1).unwrap();
        String::from(encode(cost, &[9u8; 16], &[1u8; 65_536]).as_str())
    };
    let cases: Vec<(&str, Request<'_>)> = vec![
        ("102,380-unit body password", Request::Verify { password: &body, encoded: &writer }),
        ("64 KiB historical key", Request::Verify { password: &password, encoded: &long_key }),
        ("body-maximal change with a 150 KB salt", Request::Change { current: &third, encoded: &long_salt, new: &third }),
        ("body-maximal change with a 64 KiB key", Request::Change { current: &third, encoded: &long_key, new: &third }),
        ("writer verification", Request::Verify { password: &password, encoded: &writer }),
        ("100k-unit password", Request::Verify { password: &long, encoded: &writer }),
        ("150 KB historical salt", Request::Verify { password: &password, encoded: &long_salt }),
        ("permissive skipped fields", Request::Verify { password: &password, encoded: &skipped }),
        ("derivation of a 100k-unit password", Request::Derive { password: &long }),
        ("change to a 50k-unit password", Request::Change { current: &password, encoded: &writer, new: &new }),
        ("change verifying a 150 KB salt", Request::Change { current: &long, encoded: &long_salt, new: &new }),
    ];
    for (label, request) in &cases {
        let (peak, need, code) = child_peak(request);
        eprintln!("CHILD-NEED {label}: peak {peak} need {need} (request {} bytes) code {code}", request.len());
        assert!(peak <= need, "{label}: the child allocated {peak} beyond its need {need}");
    }
    // Decoding allocates exactly what it emits.
    let super::super::credentials::Encoded::Usable { salt, key, .. } = super::super::credentials::decode(&skipped) else { panic!("usable") };
    assert_eq!((salt.capacity(), key.capacity()), (3, 48), "emitted bytes, not the encoded bound");
}

#[test]
fn historical_memory_heavy_derivation_stays_within_its_need() {
    let password = units("correct horse battery staple");
    let heavy = heavy_hash(65536, 7, 1, "correct horse battery staple");
    let (peak, need, code) = child_peak(&Request::Verify { password: &password, encoded: &heavy });
    eprintln!("CHILD-NEED historical N=65536 r=7: peak {peak} need {need} code {code}");
    assert!(peak <= need && code == 0);
}

#[test]
fn a_child_whose_launcher_is_not_its_parent_exits_before_executing() {
    let started = Instant::now();
    let mut child = launch::launch_with(&program(), launch::WRONG_PARENT).unwrap();
    child.close_request();
    let until = Instant::now() + Duration::from_secs(10);
    let reaped = loop {
        if let Some(reaped) = child.try_reap().unwrap() {
            break reaped;
        }
        assert!(Instant::now() < until, "reaped");
        std::thread::sleep(Duration::from_millis(1));
    };
    eprintln!("WRONG-PARENT exit={:?} elapsed_ms={:.1}", reaped.exit, started.elapsed().as_secs_f64() * 1000.0);
    assert_eq!(reaped.exit, Exit::Code(launch::EXIT_PARENT));
    let mut response = Vec::new();
    assert_eq!(child.read_some(&mut response, 16).unwrap(), launch::Received::End);
    assert!(response.is_empty(), "nothing was executed");
}

/// Runs `program` with `request` and returns its raw report, reaped.
fn report(program: &Program, request: &[u8]) -> String {
    report_with(program, request, 0)
}

/// [`report`] with launch `variant` flags.
fn report_with(program: &Program, request: &[u8], variant: u8) -> String {
    let mut child = launch::launch_with(program, variant).unwrap();
    let until = Instant::now() + Duration::from_secs(60);
    let mut written = 0;
    let mut report = Vec::new();
    loop {
        if written < request.len() {
            written += child.write_some(&request[written..]).unwrap();
        } else {
            child.close_request();
        }
        match child.read_some(&mut report, 4096).unwrap() {
            launch::Received::End => break,
            _ => {
                assert!(Instant::now() < until);
                child.wait_ready(Duration::from_millis(5));
            }
        }
    }
    while child.try_reap().unwrap().is_none() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    }
    String::from_utf8(report).unwrap()
}

/// A measuring child: computes the request as the computation child does,
/// then reports its own peak resident set (`VmHWM` of its executed image,
/// which `wait4`'s `ru_maxrss` cannot give: that also counts the resident
/// set inherited from the parent at `fork`).
#[test]
#[ignore = "the entry of measuring children"]
fn measure_entry() {
    if !(is_pipe(launch::REQUEST_FD) && is_pipe(launch::RESPONSE_FD)) {
        return;
    }
    let (mut input, mut output) = unsafe { (File::from_raw_fd(launch::REQUEST_FD), File::from_raw_fd(launch::RESPONSE_FD)) };
    let request = super::read_request(&mut input);
    let (_, code) = request.as_deref().map_or((Vec::new(), 0), |request| super::answer(request));
    drop(request);
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| status.lines().find(|l| l.starts_with(name)).and_then(|l| l.split_whitespace().nth(1)).unwrap_or("?").to_owned();
    let _ = output.write_all(format!("hwm={} rss={} code={code}", field("VmHWM:"), field("VmRSS:")).as_bytes());
    std::process::exit(0);
}

#[test]
fn custody_begins_before_exec_and_ends_only_at_reaping() {
    // An executable that cannot run: the child exists, in custody, and ends
    // before exec with its distinct status.
    let missing = Program::new(std::path::Path::new("/nonexistent/creatorcrate"), &[OsStr::new("x")]).unwrap();
    let mut child = launch::launch(&missing).unwrap();
    assert!(child.pid() > 0);
    let until = Instant::now() + Duration::from_secs(10);
    let reaped = loop {
        if let Some(reaped) = child.try_reap().unwrap() {
            break reaped;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(reaped.exit, Exit::Code(EXIT_EXEC));
    // Killed at once after creation, whatever it reached: identified and
    // reaped by its own identifier.
    for _ in 0..20 {
        let mut child = launch::launch(&program()).unwrap();
        child.kill();
        assert!(child.signaled());
        let until = Instant::now() + Duration::from_secs(10);
        let reaped = loop {
            if let Some(reaped) = child.try_reap().unwrap() {
                break reaped;
            }
            assert!(Instant::now() < until, "a killed child is reaped");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(matches!(reaped.exit, Exit::Signal(libc::SIGKILL) | Exit::Code(_)), "{reaped:?}");
    }
}

#[test]
fn interruption_kills_and_reaps_an_expensive_computation_promptly() {
    let password = units("correct horse battery staple");
    let encoded = heavy_hash(1024, 1, 4000, "correct horse battery staple");
    let mut job = Job::start(&program(), Request::Verify { password: &password, encoded: &encoded }.encode()).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(matches!(job.advance(), Step::Running));
    let started = Instant::now();
    job.interrupt();
    let settled = settle(job);
    let latency = started.elapsed();
    assert!(matches!(settled.result, Err(Failure::Interrupted)));
    assert_eq!(settled.reaped.unwrap().exit, Exit::Signal(libc::SIGKILL));
    eprintln!("MEASURE interrupt to reaping: {latency:?}");
    assert!(latency < Duration::from_secs(1));
}

#[test]
fn a_child_dies_with_its_launching_thread() {
    let password = units("correct horse battery staple");
    let encoded = heavy_hash(1024, 1, 8000, "correct horse battery staple");
    let request = Request::Verify { password: &password, encoded: &encoded }.encode();
    // The launching thread ends while its child computes; the job is
    // forgotten so nothing but the death signal can end the child.
    let pid = std::thread::spawn(move || {
        let job = Job::start(&program(), request).unwrap();
        let pid = job.pid();
        std::thread::sleep(Duration::from_millis(100));
        std::mem::forget(job);
        pid
    })
    .join()
    .unwrap();
    let started = Instant::now();
    let mut status = 0;
    loop {
        // SAFETY: reaping our own child by its identifier.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if result == pid {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "the child ended with its launching thread");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGKILL);
    eprintln!("MEASURE death signal to reaping after thread exit: {:?}", started.elapsed());
}

#[test]
fn large_inputs_pass_through_nonblocking_descriptors() {
    // 200 KB of request: more than a pipe holds, written as the child reads.
    let long: String = "p".repeat(100_000);
    let password = units(&long);
    let encoded = writer_hash(&long);
    let settled = verify(&password, &encoded);
    assert!(matches!(settled.result, Ok(Answer::Verified(Verified::Match))), "{settled:?}");
    // A malformed request is refused by the child with its own status.
    let settled = settle(Job::start(&program(), Zeroizing::new(b"CCA1\x09".to_vec())).unwrap());
    assert!(matches!(settled.result, Err(Failure::Protocol)));
    assert_eq!(settled.reaped.unwrap().exit, Exit::Code(2));
}

/// Measures complete child resource consumption, timing and the parent's
/// independence; prints the evidence for the numerical checkpoint.
#[test]
fn measurements() {
    let password = "correct horse battery staple";
    let pw = units(password);
    let long: String = "p".repeat(100_000);
    let long_units = units(&long);
    let writer = writer_hash(password);
    let cases: Vec<(&str, Vec<u16>, String)> = vec![
        ("writer verification", pw.clone(), writer.clone()),
        ("historical near 64 MiB (N=65536 r=7)", pw.clone(), heavy_hash(65536, 7, 1, password)),
        ("long password (100k units)", long_units.clone(), writer_hash(&long)),
        ("parallelization-heavy (N=1024 r=1 p=2000)", pw.clone(), heavy_hash(1024, 1, 2000, password)),
    ];
    let measuring = this_test("measure_entry");
    eprintln!("MEASURE minimal measuring child (no computation): {}", report(&measuring, &[]));
    for (label, units, encoded) in &cases {
        let request = Request::Verify { password: units, encoded };
        let need = request.child_need();
        eprintln!("MEASURE {label}: own peak {}", report(&measuring, &request.encode()));
        let settled = settle(Job::start(&program(), request.encode()).unwrap());
        assert!(matches!(settled.result, Ok(Answer::Verified(Verified::Match))), "{label}: {settled:?}");
        let rss = settled.reaped.unwrap().max_rss_kib;
        eprintln!(
            "MEASURE {label}: child need {} (kdf {}), request {} bytes; wait4 maxrss {} KiB (includes the parent resident set at fork); launch to reaping {:?}",
            need.total(),
            need.kdf_working,
            request.len(),
            rss,
            settled.elapsed
        );
    }
    let request = Request::Derive { password: &pw };
    eprintln!("MEASURE writer derivation: own peak {}", report(&measuring, &request.encode()));
    let new = units("an entirely new passphrase");
    let change = Request::Change { current: &pw, encoded: &writer, new: &new };
    eprintln!("MEASURE password change (verify then derive): need {}; own peak {}", change.child_need().total(), report(&measuring, &change.encode()));
    let settled = settle(Job::start(&program(), request.encode()).unwrap());
    eprintln!(
        "MEASURE writer derivation: child need {}; wait4 maxrss {} KiB; {:?}",
        request.child_need().total(),
        settled.reaped.unwrap().max_rss_kib,
        settled.elapsed
    );
    // A trivial child: the process allowance's floor (exec, runtime, pipes).
    let settled = settle(Job::start(&program(), Zeroizing::new(b"CCA1\x09".to_vec())).unwrap());
    eprintln!("MEASURE minimal child: wait4 maxrss {} KiB; launch to reaping {:?}", settled.reaped.unwrap().max_rss_kib, settled.elapsed);
    // Concurrent children and the parent's independent progress.
    let done = AtomicBool::new(false);
    let progress = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                progress.fetch_add(1, Ordering::SeqCst);
                std::thread::yield_now();
            }
        });
        let started = Instant::now();
        let jobs: Vec<Job> = (0..4)
            .map(|_| Job::start(&program(), Request::Verify { password: &pw, encoded: &writer }.encode()).unwrap())
            .collect();
        let before = progress.load(Ordering::SeqCst);
        for job in jobs {
            assert!(matches!(settle(job).result, Ok(Answer::Verified(Verified::Match))));
        }
        let after = progress.load(Ordering::SeqCst);
        done.store(true, Ordering::SeqCst);
        assert!(after > before);
        eprintln!("MEASURE four concurrent writer verifications: {:?}; parent iterations meanwhile {}", started.elapsed(), after - before);
    });
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let hwm = status.lines().find(|l| l.starts_with("VmHWM")).unwrap_or("VmHWM: ?");
    eprintln!("MEASURE parent test process {hwm}");
}

/// A `/proc/<pid>/status` field in KiB.
pub(crate) fn status_kib(pid: libc::pid_t, field: &str) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|l| l.starts_with(field))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Runs `request` in a child of [`program`] to settlement, sampling the
/// child's own peak resident set (`VmHWM`) from `/proc` once its command
/// line shows the executed image (the computation mode, or the test
/// entry), so nothing inherited at `fork` is counted. Returns the largest
/// sample in KiB (`None` if the child ended before one was taken).
fn sampled(request: Zeroizing<Vec<u8>>) -> (Option<u64>, super::Settled) {
    let mut job = Job::start(&program(), request).unwrap();
    let pid = job.pid();
    let mut peak: Option<u64> = None;
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let executed = std::fs::read(format!("/proc/{pid}/cmdline"))
            .is_ok_and(|line| line.split(|b| *b == 0).any(|arg| arg == COMPUTE_FLAG.as_bytes() || arg.ends_with(b"child_entry")));
        if executed && let Some(kib) = status_kib(pid, "VmHWM:") {
            peak = Some(peak.map_or(kib, |p| p.max(kib)));
        }
        match job.advance() {
            Step::Running => {
                assert!(Instant::now() < until, "settled within a minute");
                std::thread::sleep(Duration::from_micros(200));
            }
            Step::Settled(settled) => return (peak, settled),
        }
    }
}

/// The production worker's own footprint as a computation child: run with
/// `CREATORCRATE_AUTH_WORKER` naming the release worker. Prints, per case,
/// the computed child need, the sampled peak resident set of the executed
/// worker image and the launch-to-reaping time, three runs each.
#[test]
#[ignore = "measurement; run with CREATORCRATE_AUTH_WORKER"]
fn worker_footprint() {
    let worker = std::env::var_os("CREATORCRATE_AUTH_WORKER").is_some();
    let password = "correct horse battery staple";
    let pw = units(password);
    let long: String = "p".repeat(100_000);
    let long_units = units(&long);
    let writer = writer_hash(password);
    let long_writer = writer_hash(&long);
    let heavy = heavy_hash(65536, 7, 1, password);
    let wide = heavy_hash(1024, 1, 2000, password);
    let new = units("an entirely new passphrase");
    let requests: Vec<(&str, Request<'_>)> = vec![
        ("writer verification", Request::Verify { password: &pw, encoded: &writer }),
        ("writer derivation", Request::Derive { password: &pw }),
        ("password change", Request::Change { current: &pw, encoded: &writer, new: &new }),
        ("N=65536 r=7", Request::Verify { password: &pw, encoded: &heavy }),
        ("100k units", Request::Verify { password: &long_units, encoded: &long_writer }),
        ("N=1024 r=1 p=2000", Request::Verify { password: &pw, encoded: &wide }),
    ];
    for (label, request) in &requests {
        for run in 1..=3 {
            let (peak, settled) = sampled(request.encode());
            assert!(settled.result.is_ok(), "{label}: {settled:?}");
            eprintln!(
                "FOOTPRINT worker={worker} case={label} run={run} need={} request={} vmhwm_kib={} elapsed_ms={:.1}",
                request.child_need().total(),
                request.len(),
                peak.map_or_else(|| "-".to_owned(), |k| k.to_string()),
                settled.elapsed.as_secs_f64() * 1000.0
            );
        }
    }
    // A request the child refuses at once: the image's floor.
    for run in 1..=3 {
        let (peak, settled) = sampled(Zeroizing::new(b"CCA1\x09".to_vec()));
        eprintln!(
            "FOOTPRINT worker={worker} case=refused run={run} vmhwm_kib={} exit={:?} elapsed_ms={:.1}",
            peak.map_or_else(|| "-".to_owned(), |k| k.to_string()),
            settled.reaped.map(|r| r.exit),
            settled.elapsed.as_secs_f64() * 1000.0
        );
    }
}
