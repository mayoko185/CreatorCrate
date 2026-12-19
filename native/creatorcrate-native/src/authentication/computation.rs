//! Isolated credential computation (NAA-WP3-C1-D01): expensive scrypt
//! verification and derivation run in a one-shot child process of the native
//! executable, in its private computation mode ([`COMPUTE_FLAG`]), launched
//! and held in custody by [`super::launch`].
//!
//! The child receives only its computation's material, over its request
//! descriptor, as one length-checked binary message, and answers over its
//! response descriptor with one typed result: a verification disposition,
//! the encoded credential of a derivation, or a typed failure. No secret is
//! ever placed in arguments, the environment, files or diagnostics; the
//! child has no other descriptor (`launch`'s allowlist) and holds no
//! database, installation or session authority. It reuses the approved
//! implementation and the exact credential representations
//! ([`super::credentials`]): UTF-16 inputs, Node's UTF-8 conversion, the
//! encoded form as Node reads it. A password change verifies the current
//! password and only then derives the replacement, sequentially, in one
//! child, never holding two working sets.
//!
//! The parent writes and reads only through nonblocking descriptors and
//! settles a [`Job`] only once its child is reaped: a response, a closed
//! descriptor or a kill request is never taken as the child's exit.
//!
//! Request: `CCA1`, the little-endian `u64` length of the rest, a kind byte
//! (1 verify, 2 derive, 3 change), then length-prefixed fields
//! (little-endian `u64` lengths): the password's UTF-16 units (verify and
//! change: the current password), the encoded credential's UTF-8 bytes
//! (verify and change), the replacement password's units (change). The
//! child allocates exactly the announced length before reading it, so what
//! it receives never grows a buffer beyond what the parent reserved.
//! Response: `CCA1`, a status byte and, for a derivation, a `u16` length and
//! the encoded credential.

use std::fs::File;
use std::io::Write as _;
use std::os::fd::FromRawFd as _;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::credentials::{CredentialText, Hasher, Inspected, Need, Verified, Verifier, encoded_len, inspect, utf8_len};
use super::launch::{self, Child, Exit, LaunchError, Program, Reaped, Received};

/// The private computation mode of the native executable: not an operator
/// interface, so absent from its usage text.
pub(crate) const COMPUTE_FLAG: &str = "--credential-computation";

const MAGIC: &[u8; 4] = b"CCA1";
const VERIFY: u8 = 1;
const DERIVE: u8 = 2;
const CHANGE: u8 = 3;

const MATCH: u8 = 1;
const MISMATCH: u8 = 2;
const UNUSABLE: u8 = 3;
const DERIVED: u8 = 4;
const CURRENT_INCORRECT: u8 = 5;
const MALFORMED: u8 = 0x10;
const RANDOM: u8 = 0x11;

/// The most bytes a response may hold: magic, status, length and the
/// writer's encoded credential, with room to spare.
pub(crate) const RESPONSE_MAX: usize = 4 + 1 + 2 + 256;

/// The child's small fixed allocations beside those [`Request::child_need`]
/// sizes from the request: the encoded form's parameter text and the
/// allocator's rounding of each sized buffer.
const ALLOCATION_MARGIN: u64 = 256;

/// What a computation established.
pub(crate) enum Answer {
    Verified(Verified),
    /// A derivation's encoded credential (a change: after verification).
    Derived(Zeroizing<String>),
    /// A change whose current password did not verify.
    CurrentIncorrect,
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Answer::Verified(verified) => f.debug_tuple("Verified").field(verified).finish(),
            Answer::Derived(_) => f.write_str("Derived(..)"),
            Answer::CurrentIncorrect => f.write_str("CurrentIncorrect"),
        }
    }
}

/// Why a computation did not establish an answer. Nothing of its material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// No child was created.
    Launch(LaunchError),
    /// The child ended without a valid answer.
    Exited(Exit),
    /// The child's response was malformed or too long.
    Protocol,
    /// The child had no kernel randomness for a salt.
    Random,
    /// The computation was interrupted (abandonment or retirement).
    Interrupted,
    /// Communication or reaping failed (`errno`); the child stays in custody.
    Io(i32),
}

/// The request's header: the magic and the length of what follows.
const HEADER: usize = MAGIC.len() + 8;

