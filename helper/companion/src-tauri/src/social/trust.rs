//! Which servers may use Social Poster, and which folders of this computer each of them may
//! take files from. The user allows both, and can withdraw both in Companion Settings.
//!
//! A folder is only ever trusted together with a server, as in the older helper. Otherwise a
//! second server could name files in a folder that the user allowed for the first. It covers
//! everything in the folder, so that allowing the folder of all projects once is enough.

use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

#[cfg(windows)]
use super::legacy;
use super::failure::MediaFailure;
use super::media::check_inside;
use crate::files::{self, Access};
use crate::open_locally::windows_path::WindowsPath;
use crate::origin::InstallOrigin;
use crate::paths::Paths;
use crate::reset;

const SCHEMA_VERSION: u32 = 1;

/// The folder of a project, or of several, on this computer.
#[derive(Clone, PartialEq, Eq)]
pub struct Folder {
    /// As CreatorCrate names it. On Windows this is also where it is.
    pub windows: WindowsPath,
    /// On Linux, where the user's mapping led when the user allowed it. If the mapping leads
    /// somewhere else now, this is another folder.
    pub mounted: Option<String>,
}

/// Paths must not end up in diagnostic messages.
impl std::fmt::Debug for Folder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Folder([redacted])")
    }
}

impl Folder {
    /// Windows ignores case in names and Linux doesn't.
    fn is_same(&self, other: &Self) -> bool {
        self.windows.below(&other.windows).is_some_and(<[_]>::is_empty)
            && self.mounted == other.mounted
    }

    /// Looks at the way from this folder to `other`. `None` unless `other` has the name of
    /// something in it. An error if something on the way is missing, or if a link of any kind
    /// may lead out of this folder.
    fn way_to(&self, other: &Self) -> Option<Result<(), MediaFailure>> {
        let names = other.windows.below(&self.windows).filter(|names| !names.is_empty())?;
        let root = PathBuf::from(self.location());
        let path = match (&self.mounted, &other.mounted) {
            // On Linux nothing is known about where a folder without the other name is.
            (None, None) if cfg!(windows) => names.iter().fold(root.clone(), |path, name| path.join(name)),
            (Some(_), Some(path)) => PathBuf::from(path),
            _ => return None,
        };
        Some(check_inside(&root, &path))
    }

    /// Whether trust in this folder is trust in `other`. May block.
    pub fn covers(&self, other: &Self) -> bool {
        self.is_same(other) || matches!(self.way_to(other), Some(Ok(())))
    }

    /// Whether trust in `other` adds nothing to trust in this folder. That is also so if
    /// `other` is gone, but not if it is reached through a link.
    fn replaces(&self, other: &Self) -> bool {
        matches!(self.way_to(other), Some(Ok(()) | Err(MediaFailure::Missing)))
    }

    /// Where the files are.
    pub fn location(&self) -> String {
        self.mounted.clone().unwrap_or_else(|| self.windows.to_string())
    }
}

/// A trusted folder as Companion Settings shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderText {
    pub server: String,
    pub folder: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustError {
    /// The entry to be removed doesn't exist.
    Unknown,
    /// The file exists but can't be read or trusted. Until the user clears it, nothing counts
    /// as trusted.
    Unusable,
    Resetting,
    /// This would be the whole file system.
    TooBroad,
    NotSaved,
}

