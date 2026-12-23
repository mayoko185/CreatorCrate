//! Credential compatibility with the outgoing implementation (NAA-D04,
//! NAA-WP3-D02): usernames, new-password validation, the encoded scrypt
//! form and its verification, and what each expensive computation needs.
//!
//! Derivation and verification run only in the isolated computation child
//! ([`super::computation`]); the authority sizes them first, without
//! allocating, through [`inspect`] and [`Need`], and reserves that need in
//! the resource ledger before anything is materialized for them.
//!
//! JavaScript and Node semantics govern throughout, because every credential
//! the outgoing Node.js authentication stored must keep verifying
//! (`src/auth/password-hash.js` and `src/auth/credential-provider.js` of the
//! `outgoing` historical reference,
//! `tests/native-qualification/historical-reference.mjs`): credential
//! inputs are UTF-16 code-unit strings that may hold unpaired surrogates;
//! usernames are trimmed and lowercased the JavaScript way; a password is
//! never trimmed, normalized or bounded, and reaches scrypt as Node's UTF-8
//! encoding of the string. An encoded hash is accepted and decoded as Node
//! accepts and decodes it, and its parameters are refused exactly where Node
//! and OpenSSL refuse them,
//! before RustCrypto sees them: RustCrypto alone accepts parameters Node
//! refuses (it omits OpenSSL's `N < 2^(16 r)` bound and the 64 MiB `maxmem`
//! limit) and multiplies `r * p` in 32 bits.
//!
//! One deliberate difference (NAA-WP3-D02/R02): a key field that decodes to
//! zero bytes makes Node derive and compare zero bytes, so any password
//! verifies; such a credential is refused here as unusable, and left as it
//! is for conversion (NAA-WP4) to report.

use std::fmt;

use base64::Engine as _;
use zeroize::Zeroizing;

use super::secrets::{self, RandomError};

/// A credential input as the outgoing implementation receives it: a string
/// of UTF-16 code units (unpaired surrogates preserved), or a value that is
/// not a string. Its `Debug` output reveals nothing of the text.
pub(crate) enum CredentialText {
    Text(Zeroizing<Vec<u16>>),
    /// An absent field (`undefined`): equal only to another absent field.
    Absent,
    /// Any other non-string value (an array, for instance): equal to
    /// nothing, as JavaScript compares objects by identity.
    Other,
}

impl CredentialText {
    pub(crate) fn from_units(units: Vec<u16>) -> CredentialText {
        CredentialText::Text(Zeroizing::new(units))
    }

    pub(crate) fn from_str(text: &str) -> CredentialText {
        CredentialText::from_units(text.encode_utf16().collect())
    }

    /// A text of exactly `units`' length, in a buffer of exactly that
    /// capacity ([`Vec::with_capacity`] guarantees it): what a receiver that
    /// reserved [`super::owner::Sizing`] for this length materializes.
    pub(crate) fn collect_exact(units: impl ExactSizeIterator<Item = u16>) -> CredentialText {
        let mut buffer = Zeroizing::new(Vec::with_capacity(units.len()));
        buffer.extend(units);
        CredentialText::Text(buffer)
    }

    pub(crate) fn units(&self) -> Option<&[u16]> {
        match self {
            CredentialText::Text(units) => Some(units),
            _ => None,
        }
    }

    /// The bytes this input holds: its buffer's actual capacity.
    pub(crate) fn held_bytes(&self) -> u64 {
        match self {
            CredentialText::Text(units) => units.capacity() as u64 * 2,
            _ => 0,
        }
    }

    /// JavaScript `===` between two credential inputs.
    fn strictly_equals(&self, other: &CredentialText) -> bool {
        match (self, other) {
            (CredentialText::Text(a), CredentialText::Text(b)) => a.as_slice() == b.as_slice(),
            (CredentialText::Absent, CredentialText::Absent) => true,
            _ => false,
        }
    }
}

impl fmt::Debug for CredentialText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CredentialText::Text(_) => "CredentialText(..)",
            CredentialText::Absent => "CredentialText::Absent",
            CredentialText::Other => "CredentialText::Other",
        })
    }
}

