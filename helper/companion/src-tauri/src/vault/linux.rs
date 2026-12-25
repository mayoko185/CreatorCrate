//! The D-Bus calls of the Secret Service, through the GIO that GTK already brings along.
//!
//! The `plain` algorithm sends the login unencrypted over the session bus. That bus is a
//! private socket of the user, whose other processes could ask the service themselves.

use std::collections::BTreeMap;

use gtk::gio::{self, BusType, Cancellable, DBusCallFlags, DBusConnection, DBusError, IOErrorEnum};
use gtk::glib::variant::{ObjectPath, ToVariant};
use gtk::glib::{self, Variant, VariantTy};

use super::secret_service::{Attributes, Matches, Service, classify, without_prompt};
use super::{Payload, VaultError};
use crate::credentials::Wiped;
use crate::diagnostics::note;

const NAME: &str = "org.freedesktop.secrets";
const PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const SESSION: &str = "org.freedesktop.Secret.Session";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// For one call. The first may have to start the service.
const TIMEOUT_MS: i32 = 5000;
const CONTENT_TYPE: &str = "application/octet-stream";

pub struct SessionBus;

/// Nobody listens to a session that isn't closed, but the service would keep it.
struct Session {
    bus: DBusConnection,
    path: ObjectPath,
}

impl Session {
    fn open(bus: &DBusConnection) -> Result<Self, VaultError> {
        let parameters = ("plain", "".to_variant()).to_variant();
        let reply = call(bus, PATH, SERVICE, "OpenSession", Some(&parameters), "(vo)")?;
        Ok(Self {
            bus: bus.clone(),
            path: child(&reply, 1)?,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = call(&self.bus, &self.path, SESSION, "Close", None, "()");
    }
}

impl Service for SessionBus {
    fn default_collection(&self) -> Result<String, VaultError> {
        let parameters = ("default",).to_variant();
        let reply = call(&bus()?, PATH, SERVICE, "ReadAlias", Some(&parameters), "(o)")?;
        child::<ObjectPath>(&reply, 0).map(String::from)
    }

    fn is_locked(&self, collection: &str) -> Result<bool, VaultError> {
        let parameters = (COLLECTION, "Locked").to_variant();
        let reply = call(&bus()?, collection, PROPERTIES, "Get", Some(&parameters), "(v)")?;
        child::<Variant>(&reply, 0)?.get().ok_or(VaultError::Failed)
    }

    fn search(&self, attributes: &Attributes) -> Result<Matches, VaultError> {
        let parameters = (attributes,).to_variant();
        let reply = call(&bus()?, PATH, SERVICE, "SearchItems", Some(&parameters), "(aoao)")?;
        let paths = |index| {
            child::<Vec<ObjectPath>>(&reply, index)
                .map(|paths| paths.into_iter().map(String::from).collect())
        };
        Ok(Matches {
            unlocked: paths(0)?,
            locked: paths(1)?,
        })
    }

    fn secret(&self, item: &str) -> Result<Payload, VaultError> {
        let bus = bus()?;
        let session = Session::open(&bus)?;
        let parameters = (&session.path,).to_variant();
        let reply = call(&bus, item, ITEM, "GetSecret", Some(&parameters), "((oayays))")?;
        // The session, its parameters, the value and its type.
        let secret = reply.try_child_value(0).ok_or(VaultError::Failed)?;
        let value = secret.try_child_value(2).ok_or(VaultError::Failed)?;
        let bytes = value.fixed_array::<u8>().map_err(|_| VaultError::Failed)?;
        Ok(Wiped::new(bytes.to_vec()))
    }

    fn create(
        &self,
        collection: &str,
        label: &str,
        attributes: &Attributes,
        payload: &Payload,
    ) -> Result<String, VaultError> {
        let bus = bus()?;
        let session = Session::open(&bus)?;
        let parameters = item(&session.path, label, attributes, payload);
        let reply = call(&bus, collection, COLLECTION, "CreateItem", Some(&parameters), "(oo)")?;
        check_prompt(&bus, &child(&reply, 1)?)?;
        child::<ObjectPath>(&reply, 0).map(String::from)
    }

    fn delete(&self, item: &str) -> Result<(), VaultError> {
        let bus = bus()?;
        let reply = call(&bus, item, ITEM, "Delete", None, "(o)")?;
        check_prompt(&bus, &child(&reply, 0)?)
    }
}

/// The parameters of `CreateItem`: `(a{sv}(oayays)b)`.
fn item(session: &ObjectPath, label: &str, attributes: &Attributes, payload: &Payload) -> Variant {
    let properties: BTreeMap<String, Variant> = [
        ("org.freedesktop.Secret.Item.Label", label.to_variant()),
        ("org.freedesktop.Secret.Item.Attributes", attributes.to_variant()),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into();
    let secret = Variant::tuple_from_iter([
        session.to_variant(),
        // `plain` has no parameters.
        Variant::array_from_fixed_array::<u8>(&[]),
        Variant::array_from_fixed_array::<u8>(payload),
        CONTENT_TYPE.to_variant(),
    ]);
    let replace = true.to_variant();
    Variant::tuple_from_iter([properties.to_variant(), secret, replace])
}

/// A prompt that nobody will answer has to be dismissed, or the service keeps it.
fn check_prompt(bus: &DBusConnection, prompt: &ObjectPath) -> Result<(), VaultError> {
    without_prompt(prompt).inspect_err(|_| {
        let _ = call(bus, prompt, PROMPT, "Dismiss", None, "()");
    })
}

fn bus() -> Result<DBusConnection, VaultError> {
    gio::bus_get_sync(BusType::Session, Cancellable::NONE).map_err(|_| {
        note(format_args!("there is no session bus"));
        VaultError::Unavailable
    })
}

fn call(
    bus: &DBusConnection,
    path: &str,
    interface: &str,
    method: &str,
    parameters: Option<&Variant>,
    reply: &str,
) -> Result<Variant, VaultError> {
    bus.call_sync(
        Some(NAME),
        path,
        interface,
        method,
        parameters,
        Some(VariantTy::new(reply).map_err(|_| VaultError::Failed)?),
        DBusCallFlags::NONE,
        TIMEOUT_MS,
        Cancellable::NONE,
    )
    .map_err(|error| {
        let failure = failure(&error);
        // Without the message, which comes from the service.
        note(format_args!("Secret Service: {method}: {failure:?}"));
        failure
    })
}

fn failure(error: &glib::Error) -> VaultError {
    // These come from GIO itself, when nobody has answered.
    let silent = [
        IOErrorEnum::TimedOut,
        IOErrorEnum::Closed,
        IOErrorEnum::NotConnected,
        IOErrorEnum::BrokenPipe,
    ]
    .into_iter()
    .any(|kind| error.matches(kind));
    classify(DBusError::remote_error(error).as_deref(), silent)
}

fn child<T: glib::variant::StaticVariantType + glib::variant::FromVariant>(
    reply: &Variant,
    index: usize,
) -> Result<T, VaultError> {
    reply
        .try_child_get(index)
        .ok()
        .flatten()
        .ok_or(VaultError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parameters_have_the_types_of_the_interface() {
        let session = ObjectPath::try_from("/org/freedesktop/secrets/session/1").unwrap();
        let attributes = Attributes::from([("origin".into(), "https://cc.example".into())]);
        let payload = Wiped::new(b"secret".to_vec());
        let created = item(&session, "label", &attributes, &payload);
        assert_eq!(created.type_().as_str(), "(a{sv}(oayays)b)");
        let value = created.child_value(1).child_value(2);
        assert_eq!(value.fixed_array::<u8>().unwrap(), b"secret");
        assert!(created.child_value(2).get::<bool>().unwrap());

        let typed = |parameters: Variant| parameters.type_().as_str().to_owned();
        assert_eq!(typed(("plain", "".to_variant()).to_variant()), "(sv)");
        assert_eq!(typed((&attributes,).to_variant()), "(a{ss})");
        assert_eq!(typed((&session,).to_variant()), "(o)");
        assert_eq!(typed(("default",).to_variant()), "(s)");
        for reply in ["(vo)", "(o)", "(v)", "(aoao)", "((oayays))", "(oo)", "()"] {
            assert!(VariantTy::new(reply).is_ok(), "{reply}");
        }
    }

    #[test]
    fn replies_are_read_by_their_type() {
        let path = ObjectPath::try_from("/a").unwrap();
        let reply = (vec![path.clone()], Vec::<ObjectPath>::new()).to_variant();
        assert_eq!(reply.type_().as_str(), "(aoao)");
        assert_eq!(child::<Vec<ObjectPath>>(&reply, 0), Ok(vec![path]));
        assert_eq!(child::<Vec<ObjectPath>>(&reply, 1), Ok(Vec::new()));
        assert_eq!(child::<ObjectPath>(&reply, 0), Err(VaultError::Failed));
        assert_eq!(child::<ObjectPath>(&reply, 2), Err(VaultError::Failed));
        let reply = (true.to_variant(),).to_variant();
        assert_eq!(child::<Variant>(&reply, 0).unwrap().get(), Some(true));
    }

    #[test]
    fn gio_errors_are_classified() {
        for (error, expected) in [
            (glib::Error::new(IOErrorEnum::TimedOut, "x"), VaultError::Unavailable),
            (glib::Error::new(IOErrorEnum::Closed, "x"), VaultError::Unavailable),
            (glib::Error::new(IOErrorEnum::InvalidArgument, "x"), VaultError::Failed),
            (
                DBusError::new_for_dbus_error("org.freedesktop.Secret.Error.IsLocked", "x"),
                VaultError::Locked,
            ),
            (
                DBusError::new_for_dbus_error("org.freedesktop.DBus.Error.ServiceUnknown", "x"),
                VaultError::Unavailable,
            ),
        ] {
            assert_eq!(failure(&error), expected, "{error}");
        }
    }
}
