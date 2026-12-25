//! The registration in `HKEY_CURRENT_USER`, as the older helper's `ProtocolRegistrar.cs`
//! writes it. It takes precedence over one for all users.
//!
//! Everything but the registry itself is independent of the operating system, so that it can
//! be tested everywhere.

use std::io;
use std::path::Path;

use super::{Diagnostics, EXECUTABLE, HandlerStatus, ProtocolHandler};
use crate::activation::Kind;

const LEGACY_EXECUTABLE: &str = "OpenLocally.exe";
const ARGUMENTS: &str = r#""%1""#;
/// The value that is shown as "(Default)".
const DEFAULT: &str = "";
/// Its presence is what makes a class a protocol.
const MARKER: &str = "URL Protocol";
/// If this exists, Windows ignores the command.
const DELEGATE: &str = "DelegateExecute";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(PartialOrd, Ord))]
pub enum Hive {
    CurrentUser,
    /// Only ever read.
    LocalMachine,
}

/// Text values below the root keys. Keys and values that don't exist aren't errors.
pub trait Registry {
    fn get(&self, hive: Hive, key: &str, name: &str) -> io::Result<Option<String>>;
    /// Creates the key if necessary. Applies to the current user, like the methods below.
    fn set(&self, key: &str, name: &str, value: &str) -> io::Result<()>;
    fn delete_value(&self, key: &str, name: &str) -> io::Result<()>;
    fn delete_tree(&self, key: &str) -> io::Result<()>;
}

pub struct WindowsHandler<R> {
    class: Class,
    registry: R,
    executable: String,
}

impl<R: Registry> WindowsHandler<R> {
    pub fn new(kind: Kind, registry: R, executable: &Path) -> io::Result<Self> {
        let executable = executable
            .to_str()
            .filter(|path| !path.is_empty() && !path.contains('"'))
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_owned();
        Ok(Self {
            class: Class(kind),
            registry,
            executable,
        })
    }