/// The bytes of the request for `kind` with these field lengths.
fn request_len(units: &[usize], encoded: Option<usize>) -> usize {
    HEADER + 1 + units.iter().map(|n| 8 + n * 2).sum::<usize>() + encoded.map_or(0, |n| 8 + n)
}

fn put_units(request: &mut Vec<u8>, units: &[u16]) {
    request.extend_from_slice(&(units.len() as u64).to_le_bytes());
    for unit in units {
        request.extend_from_slice(&unit.to_le_bytes());
    }
}

fn put_bytes(request: &mut Vec<u8>, bytes: &[u8]) {
    request.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    request.extend_from_slice(bytes);
}

/// A prepared request, its exact capacity known before it is allocated.
pub(crate) enum Request<'a> {
    Verify { password: &'a [u16], encoded: &'a str },
    Derive { password: &'a [u16] },
    Change { current: &'a [u16], encoded: &'a str, new: &'a [u16] },
}

impl Request<'_> {
    /// The bytes the encoded request holds.
    pub(crate) fn len(&self) -> usize {
        match self {
            Request::Verify { password, encoded } => request_len(&[password.len()], Some(encoded.len())),
            Request::Derive { password } => request_len(&[password.len()], None),
            Request::Change { current, encoded, new } => request_len(&[current.len(), new.len()], Some(encoded.len())),
        }
    }

    /// The request, in a buffer of exactly [`Request::len`] bytes, cleared
    /// on release.
    pub(crate) fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut request = Zeroizing::new(Vec::with_capacity(self.len()));
        request.extend_from_slice(MAGIC);
        request.extend_from_slice(&((self.len() - HEADER) as u64).to_le_bytes());
        match self {
            Request::Verify { password, encoded } => {
                request.push(VERIFY);
                put_units(&mut request, password);
                put_bytes(&mut request, encoded.as_bytes());
            }
            Request::Derive { password } => {
                request.push(DERIVE);
                put_units(&mut request, password);
            }
            Request::Change { current, encoded, new } => {
                request.push(CHANGE);
                put_units(&mut request, current);
                put_bytes(&mut request, encoded.as_bytes());
                put_units(&mut request, new);
            }
        }
        debug_assert_eq!(request.len(), self.len());
        request
    }

    /// What the child holds and allocates for this request, every
    /// overlapping capacity counted at once: the received request (exactly
    /// its announced length, [`read_request`]), the password's units copied
    /// out of it, the decoded salt and key (exactly what decoding emits,
    /// never the encoded bound), the UTF-8 conversion, the KDF working set
    /// and the output, then the response body and its framed copy together.
    /// A change holds the replacement's units through verification and
    /// derives only after it, so its larger step counts with what both hold.
    /// [`ALLOCATION_MARGIN`] covers the few small fixed allocations (the
    /// encoded form's parameter text). Process overhead is not included: it
    /// is the authority's per-child allowance.
    pub(crate) fn child_need(&self) -> Need {
        let request = self.len() as u64;
        let verification = |password: &[u16], encoded: &str| verification(password.len(), utf8_len(password) as u64, encoded);
        let derivation = |password: &[u16]| Hasher::need_for_counts(password.len(), utf8_len(password) as u64);
        let mut need = match self {
            Request::Verify { password, encoded } => verification(password, encoded),
            Request::Derive { password } => derivation(password),
            Request::Change { current, encoded, new } => {
                let mut verify = verification(current, encoded);
                verify.retained += (new.len() * 2) as u64;
                // Verification's copies are freed when it returns; the
                // replacement's units are the derivation's own.
                let derive = derivation(new);
                if verify.total() >= derive.total() { verify } else { derive }
            }
        };
        need.retained += request + 2 * RESPONSE_MAX as u64 + ALLOCATION_MARGIN;
        need
    }
}

/// What verifying against `encoded` holds for a password of `units` UTF-16
/// units whose UTF-8 conversion takes `conversion` bytes, beside the
/// request, responses and margin: sized from the counts alone.
fn verification(units: usize, conversion: u64, encoded: &str) -> Need {
    verification_inspected(units, conversion, inspect(encoded))
}

fn verification_inspected(units: usize, conversion: u64, inspected: Inspected) -> Need {
    match inspected {
        Inspected::Usable { cost, salt, key } => {
            Need { kdf_working: cost.working_bytes(), conversion, output: key as u64, retained: (units * 2 + salt + key) as u64 }
        }
        _ => Need { kdf_working: 0, conversion: 0, output: 0, retained: (units * 2) as u64 },
    }
}

