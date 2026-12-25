//! Absolute Windows paths as CreatorCrate sends them, on every operating system.
//!
//! The rules are those of `PathResolver.cs` in the older Windows helper. Nothing here touches
//! the file system.

use std::fmt;

/// An absolute path below a drive root, with single backslashes between its segments and none
/// at the end.
#[derive(Clone, PartialEq, Eq)]
pub struct WindowsPath {
    drive: char,
    segments: Vec<String>,
    repeated_separators: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathError {
    Empty,
    ControlCharacter,
    DevicePath,
    NetworkPath,
    /// Relative, or relative to a drive or its root.
    NotAbsolute,
    DriveRoot,
    /// `.` or `..`
    DotSegment,
    ReservedName,
    AlternateStream,
    InvalidCharacter,
}

impl WindowsPath {
    pub fn parse(path: &str) -> Result<Self, PathError> {
        if path.trim().is_empty() {
            return Err(PathError::Empty);
        }
        if path.contains(char::is_control) {
            return Err(PathError::ControlCharacter);
        }
        // Windows and the older helper accept both separators.
        let path = path.replace('/', r"\");
        if path.starts_with(r"\\?\") || path.starts_with(r"\\.\") || path.starts_with(r"\??\") {
            return Err(PathError::DevicePath);
        }
        if path.starts_with(r"\\") {
            return Err(PathError::NetworkPath);
        }
        let mut characters = path.chars();
        let drive = match (characters.next(), characters.next(), characters.next()) {
            (Some(drive), Some(':'), Some('\\')) if drive.is_ascii_alphabetic() => drive,
            _ => return Err(PathError::NotAbsolute),
        };

        let rest = characters.as_str();
        let rest = rest.strip_suffix('\\').unwrap_or(rest);
        let mut segments = Vec::new();
        let mut repeated_separators = false;
        for segment in rest.split('\\') {
            if segment.is_empty() {
                repeated_separators = true;
                continue;
            }
            check_segment(segment)?;
            segments.push(segment.to_owned());
        }
        if segments.is_empty() {
            return Err(PathError::DriveRoot);
        }
        Ok(Self {
            drive: drive.to_ascii_uppercase(),
            segments,
            repeated_separators,
        })
    }

    /// Whether the text had empty segments, as in `C:\a\\b`. Windows ignores them.
    pub fn has_repeated_separators(&self) -> bool {
        self.repeated_separators
    }

    /// Whether Windows would open something with another name, because it drops these
    /// characters.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn is_ambiguous(&self) -> bool {
        self.segments.iter().any(|name| name.ends_with(['.', ' ']))
    }

    /// The folder that `relative` starts from, or `None` if this path doesn't end with it.
    pub fn without_end(&self, relative: &str) -> Option<Self> {
        let relative = relative.replace('\\', "/");
        let end: Vec<_> = relative.split('/').collect();
        let length = self.segments.len().checked_sub(end.len())?;
        let (start, own_end) = self.segments.split_at(length);
        let matches = own_end.iter().zip(end).all(|(own, name)| same_name(own, name));
        (matches && !start.is_empty()).then(|| Self {
            drive: self.drive,
            segments: start.to_vec(),
            repeated_separators: self.repeated_separators,
        })
    }

    /// The folder that this is in, or `None` if that is the whole drive.
    pub fn parent(&self) -> Option<Self> {
        let (_, start) = self.segments.split_last()?;
        (!start.is_empty()).then(|| Self {
            drive: self.drive,
            segments: start.to_vec(),
            repeated_separators: self.repeated_separators,
        })
    }

    /// The segments of this path below `root`, or `None` if it is somewhere else. Whole
    /// segments are compared, so `D:\Proj` doesn't contain `D:\Projects`.
    pub fn below(&self, root: &Self) -> Option<&[String]> {
        let (start, rest) = self.segments.split_at_checked(root.segments.len())?;
        let same = self.drive == root.drive
            && start
                .iter()
                .zip(&root.segments)
                .all(|(a, b)| same_name(a, b));
        same.then_some(rest)
    }
}

impl fmt::Display for WindowsPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, r"{}:\{}", self.drive, self.segments.join(r"\"))
    }
}

/// Paths must not end up in diagnostic messages.
impl fmt::Debug for WindowsPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WindowsPath([redacted])")
    }
}

fn check_segment(segment: &str) -> Result<(), PathError> {
    if matches!(segment, "." | "..") {
        return Err(PathError::DotSegment);
    }
    if segment.contains(':') {
        return Err(PathError::AlternateStream);
    }
    if segment.contains(['<', '>', '"', '|', '?', '*']) {
        return Err(PathError::InvalidCharacter);
    }
    if is_reserved(segment) {
        return Err(PathError::ReservedName);
    }
    Ok(())
}

/// Windows opens a device for these names, whatever extension follows.
fn is_reserved(segment: &str) -> bool {
    let name = segment.split('.').next().unwrap_or(segment);
    let name = name.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        name.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let number = name
        .strip_prefix("COM")
        .or_else(|| name.strip_prefix("LPT"))
        .map(|number| number.chars().collect::<Vec<_>>());
    matches!(number.as_deref(), Some(['1'..='9' | '¹' | '²' | '³']))
}

/// Compares names the way Windows does: ignoring case, one character at a time.
pub fn same_name(a: &str, b: &str) -> bool {
    a.chars().map(fold).eq(b.chars().map(fold))
}

