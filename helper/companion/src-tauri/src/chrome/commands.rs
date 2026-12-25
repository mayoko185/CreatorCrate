//! What the page of a window with its own header can ask for. All of it affects only the window
//! that calls, which has to show one of Companion's own pages, see [`policy`].
//!
//! These are async because Tauri runs synchronous commands inside a WebView event handler.

use tauri::WebviewWindow;

use super::actions::{self, ChromeError, FrameView, Press, ResizeDirection};
use super::geometry::Layout;
use super::{Appearance, policy};

fn authorize(window: &WebviewWindow) -> Result<(), ChromeError> {
    policy::may_use_chrome(window.label(), window.url().ok().as_ref())
        .then_some(())
        .ok_or(ChromeError::Unauthorized)
}

#[tauri::command]
pub async fn sync_window_chrome(
    window: WebviewWindow,
    layout: Layout,
    appearance: Appearance,
) -> Result<FrameView, ChromeError> {
    authorize(&window)?;
    actions::sync(&window, layout, appearance)
}

#[tauri::command]
pub async fn start_window_drag(window: WebviewWindow, press: Press) -> Result<(), ChromeError> {
    authorize(&window)?;
    actions::start_drag(&window, press)
}

#[tauri::command]
pub async fn start_window_resize(
    window: WebviewWindow,
    direction: ResizeDirection,
) -> Result<(), ChromeError> {
    authorize(&window)?;
    actions::start_resize(&window, direction)
}

#[tauri::command]
pub async fn toggle_window_maximize(window: WebviewWindow) -> Result<(), ChromeError> {
    authorize(&window)?;
    actions::toggle_maximize(&window)
}

#[tauri::command]
pub async fn close_window(window: WebviewWindow) -> Result<(), ChromeError> {
    authorize(&window)?;
    actions::close(&window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{MAIN, SETUP};

    /// What [`start_window_resize`] checks before it does anything. That the button is down and
    /// the window isn't maximized comes after it.
    #[test]
    fn only_the_dialogs_may_be_resized_in_the_eight_directions() {
        const SOCIAL: &str = "social-0123456789abcdef0123456789abcdef";
        let origin = if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" };
        let pages = [(SETUP, "index.html"), (SOCIAL, "social-poster.html")];
        for (name, direction) in actions::tests::DIRECTIONS {
            let accepted = |label: &str, url: &str| {
                serde_json::from_value::<ResizeDirection>(name.into()).ok() == Some(direction)
                    && policy::may_use_chrome(label, url.parse().ok().as_ref())
            };
            for (label, page) in pages {
                assert!(accepted(label, &format!("{origin}/{page}")), "{label}: {name}");
                for other in [MAIN, "settings", "social-", "setup-1", ""] {
                    assert!(!accepted(other, &format!("{origin}/{page}")), "{other}: {name}");
                }
                for remote in ["https://cc.example", "https://tauri.localhost", "http://localhost"] {
                    assert!(!accepted(label, &format!("{remote}/{page}")), "{remote}: {name}");
                }
            }
        }
    }
}
