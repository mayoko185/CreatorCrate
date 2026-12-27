//! What the system calls a window of CreatorCrate, for example in the taskbar: the heading of its page
//! and the name of Companion.
//!
//! The heading comes from the page. So whatever it is, the name of Companion follows, and nothing in
//! it can hide that or turn it around.

use tauri::Url;

use crate::guard;
use crate::shell::TITLE;

const SEPARATOR: &str = " — ";
/// In characters. With the name of Companion, the title has 109 at most.
const MAX_HEADING: usize = 81;

/// The title of a window whose page has this heading, or an empty one. Also of one that shows something on
/// its own, by the name of that.
pub(in crate::shell) fn native(heading: &str) -> String {
    let heading = clean(heading);
    let own = heading.strip_suffix(TITLE).map(|rest| rest.trim_end_matches([' ', '—', '–', '-', '|', '·']));
    let heading = shorten(own.unwrap_or(&heading));
    // Something has to be there to see.
    if !heading.contains(|character: char| !character.is_whitespace() && !joins(character)) {
        return TITLE.to_owned();
    }
    format!("{heading}{SEPARATOR}{TITLE}")
}

/// Whether the page at `url` never gets a title of its own: there is nothing in it yet that tells
/// windows apart, or it shows Companion Settings.
pub(super) fn is_untitled(url: &Url) -> bool {
    url.path() == "/login" || guard::is_companion_settings(url)
}

/// One line without anything that can't be seen.
fn clean(text: &str) -> String {
    let mut line = String::new();
    for word in text.split(|character: char| character.is_whitespace() || character.is_control()) {
        let word: String = word.chars().filter(|character| !is_hidden(*character)).collect();
        if word.is_empty() {
            continue;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    line
}

/// Characters that only format others. Some change the direction of everything that follows.
fn is_hidden(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffc}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// Parts of a character that only count together with others, as in many emoji.
fn joins(character: char) -> bool {
    matches!(
        character,
        '\u{200c}' | '\u{200d}' | '\u{300}'..='\u{36f}' | '\u{fe00}'..='\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}'
    )
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= MAX_HEADING {
        return text.to_owned();
    }
    let characters: Vec<char> = text.chars().collect();
    let mut end = MAX_HEADING - 1;
    // Not in the middle of what is one character for the user.
    while end > 0 && (joins(characters[end]) || characters[end - 1] == '\u{200d}') {
        end -= 1;
    }
    let kept: String = characters[..end].iter().collect();
    format!("{}…", kept.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_heading_comes_first_and_companion_last() {
        for (heading, expected) in [
            ("Winter Comic", "Winter Comic — CreatorCrate Companion"),
            ("CreatorCrate — Projects", "CreatorCrate — Projects — CreatorCrate Companion"),
            ("CreatorCrate", "CreatorCrate — CreatorCrate Companion"),
            ("Größe & <b>", "Größe & <b> — CreatorCrate Companion"),
            ("冬の漫画", "冬の漫画 — CreatorCrate Companion"),
            ("👩\u{200d}🎨 Art", "👩\u{200d}🎨 Art — CreatorCrate Companion"),
        ] {
            assert_eq!(native(heading), expected);
        }
    }

    #[test]
    fn the_name_of_companion_is_there_once() {
        for heading in [
            "CreatorCrate Companion",
            "  CreatorCrate\n Companion ",
            "— CreatorCrate Companion",
            "",
            "   ",
            "\u{0}\r\n\t\u{85}\u{2028}",
            "\u{202e}\u{200b}\u{feff}",
            "\u{200d}\u{fe0f}",
        ] {
            assert_eq!(native(heading), TITLE, "{heading:?}");
        }
        assert_eq!(native("Winter — CreatorCrate Companion"), "Winter — CreatorCrate Companion");
    }

    #[test]
    fn nothing_that_cannot_be_seen_gets_into_a_title() {
        assert_eq!(native("  Winter\r\n\t Comic\u{a0}2 "), "Winter Comic 2 — CreatorCrate Companion");
        assert_eq!(native("a\u{0}b\u{1b}[31mc\u{7f}d\u{9b}e"), "a b [31mc d e — CreatorCrate Companion");
        assert_eq!(native("a\u{2028}b\u{2029}c"), "a b c — CreatorCrate Companion");
        // These would show the rest of the title from right to left.
        for hidden in ['\u{202e}', '\u{2067}', '\u{200f}', '\u{61c}', '\u{200b}', '\u{ad}', '\u{feff}', '\u{e0041}'] {
            assert_eq!(native(&format!("Win{hidden}ter")), "Winter — CreatorCrate Companion", "{hidden:?}");
        }
        for code in (0..0x20).chain(0x7f..0xa0) {
            let title = native(&format!("a{}b", char::from_u32(code).unwrap()));
            assert!(!title.contains(char::is_control), "{code:x}");
        }
    }

    #[test]
    fn a_long_heading_is_cut_cleanly() {
        let fits = "a".repeat(MAX_HEADING);
        assert_eq!(native(&fits), format!("{fits} — CreatorCrate Companion"));
        for heading in ["a".repeat(MAX_HEADING + 1), "ä".repeat(500), "漫".repeat(10_000)] {
            let title = native(&heading);
            assert!(title.ends_with("… — CreatorCrate Companion"));
            assert!(title.chars().count() <= 120, "{}", title.chars().count());
        }
        // No space before the dots.
        let spaced = format!("{} {}", "a".repeat(MAX_HEADING - 2), "b".repeat(50));
        assert!(native(&spaced).starts_with(&format!("{}…", "a".repeat(MAX_HEADING - 2))));
        // Neither half of an emoji nor a letter without its accent.
        let emoji = format!("{}{}", "a".repeat(MAX_HEADING - 2), "👩\u{200d}🎨👩\u{200d}🎨");
        assert_eq!(native(&emoji), format!("{}… — CreatorCrate Companion", "a".repeat(MAX_HEADING - 2)));
        let accent = format!("{}e\u{301}{}", "a".repeat(MAX_HEADING - 2), "b".repeat(9));
        assert_eq!(native(&accent), format!("{}… — CreatorCrate Companion", "a".repeat(MAX_HEADING - 2)));
    }

    #[test]
    fn signing_in_and_companion_settings_have_no_title() {
        let url = |value: &str| Url::parse(value).unwrap();
        for untitled in [
            "https://cc.example/login",
            "https://cc.example/login?next=%2Fprojects",
            "https://cc.example/projects/1#companion-settings",
            "https://cc.example/#companion-settings/social-permissions",
        ] {
            assert!(is_untitled(&url(untitled)), "{untitled}");
        }
        for titled in ["https://cc.example/", "https://cc.example/projects/1#files", "https://cc.example/login/x"] {
            assert!(!is_untitled(&url(titled)), "{titled}");
        }
    }
}
