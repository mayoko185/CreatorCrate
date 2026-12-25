//! Messages of the operating system, for when no window of Companion can show something.
//!
//! Showing one doesn't make the caller wait. Companion keeps running until the user has closed it.

use tauri::AppHandle;

use crate::diagnostics::note;
use crate::lifecycle::{Lifecycle, Work};

/// Gets a title, a text, and the work that lasts until the message is closed.
type Show = dyn Fn(&'static str, String, Work) + Send + Sync;

pub struct Alerts {
    lifecycle: Lifecycle,
    show: Box<Show>,
}

impl Alerts {
    pub fn new(app: &AppHandle, lifecycle: Lifecycle) -> Self {
        let app = app.clone();
        Self::with(lifecycle, move |title, text, work| show(&app, title, text, work))
    }

    /// Tests observe messages this way. They must never show real ones, which block.
    pub fn with(
        lifecycle: Lifecycle,
        show: impl Fn(&'static str, String, Work) + Send + Sync + 'static,
    ) -> Self {
        Self {
            lifecycle,
            show: Box::new(show),
        }
    }

    /// `text` must not contain tokens or paths.
    pub fn show(&self, title: &'static str, text: String) {
        (self.show)(title, text, self.lifecycle.begin());
    }
}

#[cfg(windows)]
fn show(_: &AppHandle, title: &'static str, text: String, work: Work) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };
    use windows::core::HSTRING;

    // It blocks until the user has closed it.
    std::thread::spawn(move || {
        let (title, text) = (HSTRING::from(title), HSTRING::from(text));
        let style = MB_OK | MB_ICONERROR | MB_SETFOREGROUND;
        let shown = unsafe { MessageBoxW(None, &text, &title, style) };
        if shown.0 == 0 {
            note(format_args!("Windows can't show messages here"));
        }
        drop(work);
    });
}

#[cfg(target_os = "linux")]
fn show(app: &AppHandle, title: &'static str, text: String, work: Work) {
    use std::cell::Cell;

    use gtk::prelude::{DialogExt, GtkWindowExt, WidgetExt};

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
        dialog.set_title(title);
        dialog.connect_response(|dialog, _| dialog.close());
        // This function returns long before that. Closing the dialog in any way destroys it.
        let work = Cell::new(Some(work));
        dialog.connect_destroy(move |_| drop(work.take()));
        dialog.show_all();
        dialog.present();
    });
}
