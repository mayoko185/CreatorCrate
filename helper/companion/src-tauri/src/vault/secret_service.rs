//! How Companion uses the Secret Service, apart from the D-Bus calls themselves, which are in
//! `linux`. Tests of this run on every system.
//!
//! The user unlocks the storage, never Companion: whatever would need a prompt counts as
//! locked. That way an unattended prompt can't hold anything up, and signing in by hand
//! always works.

use std::collections::BTreeMap;

use super::{CredentialStore, Payload, VaultError, VaultKey, VaultStatus};

pub type Attributes = BTreeMap<String, String>;

const APPLICATION: &str = "creatorcrate-companion";

/// The object path that stands for "none".
const NO_OBJECT: &str = "/";

/// The object paths of matching items.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Matches {
    pub unlocked: Vec<String>,
    pub locked: Vec<String>,
}

pub trait Service: Send + Sync {
    /// The object path of the collection, or [`NO_OBJECT`].
    fn default_collection(&self) -> Result<String, VaultError>;
    fn is_locked(&self, collection: &str) -> Result<bool, VaultError>;
    fn search(&self, attributes: &Attributes) -> Result<Matches, VaultError>;
    fn secret(&self, item: &str) -> Result<Payload, VaultError>;
    /// Returns the item, which replaces the one with the same attributes.
    fn create(
        &self,
        collection: &str,
        label: &str,
        attributes: &Attributes,
        payload: &Payload,
    ) -> Result<String, VaultError>;
    fn delete(&self, item: &str) -> Result<(), VaultError>;
}

pub struct Keyring<S>(pub S);

impl<S: Service> Keyring<S> {
    /// The unlocked collection that new items belong in.
    fn collection(&self) -> Result<String, VaultError> {
        let collection = self.0.default_collection()?;
        if collection == NO_OBJECT {
            return Err(VaultError::Unavailable);
        }
        if self.0.is_locked(&collection)? {
            return Err(VaultError::Locked);
        }
        Ok(collection)
    }
}

impl<S: Service> CredentialStore for Keyring<S> {
    fn status(&self) -> VaultStatus {
        match self.collection() {
            Ok(_) => VaultStatus::Available,
            Err(VaultError::Locked) => VaultStatus::Locked,
            Err(_) => VaultStatus::Unavailable,
        }
    }

    fn load(&self, key: &VaultKey) -> Result<Option<Payload>, VaultError> {
        let matches = self.0.search(&attributes(key))?;
        match matches.unlocked.first() {
            Some(item) => self.0.secret(item).map(Some),
            None if matches.locked.is_empty() => Ok(None),
            None => Err(VaultError::Locked),
        }
    }

    fn save(&self, key: &VaultKey, payload: &Payload) -> Result<(), VaultError> {
        let attributes = attributes(key);
        let collection = self.collection()?;
        let created = self.0.create(&collection, &label(key), &attributes, payload).map_err(
            |error| match error {
                // The service answered a moment ago, so it may have received this and still
                // save the login.
                VaultError::Unavailable => VaultError::Failed,
                error => error,
            },
        )?;
        // Replacing works within one collection. An older login in a former default
        // collection could otherwise be found first.
        if let Ok(matches) = self.0.search(&attributes) {
            for item in matches.unlocked.iter().filter(|item| **item != created) {
                let _ = self.0.delete(item);
            }
        }
        Ok(())
    }

    fn delete(&self, key: &VaultKey) -> Result<(), VaultError> {
        let matches = self.0.search(&attributes(key))?;
        let mut result = Ok(());
        // One that can't be deleted doesn't save the others.
        for item in &matches.unlocked {
            result = result.and(self.0.delete(item));
        }
        if !matches.locked.is_empty() {
            return Err(VaultError::Locked);
        }
        result
    }
}

/// Other applications can read these even while the item is locked.
fn attributes(key: &VaultKey) -> Attributes {
    [("application", APPLICATION), ("origin", key.origin())]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into()
}

