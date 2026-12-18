//! The session's transport (D3-DEC11 to DEC13, DEC17): one physical reader
//! (the session's own thread), fixed communication builders and one
//! physical writer, so reading a request, building a reply and writing it
//! never wait for one another.
//!
//! **Fixed roles.** Two ordinary builders, one protected bulk builder, one
//! protected control builder and one writer: five threads of 1 MiB stack
//! each ([`STACK_BYTES`]), started with the session and ended with it. No
//! thread is started per request, and none of them executes jobs, holds a
//! database connection or reserves execution capacity: building a reply
//! takes only the engine's or read service's own short locks.
//!
//! **Exchanges.** An accepted request is one exchange, holding its request
//! frame and then its reply frame, until the reply is completely written;
//! it is released in the same critical section as the write of the reply's
//! final byte, so a peer reusing it on receipt always finds it free. Their
//! number is fixed by class: 8 ordinary, 8 protected bulk, 8
//! protected control and 1 retirement ([`EXCHANGES`]), so the frame storage
//! a session can hold is fixed too. A frame's declared length is checked
//! against the frame limit before its payload is read or allocated; until
//! its class is known it is the reader's one unclassified frame.
//!
//! **Compatibility sessions** (no `correlated` capability) keep the
//! original contract exactly: the reader reads the next request only once
//! the previous reply has been written, as the original serial loop did, so
//! requests are built one at a time and answered in arrival order.
//!
//! **Correlated sessions** answer each exchange by its `id` as soon as its
//! reply is ready, so independent replies complete out of order. Exchange
//! ids increase strictly; a duplicate or stale id is refused without
//! answering any exchange. Requests that must stay in causal order keep it
//! ([`Key`]): submissions in arrival order, the transitions of one job
//! (gate progression, cancellation, registration reports, legacy reports,
//! release) in arrival order, and the query and release of one read in
//! arrival order; nothing else is ordered, so unrelated work is never
//! serialized behind it. Protected requests ([`super::owners`]) are built by
//! the protected builders and written before ordinary replies; bulk replies
//! never occupy the control builder. The writer serves protected replies
//! first but serves a waiting lower class after [`FAIRNESS`] consecutive
//! higher ones, and always completes a partially written frame first.
//!
//! **Overload.** Only new work meets it: in a correlated session a request
//! beyond the 8 ordinary exchanges is refused (`exchange_capacity`) from
//! the session's one shared reply frame; protected requests beyond their
//! exchanges, a second retirement exchange, or a refusal while the previous
//! one is still unwritten mean a peer that does not keep the contract, and
//! end the session with a terminal error, so no peer can make the worker
//! build unbounded refusals. The shared frame stays held from its
//! construction until it is completely written, also while the writer
//! holds it and after writing ended with it partially written.
//!
//! **Retirement.** In a correlated session `engine_shutdown` is handled by
//! the reader itself, from the dedicated retirement exchange, as soon as it
//! is read: the admission fence and the deadline are established before
//! the next request is read, whatever the builders are doing. However else
//! the session ends (end of input, failed input or output, a fatal framing
//! or contract failure), and in a compatibility session too, its end
//! fences admission and begins the engine's retirement at once, within the
//! deadline already in force or one budget from then ([`fence`]), before
//! anything waits; there is one deadline, never a second budget. From then
//! on the reader and writer wait no later than the deadline. Once nothing
//! more can be delivered (output failed or ended, or the deadline passed)
//! no received request is started; one already being built finishes. The
//! remaining replies are written until that deadline at the latest, and
//! whatever could not be written, or was never started, is reported, never
//! assumed delivered. A written reply proves nothing about its consumption.
//! Diagnostics are advisory. In the worker their destination is
//! non-blocking for the whole invocation (`wire::Diagnostics`), so no
//! diagnostic write waits for the reader of stderr; what it cannot take is
//! dropped. Independently of that, none comes between a failure and its
//! publication: the writer writes none and publishes its output failure and
//! wakes every waiter at once, the communication threads write none once
//! nothing more can be delivered (they count them), and the session reports
//! how its communication ended only after every communication thread has
//! ended.

#[cfg(all(test, target_os = "linux"))]
mod tests;

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Instant;

use super::encode::{Backing, FRAME_BYTES};
use super::owners::Owners;
use super::wire::{Input, Output, Step, Wake};
use super::{Failure, Granted, HEADER_BYTES, Identity, Jobs, MAX_MESSAGE_BYTES};

pub const ORDINARY: usize = 8;
pub const BULK: usize = 8;
pub const CONTROL: usize = 8;
pub const RETIREMENT: usize = 1;
pub const EXCHANGES: usize = ORDINARY + BULK + CONTROL + RETIREMENT;
const _: () = assert!(EXCHANGES == 25);
/// Ordinary builders; one protected bulk and one protected control builder.
pub const ORDINARY_BUILDERS: usize = 2;
/// The stack of each communication thread (D3-DEC17).
pub const STACK_BYTES: usize = 1024 * 1024;
/// Communication threads beyond the session's own reader thread.
pub const THREADS: usize = ORDINARY_BUILDERS + 2 + 1;
const _: () = assert!(THREADS == 5);
/// Consecutive replies of a higher class after which a waiting lower class
/// is served once.
pub const FAIRNESS: u32 = 4;

