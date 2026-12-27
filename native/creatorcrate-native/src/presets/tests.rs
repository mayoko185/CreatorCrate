use super::*;
use crate::presets::text::accepts;

fn normalized(kind: Type, submitted: &str) -> Result<(String, String), (&'static str, String)> {
    config(kind, accepts(submitted))
        .map(|config| (config.text(Order::Listed), config.text(Order::Sorted)))
        .map_err(|problem| (problem.code, problem.message))
}

fn refused(kind: Type, submitted: &str) -> (&'static str, String) {
    normalized(kind, submitted).expect_err(submitted)
}

/// The value of one setting of a Watermark preset that says only `submitted`.
fn setting(submitted: &str, name: &str) -> serde_json::Value {
    let (listed, _) = normalized(Type::Watermark, submitted).unwrap_or_else(|why| panic!("{submitted}: {why:?}"));
    serde_json::from_str::<serde_json::Value>(&listed).unwrap()[name].clone()
}

#[test]
fn conversion_settings_are_completed_and_checked() {
    assert_eq!(
        normalized(Type::Convert, r#"{"quality":null,"originalHandling":"keep","format":"webp"}"#).unwrap().0,
        r#"{"format":"webp","originalHandling":"keep","quality":85}"#
    );
    let refused = |text: &str| refused(Type::Convert, text).0;
    assert_eq!(refused(r#"{"format":"WEBP","originalHandling":"keep"}"#), "INVALID_FORMAT");
    assert_eq!(refused(r#"{"format":"png"}"#), "INVALID_ORIGINAL_HANDLING");
    for quality in ["0", "96", "1.5", "\"85\"", "true"] {
        assert_eq!(refused(&format!(r#"{{"format":"png","originalHandling":"move","quality":{quality}}}"#)), "INVALID_QUALITY", "{quality}");
    }
    assert_eq!(refused(r#"{"format":"png","originalHandling":"move","scope":1}"#), "PRESET_FIELD_NOT_ALLOWED");
    for none in ["null", "[]", "1", "\"{}\""] {
        assert_eq!(refused(none), INVALID_CONFIG);
    }
    assert_eq!(config(Type::Convert, None).unwrap_err().message, "Preset configuration must be an object.");
}

#[test]
fn prompt_rules_keep_their_order_and_what_disables_them() {
    let (listed, sorted) = normalized(
        Type::WorkflowPrompt,
        r#"{"negative":{"rules":[{"text":"b","type":"append","enabled":true,"note":1}]},"positive":[
            {"type":"replace","replacement":"","search":"<lora:a\\b>","text":"dropped","enabled":false},{"type":"remove","text":"\ud800"}]}"#,
    )
    .unwrap();
    assert_eq!(
        listed,
        r#"{"positive":[{"type":"replace","search":"<lora:a\\b>","replacement":"","enabled":false},{"type":"remove","text":"\ud800"}],"negative":[{"type":"append","text":"b"}]}"#
    );
    assert_eq!(
        sorted,
        r#"{"negative":[{"text":"b","type":"append"}],"positive":[{"enabled":false,"replacement":"","search":"<lora:a\\b>","type":"replace"},{"text":"\ud800","type":"remove"}]}"#
    );
    assert_eq!(normalized(Type::WorkflowPrompt, r#"{"positive":{}}"#).unwrap().1, r#"{"negative":[],"positive":[]}"#);
    for (submitted, code, message) in [
        (r#"{"both":[]}"#, "PRESET_FIELD_NOT_ALLOWED", "Workflow preset configuration contains an unsupported or runtime-only field."),
        (r#"{"positive":null}"#, INVALID_CONFIG, "positive workflow rules must be an object."),
        (r#"{"positive":{"rules":[],"x":1}}"#, "PRESET_FIELD_NOT_ALLOWED", "positive workflow rules contain unsupported fields."),
        (r#"{"negative":{"rules":null}}"#, "INVALID_PROMPT_RULES", "negative.rules must be an array."),
        (r#"{"positive":[1]}"#, "INVALID_PROMPT_RULE", "positive.rules[0] must be an object."),
        (r#"{"positive":[{"type":"Remove","text":""}]}"#, "INVALID_PROMPT_RULE", "positive.rules[0] has an unsupported type."),
        (r#"{"negative":[{"type":"remove","text":"","enabled":0}]}"#, "INVALID_PROMPT_RULE", "negative.rules[0] enabled must be a boolean."),
        (r#"{"negative":[{"type":"append"}]}"#, "INVALID_PROMPT_RULE", "negative.rules[0] requires a text string."),
        (
            r#"{"positive":[{"type":"remove","text":""},{"type":"replace","search":"a"}]}"#,
            "INVALID_PROMPT_RULE",
            "positive.rules[1] replace requires search and replacement strings.",
        ),
    ] {
        assert_eq!(refused(Type::WorkflowPrompt, submitted), (code, message.to_owned()), "{submitted}");
    }
}

#[test]
fn watermark_settings_are_completed_and_earlier_names_understood() {
    let (listed, sorted) = normalized(Type::Watermark, "{}").unwrap();
    assert_eq!(
        listed,
        concat!(
            r#"{"mode":"custom","position":"bl","marginRatio":0.02,"marginPx":0,"opacity":0.65,"primaryFormat":"png","secondaryFormat":null,"#,
            r#""resizedFormat":null,"quality":90,"maxDimension":null,"deleteSource":false,"scale":0.25,"scaleBasis":"window","#,
            r#""windowAspect":1.777778,"fixedWatermarkWidthPx":0,"nudgeX":0,"nudgeY":0,"nudgeXRatio":0,"nudgeYRatio":0,"allowOffCanvas":false,"#,
            r#""containment":"clamp","overwrite":true,"unresizedSuffix":"_wm","resizedSuffix":"_lq_wm","trimWatermark":true,"#,
            r#""watermarkBeforeResize":false,"webpLossless":false,"jpegBackground":"white","makeArchives":false,"archiveFormat":"zip","#,
            r#""archiveIncludeResized":false,"zipJpgQuality":80,"zipWebpQuality":90,"setName":"","archivePrefix":"","zipBaseName":"watermarked","#,
            r#""makeCbz":false,"cbzPrefix":"watermarked_","cbzFrom":"unresized","cbzJpgQuality":85,"replaceExistingArchives":false}"#
        )
    );
    // Normalized settings normalize to themselves, in either form.
    assert_eq!(normalized(Type::Watermark, &listed).unwrap(), (listed.clone(), sorted.clone()));
    assert_eq!(normalized(Type::Watermark, &sorted).unwrap(), (listed, sorted));

    for (submitted, name, expected) in [
        (r#"{"workflow":"patreon"}"#, "mode", serde_json::json!("patreon")),
        (r#"{"mode":"patreon"}"#, "opacity", serde_json::json!(1)),
        (r#"{"mode":"social"}"#, "maxDimension", serde_json::json!(1100)),
        (r#"{"mode":"social"}"#, "deleteSource", serde_json::json!(true)),
        (r#"{"mode":"social"}"#, "resizedFormat", serde_json::json!("png")),
        (r#"{"mode":"social"}"#, "primaryFormat", serde_json::Value::Null),
        (r#"{"position":"bottom_right"}"#, "position", serde_json::json!("br")),
        (r#"{"marginPercent":7}"#, "marginRatio", serde_json::json!(0.07)),
        (r#"{"marginPercent":null}"#, "marginRatio", serde_json::json!(0)),
        (r#"{"marginPercent":" 5 "}"#, "marginRatio", serde_json::json!(0.05)),
        (r#"{"marginPercent":[[" 5 "]]}"#, "marginRatio", serde_json::json!(0.05)),
        (r#"{"marginPercent":[null]}"#, "marginRatio", serde_json::json!(0)),
        (r#"{"position":["center"]}"#, "position", serde_json::json!("c")),
        (r#"{"margin":0.5,"marginPercent":7}"#, "marginRatio", serde_json::json!(0.5)),
        (r#"{"opacity":40}"#, "opacity", serde_json::json!(0.4)),
        (r#"{"format":"JPG"}"#, "primaryFormat", serde_json::json!("jpeg")),
        (r#"{"additionalFormats":["JPG","webp"]}"#, "secondaryFormat", serde_json::json!("jpeg")),
        (r#"{"primaryFormat":"None","secondaryFormat":"jpg"}"#, "secondaryFormat", serde_json::json!("jpeg")),
        (r#"{"suffix":"","socialSuffix":"_s"}"#, "unresizedSuffix", serde_json::json!("_s")),
        (r#"{"outputDir":"wm"}"#, "outputCategorySlug", serde_json::json!("wm")),
        (r#"{"outputDirectory":"No Slug"}"#, "outputCategorySlug", serde_json::Value::Null),
        (r#"{"fixedWmPx":12}"#, "fixedWatermarkWidthPx", serde_json::json!(12)),
        (r##"{"jpegBackground":"#A0b1C2"}"##, "jpegBackground", serde_json::json!("#A0b1C2")),
        (r#"{"jpegBackground":{"r":0,"g":1,"b":255}}"#, "jpegBackground", serde_json::json!({ "r": 0, "g": 1, "b": 255 })),
    ] {
        assert_eq!(setting(submitted, name), expected, "{submitted}");
    }
}

#[test]
fn watermark_settings_are_refused_with_the_applications_codes() {
    for (submitted, code) in [
        (r#"{"watermarkId":1}"#, "PRESET_FIELD_NOT_ALLOWED"),
        (r#"{"scaleMap":{}}"#, "PRESET_FIELD_NOT_ALLOWED"),
        (r#"{"mode":"Custom"}"#, "INVALID_MODE"),
        (r#"{"position":"middle"}"#, "INVALID_POSITION"),
        (r#"{"marginPx":0.5}"#, "INVALID_MARGIN"),
        (r#"{"marginRatio":"0.1"}"#, "INVALID_MARGIN"),
        (r#"{"marginPercent":"5%"}"#, "INVALID_MARGIN"),
        (r#"{"marginPercent":[1,2]}"#, "INVALID_MARGIN"),
        (r#"{"marginPercent":[true]}"#, "INVALID_MARGIN"),
        (r#"{"position":["bl"]}"#, "INVALID_POSITION"),
        (r#"{"opacity":101}"#, "INVALID_OPACITY"),
        (r#"{"quality":0}"#, "INVALID_QUALITY"),
        (r#"{"maxDimension":-1}"#, "INVALID_MAX_DIMENSION"),
        (r#"{"primaryFormat":"gif"}"#, "INVALID_FORMAT"),
        (r#"{"format":"same"}"#, "INVALID_FORMAT"),
        (r#"{"additionalFormats":"png"}"#, "INVALID_FORMAT"),
        (r#"{"alsoUnresized":1}"#, "INVALID_VARIANTS"),
        (r#"{"primaryFormat":"jpg","secondaryFormat":"jpeg"}"#, "DUPLICATE_NORMAL_FORMAT"),
        (r#"{"primaryFormat":null}"#, "OUTPUT_FORMAT_REQUIRED"),
        (r#"{"resizedFormat":"png"}"#, "RESIZED_FORMAT_REQUIRES_DIMENSION"),
        (r#"{"deleteOriginal":"no"}"#, "INVALID_SOURCE_HANDLING"),
        (r#"{"scale":0}"#, "INVALID_SCALE"),
        (r#"{"scaleBasis":"area"}"#, "INVALID_SCALE_BASIS"),
        (r#"{"windowAspect":-1}"#, "INVALID_WINDOW_ASPECT"),
        (r#"{"fixedWatermarkWidthPx":1.5}"#, "INVALID_FIXED_WATERMARK_WIDTH"),
        (r#"{"nudgeX":9007199254740992}"#, "INVALID_NUDGE"),
        (r#"{"allowOffCanvas":0}"#, "INVALID_ALLOW_OFF_CANVAS"),
        (r#"{"containment":"fit"}"#, "INVALID_CONTAINMENT"),
        (r#"{"overwrite":"yes"}"#, "INVALID_OVERWRITE"),
        (r#"{"unresizedSuffix":"a/b"}"#, "INVALID_SUFFIX"),
        (r#"{"resizedSuffix":null}"#, "INVALID_SUFFIX"),
        (r#"{"outputCategorySlug":"No Slug"}"#, "INVALID_OUTPUT_CATEGORY"),
        (r#"{"trimWatermark":1}"#, "INVALID_OPTIONS"),
        (r#"{"jpegBackground":"rgb(1,2,3)"}"#, "INVALID_JPEG_BACKGROUND"),
        (r#"{"jpegBackground":{"r":1,"g":2}}"#, "INVALID_JPEG_BACKGROUND"),
        (r#"{"makeCbz":1}"#, "INVALID_ARCHIVE_OPTIONS"),
        (r#"{"archiveFormat":"rar"}"#, "INVALID_ARCHIVE_FORMAT"),
        (r#"{"setName":".."}"#, "INVALID_ARCHIVE_NAME"),
        (r#"{"zipBaseName":" "}"#, "INVALID_ARCHIVE_NAME"),
        (r#"{"cbzFrom":"both"}"#, "INVALID_CBZ_SOURCE"),
        (r#"{"cbzJpgQuality":101}"#, "INVALID_ARCHIVE_QUALITY"),
    ] {
        assert_eq!(refused(Type::Watermark, submitted).0, code, "{submitted}");
    }
}

#[test]
fn a_name_is_trimmed_and_bounded() {
    assert_eq!(name(" \u{feff}Été\u{a0}").unwrap(), "Été");
    assert_eq!(name(&"\u{1f600}".repeat(100)).unwrap().len(), 400);
    for invalid in ["", " \n ", "a\u{0}b", "a\u{7f}", &"a".repeat(201), &"\u{1f600}".repeat(101)] {
        assert_eq!(name(invalid).unwrap_err().code, INVALID_NAME);
    }
}

fn bundled(text: &str) -> Result<Vec<(String, String)>, String> {
    let bundle = bundle(accepts(text).unwrap()).map_err(|problem| problem.message)?;
    Ok(bundle.presets().map(|preset| preset.map(|(name, config)| (name, config.text(Order::Sorted))).unwrap()).collect())
}

#[test]
fn a_bundle_is_checked_whole_and_carries_nothing_of_an_installation() {
    let one = r#""presets":[{"displayName":" A ","config":{"format":"png","originalHandling":"keep"}}]"#;
    let expected = vec![("A".to_owned(), r#"{"format":"png","originalHandling":"keep","quality":85}"#.to_owned())];
    assert_eq!(bundled(&format!(r#"{{"operationType":"convert",{one}}}"#)), Ok(expected.clone()));
    assert_eq!(bundled(&format!(r#"{{"creatorcrate":"processing-presets","version":1,"operationType":"convert",{one}}}"#)), Ok(expected));
    assert_eq!(bundled(r#"{"operationType":"watermark","presets":[]}"#), Ok(Vec::new()));
    assert!(bundled(r#"{"creatorcrate":"processing-presets","version":2,"operationType":"workflow-prompt","presets":[]}"#).is_ok());
    let convert = |rest: &str| format!(r#"{{"operationType":"convert","presets":[{rest}]}}"#);
    let good = r#"{"displayName":"A","config":{"format":"png","originalHandling":"keep"}}"#;
    for (text, message) in [
        ("[]".to_owned(), "Preset bundle"),
        (r#"{"version":1,"operationType":"convert","presets":[]}"#.to_owned(), "Preset bundle metadata is incomplete."),
        (r#"{"operationType":"convert","presets":[],"name":1}"#.to_owned(), "Preset bundle contains an unsupported field."),
        (
            r#"{"creatorcrate":"other","version":1,"operationType":"convert","presets":[]}"#.to_owned(),
            "This is not a CreatorCrate processing preset bundle.",
        ),
        (r#"{"operationType":"archive","presets":[]}"#.to_owned(), "Preset operation type is unsupported."),
        (
            r#"{"creatorcrate":"processing-presets","version":2,"operationType":"convert","presets":[]}"#.to_owned(),
            "This processing preset bundle version is unsupported.",
        ),
        (
            r#"{"creatorcrate":"processing-presets","version":"1","operationType":"convert","presets":[]}"#.to_owned(),
            "This processing preset bundle version is unsupported.",
        ),
        (r#"{"operationType":"convert","presets":{}}"#.to_owned(), "Preset bundle presets must be an array."),
        (convert(&format!("{good},7")), "Preset 2"),
        (convert(r#"{"displayName":"A","config":{},"id":1}"#), "Preset 1 contains an unsupported or runtime-only field."),
        (convert(r#"{"config":{}}"#), "Preset display name must be a string."),
        (convert(r#"{"displayName":" ","config":{}}"#), "Preset display name is invalid."),
        (convert(r#"{"displayName":"A"}"#), "Preset configuration must be an object."),
        (
            convert(r#"{"displayName":"A","config":{"format":[{"Scale_Map-Path":1}]}}"#),
            "Preset 1 configuration contains an unsupported or runtime-only field.",
        ),
        (convert(&format!(r#"{good},{{"displayName":"B","config":{{"format":"x"}}}}"#)), "Conversion format must be one of: png, jpg, jpeg, bmp, gif, webp."),
    ] {
        assert_eq!(bundled(&text), Err(message.to_owned()), "{text}");
    }
}

#[test]
fn names_that_are_no_data_or_name_a_path_are_found_at_any_depth() {
    for name in ["__proto__", "prototype", "constructor"] {
        assert!(forbidden(accepts(&format!(r#"{{"a":[{{"{name}":1}}]}}"#)).unwrap(), false), "{name}");
    }
    let path = accepts(r#"{"a":[{"projectRoot":1}]}"#).unwrap();
    assert!(forbidden(path, true) && !forbidden(path, false));
    assert!(!forbidden(accepts(r#"{"a":["__proto__"],"watermarkpath":1}"#).unwrap(), true));
}

#[test]
fn a_scale_map_is_ordered_by_dimensions_with_its_default_last() {
    let entries = |text: &str| scale_map(accepts(text)).map(|entries| scale_map_text(&entries));
    assert_eq!(
        entries(r#"{"default":0.10,"1000x2":1,"999x10":0.5,"999x9":2e-7}"#).unwrap(),
        r#"{"999x9":2e-7,"999x10":0.5,"1000x2":1,"default":0.1}"#
    );
    assert_eq!(entries("{}").unwrap(), "{}");
    for invalid in ["[]", "null", r#"{"1x":1}"#, r#"{"01x1":1}"#, r#"{"1X1":1}"#, r#"{"Default":1}"#, r#"{"1x1":0}"#, r#"{"1x1":"1"}"#, r#"{"1x1x1":1}"#] {
        let problem = entries(invalid).unwrap_err();
        assert_eq!((problem.code, problem.message.as_str()), (INVALID_SCALE_MAP, "The watermark window scale map is invalid."), "{invalid}");
    }
}

/// Every line of the corpus is one submission and what the application's own
/// normalization made of it; generated outside the repository's tests.
#[test]
#[ignore = "needs CREATORCRATE_PRESET_CORPUS, outcomes recorded from the application's own rules"]
fn the_rules_agree_with_the_applications_own() {
    let corpus = std::fs::read_to_string(std::env::var_os("CREATORCRATE_PRESET_CORPUS").expect("the corpus")).unwrap();
    let (mut agreed, mut differing) = (0, Vec::new());
    for line in corpus.lines() {
        // Tab-separated: what is asked, the submission, the expected answer.
        let mut parts = line.splitn(3, '\t');
        let (asked, submitted, expected) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
        let told = |problem: Problem| format!("{} {}", problem.code, problem.message);
        let node = accepts(submitted);
        let answer = match asked {
            "bundle" => bundle(node.unwrap()).map(|bundle| {
                let presets = bundle.presets().map(|preset| preset.map(|(name, config)| format!("{name}={}", config.text(Order::Sorted))));
                presets.collect::<Result<Vec<_>, _>>().unwrap().join(";")
            }),
            "scale-map" => scale_map(node).map(|entries| scale_map_text(&entries)),
            "sorted" => {
                let mut out = String::new();
                write_sorted(node.unwrap(), &mut out).unwrap();
                assert!(text::canonical(&out).is_some(), "{out}");
                Ok(out)
            }
            kind => config(Type::parse(kind).unwrap(), node).map(|config| format!("{} {}", config.text(Order::Listed), config.text(Order::Sorted))),
        };
        let answer = answer.unwrap_or_else(told);
        if answer == expected { agreed += 1 } else { differing.push(format!("{asked} {submitted}\n  here {answer}\n  there {expected}")) }
    }
    println!("{agreed} agree, {} differ", differing.len());
    assert!(differing.is_empty(), "{}", differing.into_iter().take(8).collect::<Vec<_>>().join("\n"));
    assert!(agreed > 1000);
}