/// What password managers show.
fn label(key: &VaultKey) -> String {
    format!("CreatorCrate Companion ({})", key.origin())
}

/// Checks the prompt that a call returned next to its result.
pub fn without_prompt(prompt: &str) -> Result<(), VaultError> {
    if prompt == NO_OBJECT {
        Ok(())
    } else {
        Err(VaultError::Locked)
    }
}

/// `name` is the D-Bus error of the service, if it or the bus answered at all. `silent` says
/// that nobody did.
pub fn classify(name: Option<&str>, silent: bool) -> VaultError {
    const BUS: &str = "org.freedesktop.DBus.Error.";
    match name {
        Some("org.freedesktop.Secret.Error.IsLocked") => VaultError::Locked,
        Some(name) => match name.strip_prefix(BUS) {
            Some(
                "ServiceUnknown" | "NameHasNoOwner" | "NoReply" | "Timeout" | "TimedOut"
                | "Disconnected" | "NoServer" | "UnknownObject" | "UnknownInterface"
                | "UnknownMethod" | "NotSupported",
            ) => VaultError::Unavailable,
            Some(kind) if kind.starts_with("Spawn.") => VaultError::Unavailable,
            _ => VaultError::Failed,
        },
        None if silent => VaultError::Unavailable,
        None => VaultError::Failed,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::super::{Vault, encode};
    use super::*;
    use crate::credentials::{Credentials, Wiped};

    const ORIGIN: &str = "https://cc.example";
    const DEFAULT: &str = "/collection/login";

    #[derive(Clone)]
    struct Item {
        path: String,
        label: String,
        attributes: Attributes,
        payload: Payload,
        locked: bool,
        /// Deleting it fails with this.
        stuck: Option<VaultError>,
    }

    /// Behaves like GNOME Keyring as far as Companion can tell.
    #[derive(Default)]
    struct State {
        collection: String,
        locked: bool,
        down: Option<VaultError>,
        items: Vec<Item>,
        created: usize,
        /// An item is created, but the answer fails with this.
        unanswered: Option<VaultError>,
    }

    #[derive(Clone, Default)]
    struct FakeService(std::sync::Arc<Mutex<State>>);

    impl FakeService {
        fn new() -> (Self, Vault) {
            let service = Self::default();
            service.change(|state| state.collection = DEFAULT.into());
            (service.clone(), Vault::new(Keyring(service)))
        }

        fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
            change(&mut self.0.lock().unwrap())
        }

        fn ask<T>(&self, answer: impl FnOnce(&mut State) -> T) -> Result<T, VaultError> {
            self.change(|state| match state.down {
                Some(error) => Err(error),
                None => Ok(answer(state)),
            })
        }

        fn add(&self, path: &str, origin: &str, password: &str) {
            let key = VaultKey::new(origin).unwrap();
            let item = Item {
                path: path.into(),
                label: label(&key),
                attributes: attributes(&key),
                payload: encode(&login(password)).unwrap(),
                locked: false,
                stuck: None,
            };
            self.change(|state| state.items.push(item));
        }

        fn paths(&self) -> Vec<String> {
            self.change(|state| state.items.iter().map(|item| item.path.clone()).collect())
        }
    }

    impl Service for FakeService {
        fn default_collection(&self) -> Result<String, VaultError> {
            self.ask(|state| state.collection.clone())
        }

        fn is_locked(&self, collection: &str) -> Result<bool, VaultError> {
            self.ask(|state| {
                assert_eq!(collection, state.collection);
                state.locked
            })
        }

        fn search(&self, attributes: &Attributes) -> Result<Matches, VaultError> {
            self.ask(|state| {
                let mut matches = Matches::default();
                for item in &state.items {
                    if attributes.iter().all(|(name, value)| item.attributes.get(name) == Some(value)) {
                        let list = if item.locked { &mut matches.locked } else { &mut matches.unlocked };
                        list.push(item.path.clone());
                    }
                }
                matches
            })
        }

        fn secret(&self, item: &str) -> Result<Payload, VaultError> {
            self.ask(|state| {
                let item = state.items.iter().find(|it| it.path == item).unwrap();
                assert!(!item.locked);
                item.payload.clone()
            })
        }

        fn create(
            &self,
            collection: &str,
            label: &str,
            attributes: &Attributes,
            payload: &Payload,
        ) -> Result<String, VaultError> {
            self.ask(|state| {
                assert!(!state.locked);
                state.items.retain(|item| {
                    !(item.path.starts_with(collection) && item.attributes == *attributes)
                });
                state.created += 1;
                let path = format!("{collection}/{}", state.created);
                state.items.push(Item {
                    path: path.clone(),
                    label: label.into(),
                    attributes: attributes.clone(),
                    payload: payload.clone(),
                    locked: false,
                    stuck: None,
                });
                state.unanswered.map_or(Ok(path), Err)
            })?
        }

        fn delete(&self, item: &str) -> Result<(), VaultError> {
            self.ask(|state| {
                let index = state.items.iter().position(|it| it.path == item).unwrap();
                match state.items[index].stuck {
                    Some(error) => Err(error),
                    None => {
                        state.items.remove(index);
                        Ok(())
                    }
                }
            })?
        }
    }

    fn login(password: &str) -> Credentials {
        Credentials::new("a", password)
    }

    #[test]
    fn items_are_found_by_application_and_exact_origin() {
        let (service, vault) = FakeService::new();
        vault.save(ORIGIN, &login("one")).unwrap();
        let item = service.change(|state| state.items[0].clone());
        assert_eq!(item.label, "CreatorCrate Companion (https://cc.example)");
        assert_eq!(
            item.attributes.iter().map(|(name, value)| (&**name, &**value)).collect::<Vec<_>>(),
            [("application", "creatorcrate-companion"), ("origin", ORIGIN)]
        );
        assert_eq!(vault.load(ORIGIN), Ok(Some(login("one"))));
        for other in ["https://cc.example:8443", "https://other.example"] {
            assert_eq!(vault.load(other), Ok(None));
            assert_eq!(vault.remove(other, true), Ok(()));
        }
        assert_eq!(service.paths().len(), 1);
    }

    #[test]
    fn saving_replaces_every_earlier_login_of_the_origin() {
        let (service, vault) = FakeService::new();
        service.add("/collection/old/1", ORIGIN, "old");
        service.add("/collection/old/2", "https://other.example", "other");
        for password in ["one", "two"] {
            vault.save(ORIGIN, &login(password)).unwrap();
            assert_eq!(vault.load(ORIGIN), Ok(Some(login(password))));
        }
        assert_eq!(service.paths(), ["/collection/old/2", "/collection/login/2"]);
    }

    #[test]
    fn missing_and_locked_storage_are_told_apart() {
        let (service, vault) = FakeService::new();
        assert_eq!(vault.status(), VaultStatus::Available);

        service.change(|state| state.collection = NO_OBJECT.into());
        assert_eq!(vault.status(), VaultStatus::Unavailable);
        assert_eq!(vault.save(ORIGIN, &login("x")), Err(VaultError::Unavailable));

        service.change(|state| (state.collection, state.locked) = (DEFAULT.into(), true));
        assert_eq!(vault.status(), VaultStatus::Locked);
        assert_eq!(vault.load(ORIGIN), Ok(None));
        assert_eq!(vault.save(ORIGIN, &login("x")), Err(VaultError::Locked));

        service.add("/collection/login/9", ORIGIN, "x");
        service.change(|state| state.items[0].locked = true);
        assert_eq!(vault.load(ORIGIN), Err(VaultError::Locked));

        for (down, status) in [
            (VaultError::Unavailable, VaultStatus::Unavailable),
            (VaultError::Failed, VaultStatus::Unavailable),
        ] {
            service.change(|state| state.down = Some(down));
            assert_eq!(vault.status(), status);
            assert_eq!(vault.load(ORIGIN), Err(down));
            assert_eq!(vault.save(ORIGIN, &login("x")), Err(down));
            assert_eq!(vault.remove(ORIGIN, true), Err(down));
        }
    }

    /// `Unavailable` would mean that nothing was written.
    #[test]
    fn a_login_may_have_been_saved_if_the_service_stops_answering() {
        let (service, vault) = FakeService::new();
        service.change(|state| state.unanswered = Some(VaultError::Unavailable));
        assert_eq!(vault.save(ORIGIN, &login("x")), Err(VaultError::Failed));
        assert_eq!(vault.load(ORIGIN), Ok(Some(login("x"))));
        // A prompt that nobody answers creates nothing.
        service.change(|state| state.unanswered = Some(VaultError::Locked));
        assert_eq!(vault.save(ORIGIN, &login("x")), Err(VaultError::Locked));
    }

    #[test]
    fn deleting_removes_every_match_it_can_and_reports_the_rest() {
        let (service, vault) = FakeService::new();
        for path in ["/a/1", "/b/1", "/c/1"] {
            service.add(path, ORIGIN, "x");
        }
        service.add("/a/2", "https://other.example", "x");
        service.change(|state| {
            state.items[0].stuck = Some(VaultError::Failed);
            state.items[1].locked = true;
        });
        assert_eq!(vault.remove(ORIGIN, false), Err(VaultError::Locked));
        assert_eq!(service.paths(), ["/a/1", "/b/1", "/a/2"]);

        service.change(|state| state.items[1].locked = false);
        assert_eq!(vault.remove(ORIGIN, false), Err(VaultError::Failed));
        assert_eq!(service.paths(), ["/a/1", "/a/2"]);

        service.change(|state| state.items[0].stuck = None);
        assert_eq!(vault.remove(ORIGIN, true), Ok(()));
        assert_eq!(vault.remove(ORIGIN, true), Ok(()));
        assert_eq!(service.paths(), ["/a/2"], "the other origin keeps its login");
    }

    #[test]
    fn an_item_that_companion_did_not_write_is_not_a_login() {
        let (service, vault) = FakeService::new();
        service.add("/a/1", ORIGIN, "x");
        service.change(|state| state.items[0].payload = Wiped::new(b"text".to_vec()));
        assert_eq!(vault.load(ORIGIN), Err(VaultError::Corrupt));
    }

    #[test]
    fn d_bus_errors_are_classified_by_name() {
        for (name, expected) in [
            ("org.freedesktop.Secret.Error.IsLocked", VaultError::Locked),
            ("org.freedesktop.DBus.Error.ServiceUnknown", VaultError::Unavailable),
            ("org.freedesktop.DBus.Error.NameHasNoOwner", VaultError::Unavailable),
            ("org.freedesktop.DBus.Error.Spawn.ServiceNotFound", VaultError::Unavailable),
            ("org.freedesktop.DBus.Error.Spawn.ChildExited", VaultError::Unavailable),
            ("org.freedesktop.DBus.Error.NoReply", VaultError::Unavailable),
            ("org.freedesktop.DBus.Error.AccessDenied", VaultError::Failed),
            ("org.freedesktop.Secret.Error.NoSuchObject", VaultError::Failed),
            ("org.freedesktop.Secret.Error.NoSession", VaultError::Failed),
            ("com.example.ServiceUnknown", VaultError::Failed),
            ("", VaultError::Failed),
        ] {
            assert_eq!(classify(Some(name), false), expected, "{name}");
        }
        assert_eq!(classify(None, true), VaultError::Unavailable);
        assert_eq!(classify(None, false), VaultError::Failed);
        assert_eq!(without_prompt("/"), Ok(()));
        assert_eq!(
            without_prompt("/org/freedesktop/secrets/prompt/u1"),
            Err(VaultError::Locked)
        );
    }
}
