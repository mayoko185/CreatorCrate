//! The windows that show CreatorCrate: `main`, `main-2`, `main-3` and so on, see
//! [`guard::main_labels`].
//!
//! They are all alike and share one profile, and with it the session. None of them is special: if
//! `main` closes, the others stay, and the next window gets its label. [`Mains`] knows which ones there
//! are and which one was used last. It is a part of the state of `shell`, so it can't contradict
//! whether CreatorCrate is shown at all.
//!
//! [`create`] is the only place that makes such a window. The connection attempt uses it for the
//! first one, and [`open_main_window`] for every other.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};
use tokio::sync::oneshot;

use super::{
    CLOSE_TIMEOUT, Phase, SLOW_LOAD, Shell, TITLE, bring_forward, follow_popup, listen_for_shortcut,
    observe_loads, on_main_thread, show_window_state,
};
use crate::chrome;
use crate::config::WindowSize;
use crate::context_menu::WindowRole;
use crate::detached;
use crate::diagnostics::note;
use crate::guard;
use crate::lifecycle::Lifecycle;
use crate::media;
use crate::origin::InstallOrigin;
#[cfg(target_os = "linux")]
use crate::platform;
use crate::platform::Shortcut;
use crate::reset;
use size::Track;

mod placement;
pub(super) mod popup;
pub(super) mod size;
pub(super) mod title;

/// From the click that the script in the page leaves alone until WebKitGTK follows the link, which
/// happens at once.
const STAY_FOR: Duration = Duration::from_secs(1);

/// How often a reset looks whether the windows are gone.
const CLOSED_CHECK: Duration = Duration::from_millis(20);

/// The windows that exist, also while they are hidden during recovery.
#[derive(Default)]
pub(super) struct Mains {
    /// The one that was used last is at the end.
    open: Vec<Main>,
}

struct Main {
    label: String,
    /// The origin it was created for. Its script can't be changed afterwards.
    origin: InstallOrigin,
    /// Its latest page couldn't be loaded, so there is nothing in it worth keeping.
    failed: bool,
    /// What it shows, which may still be loading.
    document: Option<Url>,
    /// See [`title`].
    title: String,
    /// The page that is shown now has told its heading.
    titled: bool,
    /// Until then, a link that the user clicks like one for another window stays in this one.
    stays_until: Option<Instant>,
    /// What the script in the page has told about the menu that is about to open, see
    /// [`crate::settings_entry::Aside::MenuOpens`].
    menu_link: Option<String>,
    track: Track,
}

impl Mains {
    /// The first label that is free, or `None` if there are as many windows as there may be.
    pub(super) fn next_label(&self) -> Option<String> {
        guard::main_labels().find(|label| !self.contains(label))
    }

    fn contains(&self, label: &str) -> bool {
        self.open.iter().any(|main| main.label == label)
    }

    /// `label` is about to be created, for pages of `origin`.
    fn opened(&mut self, label: &str, origin: &InstallOrigin) {
        self.closed(label);
        self.open.push(Main {
            label: label.to_owned(),
            origin: origin.clone(),
            failed: false,
            document: None,
            title: TITLE.to_owned(),
            titled: false,
            stays_until: None,
            menu_link: None,
            track: Track::new(WindowSize::DEFAULT, (WindowSize::DEFAULT.width, WindowSize::DEFAULT.height)),
        });
    }

    /// See [`size`].
    fn follow_size(&mut self, label: &str, track: Track) {
        if let Some(main) = self.get_mut(label) {
            main.track = track;
        }
    }

    fn get(&self, label: &str) -> Option<&Main> {
        self.open.iter().find(|main| main.label == label)
    }

    fn get_mut(&mut self, label: &str) -> Option<&mut Main> {
        self.open.iter_mut().find(|main| main.label == label)
    }

