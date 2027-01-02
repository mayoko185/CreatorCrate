//! The test executable's counting allocator. It wraps the system allocator
//! and counts per thread, so concurrent tests, other threads such as the
//! write owner's, and SQLite on them do not disturb a measurement:
//!
//! - the bytes a thread holds and the most it held, for the specification
//!   accounting model ([`measure`]);
//! - the allocations a thread makes between a consequential physical effect
//!   and the acceptance of the write request recording it (AR-01). A test
//!   primes a marker ([`prime`]); the first effect issued for that marker
//!   ([`issued`], called where the filesystem operation returns from its
//!   consequential system call) arms the thread that issued it, and the
//!   acceptance of a write request on that thread ([`accepted`]) disarms it
//!   and keeps the count of every allocation, zeroed allocation and
//!   reallocation in between;
//! - the same count for one piece of work on the calling thread
//!   ([`calls`]), such as one database statement.
//!
//! The allocator touches only constant-initialized thread-local cells
//! without destructors, which neither allocate nor fail once the thread's
//! storage is gone.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::{Mutex, PoisonError};

struct Counting;

thread_local! {
    static CURRENT: Cell<i64> = const { Cell::new(0) };
    static PEAK: Cell<i64> = const { Cell::new(0) };
    /// The bytes this thread holds, each live allocation charged
    /// `crate::specification::ALLOCATION_OVERHEAD` more, and the most it
    /// held so; a reallocation is charged its old and new blocks at once.
    static CHARGED: Cell<i64> = const { Cell::new(0) };
    static CHARGED_PEAK: Cell<i64> = const { Cell::new(0) };
    /// The measurement of allocations this thread is armed for.
    static ARMED: Cell<Option<usize>> = const { Cell::new(None) };
    static CALLS: Cell<u64> = const { Cell::new(0) };
}

fn count(delta: i64) {
    let _ = CURRENT.try_with(|current| {
        let now = current.get() + delta;
        current.set(now);
        let _ = PEAK.try_with(|peak| {
            if now > peak.get() {
                peak.set(now);
            }
        });
    });
}

fn charge(delta: i64) {
    let _ = CHARGED.try_with(|charged| {
        let now = charged.get() + delta;
        charged.set(now);
        let _ = CHARGED_PEAK.try_with(|peak| {
            if now > peak.get() {
                peak.set(now);
            }
        });
    });
}

const OVERHEAD: i64 = crate::specification::ALLOCATION_OVERHEAD as i64;

fn call() {
    let _ = ARMED.try_with(|armed| {
        if armed.get().is_some() {
            let _ = CALLS.try_with(|calls| calls.set(calls.get() + 1));
        }
    });
}

// SAFETY: every call is forwarded unchanged to the system allocator; the
// counters are const-initialized thread locals without destructors, which
// neither allocate nor fail once the thread's storage is gone.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        call();
        // SAFETY: forwarded with the caller's guarantees.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            count(layout.size() as i64);
            charge(layout.size() as i64 + OVERHEAD);
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        call();
        // SAFETY: forwarded with the caller's guarantees.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            count(layout.size() as i64);
            charge(layout.size() as i64 + OVERHEAD);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: forwarded with the caller's guarantees.
        unsafe { System.dealloc(pointer, layout) };
        count(-(layout.size() as i64));
        charge(-(layout.size() as i64 + OVERHEAD));
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        call();
        // SAFETY: forwarded with the caller's guarantees.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            count(size as i64 - layout.size() as i64);
            charge(size as i64 + OVERHEAD);
            charge(-(layout.size() as i64 + OVERHEAD));
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What this thread allocated while `work` ran: its result, the most it held
/// at once beyond what it held before, and what it still holds after.
pub(crate) fn measure<R>(work: impl FnOnce() -> R) -> (R, u64, i64) {
    let start = CURRENT.with(Cell::get);
    PEAK.with(|peak| peak.set(start));
    let result = work();
    let peak = PEAK.with(Cell::get) - start;
    let end = CURRENT.with(Cell::get) - start;
    (result, peak.max(0) as u64, end)
}

/// What this thread allocated while `work` ran, by the allocation model of
/// `crate::specification`: its result, and the most it held at once beyond
/// what it held before, each live allocation charged its requested bytes
/// and `ALLOCATION_OVERHEAD`, a reallocation its old and new blocks at once.
pub(crate) fn measure_charged<R>(work: impl FnOnce() -> R) -> (R, u64) {
    let start = CHARGED.with(Cell::get);
    CHARGED_PEAK.with(|peak| peak.set(start));
    let result = work();
    let peak = CHARGED_PEAK.with(Cell::get) - start;
    (result, peak.max(0) as u64)
}

/// What `work` returned and the allocations, zeroed allocations and
/// reallocations this thread made while it ran: Rust's and its libraries'
/// (rusqlite's among them), not SQLite's own, which uses the C allocator.
/// For a thread armed by nothing else.
pub(crate) fn calls<R>(work: impl FnOnce() -> R) -> (R, u64) {
    assert!(ARMED.with(Cell::get).is_none(), "the thread is armed for another measurement");
    CALLS.with(|calls| calls.set(0));
    ARMED.with(|armed| armed.set(Some(usize::MAX)));
    let result = work();
    ARMED.with(|armed| armed.set(None));
    (result, CALLS.with(Cell::get))
}

/// Markers primed and not yet issued, each with its measurement.
static PRIMED: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());
/// Completed measurements: the allocations the armed thread made.
static MEASURED: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
static NEXT: Mutex<usize> = Mutex::new(0);

/// Primes a measurement that starts at the first effect issued for
/// `marker`: the final name a publication links or a created directory has, or the
/// source path a movement renames. Returns the measurement.
pub(crate) fn prime(marker: &'static str) -> usize {
    let mut next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
    *next += 1;
    PRIMED.lock().unwrap_or_else(PoisonError::into_inner).push((marker, *next));
    *next
}

/// A consequential effect for `marker` was just issued on this thread.
pub(crate) fn issued(marker: &str) {
    if ARMED.with(Cell::get).is_some() {
        return;
    }
    let mut primed = PRIMED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(index) = primed.iter().position(|(primed, _)| *primed == marker) else {
        return;
    };
    let (_, measurement) = primed.swap_remove(index);
    drop(primed);
    CALLS.with(|calls| calls.set(0));
    ARMED.with(|armed| armed.set(Some(measurement)));
}

/// A write request was just accepted on this thread.
pub(crate) fn accepted() {
    let Some(measurement) = ARMED.with(Cell::take) else {
        return;
    };
    let calls = CALLS.with(Cell::get);
    MEASURED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((measurement, calls));
}

/// What `measurement` counted, once its recording request was accepted.
pub(crate) fn measured(measurement: usize) -> Option<u64> {
    MEASURED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(id, _)| *id == measurement)
        .map(|(_, calls)| *calls)
}
