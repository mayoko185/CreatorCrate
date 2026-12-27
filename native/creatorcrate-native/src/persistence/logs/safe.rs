//! What the application's log never holds, shows or exports: credentials,
//! tokens, sensitive fields, paths and stack traces.
//!
//! **Three rules, each on its own.** A text is stored as [`Redactor::stored`]
//! leaves it. What is stored is shown as [`Redactor::shown`] leaves it, since
//! what an earlier version stored was checked by fewer rules. An export, which
//! leaves the application, also masks what can be recognized within a text
//! that is shown ([`Redactor::exported`]).
//!
//! The first two replace a whole text, so that an error's code and an
//! identifier are told or not at all. A text the patterns cannot decide
//! within their bounds (`crate::text::pattern`) is taken for sensitive.
//!
//! The application's log page shows texts by the same second rule
//! (`src/services/application-log-presentation.js`), and its logger projects
//! what it is given by the first before it is sent here
//! (`src/services/application-logger.js`); neither is relied on.

use std::borrow::Cow;

use crate::text::pattern::{MATCHER_BYTES, Matcher, Pattern, space};

pub const SECRET: &str = "[redacted secret]";
pub const PATH: &str = "[redacted path]";
pub const STACK: &str = "[redacted stack trace]";
pub const REDACTED: &str = "[redacted]";
/// The most a page shows of one text, in UTF-16 units.
pub const SHOWN_UNITS: usize = 2_000;
/// The most bytes of a text that is shown or exported: what the schema admits
/// of a context, whose labels add a little to it.
pub const TEXT_BYTES: usize = 20 * 1024;

