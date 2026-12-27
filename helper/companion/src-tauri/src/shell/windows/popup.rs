//! What becomes of a popup that a page of CreatorCrate wants to open. None ever does, except for the
//! dialogs in `media` and `detached`, which are asked first.
//!
//! The WebViews don't tell whether the user has clicked a link or a script has called `window.open`.
//! So a page of CreatorCrate opens in another window only if Companion's own script says that the user
//! wants it. Links to other sites and programs go where they would go without a popup, too.

use tauri::Url;

use crate::guard;
use crate::origin::InstallOrigin;
use crate::settings_entry::{Aside, SettingsEntry};

#[derive(Debug, PartialEq)]
pub(in crate::shell) enum Popup {
    /// The user has clicked a link in a way that opens it in another window.
    Window(Url),
    /// See [`Aside::StayInWindow`].
    Stay,
    /// The heading of the page.
    Title(String),
    /// See [`Aside::MenuOpens`].
    Menu(String),
    /// Leads out of CreatorCrate, to a page.
    External,
    /// May be one of Companion's own links, which have to be checked like all others.
    Protocol,
    Refused,
}

impl Popup {
    /// `document` is the page that is shown in the window `label`, which wants to open `target`.
    pub(in crate::shell) fn of(
        entry: &SettingsEntry,
        label: &str,
        origin: Option<&InstallOrigin>,
        document: Option<&Url>,
        target: &Url,
    ) -> Self {
        match entry.aside(label, origin, document, target) {
            Some(Ok(Aside::OpenWindow(target))) => {
                let allowed = origin.is_some_and(|origin| guard::may_open_in_window(origin, &target));
                return if allowed { Self::Window(target) } else { Self::Refused };
            }
            Some(Ok(Aside::StayInWindow)) => return Self::Stay,
            Some(Ok(Aside::Title(heading))) => return Self::Title(heading),
            Some(Ok(Aside::MenuOpens(link))) => return Self::Menu(link),
            Some(Err(_)) => return Self::Refused,
            None => {}
        }
        if guard::leaves_creatorcrate(origin, document, target, false) {
            Self::External
        } else if matches!(target.scheme(), "creatorcrate-open" | "creatorcrate-social") {
            Self::Protocol
        } else {
            Self::Refused
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_entry::tests::aside_address;

    const PAGE: &str = "https://cc.example/projects/1?tab=files";

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    fn origin() -> InstallOrigin {
        InstallOrigin::parse("https://cc.example").unwrap()
    }

    fn from(entry: &SettingsEntry, label: &str, document: &str, target: &str) -> Popup {
        Popup::of(entry, label, Some(&origin()), Some(&url(document)), &url(target))
    }

    /// The most important one: `window.open` never leads to a window, whatever a script passes.
    #[test]
    fn no_script_can_open_a_window() {
        let entry = SettingsEntry::new();
        for target in [
            "https://cc.example/",
            "https://cc.example/projects",
            "https://cc.example/projects/1?tab=files#notes",
            "https://cc.example/#companion-settings",
            "about:blank",
            "about:blank#0123456789abcdef0123456789abcdef",
            "about:srcdoc",
            "blob:https://cc.example/0123",
            "data:text/html,hi",
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "mailto:someone@cc.example",
            "tauri://localhost/index.html",
            "creatorcrate-companion:window-open",
            "creatorcrate-companion:window-open?",
            "creatorcrate-companion:window-open?https%3A%2F%2Fcc.example%2F",
            "creatorcrate-companion:window-open?0123456789abcdef0123456789abcdef&https%3A%2F%2Fcc.example%2F",
            "creatorcrate-companion:window-title?0123456789abcdef0123456789abcdef&Hacked",
            "creatorcrate-companion:menu-opens?0123456789abcdef0123456789abcdef&https%3A%2F%2Fcc.example%2F",
            "other-app://run",
        ] {
            for label in ["main", "main-2", "main-12"] {
                assert_eq!(from(&entry, label, PAGE, target), Popup::Refused, "{label}: {target}");
            }
        }
    }

    #[test]
    fn the_script_of_companion_opens_pages_of_creatorcrate_only() {
        let entry = SettingsEntry::new();
        let ask = |target: &str| from(&entry, "main-2", PAGE, &aside_address(&entry, "main-2", "window-open", target));
        for target in [
            "https://cc.example/",
            "https://cc.example/projects/2?tab=files&a=%26#notes",
            "https://cc.example/login",
        ] {
            assert_eq!(ask(target), Popup::Window(url(target)));
        }
        for target in [
            // Companion's own pages in the page, and everything that isn't one of CreatorCrate.
            "https://cc.example/#companion-settings",
            "https://cc.example/projects/1#companion-settings/social-permissions",
            "http://cc.example/",
            "https://cc.example:8443/",
            "https://evil.example/",
            "https://user@cc.example/",
            "blob:https://cc.example/0123",
            "javascript:alert(1)",
            "about:blank",
            "creatorcrate-open://open?v=2&path=a",
            "creatorcrate-social://post?v=1",
            "/projects",
            "",
        ] {
            assert_eq!(ask(target), Popup::Refused, "{target}");
        }
    }

    #[test]
    fn no_window_can_ask_in_the_name_of_another() {
        let entry = SettingsEntry::new();
        for sender in ["main", "main-2", "main-3"] {
            let open = aside_address(&entry, sender, "window-open", "https://cc.example/");
            let title = aside_address(&entry, sender, "window-title", "Mine");
            let menu = aside_address(&entry, sender, "menu-opens", "https://cc.example/");
            for label in ["main", "main-2", "main-3"] {
                let own = label == sender;
                assert_eq!(from(&entry, label, PAGE, &open) != Popup::Refused, own, "{sender} in {label}");
                let expected = if own { Popup::Title("Mine".into()) } else { Popup::Refused };
                assert_eq!(from(&entry, label, PAGE, &title), expected, "{sender} in {label}");
                let expected = if own { Popup::Menu("https://cc.example/".into()) } else { Popup::Refused };
                assert_eq!(from(&entry, label, PAGE, &menu), expected, "{sender} in {label}");
            }
            // Neither can a page of another server, nor one before setup or during a reset.
            for foreign in ["https://evil.example/", "http://cc.example/", "about:blank"] {
                assert_eq!(from(&entry, sender, foreign, &open), Popup::Refused, "{foreign}");
                assert_eq!(from(&entry, sender, foreign, &menu), Popup::Refused, "{foreign}");
            }
            assert_eq!(Popup::of(&entry, sender, None, Some(&url(PAGE)), &url(&open)), Popup::Refused);
            assert_eq!(Popup::of(&entry, sender, Some(&origin()), None, &url(&open)), Popup::Refused);
        }
        for other in ["setup", "dialog-0123456789abcdef0123456789abcdef", "main-13"] {
            let open = aside_address(&entry, other, "window-open", "https://cc.example/");
            assert_eq!(from(&entry, other, PAGE, &open), Popup::Refused, "{other}");
        }
    }

    #[test]
    fn links_out_of_creatorcrate_go_on_as_before() {
        let entry = SettingsEntry::new();
        for target in ["https://www.patreon.com/posts/1", "http://cc.example/", "https://cc.example:8443/"] {
            assert_eq!(from(&entry, "main", PAGE, target), Popup::External, "{target}");
        }
        // Isn't CreatorCrate either, but no browser is asked to open it.
        let reserved = url("http://tauri.localhost/index.html");
        assert_eq!(from(&entry, "main", PAGE, reserved.as_str()), Popup::External);
        assert_eq!(crate::external_links::ExternalLink::new(&reserved), None);
        for target in ["creatorcrate-open://open?v=2&path=a", "creatorcrate-social://post?v=1"] {
            assert_eq!(from(&entry, "main", PAGE, target), Popup::Protocol, "{target}");
        }
    }
}
