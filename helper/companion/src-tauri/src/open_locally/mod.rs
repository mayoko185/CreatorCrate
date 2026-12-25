//! Opens project folders and shows asset files for `creatorcrate-open://` links.
//!
//! A link names an absolute Windows path. On Windows that is where the file is; on Linux the
//! user's mappings translate it. Every link takes the same way, wherever it was clicked, and
//! on its own thread, because drives and file managers may take long to answer.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tauri::async_runtime::{JoinHandle, spawn_blocking};

use crate::activation::Activation;
use crate::diagnostics::note;
use crate::files;
use crate::lifecycle::Work;
use crate::paths::Paths;
use crate::reset;

use failure::{Failure, Notice};
use launch::Launcher;
#[cfg(any(target_os = "linux", test))]
pub use launch::file_uri;
use mappings::{Mapping, MappingError, MappingText, Mappings};
use request::{Mode, Request};
use windows_path::WindowsPath;

pub mod failure;
pub mod handler;
mod launch;
pub mod mappings;
pub mod request;
mod target;
pub mod windows_path;

/// Opens a folder that isn't from a link in the file manager. May block.
pub fn open_folder(folder: &Path) -> Result<(), Failure> {
    launch::system().launch(folder, Mode::OpenFolder)
}

type Resolve = fn(&Paths, &WindowsPath, Mode) -> Result<PathBuf, Failure>;
type FailureHook = Arc<dyn Fn(Notice, bool) + Send + Sync>;
/// Gets the Windows folders whose mappings are about to change, or `None` for all, and returns
/// whether they may.
type MappingHook = Arc<dyn Fn(Option<&[WindowsPath]>) -> bool + Send + Sync>;

/// Clones share everything.
#[derive(Clone)]
pub struct OpenLocally(Arc<Inner>);

struct Inner {
    paths: Paths,
    resolve: Resolve,
    launcher: Box<dyn Launcher>,
    on_failure: Mutex<Option<FailureHook>>,
    before_mapping_change: Mutex<Option<MappingHook>>,
    /// Held while the mappings are read, changed and saved.
    editing: Mutex<()>,
}

impl OpenLocally {
    pub fn new(paths: Paths) -> Self {
        Self::with(paths, resolve, launch::system())
    }

    fn with(paths: Paths, resolve: Resolve, launcher: impl Launcher) -> Self {
        Self(Arc::new(Inner {
            paths,
            resolve,
            launcher: Box::new(launcher),
            on_failure: Mutex::default(),
            before_mapping_change: Mutex::default(),
            editing: Mutex::default(),
        }))
    }

    /// Acts on a link without making the caller or other links wait. `external` says
    /// whether another app followed it, and only matters if it fails. `work` ends once the link
    /// has worked or its failure was reported.
    pub fn start(&self, activation: Activation, external: bool, work: Work) -> JoinHandle<()> {
        let this = self.clone();
        spawn_blocking(move || {
            this.run(&activation, external);
            drop(work);
        })
    }

    fn run(&self, activation: &Activation, external: bool) {
        // A reset may have begun since the link was accepted.
        if reset::is_unfinished(&self.0.paths) {
            note(format_args!("Open locally refused during a reset"));
            return;
        }
        match self.open(activation) {
            Ok(mode) => note(format_args!("Open locally succeeded: {mode:?}")),
            Err(failure) => {
                note(format_args!("Open locally failed: {failure:?}"));
                let hook = self.0.on_failure.lock().unwrap().clone();
                if let Some(hook) = hook {
                    hook(failure.notice(), external);
                }
            }
        }
    }

    fn open(&self, activation: &Activation) -> Result<Mode, Failure> {
        let request = Request::parse(activation).map_err(Failure::Link)?;
        let path = WindowsPath::parse(&request.path).map_err(Failure::Path)?;
        let target = (self.0.resolve)(&self.0.paths, &path, request.mode)?;
        self.0.launcher.launch(&target, request.mode)?;
        Ok(request.mode)
    }
}

