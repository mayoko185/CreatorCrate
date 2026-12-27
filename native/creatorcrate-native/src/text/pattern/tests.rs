use super::*;

fn first<const N: usize>(pattern: &Pattern<N>, text: &str) -> Option<String> {
    let mut matcher = Matcher::new().unwrap();
    matcher.find(pattern, text, 0).unwrap().map(|found| text[found.start..found.end].to_owned())
}

/// Each expected match is what JavaScript's `exec` gives.
#[test]
fn a_pattern_matches_as_in_javascript() {
    static ORDERED: Pattern<32> = Pattern::new(r"(?:a|ab)(?:c|bcd)*");
    static LAZY: Pattern<32> = Pattern::new(r#"(["'])([\w.-]*?(?:key|keys))\1"#);
    static COUNTED: Pattern<32> = Pattern::new(r"\b\w{2,3}(?: \w+){0,2}\.");
    static BEHIND: Pattern<32> = Pattern::new(r"(?<![\w~])~[\\/]\S*");
    static AHEAD: Pattern<32> = Pattern::new(r"/(?!/)(?!(?:div|b)>)[^>]*");
    static FOLDED: Pattern<32> = Pattern::caseless(r"^[^\S\r\n]*k[a-c]+$");
    static LAST: Pattern<32> = Pattern::new(r"(?:x|y)+z");
    for (found, expected) in [
        (first(&ORDERED, "xabcd"), Some("abcd")),
        (first(&LAZY, "'a.key\" \"api-keys\""), Some("\"api-keys\"")),
        (first(&COUNTED, "abcd ab cd ef gh."), Some("cd ef gh.")),
        (first(&BEHIND, "a~/x ~~/y é~/z w"), Some("~/z")),
        (first(&AHEAD, "</div></b></etc>"), Some("/etc")),
        (first(&FOLDED, " \u{a0}KAbC"), Some(" \u{a0}KAbC")),
        // The sign for Kelvin is no letter of ASCII, whatever its case.
        (first(&FOLDED, "\u{212a}a"), None),
        (first(&FOLDED, "\nka"), None),
        (first(&LAST, "xyxyxz"), Some("xyxyxz")),
        (first(&LAST, "xyxyx"), None),
    ] {
        assert_eq!(found.as_deref(), expected);
    }
}

#[test]
fn white_space_and_words_are_those_of_javascript() {
    static SPACES: Pattern<8> = Pattern::new(r"^\s+$");
    static SOLID: Pattern<8> = Pattern::new(r"^\S+$");
    static WORD: Pattern<8> = Pattern::new(r"\bab\b");
    let mut matcher = Matcher::new().unwrap();
    for c in ['\t', '\u{b}', '\u{a0}', '\u{1680}', '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}'] {
        assert!(matcher.matches(&SPACES, &c.to_string()), "{c:?}");
        assert!(!matcher.matches(&SOLID, &c.to_string()), "{c:?}");
    }
    for c in ['\0', '\u{1f}', '\u{85}', '\u{180e}', '\u{200b}', 'é', '🎨'] {
        assert!(matcher.matches(&SOLID, &c.to_string()), "{c:?}");
    }
    assert!(matcher.matches(&WORD, "éabé") && !matcher.matches(&WORD, "_ab"));
}

#[test]
fn every_match_is_replaced_with_its_groups() {
    static PAIR: Pattern<16> = Pattern::new(r"([a-z])(=)(\d)");
    let mut matcher = Matcher::new().unwrap();
    let mut out = String::new();
    let mut replace = |text: &str| {
        let any = matcher
            .replace(&PAIR, text, &mut out, |_, found, out| {
                out.push_str(found.group(text, 3));
                out.push_str(found.group(text, 1));
                Ok(())
            })
            .unwrap();
        (any, out.clone())
    };
    assert_eq!(replace("a=1 é b=2c=3"), (true, "1a é 2b3c".to_owned()));
    assert_eq!(replace("a=b"), (false, String::new()));
}

/// Each text needs the most of the stack a pattern can take of a text as long
/// as a page shows; and a match that cannot be told is taken for one.
#[test]
fn a_match_ends_within_its_bounds() {
    static PATHS: Pattern<48> = Pattern::new(r"(?:[a-z]+(?: [a-z]+)*/)*[A-Z]");
    static ENDLESS_WORK: Pattern<32> = Pattern::new(r"^(?:a+b?)+$");
    let mut matcher = Matcher::new().unwrap();
    let storage = matcher.stack.as_ptr();
    for unit in ["a ", "ab ", "abc ", "a/", "ab/", "a b/", "abc/"] {
        let text: String = unit.chars().cycle().take(2_000).collect();
        assert_eq!(matcher.find(&PATHS, &text, 0).map(|found| found.is_some()), Ok(false), "{unit:?}");
    }
    assert_eq!(matcher.stack.as_ptr(), storage, "the stack never grows");
    assert_eq!(matcher.find(&ENDLESS_WORK, &format!("{}!", "a".repeat(60)), 0).err(), Some(Exhausted));
    assert!(matcher.matches(&ENDLESS_WORK, &format!("{}!", "a".repeat(60))));
    // It is as good as new for the next one.
    assert!(!matcher.matches(&ENDLESS_WORK, "x"));
}
