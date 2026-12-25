//! The windows of Social Poster: one with Companion's bundled page for each session.
//!
//! [`views`](super::views) decides what they show, and [`commands`](super::commands) is all
//! that their pages can do.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use serde::Serialize;
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use super::drag::{DragOutcome, InvalidSelection, ValidatedFiles};
use super::poster::SocialPoster;
use super::session::SessionId;
use super::views::{Host, Views};
use crate::diagnostics::note;
use crate::guard;
use crate::paths::create_private;
use crate::platform::{self, Event};
use crate::shell;

const TITLE: &str = "Social Poster";
/// For the system to create a window. Its page takes longer.
const CREATE_TIME: Duration = Duration::from_secs(30);

pub struct Windows {
    app: AppHandle,
    /// Shared with `setup`, never with `main`.
    profile: PathBuf,
}

impl Windows {
    pub fn new(app: AppHandle, profile: PathBuf) -> Self {
        Self { app, profile }
    }

    fn window(&self, session: &SessionId) -> Option<WebviewWindow> {
        self.app.get_webview_window(&session.window_label())
    }
}

impl Host for Windows {
    fn open(&self, session: &SessionId, wanted: Box<dyn Fn() -> bool + Send>) -> bool {
        // WebView2 would wait forever for a directory that can't exist, on the main thread.
        if create_private(&self.profile).is_err() {
            note(format_args!("the profile of the Social Poster window can't be used"));
            return false;
        }
        let (sender, created) = mpsc::channel();
        let (app, session, profile) = (self.app.clone(), session.clone(), self.profile.clone());
        let _ = self.app.run_on_main_thread(move || {
            if wanted() && create(&app, &session, profile, sender).is_err() {
                note(format_args!("the Social Poster window couldn't be created"));
            }
        });
        // Fails if the sender is gone.
        created.recv_timeout(CREATE_TIME).unwrap_or(false)
    }

    fn changed(&self, session: &SessionId) {
        // A page that is still loading misses this. It asks for its state when it has loaded.
        if let Some(window) = self.window(session) {
            let _ = window.eval("window.dispatchEvent(new Event('social:changed'))");
        }
    }

    fn rename(&self, session: &SessionId, title: &str) {
        if let Some(window) = self.window(session) {
            let _ = window.set_title(&format!("{title} – {TITLE}"));
        }
    }

    fn close(&self, session: &SessionId) {
        if let Some(window) = self.window(session) {
            let _ = window.destroy();
        }
    }

    fn windows(&self) -> Vec<SessionId> {
        let windows = self.app.webview_windows();
        windows.keys().filter_map(|label| SessionId::of_window(label)).collect()
    }

    fn alert(&self, text: &str) {
        alert(&self.app, text);
    }
}

/// Must run on the main thread, outside of WebView event handlers. `created` learns whether the
/// window can be used.
fn create(
    app: &AppHandle,
    session: &SessionId,
    profile: PathBuf,
    created: mpsc::Sender<bool>,
) -> tauri::Result<()> {
    let label = session.window_label();
    let first = !app.webview_windows().keys().any(|label| SessionId::of_window(label).is_some());
    let page = WebviewUrl::App("social-poster.html".into());
    let mut builder = WebviewWindowBuilder::new(app, &label, page)
        .title(TITLE)
        .inner_size(960.0, 880.0)
        .min_inner_size(420.0, 400.0)
        .data_directory(profile)
        // Tauri's handler would send the paths of dropped files to the page.
        .disable_drag_drop_handler()
        .on_navigation(guard::is_social_poster_page)
        .on_new_window(|_, _| NewWindowResponse::Deny);
    // The system puts further ones where they don't cover each other completely.
    if first {
        builder = builder.center();
    }
    let window = builder.build()?;

    let (handle, id) = (app.clone(), session.clone());
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            closed(&handle, &id);
        }
    });
    #[cfg(target_os = "linux")]
    let (handle, id) = (app.clone(), session.clone());
    let restricted = window.clone();
    window.with_webview(move |webview| {
        // Without it, addresses that Tauri can't parse would be allowed.
        let observed = platform::observe(&webview, PageObserver).is_ok();
        if !observed {
            note(format_args!("the Social Poster window can't be restricted"));
            let _ = restricted.destroy();
        }
        #[cfg(target_os = "linux")]
        attach_drags(&handle, &id, &webview.inner());
        let _ = created.send(observed);
    })?;
    // Another app followed the link, and usually still is in front.
    shell::call_attention(&window);
    Ok(())
}

