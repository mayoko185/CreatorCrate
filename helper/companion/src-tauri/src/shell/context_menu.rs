//! The menus of right clicks in all windows of Companion. `context_menu` decides what is in them, and
//! this does what the user chooses, through the same functions as a click on a link.

use tauri::{AppHandle, Manager, WebviewWindow};

use super::{Phase, Shell, follow_protocol, on_main_thread, open_beside, open_in_browser};
use crate::context_menu::{Action, DEVTOOLS, Plan, Policy, Question, Target, WindowRole};
use crate::diagnostics::note;
use crate::media;
use crate::origin::InstallOrigin;
use crate::platform::{self, MenuOwner};
use crate::social::clipboard;

/// `social-poster.js` answers by cancelling the event. Without it, nothing does.
#[cfg_attr(not(windows), allow(dead_code))]
const IS_BESIDE_FILES: &str =
    "!window.dispatchEvent(new Event('social:menu', { cancelable: true }))";

/// Must run on the main thread, in the same turn that created `window`, before anybody can click in it.
pub fn replace_context_menus(window: &WebviewWindow, role: WindowRole) -> tauri::Result<()> {
    let owner = Owner { app: window.app_handle().clone(), label: window.label().to_owned(), role };
    window.with_webview(move |webview| {
        let label = owner.label.clone();
        if platform::replace_context_menus(&webview, owner).is_err() {
            note(format_args!("{label} has no context menus"));
        }
    })
}

/// The window that the menus belong to.
struct Owner {
    app: AppHandle,
    label: String,
    role: WindowRole,
}

impl Owner {
    fn with_policy<T>(&self, decide: impl FnOnce(&Policy) -> T) -> T {
        let shell = self.app.state::<Shell>();
        let (origin, connected) = {
            let state = shell.state();
            (state.origin.clone(), matches!(state.phase, Phase::Connected))
        };
        let media_origin = self.media_origin();
        decide(&Policy {
            role: self.role,
            origin: origin.as_ref(),
            media_origin: media_origin.as_ref(),
            connected,
            devtools: DEVTOOLS,
        })
    }

    /// Only for a window of `media`.
    fn media_origin(&self) -> Option<InstallOrigin> {
        (self.role == WindowRole::Media).then(|| media::origin_of(&self.app, &self.label)).flatten()
    }

    /// What the script in the page has told about the menu that is about to open.
    #[cfg(target_os = "linux")]
    fn takes_menu_link(&self) -> Option<String> {
        if self.role == WindowRole::Media {
            media::takes_menu_link(&self.app, &self.label)
        } else {
            self.app.state::<Shell>().state().mains.takes_menu_link(&self.label)
        }
    }
}

/// Completes `target` for WebKitGTK. `told` is what the script in the page has said about this click, see
/// `Aside::MenuOpens`. In `main`, only the script in the page itself does, so no word means that the click
/// was in a frame, or that nobody knows.
#[cfg_attr(windows, allow(dead_code))]
fn complete(policy: &Policy, target: &mut Target, told: Option<&str>) {
    target.in_subframe = policy.role == WindowRole::Main && told.is_none();
    let Some(question) = policy.question(target) else {
        return;
    };
    let yes = match &question {
        Question::LeadsToPage(link) => !link.is_empty() && told == Some(link),
        // `social-poster.js` has cancelled the click otherwise, and there would be no menu to fill.
        Question::IsBesideFiles => true,
    };
    question.answer(target, yes);
}

/// Runs inside of WebView event handlers.
impl MenuOwner for Owner {
    #[cfg(windows)]
    fn question(&self, target: &Target) -> Option<(Question, String)> {
        self.with_policy(|policy| {
            let question = policy.question(target)?;
            let script = match &question {
                Question::LeadsToPage(link) => {
                    let entry = &self.app.state::<Shell>().inner().settings_entry;
                    if policy.role == WindowRole::Media {
                        entry.media_link_question(link)
                    } else {
                        entry.link_question(policy.origin?, link)
                    }
                }
                Question::IsBesideFiles => IS_BESIDE_FILES.to_owned(),
            };
            Some((question, script))
        })
    }

    #[cfg(target_os = "linux")]
    fn complete(&self, target: &mut Target) {
        target.document = self.app.state::<Shell>().state().mains.document(&self.label).cloned();
        let told = self.takes_menu_link();
        self.with_policy(|policy| complete(policy, target, told.as_deref()));
    }

    #[cfg(target_os = "linux")]
    fn pressed(&self) {
        self.takes_menu_link();
    }

    fn plan(&self, target: &Target) -> Plan {
        self.with_policy(|policy| policy.plan(target))
    }

