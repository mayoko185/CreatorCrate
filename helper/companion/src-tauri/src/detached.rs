//! Manage Categories of CreatorCrate in a window of its own.
//!
//! The dialog belongs to its page and works on what that shows. So its window does as well, and closes
//! together with the page. Those that only show something are in [`media`](crate::media).
//!
//! `detached.js` runs next to `settings_entry.js` in `main`. It moves the elements of the dialog into a
//! window that `main` opens with `window.open`, and back when it closes. The scripts of the page
//! keep running in `main`, and none of them is loaded in the new window. If there is no window for
//! whatever reason, the dialog opens in the page. All others always do, and so does this one if the user
//! has chosen that in Companion Settings. A window that is open then stays.
//!
//! `main` still can't open windows by itself. The script first asks for one with a request that
//! only it can make, see `settings_entry`. That names the dialog and a random `nonce`, and is good for
//! one window, for a few seconds, and only for the document that made it, see
//! [`Admission`].
//!
//! The windows are called `dialog-*`. They are in no capability, so nothing that Tauri puts into them
//! can call a command, and they open no other windows. They never load a page: they stay on the empty
//! one that `window.open` creates. What their header and their edges ask for is a navigation with the
//! same key, which is refused like all others, see [`WindowRequest`]. It doesn't go through `main`,
//! because it would end a navigation there.
//!
//! Every window of CreatorCrate has its own requests and dialogs. They are kept under its label, and
//! a dialog's window belongs to the one that has opened it, its `parent`. What happens to one of them
//! doesn't affect those of the others.

use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::webview::{NewWindowFeatures, NewWindowResponse};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::chrome::actions::{self, Press, ResizeDirection};
use crate::chrome::{self, geometry::Layout};
use crate::context_menu::WindowRole;
use crate::diagnostics::note;
use crate::guard;
use crate::origin::InstallOrigin;
use crate::settings_entry::Message;

/// From the request to the call of `window.open`, which follows at once.
const ARMED_FOR: Duration = Duration::from_secs(5);
/// How long a window may stay hidden. The script gives up earlier, unless something keeps it from
/// saying so.
const READY_WITHIN: Duration = Duration::from_secs(10);
const LABEL_PREFIX: &str = "dialog-";
const BLANK: &str = "about:blank";

/// The only dialogs that ever get a window, here or in [`media`](crate::media).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialog {
    VideoPreview,
    Viewer,
    ManageCategories,
}

impl Dialog {
    const ALL: [Self; 3] = [Self::VideoPreview, Self::Viewer, Self::ManageCategories];

    /// That of the element in CreatorCrate's pages.
    pub fn id(self) -> &'static str {
        match self {
            Self::VideoPreview => "asset-video-preview-dialog",
            Self::Viewer => "unified-viewer-dialog",
            Self::ManageCategories => "project-asset-category-management-dialog",
        }
    }

    pub fn of(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|dialog| dialog.id() == id)
    }

    /// Whether it only shows something, and so works without its page. See [`media`](crate::media).
    pub fn is_independent(self) -> bool {
        self != Self::ManageCategories
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::VideoPreview => "Video preview",
            Self::Viewer => "Image Preview",
            Self::ManageCategories => "Manage Categories",
        }
    }

    /// Of what can be seen of the window, at first and at least.
    pub fn sizes(self) -> [(f64, f64); 2] {
        match self {
            Self::VideoPreview => [(760.0, 580.0), (400.0, 320.0)],
            Self::Viewer => [(1100.0, 780.0), (480.0, 400.0)],
            Self::ManageCategories => [(1000.0, 760.0), (480.0, 400.0)],
        }
    }
}

/// What the script can ask for in `main`.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Arm { nonce: Nonce, dialog: Dialog },
    /// The script has given up on the window.
    Cancel(Nonce),
}

/// What the script can ask for in the window of a dialog, and only about that one.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowRequest {
    /// The window has the address of `main` now, and nothing in it yet. Only on Linux.
    Style,
    /// The dialog is in its window, which has its header there now.
    Show(Layout),
    /// The header has changed.
    Layout(Layout),
    /// The dialog is back in `main`.
    Close,
    /// The header was pressed there, and the pointer has moved since.
    Drag(Press),
    /// An edge or a corner was pressed.
    Resize(ResizeDirection),
    ToggleMaximize,
}

/// 32 hexadecimal digits that the script has chosen at random.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Nonce(String);

impl Nonce {
    pub fn parse(text: &str) -> Option<Self> {
        let hexadecimal = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        (text.len() == 32 && text.bytes().all(hexadecimal)).then(|| Self(text.to_owned()))
    }
}

impl fmt::Display for Nonce {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Request {
    pub fn parse(action: &str, parameters: &[String]) -> Option<Self> {
        let (nonce, rest) = parameters.split_first()?;
        let nonce = Nonce::parse(nonce)?;
        Some(match (action, rest) {
            ("dialog-arm", [id]) => {
                let dialog = Dialog::of(id).filter(|dialog| !dialog.is_independent())?;
                Self::Arm { nonce, dialog }
            }
            ("dialog-cancel", []) => Self::Cancel(nonce),
            _ => return None,
        })
    }
}

impl WindowRequest {
    pub fn parse(action: &str, parameters: &[String]) -> Option<(Nonce, Self)> {
        let (nonce, rest) = parameters.split_first()?;
        let nonce = Nonce::parse(nonce)?;
        let layout = |text: &String| serde_json::from_str(text).ok();
        let press = |x: &String, y: &String| {
            let [x, y] = [x, y].map(|text| text.parse::<f64>().ok().filter(|it| it.is_finite()));
            Some(Press { x: x?, y: y? })
        };
        let request = match (action, rest) {
            ("dialog-style", []) => Self::Style,
            ("dialog-show", [text]) => Self::Show(layout(text)?),
            ("dialog-layout", [text]) => Self::Layout(layout(text)?),
            ("dialog-close", []) => Self::Close,
            ("dialog-drag", [x, y]) => Self::Drag(press(x, y)?),
            ("dialog-resize", [direction]) => {
                Self::Resize(serde_json::from_value(direction.as_str().into()).ok()?)
            }
            ("dialog-maximize-toggle", []) => Self::ToggleMaximize,
            _ => return None,
        };
        Some((nonce, request))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `main` doesn't show CreatorCrate, or is about to show another page.
    ForeignDocument,
    /// Nobody has asked for this window, or it has been opened already.
    NotArmed,
    /// The request came from another document than the one that `main` shows now.
    StaleDocument,
    Expired,
    /// The user wants these dialogs in the page.
    TurnedOff,
}

struct Arm {
    nonce: Nonce,
    dialog: Dialog,
    generation: u64,
    origin: InstallOrigin,
    until: Instant,
}

/// Decides which calls of `window.open` in one of the windows get a window. There is at most one open
/// request.
#[derive(Default)]
pub struct Admission {
    /// Counts the documents that `main` has shown.
    generation: u64,
    /// That of the current document, if it is the configured one.
    origin: Option<InstallOrigin>,
    arm: Option<Arm>,
}

impl Admission {
    /// `main` shows another document from now on, or none that works. `origin` is the configured
    /// one. What the previous document has asked for no longer counts.
    pub fn document_shown(&mut self, origin: Option<&InstallOrigin>, document: Option<&Url>) {
        self.generation += 1;
        self.origin = origin
            .filter(|origin| document.is_some_and(|document| origin.is_origin_of(document)))
            .cloned();
    }