/// ECMAScript WhiteSpace and LineTerminator: what `String.prototype.trim`
/// removes and what `\s` matches. Every one is a single BMP code unit.
pub(crate) fn js_whitespace(unit: u16) -> bool {
    matches!(
        unit,
        0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

/// JavaScript `toLowerCase` of UTF-16 code units: the default full
/// lowercase mapping with the Final_Sigma context. An unpaired surrogate maps
/// to itself and, being neither cased nor case-ignorable, ends any
/// Final_Sigma context, so the well-formed runs between them are lowercased
/// independently. (The same rule as the database initializer's
/// `lower_utf16`; kept separate so authentication depends on nothing of the
/// application database's modules.)
pub(crate) fn lower_units(units: &[u16]) -> Vec<u16> {
    let mut lowered = Vec::with_capacity(units.len());
    let mut run = String::new();
    for decoded in char::decode_utf16(units.iter().copied()) {
        match decoded {
            Ok(c) => run.push(c),
            Err(unpaired) => {
                lowered.extend(run.to_lowercase().encode_utf16());
                run.clear();
                lowered.push(unpaired.unpaired_surrogate());
            }
        }
    }
    lowered.extend(run.to_lowercase().encode_utf16());
    lowered
}

/// `normalizeUsername`: a string trimmed then lowercased; anything else the
/// empty string.
pub(crate) fn normalize_username(input: &CredentialText) -> Vec<u16> {
    let Some(units) = input.units() else { return Vec::new() };
    let start = units.iter().position(|u| !js_whitespace(*u)).unwrap_or(units.len());
    let end = units.iter().rposition(|u| !js_whitespace(*u)).map_or(start, |i| i + 1);
    lower_units(&units[start..end])
}

/// The canonical grammar `^[a-z0-9](?:[a-z0-9_.-]{1,62}[a-z0-9])?$`.
pub(crate) fn canonical_username(units: &[u16]) -> bool {
    let edge = |u: u16| matches!(u, 0x61..=0x7A | 0x30..=0x39);
    let inner = |u: u16| edge(u) || matches!(u, 0x5F | 0x2E | 0x2D);
    match units {
        [only] => edge(*only),
        [first, middle @ .., last] if (1..=62).contains(&middle.len()) => {
            edge(*first) && edge(*last) && middle.iter().all(|u| inner(*u))
        }
        _ => false,
    }
}

/// `validateUsername`: the grammar applied to the normalization.
pub(crate) fn valid_username(input: &CredentialText) -> bool {
    canonical_username(&normalize_username(input))
}

/// The stored canonical form of a valid username.
pub(crate) fn username_string(normalized: &[u16]) -> Option<String> {
    canonical_username(normalized).then(|| normalized.iter().map(|u| char::from(*u as u8)).collect())
}

/// Why a newly supplied password is refused, in `validateNewPassword` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PasswordProblem {
    /// Not a string, or fewer than twelve UTF-16 code units.
    TooShort,
    /// Starts or ends with a JavaScript `\s` character.
    EdgeWhitespace,
    /// Not exactly (`===`) its confirmation.
    Mismatch,
}

pub(crate) const MIN_PASSWORD_UNITS: usize = 12;

/// `validateNewPassword`: every problem, in its order. Only newly supplied
/// passwords are validated; an existing credential is verified as it is.
pub(crate) fn new_password_problems(password: &CredentialText, confirmation: &CredentialText) -> Vec<PasswordProblem> {
    let mut problems = Vec::new();
    match password.units() {
        None => problems.push(PasswordProblem::TooShort),
        Some(units) => {
            if units.len() < MIN_PASSWORD_UNITS {
                problems.push(PasswordProblem::TooShort);
            }
            if units.first().is_some_and(|u| js_whitespace(*u)) || units.last().is_some_and(|u| js_whitespace(*u)) {
                problems.push(PasswordProblem::EdgeWhitespace);
            }
        }
    }
    if !password.strictly_equals(confirmation) {
        problems.push(PasswordProblem::Mismatch);
    }
    problems
}

/// The length of Node's UTF-8 encoding of `units`: an unpaired surrogate
/// becomes U+FFFD (three bytes).
pub(crate) fn utf8_len(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied())
        .map(|decoded| decoded.map_or(3, char::len_utf8))
        .sum()
}

