//! What each Social Poster window shows, and what its page may ask for.
//!
//! [`Views`] is the [`Presenter`] of the sessions. It keeps a [`View`] for each window until
//! that is closed, and only knows windows through a [`Host`], so that all of this can be tested
//! without any.
//!
//! A page gets a [`Snapshot`] of its own session. It never gets tokens, the link or paths,
//! except for the folders in a question. It names platforms and files with the identifiers from
//! there, and never sends a path.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::api::{Asset, Content, Role};
use super::failure::{Failure, MediaFailure};
use super::media::MediaProvenance;
use super::preview;
use super::report::{Circumstances, Report};
use super::session::{Decision, Prepared, Presenter, Question, Reply, SessionId, Step};
use super::state::Platform;
use crate::diagnostics::note;
use crate::origin::InstallOrigin;

/// For a window to appear and load its page. The first WebView after a cold start takes
/// seconds.
const LOAD_TIME: Duration = Duration::from_secs(30);
/// For the page to show a post.
const SHOW_TIME: Duration = Duration::from_secs(15);

/// The windows themselves. Everything here may be called on any thread but the main one.
pub trait Host: Send + Sync + 'static {
    /// Creates the window of a session unless `wanted` returns `false` right before that.
    /// Returns whether there is one.
    fn open(&self, session: &SessionId, wanted: Box<dyn Fn() -> bool + Send>) -> bool;
    /// The page has to ask for its [`Snapshot`] again.
    fn changed(&self, session: &SessionId);
    fn rename(&self, session: &SessionId, title: &str);
    /// Must not wait for the window. Only [`Self::windows`] tells whether it has closed.
    fn close(&self, session: &SessionId);
    /// The sessions of all windows that exist, also of those that should have closed.
    fn windows(&self) -> Vec<SessionId>;
    /// Shows this without a window of Companion.
    fn alert(&self, text: &str);
}

/// Clones share everything.
#[derive(Clone)]
pub struct Views(Arc<Inner>);

struct Inner {
    host: Box<dyn Host>,
    views: Mutex<HashMap<SessionId, View>>,
    changed: Condvar,
    questions: AtomicU64,
    load_time: Duration,
    show_time: Duration,
}

struct View {
    server: Option<InstallOrigin>,
    step: Option<Step>,
    /// The page has asked for its state, so it is working.
    loaded: bool,
    question: Option<(u64, Question, Reply)>,
    prepared: Option<Arc<Prepared>>,
    /// The page has said that the post is there for the user.
    shown: bool,
    /// The server knows it as well.
    ready: bool,
    report: Option<Report>,
}

/// What a page shows.
#[derive(Debug, Serialize)]
#[serde(tag = "phase", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Snapshot {
    Preparing {
        server: Option<String>,
        step: &'static str,
        done: Option<usize>,
        total: Option<usize>,
    },
    Question {
        /// Belongs to the answer, so that it can't be taken for that of another question.
        id: String,
        server: String,
        /// Missing if this is about the server itself.
        folder: Option<String>,
        /// The folder around it, if the user can allow that instead.
        parent: Option<String>,
    },
    Publishing {
        server: String,
        release: u32,
        title: String,
        /// Until then the user can only look.
        ready: bool,
        platforms: Vec<PlatformView>,
        has_downloads: bool,
        /// Whether the page reports presses instead of movements. See `drag`.
        drags_start_natively: bool,
    },
    Failed {
        server: Option<String>,
        report: Report,
    },
}

#[derive(Debug, Serialize)]
pub struct PlatformView {
    id: Platform,
    name: &'static str,
    /// Only Patreon has one of its own.
    title: Option<String>,
    body: String,
    assets: Vec<AssetView>,
}

#[derive(Debug, Serialize)]
pub struct AssetView {
    id: String,
    name: String,
    role: &'static str,
    size: u64,
    kind: preview::Kind,
    /// Otherwise Companion has downloaded it.
    local: bool,
    /// Below the project folder, and the name of the download if it had to be changed.
    location: String,
    /// Why the file can't be used.
    problem: Option<&'static str>,
}

/// The texts that can be copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Field {
    Title,
    Body,
}

/// The page asked for something that its session doesn't have, at least not now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unknown;

impl Views {
    pub fn new(host: impl Host) -> Self {
        Self::with(host, LOAD_TIME, SHOW_TIME)
    }

