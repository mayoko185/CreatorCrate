//! Windows that show a video, pictures or a comic of CreatorCrate on their own, whatever becomes of
//! `main`.
//!
//! In contrast to `detached`, nothing of the page moves here. `media_opener.js` in `main` writes down
//! what the user has just clicked, as text. The new window gets an empty document, that text and the
//! style sheets of CreatorCrate. Then Companion runs `media.js` there, which loads CreatorCrate's own
//! modules once more. From then on, nothing ties the window to the page or to `main`. If there is no
//! window for whatever reason, the dialog opens in the page, like in a browser. So it does if the user
//! has chosen that in Companion Settings. Windows that are open then stay.
//!
//! The windows are called `media-*`, and are in no capability. They only open after a request that
//! nobody but the script in `main` can make, see [`Admission`]. They open no other windows and never
//! show a page: every navigation is refused. Some of them are requests, with a key that only the script
//! in that one window has. A link that the user clicks there opens in another window of CreatorCrate,
//! which takes the place of this one unless the user wants both.
//!
//! They close when the user logs out, resets Companion or configures another server, because then their
//! session ends.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::webview::{NewWindowFeatures, NewWindowResponse};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::chrome::{self, actions};
use crate::context_menu::WindowRole;
use crate::detached::{self, Admission, Dialog, Nonce};
use crate::diagnostics::note;
use crate::guard;
use crate::origin::InstallOrigin;
use crate::settings_entry::{MAX_TITLE_LENGTH, Message};
use crate::shell;

/// Runs in `main`, after `detached.js`.
pub const OPENER_SCRIPT: &str = include_str!("media_opener.js");
/// Runs in the windows.
pub const SCRIPT: &str = include_str!("media.js");
/// As many may be open at the same time. After that, the dialog opens in the page.
const MAX_WINDOWS: usize = 8;
/// How long a window may stay hidden. The script in `main` gives up earlier.
const READY_WITHIN: Duration = Duration::from_secs(12);
/// How long the script may take to stop the video before its window closes. It takes some milliseconds.
const STOPPED_WITHIN: Duration = Duration::from_millis(500);
const LABEL_PREFIX: &str = "media-";
const BLANK: &str = "about:blank";

/// What the script can ask for in `main`.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Arm { nonce: Nonce, dialog: Dialog },
    /// The page shows the dialog itself, or the user no longer wants it.
    Cancel(Nonce),
}

impl Request {
    pub fn parse(action: &str, parameters: &[String]) -> Option<Self> {
        let (nonce, rest) = parameters.split_first()?;
        let nonce = Nonce::parse(nonce)?;
        Some(match (action, rest) {
            ("media-arm", [id]) => {
                let dialog = Dialog::of(id).filter(|dialog| dialog.is_independent())?;
                Self::Arm { nonce, dialog }
            }
            ("media-cancel", []) => Self::Cancel(nonce),
            _ => return None,
        })
    }
}

/// What the script in a window can ask for, and only about that one.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowRequest {
    /// The same as in the window of a dialog.
    Frame(detached::WindowRequest),
    Minimize,
    /// What the window shows now, for its title.
    Title(String),
    /// The user has clicked a link, and `stays` if in a way that keeps this window.
    Follow { target: Url, stays: bool },
    /// There is nothing to see in the window, and won't be.
    Failed,
}

impl WindowRequest {
    pub fn parse(action: &str, parameters: &[String]) -> Option<(Nonce, Self)> {
        let (nonce, rest) = parameters.split_first()?;
        let follow = |address: &String, stays| {
            Some(Self::Follow { target: Url::parse(address).ok()?, stays })
        };
        let request = match (action, rest) {
            ("media-minimize", []) => Self::Minimize,
            ("media-title", [title]) if title.len() <= MAX_TITLE_LENGTH => Self::Title(title.clone()),
            ("media-follow", [address]) => follow(address, false)?,
            ("media-open", [address]) => follow(address, true)?,
            ("media-failed", []) => Self::Failed,
            _ => {
                let (nonce, request) = detached::WindowRequest::parse(action, parameters)?;
                return Some((nonce, Self::Frame(request)));
            }
        };
        Some((Nonce::parse(nonce)?, request))
    }
}

/// The only thing that the script in `main` can still say in the window. Everything is in there.
pub fn parse_hand_over(action: &str, parameters: &[String]) -> Option<Nonce> {
    match (action, parameters) {
        ("media-hand-over", [nonce]) => Nonce::parse(nonce),
        _ => None,
    }
}

