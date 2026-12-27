//! Privilege boundary between the remote `main` windows and Companion's local ones.

use tauri::Url;

use crate::origin::InstallOrigin;

/// Shows the CreatorCrate server. Holds no Tauri capability, and neither do the others of
/// [`main_labels`].
pub const MAIN: &str = "main";
/// How many windows may show CreatorCrate at the same time.
pub const MAX_MAIN_WINDOWS: usize = 12;
/// Shows Companion's bundled UI: setup, connection recovery and the progress of a reset.
pub const SETUP: &str = "setup";

/// Those of all windows that can show CreatorCrate: `main`, `main-2`, `main-3` and so on. What the
/// comments of Companion say about `main` holds for each of them.
pub fn main_labels() -> impl Iterator<Item = String> {
    let others = (2..=MAX_MAIN_WINDOWS).map(|number| format!("{MAIN}-{number}"));
    std::iter::once(MAIN.to_owned()).chain(others)
}

/// The only place that decides which windows show CreatorCrate.
pub fn is_main_label(label: &str) -> bool {
    label.starts_with(MAIN) && main_labels().any(|main| main == label)
}

/// Whether `url` belongs to Companion's own bundled UI.
///
/// WebView2 cannot serve custom schemes as secure origins, so Tauri maps `tauri://` to
/// `http://tauri.localhost` there.
pub fn is_local_ui(url: &Url) -> bool {
    let (scheme, host) = if cfg!(windows) {
        ("http", "tauri.localhost")
    } else {
        ("tauri", "localhost")
    };
    url.scheme() == scheme && url.host_str() == Some(host) && url.port().is_none()
}

/// The only address that a Social Poster window may show, without anything added to it.
pub fn is_social_poster_page(url: &Url) -> bool {
    is_local_ui(url)
        && url.path() == "/social-poster.html"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Hosts that Tauri answers inside the app instead of over the network.
pub fn is_reserved_host(host: &str) -> bool {
    ["tauri", "ipc", "asset"]
        .iter()
        .any(|name| host.strip_suffix(".localhost") == Some(name))
}

/// Whether a WebView shows `url` itself instead of passing it to another application.
pub fn is_web_page(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https" | "about" | "blob" | "data")
}

/// `main` may browse the web but never Companion's own pages or local files.
///
/// `mailto:` is the only address other applications may receive, because notes can contain
/// such links. Companion handles its own protocol links itself and drops all others.
pub fn main_may_navigate(url: &Url) -> bool {
    (is_web_page(url) || url.scheme() == "mailto")
        && !url.host_str().is_some_and(is_reserved_host)
}

/// The window of a dialog, see `detached` and `media`, never shows a page. It only has the empty one that `main` has
/// put the dialog in, and would lose that with any other.
pub fn detached_dialog_may_navigate(url: &Url) -> bool {
    url.scheme() == "about" && url.path() == "blank" && url.query().is_none()
}

/// Whether a protocol link followed in `main` may be acted on.
///
/// `document` is the page shown at that moment. A redirect can come from any server the
/// navigation passed through, so the page shown doesn't vouch for its target.
pub fn page_may_activate(
    origin: Option<&InstallOrigin>,
    document: Option<&Url>,
    redirected: bool,
) -> bool {
    match (origin, document) {
        (Some(origin), Some(document)) => !redirected && origin.is_origin_of(document),
        _ => false,
    }
}

/// Whether a link followed in `main` leads out of CreatorCrate. It must not open there, but in the
/// user's browser if [`is_safe_for_browser`].
///
/// A redirect doesn't count, whatever its target is: servers behind a proxy use them to switch to
/// `https` or to a page for signing in, and later return. Nor does a link on such a page, unless it
/// is CreatorCrate itself on the `https` address.
pub fn leaves_creatorcrate(
    origin: Option<&InstallOrigin>,
    document: Option<&Url>,
    target: &Url,
    redirected: bool,
) -> bool {
    let (Some(origin), Some(document)) = (origin, document) else {
        return false;
    };
    !redirected
        && matches!(target.scheme(), "http" | "https")
        && (origin.is_origin_of(document) || origin.is_upgraded_to(document))
        && !origin.is_origin_of(target)
        && target.origin() != document.origin()
}

/// Whether a link in CreatorCrate to `target` may open in another window of Companion, because the
/// user wants that. All others stay where they are, or go to the user's browser or another program.
///
/// Files that a link downloads can't be told from pages here. The script in the page can.
pub fn may_open_in_window(origin: &InstallOrigin, target: &Url) -> bool {
    // The origin of a `blob:` address is that of the page that made it.
    matches!(target.scheme(), "http" | "https")
        && target.username().is_empty()
        && target.password().is_none()
        && origin.is_origin_of(target)
        && !is_companion_settings(target)
}

/// Whether `url` is for Companion Settings, which `settings_entry.js` shows in a page of CreatorCrate.
pub fn is_companion_settings(url: &Url) -> bool {
    url.fragment().is_some_and(|fragment| fragment.starts_with("companion-settings"))
}

/// Whether the operating system may be asked to open `url`, which then is an ordinary web address
/// and can't be mistaken for anything else on a command line.
pub fn is_safe_for_browser(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty() && !is_reserved_host(host))
        // Only ever used to make an address look like another one.
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().bytes().all(|byte| byte.is_ascii_graphic() && byte != b'"')
}

