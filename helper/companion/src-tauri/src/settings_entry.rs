//! "Companion Settings" in CreatorCrate's own pages, and messages to them.
//!
//! The page can't call Companion. The script added here can only navigate to a reserved
//! address, which Companion recognises and cancels, to ask for what [`Request`] lists.
//! Companion sends messages to the page by running a script in it.

use std::hash::{BuildHasher, RandomState};

use serde::Serialize;
use tauri::Url;

use crate::chrome::{self, actions::WindowAction, geometry::Margins};
use crate::detached;
use crate::guard::{self, MAIN};
use crate::local_settings::{
    HandlerView, MappingChange, MappingsView, Task, TrustChange, TrustView,
};
use crate::open_locally::failure::Notice;
use crate::open_locally::mappings::MappingText;
use crate::open_locally::request::decode;
use crate::login::PendingSaveOffer;
use crate::origin::InstallOrigin;
use crate::shell::SavedLoginView;
use crate::social::trust::FolderText;

const SCRIPT: &str = include_str!("settings_entry.js");
/// See [`detached`].
const DETACHED_SCRIPT: &str = include_str!("detached.js");
/// Never registered with the operating system. An `http` address wouldn't do, because
/// WebView2 requests it from the server even if the navigation is cancelled.
const SCHEME: &str = "creatorcrate-companion:";
/// What the user calls the place that the vault is in.
const PASSWORD_STORAGE: &str = if cfg!(windows) {
    "Windows Credential Manager"
} else {
    "your system keyring"
};
/// Enough for three paths of the length that the page accepts, fully escaped.
const MAX_LENGTH: usize = 32 * 1024;

pub struct SettingsEntry {
    /// Known only to the script in the top-level page. WebKitGTK doesn't tell which frame
    /// a navigation belongs to, and frames of other sites can navigate the top-level page.
    key: String,
    /// Names the event that carries messages to the page. Scripts of the page may learn it,
    /// so it has to differ from the key above. All it can do is change what is shown.
    channel: String,
}

/// What the user can ask for in Companion Settings.
#[derive(Debug, PartialEq)]
pub enum Request {
    Reset,
    /// Shows every section as it is now.
    Refresh,
    /// Changes one section.
    Change(Task),
    SavedLogin(SavedLoginAction),
    /// What the header in the page can do with `main`.
    Window(WindowAction),
    /// One of the page's dialogs wants a window of its own.
    Detached(detached::Request),
}

/// What the user can decide about their saved login. The page never sends a login: the one
/// that is offered stays in Companion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedLoginAction {
    /// Saves the offered login. Contains the offer that the user saw.
    Accept(PendingSaveOffer),
    /// Forgets the offered login. Contains the offer that the user saw.
    Dismiss(PendingSaveOffer),
    /// Deletes the saved login.
    Forget,
}