impl OpenLocally {
    /// `hook` is told why a link couldn't be opened and whether another app followed it, on
    /// a background thread. It replaces the previous hook.
    pub fn on_failure(&self, hook: impl Fn(Notice, bool) + Send + Sync + 'static) {
        *self.0.on_failure.lock().unwrap() = Some(Arc::new(hook));
    }

    /// `hook` runs before a mapping is replaced or removed. Whoever trusts a folder because of
    /// a mapping has to forget it there, because the new one may lead somewhere else. If the
    /// hook returns `false`, the mapping stays.
    pub fn before_mapping_change(
        &self,
        hook: impl Fn(Option<&[WindowsPath]>) -> bool + Send + Sync + 'static,
    ) {
        *self.0.before_mapping_change.lock().unwrap() = Some(Arc::new(hook));
    }

    fn announce_change(&self, mapped: Option<&[WindowsPath]>) -> Result<(), MappingError> {
        let hook = self.0.before_mapping_change.lock().unwrap().clone();
        match hook {
            Some(hook) if !hook(mapped) => Err(MappingError::NotSaved),
            _ => Ok(()),
        }
    }

    pub fn mappings(&self) -> Result<Vec<MappingText>, MappingError> {
        Ok(Mappings::load(&self.mappings_file())?.texts())
    }

    /// Like the other changes, this returns the mappings as they were saved.
    pub fn add_mapping(&self, mapping: &MappingText) -> Result<Vec<MappingText>, MappingError> {
        let mapping = Mapping::parse(mapping)?;
        self.change_mappings(|mappings| mappings.add(mapping))
    }

    /// Replaces the mapping of `windows_root`.
    pub fn update_mapping(
        &self,
        windows_root: &str,
        mapping: &MappingText,
    ) -> Result<Vec<MappingText>, MappingError> {
        let mapping = Mapping::parse(mapping)?;
        self.change_mappings(|mappings| mappings.update(windows_root, mapping))
    }

    pub fn remove_mapping(&self, windows_root: &str) -> Result<Vec<MappingText>, MappingError> {
        self.change_mappings(|mappings| mappings.remove(windows_root))
    }

    /// Deletes all mappings. The only way on if their file is unusable.
    pub fn clear_mappings(&self) -> Result<(), MappingError> {
        let _editing = self.0.editing.lock().unwrap();
        self.announce_change(None)?;
        files::remove(&self.mappings_file()).map_err(|_| MappingError::NotSaved)
    }

    fn change_mappings(
        &self,
        change: impl FnOnce(&mut Mappings) -> Result<(), MappingError>,
    ) -> Result<Vec<MappingText>, MappingError> {
        let _editing = self.0.editing.lock().unwrap();
        // A reset deletes the file, and this would create it again.
        if reset::is_unfinished(&self.0.paths) {
            return Err(MappingError::Resetting);
        }
        let mut mappings = Mappings::load(&self.mappings_file())?;
        let before = mappings.clone();
        change(&mut mappings)?;
        let changed = before.roots_missing_in(&mappings);
        if !changed.is_empty() {
            self.announce_change(Some(&changed))?;
        }
        mappings
            .save(&self.mappings_file())
            .map_err(|_| MappingError::NotSaved)?;
        Ok(mappings.texts())
    }

    fn mappings_file(&self) -> PathBuf {
        self.0.paths.open_locally_mappings()
    }
}

/// Finds an existing file or folder on this computer. May block.
#[cfg(windows)]
pub fn resolve(_: &Paths, path: &WindowsPath, mode: Mode) -> Result<PathBuf, Failure> {
    target::on_windows(path, mode)
}

