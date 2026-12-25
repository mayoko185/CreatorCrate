//! Forgets the CreatorCrate server and everything its pages stored on this computer.
//!
//! `shell` closes the windows and calls this module for the rest. The marker file exists from
//! before the first change until nothing is left. While it exists `main` must not open, in
//! this run or a later one, because its profile may still hold the old session.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, io};

use tokio::sync::oneshot;

use crate::files;
use crate::origin::InstallOrigin;
use crate::paths::Paths;

/// The server is only asked to end its session. The local reset never depends on the answer.
pub const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(4);
/// WebView2's processes keep files open for a moment after their window has closed.
pub const PATIENCE: Duration = Duration::from_secs(6);
/// A new launch soon shows what an unfinished reset left behind.
pub const LAUNCH_PATIENCE: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// What a reset couldn't remove.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leftover {
    InstallUrl,
    /// Where Open locally finds files on Linux.
    FolderMappings,
    /// The servers and folders that Social Poster may use.
    SocialTrust,
    /// Files that Social Poster downloaded.
    SocialStaging,
    Profile,
    /// The window of `main` or, on Linux, session data in a process that keeps running.
    Session,
    Marker,
}

impl Leftover {
    pub fn text(self) -> &'static str {
        match self {
            Self::InstallUrl => "The saved install URL",
            Self::FolderMappings => "The folder mappings for Open locally",
            Self::SocialTrust => "The servers and folders allowed for Social Poster",
            Self::SocialStaging => "The files that Social Poster downloaded",
            Self::Profile => "CreatorCrate’s cookies, cache and other browser data",
            Self::Session => "CreatorCrate browser data that Companion is still using",
            Self::Marker => "The file that marks this reset as unfinished",
        }
    }

    pub fn path(self, paths: &Paths) -> Option<PathBuf> {
        match self {
            Self::InstallUrl => Some(paths.config_file()),
            Self::FolderMappings => Some(paths.open_locally_mappings()),
            Self::SocialTrust => Some(paths.social_trust()),
            Self::SocialStaging => Some(paths.social_staging()),
            Self::Profile => Some(paths.main_profile()),
            Self::Session => None,
            Self::Marker => Some(paths.reset_marker()),
        }
    }
}

/// Records that a reset has begun. Must succeed before anything is changed.
pub fn mark(paths: &Paths) -> io::Result<()> {
    paths.create_config_directory()?;
    fs::File::create(paths.reset_marker())?.sync_all()
}

pub fn unmark(paths: &Paths) -> io::Result<()> {
    gone(fs::remove_file(paths.reset_marker()))
}

/// Whether a reset has begun and not finished. If that can't be told, it counts as begun.
pub fn is_unfinished(paths: &Paths) -> bool {
    paths.reset_marker().try_exists().unwrap_or(true)
}

/// Deletes the install URL, the folder mappings, what Social Poster stored and the profile of
/// `main`, trying again until `patience` runs out. Returns what is left.
pub async fn remove_local_state(paths: &Paths, patience: Duration) -> Vec<Leftover> {
    let deadline = Instant::now() + patience;
    let mut was_clean = false;
    loop {
        let target = paths.clone();
        let leftovers = tauri::async_runtime::spawn_blocking(move || remove_once(&target))
            .await
            .unwrap_or_else(|_| {
                vec![
                    Leftover::InstallUrl,
                    Leftover::FolderMappings,
                    Leftover::SocialTrust,
                    Leftover::SocialStaging,
                    Leftover::Profile,
                ]
            });
        // The second pass catches what a WebView process wrote while it was ending.
        if leftovers.is_empty() && was_clean {
            return leftovers;
        }
        if !leftovers.is_empty() && Instant::now() >= deadline {
            return leftovers;
        }
        was_clean = leftovers.is_empty();
        tokio::time::sleep(RETRY_INTERVAL).await;
    }
}

fn remove_once(paths: &Paths) -> Vec<Leftover> {
    let mut leftovers = Vec::new();
    if files::remove(&paths.config_file()).is_err() {
        leftovers.push(Leftover::InstallUrl);
    }
    if files::remove(&paths.open_locally_mappings()).is_err() {
        leftovers.push(Leftover::FolderMappings);
    }
    // Without the marker the next launch would import what is deleted here.
    #[cfg(windows)]
    let import_ended = crate::social::end_legacy_import(paths).is_ok();
    #[cfg(not(windows))]
    let import_ended = true;
    if files::remove(&paths.social_trust()).is_err() || !import_ended {
        leftovers.push(Leftover::SocialTrust);
    }
    if remove_tree(&paths.social_staging()).is_err() {
        leftovers.push(Leftover::SocialStaging);
    }
    if remove_tree(&paths.main_profile()).is_err() {
        leftovers.push(Leftover::Profile);
    }
    leftovers
}