/// Authorises a command of `setup` by the window that called it and the page shown there.
///
/// This repeats what the Tauri capability already enforces so that a capability mistake
/// alone cannot expose a command to a remote page.
pub fn is_authorized_caller(label: &str, url: &Url) -> bool {
    label == SETUP && is_local_ui(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    fn local() -> Url {
        url(if cfg!(windows) {
            "http://tauri.localhost/index.html"
        } else {
            "tauri://localhost/index.html"
        })
    }

    const REMOTE: [&str; 14] = [
        "https://cc.example/",
        "http://localhost/",
        "http://localhost:3000/",
        "https://tauri.localhost/",
        "http://tauri.localhost:8080/",
        "http://tauri.localhost.evil.example/",
        "http://evil.tauri.localhost/",
        "about:blank",
        "data:text/html,hi",
        "file:///C:/Windows/win.ini",
        "javascript:alert(1)",
        "creatorcrate-open://open?v=2",
        "asset://localhost/secret",
        "mailto:someone@cc.example",
    ];

    #[test]
    fn the_local_window_rejects_every_other_address() {
        assert!(is_local_ui(&local()));
        for value in REMOTE {
            assert!(!is_local_ui(&url(value)), "{value}");
        }
    }

    #[test]
    fn only_twelve_labels_belong_to_windows_with_creatorcrate() {
        let labels: Vec<_> = main_labels().collect();
        assert_eq!(labels.len(), MAX_MAIN_WINDOWS);
        assert_eq!(labels[..3], ["main", "main-2", "main-3"]);
        assert_eq!(labels[11], "main-12");
        assert!(labels.iter().all(|label| is_main_label(label)));
        for other in [
            SETUP, "", "Main", "main-", "main-0", "main-1", "main-02", "main-+2", "main-13", "main-2 ",
            "main-2-3", "main2", "main-x", "main-social-1", "maindialog-1", "main-*",
            "social-0123456789abcdef0123456789abcdef", "dialog-0123456789abcdef0123456789abcdef",
        ] {
            assert!(!is_main_label(other), "{other}");
        }
    }

    #[test]
    fn only_setup_may_call_commands() {
        assert!(is_authorized_caller(SETUP, &local()));
        let others = ["social-0123456789abcdef0123456789abcdef", "settings", ""];
        let mains: Vec<_> = main_labels().collect();
        let mains = mains.iter().map(String::as_str);
        for label in [SETUP].into_iter().chain(others).chain(mains) {
            if label != SETUP {
                assert!(!is_authorized_caller(label, &local()), "{label}");
            }
            for value in REMOTE {
                assert!(
                    !is_authorized_caller(label, &url(value)),
                    "{label} from {value}"
                );
            }
        }
    }

    #[test]
    fn a_social_poster_window_shows_only_its_own_page() {
        let page = local().join("social-poster.html").unwrap();
        assert!(is_social_poster_page(&page));
        let other_pages = [
            "/",
            "/index.html",
            "/a/social-poster.html",
            "/social-poster.html/",
            "/social-poster.html?a",
            "/social-poster.html#a",
            "/Social-Poster.html",
            "/social-proof.html",
        ]
        .map(|path| local().join(path).unwrap());
        for url in other_pages.into_iter().chain(REMOTE.map(url)) {
            assert!(!is_social_poster_page(&url), "{url}");
        }
        assert!(!is_social_poster_page(&url("https://cc.example/social-poster.html")));
    }

    #[test]
    fn main_cannot_open_companion_pages_or_local_files() {
        for value in [
            "http://tauri.localhost/index.html",
            "https://tauri.localhost/",
            "http://ipc.localhost/save_install_url",
            "http://asset.localhost/C:/secret",
            "tauri://localhost/",
            "asset://localhost/secret",
            "file:///C:/Windows/win.ini",
            "creatorcrate-open://open?v=2",
            "creatorcrate-social://prepare?v=2",
            "ms-settings:privacy",
            "javascript:alert(1)",
        ] {
            assert!(!main_may_navigate(&url(value)), "{value}");
        }
        for value in [
            "https://cc.example/projects",
            "http://localhost:3000/",
            "about:blank",
            "blob:https://cc.example/1",
            "mailto:someone@cc.example",
        ] {
            assert!(main_may_navigate(&url(value)), "{value}");
        }
    }

    #[test]
    fn the_window_of_a_dialog_shows_no_page() {
        for value in ["about:blank", "about:blank#0123456789abcdef0123456789abcdef"] {
            assert!(detached_dialog_may_navigate(&url(value)), "{value}");
        }
        for value in REMOTE.into_iter().chain(["https://cc.example/projects/1", "about:srcdoc", "about:blank?a", "blob:https://cc.example/1"]) {
            assert!(value == "about:blank" || !detached_dialog_may_navigate(&url(value)), "{value}");
        }
        assert!(!detached_dialog_may_navigate(&local()));
    }

    #[test]
    fn only_pages_of_creatorcrate_open_in_another_window() {
        let origin = InstallOrigin::parse("http://cc.example:3000").unwrap();
        for value in ["http://cc.example:3000", "http://CC.example:3000/projects/1?a=b#c", "http://cc.example:3000/#companion"] {
            assert!(may_open_in_window(&origin, &url(value)), "{value}");
        }
        for value in REMOTE.into_iter().chain([
            "https://cc.example:3000/",
            "http://cc.example:3001/",
            "http://user@cc.example:3000/",
            "http://:password@cc.example:3000/",
            "blob:http://cc.example:3000/0123",
            "http://cc.example:3000/#companion-settings",
            "http://cc.example:3000/projects?a#companion-settings/social-permissions",
            "creatorcrate-social://post?v=1",
        ]) {
            assert!(!may_open_in_window(&origin, &url(value)), "{value}");
        }
        assert!(!may_open_in_window(&origin, &local()));
    }

    #[test]
    fn only_the_configured_origin_may_activate_protocol_links() {
        let origin = InstallOrigin::parse("https://cc.example").unwrap();
        let page = url("https://cc.example/projects/1?tab=files");
        assert!(page_may_activate(Some(&origin), Some(&page), false));
        assert!(!page_may_activate(Some(&origin), Some(&page), true));
        assert!(!page_may_activate(Some(&origin), None, false));
        assert!(!page_may_activate(None, Some(&page), false));
        for value in REMOTE.into_iter().chain([
            "https://evil.example/",
            "http://cc.example/",
            "https://cc.example:8443/",
            "https://sub.cc.example/",
            "https://cc.example.evil.example/",
            "https://cc.example@evil.example/",
        ]) {
            if value == "https://cc.example/" {
                continue;
            }
            assert!(
                !page_may_activate(Some(&origin), Some(&url(value)), false),
                "{value}"
            );
        }
    }
}
