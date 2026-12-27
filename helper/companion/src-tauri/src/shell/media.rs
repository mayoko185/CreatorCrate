//! What the windows of [`media`](crate::media) need of the shell.

use tauri::{AppHandle, Manager, Url};
use tokio::sync::oneshot;

use super::windows::{self, title};
use super::{
    Shell, TITLE, bring_forward, follow_external, follow_protocol, on_main_thread, visible_window,
};
use crate::detached::{Dialog, Nonce};
use crate::diagnostics::note;
use crate::guard;
use crate::media;
use crate::origin::InstallOrigin;
use crate::settings_entry::Message;

pub fn media_script(
    app: &AppHandle,
    label: &str,
    origin: &InstallOrigin,
    nonce: &Nonce,
    dialog: Dialog,
) -> String {
    app.state::<Shell>().settings_entry.media_script(label, origin, nonce, dialog)
}

pub fn media_ending_script(app: &AppHandle) -> String {
    app.state::<Shell>().settings_entry.dialog_message_script(&Message::MediaEnding)
}

/// What the system calls a window that shows `name`, or one whose name isn't known.
pub fn media_title(name: &str, dialog: Dialog) -> String {
    let title = title::native(name);
    if title == TITLE { title::native(dialog.title()) } else { title }
}

/// What the window `label` asks for, or the script in `parent` for the last time. Every other navigation
/// of it is refused anyway. Runs inside of a WebView event handler.
pub fn takes_over_from_media(app: &AppHandle, label: &str, target: &Url) -> bool {
    let entry = &app.state::<Shell>().inner().settings_entry;
    let own_label = label.to_owned();
    if let Some(request) = entry.media_request(label, target) {
        match request {
            Ok((nonce, request)) => on_main_thread(app, move |app| {
                media::follow_window(app, &own_label, &nonce, request);
            }),
            Err(_) => note(format_args!("media: a window sent a malformed request")),
        }
        return true;
    }
    let Some(parent) = media::blank_parent(app, label) else {
        return false;
    };
    match entry.media_hand_over(&parent, target) {
        Some(Ok(nonce)) => {
            on_main_thread(app, move |app| media::hand_over(app, &own_label, &nonce));
            true
        }
        Some(Err(_)) => true,
        None => false,
    }
}

/// What the window `label` tells with a popup, which must not open in any case. Returns whether that was
/// something. Runs inside of a WebView event handler, before the one for the menu that this is about.
pub fn hears_from_media(app: &AppHandle, label: &str, target: &Url) -> bool {
    match app.state::<Shell>().settings_entry.media_aside(label, target) {
        Some(Ok((nonce, link))) => {
            media::menu_opens(app, label, &nonce, link);
            true
        }
        _ => false,
    }
}

/// The user has clicked a link in a window that shows something of `origin`. A page of CreatorCrate opens
/// in another window, next to the one that was used last. Those that are open stay as they are. Returns
/// whether that window exists now, so that the one with the link is no longer needed. Must run on the main
/// thread, outside of WebView event handlers.
pub fn follow_media_link(app: &AppHandle, origin: &InstallOrigin, target: &Url) -> bool {
    if guard::may_open_in_window(origin, target) {
        let latest = app.state::<Shell>().state().mains.latest().map(str::to_owned);
        let opened = windows::open_at_once(app, target.clone(), latest.as_deref());
        if opened.is_err() {
            // Setup or connection recovery has taken the place of CreatorCrate.
            if let Some(window) = visible_window(app) {
                bring_forward(&window);
            }
        }
        return opened.unwrap_or(false);
    }
    let configured = app.state::<Shell>().state().origin.clone();
    // Nothing but CreatorCrate's own viewer is in there, so a link counts like one on its pages.
    let document = Some(origin.url());
    if !follow_external(app, Some(origin), document, target, false) {
        follow_protocol(app, configured.as_ref(), document, target.as_str(), false);
    }
    false
}

/// Closes the windows that show something of those servers, and waits until the system has destroyed them.
pub(super) async fn close_and_wait(
    app: &AppHandle,
    which: impl Fn(&InstallOrigin) -> bool + Send + 'static,
) {
    let (sender, closing) = oneshot::channel();
    on_main_thread(app, move |app| {
        let _ = sender.send(media::close(app, which));
    });
    wait_until_closed(app, closing.await.unwrap_or_default()).await;
}

/// The user is logging out, which ends the session of all of them. Must run on the main thread.
pub(super) fn end_with_session(app: &AppHandle) {
    let closing = media::close(app, |_| true);
    let app = app.clone();
    tauri::async_runtime::spawn(async move { wait_until_closed(&app, closing).await });
}

/// They go by themselves, at the latest when their videos had enough time to stop.
async fn wait_until_closed(app: &AppHandle, labels: Vec<String>) {
    if labels.is_empty() {
        return;
    }
    let count = labels.len();
    let gone = windows::wait_until_gone(app, labels.into_iter().collect()).await;
    note(format_args!("media: {count} windows have closed with their session: {gone}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_called_like_what_it_shows_or_like_its_dialog() {
        for (name, expected) in [
            ("Cover art", "Cover art — CreatorCrate Companion"),
            (" a\u{202e}gnp.b \n c ", "agnp.b c — CreatorCrate Companion"),
            ("", "Image Preview — CreatorCrate Companion"),
            ("\u{200b}\t", "Image Preview — CreatorCrate Companion"),
        ] {
            assert_eq!(media_title(name, Dialog::Viewer), expected, "{name:?}");
        }
        assert_eq!(media_title("", Dialog::VideoPreview), "Video preview — CreatorCrate Companion");
        assert!(media_title(&"漫".repeat(400), Dialog::Viewer).chars().count() <= 109);
    }
}
