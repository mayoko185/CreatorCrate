//! "Companion Settings" in CreatorCrate's own pages.
//!
//! The page can't call Companion. The only thing it can ask for is a reset, by navigating to
//! a reserved address that Companion recognises and cancels. Companion sends messages to
//! the page by running a script in it.

use std::hash::{BuildHasher, RandomState};

use tauri::Url;

use crate::guard;
use crate::origin::InstallOrigin;

const SCRIPT: &str = include_str!("settings_entry.js");
/// Never registered with the operating system. An `http` address wouldn't do, because
/// WebView2 requests it from the server even if the navigation is cancelled.
const RESET: &str = "creatorcrate-companion:reset";

pub struct SettingsEntry {
    /// Known only to the script in the top-level page. WebKitGTK doesn't tell which frame
    /// a navigation belongs to, and frames of other sites can navigate the top-level page.
    reset_key: String,
    /// Names the event that carries messages to the page. Scripts of the page may learn it,
    /// so it has to differ from the key above. All it can do is open the settings.
    channel: String,
}

impl SettingsEntry {
    pub fn new() -> Self {
        let random = || RandomState::new().hash_one(RESET);
        let key = || format!("{:016x}{:016x}", random(), random());
        Self {
            reset_key: key(),
            channel: key(),
        }
    }

    /// The script that adds Companion Settings to pages of `origin`.
    pub fn script(&self, origin: &InstallOrigin) -> String {
        let config = serde_json::json!({
            "origin": origin.to_string(),
            "version": env!("CARGO_PKG_VERSION"),
            "channel": self.channel,
            "trigger": self.trigger(),
        });
        format!("({SCRIPT})({config});")
    }

    /// Shows Companion Settings in the current page.
    pub fn open_script(&self, origin: &InstallOrigin) -> String {
        self.message_script(origin, serde_json::Value::Null)
    }

    /// Tells the page that the reset it asked for has changed nothing.
    pub fn reset_failed_script(&self, origin: &InstallOrigin, message: &str) -> String {
        self.message_script(origin, message.into())
    }

    fn message_script(&self, origin: &InstallOrigin, detail: serde_json::Value) -> String {
        let origin = serde_json::Value::from(origin.to_string());
        let channel = serde_json::Value::from(self.channel.as_str());
        format!(
            "if (location.origin === {origin}) window.dispatchEvent(new CustomEvent({channel}, {{ detail: {detail} }}));"
        )
    }

    fn trigger(&self) -> String {
        format!("{RESET}?{}", self.reset_key)
    }

