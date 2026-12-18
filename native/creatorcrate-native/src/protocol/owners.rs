//! Protected communication ownership of a correlated session (D3-DEC12,
//! D3-DEC13): the fixed table of logical delivery descriptors through which
//! a request earns protected service, and the canonical decimal identities
//! that name them on the wire (D3-DEC14).
//!
//! A descriptor is reserved before what it delivers is accepted (a job's
//! admission, a read's acceptance) and then bound to what was accepted, so
//! acceptance never outruns the ownership its communication needs. Its
//! owner token, issued with the acceptance, is what a later request presents;
//! a request is protected only when its token names a live descriptor bound
//! to exactly the job or read the request names. A job or read number alone
//! grants nothing: numbers are public and sequential.
//!
//! Active-delivery and retained-result descriptors have independent
//! lifetimes and pools: an active one lasts from admission until the job's
//! record is released by its owner, or until a terminal job that bears an
//! owned result passes its token to a retained-result descriptor, which then
//! lasts until that result's acknowledgement or authorized surrender. Neither
//! pool lends to the other, and nothing here is drawn from the execution or
//! result-slot capacities.
//!
//! **Retained-result invariant.** A live retained-result descriptor is bound
//! to a distinct sealed, unreleased result of the session's engine, and each
//! such result holds one of the engine's result slots; the result being
//! passed on holds one more. An engine with at most [`RETAINED_RESULTS`]
//! result slots therefore always leaves a descriptor free for a transfer once
//! the descriptors of results no longer live are reclaimed, so accepted work
//! never meets a capacity refusal to retrieve or release its result. The
//! production configuration is checked at compile time, and a session refuses
//! to start over an engine with more result slots (`transport::run`).
//!
//! The authentication pool (NAA-WP5-B-ALLOC-01) is a fifth, independent
//! pool of one descriptor per authentication receiving slot
//! (`super::authentication`): reserved only after its slot, and freed no
//! later than its slot, so a held slot always finds a descriptor. It neither
//! lends nor borrows. A descriptor grants protected service only; it never
//! authorizes anything.
//!
//! Each retained-result descriptor also owns the delivery cursor of its
//! result ([`super::cursor::Cursor`]): at most one per result, holding the
//! result's one reader, stored beside the descriptor and checked out while a
//! page is encoded, so no lock is held during encoding.

use std::sync::{Mutex, MutexGuard, PoisonError};

use super::cursor::Cursor;
use crate::jobs::ResultId;

pub const ACTIVE_DELIVERY: usize = 256;
pub const RETAINED_RESULTS: usize = 256;
pub const READS: usize = 8;
/// The authentication communication pool (NAA-WP5-B-ALLOC-01): one
/// descriptor per receiving slot of `super::authentication`, which checks
/// that the two agree.
pub const AUTHENTICATION: usize = 16;
/// The dedicated retirement descriptor, held by the retirement exchange.
pub const RETIREMENT: usize = 1;
pub const DESCRIPTORS: usize = ACTIVE_DELIVERY + RETAINED_RESULTS + READS + AUTHENTICATION + RETIREMENT;
const _: () = assert!(DESCRIPTORS == 537);
/// The provisional allowance of one descriptor (D3-2 K1).
pub const DESCRIPTOR_BYTES: usize = 256;
// Every result the production engine can hold has a retained-result
// descriptor to pass to (see the module documentation).
const _: () = assert!(crate::jobs::PRODUCTION_RESULT_SLOTS <= RETAINED_RESULTS);

/// The largest canonical decimal identity.
pub const MAX_DECIMAL: &str = "18446744073709551615";

/// Parses a canonical decimal identity: ASCII digits, no sign, no leading
/// zero (other than `"0"` itself), at most `u64::MAX`. Anything else is
/// refused, never rounded or truncated.
pub fn parse_decimal(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_DECIMAL.len() || (bytes.len() > 1 && bytes[0] == b'0') {
        return None;
    }
    let mut value: u64 = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
    }
    Some(value)
}

pub fn decimal(value: u64) -> String {
    value.to_string()
}