    pub fn arm(&mut self, nonce: Nonce, dialog: Dialog, now: Instant) -> Result<(), Refusal> {
        // Whatever becomes of this one, it replaces the previous one.
        self.arm = None;
        let origin = self.origin.clone().ok_or(Refusal::ForeignDocument)?;
        let (generation, until) = (self.generation, now + ARMED_FOR);
        self.arm = Some(Arm { nonce, dialog, generation, origin, until });
        Ok(())
    }

    pub fn cancel(&mut self, nonce: &Nonce) {
        self.arm.take_if(|arm| arm.nonce == *nonce);
    }

    /// Whatever the page has asked for no longer counts.
    pub fn disarm(&mut self) {
        self.arm = None;
    }

    /// `origin` is the configured one, and `target` what `window.open` was called with. A request
    /// is used up by the first call that names it, whether or not that gets its window.
    pub fn admit(
        &mut self,
        origin: Option<&InstallOrigin>,
        target: &Url,
        now: Instant,
    ) -> Result<(Nonce, Dialog), Refusal> {
        let nonce = target
            .as_str()
            .strip_prefix(BLANK)
            .and_then(|rest| Nonce::parse(rest.strip_prefix('#')?))
            .ok_or(Refusal::NotArmed)?;
        let arm = self.arm.take_if(|arm| arm.nonce == nonce).ok_or(Refusal::NotArmed)?;
        if arm.generation != self.generation {
            return Err(Refusal::StaleDocument);
        }
        if self.origin.as_ref() != Some(&arm.origin) || origin != Some(&arm.origin) {
            return Err(Refusal::ForeignDocument);
        }
        if now > arm.until {
            return Err(Refusal::Expired);
        }
        Ok((arm.nonce, arm.dialog))
    }
}

struct Open {
    label: String,
    dialog: Dialog,
    shown: bool,
    /// The user has asked for this once, and the page has been told.
    closing: bool,
}

/// The dialogs of one window of CreatorCrate that have a window, and the one that may get one next.
#[derive(Default)]
struct Parent {
    admission: Admission,
    open: HashMap<Nonce, Open>,
}

impl Parent {
    fn forget_open(&mut self) -> Vec<String> {
        self.open.drain().map(|(_, open)| open.label).collect()
    }
}

/// One for each window of CreatorCrate that has shown a page, by its label.
#[derive(Default)]
pub struct DetachedDialogs {
    parents: Mutex<HashMap<String, Parent>>,
}

fn state(app: &AppHandle) -> tauri::State<'_, DetachedDialogs> {
    app.state()
}

/// The user's choice in Companion Settings.
fn is_enabled(app: &AppHandle) -> bool {
    app.state::<crate::shell::Shell>().detached_dialogs_enabled()
}

pub fn is_label(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

/// Names a window. Unlike the nonce, the page may find this out.
fn new_label() -> String {
    let random = || RandomState::new().hash_one(LABEL_PREFIX);
    format!("{LABEL_PREFIX}{:016x}{:016x}", random(), random())
}

/// The window `parent` shows another document. Its dialogs are gone with the previous one. May run
/// inside a WebView event handler.
pub fn document_shown(
    app: &AppHandle,
    parent: &str,
    origin: Option<&InstallOrigin>,
    document: Option<&Url>,
) {
    let labels = state(app).document_shown(parent, origin, document);
    if !labels.is_empty() {
        crate::shell::on_main_thread(app, move |app| destroy(app, labels));
    }
}

/// The window `parent` is gone, and with it everything it has asked for. Must run on the main thread.
pub fn parent_closed(app: &AppHandle, parent: &str) {
    let labels = state(app).forget_parent(parent);
    destroy(app, labels);
}

/// All windows of CreatorCrate hide or are reset, or the user has logged out. Must run on the main
/// thread.
pub fn close_all(app: &AppHandle) {
    let labels = state(app).forget_all();
    destroy(app, labels);
}

/// The user wants dialogs in the page from now on. Those that have a window keep it.
pub fn disarm(app: &AppHandle) {
    state(app).disarm();
}

fn destroy(app: &AppHandle, labels: Vec<String>) {
    for label in labels {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.destroy();
            note(format_args!("detached dialog: its window was destroyed with its page"));
        }
    }
}

impl DetachedDialogs {
    /// Returns the windows to destroy. They are taken now, so that one of the next document isn't
    /// among them.
    fn document_shown(
        &self,
        parent: &str,
        origin: Option<&InstallOrigin>,
        document: Option<&Url>,
    ) -> Vec<String> {
        let mut parents = self.parents.lock().unwrap();
        let parent = parents.entry(parent.to_owned()).or_default();
        parent.admission.document_shown(origin, document);
        parent.forget_open()
    }

    /// Forgets every dialog, but not which documents are shown.
    fn forget_all(&self) -> Vec<String> {
        self.parents.lock().unwrap().values_mut().flat_map(Parent::forget_open).collect()
    }

    /// Forgets everything about the window `parent`. Another one may get its label.
    fn forget_parent(&self, parent: &str) -> Vec<String> {
        let parent = self.parents.lock().unwrap().remove(parent);
        parent.map(|mut parent| parent.forget_open()).unwrap_or_default()
    }

    fn disarm(&self) {
        for parent in self.parents.lock().unwrap().values_mut() {
            parent.admission.disarm();
        }
    }

    /// `enabled` is what the user has chosen. Returns the windows to destroy as well: the page only has
    /// one dialog at a time in a window. If it couldn't say that it has taken back the previous one, that
    /// window is empty. While this is turned off, nothing happens to a window that is open.
    fn arm(
        &self,
        enabled: bool,
        parent: &str,
        nonce: Nonce,
        dialog: Dialog,
    ) -> (Vec<String>, Result<(), Refusal>) {
        if !enabled {
            return (Vec::new(), Err(Refusal::TurnedOff));
        }
        let mut parents = self.parents.lock().unwrap();
        let Some(parent) = parents.get_mut(parent) else {
            // It has closed since.
            return (Vec::new(), Err(Refusal::ForeignDocument));
        };
        (parent.forget_open(), parent.admission.arm(nonce, dialog, Instant::now()))
    }

