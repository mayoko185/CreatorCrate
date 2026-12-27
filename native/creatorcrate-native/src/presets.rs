//! What a processing preset may hold: its processing type, its name and its
//! settings, a portable bundle of presets, and the Watermark scale map its
//! execution uses. Only rules, no storage (`crate::persistence::presets`).
//!
//! **Settings** are checked and completed as the application's own processing
//! normalizes the same options (`normalizeConversionOptions`,
//! `normalizePromptEditOptions`, `normalizeWatermarkOptions`), which executes
//! what is stored here: the same values, defaults, order of checks, codes and
//! messages. What a preset stores of a Watermark is never a resource: a
//! Watermark, a scale map, a path and a scope belong to one execution.
//!
//! **Two forms.** Normalized settings are stored with their members sorted
//! ([`Order::Sorted`]) and told in the order the application lists them
//! ([`Order::Listed`]); both are written by [`Config::write`].

pub mod text;

use std::fmt::{self, Write};

use crate::persistence::category::management::{js_trim, utf16_units, validate_directory_slug};
use crate::specification::json::Node;
use text::{Text, any_member, number, write_number, write_sorted};

/// A processing type, each with a preset catalogue of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Convert,
    WorkflowPrompt,
    Watermark,
}

impl Type {
    pub const EVERY: [Type; 3] = [Type::Convert, Type::WorkflowPrompt, Type::Watermark];

    pub fn name(self) -> &'static str {
        match self {
            Type::Convert => "convert",
            Type::WorkflowPrompt => "workflow-prompt",
            Type::Watermark => "watermark",
        }
    }

    /// The target scope of its keyed creations.
    pub fn scope(self) -> &'static str {
        match self {
            Type::Convert => "processing-presets:convert",
            Type::WorkflowPrompt => "processing-presets:workflow-prompt",
            Type::Watermark => "processing-presets:watermark",
        }
    }

    pub fn parse(name: &str) -> Option<Type> {
        Type::EVERY.into_iter().find(|kind| kind.name() == name)
    }

    pub fn of_scope(scope: &str) -> Option<Type> {
        Type::EVERY.into_iter().find(|kind| kind.scope() == scope)
    }
}

/// Why something cannot be a preset, as the application reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub message: String,
}

fn problem(code: &'static str, message: impl Into<String>) -> Problem {
    Problem { code, message: message.into() }
}

type Checked<T> = Result<T, Problem>;

pub const INVALID_NAME: &str = "INVALID_PRESET_NAME";
pub const INVALID_CONFIG: &str = "INVALID_PRESET_CONFIG";
const INVALID_BUNDLE: &str = "INVALID_PRESET_BUNDLE";
const FIELD_NOT_ALLOWED: &str = "PRESET_FIELD_NOT_ALLOWED";

/// The most UTF-16 code units of a name.
const NAME_UNITS: usize = 200;

/// Names no object may have: they are not data in JavaScript.
const PROTOTYPE_NAMES: [&str; 3] = ["__proto__", "prototype", "constructor"];
/// Names of filesystem paths no preset carries, wherever they stand.
const PATH_NAMES: [&str; 3] = ["watermarkPath", "scaleMapPath", "projectRoot"];

/// Whether `node` has, at any depth, a name no submission may have; with
/// `paths`, those of filesystem paths too.
pub fn forbidden(node: Node<'_>, paths: bool) -> bool {
    let known = |names: &[&str], text: Text<'_>| names.iter().any(|name| text.is(name));
    any_member(node, &|text| known(&PROTOTYPE_NAMES, text) || paths && known(&PATH_NAMES, text))
}

/// What a bundle's settings may not name at any depth, spelled in any case and
/// with any separators.
const NOT_PORTABLE: [&str; 33] = [
    "projectid", "assetid", "assetids", "selectedassetid", "selectedassetids", "directory", "directories", "scope", "recursive",
    "watermarkid", "scalemapid", "watermarkpath", "watermarkfile", "scalemappath", "scalemapfile", "scalemap", "categoryid",
    "outputcategoryid", "projectroot", "watermarkassetid", "path", "relativepath", "absolutepath", "generatedoutput",
    "generatedstate", "systemkey", "createdat", "updatedat", "configversion", "operationtype", "displayname", "presetid", "id",
];

fn portable(text: Text<'_>) -> bool {
    let compact: String = text
        .units()
        .filter_map(|unit| u8::try_from(unit).ok())
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| char::from(byte.to_ascii_lowercase()))
        .collect();
    !NOT_PORTABLE.contains(&compact.as_str())
}

/// A name trimmed and checked as the application checks a preset's.
pub fn name(submitted: &str) -> Checked<&str> {
    let name = js_trim(submitted);
    if name.is_empty() || utf16_units(name) > NAME_UNITS || name.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
        return Err(problem(INVALID_NAME, "Preset display name is invalid."));
    }
    Ok(name)
}

/// How settings are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Listed,
    Sorted,
}