impl TrustError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unknown => "This entry no longer exists.",
            Self::Unusable => {
                "The saved Social Poster permissions can’t be read, so no server or folder is trusted. Clear them, then allow each one again when Social Poster asks."
            }
            Self::Resetting => "Finish resetting Companion first.",
            Self::TooBroad => "Social Poster can’t be allowed to use the whole file system.",
            Self::NotSaved => {
                "The Social Poster permissions couldn’t be saved. Check that this computer has free disk space, then try again."
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TrustFile {
    schema_version: u32,
    servers: Vec<String>,
    media_folders: Vec<FolderEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FolderEntry {
    server: String,
    windows_folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linux_folder: Option<String>,
}

/// Valid entries, none of them twice.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trusted {
    servers: Vec<InstallOrigin>,
    folders: Vec<(InstallOrigin, Folder)>,
}

impl Trusted {
    pub fn add_server(&mut self, server: InstallOrigin) {
        if !self.servers.contains(&server) {
            self.servers.push(server);
        }
    }

    pub fn add_folder(&mut self, server: InstallOrigin, folder: Folder) {
        if !self.folders.iter().any(|(of, known)| *of == server && known.is_same(&folder)) {
            self.folders.push((server, folder));
        }
    }

    fn covers_folder(&self, server: &InstallOrigin, folder: &Folder) -> bool {
        self.folders.iter().any(|(of, known)| of == server && known.covers(folder))
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let file: TrustFile = serde_json::from_slice(bytes).ok()?;
        if file.schema_version != SCHEMA_VERSION {
            return None;
        }
        let mut trusted = Self::default();
        for server in &file.servers {
            trusted.add_server(InstallOrigin::parse(server).ok()?);
        }
        for entry in file.media_folders {
            let folder = Folder {
                windows: WindowsPath::parse(&entry.windows_folder).ok()?,
                mounted: entry.linux_folder,
            };
            if folder.mounted.as_ref().is_some_and(|path| !is_mounted_path(path)) {
                return None;
            }
            trusted.add_folder(InstallOrigin::parse(&entry.server).ok()?, folder);
        }
        Some(trusted)
    }

    /// A missing file means that nothing is trusted yet. Never changes the file.
    pub fn load(paths: &Paths) -> Result<Self, TrustError> {
        match std::fs::read(paths.social_trust()) {
            Ok(bytes) => Self::parse(&bytes).ok_or(TrustError::Unusable),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(TrustError::Unusable),
        }
    }

    pub fn save(&self, paths: &Paths) -> io::Result<()> {
        let contents = serde_json::to_vec_pretty(&TrustFile {
            schema_version: SCHEMA_VERSION,
            servers: self.servers.iter().map(ToString::to_string).collect(),
            media_folders: self
                .folders
                .iter()
                .map(|(server, folder)| FolderEntry {
                    server: server.to_string(),
                    windows_folder: folder.windows.to_string(),
                    linux_folder: folder.mounted.clone(),
                })
                .collect(),
        })?;
        files::replace(&paths.social_trust(), &contents, Access::Private)
    }
}

/// Whether this is a canonical path other than `/`. `std::path` can't tell on Windows.
pub fn is_mounted_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|rest| {
        !rest.contains(char::is_control)
            && rest.split('/').all(|segment| !matches!(segment, "" | "." | ".."))
    })
}

/// Reads the file for every question, so that a withdrawn permission counts at once.
pub struct TrustStore {
    paths: Paths,
    /// Held while the file is read, changed and saved.
    editing: Mutex<()>,
    /// Called after every change that has been saved.
    changed: Mutex<Option<Box<dyn Fn() + Send>>>,
    #[cfg(windows)]
    legacy: Box<dyn legacy::Source>,
}

impl TrustStore {
    pub fn new(paths: Paths, #[cfg(windows)] legacy: impl legacy::Source) -> Self {
        Self {
            paths,
            editing: Mutex::default(),
            changed: Mutex::default(),
            #[cfg(windows)]
            legacy: Box::new(legacy),
        }
    }

    /// `listener` is called on any thread. It must return quickly and must not use this store.
    pub fn on_change(&self, listener: impl Fn() + Send + 'static) {
        *self.changed.lock().unwrap() = Some(Box::new(listener));
    }

    fn notify(&self) {
        if let Some(listener) = &*self.changed.lock().unwrap() {
            listener();
        }
    }

