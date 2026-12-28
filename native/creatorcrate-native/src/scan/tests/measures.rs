//! What a scan of a large project costs. Measurements rather than checks, so
//! they are run on request, from an optimized build and one at a time:
//! `--ignored --exact scan::tests::measures::<name> --nocapture`.

use std::time::Instant;

use super::*;

const FILES: usize = 50_000;

fn path(n: usize) -> String {
    let category = ["final", "wip", "krz", "wm", "Reference Material"][n % 5];
    format!("{category}/Series {:03}/Chapter {:02}/Page {n:06} - sketch & notes.png", n / 1000, n / 100 % 10)
}

fn large() -> Fixture {
    let fx = Fixture::with(Limits::production());
    for (id, slug) in [(1, "final"), (2, "wip"), (3, "krz"), (4, "wm")] {
        fx.category(id, slug, true);
    }
    for n in 0..FILES {
        let path = path(n);
        fx.file(&if n % 50 == 0 { path.replace(".png", ".gif") } else { path }, if n % 50 == 0 { animation_tests::gif(1 + n % 3) } else { vec![0; n % 7] });
    }
    fx
}

fn ms(time: Duration) -> f64 {
    (time.as_secs_f64() * 1e5).round() / 100.0
}

/// How long unrelated reads and writes of the database took while `run` ran.
fn beside<T>(fx: &Fixture, run: impl FnOnce() -> T) -> (T, [f64; 4]) {
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let timed = |sql: &'static str| {
            let (path, stop) = (&fx.db.path, &stop);
            scope.spawn(move || {
                let conn = Connection::open(path).unwrap();
                conn.busy_timeout(Duration::from_secs(20)).unwrap();
                let mut times = Vec::new();
                while !stop.load(Ordering::Acquire) {
                    let began = Instant::now();
                    conn.execute_batch(sql).unwrap();
                    times.push(began.elapsed());
                    std::thread::sleep(Duration::from_millis(1));
                }
                times.sort();
                (ms(times[times.len() / 2]), ms(*times.last().unwrap()))
            })
        };
        let reads = timed("SELECT count(*) FROM projects; SELECT max(id) FROM tags;");
        let writes = timed("INSERT OR REPLACE INTO app_meta (key, value) VALUES ('test.beside', random());");
        std::thread::sleep(Duration::from_millis(20));
        let done = run();
        stop.store(true, Ordering::Release);
        let (reads, writes) = (reads.join().unwrap(), writes.join().unwrap());
        (done, [reads.0, reads.1, writes.0, writes.1])
    })
}

/// M1 and M2: what a scan of 50,000 files reserves and uses, how long its one
/// transaction holds the writer when every file is new, unchanged and
/// missing, and what others wait meanwhile.
#[test]
#[ignore = "a measurement"]
fn a_large_project_is_scanned_in_bounded_memory_and_one_short_transaction() {
    let fx = large();
    println!("fixture: {FILES} files, database and files in {}", std::env::temp_dir().display());
    let measure = |what: &str, expected: (u64, u64, u64, u64)| {
        let held = Arc::new(std::sync::Mutex::new((0usize, 0usize, 0usize, 0usize, 0u64)));
        let peak = Arc::clone(&held);
        let ledger = Arc::clone(fx.engine.resources());
        let phases = Arc::new(std::sync::Mutex::new(Vec::<(Phase, Instant)>::new()));
        let seen = Arc::clone(&phases);
        let began = Instant::now();
        crate::persistence::scan::timed::clear();
        let (told, [read, read_most, write, write_most]) = beside(&fx, || {
            fx.scan_with(Some(Box::new(move |phase, working| {
                let mut seen = seen.lock().unwrap();
                if seen.last().is_none_or(|(last, _)| *last != phase) {
                    seen.push((phase, Instant::now()));
                }
                let used = working.set.used_bytes() + working.examined.used_bytes();
                let mut peak = peak.lock().unwrap();
                if used >= peak.0 {
                    *peak = (used, working.set.len(), working.examined.len(), working.budget.chunks(), ledger.in_use(Resource::Structures).bytes);
                }
            })))
        });
        let whole = began.elapsed();
        assert_eq!(counts(&told), expected, "{what}: {told}");
        let (used, entries, examined, chunks, reserved) = *held.lock().unwrap();
        let (transaction, writing) = crate::persistence::scan::timed::last();
        println!(
            "{what}: scan {} ms, reconciliation in BEGIN IMMEDIATE {} ms; before it {chunks} chunks of 1 MiB = {reserved} bytes reserved, {used} used by {entries} entries and {examined} examined; with the transaction {} chunks; beside it reads median {read} ms, longest {read_most} ms, writes median {write} ms, longest {write_most} ms",
            ms(whole), ms(transaction), chunks + (writing * 9 / 4).div_ceil(CHUNK_BYTES)
        );
        let phases = phases.lock().unwrap();
        let spans: Vec<String> = phases.windows(2).map(|pair| format!("{:?} {} ms", pair[0].0, ms(pair[1].1 - pair[0].1))).collect();
        println!("  phases: {}", spans.join(", "));
        fx.idle();
    };
    let files = FILES as u64;
    measure("all new", (files, 0, 0, files));
    measure("unchanged", (0, 0, 0, files));
    for entry in std::fs::read_dir(fx.root()).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            std::fs::rename(entry.path(), fx.roots.path.join(entry.file_name())).unwrap();
        }
    }
    measure("all missing", (0, 0, files, files));
    for category in ["final", "wip", "krz", "wm", "Reference Material"] {
        std::fs::rename(fx.roots.path.join(category), fx.root().join(category)).unwrap();
    }
    measure("all back", (0, files, 0, files));
}

