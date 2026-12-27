//! Reports what happens to the top-level page in `main`, and in the windows of Social Poster,
//! which only use it to refuse every other page.
//!
//! Tauri's own events leave out what Companion needs: which page a navigation came from,
//! whether a server redirected it, its HTTP method and how it ended. Each platform module
//! observes its native WebView directly and exposes the same `observe`. Tauri's navigation
//! handler still decides what `main` may load, except for navigations Companion acts on
//! itself.
//!
//! `on_shortcut` calls back when one of the wanted [`Shortcut`]s is pressed while the WebView has
//! keyboard focus, once until the key is up again. The page never receives that key.
//!
//! `forget_session` clears what `main` left in memory after it closed, if `remember_session`
//! was called for it. Both must run on the main thread. The first calls back with whether
//! nothing is left.
//!
//! `stop_loading` ends the navigation in progress and leaves the page shown as it is.
//!
//! `open_in_browser` asks the operating system to open a web address in the user's browser. It may
//! block. Only `external_links` may call it, which checks the address first.
//!
//! `style_scrollbars` exists on Linux only, where the page alone can't style those of `main` and of
//! the windows of `detached` and `media`. So does `hear_of_every_popup`.
//!
//! `replace_context_menus` replaces every menu of a right click by what a [`MenuOwner`] chooses.
//! `select_all` exists on Linux only, for an item that WebKitGTK doesn't have there.
//!
//! `receive_sent_messages` exists on Windows only. It lets the windows of the calling thread
//! receive what other processes are waiting for them to receive. `is_down` and
//! `primary_button_is_down` exist there only as well. They tell the state of the keyboard and
//! the mouse at this moment. `Com` is COM on the current thread, for as long as the value lives.

use tauri::Url;

use crate::connection::LoadOutcome;
#[cfg(windows)]
use crate::context_menu::Question;
use crate::context_menu::{Action, Plan, Target};
use crate::credentials::Credentials;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{
    forget_session, hear_of_every_popup, observe, on_shortcut, open_in_browser, remember_session,
    replace_context_menus, select_all, stop_loading, style_scrollbars,
};
#[cfg(windows)]
pub use windows::{
    Com, forget_session, is_down, observe, on_shortcut, open_in_browser,
    primary_button_is_down, receive_sent_messages, remember_session, replace_context_menus,
    stop_loading,
};

/// Whoever decides about the menus of a window, see `context_menu`. Called on the main thread, inside
/// of WebView event handlers.
pub trait MenuOwner: 'static {
    /// What has to be known before [`Self::plan`], and the script that asks the page. It evaluates to
    /// a boolean.
    #[cfg(windows)]
    fn question(&self, target: &Target) -> Option<(Question, String)>;
    /// The same for WebKitGTK, which can't wait for the page. Adds what that has told already, and what
    /// WebKitGTK doesn't tell: the page itself, and whether the click was in a frame.
    #[cfg(target_os = "linux")]
    fn complete(&self, target: &mut Target);
    /// The user has pressed a button or a key. Whatever the page has told was about an earlier one.
    #[cfg(target_os = "linux")]
    fn pressed(&self);
    fn plan(&self, target: &Target) -> Plan;
    /// The user has chosen `action` in the menu of `target`.
    fn perform(&self, action: Action, target: &Target);
}

/// Together with Ctrl and no other key like that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortcut {
    /// Ctrl+, shows Companion Settings.
    Settings,
    /// Ctrl+N opens another window.
    NewWindow,
}

/// Events arrive on the main thread, inside a WebView event handler.
pub enum Event {
    /// A page or link is about to be opened, or its server redirected to `target`.
    /// Refused navigations are reported too.
    Requested {
        /// Stays the same across redirects.
        id: u64,
        /// The page shown at this moment.
        document: Option<Url>,
        /// Not parsed, because it may not be a valid URL.
        target: String,
        redirected: bool,
    },
    /// The latest navigation sends a form with POST.
    Submitted { target: Url },
    /// The login form being sent, if [`Observer::may_read_credentials`] allowed reading it.
    /// `None` if it isn't the expected form.
    Credentials(Option<Credentials>),
    /// The server answered navigation `id`, or it failed.
    Ended {
        id: u64,
        url: Option<Url>,
        outcome: LoadOutcome,
    },
    /// The window shows another document from now on, which may still be loading. `None` if it no
    /// longer shows any that works, because the process of the page has ended or hangs.
    Shown {
        document: Option<Url>,
        /// `None` if it isn't known yet. The platform then never knows it at this point.
        status: Option<u16>,
    },
    /// The latest document has been parsed.
    Ready,
}

pub trait Observer: 'static {
    /// Asked before anything else about a top-level navigation. If Companion acts on it,
    /// the WebView has to cancel it, which leaves the page shown as it is.
    fn takes_over(&self, document: Option<&Url>, target: &Url, redirected: bool) -> bool;
    /// Asked before that about a link which the user has clicked in a way that opens it in another
    /// window. If Companion does that, the WebView has to cancel the navigation. Only WebKitGTK asks
    /// this. WebView2 wants to open a popup instead.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn opens_in_window(&self, _document: Option<&Url>, _target: &Url) -> bool {
        false
    }
    fn on_event(&self, event: Event);
    /// Asked before form fields sent from or to `page` are read.
    fn may_read_credentials(&self, page: &Url) -> bool;
}
