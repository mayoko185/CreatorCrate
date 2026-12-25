//! Windows Credential Manager.
//!
//! Entries are generic credentials of the current user. `CRED_PERSIST_LOCAL_MACHINE` keeps
//! them until they are deleted, but not on other computers: unlike an enterprise credential,
//! it doesn't roam with a domain profile, where a reset on this computer couldn't follow it.

use std::ptr::{null_mut, slice_from_raw_parts};

use windows::Win32::Foundation::{ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND};
use windows::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_PERSIST_NONE,
    CRED_TYPE_GENERIC, CRED_TYPE_MAXIMUM, CREDENTIALW, CredDeleteW, CredFree, CredGetSessionTypes,
    CredReadW, CredWriteW,
};
use windows::core::{Error, HSTRING, PWSTR};

use super::{CredentialStore, MAX_PAYLOAD, Payload, VaultError, VaultKey, VaultStatus};
use crate::credentials::Wiped;
use crate::diagnostics::note;

const _: () = assert!(MAX_PAYLOAD <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize);

pub struct CredentialManager;

/// Only this reads or changes entries, so nothing outside Companion's own is ever touched.
fn target(key: &VaultKey) -> HSTRING {
    format!("CreatorCrateCompanion:login:{}", key.origin()).into()
}

impl CredentialStore for CredentialManager {
    fn status(&self) -> VaultStatus {
        // For each type, how long an entry may last in this logon session.
        let mut lasting = [CRED_PERSIST_NONE.0; CRED_TYPE_MAXIMUM.0 as usize];
        let asked = unsafe { CredGetSessionTypes(&mut lasting) };
        let persist = lasting[CRED_TYPE_GENERIC.0 as usize];
        if asked.is_ok() && persist >= CRED_PERSIST_LOCAL_MACHINE.0 {
            VaultStatus::Available
        } else {
            VaultStatus::Unavailable
        }
    }

    fn load(&self, key: &VaultKey) -> Result<Option<Payload>, VaultError> {
        let mut found = null_mut();
        match unsafe { CredReadW(&target(key), CRED_TYPE_GENERIC, None, &mut found) } {
            Ok(()) => Ok(Some(Found(found).payload())),
            Err(error) => absent(&error),
        }
    }

    fn save(&self, key: &VaultKey, payload: &Payload) -> Result<(), VaultError> {
        let length = u32::try_from(payload.len()).map_err(|_| VaultError::TooLarge)?;
        if length > CRED_MAX_CREDENTIAL_BLOB_SIZE {
            return Err(VaultError::TooLarge);
        }
        let target = target(key);
        // The function takes the same structure as reading does, but only reads from it.
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_ptr().cast_mut()),
            CredentialBlobSize: length,
            CredentialBlob: payload.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        unsafe { CredWriteW(&credential, 0) }.map_err(|error| failure(&error))
    }

    fn delete(&self, key: &VaultKey) -> Result<(), VaultError> {
        match unsafe { CredDeleteW(&target(key), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(error) => absent::<()>(&error).map(drop),
        }
    }
}

/// An entry in memory that belongs to Windows until it is freed.
struct Found(*mut CREDENTIALW);

impl Found {
    fn payload(&self) -> Payload {
        // SAFETY: `CredReadW` succeeded, so this points to a valid entry until `drop`.
        let entry = unsafe { &*self.0 };
        if entry.CredentialBlob.is_null() {
            return Payload::default();
        }
        let blob = slice_from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize);
        // SAFETY: Windows gives the length of its own buffer.
        Wiped::new(unsafe { &*blob }.to_vec())
    }
}

impl Drop for Found {
    fn drop(&mut self) {
        // SAFETY: nobody else uses the entry, and it isn't used after `CredFree`.
        unsafe {
            let entry = &*self.0;
            if !entry.CredentialBlob.is_null() {
                for offset in 0..entry.CredentialBlobSize as usize {
                    entry.CredentialBlob.add(offset).write_volatile(0);
                }
            }
            CredFree(self.0.cast());
        }
    }
}

fn absent<T>(error: &Error) -> Result<Option<T>, VaultError> {
    if error.code() == ERROR_NOT_FOUND.to_hresult() {
        Ok(None)
    } else {
        Err(failure(error))
    }
}

fn failure(error: &Error) -> VaultError {
    // Only the number. It says nothing about the entry.
    note(format_args!("Credential Manager failed: {:#010x}", error.code().0));
    if error.code() == ERROR_NO_SUCH_LOGON_SESSION.to_hresult() {
        VaultError::Unavailable
    } else {
        VaultError::Failed
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, WIN32_ERROR};

    use super::super::Vault;
    use super::*;
    use crate::credentials::Credentials;

    #[test]
    fn the_target_names_companion_and_the_exact_origin() {
        let name = |origin| target(&VaultKey::new(origin).unwrap()).to_string();
        assert_eq!(
            name("https://cc.example"),
            "CreatorCrateCompanion:login:https://cc.example"
        );
        assert_eq!(
            name("https://cc.example:8443"),
            "CreatorCrateCompanion:login:https://cc.example:8443"
        );
    }

    #[test]
    fn windows_errors_are_told_apart() {
        let error = |code: WIN32_ERROR| Error::from(code);
        assert_eq!(absent::<()>(&error(ERROR_NOT_FOUND)), Ok(None));
        for (code, expected) in [
            (ERROR_NO_SUCH_LOGON_SESSION, VaultError::Unavailable),
            (ERROR_ACCESS_DENIED, VaultError::Failed),
            (ERROR_INVALID_PARAMETER, VaultError::Failed),
        ] {
            assert_eq!(absent::<()>(&error(code)), Err(expected));
        }
    }

    /// Writes to the real Credential Manager of whoever runs it, under a name that no
    /// CreatorCrate server can have, and deletes the entry again. Only to be run by hand:
    /// `cargo test -- --ignored the_real_credential_manager`
    #[test]
    #[ignore = "changes the real Windows Credential Manager"]
    fn the_real_credential_manager_keeps_and_forgets_an_entry() {
        let origin = "https://companion-smoke-test.invalid";
        let vault = Vault::new(CredentialManager);
        let login = Credentials::new("companion-smoke-test", "nöt a real password");
        assert_eq!(vault.status(), VaultStatus::Available);
        assert_eq!(vault.load(origin), Ok(None), "left behind by an earlier run");
        vault.save(origin, &login).unwrap();
        let loaded = vault.load(origin);
        let removed = vault.remove(origin, true);
        assert_eq!(loaded, Ok(Some(login)));
        assert_eq!(removed, Ok(()));
        assert_eq!(vault.load(origin), Ok(None));
        assert_eq!(vault.remove(origin, true), Ok(()));
    }
}