    fn with(host: impl Host, load_time: Duration, show_time: Duration) -> Self {
        Self(Arc::new(Inner {
            host: Box::new(host),
            views: Mutex::default(),
            changed: Condvar::new(),
            questions: AtomicU64::new(1),
            load_time,
            show_time,
        }))
    }

    fn views(&self) -> MutexGuard<'_, HashMap<SessionId, View>> {
        self.0.views.lock().unwrap()
    }

    /// Changes a view if its window is still open.
    fn update<T>(&self, session: &SessionId, change: impl FnOnce(&mut View) -> T) -> Option<T> {
        let result = self.views().get_mut(session).map(change);
        self.0.changed.notify_all();
        result
    }

    /// Waits until `reached`. Returns whether that is so, or `None` if the window is closed.
    fn wait(
        &self,
        session: &SessionId,
        limit: Duration,
        reached: impl Fn(&View) -> bool,
    ) -> Option<bool> {
        let until = Instant::now() + limit;
        let mut views = self.views();
        loop {
            let view = views.get(session)?;
            let left = until.saturating_duration_since(Instant::now());
            if reached(view) || left.is_zero() {
                return Some(reached(view));
            }
            views = self.0.changed.wait_timeout(views, left).unwrap().0;
        }
    }

    /// The window is gone, or about to be. Nothing of its session stays in use here.
    pub fn closed(&self, session: &SessionId) {
        let view = self.views().remove(session);
        self.0.changed.notify_all();
        // Outside of the lock, because this may delete files.
        drop(view);
    }

    /// Whether any window is open.
    #[cfg(test)]
    pub fn any(&self) -> bool {
        !self.views().is_empty()
    }

    /// What the page of this session has to show. May block while it looks at the files.
    pub fn snapshot(&self, session: &SessionId) -> Result<Snapshot, Unknown> {
        let publishing = self.update(session, |view| {
            view.loaded = true;
            match &view.prepared {
                Some(prepared) => Err((prepared.clone(), view.ready)),
                None => Ok(view.snapshot()),
            }
        });
        match publishing.ok_or(Unknown)? {
            Ok(snapshot) => Ok(snapshot),
            Err((prepared, ready)) => Ok(publishing_snapshot(&prepared, ready)),
        }
    }

    /// The page shows the post now, and the user can work with it.
    pub fn confirm_shown(&self, session: &SessionId) -> Result<(), Unknown> {
        let confirmed = self.update(session, |view| {
            view.shown = view.prepared.is_some();
            view.shown
        });
        if confirmed == Some(true) { Ok(()) } else { Err(Unknown) }
    }

    /// Passes on what the user decided about the question `id`.
    pub fn answer(&self, session: &SessionId, id: &str, decision: Decision) -> Result<(), Unknown> {
        let reply = self.update(session, |view| {
            let asked = view.question.take_if(|(asked, question, _)| {
                asked.to_string() == id && question.accepts(decision)
            });
            asked.map(|(_, _, reply)| reply)
        });
        reply.flatten().ok_or(Unknown)?.decide(decision);
        self.0.host.changed(session);
        Ok(())
    }

    /// The post, once the page has been told of it.
    pub fn post(&self, session: &SessionId) -> Result<Arc<Prepared>, Unknown> {
        self.views().get(session).and_then(|view| view.prepared.clone()).ok_or(Unknown)
    }

    /// The post, once the server knows that it is ready. Only from then on it accepts requests
    /// about the release link and "Mark as posted".
    pub fn ready_post(&self, session: &SessionId) -> Result<Arc<Prepared>, Unknown> {
        let views = self.views();
        let view = views.get(session).filter(|view| view.ready).ok_or(Unknown)?;
        view.prepared.clone().ok_or(Unknown)
    }

    pub fn report(&self, session: &SessionId) -> Result<String, Unknown> {
        let views = self.views();
        let report = views.get(session).and_then(|view| view.report.as_ref());
        report.map(|report| report.text.clone()).ok_or(Unknown)
    }

    #[cfg(test)]
    pub fn sessions(&self) -> Vec<SessionId> {
        self.views().keys().cloned().collect()
    }
}

impl View {
    fn server(&self) -> Option<String> {
        self.server.as_ref().map(ToString::to_string)
    }