/// The approved explicit frame backing (D3-DEC13): request and reply frame
/// per exchange of a class, and the shared unclassified ingress frame and
/// shared reply frame (handshake, refusals, the terminal error).
pub const ORDINARY_BACKING: usize = 2 * ORDINARY * FRAME_BYTES;
pub const PROTECTED_BACKING: usize = 2 * (BULK + CONTROL + RETIREMENT) * FRAME_BYTES;
pub const SHARED_BACKING: usize = 2 * FRAME_BYTES;
const _: () = assert!(ORDINARY_BACKING == 1_048_640);
const _: () = assert!(PROTECTED_BACKING == 2_228_360);
const _: () = assert!(SHARED_BACKING == 131_080);

/// The approved charged allocation allowance of one ordinary compatibility
/// decoding workspace (D3-DEC20), one per ordinary builder: the bytes the
/// builder's decoding and dispatch of one ordinary request requests, each
/// live allocation charged `crate::specification::ALLOCATION_OVERHEAD`
/// more, and every allocation it holds at once counted. An accounting
/// contract verified by measurement, specific to these two workspaces: not
/// a pool other work may draw on, and not enforced at runtime.
pub const ORDINARY_DECODING_BYTES: u64 = 10 * 1024 * 1024;
pub const ORDINARY_DECODING: u64 = ORDINARY_BUILDERS as u64 * ORDINARY_DECODING_BYTES;
const _: () = assert!(ORDINARY_DECODING_BYTES == 10_485_760);
const _: () = assert!(ORDINARY_DECODING == 20_971_520);

/// The rest of the additional ordinary memory, beside its two decoding
/// workspaces (D3-2 K1; unchanged by D3-DEC19 and DEC20).
pub const ORDINARY_OTHER: u64 = 5_014_528;

/// The approved provisional native communication allowance of one
/// connected session (D3-2-ALLOW as revised by D3-DEC20; RS-01 qualifies
/// it): additional ordinary, protected and shared memory, the
/// communication threads' stacks and the explicit frame backing. The
/// protected memory includes the authentication communication allowance
/// (NAA-WP5-B-ALLOC-01, 15,392 bytes: `super::authentication::ALLOWANCE`).
pub const ORDINARY_MEMORY: u64 = ORDINARY_DECODING + ORDINARY_OTHER;
pub const PROTECTED_MEMORY: u64 = 3_083_680;
pub const SHARED_MEMORY: u64 = 409_600;
pub const COMMUNICATION_BYTES: u64 = ORDINARY_MEMORY
    + PROTECTED_MEMORY
    + SHARED_MEMORY
    + (THREADS * STACK_BYTES) as u64
    + (ORDINARY_BACKING + PROTECTED_BACKING + SHARED_BACKING) as u64;
const _: () = assert!(ORDINARY_MEMORY == 25_986_048);
const _: () = assert!((THREADS * STACK_BYTES) as u64 == 5_242_880);
const _: () = assert!((ORDINARY_BACKING + PROTECTED_BACKING + SHARED_BACKING) as u64 == 3_408_080);
const _: () = assert!(COMMUNICATION_BYTES == 38_130_288);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Ordinary,
    Bulk,
    Control,
    Retirement,
}

impl Class {
    fn range(self) -> std::ops::Range<usize> {
        match self {
            Class::Ordinary => 0..ORDINARY,
            Class::Bulk => ORDINARY..ORDINARY + BULK,
            Class::Control => ORDINARY + BULK..ORDINARY + BULK + CONTROL,
            Class::Retirement => ORDINARY + BULK + CONTROL..EXCHANGES,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// What a request must stay ordered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    None,
    Submission,
    Job(u64),
    Read(u64),
    /// The pages, query, resolution and release of one authentication request.
    Authentication(u64),
    /// Every request of a compatibility session.
    Sequential,
}

/// How the reader routes one request.
pub struct Head {
    pub class: Class,
    pub key: Key,
    /// The exchange id of a correlated request, when it has a valid one.
    pub id: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Free,
    Queued,
    Building,
    Ready,
    Writing,
}

struct Exchange {
    stage: Stage,
    key: Key,
    id: Option<u64>,
    arrival: u64,
    request: Vec<u8>,
    reply: Backing,
}

// An exchange record's provisional allowance (D3-2 K1): 128 bytes.
const _: () = assert!(size_of::<Exchange>() <= 128);

/// Releases a request frame's storage cleared: a frame may carry sensitive
/// authentication input (ALLOC-R3), which exists only on Linux.
#[cfg(target_os = "linux")]
fn discard(mut request: Vec<u8>) {
    zeroize::Zeroize::zeroize(&mut request);
}

#[cfg(not(target_os = "linux"))]
fn discard(request: Vec<u8>) {
    drop(request);
}

#[cfg(target_os = "linux")]
impl Drop for Exchange {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.request);
    }
}

/// What the session's observers may verify about its frame storage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Occupancy {
    /// The most exchanges of each class held at once.
    pub peak: [usize; 4],
    /// The largest reply frame storage taken.
    pub largest_reply: usize,
    /// The largest request frame stored.
    pub largest_request: usize,
    pub frames_written: u64,
    pub refused: u64,
}

