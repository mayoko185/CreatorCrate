//! Takes over, once, what the user allowed in the older Windows helper.
//!
//! The helper's registry keys are only read. They stay for going back to it.

use std::io;

use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

use super::trust::{Folder, Trusted};
use crate::diagnostics::note;
use crate::files::{self, Access};
use crate::open_locally::handler::windows::RegistryFile;
#[cfg(not(test))]
use crate::open_locally::handler::windows::texts_of_current_user;
use crate::open_locally::windows_path::WindowsPath;
use crate::origin::InstallOrigin;
use crate::paths::Paths;

/// `WindowsTrustedOriginStore.cs`: name and text are both the origin.
const SERVERS: &str = r"Software\CreatorCrate\SocialPreparation\TrustedOrigins";
/// `WindowsTrustedMediaRootStore.cs`: the text is the origin, [`SEPARATOR`] and the folder. The
/// name is the SHA-256 hash of the text.
const FOLDERS: &str = r"Software\CreatorCrate\SocialPreparation\TrustedMediaRoots";
const SEPARATOR: char = '\u{1f}';

/// Reads values below `HKEY_CURRENT_USER`. It can't change any.
pub trait Source: Send + Sync + 'static {
    /// The names and texts of all `REG_SZ` values of a key. None if the key doesn't exist.
    fn texts(&self, key: &str) -> io::Result<Vec<(String, String)>>;
}

/// Does nothing if the import was completed before, even if everything imported has been
/// removed since. If it fails it is tried again later. The caller has to hold the lock of the
/// trust file.
pub fn import_once(paths: &Paths, source: &dyn Source) {
    // If that can't be told, entries that the user has removed might come back.
    if paths.legacy_import_marker().try_exists().unwrap_or(true) {
        return;
    }
    match import(paths, source) {
        Ok((imported, refused)) => note(format_args!(
            "imported {imported} permissions of the older helper, refused {refused}"
        )),
        Err(error) => note(format_args!(
            "permissions of the older helper not imported: {:?}",
            error.kind()
        )),
    }
}

fn import(paths: &Paths, source: &dyn Source) -> io::Result<(usize, usize)> {
    let servers = source.texts(SERVERS)?;
    let folders = source.texts(FOLDERS)?;
    let mut trusted = Trusted::load(paths).map_err(|_| io::ErrorKind::InvalidData)?;
    let found = servers.len() + folders.len();
    let mut imported = 0;
    for server in servers.iter().filter_map(|(name, text)| server(name, text)) {
        trusted.add_server(server);
        imported += 1;
    }
    for (server, folder) in folders.iter().filter_map(|(name, text)| folder(name, text)) {
        trusted.add_folder(server, folder);
        imported += 1;
    }

    let file = paths.social_trust();
    let before = std::fs::read(&file).ok();
    if imported > 0 {
        trusted.save(paths)?;
    }
    mark_completed(paths).inspect_err(|_| {
        // Otherwise the next import would bring back what the user removes until then.
        let _ = match before {
            Some(before) => files::replace(&file, &before, Access::Private),
            None => files::remove(&file),
        };
    })?;
    Ok((imported, found - imported))
}

/// From now on nothing is imported any more.
pub fn mark_completed(paths: &Paths) -> io::Result<()> {
    let marker = paths.legacy_import_marker();
    if marker.try_exists()? {
        return Ok(());
    }
    files::replace(&marker, b"", Access::Default)
}

fn server(name: &str, text: &str) -> Option<InstallOrigin> {
    // The helper refuses these too. `InstallOrigin` would only trim them.
    if !name.eq_ignore_ascii_case(text) || text.contains(|it: char| it.is_whitespace() || it.is_control()) {
        return None;
    }
    InstallOrigin::parse(text).ok()
}

fn folder(name: &str, text: &str) -> Option<(InstallOrigin, Folder)> {
    if !name.eq_ignore_ascii_case(&hash(text)?) {
        return None;
    }
    let (origin, folder) = text.split_once(SEPARATOR)?;
    let windows = WindowsPath::parse(folder)
        .ok()
        .filter(|path| !path.has_repeated_separators() && !path.is_ambiguous())?;
    let folder = Folder {
        windows,
        mounted: None,
    };
    Some((server(origin, origin)?, folder))
}

/// SHA-256 in hexadecimal.
fn hash(text: &str) -> Option<String> {
    let mut digest = [0; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, text.as_bytes(), &mut digest) }
        .is_ok()
        .then(|| digest.iter().map(|byte| format!("{byte:02X}")).collect())
}