/// The only thing that a window can say with a popup, which never opens. Only on Linux, see
/// [`Aside::MenuOpens`](crate::settings_entry::Aside::MenuOpens).
pub fn parse_menu(action: &str, parameters: &[String]) -> Option<(Nonce, String)> {
    match (action, parameters) {
        ("media-menu", [nonce, link]) => Some((Nonce::parse(nonce)?, link.clone())),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// `main` hasn't let go of it yet.
    Blank,
    /// It is on its own, but hidden.
    Loading,
    Shown,
    /// It is about to be destroyed, and nothing that it asks for counts any more.
    Closing,
}

struct Open {
    label: String,
    nonce: Nonce,
    dialog: Dialog,
    /// The window that has opened it, which may be gone.
    parent: String,
    origin: InstallOrigin,
    stage: Stage,
    /// What the script has told about the menu that is about to open.
    menu_link: Option<String>,
}

#[derive(Default)]
struct Registry {
    /// By the label of the window of CreatorCrate.
    admissions: HashMap<String, Admission>,
    /// Until the system says that they are gone.
    open: Vec<Open>,
}

impl Registry {
    /// `None` also for one that is closing.
    fn find(&mut self, label: &str) -> Option<&mut Open> {
        self.open.iter_mut().find(|open| open.label == label && open.stage != Stage::Closing)
    }

    fn is_full(&self) -> bool {
        self.open.iter().filter(|open| open.stage != Stage::Closing).count() >= MAX_WINDOWS
    }

    /// Those windows are going to be destroyed. Returns the labels of the ones that weren't already.
    fn retire(&mut self, which: impl Fn(&Open) -> bool) -> Vec<String> {
        let retired = self.open.iter_mut().filter(|open| open.stage != Stage::Closing && which(open));
        retired
            .map(|open| {
                open.stage = Stage::Closing;
                open.label.clone()
            })
            .collect()
    }

    /// What `parent` still has to give something to can't work without its page. All others can.
    fn retire_blank(&mut self, parent: &str) -> Vec<String> {
        self.retire(|open| open.parent == parent && open.stage == Stage::Blank)
    }

    /// The window belongs to nobody but itself from now on. Works once.
    fn hand_over(&mut self, label: &str, nonce: &Nonce) -> Option<(String, InstallOrigin, Dialog)> {
        let open = self.find(label).filter(|open| open.stage == Stage::Blank && open.nonce == *nonce)?;
        open.stage = Stage::Loading;
        Some((open.parent.clone(), open.origin.clone(), open.dialog))
    }

    /// Whether the window may go to an empty page: while it is being created, and until `main` has let
    /// go of it. After that, even loading it again would leave it empty.
    fn may_be_blank(&self, label: &str) -> bool {
        let stage = self.open.iter().find(|open| open.label == label).map(|open| open.stage);
        stage.is_none_or(|stage| stage == Stage::Blank)
    }
}

/// The windows that exist, and which ones may open next.
#[derive(Default)]
pub struct MediaWindows {
    registry: Mutex<Registry>,
}

impl MediaWindows {
    /// `enabled` is what the user has chosen.
    fn admit(
        &self,
        enabled: bool,
        parent: &str,
        origin: Option<&InstallOrigin>,
        target: &Url,
    ) -> Option<(Nonce, Dialog)> {
        if !enabled {
            return None;
        }
        let mut registry = self.registry.lock().unwrap();
        let admitted = registry.admissions.get_mut(parent)?.admit(origin, target, Instant::now());
        admitted.ok().filter(|_| !registry.is_full())
    }

    /// Also returns the windows to destroy, which the page has given up without a word. While this is
    /// turned off, nothing happens to any window.
    fn arm(
        &self,
        enabled: bool,
        parent: &str,
        nonce: Nonce,
        dialog: Dialog,
    ) -> (Vec<String>, bool) {
        if !enabled {
            return (Vec::new(), false);
        }
        let mut registry = self.registry.lock().unwrap();
        let unused = registry.retire(|open| open.parent == parent && open.stage != Stage::Shown);
        if registry.is_full() {
            return (unused, false);
        }
        let admission = registry.admissions.entry(parent.to_owned()).or_default();
        (unused, admission.arm(nonce, dialog, Instant::now()).is_ok())
    }

    fn disarm(&self) {
        for admission in self.registry.lock().unwrap().admissions.values_mut() {
            admission.disarm();
        }
    }
}

fn state(app: &AppHandle) -> tauri::State<'_, MediaWindows> {
    app.state()
}

/// The user's choice in Companion Settings.
fn is_enabled(app: &AppHandle) -> bool {
    app.state::<shell::Shell>().detached_dialogs_enabled()
}

/// The user wants these dialogs in the page from now on. Those that have a window keep it.
pub fn disarm(app: &AppHandle) {
    state(app).disarm();
}

fn with_registry<T>(app: &AppHandle, use_it: impl FnOnce(&mut Registry) -> T) -> T {
    use_it(&mut state(app).inner().registry.lock().unwrap())
}

/// The window that has opened `label`, as long as that hasn't let go of it.
pub fn blank_parent(app: &AppHandle, label: &str) -> Option<String> {
    with_registry(app, |registry| {
        registry.find(label).filter(|open| open.stage == Stage::Blank).map(|open| open.parent.clone())
    })
}

/// The server whose video or pictures the window `label` shows.
pub fn origin_of(app: &AppHandle, label: &str) -> Option<InstallOrigin> {
    with_registry(app, |registry| registry.find(label).map(|open| open.origin.clone()))
}

/// The script in the window `label` says which page the link leads to that the user opens the menu of, or
/// nothing if it is no such link.
pub fn menu_opens(app: &AppHandle, label: &str, nonce: &Nonce, link: String) {
    with_registry(app, |registry| {
        if let Some(open) = registry.find(label).filter(|open| open.nonce == *nonce) {
            open.menu_link = Some(link);
        }
    });
}

/// Only for the menu of the click that the script has told about.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn takes_menu_link(app: &AppHandle, label: &str) -> Option<String> {
    with_registry(app, |registry| registry.find(label)?.menu_link.take())
}