struct State {
    exchanges: [Exchange; EXCHANGES],
    held: [usize; 4],
    arrivals: u64,
    /// Frames queued for writing so far (handshake, refusals, replies).
    queued: u64,
    /// Replies ready to write, per class, in completion order.
    ready: [VecDeque<usize>; 4],
    /// The shared reply frame: the handshake reply or a refusal.
    shared: Option<Vec<u8>>,
    /// The shared reply frame is with the writer: being written, or left
    /// unwritten when writing ended. It stays owned until written, so no
    /// second shared frame exists beside it.
    shared_writing: bool,
    /// Received requests never built: the session's output had ended or its
    /// deadline had passed before a builder could start them.
    abandoned: usize,
    /// The terminal error, written after every other reply.
    terminal: Option<Failure>,
    /// The highest exchange id accepted (correlated sessions).
    highest: Option<u64>,
    passed: [u32; 4],
    /// No more requests will arrive.
    input_closed: bool,
    builders: usize,
    /// The writer is to end once everything is written, or at `deadline`.
    draining: bool,
    deadline: Option<Instant>,
    writer_done: bool,
    output_failed: bool,
    /// Why output failed, reported by the session once its communication
    /// threads have ended: the writer itself writes no diagnostic, which
    /// could block it before its failure is published or keep it from
    /// ending.
    output_error: Option<io::Error>,
    /// Diagnostics of requests rejected once nothing more could be
    /// delivered: counted, not written, so no communication thread starts
    /// a diagnostic write that could keep it from ending.
    unreported: usize,
    /// Bytes of a frame left partially written when the writer ended.
    partial: usize,
    granted: Option<Granted>,
    correlated: bool,
    occupancy: Occupancy,
}

impl State {
    fn new() -> State {
        State {
            exchanges: std::array::from_fn(|_| Exchange {
                stage: Stage::Free,
                key: Key::None,
                id: None,
                arrival: 0,
                request: Vec::new(),
                reply: Backing::default(),
            }),
            held: [0; 4],
            arrivals: 0,
            queued: 0,
            ready: Default::default(),
            shared: None,
            shared_writing: false,
            abandoned: 0,
            terminal: None,
            highest: None,
            passed: [0; 4],
            input_closed: false,
            builders: 0,
            draining: false,
            deadline: None,
            writer_done: false,
            output_failed: false,
            output_error: None,
            unreported: 0,
            partial: 0,
            granted: None,
            correlated: false,
            occupancy: Occupancy::default(),
        }
    }

    /// Nothing more can be delivered: output failed, the writer ended, or
    /// the session's deadline passed. Received requests not yet started are
    /// then never started.
    fn halted(&self) -> bool {
        self.writer_done || self.output_failed || self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// Releases the received requests of `class` that no builder started:
    /// their request frames and exchanges. Not one of them was decoded, so
    /// nothing was admitted, cancelled or refused for them; no reply is
    /// owed or written.
    fn abandon(&mut self, class: Class) {
        for index in class.range() {
            let exchange = &mut self.exchanges[index];
            if exchange.stage == Stage::Queued {
                exchange.stage = Stage::Free;
                exchange.key = Key::None;
                exchange.id = None;
                discard(std::mem::take(&mut exchange.request));
                self.held[class.index()] -= 1;
                // Its reply was counted as a frame to come.
                self.queued -= 1;
                self.abandoned += 1;
            }
        }
    }
}

struct Shared<'d, D: Write + Send> {
    state: Mutex<State>,
    /// Builders wait here for requests.
    work: Condvar,
    /// The writer waits here for replies.
    writable: Condvar,
    /// The reader and the session's end wait here for room and progress.
    progress: Condvar,
    reader_wake: Wake,
    writer_wake: Wake,
    diagnostics: Mutex<&'d mut D>,
}

impl<D: Write + Send> Shared<'_, D> {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, identity: &Identity, args: std::fmt::Arguments<'_>) {
        let mut diagnostics = self.diagnostics.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(diagnostics, "{}: {args}", identity.name);
    }

    /// A communication thread's diagnostic: written while the session can
    /// still deliver, only counted once it cannot ([`State::halted`]), so a
    /// session that can deliver nothing more spends nothing on diagnostics.
    /// The write itself never waits for the destination: in the worker it is
    /// non-blocking (`wire::Diagnostics`).
    fn note_unless_halted(&self, identity: &Identity, args: std::fmt::Arguments<'_>) {
        {
            let mut state = self.lock();
            if state.halted() {
                state.unreported += 1;
                return;
            }
        }
        self.note(identity, args);
    }

    fn wait<'g>(&self, condvar: &Condvar, guard: MutexGuard<'g, State>) -> MutexGuard<'g, State> {
        condvar.wait(guard).unwrap_or_else(PoisonError::into_inner)
    }
}

/// The session as its builders see it.
pub struct Session<'s, 'j> {
    pub jobs: Option<&'s Jobs<'j>>,
    pub identity: &'s Identity,
    /// Present in a correlated session with a job engine.
    pub owners: Option<&'s Owners>,
    /// The session's authentication communication: present with `owners`.
    #[cfg(target_os = "linux")]
    pub authentication: Option<&'s Channel>,
    pub granted: Granted,
}

#[cfg(target_os = "linux")]
pub type Channel = super::authentication::Channel;
/// Off Linux there is no authentication communication.
#[cfg(not(target_os = "linux"))]
pub type Channel = ();

impl Session<'_, '_> {
    /// The job side, when the session was granted it.
    pub fn granted_jobs(&self) -> Option<&Jobs<'_>> {
        self.jobs.filter(|_| self.granted.jobs)
    }
}

/// How the session's input ended.
enum Ended {
    Input,
    Fatal(Failure),
    InputFailed(io::Error),
    OutputFailed,
    /// The retirement deadline passed with input still open.
    Deadline,
}

