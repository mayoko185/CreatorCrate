//! Accounting of the memory a gated continuation job's specification holds
//! (`crate::jobs::Resource::Specifications`).
//!
//! A specification passes through three representations, the last two within
//! one reservation, which its job holds before its first step:
//!
//! 1. **Incoming storage.** The delivered bytes, in a buffer the gate
//!    allocates once for the declared size. The claim the job was selected
//!    with holds that of an ordinary specification; that of a larger one is
//!    covered on its own until the job is authorized (`crate::jobs`).
//! 2. **Decoding.** The bytes are decoded beside the buffer: first checked as
//!    JSON, then the typed request built from the spans of the text
//!    ([`json`]), with no generic tree of the whole document. The job starts
//!    with its kind's complete decoding claim
//!    (`crate::jobs::Continuation::specification_claim`): what the buffer and
//!    every allocation decoding and validation make at once can hold, for
//!    any text of its size. For an Archive specification that is
//!    [`archive_claim`]. The decoding asks for nothing more, so it never
//!    waits for capacity while it holds delivered bytes.
//! 3. **Validated retained.** Once decoding ends and the bytes are dropped,
//!    the typed request is what the continuation keeps across every later
//!    wait. Its size is measured with the same allocation model ([`string`],
//!    [`vec`]) and [`Validated`] keeps exactly that much of the reservation,
//!    releasing the rest.
//!
//! The model bounds what the global allocator is asked for, plus a fixed
//! allowance per allocation for the allocator's own bookkeeping and
//! rounding ([`ALLOCATION_OVERHEAD`]); the tests compare it with the actual
//! allocations of representative and adversarial specifications.

pub mod json;

use crate::jobs::{Need, Reservation, Resource};

/// The most the allocator adds to one allocation: glibc's 8-byte chunk
/// header, rounding to 16 bytes and its 32-byte minimum chunk stay below.
pub const ALLOCATION_OVERHEAD: u64 = 32;

/// What decoding and validating an Archive specification can hold beside
/// its delivered bytes, per byte of them ([`archive_claim`]). The largest
/// structure per byte of text is a member: an entry of one-character source
/// and name, `{"source":"x","name":"y"},` (26 bytes), keeps a 48-byte
/// `ArchiveEntry`, two one-byte strings with their allowance (66), and the
/// case-folded name index two 4-byte slots and a 4-byte tag for it (12):
/// 126 bytes, under 4.85 per byte. Every other part stays below it, each
/// against bytes of its own:
/// - a plan's own members (at least 90 bytes beside its entries) keep its
///   `ArchivePlan` and `Publication`, the path, the entry vector, the context
///   text and the destination index's slots and tag, under 4.5 per byte;
/// - a registration context's canonical text, at most 4.5 times its span
///   (`1e15`, 4 bytes, is written `1000000000000000.0`), and, while it is
///   built, one 8-byte entry per member (at least 5 bytes) of the objects it
///   is inside of;
/// - a string decoded from an escaped token: the string and
///   `serde_json`'s scratch buffer, grown by doubling (old and new at once),
///   at most 4 times the token;
/// - the syntax pass, whose scratch buffer holds at most 3 times the
///   longest escaped string while the typed request does not exist yet;
/// - a leaf of the pruned trees of one plan's scope, incumbent or
///   authorization, which nothing bounds but the text it is decoded from:
///   while it is decoded, at most 3 times its token (`serde_json`'s scratch
///   buffer, old and new at once, then the string beside it); then the tree's
///   string and the typed copy of it, 2 times; and once the tree is dropped,
///   while the authorization's canonical size is counted
///   (`generated::Publication`), the typed string and the canonical tree's
///   copies, 3 times (a nested object's leaf is copied into it and then into
///   its parent's). Its canonical text is counted, never written.
pub const ARCHIVE_DECODING_PER_BYTE: u64 = 5;
/// What decoding an Archive specification holds at once that does not grow
/// with its text: the nodes of the pruned trees of one plan's scope,
/// incumbent and authorization (their leaves count per byte, above); a path
/// validation's quoted copy of a path of at most `MAX_PATH_BYTES` and error
/// messages, whose quoted values are bounded ([`shown`]), with their growth;
/// one allocation allowance per object a context is nested in (at most the
/// parser's 128 levels); and the request's own fixed parts.
pub const ARCHIVE_DECODING_FIXED: u64 = 128 << 10;

/// What one allocation of `bytes` occupies; nothing for an empty one.
pub fn allocation(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes.saturating_add(ALLOCATION_OVERHEAD)
    }
}