/// What a descriptor delivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    /// Reserved for a job not yet admitted.
    Reserved,
    Job(u64),
    Result(ResultId),
    /// Reserved for a read not yet accepted.
    ReadReserved,
    Read(u64),
    /// Reserved for an authentication request not yet received.
    AuthenticationReserved,
    /// The receiving and delivery ownership of one authentication request.
    Authentication(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pool {
    Active,
    Retained,
    Reads,
    Authentication,
}

impl Pool {
    fn range(self) -> std::ops::Range<usize> {
        const READS_START: usize = ACTIVE_DELIVERY + RETAINED_RESULTS;
        const AUTHENTICATION_START: usize = READS_START + READS;
        match self {
            Pool::Active => 0..ACTIVE_DELIVERY,
            Pool::Retained => ACTIVE_DELIVERY..READS_START,
            Pool::Reads => READS_START..AUTHENTICATION_START,
            Pool::Authentication => AUTHENTICATION_START..AUTHENTICATION_START + AUTHENTICATION,
        }
    }
}

#[derive(Clone, Copy)]
struct Descriptor {
    /// 0 while free; the owner token while held.
    token: u64,
    /// Bumped at each reservation, so a token is never issued twice.
    generation: u64,
    bound: Bound,
}

// An owner descriptor's provisional allowance (D3-2 K1): 256 bytes, which a
// retained-result descriptor's cursor storage shares.
const _: () = assert!(size_of::<Descriptor>() + size_of::<CursorSlot>() <= 256);

/// The cursor storage of one retained-result descriptor: the cursor of the
/// reservation `token` names, absent until its first page or while checked
/// out. A cursor left under a token no longer live is dropped by the next
/// user of the slot, outside every lock, since dropping its reader takes the
/// engine's lock.
#[derive(Default)]
struct CursorSlot {
    token: u64,
    cursor: Option<Cursor>,
}

/// A token is a bijection of the descriptor's index and generation, mixed
/// with the session's identity, so it names one reservation of one
/// descriptor of one session; its inverse finds the descriptor without a
/// search.
const MIX: u64 = 0x9e37_79b9_7f4a_7c15;
const UNMIX: u64 = inverse(MIX);
const INDEX_BITS: u32 = 10;
const _: () = assert!(DESCRIPTORS <= 1 << INDEX_BITS);

const fn inverse(odd: u64) -> u64 {
    // Newton's iteration for the inverse modulo 2^64 of an odd number.
    let mut x = odd;
    let mut i = 0;
    while i < 6 {
        x = x.wrapping_mul(2u64.wrapping_sub(odd.wrapping_mul(x)));
        i += 1;
    }
    x
}
const _: () = assert!(MIX.wrapping_mul(UNMIX) == 1);

pub struct Owners {
    session: u64,
    table: Mutex<[Descriptor; DESCRIPTORS - RETIREMENT]>,
    /// One per retained-result descriptor, in its order; its own lock, never
    /// taken with the table's.
    cursors: Mutex<Box<[CursorSlot]>>,
}

/// What checking out a retained-result descriptor's cursor found.
pub struct CheckedOut {
    /// The descriptor's cursor, if it has one.
    pub cursor: Option<Cursor>,
    /// A cursor left under an earlier reservation of the descriptor: the
    /// caller drops it once it holds no lock.
    pub stale: Option<Cursor>,
}

/// Why an ownership transfer changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    /// The token is not the live delivery owner of the job.
    NotOwner,
    /// Every retained-result descriptor is held.
    Exhausted,
}

/// Why a presented token grants nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a canonical decimal identity.
    Malformed,
    /// Names no live descriptor of this session.
    Unknown,
    /// Names a live descriptor of something else than the request names.
    Mismatch,
}

impl Owners {
    pub fn new(session: u64) -> Owners {
        Owners {
            session,
            table: Mutex::new(
                [Descriptor {
                    token: 0,
                    generation: 0,
                    bound: Bound::Reserved,
                }; DESCRIPTORS - RETIREMENT],
            ),
            cursors: Mutex::new((0..RETAINED_RESULTS).map(|_| CursorSlot::default()).collect()),
        }
    }

    fn slots(&self) -> MutexGuard<'_, Box<[CursorSlot]>> {
        self.cursors.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cursor slot of the live retained-result descriptor `token`.
    fn retained_slot(&self, token: u64) -> Option<usize> {
        let table = self.lock();
        self.candidates(token)
            .find(|index| token != 0 && table[*index].token == token && Pool::Retained.range().contains(index))
            .map(|index| index - ACTIVE_DELIVERY)
    }

