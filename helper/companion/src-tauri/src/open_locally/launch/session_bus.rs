//! The D-Bus session bus, through the GIO that GTK already brings along.

use gtk::gio::{self, BusType, Cancellable, DBusCallFlags, DBusError};
use gtk::glib;
use gtk::glib::variant::ToVariant;

use super::{Bus, BusError};
use crate::diagnostics::note;

const NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";
/// Lets D-Bus decide, because the call may have to start the file manager first.
const DEFAULT_TIMEOUT: i32 = -1;

pub struct SessionBus;

impl Bus for SessionBus {
    fn call(&self, method: &str, uri: &str) -> Result<(), BusError> {
        let connection =
            gio::bus_get_sync(BusType::Session, Cancellable::NONE).map_err(|_| {
                note(format_args!("there is no session bus"));
                BusError::Unsupported
            })?;
        let parameters = (vec![uri], "").to_variant();
        connection
            .call_sync(
                Some(NAME),
                PATH,
                NAME,
                method,
                Some(&parameters),
                None,
                DBusCallFlags::NONE,
                DEFAULT_TIMEOUT,
                Cancellable::NONE,
            )
            .map(drop)
            .map_err(|error| {
                // Without the message, which may contain the address.
                let kind = error.kind::<DBusError>();
                note(format_args!("the file manager failed: {method}: {kind:?}"));
                classify(&error)
            })
    }
}

fn classify(error: &glib::Error) -> BusError {
    match error.kind::<DBusError>() {
        Some(
            DBusError::ServiceUnknown
            | DBusError::NameHasNoOwner
            | DBusError::SpawnServiceNotFound
            | DBusError::UnknownObject
            | DBusError::UnknownInterface
            | DBusError::UnknownMethod
            | DBusError::NotSupported,
        ) => BusError::Unsupported,
        _ => BusError::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_manager_or_method_is_told_apart_from_a_failure() {
        for (kind, expected) in [
            (DBusError::ServiceUnknown, BusError::Unsupported),
            (DBusError::UnknownMethod, BusError::Unsupported),
            (DBusError::NoReply, BusError::Failed),
            (DBusError::AccessDenied, BusError::Failed),
        ] {
            assert_eq!(classify(&glib::Error::new(kind, "x")), expected);
        }
    }

    #[test]
    fn the_parameters_have_the_type_of_the_interface() {
        let parameters = (vec!["file:///a"], "").to_variant();
        assert_eq!(parameters.type_().as_str(), "(ass)");
    }
}
