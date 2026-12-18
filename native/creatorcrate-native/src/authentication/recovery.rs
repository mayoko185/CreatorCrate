//! The persistent pepper's recovery export (NAA-REC-D01 to D07 Option C;
//! NAA-WP7-A-D01 to D06): an operator-held, authenticated encryption of the
//! exact stored pepper, bound to its installation, from which a later,
//! separately authorized emergency recovery can restore the original pepper.
//! The authentication store stays the sole operational authority: nothing
//! here is read by ordinary operation, and opening an export authorizes no
//! change to any authority.
//!
//! - **Recovery key** ([`RecoveryKey`]): 32 bytes from `getrandom(2)`, fresh
//!   for every export and derived from nothing. Its only representation is
//!   the 94-byte key file `creatorcrate-recovery-key-v1:<64 lowercase hex>`
//!   and a line feed.
//! - **Export** ([`Export`]): one canonical JSON record of exactly the
//!   fields `format`, `version`, `installation`, `binding`, `salt`, `nonce`
//!   and `sealed`, in that order, and a line feed. `sealed` is the
//!   RFC 8439 ChaCha20-Poly1305 encryption of the 64 stored pepper bytes
//!   followed by its 16-byte tag, under the key HKDF-SHA256 derives from the
//!   recovery key and the export's own salt with the info
//!   `creatorcrate-pepper-recovery-v1`, with the export's own nonce and, as
//!   associated data, the record without `sealed` ([`Export::header`]).
//! - **Opening** ([`open`]) checks, in order: the record's form and version,
//!   the installation and binding against trusted lifecycle evidence, the
//!   key's form, authenticated decryption, the recovered pepper's form and
//!   its recomputed binding. Each failure is its own [`Refusal`], except that
//!   a wrong key and a modified record are one authentication failure: they
//!   cannot be told apart.
//!
//! Every secret is held in fixed storage cleared on release
//! ([`zeroize::Zeroizing`], the cipher's own `zeroize`). That covers
//! application-owned buffers only: copies the compiler leaves in registers or
//! on the stack, SQLite's pages, the kernel's page cache of written files and
//! swap are outside what the application can clear.
//!
//! The offline export command is [`export`]; its exclusive file publication
//! is [`publish`].

pub(crate) mod export;
mod publish;

#[cfg(test)]
pub(crate) use publish::{Material, fault};

use std::fmt;

use chacha20poly1305::aead::AeadInOut as _;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit as _};
use zeroize::Zeroizing;

use super::evidence::{self, Binding, Identity};
use super::secrets::{self, RandomError};
use super::store::PEPPER_LEN;

/// The export's format name.
const FORMAT: &str = "creatorcrate-pepper-recovery";
/// The one export format version this build reads and writes.
const VERSION: u64 = 1;
/// Larger than any valid export or key file, so that a read never loads an
/// arbitrary file.
pub(crate) const LIMIT: usize = evidence::LIMIT;
/// The HKDF info that separates the export key from every other use of a
/// recovery key's derivations.
const INFO: &[u8] = b"creatorcrate-pepper-recovery-v1";

const KEY_BYTES: usize = 32;
const SALT_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const SEALED_BYTES: usize = PEPPER_LEN + TAG_BYTES;

/// The key file's typed prefix, which keeps a key from being mistaken for
/// the pepper (also 64 hex digits).
const KEY_PREFIX: &[u8] = b"creatorcrate-recovery-key-v1:";
/// The exact size of a key file: prefix, 64 hex digits, line feed.
pub(crate) const KEY_FILE_BYTES: usize = KEY_PREFIX.len() + 2 * KEY_BYTES + 1;

/// The exact size of an export's associated data (its record without
/// `sealed` or the line feed) and of the whole export file.
pub(crate) const HEADER_BYTES: usize = 289;
pub(crate) const EXPORT_BYTES: usize = 462;

const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// A recovery key. Its `Debug` output reveals nothing.
pub(crate) struct RecoveryKey(Zeroizing<[u8; KEY_BYTES]>);