    /// `label` shows another document from now on, or none that works. Until that has told its heading,
    /// the title stays as it was, unless this is no ordinary page of CreatorCrate.
    pub(super) fn page_shown(&mut self, label: &str, document: Option<&Url>, ordinary: bool) {
        if let Some(main) = self.get_mut(label) {
            main.document = document.cloned();
            main.titled = false;
            if !ordinary {
                main.title = TITLE.to_owned();
            }
        }
    }

    /// The page in `label` is complete, and would have told its heading by now.
    pub(super) fn page_ready(&mut self, label: &str) {
        if let Some(main) = self.get_mut(label)
            && !main.titled
        {
            main.title = TITLE.to_owned();
        }
    }

    pub(super) fn set_heading(&mut self, label: &str, heading: &str) {
        if let Some(main) = self.get_mut(label) {
            main.title = title::native(heading);
            main.titled = true;
        }
    }

    /// Of the window `label`, which is at `address` now.
    fn title(&self, label: &str, address: Option<&Url>) -> Option<&str> {
        let main = self.get(label)?;
        let untitled = address.is_none_or(title::is_untitled);
        Some(if untitled { TITLE } else { &main.title })
    }

    pub(super) fn document(&self, label: &str) -> Option<&Url> {
        self.get(label)?.document.as_ref()
    }

    /// The script in `label` leaves the click that is being handled to the WebView.
    pub(super) fn stay(&mut self, label: &str, now: Instant) {
        if let Some(main) = self.get_mut(label) {
            main.stays_until = Some(now + STAY_FOR);
        }
    }

    /// Only once for each click.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn takes_stay(&mut self, label: &str, now: Instant) -> bool {
        self.get_mut(label)
            .and_then(|main| main.stays_until.take())
            .is_some_and(|until| now <= until)
    }

    pub(super) fn menu_opens(&mut self, label: &str, link: String) {
        if let Some(main) = self.get_mut(label) {
            main.menu_link = Some(link);
        }
    }

    /// Only for the menu of the click that the script has told about.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn takes_menu_link(&mut self, label: &str) -> Option<String> {
        self.get_mut(label)?.menu_link.take()
    }

    /// The user has turned to `label`.
    pub(super) fn focused(&mut self, label: &str) {
        if let Some(index) = self.open.iter().position(|main| main.label == label) {
            let main = self.open.remove(index);
            self.open.push(main);
        }
    }

    pub(super) fn closed(&mut self, label: &str) {
        self.open.retain(|main| main.label != label);
    }

    /// The one that was used last, of those that still exist.
    pub(super) fn latest(&self) -> Option<&str> {
        self.open.last().map(|main| main.label.as_str())
    }

    /// The one that was used last comes first.
    pub(super) fn labels(&self) -> Vec<String> {
        self.labels_of(|_| true)
    }

    fn labels_of(&self, which: impl Fn(&Main) -> bool) -> Vec<String> {
        self.open.iter().rev().filter(|main| which(main)).map(|main| main.label.clone()).collect()
    }

    /// Those that were created for another server.
    pub(super) fn outdated(&self, origin: &InstallOrigin) -> Vec<String> {
        self.labels_of(|main| main.origin != *origin)
    }

    pub(super) fn set_failed(&mut self, label: &str, failed: bool) {
        if let Some(main) = self.get_mut(label) {
            main.failed = failed;
        }
    }

    pub(super) fn failed(&self) -> Vec<String> {
        self.labels_of(|main| main.failed)
    }

    /// Where a connection attempt loads the server: in a window that has nothing to lose if there is
    /// one, or in a new one.
    pub(super) fn to_connect(&self) -> Option<String> {
        self.failed()
            .into_iter()
            .next()
            .or_else(|| self.latest().map(str::to_owned))
            .or_else(|| self.next_label())
    }

    /// The windows to close when the user has logged out in `label`, so that one is left. If that one
    /// is gone already, another one stays.
    pub(super) fn others_than(&self, label: &str) -> Vec<String> {
        let kept = if self.contains(label) { Some(label) } else { self.latest() };
        self.labels_of(|main| Some(main.label.as_str()) != kept)
    }
}

