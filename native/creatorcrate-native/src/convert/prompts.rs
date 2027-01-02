//! Workflow Prompt as one durable native operation: selected PNG images, each
//! rewritten in its own place with the prompt in its metadata edited.
//!
//! To the files, the records and the recovery this is a conversion of every
//! image to its own format, so it is one: [`EditingPrompts`] is the staging of
//! `crate::convert` with a specification and a codec operation of its own
//! (`Codec::edit_prompts`), and everything after the staging is shared. It has
//! no originals to keep, move or delete. Each is captured, whole, as its edited
//! image takes its place, and is disposed of only once the edit is registered.
//! Nor does it ask for published releases: as the application has it, an image
//! of one may be edited, and nothing that a release refers to is removed.
//!
//! **An image the rules do not change** is left alone: it is not written,
//! recorded or registered, and its output says why
//! ([`OutputState::Unchanged`](crate::generated::OutputState::Unchanged)). An
//! edit that changes none ends with everything as it was.

use super::*;
use crate::persistence::conversions::PROMPTS as LABEL;

/// What a durable prompt edit is called where it is recorded and reported.
pub(crate) const PROMPTS: generated::Kind = generated::Kind {
    label: LABEL,
    operation: "workflow_prompt_edit",
    output: "edited image",
    outputs: "edits",
    single_round: true,
};

pub struct Prompts;

/// The prompt edit of a batch of images, as continuation steps.
pub type EditingPrompts = Staging<Prompts>;

/// Why an image was left alone, as the application names it in its plans.
const NO_METADATA: &str = "NO_WORKFLOW_METADATA";
const NO_CHANGE: &str = "NO_PROMPT_CHANGES";

/// `edit` as the shared staging goes on with it: an image of the PNG it was, or
/// why there is none.
pub(super) fn edited(edit: crate::codec::Edit) -> Result<Rendered, &'static str> {
    match edit.image {
        Some(image) => Ok(Rendered {
            width: image.width,
            height: image.height,
            byte_size: image.byte_size,
            mime_type: crate::scan::walk::media_type(Format::Png.extension()).to_owned(),
            source_animated: None,
        }),
        None => Err(if edit.metadata_key.is_some() { NO_CHANGE } else { NO_METADATA }),
    }
}

const MEMBERS: [&str; 4] = ["scope", "owner", "options", "edits"];
const SIDES: [&str; 2] = ["positive", "negative"];

/// Refuses an `object` with a member that is none of `names`: what it asks for
/// would be passed over in silence.
fn only(object: Node<'_>, names: &[&str], what: &str) -> Result<(), String> {
    for member in object.members() {
        let known = member.key.text().is_some_and(|key| names.contains(&&*key));
        if !known {
            let key = String::from_utf8_lossy(&member.key.raw()[..member.key.len().min(64)]).into_owned();
            return Err(format!("{what} has no member {key}"));
        }
    }
    Ok(())
}

/// Checks that `options` are rules as the application normalizes them
/// (`normalizePromptEditOptions`), and returns their text, which the codec is
/// given as it is. `None` once `stopped`.
fn rules(options: Option<Node<'_>>, stopped: &dyn Fn() -> bool) -> Result<Option<String>, String> {
    let options = options.filter(Node::is_object).ok_or("the specification requires an \"options\" object")?;
    only(options, &SIDES, "\"options\"")?;
    for (side, rules) in SIDES.into_iter().zip(options.fields(SIDES)) {
        let rules = rules.filter(Node::is_array).ok_or_else(|| format!("\"options\" requires a \"{side}\" array"))?;
        for (index, rule) in rules.elements().enumerate() {
            if index % STOP_INTERVAL == 0 && stopped() {
                return Ok(None);
            }
            let [kind, text, search, replacement, enabled] = rule.fields(["type", "text", "search", "replacement", "enabled"]);
            let given = |value: Option<Node<'_>>| value.is_some_and(|value| value.is_string());
            let whole = match kind.filter(|kind| kind.len() <= token_bytes("replace".len())).and_then(|kind| kind.text()).as_deref() {
                Some("prepend" | "append" | "remove") => given(text),
                Some("replace") => given(search) && given(replacement),
                _ => false,
            };
            if !whole || enabled.is_some_and(|enabled| !matches!(enabled.raw(), b"true" | b"false")) {
                return Err(format!("\"{side}\" rule {index} is not a rule of Workflow Prompt"));
            }
        }
    }
    let text = std::str::from_utf8(options.raw()).map_err(|_| "\"options\" is not text".to_owned())?;
    Ok(Some(text.to_owned()))
}

impl Work for Prompts {
    const KIND: &'static generated::Kind = &PROMPTS;

    /// `{ "scope": the project, "owner": its directory's ownership token,
    /// "options": { "positive": [rules], "negative": [rules] }, "edits":
    /// [{ "asset", "source" }] }`, and nothing else.
    fn decode(bytes: &[u8], paths: usize, grant: &str, names: Names, stopped: &dyn Fn() -> bool) -> Result<Option<ConvertRequest>, String> {
        let Some(root) = accepted(bytes, stopped)? else {
            return Ok(None);
        };
        only(root, &MEMBERS, "the specification of a prompt edit")?;
        let [scope, owner, options, edits] = root.fields(MEMBERS);
        let (project, owner) = granted(scope, owner, grant)?;
        let Some(rules) = rules(options, stopped)? else {
            return Ok(None);
        };
        let format = Format::Png;
        let authorize = |planned: &Conversion| {
            if planned.in_place() {
                Ok(Authorization::Prompts(ConvertAuthorization { source: (planned.asset, planned.source.clone()), in_place: true }))
            } else {
                Err(format!("source {:?} is not a PNG", specification::shown(&planned.source)))
            }
        };
        let Some((conversions, publications)) = selected(("edits", edits), (format, Originals::Keep), paths, names, stopped, &authorize)? else {
            return Ok(None);
        };
        Ok(Some(ConvertRequest {
            kind: Self::KIND,
            project,
            owner,
            format,
            quality: 0,
            rules: Some(rules),
            originals: Originals::Keep,
            conversions,
            // The rules are the user's words, and nothing reads them again.
            registration: Context::parse(Some(&json!({ "operation": "workflow-prompt", "version": 1 })), generated::MAX_OPERATION_CONTEXT_BYTES)?,
            publications,
        }))
    }
}
