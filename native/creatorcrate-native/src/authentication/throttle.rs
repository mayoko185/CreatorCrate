//! Native login throttling, as the outgoing implementation throttles
//! (`src/auth/login-throttle.js`, NAA-D11): one record per normalized
//! username and normalized client address; a failure delays the next
//! attempt by 1, 2, 4, 8, 16 and then 30 seconds; a record lives ten minutes
//! from its last failure; at most 512 records, the oldest by insertion (a
//! failure re-inserts its record) evicted first; a successful login removes
//! its record; an attempt refused as limited adds no failure. The record
//! limit bounds this working state only; it limits no session. A record
//! keeps a fixed-size digest of its key ([`Key`]), not the key's units, so
//! the records' bytes are bounded as well, whatever the inputs' lengths.
//!
//! Node checks, verifies and records within one synchronous turn, so
//! attempts on one key never interleave. Here verification takes long and
//! runs in a child process, so an attempt first claims its key
//! ([`LoginThrottle::claim`]) for its accepted operation's identity. A
//! later attempt on the same key does not wait: it is told the key is
//! contended and stays a pending operation of the authority, holding
//! nothing, until the earlier claim is settled; then it checks. Attempts on
//! other keys proceed at once. Only the claim's owner can record its
//! failure or success or abandon it, and the claim stays with that
//! operation through an uncertain issuance and its reconciliation. A claim
//! is one entry per key: no limit beyond the authority's admission is
//! introduced.

use std::fmt;
use std::sync::Arc;

use super::credentials::{CredentialText, normalize_username};

pub(crate) const WINDOW_MS: i64 = 10 * 60 * 1000;
pub(crate) const BASE_DELAY_MS: i64 = 1000;
pub(crate) const MAX_DELAY_MS: i64 = 30 * 1000;
pub(crate) const MAX_RECORDS: usize = 512;

/// Milliseconds since the Unix epoch, as `Date.now` gives them.
pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub(crate) fn system_clock() -> Clock {
    Arc::new(|| match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_millis()).unwrap_or(i64::MAX),
    })
}

/// `net.isIP` for IPv4: four decimal octets, no leading zeros.
fn ipv4(text: &str) -> bool {
    let octets: Vec<&str> = text.split('.').collect();
    octets.len() == 4
        && octets.iter().all(|o| {
            !o.is_empty()
                && o.len() <= 3
                && o.bytes().all(|b| b.is_ascii_digit())
                && (o.len() == 1 || !o.starts_with('0'))
                && o.parse::<u16>().is_ok_and(|v| v <= 255)
        })
}

/// `net.isIP` for IPv6, as Node's expression accepts it: groups of one to
/// four hexadecimal digits, a final IPv4 address counting as two groups;
/// eight groups, or at most seven around one `::`; an optional zone of
/// `[0-9A-Za-z.:-]` characters.
fn ipv6(text: &str) -> bool {
    let address = match text.split_once('%') {
        Some((address, zone)) => {
            if zone.is_empty() || !zone.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-')) {
                return false;
            }
            address
        }
        None => text,
    };
    let group = |g: &str| (1..=4).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_hexdigit());
    // Groups of a part, the last allowed to be an IPv4 address; `None` if
    // malformed.
    let count = |part: &str, v4_last: bool| -> Option<usize> {
        if part.is_empty() {
            return Some(0);
        }
        let groups: Vec<&str> = part.split(':').collect();
        let mut total = 0;
        for (i, g) in groups.iter().enumerate() {
            if group(g) {
                total += 1;
            } else if v4_last && i == groups.len() - 1 && ipv4(g) {
                total += 2;
            } else {
                return None;
            }
        }
        Some(total)
    };
    match address.split_once("::") {
        None => count(address, true) == Some(8),
        Some((head, tail)) => {
            if tail.contains("::") || tail.starts_with(':') || head.ends_with(':') {
                return false;
            }
            match (count(head, false), count(tail, true)) {
                (Some(h), Some(t)) => h + t <= 7,
                _ => false,
            }
        }
    }
}

/// `net.isIP(text) !== 0`.
pub(crate) fn is_ip(text: &str) -> bool {
    ipv4(text) || ipv6(text)
}

