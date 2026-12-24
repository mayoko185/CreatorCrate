//! Hands accepted protocol links to the feature they belong to.

use std::time::Instant;

use tauri::{AppHandle, Manager};

use crate::activation::{Activation, Activations, Kind, Outcome, Rejection, Source};
use crate::diagnostics::note;

/// Returns whether the user has to finish setup or a reset before links work.
pub fn deliver(app: &AppHandle, source: Source, link: Result<Activation, Rejection>) -> bool {
    let activation = match link {
        Ok(activation) => activation,
        Err(rejection) => {
            note(format_args!("link from {source:?} refused: {rejection:?}"));
            return false;
        }
    };
    let label = activation.to_string();
    let outcome = app
        .state::<Activations>()
        .accept(activation, Instant::now());
    match outcome {
        Outcome::Dispatch(activation) => {
            note(format_args!("link from {source:?} accepted: {label}"));
            dispatch(activation);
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
        dispatch(activation);
    }
}

/// Every link runs in its own task, so that neither WebView event handlers nor other links
/// wait for it. Handlers that block have to use `spawn_blocking`.
fn dispatch(activation: Activation) {
    tauri::async_runtime::spawn(async move {
        match activation.kind() {
            Kind::OpenLocally => open_locally(activation).await,
            Kind::SocialPoster => social_poster(activation).await,
        }
    });
}

/// Opening files and folders is not available yet.
async fn open_locally(activation: Activation) {
    note(format_args!("Open locally received {activation}"));
}

/// Social Poster is not available yet. Several sessions may run at the same time.
async fn social_poster(activation: Activation) {
    note(format_args!("Social Poster received {activation}"));
}
