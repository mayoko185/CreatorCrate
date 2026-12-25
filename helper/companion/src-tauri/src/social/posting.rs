//! "Mark as posted": the user tells CreatorCrate that they have published the post on a platform.
//!
//! Only the user's click leads to a `POST`, never copying, dragging, or closing the window. The
//! server decides what is posted and how many platforms that makes. If its answer is lost,
//! Companion asks once whether it has the confirmation, and never repeats it by itself.
//!
//! The rules are those of the older helper's `ManualPostingConfirmationController`.

use std::sync::{Condvar, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::api::{NoResult, Refusal, server_date};
use super::failure::Lapse;
use super::release_link::guidance;
use super::session::Prepared;
use super::state::Platform;
use super::transport::Method;
use super::views::Unknown;
use crate::diagnostics::note;

const UNCERTAIN: &str =
    "Companion couldn’t find out whether CreatorCrate got the confirmation. Try again.";
const NOT_RECORDED: &str = "CreatorCrate didn’t get the confirmation. Try again.";
const UNSUPPORTED: &str =
    "This CreatorCrate server didn’t accept the confirmation. Make sure that CreatorCrate is up to date.";
const REFUSED: &str =
    "CreatorCrate doesn’t expect a confirmation for this platform any more. Prepare the post again there.";

const NOT_OWNED: &str = "confirmation_target_not_owned";

/// What Companion knows about the platforms of one post.
pub struct Posting {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    /// Only one request runs at a time.
    busy: bool,
    /// The confirmations that run or wait for their turn.
    confirming: Vec<Platform>,
    revision: u64,
    total: Option<Total>,
    rows: Vec<Row>,
    /// The token no longer works, so nothing can change any more.
    ended: bool,
}

/// As counted by the server. It may include platforms that this post isn't about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Total {
    posted_count: u32,
    total_count: u32,
    is_complete: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    platform: Platform,
    status: Status,
    /// In UTC, as `2026-12-24 15:24:53`.
    posted_at: Option<String>,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    /// Not posted, as far as Companion knows.
    Ready,
    /// The server has said so. This never changes again.
    Posted,
    /// The server may have the confirmation or not.
    Uncertain,
    /// It certainly doesn't have it, and trying again may help.
    Failed,
    /// It can't be confirmed from here any more.
    Unavailable,
}

/// What the page gets.
#[derive(Clone, Debug, Serialize)]
pub struct PostingView {
    /// Grows with every change, because answers may overtake each other.
    revision: u64,
    /// Missing until the server has told.
    total: Option<Total>,
    platforms: Vec<Row>,
}

/// What the server says about one platform.
struct Told {
    /// When it was posted, if it is.
    posted_at: Option<String>,
    total: Total,
}

/// Ends the current request, however it ends.
struct Turn<'a>(&'a Posting, Option<Platform>);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.busy = false;
        state.confirming.retain(|it| Some(*it) != self.1);
        drop(state);
        self.0.changed.notify_all();
    }
}