    /// Returns the window to destroy.
    fn cancel(&self, parent: &str, nonce: &Nonce) -> Option<String> {
        let mut parents = self.parents.lock().unwrap();
        let parent = parents.get_mut(parent)?;
        parent.admission.cancel(nonce);
        parent.open.remove(nonce).map(|open| open.label)
    }

    fn admit(
        &self,
        enabled: bool,
        parent: &str,
        origin: Option<&InstallOrigin>,
        target: &Url,
    ) -> Result<(Nonce, Dialog), Refusal> {
        if !enabled {
            return Err(Refusal::TurnedOff);
        }
        let mut parents = self.parents.lock().unwrap();
        let parent = parents.get_mut(parent).ok_or(Refusal::NotArmed)?;
        parent.admission.admit(origin, target, Instant::now())
    }

    fn insert(&self, parent: &str, nonce: Nonce, open: Open) {
        self.parents.lock().unwrap().entry(parent.to_owned()).or_default().open.insert(nonce, open);
    }

    /// The window that has opened `label` with that request, and which dialog is in it. Nothing else
    /// can be asked about `label`.
    fn about(&self, nonce: &Nonce, label: &str) -> Option<(String, Dialog)> {
        let parents = self.parents.lock().unwrap();
        parents.iter().find_map(|(parent, dialogs)| {
            let open = dialogs.open.get(nonce).filter(|open| open.label == label)?;
            Some((parent.clone(), open.dialog))
        })
    }

    /// The user closes the window `label`. The page first has to take its dialog back, and says so
    /// with [`WindowRequest::Close`]. If it doesn't, the second attempt closes the window anyway.
    fn asks_page(&self, label: &str) -> Option<Dialog> {
        let mut parents = self.parents.lock().unwrap();
        let mut open = parents.values_mut().flat_map(|parent| parent.open.values_mut());
        let open = open.find(|open| open.label == label)?;
        (!std::mem::replace(&mut open.closing, true)).then_some(open.dialog)
    }

    fn set_shown(&self, parent: &str, nonce: &Nonce) {
        let mut parents = self.parents.lock().unwrap();
        if let Some(open) = parents.get_mut(parent).and_then(|parent| parent.open.get_mut(nonce)) {
            open.shown = true;
        }
    }

    /// Forgets the window `label` if `which` says so. Tells whether it did.
    fn forget(&self, label: &str, which: impl Fn(&Open) -> bool) -> bool {
        let mut parents = self.parents.lock().unwrap();
        let mut forgotten = false;
        for parent in parents.values_mut() {
            let before = parent.open.len();
            parent.open.retain(|_, open| open.label != label || !which(open));
            forgotten |= parent.open.len() < before;
        }
        forgotten
    }

    fn forget_hidden(&self, label: &str) -> bool {
        self.forget(label, |open| !open.shown)
    }
}

/// Whether the window `label` may close now.
pub fn closing(app: &AppHandle, label: &str) -> bool {
    let Some(dialog) = state(app).asks_page(label) else {
        return true;
    };
    crate::shell::tell_dialog(app, label, Message::DialogCloseRequested { dialog: dialog.id() });
    false
}

/// The window `label` is gone, for whatever reason.
pub fn closed(app: &AppHandle, label: &str) {
    state(app).forget(label, |_| true);
}

/// The window `parent` has called `window.open`. `None` if that isn't about a dialog. Runs where
/// windows may be created.
pub fn open(
    app: &AppHandle,
    parent: &str,
    origin: Option<&InstallOrigin>,
    target: &Url,
    features: NewWindowFeatures,
) -> Option<NewWindowResponse<tauri::Wry>> {
    let dialogs = state(app);
    let enabled = is_enabled(app);
    let (nonce, dialog) = match dialogs.admit(enabled, parent, origin, target) {
        Ok(admitted) => admitted,
        Err(refusal) => {
            // Everything else is a link, which never gets a window.
            if target.scheme() == "about" {
                note(format_args!("detached dialog: a new window was refused: {refusal:?}"));
            }
            return None;
        }
    };
    let window = create(app, parent, dialog, features);
    note(format_args!("detached dialog: {dialog:?} got a window: {}", window.is_ok()));
    let answer = Message::DialogOpened { dialog: dialog.id(), opened: window.is_ok() };
    crate::shell::answer_detached(app, parent, answer);
    let window = window.ok()?;
    let label = window.label().to_owned();
    close_if_hidden(app, label.clone());
    let open = Open { label, dialog, shown: false, closing: false };
    dialogs.insert(parent, nonce, open);
    Some(NewWindowResponse::Create { window })
}

/// Nobody could see or close a window that the script never got ready.
fn close_if_hidden(app: &AppHandle, label: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(READY_WITHIN).await;
        crate::shell::on_main_thread(&app, move |app| {
            if state(app).forget_hidden(&label) {
                note(format_args!("detached dialog: its window was never ready"));
                destroy(app, vec![label]);
            }
        });
    });
}

/// The window stays hidden until the dialog is in it.
fn create(
    app: &AppHandle,
    parent: &str,
    dialog: Dialog,
    features: NewWindowFeatures,
) -> tauri::Result<WebviewWindow> {
    let main = app.get_webview_window(parent).ok_or(tauri::Error::WindowNotFound)?;
    let [size, min_size] = dialog.sizes();
    let label = new_label();
    let (asked, own_label, own_parent) = (app.clone(), label.clone(), parent.to_owned());
    let blank = WebviewUrl::External(BLANK.parse().expect("a valid address"));
    let builder = WebviewWindowBuilder::new(app, label, blank);
    let window = chrome::dialog(builder, size, min_size)
        .title(dialog.title())
        // Shares the process of `main`, without which neither could reach the other's elements.
        .window_features(features)
        .center()
        .visible(false)
        .data_directory(crate::shell::main_profile(app))
        .disable_drag_drop_handler()
        .general_autofill_enabled(false)
        .on_navigation(move |target| {
            !crate::shell::takes_over_from_dialog(&asked, &own_label, &own_parent, target)
                && guard::detached_dialog_may_navigate(target)
        })
        .on_new_window(|_, _| {
            note(format_args!("detached dialog: a window of its own was refused"));
            NewWindowResponse::Deny
        })
        // Stays above `main` and is minimized with it, like a dialog.
        .parent(&main)?
        .build()?;
    let (told, label) = (app.clone(), window.label().to_owned());
    let maximized = move |maximized| {
        let message = Message::DialogMaximized { dialog: dialog.id(), maximized };
        crate::shell::tell_dialog(&told, &label, message);
    };
    let attached = chrome::attach_detached(&window, maximized)
        .and_then(|()| crate::shell::replace_context_menus(&window, WindowRole::Dialog));
    if let Err(error) = attached {
        let _ = window.destroy();
        return Err(error);
    }
    Ok(window)
}

