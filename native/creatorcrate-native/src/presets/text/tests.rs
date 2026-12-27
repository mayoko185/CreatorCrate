use super::*;

fn sorted(text: &str) -> String {
    let mut out = String::new();
    write_sorted(accepts(text).expect("accepted"), &mut out).unwrap();
    out
}

fn numeral(value: f64) -> String {
    let mut out = String::new();
    write_number(value, &mut out).unwrap();
    out
}

#[test]
fn the_grammar_is_json_alone() {
    for text in [
        "null", " true ", "false", "0", "-0", "-1.5e+3", "1E9", "1e999", "\"\"", "[]", "{}", "[1, {\"a\" : [ ] }]", r#""\ud800""#,
        r#""\"\\\/\b\f\n\r\t\u00Ff""#, "{\"a\":1,\"a\":2}", "\"\u{2028}\u{7f}\"",
    ] {
        assert!(accepts(text).is_some(), "{text}");
    }
    for text in [
        "", " ", "nul", "+1", "01", "1.", ".5", "1e", "-", "\"", "\"\n\"", r#""\x""#, r#""\u12g4""#, "[1,]", "[,]", "{\"a\"}", "{\"a\":1,}",
        "{a:1}", "[1 2]", "1 2", "NaN", "'a'", "\u{feff}1", "[", "{\"a\":",
    ] {
        assert!(accepts(text).is_none(), "{text:?}");
    }
    let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    assert!(accepts(&nested(DEPTH)).is_some());
    assert!(accepts(&nested(DEPTH + 1)).is_none());
    assert!(accepts(&nested(100_000)).is_none(), "refused without exhausting the stack");
}

/// As V8 writes them.
#[test]
fn numbers_are_written_as_ecmascript_writes_them() {
    for (value, expected) in [
        (0.0, "0"),
        (-0.0, "0"),
        (90.0, "90"),
        (-1.0, "-1"),
        (0.02, "0.02"),
        (0.1 + 0.2, "0.30000000000000004"),
        (1.777778, "1.777778"),
        (100.0, "100"),
        (1e20, "100000000000000000000"),
        (123_456_789_012_345_680_000.0, "123456789012345680000"),
        (1e21, "1e+21"),
        (1.5e21, "1.5e+21"),
        (1e-6, "0.000001"),
        (1.5e-6, "0.0000015"),
        (1e-7, "1e-7"),
        (-1.25e-9, "-1.25e-9"),
        (5e-324, "5e-324"),
        (f64::MAX, "1.7976931348623157e+308"),
        (9_007_199_254_740_991.0, "9007199254740991"),
        (4.35, "4.35"),
        (0.07, "0.07"),
        (22_935_929_738_152.062_5, "22935929738152.062"),
        (178_993_172_530_952.625, "178993172530952.62"),
        (1e22, "1e+22"),
        (0.001, "0.001"),
        (1_000_000.5, "1000000.5"),
        (f64::INFINITY, "null"),
    ] {
        assert_eq!(numeral(value), expected);
    }
    assert_eq!(number(accepts("1e999").unwrap()), Some(f64::INFINITY));
    assert_eq!(number(accepts("\"1\"").unwrap()), None);
}

#[test]
fn a_value_is_written_compact_sorted_and_escaped_as_the_application_writes_it() {
    assert_eq!(sorted(" { \"b\" : [ 1.0 , 2e0 ] , \"a\" : { \"z\":null, \"y\" : true } } "), r#"{"a":{"y":true,"z":null},"b":[1,2]}"#);
    assert_eq!(sorted(r#"{"a":1,"b":2,"a":3}"#), r#"{"a":3,"b":2}"#);
    assert_eq!(sorted(r#""\u0041\u00e9\/\u0007\u000a\u001F\u2028\"\\""#), "\"Aé/\\u0007\\n\\u001f\u{2028}\\\"\\\\\"");
    // Names are ordered by code unit: U+FF5E sorts after a surrogate pair.
    assert_eq!(sorted("{\"\u{ff5e}\":1,\"\u{1f600}\":2,\"a\":3}"), "{\"a\":3,\"\u{1f600}\":2,\"\u{ff5e}\":1}");
    // A pair of escapes is its character; an unpaired surrogate stays one.
    assert_eq!(sorted(r#""\uD83D\ude00\uD800x\udc00""#), "\"\u{1f600}\\ud800x\\udc00\"");
}

#[test]
fn a_canonical_text_is_exactly_what_is_written() {
    for text in [r#"{"a":[1,"x",{"b":null}],"c":1e+21}"#, r#""\ud800""#, "[]", "{\"\u{1f600}\":1,\"\u{ff5e}\":2}", r#"{"A":0,"a":0.000001}"#] {
        assert!(canonical(text).is_some(), "{text}");
        assert_eq!(sorted(text), text);
    }
    for text in [
        r#"{"b":1,"a":2}"#, r#"{"a":1,"a":2}"#, "[1, 2]", " 1", "1.0", "1e21", "-0", r#""\u0041""#, r#""\/""#, r#""\uD800""#,
        r#""\ud83d\ude00""#, r#"[{"b":1,"a":2}]"#, "1e999", "0.0000001",
    ] {
        assert!(canonical(text).is_none(), "{text}");
        assert_ne!(sorted(text), text);
    }
}

#[test]
fn a_string_is_read_by_its_code_units() {
    let text = Text::of(accepts(r#""a\u00e9\ud800""#).unwrap()).unwrap();
    assert_eq!(text.units().collect::<Vec<_>>(), [0x61, 0xe9, 0xd800]);
    assert_eq!(text.decoded(), "aé\u{fffd}");
    assert!(!text.is("aé\u{fffd}"));
    let text = Text::of(accepts(r#""\u0070ng""#).unwrap()).unwrap();
    assert!(text.is("png"));
    assert_eq!(text.among(&["jpg", "png"]), Some("png"));
    assert!(Text::of(accepts("1").unwrap()).is_none());
    let node = accepts(r#"[{"a":{"\u0062":1}},{"c":[{"d":0}]}]"#).unwrap();
    assert!(["a", "b", "c", "d"].iter().all(|name| any_member(node, &|key| key.is(name))));
    assert!(!any_member(node, &|key| key.is("e")));
}