/// Where the older helper's values come from. Like the handler registration, they can be
/// replaced by a file for testing the user interface.
pub enum Registry {
    CurrentUser,
    StandIn(std::path::PathBuf),
    /// A stand-in was asked for but can't be used. The real values must not be read instead.
    Refused,
}

impl Source for Registry {
    fn texts(&self, key: &str) -> io::Result<Vec<(String, String)>> {
        match self {
            Self::CurrentUser => texts_of_current_user(key),
            Self::StandIn(directory) => RegistryFile(directory.join("registry.json")).texts(key),
            Self::Refused => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }
}

/// Tests must never read the registry of the computer they run on.
#[cfg(test)]
fn texts_of_current_user(_: &str) -> io::Result<Vec<(String, String)>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
pub mod tests {
    use std::fs;

    use super::*;
    use crate::reset;
    use crate::social::trust::TrustStore;
    use crate::social::trust::tests::server as origin;
    use crate::test_dir::TempDir;

    /// A computer that never had the older helper.
    pub struct Nothing;

    impl Source for Nothing {
        fn texts(&self, _: &str) -> io::Result<Vec<(String, String)>> {
            Ok(Vec::new())
        }
    }

    struct Helper {
        servers: Vec<(String, String)>,
        folders: Vec<(String, String)>,
        broken: bool,
    }

    impl Source for Helper {
        fn texts(&self, key: &str) -> io::Result<Vec<(String, String)>> {
            match key {
                r"Software\CreatorCrate\SocialPreparation\TrustedOrigins" => Ok(self.servers.clone()),
                _ if self.broken => Err(io::ErrorKind::PermissionDenied.into()),
                r"Software\CreatorCrate\SocialPreparation\TrustedMediaRoots" => Ok(self.folders.clone()),
                other => panic!("{other}"),
            }
        }
    }

    fn pair(name: &str, text: &str) -> (String, String) {
        (name.into(), text.into())
    }

    fn folder_value(origin: &str, folder: &str) -> (String, String) {
        let text = format!("{origin}\u{1f}{folder}");
        (hash(&text).unwrap(), text)
    }

