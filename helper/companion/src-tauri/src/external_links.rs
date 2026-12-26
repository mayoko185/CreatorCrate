//! Links that lead out of CreatorCrate, which open in the user's browser.
//!
//! `guard` decides which ones do. Only an [`ExternalLink`] ever reaches the operating system, and
//! there is no other way to make one than through that check.

use std::path::PathBuf;

use tauri::Url;

use crate::diagnostics::note;
use crate::guard;
use crate::paths::DATA_DIR_VAR;
use crate::platform;

/// An absolute path to a file that takes the place of the browser: every address is added to it as
/// a line. Only for tests that run the whole application. Only debug builds with an isolated data
/// directory use it.
const STAND_IN_VAR: &str = "CREATORCRATE_COMPANION_TEST_BROWSER";

/// An `http` or `https` address that is safe to pass on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalLink(Url);

impl ExternalLink {
    pub fn new(address: &Url) -> Option<Self> {
        guard::is_safe_for_browser(address).then(|| Self(address.clone()))
    }
}

/// Whatever opens the links. Returns whether that worked. May block.
pub trait Browser: Send + Sync + 'static {
    fn open(&self, link: &ExternalLink) -> bool;
}

pub struct ExternalLinks(Box<dyn Browser>);

impl ExternalLinks {
    pub fn new(browser: impl Browser) -> Self {
        Self(Box::new(browser))
    }

    pub fn from_environment() -> Self {
        let isolated = std::env::var_os(DATA_DIR_VAR).is_some();
        match std::env::var_os(STAND_IN_VAR) {
            Some(file) if cfg!(debug_assertions) && isolated => Self::new(StandIn(file.into())),
            _ => Self::new(System),
        }
    }

    pub fn open(&self, link: &ExternalLink) {
        if !self.0.open(link) {
            // Without the address, see `note`.
            note(format_args!("an external link couldn't be opened"));
        }
    }
}

/// The user's default browser.
struct System;

impl Browser for System {
    fn open(&self, link: &ExternalLink) -> bool {
        // Every test has to bring its own.
        assert!(!cfg!(test), "a test would open a browser");
        platform::open_in_browser(&link.0).is_ok()
    }
}

struct StandIn(PathBuf);

impl Browser for StandIn {
    fn open(&self, link: &ExternalLink) -> bool {
        use std::io::Write;

        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .and_then(|mut file| writeln!(file, "{}", link.0))
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::origin::InstallOrigin;

    #[derive(Clone, Default)]
    struct FakeBrowser(Arc<Mutex<Vec<String>>>);

    impl Browser for FakeBrowser {
        fn open(&self, link: &ExternalLink) -> bool {
            self.0.lock().unwrap().push(link.0.to_string());
            true
        }
    }

    const PAGE: &str = "https://cc.example/projects/1?tab=files";

    /// What happens to a link in a page at `document`: whether `main` leaves it alone, and what the
    /// browser is asked to open.
    fn follow(document: &str, target: &str, redirected: bool) -> (bool, Vec<String>) {
        let origin = InstallOrigin::parse("https://cc.example").unwrap();
        let (document, target) = (document.parse().ok(), target.parse().unwrap());
        let browser = FakeBrowser::default();
        let links = ExternalLinks::new(browser.clone());
        let leaves =
            guard::leaves_creatorcrate(Some(&origin), document.as_ref(), &target, redirected);
        if leaves && let Some(link) = ExternalLink::new(&target) {
            links.open(&link);
        }
        let opened = browser.0.lock().unwrap().clone();
        (leaves, opened)
    }

    #[test]
    fn links_to_other_sites_open_in_the_browser() {
        for target in [
            "https://www.patreon.com/posts/my-art-1?a=b&c=%20d#top",
            "http://other.example/",
            "http://cc.example/",
            "https://cc.example:8443/",
            "https://sub.cc.example/",
            "http://192.168.1.20:3000/",
            "http://[::1]:3000/",
            "https://xn--bcher-kva.example/",
        ] {
            assert_eq!(follow(PAGE, target, false), (true, vec![target.to_owned()]), "{target}");
        }
        // Nothing in an address can end an argument on a command line.
        let (_, opened) = follow(PAGE, "https://a.example/a\" b?\"c d#\"e f", false);
        assert_eq!(opened, ["https://a.example/a%22%20b?%22c%20d#%22e%20f"]);
    }

    #[test]
    fn everything_else_never_reaches_the_browser() {
        // Those stay in `main`, or are for others to decide.
        for target in [
            PAGE,
            "https://cc.example/",
            "https://CC.example:443/releases/2",
            "creatorcrate-open://open?v=2&path=a",
            "creatorcrate-social://prepare?v=2",
            "creatorcrate-companion:window-close?0123456789abcdef0123456789abcdef",
            "file:///C:/Windows/System32/calc.exe",
            "file://server/share/a.exe",
            "javascript:alert(1)",
            "data:text/html,hi",
            "blob:https://cc.example/1",
            "about:blank",
            "mailto:someone@cc.example",
            "ms-settings:privacy",
            "ftp://other.example/",
            "view-source:https://other.example/",
        ] {
            assert_eq!(follow(PAGE, target, false), (false, vec![]), "{target}");
        }
        // Those open nowhere.
        for target in [
            "https://cc.example@evil.example/",
            "https://:secret@evil.example/",
            "http://tauri.localhost/index.html",
            "http://ipc.localhost/reset_app",
        ] {
            assert_eq!(follow(PAGE, target, false), (true, vec![]), "{target}");
        }
        for unsafe_address in [
            "file:///C:/a.exe",
            "javascript:alert(1)",
            "data:text/html,hi",
            "blob:https://cc.example/1",
            "creatorcrate-open://open?v=2",
            "cmd:calc",
        ] {
            assert_eq!(ExternalLink::new(&unsafe_address.parse().unwrap()), None);
        }
        assert!("https://".parse::<Url>().is_err() && "//a.example".parse::<Url>().is_err());
    }

    /// Signing in through a proxy and the switch to `https` have to work as before.
    #[test]
    fn redirects_and_pages_of_other_sites_stay_in_main() {
        for target in ["https://auth.example/", "http://cc.example/"] {
            assert_eq!(follow(PAGE, target, true), (false, vec![]));
        }
        for document in ["https://auth.example/login", "http://cc.example/", "about:blank", ""] {
            assert_eq!(follow(document, "https://other.example/", false), (false, vec![]));
        }
    }

    #[test]
    fn creatorcrate_behind_a_redirect_to_https_has_external_links_too() {
        let origin = InstallOrigin::parse("http://cc.example").unwrap();
        let leaves = |document: &str, target: &str| {
            let document: Url = document.parse().unwrap();
            let target = target.parse().unwrap();
            guard::leaves_creatorcrate(Some(&origin), Some(&document), &target, false)
        };
        assert!(leaves("https://cc.example/projects/1", "https://other.example/"));
        assert!(!leaves("https://cc.example/projects/1", "https://cc.example/projects/2"));
        assert!(!leaves("https://cc.example/projects/1", "http://cc.example/projects/2"));
        // For example a page for signing in, on its way back.
        assert!(!leaves("https://cc.example:9091/", "https://cc.example/"));
        assert!(!leaves("https://auth.example/", "https://cc.example/"));
    }

    #[test]
    #[should_panic = "a test would open a browser"]
    fn tests_cannot_open_the_real_browser() {
        ExternalLinks::from_environment()
            .open(&ExternalLink::new(&"https://a.example/".parse().unwrap()).unwrap());
    }
}