/// The complete [`Request::child_need`] of verifying `encoded` for a
/// password of `units` UTF-16 units converting to `conversion` UTF-8
/// bytes, computed from the counts: no password is materialized to size
/// it, so an allocation can be calculated before any input exists.
pub(crate) fn verification_bound(units: usize, conversion: u64, encoded: &str) -> u64 {
    verification_bound_inspected(units, conversion, inspect(encoded), encoded.len())
}

/// [`verification_bound`] of an encoded credential of `encoded_len` UTF-8
/// bytes that [`inspect`] finds `inspected`, from those facts alone.
pub(crate) fn verification_bound_inspected(units: usize, conversion: u64, inspected: Inspected, encoded_len: usize) -> u64 {
    let mut need = verification_inspected(units, conversion, inspected);
    need.retained += request_len(&[units], Some(encoded_len)) as u64 + 2 * RESPONSE_MAX as u64 + ALLOCATION_MARGIN;
    need.total()
}

/// The complete [`Request::child_need`] of a derivation at the writer's
/// cost for a password of `units` UTF-16 units converting to `conversion`
/// UTF-8 bytes, computed from the counts as [`verification_bound`] is.
pub(crate) fn derivation_bound(units: usize, conversion: u64) -> u64 {
    let mut need = Hasher::need_for_counts(units, conversion);
    need.retained += request_len(&[units], None) as u64 + 2 * RESPONSE_MAX as u64 + ALLOCATION_MARGIN;
    need.total()
}

/// An encoded credential of the writer's form and cost (zero salt and key):
/// what verifying any credential the writer derives needs, sized before
/// that credential exists (C4-D01, C4-D02). Never stored or verified.
pub(crate) const WRITER_SAMPLE: &str = concat!(
    "scrypt$16384$8$1$",
    "AAAAAAAAAAAAAAAAAAAAAA==",
    "$",
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
);

/// Whether verifying against `encoded` needs a child at all: an encoded
/// credential Node never derives with verifies nothing, so no computation
/// is launched for it.
pub(crate) fn derivable(encoded: &str) -> bool {
    matches!(inspect(encoded), Inspected::Usable { .. })
}

/// What one settled job reports.
#[derive(Debug)]
pub(crate) struct Settled {
    pub(crate) result: Result<Answer, Failure>,
    pub(crate) reaped: Option<Reaped>,
    /// From launch to reaping.
    pub(crate) elapsed: Duration,
}

/// What advancing a job found.
#[derive(Debug)]
pub(crate) enum Step {
    Running,
    Settled(Settled),
}

/// One computation's child in custody, from launch until reaping.
pub(crate) struct Job {
    child: Child,
    request: Zeroizing<Vec<u8>>,
    written: usize,
    response: Zeroizing<Vec<u8>>,
    ended: bool,
    failure: Option<Failure>,
    interrupted: bool,
    started: Instant,
}

impl Job {
    /// Launches `program` for `request`. On failure no child exists.
    pub(crate) fn start(program: &Program, request: Zeroizing<Vec<u8>>) -> Result<Job, LaunchError> {
        let child = launch::launch(program)?;
        Ok(Job {
            child,
            request,
            written: 0,
            response: Zeroizing::new(Vec::with_capacity(RESPONSE_MAX)),
            ended: false,
            failure: None,
            interrupted: false,
            started: Instant::now(),
        })
    }

    pub(crate) fn pid(&self) -> libc::pid_t {
        self.child.pid()
    }

    fn fail(&mut self, failure: Failure) {
        self.failure.get_or_insert(failure);
        self.child.kill();
    }

    /// Interrupts the computation: its child is killed and the job settles,
    /// as interrupted, once it is reaped.
    pub(crate) fn interrupt(&mut self) {
        self.interrupted = true;
        self.child.kill();
    }

    pub(crate) fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// Waits at most `timeout` for the child's descriptors.
    pub(crate) fn wait_ready(&self, timeout: Duration) {
        self.child.wait_ready(timeout);
    }