    fn helper() -> Helper {
        let server = |text: &str| pair(text, text);
        Helper {
            servers: vec![
                server("https://cc.example"),
                server("http://192.168.1.20:3000"),
                // Not from the helper, or unsafe.
                server(""),
                server("https://cc.example/path"),
                server("https://user:secret@cc.example"),
                server("ftp://cc.example"),
                server(" https://spaces.example"),
                server("https://line.example\n"),
                pair("https://other.example", "https://evil.example"),
            ],
            folders: vec![
                folder_value("https://cc.example", r"D:\Projects\Größe"),
                folder_value("https://other.example", r"D:\Projects\Item"),
                folder_value("https://cc.example", r"D:\"),
                folder_value("https://cc.example", r"\\nas\share"),
                folder_value("https://cc.example", r"D:\a\..\b"),
                folder_value("https://cc.example", r"D:\a\\b"),
                folder_value("https://cc.example", r"D:\a\b."),
                folder_value("nonsense", r"D:\Projects"),
                pair("ABCDEF", "https://cc.example\u{1f}D:\\Renamed"),
                pair(&hash("no separator").unwrap(), "no separator"),
            ],
            broken: false,
        }
    }

    #[test]
    fn the_hash_is_the_one_that_the_helper_uses() {
        assert_eq!(
            hash("abc").unwrap(),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
    }

    #[test]
    fn valid_permissions_are_taken_over_once_and_never_again() {
        let dir = TempDir::new("legacy-import");
        let paths = dir.paths();
        let trust = TrustStore::new(paths.clone(), helper());
        let (servers, folders) = trust.list().unwrap();
        assert_eq!(servers, ["https://cc.example", "http://192.168.1.20:3000"]);
        let folders: Vec<_> = folders.iter().map(|it| (&*it.server, &*it.folder)).collect();
        assert_eq!(
            folders,
            [
                ("https://cc.example", r"D:\Projects\Größe"),
                ("https://other.example", r"D:\Projects\Item"),
            ]
        );
        assert!(paths.legacy_import_marker().exists());

        trust.remove_server("https://cc.example").unwrap();
        assert!(!trust.trusts_server(&origin("https://cc.example")));
        drop(trust);
        let relaunched = TrustStore::new(paths.clone(), helper());
        assert_eq!(relaunched.list().unwrap().0, ["http://192.168.1.20:3000"]);

        // A reset deletes the file and keeps the marker.
        fs::remove_file(paths.social_trust()).unwrap();
        assert_eq!(TrustStore::new(paths, helper()).list().unwrap(), (vec![], vec![]));
    }

    #[test]
    fn a_stand_in_replaces_the_registry() {
        let dir = TempDir::new("legacy-stand-in");
        let directory = dir.path().join("handler");
        fs::create_dir_all(&directory).unwrap();
        let (name, text) = folder_value("https://cc.example", r"D:\Projects\Item");
        let values = serde_json::json!({
            format!("HKCU|{SERVERS}|https://cc.example"): "https://cc.example",
            format!("HKCU|{FOLDERS}|{name}"): text,
            format!("HKLM|{SERVERS}|https://other.example"): "https://other.example",
        });
        let file = directory.join("registry.json");
        fs::write(&file, values.to_string()).unwrap();
        let trust = TrustStore::new(dir.paths(), Registry::StandIn(directory));
        let (servers, folders) = trust.list().unwrap();
        assert_eq!((servers.len(), folders.len()), (1, 1));
        assert_eq!(fs::read_to_string(file).unwrap(), values.to_string());

        let dir = TempDir::new("legacy-refused");
        let trust = TrustStore::new(dir.paths(), Registry::Refused);
        assert_eq!(trust.list().unwrap(), (vec![], vec![]));
        assert!(!dir.paths().legacy_import_marker().exists());
    }

    #[test]
    fn existing_permissions_are_kept() {
        let dir = TempDir::new("legacy-merge");
        let mut before = Trusted::default();
        before.add_server(origin("https://new.example"));
        before.add_server(origin("https://cc.example"));
        before.save(&dir.paths()).unwrap();
        let trust = TrustStore::new(dir.paths(), helper());
        assert_eq!(
            trust.list().unwrap().0,
            ["https://new.example", "https://cc.example", "http://192.168.1.20:3000"]
        );
    }

    #[test]
    fn an_import_that_fails_changes_nothing_and_is_repeated() {
        let dir = TempDir::new("legacy-broken");
        let paths = dir.paths();
        let broken = Helper {
            broken: true,
            ..helper()
        };
        assert_eq!(TrustStore::new(paths.clone(), broken).list().unwrap(), (vec![], vec![]));
        assert!(!paths.legacy_import_marker().exists());
        assert!(!paths.social_trust().exists());
        assert_eq!(TrustStore::new(paths, helper()).list().unwrap().0.len(), 2);

        // A file that the user has to clear first. Clearing it is final.
        let dir = TempDir::new("legacy-unusable");
        let paths = dir.paths();
        paths.create_config_directory().unwrap();
        fs::write(paths.social_trust(), "{").unwrap();
        let trust = TrustStore::new(paths.clone(), helper());
        assert!(trust.list().is_err());
        assert!(!paths.legacy_import_marker().exists());
        trust.clear().unwrap();
        assert_eq!(trust.list().unwrap(), (vec![], vec![]));
    }

    #[test]
    fn without_a_marker_nothing_stays_imported() {
        let dir = TempDir::new("legacy-no-marker");
        let paths = dir.paths();
        // A directory in its place can't be replaced by the marker.
        let temporary = paths
            .legacy_import_marker()
            .with_file_name(format!("legacy-windows-trust-import-completed.{}.tmp", std::process::id()));
        fs::create_dir_all(temporary.join("occupied")).unwrap();
        let trust = TrustStore::new(paths.clone(), helper());
        assert_eq!(trust.list().unwrap(), (vec![], vec![]));
        assert!(!paths.social_trust().exists());
        fs::remove_dir_all(&temporary).unwrap();
        assert_eq!(trust.list().unwrap().0.len(), 2);
    }

    #[test]
    fn nothing_is_imported_during_a_reset() {
        let dir = TempDir::new("legacy-reset");
        reset::mark(&dir.paths(), &[]).unwrap();
        let trust = TrustStore::new(dir.paths(), helper());
        trust.prepare();
        assert!(!dir.paths().social_trust().exists());
        assert!(!dir.paths().legacy_import_marker().exists());
        reset::unmark(&dir.paths()).unwrap();
        trust.prepare();
        assert!(dir.paths().legacy_import_marker().exists());
    }
}