/// The window that a launch without a link brings forward, or `None` if one has to be opened. `mains`
/// begins with the one that was used last.
pub(super) fn in_use(mains: Vec<String>, is_visible: impl Fn(&str) -> bool) -> Option<String> {
    mains.into_iter().chain([guard::SETUP.to_owned()]).find(|label| is_visible(label))
}

/// Why there is no other window. Nothing has changed then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenRefusal {
    NotConfigured,
    /// Companion is being reset, or the last reset is unfinished.
    Resetting,
    /// `setup` is shown instead of CreatorCrate, or a connection attempt is under way.
    NotConnected,
    /// The address doesn't belong to the configured server.
    ForeignAddress,
}

#[derive(Debug, PartialEq, Eq)]
enum Opening {
    New {
        label: String,
        origin: InstallOrigin,
        /// The window that asked for it, if that still exists.
        opener: Option<String>,
    },
    /// There are as many windows as there may be. The one that was used last comes forward instead.
    Full(String),
}

impl Shell {
    pub(super) fn mains(&self) -> Vec<String> {
        self.state().mains.labels()
    }

    /// Whether another window may show `target`, and which one.
    fn admit_main_window(
        &self,
        target: &Url,
        opener: Option<&str>,
    ) -> Result<Opening, OpenRefusal> {
        let state = self.state();
        if matches!(state.phase, Phase::Resetting | Phase::ResetUnfinished(_)) {
            return Err(OpenRefusal::Resetting);
        }
        let origin = state.origin.clone().ok_or(OpenRefusal::NotConfigured)?;
        // The files decide, like in `begin_connecting`.
        if reset::is_unfinished(&self.paths) {
            return Err(OpenRefusal::Resetting);
        }
        if !matches!(state.phase, Phase::Connected) {
            return Err(OpenRefusal::NotConnected);
        }
        // The origin of a `blob:` address is that of the page that made it.
        let is_page = matches!(target.scheme(), "http" | "https")
            && target.username().is_empty()
            && target.password().is_none();
        if !is_page || !origin.is_origin_of(target) {
            return Err(OpenRefusal::ForeignAddress);
        }
        match (state.mains.next_label(), state.mains.latest()) {
            (Some(label), _) => {
                let opener = opener.filter(|opener| state.mains.contains(opener));
                Ok(Opening::New { label, origin, opener: opener.map(str::to_owned) })
            }
            (None, Some(latest)) => Ok(Opening::Full(latest.to_owned())),
            (None, None) => unreachable!("without a window, every label is free"),
        }
    }
}

/// Opens another window of CreatorCrate that shows `target`, which has to belong to the configured
/// server. `opener` is the label of the window that asks for it, if one does.
///
/// Refuses at once what isn't allowed. The window opens soon after, because this may be called
/// anywhere, also inside of WebView event handlers. It opens next to `opener`. If there are too many
/// already, the one that was used last comes forward.
///
/// Only call this because the user wants it. No script of a page may lead here.
pub fn open_main_window(
    app: &AppHandle,
    target: &Url,
    opener: Option<&str>,
) -> Result<(), OpenRefusal> {
    app.state::<Shell>().admit_main_window(target, opener)?;
    let (target, opener) = (target.clone(), opener.map(str::to_owned));
    let work = app.state::<Lifecycle>().begin();
    on_main_thread(app, move |app| {
        // Much may have changed since. From here on nothing can.
        let _ = open_at_once(app, target, opener.as_deref());
        drop(work);
    });
    Ok(())
}

