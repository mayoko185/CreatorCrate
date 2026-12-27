use super::*;

/// What the application's own rule (`isValidWebUrl`) said of each text:
/// `yes` or `no`, then its bytes in hexadecimal.
const CORPUS: &str = include_str!("corpus.txt");

#[test]
fn a_link_is_valid_exactly_as_the_application_decided_it() {
    let mut differing = Vec::new();
    for line in CORPUS.lines() {
        let (expected, spelled) = line.split_once(' ').unwrap();
        let bytes = (0..spelled.len()).step_by(2).map(|at| u8::from_str_radix(&spelled[at..at + 2], 16).unwrap()).collect();
        let text = String::from_utf8(bytes).unwrap();
        if valid(&text) != (expected == "yes") {
            differing.push(format!("{text:?} should be {expected}"));
        }
    }
    assert!(differing.is_empty(), "{differing:#?}");
}

#[test]
fn an_empty_text_is_no_link() {
    assert!(!valid("") && !valid("   "));
}
