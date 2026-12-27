use super::{same_name, slug};

/// Values as `slugify` gives them.
#[test]
fn a_value_is_the_one_slugify_gives() {
    for (name, value) in [
        ("In Progress", "in-progress"),
        ("  Édité — été ", "edite-ete"),
        ("fooBar", "foo-bar"),
        ("APIs and XMLHttpRequest", "apis-and-xml-http-request"),
        ("HTML5 Page", "html-5-page"),
        ("Don't stop, it's fine", "dont-stop-its-fine"),
        ("Rock & Roll", "rock-and-roll"),
        ("Größe", "groesse"),
        ("Gro\u{308}\u{df}e", "groesse"),
        ("Щука", "schuka"),
        ("подъезд", "podyezd"),
        ("日本", ""),
        ("---", ""),
        ("", ""),
        ("1\u{fe0f}\u{20e3} first", "1-first"),
        ("I \u{2665} it", "i-love-it"),
        ("a\u{200b}b", "a-b"),
    ] {
        assert_eq!(slug(name), value, "{name:?}");
    }
}

#[test]
fn names_are_the_same_without_regard_to_case_and_compatible_forms_only() {
    for (a, b, same) in [
        ("Draft", "dRAFT", true),
        ("Draft", "Drafts", false),
        ("Resume", "Résumé", false),
        ("Résumé", "RE\u{301}SUME\u{301}", true),
        ("Level 2", "Level \u{ff12}", true),
        ("Zero\u{200d}width", "zerowidth", true),
        ("A-B", "A B", false),
        ("한국", "\u{1112}\u{1161}\u{11ab}\u{1100}\u{116e}\u{11a8}", true),
    ] {
        assert_eq!(same_name(a, b), same, "{a:?} {b:?}");
        assert_eq!(same_name(b, a), same, "{b:?} {a:?}");
    }
}

/// Every pair of a vector file agrees: `CC_TEXT_VECTORS` names a file with
/// one JSON array per line, `[name, value]` or `[name, name, same]`, as the
/// JavaScript libraries decided them.
#[test]
#[ignore = "needs the vectors of the JavaScript libraries (CC_TEXT_VECTORS)"]
fn every_vector_of_the_javascript_libraries_agrees() {
    let path = std::env::var("CC_TEXT_VECTORS").expect("CC_TEXT_VECTORS names the vector file");
    let (mut checked, mut wrong) = (0, Vec::new());
    for line in std::fs::read_to_string(path).expect("the vectors are readable").lines() {
        let vector: Vec<serde_json::Value> = serde_json::from_str(line).expect("a vector is a JSON array");
        let text = |at: usize| vector[at].as_str().expect("a name is a string");
        let agrees = match vector.len() {
            2 => slug(text(0)) == text(1),
            _ => same_name(text(0), text(1)) == vector[2].as_bool().expect("a comparison is a boolean"),
        };
        checked += 1;
        if !agrees {
            wrong.push(line.escape_unicode().to_string().chars().take(200).collect::<String>());
        }
    }
    println!("{checked} vectors, {} disagree", wrong.len());
    for line in wrong.iter().take(12) {
        println!("{line}");
    }
    assert!(checked > 0 && wrong.is_empty());
}
