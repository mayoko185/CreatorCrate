//! What Companion Settings in `main` shows about this computer and changes on it: the handler
//! for Open locally links and, on Linux, the folder mappings.
//!
//! The registry and files may answer slowly, so [`LocalSettings::perform`] must not run on
//! the main thread. The page in `main` only learns what [`HandlerView`] and [`MappingsView`]
//! contain.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;

use crate::diagnostics::note;
use crate::open_locally::OpenLocally;
use crate::open_locally::handler::{Diagnostics, HandlerStatus, Store};
use crate::open_locally::mappings::{MappingError, MappingText};
use crate::origin::InstallOrigin;
use crate::paths::DATA_DIR_VAR;
use crate::settings_entry::Message;

/// A directory that stands in for the handler registration while testing the user interface.
/// Also makes the folder mappings available on Windows.
const STAND_IN_VAR: &str = "CREATORCRATE_COMPANION_TEST_HANDLER_STORE";

/// One of the two sections, with what the user asked to change. `None` only reads it.
#[derive(Debug, PartialEq, Eq)]
pub enum Task {
    /// Makes Companion the handler if the current one still is what the user saw.
    Handler(Option<HandlerStatus>),
    Mappings(Option<MappingChange>),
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
        }
    }

    /// A stand-in needs a debug build, an isolated data directory and a server on this
    /// computer, like the login probe. If any of them is missing, the real registration isn't
    /// used either.
    fn store(&self, origin: &InstallOrigin) -> Store {
        let Some(directory) = &self.stand_in else {
            return Store::CurrentUser;
        };
        let directory = PathBuf::from(directory);
        if cfg!(debug_assertions)
            && self.isolated
            && origin.is_loopback()
            && directory.is_absolute()
        {
            Store::StandIn(directory)
        } else {
            Store::Refused
        }
    }

    /// Only Linux needs folder mappings.
    pub fn offers_mappings(&self, origin: &InstallOrigin) -> bool {
        cfg!(target_os = "linux") || matches!(self.store(origin), Store::StandIn(_))
    }

    /// Does what the user asked for and passes the section as it is now to `show`. May block.
    pub fn perform(
        &self,
        origin: &InstallOrigin,
        open_locally: &OpenLocally,
        task: Task,
        show: impl FnOnce(Message),
    ) {
        match task {
            Task::Handler(seen) => {
                let _latest = self.handler.lock().unwrap();
                show(Message::Handler(handler(&self.store(origin), seen)));
            }
            Task::Mappings(change) if self.offers_mappings(origin) => {
                let _latest = self.mappings.lock().unwrap();
                show(Message::Mappings(mappings(open_locally, change)));
            }
            Task::Mappings(_) => {}
        }
    }
}

fn handler(store: &Store, seen: Option<HandlerStatus>) -> HandlerView {
    let handler = match store.handler() {
        Ok(handler) => handler,
        Err(error) => {
            note(format_args!("handler unavailable: {:?}", error.kind()));
            return HandlerView {
                status: None,
                program: None,
                result: seen.map(|_| Outcome::failure(UNAVAILABLE)),
            };
        }
    };
    let mut current = handler.inspect();
    let result = seen.map(|seen| match &current {
        Err(_) => Outcome::failure(UNAVAILABLE),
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
                    Outcome::success("Companion now opens Open locally links on this computer.")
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
    note(format_args!(
        "handler for Open locally links: {:?}",
        current.as_ref().map(|current| current.status)
    ));
    HandlerView {
        status: current.as_ref().map(|current| current.status),
        program: current.as_ref().and_then(program_name),
        result,
    }
}

const UNAVAILABLE: &str =
    "Companion couldn’t read which app opens Open locally links, so nothing was changed.";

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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    use HandlerStatus::*;

    use super::*;
    use crate::diagnostics::logged;
    use crate::test_dir::TempDir;

    fn origin() -> InstallOrigin {
        InstallOrigin::parse("http://127.0.0.1:3000").unwrap()
    }

    struct Setup {
        settings: LocalSettings,
        open_locally: OpenLocally,
        store: PathBuf,
        dir: TempDir,
    }

    fn setup(name: &str) -> Setup {
        let dir = TempDir::new(name);
        let store = dir.path().join("handler");
        Setup {
            settings: LocalSettings::new(Some(store.clone().into()), true),
            open_locally: OpenLocally::new(dir.paths()),
            store,
            dir,
        }
    }

    impl Setup {
        fn perform(&self, task: Task) -> Option<Message> {
            let mut shown = None;
            self.settings
                .perform(&origin(), &self.open_locally, task, |message| shown = Some(message));
            shown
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
            LocalSettings::new(stand_in, isolated).store(&InstallOrigin::parse(origin).unwrap())
        };
        let local = "http://127.0.0.1:3000";
        assert_eq!(
            store(absolute(), true, local),
            Store::StandIn(dir.path().to_owned())
        );
        for refused in [
            store(absolute(), false, local),
            store(absolute(), true, "https://cc.example"),
            store(Some("relative".into()), true, local),
            store(Some("".into()), true, local),
        ] {
            assert_eq!(refused, Store::Refused);
            assert!(refused.handler().is_err());
        }
        for isolated in [false, true] {
            assert_eq!(store(None, isolated, local), Store::CurrentUser);
        }
        assert!(Store::CurrentUser.handler().is_err(), "tests must not reach it");
    }

    #[test]
    fn folder_mappings_are_offered_only_on_linux() {
        let setup = setup("local-offer");
        let plain = LocalSettings::new(None, true);
        assert_eq!(plain.offers_mappings(&origin()), cfg!(target_os = "linux"));
        assert!(setup.settings.offers_mappings(&origin()));

        let change = MappingChange::Add(text(r"D:\A", "/a"));
        let mut shown = 0;
        plain.perform(&origin(), &setup.open_locally, Task::Mappings(Some(change)), |_| {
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
}