/// M1: the same project where the session has less to give than it needs.
#[test]
#[ignore = "a measurement"]
fn a_large_project_that_does_not_fit_changes_nothing() {
    let fx = large();
    fx.scan();
    std::fs::remove_dir_all(fx.root().join("final")).unwrap();
    let ledger = Arc::clone(fx.engine.resources());
    let total = ledger.capacities().get(Resource::Structures);
    let ordinary = total.total.bytes - total.protected.bytes;
    let taken = ledger.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, ordinary - 3 * CHUNK_BYTES as u64))]).unwrap();
    let told = fx.scan();
    assert_eq!(told["code"], SCAN_CAPACITY_EXCEEDED);
    let left = ledger.in_use(Resource::Structures).bytes - (ordinary - 3 * CHUNK_BYTES as u64);
    drop(taken);
    let missing = fx.paths(false).len();
    println!("with 3 MiB left of {ordinary} bytes: {told}; {missing} files marked missing, {left} bytes still reserved");
    assert_eq!((missing, left), (0, 0));
    fx.idle();
}

/// M3: how soon a stop ends a scan at any moment of it, and how soon other
/// work runs while as many scans as may are held by their storage.
#[test]
#[ignore = "a measurement"]
fn a_stop_is_prompt_and_held_scans_leave_a_worker() {
    let fx = large();
    let mut stops = Vec::new();
    for after in [0, 5, 20, 50, 100, 200, 300, 400, 500, 700] {
        let reached = Arc::new(std::sync::Mutex::new(None));
        let last = Arc::clone(&reached);
        let id = fx.submit(asked(PROJECT), Some(Box::new(move |phase, _| *last.lock().unwrap() = Some(phase))));
        std::thread::sleep(Duration::from_millis(after));
        let began = Instant::now();
        fx.engine.cancel(id).unwrap();
        let settled = terminal(&fx.engine, id);
        let done = settled.state == JobState::Succeeded;
        stops.push((after, ms(began.elapsed()), format!("{:?}", *reached.lock().unwrap()), settled.state));
        if done {
            break;
        }
    }
    println!("stop asked after (ms), settled within (ms), phase, state: {stops:?}");
    fx.idle();

    let mut held = Vec::new();
    for project in 51..54 {
        fx.project(project, "held");
        let (before, reports, release) = held_scan();
        let id = fx.submit(asked(project), Some(before));
        reports.recv_timeout(LONG).unwrap();
        held.push((id, release));
    }
    let mut times: Vec<Duration> = (0..200)
        .map(|_| {
            fx.submissions.set(fx.submissions.get() + 1);
            let (ran, runs) = mpsc::channel();
            let began = Instant::now();
            fx.engine.submit(fx.submissions.get(), "other", Work::Test(Box::new(move |_| ran.send(()).map_err(|e| e.to_string())))).unwrap();
            runs.recv_timeout(LONG).unwrap();
            began.elapsed()
        })
        .collect();
    times.sort();
    println!("other work beside 3 held scans of {} workers: median {} ms, longest {} ms", Limits::production().execution_threads, ms(times[100]), ms(times[199]));
    assert!(!fx.engine.exclude_alone(u64::MAX), "a Restore does not replace the database beside a running scan");
    let began = Instant::now();
    let retired = fx.engine.join_until(Instant::now() + Duration::from_millis(1500), true);
    println!("retirement with 3 held scans: settled {}, told after {} ms", retired.settled(), ms(began.elapsed()));
    assert!(!retired.settled());
    held.iter().for_each(|(_, release)| release.send(()).unwrap());
    held.iter().for_each(|(id, _)| assert_eq!(terminal(&fx.engine, *id).state, JobState::Cancelled));
}