impl RecoveryKey {
    /// A fresh key from `getrandom(2)`; nothing weaker replaces it.
    pub(crate) fn generate() -> Result<RecoveryKey, RandomError> {
        let mut key = Zeroizing::new([0u8; KEY_BYTES]);
        secrets::fill_random(key.as_mut_slice())?;
        Ok(RecoveryKey(key))
    }

    /// The key file's exact contents, in fixed storage cleared on release.
    pub(crate) fn file(&self) -> Zeroizing<[u8; KEY_FILE_BYTES]> {
        let mut text = Zeroizing::new([0u8; KEY_FILE_BYTES]);
        text[..KEY_PREFIX.len()].copy_from_slice(KEY_PREFIX);
        for (i, byte) in self.0.iter().enumerate() {
            text[KEY_PREFIX.len() + 2 * i] = DIGITS[usize::from(byte >> 4)];
            text[KEY_PREFIX.len() + 2 * i + 1] = DIGITS[usize::from(byte & 0x0F)];
        }
        text[KEY_FILE_BYTES - 1] = b'\n';
        text
    }

    /// The key a key file holds: exactly the canonical form, nothing more.
    pub(crate) fn from_file(bytes: &[u8]) -> Option<RecoveryKey> {
        if bytes.len() != KEY_FILE_BYTES || !bytes.starts_with(KEY_PREFIX) || bytes[KEY_FILE_BYTES - 1] != b'\n' {
            return None;
        }
        let digits = &bytes[KEY_PREFIX.len()..KEY_FILE_BYTES - 1];
        let value = |d: u8| match d {
            b'0'..=b'9' => Some(d - b'0'),
            b'a'..=b'f' => Some(d - b'a' + 10),
            _ => None,
        };
        let mut key = Zeroizing::new([0u8; KEY_BYTES]);
        for (byte, pair) in key.iter_mut().zip(digits.chunks(2)) {
            *byte = (value(pair[0])? << 4) | value(pair[1])?;
        }
        Some(RecoveryKey(key))
    }

    /// The cipher of an export of `salt` under this key.
    fn cipher(&self, salt: &[u8; SALT_BYTES]) -> ChaCha20Poly1305 {
        let mut derived = Zeroizing::new([0u8; KEY_BYTES]);
        secrets::hkdf_sha256(self.0.as_slice(), salt, INFO, derived.as_mut_slice())
            .expect("HKDF-SHA256 yields 32 bytes");
        ChaCha20Poly1305::new(&(*derived).into())
    }
}

impl fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryKey(..)")
    }
}

/// A pepper recovered from an export, in fixed storage cleared on release.
pub(crate) struct RecoveredPepper(Zeroizing<[u8; PEPPER_LEN]>);

impl RecoveredPepper {
    /// The stored pepper text (64 lowercase hex digits: [`open`] accepts
    /// nothing else).
    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(self.0.as_slice()).unwrap_or_default()
    }

    /// Whether this is exactly `pepper`, compared in time independent of
    /// where they differ.
    pub(crate) fn matches(&self, pepper: &str) -> bool {
        pepper.len() == PEPPER_LEN && ctutils::CtEq::ct_eq(self.0.as_slice(), pepper.as_bytes()).to_bool()
    }
}

impl fmt::Debug for RecoveredPepper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveredPepper(..)")
    }
}

/// A sealed export. Nothing in it is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Export {
    pub(crate) installation: Identity,
    pub(crate) binding: Binding,
    salt: [u8; SALT_BYTES],
    nonce: [u8; NONCE_BYTES],
    sealed: [u8; SEALED_BYTES],
}