/// Does what the script has asked for in the window `parent`. Must run on the main thread, outside of
/// WebView event handlers.
pub fn follow(app: &AppHandle, parent: &str, request: Request) {
    let dialogs = state(app);
    match request {
        Request::Arm { nonce, dialog } => {
            let (empty, armed) = dialogs.arm(is_enabled(app), parent, nonce, dialog);
            destroy(app, empty);
            let answer = match armed {
                Ok(()) => Message::DialogArmed { dialog: dialog.id() },
                Err(refusal) => {
                    note(format_args!("detached dialog: not armed: {refusal:?}"));
                    Message::DialogOpened { dialog: dialog.id(), opened: false }
                }
            };
            crate::shell::answer_detached(app, parent, answer);
        }
        Request::Cancel(nonce) => close(app, &dialogs, parent, &nonce),
    }
}

/// Does what the script has asked for in the window `label`. Must run on the main thread, outside
/// of WebView event handlers.
pub fn follow_window(app: &AppHandle, label: &str, nonce: &Nonce, request: WindowRequest) {
    let dialogs = state(app);
    let Some((parent, dialog)) = dialogs.about(nonce, label) else {
        // Usually, it was closed in the meantime.
        return;
    };
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let done = match request {
        WindowRequest::Style => {
            #[cfg(target_os = "linux")]
            style_scrollbars(app, &dialogs, &parent, &window);
            crate::shell::answer_detached(app, &parent, Message::DialogStyled { dialog: dialog.id() });
            Ok(())
        }
        WindowRequest::Show(layout) => {
            dialogs.set_shown(&parent, nonce);
            chrome::set_detached_layout(&window, layout);
            let _ = window.show();
            let _ = window.set_focus();
            Ok(())
        }
        WindowRequest::Layout(layout) => {
            chrome::set_detached_layout(&window, layout);
            Ok(())
        }
        WindowRequest::Close => {
            close(app, &dialogs, &parent, nonce);
            if let Some(main) = app.get_webview_window(&parent) {
                let _ = main.set_focus();
            }
            Ok(())
        }
        WindowRequest::Drag(press) => actions::follow_drag(&window, press),
        WindowRequest::Resize(direction) => actions::start_resize(&window, direction),
        WindowRequest::ToggleMaximize => actions::toggle_maximize(&window),
    };
    if let Err(error) = done {
        note(format_args!("detached dialog: its window can't do that now: {error:?}"));
    }
}

/// In a `window` that `main` has opened, WebKitGTK 2.50 uses the style sheets of `main`, and 2.40 those
/// of the window itself. So both get them. The document in `main` belongs to the configured origin if
/// it has one.
#[cfg(target_os = "linux")]
fn style_scrollbars(
    app: &AppHandle,
    dialogs: &DetachedDialogs,
    parent: &str,
    window: &WebviewWindow,
) {
    let shown = dialogs.parents.lock().unwrap().get(parent).and_then(|it| it.admission.origin.clone());
    let Some(origin) = shown else {
        return;
    };
    for window in app.get_webview_window(parent).iter().chain([window]) {
        let origin = origin.clone();
        let _ = window.with_webview(move |webview| crate::platform::style_scrollbars(&webview, &origin));
    }
}