/// Like [`open_main_window`], but returns whether the new window exists now. If not, there are too many
/// already, or it couldn't be created. Must run on the main thread, outside of WebView event handlers.
pub(super) fn open_at_once(
    app: &AppHandle,
    target: Url,
    opener: Option<&str>,
) -> Result<bool, OpenRefusal> {
    let opening = app.state::<Shell>().admit_main_window(&target, opener);
    match opening.inspect_err(|refusal| note(format_args!("no other window: {refusal:?}")))? {
        Opening::New { label, origin, opener } => {
            note(format_args!("{label} opens, asked for by {opener:?}"));
            let opener = opener.and_then(|opener| app.get_webview_window(&opener));
            if let Err(error) = create(app, &label, &origin, target, true, opener.as_ref()) {
                note(format_args!("{label} couldn't be opened: {error}"));
                return Ok(false);
            }
            stop_waiting_later(app, label);
            Ok(true)
        }
        Opening::Full(label) => {
            note(format_args!("no other window: there are {}", guard::MAX_MAIN_WINDOWS));
            if let Some(window) = app.get_webview_window(&label) {
                bring_forward(&window);
            }
            Ok(false)
        }
    }
}

/// A window that still is empty after a while gets a title bar, so that it can be moved and closed.
fn stop_waiting_later(app: &AppHandle, label: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SLOW_LOAD).await;
        on_main_thread(&app, move |app| {
            if let Some(window) = app.get_webview_window(&label) {
                chrome::server::stop_waiting(&window);
            }
        });
    });
}

/// Gives the window `label` the title that belongs to what it shows when this runs on the main thread.
/// So the latest call always counts. May be called inside of WebView event handlers.
pub(super) fn show_title(app: &AppHandle, label: &str) {
    let label = label.to_owned();
    on_main_thread(app, move |app| {
        let Some(window) = app.get_webview_window(&label) else {
            return;
        };
        let address = window.url().ok();
        let title = app.state::<Shell>().state().mains.title(&label, address.as_ref()).map(str::to_owned);
        if let Some(title) = title
            && window.title().ok().as_ref() != Some(&title)
        {
            let _ = window.set_title(&title);
        }
    });
}

/// Creates the window `label` for pages of `origin`, which shows `target` first, next to `opener` or in
/// the middle of the screen. If it is the first one, it opens as the last one was closed. Must run on the
/// main thread, outside of WebView event handlers. If this fails, there is no window.
pub(super) fn create(
    app: &AppHandle,
    label: &str,
    origin: &InstallOrigin,
    target: Url,
    visible: bool,
    opener: Option<&WebviewWindow>,
) -> tauri::Result<()> {
    let shell = app.state::<Shell>();
    let size = shell.size_to_open(opener.map(WebviewWindow::label));
    let place = match opener {
        Some(opener) => placement::beside(opener, size),
        None => placement::alone(app, size),
    };
    let (width, height) = place.opened();
    // The first one keeps its size even if the screen is too small for that now. All others are what they
    // are.
    let own = if opener.is_some() { WindowSize { width, height, maximized: false } } else { size };
    let shown_later = visible && place.is_shown_later();
    shell.paths.create()?;
    // Before anything can happen to it.
    {
        let mains = &mut shell.state().mains;
        mains.opened(label, origin);
        mains.follow_size(label, Track::new(own, (width, height)));
    }
    let (asked, own_label) = (app.clone(), label.to_owned());
    let main = WebviewWindowBuilder::new(app, label, WebviewUrl::External(target));
    let main = chrome::frameless(main, chrome::Style::Opaque)
        .title(TITLE)
        .min_inner_size(placement::MIN_SIZE.0, placement::MIN_SIZE.1)
        .visible(visible && !shown_later)
        .data_directory(shell.paths.main_profile())
        .initialization_script(shell.settings_entry.script(
            label,
            origin,
            shell.local_settings.offers_mappings(origin),
            shell.dialogs(),
        ))
        // Tauri's handler would send local file paths to the page and break HTML file drops.
        .disable_drag_drop_handler()
        // Companion offers its own saved login, and two password managers would compete.
        .general_autofill_enabled(false)
        .on_navigation(guard::main_may_navigate)
        // No popup ever opens, except for the dialogs in `media` and `detached`. The links that open in
        // another window get one from `open_main_window`.
        .on_new_window(move |target, features| {
            let origin = asked.state::<Shell>().state().origin.clone();
            let features = match media::open(&asked, &own_label, origin.as_ref(), &target, features) {
                Ok(response) => return response,
                Err(features) => features,
            };
            detached::open(&asked, &own_label, origin.as_ref(), &target, features).unwrap_or_else(|| {
                follow_popup(&asked, &own_label, &target);
                NewWindowResponse::Deny
            })
        });
    let built = placement::prepare(main, &place).build();
    let window = built.inspect_err(|_| shell.state().mains.closed(label))?;
    prepare(&window, origin).inspect_err(|_| {
        let _ = window.destroy();
    })?;
    #[cfg(windows)]
    if let Err(error) = placement::apply(&window, &place) {
        note(format_args!("{label} isn't where it should be: {error}"));
    }
    if shown_later {
        bring_forward(&window);
    }
    if visible {
        size::shown(app, label);
    }
    Ok(())
}

