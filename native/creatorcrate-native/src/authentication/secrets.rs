//! Authentication secrets in their existing representations (NAA-WP3-D02),
//! from the kernel's random source, and the HMAC-SHA256 and HKDF-SHA256
//! primitives the outgoing implementation keys with them.
//!
//! - session secret: 32 random bytes as 64 lowercase hexadecimal characters
//!   (`generateSessionSecret`);
//! - raw session token: 32 random bytes as unpadded Base64url
//!   (`generateSessionToken`);
//! - session identifier: lowercase hexadecimal HMAC-SHA256 of the token,
//!   keyed by the session secret's text (`hashSessionToken`);
//! - session CSRF secret: 32 independent random bytes as unpadded Base64url
//!   (`generateCsrfSecret`), its token HMAC-SHA256 of `csrf` keyed by the
//!   secret's text (`deriveCsrfToken`);
//! - persistent pepper: kept exactly as stored, 64 lowercase hexadecimal
//!   characters. Node keys HMAC with its text (disabled-mode CSRF tokens)
//!   and HKDF with its decoded 32 bytes (creation-operation keys).
//!
//! The primitives stay private to the authentication module: the
//! fixed-purpose CSRF and ownership derivations are [`super::security`]
//! (NAA-WP5-A), request-bound authorization belongs to NAA-WP5-C, and
//! nothing here signs arbitrary data or hands out a managed secret.

use std::fmt;

use base64::Engine as _;
use hmac::{KeyInit as _, Mac as _};
use rustix::io::Errno;
use rustix::rand::{GetRandomFlags, getrandom};
use zeroize::Zeroizing;

/// The kernel's random source failed; nothing weaker replaces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RandomError(pub(crate) Errno);

/// Fills `buffer` completely from `getrandom(2)` (blocking until the kernel
/// pool is initialized, never `GRND_INSECURE`), resuming after a partial
/// fill or an interruption.
pub(crate) fn fill_random(buffer: &mut [u8]) -> Result<(), RandomError> {
    #[cfg(test)]
    if super::service_tests::fault::take(super::service_tests::fault::Fault::RandomFails) {
        return Err(RandomError(Errno::NOSYS));
    }
    let mut filled = 0;
    while filled < buffer.len() {
        match getrandom(&mut buffer[filled..], GetRandomFlags::empty()) {
            Ok(0) => return Err(RandomError(Errno::IO)),
            Ok(count) => filled += count,
            Err(Errno::INTR) => {}
            Err(errno) => return Err(RandomError(errno)),
        }
    }
    Ok(())
}

pub(crate) const SECRET_BYTES: usize = 32;

fn random() -> Result<Zeroizing<[u8; SECRET_BYTES]>, RandomError> {
    let mut bytes = Zeroizing::new([0u8; SECRET_BYTES]);
    fill_random(bytes.as_mut_slice())?;
    Ok(bytes)
}

pub(crate) fn lower_hex(bytes: &[u8]) -> Zeroizing<String> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = Zeroizing::new(String::with_capacity(bytes.len() * 2));
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0F)]));
    }
    text
}

pub(crate) fn base64url(bytes: &[u8]) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::new());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode_string(bytes, &mut text);
    text
}

/// A secret text value; `Debug` reveals nothing and the text is cleared on
/// release.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SecretText(Zeroizing<String>);

impl SecretText {
    pub(crate) fn new(text: Zeroizing<String>) -> SecretText {
        SecretText(text)
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretText(..)")
    }
}

/// A fresh session secret: 64 lowercase hexadecimal characters.
pub(crate) fn session_secret() -> Result<SecretText, RandomError> {
    Ok(SecretText(lower_hex(random()?.as_slice())))
}

/// A fresh persistent pepper in its stored form: 64 lowercase hexadecimal
/// characters of 32 random bytes, as the outgoing implementation generates
/// `csrfPepper`.
pub(crate) fn pepper() -> Result<SecretText, RandomError> {
    Ok(SecretText(lower_hex(random()?.as_slice())))
}

/// A fresh raw session token: unpadded Base64url of 32 bytes.
pub(crate) fn session_token() -> Result<SecretText, RandomError> {
    Ok(SecretText(base64url(random()?.as_slice())))
}

/// A fresh session CSRF secret: unpadded Base64url of 32 bytes.
pub(crate) fn csrf_secret() -> Result<SecretText, RandomError> {
    Ok(SecretText(base64url(random()?.as_slice())))
}

/// HMAC-SHA256 (`crypto.createHmac('sha256', key)`, a string key being its
/// UTF-8 bytes).
pub(super) fn hmac_sha256(key: &[u8], data: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data);
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

/// HKDF-SHA256 (`crypto.hkdfSync('sha256', ikm, salt, info, okm.len())`).
/// Refused, as Node refuses it, beyond 255 hash lengths of output.
pub(super) fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8], okm: &mut [u8]) -> Result<(), ()> {
    hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), ikm).expand(info, okm).map_err(|_| ())
}

/// The session identifier of `token` under `session_secret`: the lowercase
/// hexadecimal HMAC-SHA256 of the token's text keyed by the secret's text.
pub(crate) fn session_id(token: &str, session_secret: &str) -> String {
    let digest = hmac_sha256(session_secret.as_bytes(), token.as_bytes());
    let id = lower_hex(digest.as_slice());
    String::from(id.as_str())
}

/// `deriveCsrfToken`: the session CSRF token derived from its secret.
pub(super) fn csrf_token(csrf_secret: &str) -> Zeroizing<String> {
    lower_hex(hmac_sha256(csrf_secret.as_bytes(), b"csrf").as_slice())
}

/// The persistent pepper's two interpretations.
pub(super) mod pepper {
    use zeroize::Zeroizing;

    /// The HMAC key Node uses: the stored text itself.
    pub(in super::super) fn text_key(pepper: &str) -> &[u8] {
        pepper.as_bytes()
    }

    /// The HKDF input Node uses: `Buffer.from(pepper, 'hex')`, the 32
    /// decoded bytes of a valid stored pepper. `None` for anything that is
    /// not 64 lowercase hexadecimal characters (the stored form).
    pub(in super::super) fn decoded(pepper: &str) -> Option<Zeroizing<[u8; 32]>> {
        let digits = pepper.as_bytes();
        if digits.len() != 64 {
            return None;
        }
        let value = |d: u8| match d {
            b'0'..=b'9' => Some(d - b'0'),
            b'a'..=b'f' => Some(d - b'a' + 10),
            _ => None,
        };
        let mut out = Zeroizing::new([0u8; 32]);
        for (i, pair) in digits.chunks(2).enumerate() {
            out[i] = (value(pair[0])? << 4) | value(pair[1])?;
        }
        Some(out)
    }
}