impl Posting {
    pub fn new(platforms: impl Iterator<Item = Platform>) -> Self {
        let row = |platform| Row {
            platform,
            status: Status::Ready,
            posted_at: None,
            message: String::new(),
        };
        Self {
            state: Mutex::new(State {
                busy: false,
                confirming: Vec::new(),
                revision: 0,
                total: None,
                rows: platforms.map(row).collect(),
                ended: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Asks about every platform. Confirmations of the user go first.
    pub fn check(&self, post: &Prepared) -> PostingView {
        let platforms: Vec<_> = self.state().rows.iter().map(|row| row.platform).collect();
        for platform in platforms {
            let state = self.state();
            let waits = |it: &mut State| it.busy || !it.confirming.is_empty();
            let mut state = self.changed.wait_while(state, waits).unwrap();
            if state.ended {
                break;
            }
            state.busy = true;
            drop(state);
            let _turn = Turn(self, None);
            match read(post, platform) {
                Ok(told) => self.state().told(platform, told),
                Err(problem) if is_final(&problem) => self.state().fail(platform, problem, false),
                // The user hasn't asked for anything, so this isn't their problem. The total
                // stays unknown until the next answer.
                Err(_) => break,
            }
        }
        self.state().view()
    }

    /// Tells the server that the post on `platform` is published.
    pub fn confirm(&self, post: &Prepared, platform: Platform) -> Result<PostingView, Unknown> {
        self.run(post, platform, false)
    }

    /// The same, but first asks whether the server knows it from an earlier attempt.
    pub fn retry(&self, post: &Prepared, platform: Platform) -> Result<PostingView, Unknown> {
        self.run(post, platform, true)
    }

    /// Waits for its turn. A repeated call for the same platform sends nothing and waits for
    /// the first one instead.
    fn run(&self, post: &Prepared, platform: Platform, ask: bool) -> Result<PostingView, Unknown> {
        let mut state = self.state();
        state.row(platform).ok_or(Unknown)?;
        if state.confirming.contains(&platform) {
            let running = |it: &mut State| it.confirming.contains(&platform);
            return Ok(self.changed.wait_while(state, running).unwrap().view());
        }
        state.confirming.push(platform);
        let mut state = self.changed.wait_while(state, |it| it.busy).unwrap();
        state.busy = true;
        let status = state.row(platform).map(|row| row.status);
        let done = state.ended || matches!(status, Some(Status::Posted | Status::Unavailable));
        drop(state);
        let turn = Turn(self, Some(platform));
        if !done {
            let unsure = status == Some(Status::Uncertain);
            self.send(post, platform, ask || unsure, unsure);
        }
        drop(turn);
        Ok(self.state().view())
    }

    /// `unsure` tells whether the server may have an earlier confirmation.
    fn send(&self, post: &Prepared, platform: Platform, ask: bool, unsure: bool) {
        if ask {
            match read(post, platform) {
                Ok(told) => {
                    let posted = told.posted_at.is_some();
                    self.state().told(platform, told);
                    if posted {
                        return;
                    }
                }
                Err(problem) => return self.state().fail(platform, problem, unsure),
            }
        }
        match write(post, platform) {
            Ok(told) => return self.state().told(platform, told),
            Err(problem) if is_final(&problem) => {
                return self.state().fail(platform, problem, false);
            }
            Err(_) => {}
        }
        // Perhaps the server has it, and only the answer was lost or damaged.
        let read = read(post, platform);
        let mut state = self.state();
        match read {
            Ok(told) => {
                let posted = told.posted_at.is_some();
                state.told(platform, told);
                if !posted {
                    state.set(platform, Status::Failed, NOT_RECORDED);
                }
            }
            Err(problem) => state.fail(platform, problem, true),
        }
    }
}

impl State {
    fn row(&self, platform: Platform) -> Option<&Row> {
        self.rows.iter().find(|row| row.platform == platform)
    }

    fn set(&mut self, platform: Platform, status: Status, message: &str) {
        note(format_args!("Social Poster confirmation for {}: {status:?}", platform.name()));
        self.revision += 1;
        if let Some(row) = self.rows.iter_mut().find(|row| row.platform == platform) {
            row.status = status;
            row.message = message.into();
        }
    }

    fn told(&mut self, platform: Platform, told: Told) {
        self.total = Some(told.total);
        let before = self.row(platform).map(|row| row.status);
        if told.posted_at.is_some() {
            self.set(platform, Status::Posted, "");
            if let Some(row) = self.rows.iter_mut().find(|row| row.platform == platform) {
                row.posted_at = told.posted_at;
            }
        } else if matches!(before, Some(Status::Uncertain | Status::Failed)) {
            self.set(platform, Status::Failed, NOT_RECORDED);
        } else if before != Some(Status::Posted) {
            self.set(platform, Status::Ready, "");
        }
    }

    /// `unsure` tells whether the server may have the confirmation nevertheless.
    fn fail(&mut self, platform: Platform, problem: NoResult, unsure: bool) {
        let open = if unsure { Status::Uncertain } else { Status::Failed };
        match problem {
            NoResult::Lapsed(lapse) => {
                self.end(guidance(lapse));
                if unsure {
                    let text = "Companion couldn’t find out whether CreatorCrate got the confirmation.";
                    self.set(platform, Status::Unavailable, &format!("{text} {}", guidance(lapse)));
                }
            }
            // A session that was finished isn't superseded by the next one. It only loses the
            // platforms that this includes.
            NoResult::Refused(refusal) if refusal.is(409, NOT_OWNED) => {
                self.set(platform, Status::Unavailable, guidance(Lapse::Superseded));
            }
            NoResult::Refused(refusal) if is_known(&refusal) => {
                self.set(platform, Status::Unavailable, REFUSED);
            }
            NoResult::Refused(_) | NoResult::Unsupported => self.set(platform, open, UNSUPPORTED),
            NoResult::NotSent(failure) => self.set(platform, open, failure.message()),
            NoResult::NoAnswer => {
                self.set(platform, open, if unsure { UNCERTAIN } else { NOT_RECORDED });
            }
        }
    }

    /// All platforms use the same token.
    fn end(&mut self, message: &str) {
        self.ended = true;
        let open = self.rows.iter().filter(|row| row.status != Status::Posted);
        for platform in open.map(|row| row.platform).collect::<Vec<_>>() {
            self.set(platform, Status::Unavailable, message);
        }
    }

    fn view(&self) -> PostingView {
        PostingView {
            revision: self.revision,
            total: self.total,
            platforms: self.rows.clone(),
        }
    }
}

/// Whether the server certainly didn't record the confirmation.
fn is_final(problem: &NoResult) -> bool {
    match problem {
        NoResult::Lapsed(_) | NoResult::NotSent(_) => true,
        NoResult::Refused(refusal) => is_known(refusal),
        NoResult::Unsupported | NoResult::NoAnswer => false,
    }
}

/// Only the refusals that the server's contract contains.
fn is_known(refusal: &Refusal) -> bool {
    [NOT_OWNED, "confirmation_conflict", "platform_not_ready"]
        .iter()
        .any(|code| refusal.is(409, code))
}

fn read(post: &Prepared, platform: Platform) -> Result<Told, NoResult> {
    ask(post, Method::Get, platform)
}

/// Has no body at all, not even an empty JSON object. The server refuses anything else.
fn write(post: &Prepared, platform: Platform) -> Result<Told, NoResult> {
    let told = ask(post, Method::Post, platform)?;
    // Success means that it is posted. An answer that says otherwise proves nothing.
    if told.posted_at.is_some() { Ok(told) } else { Err(NoResult::Unsupported) }
}

fn ask(post: &Prepared, method: Method, platform: Platform) -> Result<Told, NoResult> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Answer {
        ok: bool,
        session_id: String,
        platform: Platform,
        status: String,
        #[serde(deserialize_with = "Option::deserialize")]
        posted_at: Option<String>,
        completion: Total,
    }
    let path = format!("platforms/{}/posted", platform.name());
    post.publish(method, &path, None, |answer: Answer| {
        let total = answer.completion;
        let complete = total.total_count > 0 && total.posted_count == total.total_count;
        let consistent = match &answer.posted_at {
            Some(date) => answer.status == "posted" && server_date(date).is_some(),
            None => answer.status == "ready",
        };
        let valid = answer.ok
            && post.publishing.is_session(&answer.session_id)
            && answer.platform == platform
            && consistent
            && total.posted_count <= total.total_count
            && total.is_complete == complete;
        valid.then_some(Told {
            posted_at: answer.posted_at,
            total,
        })
    })
}

#[cfg(test)]
mod tests;