    /// Writes, reads and reaps as far as possible without blocking.
    pub(crate) fn advance(&mut self) -> Step {
        while self.written < self.request.len() && self.failure.is_none() && !self.interrupted {
            match self.child.write_some(&self.request[self.written..]) {
                Ok(0) => break,
                Ok(written) => self.written += written,
                // The child closed its end: it will be reaped as it ended.
                Err(_) => {
                    self.child.close_request();
                    self.written = self.request.len();
                }
            }
        }
        if self.written == self.request.len() {
            self.child.close_request();
            zeroize::Zeroize::zeroize(&mut *self.request);
        }
        while !self.ended {
            match self.child.read_some(&mut self.response, RESPONSE_MAX) {
                Ok(Received::Data) => {}
                Ok(Received::Pending) => break,
                Ok(Received::End) => self.ended = true,
                Ok(Received::Overflow) => {
                    self.fail(Failure::Protocol);
                    self.ended = true;
                }
                Err(error) => {
                    self.fail(Failure::Io(error.raw_os_error().unwrap_or(libc::EIO)));
                    self.ended = true;
                }
            }
        }
        let reaped = match self.child.try_reap() {
            Ok(Some(reaped)) => reaped,
            Ok(None) => return Step::Running,
            Err(error) => {
                // Custody is kept: the child stays unreaped and in the job.
                self.failure.get_or_insert(Failure::Io(error.raw_os_error().unwrap_or(libc::EIO)));
                return Step::Running;
            }
        };
        // Reaped: the response's writer is gone, so its remainder is
        // readable to its end at once.
        while !self.ended {
            match self.child.read_some(&mut self.response, RESPONSE_MAX) {
                Ok(Received::Data) => {}
                Ok(Received::Overflow) => {
                    self.failure.get_or_insert(Failure::Protocol);
                    self.ended = true;
                }
                _ => self.ended = true,
            }
        }
        let result = if self.interrupted {
            Err(Failure::Interrupted)
        } else if let Some(failure) = self.failure {
            Err(failure)
        } else if reaped.exit != Exit::Code(0) {
            match parse(&self.response) {
                Some(Err(failure)) => Err(failure),
                _ => Err(Failure::Exited(reaped.exit)),
            }
        } else {
            parse(&self.response).unwrap_or(Err(Failure::Protocol))
        };
        zeroize::Zeroize::zeroize(&mut *self.response);
        Step::Settled(Settled { result, reaped: Some(reaped), elapsed: self.started.elapsed() })
    }

}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job").field("child", &self.child).field("interrupted", &self.interrupted).finish_non_exhaustive()
    }
}

/// Reads a complete response: `None` if it is not one.
fn parse(response: &[u8]) -> Option<Result<Answer, Failure>> {
    let rest = response.strip_prefix(MAGIC)?;
    let (&status, rest) = rest.split_first()?;
    Some(match (status, rest.len()) {
        (MATCH, 0) => Ok(Answer::Verified(Verified::Match)),
        (MISMATCH, 0) => Ok(Answer::Verified(Verified::Mismatch)),
        (UNUSABLE, 0) => Ok(Answer::Verified(Verified::Unusable)),
        (CURRENT_INCORRECT, 0) => Ok(Answer::CurrentIncorrect),
        (RANDOM, 0) => Err(Failure::Random),
        (MALFORMED, 0) => Err(Failure::Protocol),
        (DERIVED, n) if n >= 2 => {
            let length = usize::from(u16::from_le_bytes([rest[0], rest[1]]));
            let text = rest.get(2..).filter(|text| text.len() == length)?;
            let text = std::str::from_utf8(text).ok()?;
            Ok(Answer::Derived(Zeroizing::new(String::from(text))))
        }
        _ => return None,
    })
}

/// The child's side: reads one request from [`launch::REQUEST_FD`],
/// computes and answers on [`launch::RESPONSE_FD`]. Its exit status: 0
/// once an answer was written, 2 for a malformed request, 3 if the answer
/// could not be written.
pub(crate) fn child_main() -> u8 {
    // SAFETY: in the computation mode these descriptors are the request and
    // response pipes the launch installed, owned by this process alone.
    let (mut input, mut output) =
        unsafe { (File::from_raw_fd(launch::REQUEST_FD), File::from_raw_fd(launch::RESPONSE_FD)) };
    let request = read_request(&mut input);
    let status = match &request {
        Some(request) => answer(request),
        None => (vec![MALFORMED], 2),
    };
    drop(request);
    let (body, code) = status;
    let mut response = Zeroizing::new(Vec::with_capacity(MAGIC.len() + body.len()));
    response.extend_from_slice(MAGIC);
    response.extend_from_slice(&body);
    drop(Zeroizing::new(body));
    if output.write_all(&response).is_err() {
        return 3;
    }
    code
}