/// The window of this session no longer exists. Cancels what it was still preparing.
fn closed(app: &AppHandle, session: &SessionId) {
    // First, so that the session knows why nobody answers any more.
    app.state::<SocialPoster>().cancel(session);
    app.state::<Views>().closed(session);
    #[cfg(target_os = "linux")]
    app.state::<Drags>().sources.lock().unwrap().remove(session);
}

/// Cancels every navigation away from the page, like `main` does with links that Companion
/// handles itself.
struct PageObserver;

impl platform::Observer for PageObserver {
    fn takes_over(&self, _: Option<&Url>, target: &Url, _: bool) -> bool {
        !guard::is_social_poster_page(target)
    }

    fn on_event(&self, _: Event) {}

    fn may_read_credentials(&self, _: &Url) -> bool {
        false
    }
}

/// The native side of dragging files out of the windows.
#[derive(Default)]
pub struct Drags {
    /// There is only one mouse.
    #[cfg(windows)]
    running: std::sync::atomic::AtomicBool,
    #[cfg(target_os = "linux")]
    sources: std::sync::Mutex<std::collections::HashMap<SessionId, super::drag::DragSource>>,
}

/// Checks everything that is about to be dragged, right before. If one file can't be used,
/// nothing is dragged.
pub fn check_files(
    views: &Views,
    session: &SessionId,
    assets: &[u64],
) -> Result<ValidatedFiles, InvalidSelection> {
    let post = views
        .ready_post(session)
        .map_err(|_| InvalidSelection::Refused("This post isn’t ready yet.".into()))?;
    let files = post
        .files(assets)
        .map_err(|(asset, failure)| InvalidSelection::Refused(post.explain(asset, failure)))?;
    ValidatedFiles::new(&files)
}

/// Drags the files because the pointer moved far enough with the button down. The page hears of
/// the result as from every drag. Returns `false` if another drag is still running.
#[cfg(windows)]
pub async fn start_drag(app: &AppHandle, session: SessionId, assets: Vec<u64>) -> bool {
    use std::sync::atomic::Ordering;

    /// Ends the drag even if the main thread never gets to it.
    struct Running(AppHandle);

    impl Drop for Running {
        fn drop(&mut self) {
            self.0.state::<Drags>().running.store(false, Ordering::Relaxed);
        }
    }

    if app.state::<Drags>().running.swap(true, Ordering::Relaxed) {
        return false;
    }
    let running = Running(app.clone());
    let (handle, id) = (app.clone(), session.clone());
    let checked = tauri::async_runtime::spawn_blocking(move || {
        check_files(&handle.state::<Views>(), &id, &assets)
    });
    match checked.await {
        Ok(Ok(files)) => {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                let outcome = super::drag::run(&files);
                drop(running);
                report_drag(&handle, &session, &outcome);
            });
        }
        Ok(Err(error)) => report_drag(app, &session, &DragOutcome::ValidationFailed(error)),
        Err(error) => report_drag(app, &session, &DragOutcome::Failed(error.to_string())),
    }
    true
}

#[cfg(target_os = "linux")]
fn attach_drags(app: &AppHandle, session: &SessionId, view: &webkit2gtk::WebView) {
    let source = super::drag::DragSource::default();
    let (checking, checked) = (app.clone(), session.clone());
    let (reporting, reported) = (app.clone(), session.clone());
    source.attach(
        view,
        move |assets| check_files(&checking.state::<Views>(), &checked, assets),
        move |outcome| report_drag(&reporting, &reported, &outcome),
    );
    app.state::<Drags>().sources.lock().unwrap().insert(session.clone(), source);
}

/// Tells what the press that just happened would drag, which is nothing if it wasn't on a file.
/// See `DragSource::arm`.
#[cfg(target_os = "linux")]
pub fn arm_drag(app: &AppHandle, session: &SessionId, press: u64, assets: Vec<u64>) {
    if let Some(source) = app.state::<Drags>().sources.lock().unwrap().get(session) {
        source.arm(press, (!assets.is_empty()).then_some(assets));
    }
}