    /// Without the post, which takes longer.
    fn snapshot(&self) -> Snapshot {
        if let Some(report) = &self.report {
            return Snapshot::Failed {
                server: self.server(),
                report: report.clone(),
            };
        }
        if let Some((id, question, _)) = &self.question {
            let (server, folder, parent) = match question {
                Question::TrustServer { server } => (server, None, None),
                Question::TrustFolder { server, folder, parent } => {
                    (server, Some(folder.clone()), parent.clone())
                }
            };
            return Snapshot::Question {
                id: id.to_string(),
                server: server.to_string(),
                folder,
                parent,
            };
        }
        let (done, total) = match self.step {
            Some(Step::Files { done, total } | Step::Downloading { done, total }) => {
                (Some(done), Some(total))
            }
            _ => (None, None),
        };
        Snapshot::Preparing {
            server: self.server(),
            step: self.step.unwrap_or(Step::Checking).label(),
            done,
            total,
        }
    }
}

fn publishing_snapshot(prepared: &Prepared, ready: bool) -> Snapshot {
    let platform = |content: &Content| PlatformView {
        id: content.platform,
        name: content.platform.label(),
        title: (content.platform == Platform::Patreon).then(|| content.title.clone()),
        body: content.body.clone(),
        assets: content.assets.iter().map(|asset| asset_view(prepared, asset, ready)).collect(),
    };
    Snapshot::Publishing {
        server: prepared.server().to_string(),
        release: prepared.release,
        title: prepared.title().to_owned(),
        ready,
        platforms: prepared.contents.iter().map(platform).collect(),
        has_downloads: prepared.has_downloads(),
        drags_start_natively: cfg!(target_os = "linux"),
    }
}

fn asset_view(prepared: &Prepared, asset: &Asset, ready: bool) -> AssetView {
    let local = prepared.provenance(asset.id) == Some(MediaProvenance::Local);
    let renamed = prepared.file_name(asset.id).filter(|name| !local && *name != asset.name);
    // All files were checked a moment before the post is shown for the first time, and slow
    // drives must not hold that up.
    let checked = if ready { prepared.files(&[asset.id]).map(drop) } else { Ok(()) };
    AssetView {
        id: asset.id.to_string(),
        name: asset.name.clone(),
        role: match asset.role {
            Role::Primary => "Primary",
            Role::Preview => "Preview",
            Role::Attachment => "Attachment",
        },
        size: asset.size,
        kind: preview::Kind::of(asset),
        local,
        location: match renamed {
            Some(name) => format!("{}, staged as {name}", asset.relative_path),
            None => asset.relative_path.clone(),
        },
        problem: checked.err().map(|(_, failure)| short_problem(failure)),
    }
}

fn short_problem(failure: MediaFailure) -> &'static str {
    match failure {
        MediaFailure::Missing => "Missing",
        MediaFailure::SizeMismatch => "Changed",
        MediaFailure::FolderNotTrusted => "Not allowed any more",
        _ => "Not usable",
    }
}

impl Prepared {
    /// Every platform has the title of the release. There is at least one.
    pub fn title(&self) -> &str {
        self.contents.first().map_or("", |content| &content.title)
    }

    fn content(&self, platform: Platform) -> Result<&Content, Unknown> {
        self.contents.iter().find(|content| content.platform == platform).ok_or(Unknown)
    }

    /// Exactly what the server sent, for the clipboard.
    pub fn text(&self, platform: Platform, field: Field) -> Result<&str, Unknown> {
        let content = self.content(platform)?;
        match field {
            Field::Body => Ok(&content.body),
            Field::Title if platform == Platform::Patreon => Ok(&content.title),
            Field::Title => Err(Unknown),
        }
    }

    /// The assets that a page means with `ids`, in the order of the release. Nothing that isn't
    /// exactly one of the identifiers of this platform is accepted.
    pub fn select(&self, platform: Platform, ids: &[String]) -> Result<Vec<u64>, Unknown> {
        let assets = &self.content(platform)?.assets;
        let named = |asset: &Asset| ids.iter().any(|id| *id == asset.id.to_string());
        let selected: Vec<_> = assets.iter().filter(|it| named(it)).map(|it| it.id).collect();
        let known = |id: &String| selected.iter().any(|it| it.to_string() == *id);
        if ids.iter().all(known) { Ok(selected) } else { Err(Unknown) }
    }

    pub fn asset(&self, id: &str) -> Result<&Asset, Unknown> {
        let mut assets = self.contents.iter().flat_map(|content| &content.assets);
        assets.find(|asset| asset.id.to_string() == id).ok_or(Unknown)
    }