/// Finds an existing file or folder in the mapped folders. Symbolic links don't lead out of
/// them. May block.
#[cfg(target_os = "linux")]
pub fn resolve(paths: &Paths, path: &WindowsPath, mode: Mode) -> Result<PathBuf, Failure> {
    target::on_linux(&paths.open_locally_mappings(), path, mode)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::{Duration, Instant};

    use tauri::async_runtime::block_on;

    use super::*;
    use crate::activation::{Activations, from_arguments};
    use crate::activation::Source::{self, Page, SecondLaunch, Startup};
    use crate::diagnostics::logged;
    use crate::alert::Alerts;
    use crate::dispatch::route;
    use crate::lifecycle::{Lifecycle, Verdict};
    use crate::test_dir::TempDir;

    const LIMIT: Duration = Duration::from_secs(20);

    /// Reports what it was asked to show. Waits first if the path contains "slow".
    struct FakeLauncher {
        launched: Sender<(PathBuf, Mode)>,
        slow: Mutex<Receiver<()>>,
        result: Result<(), Failure>,
    }

    impl Launcher for FakeLauncher {
        fn launch(&self, target: &Path, mode: Mode) -> Result<(), Failure> {
            if target.to_str().unwrap().contains("slow") {
                self.slow.lock().unwrap().recv_timeout(LIMIT).unwrap();
            }
            self.launched.send((target.to_owned(), mode)).unwrap();
            self.result
        }
    }

    struct Setup {
        open_locally: OpenLocally,
        activations: Activations,
        launched: Receiver<(PathBuf, Mode)>,
        notices: Receiver<Notice>,
        /// For each notice, whether it was for a link from another app.
        external: Receiver<bool>,
        release: Sender<()>,
        dir: TempDir,
    }

    fn setup(name: &str, resolve: Resolve, result: Result<(), Failure>) -> Setup {
        let dir = TempDir::new(name);
        let (launch_sender, launched) = mpsc::channel();
        let (release, slow) = mpsc::channel();
        let launcher = FakeLauncher {
            launched: launch_sender,
            slow: Mutex::new(slow),
            result,
        };
        let open_locally = OpenLocally::with(dir.paths(), resolve, launcher);
        let (notice_sender, notices) = mpsc::channel();
        let (external_sender, external) = mpsc::channel();
        open_locally.on_failure(move |notice, external| {
            notice_sender.send(notice).unwrap();
            external_sender.send(external).unwrap();
        });
        let activations = Activations::default();
        activations.open(Instant::now());
        Setup {
            open_locally,
            activations,
            launched,
            notices,
            external,
            release,
            dir,
        }
    }

    /// Every path exists.
    fn anywhere(_: &Paths, path: &WindowsPath, _: Mode) -> Result<PathBuf, Failure> {
        Ok(path.to_string().into())
    }

    fn link(path: &str, select: u8) -> String {
        let path: String = path.bytes().map(|byte| format!("%{byte:02X}")).collect();
        format!("creatorcrate-open://open?v=2&path={path}&select={select}")
    }

    impl Setup {
        /// Delivers a link the way `source` does. Returns the started work, if any.
        fn deliver(&self, source: Source, link: &str) -> Option<JoinHandle<()>> {
            let activation = match source {
                Page => Activation::parse(link),
                Startup | SecondLaunch => {
                    from_arguments(&["companion".to_owned(), link.to_owned()]).unwrap()
                }
            };
            let mut started = None;
            route(&self.activations, source, activation, |activation| {
                let external = source.is_external();
                started = Some(self.open_locally.start(activation, external, Work::unobserved()));
            });
            started
        }

        fn finish(&self, source: Source, link: &str) {
            block_on(self.deliver(source, link).unwrap()).unwrap();
        }
    }

    fn text(windows_root: &str, linux_mount: &str) -> MappingText {
        MappingText {
            windows_root: windows_root.into(),
            linux_mount: linux_mount.into(),
        }
    }

    #[test]
    fn every_source_goes_through_the_same_checks() {
        for source in [Page, Startup, SecondLaunch] {
            let setup = setup("open-sources", anywhere, Ok(()));
            setup.finish(source, &link(r"d:/Art\Größe 1", 0));
            setup.finish(source, &link(r"D:\Art\a.png", 1));
            let launched: Vec<_> = setup.launched.try_iter().collect();
            assert_eq!(
                launched,
                [
                    (r"D:\Art\Größe 1".into(), Mode::OpenFolder),
                    (r"D:\Art\a.png".into(), Mode::SelectFile),
                ]
            );
            assert_eq!(setup.notices.try_iter().count(), 0);

            for (bad, code) in [
                (link(r"\\nas\Art", 0), "path-refused"),
                (link(r"\\?\D:\Art", 0), "path-refused"),
                (link(r"D:\Art\..\..\Windows", 0), "path-refused"),
                (link(r"D:\", 0), "path-refused"),
                (link(r"D:\a.txt:b", 1), "path-refused"),
                (link(r"D:\Art", 2), "link-invalid"),
                (link("D:\\Art\0", 0), "link-invalid"),
                ("creatorcrate-open://open?v=1&path=C&select=0".into(), "link-version"),
            ] {
                setup.finish(source, &bad);
                assert_eq!(setup.notices.try_recv().unwrap().code, code, "{bad}");
            }
            assert_eq!(setup.launched.try_iter().count(), 0);
        }
    }

    #[test]
    fn a_slow_launch_holds_up_neither_the_caller_nor_other_links() {
        let setup = setup("open-slow", anywhere, Ok(()));
        let begun = Instant::now();
        let slow = setup.deliver(Page, &link(r"D:\slow", 0)).unwrap();
        for index in 0..20 {
            let source = [Page, Startup, SecondLaunch][index % 3];
            setup.finish(source, &link(&format!(r"D:\{index}"), 0));
        }
        assert!(begun.elapsed() < LIMIT / 2);
        assert_eq!(setup.launched.try_iter().count(), 20);

        setup.release.send(()).unwrap();
        block_on(slow).unwrap();
        assert_eq!(setup.launched.try_iter().count(), 1);
    }

    #[test]
    fn a_repeated_link_opens_once() {
        let setup = setup("open-repeat", anywhere, Ok(()));
        setup.finish(Page, &link(r"D:\Art", 0));
        assert!(setup.deliver(SecondLaunch, &link(r"D:\Art", 0)).is_none());
        assert_eq!(setup.launched.try_iter().count(), 1);
    }

    #[test]
    fn nothing_opens_during_a_reset() {
        let setup = setup("open-reset", anywhere, Ok(()));
        let accepted = Activation::parse(&link(r"D:\Accepted before", 0)).unwrap();
        reset::mark(&setup.dir.paths(), &[]).unwrap();
        setup.activations.block();
        for source in [Page, Startup, SecondLaunch] {
            assert!(setup.deliver(source, &link(r"D:\Art", 0)).is_none());
        }
        block_on(setup.open_locally.start(accepted, true, Work::unobserved())).unwrap();
        assert_eq!(setup.launched.try_iter().count(), 0);
        assert_eq!(setup.notices.try_iter().count(), 0);
        assert_eq!(
            setup.open_locally.add_mapping(&text(r"D:\Art", "/a")),
            Err(MappingError::Resetting)
        );
        assert!(!setup.dir.paths().open_locally_mappings().exists());
    }

    #[test]
    fn a_failed_launch_is_reported_once() {
        let setup = setup("open-failed", anywhere, Err(Failure::SelectionUnsupported));
        setup.finish(Page, &link(r"D:\Art\a.png", 1));
        let notices: Vec<_> = setup.notices.try_iter().collect();
        assert_eq!(notices, [Failure::SelectionUnsupported.notice()]);
        assert_eq!(setup.launched.try_iter().count(), 1);
    }

    #[test]
    fn a_failure_says_whether_another_app_followed_the_link() {
        for (source, external) in [(Page, false), (Startup, true), (SecondLaunch, true)] {
            let setup = setup("open-external", anywhere, Err(Failure::FolderNotOpened));
            // One fails because of the link, the other because of the file manager.
            setup.finish(source, &link(r"\\nas\Art", 0));
            setup.finish(source, &link(r"D:\Art", 0));
            let reported: Vec<_> = setup.external.try_iter().collect();
            assert_eq!(reported, [external, external], "{source:?}");
        }
    }

    #[test]
    fn neither_messages_nor_notices_contain_a_path() {
        const SECRET: &str = "Zq7PrivateClient";
        fn missing(_: &Paths, _: &WindowsPath, _: Mode) -> Result<PathBuf, Failure> {
            Err(Failure::NotFound)
        }
        for (resolve, code) in [(anywhere as Resolve, None), (missing, Some("not-found"))] {
            let setup = setup("open-redaction", resolve, Ok(()));
            for source in [Page, Startup, SecondLaunch] {
                let path = format!(r"D:\{SECRET}\{source:?}");
                setup.finish(source, &link(&path, 0));
                setup.finish(source, &link(&format!(r"{path}\a:b"), 0));
                let raw = format!("creatorcrate-open://open?v=2&path={SECRET}{source:?}%&select=0");
                setup.finish(source, &raw);
                assert!(setup.deliver(source, &format!("{raw}#")).is_none());
            }
            let notices: Vec<_> = setup.notices.try_iter().collect();
            let expected = if code.is_some() { 9 } else { 6 };
            assert_eq!(notices.len(), expected);
            assert!(!serde_json::to_string(&notices).unwrap().contains(SECRET));
        }
        let encoded = link(SECRET, 0);
        let encoded = encoded.split(['=', '&']).nth(3).unwrap();
        let logged = logged();
        for expected in [
            "link from Page accepted: creatorcrate-open://open?[redacted]",
            "link from Page refused: Malformed(OpenLocally)",
            "Open locally succeeded: OpenFolder",
            "Open locally failed: Path(AlternateStream)",
            "Open locally failed: Link(InvalidEncoding)",
            "Open locally failed: NotFound",
        ] {
            assert!(logged.iter().any(|line| line == expected), "{expected}");
        }
        for line in &logged {
            assert!(!line.contains(SECRET) && !line.contains(encoded), "{line}");
        }
    }

    #[test]
    fn mappings_can_be_managed_and_recovered() {
        let setup = setup("open-mappings", anywhere, Ok(()));
        let open_locally = &setup.open_locally;
        assert_eq!(open_locally.mappings(), Ok(vec![]));
        let (a, b) = (text(r"D:\A", "/a"), text(r"D:\B", "/b"));
        open_locally.add_mapping(&text("d:/A/", "/a/")).unwrap();
        assert_eq!(open_locally.add_mapping(&b), Ok(vec![a.clone(), b.clone()]));
        assert_eq!(
            open_locally.add_mapping(&text(r"D:\B\x", "/x")),
            Err(MappingError::Overlap)
        );
        let c = text(r"D:\C", "/c");
        assert_eq!(open_locally.update_mapping(r"D:\A", &c), Ok(vec![c.clone(), b.clone()]));
        assert_eq!(open_locally.remove_mapping(r"D:\C"), Ok(vec![b.clone()]));
        assert_eq!(open_locally.mappings(), Ok(vec![b]));

        // An unusable file is never replaced by accident.
        let file = setup.dir.paths().open_locally_mappings();
        std::fs::write(&file, "{").unwrap();
        assert_eq!(open_locally.mappings(), Err(MappingError::Unusable));
        assert_eq!(open_locally.add_mapping(&a), Err(MappingError::Unusable));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
        open_locally.clear_mappings().unwrap();
        assert_eq!(open_locally.add_mapping(&a), Ok(vec![a]));
    }

    #[test]
    fn mappings_are_announced_before_they_change() {
        let setup = setup("open-mappings-hook", anywhere, Ok(()));
        let open_locally = &setup.open_locally;
        let (sender, announced) = mpsc::channel();
        let allowed = Arc::new(Mutex::new(true));
        let answer = allowed.clone();
        open_locally.before_mapping_change(move |mapped| {
            let mapped = mapped.map(|roots| roots.iter().map(ToString::to_string).collect::<Vec<_>>());
            sender.send(mapped).unwrap();
            *answer.lock().unwrap()
        });
        let one = |root: &str| Some(vec![root.to_owned()]);
        open_locally.add_mapping(&text(r"D:\A", "/a")).unwrap();
        open_locally.add_mapping(&text(r"D:\B", "/b")).unwrap();
        // The same mapping as before.
        open_locally.update_mapping(r"D:\A", &text("d:/A", "/a/")).unwrap();
        assert!(open_locally.remove_mapping(r"D:\C").is_err());
        assert_eq!(announced.try_iter().count(), 0);

        open_locally.update_mapping(r"D:\A", &text(r"D:\A", "/other")).unwrap();
        assert_eq!(announced.try_recv().unwrap(), one(r"D:\A"));
        open_locally.update_mapping(r"D:\A", &text(r"D:\C", "/other")).unwrap();
        assert_eq!(announced.try_recv().unwrap(), one(r"D:\A"));

        // Whoever can't forget a folder keeps the mapping from changing.
        *allowed.lock().unwrap() = false;
        assert_eq!(open_locally.remove_mapping(r"D:\B"), Err(MappingError::NotSaved));
        assert_eq!(open_locally.clear_mappings(), Err(MappingError::NotSaved));
        assert_eq!(open_locally.mappings().unwrap().len(), 2);
        *allowed.lock().unwrap() = true;
        open_locally.remove_mapping(r"D:\B").unwrap();
        open_locally.clear_mappings().unwrap();
        let announced: Vec<_> = announced.try_iter().collect();
        assert_eq!(announced, [one(r"D:\B"), None, one(r"D:\B"), None]);
    }

    #[test]
    fn simultaneous_changes_are_all_kept() {
        let setup = setup("open-mappings-parallel", anywhere, Ok(()));
        std::thread::scope(|scope| {
            for index in 0..8 {
                let open_locally = &setup.open_locally;
                scope.spawn(move || {
                    open_locally.add_mapping(&text(&format!(r"D:\{index}"), "/a")).unwrap();
                });
            }
        });
        assert_eq!(setup.open_locally.mappings().unwrap().len(), 8);
    }

    #[test]
    fn a_link_without_a_window_keeps_companion_running_until_it_has_worked() {
        let setup = setup("open-alone", anywhere, Ok(()));
        let lifecycle = Lifecycle::default();
        lifecycle.started();
        let activation = Activation::parse(&link(r"D:\slow", 0)).unwrap();
        let running = setup.open_locally.start(activation, true, lifecycle.begin());
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::Stay);
        setup.release.send(()).unwrap();
        block_on(running).unwrap();
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::End);
    }

    /// On Linux without a mapping, the most likely failure of a first link.
    #[test]
    fn a_failure_without_a_window_keeps_companion_running_until_it_is_dismissed() {
        const SECRET: &str = "Zq7PrivateClient";
        fn unmapped(_: &Paths, _: &WindowsPath, _: Mode) -> Result<PathBuf, Failure> {
            Err(Failure::NoMapping)
        }
        let setup = setup("open-alone-failed", unmapped, Ok(()));
        let lifecycle = Lifecycle::default();
        lifecycle.started();
        let (sender, shown) = mpsc::channel();
        let alerts = Alerts::with(lifecycle.clone(), move |title, text, work| {
            sender.send((title, text, work)).unwrap();
        });
        setup.open_locally.on_failure(move |notice, external| {
            assert!(external);
            alerts.show("title", notice.standalone_text());
        });
        let activation = Activation::parse(&link(&format!(r"D:\{SECRET}"), 0)).unwrap();
        block_on(setup.open_locally.start(activation, true, lifecycle.begin())).unwrap();

        let (_, text, on_screen) = shown.try_recv().unwrap();
        assert!(text.contains("add a folder mapping") && text.ends_with("Code: mapping-missing"));
        assert!(!text.contains(SECRET) && !text.contains(r"D:\Projects"), "{text}");
        assert!(shown.try_recv().is_err(), "only once");
        assert_eq!(setup.launched.try_iter().count(), 0, "no path was guessed");
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::Stay);
        drop(on_screen);
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::End);
    }
}