/// Runs one session over `input` and `output`; returns its exit status.
pub fn run<D: Write + Send>(
    input: &mut (impl Input + ?Sized),
    output: &mut (impl Output + ?Sized),
    diagnostics: &mut D,
    identity: &Identity,
    jobs: Option<&Jobs>,
    observe: Option<&mut Occupancy>,
) -> u8 {
    // The retained-result invariant (`owners`): an engine that could hold
    // more results than the session has retained-result owners is refused
    // before any request is read, so no work it could not deliver is ever
    // accepted.
    if let Some(jobs) = jobs
        && jobs.engine.result_slot_limit() > super::owners::RETAINED_RESULTS
    {
        let _ = writeln!(
            diagnostics,
            "{}: the job engine holds up to {} owned results, more than the session's {} retained-result owners; the session accepts nothing",
            identity.name,
            jobs.engine.result_slot_limit(),
            super::owners::RETAINED_RESULTS
        );
        return 1;
    }
    let wakes = Wake::new(input.waits()).and_then(|reader| Ok((reader, Wake::new(output.waits())?)));
    let (reader_wake, writer_wake) = match wakes {
        Ok(wakes) => wakes,
        Err(e) => {
            let _ = writeln!(diagnostics, "{}: cannot prepare the session's transport: {e}", identity.name);
            return 1;
        }
    };
    let shared = Shared {
        state: Mutex::new(State::new()),
        work: Condvar::new(),
        writable: Condvar::new(),
        progress: Condvar::new(),
        reader_wake,
        writer_wake,
        diagnostics: Mutex::new(diagnostics),
    };
    let owners = jobs.map(|jobs| Owners::new(jobs.engine.session()));
    // Allocates nothing until its first request (`authentication::Channel`).
    let channel: Option<Channel> = jobs.and(Some(Channel::default()));
    let code = thread::scope(|scope| {
        let shared = &shared;
        let writing = thread::Builder::new()
            .name("creatorcrate-comm-writer".into())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, move || writer(shared, output));
        if let Err(e) = writing {
            end(shared, jobs, true);
            shared.note(identity, format_args!("cannot start the session's writer thread: {e}"));
            return 1;
        }
        let roles = [
            ("creatorcrate-comm-ordinary-1", Class::Ordinary),
            ("creatorcrate-comm-ordinary-2", Class::Ordinary),
            ("creatorcrate-comm-bulk", Class::Bulk),
            ("creatorcrate-comm-control", Class::Control),
        ];
        const _: () = assert!(1 + 4 == THREADS);
        for (name, class) in roles {
            let owners = owners.as_ref();
            let channel = channel.as_ref();
            shared.lock().builders += 1;
            let spawned = thread::Builder::new()
                .name(name.into())
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, move || builder(shared, class, identity, jobs, owners, channel));
            if let Err(e) = spawned {
                shared.lock().builders -= 1;
                let report = end(shared, jobs, false);
                shared.note(identity, format_args!("cannot start the session's {name} thread: {e}"));
                report.note(shared, identity);
                return 1;
            }
        }
        let ended = reader(&shared, input, identity, jobs, owners.as_ref(), channel.as_ref());
        // Before anything else, even a diagnostic: retirement never depends
        // on one being written.
        fence(&shared, jobs);
        let (code, reason) = match ended {
            Ended::Input => (0, Some("input ended; exiting".to_owned())),
            Ended::Deadline => (0, Some("retirement deadline reached with input open; exiting".to_owned())),
            Ended::InputFailed(e) => (1, Some(format!("input failed: {e}"))),
            Ended::OutputFailed => (1, None),
            Ended::Fatal(failure) => {
                let reason = format!("protocol session failed: {}: {}", failure.code, failure.message);
                shared.lock().terminal = Some(failure);
                (1, Some(reason))
            }
        };
        // Every communication thread ends before the session writes a
        // diagnostic, so none of them waits for one.
        let report = end(&shared, jobs, false);
        if let Some(reason) = reason {
            shared.note(identity, format_args!("{reason}"));
        }
        report.note(&shared, identity);
        if report.written() { code } else { code.max(1) }
    });
    // Every communication thread has ended: what the session's
    // authentication requests still hold is released or surrendered.
    #[cfg(target_os = "linux")]
    if let Some(channel) = &channel {
        channel.close(jobs.and_then(|jobs| jobs.engine.authentication()).as_ref());
    }
    if let Some(observe) = observe {
        *observe = shared.lock().occupancy;
    }
    code
}

/// The session has ended, for whatever reason: when it owns the engine's
/// retirement ([`Jobs::retires`]), fences admission and begins the engine's
/// retirement at once, within the deadline already in force or one budget
/// from now, never a second budget; the session's remaining waits end at
/// that same deadline. Native execution and database settlement then
/// proceed while the remaining replies are built and written. Retirement
/// never depends on a shutdown exchange having been received or answered.
fn fence<D: Write + Send>(shared: &Shared<'_, D>, jobs: Option<&Jobs>) {
    let Some(jobs) = jobs.filter(|jobs| jobs.retires) else {
        return;
    };
    let budgeted = jobs
        .engine
        .retirement_deadline()
        .unwrap_or_else(|| Instant::now() + crate::jobs::RETIREMENT_BUDGET);
    jobs.engine.retire_by(budgeted);
    // An earlier deadline already in force is kept by the engine.
    let deadline = jobs.engine.retirement_deadline().unwrap_or(budgeted);
    let mut state = shared.lock();
    state.deadline = Some(state.deadline.map_or(deadline, |current| current.min(deadline)));
    drop(state);
    shared.work.notify_all();
    shared.writable.notify_all();
    shared.reader_wake.nudge();
    shared.writer_wake.nudge();
}

/// How the session's communication ended, reported once every
/// communication thread has ended ([`Report::note`]).
struct Report {
    /// The session ran without its writer: nothing was written.
    alone: bool,
    failed: bool,
    error: Option<io::Error>,
    unwritten: usize,
    partial: usize,
    abandoned: usize,
    unreported: usize,
}

