//! The registration in the XDG directories: a desktop entry that starts Companion, and the
//! user's `mimeapps.list`, which makes it the default for the links.
//!
//! The Debian package brings an entry of its own. It is enough for the links as long as no other
//! application wants them, and the user's list then only has to name it. Without the package
//! there is an entry in the user's directory.
//!
//! Independent of the operating system, so that it can be tested everywhere.

use std::path::{Path, PathBuf};
use std::{fs, io};

use super::{Diagnostics, EXECUTABLE, HandlerStatus, ProtocolHandler, Removal};
use crate::activation::Kind;
use crate::files::{self, Access};

const DEFAULTS: &str = "Default Applications";
const ADDED: &str = "Added Associations";
const REMOVED: &str = "Removed Associations";
const CACHE: &str = "MIME Cache";
const DESKTOP_ENTRY: &str = "Desktop Entry";

/// The entry of the package, see `installer/linux`. It offers Companion for both protocols.
const PACKAGED_ID: &str = "creatorcrate-companion.desktop";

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
        Ok(Self {
            data: dirs::data_dir().ok_or(io::ErrorKind::NotFound)?,
            config: dirs::config_dir().ok_or(io::ErrorKind::NotFound)?,
            system_data: system_data(std::env::var_os("XDG_DATA_DIRS")),
        })
    }
}

/// The directories in `XDG_DATA_DIRS`, the most important one first.
#[cfg(target_os = "linux")]
fn system_data(variable: Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let directories = variable
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::env::split_paths(&directories)
        .filter(|path| path.is_absolute())
        .collect()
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

    /// Where desktop entries are, the most important directory first.
    fn applications(&self) -> impl Iterator<Item = PathBuf> {
        let system = self.directories.system_data.iter();
        std::iter::once(&self.directories.data)
            .chain(system)
            .map(|data| data.join("applications"))
    }

    /// The desktop entry of an installed application. The user's own entries hide those of the
    /// system, even to remove an application.
    fn entry_of(&self, id: &str) -> io::Result<Option<String>> {
        first_entry(self.applications(), id)
    }

    /// What the desktop starts for the links: a default if one is installed, or else the first
    /// application that offers itself.
    fn handler(&self) -> io::Result<Option<Vec<String>>> {
        let mut places = vec![(None, read(&self.defaults_file())?.unwrap_or_default())];
        for applications in self.applications() {
            // Nothing is written to these lists, so one that can't be read is no obstacle.
            let list = read(&applications.join("mimeapps.list")).ok().flatten();
            places.push((Some(applications), list.unwrap_or_default()));
        }
        for group in [DEFAULTS, ADDED] {
            // A list can also remove what the less important places say.
            let mut removed = Vec::new();
            for (applications, text) in &places {
                removed.extend(ids(text, REMOVED, &self.mime_type()));
                let mut found: Vec<_> = ids(text, group, &self.mime_type()).map(str::to_owned).collect();
                if group == ADDED && let Some(applications) = applications {
                    found.extend(self.offers(applications));
                }
                found.retain(|id| !removed.contains(&id.as_str()));
                for id in found {
                    if let Some(command) = self.entry_of(&id)?.and_then(|entry| command(&entry)) {
                        return Ok(Some(command));
                    }
                }
            }
        }
        Ok(None)
    }

    /// The applications in a directory that offer to open the links, in the order of the
    /// desktop's own cache. Those that it doesn't know yet come last.
    fn offers(&self, applications: &Path) -> Vec<String> {
        let mut found: Vec<_> = fs::read_dir(applications)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|file| file.file_name().into_string().ok())
            .filter(|id| id.ends_with(".desktop"))
            // A damaged entry of some other application must not hide the rest.
            .filter(|id| matches!(self.entry_of(id), Ok(Some(entry)) if self.is_offered_by(&entry)))
            .collect();
        let cache = read(&applications.join("mimeinfo.cache")).ok().flatten();
        let cache: Vec<_> = ids(cache.as_deref().unwrap_or_default(), CACHE, &self.mime_type())
            .map(str::to_owned)
            .collect();
        found.sort();
        found.sort_by_key(|id| cache.iter().position(|it| it == id).unwrap_or(usize::MAX));
        found
    }

    fn is_offered_by(&self, entry: &str) -> bool {
        ids(entry, DESKTOP_ENTRY, "MimeType").any(|it| it == self.mime_type())
    }

    fn starts_this(&self, entry: &str) -> bool {
        command(entry).is_some_and(|it| self.classify(&it) == HandlerStatus::CompanionCurrent)
    }

    /// Whether this executable was installed by the package, and no entry of the user hides
    /// that.
    fn is_packaged(&self) -> io::Result<bool> {
        // The first directory is the user's.
        let installed = first_entry(self.applications().skip(1), PACKAGED_ID)?;
        let used = self.entry_of(PACKAGED_ID)?;
        Ok([installed, used]
            .into_iter()
            .all(|it| it.is_some_and(|it| self.is_offered_by(&it) && self.starts_this(&it))))
    }

    /// Removes the user's own entry if it starts this executable.
    fn remove_own_entry(&self) -> io::Result<()> {
        if self.has_own_entry()? {
            fs::remove_file(self.own_entry())?;
        }
        Ok(())
    }

    fn has_own_entry(&self) -> io::Result<bool> {
        Ok(read(&self.own_entry())?.is_some_and(|entry| self.starts_this(&entry)))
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

    /// Only for the links. The application menu is up to whoever installs Companion, and must not
    /// show it twice.
    fn entry(&self) -> String {
        format!(
            "[{DESKTOP_ENTRY}]\n\
             Type=Application\n\
             Name=CreatorCrate Companion\n\
             Comment=Use CreatorCrate and open its files on this computer\n\
             Exec={} %u\n\
             Terminal=false\n\
             NoDisplay=true\n\
             Categories=Graphics;\n\
             MimeType={};\n",
            quote(&self.executable),
            self.mime_type(),
        )
    }
}