/// The address has the right key but not the right form. Says nothing more, because the
/// address may contain a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// Everything a page is ever told. Never add secrets, tokens or full paths of programs or
/// failed links: the page's own scripts can listen.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Message {
    /// Shows Companion Settings.
    Open,
    /// The reset that the user asked for has changed nothing.
    ResetFailed { message: &'static str },
    Handler(HandlerView),
    Mappings(MappingsView),
    SocialHandler(HandlerView),
    SocialTrust(TrustView),
    /// Whether a login is or could be saved. Never the login itself, not even its username.
    SavedLogin(SavedLoginView),
    /// An Open locally link didn't work.
    LinkFailed(Notice),
    /// Sent to every page once it is complete, and whenever this changes.
    WindowState { maximized: bool },
    /// These are about the element with the id `dialog`, see [`detached`]. Without its nonce,
    /// because the page can listen.
    DialogArmed { dialog: &'static str },
    /// There is a window, or there won't be one.
    DialogOpened { dialog: &'static str, opened: bool },
    /// The window has the style sheets of `main` now.
    DialogStyled { dialog: &'static str },
    /// The user wants to close the window.
    DialogCloseRequested { dialog: &'static str },
    /// It was maximized or restored, by whomever.
    DialogMaximized { dialog: &'static str, maximized: bool },
}

impl SettingsEntry {
    pub fn new() -> Self {
        let random = || RandomState::new().hash_one(SCHEME);
        let key = || format!("{:016x}{:016x}", random(), random());
        Self {
            key: key(),
            channel: key(),
        }
    }

    /// The script that adds Companion Settings to pages of `origin`.
    ///
    /// Strict mode keeps its functions from the page, which could otherwise find them in
    /// `Function.caller` or `Error.prepareStackTrace` and call them itself.
    pub fn script(&self, origin: &InstallOrigin, offers_mappings: bool) -> String {
        let Margins { top, side, bottom } = chrome::Style::DIALOG.margins();
        let config = serde_json::json!({
            "origin": origin.to_string(),
            "version": env!("CARGO_PKG_VERSION"),
            "channel": self.channel,
            "secret": self.key,
            "offersMappings": offers_mappings,
            "passwordStorage": PASSWORD_STORAGE,
            // GTK moves the window, see `chrome::linux`.
            "nativeDrag": cfg!(target_os = "linux"),
            "dialogMargins": [top, side, bottom],
        });
        format!("(() => {{ 'use strict'; ({SCRIPT})({config}, ({DETACHED_SCRIPT})); }})();")
    }

    pub fn message_script(&self, origin: &InstallOrigin, message: &Message) -> String {
        let origin = serde_json::Value::from(origin.to_string());
        let channel = serde_json::Value::from(self.channel.as_str());
        let detail = serde_json::json!(message);
        format!(
            "if (window === window.top && location.origin === {origin}) window.dispatchEvent(new CustomEvent({channel}, {{ detail: {detail} }}));"
        )
    }

    /// The same for a window with one of the page's dialogs. It has no origin of its own.
    pub fn dialog_message_script(&self, message: &Message) -> String {
        let channel = serde_json::Value::from(self.channel.as_str());
        let detail = serde_json::json!(message);
        format!("window.dispatchEvent(new CustomEvent({channel}, {{ detail: {detail} }}));")
    }

    /// What a top-level navigation from `document` to `target` in the window `label` asks for, or
    /// `None` if it doesn't come from the script. There is no `origin` before setup or during a
    /// reset.
    pub fn request(
        &self,
        label: &str,
        origin: Option<&InstallOrigin>,
        document: Option<&Url>,
        target: &Url,
        redirected: bool,
    ) -> Option<Result<Request, Malformed>> {
        if label != MAIN || !guard::page_may_activate(origin, document, redirected) {
            return None;
        }
        self.read(target, parse)
    }

    /// The same for a window with one of the page's dialogs. It never shows a page, so only the
    /// script in `main` can navigate it. Nothing that `main` can ask for works from here.
    pub fn dialog_request(
        &self,
        label: &str,
        target: &Url,
    ) -> Option<Result<(detached::Nonce, detached::WindowRequest), Malformed>> {
        if !detached::is_label(label) {
            return None;
        }
        self.read(target, |action, parameters| detached::WindowRequest::parse(action, &parameters))
    }

    /// `None` without the right key.
    fn read<T>(
        &self,
        target: &Url,
        parse: impl FnOnce(&str, Vec<String>) -> Option<T>,
    ) -> Option<Result<T, Malformed>> {
        let address = target.as_str().split('#').next()?;
        let (action, parameters) = address.strip_prefix(SCHEME)?.split_once('?')?;
        let mut parameters = parameters.split('&');
        if parameters.next() != Some(&self.key) {
            return None;
        }
        if target.as_str().len() > MAX_LENGTH || target.fragment().is_some() {
            return Some(Err(Malformed));
        }
        let parameters: Option<Vec<_>> = parameters.map(decode).collect();
        Some(
            parameters
                .and_then(|parameters| parse(action, parameters))
                .ok_or(Malformed),
        )
    }
}

fn parse(action: &str, parameters: Vec<String>) -> Option<Request> {
    let mapping = |windows_root: &String, linux_mount: &String| MappingText {
        windows_root: windows_root.clone(),
        linux_mount: linux_mount.clone(),
    };
    let task = match (action, parameters.as_slice()) {
        ("reset", []) => return Some(Request::Reset),
        ("refresh", []) => return Some(Request::Refresh),
        ("login-accept", [seen]) => {
            return Some(Request::SavedLogin(SavedLoginAction::Accept(offer(seen)?)));
        }
        ("login-dismiss", [seen]) => {
            return Some(Request::SavedLogin(SavedLoginAction::Dismiss(offer(seen)?)));
        }
        ("login-forget", []) => return Some(Request::SavedLogin(SavedLoginAction::Forget)),
        ("window-minimize", []) => return Some(Request::Window(WindowAction::Minimize)),
        ("window-maximize-toggle", []) => {
            return Some(Request::Window(WindowAction::ToggleMaximize));
        }
        ("window-close", []) => return Some(Request::Window(WindowAction::Close)),
        ("window-drag", []) => return Some(Request::Window(WindowAction::Drag)),
        ("window-resize-n", []) => return Some(Request::Window(WindowAction::ResizeNorth)),
        ("handler-register", [seen]) => {
            let seen = serde_json::from_value(seen.as_str().into()).ok()?;
            Task::Handler(Some(seen))
        }
        ("social-handler-register", [seen]) => {
            let seen = serde_json::from_value(seen.as_str().into()).ok()?;
            Task::SocialHandler(Some(seen))
        }
        ("social-server-remove", [server]) => {
            Task::SocialTrust(Some(TrustChange::RemoveServer(server.clone())))
        }
        ("social-folder-remove", [server, folder]) => {
            Task::SocialTrust(Some(TrustChange::RemoveFolder(FolderText {
                server: server.clone(),
                folder: folder.clone(),
            })))
        }
        ("social-trust-clear", []) => Task::SocialTrust(Some(TrustChange::Clear)),
        ("mapping-add", [root, mount]) => {
            Task::Mappings(Some(MappingChange::Add(mapping(root, mount))))
        }
        ("mapping-update", [windows_root, root, mount]) => {
            Task::Mappings(Some(MappingChange::Update {
                windows_root: windows_root.clone(),
                mapping: mapping(root, mount),
            }))
        }
        ("mapping-remove", [windows_root]) => Task::Mappings(Some(MappingChange::Remove {
            windows_root: windows_root.clone(),
        })),
        ("mappings-clear", []) => Task::Mappings(Some(MappingChange::Clear)),
        _ => return detached::Request::parse(action, &parameters).map(Request::Detached),
    };
    Some(Request::Change(task))
}

fn offer(seen: &str) -> Option<PendingSaveOffer> {
    match seen {
        "save" => Some(PendingSaveOffer::Save),
        "update" => Some(PendingSaveOffer::Update),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_locally::failure::Failure;
    use crate::open_locally::handler::HandlerStatus;
    use crate::shell::{ActionResult, SavedLoginError, SavedLoginSnapshot};
    use crate::vault::{VaultError, VaultStatus};

    fn origin(value: &str) -> InstallOrigin {
        InstallOrigin::parse(value).unwrap()
    }

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    const PAGE: &str = "http://cc.example:3000/projects/1?tab=files#companion-settings";

    /// The request in an address with the right key, from the configured page.
    fn request(entry: &SettingsEntry, action: &str, rest: &str) -> Option<Result<Request, Malformed>> {
        let target = url(&format!("creatorcrate-companion:{action}?{}{rest}", entry.key));
        entry.request(
            MAIN,
            Some(&origin("http://cc.example:3000")),
            Some(&url(PAGE)),
            &target,
            false,
        )
    }

    fn text(windows_root: &str, linux_mount: &str) -> MappingText {
        MappingText {
            windows_root: windows_root.into(),
            linux_mount: linux_mount.into(),
        }
    }

    #[test]
    fn every_action_is_recognised() {
        let entry = SettingsEntry::new();
        for (action, rest, expected) in [
            ("reset", "", Request::Reset),
            ("refresh", "", Request::Refresh),
            (
                "login-accept",
                "&save",
                Request::SavedLogin(SavedLoginAction::Accept(PendingSaveOffer::Save)),
            ),
            (
                "login-accept",
                "&update",
                Request::SavedLogin(SavedLoginAction::Accept(PendingSaveOffer::Update)),
            ),
            (
                "login-dismiss",
                "&save",
                Request::SavedLogin(SavedLoginAction::Dismiss(PendingSaveOffer::Save)),
            ),
            (
                "login-dismiss",
                "&update",
                Request::SavedLogin(SavedLoginAction::Dismiss(PendingSaveOffer::Update)),
            ),
            ("login-forget", "", Request::SavedLogin(SavedLoginAction::Forget)),
            (
                "handler-register",
                "&legacyOpenLocally",
                Request::Change(Task::Handler(Some(HandlerStatus::LegacyOpenLocally))),
            ),
            (
                "mapping-add",
                "&D%3A%5CGr%C3%B6%C3%9Fe%20%26%20%2523&%2Fmnt%2Fa'(1)",
                Request::Change(Task::Mappings(Some(MappingChange::Add(text(
                    r"D:\Größe & %23",
                    "/mnt/a'(1)",
                ))))),
            ),
            (
                "mapping-update",
                "&D%3A%5Ca&&",
                Request::Change(Task::Mappings(Some(MappingChange::Update {
                    windows_root: r"D:\a".into(),
                    mapping: text("", ""),
                }))),
            ),
            (
                "mapping-remove",
                "&D%3A%5Ca",
                Request::Change(Task::Mappings(Some(MappingChange::Remove {
                    windows_root: r"D:\a".into(),
                }))),
            ),
            (
                "mappings-clear",
                "",
                Request::Change(Task::Mappings(Some(MappingChange::Clear))),
            ),
            (
                "social-handler-register",
                "&unregistered",
                Request::Change(Task::SocialHandler(Some(HandlerStatus::Unregistered))),
            ),
            (
                "social-server-remove",
                "&https%3A%2F%2Fcc.example",
                Request::Change(Task::SocialTrust(Some(TrustChange::RemoveServer(
                    "https://cc.example".into(),
                )))),
            ),
            (
                "social-folder-remove",
                "&https%3A%2F%2Fcc.example&D%3A%5CGr%C3%B6%C3%9Fe",
                Request::Change(Task::SocialTrust(Some(TrustChange::RemoveFolder(
                    FolderText {
                        server: "https://cc.example".into(),
                        folder: r"D:\Größe".into(),
                    },
                )))),
            ),
            (
                "social-trust-clear",
                "",
                Request::Change(Task::SocialTrust(Some(TrustChange::Clear))),
            ),
            ("window-minimize", "", Request::Window(WindowAction::Minimize)),
            ("window-maximize-toggle", "", Request::Window(WindowAction::ToggleMaximize)),
            ("window-close", "", Request::Window(WindowAction::Close)),
            ("window-drag", "", Request::Window(WindowAction::Drag)),
            ("window-resize-n", "", Request::Window(WindowAction::ResizeNorth)),
        ] {
            assert_eq!(request(&entry, action, rest), Some(Ok(expected)), "{action}");
        }
    }

    #[test]
    fn malformed_requests_are_refused() {
        let entry = SettingsEntry::new();
        for (action, rest) in [
            ("", ""),
            ("settings", ""),
            ("Reset", ""),
            ("reset/", ""),
            ("//reset", ""),
            ("reset", "&"),
            ("reset", "&x"),
            ("reset", "#x"),
            ("refresh", "&x"),
            ("handler-register", ""),
            ("handler-register", "&"),
            ("handler-register", "&other"),
            ("handler-register", "&OtherHandler"),
            ("handler-register", "&otherHandler&x"),
            ("handler-unregister", "&companionCurrent"),
            ("mapping-add", ""),
            ("mapping-add", "&D%3A%5Ca"),
            ("mapping-add", "&D%3A%5Ca&%2Fa&x"),
            ("mapping-add", "&D%3A%5Ca&%2"),
            ("mapping-add", "&D%3A%5Ca&%zz"),
            ("mapping-add", "&D%3A%5Ca&%FF"),
            ("mapping-add", "&D%3A%5Ca&%2Fa#x"),
            ("mapping-update", "&a&b"),
            ("mapping-remove", ""),
            ("mapping-remove", "&a&b"),
            ("mappings-clear", "&x"),
            ("social-handler-register", ""),
            ("social-handler-register", "&other"),
            ("social-server-remove", ""),
            ("social-server-remove", "&a&b"),
            ("social-folder-remove", "&a"),
            ("social-folder-remove", "&a&%FF"),
            ("social-trust-clear", "&x"),
            ("login-accept", ""),
            ("login-accept", "&"),
            ("login-accept", "&none"),
            ("login-accept", "&Save"),
            ("login-accept", "&save&x"),
            ("login-accept", "&save#x"),
            ("login-accept", "&%73ave%"),
            ("login-dismiss", ""),
            ("login-dismiss", "&none"),
            ("login-dismiss", "&update&update"),
            ("login-forget", "&"),
            ("login-forget", "&https%3A%2F%2Fcc.example"),
            // The page can neither send a login nor ask for one.
            ("login-accept", "&someone&password"),
            ("login-save", "&someone&password"),
            ("login-show", ""),
            // The page can withdraw trust but never grant it.
            ("social-server-add", "&https%3A%2F%2Fcc.example"),
            ("social-folder-add", "&https%3A%2F%2Fcc.example&D%3A%5Ca"),
            // There are only five things to do with the window, and none takes a parameter.
            ("window", ""),
            ("window-", ""),
            ("window-maximize", ""),
            ("window-restore", ""),
            ("window-fullscreen", ""),
            ("window-destroy", ""),
            ("window-resize", "&North"),
            ("window-resize-s", ""),
            ("window-resize-N", ""),
            ("Window-close", ""),
            ("window-close/", ""),
            ("//window-close", ""),
            ("window-close,window-drag", ""),
        ] {
            assert_eq!(request(&entry, action, rest), Some(Err(Malformed)), "{action} {rest}");
        }
        for action in WINDOW_ACTIONS {
            for rest in ["&", "&&", "&x", "&main", "&social-1", "&10&20", "#", "#x", "&#x"] {
                assert_eq!(request(&entry, action, rest), Some(Err(Malformed)), "{action} {rest}");
            }
        }
        let long = |length| format!("&D%3A%5C{}", "a".repeat(length));
        assert!(request(&entry, "mapping-remove", &long(MAX_LENGTH - 100)).unwrap().is_ok());
        assert_eq!(
            request(&entry, "mapping-remove", &long(MAX_LENGTH)),
            Some(Err(Malformed))
        );
    }

    const WINDOW_ACTIONS: [&str; 5] = [
        "window-minimize",
        "window-maximize-toggle",
        "window-close",
        "window-drag",
        "window-resize-n",
    ];

    #[test]
    fn only_the_configured_origin_can_request_anything() {
        let entry = SettingsEntry::new();
        let configured = origin("http://cc.example:3000");
        let others = ["reset", "refresh", "mappings-clear", "login-accept", "login-dismiss", "login-forget"];
        for action in others.into_iter().chain(WINDOW_ACTIONS) {
            let target = url(&format!("creatorcrate-companion:{action}?{}", entry.key));
            let from_window = |label, origin, page: Option<&str>, redirected| {
                entry.request(label, origin, page.map(url).as_ref(), &target, redirected)
            };
            let from = |origin, page, redirected| from_window(MAIN, origin, page, redirected);
            for label in ["setup", "social-0123456789abcdef0123456789abcdef", "Main", "main-1", ""] {
                let found = from_window(label, Some(&configured), Some(PAGE), false);
                assert!(found.is_none(), "{label}: {action}");
            }
            assert!(from(Some(&configured), Some(PAGE), false).is_some());

            // A redirect, an unknown page, and setup or a reset that isn't complete.
            assert!(from(Some(&configured), Some(PAGE), true).is_none());
            assert!(from(Some(&configured), None, false).is_none());
            assert!(from(None, Some(PAGE), false).is_none());

            for other in [
                "https://cc.example:3000/",
                "http://cc.example/",
                "http://cc.example:3001/",
                "http://sub.cc.example:3000/",
                "http://evil.example/",
                "about:blank",
            ] {
                assert!(from(Some(&configured), Some(other), false).is_none(), "from {other}");
            }
        }
    }

    /// Subframes don't know the key, so whatever they request has a wrong one.
    #[test]
    fn a_wrong_key_requests_nothing() {
        let entry = SettingsEntry::new();
        let configured = origin("https://cc.example");
        let page = url("https://cc.example/");
        let (key, channel) = (&entry.key, &entry.channel);
        let other_run = SettingsEntry::new().key;
        for target in [
            "https://cc.example/".into(),
            "creatorcrate-companion:reset".into(),
            "creatorcrate-companion:reset?".into(),
            "creatorcrate-companion:reset?0123456789abcdef0123456789abcdef".into(),
            format!("creatorcrate-companion:reset?{channel}"),
            format!("creatorcrate-companion:mapping-remove?{other_run}&D%3A%5Ca"),
            format!("creatorcrate-companion:reset?{key}x"),
            format!("creatorcrate-companion:reset?x&{key}"),
            format!("creatorcrate-companion:reset?{}", key.to_uppercase() + "A"),
            format!("creatorcrate-companion:{key}"),
            format!("creatorcrate-open:reset?{key}"),
            format!("https://cc.example/reset?{key}"),
        ]
        .into_iter()
        .chain(WINDOW_ACTIONS.into_iter().flat_map(|action| {
            [
                format!("creatorcrate-companion:{action}"),
                format!("creatorcrate-companion:{action}?"),
                format!("creatorcrate-companion:{action}?{channel}"),
                format!("creatorcrate-companion:{action}?{other_run}"),
                format!("creatorcrate-companion:{action}?{}", &key[1..]),
                format!("creatorcrate-companion:{action}?x&{key}"),
                format!("creatorcrate-companion:{action}#?{key}"),
                format!("creatorcrate-open:{action}?{key}"),
                format!("https://cc.example/{action}?{key}"),
            ]
        })) {
            let found = entry.request(MAIN, Some(&configured), Some(&page), &url(&target), false);
            assert_eq!(found, None, "{target}");
        }
    }

    /// Even an address with a wrong key stays inside Companion and never reaches a server.
    #[test]
    fn the_address_is_no_page_and_no_protocol_link() {
        let configured = origin("https://cc.example");
        let page = url("https://cc.example/");
        for action in WINDOW_ACTIONS.into_iter().chain(["reset"]) {
            let address = format!("creatorcrate-companion:{action}?{}", SettingsEntry::new().key);
            let target = url(&address);
            assert!(!guard::main_may_navigate(&target));
            assert!(!guard::leaves_creatorcrate(Some(&configured), Some(&page), &target, false));
            assert!(!guard::is_safe_for_browser(&target));
            assert!(crate::activation::Activation::parse(&address).is_err());
        }
    }

    #[test]
    fn every_run_uses_other_keys() {
        let keys: std::collections::HashSet<_> = (0..100)
            .map(|_| SettingsEntry::new())
            .flat_map(|entry| [entry.key, entry.channel])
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
            "<style",
            "adoptedStyleSheets",
            "insertRule",
            "innerHTML",
            "eval(",
            "light-dark(",
            "/settings/open-locally",
            "/settings/social-prep",
        ] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden}");
        }
        for local in [
            include_str!("../../ui/index.html"),
            include_str!("../../ui/setup.js"),
            include_str!("../../ui/style.css"),
        ] {
            assert!(!local.contains("<style"));
            // A comment says why it isn't used.
            assert_eq!(
                local.matches("light-dark(").count(),
                local.matches("lacks light-dark().").count()
            );
        }
    }

    /// Lines of the script that contain `part`, without comments.
    fn uses(part: &str) -> Vec<&'static str> {
        SCRIPT
            .lines()
            .map(str::trim)
            .filter(|line| line.contains(part) && !line.starts_with("//"))
            .collect()
    }

    /// The page could read the key from an element or a request, but not from the script.
    #[test]
    fn the_script_uses_the_key_only_to_navigate() {
        assert_eq!(
            uses("secret"),
            [
                "({ origin, version, channel, secret, offersMappings, passwordStorage, nativeDrag, dialogMargins }, detach) => {",
                "let destination = `creatorcrate-companion:${action}?${secret}`;",
            ]
        );
        assert_eq!(
            uses("destination"),
            [
                "let destination = `creatorcrate-companion:${action}?${secret}`;",
                "destination += `&${encode(parameters[index])}`;",
                "view.location.assign(destination);",
            ]
        );
        // The browser reports that navigation to the page unless it is stopped.
        for part in [
            "if (requesting) apply(stopImmediatePropagation, event, []);",
            "if (navigation) apply(addEventListener, navigation, ['navigate', hideRequest, true]);",
            "apply(addEventListener, view, ['beforeunload', hideRequest, true]);",
            "hideRequestsIn(window);",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
        assert_eq!(
            uses("requestFrom"),
            [
                "function requestFrom(view, action, parameters) {",
                "requestFrom(window, action, parameters);",
                "detach({ channel, nativeDrag, margins: dialogMargins, requestFrom, hideRequestsIn, isComplete });",
            ]
        );
    }

    /// Otherwise the page could replace a function, receive a callback and call it itself.
    #[test]
    fn callbacks_that_lead_to_requests_go_only_to_functions_the_page_cannot_replace() {
        let position = |part: &str| SCRIPT.find(part).unwrap_or_else(|| panic!("{part}"));
        let first_function = position("function requestFrom(");
        for captured in [
            "const { apply } = Reflect;",
            "const { stopImmediatePropagation } = Event.prototype;",
            "const { addEventListener } = EventTarget.prototype;",
            "const defer = window.setTimeout;",
            "const encodeText = window.encodeURIComponent;",
            "const hasOwn = Object.hasOwn;",
            "const isArray = Array.isArray;",
            "const readTarget = getter(Event, 'target');",
            "const readLabels = getter(HTMLButtonElement, 'labels');",
            "const readValue = getter(HTMLInputElement, 'value');",
            "const readKey = getter(KeyboardEvent, 'key');",
            "const readState = getter(Document, 'readyState');",
            "const readButton = getter(MouseEvent, 'button');",
            "const readButtons = getter(MouseEvent, 'buttons');",
            "const readX = getter(MouseEvent, 'clientX');",
            "const readY = getter(MouseEvent, 'clientY');",
            "const { closest } = Element.prototype;",
        ] {
            assert!(position(captured) < first_function, "{captured}");
        }
        // Before any listener of the page, which could remove a label again.
        position("  window.addEventListener('click', (event) => {\n    clicked = apply(readTarget, event, []);");
        assert_eq!(uses("clicked = ").len(), 3);

        // Every function that leads to a request, with every line that mentions it. A new
        // line here has to keep the function out of the page's reach.
        for (function, expected) in [
            (
                "onUserClick",
                &[
                    "function onUserClick(button, action) {",
                    "onUserClick(minimize.button, () => changeWindow('window-minimize'));",
                    "onUserClick(maximize.button, () => changeWindow('window-maximize-toggle'));",
                    "onUserClick(closeWindow.button, () => request('window-close'));",
                    "onUserClick(refresh, refreshHandler);",
                    "onUserClick(register, () => {",
                    "onUserClick(save, saveMapping);",
                    "onUserClick(clear, () => {",
                    "onUserClick(remove, () => removeMapping(entry));",
                    "onUserClick(manage, onManage);",
                    "onUserClick(clear, () => {",
                    "onUserClick(remove, () => removeServer(server));",
                    "onUserClick(remove, () => removeFolder(server, folder));",
                    "onUserClick(confirm, () => {",
                    "onUserClick(accept, () => startAccept(kind));",
                    "onUserClick(dismiss, () => startDismiss(kind));",
                    "onUserClick(forget, () => {",
                ][..],
            ),
            (
                "request(",
                &[
                    "function request(action, ...parameters) {",
                    "if (action) request(action);",
                    "onUserClick(closeWindow.button, () => request('window-close'));",
                    "if (isComplete()) request('window-resize-n');",
                    "if (!nativeDrag && isComplete()) request('window-drag');",
                    "request('refresh');",
                    "request(action, seen);",
                    "if (replaced === null) request('mapping-add', root, mount);",
                    "else request('mapping-update', replaced, root, mount);",
                    "request('mapping-remove', entry.windowsRoot);",
                    "request('mappings-clear');",
                    "request('social-server-remove', server);",
                    "request('social-folder-remove', server, folder);",
                    "request('social-trust-clear');",
                    "if (document.readyState === 'complete') request('refresh');",
                    "if (view) request('refresh');",
                    "if (document.readyState === 'complete') request('refresh');",
                    "request('reset');",
                    "request('login-accept', seen);",
                    "request('login-dismiss', seen);",
                    "request('login-forget');",
                ],
            ),
            (
                "startAccept",
                &["onUserClick(accept, () => startAccept(kind));", "function startAccept(seen) {"],
            ),
            (
                "startDismiss",
                &["onUserClick(dismiss, () => startDismiss(kind));", "function startDismiss(seen) {"],
            ),
            (
                "startForget",
                // `createConfirmation` calls it only from `onUserClick(confirm, …)`.
                &["onConfirm: startForget,", "function startForget() {"],
            ),
            ("onConfirm()", &["onConfirm();"]),
            (
                "changeWindow",
                &[
                    "function changeWindow(action) {",
                    "onUserClick(minimize.button, () => changeWindow('window-minimize'));",
                    "onUserClick(maximize.button, () => changeWindow('window-maximize-toggle'));",
                    "if (!apply(closest, apply(readTarget, event, []), [MENU])) changeWindow('window-maximize-toggle');",
                ],
            ),
            (
                "changeWaiting",
                &[
                    "if (waiting) apply(defer, window, [changeWaiting, 0]);",
                    "function changeWaiting() {",
                    "if (parsed || isComplete()) changeWaiting();",
                ],
            ),
        ] {
            assert_eq!(uses(function), expected, "{function}");
        }
        // `action` above is one of these two.
        assert_eq!(
            uses("action: '"),
            ["action: 'handler-register',", "action: 'social-handler-register',"]
        );
        assert!(SCRIPT.contains(
            "if (event.isTrusted && clicked === button) action();"
        ));
        assert!(SCRIPT.contains(
            "if (event.isTrusted && apply(readKey, event, []) === 'Enter') saveMapping();"
        ));
        // Nothing here could be started by a script through a form.
        for forbidden in ["'submit'", "'form'", "requestSubmit", ".click()", "onclick"] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden}");
        }
    }

    /// The title bar reacts to the user only, and its listeners come before those of the page.
    #[test]
    fn only_the_user_can_move_or_change_the_window() {
        let title_bar = SCRIPT.split_once("// ---- Title bar").unwrap().1;
        let title_bar = title_bar.split_once("// ---- Navigation entry").unwrap().0;
        for (kind, check) in [
            ("mousedown", "if (!event.isTrusted || apply(readButton, event, []) !== 0) return;"),
            ("mousemove", "if (!pressedAt || !event.isTrusted) return;"),
            ("dblclick", "if (nativeDrag || !event.isTrusted || apply(readButton, event, []) !== 0 || !barOf(event)) return;"),
        ] {
            let (_, listener) = title_bar
                .split_once(&format!("apply(addEventListener, window, ['{kind}', (event) => {{\n"))
                .unwrap_or_else(|| panic!("{kind}"));
            let listener = listener.split_once("\n  }, true]);").unwrap().0;
            let first = listener.find("request(").or(listener.find("changeWindow(")).unwrap();
            assert!(listener.find(check).unwrap() < first, "{kind}");
        }
        // A drag starts only while the button is down, after more than four pixels.
        for part in [
            "if (!(apply(readButtons, event, []) & 1)) {",
            "if (x * x + y * y <= DRAG_DISTANCE * DRAG_DISTANCE) return;",
            "const DRAG_DISTANCE = 4;",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
    }

    /// WebView2 gives up the rest of a page as soon as anything else is requested, even though
    /// Companion cancels that.
    #[test]
    fn requests_for_the_window_never_cut_off_a_page_that_is_still_arriving() {
        for part in [
            "const isComplete = () => apply(readState, document, []) === 'complete';",
            "let parsed = apply(readState, document, []) !== 'loading';",
            // Before any listener of the page, which could keep the event to itself.
            "apply(addEventListener, window, ['DOMContentLoaded', (event) => {\n    if (!event.isTrusted) return;\n    parsed = true;\n    if (waiting) apply(defer, window, [changeWaiting, 0]);\n  }, true]);",
            "apply(addEventListener, window, ['DOMContentLoaded', (event) => {\n      if (event.isTrusted) start();\n    }, true]);",
            // Without a request, the system moves the window meanwhile.
            "const byItself = !nativeDrag && !isComplete() && !document.querySelector('dialog:modal');",
        ] {
            assert_eq!(SCRIPT.matches(part).count(), 1, "{part}");
        }
        assert_eq!(uses("parsed = ").len(), 2);
        assert_eq!(uses("'DOMContentLoaded'").len(), 2);
        // Closing doesn't have to wait, and everything else does.
        assert_eq!(
            uses("request('window-"),
            [
                "onUserClick(closeWindow.button, () => request('window-close'));",
                "if (isComplete()) request('window-resize-n');",
                "if (!nativeDrag && isComplete()) request('window-drag');",
            ]
        );
    }

    /// Error pages of proxies and of Express forbid the attribute, but never this.
    #[test]
    fn the_title_bar_works_under_every_policy() {
        let title_bar = SCRIPT.split_once("// ---- Title bar").unwrap().1;
        let title_bar = title_bar.split_once("// ---- Navigation entry").unwrap().0;
        for forbidden in ["style:", "'style'", "cssText", "class:"] {
            assert!(!title_bar.contains(forbidden), "{forbidden}");
        }
        assert!(title_bar.contains("element.style.setProperty(name, value);"));
    }

    /// Next to a scroll bar of the window, the buttons wouldn't be in its corner.
    #[test]
    fn the_window_never_scrolls_and_the_page_below_the_bar_does() {
        for part in [
            "changeStyles(document.documentElement, { height: '100%', overflow: 'hidden', 'scrollbar-gutter': 'auto' });",
            "changeStyles(document.body, { height: '100%', overflow: 'hidden' });",
            "'overflow-y': 'auto',",
            "height: `calc(100vh - ${barHeight()}px)`,",
            // CreatorCrate's scripts keep the position of the window.
            "Object.defineProperty(window, name, { configurable: true, enumerable: true, get: () => scroller()?.[property] ?? 0 });",
            "window[name] = (...parameters) => scroller()?.[name](...parameters);",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
    }

    /// Like the one of CreatorCrate's dialogs. On Linux, `platform/linux.rs` finds it by the mark.
    #[test]
    fn everything_that_companion_makes_scroll_has_the_scroll_bar_of_a_dialog() {
        for part in [
            "const SCROLLER = 'data-companion-scroller';",
            "'scrollbar-width': 'thin',",
            "'scrollbar-color': forcedColors.matches ? 'auto' : 'var(--border-strong, #3a4353) transparent',",
            "element.setAttribute(SCROLLER, '');",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
        assert_eq!(uses("SCROLLER").len(), 3);
        assert!(!SCRIPT.contains("#9f9f9f") && !SCRIPT.contains("#2c2c2c"));
        assert_eq!(uses("'scrollbar-").len(), 3, "the third is `scrollbar-gutter`");
        assert_eq!(
            uses("markScroller("),
            [
                "function markScroller(element) {",
                // The body of a foreign page, new and again.
                "markScroller(body);",
                "if (changedStyles.has(document.body)) markScroller(document.body);",
                // `.app-main`.
                "markScroller(found);",
                "if (list) markScroller(list);",
            ]
        );
        assert_eq!(uses("const list = document.querySelector('.mobile-nav-primary');").len(), 1);
        // Not in the windows of detached dialogs, before anything else.
        let (_, mark) = SCRIPT.split_once("  function markScroller(element) {\n").unwrap();
        assert!(mark.find("if (window.opener) return;").unwrap() < mark.find("changeStyles(").unwrap());
    }

    /// For print, and when the page turns into another kind.
    #[test]
    fn the_mark_goes_away_with_the_scroll_bar() {
        let (_, restore) = SCRIPT.split_once("  function restoreStyles(element) {\n").unwrap();
        let restore = restore.split_once("\n  }\n").unwrap().0;
        assert!(restore.trim_end().ends_with("element.removeAttribute(SCROLLER);"));
        assert_eq!(uses("for (const element of [...changedStyles.keys()]) restoreStyles(element);").len(), 2);
    }

    /// Without loading the page again.
    #[test]
    fn the_scroll_bar_follows_the_contrast_theme() {
        assert_eq!(
            uses("(forced-colors: active)"),
            ["const forcedColors = window.matchMedia('(forced-colors: active)');"]
        );
        assert_eq!(
            uses("for (const query of [lightColors, forcedColors, narrow]) query.addEventListener('change', placeBar);").len(),
            1
        );
        let (_, place) = SCRIPT.split_once("  function placeBar() {\n").unwrap();
        assert!(place.split_once("\n  }\n").unwrap().0.contains("if (kind) lockPage();"));
        // The rest of the marked elements.
        assert!(place.split_once("\n  }\n").unwrap().0.contains("fitAppBars();"));
    }

    /// The header of a page only says which page that is.
    #[test]
    fn the_name_of_companion_is_only_in_the_menus_and_on_foreign_pages() {
        assert_eq!(
            uses("NAME"),
            [
                "const NAME = 'CreatorCrate Companion';",
                "if (kind === 'foreign') element.append(NAME);",
                "if (!brand || !['CreatorCrate', NAME].includes(brand.textContent.trim())) continue;",
                "if (brand.textContent !== NAME) brand.textContent = NAME;",
            ]
        );
        for menu in ["['.app-sidebar-brand', ", "['.mobile-nav-brand', "] {
            assert_eq!(uses(menu).len(), 1, "{menu}");
        }
    }

    /// Companion may send messages that the script has no use for.
    #[test]
    fn the_script_ignores_messages_that_it_does_not_know() {
        assert_eq!(uses("switch (detail.type) {").len(), 1);
        assert_eq!(uses("default: return undefined;").len(), 1);
        // The page can forge this one, too, but only change which icon is shown.
        assert_eq!(
            uses("'windowState'"),
            ["case 'windowState': return showMaximized(detail.maximized === true);"]
        );
        assert_eq!(uses("maximized = ").len(), 2);
    }

    /// The page can forge messages with objects that turn into another text on every use.
    #[test]
    fn only_plain_texts_from_messages_can_lead_to_requests() {
        assert_eq!(
            uses("isStatus("),
            [
                "if (!isStatus(seen) || !handlers[seen][3]) return;",
                "status = isStatus(received) ? received : null;",
            ]
        );
        for (field, expected) in [
            ("view.status", &["const received = view.status;"][..]),
            ("view.program", &["const registered = asText(view.program);"]),
            (
                "view.entries",
                &["const received = copyEntries(view.entries, 'windowsRoot', 'linuxMount');"],
            ),
            ("view.servers", &["const knownServers = copyServers(view.servers);"]),
            (
                "view.folders",
                &["const knownFolders = copyEntries(view.folders, 'server', 'folder');"],
            ),
            ("view.problem", &["const unusableText = asText(view.problem);"; 2]),
        ] {
            assert_eq!(uses(field), expected, "{field}");
        }
        for part in [
            "const isStatus = (value) => typeof value === 'string' && hasOwn(handlers, value);",
            "const asText = (value) => (typeof value === 'string' ? value : '');",
            "const one = entry?.[first];",
            "const other = entry?.[second];",
            "if (typeof one === 'string' && typeof other === 'string') {",
            "const server = asText(received[index]);",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
        assert_eq!(uses("if (!isArray(received)) return copies;").len(), 2);
        // These would hand what was checked to functions of the page.
        for forbidden in ["JSON.", "entries.map(", "] = HANDLERS"] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden}");
        }
    }

    /// Everything that a message says about the saved login goes through one copy. Another
    /// offer than those two never leads to a question, and what isn't a plain text or `true`
    /// counts as missing.
    #[test]
    fn messages_about_the_saved_login_are_copied_before_use() {
        for part in [
            "eligible: received.httpsEligible === true,",
            "saved: received.hasSavedLogin === true,",
            "paused: received.autoLoginPaused === true,",
            "const offer = received.pendingOffer;",
            "offer: typeof offer === 'string' && hasOwn(OFFERS, offer) ? offer : '',",
            "const vault = received.vaultStatus;",
            "error: asText(received.lastError),",
            "action: asText(received.action),",
            "ok: received.ok === true,",
            "text: asText(received.text),",
            "login = copyLogin(detail);",
            "const result = copyResult(detail.result);",
            // Never on the login page, during a reset or without https.
            "if (!login?.eligible || window.location.pathname === '/login' || view?.resetting) {",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
        for field in ["httpsEligible", "hasSavedLogin", "pendingOffer", "autoLoginPaused", "vaultStatus", "lastError"] {
            assert_eq!(uses(field).len(), 1, "{field}");
        }
        // Only at the start, and then the script may not touch it again.
        assert_eq!(uses("login = ").len(), 2);
        assert!(SCRIPT.contains("const OFFERS = {\n    __proto__: null,"));
        // The script has no business with the login form.
        for forbidden in ["'password'", "#password", "#username", "'username'", ".username", ".password"] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn every_reset_text_mentions_the_saved_login() {
        assert_eq!(uses("any login saved in ${passwordStorage}").len(), 1);
        // The dialog and the text next to the button.
        assert_eq!(uses("${cleared}").len(), 2);
        let page = include_str!("../../ui/index.html").to_lowercase();
        assert_eq!(page.matches("any saved login in this computer’s password storage").count(), 2);
        let entry = SettingsEntry::new();
        let script = entry.script(&origin("https://cc.example"), false);
        assert!(script.contains(&format!(r#""passwordStorage":"{PASSWORD_STORAGE}""#)));
    }

    /// Rows that stay the same keep their element, and with it the keyboard focus. The texts
    /// of a row never change, so its button always removes what the row shows.
    #[test]
    fn a_refresh_of_the_permissions_keeps_the_rows_that_are_still_there() {
        for part in [
            "const showServers = createRows(serverList, (server) => {",
            "const showFolders = createRows(folderList, (server, folder) => {",
            "let rows = { __proto__: null, length: 0 };",
            "const next = { __proto__: null, length: 0 };",
            "if (rows[other].server === server && rows[other].folder === folder) row = rows[other];",
            "if (list.children[index] !== element) list.insertBefore(element, list.children[index] ?? null);",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
        for list in ["serverList", "folderList"] {
            assert!(!SCRIPT.contains(&format!("{list}.replaceChildren")), "{list}");
        }
    }

    /// The permissions are a page inside CreatorCrate's page, like the settings themselves.
    #[test]
    fn the_permissions_have_a_page_of_their_own_below_the_settings() {
        for part in [
            "const HASH = '#companion-settings';",
            "const PERMISSIONS_HASH = `${HASH}/social-permissions`;",
            "window.history.pushState({ [KEY]: true }, '', PERMISSIONS_HASH);",
            "const back = createButton('Back to Companion Settings');",
            "else manage.focus();",
        ] {
            assert_eq!(uses(part).len(), 1, "{part}");
        }
        // Never another window or document.
        for forbidden in ["window.open(", "_blank", "<iframe", "'iframe'", "createHTMLDocument"] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn the_script_is_strict_and_receives_the_configured_origin() {
        let entry = SettingsEntry::new();
        for (configured, expected) in [
            ("https://CC.example:443/", "https://cc.example"),
            ("http://[::1]:3000", "http://[::1]:3000"),
            ("https://bücher.example", "https://xn--bcher-kva.example"),
        ] {
            let script = entry.script(&origin(configured), true);
            assert!(script.starts_with("(() => { 'use strict'; ("));
            assert!(script.contains(&format!(r#""origin":"{expected}""#)));
            assert!(script.contains(r#""version":"0.10.0""#));
            assert!(script.contains(&format!(r#""secret":"{}""#, entry.key)));
            assert!(script.contains(r#""offersMappings":true"#));
            assert!(script.contains(&format!(r#""nativeDrag":{}"#, cfg!(target_os = "linux"))));
        }
        let without = entry.script(&origin("https://cc.example"), false);
        assert!(without.contains(r#""offersMappings":false"#));
    }

    #[test]
    fn the_script_shows_three_dialogs_in_windows_of_their_own() {
        let script = SettingsEntry::new().script(&origin("https://cc.example"), false);
        assert!(script.contains(DETACHED_SCRIPT) && script.ends_with(")); })();"));
        for id in detached::tests::ids() {
            assert!(DETACHED_SCRIPT.contains(&format!("\n    '{id}',\n")), "{id}");
        }
        assert_eq!(DETACHED_SCRIPT.matches("-dialog',\n").count(), 3);
        // The policy of the page holds in there, too.
        for forbidden in ["__TAURI", "ipc", "<style", "adoptedStyleSheets", "insertRule", "cssText", "'style'", "innerHTML", "eval(", "light-dark("] {
            assert!(!DETACHED_SCRIPT.contains(forbidden), "{forbidden}");
        }
        let margins = if cfg!(windows) { "[16.0,24.0,32.0]" } else { "[0.0,0.0,0.0]" };
        assert!(script.contains(&format!(r#""dialogMargins":{margins}"#)));
    }

    /// Lines of the script for dialogs that contain `part`.
    fn detached_uses(part: &str) -> Vec<&'static str> {
        DETACHED_SCRIPT.lines().map(str::trim).filter(|line| line.contains(part)).collect()
    }

    /// Every request is a navigation, which ends one of the same window that is still on its way. So
    /// closing a dialog must not make one in `main`.
    #[test]
    fn only_the_request_for_a_window_navigates_main() {
        assert_eq!(
            detached_uses("ask("),
            [
                "ask('dialog-arm', [session.nonce, dialog.id]);",
                "if (!isLeaving()) ask('dialog-cancel', [session.nonce]);",
                "else if (!isLeaving()) ask('dialog-cancel', [session.nonce]);",
            ]
        );
        // It isn't asked for either while the page is about to go.
        assert!(DETACHED_SCRIPT.contains("if (used && isComplete() && !isLeaving() && DIALOGS.includes(id)"));
        assert!(DETACHED_SCRIPT.contains("if (!gone) tell(session, 'dialog-close', [session.nonce]);"));
        assert_eq!(detached_uses("requestFrom(").len(), 2);
        // The user's own link.
        assert_eq!(detached_uses("location.assign("), ["window.location.assign(href);"]);
    }

    #[test]
    fn a_dialog_without_a_window_opens_in_the_page() {
        assert_eq!(detached_uses("begin(").len(), 2);
        for part in [
            "waitAtMost(PATIENCE.answer, () => session.armed);",
            "waitAtMost(PATIENCE.window, () => session.view);",
            "if (current === session && !isDone()) stayInPage(session);",
            "if (!session.opened) stayInPage(session);",
            "if (detail.opened !== true) stayInPage(session);",
            "if (current === session) stayInPage(session);",
            // Not even an error on the way leaves it in a window that nobody sees.
            "enterWindow(session);",
        ] {
            assert_eq!(detached_uses(part).len(), 1, "{part}");
        }
        assert!(DETACHED_SCRIPT.contains(
            "      finish(session, false);\n      dialog.removeAttribute('open');\n      openModal(dialog);"
        ));
        let fallback = DETACHED_SCRIPT.split_once("  function stayInPage(session) {").unwrap().1;
        let fallback = fallback.split_once("\n  }\n").unwrap().0;
        let at = |part: &str| fallback.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at("giveUp(session);") < at("dialog.removeAttribute('open');"));
        assert!(at("dialog.removeAttribute('open');") < at("openModal(dialog);"));
    }

    #[test]
    fn a_window_can_be_resized_from_every_side_by_the_user_only() {
        for (name, _) in chrome::actions::tests::DIRECTIONS {
            assert_eq!(DETACHED_SCRIPT.matches(&format!("\n    {name}: ['")).count(), 1, "{name}");
        }
        assert_eq!(
            detached_uses("'dialog-resize'"),
            ["if (event.isTrusted && event.button === 0) tell(session, 'dialog-resize', [session.nonce, direction]);"]
        );
        for part in ["const RADIUS = 12;", "const OUTSIDE = 5;", "const STRIP = OUTSIDE + 1;", "const CORNER = OUTSIDE + RADIUS;"] {
            assert_eq!(detached_uses(part).len(), 1, "{part}");
        }
        // Those of Companion's own dialogs.
        let css = include_str!("../../ui/chrome.css");
        for part in ["clip-path: path('M0 0H17V6A11 11 0 0 0 6 17H0Z');", "  width: 17px;", "  height: 6px;", "- 5px);"] {
            assert!(css.contains(part), "{part}");
        }
    }

    #[test]
    fn main_and_the_windows_of_dialogs_can_ask_for_different_things() {
        const DIALOG: &str = "dialog-0123456789abcdef0123456789abcdef";
        let entry = SettingsEntry::new();
        let nonce = "0123456789abcdef0123456789abcdef";
        let rest = format!("&{nonce}&unified-viewer-dialog");
        assert!(matches!(
            request(&entry, "dialog-arm", &rest),
            Some(Ok(Request::Detached(detached::Request::Arm { .. })))
        ));
        assert_eq!(request(&entry, "dialog-arm", &format!("&{nonce}&app-confirmation-dialog")), Some(Err(Malformed)));
        let target = |action: &str, key: &str, rest: &str| url(&format!("creatorcrate-companion:{action}?{key}{rest}"));
        let (configured, page) = (origin("http://cc.example:3000"), url(PAGE));
        let ask = |label: &str, document: &Url, target: &Url, redirected| {
            entry.request(label, Some(&configured), Some(document), target, redirected)
        };
        let arm = target("dialog-arm", &entry.key, &rest);
        assert!(ask(MAIN, &page, &arm, false).is_some());
        for refused in [
            ask(DIALOG, &page, &arm, false),
            ask(MAIN, &url("http://evil.example/"), &arm, false),
            ask(MAIN, &page, &target("dialog-arm", &entry.channel, &rest), false),
            ask(MAIN, &page, &arm, true),
        ] {
            assert_eq!(refused, None);
        }

        let resize = target("dialog-resize", &entry.key, &format!("&{nonce}&NorthWest"));
        assert!(matches!(
            entry.dialog_request(DIALOG, &resize),
            Some(Ok((_, detached::WindowRequest::Resize(chrome::actions::ResizeDirection::NorthWest))))
        ));
        // Only for the window itself, and only with the key.
        assert_eq!(ask(MAIN, &page, &resize, false), Some(Err(Malformed)));
        for label in [MAIN, guard::SETUP, "social-0123456789abcdef0123456789abcdef"] {
            assert_eq!(entry.dialog_request(label, &resize), None, "{label}");
        }
        for key in [entry.channel.as_str(), "", "0123456789abcdef0123456789abcdef"] {
            let forged = target("dialog-resize", key, &format!("&{nonce}&NorthWest"));
            assert_eq!(entry.dialog_request(DIALOG, &forged), None, "{key}");
        }
        for (action, rest) in [
            ("dialog-arm", rest.as_str()),
            ("dialog-cancel", &format!("&{nonce}")),
            ("reset", ""),
            ("window-close", ""),
            ("login-forget", ""),
            ("dialog-close", ""),
        ] {
            let other = target(action, &entry.key, rest);
            assert_eq!(entry.dialog_request(DIALOG, &other), Some(Err(Malformed)), "{action}");
        }
        for other in ["https://cc.example/", "about:blank", "creatorcrate-open://open?v=2"] {
            assert_eq!(entry.dialog_request(DIALOG, &url(other)), None, "{other}");
        }
    }

    #[test]
    fn the_page_learns_what_becomes_of_its_dialogs() {
        let dialog = "unified-viewer-dialog";
        for (message, expected) in [
            (Message::DialogArmed { dialog }, serde_json::json!({ "type": "dialogArmed", "dialog": dialog })),
            (
                Message::DialogOpened { dialog, opened: true },
                serde_json::json!({ "type": "dialogOpened", "dialog": dialog, "opened": true }),
            ),
            (Message::DialogStyled { dialog }, serde_json::json!({ "type": "dialogStyled", "dialog": dialog })),
            (
                Message::DialogCloseRequested { dialog },
                serde_json::json!({ "type": "dialogCloseRequested", "dialog": dialog }),
            ),
            (
                Message::DialogMaximized { dialog, maximized: true },
                serde_json::json!({ "type": "dialogMaximized", "dialog": dialog, "maximized": true }),
            ),
        ] {
            let name = expected["type"].as_str().unwrap();
            assert!(DETACHED_SCRIPT.contains(&format!("detail.type === '{name}'")), "{name}");
            let told = SettingsEntry::new();
            let script = told.dialog_message_script(&message);
            assert!(script.contains(&told.channel) && !script.contains(&told.key));
            assert_eq!(serde_json::to_value(message).unwrap(), expected);
        }
        // `main` hears nothing while it navigates, but the user may close the window then.
        for part in ["listen(window, channel, heed);", "listen(view, channel, heed);"] {
            assert_eq!(detached_uses(part).len(), 1, "{part}");
        }
    }

    #[test]
    fn messages_reach_only_the_configured_origin_and_never_carry_the_key() {
        let entry = SettingsEntry::new();
        let configured = origin("https://CC.example/");
        let detail = |message: Message| {
            let script = entry.message_script(&configured, &message);
            assert!(script.starts_with(
                r#"if (window === window.top && location.origin === "https://cc.example") "#
            ));
            assert!(script.contains(&entry.channel));
            assert!(!script.contains(&entry.key));
            let (_, detail) = script.split_once("{ detail: ").unwrap();
            detail.strip_suffix(" }));").unwrap().to_owned()
        };
        assert_eq!(detail(Message::Open), r#"{"type":"open"}"#);
        let message = "\"</script>\n";
        assert_eq!(
            detail(Message::ResetFailed { message }),
            r#"{"message":"\"</script>\n","type":"resetFailed"}"#
        );
        for maximized in [true, false] {
            assert_eq!(
                detail(Message::WindowState { maximized }),
                format!(r#"{{"maximized":{maximized},"type":"windowState"}}"#)
            );
        }
        // The whole state, so that a new field has to be considered here.
        let snapshot = SavedLoginSnapshot {
            https_eligible: true,
            has_saved_login: true,
            pending_offer: PendingSaveOffer::Update,
            auto_login_paused: false,
            vault_status: Some(VaultStatus::Locked),
            last_error: Some(VaultError::Locked.message()),
        };
        let failed = SavedLoginError::Vault(VaultError::Locked);
        let action = SavedLoginAction::Accept(PendingSaveOffer::Update);
        for (result, expected) in [
            (None, serde_json::Value::Null),
            (
                Some(ActionResult::new(action, Err(failed))),
                serde_json::json!({ "action": "accept", "ok": false, "text": VaultError::Locked.message() }),
            ),
            (
                Some(ActionResult::new(SavedLoginAction::Forget, Ok(()))),
                serde_json::json!({ "action": "forget", "ok": true, "text": null }),
            ),
        ] {
            let view = SavedLoginView {
                snapshot: snapshot.clone(),
                result,
            };
            let shown: serde_json::Value =
                serde_json::from_str(&detail(Message::SavedLogin(view))).unwrap();
            assert_eq!(
                shown,
                serde_json::json!({
                    "type": "savedLogin",
                    "httpsEligible": true,
                    "hasSavedLogin": true,
                    "pendingOffer": "update",
                    "autoLoginPaused": false,
                    "vaultStatus": "locked",
                    "lastError": VaultError::Locked.message(),
                    "result": expected,
                })
            );
        }

        let notice = Failure::NotFound.notice();
        let failed: serde_json::Value =
            serde_json::from_str(&detail(Message::LinkFailed(notice))).unwrap();
        assert_eq!(
            failed,
            serde_json::json!({
                "type": "linkFailed",
                "code": "not-found",
                "message": notice.message,
            })
        );
    }
}