    /// Checks out the cursor of the live retained-result descriptor `token`
    /// for one page or one release; `None` when `token` is not one.
    pub fn take_cursor(&self, token: u64) -> Option<CheckedOut> {
        let slot = self.retained_slot(token)?;
        let mut slots = self.slots();
        let slot = &mut slots[slot];
        let stale = if slot.token == token {
            None
        } else {
            slot.token = token;
            slot.cursor.take()
        };
        Some(CheckedOut {
            cursor: slot.cursor.take(),
            stale,
        })
    }

    /// Returns a checked-out cursor to its descriptor `token`; handed back,
    /// for its caller to drop outside every lock, once `token` is no longer
    /// live.
    pub fn put_cursor(&self, token: u64, cursor: Cursor) -> Option<Cursor> {
        let Some(slot) = self.retained_slot(token) else {
            return Some(cursor);
        };
        let mut slots = self.slots();
        let slot = &mut slots[slot];
        if slot.token != token || slot.cursor.is_some() {
            return Some(cursor);
        }
        slot.cursor = Some(cursor);
        None
    }

    fn lock(&self) -> MutexGuard<'_, [Descriptor; DESCRIPTORS - RETIREMENT]> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn token(&self, index: usize, generation: u64) -> u64 {
        let raw = (generation << INDEX_BITS) | index as u64;
        // Never 0, the free marker: the session identity is mixed in after.
        let token = raw.wrapping_mul(MIX) ^ self.session;
        if token == 0 { raw.wrapping_mul(MIX) ^ !self.session } else { token }
    }

    fn candidates(&self, token: u64) -> impl Iterator<Item = usize> {
        [token ^ self.session, token ^ !self.session]
            .into_iter()
            .map(|mixed| (mixed.wrapping_mul(UNMIX) & ((1 << INDEX_BITS) - 1)) as usize)
            .filter(|index| *index < DESCRIPTORS - RETIREMENT)
    }

    /// Reserves a descriptor of `pool` for something about to be accepted;
    /// `None` when every one is held.
    pub fn reserve(&self, pool: Pool) -> Option<u64> {
        let mut table = self.lock();
        let index = pool.range().find(|index| table[*index].token == 0)?;
        let descriptor = &mut table[index];
        descriptor.generation = descriptor.generation.wrapping_add(1) & (u64::MAX >> INDEX_BITS);
        descriptor.token = self.token(index, descriptor.generation);
        descriptor.bound = match pool {
            Pool::Reads => Bound::ReadReserved,
            Pool::Authentication => Bound::AuthenticationReserved,
            _ => Bound::Reserved,
        };
        Some(descriptor.token)
    }

    /// The descriptor of `token`, if it is live.
    fn find<'t>(&self, table: &'t mut [Descriptor], token: u64) -> Option<&'t mut Descriptor> {
        let index = self
            .candidates(token)
            .find(|index| token != 0 && table[*index].token == token)?;
        Some(&mut table[index])
    }

    /// Binds the reservation `token` to what was accepted.
    pub fn bind(&self, token: u64, bound: Bound) {
        let mut table = self.lock();
        if let Some(descriptor) = self.find(&mut *table, token) {
            descriptor.bound = bound;
        }
    }

    /// Ends the ownership `token`; its descriptor is free again.
    pub fn free(&self, token: u64) {
        let mut table = self.lock();
        if let Some(descriptor) = self.find(&mut *table, token) {
            descriptor.token = 0;
        }
    }

    /// Passes job `job`'s delivery ownership `active` to a retained-result
    /// descriptor for its result `result`, under a new token, ending the
    /// active one: in one acquisition of the table, so no observer sees both
    /// or neither. Refused, changing nothing, when `active` is not the live
    /// owner of exactly that job or every retained-result descriptor is
    /// held; the active ownership then stays as it was.
    pub fn transfer(&self, active: u64, job: u64, result: ResultId) -> Result<u64, Transfer> {
        let mut table = self.lock();
        let from = self
            .candidates(active)
            .find(|index| active != 0 && table[*index].token == active && table[*index].bound == Bound::Job(job))
            .ok_or(Transfer::NotOwner)?;
        let to = Pool::Retained
            .range()
            .find(|index| table[*index].token == 0)
            .ok_or(Transfer::Exhausted)?;
        let descriptor = &mut table[to];
        descriptor.generation = descriptor.generation.wrapping_add(1) & (u64::MAX >> INDEX_BITS);
        descriptor.token = self.token(to, descriptor.generation);
        descriptor.bound = Bound::Result(result);
        let retained = descriptor.token;
        table[from].token = 0;
        Ok(retained)
    }

    /// What the presented token `owner` delivers, checked against what the
    /// request names (`expects`).
    pub fn check(&self, owner: &str, expects: impl Fn(Bound) -> bool) -> Result<Bound, Refusal> {
        let token = parse_decimal(owner).ok_or(Refusal::Malformed)?;
        let mut table = self.lock();
        let descriptor = self.find(&mut *table, token).ok_or(Refusal::Unknown)?;
        if expects(descriptor.bound) {
            Ok(descriptor.bound)
        } else {
            Err(Refusal::Mismatch)
        }
    }

    /// The token of the live descriptor bound to `bound`, if any.
    pub fn holder(&self, bound: Bound) -> Option<u64> {
        let table = self.lock();
        table
            .iter()
            .find(|descriptor| descriptor.token != 0 && descriptor.bound == bound)
            .map(|descriptor| descriptor.token)
    }

    /// Frees every descriptor of `pool` whose binding `gone` says no longer
    /// exists (a pruned job record, an expired read), so an owner that never
    /// released cannot hold one for the session's lifetime. Called only when
    /// a pool is exhausted; `gone` must not take this table's lock.
    pub fn sweep(&self, pool: Pool, gone: impl Fn(Bound) -> bool) {
        let held: Vec<(u64, Bound)> = {
            let table = self.lock();
            pool.range()
                .filter(|index| table[*index].token != 0)
                .map(|index| (table[index].token, table[index].bound))
                .filter(|(_, bound)| !matches!(bound, Bound::Reserved | Bound::ReadReserved | Bound::AuthenticationReserved))
                .collect()
        };
        for (token, bound) in held {
            if gone(bound) {
                self.free(token);
            }
        }
    }

    /// Descriptors held now, by pool.
    #[cfg(test)]
    pub fn held(&self) -> [usize; 3] {
        let table = self.lock();
        [Pool::Active, Pool::Retained, Pool::Reads]
            .map(|pool| pool.range().filter(|index| table[*index].token != 0).count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_decimal_identities_are_exact() {
        assert_eq!(parse_decimal("0"), Some(0));
        assert_eq!(parse_decimal("9007199254740993"), Some(9_007_199_254_740_993));
        assert_eq!(parse_decimal(MAX_DECIMAL), Some(u64::MAX));
        for refused in [
            "", "00", "01", "+1", "-1", " 1", "1 ", "1.0", "1e3", "0x10", "18446744073709551616",
            "99999999999999999999", "184467440737095516150", "١",
        ] {
            assert_eq!(parse_decimal(refused), None, "{refused:?}");
        }
        for value in [0, 1, 10, u64::MAX - 1, u64::MAX, 1 << 53, (1 << 53) + 1] {
            assert_eq!(parse_decimal(&decimal(value)), Some(value));
        }
    }

    /// A retained-result descriptor and its cursor storage stay within one
    /// descriptor's allowance; the cursor storage of every retained-result
    /// descriptor is the session's one allocation made for it.
    #[test]
    fn a_retained_descriptor_and_its_cursor_fit_one_descriptor_allowance() {
        let (descriptor, slot) = (size_of::<Descriptor>(), size_of::<CursorSlot>());
        assert!(descriptor + slot <= 256);
        let ((), peak, _) = crate::allocations::measure(|| drop(Owners::new(1)));
        assert_eq!(peak as usize, RETAINED_RESULTS * slot);
        println!(
            "descriptor {descriptor} + cursor slot {slot} = {} of 256 bytes; cursor storage {} bytes for {RETAINED_RESULTS} results",
            descriptor + slot,
            RETAINED_RESULTS * slot
        );
    }

    #[test]
    fn a_token_names_one_reservation_of_one_session() {
        let owners = Owners::new(0x1234_5678_9abc_def0);
        let first = owners.reserve(Pool::Active).unwrap();
        owners.bind(first, Bound::Job(7));
        assert_eq!(owners.check(&decimal(first), |b| b == Bound::Job(7)), Ok(Bound::Job(7)));
        assert_eq!(owners.check(&decimal(first), |b| b == Bound::Job(8)), Err(Refusal::Mismatch));
        assert_eq!(owners.check("7", |_| true), Err(Refusal::Unknown), "a job number is no token");
        assert_eq!(owners.check("07", |_| true), Err(Refusal::Malformed));
        let other = Owners::new(0x0fed_cba9_8765_4321);
        assert_eq!(other.check(&decimal(first), |_| true), Err(Refusal::Unknown));
        owners.free(first);
        assert_eq!(owners.check(&decimal(first), |_| true), Err(Refusal::Unknown));
        let second = owners.reserve(Pool::Active).unwrap();
        assert_ne!(first, second, "a freed descriptor's next token differs");
        assert_eq!(owners.check(&decimal(first), |_| true), Err(Refusal::Unknown));
    }

    #[test]
    fn pools_are_exact_and_independent() {
        let owners = Owners::new(42);
        let active: Vec<u64> = (0..ACTIVE_DELIVERY).map(|_| owners.reserve(Pool::Active).unwrap()).collect();
        assert_eq!(owners.reserve(Pool::Active), None);
        let reads: Vec<u64> = (0..READS).map(|_| owners.reserve(Pool::Reads).unwrap()).collect();
        assert_eq!(owners.reserve(Pool::Reads), None);
        assert_eq!(owners.held(), [ACTIVE_DELIVERY, 0, READS]);
        // A full active pool lends nothing from the retained one, and the
        // retained one takes over a terminal job's ownership.
        owners.bind(active[3], Bound::Job(3));
        let result = ResultId { session: 42, job: 3 };
        assert_eq!(owners.transfer(active[3], 4, result), Err(Transfer::NotOwner), "another job's owner");
        let retained = owners.transfer(active[3], 3, result).unwrap();
        assert_eq!(owners.held(), [ACTIVE_DELIVERY - 1, 1, READS]);
        assert_eq!(owners.check(&decimal(active[3]), |_| true), Err(Refusal::Unknown));
        assert!(owners.check(&decimal(retained), |b| matches!(b, Bound::Result(_))).is_ok());
        assert_eq!(owners.transfer(active[3], 3, result), Err(Transfer::NotOwner), "already passed on");
        for (index, token) in active.iter().enumerate() {
            owners.bind(*token, Bound::Job(index as u64));
        }
        owners.sweep(Pool::Active, |bound| matches!(bound, Bound::Job(job) if job % 2 == 0));
        // 255 held after the transfer (job 3's ended), 128 of them even.
        assert_eq!(owners.held()[0], ACTIVE_DELIVERY - 1 - ACTIVE_DELIVERY / 2);
        for token in reads {
            owners.free(token);
        }
        assert_eq!(owners.held()[2], 0);
    }

    /// A transfer refused for want of a retained-result descriptor leaves
    /// the active owner live and bound to its job; once a stale retained
    /// descriptor is swept, and only it, the same transfer succeeds.
    #[test]
    fn a_refused_transfer_keeps_the_active_owner_and_only_stale_owners_are_reclaimed() {
        let owners = Owners::new(7);
        let active = owners.reserve(Pool::Active).unwrap();
        owners.bind(active, Bound::Job(1));
        let retained: Vec<u64> = (0..RETAINED_RESULTS as u64)
            .map(|job| {
                let token = owners.reserve(Pool::Retained).unwrap();
                owners.bind(token, Bound::Result(ResultId { session: 7, job: 100 + job }));
                token
            })
            .collect();
        let result = ResultId { session: 7, job: 1 };
        assert_eq!(owners.transfer(active, 1, result), Err(Transfer::Exhausted));
        assert_eq!(owners.check(&decimal(active), |b| b == Bound::Job(1)), Ok(Bound::Job(1)));
        assert_eq!(owners.held(), [1, RETAINED_RESULTS, 0]);
        // Only the descriptor whose result is gone is reclaimed.
        owners.sweep(Pool::Retained, |bound| bound == Bound::Result(ResultId { session: 7, job: 105 }));
        assert_eq!(owners.held(), [1, RETAINED_RESULTS - 1, 0]);
        assert_eq!(owners.check(&decimal(retained[5]), |_| true), Err(Refusal::Unknown));
        assert!(owners.check(&decimal(retained[6]), |_| true).is_ok());
        let passed = owners.transfer(active, 1, result).unwrap();
        assert_eq!(owners.check(&decimal(passed), |_| true), Ok(Bound::Result(result)));
        assert_eq!(owners.check(&decimal(active), |_| true), Err(Refusal::Unknown));
        assert_eq!(owners.held(), [0, RETAINED_RESULTS, 0]);
    }
}
