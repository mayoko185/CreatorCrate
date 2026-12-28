//! The header of `main`, whose pages belong to a server.
//!
//! A script of Companion draws it into CreatorCrate's own pages, see `settings_entry`. Those can't
//! call Companion, so nothing here relies on what a page says: [`Page`] tells where the header is.
//!
//! Pages from any other address have no header, for example after a redirect from `http` to
//! `https`. Neither has a window whose page has crashed or never arrived. The window then gets a
//! title bar of the system, so that the user can always move and close it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{Manager, WebviewWindow, WindowEvent};

#[cfg(windows)]
use super::geometry::CAPTION_WIDTH;
use super::geometry::{Page, Surface, Zone};
use super::{Frame, Frames, Style};

/// Tells whether a dialog or something in full screen covers the page. Presses belong to that then,
/// also where the header is.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const COVERED: &str =
    "document.querySelector('dialog[open]') !== null || document.fullscreenElement != null";

/// What a [`Frame`] only has if its page belongs to a server.
#[derive(Default)]
pub struct Server {
    shown: Mutex<Shown>,
    /// See [`COVERED`].
    covered: AtomicBool,
    /// The page has been asked that and hasn't answered yet.
    asked: AtomicBool,
    title_bar: AtomicBool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Shown {
    /// The window is new and still empty.
    #[default]
    Nothing,
    Page(Page),
    /// Nothing that could contain Companion's header.
    Foreign,
}

impl Server {
    /// `None` if the page isn't one that gets Companion's header.
    fn show(&self, page: Option<Page>) {
        *self.shown.lock().unwrap() = page.map_or(Shown::Foreign, Shown::Page);
        self.covered.store(false, Ordering::Relaxed);
        self.asked.store(false, Ordering::Relaxed);
    }

    /// Returns whether there still was no page.
    fn stop_waiting(&self) -> bool {
        let mut shown = self.shown.lock().unwrap();
        let waiting = *shown == Shown::Nothing;
        if waiting {
            *shown = Shown::Foreign;
        }
        waiting
    }

    fn needs_title_bar(&self) -> bool {
        *self.shown.lock().unwrap() == Shown::Foreign
    }

    /// See [`Frame::zone`].
    pub fn zone(&self, x: f64, y: f64, surface: &Surface) -> Zone {
        let page = match *self.shown.lock().unwrap() {
            Shown::Nothing => Page::Unknown,
            Shown::Page(page) => page,
            // Has a title bar.
            Shown::Foreign => return Zone::Body,
        };
        page.layout(surface.width / surface.scale).zone(x, y, surface)
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn is_covered(&self) -> bool {
        self.covered.load(Ordering::Relaxed)
    }
}

/// Takes the place of [`attach`](super::attach). The window has to be [`Style::Opaque`]. Both functions
/// are called inside of window events, where they must not change the window: `changed` when it has been
/// maximized or restored, and `resized` whenever its size or its state may be another one.
pub fn attach(
    window: &WebviewWindow,
    changed: impl Fn() + Clone + Send + 'static,
    resized: impl Fn() + Clone + Send + 'static,
) -> tauri::Result<()> {
    let mut frame = Frame::new(Style::Opaque);
    frame.server = Some(Server::default());
    let frame = Arc::new(frame);
    super::attach_frame(window, frame.clone(), |_, _| {})?;

    let check = {
        let window = window.clone();
        let frame = frame.clone();
        move || {
            if frame.maximized_changed(&window) {
                changed();
            }
            resized();
        }
    };
    // On Linux, the size may change before the window knows that it is maximized.
    #[cfg(target_os = "linux")]
    super::linux::on_state_change(&window.gtk_window()?, check.clone());
    #[cfg(target_os = "linux")]
    {
        let asking = window.clone();
        window.with_webview(move |webview| {
            let asked = frame.clone();
            super::linux::on_header_hover(&webview.inner(), frame, move || ask(&asking, &asked));
        })?;
    }
    #[cfg(windows)]
    uncover_buttons(window);
    #[cfg(windows)]
    let own = window.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Resized(_)) {
            #[cfg(windows)]
            uncover_buttons(&own);
            check();
        }
    });
    Ok(())
}

/// Tauri's strip for resizing would otherwise lie above the buttons, at the very top.
#[cfg(windows)]
fn uncover_buttons(window: &WebviewWindow) {
    if let (Ok(handle), Ok(scale)) = (window.hwnd(), window.scale_factor()) {
        super::windows::uncover_corner(handle, (CAPTION_WIDTH * scale).ceil() as i32);
    }
}

/// The window now shows this page, or `None` if it isn't one that gets Companion's header. May run
/// inside a WebView event handler. [`update_title_bar`] has to follow.
pub fn page_shown(window: &WebviewWindow, page: Option<Page>) {
    if let Some(frame) = window.state::<Frames>().of(window.label())
        && let Some(server) = &frame.server
    {
        server.show(page);
    }
}

