//! The direct decoding of Archive specifications ([`CreateRequest::decode`],
//! [`StagingRequest::decode`]) against the parser it replaced, which parsed
//! the whole text into a `serde_json::Value` and validated the tree. That
//! parser is kept here only as a test oracle ([`oracle`]): every
//! specification below must give the same typed request, or the same
//! reported failure, from both. The case-folded member index is compared
//! with the map of folded names it replaced, and decoding's measured
//! allocations with the claim its job is selected with.

use super::*;
use crate::allocations::{measure, measure_charged};
use crate::specification::{allocation, archive_claim};

/// The replaced parser, unchanged but for the shared validation it calls.
mod oracle {
    use std::collections::HashMap;

    use super::*;

    pub(super) fn check_entries(entries: &[ArchiveEntry], container: Container) -> Result<(), String> {
        let mut names = HashMap::new();
        for entry in entries {
            workspace::relative_path(&entry.input).map_err(|e| format!("input: {e}"))?;
            check_member_name(&entry.name, container)?;
            if let Some(other) = names.insert(entry.name.to_lowercase(), &entry.name) {
                return Err(format!("entry names {other:?} and {:?} collide ignoring case", entry.name));
            }
        }
        for entry in entries {
            let folded = entry.name.to_lowercase();
            for (end, _) in folded.match_indices('/') {
                if let Some(file) = names.get(&folded[..end]) {
                    return Err(format!(
                        "entry name {file:?} is also a directory of {:?}, ignoring case",
                        entry.name
                    ));
                }
            }
        }
        Ok(())
    }

    fn parse_plan(plan: &Value) -> Result<ArchivePlan, String> {
        let text = |name: &str| {
            plan.get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("requires a string {name:?}"))
        };
        let container = Container::parse(text("format")?)?;
        let quality = || {
            plan.get("quality")
                .and_then(Value::as_u64)
                .filter(|quality| (1..=100).contains(quality))
                .map(|quality| quality as u8)
                .ok_or("requires an integer \"quality\" from 1 to 100")
        };
        let lossless = plan.get("lossless");
        let member = match text("image_format")? {
            "jpeg" if lossless.is_none() => MemberFormat::Jpeg { quality: quality()? },
            "webp" => MemberFormat::Webp {
                quality: quality()?,
                lossless: lossless
                    .and_then(Value::as_bool)
                    .ok_or("a WebP plan requires a boolean \"lossless\"")?,
            },
            "png" if plan.get("quality").is_none() && lossless.is_none() => MemberFormat::Png,
            "jpeg" | "png" => return Err("has settings its image format does not take".to_owned()),
            other => return Err(format!("unsupported image format {other:?}")),
        };
        let path = text("path")?;
        workspace::relative_path(path).map_err(|e| format!("destination: {e}"))?;
        if path.rsplit_once('.').map(|(_, extension)| extension) != Some(container.extension()) {
            return Err(format!("destination {path:?} does not end in .{}", container.extension()));
        }
        let Some(Value::Array(entries)) = plan.get("entries") else {
            return Err("requires an \"entries\" array".to_owned());
        };
        if entries.is_empty() {
            return Err("an archive needs at least one entry".to_owned());
        }
        let entries = entries
            .iter()
            .map(|entry| {
                let field = |name| entry.get(name).and_then(Value::as_str).map(str::to_owned);
                match (field("source"), field("name")) {
                    (Some(input), Some(name)) => Ok(ArchiveEntry { input, name }),
                    _ => Err("each entry requires a string \"source\" and \"name\"".to_owned()),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        check_entries(&entries, container)?;
        for entry in &entries {
            source_extension(&entry.input)?;
        }
        Ok(ArchivePlan { container, member, path: path.to_owned(), entries, derived: None })
    }

    pub(super) fn staging(value: &Value, grant: &str) -> Result<StagingRequest, String> {
        let project = Project::parse(value.get("scope"))?;
        if project.grant() != grant {
            return Err(format!(
                "the specification is for project {}, not the job's project {grant:?}",
                project.id
            ));
        }
        if project.archived {
            return Err("archived projects cannot be processed".to_owned());
        }
        let archives = value
            .get("archives")
            .and_then(Value::as_array)
            .ok_or("the specification requires an \"archives\" array")?;
        let mut plans = Vec::with_capacity(archives.len());
        let mut destinations = HashMap::new();
        for (index, archive) in archives.iter().enumerate() {
            let plan = parse_plan(archive).map_err(|e| format!("archives[{index}]: {e}"))?;
            if let Some(other) = destinations.insert(plan.path.clone(), index) {
                return Err(format!("archives[{index}]: destination {:?} duplicates archives[{other}]", plan.path));
            }
            plans.push(plan);
        }
        Ok(StagingRequest { project, plans })
    }

    pub(super) fn json(bytes: &[u8]) -> Result<Value, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("the specification is not JSON: {e}"))
    }