/// Node's UTF-8 encoding of a JavaScript string, into a buffer cleared on
/// release.
pub(crate) fn utf8_bytes(units: &[u16]) -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(utf8_len(units)));
    for decoded in char::decode_utf16(units.iter().copied()) {
        let c = decoded.unwrap_or(char::REPLACEMENT_CHARACTER);
        let mut buffer = [0u8; 4];
        bytes.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
        buffer.fill(0);
    }
    bytes
}

/// `Buffer.from(text, 'base64')` for a string of UTF-16 code units: both
/// alphabets; any other unit skipped; decoding ends at `=` or the end; a
/// trailing partial group yields what its sextets complete. Each unit is
/// read as its low byte, as Node's decoder reads a two-byte string. The
/// output is bounded by `base64ByteLength`, and its buffer holds exactly
/// what is emitted: a permissive field of mostly skipped units allocates
/// only its decoded bytes, never its encoded bound.
#[cfg(test)]
pub(crate) fn node_base64(units: &[u16]) -> Zeroizing<Vec<u8>> {
    let equals = |i: usize| units.get(i) == Some(&u16::from(b'='));
    let capacity = base64_capacity(units.len(), |i| equals(i));
    let emitted = base64_walk(units.iter().copied(), capacity, |_| {});
    let mut out = Zeroizing::new(Vec::with_capacity(emitted));
    base64_walk(units.iter().copied(), capacity, |byte| out.push(byte));
    out
}

/// [`node_base64`] of `text`'s UTF-16 units, read from `text` in place: no
/// copy of its units is made, and the output holds exactly what is emitted.
fn node_base64_text(text: &str) -> Zeroizing<Vec<u8>> {
    let (emitted, capacity) = node_base64_len(text);
    let mut out = Zeroizing::new(Vec::with_capacity(emitted));
    base64_walk(text.encode_utf16(), capacity, |byte| out.push(byte));
    out
}

/// What [`node_base64`] would decode `text`'s UTF-16 units to, counted
/// without allocating: the bytes emitted and the decoder's bound.
fn node_base64_len(text: &str) -> (usize, usize) {
    let units = text.encode_utf16().count();
    // The bound looks only at the last unit and, when that is `=`, the one
    // before it. `=` is one unit and one byte, so while the units looked at
    // are `=` they align with the last bytes.
    let bytes = text.as_bytes();
    let capacity = base64_capacity(units, |i| match units - 1 - i {
        0 => bytes.last() == Some(&b'='),
        1 => bytes.len() >= 2 && bytes[bytes.len() - 1] == b'=' && bytes[bytes.len() - 2] == b'=',
        _ => false,
    });
    (base64_walk(text.encode_utf16(), capacity, |_| {}), capacity)
}

/// `base64ByteLength`: the decoder's output bound for `length` units, of
/// which `equals(i)` tells whether unit `i` is `=`.
fn base64_capacity(length: usize, equals: impl Fn(usize) -> bool) -> usize {
    let mut length = length;
    if length > 0 && equals(length - 1) {
        length -= 1;
    }
    if length > 1 && equals(length - 1) {
        length -= 1;
    }
    (length * 3) >> 2
}

/// Node's decoding walk over `units`, emitting at most `capacity` bytes;
/// the number emitted.
fn base64_walk(units: impl Iterator<Item = u16>, capacity: usize, mut emit: impl FnMut(u8)) -> usize {
    let mut emitted = 0;
    let mut sextets = [0u8; 4];
    let mut held = 0;
    for unit in units {
        let byte = unit as u8;
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        sextets[held] = value;
        held += 1;
        let byte = match held {
            2 => (sextets[0] << 2) | (sextets[1] >> 4),
            3 => ((sextets[1] & 0x0F) << 4) | (sextets[2] >> 2),
            4 => ((sextets[2] & 0x03) << 6) | sextets[3],
            _ => continue,
        };
        if emitted >= capacity {
            break;
        }
        emit(byte);
        emitted += 1;
        if held == 4 {
            held = 0;
        }
    }
    sextets.fill(0);
    emitted
}

