//! Remembers how large the user has made the windows of CreatorCrate, and whether the last one was
//! maximized, so that the first window of the next launch opens like that.
//!
//! Every window knows its own size, see [`Track`]. The one that was used last decides what is
//! remembered, see [`State::adopt_window_size`]. That goes into the configuration like everything else
//! there, with `sync_config`: a moment after the last change, and at once when that window closes or
//! Companion ends. Every change has a number, and a save that was put off only counts for the latest
//! one. A reset has a number as well, so nothing can bring the file back afterwards.
//!
//! What a window looks like while it opens isn't what the user wants. So nothing counts before it has
//! settled.

use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, PhysicalSize, WebviewWindow};

use super::super::{Phase, Shell, State, on_main_thread};
use super::Mains;
use crate::chrome;
use crate::config::WindowSize;

/// While the user drags an edge, every step is a change.
const SAVE_AFTER: Duration = Duration::from_millis(400);
/// Another program may have opened the file for a moment, for example a virus scanner.
const SAVE_TRIES: usize = 3;
/// From when a window is shown until it is as it was asked for. Windows does that at once. On Linux, tao
/// only maximizes a window after the desktop has answered for the first time.
const SETTLED_AFTER: Duration = Duration::from_millis(if cfg!(windows) { 100 } else { 500 });

/// How long after the news that a window is maximized its new size may still come, on X11.
const RESIZED_WITHIN: Duration = Duration::from_millis(500);

/// What the system says about a window.
struct Surface {
    visible: bool,
    minimized: bool,
    maximized: bool,
    fullscreen: bool,
    /// The title bar takes away from `size`.
    lowered: bool,
    size: PhysicalSize<u32>,
    scale: f64,
}

impl Surface {
    fn of(window: &WebviewWindow) -> tauri::Result<Self> {
        let (maximized, fullscreen) = enlarged(window);
        Ok(Self {
            visible: window.is_visible()?,
            minimized: window.is_minimized()?,
            maximized: maximized || window.is_maximized()?,
            fullscreen: fullscreen || window.is_fullscreen()?,
            // GTK counts it as a part of the window.
            lowered: cfg!(windows) && chrome::server::has_title_bar(window),
            size: window.inner_size()?,
            scale: window.scale_factor()?,
        })
    }

    fn look(&self) -> Option<WindowSize> {
        if !self.visible || self.minimized || self.fullscreen {
            return None;
        }
        // The window tells its size again when it loses the bar. A maximized one goes back to another size
        // anyway.
        if self.lowered && !self.maximized {
            return None;
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return None;
        }
        // What is out of range becomes the largest number there is, which isn't usable.
        let length = |pixels: u32| (f64::from(pixels) / self.scale).round() as u32;
        let (width, height) = (length(self.size.width), length(self.size.height));
        WindowSize { width, height, maximized: self.maximized }.usable()
    }
}

/// The size that `window` has now, and whether it is maximized. `None` if that says nothing about what
/// the user wants, because nobody sees it, or if the system can't tell. Must run on the main thread.
pub(super) fn look(window: &WebviewWindow) -> Option<WindowSize> {
    Surface::of(window).ok()?.look()
}

/// Whether the desktop has maximized the window, and whether it has put it in full screen. tao only knows
/// of a full screen that it has asked for itself, but every desktop can do that.
#[cfg(target_os = "linux")]
fn enlarged(window: &WebviewWindow) -> (bool, bool) {
    use gtk::gdk::WindowState;
    use gtk::prelude::WidgetExt;

    let window = window.gtk_window().ok().and_then(|window| window.window());
    let state = window.map_or(WindowState::empty(), |window| window.state());
    (state.contains(WindowState::MAXIMIZED), state.contains(WindowState::FULLSCREEN))
}

#[cfg(not(target_os = "linux"))]
fn enlarged(_: &WebviewWindow) -> (bool, bool) {
    (false, false)
}

