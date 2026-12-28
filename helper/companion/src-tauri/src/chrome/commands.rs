//! What the page of a window with its own header can ask for. All of it affects only the window
//! that calls, which has to show one of Companion's own pages, see [`policy`].
//!
//! These are async because Tauri runs synchronous commands inside a WebView event handler.

use tauri::{Url, WebviewWindow};

use super::actions::{self, ChromeError, FrameView, Press, ResizeDirection};
use super::geometry::Layout;
use super::{Appearance, policy};

fn authorize(window: &WebviewWindow) -> Result<(), ChromeError> {
    check(policy::may_use_chrome, window.label(), window.url().ok().as_ref())
}

fn check(
    may: fn(&str, Option<&Url>) -> bool,
    label: &str,
    url: Option<&Url>,
) -> Result<(), ChromeError> {
    may(label, url).then_some(()).ok_or(ChromeError::Unauthorized)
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

/// Only for Social Poster.
#[tauri::command]
pub async fn minimize_window(window: WebviewWindow) -> Result<(), ChromeError> {
    check(policy::may_minimize, window.label(), window.url().ok().as_ref())?;
    actions::minimize(&window)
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
    use crate::guard::{MAIN, SETUP, main_labels};

    const SOCIAL: &str = "social-0123456789abcdef0123456789abcdef";

    /// What [`minimize_window`] checks before it does anything.
    #[test]
    fn everyone_but_social_poster_is_told_that_it_may_not_minimize() {
        let origin = if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" };
        let answer = |label: &str, url: &str| check(policy::may_minimize, label, url.parse().ok().as_ref());
        assert_eq!(answer(SOCIAL, &format!("{origin}/social-poster.html")), Ok(()));
        let others = [
            SETUP,
            "dialog-0123456789abcdef0123456789abcdef",
            "media-0123456789abcdef0123456789abcdef",
        ];
        for label in others.map(str::to_owned).into_iter().chain(main_labels()) {
            for page in ["", "index.html", "social-poster.html"] {
                assert_eq!(
                    answer(&label, &format!("{origin}/{page}")),
                    Err(ChromeError::Unauthorized),
                    "{label}: {page}"
                );
            }
        }
        for url in [&format!("{origin}/index.html"), "https://cc.example/social-poster.html", ""] {
            assert_eq!(answer(SOCIAL, url), Err(ChromeError::Unauthorized), "{url}");
        }
        assert_eq!(serde_json::to_value(ChromeError::Unauthorized).unwrap(), "unauthorized");
        // `setup` can still use what its header has.
        assert_eq!(check(policy::may_use_chrome, SETUP, format!("{origin}/index.html").parse().ok().as_ref()), Ok(()));
    }

    /// What [`start_window_resize`] checks before it does anything. That the button is down and
    /// the window isn't maximized comes after it.
    #[test]
    fn only_the_dialogs_may_be_resized_in_the_eight_directions() {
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
