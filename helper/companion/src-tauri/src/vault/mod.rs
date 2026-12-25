//! The saved login in the password storage of the operating system.
//!
//! [`Vault`] is the only way to it. Whatever its callers have checked, it refuses an origin
//! that isn't `https`, incomplete credentials and entries that are too large, and hands a
//! [`CredentialStore`] nothing but a valid key with opaque bytes. That way every store,
//! including the ones for tests, is held to the same rules.
//!
//! Every call may block, for a few seconds on Linux, so none may run on the main thread.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;

use crate::credentials::{Credentials, Wiped};
use crate::origin::InstallOrigin;
use crate::paths::DATA_DIR_VAR;

#[cfg(test)]
pub mod fake;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod secret_service;
#[cfg(debug_assertions)]
mod stand_in;
#[cfg(target_os = "windows")]
mod windows;

/// An absolute path to the file that replaces the real storage. See [`Choice`].
const STAND_IN_VAR: &str = "CREATORCRATE_COMPANION_TEST_VAULT";

/// Of the encoded entry. This is what Windows allows. The same limit applies everywhere, so
/// that a login can't be saved on one system only.
const MAX_PAYLOAD: usize = 2560;
/// Longer than the longest host name with a scheme and a port.
const MAX_ORIGIN: usize = 512;
const PAYLOAD_VERSION: u8 = 1;
/// The version, and the length of the username.
const HEADER: usize = 1 + size_of::<u32>();

/// An encoded login.
pub type Payload = Wiped<Vec<u8>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum VaultStatus {
    Available,
    /// The user has to unlock it first. Companion never asks for that.
    Locked,
    /// There is no such storage, or it doesn't answer.
    Unavailable,
}

/// Contains nothing that a user entered or a system reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultError {
    InvalidOrigin,
    InvalidCredentials,
    TooLarge,
    Locked,
    Unavailable,
    /// There is an entry that Companion can't read.
    Corrupt,
    Failed,
}

impl VaultError {
    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidOrigin => "A login can only be saved for an https:// address.",
            Self::InvalidCredentials => "This login is incomplete, so it can’t be saved.",
            Self::TooLarge => "This login is too long to be saved.",
            Self::Locked => "This computer’s password storage is locked.",
            Self::Unavailable => "This computer’s password storage isn’t available.",
            Self::Corrupt => "The saved login can’t be read.",
            Self::Failed => "This computer’s password storage reported an error.",
        }
    }

    /// Whether [`Vault::save`] failing with this proves that it has written nothing.
    pub fn definitely_unwritten(self) -> bool {
        match self {
            // The login was refused before it reached the storage, or the storage refused it.
            Self::InvalidOrigin
            | Self::InvalidCredentials
            | Self::TooLarge
            | Self::Locked
            | Self::Unavailable => true,
            Self::Corrupt | Self::Failed => false,
        }
    }
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for VaultError {}

/// The canonical `https` origin that an entry belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VaultKey(String);

impl VaultKey {
    pub fn new(origin: &str) -> Result<Self, VaultError> {
        let parsed = InstallOrigin::parse(origin).map_err(|_| VaultError::InvalidOrigin)?;
        if !parsed.is_https() || parsed.to_string() != origin || origin.len() > MAX_ORIGIN {
            return Err(VaultError::InvalidOrigin);
        }
        Ok(Self(origin.to_owned()))
    }

    pub fn origin(&self) -> &str {
        &self.0
    }
}

/// Keeps at most one entry for each key.
pub trait CredentialStore: Send + Sync {
    /// Whether an entry could be saved now.
    fn status(&self) -> VaultStatus;
    fn load(&self, key: &VaultKey) -> Result<Option<Payload>, VaultError>;
    /// `Locked` and `Unavailable` mean that nothing was written. If that isn't certain, it
    /// has to be `Failed`. See [`VaultError::definitely_unwritten`].
    fn save(&self, key: &VaultKey, payload: &Payload) -> Result<(), VaultError>;
    /// An entry that doesn't exist counts as deleted, one that is locked doesn't.
    fn delete(&self, key: &VaultKey) -> Result<(), VaultError>;
}