/// One normalized setting: a value of its own, or one of the submitted text.
#[derive(Clone, Copy, Debug)]
pub enum Setting<'a> {
    Null,
    Flag(bool),
    Number(f64),
    Known(&'static str),
    Submitted(Node<'a>),
}

impl Setting<'_> {
    fn write(self, out: &mut dyn Write) -> fmt::Result {
        match self {
            Setting::Null => out.write_str("null"),
            Setting::Flag(flag) => write!(out, "{flag}"),
            Setting::Number(value) => write_number(value, out),
            Setting::Known(text) => write!(out, "\"{text}\""),
            Setting::Submitted(node) => write_sorted(node, out),
        }
    }
}

type Settings<'a> = Vec<(&'static str, Setting<'a>)>;

/// Normalized settings.
#[derive(Debug)]
pub enum Config<'a> {
    Settings(Settings<'a>),
    /// The two lists of prompt rules, as submitted and checked.
    Rules { positive: Option<Node<'a>>, negative: Option<Node<'a>> },
}

impl Config<'_> {
    pub fn write(&self, order: Order, out: &mut dyn Write) -> fmt::Result {
        match self {
            Config::Settings(settings) => write_settings(settings, order, out),
            Config::Rules { positive, negative } => {
                let mut sides = [("positive", positive), ("negative", negative)];
                if order == Order::Sorted {
                    sides.reverse();
                }
                for (at, (side, rules)) in sides.into_iter().enumerate() {
                    write!(out, "{}\"{side}\":[", if at == 0 { '{' } else { ',' })?;
                    for (at, rule) in rules.iter().flat_map(|rules| rules.elements()).enumerate() {
                        if at > 0 {
                            out.write_char(',')?;
                        }
                        write_settings(&rule_settings(Object(rule)), order, out)?;
                    }
                    out.write_char(']')?;
                }
                out.write_char('}')
            }
        }
    }

    pub fn text(&self, order: Order) -> String {
        let mut text = String::new();
        // Writing to a string fails only for a node that is no accepted text.
        let _ = self.write(order, &mut text);
        text
    }
}

fn write_settings(settings: &[(&'static str, Setting<'_>)], order: Order, out: &mut dyn Write) -> fmt::Result {
    let mut listed: Vec<&(&'static str, Setting<'_>)> = settings.iter().collect();
    if order == Order::Sorted {
        listed.sort_unstable_by_key(|(name, _)| *name);
    }
    out.write_char('{')?;
    for (at, (name, setting)) in listed.into_iter().enumerate() {
        write!(out, "{}\"{name}\":", if at == 0 { "" } else { "," })?;
        setting.write(out)?;
    }
    out.write_char('}')
}

/// An object of submitted options.
#[derive(Clone, Copy)]
struct Object<'a>(Node<'a>);

impl<'a> Object<'a> {
    fn of(node: Option<Node<'a>>, message: &str) -> Checked<Object<'a>> {
        node.filter(Node::is_object).map(Object).ok_or_else(|| problem(INVALID_CONFIG, message))
    }

    /// The member `name`, `null` included; the last, as `JSON.parse` keeps it.
    fn own(self, name: &str) -> Option<Node<'a>> {
        self.0.members().filter(|member| Text::of(member.key).is_some_and(|key| key.is(name))).last().map(|member| member.value)
    }

    /// The first of `names` that is given and not `null` (`??`).
    fn given(self, names: &[&str]) -> Option<Node<'a>> {
        names.iter().find_map(|name| self.own(name).filter(|node| node.raw() != b"null"))
    }

    fn only(self, known: &[&str], label: &str) -> Checked<()> {
        let unknown = |node: Node<'_>| !Text::of(node).is_some_and(|key| known.iter().any(|name| key.is(name)));
        if self.0.members().any(|member| unknown(member.key)) {
            return Err(problem(FIELD_NOT_ALLOWED, format!("{label} contains an unsupported or runtime-only field.")));
        }
        Ok(())
    }

    fn flag(self, names: &[&str], default: bool) -> Option<bool> {
        match self.given(names) {
            None => Some(default),
            Some(node) => flag(node),
        }
    }

    fn number(self, names: &[&str], default: f64) -> Option<f64> {
        self.given(names).map_or(Some(default), finite)
    }

    fn choice(self, names: &[&str], choices: &[&'static str], default: &'static str) -> Option<&'static str> {
        self.given(names).map_or(Some(default), |node| Text::of(node)?.among(choices))
    }

    /// A share of 1: `ratio`, or a hundredth of `percent`, which JavaScript's
    /// division converts to a number whatever it is.
    fn share(self, ratio: &[&str], percent: &str, default: f64) -> Option<f64> {
        match (self.given(ratio), self.own(percent)) {
            (Some(ratio), _) => finite(ratio),
            (None, None) => Some(default),
            (None, Some(percent)) => Some(converted(percent)? / 100.0).filter(|share| share.is_finite()),
        }
    }
}

fn flag(node: Node<'_>) -> Option<bool> {
    match node.raw() {
        b"true" => Some(true),
        b"false" => Some(false),
        _ => None,
    }
}

fn finite(node: Node<'_>) -> Option<f64> {
    number(node).filter(|value| value.is_finite())
}