/// OpenSSL's `SCRYPT_PR_MAX`.
const PR_MAX: u64 = (1 << 30) - 1;
/// The `maxmem` the outgoing Node.js authentication derived every stored
/// credential under.
pub(crate) const NODE_MAXMEM: u64 = 64 * 1024 * 1024;

/// Why Node refuses an encoded credential's parameters at derivation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParameterRefusal {
    /// `N`, `r` or `p` is not an unsigned 32-bit integer (`validateUint32`).
    NotUint32,
    /// `N` is not a power of two of at least 2.
    Cost,
    /// OpenSSL's `p * r`, `N < 2^(16 r)`, size or `maxmem` limits, the last
    /// being `128 * r * (N + p + 2)` within 64 MiB.
    Memory,
}

/// Validated scrypt parameters, within every Node and OpenSSL limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cost {
    pub(crate) n: u64,
    pub(crate) r: u32,
    pub(crate) p: u32,
}

impl Cost {
    /// The current writer's parameters.
    pub(crate) const WRITER: Cost = Cost { n: 16384, r: 8, p: 1 };

    /// OpenSSL's scrypt parameter checks with Node's limits: each value an
    /// unsigned 32-bit integer and `maxmem` 64 MiB. Never overflows.
    pub(crate) fn admit(n: u64, r: u64, p: u64) -> Result<Cost, ParameterRefusal> {
        let max = u64::from(u32::MAX);
        if n > max || r > max || p > max {
            return Err(ParameterRefusal::NotUint32);
        }
        if r == 0 || p == 0 || n < 2 || !n.is_power_of_two() {
            return Err(ParameterRefusal::Cost);
        }
        if p > PR_MAX / r {
            return Err(ParameterRefusal::Memory);
        }
        if 16 * r <= 63 && n >= 1 << (16 * r) {
            return Err(ParameterRefusal::Memory);
        }
        let b_len = p * 128 * r;
        if b_len > i32::MAX as u64 {
            return Err(ParameterRefusal::Memory);
        }
        if n + 2 > (u64::MAX / 128) / r {
            return Err(ParameterRefusal::Memory);
        }
        let v_len = 128 * r * (n + 2);
        if b_len > u64::MAX - v_len || b_len + v_len > NODE_MAXMEM {
            return Err(ParameterRefusal::Memory);
        }
        Ok(Cost { n, r: r as u32, p: p as u32 })
    }

    /// The bytes RustCrypto's sequential scrypt allocates for its working
    /// buffers: `B` (`128 r p`), `V` (`128 r N`) and `T` (`128 r`).
    pub(crate) fn working_bytes(self) -> u64 {
        128 * u64::from(self.r) * (self.n + u64::from(self.p) + 1)
    }
}

/// An encoded credential as Node reads it.
pub(crate) enum Encoded {
    /// Accepted and derivable.
    Usable { cost: Cost, salt: Zeroizing<Vec<u8>>, key: Zeroizing<Vec<u8>> },
    /// Not the accepted form (`isValidPasswordHash` false): never verifies.
    Invalid,
    /// The accepted form, with parameters Node refuses at derivation: never
    /// verifies.
    Refused(ParameterRefusal),
    /// The accepted form with a key field decoding to zero bytes: refused
    /// as unusable here, where Node would accept every password.
    EmptyKey,
}

impl fmt::Debug for Encoded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Encoded::Usable { cost, key, .. } => {
                f.debug_struct("Usable").field("cost", cost).field("key_len", &key.len()).finish_non_exhaustive()
            }
            Encoded::Invalid => f.write_str("Invalid"),
            Encoded::Refused(refusal) => f.debug_tuple("Refused").field(refusal).finish(),
            Encoded::EmptyKey => f.write_str("EmptyKey"),
        }
    }
}