/// Gives the window a title bar if it still is empty.
pub fn stop_waiting(window: &WebviewWindow) {
    if let Some(frame) = window.state::<Frames>().of(window.label())
        && let Some(server) = &frame.server
        && server.stop_waiting()
    {
        update_title_bar(window);
    }
}

/// Must run on the main thread, outside of WebView event handlers.
pub fn update_title_bar(window: &WebviewWindow) {
    let Some(frame) = window.state::<Frames>().of(window.label()) else {
        return;
    };
    let Some(server) = &frame.server else {
        return;
    };
    let needed = server.needs_title_bar();
    if server.title_bar.swap(needed, Ordering::Relaxed) == needed {
        return;
    }
    #[cfg(windows)]
    {
        let _ = window.set_decorations(needed);
        // Without a title bar, there is a new strip.
        uncover_buttons(window);
    }
    #[cfg(target_os = "linux")]
    if let Ok(content) = window.default_vbox() {
        super::linux::set_title_bar(&content, needed);
    }
}

/// Whether the window has a title bar of the system, or is about to get one. On Windows, its page then is
/// lower than usual, although nobody has changed its size.
pub fn has_title_bar(window: &WebviewWindow) -> bool {
    window.state::<Frames>().of(window.label()).is_some_and(|frame| {
        frame.server.as_ref().is_some_and(|server| server.title_bar.load(Ordering::Relaxed))
    })
}

/// Whether the window is maximized, or will be when it no longer is minimized. Must run on the main
/// thread.
pub fn is_maximized(window: &WebviewWindow) -> bool {
    window.state::<Frames>().of(window.label()).is_some_and(|frame| {
        frame.maximized_changed(window);
        frame.maximized.load(Ordering::Relaxed)
    })
}

/// Finds out whether a dialog covers the header, in time for the next press. The page may lie, but
/// that only decides whether its own header moves the window.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn ask(window: &WebviewWindow, frame: &Arc<Frame>) {
    let Some(server) = &frame.server else {
        return;
    };
    if server.asked.swap(true, Ordering::Relaxed) {
        return;
    }
    let (window, frame) = (window.clone(), frame.clone());
    // Not inside the event handler that this is called from.
    tauri::async_runtime::spawn(async move {
        let answered = frame.clone();
        let sent = window.eval_with_callback(COVERED, move |answer| {
            if let Some(server) = &answered.server {
                server.covered.store(answer == "true", Ordering::Relaxed);
                server.asked.store(false, Ordering::Relaxed);
            }
        });
        if let (Err(_), Some(server)) = (sent, &frame.server) {
            server.asked.store(false, Ordering::Relaxed);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Surface = Surface { width: 1280.0, scale: 1.0, resizable: true };

    #[test]
    fn a_window_without_companions_header_gets_a_title_bar() {
        let server = Server::default();
        // Empty for a moment after it has opened.
        assert!(!server.needs_title_bar());
        assert_eq!(server.zone(300.0, 20.0, &WINDOW), Zone::Header);
        assert!(server.stop_waiting());
        assert!(server.needs_title_bar());
        assert_eq!(server.zone(300.0, 20.0, &WINDOW), Zone::Body);

        for page in [Page::App, Page::Login, Page::Unknown] {
            server.show(Some(page));
            assert!(!server.needs_title_bar());
            assert!(!server.stop_waiting(), "a page that still loads is there already");
            assert!(!server.needs_title_bar());
            assert_eq!(server.zone(300.0, 20.0, &WINDOW), Zone::Header);
            server.show(None);
            assert!(server.needs_title_bar());
            assert_eq!(server.zone(300.0, 20.0, &WINDOW), Zone::Body);
        }
    }

    #[test]
    fn a_new_page_has_no_dialog_yet() {
        let server = Server::default();
        server.covered.store(true, Ordering::Relaxed);
        server.asked.store(true, Ordering::Relaxed);
        server.show(Some(Page::App));
        assert!(!server.is_covered());
        assert!(!server.asked.load(Ordering::Relaxed), "the old page may never answer");
    }

    #[test]
    fn a_minimized_window_keeps_its_state() {
        let frame = Frame::new(Style::Opaque);
        let maximized = || frame.maximized.load(Ordering::Relaxed);
        assert!(!frame.note_maximized(Some(false), Some(false)), "nothing has changed");
        assert!(frame.note_maximized(Some(true), Some(false)));
        // Windows reports a new size when a window is minimized, and that it isn't maximized.
        assert!(!frame.note_maximized(Some(false), Some(true)));
        assert!(maximized());
        // The same when it comes back, and while it only changes its size.
        for _ in 0..2 {
            assert!(!frame.note_maximized(Some(true), Some(false)));
        }
        for unknown in [(None, Some(false)), (Some(false), None), (None, None)] {
            assert!(!frame.note_maximized(unknown.0, unknown.1));
            assert!(maximized());
        }
        assert!(frame.note_maximized(Some(false), Some(false)));
        assert!(!maximized());
    }
}