/// Why an export was not opened. Nothing here carries a secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Not exactly an export record of this format, or an authentic
    /// plaintext that is not a stored pepper.
    Malformed,
    /// An export of another format version.
    Unsupported,
    /// An export of another installation than the trusted evidence names.
    Foreign,
    /// An export whose binding differs from the trusted evidence's, or
    /// whose recovered pepper does not yield its binding.
    IncorrectBinding,
    /// A key file not exactly of the key form.
    MalformedKey,
    /// Authenticated decryption failed: a wrong key or a modified export,
    /// which cannot be told apart.
    Authentication,
    /// The export authentically holds a pepper of this installation whose
    /// binding trusted historical evidence names as declared irrecoverable
    /// and superseded (NAA-WP7-C-D09): it never reinstates that pepper.
    DeclaredLost,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refusal::Malformed => "the export is malformed",
            Refusal::Unsupported => "the export's format version is not supported",
            Refusal::Foreign => "the export belongs to another installation",
            Refusal::IncorrectBinding => "the export's pepper binding does not match the trusted lifecycle evidence",
            Refusal::MalformedKey => "the recovery key file is malformed",
            Refusal::Authentication => "authenticated decryption failed (a wrong recovery key or a modified export)",
            Refusal::DeclaredLost => "pepper-declared-lost: the export authentically holds a former pepper of this installation that the operator declared irrecoverable and replaced; it never reinstates that pepper",
        })
    }
}

/// What an export is opened against: the trusted lifecycle evidence's
/// installation identity and pepper binding, never the export's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Trusted {
    pub(crate) installation: Identity,
    pub(crate) binding: Binding,
}

fn push_hex(text: &mut String, bytes: &[u8]) {
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0F)]));
    }
}

impl Export {
    /// The associated data: the canonical record without `sealed` and
    /// without the line feed, [`HEADER_BYTES`] long.
    pub(crate) fn header(&self) -> String {
        let mut text = String::with_capacity(HEADER_BYTES);
        self.push_header(&mut text);
        text.push('}');
        text
    }

    fn push_header(&self, text: &mut String) {
        text.push_str("{\"format\":\"");
        text.push_str(FORMAT);
        text.push_str("\",\"version\":1,\"installation\":\"");
        push_hex(text, self.installation.bytes());
        text.push_str("\",\"binding\":\"");
        text.push_str(&self.binding.hex());
        text.push_str("\",\"salt\":\"");
        push_hex(text, &self.salt);
        text.push_str("\",\"nonce\":\"");
        push_hex(text, &self.nonce);
        text.push('"');
    }

    /// The canonical encoding, [`EXPORT_BYTES`] long: fixed field order, no
    /// insignificant whitespace, one terminating line feed.
    pub(crate) fn encode(&self) -> String {
        let mut text = String::with_capacity(EXPORT_BYTES);
        self.push_header(&mut text);
        text.push_str(",\"sealed\":\"");
        push_hex(&mut text, &self.sealed);
        text.push_str("\"}\n");
        text
    }

    /// Decodes `bytes` strictly: exactly the canonical encoding of a
    /// version-1 export. An integer version other than 1 is
    /// [`Refusal::Unsupported`]; anything else not canonical is
    /// [`Refusal::Malformed`].
    pub(crate) fn decode(bytes: &[u8]) -> Result<Export, Refusal> {
        if bytes.len() > LIMIT {
            return Err(Refusal::Malformed);
        }
        let fields = evidence::fields(bytes, |version| version == VERSION).map_err(|damage| match damage {
            evidence::Damage::Unsupported => Refusal::Unsupported,
            evidence::Damage::Malformed => Refusal::Malformed,
        })?;
        let field = |name: &str| fields.iter().find(|(key, _)| key == name).map(|(_, value)| value);
        match field("version") {
            Some(serde_json::Value::Number(n)) => match n.as_u64() {
                Some(VERSION) => {}
                Some(_) => return Err(Refusal::Unsupported),
                None => return Err(Refusal::Malformed),
            },
            _ => return Err(Refusal::Malformed),
        }
        let text = |name: &str| match field(name) {
            Some(serde_json::Value::String(value)) => Ok(value.as_str()),
            _ => Err(Refusal::Malformed),
        };
        if fields.len() != 7 || text("format")? != FORMAT {
            return Err(Refusal::Malformed);
        }
        let export = Export {
            installation: Identity::parse(text("installation")?).ok_or(Refusal::Malformed)?,
            binding: Binding::parse(text("binding")?).ok_or(Refusal::Malformed)?,
            salt: evidence::parse_hex(text("salt")?).ok_or(Refusal::Malformed)?,
            nonce: evidence::parse_hex(text("nonce")?).ok_or(Refusal::Malformed)?,
            sealed: evidence::parse_hex(text("sealed")?).ok_or(Refusal::Malformed)?,
        };
        if export.encode().as_bytes() != bytes {
            return Err(Refusal::Malformed);
        }
        Ok(export)
    }
}