/// `^[1-9]\d*$`, read as `Number` and checked as `validateUint32` reads it:
/// any value beyond `u64` is beyond `u32` as well.
fn decimal(field: &str) -> Option<u64> {
    let bytes = field.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() || bytes[0] == b'0' || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(field.parse::<u64>().unwrap_or(u64::MAX))
}

/// The six `$`-separated fields of the accepted form, without allocating:
/// the parameters and the salt and key fields.
fn fields(encoded: &str) -> Option<(u64, u64, u64, &str, &str)> {
    let mut parts = encoded.split('$');
    let mut next = || parts.next();
    let (algorithm, n, r, p, salt, key) = (next()?, next()?, next()?, next()?, next()?, next()?);
    if next().is_some() || algorithm != "scrypt" || salt.is_empty() || key.is_empty() {
        return None;
    }
    Some((decimal(n)?, decimal(r)?, decimal(p)?, salt, key))
}

/// What [`decode`] would find, established without allocating: the sizes
/// of what decoding and derivation hold, for sizing before anything is
/// materialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inspected {
    /// The bytes decoding emits, and allocates, for the salt and the key.
    Usable { cost: Cost, salt: usize, key: usize },
    Invalid,
    Refused(ParameterRefusal),
    EmptyKey,
}

pub(crate) fn inspect(encoded: &str) -> Inspected {
    let Some((n, r, p, salt, key)) = fields(encoded) else { return Inspected::Invalid };
    let (key, _) = node_base64_len(key);
    if key == 0 {
        return Inspected::EmptyKey;
    }
    let (salt, _) = node_base64_len(salt);
    match Cost::admit(n, r, p) {
        Ok(cost) => Inspected::Usable { cost, salt, key },
        Err(refusal) => Inspected::Refused(refusal),
    }
}

/// [`node_base64_len`] of a field read one character at a time: the bytes
/// emitted and the decoder's bound, from counters alone.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Base64Count {
    units: usize,
    /// What the walk emits before any bound applies; the bound only cuts it
    /// short, so the bounded count is the smaller of the two.
    walked: usize,
    held: u8,
    /// An `=` unit ended the walk.
    stopped: bool,
    /// Whether the last character, and the one before it, is `=`.
    last: bool,
    before_last: bool,
}

impl Base64Count {
    pub(crate) fn push(&mut self, c: char) {
        let mut units = [0u16; 2];
        for &unit in c.encode_utf16(&mut units).iter() {
            self.units += 1;
            if self.stopped {
                continue;
            }
            match unit as u8 {
                b'=' => self.stopped = true,
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'-' | b'/' | b'_' => {
                    self.held += 1;
                    if self.held >= 2 {
                        self.walked += 1;
                    }
                    if self.held == 4 {
                        self.held = 0;
                    }
                }
                _ => {}
            }
        }
        self.before_last = self.last;
        self.last = c == '=';
    }

    /// The bytes emitted and the decoder's bound.
    pub(crate) fn finish(&self) -> (usize, usize) {
        let (last, before_last) = (self.last, self.before_last);
        let capacity = base64_capacity(self.units, |i| match self.units - 1 - i {
            0 => last,
            1 => last && before_last,
            _ => false,
        });
        (self.walked.min(capacity), capacity)
    }
}

/// [`inspect`] of an encoded credential read one character at a time, for
/// sizing a credential held inside a larger record without materializing
/// it: the same fields, parameters and decoded lengths, and the encoded
/// form's UTF-8 length. It keeps only counters, three saturating parameters
/// and whether the algorithm field still reads `scrypt`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Inspection {
    /// The `$`-separated field being read: 0 to 5, then too many.
    field: usize,
    /// Characters of the current field.
    length: usize,
    /// The algorithm field is not `scrypt`.
    algorithm_differs: bool,
    parameters: [u64; 3],
    /// A parameter is not `^[1-9]\d*$`, or the salt or key field is empty.
    malformed: bool,
    salt: Base64Count,
    key: Base64Count,
    bytes: usize,
}

