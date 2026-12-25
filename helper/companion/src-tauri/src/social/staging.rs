//! Downloaded files, in `social-staging/<session>/<asset>/<file name>`.
//!
//! The browser may still read a file after the user has closed the window, so completed
//! downloads stay for 24 hours. A session that failed or was cancelled leaves nothing.
//!
//! Only what this module created gets deleted: a directory with the name of a session and the
//! [`MARKER`] in it, and only if it contains nothing but such files.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::api::Asset;
use super::failure::{Failure, MediaFailure};
use super::media::{check_file, is_redirected};
use crate::diagnostics::note;
use crate::paths::{Paths, create_private};

/// Its time is when the session was last used.
const MARKER: &str = ".companion-social-staging";
const MARKER_TEXT: &str = "companion-social-staging-v1";
const PARTIAL: &str = ".partial";
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
/// A later time than this is a clock that was wrong, not a use in the future.
const CLOCK_TOLERANCE: Duration = Duration::from_secs(5 * 60);
/// Bytes in UTF-8. File systems allow 255, and Windows limits whole paths as well.
const MAX_NAME: usize = 180;

pub struct Staging {
    root: PathBuf,
    /// Sessions of this process, whose files are in use. No other process has any.
    active: Mutex<HashSet<String>>,
}

impl Staging {
    pub fn new(paths: &Paths) -> Arc<Self> {
        Arc::new(Self {
            root: paths.social_staging(),
            active: Mutex::default(),
        })
    }

    /// Creates nothing yet. `session` has to be a name that [`is_session_name`] accepts.
    pub fn open(self: &Arc<Self>, session: &str) -> StagedFiles {
        debug_assert!(is_session_name(session));
        self.active.lock().unwrap().insert(session.to_owned());
        StagedFiles {
            directory: self.root.join(session),
            session: session.to_owned(),
            staging: self.clone(),
            discarded: AtomicBool::new(false),
        }
    }

    /// Deletes what sessions left behind more than 24 hours before `now`.
    pub fn sweep(&self, now: SystemTime) {
        if !is_plain_directory(&self.root) {
            return;
        }
        for entry in fs::read_dir(&self.root).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| is_session_name(name)) else {
                continue;
            };
            // Held, so that the session can't begin in the meantime.
            let active = self.active.lock().unwrap();
            if !active.contains(name) && has_expired(&entry.path(), now) {
                let removed = remove_session(&entry.path()).is_ok();
                note(format_args!("expired Social Poster files removed: {removed}"));
            }
        }
    }
}

/// Whether any session has left something behind that is Companion's own.
pub fn has_any(paths: &Paths) -> bool {
    let root = paths.social_staging();
    is_plain_directory(&root)
        && fs::read_dir(&root).into_iter().flatten().flatten().any(|entry| {
            entry.file_name().to_str().is_some_and(is_session_name) && has_marker(&entry.path())
        })
}

/// 32 lowercase hexadecimal digits.
pub fn is_session_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|it| matches!(it, b'0'..=b'9' | b'a'..=b'f'))
}

/// The downloads of one session. Dropping this ends the use of them.
pub struct StagedFiles {
    directory: PathBuf,
    session: String,
    staging: Arc<Staging>,
    discarded: AtomicBool,
}