fn fold(character: char) -> char {
    let mut upper = character.to_uppercase();
    match (upper.next(), upper.next()) {
        // Windows keeps characters such as `ſ` apart from the ASCII letters.
        (Some(upper), None) if character.is_ascii() || !upper.is_ascii() => upper,
        _ => character,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(value: &str) -> WindowsPath {
        WindowsPath::parse(value).unwrap()
    }

    #[test]
    fn accepts_and_normalizes_absolute_drive_paths() {
        for (value, expected) in [
            (r"C:\Projects", r"C:\Projects"),
            (r"C:\Projects\", r"C:\Projects"),
            ("d:/Projects/My art/", r"D:\Projects\My art"),
            (r"D:\a\\b", r"D:\a\b"),
            (r"D:\Größe\猫 #1 100%\a+b&c.png", r"D:\Größe\猫 #1 100%\a+b&c.png"),
            (r"D:\...\.hidden\console.txt", r"D:\...\.hidden\console.txt"),
            (r"D:\COM10\com", r"D:\COM10\com"),
        ] {
            assert_eq!(path(value).to_string(), expected);
        }
        assert!(path(r"D:\a\\b").has_repeated_separators());
        assert!(path(r"D:\a\\").has_repeated_separators());
        assert!(!path(r"D:\a\b\").has_repeated_separators());
    }

    #[test]
    fn a_relative_end_leads_back_to_its_folder() {
        let file = path(r"D:\Projects\Item\final\a.png");
        for relative in ["final/a.png", r"final\a.png", "FINAL/A.PNG"] {
            let folder = file.without_end(relative).unwrap();
            assert_eq!(folder.to_string(), r"D:\Projects\Item", "{relative}");
        }
        for relative in [
            "", "/", "b.png", "inal/a.png", "/final/a.png", "final//a.png", "final/a.png/",
            "../final/a.png", r"D:\Projects\Item\final\a.png", "Projects/Item/final/a.png",
            "x/Projects/Item/final/a.png",
        ] {
            assert!(file.without_end(relative).is_none(), "{relative}");
        }
        assert!(path(r"D:\a\b.").is_ambiguous() && path(r"D:\a \b").is_ambiguous());
        assert!(!path(r"D:\.a\b c").is_ambiguous());
    }

    #[test]
    fn the_folder_around_a_path_is_never_the_whole_drive() {
        let parent = |value| path(value).parent().map(|it| it.to_string());
        assert_eq!(parent(r"G:\a\projects\000006-slug").as_deref(), Some(r"G:\a\projects"));
        assert_eq!(parent(r"G:\projects\000006-slug\").as_deref(), Some(r"G:\projects"));
        assert_eq!(parent(r"G:\000006-slug"), None);
    }

    #[test]
    fn refuses_everything_else() {
        use PathError::*;
        for (value, expected) in [
            ("", Empty),
            ("  ", Empty),
            ("C:\\a\0", ControlCharacter),
            ("C:\\a\nb", ControlCharacter),
            ("C:\\a\u{85}", ControlCharacter),
            (r"\\?\C:\a", DevicePath),
            (r"\\.\PhysicalDrive0", DevicePath),
            ("//?/C:/a", DevicePath),
            (r"\??\C:\a", DevicePath),
            (r"\\server\share", NetworkPath),
            ("//server/share", NetworkPath),
            ("C:", NotAbsolute),
            (r"C:foo", NotAbsolute),
            (r"\foo", NotAbsolute),
            ("/mnt/projects", NotAbsolute),
            (r"foo\bar", NotAbsolute),
            (r"..\foo", NotAbsolute),
            (r"1:\foo", NotAbsolute),
            (r"é:\foo", NotAbsolute),
            (r" C:\foo", NotAbsolute),
            (r"file:///C:/foo", NotAbsolute),
            (r"C:\", DriveRoot),
            ("c:/", DriveRoot),
            (r"C:\\", DriveRoot),
            (r"C:\a\..\b", DotSegment),
            (r"C:\..", DotSegment),
            ("C:/a/../../b", DotSegment),
            (r"C:\.\a", DotSegment),
            (r"C:\dir\file.txt:stream", AlternateStream),
            (r"C:\dir:$DATA\file", AlternateStream),
            (r"C:\a\D:\b", AlternateStream),
            (r"C:\a*", InvalidCharacter),
            (r"C:\a?b", InvalidCharacter),
            ("C:\\a\"b", InvalidCharacter),
            (r"C:\<a>", InvalidCharacter),
            (r"C:\a|b", InvalidCharacter),
            (r"C:\NUL", ReservedName),
            (r"C:\con.txt", ReservedName),
            (r"C:\Com1\a", ReservedName),
            (r"C:\LPT³.log", ReservedName),
            (r"C:\aux .txt", ReservedName),
        ] {
            assert_eq!(WindowsPath::parse(value), Err(expected), "{value:?}");
        }
    }

    #[test]
    fn a_root_contains_only_whole_segments_in_any_case() {
        let root = path(r"D:\Projects");
        for (value, rest) in [
            (r"d:\PROJECTS", Some(vec![])),
            (r"D:\projects\Item", Some(vec!["Item"])),
            ("D:/Projects/a/B", Some(vec!["a", "B"])),
            (r"D:\ProjectsOld\Item", None),
            (r"D:\Proj", None),
            (r"E:\Projects\Item", None),
        ] {
            let below = path(value).below(&root).map(<[String]>::to_vec);
            assert_eq!(below, rest.map(|rest| rest.iter().map(|s| s.to_string()).collect()));
        }
        assert!(path(r"D:\Projects\Item").below(&path(r"D:\Proj")).is_none());
    }

    #[test]
    fn names_are_compared_like_windows_does() {
        assert!(same_name("GRÖSSE Σς", "grösse σΣ"));
        assert!(!same_name("straße", "STRASSE"));
        assert!(!same_name("ſ", "S"));
        assert!(!same_name("a", "ab"));
    }

    #[test]
    fn the_debug_form_hides_the_path() {
        assert!(!format!("{:?}", path(r"D:\Secret")).contains("Secret"));
    }
}