    /// Whether a top-level navigation from `document` to `target` is the user's request to
    /// reset Companion. There is no `origin` before setup or during a reset.
    pub fn is_reset_request(
        &self,
        origin: Option<&InstallOrigin>,
        document: Option<&Url>,
        target: &Url,
        redirected: bool,
    ) -> bool {
        guard::page_may_activate(origin, document, redirected)
            && target.as_str() == self.trigger()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(value: &str) -> InstallOrigin {
        InstallOrigin::parse(value).unwrap()
    }

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn only_the_configured_origin_can_request_a_reset() {
        let entry = SettingsEntry::new();
        let configured = origin("http://cc.example:3000");
        let page = url("http://cc.example:3000/projects/1?tab=files#companion-settings");
        let trigger = url(&entry.trigger());
        assert!(entry.is_reset_request(Some(&configured), Some(&page), &trigger, false));

        // A redirect, an unknown page, and setup or a reset that isn't complete.
        assert!(!entry.is_reset_request(Some(&configured), Some(&page), &trigger, true));
        assert!(!entry.is_reset_request(Some(&configured), None, &trigger, false));
        assert!(!entry.is_reset_request(None, Some(&page), &trigger, false));

        for other in [
            "https://cc.example:3000/",
            "http://cc.example/",
            "http://cc.example:3001/",
            "http://sub.cc.example:3000/",
            "http://evil.example/",
            "about:blank",
        ] {
            assert!(
                !entry.is_reset_request(Some(&configured), Some(&url(other)), &trigger, false),
                "from {other}"
            );
        }
    }

    /// Subframes don't know the key, so whatever they request differs from the trigger.
    #[test]
    fn other_addresses_and_guessed_keys_do_not_reset() {
        let entry = SettingsEntry::new();
        let configured = origin("https://cc.example");
        let page = url("https://cc.example/");
        let (key, channel) = (&entry.reset_key, &entry.channel);
        for target in [
            "https://cc.example/".into(),
            "https://cc.example/settings".into(),
            "creatorcrate-companion:reset".into(),
            "creatorcrate-companion:reset?".into(),
            "creatorcrate-companion:reset?0123456789abcdef0123456789abcdef".into(),
            format!("creatorcrate-companion:reset?{channel}"),
            format!("creatorcrate-companion:reset?{key}&x"),
            format!("creatorcrate-companion:reset?{key}#x"),
            format!("creatorcrate-companion:reset/?{key}"),
            format!("creatorcrate-companion://reset?{key}"),
            format!("creatorcrate-companion:settings?{key}"),
            format!("creatorcrate-open:reset?{key}"),
            format!("https://cc.example/reset?{key}"),
        ] {
            let target = url(&target);
            assert!(
                !entry.is_reset_request(Some(&configured), Some(&page), &target, false),
                "{target}"
            );
        }
        let other_run = url(&SettingsEntry::new().trigger());
        assert!(!entry.is_reset_request(Some(&configured), Some(&page), &other_run, false));
    }

    /// Even a link with a wrong key stays inside Companion and never reaches a server.
    #[test]
    fn the_address_is_no_page_and_no_protocol_link() {
        let trigger = SettingsEntry::new().trigger();
        assert!(!guard::main_may_navigate(&url(&trigger)));
        assert!(crate::activation::Activation::parse(&trigger).is_err());
    }

    #[test]
    fn every_run_uses_other_keys() {
        let keys: std::collections::HashSet<_> = (0..100)
            .map(|_| SettingsEntry::new())
            .flat_map(|entry| [entry.reset_key, entry.channel])
            .collect();
        assert_eq!(keys.len(), 200);
        assert!(keys.iter().all(|key| key.len() == 32));
    }

    #[test]
    fn the_script_checks_frame_and_origin_before_anything_else() {
        let body = SCRIPT.split_once("=> {").unwrap().1;
        let mut statements = body.lines().map(str::trim).filter(|line| !line.is_empty());
        assert_eq!(
            statements.next(),
            Some("if (window !== window.top) return;")
        );
        assert_eq!(
            statements.next(),
            Some("if (window.location.origin !== origin) return;")
        );
    }

    #[test]
    fn the_script_targets_both_menus_and_works_under_the_servers_csp() {
        for part in [
            r#"'.app-nav-link[data-nav-key="settings"] + .app-nav-children'"#,
            r#"'.mobile-nav-link[data-nav-key="settings"] + .mobile-nav-children'"#,
            "const KEY = 'companion-settings';",
            "if (!menu || menu.querySelector(`[data-nav-key=\"${KEY}\"]`)) return menu;",
            // Keeps the last entry visible when text is enlarged.
            "menu.style.maxHeight = open ? `${menu.scrollHeight + 1}px` : '';",
            "link.style.whiteSpace = 'normal';",
        ] {
            assert!(SCRIPT.contains(part), "{part}");
        }
        for forbidden in [
            "__TAURI",
            "ipc",
            "'style',",
            "innerHTML",
            "eval(",
            "light-dark(",
            "/settings/open-locally",
            "/settings/social-prep",
        ] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden}");
        }
    }

    /// The page could read the key from an element or a request, but not from the script.
    #[test]
    fn the_script_uses_the_reset_address_only_to_navigate() {
        let uses: Vec<_> = SCRIPT
            .lines()
            .map(str::trim)
            .filter(|line| line.contains("trigger") && !line.starts_with("//"))
            .collect();
        assert_eq!(
            uses,
            [
                "({ origin, version, channel, trigger }) => {",
                "window.location.assign(trigger);",
            ]
        );
        // The browser reports that navigation to the page unless it is stopped.
        assert!(SCRIPT.contains("if (requesting) apply(stopImmediatePropagation, event, []);"));
        assert!(SCRIPT.contains("if (event.isTrusted) startReset();"));
    }

    /// Otherwise the page could replace a function, receive a callback and call it itself.
    #[test]
    fn the_reset_callbacks_go_only_to_functions_the_page_cannot_replace() {
        let position = |part: &str| SCRIPT.find(part).unwrap_or_else(|| panic!("{part}"));
        let first_function = position("function requestReset()");
        for captured in [
            "const { apply } = Reflect;",
            "const { addEventListener } = EventTarget.prototype;",
            "const defer = window.setTimeout;",
        ] {
            assert!(position(captured) < first_function, "{captured}");
        }
        position("apply(addEventListener, confirm, ['click', (event) => {");
        position("apply(defer, window, [requestReset, 100]);");
        assert!(!SCRIPT.contains("confirm.addEventListener"));
        assert_eq!(SCRIPT.matches("requestReset").count(), 2);
        assert_eq!(SCRIPT.matches("startReset").count(), 2);
        let start = &SCRIPT[position("function startReset()")..];
        assert!(start.split_once(';').unwrap().0.ends_with("'use strict'"));
    }

    #[test]
    fn the_script_receives_the_exact_configured_origin_and_the_version() {
        let entry = SettingsEntry::new();
        for (configured, expected) in [
            ("https://CC.example:443/", "https://cc.example"),
            ("http://[::1]:3000", "http://[::1]:3000"),
            ("https://bücher.example", "https://xn--bcher-kva.example"),
        ] {
            let script = entry.script(&origin(configured));
            assert!(script.contains(&format!(r#""origin":"{expected}""#)));
            assert!(script.contains(r#""version":"0.10.0""#));
            assert!(script.contains(&format!(r#""trigger":"{}""#, entry.trigger())));
        }
    }

    #[test]
    fn messages_reach_only_the_configured_origin_and_never_carry_the_reset_key() {
        let entry = SettingsEntry::new();
        let configured = origin("https://CC.example/");
        let open = entry.open_script(&configured);
        let failed = entry.reset_failed_script(&configured, "\"</script>\n");
        for script in [&open, &failed] {
            assert!(script.starts_with(r#"if (location.origin === "https://cc.example") "#));
            assert!(script.contains(&entry.channel));
            assert!(!script.contains(&entry.reset_key));
        }
        assert!(open.ends_with("{ detail: null }));"));
        assert!(failed.ends_with(r#"{ detail: "\"</script>\n" }));"#));
    }
}