/// `Number.isSafeInteger`.
fn safe_integer(value: f64) -> bool {
    value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

/// An integer from 1 to `most`.
fn counted(value: Option<f64>, most: f64) -> Option<f64> {
    value.filter(|value| value.fract() == 0.0 && (1.0..=most).contains(value))
}

/// What JavaScript turns into a text on its own: a list of one is its element.
fn unwrapped(node: Node<'_>) -> Node<'_> {
    let mut elements = node.elements();
    match (elements.next(), elements.next()) {
        (Some(only), None) => unwrapped(only),
        _ => node,
    }
}

/// JavaScript's conversion of a value to a number (`ToNumber`), or `None`
/// where that is not one.
fn converted(node: Node<'_>) -> Option<f64> {
    if node.is_array() {
        let only = unwrapped(node);
        // An empty list, or one of nothing, is an empty text; a flag in one is a word.
        return if only.is_array() { only.elements().next().is_none().then_some(0.0) } else { converted(only).filter(|_| flag(only).is_none()) };
    }
    if let Some(value) = number(node) {
        return Some(value);
    }
    if let Some(flag) = flag(node) {
        return Some(if flag { 1.0 } else { 0.0 });
    }
    if node.raw() == b"null" {
        return Some(0.0);
    }
    let text = Text::of(node)?.decoded();
    let text = js_trim(&text);
    if text.is_empty() {
        return Some(0.0);
    }
    for (radix, prefixes) in [(16, ["0x", "0X"]), (8, ["0o", "0O"]), (2, ["0b", "0B"])] {
        if let Some(digits) = prefixes.iter().find_map(|prefix| text.strip_prefix(prefix)) {
            let plain = digits.bytes().all(|byte| byte.is_ascii_alphanumeric());
            return u64::from_str_radix(digits, radix).ok().filter(|_| plain).map(|value| value as f64);
        }
    }
    let decimal = text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E'));
    if decimal { text.parse().ok() } else { None }
}

/// The normalized settings of a preset of type `kind`.
pub fn config(kind: Type, node: Option<Node<'_>>) -> Checked<Config<'_>> {
    let options = Object::of(node, "Preset configuration must be an object.")?;
    match kind {
        Type::Convert => convert(options).map(Config::Settings),
        Type::WorkflowPrompt => workflow(options),
        Type::Watermark => watermark(options).map(Config::Settings),
    }
}

fn convert(options: Object<'_>) -> Checked<Settings<'_>> {
    options.only(&["format", "originalHandling", "quality"], "Convert preset configuration")?;
    let one_of = |name: &str, choices: &[&'static str]| options.own(name).and_then(Text::of).and_then(|text| text.among(choices));
    let format = one_of("format", &["png", "jpg", "jpeg", "bmp", "gif", "webp"])
        .ok_or_else(|| problem("INVALID_FORMAT", "Conversion format must be one of: png, jpg, jpeg, bmp, gif, webp."))?;
    let handling = one_of("originalHandling", &["keep", "move", "delete"])
        .ok_or_else(|| problem("INVALID_ORIGINAL_HANDLING", "Original handling must be one of: keep, move, delete."))?;
    let quality = counted(options.number(&["quality"], 85.0), 95.0)
        .ok_or_else(|| problem("INVALID_QUALITY", "Quality must be an integer from 1 to 95."))?;
    Ok(vec![
        ("format", Setting::Known(format)),
        ("originalHandling", Setting::Known(handling)),
        ("quality", Setting::Number(quality)),
    ])
}

const RULE_TYPES: [&str; 4] = ["prepend", "append", "remove", "replace"];
const INVALID_RULE: &str = "INVALID_PROMPT_RULE";
const INVALID_RULES: &str = "INVALID_PROMPT_RULES";

fn workflow(options: Object<'_>) -> Checked<Config<'_>> {
    options.only(&["positive", "negative"], "Workflow preset configuration")?;
    // A side is a list of rules, or an object holding one.
    let side = |side: &str| {
        let Some(node) = options.own(side).filter(|node| !node.is_array()) else { return Ok(options.own(side)) };
        let object = Object::of(Some(node), &format!("{side} workflow rules must be an object."))?;
        if object.0.members().any(|member| !Text::of(member.key).is_some_and(|key| key.is("rules"))) {
            return Err(problem(FIELD_NOT_ALLOWED, format!("{side} workflow rules contain unsupported fields.")));
        }
        Ok(object.own("rules"))
    };
    let (positive, negative) = (side("positive")?, side("negative")?);
    for (side, rules) in [("positive", positive), ("negative", negative)] {
        let Some(rules) = rules else { continue };
        if !rules.is_array() {
            return Err(problem(INVALID_RULES, format!("{side}.rules must be an array.")));
        }
        for (index, rule) in rules.elements().enumerate() {
            check_rule(rule).map_err(|why| problem(INVALID_RULE, format!("{side}.rules[{index}] {why}")))?;
        }
    }
    Ok(Config::Rules { positive, negative })
}

fn check_rule(rule: Node<'_>) -> Result<(), &'static str> {
    if !rule.is_object() {
        return Err("must be an object.");
    }
    let rule = Object(rule);
    let string = |name: &str| rule.own(name).is_some_and(|node| node.is_string());
    let kind = rule.own("type").and_then(Text::of).and_then(|kind| kind.among(&RULE_TYPES)).ok_or("has an unsupported type.")?;
    if rule.own("enabled").is_some_and(|node| flag(node).is_none()) {
        return Err("enabled must be a boolean.");
    }
    if kind == "replace" {
        return if string("search") && string("replacement") { Ok(()) } else { Err("replace requires search and replacement strings.") };
    }
    if string("text") { Ok(()) } else { Err("requires a text string.") }
}

/// What is kept of a checked rule. An enabled one does not say so, so that
/// rules stored before a rule could be disabled stay as they are.
fn rule_settings(rule: Object<'_>) -> Settings<'_> {
    let mut settings = Vec::with_capacity(4);
    for name in ["type", "search", "replacement", "text"] {
        let replace = rule.own("type").and_then(Text::of).is_some_and(|kind| kind.is("replace"));
        let kept = name == "type" || replace == (name != "text");
        if let Some(node) = rule.own(name).filter(|_| kept) {
            settings.push((name, Setting::Submitted(node)));
        }
    }
    if rule.own("enabled").and_then(flag) == Some(false) {
        settings.push(("enabled", Setting::Flag(false)));
    }
    settings
}

const WATERMARK_OPTIONS: [&str; 62] = [
    "mode", "workflow", "position", "marginRatio", "margin", "marginPercent", "marginPx", "opacity", "primaryFormat",
    "secondaryFormat", "resizedFormat", "outputFormat", "format", "quality", "maxDimension", "deleteSource", "deleteOriginal",
    "scale", "watermarkScale", "scaleBasis", "windowAspect", "fixedWatermarkWidthPx", "fixedWmPx", "nudgeX", "nudgeY",
    "nudgeXRatio", "nudgeXPercent", "nudgeYRatio", "nudgeYPercent", "allowOffCanvas", "containment", "overwrite",
    "alsoUnresized", "unresizedSuffix", "resizedSuffix", "singleSuffix", "suffix", "socialSuffix", "suffixUnresized",
    "suffixResized", "outputCategorySlug", "outputDir", "outputDirectory", "trimWatermark", "watermarkBeforeResize",
    "webpLossless", "additionalFormats", "additionalFormatsResized", "jpegBackground", "makeArchives", "makeCbz",
    "archiveIncludeResized", "replaceExistingArchives", "archiveFormat", "zipJpgQuality", "zipWebpQuality", "setName",
    "archivePrefix", "zipBaseName", "cbzPrefix", "cbzFrom", "cbzJpgQuality",
];
const WATERMARK_FORMATS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
const POSITIONS: [(&str, &str); 18] = [
    ("br", "br"), ("bl", "bl"), ("tr", "tr"), ("tl", "tl"), ("c", "c"), ("bottom-left", "bl"), ("bottom_left", "bl"),
    ("southwest", "bl"), ("bottom-right", "br"), ("bottom_right", "br"), ("southeast", "br"), ("top-left", "tl"),
    ("top_left", "tl"), ("northwest", "tl"), ("top-right", "tr"), ("top_right", "tr"), ("northeast", "tr"), ("center", "c"),
];
const INVALID_FORMAT: &str = "INVALID_FORMAT";

/// The Watermark output format a value names, in any case.
fn format(node: Node<'_>) -> Option<&'static str> {
    let text = Text::of(node)?.decoded().to_ascii_lowercase();
    WATERMARK_FORMATS.into_iter().find(|format| *format == text)
}

/// JPEG has one name where it is an output slot's.
fn slot(format: &'static str) -> &'static str {
    if format == "jpg" { "jpeg" } else { format }
}

/// The format of the output slot `name`; none, `""` and `none` are no output.
fn output_slot(options: Object<'_>, name: &str, label: &str) -> Checked<Option<&'static str>> {
    let Some(node) = options.given(&[name]) else { return Ok(None) };
    if Text::of(node).is_some_and(|text| text.is("") || text.decoded().eq_ignore_ascii_case("none")) {
        return Ok(None);
    }
    format(node).map(|format| Some(slot(format))).ok_or_else(|| unnamed_format(label))
}

fn unnamed_format(label: &str) -> Problem {
    problem(INVALID_FORMAT, format!("{label} must be one of: None, PNG, JPG, WebP."))
}

/// The formats of the unresized, second unresized and resized outputs: as the
/// slots name them, or as the options that preceded the slots mean them.
fn outputs(options: Object<'_>, resizes: bool) -> Checked<[Option<&'static str>; 3]> {
    let slots = [("primaryFormat", "Primary format"), ("secondaryFormat", "Secondary format"), ("resizedFormat", "Resized format")];
    let formats = if slots.iter().any(|(name, _)| options.own(name).is_some()) {
        let mut formats = [None; 3];
        for (format, (name, label)) in formats.iter_mut().zip(slots) {
            *format = output_slot(options, name, label)?;
        }
        formats
    } else {
        let primary = match options.given(&["outputFormat", "format"]) {
            None => "png",
            Some(node) if Text::of(node).is_some_and(|text| text.decoded().eq_ignore_ascii_case("same")) => {
                return Err(unnamed_format("Primary format"));
            }
            Some(node) => format(node).ok_or_else(|| problem(INVALID_FORMAT, "Primary format is unsupported."))?,
        };
        let additional = |name: &str| {
            let Some(node) = options.given(&[name]) else { return Ok(None) };
            if !node.is_array() {
                return Err(problem(INVALID_FORMAT, "Additional watermark formats must be an array."));
            }
            let mut first = None;
            for element in node.elements() {
                let format = format(element).ok_or_else(|| problem(INVALID_FORMAT, "An additional watermark format is unsupported."))?;
                first.get_or_insert(slot(format));
            }
            Ok(first)
        };
        let secondary = additional("additionalFormats")?;
        additional("additionalFormatsResized")?;
        let both = options.flag(&["alsoUnresized"], false).ok_or_else(|| problem("INVALID_VARIANTS", "alsoUnresized must be a boolean."))?;
        let unresized = !resizes || both;
        let primary = Some(slot(primary));
        [primary.filter(|_| unresized), secondary.filter(|_| unresized), primary.filter(|_| resizes)]
    };
    let [primary, secondary, resized] = formats;
    if primary.is_some() && primary == secondary {
        return Err(problem("DUPLICATE_NORMAL_FORMAT", "Primary and Secondary formats must differ when both are enabled."));
    }
    if formats.iter().all(Option::is_none) {
        return Err(problem("OUTPUT_FORMAT_REQUIRED", "Choose at least one Watermark output format."));
    }
    if resized.is_some() && !resizes {
        return Err(problem("RESIZED_FORMAT_REQUIRES_DIMENSION", "Resized format requires a Max dimension."));
    }
    Ok(formats)
}

/// Whether a text can be part of a filename.
fn safe_name(text: Text<'_>) -> bool {
    !text.units().any(|unit| unit <= 0x1f || unit == 0x7f || unit == u16::from(b'/') || unit == u16::from(b'\\'))
}

fn background(node: Node<'_>) -> bool {
    if let Some(text) = Text::of(node) {
        let text = text.decoded();
        let hex = text.strip_prefix('#').is_some_and(|digits| digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
        return hex || !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphabetic());
    }
    let channel = |name: &str| Object(node).own(name).and_then(number).is_some_and(|value| value.fract() == 0.0 && (0.0..=255.0).contains(&value));
    node.is_object() && ["r", "g", "b"].into_iter().all(channel)
}

/// The name parts of the archives, in the order they are checked in, with
/// what each is unless given.
const NAME_PARTS: [(&str, &str); 4] = [("setName", ""), ("archivePrefix", ""), ("zipBaseName", "watermarked"), ("cbzPrefix", "watermarked_")];

fn name_part<'a>(options: Object<'a>, name: &str, default: &'static str) -> Checked<Setting<'a>> {
    let Some(node) = options.given(&[name]) else { return Ok(Setting::Known(default)) };
    let invalid = |why: &str| problem("INVALID_ARCHIVE_NAME", format!("{name} must {why}"));
    match Text::of(node).filter(|text| safe_name(*text)) {
        None => Err(invalid("be a safe filename component.")),
        Some(text) if text.is(".") || text.is("..") => Err(invalid("not be a traversal path.")),
        Some(_) => Ok(Setting::Submitted(node)),
    }
}

fn blank(part: Setting<'_>) -> bool {
    match part {
        Setting::Known(text) => text.is_empty(),
        Setting::Submitted(node) => Text::of(node).is_some_and(|text| js_trim(&text.decoded()).is_empty()),
        _ => false,
    }
}

fn watermark(options: Object<'_>) -> Checked<Settings<'_>> {
    options.only(&WATERMARK_OPTIONS, "Watermark preset configuration")?;
    let switch = |names: &[&str], default: bool, code: &'static str, message: &'static str| {
        options.flag(names, default).ok_or_else(|| problem(code, message))
    };
    let positive = |names: &[&str], default: f64, code: &'static str, message: &'static str| {
        options.number(names, default).filter(|value| *value > 0.0).ok_or_else(|| problem(code, message))
    };

    let mode = options
        .choice(&["mode", "workflow"], &["patreon", "social", "custom"], "custom")
        .ok_or_else(|| problem("INVALID_MODE", "Watermark mode must be one of: patreon, social, custom."))?;
    let position = match options.given(&["position"]) {
        None => Some("bl"),
        // The names besides the five positions are looked up, which reads a
        // list of one as its element.
        Some(node) => POSITIONS.iter().enumerate().find_map(|(at, (name, position))| {
            let named = if at < 5 { node } else { unwrapped(node) };
            Text::of(named).is_some_and(|text| text.is(name)).then_some(*position)
        }),
    }
    .ok_or_else(|| problem("INVALID_POSITION", "The watermark position is unsupported."))?;
    let margin = || problem("INVALID_MARGIN", "Watermark margin is invalid.");
    let margin_ratio = options.share(&["marginRatio", "margin"], "marginPercent", 0.02);
    let margin_px = options.number(&["marginPx"], 0.0).filter(|value| safe_integer(*value));
    let (margin_ratio, margin_px) = (margin_ratio.ok_or_else(margin)?, margin_px.ok_or_else(margin)?);
    let opacity = match options.number(&["opacity"], if mode == "custom" { 0.65 } else { 1.0 }) {
        Some(value) if (0.0..=1.0).contains(&value) => value,
        Some(value) if (0.0..=100.0).contains(&value) => value / 100.0,
        _ => return Err(problem("INVALID_OPACITY", "Watermark opacity must be from 0 to 1 or 0 to 100.")),
    };
    let quality = counted(options.number(&["quality"], 90.0), 100.0)
        .ok_or_else(|| problem("INVALID_QUALITY", "Watermark quality must be an integer from 1 to 100."))?;
    // `null` is no dimension; only an absent one is the mode's own.
    let dimension = match (options.own("maxDimension"), options.given(&["maxDimension"])) {
        (None, _) => if mode == "social" { 1100.0 } else { 0.0 },
        (Some(_), None) => 0.0,
        (_, Some(node)) => finite(node).filter(|value| safe_integer(*value) && *value >= 0.0).ok_or_else(|| {
            problem("INVALID_MAX_DIMENSION", "Watermark maxDimension must be a non-negative integer.")
        })?,
    };
    let resizes = dimension > 0.0;
    let [primary, secondary, resized] = outputs(options, resizes)?.map(|format| format.map_or(Setting::Null, Setting::Known));

    let delete_source = switch(&["deleteSource", "deleteOriginal"], mode == "social", "INVALID_SOURCE_HANDLING", "deleteSource must be a boolean.")?;
    let scale = positive(&["scale", "watermarkScale"], 0.25, "INVALID_SCALE", "Watermark scale must be greater than 0.")?;
    let scale_basis = options
        .choice(&["scaleBasis"], &["width", "height", "short", "long", "geo", "diagonal", "window"], "window")
        .ok_or_else(|| problem("INVALID_SCALE_BASIS", "The watermark scale basis is unsupported."))?;
    let window_aspect =
        positive(&["windowAspect"], 1.777778, "INVALID_WINDOW_ASPECT", "Watermark windowAspect must be greater than 0.")?;
    let fixed_width = options
        .number(&["fixedWatermarkWidthPx", "fixedWmPx"], 0.0)
        .filter(|value| safe_integer(*value) && *value >= 0.0)
        .ok_or_else(|| problem("INVALID_FIXED_WATERMARK_WIDTH", "Watermark fixed width must be a non-negative integer."))?;
    let nudge = || problem("INVALID_NUDGE", "Watermark nudge is invalid.");
    let nudge_px = |name: &str| options.number(&[name], 0.0).filter(|value| safe_integer(*value)).ok_or_else(nudge);
    let (nudge_x, nudge_y) = (nudge_px("nudgeX")?, nudge_px("nudgeY")?);
    let nudge_x_ratio = options.share(&["nudgeXRatio"], "nudgeXPercent", 0.0).ok_or_else(nudge)?;
    let nudge_y_ratio = options.share(&["nudgeYRatio"], "nudgeYPercent", 0.0).ok_or_else(nudge)?;
    let off_canvas = switch(&["allowOffCanvas"], false, "INVALID_ALLOW_OFF_CANVAS", "allowOffCanvas must be a boolean.")?;
    let containment = options
        .choice(&["containment"], &["clamp", "shrink"], "clamp")
        .ok_or_else(|| problem("INVALID_CONTAINMENT", "Watermark containment is unsupported."))?;
    let overwrite = switch(&["overwrite"], true, "INVALID_OVERWRITE", "overwrite must be a boolean.")?;

    // A suffix of an earlier name counts while it says anything.
    let suffix = |name: &str, earlier: &[&str], default: &'static str| {
        let filled = |name: &&str| options.own(name).filter(|node| Text::of(*node).is_some_and(|text| !text.is("")));
        let Some(node) = options.own(name).or_else(|| earlier.iter().find_map(filled)) else { return Ok(Setting::Known(default)) };
        match Text::of(node) {
            Some(text) if safe_name(text) => Ok(Setting::Submitted(node)),
            _ => Err(problem("INVALID_SUFFIX", "The watermark suffix is unsafe.")),
        }
    };
    let unresized_suffix = suffix("unresizedSuffix", &["suffixUnresized", "singleSuffix", "suffix", "socialSuffix"], "_wm")?;
    let resized_suffix = suffix("resizedSuffix", &["suffixResized"], "_lq_wm")?;
    let names_category = |node: &Node<'_>| Text::of(*node).is_some_and(|text| validate_directory_slug(&text.decoded()).is_none());
    let category = match options.own("outputCategorySlug") {
        Some(node) if names_category(&node) => Some(node),
        Some(_) => return Err(problem("INVALID_OUTPUT_CATEGORY", "Choose an output category.")),
        None => options.given(&["outputDir", "outputDirectory"]).filter(names_category),
    };

    let boolean = |name: &str, default: bool| switch(&[name], default, "INVALID_OPTIONS", "Watermark boolean options are invalid.");
    let (trim, before_resize, lossless) =
        (boolean("trimWatermark", true)?, boolean("watermarkBeforeResize", false)?, boolean("webpLossless", false)?);
    let jpeg_background = match options.given(&["jpegBackground"]) {
        None => Setting::Known("white"),
        Some(node) if background(node) => Setting::Submitted(node),
        Some(_) => return Err(problem("INVALID_JPEG_BACKGROUND", "JPEG background must be a valid color.")),
    };
    let archive = |name: &str| switch(&[name], false, "INVALID_ARCHIVE_OPTIONS", "Watermark archive options must be boolean values.");
    let (make_archives, make_cbz) = (archive("makeArchives")?, archive("makeCbz")?);
    let (include_resized, replace_existing) = (archive("archiveIncludeResized")?, archive("replaceExistingArchives")?);
    let archive_format = options
        .choice(&["archiveFormat"], &["zip", "7z"], "zip")
        .ok_or_else(|| problem("INVALID_ARCHIVE_FORMAT", "archiveFormat must be zip or 7z."))?;
    let mut parts = [Setting::Null; NAME_PARTS.len()];
    for (part, (name, default)) in parts.iter_mut().zip(NAME_PARTS) {
        *part = name_part(options, name, default)?;
    }
    let [set_name, prefix, base_name, cbz_prefix] = parts;
    let cbz_from = options
        .choice(&["cbzFrom"], &["unresized", "resized"], "unresized")
        .ok_or_else(|| problem("INVALID_CBZ_SOURCE", "cbzFrom must be unresized or resized."))?;
    if blank(set_name) && blank(prefix) && blank(base_name) {
        return Err(problem("INVALID_ARCHIVE_NAME", "The archive filename must not be empty."));
    }
    let archived = |name: &str, default: f64| {
        counted(options.number(&[name], default), 100.0)
            .ok_or_else(|| problem("INVALID_ARCHIVE_QUALITY", format!("{name} must be an integer from 1 to 100.")))
            .map(Setting::Number)
    };
    let (zip_jpg, zip_webp, cbz_jpg) = (archived("zipJpgQuality", 80.0)?, archived("zipWebpQuality", 90.0)?, archived("cbzJpgQuality", 85.0)?);

    let mut settings = vec![
        ("mode", Setting::Known(mode)),
        ("position", Setting::Known(position)),
        ("marginRatio", Setting::Number(margin_ratio)),
        ("marginPx", Setting::Number(margin_px)),
        ("opacity", Setting::Number(opacity)),
        ("primaryFormat", primary),
        ("secondaryFormat", secondary),
        ("resizedFormat", resized),
        ("quality", Setting::Number(quality)),
        ("maxDimension", if resizes { Setting::Number(dimension) } else { Setting::Null }),
        ("deleteSource", Setting::Flag(delete_source)),
        ("scale", Setting::Number(scale)),
        ("scaleBasis", Setting::Known(scale_basis)),
        ("windowAspect", Setting::Number(window_aspect)),
        ("fixedWatermarkWidthPx", Setting::Number(fixed_width)),
        ("nudgeX", Setting::Number(nudge_x)),
        ("nudgeY", Setting::Number(nudge_y)),
        ("nudgeXRatio", Setting::Number(nudge_x_ratio)),
        ("nudgeYRatio", Setting::Number(nudge_y_ratio)),
        ("allowOffCanvas", Setting::Flag(off_canvas)),
        ("containment", Setting::Known(containment)),
        ("overwrite", Setting::Flag(overwrite)),
        ("unresizedSuffix", unresized_suffix),
        ("resizedSuffix", resized_suffix),
    ];
    settings.extend(category.map(|node| ("outputCategorySlug", Setting::Submitted(node))));
    settings.extend([
        ("trimWatermark", Setting::Flag(trim)),
        ("watermarkBeforeResize", Setting::Flag(before_resize)),
        ("webpLossless", Setting::Flag(lossless)),
        ("jpegBackground", jpeg_background),
        ("makeArchives", Setting::Flag(make_archives)),
        ("archiveFormat", Setting::Known(archive_format)),
        ("archiveIncludeResized", Setting::Flag(include_resized)),
        ("zipJpgQuality", zip_jpg),
        ("zipWebpQuality", zip_webp),
        ("setName", set_name),
        ("archivePrefix", prefix),
        ("zipBaseName", base_name),
        ("makeCbz", Setting::Flag(make_cbz)),
        ("cbzPrefix", cbz_prefix),
        ("cbzFrom", Setting::Known(cbz_from)),
        ("cbzJpgQuality", cbz_jpg),
        ("replaceExistingArchives", Setting::Flag(replace_existing)),
    ]);
    Ok(settings)
}

/// A bundle whose every preset is one ([`bundle`]).
#[derive(Clone, Copy, Debug)]
pub struct Bundle<'a> {
    pub kind: Type,
    presets: Node<'a>,
}

impl<'a> Bundle<'a> {
    /// Its presets in order, each checked again as it is taken, so that only
    /// one is held at a time.
    pub fn presets(self) -> impl Iterator<Item = Checked<(String, Config<'a>)>> {
        self.presets.elements().enumerate().map(move |(at, entry)| bundled(self.kind, entry, at + 1))
    }
}

fn bundled(kind: Type, entry: Node<'_>, at: usize) -> Checked<(String, Config<'_>)> {
    let entry = Object::of(Some(entry), &format!("Preset {at}"))?;
    entry.only(&["displayName", "config"], &format!("Preset {at}"))?;
    let submitted = entry
        .own("displayName")
        .and_then(Text::of)
        .ok_or_else(|| problem(INVALID_NAME, "Preset display name must be a string."))?
        .decoded();
    let display_name = name(&submitted)?.to_owned();
    let settings = entry.own("config");
    if settings.is_some_and(|settings| any_member(settings, &|name| !portable(name))) {
        let message = format!("Preset {at} configuration contains an unsupported or runtime-only field.");
        return Err(problem(FIELD_NOT_ALLOWED, message));
    }
    Ok((display_name, config(kind, settings)?))
}

/// A portable preset bundle, checked in full.
pub fn bundle(node: Node<'_>) -> Checked<Bundle<'_>> {
    let refuse = |message: &str| Err(problem(INVALID_BUNDLE, message));
    let bundle = Object::of(Some(node), "Preset bundle")?;
    let (marker, version) = (bundle.own("creatorcrate"), bundle.own("version"));
    if marker.is_some() != version.is_some() {
        return refuse("Preset bundle metadata is incomplete.");
    }
    let known: &[&str] =
        if marker.is_some() { &["creatorcrate", "version", "operationType", "presets"] } else { &["operationType", "presets"] };
    if bundle.only(known, "").is_err() {
        return refuse("Preset bundle contains an unsupported field.");
    }
    if marker.is_some_and(|marker| !Text::of(marker).is_some_and(|marker| marker.is("processing-presets"))) {
        return refuse("This is not a CreatorCrate processing preset bundle.");
    }
    let kind = bundle.own("operationType").and_then(Text::of).and_then(|kind| Type::parse(&kind.decoded()));
    let Some(kind) = kind else { return Err(problem("INVALID_PRESET_OPERATION", "Preset operation type is unsupported.")) };
    // Version 2 marks prompt rules that may be disabled: releases before them
    // would enable such a rule, and refuse a version they do not know.
    let newest = if kind == Type::WorkflowPrompt { 2.0 } else { 1.0 };
    if version.is_some_and(|version| !number(version).is_some_and(|version| version == 1.0 || version == newest)) {
        return refuse("This processing preset bundle version is unsupported.");
    }
    let Some(presets) = bundle.own("presets").filter(Node::is_array) else {
        return refuse("Preset bundle presets must be an array.");
    };
    let bundle = Bundle { kind, presets };
    bundle.presets().try_for_each(|preset| preset.map(drop))?;
    Ok(bundle)
}

pub const INVALID_SCALE_MAP: &str = "INVALID_SCALE_MAP";

/// A scale map's entries in their order: by width, then height, the default
/// last.
pub fn scale_map(node: Option<Node<'_>>) -> Checked<Vec<(String, f64)>> {
    let invalid = || problem(INVALID_SCALE_MAP, "The watermark window scale map is invalid.");
    let node = node.filter(Node::is_object).ok_or_else(invalid)?;
    let mut entries: Vec<(String, f64)> = Vec::with_capacity(node.members().count());
    for member in node.members() {
        let resolution = Text::of(member.key).ok_or_else(invalid)?.decoded();
        let scale = finite(member.value).filter(|scale| *scale > 0.0).ok_or_else(invalid)?;
        if resolution != "default" && dimensions(&resolution).is_none() {
            return Err(invalid());
        }
        entries.push((resolution, scale));
    }
    entries.sort_by(|(a, _), (b, _)| match (dimensions(a), dimensions(b)) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal),
        (a, b) => a.is_none().cmp(&b.is_none()),
    });
    Ok(entries)
}

/// The width and height of `<width>x<height>`, both without leading zeros.
fn dimensions(resolution: &str) -> Option<[f64; 2]> {
    let side = |digits: &str| {
        let plain = !digits.starts_with('0') && !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
        plain.then(|| digits.parse().ok()).flatten()
    };
    let (width, height) = resolution.split_once('x')?;
    Some([side(width)?, side(height)?])
}

/// The stored text of a scale map's entries.
pub fn scale_map_text(entries: &[(String, f64)]) -> String {
    let mut text = String::from("{");
    for (at, (resolution, scale)) in entries.iter().enumerate() {
        let _ = write!(text, "{}\"{resolution}\":", if at == 0 { "" } else { "," });
        let _ = write_number(*scale, &mut text);
    }
    text.push('}');
    text
}

#[cfg(test)]
mod tests;