/// Deletes a directory. If something in it can't be deleted, everything else still is, so
/// that one locked file doesn't keep the session cookies on disk. Links aren't followed.
fn remove_tree(path: &Path) -> io::Result<()> {
    let Err(error) = gone(fs::remove_dir_all(path)) else {
        return Ok(());
    };
    // Fails for a link or file in the place of the directory.
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(error);
    }
    for entry in fs::read_dir(path)?.flatten() {
        let _ = match entry.file_type() {
            Ok(kind) if kind.is_dir() => remove_tree(&entry.path()),
            _ => fs::remove_file(entry.path()),
        };
    }
    gone(fs::remove_dir(path))
}

/// Something that no longer exists counts as removed.
fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// How the attempt to end the session on the server went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignOut {
    Completed,
    /// CreatorCrate wasn't connected, or `main` showed another site.
    NotConnected,
    /// The page had no logout form: authentication is off, or nobody was signed in.
    NoLogoutForm,
    /// The server refused, or the request failed.
    Failed,
    TimedOut,
}

/// Sends the request of CreatorCrate's own logout form from the page shown in `main`.
///
/// This way the browser adds the `HttpOnly` session cookie and the form supplies the
/// session's CSRF token, and Companion sees neither. The request blocks the page, which is
/// about to close, because the result of a script can't be awaited. Submitting the form
/// instead could stop at a page's "Leave site?" question.
pub fn sign_out_script(origin: &InstallOrigin) -> String {
    let origin = serde_json::Value::from(origin.to_string());
    format!(
        r#"(() => {{
  if (location.origin !== {origin}) return 'elsewhere';
  window.stop();
  const token = document.querySelector('form.app-logout-form[action="/logout"][method="post"] input[type="hidden"][name="_csrf"]')?.value;
  if (!token) return 'no-form';
  try {{
    const request = new XMLHttpRequest();
    request.open('POST', '/logout', false);
    request.setRequestHeader('Content-Type', 'application/x-www-form-urlencoded');
    request.send(new URLSearchParams({{ _csrf: token }}).toString());
    const page = new URL(request.responseURL);
    return request.status === 200 && page.pathname === '/login' ? 'completed' : 'failed';
  }} catch {{
    return 'failed';
  }}
}})()"#
    )
}