/// In the same turn, before the window can report anything.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn prepare(window: &WebviewWindow, origin: &InstallOrigin) -> tauri::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let origin = origin.clone();
        window.with_webview(move |webview| {
            platform::hear_of_every_popup(&webview);
            platform::style_scrollbars(&webview, &origin);
        })?;
    }
    let (app, label) = (window.app_handle().clone(), window.label().to_owned());
    let (sized, own_label) = (app.clone(), label.clone());
    chrome::server::attach(window, move || show_window_state(&app, &label), move || {
        size::changed(&sized, &own_label);
    })?;
    super::replace_context_menus(window, WindowRole::Main)?;
    listen_for_shortcut(window, &[Shortcut::Settings, Shortcut::NewWindow]);
    observe_loads(window)
}

/// Closes all windows whose label is one of `which`, without asking `closing`, and waits until all of
/// them are gone and their labels are free. Returns whether they are.
pub(super) async fn close(
    app: &AppHandle,
    which: impl Fn(&str) -> bool + Send + 'static,
) -> bool {
    let (found, closing) = oneshot::channel();
    on_main_thread(app, move |app| {
        let mut windows = app.webview_windows();
        windows.retain(|label, _| which(label));
        let _ = found.send(windows.keys().cloned().collect());
        // Before the windows that they belong to.
        let (dialogs, others): (Vec<_>, Vec<_>) =
            windows.iter().partition(|(label, _)| detached::is_label(label));
        for (_, window) in dialogs.into_iter().chain(others) {
            let _ = window.destroy();
        }
    });
    match tokio::time::timeout(CLOSE_TIMEOUT, closing).await {
        Ok(Ok(labels)) => wait_until_gone(app, labels).await,
        _ => false,
    }
}

/// Waits until the system has destroyed all of those windows, and Companion has heard of it. Returns
/// whether that has happened in time.
pub(super) async fn wait_until_gone(app: &AppHandle, labels: HashSet<String>) -> bool {
    let exists = |label: &str| {
        app.get_webview_window(label).is_some()
            || app.state::<Shell>().state().mains.contains(label)
            || media::exists(app, label)
    };
    all_gone(labels, exists, CLOSE_TIMEOUT).await
}

/// Waits until none of `labels` exists any more, but not for longer than `limit`.
///
/// This looks again and again, because a window that something else has destroyed a moment ago still
/// is there, but no longer tells anybody who begins to listen now when it is gone.
async fn all_gone(
    labels: HashSet<String>,
    exists: impl Fn(&str) -> bool,
    limit: Duration,
) -> bool {
    let waiting = async {
        while labels.iter().any(|label| exists(label)) {
            tokio::time::sleep(CLOSED_CHECK).await;
        }
    };
    tokio::time::timeout(limit, waiting).await.is_ok()
}

/// What a reset has to close before it may delete the profile of `main`.
pub(super) fn uses_main_profile(label: &str) -> bool {
    guard::is_main_label(label) || detached::is_label(label) || media::is_label(label)
}

#[cfg(test)]
mod tests;