/// `normalizeAddress`.
pub(crate) fn normalize_address(value: Option<&str>) -> String {
    let Some(value) = value else { return "unknown".to_owned() };
    let units: Vec<u16> = value.encode_utf16().collect();
    let trimmed = CredentialText::from_units(units);
    let units = trimmed.units().unwrap_or(&[]);
    let start = units.iter().position(|u| !super::credentials::js_whitespace(*u)).unwrap_or(units.len());
    let end = units.iter().rposition(|u| !super::credentials::js_whitespace(*u)).map_or(start, |i| i + 1);
    let candidate = String::from_utf16_lossy(&units[start..end]);
    if candidate.is_empty() {
        return "unknown".to_owned();
    }
    if let Some(rest) = candidate.strip_prefix("::ffff:")
        && is_ip(rest)
    {
        return rest.to_owned();
    }
    if is_ip(&candidate) { candidate } else { "unknown".to_owned() }
}

/// `getClientAddress`: with proxy trust, the first comma-separated entry of
/// the first `X-Forwarded-For` value when it is an address; otherwise the
/// socket's remote address, or the request's own address when the socket
/// reports none.
pub(crate) fn client_address(forwarded: Option<&str>, socket: Option<&str>, request_ip: Option<&str>, trust_proxy: bool) -> String {
    if trust_proxy && let Some(first) = forwarded {
        let address = normalize_address(Some(first.split(',').next().unwrap_or("")));
        if address != "unknown" {
            return address;
        }
    }
    normalize_address(socket.filter(|s| !s.is_empty()).or(request_ip))
}

/// A throttle key: the SHA-256 digest of the normalized username's UTF-16
/// units, U+0000 and the normalized address (little-endian units). Two keys
/// are equal exactly when their units are (collisions are infeasible), as
/// Node's string keys are; the digest keeps what a record retains after its
/// operation fixed, however long the username, so the at most
/// [`MAX_RECORDS`] records hold a bounded number of bytes.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Key([u8; 32]);

impl Key {
    pub(crate) fn new(username: &CredentialText, address: &str) -> Key {
        use sha2::Digest as _;
        let mut units = normalize_username(username);
        units.push(0);
        units.extend(normalize_address(Some(address)).encode_utf16());
        let mut digest = sha2::Sha256::new();
        for unit in &units {
            digest.update(unit.to_le_bytes());
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest.finalize());
        Key(key)
    }

    /// A bound on the bytes [`Key::new`] holds and allocates for these
    /// inputs, computed without allocating: lowercasing at most triples a
    /// UTF-16 string, normalization of the address copies it at most twice
    /// beside its UTF-16 form, and both pass through intermediate copies.
    pub(crate) fn bound(username: &CredentialText, address: &str) -> u64 {
        let units = username.units().map_or(0, <[u16]>::len) as u64;
        let address = address.len() as u64;
        // Normalized username (three units per unit at most, plus the
        // separator), its trimming copy, the address's UTF-16 and two UTF-8
        // copies, all in two-byte units where applicable.
        2 * (units * 3 + 1) + 2 * units * 3 + 2 * address * 3 + 2 * address
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Record {
    failures: u64,
    available_at: i64,
    expires_at: i64,
}

/// The identity of the accepted operation that owns a claim (private to the
/// authentication authority, which assigns it).
pub(crate) type Owner = u64;

/// What claiming a key found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Claimed {
    /// The key is now held by the claiming operation; `Some` milliseconds
    /// until it admits an attempt when it is limited.
    Held { limited: Option<i64> },
    /// Another operation holds the key: the claimant stays pending, holding
    /// nothing, and tries again once that claim is settled.
    Contended,
}

/// The login throttle: one per authentication authority, owned by it.
/// Every change is made by the authority's own thread, so nothing here waits
/// or locks: a contended claim is answered at once and the owning operation
/// stays pending in the authority's state, never in a waiting call stack.
pub(crate) struct LoginThrottle {
    clock: Clock,
    /// In insertion order, oldest first.
    records: Vec<(Key, Record)>,
    /// Keys held by accepted operations, at most one holder per key.
    claims: Vec<(Key, Owner)>,
}

impl LoginThrottle {
    pub(crate) fn new(clock: Clock) -> LoginThrottle {
        LoginThrottle { clock, records: Vec::new(), claims: Vec::new() }
    }