#[derive(Clone)]
pub struct Vault(Arc<dyn CredentialStore>);

impl Vault {
    pub fn new(store: impl CredentialStore + 'static) -> Self {
        Self(Arc::new(store))
    }

    pub fn from_environment() -> Self {
        let choice = Choice::new(
            std::env::var_os(STAND_IN_VAR),
            std::env::var_os(DATA_DIR_VAR).is_some(),
            cfg!(debug_assertions),
        );
        match choice {
            #[cfg(target_os = "windows")]
            Choice::System => Self::new(windows::CredentialManager),
            #[cfg(target_os = "linux")]
            Choice::System => Self::new(secret_service::Keyring(linux::SessionBus)),
            #[cfg(debug_assertions)]
            Choice::StandIn(file) => Self::new(stand_in::StandIn::new(file)),
            _ => Self::new(NoStore),
        }
    }

    pub fn status(&self) -> VaultStatus {
        self.0.status()
    }

    pub fn load(&self, origin: &str) -> Result<Option<Credentials>, VaultError> {
        let payload = self.0.load(&VaultKey::new(origin)?)?;
        payload.map(|payload| decode(&payload)).transpose()
    }

    pub fn save(&self, origin: &str, credentials: &Credentials) -> Result<(), VaultError> {
        self.0.save(&VaultKey::new(origin)?, &encode(credentials)?)
    }

    /// Deletes the entry for `origin`. `recorded` says whether Companion knows that it has
    /// saved one.
    ///
    /// Without such a record, storage that doesn't exist can't hold an entry. With one it
    /// isn't enough that none was found while the storage is locked or missing.
    pub fn remove(&self, origin: &str, recorded: bool) -> Result<(), VaultError> {
        let Ok(key) = VaultKey::new(origin) else {
            // Nothing was ever saved for it.
            return Ok(());
        };
        match self.0.delete(&key) {
            Err(VaultError::Unavailable) if !recorded => Ok(()),
            Ok(()) if recorded => match self.0.status() {
                VaultStatus::Available => Ok(()),
                VaultStatus::Locked => Err(VaultError::Locked),
                VaultStatus::Unavailable => Err(VaultError::Unavailable),
            },
            result => result,
        }
    }
}

/// Whether [`Vault::save`] could take these at all.
pub fn accepts(credentials: &Credentials) -> bool {
    encode(credentials).is_ok()
}

/// The version, the length of the username in little-endian order, the username and the
/// password, both in UTF-8. Reading JSON would leave copies in memory that aren't wiped.
fn encode(credentials: &Credentials) -> Result<Payload, VaultError> {
    let (username, password) = (credentials.username(), credentials.password());
    if username.trim().is_empty() || password.is_empty() {
        return Err(VaultError::InvalidCredentials);
    }
    let length = HEADER + username.len() + password.len();
    if length > MAX_PAYLOAD {
        return Err(VaultError::TooLarge);
    }
    let username_length = u32::try_from(username.len()).map_err(|_| VaultError::TooLarge)?;
    let mut payload = Wiped::new(Vec::with_capacity(length));
    payload.push(PAYLOAD_VERSION);
    payload.extend_from_slice(&username_length.to_le_bytes());
    payload.extend_from_slice(username.as_bytes());
    payload.extend_from_slice(password.as_bytes());
    Ok(payload)
}

fn decode(payload: &[u8]) -> Result<Credentials, VaultError> {
    fn parts(payload: &[u8]) -> Option<(&str, &str)> {
        let ([PAYLOAD_VERSION, length @ ..], text) = payload.split_first_chunk::<HEADER>()? else {
            return None;
        };
        let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
        let (username, password) = text.split_at_checked(length)?;
        Some((str::from_utf8(username).ok()?, str::from_utf8(password).ok()?))
    }
    let (username, password) = parts(payload).ok_or(VaultError::Corrupt)?;
    let credentials = Credentials::new(username, password);
    if accepts(&credentials) {
        Ok(credentials)
    } else {
        Err(VaultError::Corrupt)
    }
}