    /// Tells the user why this file can't be used any more, and what helps.
    pub fn explain(&self, asset: u64, failure: MediaFailure) -> String {
        let mut assets = self.contents.iter().flat_map(|content| &content.assets);
        let name = assets.find(|it| it.id == asset).map_or("A file", |it| &it.name);
        let downloaded = self.provenance(asset) == Some(MediaProvenance::Staged);
        let problem = match failure {
            MediaFailure::Missing if downloaded => {
                "is no longer among Companion’s downloads, and CreatorCrate sends the files of a post only once"
            }
            MediaFailure::Missing => "is no longer where it was",
            MediaFailure::SizeMismatch => "has changed since the post was prepared",
            MediaFailure::FolderNotTrusted => "is in a folder that you no longer allow this server to use",
            _ => "can’t be used any more",
        };
        format!(
            "Nothing was dragged, because “{name}” {problem}. Leave it out of the selection, or close this window and prepare the post again in CreatorCrate."
        )
    }
}

impl Presenter for Views {
    fn open(&self, session: &SessionId, server: Option<&InstallOrigin>) -> Result<(), Failure> {
        let view = View {
            server: server.cloned(),
            step: None,
            loaded: false,
            question: None,
            prepared: None,
            shown: false,
            ready: false,
            report: None,
        };
        self.views().insert(session.clone(), view);
        // A reset may close all windows before this one exists.
        let (views, id) = (self.clone(), session.clone());
        let wanted = Box::new(move || views.views().contains_key(&id));
        let opened = self.0.host.open(session, wanted);
        // Without the page there is nobody to ask, and the link would be used for nothing.
        match self.wait(session, if opened { self.0.load_time } else { Duration::ZERO }, |it| it.loaded) {
            Some(true) => Ok(()),
            None => Err(Failure::Cancelled),
            Some(false) => {
                self.closed(session);
                self.0.host.close(session);
                Err(Failure::NotPresented)
            }
        }
    }

    fn alert(&self, failure: Failure) {
        note(format_args!("Social Poster failure shown without a window: {}", failure.code()));
        self.0.host.alert(&format!("{}\n\nCode: {}", failure.message(), failure.code()));
    }

    fn ask(&self, session: &SessionId, question: Question, reply: Reply) {
        let id = self.0.questions.fetch_add(1, Ordering::Relaxed);
        self.update(session, |view| view.question = Some((id, question, reply)));
        self.0.host.changed(session);
    }

    fn progress(&self, session: &SessionId, step: Step) {
        self.update(session, |view| view.step = Some(step));
        self.0.host.changed(session);
    }

    fn present(&self, prepared: Arc<Prepared>) -> bool {
        let session = prepared.id.clone();
        let title = prepared.title().to_owned();
        if self.update(&session, |view| view.prepared = Some(prepared)).is_none() {
            return false;
        }
        self.0.host.rename(&session, &title);
        self.0.host.changed(&session);
        self.wait(&session, self.0.show_time, |view| view.shown) == Some(true)
    }

    fn ready(&self, session: &SessionId) {
        self.update(session, |view| view.ready = true);
        self.0.host.changed(session);
    }

    fn failed(&self, session: &SessionId, failure: Failure, platform: Option<Platform>) {
        let released = self.update(session, |view| {
            let circumstances = Circumstances {
                failure,
                platform,
                step: view.step,
                server: view.server(),
                release: view.prepared.as_ref().map(|prepared| prepared.release),
            };
            view.report = Some(Report::new(&circumstances, SystemTime::now()));
            view.ready = false;
            (view.prepared.take(), view.question.take())
        });
        // `None` if the user has closed the window, who then knows.
        if released.is_none() {
            return;
        }
        drop(released);
        if failure == Failure::NotPresented {
            // The page doesn't work, so it can't show this either. The message comes first, because
            // Companion could end with its last window.
            self.alert(failure);
            self.closed(session);
            self.0.host.close(session);
            return;
        }
        self.0.host.changed(session);
    }

    fn close_all(&self) {
        let views = std::mem::take(&mut *self.views());
        self.0.changed.notify_all();
        for session in views.keys() {
            self.0.host.close(session);
        }
    }

    fn all_closed(&self) -> bool {
        // `views` has forgotten them, whether or not they could be closed.
        let windows = self.0.host.windows();
        for session in &windows {
            self.0.host.close(session);
        }
        windows.is_empty()
    }
}

#[cfg(test)]
pub mod tests;
