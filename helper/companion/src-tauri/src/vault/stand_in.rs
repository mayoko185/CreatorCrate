//! A file in place of the real storage, for tests that run the whole application.
//!
//! Only debug builds contain this, and [`super::Choice`] only uses it together with an
//! isolated data directory. The file holds the test passwords in plain text:
//!
//! ```json
//! { "status": "available",
//!   "entries": { "https://cc.example": { "username": "a", "password": "b" } } }
//! ```
//!
//! It is read again for every call, so a test can change it while Companion runs. `status`
//! may be `available`, `locked` or `unavailable`. A missing file is empty storage, and one
//! that can't be read is unavailable. It doesn't loosen any rule of [`super::Vault`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use super::{CredentialStore, Payload, VaultError, VaultKey, VaultStatus, decode, encode};
use crate::credentials::Credentials;
use crate::files::{self, Access};

pub struct StandIn(PathBuf);

#[derive(Default, Serialize, Deserialize)]
struct Contents {
    #[serde(default)]
    status: Status,
    #[serde(default)]
    entries: BTreeMap<String, Entry>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    #[default]
    Available,
    Locked,
    Unavailable,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    username: String,
    password: String,
}

impl StandIn {
    pub fn new(file: PathBuf) -> Self {
        Self(file)
    }

    fn read(&self) -> Result<Contents, VaultError> {
        let contents = match fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| VaultError::Unavailable)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Contents::default(),
            Err(_) => return Err(VaultError::Unavailable),
        };
        match contents.status {
            Status::Unavailable => Err(VaultError::Unavailable),
            Status::Available | Status::Locked => Ok(contents),
        }
    }

    fn write(&self, contents: &Contents) -> Result<(), VaultError> {
        let bytes = serde_json::to_vec_pretty(contents).map_err(|_| VaultError::Failed)?;
        files::replace(&self.0, &bytes, Access::Private).map_err(|_| VaultError::Failed)
    }
}

impl CredentialStore for StandIn {
    fn status(&self) -> VaultStatus {
        match self.read().map(|contents| contents.status) {
            Ok(Status::Available) => VaultStatus::Available,
            Ok(Status::Locked) => VaultStatus::Locked,
            Ok(Status::Unavailable) | Err(_) => VaultStatus::Unavailable,
        }
    }

    fn load(&self, key: &VaultKey) -> Result<Option<Payload>, VaultError> {
        let contents = self.read()?;
        match contents.entries.get(key.origin()) {
            None => Ok(None),
            Some(_) if contents.status == Status::Locked => Err(VaultError::Locked),
            Some(Entry { username, password }) => {
                encode(&Credentials::new(username, password)).map(Some)
            }
        }
    }

    fn save(&self, key: &VaultKey, payload: &Payload) -> Result<(), VaultError> {
        let mut contents = self.read()?;
        if contents.status == Status::Locked {
            return Err(VaultError::Locked);
        }
        let credentials = decode(payload)?;
        let entry = Entry {
            username: credentials.username().to_owned(),
            password: credentials.password().to_owned(),
        };
        contents.entries.insert(key.origin().to_owned(), entry);
        self.write(&contents)
    }

    fn delete(&self, key: &VaultKey) -> Result<(), VaultError> {
        let mut contents = self.read()?;
        if !contents.entries.contains_key(key.origin()) {
            return Ok(());
        }
        if contents.status == Status::Locked {
            return Err(VaultError::Locked);
        }
        contents.entries.remove(key.origin());
        self.write(&contents)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Vault;
    use super::*;
    use crate::test_dir::TempDir;

    #[test]
    fn a_test_can_prepare_and_lock_the_file() {
        let dir = TempDir::new("vault-stand-in");
        let file = dir.path().join("vault.json");
        let origin = "https://cc.example";
        let vault = Vault::new(StandIn::new(file.clone()));
        let login = Credentials::new("a", "b");
        assert_eq!(vault.status(), VaultStatus::Available);
        assert_eq!(vault.load(origin), Ok(None));
        vault.save(origin, &login).unwrap();
        // As after a restart.
        let vault = Vault::new(StandIn::new(file.clone()));
        assert_eq!(vault.load(origin), Ok(Some(login)));
        assert_eq!(vault.save("http://cc.example", &Credentials::new("a", "b")), Err(VaultError::InvalidOrigin));

        let entries = r#""entries":{"https://cc.example":{"username":"a","password":"b"}}"#;
        fs::write(&file, format!(r#"{{"status":"locked",{entries}}}"#)).unwrap();
        assert_eq!(vault.status(), VaultStatus::Locked);
        assert_eq!(vault.load(origin), Err(VaultError::Locked));
        assert_eq!(vault.remove(origin, true), Err(VaultError::Locked));
        fs::write(&file, format!(r#"{{"status":"unavailable",{entries}}}"#)).unwrap();
        assert_eq!(vault.status(), VaultStatus::Unavailable);
        assert_eq!(vault.remove(origin, true), Err(VaultError::Unavailable));
        fs::write(&file, "{").unwrap();
        assert_eq!(vault.status(), VaultStatus::Unavailable);

        fs::write(&file, format!("{{{entries}}}")).unwrap();
        assert_eq!(vault.remove(origin, true), Ok(()));
        assert_eq!(vault.load(origin), Ok(None));
    }
}
