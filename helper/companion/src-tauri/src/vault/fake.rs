//! Storage in memory for automated tests, which must never reach the real one.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use super::{CredentialStore, Payload, VaultError, VaultKey, VaultStatus};
use crate::credentials::Wiped;

/// Clones share their contents.
#[derive(Clone, Default)]
pub struct FakeStore(Arc<Mutex<Contents>>);

struct Contents {
    status: VaultStatus,
    failure: Option<VaultError>,
    entries: BTreeMap<String, Payload>,
    calls: Vec<&'static str>,
}

impl Default for Contents {
    fn default() -> Self {
        Self {
            status: VaultStatus::Available,
            failure: None,
            entries: BTreeMap::new(),
            calls: Vec::new(),
        }
    }
}

impl FakeStore {
    fn contents(&self) -> MutexGuard<'_, Contents> {
        self.0.lock().unwrap()
    }

    pub fn set_status(&self, status: VaultStatus) {
        self.contents().status = status;
    }

    /// Lets every call fail that finds or changes an entry.
    pub fn fail_with(&self, failure: Option<VaultError>) {
        self.contents().failure = failure;
    }

    pub fn origins(&self) -> Vec<String> {
        self.contents().entries.keys().cloned().collect()
    }

    pub fn payload(&self, origin: &str) -> Option<Vec<u8>> {
        self.contents().entries.get(origin).map(|payload| payload.to_vec())
    }

    pub fn put(&self, origin: &str, payload: &[u8]) {
        let payload = Wiped::new(payload.to_vec());
        self.contents().entries.insert(origin.to_owned(), payload);
    }

    /// The calls since the last time.
    pub fn take_calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.contents().calls)
    }
}

impl Contents {
    /// Like the Secret Service, which tells about locked entries but doesn't hand them out.
    fn access(&self, exists: bool) -> Result<(), VaultError> {
        match (self.status, self.failure) {
            (VaultStatus::Unavailable, _) => Err(VaultError::Unavailable),
            (VaultStatus::Locked, _) if exists => Err(VaultError::Locked),
            (_, Some(failure)) if exists => Err(failure),
            _ => Ok(()),
        }
    }
}

impl CredentialStore for FakeStore {
    fn status(&self) -> VaultStatus {
        self.contents().status
    }

    fn load(&self, key: &VaultKey) -> Result<Option<Payload>, VaultError> {
        let mut contents = self.contents();
        contents.calls.push("load");
        let entry = contents.entries.get(key.origin()).cloned();
        contents.access(entry.is_some()).map(|()| entry)
    }

    fn save(&self, key: &VaultKey, payload: &Payload) -> Result<(), VaultError> {
        let mut contents = self.contents();
        contents.calls.push("save");
        contents.access(true)?;
        contents.entries.insert(key.origin().to_owned(), payload.clone());
        Ok(())
    }

    fn delete(&self, key: &VaultKey) -> Result<(), VaultError> {
        let mut contents = self.contents();
        contents.calls.push("delete");
        contents.access(contents.entries.contains_key(key.origin()))?;
        contents.entries.remove(key.origin());
        Ok(())
    }
}