static SENSITIVE_KEY: Pattern<256> = Pattern::caseless(
    r"(?:authorization|cookie|credential|csrf|password|secret|session|token|watermark|(?:^|[_-])(?:request|body|headers?|options?)(?:[_-]|$)|(?:request|body|headers?|options?)(?:body|payload|data|headers?|options?)$)",
);
static SENSITIVE_TEXT: Pattern<256> = Pattern::caseless(
    r#"(?:\b(?:proxy-)?authorization\s*:\s*(?:bearer|basic|digest)\s+\S+|\b(?:bearer|basic)\s+[A-Za-z0-9._~+/=-]{4,}|\b(?:api[ _-]?key|access[ _-]?token|refresh[ _-]?token|session(?:[ _-]?id)?|password|secret|credential)\b(?:\s*[:=]\s*|\s+["'(\[<]\s*)\S+|\b(?:cookie|set-cookie)\s*:\s*[^;\r\n]+)"#,
);
static GENERIC_SECRET: Pattern<64> = Pattern::caseless(r"\b(?:token|csrf|auth(?:orization)?)\b\s*[:=]\s*\S+");
static STACK_TRACE: Pattern<80> = Pattern::caseless(
    r"^[^\S\r\n]*(?:[A-Za-z_$][\w$]*(?:Error|Exception)|Error|Exception)\b[^\r\n]*(?:\r?\n[^\S\r\n]*at\s+[^\r\n]+)+",
);
static ABSOLUTE_PATH: Pattern<32> = Pattern::new(r#"(?:^|[\s"'`([{<=,:;])(?:[A-Za-z]:[\\/]|\\\\|/(?!/))"#);
/// Two closing tags a page may show as text are no paths.
static SHOWN_PATH: Pattern<48> = Pattern::caseless(r#"(?:^|[\s"'`([{<=,:;])(?:[A-Za-z]:[\\/]|\\\\|/(?!/)(?!(?:div|script)>))"#);

/// A word of a path, and a directory's name, which may contain single spaces
/// ("Secret Art"). The first name of a relative path may not, so that a match
/// takes none of the words before it, and a file's name only a few, so that
/// the words after it stay.
macro_rules! path_word {
    () => {
        r#"[^\s\\/"'<>|:*?,;]+"#
    };
}
macro_rules! path_directories {
    () => {
        concat!("(?:", path_word!(), "(?: ", path_word!(), r")*[\\/])*")
    };
}
macro_rules! path_file {
    () => {
        concat!(path_word!(), "(?: ", path_word!(), r"){0,4}\.[A-Za-z0-9]{1,10}(?![\w.\\/-])")
    };
}

static URL_CREDENTIALS: Pattern<16> = Pattern::caseless(r"\b([a-z][a-z0-9+.-]*://)[^\s/?#@]+@");
static URL_PARAMETER: Pattern<16> = Pattern::new(r"([?&#])([^=&#\s]+)=([^&#\s]+)");
static SENSITIVE_PARAMETER: Pattern<128> =
    Pattern::caseless(r"(?:^code$|^sig$|key$|token$|signature$|secret$|pass(?:word|wd)?$|auth$|credential$|session(?:[_-]?id)?$)");
/// Assignments of quoted names, as in a provider's JSON.
static QUOTED_CREDENTIAL: Pattern<192> = Pattern::caseless(
    r#"(["'])([\w.-]*?(?:pass(?:word|wd|phrase)|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credentials?|authorization|cookie|session[_-]?id))\1(\s*[:=]\s*)(?:"[^"\\]*(?:\\[^\r\n][^"\\]*)*"|'[^'\\]*(?:\\[^\r\n][^'\\]*)*'|[^\s,;}\]]+)"#,
);
static FILE_URL: Pattern<16> = Pattern::caseless(r"\bfile://\S*");
static KNOWN_TOKEN: Pattern<160> = Pattern::new(
    r"\b(?:(?:sk|pk|rk)_(?:live|test)_[A-Za-z0-9]{8,}|sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_\w{20,}|xox[abposr]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|eyJ[\w-]{5,}\.[\w-]{5,}\.[\w-]{5,})",
);
static EMAIL: Pattern<16> = Pattern::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}");
static HOME_PATH: Pattern<48> = Pattern::new(concat!(r"(?<![\w~])~[\\/]", path_directories!(), "(?:", path_file!(), r"|\S*)"));
static RELATIVE_PATH: Pattern<48> =
    Pattern::new(concat!(r"(?<![\w:/\\.%~-])(?:\.{1,2}[\\/])?", path_word!(), r"[\\/]", path_directories!(), path_file!()));

/// The last word of a context's key, and its last two, that an export names
/// no value of.
const EXPORT_WORDS: [&str; 30] = [
    "path", "paths", "filepath", "dir", "dirs", "directory", "directories", "folder", "folders", "file", "files", "filename", "filenames",
    "location", "cwd", "home", "email", "emails", "username", "env", "environment", "config", "configuration", "stack", "stacktrace", "apikey",
    "apikeys", "passwd", "pwd", "passphrase",
];
const EXPORT_PHRASES: [&str; 16] = [
    "file_name", "file_names", "user_name", "e_mail", "stack_trace", "api_key", "api_keys", "access_key", "access_keys", "secret_key",
    "private_key", "signing_key", "client_key", "auth_key", "encryption_key", "pass_phrase",
];

/// The parts of a context's label: the keys and places on the way to a value.
fn parts(label: &str) -> impl DoubleEndedIterator<Item = &str> {
    label.split(['.', '[', ']'])
}

/// The first `units` UTF-16 units of `text`, and whether that divides the
/// character after them.
pub fn cut(text: &str, units: usize) -> (&str, bool) {
    let mut taken = 0;
    for (at, c) in text.char_indices() {
        taken += c.len_utf16();
        if taken > units {
            return (&text[..at], taken - c.len_utf16() < units);
        }
    }
    (text, false)
}

/// Shortens `text` to `units`; half a character is written as the
/// replacement for what no text can hold.
fn shorten(text: &mut String, units: usize) {
    let (kept, divided) = cut(text, units);
    let kept = kept.len();
    if kept < text.len() {
        text.truncate(kept);
        if divided {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
}

const fn control(c: char) -> bool {
    matches!(c, '\0'..='\u{1f}' | '\u{7f}')
}

/// Whether the text of a number a context holds is that of an id: a positive
/// integer every client holds exactly.
fn id(number: &str) -> bool {
    number.parse::<f64>().is_ok_and(|number| number.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&number))
}

/// What redacting holds beside the texts it is given and writes, and what
/// masking within them holds more.
pub const REDACTOR_BYTES: u64 = MATCHER_BYTES;
pub const MASKING_BYTES: u64 = TEXT_BYTES as u64 + crate::specification::ALLOCATION_OVERHEAD;

pub struct Redactor {
    matcher: Matcher,
    /// Where a replaced text is written before it takes the place of the one
    /// it was made of.
    work: String,
}

impl Redactor {
    /// One that masks nothing within a text; `None` where what it holds
    /// cannot be allocated.
    pub fn new() -> Option<Redactor> {
        Some(Redactor { matcher: Matcher::new()?, work: String::new() })
    }

    /// One for an export.
    pub fn exporting() -> Option<Redactor> {
        let mut redactor = Redactor::new()?;
        redactor.work.try_reserve_exact(TEXT_BYTES).ok()?;
        Some(redactor)
    }

    /// Writes `text` to `out` as it is stored, at most `units` long; `false`
    /// for a text that says nothing.
    pub fn stored(&mut self, text: &str, units: usize, out: &mut String) -> bool {
        out.clear();
        if self.matcher.matches(&STACK_TRACE, text) {
            out.push_str(STACK);
            return true;
        }
        let said = text.trim_matches(|c| control(c) || space(c));
        out.extend(said.chars().map(|c| if control(c) { ' ' } else { c }));
        if out.is_empty() {
            return false;
        }
        if self.secret(out) {
            out.clear();
            out.push_str(SECRET);
        } else if self.matcher.matches(&ABSOLUTE_PATH, out) {
            out.clear();
            out.push_str(PATH);
        } else {
            shorten(out, units);
        }
        true
    }

    fn secret(&mut self, text: &str) -> bool {
        self.matcher.matches(&SENSITIVE_TEXT, text) || self.matcher.matches(&GENERIC_SECRET, text)
    }

    /// Whether the member `key` of a context is stored and shown without its
    /// value, `number` being the text of one that is a number.
    pub fn sensitive(&mut self, key: &str, number: Option<&str>) -> bool {
        self.matcher.matches(&SENSITIVE_KEY, key) && !(key == "watermarkId" && number.is_some_and(id))
    }

    /// Writes a stored `text` to `out` as it is shown; `false` for one that
    /// says nothing.
    pub fn shown(&mut self, text: &str, out: &mut String) -> bool {
        out.clear();
        let mut apart = false;
        for c in text.chars() {
            if control(c) || space(c) {
                apart = !out.is_empty();
                continue;
            }
            if std::mem::take(&mut apart) {
                out.push(' ');
            }
            out.push(c);
        }
        if out.is_empty() {
            return false;
        }
        let instead = if self.matcher.matches(&STACK_TRACE, text) {
            STACK
        } else if self.secret(out) {
            SECRET
        } else if self.matcher.matches(&SHOWN_PATH, out) {
            PATH
        } else {
            shorten(out, SHOWN_UNITS);
            return true;
        };
        out.clear();
        out.push_str(instead);
        true
    }

    /// Whether the value at `label` of a stored context is shown at all.
    pub fn withheld(&mut self, label: &str, number: Option<&str>) -> bool {
        self.sensitive(parts(label).next_back().unwrap_or_default(), number)
    }

    /// Writes the `label` of a stored context to `out` as it is shown.
    pub fn labelled(&mut self, label: &str, out: &mut String) {
        if self.matcher.matches(&SHOWN_PATH, label) {
            out.clear();
            out.push_str("[redacted key]");
        } else if !self.shown(label, out) {
            out.push_str("[unavailable key]");
        }
    }

    /// Masks in `text`, which is shown, what an export does not name.
    pub fn exported(&mut self, text: &mut String) {
        if self.mask(text).is_err() {
            text.clear();
            text.push_str(REDACTED);
        }
    }

    fn mask(&mut self, text: &mut String) -> Result<(), crate::text::pattern::Exhausted> {
        // Each pattern only where a character it cannot do without is.
        let Redactor { matcher, work } = self;
        if text.contains("://") && text.contains('@') {
            let replaced = matcher.replace(&URL_CREDENTIALS, text, work, |_, found, out| {
                out.push_str(found.group(text, 1));
                out.push_str("[redacted credentials]@");
                Ok(())
            })?;
            keep(replaced, text, work);
        }
        if text.contains('=') {
            let replaced = matcher.replace(&URL_PARAMETER, text, work, |matcher, found, out| {
                let name = found.group(text, 2);
                if matcher.find(&SENSITIVE_PARAMETER, name, 0)?.is_some() {
                    out.push_str(found.group(text, 1));
                    out.push_str(name);
                    out.push('=');
                    out.push_str(REDACTED);
                } else {
                    out.push_str(&text[found.start..found.end]);
                }
                Ok(())
            })?;
            keep(replaced, text, work);
        }
        if text.contains(['"', '\'']) {
            let replaced = matcher.replace(&QUOTED_CREDENTIAL, text, work, |_, found, out| {
                for part in [1, 2, 1, 3] {
                    out.push_str(found.group(text, part));
                }
                out.push_str(REDACTED);
                Ok(())
            })?;
            keep(replaced, text, work);
        }
        fn plain<const N: usize>(
            matcher: &mut Matcher,
            pattern: &Pattern<N>,
            text: &mut String,
            work: &mut String,
            instead: &str,
        ) -> Result<(), crate::text::pattern::Exhausted> {
            let replaced = matcher.replace(pattern, text, work, |_, _, out| {
                out.push_str(instead);
                Ok(())
            })?;
            keep(replaced, text, work);
            Ok(())
        }
        if text.contains("://") {
            plain(matcher, &FILE_URL, text, work, PATH)?;
        }
        plain(matcher, &KNOWN_TOKEN, text, work, "[redacted credential]")?;
        if text.contains('@') {
            plain(matcher, &EMAIL, text, work, "[redacted email]")?;
        }
        if text.contains('~') {
            plain(matcher, &HOME_PATH, text, work, PATH)?;
        }
        if text.contains(['/', '\\']) {
            plain(matcher, &RELATIVE_PATH, text, work, PATH)?;
        }
        Ok(())
    }
}

fn keep(replaced: bool, text: &mut String, work: &mut String) {
    if replaced {
        std::mem::swap(text, work);
    }
}

/// Whether an export names no value at the shown `label`: a key on the way to
/// it names a credential, a place or a person, so that what such a value
/// holds is not told by the names within it either.
pub fn unexported(label: &str) -> bool {
    parts(label).filter(|part| !part.is_empty() && !part.bytes().all(|b| b.is_ascii_digit())).any(|key| {
        let mut spaced = String::with_capacity(key.len() + 8);
        let mut before = ' ';
        for c in key.chars() {
            if c.is_ascii_uppercase() && (before.is_ascii_lowercase() || before.is_ascii_digit()) {
                spaced.push('_');
            }
            spaced.push(c);
            before = c;
        }
        let spaced = spaced.to_lowercase();
        let mut words = spaced.rsplit(|c| matches!(c, '_' | '-') || space(c)).filter(|word| !word.is_empty());
        let last = words.next().unwrap_or_default();
        let phrase = |before: &str| EXPORT_PHRASES.iter().any(|phrase| phrase.split_once('_').is_some_and(|(a, b)| a == before && b == last));
        EXPORT_WORDS.contains(&last) || words.next().is_some_and(phrase)
    })
}

/// The text of a string token of JSON, as the application's parser reads it:
/// half of a surrogate pair, which an earlier version could store, is written
/// as the replacement for it.
pub fn string(token: &[u8]) -> Cow<'_, str> {
    let inner = token.get(1..token.len().saturating_sub(1)).unwrap_or_default();
    if !inner.contains(&b'\\') {
        return String::from_utf8_lossy(inner);
    }
    if let Ok(text) = serde_json::from_slice::<String>(token) {
        return Cow::Owned(text);
    }
    let hex = |at: usize| {
        let digits = inner.get(at..at + 6)?.strip_prefix(b"\\u")?;
        u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    };
    let mut out = String::with_capacity(inner.len());
    let mut at = 0;
    while at < inner.len() {
        if inner[at] != b'\\' {
            let end = inner[at..].iter().position(|byte| *byte == b'\\').map_or(inner.len(), |length| at + length);
            out.push_str(&String::from_utf8_lossy(&inner[at..end]));
            at = end;
        } else if let Some(unit) = hex(at) {
            at += 6;
            let pair = hex(at).and_then(|low| char::decode_utf16([unit, low]).next()?.ok()).filter(|c| c.len_utf16() == 2);
            if pair.is_some() {
                at += 6;
            }
            out.push(pair.or_else(|| char::from_u32(u32::from(unit))).unwrap_or(char::REPLACEMENT_CHARACTER));
        } else {
            out.push(match inner.get(at + 1) {
                Some(b'b') => '\u{8}',
                Some(b'f') => '\u{c}',
                Some(b'n') => '\n',
                Some(b'r') => '\r',
                Some(b't') => '\t',
                Some(byte) => char::from(*byte),
                None => char::REPLACEMENT_CHARACTER,
            });
            at += 2;
        }
    }
    Cow::Owned(out)
}