impl Inspection {
    pub(crate) fn push(&mut self, c: char) {
        self.bytes = self.bytes.saturating_add(c.len_utf8());
        if c == '$' {
            self.end_field();
            self.field = self.field.saturating_add(1);
            self.length = 0;
            return;
        }
        match self.field {
            0 => {
                if !c.is_ascii() || "scrypt".as_bytes().get(self.length) != Some(&(c as u8)) {
                    self.algorithm_differs = true;
                }
            }
            1..=3 => {
                let parameter = &mut self.parameters[self.field - 1];
                match c {
                    '0' if self.length == 0 => self.malformed = true,
                    '0'..='9' => *parameter = parameter.saturating_mul(10).saturating_add(u64::from(c as u8 - b'0')),
                    _ => self.malformed = true,
                }
            }
            4 => self.salt.push(c),
            5 => self.key.push(c),
            _ => {}
        }
        self.length = self.length.saturating_add(1);
    }

    pub(crate) fn push_str(&mut self, text: &str) {
        text.chars().for_each(|c| self.push(c));
    }

    fn end_field(&mut self) {
        match self.field {
            0 if self.length != "scrypt".len() => self.algorithm_differs = true,
            1..=5 if self.length == 0 => self.malformed = true,
            _ => {}
        }
    }

    /// What [`inspect`] finds for the characters pushed, and their UTF-8
    /// length.
    pub(crate) fn finish(mut self) -> (Inspected, usize) {
        self.end_field();
        if self.field != 5 || self.algorithm_differs || self.malformed {
            return (Inspected::Invalid, self.bytes);
        }
        let (key, _) = self.key.finish();
        if key == 0 {
            return (Inspected::EmptyKey, self.bytes);
        }
        let (salt, _) = self.salt.finish();
        let [n, r, p] = self.parameters;
        let inspected = match Cost::admit(n, r, p) {
            Ok(cost) => Inspected::Usable { cost, salt, key },
            Err(refusal) => Inspected::Refused(refusal),
        };
        (inspected, self.bytes)
    }
}

/// Reads `encoded` as `isValidPasswordHash` and `verifyPassword` do. It
/// holds only the decoded salt and key, each allocated at exactly the size
/// [`inspect`] reports.
pub(crate) fn decode(encoded: &str) -> Encoded {
    let Some((n, r, p, salt, key)) = fields(encoded) else { return Encoded::Invalid };
    let key = node_base64_text(key);
    if key.is_empty() {
        return Encoded::EmptyKey;
    }
    match Cost::admit(n, r, p) {
        Ok(cost) => Encoded::Usable { cost, salt: node_base64_text(salt), key },
        Err(refusal) => Encoded::Refused(refusal),
    }
}

/// What one credential computation needs, computed before anything of it is
/// allocated. The authority reserves it, with the child process's measured
/// allowance, as [`crate::jobs::resources::Resource::CredentialComputations`]
/// before the child is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Need {
    /// RustCrypto's scrypt working buffers ([`Cost::working_bytes`]).
    pub(crate) kdf_working: u64,
    /// The password's UTF-8 conversion.
    pub(crate) conversion: u64,
    /// The derived output.
    pub(crate) output: u64,
    /// What the computation already holds while it runs: its request, the
    /// credential input, decoded salt and expected key.
    pub(crate) retained: u64,
}

impl Need {
    /// The bytes the computation allocates while deriving.
    pub(crate) fn allocated(self) -> u64 {
        self.kdf_working + self.conversion + self.output
    }

    pub(crate) fn total(self) -> u64 {
        self.allocated() + self.retained
    }
}

/// A prepared verification of a password against an encoded credential:
/// everything it needs, owned, without any database or connection.
pub(crate) struct Verifier {
    password: CredentialText,
    encoded: Encoded,
}

/// What verifying a password established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verified {
    Match,
    Mismatch,
    /// The stored credential cannot verify anything ([`Encoded`] other than
    /// `Usable`), or the input is not a string.
    Unusable,
}