/// What is known about the size of one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Track {
    /// What is worth remembering of it.
    size: WindowSize,
    /// The size that it had last while it wasn't maximized. That isn't the one above if the window had to
    /// become smaller to fit on the screen, which nobody has asked for.
    live: (u32, u32),
    /// Both sizes as they were before the last change.
    before: Option<Sizes>,
    /// Both sizes that [`Track::observe`] has replaced with `before`, and when.
    replaced: Option<(Sizes, Instant)>,
    /// The size that it had last while it was maximized, until it has another one again.
    full: Option<(u32, u32)>,
    settled: bool,
}

/// The first two fields of [`Track`].
type Sizes = (WindowSize, (u32, u32));

impl Track {
    /// `opened` is the size with which a window was created that should be like `size`.
    pub(super) fn new(size: WindowSize, opened: (u32, u32)) -> Self {
        Self { size, live: opened, before: None, replaced: None, full: None, settled: false }
    }

    pub(super) fn size(&self) -> WindowSize {
        self.size
    }

    /// The window is as the system has opened it. From now on, only the user changes it.
    fn settle(&mut self, look: WindowSize) {
        if self.settled {
            return;
        }
        self.settled = true;
        if look.maximized {
            self.full = Some((look.width, look.height));
        } else {
            self.live = (look.width, look.height);
        }
        self.size.maximized = look.maximized;
    }

    fn observe(&mut self, look: WindowSize) {
        self.observe_at(look, Instant::now());
    }

    /// On X11, a window hears of its new size and of being maximized or restored one after the other. Which
    /// one comes first depends on the desktop.
    fn observe_at(&mut self, look: WindowSize, now: Instant) {
        if !self.settled {
            return;
        }
        self.size.maximized = look.maximized;
        let live = (look.width, look.height);
        let replaced = self
            .replaced
            .filter(|(_, at)| now.saturating_duration_since(*at) < RESIZED_WITHIN)
            .map(|(sizes, _)| sizes);
        if look.maximized {
            self.full = Some(live);
            if live == self.live
                && let Some(before) = self.before.take()
            {
                // This is the size of a maximized window if that came first. Then it wasn't one to go back to.
                self.replaced = Some(((self.size, self.live), now));
                self.go_back_to(before);
            } else if let Some(sizes) = replaced
                && live != sizes.1
            {
                // It wasn't, because that only comes now.
                self.replaced = None;
                self.go_back_to(sizes);
            }
            return;
        }
        self.replaced = None;
        if let Some(sizes) = replaced
            && live == sizes.1
        {
            // It was maximized for no more than a moment.
            self.go_back_to(sizes);
        } else if self.full == Some(live) {
            // Restored, but its size only follows.
            return;
        } else if live != self.live {
            self.before = Some((self.size, self.live));
            self.live = live;
            (self.size.width, self.size.height) = live;
        }
        self.full = None;
    }

    fn go_back_to(&mut self, (size, live): Sizes) {
        (self.size.width, self.size.height, self.live) = (size.width, size.height, live);
    }
}

impl Mains {
    fn track(&mut self, label: &str) -> Option<&mut Track> {
        self.get_mut(label).map(|main| &mut main.track)
    }

    /// Of the window that was used last, once it has settled.
    fn owned_size(&self) -> Option<WindowSize> {
        self.open.last().filter(|main| main.track.settled).map(|main| main.track.size)
    }
}

impl State {
    /// The window that was used last decides, while CreatorCrate is shown. Returns the number of the change
    /// if that makes a difference.
    fn adopt_window_size(&mut self) -> Option<u64> {
        if !matches!(self.phase, Phase::Connected) {
            return None;
        }
        let size = self.mains.owned_size()?;
        // Until the user has changed something, there is nothing to remember.
        if size == self.main_window.unwrap_or(WindowSize::DEFAULT) {
            return None;
        }
        self.main_window = Some(size);
        self.size_revision += 1;
        Some(self.size_revision)
    }
}