    /// Whatever is asked first, what the user allowed in the older helper is already there.
    fn lock(&self) -> MutexGuard<'_, ()> {
        let editing = self.editing.lock().unwrap();
        #[cfg(windows)]
        if !reset::is_unfinished(&self.paths) {
            legacy::import_once(&self.paths, &*self.legacy);
        }
        editing
    }

    /// Imports now, so that the first link doesn't have to wait for it.
    pub fn prepare(&self) {
        drop(self.lock());
    }

    pub fn trusts_server(&self, server: &InstallOrigin) -> bool {
        let _editing = self.lock();
        Trusted::load(&self.paths).is_ok_and(|trusted| trusted.servers.contains(server))
    }

    /// Whether the user allowed this folder or one that it is in. May block.
    pub fn trusts_folder(&self, server: &InstallOrigin, folder: &Folder) -> bool {
        let _editing = self.lock();
        Trusted::load(&self.paths).is_ok_and(|trusted| trusted.covers_folder(server, folder))
    }

    /// Only call this and the next one because the user agreed.
    pub fn trust_server(&self, server: &InstallOrigin) -> Result<(), TrustError> {
        self.change(|trusted| {
            trusted.add_server(server.clone());
            Ok(())
        })
    }

    /// This replaces the server's entries for what is in the folder.
    pub fn trust_folder(&self, server: &InstallOrigin, folder: &Folder) -> Result<(), TrustError> {
        // A `WindowsPath` is never a whole drive or network share.
        if folder.mounted.as_ref().is_some_and(|path| !is_mounted_path(path)) {
            return Err(TrustError::TooBroad);
        }
        self.change(|trusted| {
            trusted.folders.retain(|(of, known)| of != server || !folder.replaces(known));
            trusted.add_folder(server.clone(), folder.clone());
            Ok(())
        })
    }

    /// The servers and folders, as text.
    pub fn list(&self) -> Result<(Vec<String>, Vec<FolderText>), TrustError> {
        let _editing = self.lock();
        let trusted = Trusted::load(&self.paths)?;
        let servers = trusted.servers.iter().map(ToString::to_string).collect();
        let folders = trusted.folders.iter().map(|(server, folder)| FolderText {
            server: server.to_string(),
            folder: folder.location(),
        });
        Ok((servers, folders.collect()))
    }

    /// Also removes the server's folders. They would otherwise be trusted again without a
    /// question if the user allows the server later.
    pub fn remove_server(&self, server: &str) -> Result<(), TrustError> {
        self.change(|trusted| {
            let before = trusted.servers.len();
            trusted.servers.retain(|known| known.to_string() != server);
            if trusted.servers.len() == before {
                return Err(TrustError::Unknown);
            }
            trusted.folders.retain(|(of, _)| of.to_string() != server);
            Ok(())
        })
    }

    pub fn remove_folder(&self, entry: &FolderText) -> Result<(), TrustError> {
        self.change(|trusted| {
            let before = trusted.folders.len();
            trusted.folders.retain(|(server, folder)| {
                server.to_string() != entry.server || folder.location() != entry.folder
            });
            if trusted.folders.len() == before {
                return Err(TrustError::Unknown);
            }
            Ok(())
        })
    }

    /// Deletes everything. The only way on if the file is unusable.
    pub fn clear(&self) -> Result<(), TrustError> {
        let _editing = self.lock();
        // An unusable file has put off the import, which must not undo this afterwards.
        #[cfg(windows)]
        legacy::mark_completed(&self.paths).map_err(|_| TrustError::NotSaved)?;
        files::remove(&self.paths.social_trust()).map_err(|_| TrustError::NotSaved)?;
        self.notify();
        Ok(())
    }

    /// Withdraws the trust in folders that were found through mappings of these Windows
    /// folders, or through any mapping. Has to succeed before such a mapping changes.
    pub fn forget_mounted(&self, mapped: Option<&[WindowsPath]>) -> Result<(), TrustError> {
        let _editing = self.lock();
        let mut trusted = match Trusted::load(&self.paths) {
            Ok(trusted) => trusted,
            // Nothing in it is trusted.
            Err(_) => return Ok(()),
        };
        let before = trusted.folders.len();
        trusted.folders.retain(|(_, folder)| {
            folder.mounted.is_none()
                || mapped.is_some_and(|mapped| {
                    !mapped.iter().any(|root| folder.windows.below(root).is_some())
                })
        });
        if trusted.folders.len() == before {
            return Ok(());
        }
        trusted.save(&self.paths).map_err(|_| TrustError::NotSaved)?;
        self.notify();
        Ok(())
    }

    fn change(
        &self,
        change: impl FnOnce(&mut Trusted) -> Result<(), TrustError>,
    ) -> Result<(), TrustError> {
        let _editing = self.lock();
        // A reset deletes the file, and this would create it again.
        if reset::is_unfinished(&self.paths) {
            return Err(TrustError::Resetting);
        }
        let mut trusted = Trusted::load(&self.paths)?;
        change(&mut trusted)?;
        trusted.save(&self.paths).map_err(|_| TrustError::NotSaved)?;
        self.notify();
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use std::fs;

    use super::*;
    use crate::test_dir::{TempDir, link_folder};

    pub fn store(dir: &TempDir) -> TrustStore {
        TrustStore::new(
            dir.paths(),
            #[cfg(windows)]
            legacy::tests::Nothing,
        )
    }

    pub fn server(value: &str) -> InstallOrigin {
        InstallOrigin::parse(value).unwrap()
    }

    fn folder(windows: &str, mounted: Option<&str>) -> Folder {
        Folder {
            windows: WindowsPath::parse(windows).unwrap(),
            mounted: mounted.map(str::to_owned),
        }
    }

    #[test]
    fn servers_are_trusted_exactly() {
        let dir = TempDir::new("trust-servers");
        let trust = store(&dir);
        let own = server("https://cc.example");
        assert!(!trust.trusts_server(&own));
        assert!(!dir.paths().social_trust().exists(), "asking changes nothing");
        trust.trust_server(&own).unwrap();
        trust.trust_server(&server("HTTPS://CC.example:443/")).unwrap();
        assert_eq!(trust.list().unwrap().0, ["https://cc.example"]);
        assert!(store(&dir).trusts_server(&own));
        for other in [
            "http://cc.example",
            "https://cc.example:8443",
            "https://sub.cc.example",
            "https://cc.example.evil.example",
        ] {
            assert!(!trust.trusts_server(&server(other)), "{other}");
        }
    }

    /// Every window that shows the permissions has to hear of it, whoever has changed them.
    #[test]
    fn every_change_is_told_once_and_nothing_else() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = TempDir::new("trust-told");
        let trust = store(&dir);
        let told = Arc::new(AtomicUsize::new(0));
        let count = told.clone();
        trust.on_change(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let own = server("https://cc.example");
        let mapped = folder(r"D:\Projects\Item", Some("/mnt/a/Item"));
        let heard = || told.swap(0, Ordering::Relaxed);
        trust.trust_server(&own).unwrap();
        assert_eq!(heard(), 1);
        trust.trust_folder(&own, &mapped).unwrap();
        assert_eq!(heard(), 1);
        trust.forget_mounted(None).unwrap();
        assert_eq!(heard(), 1);
        trust.remove_server("https://cc.example").unwrap();
        assert_eq!(heard(), 1);
        trust.clear().unwrap();
        assert_eq!(heard(), 1);
        // Looking changes nothing, and neither does what fails.
        assert!(!trust.trusts_server(&own));
        trust.list().unwrap();
        trust.forget_mounted(None).unwrap();
        assert_eq!(trust.remove_server("https://cc.example"), Err(TrustError::Unknown));
        assert_eq!(heard(), 0);
    }

    #[test]
    fn a_folder_is_trusted_for_one_server_only() {
        let dir = TempDir::new("trust-folders");
        let trust = store(&dir);
        let (a, b) = (server("https://a.example"), server("https://b.example"));
        let project = folder(r"D:\Projects\Item", None);
        trust.trust_server(&a).unwrap();
        trust.trust_server(&b).unwrap();
        trust.trust_folder(&a, &project).unwrap();
        trust.trust_folder(&a, &folder(r"d:\projects\ITEM\", None)).unwrap();
        assert_eq!(trust.list().unwrap().1.len(), 1);
        assert!(trust.trusts_folder(&a, &folder(r"D:\PROJECTS\item", None)));
        assert!(!trust.trusts_folder(&b, &project));
        for other in [r"D:\Projects", r"D:\Projects\Item 2", r"D:\Projects\Item\Sub", r"E:\Projects\Item"] {
            assert!(!trust.trusts_folder(&a, &folder(other, None)), "{other}");
        }

        // The same Windows folder that a mapping leads elsewhere now.
        trust.trust_folder(&b, &folder(r"D:\Projects\Item", Some("/mnt/a/Item"))).unwrap();
        assert!(trust.trusts_folder(&b, &folder(r"D:\Projects\Item", Some("/mnt/a/Item"))));
        assert!(!trust.trusts_folder(&b, &folder(r"D:\Projects\Item", Some("/mnt/b/Item"))));
        assert!(!trust.trusts_folder(&b, &folder(r"D:\Projects\Item", Some("/mnt/a/item"))));
        assert!(!trust.trusts_folder(&b, &project));
    }

    /// `name` below `dir`, whether it exists or not. On Linux as if `D:\Data` was mapped to `dir`.
    fn real(dir: &TempDir, name: &str) -> Folder {
        let path = name.split('/').fold(dir.path().to_owned(), |path, part| path.join(part));
        if cfg!(windows) {
            return folder(path.to_str().unwrap(), None);
        }
        let mounted = fs::canonicalize(&path).unwrap_or(path);
        folder(&format!(r"D:\Data\{}", name.replace('/', r"\")), mounted.to_str())
    }

    fn create(dir: &TempDir, names: &[&str]) {
        for name in names {
            fs::create_dir_all(dir.path().join(name)).unwrap();
        }
    }

    #[test]
    fn a_trusted_folder_covers_everything_in_it_for_its_server() {
        let dir = TempDir::new("trust-covers");
        let trust = store(&dir);
        let (a, b) = (server("https://a.example"), server("https://b.example"));
        create(&dir, &["projects/000001-a/final", "projects/000002-b", "projects2/000003-c"]);
        let projects = real(&dir, "projects");
        trust.trust_folder(&a, &projects).unwrap();
        for name in ["projects", "projects/000001-a", "projects/000002-b", "projects/000001-a/final"] {
            assert!(trust.trusts_folder(&a, &real(&dir, name)), "{name}");
            assert!(!trust.trusts_folder(&b, &real(&dir, name)), "{name} for the other server");
        }
        for name in ["projects2", "projects2/000003-c"] {
            assert!(!trust.trusts_folder(&a, &real(&dir, name)), "{name}");
        }
        // On Linux the name that counts is only known for folders that are there.
        #[cfg(windows)]
        assert!(!trust.trusts_folder(&a, &real(&dir, "projects/missing")));
        #[cfg(target_os = "linux")]
        {
            let name = projects.windows.to_string() + r"\000001-a";
            assert!(!trust.trusts_folder(&a, &folder(&name, None)), "not mounted anywhere");
        }
        assert!(!trust.trusts_folder(&a, &projects_parent(&projects)), "never what is around it");
        #[cfg(windows)]
        {
            let other_case = projects.windows.to_string().to_uppercase() + r"\000001-A";
            assert!(trust.trusts_folder(&a, &folder(&other_case, None)));
        }

        let entry = &trust.list().unwrap().1[0];
        trust.remove_folder(entry).unwrap();
        assert!(!trust.trusts_folder(&a, &real(&dir, "projects/000001-a")));
    }

    fn projects_parent(folder: &Folder) -> Folder {
        Folder {
            windows: folder.windows.parent().unwrap(),
            mounted: folder.mounted.as_ref().map(|path| path.rsplit_once('/').unwrap().0.into()),
        }
    }

    #[test]
    fn links_do_not_lead_out_of_a_trusted_folder() {
        let dir = TempDir::new("trust-links");
        let trust = store(&dir);
        let own = server("https://a.example");
        create(&dir, &["projects/Item", "outside/Item"]);
        link_folder(&dir.path().join("outside"), &dir.path().join("projects").join("Linked"));
        trust.trust_folder(&own, &real(&dir, "projects")).unwrap();
        assert!(trust.trusts_folder(&own, &real(&dir, "projects/Item")));
        for name in ["projects/Linked", "projects/Linked/Item", "outside/Item"] {
            assert!(!trust.trusts_folder(&own, &real(&dir, name)), "{name}");
        }

        // A trusted folder that has been replaced by a link since.
        fs::rename(dir.path().join("projects"), dir.path().join("before")).unwrap();
        link_folder(&dir.path().join("outside"), &dir.path().join("projects"));
        assert!(!trust.trusts_folder(&own, &real(&dir, "projects/Item")));
    }

    #[test]
    fn a_trusted_folder_replaces_the_entries_for_what_is_in_it() {
        let dir = TempDir::new("trust-prune");
        let trust = store(&dir);
        let (a, b) = (server("https://a.example"), server("https://b.example"));
        create(&dir, &["projects/000001-a", "projects2/000003-c", "outside/Item"]);
        link_folder(&dir.path().join("outside"), &dir.path().join("projects").join("Linked"));
        let names = [
            "projects/000001-a",
            // Deleted since.
            "projects/000002-b",
            // Only seems to be in the folder, so it would no longer be trusted.
            "projects/Linked/Item",
            "projects2/000003-c",
        ];
        for of in [&a, &b] {
            for name in names {
                trust.trust_folder(of, &real(&dir, name)).unwrap();
            }
        }
        let left = |of: &InstallOrigin| -> Vec<_> {
            let folders = trust.list().unwrap().1.into_iter();
            folders.filter(|it| it.server == of.to_string()).map(|it| it.folder).collect()
        };
        assert_eq!(left(&a).len(), 4, "entries next to each other stay");
        trust.trust_folder(&a, &real(&dir, "projects")).unwrap();
        let expected = ["projects/Linked/Item", "projects2/000003-c", "projects"];
        assert_eq!(left(&a), expected.map(|name| real(&dir, name).location()));
        assert_eq!(left(&b), names.map(|name| real(&dir, name).location()));
        for name in names.into_iter().filter(|name| !name.ends_with("-b")) {
            assert!(trust.trusts_folder(&a, &real(&dir, name)), "{name}");
        }
    }

    #[test]
    fn a_whole_file_system_cannot_be_trusted() {
        let dir = TempDir::new("trust-broad");
        let trust = store(&dir);
        let own = server("https://a.example");
        for mounted in ["/", "", "//", "/mnt/", "/mnt/..", "mnt"] {
            let refused = trust.trust_folder(&own, &folder(r"D:\Projects", Some(mounted)));
            assert_eq!(refused, Err(TrustError::TooBroad), "{mounted}");
        }
        for windows in [r"G:\", "G:", r"\\server\share", r"\\server\share\projects", "/"] {
            assert!(WindowsPath::parse(windows).is_err(), "{windows}");
        }
        assert!(!dir.paths().social_trust().exists());
    }

    #[test]
    fn entries_can_be_removed_one_by_one() {
        let dir = TempDir::new("trust-remove");
        let trust = store(&dir);
        let (a, b) = (server("https://a.example"), server("https://b.example"));
        for of in [&a, &b] {
            trust.trust_server(of).unwrap();
            trust.trust_folder(of, &folder(r"D:\One", None)).unwrap();
            trust.trust_folder(of, &folder(r"D:\Two", None)).unwrap();
        }
        let one = FolderText {
            server: a.to_string(),
            folder: r"D:\One".into(),
        };
        trust.remove_folder(&one).unwrap();
        assert_eq!(trust.remove_folder(&one), Err(TrustError::Unknown));
        assert!(!trust.trusts_folder(&a, &folder(r"D:\One", None)));
        assert!(trust.trusts_folder(&a, &folder(r"D:\Two", None)));
        assert!(trust.trusts_folder(&b, &folder(r"D:\One", None)));

        trust.remove_server("https://b.example").unwrap();
        assert_eq!(trust.remove_server("https://b.example"), Err(TrustError::Unknown));
        trust.trust_server(&b).unwrap();
        assert!(!trust.trusts_folder(&b, &folder(r"D:\One", None)));
        assert_eq!(trust.list().unwrap().1.len(), 1);
    }

    #[test]
    fn an_unusable_file_trusts_nothing_and_is_kept_until_it_is_cleared() {
        let dir = TempDir::new("trust-unusable");
        let trust = store(&dir);
        let own = server("https://a.example");
        let file = dir.paths().social_trust();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let entry = |folder: &str| {
            format!(r#"{{"schemaVersion":1,"servers":["https://a.example"],"mediaFolders":[{folder}]}}"#)
        };
        for contents in [
            "{".to_owned(),
            "[]".into(),
            r#"{"schemaVersion":2,"servers":["https://a.example"],"mediaFolders":[]}"#.into(),
            r#"{"schemaVersion":1,"servers":["https://a.example/x"],"mediaFolders":[]}"#.into(),
            r#"{"schemaVersion":1,"servers":["https://a.example"],"mediaFolders":[],"x":1}"#.into(),
            entry(r#"{"server":"https://a.example","windowsFolder":"D:\\"}"#),
            entry(r#"{"server":"https://a.example","windowsFolder":"D:\\a\\..\\b"}"#),
            entry(r#"{"server":"a","windowsFolder":"D:\\a"}"#),
            entry(r#"{"server":"https://a.example","windowsFolder":"D:\\a","linuxFolder":"/a/../b"}"#),
        ] {
            fs::write(&file, &contents).unwrap();
            assert!(!trust.trusts_server(&own), "{contents}");
            assert_eq!(trust.list(), Err(TrustError::Unusable), "{contents}");
            assert_eq!(trust.trust_server(&own), Err(TrustError::Unusable));
            assert_eq!(trust.forget_mounted(None), Ok(()));
            assert_eq!(fs::read_to_string(&file).unwrap(), contents);
        }
        trust.clear().unwrap();
        trust.clear().unwrap();
        trust.trust_server(&own).unwrap();
        assert!(trust.trusts_server(&own));
    }

    #[test]
    fn nothing_is_saved_during_a_reset() {
        let dir = TempDir::new("trust-reset");
        let trust = store(&dir);
        reset::mark(&dir.paths(), &[]).unwrap();
        let own = server("https://a.example");
        assert_eq!(trust.trust_server(&own), Err(TrustError::Resetting));
        assert!(!dir.paths().social_trust().exists());
    }

    #[test]
    fn changed_mappings_take_their_folders_along() {
        let dir = TempDir::new("trust-mounted");
        let trust = store(&dir);
        let own = server("https://a.example");
        let fill = || {
            for (windows, mounted) in [
                (r"D:\Projects\A", Some("/mnt/p/A")),
                (r"D:\Projects\B", Some("/mnt/p/B")),
                (r"D:\Projects2\C", Some("/mnt/q/C")),
                (r"D:\Projects\D", None),
            ] {
                trust.trust_folder(&own, &folder(windows, mounted)).unwrap();
            }
        };
        let left = || -> Vec<_> {
            trust.list().unwrap().1.into_iter().map(|entry| entry.folder).collect()
        };
        fill();
        let root = |path| WindowsPath::parse(path).unwrap();
        trust.forget_mounted(Some(&[])).unwrap();
        assert_eq!(left().len(), 4);
        trust.forget_mounted(Some(&[root(r"d:\projects")])).unwrap();
        assert_eq!(left(), ["/mnt/q/C", r"D:\Projects\D"]);
        fill();
        trust.forget_mounted(None).unwrap();
        assert_eq!(left(), [r"D:\Projects\D"]);

        // The mapped folder itself, which has replaced its projects.
        fill();
        trust.trust_folder(&own, &folder(r"D:\Projects", Some("/mnt/p"))).unwrap();
        trust.forget_mounted(Some(&[root(r"D:\Projects")])).unwrap();
        assert_eq!(left(), [r"D:\Projects\D", "/mnt/q/C"]);
    }
}
