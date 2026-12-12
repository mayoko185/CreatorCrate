//! The bounded decoding against `serde_json::Value`, which it replaces in
//! production and which these tests keep as its oracle: the same text is
//! accepted with the same error, and a context's canonical text is exactly
//! what the parsed value writes.

use serde_json::Value;

use super::*;
use crate::allocations::measure;

fn never() -> bool {
    false
}

fn parsed(text: &[u8]) -> Result<Value, String> {
    serde_json::from_slice::<Value>(text).map_err(|e| e.to_string())
}

fn checked(text: &[u8]) -> Result<(), String> {
    match validate(text, &never) {
        Ok(()) => Ok(()),
        Err(Invalid::Syntax(e)) => Err(e.to_string()),
        Err(other) => panic!("{other:?}"),
    }
}

/// Text a parse accepts or refuses, including every kind of error inside
/// members a decoder never reads.
fn corpus() -> Vec<Vec<u8>> {
    let mut texts: Vec<Vec<u8>> = [
        "{}",
        "[]",
        " {\"a\" : [ 1 , 2 ] } ",
        "{\"a\":1,\"a\":\"two\"}",
        "{\"\\u0061\":1,\"a\":2}",
        "{\"a\":\"\\ud83d\\ude00\\n\\/\"}",
        "{\"n\":[1e15,1E2,-0,0.1,1.0,123456789012345678901234567890,-12,1e-7,2.5e+3,-9223372036854775808]}",
        "{\"t\":true,\"f\":false,\"z\":null}",
        "{",
        "[1,]",
        "{\"a\":1,}",
        "{\"a\" 1}",
        "{\"ignored\":\"\\ud800\",\"a\":1}",
        "{\"ignored\":\"\\x\",\"a\":1}",
        "{\"ignored\":1e400,\"a\":1}",
        "{\"ignored\":-1e400}",
        "{\"ignored\":01}",
        "{\"ignored\":-}",
        "{\"ignored\":tru}",
        "[1] x",
        "",
        "  ",
        "{\"a\":1}{",
        "{\"k\\u0000\":\"\\u0000\"}",
    ]
    .iter()
    .map(|text| text.as_bytes().to_vec())
    .collect();
    texts.push(b"{\"ignored\":\"a\x01b\"}".to_vec());
    texts.push(b"{\"ignored\":\"\xff\"}".to_vec());
    texts.push(b"{\"\xc3\x28\":1}".to_vec());
    texts.push(format!("{}0{}", "[".repeat(128), "]".repeat(128)).into_bytes());
    texts.push(format!("{}0{}", "[".repeat(127), "]".repeat(127)).into_bytes());
    texts.push(format!("{}1{}", r#"{"a":"#.repeat(130), "}".repeat(130)).into_bytes());
    texts
}

/// The syntax pass accepts exactly what a parse accepts and reports the
/// same error at the same position.
#[test]
fn the_syntax_pass_accepts_and_refuses_exactly_as_a_parse() {
    for text in corpus() {
        assert_eq!(
            checked(&text),
            parsed(&text).map(drop),
            "{:?}",
            String::from_utf8_lossy(&text)
        );
    }
}

/// The canonical text of every accepted object is what its parsed value
/// writes: keys ordered, the last of equal keys (escaped spellings
/// included), leaves as the value writes them, no whitespace.
#[test]
fn a_context_is_written_as_its_parsed_value_writes_it() {
    let mut objects: Vec<String> = corpus()
        .into_iter()
        .filter(|text| matches!(parsed(text), Ok(Value::Object(_))))
        .map(|text| String::from_utf8(text).unwrap())
        .collect();
    objects.extend([
        r#"{"b":{"y":[{"q":1,"p":2}],"x":{}},"a":[[],{}],"b":{"z":0}}"#.to_owned(),
        r#"{"é":1,"e":2,"\u00e9":3,"Z":4,"a":5,"":6}"#.to_owned(),
        format!("{{{}}}", (0..300).map(|n| format!(r#""k{}":{n}"#, n % 7)).collect::<Vec<_>>().join(" , ")),
        format!(r#"{{"s":"{}"}}"#, r"\u0041\t\u2028\\".repeat(50)),
    ]);
    for object in &objects {
        let expected = parsed(object.as_bytes()).unwrap().to_string();
        let node = Node::root(object.as_bytes());
        let text = canonical(node, usize::MAX, &never).unwrap();
        assert_eq!(&*text, expected, "{object}");
        // Exactly at the limit, and one byte over it.
        assert_eq!(&*canonical(node, expected.len(), &never).unwrap(), expected);
        assert_eq!(canonical(node, expected.len() - 1, &never), Err(Halt::Exceeds), "{object}");
    }
}

/// Members are located by their decoded keys, the last of equal keys
/// counting, and a pruned value holds only the members named, as the whole
/// value holds them.
#[test]
fn members_are_located_and_pruned_as_a_parsed_value_holds_them() {
    let text = br#" {"a":{"x":1,"y":2}, "\u0061":{"x":"three","x":3,"w":[1]}, "b":[1,{"c":2}], "c":{"d":1}, "e":"s"} "#;
    let root = Node::root(text);
    let [a, b, missing] = root.fields(["a", "b", "nothing"]);
    assert_eq!(a.unwrap().raw(), br#"{"x":"three","x":3,"w":[1]}"#);
    assert_eq!(b.unwrap().elements().count(), 2);
    assert!(missing.is_none());
    const SHAPE: Shape = Shape::Object(&[
        ("a", Shape::Object(&[("x", Shape::Leaf), ("absent", Shape::Leaf)])),
        ("b", Shape::Leaf),
        ("c", Shape::Leaf),
        ("e", Shape::Object(&[("x", Shape::Leaf)])),
    ]);
    let pruned = root.pruned(&SHAPE);
    assert_eq!(pruned, serde_json::json!({ "a": { "x": 3 }, "b": [], "c": {}, "e": "s" }));
    let whole = parsed(text).unwrap();
    // What validation reads of either is the same.
    for path in ["/a/x", "/e", "/a/absent"] {
        assert_eq!(pruned.pointer(path), whole.pointer(path), "{path}");
    }
    assert_eq!(pruned["b"].as_array().map(Vec::is_empty), Some(true));
    assert!(whole["b"].as_str().is_none() && pruned["b"].as_str().is_none());
    // A leaf of any other value is that value; nothing of a non-object.
    assert!(Node::root(b"[1]").fields(["a"])[0].is_none());
    assert_eq!(Node::root(br#""\u00e9""#).string().as_deref(), Some("é"));
    assert_eq!(Node::root(b"18446744073709551615").value().as_u64(), Some(u64::MAX));
}

/// A stop is observed within a long scan, by the syntax pass and by the
/// canonical writer.
#[test]
fn a_stop_ends_a_long_scan() {
    let array = format!("[{}]", vec!["0"; 20_000].join(","));
    assert!(matches!(validate(array.as_bytes(), &|| true), Err(Invalid::Stopped)));
    let object = format!("{{{}}}", (0..20_000).map(|n| format!(r#""{n}":0"#)).collect::<Vec<_>>().join(","));
    assert_eq!(canonical(Node::root(object.as_bytes()), usize::MAX, &|| true), Err(Halt::Stopped));
}

/// Neither pass keeps anything of the text once it returns, and a context
/// made of duplicates of one key is written without decoding the values it
/// supersedes: what it holds while it writes is its 8-byte entries.
#[test]
fn decoding_keeps_nothing_and_superseded_members_are_not_decoded() {
    let text = format!(
        r#"{{"x":[{}],"s":"{}"}}"#,
        vec![r#"{"a":"\u0041"}"#; 2_000].join(","),
        "y".repeat(100_000)
    );
    let ((), peak, kept) = measure(|| validate(text.as_bytes(), &never).unwrap());
    assert_eq!(kept, 0);
    assert!(peak < 64, "the syntax pass held {peak} bytes");
    let duplicates = format!(
        "{{{}}}",
        (0..10_000).map(|_| format!(r#""k":"{}""#, r"\u0041".repeat(100))).collect::<Vec<_>>().join(",")
    );
    let (text, peak, _) = measure(|| canonical(Node::root(duplicates.as_bytes()), 1 << 10, &never).unwrap());
    assert_eq!(&*text, format!(r#"{{"k":"{}"}}"#, "A".repeat(100)));
    // One 8-byte entry per member, the one surviving value and the text.
    assert!(peak <= 10_000 * 8 + 4_096, "building held {peak} bytes");
}
