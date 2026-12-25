//! What an installer or uninstaller asks Companion to do on the command line, without any window
//! and without a running Companion noticing.
//!
//! | Argument | Effect |
//! |---|---|
//! | `--register-open-protocol` | This executable becomes the handler of `creatorcrate-open://`. |
//! | `--register-social-protocol` | The same for `creatorcrate-social://`. |
//! | `--register-protocols` | The same for both. |
//! | `--unregister-protocols` | See [`ProtocolHandler::unregister`], for both. |
//!
//! Registering one protocol leaves the other one as it is, whoever handles it.
//!
//! [`ProtocolHandler::unregister`]: crate::open_locally::handler::ProtocolHandler::unregister

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use crate::activation::Kind;
use crate::diagnostics::note;
use crate::local_settings::{StandIn, stand_in};
use crate::open_locally::handler::{HandlerStatus, Store};

#[cfg(test)]
mod tests;

const REGISTER: &str = "--register-protocols";
const REGISTER_OPEN: &str = "--register-open-protocol";
const REGISTER_SOCIAL: &str = "--register-social-protocol";
const UNREGISTER: &str = "--unregister-protocols";
/// Whatever starts like this was meant for this module, even if it is misspelled.
const RESERVED: [&str; 2] = ["--register", "--unregister"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Task {
    Register,
    RegisterOnly(Kind),
    Unregister,
}

/// The exit codes are what an installer gets to see, so they must not change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Exit {
    Done = 0,
    /// At least one protocol couldn't be changed.
    Failed = 1,
    /// Nothing was attempted.
    InvalidArguments = 2,
}

/// Does what the command line asks for. `None` means an ordinary launch, with or without a link.
pub fn maintain() -> Option<ExitCode> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let exit = match from_arguments(&arguments)? {
        Ok(task) => run(task, &store()),
        Err(InvalidArguments) => {
            note(format_args!("maintenance refused: invalid arguments"));
            Exit::InvalidArguments
        }
    };
    Some(ExitCode::from(exit as u8))
}

#[derive(Debug, PartialEq, Eq)]
struct InvalidArguments;

/// `arguments` don't include the program itself. A task has to be the only one, so that nothing
/// in a link can add one: Windows inserts links into the command as they are.
fn from_arguments(arguments: &[OsString]) -> Option<Result<Task, InvalidArguments>> {
    if !arguments.iter().any(is_reserved) {
        return None;
    }
    Some(match arguments {
        [argument] if argument == REGISTER => Ok(Task::Register),
        [argument] if argument == REGISTER_OPEN => Ok(Task::RegisterOnly(Kind::OpenLocally)),
        [argument] if argument == REGISTER_SOCIAL => Ok(Task::RegisterOnly(Kind::SocialPoster)),
        [argument] if argument == UNREGISTER => Ok(Task::Unregister),
        _ => Err(InvalidArguments),
    })
}

fn is_reserved(argument: &OsString) -> bool {
    let argument = argument.to_string_lossy().to_ascii_lowercase();
    RESERVED.iter().any(|start| argument.starts_with(start))
}

fn store() -> Store {
    match stand_in() {
        StandIn::None => Store::CurrentUser,
        StandIn::Directory(directory) => Store::StandIn(directory),
        StandIn::Unusable => Store::Refused,
    }
}

/// A failure with one protocol doesn't keep the other one from being changed. One after the other,
/// because on Linux they share a file.
fn run(task: Task, store: &Store) -> Exit {
    let mut exit = Exit::Done;
    for kind in Kind::ALL {
        let done = match task {
            Task::RegisterOnly(only) if only != kind => continue,
            Task::Register | Task::RegisterOnly(_) => register(kind, store),
            Task::Unregister => unregister(kind, store),
        };
        if let Err(error) = done {
            note(format_args!("maintenance of {} failed: {:?}", kind.scheme(), error.kind()));
            exit = Exit::Failed;
        }
    }
    exit
}

fn register(kind: Kind, store: &Store) -> io::Result<()> {
    let now = store.handler(kind)?.register_or_reclaim()?;
    note(format_args!("maintenance registered {}: {:?}", kind.scheme(), now.status));
    match now.status {
        HandlerStatus::CompanionCurrent => Ok(()),
        // Something else takes precedence.
        _ => Err(io::ErrorKind::Other.into()),
    }
}

fn unregister(kind: Kind, store: &Store) -> io::Result<()> {
    let removal = store.handler(kind)?.unregister()?;
    note(format_args!("maintenance unregistered {}: {removal:?}", kind.scheme()));
    Ok(())
}
