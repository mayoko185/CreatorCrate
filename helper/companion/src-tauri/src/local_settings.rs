//! What Companion Settings in `main` shows about this computer and changes on it: the handlers
//! for Open locally and Social Poster links, what the user allowed Social Poster and, on Linux,
//! the folder mappings.
//!
//! `setup` shows the handlers as well, through [`LocalSettings::handler_in_setup`].
//!
//! The registry and files may answer slowly, so [`LocalSettings::perform`] must not run on
//! the main thread. The page in `main` only learns what [`HandlerView`], [`MappingsView`] and
//! [`TrustView`] contain.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde::Serialize;

use crate::activation::Kind;
use crate::diagnostics::note;
use crate::open_locally::OpenLocally;
use crate::open_locally::handler::{Diagnostics, HandlerStatus, Store};
use crate::open_locally::mappings::{MappingError, MappingText};
use crate::origin::InstallOrigin;
use crate::paths::DATA_DIR_VAR;
use crate::settings_entry::Message;
use crate::social::trust::{FolderText, TrustError, TrustStore};

/// A directory that stands in for the handler registration while testing the user interface.
/// Also makes the folder mappings available on Windows, and stands in for the registry that the
/// permissions of the older helper are imported from.
const STAND_IN_VAR: &str = "CREATORCRATE_COMPANION_TEST_HANDLER_STORE";

