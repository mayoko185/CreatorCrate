//! Moving a window by its header on Linux.
//!
//! Wayland compositors only move a window for a press that they can recognize by its time stamp.
//! tao passes none for a request that comes from the page, so this happens right while GTK
//! delivers the press. Tauri resizes from the edges in the same way. Its handler was connected
//! first and keeps those presses.
//!
//! The title bar for pages without a header is a widget above the page. Wayland leaves drawing one
//! to the application, and tao can't bring it back in a window that was built without.

use std::cell::RefCell;
use std::sync::Arc;

use gtk::gdk;
use gtk::prelude::*;
use webkit2gtk::WebView;
use webkit2gtk::glib;

use super::Frame;
use super::geometry::{DoubleClick, Surface, Zone};
use super::server::Server;
use crate::diagnostics::note;

const PRIMARY_BUTTON: u32 = 1;
/// The name of the widget, by which it is found again.
const TITLE_BAR: &str = "companion-title-bar";
/// The defaults of GTK.
const DOUBLE_CLICK: (u32, f64) = (400, 5.0);

/// Must run on the main thread, before anything else listens for presses in the page.
///
/// Every press outside of the free part of the header goes on as if this didn't exist. Dragging
/// files and selecting text in the page depend on that.
pub fn attach(view: &WebView, frame: Arc<Frame>) {
    let clicks = RefCell::new(DoubleClick::default());
    view.connect_button_press_event(move |view, event| {
        if event.button() != PRIMARY_BUTTON {
            return glib::Propagation::Proceed;
        }
        let Some(window) = window_of(view) else {
            return glib::Propagation::Proceed;
        };
        let (x, y) = event.position();
        if frame.zone(x, y, &surface(view, &window)) != Zone::Header
            || frame.server.as_ref().is_some_and(Server::is_covered)
        {
            clicks.borrow_mut().forget();
            return glib::Propagation::Proceed;
        }
        // GTK reports double clicks in addition to the presses they consist of. The page heard
        // of neither.
        if event.event_type() != gdk::EventType::ButtonPress {
            return glib::Propagation::Stop;
        }
        let (max_time, max_distance) = double_click(view);
        let double = clicks.borrow_mut().pressed((x, y), event.time(), max_time, max_distance);
        if double && window.is_resizable() {
            if window.is_maximized() {
                window.unmaximize();
            } else {
                window.maximize();
            }
        } else {
            let (x, y) = event.root();
            window.begin_move_drag(PRIMARY_BUTTON as i32, x as i32, y as i32, event.time());
        }
        // The desktop has the pointer now, so the page would never hear of the release.
        glib::Propagation::Stop
    });
}

/// X11: GTK may not have heard where the desktop has put a window that was hidden at first. Tauri would
/// then take a press anywhere in the page for one on an edge, and resize the window. This runs before
/// Tauri's handlers. The pointer always enters or moves before it presses, and the desktop has
/// answered by then.
pub fn keep_position(view: &WebView) {
    view.connect_event(|view, event| {
        let moves = matches!(
            event.event_type(),
            gdk::EventType::EnterNotify | gdk::EventType::MotionNotify
        );
        if moves
            && event.window() == view.window()
            && let (Some(inside), Some(on_screen)) = (event.coords(), event.root_coords())
            && let Some(window) = view.toplevel().and_then(|top| top.window())
            && window.display().backend().is_x11()
        {
            let place = (on_screen.0 - inside.0, on_screen.1 - inside.1);
            if !is_near(window.position(), place) {
                // Where it really is, so this moves nothing. The answer tells GTK.
                let (_, x, y) = window.origin();
                window.move_(x, y);
                note(format_args!("detached dialog: GTK didn't know where its window is"));
            }
        }
        glib::Propagation::Proceed
    });
}

/// Whether both are the same but for rounding.
fn is_near(known: (i32, i32), place: (f64, f64)) -> bool {
    (f64::from(known.0) - place.0).abs() <= 1.0 && (f64::from(known.1) - place.1).abs() <= 1.0
}

/// Calls `hovered` whenever the pointer moves above the header.
pub fn on_header_hover(view: &WebView, frame: Arc<Frame>, hovered: impl Fn() + 'static) {
    view.connect_motion_notify_event(move |view, event| {
        let (x, y) = event.position();
        if window_of(view)
            .is_some_and(|window| frame.zone(x, y, &surface(view, &window)) == Zone::Header)
        {
            hovered();
        }
        glib::Propagation::Proceed
    });
}

/// Calls `changed` after tao has noted that the window was maximized, minimized or restored.
pub fn on_state_change(window: &gtk::ApplicationWindow, changed: impl Fn() + 'static) {
    window.connect_window_state_event(move |_, _| {
        changed();
        glib::Propagation::Proceed
    });
}

/// Adds or removes a title bar with the buttons of the desktop. `content` is what tao fills the
/// window with. Must run on the main thread.
pub fn set_title_bar(content: &gtk::Box, shown: bool) {
    let current = content
        .children()
        .into_iter()
        .find(|child| child.widget_name() == TITLE_BAR);
    match (current, shown) {
        (None, true) => {
            let title = gtk::HeaderBar::new();
            title.set_show_close_button(true);
            title.set_title(Some(crate::shell::TITLE));
            // The title itself never hears of presses.
            let bar = gtk::EventBox::new();
            bar.set_widget_name(TITLE_BAR);
            bar.add(&title);
            bar.connect_button_press_event(|bar, event| {
                let window = bar.toplevel().and_then(|top| top.downcast::<gtk::Window>().ok());
                if let (Some(window), PRIMARY_BUTTON) = (window, event.button()) {
                    let (x, y) = event.root();
                    window.begin_move_drag(PRIMARY_BUTTON as i32, x as i32, y as i32, event.time());
                }
                glib::Propagation::Proceed
            });
            content.pack_start(&bar, false, false, 0);
            content.reorder_child(&bar, 0);
            bar.show_all();
        }
        (Some(bar), false) => content.remove(&bar),
        _ => {}
    }
}

/// GTK's units are CSS pixels, whatever the scale of the display is.
fn surface(view: &WebView, window: &gtk::Window) -> Surface {
    Surface {
        width: view.allocated_width().into(),
        scale: 1.0,
        resizable: window.is_resizable() && !window.is_maximized(),
    }
}

fn window_of(view: &WebView) -> Option<gtk::Window> {
    view.toplevel()?.downcast().ok()
}

/// How quickly and how close to each other two clicks have to be.
fn double_click(view: &WebView) -> (u32, f64) {
    view.settings().map_or(DOUBLE_CLICK, |settings| {
        let time = u32::try_from(settings.gtk_double_click_time()).unwrap_or(DOUBLE_CLICK.0);
        (time, settings.gtk_double_click_distance().into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_position_is_known_but_for_rounding() {
        for place in [(420.0, 210.0), (420.5, 209.4), (419.0, 211.0)] {
            assert!(is_near((420, 210), place), "{place:?}");
        }
        for place in [(422.0, 210.0), (420.0, 207.9), (0.0, 0.0), (-420.0, 210.0)] {
            assert!(!is_near((420, 210), place), "{place:?}");
        }
        // What GTK believes about a window that it has never heard of again.
        assert!(!is_near((0, 0), (420.0, 210.0)));
    }
}