    fn command(&self) -> String {
        format!(r#""{}" {ARGUMENTS}"#, self.executable)
    }

    /// The value for the current user or, if there is none, for all users.
    fn effective(&self, key: &str, name: &str) -> io::Result<Option<String>> {
        match self.registry.get(Hive::CurrentUser, key, name)? {
            Some(value) => Ok(Some(value)),
            None => self.registry.get(Hive::LocalMachine, key, name),
        }
    }

    fn classify(&self, program: &str, arguments: &str) -> HandlerStatus {
        if arguments != ARGUMENTS {
            return HandlerStatus::OtherHandler;
        }
        let program = program.replace('/', r"\");
        let own = self.executable.replace('/', r"\");
        let name = program.rsplit('\\').next().unwrap_or_default();
        if program.eq_ignore_ascii_case(&own) || program.to_lowercase() == own.to_lowercase() {
            HandlerStatus::CompanionCurrent
        } else if name.eq_ignore_ascii_case(&format!("{EXECUTABLE}.exe")) {
            HandlerStatus::CompanionOtherPath
        } else if name.eq_ignore_ascii_case(LEGACY_EXECUTABLE) {
            HandlerStatus::LegacyOpenLocally
        } else {
            HandlerStatus::OtherHandler
        }
    }
}

impl<R: Registry> ProtocolHandler for WindowsHandler<R> {
    fn inspect(&self) -> io::Result<Diagnostics> {
        if self.effective(&self.class.root(), MARKER)?.is_none() {
            return Ok(Diagnostics::unregistered());
        }
        let verb = self.effective(&self.class.shell(), DEFAULT)?.unwrap_or_default();
        // Several verbs may be listed. The first one is used.
        let verb = match verb.split([',', ' ']).next() {
            None | Some("") => "open",
            Some(verb) => verb,
        };
        let key = self.class.command_key(verb);
        let command = self.effective(&key, DEFAULT)?.unwrap_or_default();
        if self.effective(&key, DELEGATE)?.is_some_and(|id| !id.is_empty()) {
            return Ok(Diagnostics {
                status: HandlerStatus::OtherHandler,
                program: split_command(&command).map(|(program, _)| program.to_owned()),
            });
        }
        Ok(match split_command(&command) {
            None => Diagnostics::unregistered(),
            Some((program, arguments)) => Diagnostics {
                status: self.classify(program, arguments),
                program: Some(program.to_owned()),
            },
        })
    }

    fn register_or_reclaim(&self) -> io::Result<Diagnostics> {
        let registry = &self.registry;
        registry.set(&self.class.root(), DEFAULT, self.class.description())?;
        registry.set(&self.class.root(), MARKER, "")?;
        // One value decides, so an interruption leaves either the old or the new handler.
        registry.set(&self.class.command_key("open"), DEFAULT, &self.command())?;
        // What another application may have left would still take precedence.
        registry.delete_value(&self.class.command_key("open"), DELEGATE)?;
        registry.delete_tree(&format!(r"{}\open\ddeexec", self.class.shell()))?;
        registry.set(&self.class.shell(), DEFAULT, "open")?;
        self.inspect()
    }

    fn unregister(&self) -> io::Result<bool> {
        let command = self
            .registry
            .get(Hive::CurrentUser, &self.class.command_key("open"), DEFAULT)?
            .unwrap_or_default();
        let owned = split_command(&command).is_some_and(|(program, arguments)| {
            self.classify(program, arguments) == HandlerStatus::CompanionCurrent
        });
        if owned {
            self.registry.delete_tree(&self.class.root())?;
        }
        Ok(owned)
    }
}

/// The keys and texts of one protocol, as the older helper writes them.
#[derive(Clone, Copy)]
struct Class(Kind);

impl Class {
    fn description(self) -> &'static str {
        match self.0 {
            Kind::OpenLocally => "URL:CreatorCrate Open Locally",
            Kind::SocialPoster => "URL:CreatorCrate Social Preparation",
        }
    }

    fn root(self) -> String {
        format!(r"Software\Classes\{}", self.0.scheme())
    }

    fn shell(self) -> String {
        format!(r"{}\shell", self.root())
    }

    fn command_key(self, verb: &str) -> String {
        format!(r"{}\{verb}\command", self.shell())
    }
}

/// Splits a command into the program and its arguments.
fn split_command(command: &str) -> Option<(&str, &str)> {
    let command = command.trim();
    let (program, arguments) = match command.strip_prefix('"') {
        Some(rest) => rest.split_once('"').unwrap_or((rest, "")),
        None => {
            // Without quotes the path may still contain spaces.
            let end = command
                .to_ascii_lowercase()
                .find(".exe ")
                .map(|index| index + ".exe".len())
                .or_else(|| command.find(' '))
                .unwrap_or(command.len());
            command.split_at(end)
        }
    };
    (!program.is_empty()).then_some((program, arguments.trim()))
}

#[cfg(all(windows, not(test)))]
pub use win32::{CurrentUser, texts_of_current_user};

/// A JSON file in place of the registry, for testing the user interface. Its keys look like
/// `HKCU|Software\Classes\example|value name`.
#[cfg(windows)]
pub struct RegistryFile(pub std::path::PathBuf);

#[cfg(windows)]
impl RegistryFile {
    fn load(&self) -> io::Result<std::collections::BTreeMap<String, String>> {
        match std::fs::read(&self.0) {
            Ok(contents) => Ok(serde_json::from_slice(&contents)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
            Err(error) => Err(error),
        }
    }

    /// Like [`win32::texts`].
    pub fn texts(&self, key: &str) -> io::Result<Vec<(String, String)>> {
        let prefix = format!("HKCU|{key}|");
        let values = self.load()?.into_iter();
        Ok(values
            .filter_map(|(id, text)| Some((id.strip_prefix(&prefix)?.to_owned(), text)))
            .collect())
    }

    fn change(
        &self,
        change: impl FnOnce(&mut std::collections::BTreeMap<String, String>),
    ) -> io::Result<()> {
        let mut values = self.load()?;
        change(&mut values);
        let contents = serde_json::to_vec_pretty(&values)?;
        crate::files::replace(&self.0, &contents, crate::files::Access::Default)
    }
}

#[cfg(windows)]
impl Registry for RegistryFile {
    fn get(&self, hive: Hive, key: &str, name: &str) -> io::Result<Option<String>> {
        let hive = match hive {
            Hive::CurrentUser => "HKCU",
            Hive::LocalMachine => "HKLM",
        };
        Ok(self.load()?.remove(&format!("{hive}|{key}|{name}")))
    }

    fn set(&self, key: &str, name: &str, value: &str) -> io::Result<()> {
        self.change(|values| {
            values.insert(format!("HKCU|{key}|{name}"), value.to_owned());
        })
    }

    fn delete_value(&self, key: &str, name: &str) -> io::Result<()> {
        self.change(|values| {
            values.remove(&format!("HKCU|{key}|{name}"));
        })
    }

    fn delete_tree(&self, key: &str) -> io::Result<()> {
        let own = format!("HKCU|{key}|");
        let below = format!(r"HKCU|{key}\");
        self.change(|values| {
            values.retain(|name, _| !name.starts_with(&own) && !name.starts_with(&below));
        })
    }
}

#[cfg(windows)]
mod win32 {
    use std::io;

    use windows::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
        ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE, WIN32_ERROR,
    };
    use windows::Win32::System::Registry::{
        HKEY, KEY_QUERY_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW,
        RegDeleteTreeW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
    };
    use windows::core::{HSTRING, PWSTR};

    #[cfg(not(test))]
    use {
        super::{Hive, Registry},
        windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
    };

    /// The real registry. Doesn't exist in tests, so that they can't change it.
    #[cfg(not(test))]
    pub struct CurrentUser;

    #[cfg(not(test))]
    impl Registry for CurrentUser {
        fn get(&self, hive: Hive, key: &str, name: &str) -> io::Result<Option<String>> {
            let root = match hive {
                Hive::CurrentUser => HKEY_CURRENT_USER,
                Hive::LocalMachine => HKEY_LOCAL_MACHINE,
            };
            get(root, key, name)
        }

        fn set(&self, key: &str, name: &str, value: &str) -> io::Result<()> {
            set(HKEY_CURRENT_USER, key, name, value)
        }

        fn delete_value(&self, key: &str, name: &str) -> io::Result<()> {
            delete_value(HKEY_CURRENT_USER, key, name)
        }

        fn delete_tree(&self, key: &str) -> io::Result<()> {
            delete_tree(HKEY_CURRENT_USER, key)
        }
    }

    /// Expands environment variables, as Windows does for commands.
    pub fn get(root: HKEY, key: &str, name: &str) -> io::Result<Option<String>> {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        let mut buffer = vec![0u16; 512];
        loop {
            let mut size = size_of_val(&buffer[..]) as u32;
            let result = unsafe {
                RegGetValueW(
                    root,
                    &key,
                    &name,
                    RRF_RT_REG_SZ,
                    None,
                    Some(buffer.as_mut_ptr().cast()),
                    Some(&mut size),
                )
            };
            match result {
                ERROR_SUCCESS => {
                    let length = buffer.iter().position(|unit| *unit == 0);
                    let text = &buffer[..length.unwrap_or(buffer.len())];
                    return Ok(Some(String::from_utf16_lossy(text)));
                }
                ERROR_MORE_DATA => {
                    // The size for expanded text is only an estimate.
                    let needed = (size as usize).div_ceil(2);
                    buffer.resize(needed.max(buffer.len() * 2), 0);
                }
                // It exists, but Windows can't use it as text either.
                ERROR_UNSUPPORTED_TYPE => return Ok(Some(String::new())),
                result => return existing(result).map(|()| None),
            }
        }
    }

    #[cfg(not(test))]
    pub fn texts_of_current_user(key: &str) -> io::Result<Vec<(String, String)>> {
        texts(HKEY_CURRENT_USER, key)
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }

    /// The names and texts of all `REG_SZ` values of a key, exactly as they are. None if the
    /// key doesn't exist. Leaves out texts of 32 KiB or more and those that aren't valid.
    pub fn texts(root: HKEY, key: &str) -> io::Result<Vec<(String, String)>> {
        let mut opened = HKEY::default();
        let result = unsafe {
            RegOpenKeyExW(root, &HSTRING::from(key), None, KEY_QUERY_VALUE, &mut opened)
        };
        if result != ERROR_SUCCESS {
            return existing(result).map(|()| Vec::new());
        }
        let opened = Key(opened);
        let mut texts = Vec::new();
        // The longest name that the registry allows, and its end.
        let mut name = vec![0u16; 16_384];
        let mut data = vec![0u16; 16_384];
        for index in 0.. {
            let mut name_length = name.len() as u32;
            let mut size = size_of_val(&data[..]) as u32;
            let mut kind = 0;
            let result = unsafe {
                RegEnumValueW(
                    opened.0,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_length,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr().cast()),
                    Some(&mut size),
                )
            };
            match result {
                ERROR_SUCCESS if kind == REG_SZ.0 => {
                    let text = &data[..size as usize / 2];
                    if let (Ok(name), Ok(text)) = (
                        String::from_utf16(&name[..name_length as usize]),
                        String::from_utf16(text.strip_suffix(&[0]).unwrap_or(text)),
                    ) {
                        texts.push((name, text));
                    }
                }
                ERROR_SUCCESS | ERROR_MORE_DATA => {}
                ERROR_NO_MORE_ITEMS => break,
                error => check(error)?,
            }
        }
        Ok(texts)
    }

    pub fn set(root: HKEY, key: &str, name: &str, value: &str) -> io::Result<()> {
        let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
        check(unsafe {
            RegSetKeyValueW(
                root,
                &HSTRING::from(key),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                size_of_val(&data[..]) as u32,
            )
        })
    }

    pub fn delete_value(root: HKEY, key: &str, name: &str) -> io::Result<()> {
        existing(unsafe { RegDeleteKeyValueW(root, &HSTRING::from(key), &HSTRING::from(name)) })
    }

    pub fn delete_tree(root: HKEY, key: &str) -> io::Result<()> {
        existing(unsafe { RegDeleteTreeW(root, &HSTRING::from(key)) })
    }

    fn check(result: WIN32_ERROR) -> io::Result<()> {
        match result {
            ERROR_SUCCESS => Ok(()),
            error => Err(io::Error::from_raw_os_error(error.0 as i32)),
        }
    }

    /// Accepts that a key or value doesn't exist.
    fn existing(result: WIN32_ERROR) -> io::Result<()> {
        match result {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            result => check(result),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;

    const OPEN: Class = Class(Kind::OpenLocally);

    fn root() -> String {
        OPEN.root()
    }

    fn shell() -> String {
        OPEN.shell()
    }

    fn command_key(verb: &str) -> String {
        OPEN.command_key(verb)
    }

    const OWN: &str = r"C:\Program Files\Companion\creatorcrate-companion.exe";
    const LEGACY: &str =
        r"C:\Users\me\AppData\Local\Programs\CreatorCrate\OpenLocally\OpenLocally.exe";

    type Values = BTreeMap<(Hive, String, String), String>;

    #[derive(Default)]
    struct FakeRegistry {
        values: RefCell<Values>,
        writes: Cell<usize>,
        /// Refuses every write after this many.
        writes_allowed: Cell<Option<usize>>,
    }

    impl FakeRegistry {
        fn write(&self) -> io::Result<()> {
            if self.writes_allowed.get() == Some(self.writes.get()) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.writes.set(self.writes.get() + 1);
            Ok(())
        }
    }

    impl<R: Registry> Registry for std::rc::Rc<R> {
        fn get(&self, hive: Hive, key: &str, name: &str) -> io::Result<Option<String>> {
            (**self).get(hive, key, name)
        }

        fn set(&self, key: &str, name: &str, value: &str) -> io::Result<()> {
            (**self).set(key, name, value)
        }

        fn delete_value(&self, key: &str, name: &str) -> io::Result<()> {
            (**self).delete_value(key, name)
        }

        fn delete_tree(&self, key: &str) -> io::Result<()> {
            (**self).delete_tree(key)
        }
    }

    impl Registry for FakeRegistry {
        fn get(&self, hive: Hive, key: &str, name: &str) -> io::Result<Option<String>> {
            let values = self.values.borrow();
            Ok(values.get(&(hive, key.into(), name.into())).cloned())
        }

        fn set(&self, key: &str, name: &str, value: &str) -> io::Result<()> {
            self.write()?;
            let id = (Hive::CurrentUser, key.into(), name.into());
            self.values.borrow_mut().insert(id, value.into());
            Ok(())
        }

        fn delete_value(&self, key: &str, name: &str) -> io::Result<()> {
            self.write()?;
            let id = (Hive::CurrentUser, key.into(), name.into());
            self.values.borrow_mut().remove(&id);
            Ok(())
        }

        fn delete_tree(&self, key: &str) -> io::Result<()> {
            self.write()?;
            let below = format!(r"{key}\");
            self.values.borrow_mut().retain(|(hive, found, _), _| {
                *hive != Hive::CurrentUser || (found != key && !found.starts_with(&below))
            });
            Ok(())
        }
    }

    fn handler() -> WindowsHandler<FakeRegistry> {
        WindowsHandler::new(Kind::OpenLocally, FakeRegistry::default(), Path::new(OWN)).unwrap()
    }

    #[test]
    fn the_protocols_are_registered_and_removed_apart_from_each_other() {
        let registry = std::rc::Rc::new(FakeRegistry::default());
        let handler_for = |kind| WindowsHandler::new(kind, registry.clone(), Path::new(OWN)).unwrap();
        let open = handler_for(Kind::OpenLocally);
        let social = handler_for(Kind::SocialPoster);

        let status = |handler: &WindowsHandler<_>| handler.inspect().unwrap().status;
        social.register_or_reclaim().unwrap();
        assert_eq!(status(&social), HandlerStatus::CompanionCurrent);
        assert_eq!(status(&open), HandlerStatus::Unregistered);
        let class = r"Software\Classes\creatorcrate-social";
        let written: Vec<_> = registry
            .values
            .borrow()
            .iter()
            .map(|((_, key, name), value)| (key.clone(), name.clone(), value.clone()))
            .collect();
        assert_eq!(
            written,
            [
                (class.into(), "".into(), "URL:CreatorCrate Social Preparation".into()),
                (class.into(), "URL Protocol".into(), "".into()),
                (format!(r"{class}\shell"), "".into(), "open".into()),
                (
                    format!(r"{class}\shell\open\command"),
                    "".into(),
                    format!(r#""{OWN}" "%1""#),
                ),
            ]
        );

        open.register_or_reclaim().unwrap();
        assert!(social.unregister().unwrap());
        assert_eq!(status(&social), HandlerStatus::Unregistered);
        assert_eq!(status(&open), HandlerStatus::CompanionCurrent);

        // The older helper registers the same program for both.
        let key = Class(Kind::SocialPoster).command_key("open");
        registry.set(&Class(Kind::SocialPoster).root(), MARKER, "").unwrap();
        registry.set(&key, DEFAULT, &format!(r#""{LEGACY}" "%1""#)).unwrap();
        assert_eq!(status(&social), HandlerStatus::LegacyOpenLocally);
        assert!(!social.unregister().unwrap());
    }

    fn put(handler: &WindowsHandler<FakeRegistry>, hive: Hive, key: &str, name: &str, value: &str) {
        let id = (hive, key.into(), name.into());
        handler.registry.values.borrow_mut().insert(id, value.into());
    }

    /// Another application or an earlier version has registered `command`.
    fn registered(hive: Hive, command: &str) -> WindowsHandler<FakeRegistry> {
        let handler = handler();
        put(&handler, hive, &root(), MARKER, "");
        put(&handler, hive, &command_key("open"), DEFAULT, command);
        handler
    }

    fn status(handler: &WindowsHandler<FakeRegistry>) -> HandlerStatus {
        handler.inspect().unwrap().status
    }

    fn commands() -> Vec<(String, HandlerStatus)> {
        use HandlerStatus::*;
        let quoted = |path: &str| format!(r#""{path}" "%1""#);
        vec![
            (quoted(OWN), CompanionCurrent),
            (quoted(&OWN.to_uppercase()), CompanionCurrent),
            (quoted(&OWN.replace('\\', "/")), CompanionCurrent),
            (format!(r#"{OWN} "%1""#), CompanionCurrent),
            (quoted(r"D:\old\CreatorCrate-Companion.exe"), CompanionOtherPath),
            (quoted(LEGACY), LegacyOpenLocally),
            (quoted(r"C:\other\app.exe"), OtherHandler),
            (quoted(r"C:\other\not-creatorcrate-companion.exe"), OtherHandler),
            // These wouldn't pass on the link as one argument.
            (format!(r#""{OWN}""#), OtherHandler),
            (format!(r#""{OWN}" --open"#), OtherHandler),
            (format!(r#""{OWN}" %1"#), OtherHandler),
            (format!(r#""{OWN}" "%1" --extra"#), OtherHandler),
            (format!(r#"cmd.exe /c "{OWN}" "%1""#), OtherHandler),
            (String::new(), Unregistered),
            ("  ".into(), Unregistered),
            (r#""" "%1""#.into(), Unregistered),
        ]
    }

    #[test]
    fn every_registration_is_classified_without_changing_it() {
        for (command, expected) in commands() {
            for hive in [Hive::CurrentUser, Hive::LocalMachine] {
                let handler = registered(hive, &command);
                assert_eq!(status(&handler), expected, "{command}");
                assert_eq!(handler.registry.writes.get(), 0);
            }
        }
        let handler = registered(Hive::CurrentUser, &format!(r#""{LEGACY}" "%1""#));
        assert_eq!(handler.inspect().unwrap().program.as_deref(), Some(LEGACY));
    }

    #[test]
    fn incomplete_registrations_count_as_none() {
        let empty = handler();
        assert_eq!(empty.inspect().unwrap(), Diagnostics::unregistered());

        let without_marker = handler();
        let command = without_marker.command();
        put(&without_marker, Hive::CurrentUser, &command_key("open"), DEFAULT, &command);
        assert_eq!(status(&without_marker), HandlerStatus::Unregistered);

        let without_command = handler();
        put(&without_command, Hive::CurrentUser, &root(), MARKER, "");
        assert_eq!(status(&without_command), HandlerStatus::Unregistered);
    }

    #[test]
    fn whatever_windows_prefers_to_the_command_is_noticed() {
        let delegate = registered(Hive::CurrentUser, &handler().command());
        put(&delegate, Hive::CurrentUser, &command_key("open"), DELEGATE, "{id}");
        assert_eq!(status(&delegate), HandlerStatus::OtherHandler);

        let verb = registered(Hive::CurrentUser, &handler().command());
        put(&verb, Hive::CurrentUser, &shell(), DEFAULT, "launch");
        assert_eq!(status(&verb), HandlerStatus::Unregistered);
        put(&verb, Hive::CurrentUser, &command_key("launch"), DEFAULT, r#""C:\a.exe" "%1""#);
        assert_eq!(status(&verb), HandlerStatus::OtherHandler);

        for handler in [delegate, verb] {
            let reclaimed = handler.register_or_reclaim().unwrap();
            assert_eq!(reclaimed.status, HandlerStatus::CompanionCurrent);
        }
    }

    #[test]
    fn the_current_user_takes_precedence_over_all_users() {
        let handler = registered(Hive::LocalMachine, r#""C:\other\app.exe" "%1""#);
        assert_eq!(status(&handler), HandlerStatus::OtherHandler);
        assert_eq!(
            handler.register_or_reclaim().unwrap().status,
            HandlerStatus::CompanionCurrent
        );
        assert!(handler.unregister().unwrap());
        assert_eq!(status(&handler), HandlerStatus::OtherHandler);
    }

    #[test]
    fn reclaiming_replaces_any_handler_with_the_layout_of_the_older_helper() {
        for (command, _) in commands() {
            let handler = registered(Hive::CurrentUser, &command);
            let other = (Hive::CurrentUser, r"Software\Classes\creatorcrate-social".into(), "".into());
            handler.registry.values.borrow_mut().insert(other.clone(), "keep".into());

            let reclaimed = handler.register_or_reclaim().unwrap();
            assert_eq!(reclaimed.status, HandlerStatus::CompanionCurrent);
            assert_eq!(reclaimed.program.as_deref(), Some(OWN));

            let mut values = handler.registry.values.borrow().clone();
            assert_eq!(values.remove(&other).as_deref(), Some("keep"));
            let values: Vec<_> = values
                .into_iter()
                .map(|((_, key, name), value)| (key, name, value))
                .collect();
            let class = r"Software\Classes\creatorcrate-open";
            assert_eq!(
                values,
                [
                    (class.into(), "".into(), OPEN.description().into()),
                    (class.into(), "URL Protocol".into(), "".into()),
                    (format!(r"{class}\shell"), "".into(), "open".into()),
                    (
                        format!(r"{class}\shell\open\command"),
                        "".into(),
                        format!(r#""{OWN}" "%1""#)
                    ),
                ]
            );
        }
    }

    #[test]
    fn an_interrupted_reclaim_leaves_the_old_or_the_new_handler() {
        let old = format!(r#""{LEGACY}" "%1""#);
        for allowed in 0..6 {
            let handler = registered(Hive::CurrentUser, &old);
            handler.registry.writes_allowed.set(Some(allowed));
            assert!(handler.register_or_reclaim().is_err());
            let expected = if allowed < 3 {
                HandlerStatus::LegacyOpenLocally
            } else {
                HandlerStatus::CompanionCurrent
            };
            assert_eq!(status(&handler), expected, "{allowed}");
        }
    }

    #[test]
    fn unregistering_removes_only_its_own_registration() {
        for (command, expected) in commands() {
            let handler = registered(Hive::CurrentUser, &command);
            let before = handler.registry.values.borrow().clone();
            let removed = handler.unregister().unwrap();
            assert_eq!(removed, expected == HandlerStatus::CompanionCurrent, "{command}");
            if removed {
                assert!(handler.registry.values.borrow().is_empty());
            } else {
                assert_eq!(*handler.registry.values.borrow(), before);
                assert_eq!(handler.registry.writes.get(), 0);
            }
        }
        assert!(!handler().unregister().unwrap());
    }

    #[test]
    fn unusable_executable_paths_are_refused() {
        for path in ["", "C:\\a\"b.exe"] {
            assert!(WindowsHandler::new(Kind::OpenLocally, FakeRegistry::default(), Path::new(path)).is_err());
        }
    }

    /// Runs the real registry functions on a hive in a temporary file. Such a hive belongs to
    /// this process alone and is never part of the registry of the user or the computer.
    #[cfg(windows)]
    mod private_hive {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{
            HKEY, KEY_ALL_ACCESS, REG_PROCESS_APPKEY, RegCloseKey, RegLoadAppKeyW,
        };
        use windows::core::HSTRING;

        use super::super::win32;
        use super::*;
        use crate::test_dir::TempDir;

        struct PrivateHive(HKEY);

        impl PrivateHive {
            fn create(file: &Path) -> Self {
                let mut root = HKEY::default();
                let result = unsafe {
                    RegLoadAppKeyW(
                        &HSTRING::from(file),
                        &mut root,
                        KEY_ALL_ACCESS.0,
                        REG_PROCESS_APPKEY,
                        None,
                    )
                };
                assert_eq!(result, ERROR_SUCCESS);
                assert!(!root.is_invalid());
                Self(root)
            }
        }

        impl Drop for PrivateHive {
            fn drop(&mut self) {
                let _ = unsafe { RegCloseKey(self.0) };
            }
        }

        impl Registry for PrivateHive {
            fn get(&self, hive: Hive, key: &str, name: &str) -> io::Result<Option<String>> {
                match hive {
                    Hive::CurrentUser => win32::get(self.0, key, name),
                    Hive::LocalMachine => Ok(None),
                }
            }

            fn set(&self, key: &str, name: &str, value: &str) -> io::Result<()> {
                win32::set(self.0, key, name, value)
            }

            fn delete_value(&self, key: &str, name: &str) -> io::Result<()> {
                win32::delete_value(self.0, key, name)
            }

            fn delete_tree(&self, key: &str) -> io::Result<()> {
                win32::delete_tree(self.0, key)
            }
        }

        #[test]
        fn all_texts_of_a_key_are_listed_as_they_are() {
            use windows::Win32::System::Registry::{REG_DWORD, REG_EXPAND_SZ, RegSetKeyValueW};

            let dir = TempDir::new("handler-hive-texts");
            let hive = PrivateHive::create(&dir.path().join("hive.dat"));
            let key = r"Software\Example\List";
            assert_eq!(win32::texts(hive.0, key).unwrap(), []);
            let long = "a".repeat(40_000);
            for (name, text) in [
                ("https://cc.example", "https://cc.example"),
                ("B", "https://cc.example\u{1f}D:\\Größe 猫"),
                ("C", ""),
                ("D", &long),
            ] {
                win32::set(hive.0, key, name, text).unwrap();
            }
            win32::set(hive.0, &format!(r"{key}\Below"), "E", "x").unwrap();
            for (name, kind, data) in [
                ("F", REG_DWORD, [1u16, 0]),
                ("G", REG_EXPAND_SZ, [u16::from(b'x'), 0]),
                ("H", windows::Win32::System::Registry::REG_SZ, [0xD800, 0]),
            ] {
                let result = unsafe {
                    RegSetKeyValueW(
                        hive.0,
                        &HSTRING::from(key),
                        &HSTRING::from(name),
                        kind.0,
                        Some(data.as_ptr().cast()),
                        4,
                    )
                };
                assert_eq!(result, ERROR_SUCCESS);
            }
            let mut texts = win32::texts(hive.0, key).unwrap();
            texts.sort();
            let texts: Vec<_> = texts.iter().map(|(name, text)| (&**name, &**text)).collect();
            assert_eq!(
                texts,
                [
                    ("B", "https://cc.example\u{1f}D:\\Größe 猫"),
                    ("C", ""),
                    ("https://cc.example", "https://cc.example"),
                ]
            );
        }

        #[test]
        fn the_registry_functions_work_together() {
            let dir = TempDir::new("handler-hive");
            let hive = PrivateHive::create(&dir.path().join("hive.dat"));
            let executable = format!(r"C:\Größe {}\creatorcrate-companion.exe", "a".repeat(600));
            let handler = WindowsHandler::new(Kind::OpenLocally, hive, Path::new(&executable)).unwrap();
            assert_eq!(handler.inspect().unwrap(), Diagnostics::unregistered());
            assert!(!handler.unregister().unwrap());

            let hive = &handler.registry;
            hive.set(&root(), MARKER, "").unwrap();
            hive.set(&command_key("open"), DEFAULT, r#""C:\OpenLocally.exe" "%1""#).unwrap();
            hive.set(&command_key("open"), DELEGATE, "{id}").unwrap();
            hive.set(&format!(r"{}\open\ddeexec\topic", shell()), DEFAULT, "x").unwrap();
            hive.set(r"Software\Classes\other", DEFAULT, "keep").unwrap();
            assert_eq!(handler.inspect().unwrap().status, HandlerStatus::OtherHandler);
            hive.delete_value(&command_key("open"), DELEGATE).unwrap();
            assert_eq!(
                handler.inspect().unwrap().status,
                HandlerStatus::LegacyOpenLocally
            );

            let reclaimed = handler.register_or_reclaim().unwrap();
            assert_eq!(reclaimed.status, HandlerStatus::CompanionCurrent);
            assert_eq!(reclaimed.program, Some(executable));
            let topic = format!(r"{}\open\ddeexec\topic", shell());
            assert_eq!(hive.get(Hive::CurrentUser, &topic, DEFAULT).unwrap(), None);

            assert!(handler.unregister().unwrap());
            assert_eq!(handler.inspect().unwrap(), Diagnostics::unregistered());
            let other = hive.get(Hive::CurrentUser, r"Software\Classes\other", DEFAULT);
            assert_eq!(other.unwrap().as_deref(), Some("keep"));
        }
    }
}