    /// A throttle whose tables are allocated once, for [`MAX_RECORDS`]
    /// records (and the one a failure adds before pruning) and `claims`
    /// claims, so they never grow: [`LoginThrottle::standing_bytes`].
    pub(crate) fn with_capacity(clock: Clock, claims: usize) -> LoginThrottle {
        LoginThrottle { clock, records: Vec::with_capacity(MAX_RECORDS + 1), claims: Vec::with_capacity(claims) }
    }

    /// The bytes [`LoginThrottle::with_capacity`] allocates for `claims`.
    pub(crate) fn standing_bytes(claims: usize) -> u64 {
        ((MAX_RECORDS + 1) * std::mem::size_of::<(Key, Record)>() + claims * std::mem::size_of::<(Key, Owner)>()) as u64
    }

    fn prune(&mut self, now: i64) {
        self.records.retain(|(_, record)| record.expires_at > now);
        if self.records.len() > MAX_RECORDS {
            let excess = self.records.len() - MAX_RECORDS;
            self.records.drain(..excess);
        }
    }

    fn position(&self, key: &Key) -> Option<usize> {
        self.records.iter().position(|(k, _)| k == key)
    }

    fn holder(&self, key: &Key) -> Option<Owner> {
        self.claims.iter().find(|(k, _)| k == key).map(|(_, owner)| *owner)
    }

    /// Claims `key` for `owner` and checks it (`check`), or reports that
    /// another operation holds it. Claiming a key `owner` already holds
    /// checks it again.
    pub(crate) fn claim(&mut self, key: &Key, owner: Owner) -> Claimed {
        match self.holder(key) {
            Some(holder) if holder != owner => return Claimed::Contended,
            Some(_) => {}
            None => self.claims.push((key.clone(), owner)),
        }
        let now = (self.clock)();
        self.prune(now);
        let limited = self
            .position(key)
            .map(|i| self.records[i].1)
            .filter(|record| record.available_at > now)
            .map(|record| record.available_at - now);
        Claimed::Held { limited }
    }

    /// Whether `owner` holds `key`.
    pub(crate) fn holds(&self, key: &Key, owner: Owner) -> bool {
        self.holder(key) == Some(owner)
    }

    fn release(&mut self, key: &Key, owner: Owner) -> bool {
        match self.claims.iter().position(|(k, o)| k == key && *o == owner) {
            Some(i) => {
                self.claims.swap_remove(i);
                true
            }
            None => false,
        }
    }

    /// `recordFailure` by the holder of `key`, settling its claim: the delay
    /// and failure count. `None`, recording nothing, unless `owner` holds it.
    pub(crate) fn fail(&mut self, key: &Key, owner: Owner) -> Option<(i64, u64)> {
        if !self.release(key, owner) {
            return None;
        }
        let now = (self.clock)();
        self.prune(now);
        let previous = self.position(key).map(|i| self.records.remove(i).1);
        let failures = previous.map_or(1, |record| record.failures.saturating_add(1));
        let delay = if failures - 1 >= 5 { MAX_DELAY_MS } else { (BASE_DELAY_MS << (failures - 1)).min(MAX_DELAY_MS) };
        self.records.push((key.clone(), Record { failures, available_at: now + delay, expires_at: now + WINDOW_MS }));
        self.prune(now);
        Some((delay, failures))
    }

    /// `recordSuccess` by the holder of `key`, settling its claim. False,
    /// recording nothing, unless `owner` holds it.
    pub(crate) fn succeed(&mut self, key: &Key, owner: Owner) -> bool {
        if !self.release(key, owner) {
            return false;
        }
        if let Some(i) = self.position(key) {
            self.records.remove(i);
        }
        true
    }

    /// Settles `owner`'s claim of `key` without recording anything, as an
    /// exception ends an attempt in Node.
    pub(crate) fn abandon(&mut self, key: &Key, owner: Owner) -> bool {
        self.release(key, owner)
    }

    /// `size`.
    pub(crate) fn size(&mut self) -> usize {
        let now = (self.clock)();
        self.prune(now);
        self.records.len()
    }

    /// Claims held now.
    pub(crate) fn claims(&self) -> usize {
        self.claims.len()
    }

    /// The capacities of the record and claim tables.
    #[cfg(test)]
    pub(crate) fn capacities(&self) -> (usize, usize) {
        (self.records.capacity(), self.claims.capacity())
    }
}

impl fmt::Debug for LoginThrottle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginThrottle").field("claims", &self.claims.len()).finish_non_exhaustive()
    }
}
