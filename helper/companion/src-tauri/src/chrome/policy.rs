//! Which windows may use the commands of [`chrome`](super).

use tauri::Url;

use crate::{guard, social};

/// One entry for each kind of window that has its own header and whose page may ask for this.
/// Each tells whether `label` is such a window and `url` is the page that belongs there.
///
/// `main` and `main-2` to `main-12` must never be one of them, because they show pages of a server.
const WINDOWS: [fn(&str, &Url) -> bool; 2] =
    [guard::is_authorized_caller, social::is_session_page];

/// Repeats what the capabilities already enforce, so that a mistake there alone can't give a
/// remote page control over a window.
pub fn may_use_chrome(label: &str, url: Option<&Url>) -> bool {
    url.is_some_and(|url| WINDOWS.iter().any(|is_page_of| is_page_of(label, url)))
}

/// Only the header of Social Poster has a button for it.
pub fn may_minimize(label: &str, url: Option<&Url>) -> bool {
    url.is_some_and(|url| social::is_session_page(label, url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{MAIN, SETUP};

    const SOCIAL: &str = "social-0123456789abcdef0123456789abcdef";

    fn local(page: &str) -> Url {
        let origin = if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" };
        format!("{origin}/{page}").parse().unwrap()
    }

    #[test]
    fn only_setup_and_social_poster_windows_may_use_it() {
        assert!(may_use_chrome(SOCIAL, Some(&local("social-poster.html"))));
        for page in ["", "index.html"] {
            assert!(may_use_chrome(SETUP, Some(&local(page))), "{page}");
        }
        let others = ["settings", "Setup", "setup-1", "social-*", "social-", "social-1", "main-social-1", ""];
        for label in others.map(str::to_owned).into_iter().chain(guard::main_labels()) {
            let label = label.as_str();
            for page in ["", "index.html", "social-poster.html"] {
                assert!(!may_use_chrome(label, Some(&local(page))), "{label}: {page}");
            }
        }
    }

    #[test]
    fn no_other_address_may_use_it() {
        for url in [
            "https://cc.example/",
            "https://cc.example/social-poster.html",
            "https://cc.example/index.html",
            "https://tauri.localhost/",
            "http://tauri.localhost:8080/index.html",
            "https://tauri.localhost/social-poster.html",
            "http://tauri.localhost:8080/social-poster.html",
            "http://tauri.localhost.evil.example/social-poster.html",
            "http://localhost/social-poster.html",
            "about:blank",
            "data:text/html,hi",
            "file:///C:/social-poster.html",
        ] {
            let url = url.parse().unwrap();
            for label in [SOCIAL, MAIN, SETUP] {
                assert!(!may_use_chrome(label, Some(&url)), "{label}: {url}");
            }
        }
        for label in [SOCIAL, MAIN, SETUP] {
            assert!(!may_use_chrome(label, None), "{label}");
        }
        // Whatever it shows, also if that is one of Companion's own pages.
        for url in [local("index.html"), local("social-poster.html"), "https://cc.example/".parse().unwrap()] {
            for label in guard::main_labels() {
                assert!(!may_use_chrome(&label, Some(&url)), "{label}: {url}");
            }
        }
        for page in ["index.html", "", "social-poster.html?a", "social-poster.html#a"] {
            assert!(!may_use_chrome(SOCIAL, Some(&local(page))), "{page}");
        }
    }

    #[test]
    fn only_social_poster_may_minimize_its_window() {
        assert!(may_minimize(SOCIAL, Some(&local("social-poster.html"))));
        let others = [
            SETUP,
            "dialog-0123456789abcdef0123456789abcdef",
            "media-0123456789abcdef0123456789abcdef",
            "settings",
            "social-",
            "social-1",
            "",
        ];
        for label in others.map(str::to_owned).into_iter().chain(guard::main_labels()) {
            for page in ["", "index.html", "social-poster.html"] {
                assert!(!may_minimize(&label, Some(&local(page))), "{label}: {page}");
            }
            assert!(!may_minimize(&label, None), "{label}");
        }
        for page in ["", "index.html", "social-poster.html?a", "social-poster.html#a"] {
            assert!(!may_minimize(SOCIAL, Some(&local(page))), "{page}");
        }
        for url in [
            "https://cc.example/social-poster.html",
            "https://tauri.localhost/social-poster.html",
            "http://tauri.localhost:8080/social-poster.html",
            "http://localhost/social-poster.html",
            "about:blank",
        ] {
            assert!(!may_minimize(SOCIAL, Some(&url.parse().unwrap())), "{url}");
        }
        assert!(!may_minimize(SOCIAL, None));
    }
}
