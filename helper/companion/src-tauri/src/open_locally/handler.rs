//! Which application the operating system starts for `creatorcrate-open://` and
//! `creatorcrate-social://` links. Each has a registration of its own.
//!
//! [`ProtocolHandler::inspect`] only reads. Nothing is registered unless the user asks for it.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::activation::Kind;

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub mod linux;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub mod windows;

/// The name of Companion's executable, without the extension that Windows adds.
const EXECUTABLE: &str = "creatorcrate-companion";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HandlerStatus {
    /// This very executable.
    CompanionCurrent,
    /// Companion in another place, for example an older copy.
    CompanionOtherPath,
    /// The older Windows helper.
    LegacyOpenLocally,
    /// Another application, or a command that wouldn't pass on the link.
    OtherHandler,
    /// Nothing, or an incomplete registration.
    Unregistered,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostics {
    pub status: HandlerStatus,
    /// The program that is started, for showing it in Companion Settings. Don't log it.
    pub program: Option<String>,
}

impl Diagnostics {
    fn unregistered() -> Self {
        Self {
            status: HandlerStatus::Unregistered,
            program: None,
        }
    }
}

/// What [`ProtocolHandler::unregister`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// The registration wasn't that of this executable, so nothing was changed.
    NotOwned,
    Removed,
    /// The older Windows helper is still installed and opens the links again.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    LegacyRestored,
}

pub trait ProtocolHandler {
    fn inspect(&self) -> io::Result<Diagnostics>;

    /// Makes this executable the handler, whatever was registered before. Only call this
    /// because the user asked for it.
    fn register_or_reclaim(&self) -> io::Result<Diagnostics>;

    /// Ends the registration if it belongs to this executable and is in use. Other handlers
    /// stay.
    fn unregister(&self) -> io::Result<Removal>;
}

/// Which registration Companion Settings shows and changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Store {
    /// The one that the operating system uses for the current user.
    CurrentUser,
    /// A stand-in in this directory, for testing the user interface.
    StandIn(PathBuf),
    /// A stand-in was asked for but can't be used. The real registration must not be touched
    /// instead.
    Refused,
}

impl Store {
    pub fn handler(&self, kind: Kind) -> io::Result<Box<dyn ProtocolHandler>> {
        match self {
            Self::CurrentUser => for_current_user(kind),
            Self::StandIn(directory) => stand_in(kind, directory),
            Self::Refused => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }
}

#[cfg(all(windows, not(test)))]
fn for_current_user(kind: Kind) -> io::Result<Box<dyn ProtocolHandler>> {
    let executable = std::env::current_exe()?;
    let handler = windows::WindowsHandler::new(kind, windows::CurrentUser, &executable)?;
    Ok(Box::new(handler.restoring(windows::LegacyFiles::below(dirs::data_local_dir()))))
}

#[cfg(all(target_os = "linux", not(test)))]
fn for_current_user(kind: Kind) -> io::Result<Box<dyn ProtocolHandler>> {
    let directories = linux::Directories::from_environment()?;
    let executable = std::env::current_exe()?;
    Ok(Box::new(linux::LinuxHandler::new(kind, directories, &executable)?))
}

/// Tests must never read or change the registration of the computer they run on.
#[cfg(test)]
fn for_current_user(_: Kind) -> io::Result<Box<dyn ProtocolHandler>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn stand_in(kind: Kind, directory: &Path) -> io::Result<Box<dyn ProtocolHandler>> {
    let registry = windows::RegistryFile(directory.join("registry.json"));
    let executable = std::env::current_exe()?;
    let handler = windows::WindowsHandler::new(kind, registry, &executable)?;
    let local_data = Some(directory.join("local-app-data"));
    Ok(Box::new(handler.restoring(windows::LegacyFiles::below(local_data))))
}

#[cfg(target_os = "linux")]
fn stand_in(kind: Kind, directory: &Path) -> io::Result<Box<dyn ProtocolHandler>> {
    let directories = linux::Directories {
        data: directory.join("data"),
        config: directory.join("config"),
        system_data: Vec::new(),
    };
    let executable = std::env::current_exe()?;
    Ok(Box::new(linux::LinuxHandler::new(kind, directories, &executable)?))
}