impl StagedFiles {
    /// Creates the file of `asset` with what `fill` writes. If anything fails, there is none.
    pub fn store(
        &self,
        asset: &Asset,
        fill: impl FnOnce(&mut File) -> Result<(), Failure>,
    ) -> Result<PathBuf, Failure> {
        let unavailable = |_: io::Error| Failure::Media(MediaFailure::StagingUnavailable);
        self.create().map_err(unavailable)?;
        let path = self.path(asset);
        let folder = path.parent().unwrap_or(&self.directory);
        create_private(folder).map_err(unavailable)?;
        if !is_plain_directory(folder) {
            return Err(Failure::Media(MediaFailure::StagingUnavailable));
        }
        let partial = folder.join(PARTIAL);
        let written = (|| {
            remove_file(&partial).map_err(unavailable)?;
            let mut options = File::options();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&partial).map_err(unavailable)?;
            fill(&mut file)?;
            drop(file);
            fs::rename(&partial, &path).map_err(unavailable)
        })();
        if written.is_err() {
            let _ = remove_file(&partial);
        }
        written.map(|()| path)
    }

    /// Whether `path` is the complete file of `asset`, right where [`Self::store`] put it.
    pub fn check(&self, asset: &Asset, path: &Path) -> Result<(), MediaFailure> {
        let folder = path.parent().ok_or(MediaFailure::Unsafe)?;
        if path != self.path(asset) {
            return Err(MediaFailure::Unsafe);
        }
        for directory in [&self.staging.root, &self.directory, folder] {
            match fs::symlink_metadata(directory) {
                Ok(metadata) if metadata.is_dir() && !is_redirected(&metadata) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(MediaFailure::Missing);
                }
                _ => return Err(MediaFailure::Unsafe),
            }
        }
        check_file(path, asset.size)
    }

    /// The directory of the session, if it is there and Companion's own.
    pub fn directory(&self) -> Result<PathBuf, MediaFailure> {
        if is_plain_directory(&self.staging.root) && has_marker(&self.directory) {
            Ok(self.directory.clone())
        } else {
            Err(MediaFailure::Missing)
        }
    }

    /// Deletes everything once the files aren't used any more, instead of keeping it.
    pub fn discard(&self) {
        self.discarded.store(true, Ordering::Relaxed);
    }

    fn path(&self, asset: &Asset) -> PathBuf {
        let name = file_name(&asset.name, &asset.extension);
        self.directory.join(asset.id.to_string()).join(name)
    }

    fn create(&self) -> io::Result<()> {
        create_private(&self.staging.root)?;
        if !is_plain_directory(&self.staging.root) {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        create_private(&self.directory)?;
        if !is_plain_directory(&self.directory) {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        if !has_marker(&self.directory) {
            // Never adopts a directory that someone else has filled.
            if fs::read_dir(&self.directory)?.next().is_some() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::write(self.directory.join(MARKER), MARKER_TEXT)?;
        }
        Ok(())
    }
}

impl Drop for StagedFiles {
    fn drop(&mut self) {
        if self.discarded.load(Ordering::Relaxed) {
            if is_plain_directory(&self.staging.root) && self.directory.exists() {
                let removed = remove_session(&self.directory).is_ok();
                note(format_args!("Social Poster files discarded: {removed}"));
            }
        } else if has_marker(&self.directory) {
            // The 24 hours begin now.
            let _ = set_last_use(&self.directory, SystemTime::now());
        }
        self.staging.active.lock().unwrap().remove(&self.session);
    }
}

fn set_last_use(directory: &Path, time: SystemTime) -> io::Result<()> {
    File::options().write(true).open(directory.join(MARKER))?.set_modified(time)
}

fn has_expired(directory: &Path, now: SystemTime) -> bool {
    if !has_marker(directory) {
        // Companion ended right after it had created the directory. This only succeeds if
        // there is nothing in it.
        if is_plain_directory(directory) {
            let _ = fs::remove_dir(directory);
        }
        return false;
    }
    let used = fs::metadata(directory.join(MARKER)).and_then(|marker| marker.modified());
    let Ok(used) = used else {
        return false;
    };
    match now.duration_since(used) {
        Ok(age) => age > RETENTION,
        Err(ahead) => {
            if ahead.duration() > CLOCK_TOLERANCE {
                let _ = set_last_use(directory, now);
            }
            false
        }
    }
}

fn is_plain_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|it| it.is_dir() && !is_redirected(&it))
}

fn is_plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|it| it.is_file() && !is_redirected(&it))
}

fn has_marker(directory: &Path) -> bool {
    let marker = directory.join(MARKER);
    is_plain_directory(directory)
        && is_plain_file(&marker)
        && fs::read_to_string(marker).is_ok_and(|text| text == MARKER_TEXT)
}