pub fn is_label(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

fn new_label() -> String {
    let random = || RandomState::new().hash_one(LABEL_PREFIX);
    format!("{LABEL_PREFIX}{:016x}{:016x}", random(), random())
}

/// Destroys the window `label` once its video has stopped, see `mediaEnding` in the script. Otherwise
/// WebKitGTK can hang, and with it `main`. Must run on the main thread. May be called while the window asks
/// whether it may close.
fn end(app: &AppHandle, label: String) {
    let Some(window) = app.get_webview_window(&label) else {
        return;
    };
    let (stopped, own_label) = (app.clone(), label.clone());
    let _ = window.eval_with_callback(shell::media_ending_script(app), move |_| {
        let label = own_label.clone();
        shell::on_main_thread(&stopped, move |app| destroy(app, vec![label]));
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(STOPPED_WITHIN).await;
        shell::on_main_thread(&app, move |app| destroy(app, vec![label]));
    });
}

/// The user closes the window `label`. It does so by itself in a moment.
pub fn closing(app: &AppHandle, label: &str) -> bool {
    with_registry(app, |registry| registry.retire(|open| open.label == label));
    end(app, label.to_owned());
    false
}

/// At once, for windows that play nothing.
fn destroy(app: &AppHandle, labels: Vec<String>) {
    for label in labels {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.destroy();
        }
    }
}

/// The window `parent` shows another document. May run inside a WebView event handler.
pub fn document_shown(
    app: &AppHandle,
    parent: &str,
    origin: Option<&InstallOrigin>,
    document: Option<&Url>,
) {
    let labels = with_registry(app, |registry| {
        let admission = registry.admissions.entry(parent.to_owned()).or_default();
        admission.document_shown(origin, document);
        registry.retire_blank(parent)
    });
    if !labels.is_empty() {
        shell::on_main_thread(app, move |app| destroy(app, labels));
    }
}

/// The window `parent` is gone. Those that it has opened stay. Must run on the main thread.
pub fn parent_closed(app: &AppHandle, parent: &str) {
    let labels = with_registry(app, |registry| {
        registry.admissions.remove(parent);
        registry.retire_blank(parent)
    });
    destroy(app, labels);
}

/// The system has destroyed the window `label`, for whatever reason.
pub fn closed(app: &AppHandle, label: &str) {
    let left = with_registry(app, |registry| {
        registry.open.retain(|open| open.label != label);
        registry.open.len()
    });
    note(format_args!("media: a window has closed, {left} left"));
}

/// Whether [`closed`] is still to come for the window `label`.
pub fn exists(app: &AppHandle, label: &str) -> bool {
    with_registry(app, |registry| registry.open.iter().any(|open| open.label == label))
}

/// The session of the windows for those servers is about to end. Stops what plays in there and closes
/// them. Returns the labels of all that aren't gone yet. Must run on the main thread.
pub fn close(app: &AppHandle, which: impl Fn(&InstallOrigin) -> bool) -> Vec<String> {
    let (playing, all) = with_registry(app, |registry| {
        let playing = registry.retire(|open| which(&open.origin));
        let all = registry.open.iter().filter(|open| which(&open.origin));
        (playing, all.map(|open| open.label.clone()).collect())
    });
    for label in playing {
        end(app, label);
    }
    all
}

/// The window `parent` has called `window.open`. Gives `features` back if that isn't about one of these
/// windows. Runs where windows may be created.
pub fn open(
    app: &AppHandle,
    parent: &str,
    origin: Option<&InstallOrigin>,
    target: &Url,
    features: NewWindowFeatures,
) -> Result<NewWindowResponse<tauri::Wry>, NewWindowFeatures> {
    // Whatever isn't for this may be a dialog of `detached`, or a link.
    let admitted = state(app).admit(is_enabled(app), parent, origin, target);
    let (Some(origin), Some((nonce, dialog))) = (origin, admitted) else {
        return Err(features);
    };
    let window = create(app, dialog, features);
    note(format_args!("media: {dialog:?} got a window: {}", window.is_ok()));
    shell::answer_detached(app, parent, Message::MediaOpened { dialog: dialog.id(), opened: window.is_ok() });
    let Ok(window) = window else {
        return Ok(NewWindowResponse::Deny);
    };
    let label = window.label().to_owned();
    let open = Open {
        label: label.clone(),
        nonce,
        dialog,
        parent: parent.to_owned(),
        origin: origin.clone(),
        stage: Stage::Blank,
        menu_link: None,
    };
    with_registry(app, |registry| registry.open.push(open));
    close_if_hidden(app, label);
    Ok(NewWindowResponse::Create { window })
}

/// Nobody could see or close a window that never got ready.
fn close_if_hidden(app: &AppHandle, label: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(READY_WITHIN).await;
        shell::on_main_thread(&app, move |app| {
            let hidden = with_registry(app, |registry| {
                registry.retire(|open| open.label == label && open.stage != Stage::Shown)
            });
            if !hidden.is_empty() {
                note(format_args!("media: a window was never ready"));
                destroy(app, hidden);
            }
        });
    });
}

