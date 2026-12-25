//! Locations of everything Companion stores.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

pub const DATA_DIR_VAR: &str = "CREATORCRATE_COMPANION_DATA_DIR";
const DIRECTORY: &str = "app.creatorcrate.companion";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    root: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PathError {
    /// The override is set but unusable. Falling back to the real profile would defeat
    /// the isolation the override was set for.
    InvalidOverride,
    NoPlatformDirectory,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOverride => write!(f, "{DATA_DIR_VAR} must be an absolute path"),
            Self::NoPlatformDirectory => f.write_str("no local application data directory found"),
        }
    }
}

impl std::error::Error for PathError {}

impl Paths {
    pub fn from_environment() -> Result<Self, PathError> {
        Self::resolve(std::env::var_os(DATA_DIR_VAR), dirs::data_local_dir())
    }

    fn resolve(
        override_dir: Option<OsString>,
        platform_dir: Option<PathBuf>,
    ) -> Result<Self, PathError> {
        let root = match override_dir {
            Some(value) => {
                let path = PathBuf::from(value);
                if !path.is_absolute() {
                    return Err(PathError::InvalidOverride);
                }
                path
            }
            None => platform_dir
                .ok_or(PathError::NoPlatformDirectory)?
                .join(DIRECTORY),
        };
        Ok(Self { root })
    }

    #[cfg(test)]
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    fn config_directory(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_directory().join("companion.json")
    }

    /// Exists if the user has logged out and that couldn't be saved in [`Self::config_file`].
    /// Only that it exists counts.
    pub fn login_pause(&self) -> PathBuf {
        self.config_directory().join("auto-login-paused")
    }

    /// Where the user's Windows folders are on this Linux computer.
    pub fn open_locally_mappings(&self) -> PathBuf {
        self.config_directory().join("open-locally-mappings.json")
    }

    /// Exists while a reset is unfinished.
    pub fn reset_marker(&self) -> PathBuf {
        self.config_directory().join("reset-unfinished")
    }

    /// The servers and folders that the user allowed Social Poster to use.
    pub fn social_trust(&self) -> PathBuf {
        self.config_directory().join("social-trust.json")
    }

    /// Exists once the permissions of the older Windows helper have been imported.
    ///
    /// A reset must keep it. Otherwise the next launch would import them again, although the
    /// user has just reset Companion.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn legacy_import_marker(&self) -> PathBuf {
        self.config_directory()
            .join("legacy-windows-trust-import-completed")
    }

    /// WebView profile of the `main` window: the WebView2 user-data directory on Windows,
    /// and the base of WebKitGTK's data and cache directories on Linux.
    ///
    /// Nothing else may be stored here, so that the CreatorCrate session can be cleared by
    /// removing this one directory.
    pub fn main_profile(&self) -> PathBuf {
        self.root.join("webview").join("main")
    }

    /// WebView profile of Companion's own UI, kept apart from CreatorCrate's cookies.
    pub fn local_profile(&self) -> PathBuf {
        self.root.join("webview").join("local")
    }

    /// Files that Social Poster downloaded, in one directory for each session. Nothing else
    /// may be stored here, because whatever is here gets deleted.
    pub fn social_staging(&self) -> PathBuf {
        self.root.join("social-staging")
    }

    pub fn create_config_directory(&self) -> io::Result<()> {
        create_private(&self.config_directory())
    }

    /// A reset removes the profile of `main`, so this also has to run before that opens.
    pub fn create(&self) -> io::Result<()> {
        create_private(&self.root)?;
        create_private(&self.main_profile())?;
        create_private(&self.local_profile())
    }
}

/// Session cookies live below these directories, so other users must not read them.
/// Windows already restricts the local application data directory.
pub fn create_private(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn override_replaces_the_platform_directory_entirely() {
        let root = absolute("companion-override");
        let paths = Paths::resolve(Some(root.clone().into()), Some(absolute("platform"))).unwrap();
        for path in [
            paths.config_file(),
            paths.main_profile(),
            paths.local_profile(),
        ] {
            assert!(path.starts_with(&root), "{path:?}");
        }
    }

    #[test]
    fn unusable_override_never_falls_back_to_the_real_profile() {
        for value in ["", "relative/dir", "."] {
            assert_eq!(
                Paths::resolve(Some(value.into()), Some(absolute("platform"))),
                Err(PathError::InvalidOverride),
                "{value:?}"
            );
        }
    }

    #[test]
    fn default_root_is_owned_by_companion() {
        let base = absolute("platform");
        let paths = Paths::resolve(None, Some(base.clone())).unwrap();
        assert!(paths.config_file().starts_with(base.join(DIRECTORY)));
        assert_eq!(
            Paths::resolve(None, None),
            Err(PathError::NoPlatformDirectory)
        );
    }

    #[test]
    fn main_profile_holds_neither_config_nor_local_ui_data() {
        let paths = Paths::resolve(None, Some(absolute("platform"))).unwrap();
        let main = paths.main_profile();
        for path in [
            paths.config_file(),
            paths.login_pause(),
            paths.open_locally_mappings(),
            paths.social_trust(),
            paths.social_staging(),
            paths.reset_marker(),
            paths.legacy_import_marker(),
        ] {
            assert!(!path.starts_with(&main), "{path:?}");
        }
        assert!(!paths.local_profile().starts_with(&main));
        assert!(!main.starts_with(paths.local_profile()));
    }
}