impl Report {
    /// Whether every reply owed was completely written.
    fn written(&self) -> bool {
        !self.alone && !self.failed && self.unwritten == 0 && self.partial == 0 && self.abandoned == 0
    }

    /// Writes the session's end-of-communication diagnostics, on the
    /// session's own thread once its communication threads have ended.
    fn note<D: Write + Send>(&self, shared: &Shared<'_, D>, identity: &Identity) {
        if let Some(e) = &self.error {
            shared.note(identity, format_args!("output failed: {e}"));
        }
        if self.unwritten > 0 || self.partial > 0 {
            let why = if self.failed { "after the output failed" } else { "at the retirement deadline" };
            shared.note(
                identity,
                format_args!(
                    "output abandoned {why}: {} reply frame(s) unwritten, {} byte(s) of a partially written frame",
                    self.unwritten, self.partial
                ),
            );
        }
        if self.abandoned > 0 {
            shared.note(
                identity,
                format_args!(
                    "{} received request(s) never started: nothing more could be delivered; none of them was decoded, admitted or cancelled",
                    self.abandoned
                ),
            );
        }
        if self.unreported > 0 {
            shared.note(
                identity,
                format_args!(
                    "{} request(s) rejected after nothing more could be delivered; their diagnostics were not written",
                    self.unreported
                ),
            );
        }
    }
}

/// Ends the session's communication: lets the builders finish the
/// requests already received, starting none once nothing more can be
/// delivered ([`State::halted`]), then has the writer write every reply
/// until the retirement deadline at the latest, and reports how it ended.
/// Writes no diagnostic itself.
fn end<D: Write + Send>(shared: &Shared<'_, D>, jobs: Option<&Jobs>, alone: bool) -> Report {
    fence(shared, jobs);
    let mut state = shared.lock();
    state.input_closed = true;
    shared.work.notify_all();
    // Bounded by in-memory work only: a build never waits for the database,
    // output, credit or another lock's holder beyond its short sections.
    while state.builders > 0 {
        state = shared.wait(&shared.progress, state);
    }
    drop(state);
    // The replies still to write are bounded by the retirement's deadline:
    // the one the session's end began ([`fence`]) or the client's
    // (`engine_shutdown`); for a session that owns no retirement, one
    // provisional budget from now.
    let deadline = jobs
        .and_then(|jobs| jobs.engine.retirement_deadline())
        .unwrap_or_else(|| Instant::now() + crate::jobs::RETIREMENT_BUDGET);
    let mut state = shared.lock();
    state.draining = true;
    state.deadline = Some(state.deadline.map_or(deadline, |current| current.min(deadline)));
    shared.writable.notify_all();
    shared.writer_wake.nudge();
    if alone {
        return Report {
            alone: true,
            failed: state.output_failed,
            error: state.output_error.take(),
            unwritten: 0,
            partial: 0,
            abandoned: state.abandoned,
            unreported: state.unreported,
        };
    }
    while !state.writer_done {
        state = shared.wait(&shared.progress, state);
    }
    Report {
        alone: false,
        failed: state.output_failed,
        error: state.output_error.take(),
        unwritten: state.held.iter().sum::<usize>()
            + usize::from(state.shared.is_some())
            + usize::from(state.shared_writing)
            + usize::from(state.terminal.is_some()),
        partial: state.partial,
        abandoned: state.abandoned,
        unreported: state.unreported,
    }
}

/// Reads `buf` full; `Ok(n)` short of its length only at end of input.
fn read_full(
    input: &mut (impl Input + ?Sized),
    buf: &mut [u8],
    until: Option<Instant>,
    wake: &Wake,
) -> Result<usize, Interrupted> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read_some(&mut buf[filled..], until, wake) {
            Ok(Step::Done(0)) => break,
            Ok(Step::Done(n)) => filled += n,
            Ok(Step::Woken) if !wake.stopped() => {}
            Ok(Step::Woken) => return Err(Interrupted::Stopped),
            Ok(Step::TimedOut) => return Err(Interrupted::Deadline),
            Err(e) => return Err(Interrupted::Failed(e)),
        }
    }
    Ok(filled)
}

enum Interrupted {
    Stopped,
    Deadline,
    Failed(io::Error),
}

/// One frame read: its payload, the end of input, or why reading ended.
fn read_frame(
    input: &mut (impl Input + ?Sized),
    until: Option<Instant>,
    wake: &Wake,
) -> Result<Option<Vec<u8>>, Ended> {
    let interrupted = |interrupted| match interrupted {
        Interrupted::Stopped => Ended::OutputFailed,
        Interrupted::Deadline => Ended::Deadline,
        Interrupted::Failed(e) => Ended::InputFailed(e),
    };
    let mut header = [0u8; HEADER_BYTES];
    match read_full(input, &mut header, until, wake).map_err(interrupted)? {
        0 => return Ok(None),
        HEADER_BYTES => {}
        n => {
            return Err(Ended::Fatal(Failure::new(
                "truncated_message",
                format!("input ended after {n} of {HEADER_BYTES} frame header bytes"),
            )));
        }
    }
    let len = u32::from_be_bytes(header) as usize;
    // Checked before the payload is read or allocated.
    if len > MAX_MESSAGE_BYTES {
        return Err(Ended::Fatal(Failure::new(
            "message_too_large",
            format!("frame of {len} bytes exceeds the {MAX_MESSAGE_BYTES}-byte limit"),
        )));
    }
    let mut payload = vec![0u8; len];
    let got = read_full(input, &mut payload, until, wake).map_err(interrupted)?;
    if got < len {
        return Err(Ended::Fatal(Failure::new(
            "truncated_message",
            format!("input ended after {got} of {len} frame payload bytes"),
        )));
    }
    Ok(Some(payload))
}

