//! The registration in the user's XDG directories: a desktop entry that starts Companion, and
//! `mimeapps.list`, which makes it the default for the links.
//!
//! Independent of the operating system, so that it can be tested everywhere.

use std::path::{Path, PathBuf};
use std::{fs, io};

use super::{Diagnostics, EXECUTABLE, HandlerStatus, ProtocolHandler};
use crate::activation::Kind;
use crate::files::{self, Access};

const DEFAULTS: &str = "Default Applications";
const DESKTOP_ENTRY: &str = "Desktop Entry";

pub struct Directories {
    /// `XDG_DATA_HOME`
    pub data: PathBuf,
    /// `XDG_CONFIG_HOME`
    pub config: PathBuf,
    /// `XDG_DATA_DIRS`, where installed applications are. Only ever read.
    pub system_data: Vec<PathBuf>,
}

impl Directories {
    #[cfg(all(target_os = "linux", not(test)))]
    pub fn from_environment() -> io::Result<Self> {
        let system_data = std::env::var_os("XDG_DATA_DIRS")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        Ok(Self {
            data: dirs::data_dir().ok_or(io::ErrorKind::NotFound)?,
            config: dirs::config_dir().ok_or(io::ErrorKind::NotFound)?,
            system_data: std::env::split_paths(&system_data)
                .filter(|path| path.is_absolute())
                .collect(),
        })
    }
}

pub struct LinuxHandler {
    kind: Kind,
    directories: Directories,
    executable: String,
}

impl LinuxHandler {
    pub fn new(kind: Kind, directories: Directories, executable: &Path) -> io::Result<Self> {
        let executable = executable
            .to_str()
            .filter(|path| path.starts_with('/') && !path.contains(char::is_control))
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_owned();
        Ok(Self {
            kind,
            directories,
            executable,
        })
    }

    /// An entry for each protocol. One that listed both would make Companion a candidate for
    /// the links that the user hasn't registered it for.
    fn desktop_id(&self) -> &'static str {
        match self.kind {
            Kind::OpenLocally => "app.creatorcrate.companion.desktop",
            Kind::SocialPoster => "app.creatorcrate.companion.social.desktop",
        }
    }

    fn mime_type(&self) -> String {
        format!("x-scheme-handler/{}", self.kind.scheme())
    }

    fn defaults_file(&self) -> PathBuf {
        self.directories.config.join("mimeapps.list")
    }

    fn own_entry(&self) -> PathBuf {
        self.directories.data.join("applications").join(self.desktop_id())
    }

    /// The command of an installed application. The user's own entries hide those of the
    /// system, even to remove an application.
    fn command_of(&self, id: &str) -> io::Result<Option<Vec<String>>> {
        // An ID is a file name. Anything else would leave the directory.
        if id.contains(['/', '\\']) {
            return Ok(None);
        }
        let system = self.directories.system_data.iter();
        for data in std::iter::once(&self.directories.data).chain(system) {
            if let Some(entry) = read(&data.join("applications").join(id))? {
                return Ok(command(&entry));
            }
        }
        Ok(None)
    }

    fn classify(&self, command: &[String]) -> HandlerStatus {
        let [program, arguments @ ..] = command else {
            return HandlerStatus::Unregistered;
        };
        if arguments != ["%u"] {
            HandlerStatus::OtherHandler
        } else if *program == self.executable {
            HandlerStatus::CompanionCurrent
        } else if program.rsplit('/').next() == Some(EXECUTABLE) {
            HandlerStatus::CompanionOtherPath
        } else {
            HandlerStatus::OtherHandler
        }
    }

    fn entry(&self) -> String {
        format!(
            "[{DESKTOP_ENTRY}]\n\
             Type=Application\n\
             Name=CreatorCrate Companion\n\
             Comment=Use CreatorCrate and open its files on this computer\n\
             Exec={} %u\n\
             Terminal=false\n\
             NoDisplay={}\n\
             Categories=Graphics;\n\
             MimeType={};\n",
            quote(&self.executable),
            self.kind != Kind::OpenLocally,
            self.mime_type(),
        )
    }
}

impl ProtocolHandler for LinuxHandler {
    fn inspect(&self) -> io::Result<Diagnostics> {
        let defaults = read(&self.defaults_file())?.unwrap_or_default();
        // The first application in the list that is installed.
        for id in list(value(&defaults, DEFAULTS, &self.mime_type()).unwrap_or_default()) {
            if let Some(command) = self.command_of(id)? {
                return Ok(Diagnostics {
                    status: self.classify(&command),
                    program: command.into_iter().next(),
                });
            }
        }
        Ok(Diagnostics::unregistered())
    }