/// The heap a string holds.
pub fn string(text: &String) -> u64 {
    allocation(text.capacity() as u64)
}

/// The heap a vector holds for its own elements, not what they hold.
pub fn vec<T>(items: &Vec<T>) -> u64 {
    allocation((items.capacity() as u64).saturating_mul(std::mem::size_of::<T>() as u64))
}

/// The complete specification claim of an Archive continuation for a
/// specification of `bytes` delivered bytes: the gate's buffer of exactly
/// that size and everything decoding and validating any text of that size
/// holds at once beside it ([`ARCHIVE_DECODING_PER_BYTE`],
/// [`ARCHIVE_DECODING_FIXED`]). A structural bound from the text's size
/// alone, not from its content; it grows with `bytes`, so the claim for a
/// declared size never exceeds the claim for a larger one.
pub fn archive_claim(bytes: usize) -> u64 {
    let bytes = bytes as u64;
    allocation(bytes)
        .saturating_add(bytes.saturating_mul(ARCHIVE_DECODING_PER_BYTE))
        .saturating_add(ARCHIVE_DECODING_FIXED)
}

/// The most of a request-supplied value a validation error quotes, so the
/// message built for a refused value stays bounded whatever its size: in a
/// job's reported failure and in a synchronous refusal alike. The rest of
/// the message, its classification and its reason are not clipped.
pub const SHOWN_BYTES: usize = 512;

/// A request-supplied value as a validation error quotes it ([`shown`]).
#[derive(Clone, Copy)]
pub struct Shown<'a> {
    quoted: &'a str,
    whole: usize,
}

/// `text` for quoting in an error message (`{:?}`): quoted whole if it has
/// at most [`SHOWN_BYTES`] bytes, otherwise its longest prefix of at most
/// that many that ends on a character boundary, followed by
/// `(truncated: the first N of M bytes)`.
pub fn shown(text: &str) -> Shown<'_> {
    let mut end = text.len().min(SHOWN_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Shown {
        quoted: &text[..end],
        whole: text.len(),
    }
}

impl std::fmt::Debug for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.quoted, f)?;
        if self.quoted.len() < self.whole {
            write!(f, " (truncated: the first {} of {} bytes)", self.quoted.len(), self.whole)?;
        }
        Ok(())
    }
}

/// A validated specification and exactly the specification capacity its
/// retained representation holds (see the module documentation): one unit,
/// and its measured bytes, from the reservation its job started with.
/// Moving it transfers both; dropping it drops the value and then releases
/// them.
#[derive(Debug)]
pub struct Validated<T> {
    // Declared before the reservation: a field is dropped in declaration
    // order, so the value is freed before its capacity is given back.
    value: T,
    storage: Reservation,
    bytes: u64,
}

impl<T> Validated<T> {
    /// Keeps `bytes` of the specification capacity for `value`, decoded from
    /// a specification whose complete claim `storage` holds (one unit): the
    /// rest is released at once. Refused if `bytes` exceed the claim, which
    /// would mean the decoding bound did not hold.
    pub fn keep(value: T, bytes: u64, mut storage: Reservation) -> Result<Validated<T>, String> {
        let stored = storage.holds(Resource::Specifications);
        if stored.count != 1 || bytes > stored.bytes {
            // Parameters are dropped in reverse order, which would give the
            // claim back while the value still holds its storage.
            drop(value);
            drop(storage);
            return Err(format!(
                "the validated specification holds {bytes} bytes, more than the {} of its claim",
                stored.bytes
            ));
        }
        drop(storage.split(Resource::Specifications, Need::new(0, stored.bytes - bytes)));
        Ok(Validated { value, storage, bytes })
    }

    pub fn get(&self) -> &T {
        &self.value
    }

    /// The measured bytes it keeps reserved.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// What it holds of the specification capacity.
    pub fn holds(&self) -> Need {
        self.storage.holds(Resource::Specifications)
    }
}

impl<T> Validated<std::sync::Arc<Validated<T>>> {
    /// A handle on a validated specification that others own too, such as
    /// the engine's record of the claims its job holds: it keeps no capacity
    /// of its own. The shared value keeps all of its own, and its memory and
    /// capacity end together, when its last owner drops it.
    pub fn shared(value: std::sync::Arc<Validated<T>>) -> Self {
        Validated {
            value,
            storage: Reservation::empty(crate::jobs::Class::Ordinary),
            bytes: 0,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
