//! Starts a session for every `creatorcrate-social://` link and ends all of them for a reset.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tauri::async_runtime::{JoinHandle, spawn_blocking};

use super::failure::Failure;
use super::request::{LinkError, Request};
use super::session::{self, Presenter, Services, SessionId};
use super::staging::Staging;
use super::transport::{Cancellation, Lookup, system_lookup};
use super::trust::TrustStore;
use crate::activation::Activation;
use crate::diagnostics::note;
use crate::lifecycle::Work;
use crate::paths::Paths;
use crate::reset;

/// How often [`SocialPoster::stop_all`] looks whether the windows have closed.
const CLOSE_INTERVAL: Duration = Duration::from_millis(50);

/// Clones share everything.
#[derive(Clone)]
pub struct SocialPoster(Arc<Inner>);

struct Inner {
    services: Services,
    presenter: Mutex<Option<Arc<dyn Presenter>>>,
    sessions: Sessions,
}

/// The sessions that prepare something or use files.
#[derive(Clone, Default)]
struct Sessions(Arc<(Mutex<HashMap<SessionId, Cancellation>>, Condvar)>);

/// Keeps a session known for as long as it exists.
pub struct Registration {
    id: SessionId,
    cancellation: Cancellation,
    sessions: Sessions,
}

impl Registration {
    pub fn id(&self) -> &SessionId {
        &self.id
    }

    pub fn cancellation(&self) -> Cancellation {
        self.cancellation.clone()
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let (sessions, changed) = &*self.sessions.0;
        sessions.lock().unwrap().remove(&self.id);
        changed.notify_all();
    }
}

impl Sessions {
    fn register(&self) -> Registration {
        let id = SessionId::random();
        let cancellation = Cancellation::default();
        self.0.0.lock().unwrap().insert(id.clone(), cancellation.clone());
        Registration {
            id,
            cancellation,
            sessions: self.clone(),
        }
    }
}

impl SocialPoster {
    pub fn new(paths: Paths, trust: Arc<TrustStore>) -> Self {
        Self::with(paths, trust, Box::new(system_lookup))
    }

    pub fn with(paths: Paths, trust: Arc<TrustStore>, lookup: Box<Lookup>) -> Self {
        Self(Arc::new(Inner {
            services: Services {
                staging: Staging::new(&paths),
                paths,
                trust,
                lookup,
            },
            presenter: Mutex::default(),
            sessions: Sessions::default(),
        }))
    }

    /// From now on links open sessions. Replaces an earlier presenter.
    pub fn attach(&self, presenter: Arc<dyn Presenter>) {
        *self.0.presenter.lock().unwrap() = Some(presenter);
    }

    /// Acts on a link without making the caller or other sessions wait. `work` ends once there is
    /// a window, which then keeps Companion running, or once it is clear that there won't be one.
    pub fn start(&self, activation: Activation, work: Work) -> JoinHandle<()> {
        let this = self.clone();
        spawn_blocking(move || this.run(Request::parse(&activation), work))
    }

    /// Tells the user about a Social Poster link that is too damaged to be an [`Activation`].
    pub fn refuse_damaged(&self, work: Work) -> JoinHandle<()> {
        let this = self.clone();
        spawn_blocking(move || this.run(Err(LinkError::MalformedParameter), work))
    }

    fn run(&self, request: Result<Request, LinkError>, work: Work) {
        let registration = self.0.sessions.register();
        // A reset may have begun since the link was accepted. From here on it would find the
        // session itself.
        if reset::is_unfinished(&self.0.services.paths) {
            note(format_args!("Social Poster refused during a reset"));
            return;
        }
        let request = request.map_err(Failure::Link);
        if let Err(failure) = &request {
            note(format_args!("Social Poster link refused: {}", failure.code()));
        }
        let presenter = self.0.presenter.lock().unwrap().clone();
        let Some(presenter) = presenter else {
            // The link works only once. Nobody could see the result, so it stays unused.
            note(format_args!("Social Poster has no window yet"));
            return;
        };
        let server = request.as_ref().ok().map(|request| &request.server);
        if let Err(failure) = presenter.open(registration.id(), server) {
            // The link stays unused. Unless the user has closed the window, they have to learn
            // of the first failure.
            note(format_args!("Social Poster window not opened: {}", failure.code()));
            if failure != Failure::Cancelled {
                presenter.alert(request.err().unwrap_or(failure));
            }
            return;
        }
        drop(work);
        match request {
            Ok(request) => session::run(&self.0.services, &*presenter, registration, &request),
            Err(failure) => presenter.failed(registration.id(), failure, None),
        }
    }

    /// Whether a session prepares something or uses files.
    pub fn is_active(&self) -> bool {
        !self.0.sessions.0.0.lock().unwrap().is_empty()
    }

    /// The user has closed the window of a session or cancelled it. What has been prepared by
    /// then is cancelled on the server, but a post that is ready stays ready.
    pub fn cancel(&self, session: &SessionId) {
        if let Some(cancellation) = self.0.sessions.0.0.lock().unwrap().get(session) {
            cancellation.cancel();
        }
    }

    /// Waits until all sessions have ended, but not longer than `patience`. Returns whether they
    /// have. Without a window, all they do is tell their servers that they are cancelled.
    pub fn wind_down(&self, patience: Duration) -> bool {
        let (sessions, changed) = &*self.0.sessions.0;
        let sessions = sessions.lock().unwrap();
        let (sessions, _) =
            changed.wait_timeout_while(sessions, patience, |it| !it.is_empty()).unwrap();
        sessions.is_empty()
    }

    /// Ends all sessions for a reset and waits until none uses a file any more and all windows
    /// are gone, but not longer than `patience`. Returns whether that is so. If not, the next
    /// call tries again with everything that is left. New links have to be blocked before.
    pub fn stop_all(&self, patience: Duration) -> bool {
        let until = Instant::now() + patience;
        // Cancelling only closes connections. It never waits for a session.
        for cancellation in self.0.sessions.0.0.lock().unwrap().values() {
            cancellation.cancel();
        }
        let presenter = self.0.presenter.lock().unwrap().clone();
        if let Some(presenter) = &presenter {
            presenter.close_all();
        }
        let ended = self.wind_down(until.saturating_duration_since(Instant::now()));
        // Only now, because a session may have got its window while it was ending.
        let all_closed = || presenter.as_ref().is_none_or(|presenter| presenter.all_closed());
        let mut closed = all_closed();
        while !closed && Instant::now() < until {
            thread::sleep(CLOSE_INTERVAL);
            closed = all_closed();
        }
        if !(ended && closed) {
            note(format_args!("Social Poster: sessions ended: {ended}, windows closed: {closed}"));
        }
        ended && closed
    }
}

#[cfg(test)]
mod tests;