    fn register_or_reclaim(&self) -> io::Result<Diagnostics> {
        // Read first, so that nothing is changed if the list can't be kept.
        let defaults = read(&self.defaults_file())?.unwrap_or_default();
        write(&self.own_entry(), &self.entry())?;
        let changed = with_value(&defaults, DEFAULTS, &self.mime_type(), Some(self.desktop_id()));
        if changed != defaults {
            write(&self.defaults_file(), &changed)?;
        }
        self.inspect()
    }

    fn unregister(&self) -> io::Result<bool> {
        let command = read(&self.own_entry())?.and_then(|entry| command(&entry));
        if !command.is_some_and(|it| self.classify(&it) == HandlerStatus::CompanionCurrent) {
            return Ok(false);
        }
        if let Some(defaults) = read(&self.defaults_file())? {
            let before = value(&defaults, DEFAULTS, &self.mime_type()).unwrap_or_default();
            if list(before).any(|id| id == self.desktop_id()) {
                let others: String = list(before)
                    .filter(|id| *id != self.desktop_id())
                    .map(|id| format!("{id};"))
                    .collect();
                let others = Some(others.as_str()).filter(|others| !others.is_empty());
                let changed = with_value(&defaults, DEFAULTS, &self.mime_type(), others);
                write(&self.defaults_file(), &changed)?;
            }
        }
        fs::remove_file(self.own_entry())?;
        Ok(true)
    }
}

/// `None` if the file doesn't exist. Text that isn't UTF-8 is an error, because writing it
/// back would damage it.
fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Some users keep `mimeapps.list` elsewhere and link to it. The link has to stay.
fn write(path: &Path, contents: &str) -> io::Result<()> {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    files::replace(&path, contents.as_bytes(), Access::Default)
}

fn list(value: &str) -> impl Iterator<Item = &str> {
    value.split(';').map(str::trim).filter(|id| !id.is_empty())
}

/// The name of the group that starts in this line.
fn group(line: &str) -> Option<&str> {
    line.trim().strip_prefix('[')?.strip_suffix(']')
}

/// The value if this line sets `key`.
fn setting<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (name, value) = line.split_once('=')?;
    (name.trim() == key).then_some(value.trim())
}

/// If a key is repeated, the last one counts, as in GLib.
fn value<'a>(text: &'a str, wanted: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    let mut found = None;
    for line in text.lines() {
        if let Some(name) = group(line) {
            inside = name == wanted;
        } else if inside && let Some(value) = setting(line, key) {
            found = Some(value);
        }
    }
    found
}

/// Sets or removes one value and keeps every other line as it is.
fn with_value(text: &str, wanted: &str, key: &str, value: Option<&str>) -> String {
    let mut result = String::new();
    let mut pending = value.map(|value| format!("{key}={value}\n"));
    let mut inside = false;
    for line in text.split_inclusive('\n') {
        if let Some(name) = group(line) {
            inside = name == wanted;
            result.push_str(line);
            if inside && let Some(setting) = pending.take() {
                end_line(&mut result);
                result.push_str(&setting);
            }
        } else if !inside || setting(line, key).is_none() {
            result.push_str(line);
        }
    }
    if let Some(setting) = pending {
        end_line(&mut result);
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&format!("[{wanted}]\n{setting}"));
    }
    result
}

