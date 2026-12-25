//! The release link: one address for the whole release, which CreatorCrate and every platform of
//! the post share. Others may change it at the same time.
//!
//! The server only accepts a new link together with the one it replaces, exactly as stored. The
//! page never gets to choose that one. If the answer to a change is lost, Companion asks once
//! what the server has now, and never repeats the change by itself.
//!
//! The rules are those of the older helper's `ManualReleaseLinkController`.

use std::sync::{Condvar, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::api::{NoResult, Refusal};
use super::failure::{Failure, Lapse, Lifetime};
use super::session::Prepared;
use super::transport::Method;
use crate::diagnostics::note;

const CONFLICT: &str =
    "The release link was changed in CreatorCrate since you loaded it. Choose which one to use.";
const INVALID: &str =
    "This isn’t a complete web address. Enter one that starts with https:// or http://.";
const NOT_SAVED: &str = "The release link wasn’t saved. Try again.";
const NOT_LOADED: &str = "The release link couldn’t be loaded. Try again.";
const UNCERTAIN: &str =
    "Companion couldn’t find out whether the release link was saved. Reload to check.";
const UNSUPPORTED: &str =
    "This CreatorCrate server didn’t accept requests about the release link. Make sure that CreatorCrate is up to date.";

/// `None` means that the release has none. Never empty.
type Link = Option<String>;

/// What Companion knows about the release link of one post.
#[derive(Default)]
pub struct ReleaseLink {
    state: Mutex<State>,
    idle: Condvar,
}

#[derive(Default)]
struct State {
    /// Only one request runs at a time.
    busy: bool,
    revision: u64,
    /// What the server had last. Missing until it has told.
    known: Option<Link>,
    /// A change whose result nobody knows.
    unresolved: Option<Change>,
    status: Status,
    message: String,
    /// The token no longer works, so nothing can change any more.
    ended: bool,
}

#[derive(Clone)]
struct Change {
    to: Link,
    from: Link,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    /// Nothing has happened since the link was loaded.
    #[default]
    Idle,
    Saved,
    /// The user has to choose between two links.
    Conflict,
    /// The server refused the entered link.
    Invalid,
    /// Nothing was changed, and trying again may help.
    Failed,
    /// The last change may have worked or not.
    Uncertain,
    /// The link can't be changed from here.
    Unavailable,
}

/// What the page gets.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkView {
    /// Grows with every change, because answers may overtake each other.
    revision: u64,
    loaded: bool,
    /// What the server has.
    link: Link,
    status: Status,
    message: String,
    /// Whether it makes sense to ask the server again.
    can_reload: bool,
}

/// How the user resolves a conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    Server,
    Mine,
}

/// What the server had when Companion asked about a [`Change`].
#[derive(PartialEq)]
enum Outcome {
    Happened,
    DidNotHappen,
    SomethingElse,
}

/// Ends the current request, however it ends.
struct Turn<'a>(&'a ReleaseLink);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.state().busy = false;
        self.0.idle.notify_all();
    }
}

impl ReleaseLink {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Runs `work` unless something else runs already. Then this waits for that instead, and
    /// returns its result.
    fn alone(&self, work: impl FnOnce()) -> LinkView {
        let mut state = self.state();
        if state.busy {
            state = self.idle.wait_while(state, |state| state.busy).unwrap();
            return state.view();
        }
        state.busy = true;
        drop(state);
        let turn = Turn(self);
        work();
        drop(turn);
        self.state().view()
    }

    /// Asks the server. `draft` is what the user has entered but not saved, and stays theirs: if
    /// the server's link has changed below it, that is a conflict.
    pub fn load(&self, post: &Prepared, draft: Option<&str>) -> LinkView {
        self.alone(|| {
            if self.state().ended {
                return;
            }
            let read = read(post);
            let mut state = self.state();
            match read {
                Ok(link) if state.unresolved.is_some() => {
                    state.reconcile(link);
                }
                Ok(link) => {
                    let differs = draft.is_some_and(|draft| stored(draft) != link);
                    let changed = state.known.as_ref().is_some_and(|known| *known != link);
                    let open = state.status == Status::Conflict;
                    state.known = Some(link);
                    if differs && (changed || open) {
                        state.set(Status::Conflict, CONFLICT);
                    } else {
                        state.set(Status::Idle, "");
                    }
                }
                Err(problem) => state.fail(problem, NOT_LOADED),
            }
        })
    }