impl Verifier {
    pub(crate) fn new(password: CredentialText, encoded: &str) -> Verifier {
        Verifier { password, encoded: decode(encoded) }
    }

    /// Derives with the credential's own parameters and decoded key length
    /// and compares in constant time. Runs in the computation child, whose
    /// need the authority reserved before creating it.
    pub(crate) fn verify(self) -> Verified {
        let (cost, salt, key) = match &self.encoded {
            Encoded::Usable { cost, salt, key } => (*cost, salt, key),
            _ => return Verified::Unusable,
        };
        let Some(units) = self.password.units() else { return Verified::Unusable };
        let password = utf8_bytes(units);
        let mut actual = Zeroizing::new(vec![0u8; key.len()]);
        derive(&password, salt, cost, &mut actual);
        let equal = ctutils::CtEq::ct_eq(actual.as_slice(), key.as_slice()).to_bool();
        if equal { Verified::Match } else { Verified::Mismatch }
    }
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Verifier").field("encoded", &self.encoded).finish_non_exhaustive()
    }
}

/// scrypt over validated parameters into `output` (never empty).
fn derive(password: &[u8], salt: &[u8], cost: Cost, output: &mut [u8]) {
    let params = scrypt::Params::new(cost.n.trailing_zeros() as u8, cost.r, cost.p)
        .expect("parameters within Node's limits are within RustCrypto's");
    scrypt::scrypt(password, salt, &params, output).expect("a non-empty output within RustCrypto's limit");
}

pub(crate) const SALT_BYTES: usize = 16;
pub(crate) const KEY_BYTES: usize = 64;

/// A newly supplied password prepared for hashing with the writer's
/// parameters.
pub(crate) struct Hasher {
    password: CredentialText,
}

impl Hasher {
    /// Only for a password that passed [`new_password_problems`].
    pub(crate) fn new(password: CredentialText) -> Hasher {
        Hasher { password }
    }

    /// The need of hashing a password of `units` UTF-16 units whose UTF-8
    /// conversion takes `conversion` bytes.
    pub(crate) fn need_for_counts(units: usize, conversion: u64) -> Need {
        Need {
            kdf_working: Cost::WRITER.working_bytes(),
            conversion,
            output: (KEY_BYTES + SALT_BYTES) as u64 + encoded_len() as u64,
            retained: (units * 2) as u64,
        }
    }

    /// `hashPassword`: `scrypt$16384$8$1$<salt>$<key>` with a fresh 16-byte
    /// salt and a 64-byte key, both standard padded Base64.
    pub(crate) fn hash(self) -> Result<Zeroizing<String>, RandomError> {
        let units = self.password.units().unwrap_or(&[]);
        let mut salt = Zeroizing::new([0u8; SALT_BYTES]);
        secrets::fill_random(salt.as_mut_slice())?;
        let password = utf8_bytes(units);
        let mut key = Zeroizing::new([0u8; KEY_BYTES]);
        derive(&password, salt.as_slice(), Cost::WRITER, key.as_mut_slice());
        Ok(encode(Cost::WRITER, salt.as_slice(), key.as_slice()))
    }
}

impl fmt::Debug for Hasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hasher(..)")
    }
}

pub(crate) const fn encoded_len() -> usize {
    "scrypt$16384$8$1$$".len() + SALT_BYTES.div_ceil(3) * 4 + KEY_BYTES.div_ceil(3) * 4
}

/// The encoded form `scrypt$N$r$p$salt$key`.
pub(crate) fn encode(cost: Cost, salt: &[u8], key: &[u8]) -> Zeroizing<String> {
    let engine = base64::engine::general_purpose::STANDARD;
    let mut encoded = Zeroizing::new(String::with_capacity(encoded_len()));
    encoded.push_str(&format!("scrypt${}${}${}$", cost.n, cost.r, cost.p));
    engine.encode_string(salt, &mut encoded);
    encoded.push('$');
    engine.encode_string(key, &mut encoded);
    encoded
}
