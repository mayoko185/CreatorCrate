//! Moving a window by its header on Linux.
//!
//! Wayland compositors only move a window for a press that they can recognize by its time stamp.
//! tao passes none for a request that comes from the page, so this happens right while GTK
//! delivers the press. Tauri resizes from the edges in the same way. Its handler was connected
//! first and keeps those presses.

use std::cell::RefCell;
use std::sync::Arc;

use gtk::gdk;
use gtk::prelude::*;
use webkit2gtk::WebView;
use webkit2gtk::glib;

use super::Frame;
use super::geometry::{DoubleClick, Surface, Zone};

const PRIMARY_BUTTON: u32 = 1;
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
        let resizable = window.is_resizable();
        // GTK's units are CSS pixels, whatever the scale of the display is.
        let surface = Surface {
            width: view.allocated_width().into(),
            scale: 1.0,
            resizable: resizable && !window.is_maximized(),
        };
        let (x, y) = event.position();
        if frame.zone(x, y, &surface) != Zone::Header {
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
        if double && resizable {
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