/// Reads one request from `input`: its header, then exactly the announced
/// length into a buffer allocated at that capacity before anything of it is
/// read, then the end of input. `None` for anything else (a short or
/// trailing request, or one whose buffer cannot be allocated). Returns
/// what follows the header.
pub(crate) fn read_request(input: &mut impl std::io::Read) -> Option<Zeroizing<Vec<u8>>> {
    let mut header = [0u8; HEADER];
    input.read_exact(&mut header).ok()?;
    if &header[..MAGIC.len()] != MAGIC {
        return None;
    }
    let rest = usize::try_from(u64::from_le_bytes(header[MAGIC.len()..].try_into().ok()?)).ok()?;
    let mut request = Zeroizing::new(Vec::new());
    request.try_reserve_exact(rest).ok()?;
    request.resize(rest, 0);
    input.read_exact(&mut request).ok()?;
    let mut trailing = [0u8; 1];
    loop {
        match input.read(&mut trailing) {
            Ok(0) => return Some(request),
            Ok(_) => return None,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// A cursor over a request.
struct Fields<'r>(&'r [u8]);

impl<'r> Fields<'r> {
    fn take(&mut self, n: usize) -> Option<&'r [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }

    fn length(&mut self) -> Option<usize> {
        let bytes: [u8; 8] = self.take(8)?.try_into().ok()?;
        usize::try_from(u64::from_le_bytes(bytes)).ok()
    }

    fn units(&mut self) -> Option<CredentialText> {
        let n = self.length()?;
        let bytes = self.take(n.checked_mul(2)?)?;
        Some(CredentialText::collect_exact(bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]]))))
    }

    fn text(&mut self) -> Option<&'r str> {
        let n = self.length()?;
        std::str::from_utf8(self.take(n)?).ok()
    }
}

fn derived(hash: Zeroizing<String>) -> Vec<u8> {
    let mut body = Vec::with_capacity(3 + hash.len());
    body.push(DERIVED);
    body.extend_from_slice(&(hash.len() as u16).to_le_bytes());
    body.extend_from_slice(hash.as_bytes());
    body
}

/// The response body (after the magic) and exit status for `request` (what
/// follows its header, [`read_request`]).
pub(crate) fn answer(request: &[u8]) -> (Vec<u8>, u8) {
    let malformed = (vec![MALFORMED], 2);
    let mut fields = Fields(request);
    let Some(kind) = fields.take(1).map(|kind| kind[0]) else { return malformed };
    let verified = |fields: &mut Fields<'_>| -> Option<Verified> {
        let password = fields.units()?;
        let encoded = fields.text()?;
        Some(Verifier::new(password, encoded).verify())
    };
    match kind {
        VERIFY => match verified(&mut fields) {
            Some(verified) if fields.0.is_empty() => (
                vec![match verified {
                    Verified::Match => MATCH,
                    Verified::Mismatch => MISMATCH,
                    Verified::Unusable => UNUSABLE,
                }],
                0,
            ),
            _ => malformed,
        },
        DERIVE => match fields.units() {
            Some(password) if fields.0.is_empty() => match Hasher::new(password).hash() {
                Ok(hash) => (derived(hash), 0),
                Err(_) => (vec![RANDOM], 0),
            },
            _ => malformed,
        },
        CHANGE => {
            let Some(verified) = verified(&mut fields) else { return malformed };
            let Some(new) = fields.units() else { return malformed };
            if !fields.0.is_empty() {
                return malformed;
            }
            if verified != Verified::Match {
                return (vec![CURRENT_INCORRECT], 0);
            }
            match Hasher::new(new).hash() {
                Ok(hash) => (derived(hash), 0),
                Err(_) => (vec![RANDOM], 0),
            }
        }
        _ => malformed,
    }
}

// A derivation's response always fits the response bound: magic, status,
// length and the writer's encoded credential.
const _: () = assert!(4 + 1 + 2 + encoded_len() <= RESPONSE_MAX);

#[cfg(test)]
pub(crate) mod tests;