fn close(app: &AppHandle, dialogs: &DetachedDialogs, parent: &str, nonce: &Nonce) {
    let label = dialogs.cancel(parent, nonce);
    if let Some(window) = label.and_then(|label| app.get_webview_window(&label)) {
        let _ = window.destroy();
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::guard::MAIN;

    const PAGE: &str = "https://cc.example/projects/1/assets?page=2";
    const FIRST: &str = "0123456789abcdef0123456789abcdef";
    const SECOND: &str = "fedcba9876543210fedcba9876543210";

    fn url(value: &str) -> Url {
        value.parse().unwrap()
    }

    fn origin() -> InstallOrigin {
        InstallOrigin::parse("https://cc.example").unwrap()
    }

    fn nonce(value: &str) -> Nonce {
        Nonce::parse(value).unwrap()
    }

    fn target(nonce: &str) -> Url {
        url(&format!("about:blank#{nonce}"))
    }

    fn on_page(document: &str) -> Admission {
        let mut admission = Admission::default();
        admission.document_shown(Some(&origin()), Some(&url(document)));
        admission
    }

    fn armed() -> Admission {
        let mut admission = on_page(PAGE);
        admission.arm(nonce(FIRST), Dialog::Viewer, Instant::now()).unwrap();
        admission
    }

    fn admit(admission: &mut Admission, target: &Url) -> Result<(Nonce, Dialog), Refusal> {
        admission.admit(Some(&origin()), target, Instant::now())
    }

    /// Every build shows them in windows, whatever its environment is. Only the user can choose otherwise.
    #[test]
    fn nothing_but_the_user_turns_this_on_or_off() {
        let source = include_str!("detached.rs").split("#[cfg(test)]").next().unwrap();
        for gate in ["debug_assertions", "std::env", "var_os", "PROOF", "cfg!("] {
            assert!(!source.contains(gate), "{gate}");
        }
        assert!(include_str!("lib.rs").contains("app.manage(DetachedDialogs::default());"));
        // What is saved for them, asked again for every request and for every window.
        assert_eq!(source.matches("app.state::<crate::shell::Shell>().detached_dialogs_enabled()").count(), 1);
        assert_eq!(source.matches("is_enabled(app)").count(), 2);
        assert!(source.contains("dialogs.arm(is_enabled(app), parent, nonce, dialog);"));
        assert!(source.contains("dialogs.admit(enabled, parent, origin, target)"));
        // It comes before anything else, so a refusal costs nothing.
        for start in ["    fn arm(\n        &self,\n        enabled", "    fn admit(\n        &self,\n        enabled"] {
            let body = source.split_once(start).unwrap().1.split_once("{\n").unwrap().1;
            assert!(body.trim_start().starts_with("if !enabled {"), "{start}");
        }
    }

    /// The page may not know it yet.
    #[test]
    fn while_the_user_wants_them_in_the_page_no_window_opens_and_none_closes() {
        let dialogs = two_windows();
        let refused = Err(Refusal::TurnedOff);
        assert_eq!(dialogs.arm(false, MAIN, nonce(FIRST), Dialog::ManageCategories), (vec![], refused));
        for own in [FIRST, SECOND] {
            let admitted = dialogs.admit(false, MAIN, Some(&origin()), &target(own));
            assert_eq!(admitted, Err(Refusal::TurnedOff));
        }
        // The windows that are open do everything as before.
        assert!(dialogs.about(&nonce(SECOND), "dialog-of-main").is_some());
        assert_eq!(dialogs.asks_page("dialog-of-main"), Some(Dialog::Viewer));
        assert_eq!(dialogs.cancel(MAIN, &nonce(SECOND)).as_deref(), Some("dialog-of-main"));
        assert!(dialogs.about(&nonce(FIRST), "dialog-of-main-2").is_some());
        // The page isn't kept waiting, and gets the answer that opens the dialog in it.
        let follow = include_str!("detached.rs").split_once("\npub fn follow(").unwrap().1;
        let follow = follow.split_once("\n}\n").unwrap().0;
        assert!(follow.contains("Message::DialogOpened { dialog: dialog.id(), opened: false }"));
    }

    #[test]
    fn turning_it_off_takes_back_what_was_asked_for_but_no_window() {
        let dialogs = two_windows();
        dialogs.disarm();
        // Not even if it is on again by then.
        assert_eq!(admit_in(&dialogs, MAIN, FIRST), Err(Refusal::NotArmed));
        assert_eq!(admit_in(&dialogs, SECOND_WINDOW, SECOND), Err(Refusal::NotArmed));
        assert!(dialogs.about(&nonce(SECOND), "dialog-of-main").is_some());
        assert!(dialogs.about(&nonce(FIRST), "dialog-of-main-2").is_some());
        // The same page can ask again at once.
        assert_eq!(generation(&dialogs, MAIN), 1);
        assert!(dialogs.arm(true, MAIN, nonce(FIRST), Dialog::Viewer).1.is_ok());
        assert!(admit_in(&dialogs, MAIN, FIRST).is_ok());
    }

    /// Nothing happens there that a browser wouldn't do. What is in a window already comes first.
    #[test]
    fn the_script_stands_aside_while_the_user_wants_the_dialog_in_the_page() {
        let script = include_str!("detached.js");
        let show = function("  HTMLDialogElement.prototype.showModal = function showModalInItsWindow() {\n");
        assert!(!show.contains("await") && !show.contains("defer"));
        let at = |part: &str| show.find(part).unwrap_or_else(|| panic!("{part}"));
        let asked = at("if (isEnabled() && used && ");
        assert!(at("if (this === current?.dialog) {") < asked);
        assert!(at("if (view && id === CONFIRMATION && isAskedIn(view, this)) {") < asked);
        assert!(asked < at("begin(this, used);"));
        let (_, otherwise) = show.split_once("begin(this, used);\n").unwrap();
        assert_eq!(otherwise.trim(), "return;\n    }\n    apply(showModal, this, []);");
        // Asked once, and never by what keeps a window going or takes its dialog back.
        assert_eq!(script.matches("isEnabled").count(), 3, "the comment, the parameter and the question");
        // Everything that can be noticed is on the way that this doesn't take.
        assert_eq!(script.matches("cursor: 'progress'").count(), 1);
        assert!(function("  function begin(dialog, trigger) {\n").contains("cursor: 'progress'"));
    }

    #[test]
    fn a_request_opens_one_window() {
        for dialog in Dialog::ALL {
            let mut admission = on_page(PAGE);
            admission.arm(nonce(FIRST), dialog, Instant::now()).unwrap();
            assert_eq!(admit(&mut admission, &target(FIRST)), Ok((nonce(FIRST), dialog)));
            // Repeated.
            assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::NotArmed));
        }
    }

    #[test]
    fn nothing_opens_without_a_request() {
        let mut admission = on_page(PAGE);
        assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::NotArmed));
        let mut admission = armed();
        for other in [
            "about:blank",
            "about:blank#",
            "about:blank?0123456789abcdef0123456789abcdef",
            "about:srcdoc#0123456789abcdef0123456789abcdef",
            "about:blank#0123456789ABCDEF0123456789ABCDEF",
            "about:blank#0123456789abcdef0123456789abcdef0",
            "https://cc.example/#0123456789abcdef0123456789abcdef",
            "https://evil.example/#0123456789abcdef0123456789abcdef",
            "javascript:0#0123456789abcdef0123456789abcdef",
            "creatorcrate-companion:dialog-arm?0123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(admit(&mut admission, &url(other)), Err(Refusal::NotArmed), "{other}");
        }
        assert_eq!(admit(&mut admission, &target(SECOND)), Err(Refusal::NotArmed));
        // None of them has used it up.
        assert!(admit(&mut admission, &target(FIRST)).is_ok());
    }

    #[test]
    fn a_request_ends_with_its_document() {
        // Also if the next one is the same page, loaded again.
        for next in [PAGE, "https://cc.example/", "https://cc.example/login"] {
            let mut admission = armed();
            admission.document_shown(Some(&origin()), Some(&url(next)));
            assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::StaleDocument));
            assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::NotArmed));
        }
        // The page has crashed.
        let mut admission = armed();
        admission.document_shown(Some(&origin()), None);
        assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::StaleDocument));
    }

    #[test]
    fn only_the_configured_origin_gets_windows() {
        for foreign in [
            "http://cc.example/",
            "https://cc.example:8443/",
            "https://sub.cc.example/",
            "https://evil.example/",
            "about:blank",
        ] {
            let mut admission = on_page(foreign);
            let refused = admission.arm(nonce(FIRST), Dialog::Viewer, Instant::now());
            assert_eq!(refused, Err(Refusal::ForeignDocument), "{foreign}");
            assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::NotArmed));
        }
        // Another server was configured in the meantime, or a reset has begun.
        let other = InstallOrigin::parse("https://other.example").unwrap();
        for configured in [Some(&other), None] {
            let refused = armed().admit(configured, &target(FIRST), Instant::now());
            assert_eq!(refused, Err(Refusal::ForeignDocument));
        }
    }

    #[test]
    fn a_request_expires_can_be_cancelled_and_is_replaced_by_the_next() {
        let mut admission = armed();
        // After that, however long it took.
        let late = Instant::now() + ARMED_FOR + Duration::from_millis(1);
        let refused = admission.admit(Some(&origin()), &target(FIRST), late);
        assert_eq!(refused, Err(Refusal::Expired));

        let mut admission = armed();
        admission.cancel(&nonce(SECOND));
        assert!(admission.arm.is_some());
        admission.cancel(&nonce(FIRST));
        assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::NotArmed));

        let mut admission = armed();
        admission.arm(nonce(SECOND), Dialog::VideoPreview, Instant::now()).unwrap();
        assert_eq!(admit(&mut admission, &target(FIRST)), Err(Refusal::NotArmed));
        assert_eq!(
            admit(&mut admission, &target(SECOND)),
            Ok((nonce(SECOND), Dialog::VideoPreview))
        );
    }

    fn parse(action: &str, parameters: &[&str]) -> Option<Request> {
        let parameters: Vec<_> = parameters.iter().map(|text| (*text).to_owned()).collect();
        Request::parse(action, &parameters)
    }

    #[test]
    fn only_manage_categories_can_be_asked_for() {
        let dialog = Dialog::ManageCategories;
        let arm = Request::Arm { nonce: nonce(FIRST), dialog };
        assert_eq!(parse("dialog-arm", &[FIRST, dialog.id()]), Some(arm));
        for other in [
            "",
            // These are independent.
            "asset-video-preview-dialog",
            "unified-viewer-dialog",
            "app-confirmation-dialog",
            "asset-edit-dialog",
            "processing-image-dialog",
            "processing-recovery-details-dialog",
            "calendar-month-dialog",
            "project-assets-filter-dialog",
            "note-edit-dialog",
            "Project-asset-category-management-dialog",
            "project-asset-category-management-dialog ",
        ] {
            assert_eq!(parse("dialog-arm", &[FIRST, other]), None, "{other}");
        }
    }

    fn parse_in_window(action: &str, parameters: &[&str]) -> Option<WindowRequest> {
        let parameters: Vec<_> = parameters.iter().map(|text| (*text).to_owned()).collect();
        let (told, request) = WindowRequest::parse(action, &parameters)?;
        assert_eq!(told, nonce(parameters.first().unwrap()));
        Some(request)
    }

    #[test]
    fn a_window_asks_only_about_itself() {
        const LAYOUT: &str = r#"{"viewportWidth":760,"header":{"x":0,"y":0,"width":760,"height":56},"controls":[]}"#;
        assert!(matches!(parse_in_window("dialog-show", &[FIRST, LAYOUT]), Some(WindowRequest::Show(_))));
        assert!(matches!(parse_in_window("dialog-layout", &[FIRST, LAYOUT]), Some(WindowRequest::Layout(_))));
        assert_eq!(parse_in_window("dialog-style", &[FIRST]), Some(WindowRequest::Style));
        assert_eq!(parse_in_window("dialog-close", &[FIRST]), Some(WindowRequest::Close));
        assert_eq!(parse_in_window("dialog-maximize-toggle", &[FIRST]), Some(WindowRequest::ToggleMaximize));
        let press = Press { x: 120.0, y: 40.5 };
        assert_eq!(parse_in_window("dialog-drag", &[FIRST, "120", "40.5"]), Some(WindowRequest::Drag(press)));
        for (action, parameters) in [
            ("dialog-show", &[][..]),
            ("dialog-show", &[FIRST]),
            ("dialog-show", &[FIRST, "{}"]),
            ("dialog-show", &[FIRST, "x"]),
            ("dialog-style", &[]),
            ("dialog-style", &[FIRST, "x"]),
            ("dialog-close", &[]),
            ("dialog-close", &["main"]),
            ("dialog-close", &[FIRST, "x"]),
            ("dialog-minimize", &[FIRST]),
            ("media-minimize", &[FIRST]),
            ("dialog-drag", &[FIRST]),
            ("dialog-drag", &[FIRST, "120"]),
            ("dialog-drag", &[FIRST, "120", "NaN"]),
            ("dialog-drag", &[FIRST, "inf", "40"]),
            ("dialog-drag", &[FIRST, "", ""]),
            ("dialog-", &[FIRST]),
            // Those of `main`.
            ("dialog-arm", &[FIRST, "project-asset-category-management-dialog"]),
            ("dialog-cancel", &[FIRST]),
            ("window-close", &[FIRST]),
            ("reset", &[FIRST]),
        ] {
            assert_eq!(parse_in_window(action, parameters), None, "{action} {parameters:?}");
        }
    }

    #[test]
    fn a_window_can_be_resized_in_eight_directions() {
        for (name, direction) in actions::tests::DIRECTIONS {
            assert_eq!(
                parse_in_window("dialog-resize", &[FIRST, name]),
                Some(WindowRequest::Resize(direction))
            );
        }
        for other in ["", "north", "Center", "12", "NorthSouth", "North ", "null"] {
            assert_eq!(parse_in_window("dialog-resize", &[FIRST, other]), None, "{other}");
        }
        for parameters in [&[FIRST][..], &[FIRST, "North", "South"], &["North"]] {
            assert_eq!(parse_in_window("dialog-resize", parameters), None, "{parameters:?}");
        }
    }

    #[test]
    fn malformed_requests_for_a_window_are_refused() {
        assert_eq!(parse("dialog-cancel", &[FIRST]), Some(Request::Cancel(nonce(FIRST))));
        for (action, parameters) in [
            ("dialog-arm", &[][..]),
            ("dialog-arm", &[FIRST]),
            ("dialog-arm", &["", "project-asset-category-management-dialog"]),
            ("dialog-arm", &["0123", "project-asset-category-management-dialog"]),
            ("dialog-arm", &[FIRST, "project-asset-category-management-dialog", "x"]),
            ("dialog-cancel", &[]),
            ("dialog-cancel", &[FIRST, "x"]),
            // Those of the window itself.
            ("dialog-style", &[FIRST]),
            ("dialog-close", &[FIRST]),
            ("dialog-drag", &[FIRST, "1", "1"]),
            ("dialog-resize", &[FIRST, "North", "1", "1"]),
        ] {
            assert_eq!(parse(action, parameters), None, "{action} {parameters:?}");
        }
    }

    #[test]
    fn windows_have_labels_that_nothing_else_has() {
        let label = new_label();
        assert_eq!(label.len(), LABEL_PREFIX.len() + 32);
        assert_ne!(label, new_label());
        assert!(is_label(&label));
        for other in [MAIN, guard::SETUP, "social-0123456789abcdef0123456789abcdef", "maindialog-1"] {
            assert!(!is_label(other), "{other}");
        }
    }

    fn open(label: &str) -> Open {
        Open { label: label.into(), dialog: Dialog::Viewer, shown: false, closing: false }
    }

    #[test]
    fn a_window_that_is_never_ready_is_given_up() {
        let dialogs = DetachedDialogs::default();
        dialogs.insert(MAIN, nonce(FIRST), open("dialog-1"));
        dialogs.insert(MAIN, nonce(SECOND), open("dialog-2"));
        dialogs.set_shown("main-2", &nonce(FIRST));
        dialogs.set_shown(MAIN, &nonce(SECOND));
        assert!(!dialogs.forget_hidden("dialog-2") && !dialogs.forget_hidden("dialog-3"));
        assert!(dialogs.forget_hidden("dialog-1") && !dialogs.forget_hidden("dialog-1"));
        assert_eq!(dialogs.forget_all(), ["dialog-2"]);
        // The script gives up first.
        assert!(READY_WITHIN > ARMED_FOR);
        assert!(include_str!("detached.js").contains("PATIENCE = { answer: 1500, window: 4000 };"));
    }

    /// The part of `detached.js` from `start` to the end of that function.
    fn function(start: &str) -> &'static str {
        let script = include_str!("detached.js");
        assert_eq!(script.matches(start).count(), 1, "{start}");
        let rest = script.split_once(start).unwrap().1;
        // An assignment ends with a semicolon.
        let end = [rest.find("\n  }\n"), rest.find("\n  };\n").map(|it| it + 1)];
        &rest[..end.into_iter().flatten().min().unwrap()]
    }

    /// On Linux, `platform/linux.rs` finds what scrolls by the mark.
    #[test]
    fn what_scrolls_in_a_window_is_marked() {
        const MARK: &str = "  const SCROLLER = 'data-companion-scroller';\n";
        for script in [include_str!("detached.js"), include_str!("settings_entry.js")] {
            assert_eq!(script.matches(MARK).count(), 1);
        }
        // Both have the same scroll bar in CreatorCrate's style sheet. Nothing else in these dialogs has.
        let selector = "const SCROLLERS = '.app-dialog-body, .asset-filter-multiselect-panel';";
        assert_eq!(include_str!("detached.js").matches(selector).count(), 1);

        let mark = function("  function markScrollers(dialog) {\n");
        assert!(mark.contains("for (const element of dialog.querySelectorAll(SCROLLERS)) {\n        if (marked.has(element)) continue;\n"));
        assert!(mark.contains("        element.setAttribute(SCROLLER, '');\n        marked.add(element);"));
        // CreatorCrate reads the size of a new body before it is marked.
        assert!(mark.contains("if (nativeDrag) {\n          element.setAttribute(SCROLLER, 'new');\n          element.getBoundingClientRect();\n        }\n"));
        // Also what CreatorCrate puts there later. What it has taken away loses its mark.
        assert!(mark.contains("new MutationObserver(update);\n    observer.observe(dialog, { childList: true, subtree: true });\n    update();\n"));
        assert!(mark.contains("if (dialog.contains(element)) continue;\n        element.removeAttribute(SCROLLER);\n        marked.delete(element);"));
        // Only the mark. How it looks is up to the style sheets.
        assert!(!mark.contains(".style"));

        // Before anybody sees it.
        let enter = function("  function enterWindow(session) {\n");
        let at = |part: &str| enter.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at("target.body.append(dialog);") < at("session.unmark = markScrollers(dialog);"));
        assert!(at("session.unmark = markScrollers(dialog);") < at("reveal(session);"));
        // The question that CreatorCrate asks there, too.
        let ask = function("  function showConfirmation(session, confirmation) {\n");
        assert!(ask.contains("const unmark = markScrollers(confirmation);"));
        assert_eq!(include_str!("detached.js").matches("markScrollers(").count(), 3);
    }

    #[test]
    fn main_gets_its_dialogs_back_without_the_mark() {
        let mark = function("  function markScrollers(dialog) {\n");
        let (_, unmark) = mark.split_once("return () => {\n").unwrap();
        // First, so that nothing is marked again.
        assert!(unmark.trim_start().starts_with("observer.disconnect();"));
        assert!(unmark.contains("for (const element of marked) element.removeAttribute(SCROLLER);"));
        for (start, before, after) in [
            ("  function finish(session, close, gone = false) {\n", "session.unmark?.();", "marker.replaceWith(dialog);"),
            ("  function showConfirmation(session, confirmation) {\n", "unmark();\n", "marker.replaceWith(confirmation);"),
        ] {
            let part = function(start);
            let at = |text: &str| part.find(text).unwrap_or_else(|| panic!("{text}"));
            assert!(at(before) < at(after), "{start}");
        }
    }

    #[test]
    fn a_window_can_only_ask_about_itself() {
        let dialogs = DetachedDialogs::default();
        dialogs.insert(MAIN, nonce(FIRST), open("dialog-1"));
        dialogs.insert(MAIN, nonce(SECOND), open("dialog-2"));
        let main = Some((MAIN.to_owned(), Dialog::Viewer));
        assert_eq!(dialogs.about(&nonce(FIRST), "dialog-1"), main);
        assert_eq!(dialogs.about(&nonce(SECOND), "dialog-2"), main);
        assert_eq!(dialogs.about(&nonce(FIRST), "dialog-2"), None);
        assert_eq!(dialogs.about(&nonce(SECOND), "main"), None);
        dialogs.forget_all();
        assert_eq!(dialogs.about(&nonce(FIRST), "dialog-1"), None);
    }

    #[test]
    fn a_page_is_asked_once_before_its_window_closes() {
        let dialogs = DetachedDialogs::default();
        dialogs.insert(MAIN, nonce(FIRST), open("dialog-1"));
        dialogs.insert(MAIN, nonce(SECOND), open("dialog-2"));
        assert_eq!(dialogs.asks_page("dialog-1"), Some(Dialog::Viewer));
        // The page hasn't answered.
        assert_eq!(dialogs.asks_page("dialog-1"), None);
        assert_eq!(dialogs.asks_page("dialog-3"), None);
        let mut labels = dialogs.forget_all();
        labels.sort();
        assert_eq!(labels, ["dialog-1", "dialog-2"]);
        assert!(dialogs.forget_all().is_empty());
    }

    /// The listener may be there several times if the dialog was opened again.
    #[test]
    fn the_end_of_the_dialog_is_heard_once() {
        let script = include_str!("detached.js");
        let heard = function("  function finishWhenClosed(session) {\n");
        assert!(heard.contains("listen(session.dialog, 'close', () => {\n      if (current !== session) return;\n"));
        assert!(heard.trim_end().ends_with("}, { once: true });"));
        assert!(heard.contains("if (session.dialog.open) finishWhenClosed(session);\n      else finish(session, false);"));
        assert!(function("  function enterWindow(session) {\n").contains("finishWhenClosed(session);"));
        assert_eq!(script.matches("'close', () => {").count(), 2, "the other one is for the question, also once");
    }

    #[test]
    fn no_frame_waits_in_a_window_that_closes() {
        let leave = function("  function leaveFrames() {\n");
        let at = |part: &str| leave.find(part).unwrap_or_else(|| panic!("{part}"));
        // The page must not wait forever for its own, and still can cancel them.
        assert!(at("dropFrame(frame);") < at("frame.own = apply(nextFrame, window, [frame.run]);"));
        assert!(at("frame.view = null;") < at("if (!frames.size) window.cancelAnimationFrame = cancelFrame;"));
        assert!(function("  function dropFrame({ view, own, other }) {\n").contains("view.cancelAnimationFrame(other)"));
        let finish = function("  function finish(session, close, gone = false) {\n");
        assert!(finish.find("session.disconnect?.();").unwrap() < finish.find("tell(session, 'dialog-close'").unwrap());
        assert!(function("  function connect(session) {\n").contains("session.disconnect = () => {"));
        assert_eq!(include_str!("detached.js").matches("leaveFrames();").count(), 1);
    }

    const SECOND_WINDOW: &str = "main-2";

    /// Both windows show CreatorCrate, and each has an open dialog and a request for another one.
    fn two_windows() -> DetachedDialogs {
        let dialogs = DetachedDialogs::default();
        for (parent, own, other) in [(MAIN, FIRST, SECOND), (SECOND_WINDOW, SECOND, FIRST)] {
            assert!(dialogs.document_shown(parent, Some(&origin()), Some(&url(PAGE))).is_empty());
            let (empty, armed) = dialogs.arm(true, parent, nonce(own), Dialog::Viewer);
            assert!(empty.is_empty() && armed.is_ok());
            dialogs.insert(parent, nonce(other), open(&format!("dialog-of-{parent}")));
        }
        dialogs
    }

    fn admit_in(dialogs: &DetachedDialogs, parent: &str, nonce: &str) -> Result<(Nonce, Dialog), Refusal> {
        dialogs.admit(true, parent, Some(&origin()), &target(nonce))
    }

    fn generation(dialogs: &DetachedDialogs, parent: &str) -> u64 {
        dialogs.parents.lock().unwrap()[parent].admission.generation
    }

    #[test]
    fn a_page_that_leaves_takes_only_its_own_dialogs_along() {
        // Another page, the same one again, a foreign one, and a crash.
        for next in [Some("https://cc.example/"), Some(PAGE), Some("https://evil.example/"), None] {
            let dialogs = two_windows();
            let next = next.map(url);
            let gone = dialogs.document_shown(SECOND_WINDOW, Some(&origin()), next.as_ref());
            assert_eq!(gone, ["dialog-of-main-2"]);
            assert_eq!((generation(&dialogs, MAIN), generation(&dialogs, SECOND_WINDOW)), (1, 2));
            assert_eq!(admit_in(&dialogs, SECOND_WINDOW, SECOND), Err(Refusal::StaleDocument));
            // As if nothing had happened.
            assert!(dialogs.about(&nonce(SECOND), "dialog-of-main").is_some());
            assert_eq!(admit_in(&dialogs, MAIN, FIRST), Ok((nonce(FIRST), Dialog::Viewer)));
        }
    }

    #[test]
    fn a_window_that_closes_takes_only_its_own_dialogs_along() {
        let dialogs = two_windows();
        assert_eq!(dialogs.forget_parent(SECOND_WINDOW), ["dialog-of-main-2"]);
        assert!(dialogs.forget_parent(SECOND_WINDOW).is_empty());
        assert_eq!(admit_in(&dialogs, SECOND_WINDOW, SECOND), Err(Refusal::NotArmed));
        // Asked for before it was gone.
        let (_, late) = dialogs.arm(true, SECOND_WINDOW, nonce(SECOND), Dialog::Viewer);
        assert_eq!(late, Err(Refusal::ForeignDocument));
        assert_eq!(dialogs.cancel(SECOND_WINDOW, &nonce(FIRST)), None);
        // The next window with this label starts without anything.
        dialogs.document_shown(SECOND_WINDOW, Some(&origin()), Some(&url(PAGE)));
        assert_eq!(admit_in(&dialogs, SECOND_WINDOW, SECOND), Err(Refusal::NotArmed));

        assert!(dialogs.about(&nonce(SECOND), "dialog-of-main").is_some());
        assert!(admit_in(&dialogs, MAIN, FIRST).is_ok());
        assert_eq!(dialogs.forget_all(), ["dialog-of-main"]);
    }

    #[test]
    fn no_window_can_use_what_another_one_has_asked_for() {
        let dialogs = two_windows();
        for (parent, foreign) in [(MAIN, SECOND), (SECOND_WINDOW, FIRST), ("main-3", FIRST)] {
            assert_eq!(admit_in(&dialogs, parent, foreign), Err(Refusal::NotArmed), "{parent}");
        }
        // Nor does it take that away, close it or use it up.
        assert_eq!(dialogs.cancel(SECOND_WINDOW, &nonce(SECOND)), None);
        assert!(dialogs.about(&nonce(SECOND), "dialog-of-main").is_some());
        assert_eq!(dialogs.about(&nonce(FIRST), "dialog-of-main"), None);
        assert!(admit_in(&dialogs, MAIN, FIRST).is_ok());
        assert_eq!(admit_in(&dialogs, SECOND_WINDOW, FIRST), Err(Refusal::NotArmed), "repeated elsewhere");

        // Asking for another one only replaces the own one.
        let dialogs = two_windows();
        let (empty, _) = dialogs.arm(true, SECOND_WINDOW, nonce(FIRST), Dialog::VideoPreview);
        assert_eq!(empty, ["dialog-of-main-2"]);
        assert_eq!(admit_in(&dialogs, MAIN, FIRST), Ok((nonce(FIRST), Dialog::Viewer)));
        assert_eq!(admit_in(&dialogs, SECOND_WINDOW, FIRST), Ok((nonce(FIRST), Dialog::VideoPreview)));
        assert_eq!(dialogs.cancel(MAIN, &nonce(SECOND)).as_deref(), Some("dialog-of-main"));
    }

    #[test]
    fn a_dialogs_window_is_closed_on_its_own() {
        let dialogs = two_windows();
        assert_eq!(dialogs.asks_page("dialog-of-main-2"), Some(Dialog::Viewer));
        assert_eq!(dialogs.asks_page("dialog-of-main"), Some(Dialog::Viewer));
        assert!(dialogs.forget("dialog-of-main-2", |_| true));
        assert_eq!(dialogs.asks_page("dialog-of-main-2"), None);
        assert_eq!(dialogs.forget_all(), ["dialog-of-main"]);
        assert!(admit_in(&dialogs, SECOND_WINDOW, SECOND).is_ok(), "that was about another one");
    }

    /// Whichever window it belongs to.
    #[test]
    fn no_dialog_opens_windows_and_each_belongs_to_the_one_that_asked() {
        let source = include_str!("detached.rs").split("#[cfg(test)]").next().unwrap();
        let (_, create) = source.split_once("\nfn create(").unwrap();
        let create = create.split_once("\n}\n").unwrap().0;
        assert!(create.contains("app.get_webview_window(parent)"));
        assert!(create.contains(".parent(&main)?"));
        assert!(create.contains(".on_new_window(|_, _| {"));
        assert_eq!(create.matches("NewWindowResponse::Deny").count(), 1);
        assert!(!source.contains("MAIN"), "none of them is special");
    }
}