fn end_line(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

/// The program and arguments that a desktop entry starts, or `None` if it starts nothing.
fn command(entry: &str) -> Option<Vec<String>> {
    if value(entry, DESKTOP_ENTRY, "Hidden") == Some("true") {
        return None;
    }
    let exec = unescape(value(entry, DESKTOP_ENTRY, "Exec")?);
    split(&exec).filter(|command| !command.is_empty())
}

/// Quotes one argument of `Exec`, first by the rules for arguments and then by those for all
/// text in a desktop entry.
fn quote(argument: &str) -> String {
    let mut quoted = String::from("\"");
    for character in argument.chars() {
        match character {
            '"' | '`' | '$' => {
                quoted.push_str(r"\\");
                quoted.push(character);
            }
            '\\' => quoted.push_str(r"\\\\"),
            '%' => quoted.push_str("%%"),
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

/// Undoes the escapes of text in a desktop entry.
fn unescape(text: &str) -> String {
    let mut result = String::new();
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('s') => result.push(' '),
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some('r') => result.push('\r'),
            Some('\\') | None => result.push('\\'),
            Some(other) => result.extend(['\\', other]),
        }
    }
    result
}

/// Splits `Exec` into arguments. Field codes such as `%u` stay, `%%` becomes `%`. `None` if a
/// quote isn't closed.
fn split(exec: &str) -> Option<Vec<String>> {
    let mut arguments = Vec::new();
    let mut current: Option<String> = None;
    let mut quoted = false;
    let mut characters = exec.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' => {
                quoted = !quoted;
                current.get_or_insert_default();
            }
            '\\' if quoted => current.get_or_insert_default().push(characters.next()?),
            ' ' | '\t' if !quoted => arguments.extend(current.take()),
            '%' if characters.next_if_eq(&'%').is_some() => {
                current.get_or_insert_default().push('%');
            }
            _ => current.get_or_insert_default().push(character),
        }
    }
    arguments.extend(current);
    (!quoted).then_some(arguments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    const OWN: &str = "/opt/My Apps/creatorcrate-companion";
    const DESKTOP_ID: &str = "app.creatorcrate.companion.desktop";
    const KEY: &str = "x-scheme-handler/creatorcrate-open";

    fn handler_for(dir: &TempDir, executable: &str) -> LinuxHandler {
        let directories = Directories {
            data: dir.path().join("data"),
            config: dir.path().join("config"),
            system_data: vec![dir.path().join("system")],
        };
        LinuxHandler::new(Kind::OpenLocally, directories, Path::new(executable)).unwrap()
    }

    #[test]
    fn the_protocols_are_registered_and_removed_apart_from_each_other() {
        let dir = TempDir::new("handler-linux-both");
        let open = handler_for(&dir, OWN);
        let social = LinuxHandler {
            kind: Kind::SocialPoster,
            ..handler_for(&dir, OWN)
        };
        let status = |handler: &LinuxHandler| handler.inspect().unwrap().status;
        social.register_or_reclaim().unwrap();
        assert_eq!(status(&social), HandlerStatus::CompanionCurrent);
        assert_eq!(status(&open), HandlerStatus::Unregistered);
        let entry = fs::read_to_string(social.own_entry()).unwrap();
        assert!(entry.contains("\nMimeType=x-scheme-handler/creatorcrate-social;\n"));
        assert!(entry.contains("\nNoDisplay=true\n"), "one entry in the menu is enough");
        assert!(!open.own_entry().exists());

        open.register_or_reclaim().unwrap();
        assert!(fs::read_to_string(open.own_entry()).unwrap().contains("\nNoDisplay=false\n"));
        assert_eq!(status(&social), HandlerStatus::CompanionCurrent);
        assert!(social.unregister().unwrap());
        assert_eq!(status(&social), HandlerStatus::Unregistered);
        assert_eq!(status(&open), HandlerStatus::CompanionCurrent);
        assert!(!social.own_entry().exists());
    }

    fn put(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn application(dir: &TempDir, place: &str, id: &str, contents: &str) {
        let path = dir.path().join(place).join("applications").join(id);
        put(&path, &format!("[Desktop Entry]\nType=Application\n{contents}\n"));
    }

    fn defaults(dir: &TempDir, ids: &str) {
        let contents = format!("[Default Applications]\n{KEY}={ids}\n");
        put(&dir.path().join("config/mimeapps.list"), &contents);
    }

    /// All files below the directory of a test, with their contents.
    fn snapshot(path: &Path) -> Vec<(PathBuf, String)> {
        let mut files = Vec::new();
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            if entry.file_type().unwrap().is_dir() {
                files.extend(snapshot(&entry.path()));
            } else {
                files.push((entry.path(), fs::read_to_string(entry.path()).unwrap()));
            }
        }
        files.sort();
        files
    }

    fn commands() -> [(&'static str, HandlerStatus); 11] {
        use HandlerStatus::*;
        [
            (r#"Exec="/opt/My Apps/creatorcrate-companion" %u"#, CompanionCurrent),
            (r"Exec=/usr/bin/creatorcrate-companion %u", CompanionOtherPath),
            ("Exec=creatorcrate-companion %u", CompanionOtherPath),
            ("Exec=/usr/bin/other %u", OtherHandler),
            ("Exec=/usr/bin/not-creatorcrate-companion %u", OtherHandler),
            // These wouldn't pass on the link.
            (r#"Exec="/opt/My Apps/creatorcrate-companion""#, OtherHandler),
            (r#"Exec=sh -c "/opt/creatorcrate-companion %u""#, OtherHandler),
            ("Exec=", Unregistered),
            ("Name=Nothing to start", Unregistered),
            (r#"Exec="/opt/unclosed %u"#, Unregistered),
            ("Hidden=true\nExec=/usr/bin/other %u", Unregistered),
        ]
    }

    #[test]
    fn every_registration_is_classified_without_changing_it() {
        for (contents, expected) in commands() {
            for place in ["data", "system"] {
                let dir = TempDir::new("handler-linux-inspect");
                application(&dir, place, "some.desktop", contents);
                defaults(&dir, "some.desktop;");
                let before = snapshot(dir.path());
                let diagnostics = handler_for(&dir, OWN).inspect().unwrap();
                assert_eq!(diagnostics.status, expected, "{contents}");
                assert_eq!(snapshot(dir.path()), before);
            }
        }
    }

    #[test]
    fn without_an_installed_default_nothing_is_registered() {
        let dir = TempDir::new("handler-linux-none");
        let handler = handler_for(&dir, OWN);
        assert_eq!(handler.inspect().unwrap(), Diagnostics::unregistered());
        assert_eq!(snapshot(dir.path()), []);

        application(&dir, "data", "some.desktop", "Exec=/usr/bin/other %u");
        for ids in ["", ";", "missing.desktop", "../applications/some.desktop"] {
            defaults(&dir, ids);
            assert_eq!(handler.inspect().unwrap(), Diagnostics::unregistered(), "{ids}");
        }
        // The first one that is installed counts.
        defaults(&dir, "missing.desktop;some.desktop;");
        let diagnostics = handler.inspect().unwrap();
        assert_eq!(diagnostics.status, HandlerStatus::OtherHandler);
        assert_eq!(diagnostics.program.as_deref(), Some("/usr/bin/other"));
        // Only the group for defaults counts.
        let path = dir.path().join("config/mimeapps.list");
        put(&path, &format!("[Added Associations]\n{KEY}=some.desktop\n"));
        assert_eq!(handler.inspect().unwrap(), Diagnostics::unregistered());
    }

    #[test]
    fn reclaiming_replaces_any_handler() {
        for (contents, _) in commands() {
            let dir = TempDir::new("handler-linux-reclaim");
            application(&dir, "data", "some.desktop", contents);
            defaults(&dir, "some.desktop;");
            let handler = handler_for(&dir, OWN);
            let reclaimed = handler.register_or_reclaim().unwrap();
            assert_eq!(reclaimed.status, HandlerStatus::CompanionCurrent, "{contents}");
            assert_eq!(reclaimed.program.as_deref(), Some(OWN));
            assert!(dir.path().join("data/applications/some.desktop").exists());

            let once = snapshot(dir.path());
            handler.register_or_reclaim().unwrap();
            assert_eq!(snapshot(dir.path()), once);
        }
    }

    #[test]
    fn a_companion_that_moved_is_repaired() {
        let dir = TempDir::new("handler-linux-moved");
        handler_for(&dir, "/old/creatorcrate-companion").register_or_reclaim().unwrap();
        let moved = handler_for(&dir, OWN);
        assert_eq!(moved.inspect().unwrap().status, HandlerStatus::CompanionOtherPath);
        assert!(!moved.unregister().unwrap());
        assert_eq!(
            moved.register_or_reclaim().unwrap().status,
            HandlerStatus::CompanionCurrent
        );
    }

    #[test]
    fn the_desktop_entry_has_everything_the_desktop_needs() {
        let dir = TempDir::new("handler-linux-entry");
        handler_for(&dir, OWN).register_or_reclaim().unwrap();
        let path = dir.path().join("data/applications/app.creatorcrate.companion.desktop");
        let entry = fs::read_to_string(path).unwrap();
        for line in [
            "[Desktop Entry]",
            "Type=Application",
            "Name=CreatorCrate Companion",
            r#"Exec="/opt/My Apps/creatorcrate-companion" %u"#,
            "NoDisplay=false",
            "MimeType=x-scheme-handler/creatorcrate-open;",
        ] {
            assert!(entry.lines().any(|found| found == line), "{line}");
        }
    }

    #[test]
    fn unusual_executable_paths_survive_quoting() {
        assert_eq!(quote(r#"/a"b\c$d`e%f"#), r#""/a\\"b\\\\c\\$d\\`e%%f""#);
        for path in [r#"/a"b\c$d`e%f g/x"#, "/%u/%%/x", r"/\n\s\\/x", "/Größe/猫/x"] {
            let dir = TempDir::new("handler-linux-quoting");
            let reclaimed = handler_for(&dir, path).register_or_reclaim().unwrap();
            assert_eq!(reclaimed.status, HandlerStatus::CompanionCurrent, "{path}");
            assert_eq!(reclaimed.program.as_deref(), Some(path));
        }
        for path in ["", "relative/x", "/a\nExec=/b"] {
            let directories = handler_for(&TempDir::new("handler-linux-bad"), OWN).directories;
            assert!(LinuxHandler::new(Kind::OpenLocally, directories, Path::new(path)).is_err());
        }
    }

    #[test]
    fn other_associations_stay_as_they_are() {
        let dir = TempDir::new("handler-linux-others");
        let path = dir.path().join("config/mimeapps.list");
        let handler = handler_for(&dir, OWN);
        let own = format!("{KEY}={DESKTOP_ID}\n");
        for (before, after) in [
            (String::new(), format!("[Default Applications]\n{own}")),
            (
                "# mine\n\n[Added Associations]\ntext/plain=a.desktop;".into(),
                format!(
                    "# mine\n\n[Added Associations]\ntext/plain=a.desktop;\n\n[Default Applications]\n{own}"
                ),
            ),
            (
                format!(
                    "[Default Applications]\r\ntext/html = b.desktop\r\n{KEY} = c.desktop;d.desktop\r\n#x\r\n[Added Associations]\r\n{KEY}=c.desktop;\r\n"
                ),
                format!(
                    "[Default Applications]\r\n{own}text/html = b.desktop\r\n#x\r\n[Added Associations]\r\n{KEY}=c.desktop;\r\n"
                ),
            ),
            (
                format!("[Default Applications]\n{KEY}=a.desktop\nimage/png=b.desktop\n{KEY}=c.desktop"),
                format!("[Default Applications]\n{own}image/png=b.desktop\n"),
            ),
        ] {
            put(&path, &before);
            handler.register_or_reclaim().unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), after);
        }
    }

    #[test]
    fn a_list_that_cannot_be_kept_is_not_touched() {
        let dir = TempDir::new("handler-linux-encoding");
        let path = dir.path().join("config/mimeapps.list");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let contents = b"[Default Applications]\ntext/plain=\xff.desktop\n";
        fs::write(&path, contents).unwrap();
        let handler = handler_for(&dir, OWN);
        assert!(handler.inspect().is_err());
        assert!(handler.register_or_reclaim().is_err());
        assert_eq!(fs::read(&path).unwrap(), contents);
        assert!(!handler.own_entry().exists());
    }

    #[test]
    fn unregistering_removes_only_its_own_registration() {
        let dir = TempDir::new("handler-linux-unregister");
        let path = dir.path().join("config/mimeapps.list");
        let handler = handler_for(&dir, OWN);
        assert!(!handler.unregister().unwrap());

        for (contents, expected) in commands() {
            application(&dir, "data", DESKTOP_ID, contents);
            defaults(&dir, DESKTOP_ID);
            let before = snapshot(dir.path());
            let removed = handler.unregister().unwrap();
            assert_eq!(removed, expected == HandlerStatus::CompanionCurrent, "{contents}");
            if !removed {
                assert_eq!(snapshot(dir.path()), before);
            }
        }

        // Another default stays, and so does the rest of the list.
        for (ids, left) in [
            ("other.desktop", format!("{KEY}=other.desktop\n")),
            (
                "app.creatorcrate.companion.desktop;other.desktop",
                format!("{KEY}=other.desktop;\n"),
            ),
            (DESKTOP_ID, String::new()),
        ] {
            handler.register_or_reclaim().unwrap();
            let list = |value: &str| format!("[Default Applications]\n{value}image/png=b.desktop\n");
            put(&path, &list(&format!("{KEY}={ids}\n")));
            assert!(handler.unregister().unwrap());
            assert!(!handler.own_entry().exists());
            assert_eq!(fs::read_to_string(&path).unwrap(), list(&left));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_list_stays_a_link() {
        let dir = TempDir::new("handler-linux-link");
        let real = dir.path().join("dotfiles/mimeapps.list");
        put(&real, "[Default Applications]\nimage/png=b.desktop\n");
        let link = dir.path().join("config/mimeapps.list");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        handler_for(&dir, OWN).register_or_reclaim().unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains(DESKTOP_ID));
    }
}