impl ProtocolHandler for LinuxHandler {
    fn inspect(&self) -> io::Result<Diagnostics> {
        Ok(match self.handler()? {
            Some(command) => Diagnostics {
                status: self.classify(&command),
                program: command.into_iter().next(),
            },
            None => Diagnostics::unregistered(),
        })
    }

    fn register_or_reclaim(&self) -> io::Result<Diagnostics> {
        // Read first, so that nothing is changed if the list can't be kept.
        let before = read(&self.defaults_file())?.unwrap_or_default();
        let packaged = self.is_packaged()?;
        let id = if packaged { PACKAGED_ID } else { self.desktop_id() };
        if !packaged {
            write(&self.own_entry(), &self.entry())?;
        }
        let mime_type = self.mime_type();
        let changed = with_value(&before, DEFAULTS, &mime_type, Some(id));
        let changed = without(&changed, REMOVED, &mime_type, &[id]);
        if changed != before {
            write(&self.defaults_file(), &changed)?;
        }
        if packaged {
            // Left from before the package was installed.
            self.remove_own_entry()?;
        }
        self.inspect()
    }

    /// The entry of the package stays, so Companion still opens the links after this if no other
    /// application wants them.
    fn unregister(&self) -> io::Result<Removal> {
        let before = read(&self.defaults_file())?.unwrap_or_default();
        let mime_type = self.mime_type();
        let mut own = Vec::new();
        if self.has_own_entry()? {
            own.push(self.desktop_id());
        }
        if ids(&before, DEFAULTS, &mime_type).any(|id| id == PACKAGED_ID)
            && self.entry_of(PACKAGED_ID)?.is_some_and(|entry| self.starts_this(&entry))
            && self.inspect()?.status == HandlerStatus::CompanionCurrent
        {
            own.push(PACKAGED_ID);
        }
        if own.is_empty() {
            return Ok(Removal::NotOwned);
        }
        let changed = without(&before, DEFAULTS, &mime_type, &own);
        if changed != before {
            write(&self.defaults_file(), &changed)?;
        }
        self.remove_own_entry()?;
        Ok(Removal::Removed)
    }
}