    /// Replaces the link that was loaded last. Does nothing during a conflict, which has to be
    /// resolved first.
    pub fn save(&self, post: &Prepared, link: &str) -> LinkView {
        self.alone(|| {
            if self.state().status != Status::Conflict {
                self.change(post, stored(link));
            }
        })
    }

    /// [`Choice::Mine`] replaces the server's link that the user has just seen, not whatever is
    /// there by now.
    pub fn resolve(&self, post: &Prepared, choice: Choice, mine: &str) -> LinkView {
        self.alone(|| {
            let mut state = self.state();
            if state.status != Status::Conflict {
                return;
            }
            match choice {
                Choice::Server => state.set(Status::Idle, ""),
                Choice::Mine => {
                    drop(state);
                    self.change(post, stored(mine));
                }
            }
        })
    }

    fn change(&self, post: &Prepared, to: Link) {
        let state = self.state();
        // Without a link to replace there is nothing to compare with.
        let (Some(mut from), false) = (state.known.clone(), state.ended) else {
            return;
        };
        let unresolved = state.unresolved.is_some();
        drop(state);
        if unresolved {
            // Otherwise a change that did happen would look like one of somebody else.
            match self.settle(post) {
                Some(Outcome::Happened) if self.state().known.as_ref() == Some(&to) => return,
                Some(Outcome::Happened | Outcome::DidNotHappen) => {}
                Some(Outcome::SomethingElse) | None => return,
            }
            from = self.state().known.clone().unwrap_or_default();
        }

        let written = write(post, &to, &from);
        let mut state = self.state();
        match written {
            Ok((link, changed)) if link == to => return state.saved(link, changed),
            Err(NoResult::Refused(refusal)) if refusal.is(422, "validation_failed") => {
                return state.set(Status::Invalid, INVALID);
            }
            Err(NoResult::Refused(refusal)) if server_link(&refusal).is_some() => {
                state.known = server_link(&refusal);
                return state.set(Status::Conflict, CONFLICT);
            }
            Err(problem) if is_final(&problem) => return state.fail(problem, NOT_SAVED),
            // Perhaps the change happened, and only the answer was lost or damaged.
            Ok(_) | Err(_) => state.unresolved = Some(Change { to, from }),
        }
        drop(state);
        self.settle(post);
    }

    /// Finds out what became of the unresolved change, with one question.
    fn settle(&self, post: &Prepared) -> Option<Outcome> {
        let read = read(post);
        let mut state = self.state();
        match read {
            Ok(link) => state.reconcile(link),
            Err(problem) => {
                state.fail(problem, UNCERTAIN);
                None
            }
        }
    }
}

impl State {
    fn set(&mut self, status: Status, message: impl Into<String>) {
        note(format_args!("Social Poster release link: {status:?}"));
        self.revision += 1;
        self.status = status;
        self.message = message.into();
    }

    fn saved(&mut self, link: Link, changed: bool) {
        let message = match (&link, changed) {
            (None, true) => "Cleared. The release has no link now.",
            (None, false) => "The release had no link already.",
            (Some(_), true) => "Saved.",
            (Some(_), false) => "CreatorCrate had this link already.",
        };
        self.known = Some(link);
        self.set(Status::Saved, message);
    }

    /// The server has `link`. Compares that with the change whose result was unknown.
    fn reconcile(&mut self, link: Link) -> Option<Outcome> {
        let change = self.unresolved.take()?;
        if link == change.to {
            self.saved(link, change.to != change.from);
            return Some(Outcome::Happened);
        }
        self.known = Some(link);
        if self.known.as_ref() == Some(&change.from) {
            self.set(Status::Failed, NOT_SAVED);
            return Some(Outcome::DidNotHappen);
        }
        self.set(Status::Conflict, CONFLICT);
        Some(Outcome::SomethingElse)
    }