/// The window stays hidden until there is something to see. It has no parent.
fn create(
    app: &AppHandle,
    dialog: Dialog,
    features: NewWindowFeatures,
) -> tauri::Result<WebviewWindow> {
    let [size, min_size] = dialog.sizes();
    let label = new_label();
    let (asked, own_label) = (app.clone(), label.clone());
    let (heard, telling) = (app.clone(), label.clone());
    let blank = WebviewUrl::External(BLANK.parse().expect("a valid address"));
    let builder = WebviewWindowBuilder::new(app, label, blank);
    let window = chrome::dialog(builder, size, min_size)
        .title(shell::media_title("", dialog))
        // Without this, `main` couldn't give it anything.
        .window_features(features)
        .center()
        .visible(false)
        .data_directory(shell::main_profile(app))
        .disable_drag_drop_handler()
        .general_autofill_enabled(false)
        .on_navigation(move |target| {
            !shell::takes_over_from_media(&asked, &own_label, target)
                && guard::detached_dialog_may_navigate(target)
                && with_registry(&asked, |registry| registry.may_be_blank(&own_label))
        })
        .on_new_window(move |target, _| {
            if !shell::hears_from_media(&heard, &telling, &target) {
                note(format_args!("media: a window of its own was refused"));
            }
            NewWindowResponse::Deny
        })
        .build()?;
    let (told, label) = (app.clone(), window.label().to_owned());
    let maximized = move |maximized| {
        shell::tell_dialog(&told, &label, Message::MediaMaximized { maximized });
    };
    let attached = chrome::attach_detached(&window, maximized)
        .and_then(|()| shell::replace_context_menus(&window, WindowRole::Media));
    #[cfg(target_os = "linux")]
    let attached = attached.and_then(|()| {
        window.with_webview(|webview| crate::platform::hear_of_every_popup(&webview))
    });
    if let Err(error) = attached {
        let _ = window.destroy();
        return Err(error);
    }
    Ok(window)
}

/// Does what the script has asked for in the window `parent`. Must run on the main thread, outside of
/// WebView event handlers.
pub fn follow(app: &AppHandle, parent: &str, request: Request) {
    match request {
        Request::Arm { nonce, dialog } => {
            let (unused, armed) = state(app).arm(is_enabled(app), parent, nonce, dialog);
            destroy(app, unused);
            let dialog = dialog.id();
            shell::answer_detached(app, parent, if armed {
                Message::MediaArmed { dialog }
            } else {
                note(format_args!("media: no window, the page shows it"));
                Message::MediaShown { dialog, shown: false }
            });
        }
        Request::Cancel(nonce) => {
            let labels = with_registry(app, |registry| {
                if let Some(admission) = registry.admissions.get_mut(parent) {
                    admission.cancel(&nonce);
                }
                // One that is shown already is the user's.
                registry.retire(|open| open.parent == parent && open.nonce == nonce && open.stage != Stage::Shown)
            });
            destroy(app, labels);
        }
    }
}

/// The script in `main` has put everything into the window `label`. Must run on the main thread, outside
/// of WebView event handlers.
pub fn hand_over(app: &AppHandle, label: &str, nonce: &Nonce) {
    let handed = with_registry(app, |registry| registry.hand_over(label, nonce));
    let (Some((parent, origin, dialog)), Some(window)) = (handed, app.get_webview_window(label)) else {
        return;
    };
    #[cfg(target_os = "linux")]
    style_scrollbars(app, &parent, &window, &origin);
    #[cfg(not(target_os = "linux"))]
    let _ = parent;
    let _ = window.eval(shell::media_script(app, label, &origin, nonce, dialog));
}

/// See `detached::style_scrollbars`: which of both WebKitGTK uses depends on its version. The document
/// has its address by now, and nothing in it yet.
#[cfg(target_os = "linux")]
fn style_scrollbars(app: &AppHandle, parent: &str, window: &WebviewWindow, origin: &InstallOrigin) {
    for window in app.get_webview_window(parent).iter().chain([window]) {
        let origin = origin.clone();
        let _ = window.with_webview(move |webview| crate::platform::style_scrollbars(&webview, &origin));
    }
}