/// The entry with this ID in the first directory that has one.
fn first_entry(directories: impl Iterator<Item = PathBuf>, id: &str) -> io::Result<Option<String>> {
    // An ID is a file name. Anything else would leave the directory.
    if id.contains(['/', '\\']) {
        return Ok(None);
    }
    for directory in directories {
        if let Some(entry) = read(&directory.join(id))? {
            return Ok(Some(entry));
        }
    }
    Ok(None)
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

/// The entries of the list that a group has for `key`.
fn ids<'a>(text: &'a str, group: &str, key: &str) -> impl Iterator<Item = &'a str> + use<'a> {
    list(value(text, group, key).unwrap_or_default())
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

/// Removes some entries of a list, and the whole setting if none is left.
fn without(text: &str, wanted: &str, key: &str, unwanted: &[&str]) -> String {
    if !ids(text, wanted, key).any(|id| unwanted.contains(&id)) {
        return text.to_owned();
    }
    let others: String = ids(text, wanted, key)
        .filter(|id| !unwanted.contains(id))
        .map(|id| format!("{id};"))
        .collect();
    with_value(text, wanted, key, Some(others.as_str()).filter(|others| !others.is_empty()))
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
        assert!(entry.contains("\nNoDisplay=true\n"));
        assert!(!open.own_entry().exists());

        open.register_or_reclaim().unwrap();
        assert!(fs::read_to_string(open.own_entry()).unwrap().contains("\nNoDisplay=true\n"));
        assert_eq!(status(&social), HandlerStatus::CompanionCurrent);
        assert_eq!(social.unregister().unwrap(), Removal::Removed);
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
        // The desktop also opens links with an application that the user has only added.
        let path = dir.path().join("config/mimeapps.list");
        put(&path, &format!("[Added Associations]\n{KEY}=some.desktop\n"));
        assert_eq!(handler.inspect().unwrap().status, HandlerStatus::OtherHandler);
        // Other groups don't count.
        put(&path, &format!("[Other]\n{KEY}=some.desktop\n"));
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
        assert_eq!(moved.unregister().unwrap(), Removal::NotOwned);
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
            // The application menu must not show Companion twice.
            "NoDisplay=true",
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
        assert_eq!(handler.unregister().unwrap(), Removal::NotOwned);

        for (contents, expected) in commands() {
            application(&dir, "data", DESKTOP_ID, contents);
            defaults(&dir, DESKTOP_ID);
            let before = snapshot(dir.path());
            let removed = handler.unregister().unwrap() == Removal::Removed;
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
            assert_eq!(handler.unregister().unwrap(), Removal::Removed);
            assert!(!handler.own_entry().exists());
            assert_eq!(fs::read_to_string(&path).unwrap(), list(&left));
        }
    }

    #[test]
    fn another_handler_of_either_protocol_outlives_companion() {
        for (kind, neighbour) in [
            (Kind::OpenLocally, Kind::SocialPoster),
            (Kind::SocialPoster, Kind::OpenLocally),
        ] {
            let dir = TempDir::new("handler-linux-coexistence");
            let handler = |kind| LinuxHandler {
                kind,
                ..handler_for(&dir, OWN)
            };
            let (handler, neighbour) = (handler(kind), handler(neighbour));
            let path = dir.path().join("config/mimeapps.list");
            application(&dir, "data", "other.desktop", "Exec=/usr/bin/other %u");
            put(&path, &format!("[Default Applications]\n{}=other.desktop\n", handler.mime_type()));
            let before = snapshot(dir.path());
            assert_eq!(handler.unregister().unwrap(), Removal::NotOwned, "{kind:?}");
            assert_eq!(snapshot(dir.path()), before, "{kind:?}");

            for own in [&handler, &neighbour] {
                let registered = own.register_or_reclaim().unwrap();
                assert_eq!(registered.status, HandlerStatus::CompanionCurrent, "{kind:?}");
            }
            // The other application takes its links back.
            let list = fs::read_to_string(&path).unwrap();
            put(&path, &with_value(&list, DEFAULTS, &handler.mime_type(), Some("other.desktop")));
            assert_eq!(handler.inspect().unwrap().status, HandlerStatus::OtherHandler);
            assert_eq!(neighbour.inspect().unwrap().status, HandlerStatus::CompanionCurrent);

            for own in [&handler, &neighbour] {
                assert_eq!(own.unregister().unwrap(), Removal::Removed, "{kind:?}");
            }
            assert_eq!(snapshot(dir.path()), before, "{kind:?}");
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

    /// What the package installs.
    const PACKAGED: &str =
        include_str!("../../../../installer/linux/creatorcrate-companion.desktop");
    const PACKAGED_PROGRAM: &str = "/usr/bin/creatorcrate-companion";
    const PACKAGED_PATH: &str = "system/applications/creatorcrate-companion.desktop";

    fn install_package(dir: &TempDir) {
        put(&dir.path().join(PACKAGED_PATH), PACKAGED);
    }

    /// The handlers of both protocols for the program of the package.
    fn packaged_handlers(dir: &TempDir) -> [LinuxHandler; 2] {
        Kind::ALL.map(|kind| LinuxHandler {
            kind,
            ..handler_for(dir, PACKAGED_PROGRAM)
        })
    }

    /// An application that offers to open the links of `handler`.
    fn offer(dir: &TempDir, place: &str, id: &str, program: &str, handler: &LinuxHandler) {
        let mime_type = handler.mime_type();
        application(dir, place, id, &format!("Exec={program} %u\nMimeType=text/x-a;{mime_type};"));
    }

    fn put_list(dir: &TempDir, contents: &str) {
        put(&dir.path().join("config/mimeapps.list"), contents);
    }

    fn get_list(dir: &TempDir) -> String {
        fs::read_to_string(dir.path().join("config/mimeapps.list")).unwrap()
    }

    fn status(handler: &LinuxHandler) -> HandlerStatus {
        handler.inspect().unwrap().status
    }

    #[test]
    fn the_package_alone_registers_both_protocols() {
        let dir = TempDir::new("handler-linux-package");
        install_package(&dir);
        let before = snapshot(dir.path());
        for handler in packaged_handlers(&dir) {
            let found = handler.inspect().unwrap();
            assert_eq!(found.status, HandlerStatus::CompanionCurrent);
            assert_eq!(found.program.as_deref(), Some(PACKAGED_PROGRAM));
            // There is nothing of the user to remove.
            assert_eq!(handler.unregister().unwrap(), Removal::NotOwned);
        }
        // For a copy elsewhere it isn't its own.
        assert_eq!(status(&handler_for(&dir, OWN)), HandlerStatus::CompanionOtherPath);
        assert_eq!(snapshot(dir.path()), before);
    }

    #[test]
    fn reclaiming_with_the_package_only_changes_the_list() {
        for index in [0, 1] {
            let dir = TempDir::new("handler-linux-package-reclaim");
            install_package(&dir);
            let handler = &packaged_handlers(&dir)[index];
            let neighbour = &packaged_handlers(&dir)[1 - index];
            let key = handler.mime_type();
            application(&dir, "system", "other.desktop", "Exec=/usr/bin/other %u");
            put_list(&dir, &format!(
                "[Removed Associations]\n{key}=creatorcrate-companion.desktop;x.desktop;\n\n[Default Applications]\nimage/png=b.desktop\n{key}=other.desktop\n"
            ));
            assert_eq!(status(handler), HandlerStatus::OtherHandler);
            assert_eq!(status(neighbour), HandlerStatus::CompanionCurrent);
            let before = snapshot(dir.path());
            assert_eq!(handler.unregister().unwrap(), Removal::NotOwned);
            assert_eq!(snapshot(dir.path()), before);

            for _ in 0..2 {
                let reclaimed = handler.register_or_reclaim().unwrap();
                assert_eq!(reclaimed.status, HandlerStatus::CompanionCurrent);
                assert_eq!(get_list(&dir), format!(
                    "[Removed Associations]\n{key}=x.desktop;\n\n[Default Applications]\n{key}=creatorcrate-companion.desktop\nimage/png=b.desktop\n"
                ));
                assert!(!dir.path().join("data").exists(), "no entry of the user");
            }

            // The package is removed without asking Companion first.
            fs::remove_file(dir.path().join(PACKAGED_PATH)).unwrap();
            assert_eq!(handler.inspect().unwrap(), Diagnostics::unregistered());
            assert_eq!(neighbour.inspect().unwrap(), Diagnostics::unregistered());
            assert!(!dir.path().join("data").exists());
            // Another application that offers itself takes over.
            offer(&dir, "system", "other.desktop", "/usr/bin/other", handler);
            assert_eq!(status(handler), HandlerStatus::OtherHandler);
        }
    }

    #[test]
    fn unregistering_with_the_package_only_removes_the_default() {
        for index in [0, 1] {
            let dir = TempDir::new("handler-linux-package-unregister");
            install_package(&dir);
            let handler = &packaged_handlers(&dir)[index];
            let key = handler.mime_type();
            application(&dir, "data", "other.desktop", "Exec=/usr/bin/other %u");
            application(&dir, "data", "copy.desktop", "Exec=/opt/creatorcrate-companion %u");
            let list = |ids: &str| format!("[Default Applications]\n{ids}image/png=b.desktop\n");
            for (ids, left) in [
                ("creatorcrate-companion.desktop", Some("")),
                ("missing.desktop;creatorcrate-companion.desktop;other.desktop", Some("missing.desktop;other.desktop;")),
                ("other.desktop", None),
                ("other.desktop;creatorcrate-companion.desktop", None),
                ("copy.desktop;creatorcrate-companion.desktop", None),
            ] {
                let line = |ids: &str| if ids.is_empty() { String::new() } else { format!("{key}={ids}\n") };
                put_list(&dir, &list(&line(ids)));
                let before = snapshot(dir.path());
                let expected = if left.is_some() { Removal::Removed } else { Removal::NotOwned };
                assert_eq!(handler.unregister().unwrap(), expected, "{ids}");
                match left {
                    Some(left) => assert_eq!(get_list(&dir), list(&line(left))),
                    None => assert_eq!(snapshot(dir.path()), before, "{ids}"),
                }
                assert_eq!(fs::read_to_string(dir.path().join(PACKAGED_PATH)).unwrap(), PACKAGED);
            }

            // A copy of Companion elsewhere doesn't own the registration of the package.
            put_list(&dir, &list(&format!("{key}=creatorcrate-companion.desktop\n")));
            let before = snapshot(dir.path());
            let copy = LinuxHandler { kind: handler.kind, ..handler_for(&dir, OWN) };
            assert_eq!(copy.unregister().unwrap(), Removal::NotOwned);
            assert_eq!(snapshot(dir.path()), before);
        }
    }

    #[test]
    fn entries_from_before_the_package_are_replaced() {
        let dir = TempDir::new("handler-linux-package-stale");
        let handlers = packaged_handlers(&dir);
        for handler in &handlers {
            handler.register_or_reclaim().unwrap();
            assert!(handler.own_entry().exists());
        }
        install_package(&dir);
        for handler in &handlers {
            assert_eq!(status(handler), HandlerStatus::CompanionCurrent);
            assert_eq!(handler.register_or_reclaim().unwrap().status, HandlerStatus::CompanionCurrent);
            assert!(!handler.own_entry().exists());
            assert!(get_list(&dir).contains(&format!("{}={PACKAGED_ID}\n", handler.mime_type())));
        }

        // Those of another copy aren't this one's to remove.
        let copy = LinuxHandler { kind: Kind::OpenLocally, ..handler_for(&dir, OWN) };
        copy.register_or_reclaim().unwrap();
        assert_eq!(status(&handlers[0]), HandlerStatus::CompanionOtherPath);
        assert_eq!(handlers[0].register_or_reclaim().unwrap().status, HandlerStatus::CompanionCurrent);
        assert!(copy.own_entry().exists());
    }

    #[test]
    fn a_package_entry_that_does_not_start_this_program_is_not_used() {
        let shadow = "data/applications/creatorcrate-companion.desktop";
        let moved = PACKAGED.replace("/usr/bin/", "/opt/");
        let hidden = format!("{PACKAGED}Hidden=true\n");
        let no_links = PACKAGED.replace("MimeType=", "X-MimeType=");
        for (place, contents) in [
            (shadow, &moved),
            (shadow, &hidden),
            (shadow, &no_links),
            (PACKAGED_PATH, &moved),
            (PACKAGED_PATH, &no_links),
        ] {
            let dir = TempDir::new("handler-linux-package-unusable");
            install_package(&dir);
            put(&dir.path().join(place), contents);
            let before = snapshot(dir.path());
            for handler in packaged_handlers(&dir) {
                assert_ne!(status(&handler), HandlerStatus::CompanionCurrent);
                let reclaimed = handler.register_or_reclaim().unwrap();
                assert_eq!(reclaimed.status, HandlerStatus::CompanionCurrent);
                let entry = fs::read_to_string(handler.own_entry()).unwrap();
                assert!(entry.contains("\nNoDisplay=true\n"));
                assert_eq!(handler.unregister().unwrap(), Removal::Removed);
            }
            fs::remove_file(dir.path().join("config/mimeapps.list")).unwrap();
            assert_eq!(snapshot(dir.path()), before);
        }
    }

    #[test]
    fn removed_associations_are_respected() {
        let dir = TempDir::new("handler-linux-removed");
        install_package(&dir);
        for handler in packaged_handlers(&dir) {
            let key = handler.mime_type();
            let removed = format!("[Removed Associations]\n{key}=creatorcrate-companion.desktop;\n");
            for list in [removed.clone(), format!("{removed}[Default Applications]\n{key}={PACKAGED_ID}\n")] {
                put_list(&dir, &list);
                assert_eq!(handler.inspect().unwrap(), Diagnostics::unregistered());
            }
            // The next one is used.
            offer(&dir, "system", "other.desktop", "/usr/bin/other", &handler);
            assert_eq!(status(&handler), HandlerStatus::OtherHandler);
            assert_eq!(handler.register_or_reclaim().unwrap().status, HandlerStatus::CompanionCurrent);
            assert!(!get_list(&dir).contains("creatorcrate-companion.desktop;"));

            // The system's list removes only what isn't more important than itself.
            put(&dir.path().join("system/applications/mimeapps.list"), &removed);
            assert_eq!(status(&handler), HandlerStatus::CompanionCurrent);
            put_list(&dir, "");
            assert_eq!(status(&handler), HandlerStatus::OtherHandler);
            fs::remove_file(dir.path().join("system/applications/mimeapps.list")).unwrap();
            fs::remove_file(dir.path().join("system/applications/other.desktop")).unwrap();
        }
    }

    #[test]
    fn without_a_default_the_order_of_the_desktop_counts() {
        let dir = TempDir::new("handler-linux-order");
        let applications = dir.path().join("system/applications");
        install_package(&dir);
        for handler in packaged_handlers(&dir) {
            let key = handler.mime_type();
            // By name, `a` comes first.
            offer(&dir, "system", "a.desktop", "/usr/bin/a", &handler);
            assert_eq!(handler.inspect().unwrap().program.as_deref(), Some("/usr/bin/a"));
            let cache = format!("[MIME Cache]\n{key}=missing.desktop;{PACKAGED_ID};a.desktop;\n");
            put(&applications.join("mimeinfo.cache"), &cache);
            assert_eq!(status(&handler), HandlerStatus::CompanionCurrent);
            // The user's own applications come before those of the system.
            offer(&dir, "data", "z.desktop", "/usr/bin/z", &handler);
            assert_eq!(handler.inspect().unwrap().program.as_deref(), Some("/usr/bin/z"));
            // A user's entry hides the one of the system, also if it doesn't offer anything.
            fs::remove_file(dir.path().join("data/applications/z.desktop")).unwrap();
            application(&dir, "data", PACKAGED_ID, "Exec=/usr/bin/creatorcrate-companion %u");
            assert_eq!(handler.inspect().unwrap().program.as_deref(), Some("/usr/bin/a"));
            fs::remove_dir_all(dir.path().join("data")).unwrap();

            // A default of the system counts, but less than that of the user.
            let list = applications.join("mimeapps.list");
            put(&list, &format!("[Default Applications]\n{key}=a.desktop\n"));
            assert_eq!(status(&handler), HandlerStatus::OtherHandler);
            assert_eq!(handler.register_or_reclaim().unwrap().status, HandlerStatus::CompanionCurrent);
            for path in [list, applications.join("mimeinfo.cache"), applications.join("a.desktop")] {
                fs::remove_file(path).unwrap();
            }
        }
    }

    #[test]
    fn damaged_files_of_the_system_are_no_obstacle() {
        let dir = TempDir::new("handler-linux-damaged");
        install_package(&dir);
        let applications = dir.path().join("system/applications");
        for name in ["a.desktop", "mimeapps.list", "mimeinfo.cache"] {
            fs::write(applications.join(name), b"[Desktop Entry]\nName=\xff\n").unwrap();
        }
        fs::create_dir(applications.join("folder.desktop")).unwrap();
        for handler in packaged_handlers(&dir) {
            assert_eq!(status(&handler), HandlerStatus::CompanionCurrent);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_system_directories_have_the_defaults_of_the_specification() {
        let paths = |variable: Option<&str>| system_data(variable.map(Into::into));
        let defaults = ["/usr/local/share", "/usr/share"].map(PathBuf::from);
        assert_eq!(paths(None), defaults);
        assert_eq!(paths(Some("")), defaults);
        assert_eq!(paths(Some("/b/:relative:/a")), ["/b", "/a"].map(PathBuf::from));
    }
}