/// Which storage this process uses.
///
/// A debug build with its own data directory is a test and never gets the real one. It can
/// name a file that stands in for it, see `stand_in`. Every other process that names one
/// gets none at all, so that a test which isn't set up completely can't reach the real
/// storage either.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    System,
    StandIn(PathBuf),
    None,
}

impl Choice {
    fn new(stand_in: Option<OsString>, isolated: bool, debug: bool) -> Self {
        let test = isolated && debug;
        match stand_in.map(PathBuf::from) {
            None if !test => Self::System,
            Some(file) if test && file.is_absolute() => Self::StandIn(file),
            _ => Self::None,
        }
    }
}

struct NoStore;

impl CredentialStore for NoStore {
    fn status(&self) -> VaultStatus {
        VaultStatus::Unavailable
    }

    fn load(&self, _: &VaultKey) -> Result<Option<Payload>, VaultError> {
        Err(VaultError::Unavailable)
    }

    fn save(&self, _: &VaultKey, _: &Payload) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }

    fn delete(&self, _: &VaultKey) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeStore;
    use super::*;

    const A: &str = "https://a.example";

    fn login() -> Credentials {
        Credentials::new("someone", "pä\"ss\0word\u{1F408}")
    }

    #[test]
    fn an_entry_belongs_to_exactly_one_https_origin() {
        let store = FakeStore::default();
        let vault = Vault::new(store.clone());
        vault.save(A, &login()).unwrap();
        assert_eq!(vault.load(A), Ok(Some(login())));
        for other in ["https://b.example", "https://a.example:8443", "https://sub.a.example"] {
            assert_eq!(vault.load(other), Ok(None), "{other}");
            assert_eq!(vault.remove(other, true), Ok(()));
        }
        for refused in [
            "http://a.example",
            "http://a.example:443",
            "https://a.example/",
            "https://a.example:443",
            "https://A.example",
            " https://a.example",
            "https://a.example/login",
            "https://someone@a.example",
            "file:///a",
            "a.example",
            "",
            &format!("https://{}.example", "a".repeat(MAX_ORIGIN)),
        ] {
            assert_eq!(vault.load(refused), Err(VaultError::InvalidOrigin), "{refused}");
            assert_eq!(vault.save(refused, &login()), Err(VaultError::InvalidOrigin));
            assert_eq!(vault.remove(refused, true), Ok(()));
        }
        assert_eq!(store.origins(), [A], "nothing else was touched");
        vault.remove(A, true).unwrap();
        vault.remove(A, true).unwrap();
        assert_eq!(vault.load(A), Ok(None));
    }

    #[test]
    fn incomplete_or_oversized_logins_never_reach_the_storage() {
        let store = FakeStore::default();
        let vault = Vault::new(store.clone());
        for (username, password) in [("", "x"), (" \t", "x"), ("x", "")] {
            let login = Credentials::new(username, password);
            assert_eq!(vault.save(A, &login), Err(VaultError::InvalidCredentials));
            assert!(!accepts(&login));
        }
        let largest = Credentials::new("x", "é".repeat((MAX_PAYLOAD - HEADER - 1) / 2));
        assert_eq!(encode(&largest).unwrap().len(), MAX_PAYLOAD);
        vault.save(A, &largest).unwrap();
        assert_eq!(vault.load(A), Ok(Some(largest.clone())));
        let larger = Credentials::new("xx", largest.password());
        assert_eq!(vault.save(A, &larger), Err(VaultError::TooLarge));
        assert_eq!(vault.load(A), Ok(Some(largest)), "the earlier entry stays");
        assert!(store.payload(A).unwrap().starts_with(&[1, 1, 0, 0, 0, b'x']));
    }

    #[test]
    fn only_whole_entries_of_a_known_version_are_read() {
        let payload = encode(&login()).unwrap();
        assert_eq!(decode(&payload), Ok(login()));
        let changed = |index: usize, value: u8| {
            let mut changed = payload.to_vec();
            changed[index] = value;
            changed
        };
        for bad in [
            Vec::new(),
            payload[..HEADER].to_vec(),
            payload[..HEADER - 1].to_vec(),
            payload[..HEADER + "someone".len()].to_vec(),
            changed(0, 2),
            changed(1, 0),
            changed(4, 0xff),
            changed(HEADER, 0xff),
            changed(payload.len() - 1, 0xff),
            br#"{"username":"someone","password":"x"}"#.to_vec(),
        ] {
            assert_eq!(decode(&bad), Err(VaultError::Corrupt), "{} bytes", bad.len());
        }
    }

    #[test]
    fn a_removal_counts_only_if_nothing_can_be_left() {
        use VaultStatus::*;
        let store = FakeStore::default();
        let vault = Vault::new(store.clone());
        for (status, unrecorded, recorded) in [
            (Available, Ok(()), Ok(())),
            // Some storage hides its entries while it is locked.
            (Locked, Ok(()), Err(VaultError::Locked)),
            (Unavailable, Ok(()), Err(VaultError::Unavailable)),
        ] {
            store.set_status(status);
            assert_eq!(vault.remove(A, false), unrecorded, "{status:?}");
            assert_eq!(vault.remove(A, true), recorded, "{status:?}");
        }
        // An entry that was found and can't be deleted always counts.
        store.set_status(Available);
        vault.save(A, &login()).unwrap();
        store.set_status(Locked);
        assert_eq!(vault.remove(A, false), Err(VaultError::Locked));
        store.set_status(Available);
        store.fail_with(Some(VaultError::Failed));
        assert_eq!(vault.remove(A, false), Err(VaultError::Failed));
        assert!(store.payload(A).is_some());
    }

    #[test]
    fn a_test_never_gets_the_real_storage() {
        let file = std::env::temp_dir().join("vault.json");
        let given = || Some(OsString::from(&file));
        assert_eq!(Choice::new(None, false, false), Choice::System);
        assert_eq!(Choice::new(None, false, true), Choice::System);
        assert_eq!(Choice::new(None, true, false), Choice::System);
        assert_eq!(Choice::new(given(), true, true), Choice::StandIn(file.clone()));
        for none in [
            Choice::new(None, true, true),
            Choice::new(given(), false, true),
            Choice::new(given(), true, false),
            Choice::new(given(), false, false),
            Choice::new(Some("relative.json".into()), true, true),
            Choice::new(Some("".into()), true, true),
        ] {
            assert_eq!(none, Choice::None);
        }
        let none = Vault::new(NoStore);
        assert_eq!(none.status(), VaultStatus::Unavailable);
        assert_eq!(none.load(A), Err(VaultError::Unavailable));
        assert_eq!(none.save(A, &login()), Err(VaultError::Unavailable));
        assert_eq!(none.remove(A, false), Ok(()));
        assert_eq!(none.remove(A, true), Err(VaultError::Unavailable));
    }

    #[test]
    fn only_some_errors_prove_that_nothing_was_written() {
        for (error, unwritten) in [
            (VaultError::InvalidOrigin, true),
            (VaultError::InvalidCredentials, true),
            (VaultError::TooLarge, true),
            (VaultError::Locked, true),
            (VaultError::Unavailable, true),
            (VaultError::Corrupt, false),
            (VaultError::Failed, false),
        ] {
            assert_eq!(error.definitely_unwritten(), unwritten, "{error:?}");
        }
    }

    #[test]
    fn errors_are_fixed_plain_texts() {
        for error in [
            VaultError::InvalidOrigin,
            VaultError::InvalidCredentials,
            VaultError::TooLarge,
            VaultError::Locked,
            VaultError::Unavailable,
            VaultError::Corrupt,
            VaultError::Failed,
        ] {
            let text = error.to_string();
            assert!(text.ends_with('.'));
            for technical in ["D-Bus", "Credential Manager", "0x", "Secret Service"] {
                assert!(!text.contains(technical), "{text}");
            }
        }
    }
}