/// The session's reader: reads every frame, answers the handshake, routes
/// each request into an exchange of its class and, in a correlated
/// session, begins retirement itself.
fn reader<D: Write + Send>(
    shared: &Shared<'_, D>,
    input: &mut (impl Input + ?Sized),
    identity: &Identity,
    jobs: Option<&Jobs>,
    owners: Option<&Owners>,
    channel: Option<&Channel>,
) -> Ended {
    #[cfg(not(target_os = "linux"))]
    let _ = channel;
    let available = jobs.map(Jobs::offers).unwrap_or_default();
    let mut session: Option<Granted> = None;
    let mut handshake_unwritten = false;
    loop {
        if !session.is_some_and(|granted| granted.correlated) || handshake_unwritten {
            // The original contract: the next request is read only once the
            // previous reply has been written. Every session also waits for
            // its handshake reply, which a client reads before it may rely
            // on what was granted, so the shared reply frame is free for
            // refusals from the first request on.
            handshake_unwritten = false;
            let mut state = shared.lock();
            while state.occupancy.frames_written < state.queued && !state.writer_done {
                state = shared.wait(&shared.progress, state);
            }
            if state.writer_done {
                return Ended::OutputFailed;
            }
        }
        let until = shared.lock().deadline.or_else(|| jobs.and_then(|jobs| jobs.engine.retirement_deadline()));
        let payload = match read_frame(input, until, &shared.reader_wake) {
            Ok(Some(payload)) => payload,
            Ok(None) => return Ended::Input,
            Err(ended) => return ended,
        };
        let Some(granted) = session else {
            let (hello, granted) = match super::handshake(&payload, identity, available, jobs) {
                Ok(answer) => answer,
                Err(failure) => return Ended::Fatal(failure),
            };
            let mut backing = Backing::default();
            super::encode::frame(&mut backing, &hello, None);
            session = Some(granted);
            let mut state = shared.lock();
            state.granted = Some(granted);
            state.correlated = granted.correlated;
            state.shared = Some(backing.into_bytes());
            state.queued += 1;
            handshake_unwritten = true;
            shared.writable.notify_one();
            continue;
        };
        let context = Session {
            jobs,
            identity,
            owners: owners.filter(|_| granted.correlated),
            #[cfg(target_os = "linux")]
            authentication: channel.filter(|_| granted.correlated),
            granted,
        };
        let head = if granted.correlated {
            super::classify(&payload, &context)
        } else {
            Head {
                class: Class::Ordinary,
                key: Key::Sequential,
                id: None,
            }
        };
        if let Err(ended) = route(shared, payload, head, &context) {
            return ended;
        }
        if shared.lock().output_failed {
            return Ended::OutputFailed;
        }
    }
}

/// Takes the request into an exchange of its class, or refuses it.
fn route<D: Write + Send>(
    shared: &Shared<'_, D>,
    payload: Vec<u8>,
    head: Head,
    context: &Session,
) -> Result<(), Ended> {
    let mut state = shared.lock();
    if state.correlated
        && let Some(id) = head.id
    {
        if state.highest.is_some_and(|highest| id <= highest) {
            let outstanding = state
                .exchanges
                .iter()
                .any(|exchange| exchange.stage != Stage::Free && exchange.id == Some(id));
            let (code, message) = if outstanding {
                ("duplicate_exchange", format!("exchange {id} is still outstanding"))
            } else {
                ("stale_exchange", format!("exchange {id} is not above the session's last exchange"))
            };
            return refuse(shared, state, code, message, Some(id));
        }
        state.highest = Some(id);
    }
    let class = head.class;
    loop {
        if let Some(index) = class.range().find(|index| state.exchanges[*index].stage == Stage::Free) {
            state.arrivals += 1;
            let arrival = state.arrivals;
            state.occupancy.largest_request = state.occupancy.largest_request.max(payload.len());
            let exchange = &mut state.exchanges[index];
            exchange.stage = Stage::Queued;
            exchange.key = head.key;
            exchange.id = head.id;
            exchange.arrival = arrival;
            exchange.request = payload;
            state.held[class.index()] += 1;
            state.queued += 1;
            state.occupancy.peak[class.index()] =
                state.occupancy.peak[class.index()].max(state.held[class.index()]);
            if class == Class::Retirement {
                drop(state);
                retire(shared, index, context);
            } else {
                shared.work.notify_all();
            }
            return Ok(());
        }
        if !state.correlated {
            // The original contract: no more requests than are answered.
            if state.output_failed || state.writer_done {
                return Err(Ended::OutputFailed);
            }
            state = shared.wait(&shared.progress, state);
            continue;
        }
        return match class {
            Class::Ordinary => refuse(
                shared,
                state,
                "exchange_capacity",
                format!("the session holds {ORDINARY} ordinary exchanges; try again once one is answered"),
                head.id,
            ),
            _ => Err(Ended::Fatal(Failure::new(
                "exchange_limit",
                format!("the peer exceeded the session's {class:?} exchanges"),
            ))),
        };
    }
}