/// Waits for the JSON result of [`sign_out_script`], but not for longer than `limit`.
pub async fn sign_out_result(answer: oneshot::Receiver<String>, limit: Duration) -> SignOut {
    let Ok(answer) = tokio::time::timeout(limit, answer).await else {
        return SignOut::TimedOut;
    };
    match answer.as_deref() {
        Ok(r#""completed""#) => SignOut::Completed,
        Ok(r#""no-form""#) => SignOut::NoLogoutForm,
        Ok(r#""elsewhere""#) => SignOut::NotConnected,
        _ => SignOut::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use crate::test_dir::TempDir;
    use tauri::async_runtime::block_on;

    const SHORT: Duration = Duration::from_millis(300);

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn cookies(paths: &Paths) -> PathBuf {
        paths.main_profile().join("EBWebView/Default/Network/Cookies")
    }

    fn staged(paths: &Paths) -> PathBuf {
        paths.social_staging().join("0123456789abcdef/7/image.png")
    }

    /// Everything Companion stores, and files next to it that aren't part of a reset.
    fn installed(dir: &TempDir) -> (Paths, Vec<PathBuf>) {
        let paths = dir.paths();
        config::save(
            &paths.config_file(),
            &InstallOrigin::parse("https://cc.example").unwrap(),
        )
        .unwrap();
        write(&paths.open_locally_mappings(), "{}");
        write(&paths.social_trust(), "{}");
        write(&staged(&paths), "image");
        write(&cookies(&paths), "session");
        write(&paths.main_profile().join("storage/deep/er/file"), "x");
        let config = paths.config_file();
        let kept = vec![
            paths.legacy_import_marker(),
            paths.local_profile().join("EBWebView/Local State"),
            config.with_file_name("companion.json.bak"),
            config.with_file_name("open-locally-mappings.json.bak"),
            config.with_file_name("social-trust.json.bak"),
            paths.social_staging().with_file_name("social-staging-other").join("file"),
            config.with_file_name("other.json.1.tmp"),
            paths.main_profile().with_file_name("main-other").join("file"),
            paths.main_profile().with_file_name("file"),
        ];
        for path in &kept {
            write(path, "keep");
        }
        (paths, kept)
    }

    fn assert_kept(kept: &[PathBuf]) {
        for path in kept {
            assert_eq!(fs::read_to_string(path).unwrap(), "keep", "{path:?}");
        }
    }

    #[test]
    fn removes_the_url_mappings_and_profile_and_nothing_else() {
        let dir = TempDir::new("reset-all");
        let (paths, kept) = installed(&dir);
        let interrupted_saves = [
            "companion.json.42.tmp",
            "open-locally-mappings.json.42.tmp",
            "social-trust.json.42.tmp",
        ]
            .map(|name| paths.config_file().with_file_name(name));
        for path in &interrupted_saves {
            write(path, "{");
        }

        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
        assert!(!paths.config_file().exists());
        assert!(!paths.open_locally_mappings().exists());
        assert!(!paths.social_trust().exists());
        assert!(!paths.social_staging().exists());
        assert!(!interrupted_saves.iter().any(|path| path.exists()));
        assert!(!paths.main_profile().exists());
        assert_kept(&kept);

        // Nothing to remove isn't an error.
        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
    }

    #[test]
    fn the_marker_lasts_until_it_is_removed() {
        let dir = TempDir::new("reset-marker");
        let (paths, kept) = installed(&dir);
        assert!(!is_unfinished(&paths));
        mark(&paths).unwrap();
        mark(&paths).unwrap();
        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
        assert!(is_unfinished(&paths), "only the caller knows whether all is done");
        unmark(&paths).unwrap();
        unmark(&paths).unwrap();
        assert!(!is_unfinished(&paths));
        assert_kept(&kept);
    }

    #[test]
    fn the_marker_needs_no_existing_directory() {
        let dir = TempDir::new("reset-marker-new");
        mark(&dir.paths()).unwrap();
        assert!(is_unfinished(&dir.paths()));
    }

    /// Keeps a file in the profile from being deleted for as long as the value lives.
    #[cfg(windows)]
    fn lock(paths: &Paths) -> Option<fs::File> {
        use std::os::windows::fs::OpenOptionsExt;

        let path = paths.main_profile().join("EBWebView/lockfile");
        write(&path, "locked");
        let file = fs::OpenOptions::new().read(true).share_mode(0).open(path);
        Some(file.unwrap())
    }

    #[cfg(unix)]
    struct Protected(PathBuf);

    #[cfg(unix)]
    impl Drop for Protected {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    /// `None` for root, who may delete everything.
    #[cfg(unix)]
    fn lock(paths: &Paths) -> Option<Protected> {
        use std::os::unix::fs::PermissionsExt;

        let path = paths.main_profile().join("EBWebView/protected");
        write(&path.join("lockfile"), "locked");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
        let protected = Protected(path.clone());
        fs::write(path.join("probe"), "")
            .is_err()
            .then_some(protected)
    }

    #[test]
    fn a_locked_file_is_reported_and_a_later_reset_succeeds() {
        let dir = TempDir::new("reset-locked");
        let (paths, kept) = installed(&dir);
        let Some(locked) = lock(&paths) else {
            eprintln!("skipped: this user may delete every file");
            return;
        };
        let started = Instant::now();
        assert_eq!(
            block_on(remove_local_state(&paths, SHORT)),
            [Leftover::Profile]
        );
        assert!(started.elapsed() >= SHORT, "must try again");
        assert!(paths.main_profile().exists());
        assert!(!cookies(&paths).exists(), "the rest must still be deleted");
        assert!(!paths.config_file().exists());

        drop(locked);
        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
        assert!(!paths.main_profile().exists());
        assert_kept(&kept);
    }

    #[test]
    fn a_lock_that_clears_in_time_goes_unnoticed() {
        let dir = TempDir::new("reset-brief-lock");
        let (paths, _) = installed(&dir);
        let Some(locked) = lock(&paths) else {
            eprintln!("skipped: this user may delete every file");
            return;
        };
        let waiting = paths.clone();
        let reset = std::thread::spawn(move || {
            block_on(remove_local_state(&waiting, Duration::from_secs(20)))
        });
        std::thread::sleep(Duration::from_millis(600));
        assert!(!reset.is_finished());
        drop(locked);
        assert_eq!(reset.join().unwrap(), []);
        assert!(!paths.main_profile().exists());
    }

    #[test]
    fn an_install_url_that_cannot_be_deleted_is_reported() {
        let dir = TempDir::new("reset-config");
        let paths = dir.paths();
        // Only files are ever deleted there.
        write(&paths.config_file().join("occupied"), "x");
        assert_eq!(
            block_on(remove_local_state(&paths, SHORT)),
            [Leftover::InstallUrl]
        );
    }

    #[test]
    fn folder_mappings_that_cannot_be_deleted_are_reported_until_they_are_gone() {
        let dir = TempDir::new("reset-mappings");
        let (paths, kept) = installed(&dir);
        let mappings = paths.open_locally_mappings();
        fs::remove_file(&mappings).unwrap();
        write(&mappings.join("occupied"), "x");
        assert_eq!(
            block_on(remove_local_state(&paths, SHORT)),
            [Leftover::FolderMappings]
        );
        assert!(!paths.config_file().exists() && !paths.main_profile().exists());
        fs::remove_dir_all(&mappings).unwrap();
        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
        assert_kept(&kept);
    }

    #[test]
    fn what_social_poster_stored_is_reported_until_it_is_gone() {
        let dir = TempDir::new("reset-social");
        let (paths, kept) = installed(&dir);
        fs::remove_file(paths.social_trust()).unwrap();
        // Only a file is ever deleted in place of the first, and only a directory in place of
        // the second.
        write(&paths.social_trust().join("occupied"), "x");
        fs::remove_dir_all(paths.social_staging()).unwrap();
        write(&paths.social_staging(), "x");
        assert_eq!(
            block_on(remove_local_state(&paths, SHORT)),
            [Leftover::SocialTrust, Leftover::SocialStaging]
        );
        assert!(!paths.config_file().exists() && !paths.main_profile().exists());
        fs::remove_dir_all(paths.social_trust()).unwrap();
        fs::remove_file(paths.social_staging()).unwrap();
        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
        assert_kept(&kept);
    }

    /// A user may have project files behind a link that someone put there.
    #[test]
    fn a_link_among_the_downloads_is_not_followed() {
        let dir = TempDir::new("reset-social-link");
        let (paths, kept) = installed(&dir);
        let project = dir.path().join("project");
        write(&project.join("original.png"), "original");
        let link = paths.social_staging().join("0123456789abcdef").join("link");
        crate::test_dir::link_folder(&project, &link);
        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
        assert!(!paths.social_staging().exists());
        assert_eq!(fs::read_to_string(project.join("original.png")).unwrap(), "original");
        assert_kept(&kept);
    }

    #[cfg(unix)]
    #[test]
    fn links_in_the_profile_are_removed_but_not_followed() {
        let dir = TempDir::new("reset-links");
        let (paths, kept) = installed(&dir);
        std::os::unix::fs::symlink(paths.local_profile(), paths.main_profile().join("link"))
            .unwrap();
        // With a locked file, the entries are deleted one by one.
        let locked = lock(&paths);
        block_on(remove_local_state(&paths, SHORT));
        assert!(fs::symlink_metadata(paths.main_profile().join("link")).is_err());
        drop(locked);
        assert_eq!(block_on(remove_local_state(&paths, SHORT)), []);
        assert_kept(&kept);
    }

    #[test]
    fn every_leftover_file_names_its_place() {
        let dir = TempDir::new("reset-texts");
        for leftover in [
            Leftover::InstallUrl,
            Leftover::FolderMappings,
            Leftover::SocialTrust,
            Leftover::SocialStaging,
            Leftover::Profile,
            Leftover::Marker,
        ] {
            assert!(leftover.path(&dir.paths()).is_some());
        }
        assert_eq!(Leftover::Session.path(&dir.paths()), None);
    }

    #[test]
    fn the_sign_out_script_checks_the_exact_origin_before_anything_else() {
        let origin = InstallOrigin::parse("https://CC.example:8443/").unwrap();
        let script = sign_out_script(&origin);
        let check = script
            .find(r#"location.origin !== "https://cc.example:8443""#)
            .unwrap();
        for later in ["window.stop", "querySelector", "XMLHttpRequest"] {
            assert!(script.find(later).unwrap() > check, "{later}");
        }
        // The token of the logout form, never that of the login page.
        assert!(script.contains(r#"form.app-logout-form[action="/logout"][method="post"]"#));
        assert!(script.contains("open('POST', '/logout'"));
        for forbidden in ["document.cookie", "__TAURI", "console."] {
            assert!(!script.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn the_answer_to_signing_out_is_classified() {
        for (answer, expected) in [
            (r#""completed""#, SignOut::Completed),
            (r#""no-form""#, SignOut::NoLogoutForm),
            (r#""elsewhere""#, SignOut::NotConnected),
            (r#""failed""#, SignOut::Failed),
            ("null", SignOut::Failed),
            ("", SignOut::Failed),
        ] {
            let (sender, receiver) = oneshot::channel();
            sender.send(answer.to_owned()).unwrap();
            assert_eq!(block_on(sign_out_result(receiver, SHORT)), expected);
        }
        // The page closed before it answered.
        let (sender, receiver) = oneshot::channel();
        drop(sender);
        assert_eq!(block_on(sign_out_result(receiver, SHORT)), SignOut::Failed);
    }

    #[test]
    fn a_silent_server_holds_up_the_reset_only_until_the_limit() {
        let (_sender, receiver) = oneshot::channel();
        let started = Instant::now();
        assert_eq!(block_on(sign_out_result(receiver, SHORT)), SignOut::TimedOut);
        assert!((SHORT..SHORT * 10).contains(&started.elapsed()));
        assert!((3..=5).contains(&SIGN_OUT_TIMEOUT.as_secs()));
    }
}
