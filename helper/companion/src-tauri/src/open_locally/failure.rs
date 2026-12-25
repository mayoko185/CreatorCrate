//! Why a file or folder wasn't opened, in a form that is safe to log and to show.

use serde::Serialize;

use super::request::LinkError;
use super::windows_path::PathError;

/// Never contains the path or an error message of the operating system.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Link(LinkError),
    Path(PathError),
    /// Segments that Windows would silently change, or that Linux has no equivalent for.
    AmbiguousPath,
    NoMapping,
    /// The mappings file can't be read or trusted.
    MappingsUnusable,
    MappingsOverlap,
    /// The mapped folder doesn't exist, or its drive isn't mounted.
    MountUnavailable,
    /// A symbolic link leads out of the mapped folder.
    OutsideMount,
    NotFound,
    /// Not found, but there is a name that differs only in case.
    DifferentCase,
    NotAFolder,
    NotAFile,
    /// The file system refused to answer.
    Inaccessible,
    FolderNotOpened,
    FileNotSelected,
    /// Linux only: nothing offers `org.freedesktop.FileManager1` or the method needed.
    FolderUnsupported,
    SelectionUnsupported,
}

/// What the user is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Notice {
    /// Stays the same when the text changes.
    pub code: &'static str,
    pub message: &'static str,
}

impl Notice {
    /// The text for a message outside of Companion's windows, where nothing shows the way to the
    /// settings that the message may name.
    pub fn standalone_text(&self) -> String {
        let way = if self.message.contains("Companion Settings") {
            "\n\nTo open Companion Settings, start CreatorCrate Companion, connect it to your CreatorCrate server and press Ctrl+,."
        } else {
            ""
        };
        format!("{}{way}\n\nCode: {}", self.message, self.code)
    }
}

impl Failure {
    pub fn notice(self) -> Notice {
        let (code, message) = match self {
            Self::Link(LinkError::UnsupportedVersion) => (
                "link-version",
                "This Open locally link doesn’t work with this version of Companion. Update CreatorCrate and Companion, then try again.",
            ),
            Self::Link(_) => (
                "link-invalid",
                "This Open locally link is damaged. Reload the page in CreatorCrate, then try again.",
            ),
            Self::Path(_) | Self::AmbiguousPath => (
                "path-refused",
                "Companion can’t open this path safely. Check the projects path in CreatorCrate’s Open locally settings: it has to be a folder on a Windows drive, such as D:\\Projects.",
            ),
            Self::NoMapping => (
                "mapping-missing",
                "Companion doesn’t know where these files are on this computer. In Companion Settings, add a folder mapping for the Windows projects path from CreatorCrate’s Open locally settings.",
            ),
            Self::MappingsUnusable => (
                "mappings-unusable",
                "The saved folder mappings can’t be read. Clear them in Companion Settings, then add them again.",
            ),
            Self::MappingsOverlap => (
                "mappings-overlap",
                "Two folder mappings cover the same Windows folder. Clear them in Companion Settings, then add each folder once.",
            ),
            Self::MountUnavailable => (
                "mount-unavailable",
                "The mapped folder on this computer is missing or empty. Make sure that its drive or network share is mounted, or change the mapping in Companion Settings.",
            ),
            Self::OutsideMount => (
                "outside-mapping",
                "This item is a link to a place outside the mapped folder, so Companion didn’t open it.",
            ),
            Self::NotFound => (
                "not-found",
                "The file or folder doesn’t exist on this computer. It may have been moved, renamed or deleted, or its drive isn’t connected.",
            ),
            Self::DifferentCase => (
                "not-found-case",
                "The file or folder doesn’t exist on this computer, but there is one whose name differs in uppercase and lowercase letters. Linux treats them as different names. Rename one so that both match.",
            ),
            Self::NotAFolder => (
                "not-a-folder",
                "CreatorCrate expected a folder here, but this is a file. Companion didn’t open it.",
            ),
            Self::NotAFile => (
                "not-a-file",
                "CreatorCrate expected a file here, but this is a folder or something else. Companion didn’t open it.",
            ),
            Self::Inaccessible => (
                "inaccessible",
                "Companion couldn’t access the file or folder. Check your permissions and that its drive is connected.",
            ),
            Self::FolderNotOpened => (
                "folder-not-opened",
                "The file manager couldn’t open the folder. Try again.",
            ),
            Self::FileNotSelected => (
                "file-not-selected",
                "The file manager couldn’t show the file. Try again.",
            ),
            Self::FolderUnsupported => (
                "file-manager-unsupported",
                "No file manager on this computer can open folders for other apps. Install or start one that supports it, such as Files (Nautilus), Dolphin or Nemo.",
            ),
            Self::SelectionUnsupported => (
                "selection-unsupported",
                "Your file manager can’t show a selected file for other apps. Use one that supports it, such as Files (Nautilus), Dolphin or Nemo.",
            ),
        };
        Notice { code, message }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_mapping_says_where_to_add_it_and_which_path_is_needed() {
        let message = Failure::NoMapping.notice().message;
        assert!(message.contains("Companion Settings"));
        assert!(message.contains("Windows projects path"));
    }

    #[test]
    fn failures_the_user_solves_differently_have_different_codes() {
        let failures = [
            Failure::Link(LinkError::MissingParameter),
            Failure::Link(LinkError::UnsupportedVersion),
            Failure::Path(PathError::NetworkPath),
            Failure::NoMapping,
            Failure::MappingsUnusable,
            Failure::MappingsOverlap,
            Failure::MountUnavailable,
            Failure::OutsideMount,
            Failure::NotFound,
            Failure::DifferentCase,
            Failure::NotAFolder,
            Failure::NotAFile,
            Failure::Inaccessible,
            Failure::FolderNotOpened,
            Failure::FileNotSelected,
            Failure::FolderUnsupported,
            Failure::SelectionUnsupported,
        ];
        let codes: std::collections::HashSet<_> =
            failures.iter().map(|failure| failure.notice().code).collect();
        assert_eq!(codes.len(), failures.len());
    }

    #[test]
    fn a_message_without_a_window_explains_the_way_to_the_settings() {
        for failure in [
            Failure::NoMapping,
            Failure::MappingsUnusable,
            Failure::MappingsOverlap,
            Failure::MountUnavailable,
        ] {
            let notice = failure.notice();
            let text = notice.standalone_text();
            assert!(text.starts_with(notice.message));
            assert!(text.contains("press Ctrl+,."), "{text}");
            assert!(text.ends_with(&format!("Code: {}", notice.code)));
        }
        let text = Failure::NotFound.notice().standalone_text();
        assert!(!text.contains("Companion Settings") && text.ends_with("Code: not-found"));
    }
}