impl Shell {
    /// How the next window has to open. The first one is like the last one of the previous launch. All
    /// others get the size of `opener` and are never maximized.
    pub(super) fn size_to_open(&self, opener: Option<&str>) -> WindowSize {
        let state = self.state();
        let remembered = state.main_window.unwrap_or(WindowSize::DEFAULT);
        let size = opener
            .and_then(|opener| state.mains.get(opener))
            .map_or(remembered, |opener| opener.track.size());
        let is_first = opener.is_none() && state.mains.latest().is_none();
        WindowSize { maximized: size.maximized && is_first, ..size }
    }

    fn window_looks(&self, label: &str, look: WindowSize) -> Option<u64> {
        let state = &mut *self.state();
        state.mains.track(label)?.observe(look);
        state.adopt_window_size()
    }

    fn window_settles(&self, label: &str, look: WindowSize) -> Option<u64> {
        let state = &mut *self.state();
        state.mains.track(label)?.settle(look);
        state.adopt_window_size()
    }

    fn has_settled(&self, label: &str) -> bool {
        self.state().mains.get(label).is_none_or(|main| main.track.settled)
    }

    fn window_focused(&self, label: &str) -> Option<u64> {
        let state = &mut *self.state();
        state.mains.focused(label);
        state.adopt_window_size()
    }

    /// The window `label` closes. If it is the one that decides, nothing may wait any longer.
    fn window_closes(&self, label: &str, look: Option<WindowSize>) {
        if let Some(look) = look {
            self.window_looks(label, look);
        }
        let is_owner = {
            let state = &mut *self.state();
            state.adopt_window_size();
            state.mains.latest() == Some(label)
        };
        if is_owner {
            self.save_window_size();
        }
    }

    /// `None` if something has changed since `revision`, which then has a save of its own. Otherwise whether
    /// the file is up to date now. May block.
    fn save_window_size_of(&self, revision: u64) -> Option<bool> {
        let saved = {
            let state = &mut *self.state();
            if state.size_revision != revision {
                return None;
            }
            self.sync_config(state)
        };
        self.saved_login_changed();
        Some(saved)
    }

    /// At once. May block.
    pub(in crate::shell) fn save_window_size(&self) {
        self.sync_config(&mut self.state());
        self.saved_login_changed();
    }
}

fn save_later(app: &AppHandle, revision: Option<u64>) {
    let Some(revision) = revision else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        for _ in 0..SAVE_TRIES {
            tokio::time::sleep(SAVE_AFTER).await;
            let app = app.clone();
            let save = move || app.state::<Shell>().save_window_size_of(revision);
            if !matches!(tauri::async_runtime::spawn_blocking(save).await, Ok(Some(false))) {
                return;
            }
        }
    });
}

/// The window `label` may have another size, or be maximized or restored. Runs inside of window events.
pub(super) fn changed(app: &AppHandle, label: &str) {
    if let Some(look) = app.get_webview_window(label).as_ref().and_then(look) {
        save_later(app, app.state::<Shell>().window_looks(label, look));
    }
}

/// The user sees the window `label` from now on. May be called again for one that they saw before.
pub(in crate::shell) fn shown(app: &AppHandle, label: &str) {
    let (app, label) = (app.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SETTLED_AFTER).await;
        on_main_thread(&app, move |app| {
            if let Some(look) = app.get_webview_window(&label).as_ref().and_then(look) {
                save_later(app, app.state::<Shell>().window_settles(&label, look));
            }
        });
    });
}

/// The user has turned to the window `label`.
pub(in crate::shell) fn focused(app: &AppHandle, label: &str) {
    save_later(app, app.state::<Shell>().window_focused(label));
    // It may have been minimized or covered since it opened.
    if !app.state::<Shell>().has_settled(label) {
        shown(app, label);
    }
}

/// The window `label` is about to close. Runs inside of window events.
pub(in crate::shell) fn closes(app: &AppHandle, label: &str) {
    let look = app.get_webview_window(label).as_ref().and_then(look);
    app.state::<Shell>().window_closes(label, look);
}

#[cfg(test)]
mod tests;