    pub(super) fn create(bytes: &[u8], grant: &str) -> Result<CreateRequest, String> {
        let value = json(bytes)?;
        let staging = staging(&value, grant)?;
        let registration =
            generated::Context::parse(value.get("registration"), generated::MAX_OPERATION_CONTEXT_BYTES)
                .map_err(|e| format!("\"registration\" {e}"))?;
        let archives = value.get("archives").and_then(Value::as_array);
        let publications = archives
            .into_iter()
            .flatten()
            .zip(&staging.plans)
            .enumerate()
            .map(|(index, (archive, plan))| {
                let publication = generated::Publication::parse(archive, &plan.path)
                    .map_err(|e| format!("archives[{index}]: {e}"))?;
                match &publication.authorization {
                    generated::Authorization::Archive(_) => Ok(publication),
                    generated::Authorization::Watermark(_) => {
                        Err(format!("archives[{index}]: \"authorization\" is not an Archive's"))
                    }
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CreateRequest { staging, registration, publications })
    }
}

/// A failure as the job reports it: its first 512 bytes.
fn reported<T>(result: Result<T, String>) -> Result<T, String> {
    result.map_err(|mut error| {
        let mut end = error.len().min(512);
        while !error.is_char_boundary(end) {
            end -= 1;
        }
        error.truncate(end);
        error
    })
}

/// Decodes `text` both ways, as a creation and as a staging request, and
/// requires the same result from each.
fn same(text: &str) -> Result<CreateRequest, String> {
    let bytes = text.as_bytes();
    let decoded = reported(CreateRequest::parse(bytes, "7"));
    assert_eq!(decoded, reported(oracle::create(bytes, "7")), "{}", &text[..text.len().min(600)]);
    let staging = reported(StagingRequest::parse(bytes, "7"));
    let expected = reported(oracle::json(bytes).and_then(|value| oracle::staging(&value, "7")));
    assert_eq!(staging, expected, "{}", &text[..text.len().min(600)]);
    decoded
}

/// `text` with the first occurrence of `from` replaced by `to`, which must
/// occur.
fn edited(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "{from:?} is not in {text}");
    text.replacen(from, to, 1)
}

fn base() -> String {
    String::from_utf8(create_specification(two_plans())).unwrap()
}

/// Duplicate and escaped keys, superseded values of any type, unknown
/// members, explicit nulls, malformed text inside members nobody reads, and
/// failures in every validated part decode exactly as the parsed tree
/// validated them, the first failure in the tree's order included.
#[test]
fn specifications_decode_as_their_parsed_tree_validated_them() {
    let base = base();
    assert!(same(&base).is_ok());
    let cases: Vec<String> = vec![
        // Members superseded by later ones of the same key, of any type.
        edited(&base, r#"{"archives":["#, r#"{"archives":"superseded","archives":["#),
        edited(&base, r#"{"archives":["#, r#"{"archives":[1,2],"archives":["#),
        edited(&base, r#""format":"cbz""#, r#""format":7,"format":"cbz""#),
        edited(&base, r#""format":"cbz""#, r#""format":"cbz","format":7"#),
        edited(&base, r#""quality":80"#, r#""quality":"high","quality":80"#),
        edited(&base, r#"{"name":"pages/b.jpg""#, r#"{"name":5,"name":"pages/b.jpg","extra":[1,{"x":null}]"#),
        edited(&base, r#"{"name":"pages/b.jpg""#, r#"{"name":"pages/b.jpg","name":"pages/B.JPG""#),
        // Escaped keys, which are the same keys.
        edited(&base, r#"{"archives":"#, r#"{"archives":"#),
        edited(&base, r#""format":"cbz""#, r#""format":"cbz""#),
        format!("{},\"sc\\u006fpe\":{{\"project_id\":8,\"directory\":\"8-p\",\"archived\":false}}}}", &base[..base.len() - 1]),
        // Unknown members, nested values and whitespace.
        edited(&base, "{", r#"{ "unknown" : { "a" : [ [ [ { "b" : null } ] ] , 1e300 ] } , "#),
        edited(&base, r#""path":"out/set_jpg_q80.cbz""#, r#""path" :	"out/set_jpg_q80.cbz" , "unknown":"é""#),
        // Malformed text inside members nobody reads.
        edited(&base, "{", r#"{"unknown":"\ud800","#),
        edited(&base, "{", r#"{"unknown":1e400,"#),
        edited(&base, "{", r#"{"unknown":[1,],"#),
        format!("{base} x"),
        base[..base.len() - 1].to_owned(),
        // Absent versus explicit null.
        edited(&base, r#""quality":80"#, r#""quality":null"#),
        edited(&base, r#""lossless":false"#, r#""lossless":null"#),
        edited(&base, r#""image_format":"jpeg","#, r#""image_format":"png","lossless":null,"#),
        edited(&base, r#""artifact":null"#, r#""artifact":null,"comic":null"#),
        // Failures of every validated part.
        edited(&base, r#""archived":false"#, r#""archived":true"#),
        edited(&base, r#""project_id":7"#, r#""project_id":7.0"#),
        edited(&base, r#""project_id":7"#, r#""project_id":-7"#),
        edited(&base, r#""directory":"7-p""#, r#""directory":"a/b""#),
        edited(&base, r#""scope":{"#, r#""scope":[{"#).replacen(r#""directory":"7-p"}"#, r#""directory":"7-p"}]"#, 1),
        edited(&base, r#""format":"cbz""#, r#""format":"rar""#),
        edited(&base, r#""image_format":"jpeg""#, r#""image_format":"gif""#),
        edited(&base, r#""path":"out/set_jpg_q80.cbz""#, r#""path":"out/set_jpg_q80.zip""#),
        edited(&base, r#""path":"out/set_jpg_q80.cbz""#, r#""path":"../x.cbz""#),
        edited(&base, r#""path":"out/set_jpg_q80.cbz""#, r#""path":"set_webp_q90.7z""#),
        edited(&base, r#""source":"c.gif""#, r#""source":"c.txt""#),
        edited(&base, r#""name":"c.webp""#, r#""name":"PAGES/B.WEBP""#),
        edited(&base, r#""name":"c.webp""#, r#""name":"pages/b.webp/x""#),
        edited(&base, r#""name":"c.webp""#, r#""name":"PAGES""#),
        edited(&base, r#""name":"c.webp""#, r#""name":"a\\b""#),
        edited(&base, r#""entries":[{"#, r#""entries":[5,{"#),
        edited(&base, r#""entries":[{"#, r#""entries":[],"x":[{"#),
        // A later plan's staging failure precedes an earlier publication's.
        edited(&edited(&base, r#""registration":{"relativePath":"out/set_jpg_q80.cbz"}"#, r#""registration":5"#), r#""format":"7z""#, r#""format":"rar""#),
        edited(&base, r#""registration":{"relativePath":"out/set_jpg_q80.cbz"}"#, r#""registration":[]"#),
        edited(&base, r#""registration":{"operation":"archives","version":2}"#, r#""registration":null"#),
        edited(&base, r#""authorization":{"archive":{"#, r#""authorization":{"watermark":{},"archive":{"#),
        edited(&base, r#""authorization":{"archive":{"#, r#""authorization":{"archive":{"x":[1],"#),
        edited(&base, r#""artifact":null"#, r#""artifact":{"id":1,"sha256":"00","output_provenance":null}"#),
        edited(&base, r#""comic":null"#, r#""comic":[1]"#),
        // Not an object, and nothing at all.
        "[1]".to_owned(),
        "\"x\"".to_owned(),
        String::new(),
    ];
    for case in &cases {
        let _ = same(case);
    }
}

/// An operation context and an output context are kept as the canonical text
/// of their parsed values, whatever whitespace, order, duplicates or escapes
/// their text has, and their limits apply to that text.
#[test]
fn contexts_are_kept_as_canonical_text_within_their_limits() {
    let base = base();
    let operation = r#""registration":{"operation":"archives","version":2}"#;
    let context = r#" "registration" : { "version" : 1 , "operation":"archives", "version" : 2 , "n":[1e15,-0,1E2,0.5], "s":"é\n\/" , "o":{"b":1,"a":{}} }"#;
    let request = same(&edited(&base, operation, context)).unwrap();
    let parsed: Value = serde_json::from_str(&format!("{{{context}}}")).unwrap();
    assert_eq!(request.registration.as_str(), parsed["registration"].to_string());
    // Exactly at each limit, whatever the text's own size, and one byte over;
    // an output's limit holds its context and its authorization together.
    let comic_authorization = json!({ "archive": { "kind": "cbz", "artifact": null, "comic": null } }).to_string().len();
    for (limit, from) in [
        (generated::MAX_OPERATION_CONTEXT_BYTES, operation.to_owned()),
        (MAX_OUTPUT_CONTEXT_BYTES - comic_authorization, r#""registration":{"relativePath":"out/set_jpg_q80.cbz"}"#.to_owned()),
    ] {
        for over in [0, 1] {
            // `{"k":"<fill>"}` is 8 bytes besides the fill.
            let fill = "x".repeat(limit - 8 + over);
            let duplicates = vec![format!(r#""k" : "{}""#, "y".repeat(500)); 40].join(" , ");
            let to = format!(r#""registration" : {{ {duplicates} , "k":"{fill}" }}"#);
            let result = same(&edited(&base, &from, &to));
            if over == 0 && limit == generated::MAX_OPERATION_CONTEXT_BYTES {
                assert_eq!(result.unwrap().registration.as_str().len(), limit);
            } else if over == 0 {
                assert!(result.is_ok());
            } else {
                assert!(result.unwrap_err().contains("exceed"));
            }
        }
    }
    // The authorization counts as its canonical text, escapes included: a
    // kind of one control character is written `"\u0001"`, 3 bytes more
    // than `"cbz"`.
    let kind = json!({ "archive": { "kind": "\u{1}", "artifact": null, "comic": null } }).to_string().len();
    assert_eq!(kind, comic_authorization + 3);
    let from = r#""registration":{"relativePath":"out/set_jpg_q80.cbz"}"#;
    for over in [0, 1] {
        let fill = "x".repeat(MAX_OUTPUT_CONTEXT_BYTES - kind - 8 + over);
        let text = edited(&base, from, &format!(r#""registration":{{"k":"{fill}"}}"#));
        let result = same(&edited(&text, r#""kind":"cbz""#, r#""kind":"\u0001""#));
        assert_eq!(result.is_ok(), over == 0, "{over}");
    }
}

/// An Archive create specification of `size` bytes or fewer whose one plan's
/// authorization is `authorization` with `{FILL}` replaced by as many bytes
/// of `fill` as fit.
fn authorization_leaf(size: usize, authorization: &str, fill: &str) -> Vec<u8> {
    let plan = plan("k.zip", "zip", r#"{"source":"s.png","name":"a"}"#, "{}");
    let at = plan.find(r#""authorization":"#).unwrap();
    let text = format!(r#"{HEAD}{}"authorization":{authorization}}}]}}"#, &plan[..at]);
    let room = size - (text.len() - "{FILL}".len()) - 16;
    let filled_leaf = fill.repeat(room / fill.len());
    filled(text.replacen("{FILL}", &filled_leaf, 1), size)
}

/// Malformed specifications of `size` bytes whose authorization has one leaf
/// almost as large as the specification: plain and escaped, in an Archive
/// authorization's kind (the E2D-C1-A-R1 counterexample) and recorded
/// provenance and in a Watermark authorization. Each is refused once its
/// canonical size is counted.
fn authorization_shapes(size: usize) -> Vec<(&'static str, Vec<u8>)> {
    let sha = "ab".repeat(32);
    let artifact = format!(r#"{{"archive":{{"kind":"zip","artifact":{{"id":1,"sha256":"{sha}","output_provenance":"{{FILL}}"}}}}}}"#);
    let watermark = r#"{"watermark":{"watermark":{"id":3,"storage_key":"{FILL}"},"mode":"custom","variant":null,"source":{"id":5,"path":"a.png"},"category":null,"nested_path":"","destination":null}}"#;
    let destination = format!(
        r#"{{"watermark":{{"watermark":{{"id":3,"storage_key":"k"}},"mode":"custom","variant":null,"source":{{"id":5,"path":"a.png"}},"category":null,"nested_path":"","destination":{{"id":9,"generated_source_asset_id":5,"generated_source_relative_path":"a.png","generated_mode":"custom","generated_variant":null,"generated_output_sha256":"{sha}","generated_watermark_id":3,"generated_output_provenance":"{{FILL}}"}}}}}}"#
    );
    vec![
        ("authorization kind (counterexample)", authorization_leaf(size, r#"{"archive":{"kind":"{FILL}","artifact":null}}"#, "k")),
        ("escaped authorization kind", authorization_leaf(size, r#"{"archive":{"kind":"{FILL}","artifact":null}}"#, r"\n")),
        ("authorization output_provenance", authorization_leaf(size, &artifact, "p")),
        ("escaped authorization output_provenance", authorization_leaf(size, &artifact, r"é")),
        ("watermark authorization storage_key", authorization_leaf(size, watermark, "w")),
        ("watermark authorization output provenance", authorization_leaf(size, &destination, r"\t")),
    ]
}

/// A Watermark output's publication, parsed from its specification's tree
/// (`crate::watermark::production`), holds at most 3 copies of a leaf while
/// its authorization's canonical size is counted, whatever the leaf's size:
/// the typed string, and the canonical tree's (a nested object's leaf is
/// copied into it and then into its parent's), never its canonical text.
#[test]
fn a_watermark_publication_counts_its_authorization_without_writing_it() {
    let sha = "ab".repeat(32);
    let leaf = 1 << 20;
    for (name, value) in [
        (
            "storage_key",
            json!({ "registration": {}, "authorization": { "watermark": {
                "watermark": { "id": 3, "storage_key": "w".repeat(leaf) }, "mode": "custom", "variant": null,
                "source": { "id": 5, "path": "a.png" }, "category": null, "nested_path": "", "destination": null,
            }}}),
        ),
        (
            "generated_output_provenance",
            json!({ "registration": {}, "authorization": { "watermark": {
                "watermark": { "id": 3, "storage_key": "k" }, "mode": "custom", "variant": null,
                "source": { "id": 5, "path": "a.png" }, "category": null, "nested_path": "",
                "destination": {
                    "id": 9, "generated_source_asset_id": 5, "generated_source_relative_path": "a.png",
                    "generated_mode": "custom", "generated_variant": null, "generated_output_sha256": sha,
                    "generated_watermark_id": 3, "generated_output_provenance": "\u{1}".repeat(leaf),
                },
            }}}),
        ),
    ] {
        let (parsed, charged) = measure_charged(|| generated::Publication::parse(&value, "wm/a.png"));
        assert!(parsed.unwrap_err().contains("together exceed"), "{name}");
        let bound = 3 * allocation(leaf as u64) + (64 << 10);
        assert!(charged <= bound, "{name}: charged {charged}, bound {bound}");
        eprintln!("watermark publication: {name}: leaf {leaf} bytes, charged peak {charged}, bound {bound}");
    }
}

/// The case-folded member index refuses exactly the names the map of folded
/// names refused, with the same message: equal folded names, and a name
/// that is a folded directory of another, sigma and expanding letters
/// included.
#[test]
fn member_names_are_refused_exactly_as_the_folded_map_refused_them() {
    let names = [
        "a", "A", "a/b", "A/B/c", "b/A", "Straße", "STRASSE", "straße", "ǅ", "ǆ", "Ǆ/x", "İ", "i̇", "i̇/z", "ΑΣ",
        "ας", "ασ", "ΑΣ/x", "ας/y", "x/ΑΣ/y", "x/ας", "x/ασ", "K", "k", "Ω", "ω/Ω",
    ];
    let entries = |chosen: &[&str]| -> Vec<ArchiveEntry> {
        chosen
            .iter()
            .map(|name| ArchiveEntry { input: "s.png".to_owned(), name: (*name).to_owned() })
            .collect()
    };
    let mut compared = 0;
    for first in names {
        for second in names {
            for third in ["c", "A/b", "ΑΣ/q", "x"] {
                let chosen = entries(&[first, second, third]);
                assert_eq!(
                    check_entries(chosen.as_slice(), Container::SevenZip, &|| false).map(drop),
                    oracle::check_entries(&chosen, Container::SevenZip),
                    "{first:?} {second:?} {third:?}"
                );
                compared += 1;
            }
        }
    }
    assert_eq!(compared, names.len() * names.len() * 4);
}

/// Equal hashes never make names equal: an index whose every key hashes
/// alike finds a position only where the comparison holds.
#[test]
fn equal_hashes_alone_never_find_a_position() {
    let items = ["a", "b", "c", "d", "e"];
    let mut index = Positions::with_capacity(items.len()).unwrap();
    for (position, _) in items.iter().enumerate().take(4) {
        assert_eq!(index.find(42, |other| items[other] == items[position]), None);
        index.insert(42, position);
    }
    for (position, item) in items.iter().enumerate() {
        let found = index.find(42, |other| items[other] == *item);
        assert_eq!(found, (position < 4).then_some(position), "{item}");
    }
    assert_eq!(Positions::with_capacity(0).unwrap().find(7, |_| true), None);
}

/// `text` filled with trailing whitespace to exactly `size` bytes.
fn filled(mut text: String, size: usize) -> Vec<u8> {
    assert!(text.len() <= size, "{} > {size}", text.len());
    text.extend(std::iter::repeat_n(' ', size - text.len()));
    text.into_bytes()
}

/// The scope and operation context every shape below has.
const HEAD: &str = r#"{"scope":{"project_id":7,"directory":"7-p","archived":false},"registration":{"operation":"archives","version":2},"archives":["#;

/// A plan of `entries`, with `registration` as its context.
fn plan(path: &str, format: &str, entries: &str, registration: &str) -> String {
    let comic = if format.starts_with("cb") { r#","comic":null"# } else { "" };
    format!(
        r#"{{"format":"{format}","image_format":"png","path":"{path}","entries":[{entries}],"registration":{registration},"authorization":{{"archive":{{"kind":"{format}","artifact":null{comic}}}}}}}"#
    )
}

/// Representative and adversarial Archive specifications of `size` bytes or
/// fewer, valid and not, by name.
fn shapes(size: usize) -> Vec<(&'static str, Vec<u8>)> {
    let mut shapes = Vec::new();
    // Context-dominated: plans of the largest output context of two-character
    // keys that fits beside a non-comic authorization.
    let keys: Vec<String> = (0..2_186)
        .map(|n| {
            let alphabet = b"!#$%&()*+-.0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[]^_`abcdefghijklmnopqrstuvwxyz{|}~";
            let (a, b) = (n / alphabet.len(), n % alphabet.len());
            format!(r#""{}{}":0"#, alphabet[a] as char, alphabet[b] as char)
        })
        .collect();
    let context = format!("{{{}}}", keys.join(","));
    let mut text = HEAD.to_owned();
    let mut plans = 0;
    loop {
        let next = plan(&format!("o/{plans}.zip"), "zip", r#"{"source":"s.png","name":"a"}"#, &context);
        if text.len() + next.len() + 3 > size {
            break;
        }
        if plans > 0 {
            text.push(',');
        }
        text.push_str(&next);
        plans += 1;
    }
    text.push_str("]}");
    shapes.push(("context-dominated", filled(text, size)));
    // Member-dominated: one plan of short unique names.
    let mut entries = String::new();
    let mut members = 0usize;
    while entries.len() + 64 + HEAD.len() + 200 < size {
        if members > 0 {
            entries.push(',');
        }
        entries.push_str(&format!(r#"{{"source":"x.png","name":"{members:x}"}}"#));
        members += 1;
    }
    let text = format!("{HEAD}{}]}}", plan("m.7z", "7z", &entries, "{}"));
    shapes.push(("member-dominated", filled(text, size)));
    // Members of long names in long directories.
    let directory = "d".repeat(200);
    let mut entries = String::new();
    let mut members = 0usize;
    while entries.len() + 3_000 + HEAD.len() + 200 < size {
        if members > 0 {
            entries.push(',');
        }
        entries.push_str(&format!(
            r#"{{"source":"{directory}/{directory}/{members:0200}.png","name":"{}/{members:02000}"}}"#,
            "n".repeat(300)
        ));
        members += 1;
    }
    let text = format!("{HEAD}{}]}}", plan("l.7z", "7z", &entries, "{}"));
    shapes.push(("long names and paths", filled(text, size)));
    // Plan-dominated: as many minimal plans as fit, at most 60,000.
    let mut text = HEAD.to_owned();
    let mut plans = 0;
    while plans < 60_000 {
        let next = plan(&format!("{plans}.7z"), "7z", r#"{"source":"x.png","name":"y"}"#, "{}");
        if text.len() + next.len() + 3 > size {
            break;
        }
        if plans > 0 {
            text.push(',');
        }
        text.push_str(&next);
        plans += 1;
    }
    text.push_str("]}");
    shapes.push(("plan-dominated", filled(text, size)));
    // Contexts of numbers whose canonical text is 4.5 times longer.
    let numbers = format!("{{{}}}", (0..600).map(|n| format!(r#""{n:03x}":1e15"#)).collect::<Vec<_>>().join(","));
    let mut text = HEAD.to_owned();
    let mut plans = 0;
    loop {
        let next = plan(&format!("n/{plans}.zip"), "zip", r#"{"source":"s.png","name":"a"}"#, &numbers);
        if text.len() + next.len() + 3 > size {
            break;
        }
        if plans > 0 {
            text.push(',');
        }
        text.push_str(&next);
        plans += 1;
    }
    text.push_str("]}");
    shapes.push(("number contexts", filled(text, size)));
    // One context of duplicates of one key.
    let mut duplicates = String::from("{");
    while duplicates.len() + 600 + HEAD.len() + 300 < size {
        duplicates.push_str(r#""k":"AB","k":[1,{"x":2}],"#);
    }
    duplicates.push_str(r#""k":0}"#);
    let text = format!("{HEAD}{}]}}", plan("d.zip", "zip", r#"{"source":"s.png","name":"a"}"#, &duplicates));
    shapes.push(("duplicate-heavy context", filled(text, size)));
    // Escaped keys and names that expand when folded or decoded.
    let mut entries = String::new();
    let mut members = 0usize;
    while entries.len() + 128 + HEAD.len() + 200 < size {
        if members > 0 {
            entries.push(',');
        }
        entries.push_str(&format!(r#"{{"source":"x.png","name":"İȺİ{members:x}"}}"#));
        members += 1;
    }
    let text = format!("{HEAD}{}]}}", plan("e.7z", "7z", &entries, r#"{"a":"é"}"#));
    shapes.push(("escaped and expanding", filled(text, size)));
    // Escaped strings decoded through `serde_json`'s growing scratch buffer:
    // one in a member nobody reads, and one in a member decoded and then
    // refused (quoted in part).
    let long = format!(r"\n{}", "a".repeat(size - HEAD.len() - 400));
    let unknown = plan("u.zip", "zip", r#"{"source":"s.png","name":"a"}"#, "{}");
    let text = format!(r#"{{"unknown":"{long}",{}{unknown}]}}"#, &HEAD[1..]);
    shapes.push(("escaped unknown string", filled(text, size)));
    let refused = plan("f.zip", "zip", r#"{"source":"s.png","name":"a"}"#, "{}").replacen(r#""format":"zip""#, &format!(r#""format":"{long}""#), 1);
    let text = format!("{HEAD}{refused}]}}");
    shapes.push(("escaped refused string", filled(text, size)));
    // One member name of as many directories as fit, each looked up.
    let name = format!("{}b", "a/".repeat((size - HEAD.len() - 300) / 2));
    let entry = format!(r#"{{"source":"x.png","name":"{name}"}}"#);
    let text = format!("{HEAD}{}]}}", plan("p.7z", "7z", &entry, "{}"));
    shapes.push(("deep member name", filled(text, size)));
    // Entries of one-character sources and names: the most kept per byte,
    // refused once their sources are validated.
    let mut entries = String::new();
    let mut members = 0usize;
    while entries.len() + 32 + HEAD.len() + 200 < size {
        if members > 0 {
            entries.push(',');
        }
        entries.push_str(&format!(r#"{{"source":"{}","name":"{}"}}"#, (b'a' + (members % 26) as u8) as char, members % 10));
        members += 1;
    }
    let text = format!("{HEAD}{}]}}", plan("t.7z", "7z", &entries, "{}"));
    shapes.push(("one-character entries", filled(text, size)));
    // Malformed: the member-dominated shape cut short.
    let cut = shapes[1].1[..size / 2].to_vec();
    shapes.push(("truncated", cut));
    shapes
}

/// Compact specifications (`"sources"` once, `"owner"`, plans
/// without entries) of about `size` bytes at the extremes of how the text can
/// be spent: the densest selection (one-character paths, so the most sources
/// and derived members per byte) under several plans; the most plans over one
/// source; paths that escape heavily (control characters and quotes in JSON,
/// multi-byte characters); and a selection whose sources and members are all
/// distinct and long. Each decodes into the derived representation within
/// the claim of its size, which is what the job is selected with.
fn compact_shapes(size: usize) -> Vec<(&'static str, Vec<u8>)> {
    let compact = |ids: Vec<i64>, paths: Vec<String>, plans: usize| {
        let formats = [("cbz", "jpeg"), ("7z", "webp"), ("zip", "png"), ("zip", "webp")];
        let plans: Vec<Value> = (0..plans)
            .map(|n| {
                let (format, image) = formats[n % formats.len()];
                let mut plan = json!({ "format": format, "image_format": image, "path": format!("o/{n}.{format}") });
                match image {
                    "webp" => {
                        plan["quality"] = 80.into();
                        plan["lossless"] = false.into();
                    }
                    "jpeg" => plan["quality"] = 80.into(),
                    _ => {}
                }
                plan
            })
            .collect();
        let mut spec: Value = serde_json::from_slice(&create_specification(json!(plans))).unwrap();
        spec["sources"] = json!({ "ids": ids, "paths": paths });
        spec["owner"] = "e".repeat(64).into();
        spec.to_string().into_bytes()
    };
    // Nearly the largest count whose specification is `size` bytes or fewer:
    // each shape grows about linearly with its count, so one rescale from the
    // estimate lands close and shrinking converges.
    let fit = |estimate: usize, make: &dyn Fn(usize) -> Vec<u8>| {
        let measured = make(estimate).len();
        let mut count = (estimate as u128 * size as u128 / measured as u128) as usize;
        loop {
            let bytes = make(count);
            if bytes.len() <= size {
                return bytes;
            }
            let scaled = (count as u128 * size as u128 / bytes.len() as u128) as usize;
            count = scaled.min(count - 1);
        }
    };
    vec![
        (
            "compact densest selection, 4 plans",
            fit(size / 14, &|n| compact((1..=n as i64).collect(), (0..n).map(|n| format!("{n:x}.png")).collect(), 4)),
        ),
        ("compact most plans, one source", fit(size / 110, &|n| compact(vec![1], vec!["a.png".to_owned()], n))),
        (
            "compact escaped paths",
            fit(size / 64, &|n| compact((1..=n as i64).collect(), (0..n).map(|n| format!("é\"€/{n}😀.png")).collect(), 2)),
        ),
        (
            "compact long distinct paths",
            fit(size / 600, &|n| {
                compact(
                    (1..=n as i64).map(|id| id + 9_007_199_254_000_000).collect(),
                    (0..n).map(|n| format!("{}/{}{n}.webp", "d".repeat(200), "e".repeat(200))).collect(),
                    3,
                )
            }),
        ),
    ]
}

/// What decoding a specification allocated, charged by the allocation model,
/// and what the claim its job is selected with holds beside its bytes.
fn within_claim(name: &str, bytes: &[u8]) -> (Result<CreateRequest, String>, u64, u64) {
    let claim = archive_claim(bytes.len());
    let (decoded, charged) = measure_charged(|| CreateRequest::parse(bytes, "7"));
    assert!(
        allocation(bytes.len() as u64) + charged <= claim,
        "{name}: {} bytes delivered, decoding charged {charged}, claim {claim}",
        bytes.len()
    );
    (decoded, charged, claim)
}

/// Every shape decodes within its claim, its buffer included, valid and
/// refused alike, and a valid one keeps within what its validated request
/// measures. Small enough to run with every test.
#[test]
fn decoding_stays_within_the_claim() {
    let mut cases = vec![
        ("two plans", create_specification(two_plans())),
        ("1 x 2000 short names", crate::specification::tests::archive_specification(1, 2_000, 0)),
        ("1 x 2000 long names", crate::specification::tests::archive_specification(1, 2_000, 200)),
        ("100 x 20", crate::specification::tests::archive_specification(100, 20, 10)),
    ];
    cases.extend(shapes(1 << 20));
    cases.extend(compact_shapes(1 << 20));
    let leaves = authorization_shapes(1 << 20);
    for (name, bytes) in &leaves {
        let refused = same(std::str::from_utf8(bytes).unwrap()).unwrap_err();
        assert!(refused.starts_with("archives[0]: \"registration\" and \"authorization\" together exceed"), "{name}: {refused}");
    }
    cases.extend(leaves);
    for (name, bytes) in &cases {
        let (decoded, charged, claim) = within_claim(name, bytes);
        assert!(!name.starts_with("compact") || decoded.is_ok(), "{name}: {:?}", decoded.as_ref().err());
        if let Ok(request) = &decoded {
            let retained = request.retained_bytes();
            assert!(retained + allocation(bytes.len() as u64) <= claim, "{name}");
            let (again, _, kept) = measure(|| CreateRequest::parse(bytes, "7"));
            let own = std::mem::size_of::<CreateRequest>() as i64;
            assert!(kept >= 0 && (kept + own) as u64 <= retained, "{name}: kept {kept}, retained {retained}");
            assert_eq!(again.as_ref().ok(), Some(request));
        }
        eprintln!(
            "decoding: {name}: {} bytes, {}, charged peak {charged}, claim {claim}",
            bytes.len(),
            match &decoded {
                Ok(request) => format!("valid, retained {}", request.retained_bytes()),
                Err(error) => format!("refused: {}", &error[..error.len().min(80)]),
            }
        );
    }
}

/// The private staging's request (`archive_staging`) decodes every shape
/// within the claim of an Archive specification of its size, the buffer
/// included, valid and refused alike, and a valid one keeps within what its
/// validated request measures.
#[test]
fn staging_decoding_stays_within_the_archive_claim() {
    let staging = |plans: Value| {
        json!({ "scope": { "project_id": 7, "directory": "7-p", "archived": false }, "archives": plans })
            .to_string()
            .into_bytes()
    };
    let mut cases = vec![("two plans", staging(two_plans()))];
    cases.extend(shapes(1 << 20));
    cases.extend(authorization_shapes(1 << 20));
    let mut valid = 0;
    for (name, bytes) in &cases {
        let claim = archive_claim(bytes.len());
        let (decoded, charged) = measure_charged(|| StagingRequest::parse(bytes, "7"));
        assert!(
            allocation(bytes.len() as u64) + charged <= claim,
            "{name}: {} bytes delivered, decoding charged {charged}, claim {claim}",
            bytes.len()
        );
        if let Ok(request) = &decoded {
            valid += 1;
            let retained = request.retained_bytes();
            assert!(retained + allocation(bytes.len() as u64) <= claim, "{name}");
            let (again, _, kept) = measure(|| StagingRequest::parse(bytes, "7"));
            let own = std::mem::size_of::<StagingRequest>() as i64;
            assert!(kept >= 0 && (kept + own) as u64 <= retained, "{name}: kept {kept}, retained {retained}");
            assert_eq!(again.as_ref().ok(), Some(request));
        }
        eprintln!(
            "staging decoding: {name}: {} bytes, {}, charged peak {charged}, claim {claim}",
            bytes.len(),
            match &decoded {
                Ok(request) => format!("valid, retained {}", request.retained_bytes()),
                Err(error) => format!("refused: {}", &error[..error.len().min(80)]),
            }
        );
    }
    assert!(valid > 1, "too few shapes decode as staging requests");
}

/// No full tree is built: decoding a member-dominated specification
/// allocates a fraction of what its parsed tree alone held.
#[test]
fn decoding_builds_no_tree_of_the_specification() {
    let (_, bytes) = shapes(1 << 20).swap_remove(1);
    let (tree, tree_peak, _) = measure(|| oracle::json(&bytes).unwrap());
    drop(tree);
    let (decoded, peak, _) = measure(|| CreateRequest::parse(&bytes, "7"));
    assert!(decoded.is_ok());
    assert!(peak * 3 < tree_peak, "decoding held {peak} bytes, the tree alone {tree_peak}");
}

/// Observed resident memory of this process, where `/proc` reports it: its
/// current and peak resident kilobytes.
fn resident() -> Option<(u64, u64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| {
        status
            .lines()
            .find(|line| line.starts_with(name))?
            .split_whitespace()
            .nth(1)?
            .parse::<u64>()
            .ok()
    };
    Some((field("VmRSS:")?, field("VmHWM:")?))
}

/// The maximal shapes, exactly 32 MiB each, through the production decoder:
/// requested and charged peaks, what the validated request keeps, the claim,
/// and the observed peak resident growth of the process. Run alone for
/// evidence (`--ignored --test-threads=1`); the old tree's figures are
/// measured with the oracle for comparison.
#[test]
#[ignore = "measures 32 MiB specifications; run alone for evidence"]
fn maximal_shapes_are_decoded_within_their_claim() {
    let size = crate::jobs::Limits::production().specification_bytes;
    measure_maximal(shapes(size).into_iter().chain(authorization_shapes(size)));
}

/// The compact form's maximal shapes, measured as `maximal_shapes_are_decoded_within_their_claim`
/// measures the expanded ones.
#[test]
#[ignore = "measures 32 MiB specifications; run alone for evidence"]
fn maximal_compact_shapes_are_decoded_within_their_claim() {
    let size = crate::jobs::Limits::production().specification_bytes;
    let shapes = compact_shapes(size);
    assert!(shapes.iter().all(|(_, bytes)| bytes.len() <= size));
    measure_maximal(shapes);
}

fn measure_maximal(shapes: impl IntoIterator<Item = (&'static str, Vec<u8>)>) {
    for (name, bytes) in shapes {
        // Peak resident memory counts from here (Linux `clear_refs` 5).
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        let before = resident();
        let (decoded, charged, claim) = within_claim(name, &bytes);
        let after = resident();
        let (_, requested, kept) = measure(|| CreateRequest::parse(&bytes, "7"));
        let (plans, members) = decoded.as_ref().map_or((0, 0), |request| {
            let plans = &request.staging.plans;
            (plans.len(), plans.iter().map(|plan| plan.entries.len()).sum::<usize>())
        });
        let observed = match (before, after) {
            (Some((rss, _)), Some((_, peak))) => format!("{} KiB", peak.saturating_sub(rss)),
            _ => "not reported".to_owned(),
        };
        let old = if matches!(name, "context-dominated" | "member-dominated") {
            let (tree, peak, kept) = measure(|| oracle::json(&bytes));
            drop(tree);
            format!(", old tree parse peak {peak}, old tree kept {kept}")
        } else {
            String::new()
        };
        eprintln!(
            "maximal shape: {name}: {} bytes, {plans} plans, {members} members, {}, claim {claim} ({:.3}x), requested peak {requested}, charged peak {charged}, kept {kept}, retained {}, observed peak resident growth {observed}{old}",
            bytes.len(),
            match &decoded {
                Ok(_) => "valid".to_owned(),
                Err(error) => format!("refused ({})", &error[..error.len().min(60)]),
            },
            claim as f64 / bytes.len() as f64,
            decoded.as_ref().map_or(0, CreateRequest::retained_bytes),
        );
    }
}