/// Does what the script in the window `label` has asked for. Must run on the main thread, outside of
/// WebView event handlers.
pub fn follow_window(app: &AppHandle, label: &str, nonce: &Nonce, request: WindowRequest) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let known = with_registry(app, |registry| {
        let open =
            registry.find(label).filter(|open| open.nonce == *nonce && open.stage != Stage::Blank)?;
        let first = open.stage == Stage::Loading;
        if matches!(request, WindowRequest::Frame(detached::WindowRequest::Show(_))) {
            open.stage = Stage::Shown;
        }
        Some((open.parent.clone(), open.dialog, open.origin.clone(), first))
    });
    let Some((parent, dialog, origin, first)) = known else {
        return;
    };
    let tell_page = |shown| {
        shell::answer_detached(app, &parent, Message::MediaShown { dialog: dialog.id(), shown });
    };
    let done = match request {
        WindowRequest::Frame(detached::WindowRequest::Show(layout)) => {
            chrome::set_detached_layout(&window, layout);
            let _ = window.show();
            let _ = window.set_focus();
            // A desktop may open every window like that.
            let maximized = window.is_maximized().unwrap_or(false);
            shell::tell_dialog(app, label, Message::MediaMaximized { maximized });
            if first {
                tell_page(true);
            }
            Ok(())
        }
        WindowRequest::Frame(detached::WindowRequest::Layout(layout)) => {
            chrome::set_detached_layout(&window, layout);
            Ok(())
        }
        WindowRequest::Frame(detached::WindowRequest::Close) => {
            closing(app, label);
            Ok(())
        }
        WindowRequest::Frame(detached::WindowRequest::Drag(press)) => actions::follow_drag(&window, press),
        WindowRequest::Frame(detached::WindowRequest::Resize(direction)) => {
            actions::start_resize(&window, direction)
        }
        WindowRequest::Frame(detached::WindowRequest::ToggleMaximize) => actions::toggle_maximize(&window),
        // Companion has done that before the script came.
        WindowRequest::Frame(detached::WindowRequest::Style) => Ok(()),
        WindowRequest::Minimize => actions::minimize(&window),
        WindowRequest::Title(title) => {
            let _ = window.set_title(&shell::media_title(&title, dialog));
            Ok(())
        }
        WindowRequest::Follow { target, stays } => {
            // The other one exists by now, so Companion doesn't end in between. Without it, the user keeps
            // this one.
            if shell::follow_media_link(app, &origin, &target) && !stays {
                closing(app, label);
            }
            Ok(())
        }
        WindowRequest::Failed => {
            note(format_args!("media: a window has nothing to show"));
            closing(app, label);
            if first {
                tell_page(false);
            }
            Ok(())
        }
    };
    if let Err(error) = done {
        note(format_args!("media: a window can't do that now: {error:?}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::MAIN;

    const FIRST: &str = "0123456789abcdef0123456789abcdef";
    const SECOND: &str = "fedcba9876543210fedcba9876543210";
    const LAYOUT: &str = r#"{"viewportWidth":800,"header":{"x":0,"y":0,"width":800,"height":56},"controls":[]}"#;
    const PAGE: &str = "https://cc.example/projects/1/assets";

    fn origin() -> InstallOrigin {
        InstallOrigin::parse("https://cc.example").unwrap()
    }

    fn nonce(text: &str) -> Nonce {
        Nonce::parse(text).unwrap()
    }

    fn texts(parameters: &[&str]) -> Vec<String> {
        parameters.iter().map(|it| (*it).to_owned()).collect()
    }

    fn open(label: &str, parent: &str, own: &str, stage: Stage) -> Open {
        let (label, parent) = (label.to_owned(), parent.to_owned());
        let (nonce, dialog) = (nonce(own), Dialog::Viewer);
        Open { label, parent, nonce, dialog, origin: origin(), stage, menu_link: None }
    }

    /// What runs, without the tests.
    fn source() -> &'static str {
        include_str!("media.rs").split("#[cfg(test)]\nmod tests").next().unwrap()
    }

    fn body(start: &str) -> &'static str {
        source().split_once(start).unwrap_or_else(|| panic!("{start}")).1.split_once("\n}\n").unwrap().0
    }

    /// Every build shows them in windows, whatever its environment is. Only the user can choose otherwise.
    #[test]
    fn nothing_but_the_user_turns_this_on_or_off() {
        let own = [source(), OPENER_SCRIPT, SCRIPT, include_str!("shell/media.rs")];
        let others = [
            include_str!("lib.rs"),
            include_str!("shell.rs"),
            include_str!("shell/windows.rs"),
            include_str!("settings_entry.rs"),
        ];
        for text in own.iter().chain(&others) {
            for gate in [concat!("INDEPENDENT_MEDIA_", "PROOF"), concat!("cfg(debug_", "assertions)]")] {
                assert!(!text.contains(gate), "{gate}");
            }
        }
        for text in own {
            for gate in ["std::env", "var_os", "debug_assertions", "proof", "Proof"] {
                assert!(!text.contains(gate), "{gate}");
            }
        }
        assert!(others[0].contains("app.manage(MediaWindows::default());"));
        // What is saved for them, asked again for every request and for every window.
        let source = source();
        assert_eq!(source.matches("app.state::<shell::Shell>().detached_dialogs_enabled()").count(), 1);
        assert_eq!(source.matches("is_enabled(app)").count(), 2);
        assert!(source.contains("state(app).arm(is_enabled(app), parent, nonce, dialog);"));
        assert!(source.contains("state(app).admit(is_enabled(app), parent, origin, target);"));
        for start in ["    fn arm(\n        &self,\n        enabled", "    fn admit(\n        &self,\n        enabled"] {
            let body = source.split_once(start).unwrap().1.split_once("{\n").unwrap().1;
            assert!(body.trim_start().starts_with("if !enabled {"), "{start}");
        }
    }

    /// The page may not know it yet.
    #[test]
    fn while_the_user_wants_them_in_the_page_no_window_opens_and_none_closes() {
        let page: Url = PAGE.parse().unwrap();
        let target: Url = format!("about:blank#{FIRST}").parse().unwrap();
        let windows = MediaWindows::default();
        {
            let mut registry = windows.registry.lock().unwrap();
            registry.admissions.entry(MAIN.into()).or_default().document_shown(Some(&origin()), Some(&page));
            registry.open.push(open("media-1", MAIN, SECOND, Stage::Shown));
            registry.open.push(open("media-2", MAIN, SECOND, Stage::Loading));
        }
        let all_open = || {
            let mut registry = windows.registry.lock().unwrap();
            registry.find("media-1").is_some() && registry.find("media-2").is_some()
        };
        // Otherwise the one that is about to be shown would go.
        assert_eq!(windows.arm(false, MAIN, nonce(FIRST), Dialog::Viewer), (vec![], false));
        assert!(all_open());
        // Asked for while it was on.
        let arm = || {
            let mut registry = windows.registry.lock().unwrap();
            let admission = registry.admissions.get_mut(MAIN).unwrap();
            admission.arm(nonce(FIRST), Dialog::Viewer, Instant::now()).unwrap();
        };
        arm();
        assert_eq!(windows.admit(false, MAIN, Some(&origin()), &target), None);
        windows.disarm();
        assert_eq!(windows.admit(true, MAIN, Some(&origin()), &target), None, "even if it is on again by then");
        arm();
        assert_eq!(windows.admit(true, MAIN, Some(&origin()), &target), Some((nonce(FIRST), Dialog::Viewer)));
        // They still do everything as before.
        assert!(all_open());
        assert_eq!(windows.registry.lock().unwrap().retire(|open| open.label == "media-1"), ["media-1"]);
    }

    /// Nothing happens there that a browser wouldn't do.
    #[test]
    fn the_script_stands_aside_while_the_user_wants_the_dialog_in_the_page() {
        let (_, show) = OPENER_SCRIPT
            .split_once("  HTMLDialogElement.prototype.showModal = function showModalOnItsOwn() {\n")
            .unwrap();
        let show = show.split_once("\n  };\n").unwrap().0;
        let at = |part: &str| show.find(part).unwrap_or_else(|| panic!("{part}"));
        // Before the page is even looked at.
        assert!(at("const wanted = isEnabled() && used && ") < at("if (wanted) {"));
        assert!(at("if (wanted) {") < at("snapshot = describe(this);"));
        assert!(show.trim_end().ends_with("if (snapshot) begin(this, snapshot);\n    else apply(showModal, this, []);"));
        assert_eq!(OPENER_SCRIPT.matches("begin(").count(), 2);
        assert_eq!(OPENER_SCRIPT.matches("describe(").count(), 2);
        assert_eq!(OPENER_SCRIPT.matches("isEnabled").count(), 3, "the comment, the parameter and the question");
        // What the server has sent is kept in any case, so turning it on needs no new page.
        let (_, keep) = OPENER_SCRIPT.split_once("  listen(document, 'readystatechange', () => {\n").unwrap();
        assert!(keep.split_once("\n  });\n").unwrap().0.contains("shells.set(id, dialog.outerHTML);"));
    }

    #[test]
    fn only_two_dialogs_get_a_window_of_their_own() {
        for dialog in [Dialog::VideoPreview, Dialog::Viewer] {
            let arm = Request::Arm { nonce: nonce(FIRST), dialog };
            assert_eq!(Request::parse("media-arm", &texts(&[FIRST, dialog.id()])), Some(arm));
            // Never one that belongs to its page.
            assert_eq!(detached::Request::parse("dialog-arm", &texts(&[FIRST, dialog.id()])), None);
            assert!(OPENER_SCRIPT.contains(&format!(" = '{}';\n", dialog.id())));
        }
        for other in ["project-asset-category-management-dialog", "app-confirmation-dialog", "", "*"] {
            assert_eq!(Request::parse("media-arm", &texts(&[FIRST, other])), None, "{other}");
        }
        assert_eq!(Request::parse("media-cancel", &texts(&[FIRST])), Some(Request::Cancel(nonce(FIRST))));
        for parameters in [&[][..], &["x"], &[FIRST], &[FIRST, "unified-viewer-dialog", "x"]] {
            assert_eq!(Request::parse("media-arm", &texts(parameters)), None, "{parameters:?}");
        }
    }

    #[test]
    fn a_window_asks_only_for_what_its_frame_and_its_links_need() {
        let parse = |action: &str, parameters: &[&str]| WindowRequest::parse(action, &texts(parameters));
        let target: Url = "https://cc.example/projects/1".parse().unwrap();
        for (action, stays) in [("media-follow", false), ("media-open", true)] {
            let follow = WindowRequest::Follow { target: target.clone(), stays };
            assert_eq!(parse(action, &[FIRST, target.as_str()]), Some((nonce(FIRST), follow)));
            assert_eq!(parse(action, &[FIRST, "/projects/1"]), None);
            assert_eq!(parse(action, &["x", target.as_str()]), None);
        }
        let titled = |title: &str| parse("media-title", &[FIRST, title]);
        assert_eq!(titled("a.png"), Some((nonce(FIRST), WindowRequest::Title("a.png".into()))));
        assert!(titled(&"a".repeat(MAX_TITLE_LENGTH)).is_some());
        assert_eq!(titled(&"a".repeat(MAX_TITLE_LENGTH + 1)), None);
        assert_eq!(parse("media-minimize", &[FIRST]), Some((nonce(FIRST), WindowRequest::Minimize)));
        let toggle = WindowRequest::Frame(detached::WindowRequest::ToggleMaximize);
        assert_eq!(parse("dialog-maximize-toggle", &[FIRST]), Some((nonce(FIRST), toggle)));
        assert_eq!(parse("media-failed", &[FIRST]), Some((nonce(FIRST), WindowRequest::Failed)));
        assert!(matches!(parse("dialog-show", &[FIRST, LAYOUT]), Some((_, WindowRequest::Frame(_)))));
        for action in [
            "media-arm", "media-cancel", "media-hand-over", "media-menu", "reset", "refresh", "login-forget",
            "window-open", "window-minimize", "window-close", "dialog-arm", "dialog-minimize",
        ] {
            assert_eq!(parse(action, &[FIRST]), None, "{action}");
        }
        assert_eq!(parse("media-failed", &["x"]), None);
        assert_eq!(parse("media-minimize", &[FIRST, "x"]), None);
        assert_eq!(parse_hand_over("media-hand-over", &texts(&[FIRST])), Some(nonce(FIRST)));
        assert_eq!(parse_hand_over("dialog-show", &texts(&[FIRST])), None);
        assert_eq!(parse_menu("media-menu", &texts(&[FIRST, ""])), Some((nonce(FIRST), String::new())));
        assert_eq!(parse_menu("media-follow", &texts(&[FIRST, "https://cc.example/"])), None);
    }

    /// The other window comes first. Otherwise Companion would end in between if there is none yet.
    #[test]
    fn a_window_makes_room_only_for_a_page_that_has_opened() {
        let follow = body("pub fn follow_window(").split_once("WindowRequest::Follow { target, stays } => {").unwrap().1;
        let follow = follow.split_once("WindowRequest::Failed").unwrap().0;
        // `&&` asks from left to right, and nothing else closes it here.
        let only_then = "if shell::follow_media_link(app, &origin, &target) && !stays {\n                closing(app, label);\n            }";
        assert!(follow.contains(only_then));
        assert_eq!(follow.matches("closing(").count(), 1);
        // A click with a key or another button, and `_blank`. The menu doesn't lead here at all.
        assert!(SCRIPT.contains("const stays = event.button === 1 || event.ctrlKey || event.shiftKey || link.target.toLowerCase() === '_blank';"));
        assert!(SCRIPT.contains("tell(stays ? 'media-open' : 'media-follow', link.href);"));
        let menu = include_str!("shell/context_menu.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!menu.contains("media::closing(") && !menu.contains("follow_media_link"));

        // A second click right after the first finds nobody who could open one more.
        let mut registry = Registry::default();
        registry.open.push(open("media-1", MAIN, FIRST, Stage::Shown));
        registry.open.push(open("media-2", MAIN, SECOND, Stage::Shown));
        assert_eq!(registry.retire(|open| open.label == "media-1"), ["media-1"]);
        assert!(registry.find("media-1").is_none() && registry.find("media-2").is_some());
    }

    #[test]
    fn a_window_is_handed_over_once_and_then_survives_its_page() {
        let mut registry = Registry::default();
        registry.open.push(open("media-1", MAIN, FIRST, Stage::Blank));
        registry.open.push(open("media-2", MAIN, SECOND, Stage::Blank));
        registry.open.push(open("media-3", "main-2", SECOND, Stage::Blank));
        assert!(registry.hand_over("media-1", &nonce(SECOND)).is_none());
        assert!(registry.hand_over("media-1", &nonce(FIRST)).is_some());
        assert!(registry.hand_over("media-1", &nonce(FIRST)).is_none());
        // What happens when that page goes away, or its window.
        assert_eq!(registry.retire_blank(MAIN), ["media-2"]);
        assert!(registry.retire_blank(MAIN).is_empty());
        assert!(registry.find("media-1").is_some() && registry.find("media-3").is_some());
        // An empty page is only for one that nobody has given anything yet.
        assert!(registry.may_be_blank("media-4") && registry.may_be_blank("media-3"));
        assert!(!registry.may_be_blank("media-1") && !registry.may_be_blank("media-2"));
    }

    #[test]
    fn a_window_that_closes_asks_for_nothing_and_counts_until_it_is_gone() {
        let mut registry = Registry::default();
        registry.open.push(open("media-1", MAIN, FIRST, Stage::Shown));
        registry.open.push(open("media-2", MAIN, SECOND, Stage::Loading));
        assert_eq!(registry.retire(|open| open.label == "media-1"), ["media-1"]);
        assert!(registry.find("media-1").is_none() && registry.hand_over("media-1", &nonce(FIRST)).is_none());
        // A logout in the same moment only has to stop the other one, but waits for both.
        assert_eq!(registry.retire(|_| true), ["media-2"]);
        assert_eq!(registry.open.len(), 2);
        assert!(body("pub fn closed(").contains("registry.open.retain(|open| open.label != label);"));
        assert!(body("pub fn exists(").contains("registry.open.iter().any(|open| open.label == label)"));
    }

    #[test]
    fn eight_windows_may_be_open_and_the_next_one_opens_in_the_page() {
        let page: Url = PAGE.parse().unwrap();
        let target: Url = format!("about:blank#{FIRST}").parse().unwrap();
        let windows = MediaWindows::default();
        let shows_page = |windows: &MediaWindows| {
            let mut registry = windows.registry.lock().unwrap();
            registry.admissions.entry(MAIN.into()).or_default().document_shown(Some(&origin()), Some(&page));
        };
        shows_page(&windows);
        for number in 1..MAX_WINDOWS {
            let shown = open(&format!("media-{number}"), "main-2", SECOND, Stage::Shown);
            windows.registry.lock().unwrap().open.push(shown);
        }
        assert_eq!(MAX_WINDOWS, 8);
        // The eighth. One request is good for one window.
        assert_eq!(windows.arm(true, MAIN, nonce(FIRST), Dialog::Viewer), (vec![], true));
        assert_eq!(windows.admit(true, MAIN, Some(&origin()), &target), Some((nonce(FIRST), Dialog::Viewer)));
        assert_eq!(windows.admit(true, MAIN, Some(&origin()), &target), None);
        // Another window was faster.
        assert!(windows.arm(true, MAIN, nonce(FIRST), Dialog::VideoPreview).1);
        windows.registry.lock().unwrap().open.push(open("media-8", "main-2", SECOND, Stage::Shown));
        assert_eq!(windows.admit(true, MAIN, Some(&origin()), &target), None);
        assert_eq!(windows.arm(true, MAIN, nonce(FIRST), Dialog::Viewer), (vec![], false));
        // There is room as soon as one closes.
        windows.registry.lock().unwrap().retire(|open| open.label == "media-3");
        assert!(windows.arm(true, MAIN, nonce(FIRST), Dialog::Viewer).1);
        // The page is told, and that opens the dialog like in a browser.
        assert!(body("pub fn follow(").contains("Message::MediaShown { dialog, shown: false }"));
    }

    #[test]
    fn whatever_goes_wrong_the_dialog_opens_in_the_page() {
        for part in [
            "else apply(showModal, this, []);",
            "waitAtMost(PATIENCE.answer, () => session.armed);",
            "waitAtMost(PATIENCE.shown, () => false);",
            "if (!session.opened) stayInPage(session);",
            "if (detail.shown === true) closeInPage(session);\n      else stayInPage(session);",
            "      try {\n        handOver(session);\n      } catch {\n        stayInPage(session);\n      }",
        ] {
            assert!(OPENER_SCRIPT.contains(part), "{part}");
        }
        assert!(SCRIPT.contains("start().catch(() => tell('media-failed'));"));
        // Not after a click on a file or a program, which leaves the page where it is.
        const STAYS: &str = "staysHere = Boolean(link) && (link.hasAttribute('download') || !/^https?:$/.test(link.protocol));";
        for script in [OPENER_SCRIPT, include_str!("detached.js")] {
            assert!(script.contains(STAYS) && script.contains("if (!staysHere) leavingUntil = "));
        }
        // The window is gone then, and one that says nothing goes by itself after the page has given up.
        let failed = body("pub fn follow_window(").split_once("WindowRequest::Failed => {").unwrap().1;
        assert!(failed.contains("closing(app, label);") && failed.contains("tell_page(false);"));
        assert!(OPENER_SCRIPT.contains("PATIENCE = { answer: 1500, shown: 9000 };"));
        assert!(READY_WITHIN > Duration::from_millis(9000));
    }

    #[test]
    fn the_labels_belong_to_no_other_kind_of_window() {
        let label = new_label();
        assert_eq!(label.len(), LABEL_PREFIX.len() + 32);
        assert!(is_label(&label) && !detached::is_label(&label) && !guard::is_main_label(&label));
        assert_ne!(label, new_label());
        for page in ["https://cc.example/", "http://tauri.localhost/index.html", "tauri://localhost/", "about:blank"] {
            let page = page.parse().unwrap();
            assert!(!guard::is_authorized_caller(&label, &page) && !crate::social::is_session_page(&label, &page));
        }
        // The windows whose header may call Companion.
        let policy = include_str!("chrome/policy.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!policy.contains("media"));
    }

    /// The builder has no getters, so this reads how it is used.
    #[test]
    fn the_window_has_no_parent_and_opens_nothing() {
        let source = source();
        assert!(!source.contains(concat!(".par", "ent(")));
        assert_eq!(source.matches(concat!("WebviewWindowBuilder::", "new(")).count(), 1);
        let popup = body("\nfn create(").split_once(".on_new_window(").unwrap().1;
        let popup = popup.split_once("\n        })").unwrap().0;
        assert!(popup.trim_end().ends_with("NewWindowResponse::Deny"));
        assert_eq!(popup.matches("NewWindowResponse::").count(), 1);
        for never in ["initialization_script", "with_global_tauri", concat!("NewWindowResponse::", "Allow")] {
            assert!(!source.contains(never), "{never}");
        }
    }

    #[test]
    fn the_scripts_work_under_the_servers_policy_and_keep_nothing_of_main() {
        for script in [OPENER_SCRIPT, SCRIPT, include_str!("detached.js")] {
            for never in [
                "<style", "createElement('style')", "adoptedStyleSheets", "insertRule", "cssText", "light-dark(",
                "innerHTML", "eval(", "new Function", "__TAURI",
            ] {
                assert!(!script.contains(never), "{never}");
            }
        }
        // Before Companion hears that the window is ready, and nothing but text goes there.
        let hand_over = OPENER_SCRIPT.split_once("function handOver(").unwrap().1.split_once("\n  }\n").unwrap().0;
        let at = |part: &str| hand_over.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at("view.opener = null;") < at("requestFrom(view, 'media-hand-over', [nonce]);"));
        assert!(at("JSON.stringify(snapshot)") < at("view.opener = null;"));
        assert!(!hand_over.contains("importNode") && !hand_over.contains("adoptNode"));
        assert!(!SCRIPT.contains("window.opener"));
    }

    /// WebKitGTK can hang otherwise, together with `main`.
    #[test]
    fn a_video_is_stopped_before_its_window_is_destroyed() {
        let closing = body("pub fn closing(");
        assert!(closing.contains("end(app, label.to_owned());") && closing.trim_end().ends_with("false"));
        assert!(body("pub fn close(").contains("end(app, label);"));
        let shown = body("pub fn follow_window(");
        assert!(shown.contains("detached::WindowRequest::Close) => {\n            closing(app, label);"));
        for caller in [closing, body("pub fn close("), shown] {
            assert!(!caller.contains("destroy("));
        }
        let end = body("\nfn end(");
        assert!(end.find("media_ending_script(app)").unwrap() < end.find("destroy(app, ").unwrap());
        assert!(end.contains("tokio::time::sleep(STOPPED_WITHIN).await;"));
        assert!(SCRIPT.contains("if (detail.type === 'mediaEnding') {\n      for (const video of document.querySelectorAll('video')) {\n        video.pause();"));
    }

    #[test]
    fn the_window_has_the_buttons_of_a_dialog() {
        let script = SCRIPT;
        // Those of CreatorCrate's cross, so that its style sheet draws all three of them alike.
        assert!(script.contains("button.className = 'app-dialog-close button button-small button-secondary';"));
        assert!(script.contains("group.append(minimize, maximize, header.querySelector('.app-dialog-close'));"));
        assert!(script.contains("'stroke-width': '2'"));
        for (request, count) in [("tell('media-minimize')", 1), ("tell('dialog-maximize-toggle')", 2)] {
            assert_eq!(script.matches(request).count(), count, "{request}");
        }
        assert!(script.contains("if (event.isTrusted) action();"));
        assert!(script.contains("const label = maximized ? 'Restore' : 'Maximize';"));
        // The dialogs that belong to a page only have the cross.
        assert!(["'Minimize'", "-minimize'", "'Maximize'"].iter().all(|it| !include_str!("detached.js").contains(it)));
    }
}