/// Deletes the directory of a session, or nothing if it contains something unexpected. The
/// marker goes last, so that an interrupted deletion is completed later.
fn remove_session(directory: &Path) -> io::Result<()> {
    let unexpected = || io::Error::from(io::ErrorKind::InvalidData);
    if !has_marker(directory) {
        return Err(unexpected());
    }
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let (name, path) = (entry.file_name(), entry.path());
        if name == MARKER {
            continue;
        }
        let of_asset = name.to_str().is_some_and(|it| it.bytes().all(|it| it.is_ascii_digit()));
        if !of_asset || !is_plain_directory(&path) {
            return Err(unexpected());
        }
        for file in fs::read_dir(&path)? {
            let file = file?.path();
            if !is_plain_file(&file) {
                return Err(unexpected());
            }
            files.push(file);
        }
        folders.push(path);
    }
    files.iter().try_for_each(|file| remove_file(file))?;
    // These fail if something has appeared in them since.
    folders.iter().try_for_each(fs::remove_dir)?;
    remove_file(&directory.join(MARKER))?;
    fs::remove_dir(directory)
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// The name that the file gets, which is also what a website sees after a drag. Keeps all
/// languages and replaces only what is unsafe or impossible in a file name.
fn file_name(name: &str, extension: &str) -> String {
    let safe: String = name
        .chars()
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            // These could make "gpj.exe" look like "exe.jpg".
            '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '_',
            _ if character.is_control() => '_',
            _ => character,
        })
        .collect();
    // Windows drops these at the end. The extension is ASCII, so its length is fixed.
    let end = safe.len().saturating_sub(extension.len());
    let (stem, own_extension) = match safe.is_char_boundary(end) {
        true if safe[end..].eq_ignore_ascii_case(extension) => safe.split_at(end),
        _ => (safe.as_str(), extension),
    };
    let mut stem = stem;
    while stem.len() + own_extension.len() > MAX_NAME {
        let last = stem.char_indices().next_back().map_or(0, |(index, _)| index);
        stem = &stem[..last];
    }
    let stem = stem.trim_matches([' ', '.']);
    let stem = if stem.is_empty() { "file" } else { stem };
    let prefix = if is_device(stem) { "_" } else { "" };
    format!("{prefix}{stem}{own_extension}")
}