    fn perform(&self, action: Action, target: &Target) {
        // Much may have changed while the menu was open.
        if !self.with_policy(|policy| policy.plan(target).offers(action)) {
            return;
        }
        let link = target.link.as_deref().unwrap_or_default();
        match action {
            Action::OpenInWindow => {
                if let Ok(link) = link.parse() {
                    open_beside(&self.app, &self.label, &link);
                }
            }
            Action::OpenInBrowser => {
                if let Ok(link) = link.parse() {
                    open_in_browser(&self.app, &link);
                }
            }
            Action::CopyLink => {
                let (app, link) = (self.app.clone(), link.to_owned());
                tauri::async_runtime::spawn(async move {
                    // Without the link, see `note`.
                    if let Err(error) = clipboard::copy(&app, link).await {
                        note(format_args!("a link address couldn't be copied: {error}"));
                    }
                });
            }
            Action::SelectAll => {
                let label = self.label.clone();
                on_main_thread(&self.app, move |app| {
                    if let Some(window) = app.get_webview_window(&label) {
                        #[cfg(windows)]
                        let _ = window.eval("document.execCommand('selectAll')");
                        #[cfg(target_os = "linux")]
                        let _ = window.with_webview(|webview| platform::select_all(&webview));
                    }
                });
            }
            Action::Follow(_) => {
                let origin = self.app.state::<Shell>().state().origin.clone();
                // A window of `media` has no address of its own.
                let shown = self.media_origin().map(|origin| origin.url().clone());
                let document = shown.as_ref().or(target.document.as_ref());
                follow_protocol(&self.app, origin.as_ref(), document, link, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activation::Kind;

    const PAGE: &str = "https://cc.example/projects/1";
    const LINK: &str = "https://cc.example/projects/2";
    const OPENS: &str = "creatorcrate-open://open?v=2&path=C%3A%5Cprivate";

    /// What a release offers of its own in WebKitGTK, after the page has `told` about the click.
    fn offers(role: WindowRole, target: &Target, told: Option<&str>) -> Vec<Action> {
        let origin = crate::origin::InstallOrigin::parse("https://cc.example").unwrap();
        let media_origin = (role == WindowRole::Media).then_some(&origin);
        let policy = Policy { role, origin: Some(&origin), media_origin, connected: true, devtools: false };
        let mut target = Target { document: PAGE.parse().ok(), ..target.clone() };
        complete(&policy, &mut target, told);
        let plan = policy.plan(&target);
        let own = [Action::OpenInWindow, Action::CopyLink, Action::Follow(Kind::OpenLocally), Action::SelectAll];
        own.into_iter().filter(|action| plan.offers(*action)).collect()
    }

    #[test]
    fn webkitgtk_offers_a_window_only_for_the_link_that_the_page_has_told_about() {
        let link = |address: &str| Target { link: Some(address.to_owned()), ..Target::default() };
        let main = |target: &Target, told: Option<&str>| offers(WindowRole::Main, target, told);
        assert_eq!(main(&link(LINK), Some(LINK)), [Action::OpenInWindow, Action::CopyLink]);
        // A download, another link, one in a frame, and nothing at all.
        for told in [Some(""), Some(PAGE), Some("https://cc.example/projects/2#"), None] {
            assert_eq!(main(&link(LINK), told), [Action::CopyLink], "{told:?}");
        }
        for told in ["https://evil.example/", "javascript:alert(1)", ""] {
            assert!(!main(&link(told), Some(told)).contains(&Action::OpenInWindow), "{told}");
        }
        for role in [WindowRole::Dialog, WindowRole::Social, WindowRole::Setup] {
            assert_eq!(offers(role, &link(LINK), Some(LINK)), [Action::CopyLink], "{role:?}");
        }
        // The same for one that shows a video or pictures, which has a script as well, but no frames.
        let media = |told: Option<&str>| offers(WindowRole::Media, &link(LINK), told);
        assert_eq!(media(Some(LINK)), [Action::OpenInWindow, Action::CopyLink]);
        for told in [Some(""), Some(PAGE), None] {
            assert_eq!(media(told), [Action::CopyLink], "{told:?}");
        }
    }

    #[test]
    fn webkitgtk_takes_a_click_that_nobody_has_told_about_for_one_in_a_frame() {
        let link = Target { link: Some(OPENS.to_owned()), ..Target::default() };
        let text = Target { selection: true, ..Target::default() };
        assert_eq!(offers(WindowRole::Main, &link, Some("")), [Action::Follow(Kind::OpenLocally)]);
        assert_eq!(offers(WindowRole::Main, &link, None), []);
        assert_eq!(offers(WindowRole::Main, &text, Some("")), [Action::SelectAll]);
        assert_eq!(offers(WindowRole::Main, &text, None), []);
    }

    /// Without this listener, the event isn't cancelled, and no menu appears.
    #[test]
    fn social_poster_says_where_its_files_are() {
        let page = include_str!("../../../ui/social-poster.js");
        assert!(page.contains("let menuBesideFiles = false;\n"));
        assert!(page.contains(
            "  menuBesideFiles = rowIndex(event.target) < 0;\n  if (!menuBesideFiles) event.preventDefault();\n}, true);\n"
        ));
        // Even without that, a file has nothing that WebKitGTK could offer something for.
        let style = include_str!("../../../ui/social-poster.css");
        let file = style.split_once("\n.file {").unwrap().1.split_once('}').unwrap().0;
        assert!(file.contains("  user-select: none;\n  -webkit-user-select: none;\n"));
        assert!(page.contains(
            "window.addEventListener('social:menu', (event) => {\n  if (menuBesideFiles) event.preventDefault();\n});"
        ));
        assert!(IS_BESIDE_FILES.contains("'social:menu'") && IS_BESIDE_FILES.starts_with('!'));
    }

    /// The menu does nothing that a click couldn't do, and through the same functions.
    #[test]
    fn everything_goes_the_way_of_a_click() {
        let source = include_str!("context_menu.rs");
        let perform = source.split_once("    fn perform(").unwrap().1.split_once("\n    }\n").unwrap().0;
        let at = |part: &str| perform.find(part).unwrap_or_else(|| panic!("{part}"));
        let checked = at("if !self.with_policy(|policy| policy.plan(target).offers(action)) {");
        for part in [
            "open_beside(&self.app, &self.label, &link)",
            "open_in_browser(&self.app, &link)",
            "clipboard::copy(&app, link)",
            "follow_protocol(&self.app, ",
        ] {
            assert!(checked < at(part), "{part}");
        }
        // Without the address.
        assert!(!perform.contains("{link}") && !perform.contains("{link:?}"));
    }
}
