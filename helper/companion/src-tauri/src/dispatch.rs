//! Hands accepted protocol links to the feature they belong to.

use std::time::Instant;

use tauri::{AppHandle, Manager};

use crate::activation::{Activation, Activations, Kind, Outcome, Rejection, Source};
use crate::diagnostics::note;
use crate::lifecycle::Lifecycle;
use crate::open_locally::OpenLocally;
use crate::shell;
use crate::social::poster::SocialPoster;

/// Returns whether the user has to finish a reset before links work.
pub fn deliver(app: &AppHandle, source: Source, link: Result<Activation, Rejection>) -> bool {
    // Nobody would learn otherwise why nothing happens.
    match link {
        Err(Rejection::Malformed(Kind::SocialPoster) | Rejection::Ambiguous { social: true }) => {
            let work = app.state::<Lifecycle>().begin();
            app.state::<SocialPoster>().refuse_damaged(work);
        }
        Err(Rejection::Malformed(Kind::OpenLocally) | Rejection::Ambiguous { social: false })
            if source.is_external() =>
        {
            shell::damaged_link(app);
        }
        _ => {}
    }
    route(&app.state::<Activations>(), source, link, |activation| {
        dispatch(app, activation, source.is_external());
    })
}

/// The part of [`deliver`] that is the same for every source: `start` is only called for a
/// link that may be acted on now.
pub fn route(
    activations: &Activations,
    source: Source,
    link: Result<Activation, Rejection>,
    start: impl FnOnce(Activation),
) -> bool {
    let activation = match link {
        Ok(activation) => activation,
        Err(rejection) => {
            note(format_args!("link from {source:?} refused: {rejection:?}"));
            return false;
        }
    };
    let label = activation.to_string();
    match activations.accept(activation, Instant::now()) {
        Outcome::Dispatch(activation) => {
            note(format_args!("link from {source:?} accepted: {label}"));
            start(activation);
            false
        }
        Outcome::Held => {
            note(format_args!("link from {source:?} waits for the start: {label}"));
            true
        }
        Outcome::Duplicate => {
            note(format_args!("link from {source:?} is a repeat: {label}"));
            false
        }
        Outcome::Blocked => {
            note(format_args!("link from {source:?} refused during a reset: {label}"));
            true
        }
    }
}

/// Acts on links from now on, starting with those that came too early.
pub fn open(app: &AppHandle) {
    for activation in app.state::<Activations>().open(Instant::now()) {
        // There was no page yet that the user could have clicked in.
        dispatch(app, activation, true);
    }
}

/// Every link runs in its own task, so that neither WebView event handlers nor other links
/// wait for it. Handlers that block have to use `spawn_blocking`.
///
/// `external` as in [`Source::is_external`].
fn dispatch(app: &AppHandle, activation: Activation, external: bool) {
    // No window may be open, so nothing else would keep Companion running.
    let work = app.state::<Lifecycle>().begin();
    match activation.kind() {
        Kind::OpenLocally => {
            app.state::<OpenLocally>().start(activation, external, work);
        }
        Kind::SocialPoster => {
            app.state::<SocialPoster>().start(activation, work);
        }
    }
}
