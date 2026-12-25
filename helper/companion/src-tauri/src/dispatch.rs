//! Hands accepted protocol links to the feature they belong to.

use std::time::Instant;

use tauri::{AppHandle, Manager};

use crate::activation::{Activation, Activations, Kind, Outcome, Rejection, Source};
use crate::diagnostics::note;
use crate::open_locally::OpenLocally;
use crate::social::poster::SocialPoster;

/// Returns whether the user has to finish setup or a reset before links work.
pub fn deliver(app: &AppHandle, source: Source, link: Result<Activation, Rejection>) -> bool {
    // Nobody would learn otherwise why nothing happens. Open locally has its own notices.
    if let Err(Rejection::Malformed(Kind::SocialPoster) | Rejection::Ambiguous { social: true }) = link {
        app.state::<SocialPoster>().refuse_damaged();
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
            note(format_args!("link from {source:?} waits for setup: {label}"));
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

/// Acts on links from now on, starting with those that waited for setup.
pub fn open(app: &AppHandle) {
    for activation in app.state::<Activations>().open(Instant::now()) {
        // Until then there was no page in view that the user could have clicked in.
        dispatch(app, activation, true);
    }
}

/// Every link runs in its own task, so that neither WebView event handlers nor other links
/// wait for it. Handlers that block have to use `spawn_blocking`.
///
/// `external` as in [`Source::is_external`].
fn dispatch(app: &AppHandle, activation: Activation, external: bool) {
    match activation.kind() {
        Kind::OpenLocally => {
            app.state::<OpenLocally>().start(activation, external);
        }
        Kind::SocialPoster => {
            app.state::<SocialPoster>().start(activation);
        }
    }
}