    /// There is no result. `otherwise` is for when trying again is all that can be said.
    fn fail(&mut self, problem: NoResult, otherwise: &str) {
        let (status, message) = match problem {
            NoResult::Lapsed(lapse) => {
                self.ended = true;
                (Status::Unavailable, guidance(lapse))
            }
            NoResult::Refused(refusal) => match refusal_text(&refusal) {
                Some(text) => (Status::Unavailable, text),
                None => (Status::Failed, UNSUPPORTED),
            },
            NoResult::NotSent(failure) => (Status::Failed, failure.message()),
            NoResult::Unsupported => (Status::Failed, UNSUPPORTED),
            NoResult::NoAnswer => (Status::Failed, otherwise),
        };
        if self.unresolved.is_none() {
            // Not being able to look again doesn't resolve a conflict.
            let open = self.status == Status::Conflict && status == Status::Failed;
            self.set(if open { Status::Conflict } else { status }, message);
        } else if status == Status::Unavailable {
            let text = "Companion couldn’t find out whether your last change was saved.";
            self.set(status, format!("{text} {message}"));
        } else {
            self.set(Status::Uncertain, UNCERTAIN);
        }
    }

    fn view(&self) -> LinkView {
        LinkView {
            revision: self.revision,
            loaded: self.known.is_some(),
            link: self.known.clone().flatten(),
            status: self.status,
            message: self.message.clone(),
            can_reload: !self.ended,
        }
    }
}

/// What helps once the token no longer works. Companion can't get a new one by itself.
pub fn guidance(lapse: Lapse) -> &'static str {
    Failure::Capability(Lifetime::Publishing, lapse).message()
}

/// Whether the server certainly didn't do what was asked.
fn is_final(problem: &NoResult) -> bool {
    match problem {
        NoResult::Lapsed(_) | NoResult::NotSent(_) => true,
        NoResult::Refused(refusal) => refusal_text(refusal).is_some(),
        NoResult::Unsupported | NoResult::NoAnswer => false,
    }
}

/// Only for the refusals that the server's contract contains.
fn refusal_text(refusal: &Refusal) -> Option<&'static str> {
    if refusal.is(409, "release_link_not_eligible") {
        Some(
            "This window can’t change the release link any more, because the post was prepared again or its platforms have changed. Use the newer window, or prepare the post again in CreatorCrate.",
        )
    } else if refusal.is(409, "release_not_editable") {
        Some("The release or its project is archived, so the release link can’t be changed.")
    } else if refusal.is(404, "release_not_found") {
        Some("CreatorCrate no longer has this release.")
    } else {
        None
    }
}

/// The link that a conflict is about.
fn server_link(refusal: &Refusal) -> Option<Link> {
    if !refusal.is(409, "release_link_conflict") {
        return None;
    }
    match refusal.field("currentReleaseLink")? {
        Value::Null => Some(None),
        Value::String(link) if !link.is_empty() => Some(Some(link.clone())),
        _ => None,
    }
}

const PATH: &str = "release-link";

fn read(post: &Prepared) -> Result<Link, NoResult> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Answer {
        ok: bool,
        session_id: String,
        /// Without this, a missing field would mean that there is no link.
        #[serde(deserialize_with = "Option::deserialize")]
        release_link: Link,
    }
    post.publish(Method::Get, PATH, None, |answer: Answer| {
        let valid = answer.ok
            && post.publishing.is_session(&answer.session_id)
            && answer.release_link.as_deref() != Some("");
        valid.then_some(answer.release_link)
    })
}

/// Returns what the server has now, and whether that is new.
fn write(post: &Prepared, to: &Link, from: &Link) -> Result<(Link, bool), NoResult> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Answer {
        ok: bool,
        session_id: String,
        #[serde(deserialize_with = "Option::deserialize")]
        release_link: Link,
        changed: bool,
    }
    let body = json!({ "releaseLink": to, "expectedReleaseLink": from }).to_string();
    post.publish(Method::Patch, PATH, Some(&body), |answer: Answer| {
        let valid = answer.ok && post.publishing.is_session(&answer.session_id);
        valid.then_some((answer.release_link, answer.changed))
    })
}

/// What the server would store: JavaScript's `trim`, and nothing instead of an empty text.
fn stored(link: &str) -> Link {
    let space = |it: char| (it.is_whitespace() && it != '\u{85}') || it == '\u{feff}';
    let link = link.trim_matches(space);
    (!link.is_empty()).then(|| link.to_owned())
}

#[cfg(test)]
mod tests;