/// One of the sections, with what the user asked to change. `None` only reads it.
#[derive(Debug, PartialEq, Eq)]
pub enum Task {
    /// Makes Companion the handler if the current one still is what the user saw.
    Handler(Option<HandlerStatus>),
    Mappings(Option<MappingChange>),
    /// Like [`Self::Handler`], for Social Poster links.
    SocialHandler(Option<HandlerStatus>),
    SocialTrust(Option<TrustChange>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum MappingChange {
    Add(MappingText),
    /// Replaces the mapping of `windows_root`.
    Update {
        windows_root: String,
        mapping: MappingText,
    },
    Remove {
        windows_root: String,
    },
    /// The only way on if the saved mappings can't be read.
    Clear,
}

/// Trust can only be withdrawn here. Social Poster asks for it when it is needed.
#[derive(Debug, PartialEq, Eq)]
pub enum TrustChange {
    RemoveServer(String),
    RemoveFolder(FolderText),
    /// The only way on if the saved permissions can't be read.
    Clear,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct HandlerView {
    /// `None` if it can't be told.
    status: Option<HandlerStatus>,
    /// Only the file name, because the path may contain the user's name.
    program: Option<String>,
    result: Option<Outcome>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MappingsView {
    entries: Vec<MappingText>,
    /// Why the saved mappings can't be used.
    problem: Option<&'static str>,
    result: Option<Outcome>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct TrustView {
    servers: Vec<String>,
    folders: Vec<FolderText>,
    /// Why the saved permissions can't be used.
    problem: Option<&'static str>,
    result: Option<Outcome>,
}

/// How a change went.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Outcome {
    ok: bool,
    text: &'static str,
    /// The input that has to be corrected.
    field: Option<Field>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Field {
    WindowsRoot,
    LinuxMount,
}

/// For the windows in which nobody has asked for a change.
impl HandlerView {
    pub fn without_result(&self) -> Self {
        Self { status: self.status, program: self.program.clone(), result: None }
    }
}

impl MappingsView {
    pub fn without_result(&self) -> Self {
        Self { entries: self.entries.clone(), problem: self.problem, result: None }
    }
}

impl TrustView {
    pub fn without_result(&self) -> Self {
        Self {
            servers: self.servers.clone(),
            folders: self.folders.clone(),
            problem: self.problem,
            result: None,
        }
    }
}

impl Outcome {
    fn success(text: &'static str) -> Self {
        Self {
            ok: true,
            text,
            field: None,
        }
    }

    fn failure(text: &'static str) -> Self {
        Self {
            ok: false,
            text,
            field: None,
        }
    }
}

impl From<MappingError> for Outcome {
    fn from(error: MappingError) -> Self {
        let field = match error {
            MappingError::WindowsRoot(_) | MappingError::Overlap => Some(Field::WindowsRoot),
            MappingError::LinuxMount => Some(Field::LinuxMount),
            _ => None,
        };
        Self {
            field,
            ..Self::failure(error.message())
        }
    }
}

pub struct LocalSettings {
    stand_in: Option<OsString>,
    isolated: bool,
    /// Held until the result has been handed over, so that the latest one is shown last. One
    /// for each section, so that neither waits for the other.
    handler: Mutex<()>,
    mappings: Mutex<()>,
    social_handler: Mutex<()>,
    social_trust: Mutex<()>,
}

/// Whether something was asked to stand in for the registry, independent of the server.
pub enum StandIn {
    None,
    Directory(PathBuf),
    /// Then nothing may be read or changed.
    Unusable,
}

impl StandIn {
    /// Needs a debug build and an isolated data directory.
    fn new(directory: Option<&OsString>, isolated: bool) -> Self {
        match directory.map(PathBuf::from) {
            None => Self::None,
            Some(it) if cfg!(debug_assertions) && isolated && it.is_absolute() => Self::Directory(it),
            Some(_) => Self::Unusable,
        }
    }
}

pub fn stand_in() -> StandIn {
    let directory = std::env::var_os(STAND_IN_VAR);
    StandIn::new(directory.as_ref(), std::env::var_os(DATA_DIR_VAR).is_some())
}

impl LocalSettings {
    pub fn from_environment() -> Self {
        Self::new(
            std::env::var_os(STAND_IN_VAR),
            std::env::var_os(DATA_DIR_VAR).is_some(),
        )
    }

    fn new(stand_in: Option<OsString>, isolated: bool) -> Self {
        Self {
            stand_in,
            isolated,
            handler: Mutex::default(),
            mappings: Mutex::default(),
            social_handler: Mutex::default(),
            social_trust: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub fn with_stand_in(directory: PathBuf) -> Self {
        Self::new(Some(directory.into()), true)
    }

    /// A stand-in needs a debug build, an isolated data directory and a server on this
    /// computer, or none at all. If anything is missing, the real registration isn't used either.
    fn store(&self, origin: Option<&InstallOrigin>) -> Store {
        match StandIn::new(self.stand_in.as_ref(), self.isolated) {
            StandIn::None => Store::CurrentUser,
            StandIn::Directory(directory) if origin.is_none_or(InstallOrigin::is_loopback) => {
                Store::StandIn(directory)
            }
            StandIn::Directory(_) | StandIn::Unusable => Store::Refused,
        }
    }

    /// Only Linux needs folder mappings.
    pub fn offers_mappings(&self, origin: &InstallOrigin) -> bool {
        cfg!(target_os = "linux") || matches!(self.store(Some(origin)), Store::StandIn(_))
    }

    /// Like [`Task::Handler`] and [`Task::SocialHandler`], but for `setup`, where there may be no
    /// server. `origin` can still refuse at the last moment, when no other change of the same
    /// registration is under way any more. May block.
    pub fn handler_in_setup<E>(
        &self,
        kind: Kind,
        seen: Option<HandlerStatus>,
        origin: impl FnOnce() -> Result<Option<InstallOrigin>, E>,
    ) -> Result<HandlerView, E> {
        let section = match kind {
            Kind::OpenLocally => &self.handler,
            Kind::SocialPoster => &self.social_handler,
        };
        let _latest = section.lock().unwrap();
        Ok(handler(&self.store(origin()?.as_ref()), kind, seen))
    }

    /// Does what the user asked for and passes the section as it is now to `show`. May block.
    pub fn perform(
        &self,
        origin: &InstallOrigin,
        open_locally: &OpenLocally,
        trust: &TrustStore,
        task: Task,
        show: impl FnOnce(Message),
    ) {
        match task {
            Task::Handler(seen) => {
                let _latest = self.handler.lock().unwrap();
                let view = handler(&self.store(Some(origin)), Kind::OpenLocally, seen);
                show(Message::Handler(view));
            }
            Task::SocialHandler(seen) => {
                let _latest = self.social_handler.lock().unwrap();
                let view = handler(&self.store(Some(origin)), Kind::SocialPoster, seen);
                show(Message::SocialHandler(view));
            }
            Task::SocialTrust(change) => {
                let _latest = self.social_trust.lock().unwrap();
                show(Message::SocialTrust(social_trust(trust, change)));
            }
            Task::Mappings(change) if self.offers_mappings(origin) => {
                let _latest = self.mappings.lock().unwrap();
                show(Message::Mappings(mappings(open_locally, change)));
            }
            Task::Mappings(_) => {}
        }
    }
}

/// On Linux both protocols are in the same `mimeapps.list`, which is read, changed and replaced.
/// Without this, two registrations at once could lose one of them.
static REGISTERING: Mutex<()> = Mutex::new(());

pub fn handler(store: &Store, kind: Kind, seen: Option<HandlerStatus>) -> HandlerView {
    let _alone = seen.map(|_| REGISTERING.lock().unwrap_or_else(PoisonError::into_inner));
    let [unavailable, registered_text] = match kind {
        Kind::OpenLocally => [
            "Companion couldn’t read which app opens Open locally links, so nothing was changed.",
            "Companion now opens Open locally links on this computer.",
        ],
        Kind::SocialPoster => [
            "Companion couldn’t read which app opens Social Poster links, so nothing was changed.",
            "Companion now opens Social Poster links on this computer.",
        ],
    };
    let handler = match store.handler(kind) {
        Ok(handler) => handler,
        Err(error) => {
            note(format_args!("handler unavailable: {:?}", error.kind()));
            return HandlerView {
                status: None,
                program: None,
                result: seen.map(|_| Outcome::failure(unavailable)),
            };
        }
    };
    let mut current = handler.inspect();
    let result = seen.map(|seen| match &current {
        Err(_) => Outcome::failure(unavailable),
        // The user agreed to replace something else.
        Ok(found) if found.status != seen => Outcome::failure(
            "The registration has changed in the meantime, so Companion left it alone. Check the status, then try again.",
        ),
        Ok(_) => {
            let registered = handler.register_or_reclaim();
            if let Err(error) = &registered {
                note(format_args!("handler not registered: {:?}", error.kind()));
            }
            let complete = registered.is_ok();
            // Even an incomplete attempt may have changed something.
            current = registered.or_else(|_| handler.inspect());
            match &current {
                Ok(now) if complete && now.status == HandlerStatus::CompanionCurrent => {
                    Outcome::success(registered_text)
                }
                _ if complete => Outcome::failure(
                    "Companion is registered, but another registration still takes precedence.",
                ),
                _ => Outcome::failure(
                    "Companion couldn’t complete the registration. Check the status, then try again.",
                ),
            }
        }
    });
    let current = current
        .inspect_err(|error| note(format_args!("handler not readable: {:?}", error.kind())))
        .ok();
    let status = current.as_ref().map(|current| current.status);
    match kind {
        Kind::OpenLocally => note(format_args!("handler for Open locally links: {status:?}")),
        Kind::SocialPoster => note(format_args!("handler for Social Poster links: {status:?}")),
    }
    HandlerView {
        status,
        program: current.as_ref().and_then(program_name),
        result,
    }
}

fn program_name(diagnostics: &Diagnostics) -> Option<String> {
    let program = diagnostics.program.as_deref()?;
    let name = program.rsplit(['/', '\\']).next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

fn mappings(open_locally: &OpenLocally, change: Option<MappingChange>) -> MappingsView {
    let result = change.map(|change| {
        let (changed, text) = match change {
            MappingChange::Add(mapping) => {
                (open_locally.add_mapping(&mapping).map(drop), "Mapping added.")
            }
            MappingChange::Update {
                windows_root,
                mapping,
            } => (
                open_locally.update_mapping(&windows_root, &mapping).map(drop),
                "Mapping saved.",
            ),
            MappingChange::Remove { windows_root } => (
                open_locally.remove_mapping(&windows_root).map(drop),
                "Mapping removed.",
            ),
            MappingChange::Clear => (open_locally.clear_mappings(), "All mappings cleared."),
        };
        changed.map_or_else(Outcome::from, |()| Outcome::success(text))
    });
    let (entries, problem) = match open_locally.mappings() {
        Ok(entries) => (entries, None),
        Err(MappingError::Overlap) => (
            Vec::new(),
            Some("Two saved mappings cover the same Windows folder. Clear them, then add each folder once."),
        ),
        Err(error) => (Vec::new(), Some(error.message())),
    };
    MappingsView {
        entries,
        problem,
        result,
    }
}

fn social_trust(trust: &TrustStore, change: Option<TrustChange>) -> TrustView {
    let result = change.map(|change| {
        let (changed, text) = match change {
            TrustChange::RemoveServer(server) => (
                trust.remove_server(&server),
                "Server removed. Social Poster asks again before it uses this server.",
            ),
            TrustChange::RemoveFolder(entry) => (
                trust.remove_folder(&entry),
                "Folder removed. Social Poster asks again before it uses files in it.",
            ),
            TrustChange::Clear => (trust.clear(), "All Social Poster permissions cleared."),
        };
        let failed = |error: TrustError| Outcome::failure(error.message());
        changed.map_or_else(failed, |()| Outcome::success(text))
    });
    let (lists, problem) = match trust.list() {
        Ok(lists) => (lists, None),
        Err(error) => (Default::default(), Some(error.message())),
    };
    let (servers, folders) = lists;
    TrustView {
        servers,
        folders,
        problem,
        result,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    use HandlerStatus::*;

    use super::*;
    use crate::diagnostics::logged;
    use crate::social::trust::tests::store as trust_store;
    use crate::test_dir::TempDir;

    fn origin() -> InstallOrigin {
        InstallOrigin::parse("http://127.0.0.1:3000").unwrap()
    }

    struct Setup {
        settings: LocalSettings,
        open_locally: OpenLocally,
        trust: TrustStore,
        store: PathBuf,
        dir: TempDir,
    }

    fn setup(name: &str) -> Setup {
        let dir = TempDir::new(name);
        let store = dir.path().join("handler");
        Setup {
            settings: LocalSettings::with_stand_in(store.clone()),
            open_locally: OpenLocally::new(dir.paths()),
            trust: trust_store(&dir),
            store,
            dir,
        }
    }

    impl Setup {
        fn perform(&self, task: Task) -> Option<Message> {
            let mut shown = None;
            self.settings
                .perform(&origin(), &self.open_locally, &self.trust, task, |message| shown = Some(message));
            shown
        }

        fn social_handler(&self, seen: Option<HandlerStatus>) -> HandlerView {
            match self.perform(Task::SocialHandler(seen)) {
                Some(Message::SocialHandler(view)) => view,
                other => panic!("{other:?}"),
            }
        }

        fn trust(&self, change: Option<TrustChange>) -> TrustView {
            match self.perform(Task::SocialTrust(change)) {
                Some(Message::SocialTrust(view)) => view,
                other => panic!("{other:?}"),
            }
        }

        fn handler(&self, seen: Option<HandlerStatus>) -> HandlerView {
            match self.perform(Task::Handler(seen)) {
                Some(Message::Handler(view)) => view,
                other => panic!("{other:?}"),
            }
        }

        fn mappings(&self, change: Option<MappingChange>) -> MappingsView {
            match self.perform(Task::Mappings(change)) {
                Some(Message::Mappings(view)) => view,
                other => panic!("{other:?}"),
            }
        }

        /// Registers a program in the stand-in, as another application would.
        #[cfg(windows)]
        fn register(&self, program: &str) {
            let key = r"HKCU|Software\Classes\creatorcrate-open";
            let values = serde_json::json!({
                format!("{key}|URL Protocol"): "",
                format!(r"{key}\shell\open\command|"): format!(r#""{program}" "%1""#),
            });
            fs::create_dir_all(&self.store).unwrap();
            fs::write(self.store.join("registry.json"), values.to_string()).unwrap();
        }

        #[cfg(target_os = "linux")]
        fn register(&self, program: &str) {
            for (file, contents) in [
                (
                    "data/applications/other.desktop",
                    format!("[Desktop Entry]\nExec=\"{program}\" %u\n"),
                ),
                (
                    "config/mimeapps.list",
                    "[Default Applications]\nx-scheme-handler/creatorcrate-open=other.desktop\n".into(),
                ),
            ] {
                let path = self.store.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            }
        }
    }

    fn text(windows_root: &str, linux_mount: &str) -> MappingText {
        MappingText {
            windows_root: windows_root.into(),
            linux_mount: linux_mount.into(),
        }
    }

    /// The real registration must stay out of reach whenever a stand-in was asked for.
    #[test]
    fn a_stand_in_is_used_completely_or_not_at_all() {
        let dir = TempDir::new("local-store");
        let absolute = || Some(OsString::from(dir.path()));
        let store = |stand_in, isolated, origin: &str| {
            let settings = LocalSettings::new(stand_in, isolated);
            settings.store(Some(&InstallOrigin::parse(origin).unwrap()))
        };
        // Before setup is complete there is no server.
        let without_server = |stand_in, isolated| LocalSettings::new(stand_in, isolated).store(None);
        let local = "http://127.0.0.1:3000";
        assert_eq!(
            store(absolute(), true, local),
            Store::StandIn(dir.path().to_owned())
        );
        assert_eq!(without_server(absolute(), true), Store::StandIn(dir.path().to_owned()));
        for refused in [
            without_server(absolute(), false),
            without_server(Some("relative".into()), true),
            store(absolute(), false, local),
            store(absolute(), true, "https://cc.example"),
            store(Some("relative".into()), true, local),
            store(Some("".into()), true, local),
        ] {
            assert_eq!(refused, Store::Refused);
            assert!(refused.handler(Kind::OpenLocally).is_err());
        }
        for isolated in [false, true] {
            assert_eq!(store(None, isolated, local), Store::CurrentUser);
            assert_eq!(without_server(None, isolated), Store::CurrentUser);
        }
        assert!(Store::CurrentUser.handler(Kind::SocialPoster).is_err(), "tests must not reach it");
    }

    #[test]
    fn folder_mappings_are_offered_only_on_linux() {
        let setup = setup("local-offer");
        let plain = LocalSettings::new(None, true);
        assert_eq!(plain.offers_mappings(&origin()), cfg!(target_os = "linux"));
        assert!(setup.settings.offers_mappings(&origin()));

        let change = MappingChange::Add(text(r"D:\A", "/a"));
        let mut shown = 0;
        plain.perform(&origin(), &setup.open_locally, &setup.trust, Task::Mappings(Some(change)), |_| {
            shown += 1;
        });
        let expected = usize::from(cfg!(target_os = "linux"));
        assert_eq!(shown, expected);
        assert_eq!(setup.open_locally.mappings().unwrap().len(), expected);
    }

    #[test]
    fn looking_at_the_handler_changes_nothing() {
        let setup = setup("local-inspect");
        assert_eq!(setup.handler(None).status, Some(Unregistered));
        assert!(!setup.store.exists());

        setup.register("/home/Zq8Someone/other-app");
        let view = setup.handler(None);
        assert_eq!(view.status, Some(OtherHandler));
        assert_eq!(view.program.as_deref(), Some("other-app"));
        assert_eq!(view.result, None);
        assert_eq!(setup.handler(None).status, Some(OtherHandler));
        assert!(logged().iter().all(|line| !line.contains("Zq8Someone")));
    }

    #[test]
    fn the_handler_is_replaced_only_if_it_is_the_one_the_user_saw() {
        let setup = setup("local-register");
        setup.register("/usr/bin/other-app");
        for seen in [Unregistered, LegacyOpenLocally, CompanionOtherPath, CompanionCurrent] {
            let view = setup.handler(Some(seen));
            assert_eq!(view.status, Some(OtherHandler), "{seen:?}");
            assert!(!view.result.unwrap().ok);
        }
        let view = setup.handler(Some(OtherHandler));
        assert_eq!(view.status, Some(CompanionCurrent));
        assert!(view.result.unwrap().ok);
        assert_eq!(setup.handler(None).status, Some(CompanionCurrent));
    }

    /// Both windows go through the same code, and neither gets more than the name of the program.
    #[test]
    fn setup_reclaims_only_what_the_user_saw_and_names_only_the_file() {
        let setup = setup("local-setup-window");
        let ask = |seen| {
            let done = setup.settings.handler_in_setup(Kind::OpenLocally, seen, || Ok::<_, ()>(None));
            done.unwrap()
        };
        setup.register("/home/Zq9Someone/other-app");
        let view = ask(None);
        assert_eq!(view, setup.handler(None));
        assert_eq!(view.program.as_deref(), Some("other-app"));
        for seen in [Unregistered, LegacyOpenLocally, CompanionOtherPath, CompanionCurrent] {
            let view = ask(Some(seen));
            assert_eq!(view.status, Some(OtherHandler), "{seen:?}");
            assert!(view.result.unwrap().text.starts_with("The registration has changed"));
        }

        // A reset has begun since.
        let refused = setup.settings.handler_in_setup(Kind::OpenLocally, Some(OtherHandler), || Err("reset"));
        assert_eq!(refused, Err("reset"));
        assert_eq!(ask(None).status, Some(OtherHandler));

        let view = ask(Some(OtherHandler));
        assert_eq!(view.status, Some(CompanionCurrent));
        assert!(view.result.unwrap().ok);
        assert_eq!(setup.handler(None).status, Some(CompanionCurrent));
        assert!(logged().iter().all(|line| !line.contains("Zq9Someone")));
    }

    #[test]
    fn an_unreadable_registration_is_reported_and_left_alone() {
        let setup = setup("local-unreadable");
        setup.register("/usr/bin/other-app");
        let file = if cfg!(windows) { "registry.json" } else { "config/mimeapps.list" };
        let file = setup.store.join(file);
        fs::write(&file, b"\xff").unwrap();
        assert_eq!(setup.handler(None).status, None);
        let view = setup.handler(Some(OtherHandler));
        assert_eq!((view.status, view.result.unwrap().ok), (None, false));
        assert_eq!(fs::read(&file).unwrap(), b"\xff");
    }

    #[test]
    fn mappings_are_changed_and_mistakes_name_the_input() {
        let setup = setup("local-mappings");
        assert_eq!(
            setup.mappings(None),
            MappingsView {
                entries: vec![],
                problem: None,
                result: None
            }
        );
        let a = text(r"D:\A", "/a");
        let view = setup.mappings(Some(MappingChange::Add(a.clone())));
        assert!(view.result.unwrap().ok);
        assert_eq!(view.entries, [a.clone()]);

        for (mapping, field) in [
            (text(r"D:\A\Sub", "/b"), Field::WindowsRoot),
            (text(r"\\nas\b", "/b"), Field::WindowsRoot),
            (text(r"D:\B\..\C", "/b"), Field::WindowsRoot),
            (text(r"D:\B", "b"), Field::LinuxMount),
            (text(r"D:\B", "/b/../c"), Field::LinuxMount),
        ] {
            let view = setup.mappings(Some(MappingChange::Add(mapping)));
            let result = view.result.unwrap();
            assert_eq!((result.ok, result.field), (false, Some(field)));
            assert_eq!(view.entries, [a.clone()]);
        }

        let b = text(r"D:\B", "/b");
        let update = |root: &str| MappingChange::Update {
            windows_root: root.into(),
            mapping: b.clone(),
        };
        let unknown = setup.mappings(Some(update(r"D:\Z")));
        assert_eq!(unknown.result.unwrap().field, None);
        assert_eq!(setup.mappings(Some(update(r"D:\A"))).entries, [b.clone()]);
        let remove = MappingChange::Remove {
            windows_root: r"D:\B".into(),
        };
        assert_eq!(setup.mappings(Some(remove)).entries, []);
    }

    #[test]
    fn unusable_mappings_are_reported_until_they_are_cleared() {
        let setup = setup("local-corrupt");
        let file = setup.dir.paths().open_locally_mappings();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{").unwrap();
        assert!(setup.mappings(None).problem.is_some());
        let view = setup.mappings(Some(MappingChange::Add(text(r"D:\A", "/a"))));
        assert!(!view.result.unwrap().ok && view.problem.is_some());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{");

        let view = setup.mappings(Some(MappingChange::Clear));
        assert!(view.result.unwrap().ok && view.problem.is_none());
    }

    #[test]
    fn a_slow_section_does_not_hold_up_the_other() {
        let setup = setup("local-parallel");
        let limit = Duration::from_secs(20);
        let (release, released) = mpsc::channel::<()>();
        let (started, running) = mpsc::channel();
        std::thread::scope(|scope| {
            let setup = &setup;
            scope.spawn(move || {
                setup.settings.perform(
                    &origin(),
                    &setup.open_locally,
                    &setup.trust,
                    Task::Handler(None),
                    |_| {
                        started.send(()).unwrap();
                        released.recv_timeout(limit).unwrap();
                    },
                );
            });
            running.recv_timeout(limit).unwrap();
            let view = setup.mappings(Some(MappingChange::Add(text(r"D:\A", "/a"))));
            assert_eq!(view.entries.len(), 1);
            release.send(()).unwrap();
        });
    }

    #[test]
    fn each_protocol_is_registered_for_itself() {
        let setup = setup("settings-social-handler");
        assert_eq!(setup.social_handler(None).status, Some(Unregistered));
        let registered = setup.social_handler(Some(Unregistered));
        assert_eq!(registered.status, Some(CompanionCurrent));
        assert_eq!(
            registered.result,
            Some(Outcome::success("Companion now opens Social Poster links on this computer."))
        );
        assert_eq!(setup.handler(None).status, Some(Unregistered));
        // What the user saw has changed.
        let refused = setup.social_handler(Some(OtherHandler)).result.unwrap();
        assert!(!refused.ok);
    }

    /// The stand-in is one file for both protocols, like `mimeapps.list`.
    #[test]
    fn both_protocols_can_be_registered_at_once() {
        let setup = setup("settings-both-handlers");
        for _ in 0..20 {
            let register = |kind| {
                let settings = &setup.settings;
                move || settings.handler_in_setup(kind, Some(Unregistered), || Ok::<_, ()>(None)).unwrap()
            };
            std::thread::scope(|scope| {
                for thread in Kind::ALL.map(|kind| scope.spawn(register(kind))) {
                    let view = thread.join().unwrap();
                    assert!(view.result.unwrap().ok);
                }
            });
            assert_eq!(setup.handler(None).status, Some(CompanionCurrent));
            assert_eq!(setup.social_handler(None).status, Some(CompanionCurrent));
            fs::remove_dir_all(&setup.store).unwrap();
        }
    }

    #[test]
    fn social_poster_permissions_are_shown_and_withdrawn() {
        let setup = setup("settings-social-trust");
        let empty = TrustView {
            servers: vec![],
            folders: vec![],
            problem: None,
            result: None,
        };
        assert_eq!(setup.trust(None), empty);
        let file = setup.dir.paths().social_trust();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            r#"{"schemaVersion":1,"servers":["https://a.example","https://b.example"],"mediaFolders":[{"server":"https://a.example","windowsFolder":"D:\\Projects\\Größe"}]}"#,
        )
        .unwrap();
        let entry = FolderText {
            server: "https://a.example".into(),
            folder: r"D:\Projects\Größe".into(),
        };
        let shown = setup.trust(None);
        assert_eq!(shown.servers, ["https://a.example", "https://b.example"]);
        assert_eq!(shown.folders, [entry]);

        let entry = shown.folders.into_iter().next().unwrap();
        let removed = setup.trust(Some(TrustChange::RemoveFolder(entry.clone())));
        assert!(removed.result.unwrap().ok && removed.folders.is_empty());
        let again = setup.trust(Some(TrustChange::RemoveFolder(entry)));
        assert_eq!(again.result, Some(Outcome::failure("This entry no longer exists.")));
        let removed = setup.trust(Some(TrustChange::RemoveServer("https://a.example".into())));
        assert_eq!(removed.servers, ["https://b.example"]);

        fs::write(&file, "{").unwrap();
        let unusable = setup.trust(None);
        assert!(unusable.problem.is_some() && unusable.servers.is_empty());
        let cleared = setup.trust(Some(TrustChange::Clear));
        assert!(cleared.result.unwrap().ok && cleared.problem.is_none());
        assert!(!file.exists());
    }

    /// The whole way from a click in Companion Settings to the saved permissions.
    #[test]
    fn a_changed_mapping_withdraws_the_trust_that_it_led_to() {
        use crate::open_locally::windows_path::WindowsPath;
        use crate::social::trust::{Folder, tests::server};

        let mut setup = setup("settings-mapping-trust");
        let (_, trust) = crate::social::new(&setup.dir.paths(), &setup.open_locally);
        let own = server("https://a.example");
        let mapping = |mount: &str| MappingText {
            windows_root: r"D:\Projects".into(),
            linux_mount: mount.into(),
        };
        let folder = |windows: &str, mounted: &str| Folder {
            windows: WindowsPath::parse(windows).unwrap(),
            mounted: Some(mounted.into()),
        };
        let (a, b) = (folder(r"D:\Projects\A", "/mnt/p/A"), folder(r"E:\Other\B", "/mnt/o/B"));
        setup.open_locally.add_mapping(&mapping("/mnt/p")).unwrap();
        for change in [
            MappingChange::Update {
                windows_root: r"D:\Projects".into(),
                mapping: mapping("/mnt/elsewhere"),
            },
            MappingChange::Remove {
                windows_root: r"D:\Projects".into(),
            },
        ] {
            trust.trust_folder(&own, &a).unwrap();
            trust.trust_folder(&own, &b).unwrap();
            assert!(setup.mappings(Some(change)).result.unwrap().ok);
            assert!(!trust.trusts_folder(&own, &a));
            assert!(trust.trusts_folder(&own, &b), "found through another mapping");
        }
        trust.trust_folder(&own, &a).unwrap();
        assert!(setup.mappings(Some(MappingChange::Clear)).result.unwrap().ok);
        assert_eq!(trust.list().unwrap().1, []);

        // The folder of all projects is the mapped folder itself.
        let projects = folder(r"D:\Projects", "/mnt/p");
        for change in [
            MappingChange::Update {
                windows_root: r"D:\Projects".into(),
                mapping: mapping("/mnt/elsewhere"),
            },
            MappingChange::Remove {
                windows_root: r"D:\Projects".into(),
            },
        ] {
            let _ = setup.open_locally.remove_mapping(r"D:\Projects");
            setup.open_locally.add_mapping(&mapping("/mnt/p")).unwrap();
            trust.trust_folder(&own, &projects).unwrap();
            trust.trust_folder(&own, &b).unwrap();
            assert!(setup.mappings(Some(change)).result.unwrap().ok);
            let left: Vec<_> = trust.list().unwrap().1.into_iter().map(|it| it.folder).collect();
            assert_eq!(left, ["/mnt/o/B"]);
        }
        trust.forget_mounted(None).unwrap();

        // If the trust can't be withdrawn, the mapping has to stay.
        setup.open_locally.add_mapping(&mapping("/mnt/p")).unwrap();
        trust.trust_folder(&own, &a).unwrap();
        let blocked = setup.dir.paths().social_trust();
        let temporary = blocked.with_file_name(format!("social-trust.json.{}.tmp", std::process::id()));
        fs::create_dir_all(temporary.join("occupied")).unwrap();
        let refused = setup.mappings(Some(MappingChange::Remove {
            windows_root: r"D:\Projects".into(),
        }));
        assert!(!refused.result.unwrap().ok);
        assert_eq!(refused.entries.len(), 1);
        setup.settings = LocalSettings::new(None, false);
    }
}
