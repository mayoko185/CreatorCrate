//! Social Poster: prepares a post of CreatorCrate for publishing by hand.
//!
//! [`poster`] receives links and runs a [`session`] for each. A session talks to the server
//! through [`api`], finds or downloads files through [`media`] and [`staging`], and shows itself
//! through a [`session::Presenter`]. That is [`views`], which has a [`window`] for each session.
//!
//! The page in it can only call [`commands`]. These use [`clipboard`], [`drag`], [`preview`] and
//! [`report`]. Once the post is ready, they also use [`release_link`] and [`posting`], which talk
//! to the server again.

use std::sync::Arc;

use tauri::{AppHandle, Manager, Url};

use crate::guard;
use crate::open_locally::OpenLocally;
use crate::paths::Paths;

use poster::SocialPoster;
use trust::TrustStore;
use views::Views;

mod api;
pub mod clipboard;
pub mod commands;
mod drag;
mod failure;
#[cfg(windows)]
mod global_memory;
#[cfg(windows)]
mod legacy;
mod media;
#[cfg(test)]
mod mock_server;
pub mod poster;
mod posting;
mod preview;
mod release_link;
mod report;
mod request;
pub mod secret;
mod session;
pub mod staging;
mod state;
mod transport;
pub mod trust;
mod views;
mod window;
#[cfg(test)]
pub use views::tests::Stuck;

/// Social Poster and what the user allowed it. Trust in a folder ends with the mapping that
/// led to it.
pub fn new(paths: &Paths, open_locally: &OpenLocally) -> (SocialPoster, Arc<TrustStore>) {
    let trust = Arc::new(TrustStore::new(
        paths.clone(),
        #[cfg(windows)]
        legacy_registry(),
    ));
    let forgetful = trust.clone();
    open_locally.before_mapping_change(move |mapped| forgetful.forget_mounted(mapped).is_ok());
    (SocialPoster::new(paths.clone(), trust.clone()), trust)
}

/// Whether `label` is the window of a session, and `url` the page that belongs there.
pub fn is_session_page(label: &str, url: &Url) -> bool {
    session::SessionId::of_window(label).is_some() && guard::is_social_poster_page(url)
}

/// Lets links open windows from now on.
pub fn add_windows(app: &AppHandle, poster: &SocialPoster, paths: &Paths) {
    let views = Views::new(window::Windows::new(app.clone(), paths.local_profile()));
    app.manage(views.clone());
    app.manage(window::Drags::default());
    app.manage(preview::Previews::default());
    poster.attach(Arc::new(views));
}

#[cfg(windows)]
fn legacy_registry() -> legacy::Registry {
    use crate::local_settings::{StandIn, stand_in};

    match stand_in() {
        StandIn::None => legacy::Registry::CurrentUser,
        StandIn::Directory(directory) => legacy::Registry::StandIn(directory),
        StandIn::Unusable => legacy::Registry::Refused,
    }
}

/// A reset is final, so nothing may be imported from the older helper after it.
#[cfg(windows)]
pub fn end_legacy_import(paths: &Paths) -> std::io::Result<()> {
    legacy::mark_completed(paths)
}