/// Shows the result of a drag in the page. On Linux this runs on the main thread.
fn report_drag(app: &AppHandle, session: &SessionId, outcome: &DragOutcome) {
    #[derive(Serialize)]
    struct Report {
        outcome: &'static str,
        message: String,
    }

    let (outcome, message) = describe(outcome, on_wayland());
    note(format_args!("Social Poster drag: {outcome}"));
    let report = Report { outcome, message };
    let window = app.get_webview_window(&session.window_label());
    if let (Some(window), Ok(detail)) = (window, serde_json::to_string(&report)) {
        let _ = window.eval(format!(
            "window.dispatchEvent(new CustomEvent('social:drag', {{ detail: {detail} }}))"
        ));
    }
}

fn describe(outcome: &DragOutcome, wayland: bool) -> (&'static str, String) {
    match outcome {
        DragOutcome::Copied => (
            "Copied",
            "The files were dropped. Check in the other app that their upload is complete.".into(),
        ),
        DragOutcome::Cancelled if wayland => (
            "Cancelled",
            "The drag was cancelled, or nothing accepted the files there.".into(),
        ),
        DragOutcome::Cancelled => ("Cancelled", "The drag was cancelled.".into()),
        DragOutcome::Rejected => (
            "Rejected",
            "The files weren’t accepted there. Drop them where the website takes uploads.".into(),
        ),
        DragOutcome::ValidationFailed(error) => ("ValidationFailed", error.to_string()),
        DragOutcome::Failed(error) => (
            "Failed",
            format!("The files couldn’t be dragged. {error} Try again."),
        ),
    }
}

#[cfg(windows)]
fn on_wayland() -> bool {
    false
}

#[cfg(target_os = "linux")]
fn on_wayland() -> bool {
    use gtk::gdk::{self, prelude::DisplayExtManual};

    gdk::Display::default().is_some_and(|display| display.backend().is_wayland())
}

/// Shows a message without any WebView, for when there is no other way.
#[cfg(windows)]
fn alert(_: &AppHandle, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };
    use windows::core::{HSTRING, w};

    let text = HSTRING::from(text);
    // It blocks until the user has closed it.
    std::thread::spawn(move || {
        let style = MB_OK | MB_ICONERROR | MB_SETFOREGROUND;
        let shown = unsafe { MessageBoxW(None, &text, w!("CreatorCrate Social Poster"), style) };
        if shown.0 == 0 {
            note(format_args!("Windows can't show messages here"));
        }
    });
}

#[cfg(target_os = "linux")]
fn alert(app: &AppHandle, text: &str) {
    use gtk::prelude::{DialogExt, GtkWindowExt, WidgetExt};

    let text = text.to_owned();
    let _ = app.run_on_main_thread(move || {
        if !gtk::is_initialized_main_thread() || gtk::gdk::Display::default().is_none() {
            note(format_args!("the desktop can't show messages here"));
            return;
        }
        let dialog = gtk::MessageDialog::new(
            None::<&gtk::Window>,
            gtk::DialogFlags::empty(),
            gtk::MessageType::Error,
            gtk::ButtonsType::Close,
            &text,
        );
        dialog.set_title("CreatorCrate Social Poster");
        dialog.connect_response(|dialog, _| dialog.close());
        dialog.show_all();
        dialog.present();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_result_of_a_drag_has_its_own_message() {
        let refused = InvalidSelection::Refused("“a.png” has changed.".into());
        let outcomes = [
            DragOutcome::Copied,
            DragOutcome::Cancelled,
            DragOutcome::Rejected,
            DragOutcome::ValidationFailed(refused),
            DragOutcome::Failed("Error 5.".into()),
        ];
        let described = outcomes.map(|outcome| describe(&outcome, false));
        assert_eq!(
            described.each_ref().map(|(name, _)| *name),
            ["Copied", "Cancelled", "Rejected", "ValidationFailed", "Failed"]
        );
        // The target may still be uploading, which nobody here can know.
        assert!(described[0].1.contains("Check in the other app"));
        assert_eq!(described[3].1, "“a.png” has changed.");
        assert!(described[4].1.contains("Error 5."));
        assert!(describe(&DragOutcome::Cancelled, true).1.contains("nothing accepted"));
    }
}
