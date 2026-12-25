//! Asks the operating system's file manager to show something.

use std::path::Path;

use super::failure::Failure;
use super::request::Mode;

#[cfg(windows)]
mod explorer;
#[cfg(target_os = "linux")]
mod session_bus;

/// `target` exists and has the type that `mode` needs. May block.
pub trait Launcher: Send + Sync + 'static {
    fn launch(&self, target: &Path, mode: Mode) -> Result<(), Failure>;
}

#[cfg(windows)]
pub fn system() -> impl Launcher {
    explorer::Explorer
}

#[cfg(target_os = "linux")]
pub fn system() -> impl Launcher {
    FileManager(session_bus::SessionBus)
}

/// The `org.freedesktop.FileManager1` interface that Linux file managers offer.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct FileManager<B>(pub B);

/// Calls a method of that interface with one address and no startup ID.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub trait Bus: Send + Sync + 'static {
    fn call(&self, method: &str, uri: &str) -> Result<(), BusError>;
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusError {
    /// There is no session bus, no file manager on it, or it doesn't know the method.
    Unsupported,
    Failed,
}

impl<B: Bus> Launcher for FileManager<B> {
    fn launch(&self, target: &Path, mode: Mode) -> Result<(), Failure> {
        let method = match mode {
            Mode::OpenFolder => "ShowFolders",
            Mode::SelectFile => "ShowItems",
        };
        // Opening the folder instead of selecting the file would hide the problem.
        self.0
            .call(method, &file_uri(target))
            .map_err(|error| match (mode, error) {
                (Mode::OpenFolder, BusError::Unsupported) => Failure::FolderUnsupported,
                (Mode::OpenFolder, BusError::Failed) => Failure::FolderNotOpened,
                (Mode::SelectFile, BusError::Unsupported) => Failure::SelectionUnsupported,
                (Mode::SelectFile, BusError::Failed) => Failure::FileNotSelected,
            })
    }
}

/// The `file://` address of an absolute POSIX path, which doesn't have to be UTF-8.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct FakeBus {
        calls: Mutex<Vec<(String, String)>>,
        result: Result<(), BusError>,
    }

    /// Returns the result and every call that was made.
    fn launch(
        path: &str,
        mode: Mode,
        result: Result<(), BusError>,
    ) -> (Result<(), Failure>, Vec<(String, String)>) {
        let manager = FileManager(FakeBus {
            calls: Mutex::default(),
            result,
        });
        let launched = manager.launch(Path::new(path), mode);
        (launched, manager.0.calls.into_inner().unwrap())
    }

    impl Bus for FakeBus {
        fn call(&self, method: &str, uri: &str) -> Result<(), BusError> {
            self.calls.lock().unwrap().push((method.into(), uri.into()));
            self.result
        }
    }

    #[test]
    fn each_mode_uses_its_own_method() {
        for (mode, method) in [
            (Mode::OpenFolder, "ShowFolders"),
            (Mode::SelectFile, "ShowItems"),
        ] {
            let (result, calls) = launch("/mnt/a", mode, Ok(()));
            assert_eq!(result, Ok(()));
            assert_eq!(calls, [(method.to_owned(), "file:///mnt/a".to_owned())]);
        }
    }

    #[test]
    fn an_unsupported_or_failed_call_is_reported_without_a_second_attempt() {
        for (mode, error, expected) in [
            (Mode::OpenFolder, BusError::Unsupported, Failure::FolderUnsupported),
            (Mode::OpenFolder, BusError::Failed, Failure::FolderNotOpened),
            (Mode::SelectFile, BusError::Unsupported, Failure::SelectionUnsupported),
            (Mode::SelectFile, BusError::Failed, Failure::FileNotSelected),
        ] {
            let (result, calls) = launch("/mnt/a", mode, Err(error));
            assert_eq!(result, Err(expected));
            assert_eq!(calls.len(), 1, "must not fall back to another method");
        }
    }

    #[test]
    fn addresses_are_encoded() {
        for (path, uri) in [
            ("/mnt/My Art/a-b_c.d~e", "file:///mnt/My%20Art/a-b_c.d~e"),
            ("/a#b?c%20d", "file:///a%23b%3Fc%2520d"),
            ("/Größe/猫", "file:///Gr%C3%B6%C3%9Fe/%E7%8C%AB"),
            ("/a&b=c+d;e:f\"'", "file:///a%26b%3Dc%2Bd%3Be%3Af%22%27"),
        ] {
            assert_eq!(file_uri(Path::new(path)), uri);
        }
    }
}