/// Windows opens a device for these names, whatever follows the first dot.
fn is_device(stem: &str) -> bool {
    use crate::open_locally::windows_path::WindowsPath;

    // The rules for paths are the same, and what else they refuse is replaced already.
    WindowsPath::parse(&format!(r"C:\{stem}")).is_err()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::social::media::tests::asset;
    use crate::test_dir::{TempDir, link_folder};

    const ONE: &str = "0123456789abcdef0123456789abcdef";
    const TWO: &str = "fedcba9876543210fedcba9876543210";
    const HOUR: Duration = Duration::from_secs(60 * 60);

    fn store(files: &StagedFiles, asset: &Asset, contents: &str) -> Result<PathBuf, Failure> {
        files.store(asset, |file| {
            file.write_all(contents.as_bytes()).unwrap();
            Ok(())
        })
    }

    #[test]
    fn a_download_appears_complete_and_under_its_own_name() {
        let dir = TempDir::new("staging-store");
        let staging = Staging::new(&dir.paths());
        let files = staging.open(ONE);
        assert!(!dir.paths().social_staging().exists());
        let asset = asset(7, "Größe 猫 #1 🎨.png", 5);
        let path = files
            .store(&asset, |file| {
                file.write_all(b"12345").unwrap();
                assert_eq!(fs::read_dir(files.directory.join("7")).unwrap().count(), 1);
                assert!(!files.path(&asset).exists());
                Ok(())
            })
            .unwrap();
        assert_eq!(path, dir.paths().social_staging().join(ONE).join("7").join("Größe 猫 #1 🎨.png"));
        assert_eq!(files.check(&asset, &path), Ok(()));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        // Again, because the first one was damaged.
        fs::write(&path, "1").unwrap();
        assert_eq!(files.check(&asset, &path), Err(MediaFailure::SizeMismatch));
        store(&files, &asset, "12345").unwrap();
        assert_eq!(files.check(&asset, &path), Ok(()));
        fs::remove_file(&path).unwrap();
        assert_eq!(files.check(&asset, &path), Err(MediaFailure::Missing));
        let elsewhere = dir.path().join("7.png");
        fs::write(&elsewhere, "12345").unwrap();
        assert_eq!(files.check(&asset, &elsewhere), Err(MediaFailure::Unsafe));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = store(&files, &asset, "12345").unwrap();
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(&files.directory), 0o700);
        }
    }

    #[test]
    fn a_failed_download_leaves_no_file() {
        let dir = TempDir::new("staging-failed");
        let staging = Staging::new(&dir.paths());
        let files = staging.open(ONE);
        let asset = asset(7, "a.png", 5);
        let result = files.store(&asset, |file| {
            file.write_all(b"123").unwrap();
            Err(Failure::Cancelled)
        });
        assert_eq!(result, Err(Failure::Cancelled));
        assert_eq!(fs::read_dir(files.directory.join("7")).unwrap().count(), 0);
        files.discard();
        drop(files);
        assert_eq!(fs::read_dir(dir.paths().social_staging()).unwrap().count(), 0);
    }

    #[test]
    fn names_are_safe_and_stay_readable() {
        for (name, extension, expected) in [
            ("a.png", ".png", "a.png"),
            ("Größe 猫 🎨 (1).PNG", ".png", "Größe 猫 🎨 (1).PNG"),
            ("../../etc/passwd.png", ".png", "_.._etc_passwd.png"),
            (r"..\..\a.png", ".png", r"_.._a.png"),
            (r"C:\a.png", ".png", "C__a.png"),
            ("a\0b\nc.png", ".png", "a_b_c.png"),
            ("a:stream.png", ".png", "a_stream.png"),
            ("CON.png", ".png", "_CON.png"),
            ("com1.tar.png", ".png", "_com1.tar.png"),
            ("console.png", ".png", "console.png"),
            (".png", ".png", "file.png"),
            (" . .png", ".png", "file.png"),
            ("a. .png", ".png", "a.png"),
            ("gnp\u{202E}exe.png", ".png", "gnp_exe.png"),
            ("no extension", ".png", "no extension.png"),
            ("é", ".png", "é.png"),
        ] {
            assert_eq!(file_name(name, extension), expected, "{name:?}");
        }
        let long = file_name(&format!("{}.jpeg", "猫".repeat(200)), ".jpeg");
        assert!(long.len() <= MAX_NAME && long.ends_with("猫.jpeg"));
    }

    #[test]
    fn only_expired_sessions_that_nobody_uses_are_swept() {
        let dir = TempDir::new("staging-sweep");
        let staging = Staging::new(&dir.paths());
        let now = SystemTime::now();
        let [old, active] = [ONE, TWO].map(|name| staging.open(name));
        let asset = asset(7, "a.png", 5);
        let [old_file, active_file] = [&old, &active].map(|it| store(it, &asset, "12345").unwrap());
        drop(old);
        staging.sweep(now + 23 * HOUR);
        assert!(old_file.exists(), "completed downloads stay for a day");
        staging.sweep(now + 25 * HOUR);
        assert!(!old_file.exists());
        assert!(!dir.paths().social_staging().join(ONE).exists());
        assert!(active_file.exists());

        // After a restart nobody uses it any more.
        let restarted = Staging::new(&dir.paths());
        restarted.sweep(now + 25 * HOUR);
        assert!(!active_file.exists());
    }

    #[test]
    fn only_what_a_session_left_behind_counts_as_something_to_reset() {
        let dir = TempDir::new("staging-any");
        let (paths, root) = (dir.paths(), dir.paths().social_staging());
        assert!(!has_any(&paths));
        fs::create_dir_all(root.join(TWO)).unwrap();
        assert!(!has_any(&paths), "nothing was downloaded");
        fs::create_dir(root.join("backup")).unwrap();
        fs::write(root.join("backup").join(MARKER), MARKER_TEXT).unwrap();
        fs::write(root.join(TWO).join("notes.txt"), "someone else's").unwrap();
        fs::write(root.join(ONE), MARKER_TEXT).unwrap();
        assert!(!has_any(&paths));
        fs::remove_file(root.join(ONE)).unwrap();

        let files = Staging::new(&paths).open(ONE);
        assert!(!has_any(&paths));
        store(&files, &asset(7, "a.png", 5), "12345").unwrap();
        assert!(has_any(&paths), "while it is in use");
        drop(files);
        assert!(has_any(&paths), "and later");

        // Not Companion's own directory, although a session is in it.
        let elsewhere = dir.path().join("elsewhere");
        fs::rename(&root, &elsewhere).unwrap();
        link_folder(&elsewhere, &root);
        assert!(!has_any(&paths));
    }

    #[test]
    fn a_wrong_clock_deletes_nothing() {
        let dir = TempDir::new("staging-clock");
        let staging = Staging::new(&dir.paths());
        let now = SystemTime::now();
        let files = staging.open(ONE);
        let file = store(&files, &asset(7, "a.png", 5), "12345").unwrap();
        drop(files);
        set_last_use(&dir.paths().social_staging().join(ONE), now + 48 * HOUR).unwrap();
        staging.sweep(now);
        staging.sweep(now + 23 * HOUR);
        assert!(file.exists());
        staging.sweep(now + 25 * HOUR);
        assert!(!file.exists());
    }

    #[test]
    fn nothing_that_companion_did_not_create_is_deleted() {
        let dir = TempDir::new("staging-foreign");
        let root = dir.paths().social_staging();
        let later = SystemTime::now() + 100 * HOUR;
        let project = dir.path().join("project");
        fs::create_dir_all(project.join("7")).unwrap();
        let original = project.join("7/original.png");
        fs::write(&original, "original").unwrap();
        fs::write(project.join(MARKER), MARKER_TEXT).unwrap();

        let session = |name: &str| {
            let directory = root.join(name);
            fs::create_dir_all(directory.join("7")).unwrap();
            fs::write(directory.join(MARKER), MARKER_TEXT).unwrap();
            fs::write(directory.join("7/a.png"), "x").unwrap();
            directory
        };
        // Another name, no marker, a wrong one, and unexpected contents.
        let named = session("notes");
        let unmarked = session(&"1".repeat(32));
        fs::remove_file(unmarked.join(MARKER)).unwrap();
        let mismarked = session(&"2".repeat(32));
        fs::write(mismarked.join(MARKER), "other").unwrap();
        let foreign_file = session(&"3".repeat(32));
        fs::write(foreign_file.join("notes.txt"), "x").unwrap();
        let foreign_folder = session(&"4".repeat(32));
        fs::create_dir_all(foreign_folder.join("7/folder")).unwrap();
        // Links to the user's files, at every level.
        let linked_folder = session(&"5".repeat(32));
        link_folder(&project.join("7"), &linked_folder.join("8"));
        let linked_below = session(&"6".repeat(32));
        link_folder(&project.join("7"), &linked_below.join("7").join("link"));
        link_folder(&project, &root.join("7".repeat(32)));

        Staging::new(&dir.paths()).sweep(later);
        for directory in [
            named, unmarked, mismarked, foreign_file, foreign_folder, linked_folder, linked_below,
        ] {
            assert!(directory.join("7/a.png").exists(), "{directory:?}");
        }
        assert_eq!(fs::read_to_string(&original).unwrap(), "original");

        // The whole directory is a link.
        let dir = TempDir::new("staging-foreign-root");
        fs::create_dir_all(dir.path()).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        let kept = elsewhere.join(ONE).join("7");
        fs::create_dir_all(&kept).unwrap();
        fs::write(kept.join("a.png"), "x").unwrap();
        fs::write(elsewhere.join(ONE).join(MARKER), MARKER_TEXT).unwrap();
        link_folder(&elsewhere, &dir.paths().social_staging());
        let staging = Staging::new(&dir.paths());
        staging.sweep(later);
        let files = staging.open(ONE);
        assert_eq!(
            store(&files, &asset(7, "a.png", 5), "12345"),
            Err(Failure::Media(MediaFailure::StagingUnavailable))
        );
        files.discard();
        drop(files);
        assert_eq!(fs::read_to_string(kept.join("a.png")).unwrap(), "x");
    }

    #[test]
    fn a_directory_that_never_got_its_marker_goes_only_if_it_is_empty() {
        let dir = TempDir::new("staging-unmarked");
        let root = dir.paths().social_staging();
        fs::create_dir_all(root.join(ONE)).unwrap();
        fs::create_dir_all(root.join(TWO)).unwrap();
        fs::write(root.join(TWO).join("file"), "x").unwrap();
        Staging::new(&dir.paths()).sweep(SystemTime::now());
        assert!(!root.join(ONE).exists());
        assert!(root.join(TWO).join("file").exists());
    }
}