/// Why an export could not be sealed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SealError {
    /// The pepper is not the stored form (64 lowercase hex digits).
    Pepper,
    Random(RandomError),
}

/// Seals the stored pepper text `pepper` of `installation` under `key` with
/// a fresh salt and nonce. The plaintext is exactly the stored text: nothing
/// is normalized, regenerated or replaced.
pub(crate) fn seal(pepper: &str, installation: Identity, key: &RecoveryKey) -> Result<Export, SealError> {
    let binding = Binding::compute(pepper, installation).ok_or(SealError::Pepper)?;
    let mut salt = [0u8; SALT_BYTES];
    let mut nonce = [0u8; NONCE_BYTES];
    secrets::fill_random(&mut salt).map_err(SealError::Random)?;
    secrets::fill_random(&mut nonce).map_err(SealError::Random)?;
    let mut export = Export { installation, binding, salt, nonce, sealed: [0; SEALED_BYTES] };
    let mut buffer = Zeroizing::new([0u8; SEALED_BYTES]);
    buffer[..PEPPER_LEN].copy_from_slice(pepper.as_bytes());
    let header = export.header();
    let tag = key
        .cipher(&export.salt)
        .encrypt_inout_detached(&export.nonce.into(), header.as_bytes(), (&mut buffer[..PEPPER_LEN]).into())
        .expect("ChaCha20-Poly1305 seals 64 bytes");
    buffer[PEPPER_LEN..].copy_from_slice(&tag);
    export.sealed = *buffer;
    Ok(export)
}

/// Opens the export file `export` with the key file `key` against `trusted`,
/// in the order of the module documentation. Only a completely opened export
/// yields its pepper.
pub(crate) fn open(export: &[u8], key: &[u8], trusted: &Trusted) -> Result<RecoveredPepper, Refusal> {
    let export = Export::decode(export)?;
    if export.installation != trusted.installation {
        return Err(Refusal::Foreign);
    }
    if !export.binding.matches(&trusted.binding) {
        return Err(Refusal::IncorrectBinding);
    }
    let key = RecoveryKey::from_file(key).ok_or(Refusal::MalformedKey)?;
    let mut buffer = Zeroizing::new([0u8; PEPPER_LEN]);
    buffer.copy_from_slice(&export.sealed[..PEPPER_LEN]);
    let tag: [u8; TAG_BYTES] = export.sealed[PEPPER_LEN..].try_into().expect("a 16-byte tag");
    key.cipher(&export.salt)
        .decrypt_inout_detached(&export.nonce.into(), export.header().as_bytes(), buffer.as_mut_slice().into(), &tag.into())
        .map_err(|_| Refusal::Authentication)?;
    let pepper = RecoveredPepper(buffer);
    if !pepper.as_str().bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) || pepper.as_str().len() != PEPPER_LEN {
        return Err(Refusal::Malformed);
    }
    match Binding::compute(pepper.as_str(), export.installation) {
        Some(binding) if binding.matches(&export.binding) => Ok(pepper),
        _ => Err(Refusal::IncorrectBinding),
    }
}

/// Whether the export file `export`, opened with the key file `key`,
/// authentically holds a pepper of `installation` whose recomputed binding
/// `superseded` names (NAA-WP7-C-D09). The export's own binding field
/// identifies nothing by itself: only authenticated decryption under it and
/// the binding recomputed from the decrypted pepper do. The recovered pepper
/// is cleared on return and nothing is reported of it.
pub(crate) fn declared_lost(export: &[u8], key: &[u8], installation: Identity, superseded: &dyn Fn(&Binding) -> bool) -> bool {
    let Ok(decoded) = Export::decode(export) else {
        return false;
    };
    if decoded.installation != installation {
        return false;
    }
    let trusted = Trusted { installation, binding: decoded.binding };
    match open(export, key, &trusted) {
        Ok(pepper) => Binding::compute(pepper.as_str(), installation).is_some_and(|binding| superseded(&binding)),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests;