/// Refuses a request that has no exchange, from the shared reply frame, or
/// ends the session if that frame is still unwritten.
fn refuse<D: Write + Send>(
    shared: &Shared<'_, D>,
    mut state: MutexGuard<'_, State>,
    code: &'static str,
    message: String,
    exchange: Option<u64>,
) -> Result<(), Ended> {
    // Queued or with the writer, partially written or left unwritten, the
    // shared frame is still held.
    if state.shared.is_some() || state.shared_writing {
        return Err(Ended::Fatal(Failure::new(
            "exchange_limit",
            "the peer kept sending requests the session had refused",
        )));
    }
    let mut backing = Backing::default();
    super::encode::frame(
        &mut backing,
        &serde_json::json!({
            "type": "error",
            "id": null,
            "exchange": exchange,
            "code": code,
            "message": message,
        }),
        None,
    );
    state.shared = Some(backing.into_bytes());
    state.queued += 1;
    state.occupancy.refused += 1;
    shared.writable.notify_one();
    Ok(())
}

/// Retirement entry, on the reader: begins the engine's retirement (the
/// admission fence and the deadline) and encodes its reply into the
/// retirement exchange, waiting for no builder.
fn retire<D: Write + Send>(shared: &Shared<'_, D>, index: usize, context: &Session) {
    let request = std::mem::take(&mut shared.lock().exchanges[index].request);
    let mut backing = Backing::default();
    super::build(&request, context, &mut backing, true, |failure| {
        shared.note_unless_halted(
            context.identity,
            format_args!("rejected message: {}: {}", failure.code, failure.message),
        );
    });
    discard(request);
    let deadline = context.jobs.and_then(|jobs| jobs.engine.retirement_deadline());
    let mut state = shared.lock();
    if let Some(deadline) = deadline {
        state.deadline = Some(state.deadline.map_or(deadline, |current| current.min(deadline)));
    }
    complete(&mut state, index, Class::Retirement, backing);
    shared.writable.notify_one();
    shared.writer_wake.nudge();
}

fn complete(state: &mut State, index: usize, class: Class, reply: Backing) {
    state.occupancy.largest_reply = state.occupancy.largest_reply.max(reply.capacity());
    let exchange = &mut state.exchanges[index];
    exchange.reply = reply;
    exchange.stage = Stage::Ready;
    state.ready[class.index()].push_back(index);
}

/// The next request `class` may build: the earliest queued one whose key
/// no earlier unfinished request holds.
fn next(state: &State, class: Class) -> Option<usize> {
    let blocked = |index: usize| {
        let exchange = &state.exchanges[index];
        exchange.key != Key::None
            && state.exchanges.iter().any(|other| {
                other.key == exchange.key
                    && other.arrival < exchange.arrival
                    && matches!(other.stage, Stage::Queued | Stage::Building)
            })
    };
    class
        .range()
        .filter(|index| state.exchanges[*index].stage == Stage::Queued)
        .filter(|index| !blocked(*index))
        .min_by_key(|index| state.exchanges[*index].arrival)
}

/// One communication builder of `class`: builds replies until input has
/// ended and nothing of its class is left.
fn builder<D: Write + Send>(
    shared: &Shared<'_, D>,
    class: Class,
    identity: &Identity,
    jobs: Option<&Jobs>,
    owners: Option<&Owners>,
    channel: Option<&Channel>,
) {
    #[cfg(not(target_os = "linux"))]
    let _ = channel;
    loop {
        let mut state = shared.lock();
        let index = loop {
            // Checked before every start: a request already being built
            // finishes, bounded in-memory work; none queued behind it starts.
            if state.halted() {
                state.abandon(class);
                shared.progress.notify_all();
            }
            if let Some(index) = next(&state, class) {
                break index;
            }
            let pending = class
                .range()
                .any(|index| matches!(state.exchanges[index].stage, Stage::Queued));
            if state.input_closed && !pending {
                state.builders -= 1;
                shared.progress.notify_all();
                return;
            }
            state = shared.wait(&shared.work, state);
        };
        // Nothing is routed before the handshake.
        let granted = state.granted.unwrap_or_default();
        state.exchanges[index].stage = Stage::Building;
        let request = std::mem::take(&mut state.exchanges[index].request);
        drop(state);
        let context = Session {
            jobs,
            identity,
            owners: owners.filter(|_| granted.correlated),
            #[cfg(target_os = "linux")]
            authentication: channel.filter(|_| granted.correlated),
            granted,
        };
        let mut backing = Backing::default();
        super::build(&request, &context, &mut backing, class != Class::Ordinary, |failure| {
            shared.note_unless_halted(identity, format_args!("rejected message: {}: {}", failure.code, failure.message));
        });
        // The request's storage is released, cleared, before its reply is
        // handed on.
        discard(request);
        let deadline = jobs.and_then(|jobs| jobs.engine.retirement_deadline());
        let mut state = shared.lock();
        if let Some(deadline) = deadline
            && state.deadline.is_none_or(|current| deadline < current)
        {
            // A retirement begun by this request: the reader's and writer's
            // waits end at its deadline.
            state.deadline = Some(deadline);
            shared.reader_wake.nudge();
            shared.writer_wake.nudge();
        }
        complete(&mut state, index, class, backing);
        // Later requests of the same key, and the writer, may now proceed.
        shared.work.notify_all();
        shared.writable.notify_one();
    }
}

/// The next reply to write: the shared frame first, then protected replies
/// ahead of ordinary ones, a waiting lower class being served after
/// [`FAIRNESS`] consecutive higher ones.
fn select(state: &mut State) -> Option<Selected> {
    if let Some(frame) = state.shared.take() {
        state.shared_writing = true;
        return Some(Selected::Shared(frame));
    }
    const ORDER: [Class; 4] = [Class::Retirement, Class::Control, Class::Bulk, Class::Ordinary];
    let waiting = ORDER.map(|class| !state.ready[class.index()].is_empty());
    // The lowest waiting class passed over often enough, else the highest.
    let chosen = (0..ORDER.len())
        .rev()
        .find(|at| waiting[*at] && state.passed[ORDER[*at].index()] >= FAIRNESS)
        .or_else(|| (0..ORDER.len()).find(|at| waiting[*at]))?;
    for at in (0..ORDER.len()).filter(|at| waiting[*at]) {
        let passed = &mut state.passed[ORDER[at].index()];
        *passed = if at == chosen { 0 } else { passed.saturating_add(1) };
    }
    let class = ORDER[chosen];
    let index = state.ready[class.index()].pop_front()?;
    state.exchanges[index].stage = Stage::Writing;
    Some(Selected::Exchange(class, index, std::mem::take(&mut state.exchanges[index].reply)))
}

enum Selected {
    Shared(Vec<u8>),
    Exchange(Class, usize, Backing),
}

impl Selected {
    fn bytes(&self) -> &[u8] {
        match self {
            Selected::Shared(frame) => frame,
            Selected::Exchange(_, _, backing) => backing.bytes(),
        }
    }
}

/// The session's one physical writer: writes each reply completely before
/// the next, waiting for room in the output no later than the session's
/// deadline once it has one. It writes no diagnostic: its failure is
/// published and every waiter woken at once, and reported by the session.
fn writer<D: Write + Send>(shared: &Shared<'_, D>, output: &mut (impl Output + ?Sized)) {
    let finish = |state: &mut MutexGuard<'_, State>| {
        state.writer_done = true;
        shared.progress.notify_all();
        // Builders start nothing more ([`State::halted`]).
        shared.work.notify_all();
        shared.reader_wake.stop();
    };
    loop {
        let mut state = shared.lock();
        let selected = loop {
            if let Some(selected) = select(&mut state) {
                break selected;
            }
            let idle = state.held.iter().sum::<usize>() == 0;
            if state.draining && state.builders == 0 && idle {
                if let Some(terminal) = state.terminal.take() {
                    // Into the shared frame, which nothing else holds now.
                    debug_assert!(state.shared.is_none() && !state.shared_writing);
                    let mut backing = Backing::default();
                    super::encode::frame(&mut backing, &super::error_message(&terminal), terminal.id);
                    state.shared_writing = true;
                    break Selected::Shared(backing.into_bytes());
                }
                finish(&mut state);
                return;
            }
            state = shared.wait(&shared.writable, state);
        };
        drop(state);
        let bytes = selected.bytes();
        // A peer that has received a complete reply may reuse its exchange
        // at once, so the reply's exchange (or the shared frame) is released
        // in the same critical section as the write of its final byte: the
        // reader never routes a request sent after that byte against an
        // exchange still marked occupied. That one write never waits (the
        // output is non-blocking); every wait for room is made without the
        // lock. Ends that do not wait (in-memory streams) have no concurrent
        // peer and write the whole frame unlocked.
        let synchronized = output.waits();
        let unlocked = if synchronized { bytes.len().saturating_sub(1) } else { bytes.len() };
        let mut written = 0;
        let mut failure = loop {
            if written == unlocked {
                break None;
            }
            let until = shared.lock().deadline;
            match output.write_some(&bytes[written..unlocked], until, &shared.writer_wake) {
                Ok(Step::Done(n)) => written += n,
                // A deadline may have been set: waited for again with it.
                Ok(Step::Woken) => {}
                Ok(Step::TimedOut) => {
                    // Abandoned at the deadline: its exchange, or the shared
                    // frame (`shared_writing`), stays held and is reported
                    // unwritten.
                    let mut state = shared.lock();
                    state.partial = written;
                    finish(&mut state);
                    return;
                }
                Err(e) => break Some(e),
            }
        };
        let mut state = if !synchronized {
            if failure.is_none() {
                failure = output.frame_written().err();
            }
            shared.lock()
        } else {
            loop {
                let state = shared.lock();
                if failure.is_some() || written == bytes.len() {
                    break state;
                }
                match output.write_now(&bytes[written..]) {
                    Ok(Some(n)) => {
                        written += n;
                        if written == bytes.len() {
                            failure = output.frame_written().err();
                            break state;
                        }
                    }
                    Ok(None) => {
                        let until = state.deadline;
                        drop(state);
                        match output.writable(until, &shared.writer_wake) {
                            Ok(Step::Done(_) | Step::Woken) => {}
                            Ok(Step::TimedOut) => {
                                let mut state = shared.lock();
                                state.partial = written;
                                finish(&mut state);
                                return;
                            }
                            Err(e) => failure = Some(e),
                        }
                    }
                    Err(e) => {
                        failure = Some(e);
                        break state;
                    }
                }
            }
        };
        if let Some(e) = failure {
            // Published, and the reader, builders and the session's end
            // woken, at once; its diagnostic is the session's to write once
            // this thread has ended ([`Report::note`]). What was being
            // written stays held and is reported unwritten.
            if written < selected.bytes().len() {
                state.partial = written;
            }
            state.output_failed = true;
            state.output_error = Some(e);
            finish(&mut state);
            return;
        }
        state.occupancy.frames_written += 1;
        match selected {
            Selected::Exchange(class, index, _) => {
                let exchange = &mut state.exchanges[index];
                exchange.stage = Stage::Free;
                exchange.key = Key::None;
                exchange.id = None;
                state.held[class.index()] -= 1;
            }
            Selected::Shared(_) => state.shared_writing = false,
        }
        shared.progress.notify_all();
    }
}
