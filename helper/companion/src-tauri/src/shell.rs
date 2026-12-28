//! Window management and the connection to the configured server.
//!
//! Either CreatorCrate or `setup` is visible, never both, next to any number of windows of Social
//! Poster, which `social::window` manages. CreatorCrate can have several windows, see [`windows`].
//! What is said about `main` holds for each of them. They are only hidden during recovery,
//! because closing the last WebView would end CreatorCrate's session cookies. They are replaced when
//! the install URL changes.
//!
//! A launch for a link opens neither of them. `lifecycle` keeps Companion running until the link
//! has been dealt with, and [`exiting`] is the only place where Companion decides to end.
//!
//! Companion Settings is a part of both: `settings_entry` adds it to CreatorCrate's pages in
//! `main`, and `setup` contains it during recovery.
//!
//! A reset closes `main`, removes what it stored and starts over with `setup`, which also
//! shows the progress. Until it has succeeded only `setup` can be open, even after a restart.

mod context_menu;
mod dialogs;
mod media;
mod saved_login;
mod windows;

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, ExitRequestApi, Manager, Url, UserAttentionType, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tokio::sync::oneshot;

use crate::activation::{self, Activation, Activations, Kind, Rejection, Source};
use crate::alert::Alerts;
use crate::chrome::{self, geometry::Page};
use crate::config::{self, Config, Loaded, WindowSize};
use crate::connection::{
    LoadFailure, LoadOutcome, Reaction, react_while_connected, react_while_connecting,
};
use crate::context_menu::WindowRole;
use crate::credentials::Credentials;
use crate::detached;
use crate::diagnostics::note;
use crate::dispatch;
use crate::external_links::{ExternalLink, ExternalLinks};
use crate::guard::{self, SETUP};
use crate::lifecycle::{Lifecycle, Verdict, Work};
use crate::local_settings::{HandlerView, LocalSettings, Task};
use crate::login::{self, SavedLogin};
use crate::open_locally::OpenLocally;
use crate::open_locally::failure::{Failure, Notice};
use crate::open_locally::handler::HandlerStatus;
use crate::open_locally::request::LinkError;
use crate::origin::InstallOrigin;
use crate::paths::Paths;
use crate::platform::{self, Event, Shortcut};
use crate::reset::{self, Leftover, SignOut, VaultTarget};
use crate::settings_entry::{Message, Request, SavedLoginAction, SettingsEntry};
use crate::social::poster::SocialPoster;
use crate::social::trust::TrustStore;
use crate::vault::{Vault, VaultError};
pub use saved_login::ActionResult;
pub use context_menu::replace_context_menus;
pub use dialogs::{DialogsState, DialogsView};
pub use media::{
    follow_media_link, hears_from_media, media_ending_script, media_script, media_title,
    takes_over_from_media,
};
use saved_login::Notifier;
pub use saved_login::SavedLoginView;
#[cfg(test)]
pub use saved_login::{SavedLoginError, SavedLoginSnapshot};
use windows::popup::Popup;
use windows::{Mains, open_main_window};

pub const TITLE: &str = "CreatorCrate Companion";
/// A host that drops packets can keep the WebView waiting for minutes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the first page may take before its still empty window gets a title bar.
const SLOW_LOAD: Duration = Duration::from_secs(2);
/// For a window to close and for WebKitGTK to clear its session. Both usually take
/// milliseconds.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// For Social Poster to tell the server that its sessions are cancelled, and to close files.
const SOCIAL_TIMEOUT: Duration = Duration::from_secs(5);
/// Tells whether the page wants an answer before anything else. The page may lie, but that only decides
/// whether Ctrl+N works in it.
const HAS_QUESTION: &str = "document.querySelector('dialog:modal') !== null";

pub struct Shell {
    paths: Paths,
    settings_entry: SettingsEntry,
    local_settings: LocalSettings,
    state: Mutex<State>,
    vault: Vault,
    /// See `saved_login` for the order in which these are locked.
    gate: Mutex<()>,
    notifier: Mutex<Notifier>,
}

struct State {
    origin: Option<InstallOrigin>,
    config_unusable: bool,
    failure: Option<LoadFailure>,
    phase: Phase,
    login: SavedLogin,
    /// The servers for which the vault may contain a login.
    saved_logins: Vec<InstallOrigin>,
    /// Changes with the origin, so that what was begun for another one can be told.
    epoch: u64,
    /// What the configuration file contains.
    on_disk: Option<Config>,
    config_unsaved: bool,
    /// Whether [`Paths::login_pause`] exists.
    pause_noted: bool,
    /// What the current reset, or the one that is unfinished, has to delete from the vault.
    reset_targets: Vec<VaultTarget>,
    /// See [`reset::Unfinished`]. As long as this is so, that reset can't finish.
    marker_unusable: bool,
    mains: Mains,
    /// How the first window of the next launch opens, see [`windows::size`]. `None` until the user has
    /// changed something.
    main_window: Option<WindowSize>,
    /// Counts the changes of the size, and every reset. What was put off for an older one is void.
    size_revision: u64,
    /// See [`dialogs`].
    detached_dialogs_enabled: bool,
    /// Counts its changes.
    dialogs_revision: u64,
    /// How many connection attempts there have been.
    attempts: u64,
    link_failure: Option<LinkFailure>,
    link_failures: u64,
}

/// The latest link that didn't work, until `main` has shown it.
struct LinkFailure {
    id: u64,
    notice: Notice,
    /// Another app followed the link, so the window that shows this has to come forward.
    external: bool,
    /// Then `main` doesn't have to repeat it.
    seen_in_setup: bool,
}

enum Phase {
    /// Setup or recovery is waiting for the user.
    Idle,
    Connecting(Pending),
    Connected,
    Resetting,
    /// The last reset left something behind, so `main` must not open.
    ResetUnfinished(Vec<Leftover>),
}

/// The connection attempt under way.
struct Pending {
    /// Tells it from every other attempt, see [`State::attempts`].
    id: u64,
    /// The window that has been told to load the server for this attempt. What it reports before
    /// that belongs to an older one, and what the others report has nothing to do with it.
    window: Option<String>,
    /// Dropping it abandons the attempt.
    sender: oneshot::Sender<Result<(), LoadFailure>>,
}

/// How everything went that a reset has to do before it deletes files.
struct Ended {
    /// All sessions of Social Poster are over and all its windows are gone.
    social_poster: bool,
    /// The same for `main` and what its WebView kept in memory.
    session: bool,
    saved_logins: Result<(), VaultError>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConnectError {
    NotConfigured,
    Busy,
    Resetting,
    Failed(LoadFailure),
}

/// Nothing else may be changed until the reset is complete.
#[derive(Debug, PartialEq, Eq)]
pub struct ResetInProgress;

#[derive(Debug, PartialEq, Eq)]
pub enum ResetError {
    Busy,
    /// Nothing was changed.
    NotStarted,
    /// See [`SetupState::leftovers`].
    Unfinished,
}

impl ResetError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Busy => "Companion is already being reset.",
            Self::NotStarted => {
                "The reset couldn’t start, so nothing was changed. Make sure that Companion may write to its data folder, then try again."
            }
            Self::Unfinished => "The reset isn’t finished.",
        }
    }
}

/// What the task that connects needs. The attempt may be over at any time, and another one
/// under way.
#[derive(Debug)]
struct Attempt {
    /// See [`Pending::id`].
    id: u64,
    /// The server to connect to.
    origin: InstallOrigin,
    /// Tells how it went, or closes if nobody waits for that any more.
    receiver: oneshot::Receiver<Result<(), LoadFailure>>,
}

/// What this process was launched for.
#[derive(Debug, PartialEq, Eq)]
enum Launch {
    /// First the last reset has to be finished, whatever else the launch was meant for.
    Reset,
    /// Neither `main` nor `setup` opens. Companion ends once the link has been dealt with.
    Link(Result<Activation, Rejection>),
    Ordinary,
}

/// The window that an ordinary launch leads to.
#[derive(Debug)]
enum Home {
    /// `main`, or recovery if the connection fails.
    Main(Attempt),
    /// Without an install URL, or for a reset that is unfinished.
    Setup,
    /// An attempt to connect is under way and leads to a window by itself.
    Soon,
}

/// Who tells the user that a link didn't work.
#[derive(Debug, PartialEq, Eq)]
enum FailureRoute {
    /// `main` or `setup`, now or once it can.
    Window,
    /// The operating system, because neither is open.
    Alert,
    /// Companion is being reset.
    Nobody,
}

pub struct SetupState {
    pub origin: Option<InstallOrigin>,
    pub config_unusable: bool,
    pub failure: Option<LoadFailure>,
    pub resetting: bool,
    /// What the last reset couldn't remove and where that is, or `None` if it succeeded.
    pub leftovers: Option<Vec<(Leftover, Option<PathBuf>)>>,
    /// There is no install URL, and yet there is something to reset. With an install URL,
    /// Companion Settings always offers that.
    pub resettable: bool,
}

/// Tells the page in `setup` about something it didn't start itself.
#[derive(Clone, Copy)]
enum SetupEvent {
    /// Its state has to be loaded again.
    Changed,
    /// The user pressed the shortcut for Companion Settings.
    SettingsRequested,
    /// An Open locally link didn't work. Nothing else has changed.
    LinkFailed,
    /// There may be something to reset now, or nothing any more.
    LocalStateChanged,
}

impl SetupEvent {
    fn script(self) -> &'static str {
        match self {
            Self::Changed => "window.dispatchEvent(new Event('companion:changed'))",
            Self::SettingsRequested => "window.dispatchEvent(new Event('companion:settings'))",
            Self::LinkFailed => "window.dispatchEvent(new Event('companion:link-failed'))",
            Self::LocalStateChanged => "window.dispatchEvent(new Event('companion:local-state'))",
        }
    }
}

impl Shell {
    pub fn new(paths: Paths, vault: Vault) -> Self {
        // `start` continues the reset, and what it left behind must not be used.
        let resetting = reset::is_unfinished(&paths);
        let loaded = if resetting {
            Loaded::Missing
        } else {
            config::load(&paths.config_file())
        };
        let (reset_targets, marker_unusable) = if resetting {
            let unfinished = reset::unfinished(&paths);
            if !unfinished.marker_unusable {
                // The configuration may be deleted before the vault can be used.
                let _ = reset::mark(&paths, &unfinished.targets);
            }
            (unfinished.targets, unfinished.marker_unusable)
        } else {
            (Vec::new(), false)
        };
        let pause_noted = !resetting && saved_login::is_pause_noted(&paths);
        let (config, config_unusable) = match loaded {
            Loaded::Configured(config) => (Some(config), false),
            Loaded::Missing => (None, false),
            Loaded::Unusable => (None, true),
        };
        let shell = Self {
            paths,
            settings_entry: SettingsEntry::new(),
            local_settings: LocalSettings::from_environment(),
            vault,
            gate: Mutex::default(),
            notifier: Mutex::default(),
            state: Mutex::new(State {
                origin: config.as_ref().map(|config| config.origin.clone()),
                config_unusable,
                failure: None,
                phase: if resetting {
                    Phase::Resetting
                } else {
                    Phase::Idle
                },
                login: SavedLogin::new(
                    pause_noted || config.as_ref().is_some_and(|config| config.auto_login_paused),
                ),
                saved_logins: config
                    .as_ref()
                    .map(|config| config.saved_logins.clone())
                    .unwrap_or_default(),
                epoch: 0,
                main_window: config.as_ref().and_then(|config| config.main_window),
                size_revision: 0,
                detached_dialogs_enabled: config
                    .as_ref()
                    .is_none_or(|config| config.detached_dialogs_enabled),
                dialogs_revision: 0,
                on_disk: config,
                config_unsaved: false,
                pause_noted,
                reset_targets,
                marker_unusable,
                mains: Mains::default(),
                attempts: 0,
                link_failure: None,
                link_failures: 0,
            }),
        };
        // Catches up on a logout that the last run could only note.
        shell.sync_config(&mut shell.state());
        shell
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn setup_state(&self) -> SetupState {
        let state = self.state();
        let with_path = |leftover: &Leftover| (*leftover, leftover.path(&self.paths));
        let first_launch = state.origin.is_none() && matches!(state.phase, Phase::Idle);
        let mut setup = SetupState {
            origin: state.origin.clone(),
            config_unusable: state.config_unusable,
            failure: state.failure,
            resetting: matches!(state.phase, Phase::Resetting),
            leftovers: match &state.phase {
                Phase::ResetUnfinished(leftovers) => {
                    Some(leftovers.iter().map(with_path).collect())
                }
                _ => None,
            },
            resettable: false,
        };
        drop(state);
        setup.resettable = first_launch && reset::has_local_state(&self.paths);
        setup
    }

    /// Which app opens the links of `kind`, for `setup`, which also exists without a server. With
    /// `seen` Companion becomes that app first, if the current one still is what the user saw.
    /// Does nothing during a reset or while one is unfinished. May block.
    pub fn browser_link(
        &self,
        kind: Kind,
        seen: Option<HandlerStatus>,
    ) -> Result<HandlerView, ResetInProgress> {
        self.local_settings.handler_in_setup(kind, seen, || {
            let state = self.state();
            match state.phase {
                Phase::Resetting | Phase::ResetUnfinished(_) => Err(ResetInProgress),
                _ => Ok(state.origin.clone()),
            }
        })
    }

    pub fn save_origin(&self, origin: InstallOrigin) -> std::io::Result<()> {
        let mut state = self.state();
        if matches!(state.phase, Phase::Resetting | Phase::ResetUnfinished(_)) {
            return Err(std::io::ErrorKind::ResourceBusy.into());
        }
        let changed = state.origin.as_ref() != Some(&origin);
        let paused = if changed {
            // Whether the user had logged out of an earlier server isn't known any more. If
            // the configuration was lost, the noted logout may have been from this one.
            state.saved_logins.contains(&origin) || (state.origin.is_none() && state.pause_noted)
        } else {
            state.login.is_paused()
        };
        let config = Config {
            origin: origin.clone(),
            auto_login_paused: paused,
            saved_logins: state.saved_logins.clone(),
            main_window: state.main_window,
            detached_dialogs_enabled: state.detached_dialogs_enabled,
        };
        config::save(&self.paths.config_file(), &config)?;
        if changed {
            state.login = SavedLogin::new(paused);
            state.epoch += 1;
        }
        state.on_disk = Some(config);
        state.config_unsaved = false;
        self.remove_pause_note(&mut state);
        state.origin = Some(origin);
        state.config_unusable = false;
        drop(state);
        self.saved_login_changed();
        Ok(())
    }

    fn launch(&self, arguments: &[String]) -> Launch {
        // Links are refused then, including one this launch was meant for.
        if matches!(self.state().phase, Phase::Resetting) {
            return Launch::Reset;
        }
        match activation::from_arguments(arguments) {
            None => Launch::Ordinary,
            Some(Err(rejection @ Rejection::UnsupportedScheme)) => {
                note(format_args!("link from {:?} refused: {rejection:?}", Source::Startup));
                Launch::Ordinary
            }
            Some(link) => Launch::Link(link),
        }
    }

    /// Reserves the connection attempt if this leads to `main`.
    fn home(&self) -> Home {
        match self.begin_connecting() {
            Ok(attempt) => Home::Main(attempt),
            Err(ConnectError::Busy) => Home::Soon,
            Err(_) => Home::Setup,
        }
    }

    /// `open` says whether `main` or `setup` is. Then the failure is recorded for it.
    fn route_link_failure(&self, notice: Notice, external: bool, open: bool) -> FailureRoute {
        if !open {
            let state = self.state();
            return match state.phase {
                Phase::Resetting | Phase::ResetUnfinished(_) => FailureRoute::Nobody,
                _ => FailureRoute::Alert,
            };
        }
        if self.record_link_failure(notice, external) {
            FailureRoute::Window
        } else {
            FailureRoute::Nobody
        }
    }

    /// Returns whether there is something to show now or later. A new failure replaces one
    /// that hasn't been shown yet.
    fn record_link_failure(&self, notice: Notice, external: bool) -> bool {
        let mut state = self.state();
        if matches!(state.phase, Phase::Resetting | Phase::ResetUnfinished(_)) {
            return false;
        }
        state.link_failures += 1;
        state.link_failure = Some(LinkFailure {
            id: state.link_failures,
            notice,
            external,
            seen_in_setup: false,
        });
        true
    }

    /// The failure to show in `main`, once, if CreatorCrate is open there, and whether `main`
    /// has to come forward for it. `document` is the page in it.
    fn link_failure_for_main(
        &self,
        document: Option<&Url>,
    ) -> Option<(InstallOrigin, Notice, bool)> {
        let mut state = self.state();
        let origin = state.origin.clone()?;
        if !matches!(state.phase, Phase::Connected)
            || !document.is_some_and(|document| origin.is_origin_of(document))
        {
            return None;
        }
        let failure = state.link_failure.take()?;
        (!failure.seen_in_setup).then_some((origin, failure.notice, failure.external))
    }

    /// The failure to show in `setup` while that is the window in use. Stays the same until
    /// the next failure or until CreatorCrate opens.
    pub fn link_failure_for_setup(&self) -> Option<(u64, Notice)> {
        let mut state = self.state();
        if !matches!(state.phase, Phase::Idle) {
            return None;
        }
        let failure = state.link_failure.as_mut()?;
        failure.seen_in_setup = true;
        Some((failure.id, failure.notice))
    }

    /// Whether `setup`, if it is the window in use, has to come forward for the latest
    /// failure. Only once for each.
    fn setup_comes_forward(&self) -> bool {
        let mut state = self.state();
        matches!(state.phase, Phase::Idle)
            && state
                .link_failure
                .as_mut()
                .is_some_and(|failure| std::mem::take(&mut failure.external))
    }

    /// Reserves the only connection attempt. Every way to open `main` goes through here.
    fn begin_connecting(&self) -> Result<Attempt, ConnectError> {
        let mut state = self.state();
        match state.phase {
            Phase::Connecting(_) => return Err(ConnectError::Busy),
            Phase::Resetting | Phase::ResetUnfinished(_) => return Err(ConnectError::Resetting),
            Phase::Idle | Phase::Connected => {}
        }
        // The files decide, whatever this process believes about them.
        if reset::is_unfinished(&self.paths) {
            return Err(ConnectError::Resetting);
        }
        let origin = state.origin.clone().ok_or(ConnectError::NotConfigured)?;
        let (sender, receiver) = oneshot::channel();
        state.attempts += 1;
        let id = state.attempts;
        state.phase = Phase::Connecting(Pending {
            id,
            window: None,
            sender,
        });
        // The window may be a new one, which numbers its navigations from the start.
        state.login.abandon();
        drop(state);
        self.saved_login_changed();
        Ok(Attempt {
            id,
            origin,
            receiver,
        })
    }

    /// Returns the window that has to load the server for the attempt `id`, which may not exist yet.
    /// If there is none, that attempt is over, even if another one is under way.
    fn begin_loading(&self, id: u64) -> Option<String> {
        let state = &mut *self.state();
        let Phase::Connecting(pending) = &mut state.phase else {
            return None;
        };
        if pending.id != id {
            return None;
        }
        pending.window = state.mains.to_connect();
        pending.window.clone()
    }

    /// The attempt that a window is loading the server for, and that window.
    fn loading(&self) -> Option<(u64, String)> {
        match &self.state().phase {
            Phase::Connecting(pending) => Some((pending.id, pending.window.clone()?)),
            _ => None,
        }
    }

    /// The user has closed the window that showed the connection attempt. That isn't a failure,
    /// and no window may follow. Returns whether there was an attempt.
    fn abandon_connecting(&self) -> bool {
        let mut state = self.state();
        if !matches!(state.phase, Phase::Connecting(_)) {
            return false;
        }
        state.phase = Phase::Idle;
        state.login.abandon();
        drop(state);
        self.saved_login_changed();
        true
    }

    /// Ends the connection attempt `id`. Returns whether it still was under way.
    fn end_connecting(&self, id: u64, result: Result<(), LoadFailure>) -> bool {
        let mut state = self.state();
        if !matches!(&state.phase, Phase::Connecting(pending) if pending.id == id) {
            return false;
        }
        let before = match result {
            Ok(()) => {
                state.failure = None;
                std::mem::replace(&mut state.phase, Phase::Connected)
            }
            Err(failure) => state.recover(failure),
        };
        if let Phase::Connecting(pending) = before {
            if let Some(window) = &pending.window {
                state.mains.set_failed(window, result.is_err());
            }
            let _ = pending.sender.send(result);
        }
        drop(state);
        self.saved_login_changed();
        true
    }

    /// A page in `window` has loaded or failed, which isn't about a connection attempt. Returns
    /// whether recovery begins, for all windows: they show the same server.
    fn load_ended(&self, window: &str, url: Option<&Url>, outcome: LoadOutcome) -> bool {
        let mut state = self.state();
        let on_configured_host = match (&state.origin, url) {
            (Some(origin), Some(url)) => origin.same_host(url),
            _ => true,
        };
        let Reaction::Fail(failure) = react_while_connected(outcome, on_configured_host) else {
            if matches!(outcome, LoadOutcome::Responded(_)) {
                state.mains.set_failed(window, false);
            }
            return false;
        };
        // Also if another one has begun recovery already, which hides this one with the others.
        state.mains.set_failed(window, true);
        if !matches!(state.phase, Phase::Connected) {
            return false;
        }
        state.recover(failure);
        drop(state);
        self.saved_login_changed();
        true
    }

    /// Stops everything a reset has to be protected from: connection attempts, links, logins
    /// and, because they all need an origin, every way to open Companion Settings or trust a
    /// page.
    ///
    /// Returns the origin if CreatorCrate was connected.
    fn begin_reset(
        &self,
        activations: &Activations,
    ) -> Result<Option<InstallOrigin>, ResetError> {
        let mut state = self.state();
        let retrying = match state.phase {
            Phase::Resetting => return Err(ResetError::Busy),
            Phase::ResetUnfinished(_) => true,
            _ => false,
        };
        let unfinished = reset::unfinished(&self.paths);
        let mut targets = state.reset_targets.clone();
        if retrying {
            reset::add_targets(&mut targets, unfinished.targets);
        }
        if let Some(config) = state.config() {
            reset::add_targets(&mut targets, reset::vault_targets_of(&config));
        }
        // The marker of the reset that is repeated serves as well as a new one.
        let marked = if unfinished.marker_unusable {
            retrying
        } else {
            reset::mark(&self.paths, &targets).is_ok()
                || (retrying && reset::is_unfinished(&self.paths))
        };
        if !marked {
            // After an earlier attempt it would be wrong to say that nothing was changed.
            return Err(if retrying {
                ResetError::Unfinished
            } else {
                ResetError::NotStarted
            });
        }
        let before = std::mem::replace(&mut state.phase, Phase::Resetting);
        activations.block();
        state.failure = None;
        state.link_failure = None;
        state.config_unusable = false;
        // Wipes what the old one held.
        state.login = SavedLogin::default();
        state.saved_logins.clear();
        state.epoch += 1;
        state.on_disk = None;
        state.config_unsaved = false;
        // The reset deletes the file.
        state.pause_noted = false;
        // Neither may a save that was put off write it again, nor may the next server get what the user
        // has preferred so far.
        state.main_window = None;
        state.size_revision += 1;
        state.detached_dialogs_enabled = true;
        state.dialogs_revision += 1;
        state.reset_targets = targets;
        state.marker_unusable = unfinished.marker_unusable;
        let origin = state.origin.take();
        drop(state);
        self.saved_login_changed();
        Ok(origin.filter(|_| matches!(before, Phase::Connected)))
    }

    /// The part of a reset that needs no windows: deletes the files and ends the reset. Returns
    /// whether it is complete.
    async fn conclude_reset(
        &self,
        activations: &Activations,
        patience: Duration,
        ended: Ended,
    ) -> bool {
        let mut leftovers = reset::remove_local_state(&self.paths, patience).await;
        if !ended.session {
            leftovers.push(Leftover::Session);
        }
        if !ended.social_poster {
            leftovers.push(Leftover::SocialPoster);
        }
        if let Err(error) = ended.saved_logins {
            leftovers.push(Leftover::SavedLogin(error));
        }
        self.end_reset(activations, leftovers)
    }

    /// Ends the reset. Only if nothing is left can Companion be set up again.
    fn end_reset(&self, activations: &Activations, mut leftovers: Vec<Leftover>) -> bool {
        // Here, so that nothing can delete a marker that nobody understood.
        if self.state().marker_unusable {
            leftovers.push(Leftover::LoginRecord);
        }
        if leftovers.is_empty() && reset::unmark(&self.paths).is_err() {
            leftovers.push(Leftover::Marker);
        }
        note(format_args!("reset: left behind: {leftovers:?}"));
        let mut state = self.state();
        if !leftovers.is_empty() {
            state.phase = Phase::ResetUnfinished(leftovers);
            return false;
        }
        state.phase = Phase::Idle;
        state.reset_targets.clear();
        activations.restart();
        true
    }

    /// The window `label` of CreatorCrate is gone. Returns whether the caller has to call
    /// [`read_vault`], because another login page only waited for the one in that window.
    fn main_closed(&self, label: &str) -> bool {
        let last = {
            let mains = &mut self.state().mains;
            mains.closed(label);
            mains.latest().is_none()
        };
        // After the last one, nothing waits for the vault. Nobody could answer an offer any more, and
        // Social Poster may keep Companion running for hours.
        self.update_login(|login, _| if last { login.abandon() } else { login.window_closed(label) }).1
    }
}

impl State {
    /// `main` gets hidden, and what its page was doing no longer counts. Returns the phase
    /// before.
    fn recover(&mut self, failure: LoadFailure) -> Phase {
        self.failure = Some(failure);
        self.login.abandon();
        std::mem::replace(&mut self.phase, Phase::Idle)
    }
}

/// Opens the first window or acts on the link in `arguments`. Must run on the main thread.
pub fn start(app: &AppHandle, arguments: &[String]) -> tauri::Result<()> {
    let lifecycle = app.state::<Lifecycle>();
    let starting = lifecycle.begin();
    match app.state::<Shell>().launch(arguments) {
        Launch::Reset => {
            app.state::<Activations>().block();
            let (app, work) = (app.clone(), lifecycle.begin());
            tauri::async_runtime::spawn(async move {
                let _ = finish_reset(&app, reset::LAUNCH_PATIENCE).await;
                drop(work);
            });
        }
        Launch::Link(link) => {
            dispatch::open(app);
            dispatch::deliver(app, Source::Startup, link);
        }
        Launch::Ordinary => {
            dispatch::open(app);
            show_home(app, lifecycle.begin())?;
        }
    }
    for arguments in lifecycle.started() {
        relaunched(app, &arguments);
    }
    drop(starting);
    Ok(())
}

/// Opens the window that an ordinary launch leads to, or brings the one forward that has opened
/// meanwhile. `work` ends once there is one. Must run on the main thread, outside of WebView event
/// handlers.
fn show_home(app: &AppHandle, work: Work) -> tauri::Result<()> {
    let shell = app.state::<Shell>();
    if let Some(window) = visible_window(app) {
        bring_forward(&window);
        return Ok(());
    }
    // `closing` abandons an attempt together with its window. This is for a window that is gone
    // without that. An attempt that isn't loading yet still gets its window.
    if shell.loading().is_some() && !has_main_or_setup(app) {
        shell.abandon_connecting();
    }
    match shell.home() {
        Home::Main(attempt) => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = finish_connecting(&app, attempt, Some(work)).await;
            });
        }
        Home::Setup => {
            if app.get_webview_window(SETUP).is_none() {
                open_setup(app)?;
            }
            show_setup(app);
        }
        Home::Soon => {}
    }
    Ok(())
}

/// Loads the configured server in `main` and shows whichever window matches the result. Only for
/// `setup`, which stays open meanwhile.
pub async fn connect(app: &AppHandle) -> Result<(), ConnectError> {
    let attempt = app.state::<Shell>().begin_connecting()?;
    finish_connecting(app, attempt, None).await
}

/// `opening` keeps Companion running until there is a window. From then on closing that window
/// ends Companion, even if it is still loading.
async fn finish_connecting(
    app: &AppHandle,
    attempt: Attempt,
    opening: Option<Work>,
) -> Result<(), ConnectError> {
    let Attempt {
        id,
        origin,
        mut receiver,
    } = attempt;
    if origin.is_https() {
        // Companion Settings shows whether there is a login.
        update_login(app, |login, _| login.want_vault());
    }

    close_outdated_mains(app, &origin).await;
    on_main_thread(app, move |app| {
        // The user or a reset may have ended the attempt since. A reset closes `main` on this
        // thread, so it also catches a window that is being created right now.
        if let Some(label) = app.state::<Shell>().begin_loading(id)
            && let Err(error) = load_main(app, &label, &origin)
        {
            note(format_args!("{label} couldn't be opened: {error}"));
            settle(app, id, Err(LoadFailure::Unexpected));
            show_current(app);
        }
        drop(opening);
    });
    let slow = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SLOW_LOAD).await;
        on_main_thread(&slow, move |app| {
            if let Some((loading, label)) = app.state::<Shell>().loading()
                && loading == id
                && let Some(main) = app.get_webview_window(&label)
            {
                chrome::server::stop_waiting(&main);
            }
        });
    });

    let result = match tokio::time::timeout(CONNECT_TIMEOUT, &mut receiver).await {
        Ok(Ok(result)) => result,
        // Whoever abandoned the attempt decides which window there is, if any.
        Ok(Err(_)) => return Err(ConnectError::Failed(LoadFailure::Unexpected)),
        Err(_) => {
            settle(app, id, Err(LoadFailure::TimedOut));
            on_main_thread(app, stop_hidden_load);
            // A result that arrived just before the time limit still counts.
            receiver
                .try_recv()
                .unwrap_or(Err(LoadFailure::TimedOut))
        }
    };
    on_main_thread(app, |app| {
        // If the user has closed it, Companion only runs for other things, and no window may
        // appear by itself.
        if has_main_or_setup(app) {
            show_current(app);
        }
    });
    result.map_err(ConnectError::Failed)
}

/// The page could otherwise still arrive in the hidden window. Does nothing if CreatorCrate is
/// open after all, or if the user has already tried again.
fn stop_hidden_load(app: &AppHandle) {
    let failed = {
        let state = &*app.state::<Shell>();
        let state = state.state();
        if matches!(state.phase, Phase::Idle) { state.mains.failed() } else { Vec::new() }
    };
    for main in failed.iter().filter_map(|label| app.get_webview_window(label)) {
        let _ = main.with_webview(|webview| platform::stop_loading(&webview));
    }
}

/// Ends the session, removes everything Companion stored for the server and shows setup.
///
/// If something can't be removed, setup reports it instead and `main` stays closed until
/// another reset succeeds.
pub async fn reset(app: &AppHandle) -> Result<(), ResetError> {
    let connected = app
        .state::<Shell>()
        .begin_reset(&app.state::<Activations>())?;
    // Their session ends with this.
    media::close_and_wait(app, |_| true).await;
    let signed_out = match connected {
        Some(origin) => sign_out(app, &origin).await,
        None => SignOut::NotConnected,
    };
    note(format_args!("reset: signing out on the server: {signed_out:?}"));
    finish_reset(app, reset::PATIENCE).await
}

/// Tells the page in the window `label` if it still belongs to `origin`.
fn tell(app: &AppHandle, label: &str, origin: &InstallOrigin, message: &Message) {
    if let Some(main) = app.get_webview_window(label) {
        let _ = main.eval(app.state::<Shell>().settings_entry.message_script(origin, message));
    }
}

/// Tells all windows what has changed, and the one that has asked for it, `label`, how that went. That
/// comes last, because its page then says so.
fn tell_everyone(app: &AppHandle, label: Option<&str>, origin: &InstallOrigin, message: Message) {
    for (label, message) in addressed(app.state::<Shell>().mains(), label, message) {
        tell(app, &label, origin, &message);
    }
}

/// What each of the windows `mains` hears of `message`, in this order.
fn addressed(
    mains: Vec<String>,
    asker: Option<&str>,
    message: Message,
) -> Vec<(String, Message)> {
    let others = mains.into_iter().filter(|label| Some(label.as_str()) != asker);
    let mut told: Vec<_> =
        others.filter_map(|label| Some((label, message.for_others()?))).collect();
    told.extend(asker.map(|asker| (asker.to_owned(), message)));
    told
}

/// Does `task` in Companion Settings and shows the section in all windows. It is locked for that long, so
/// that none of them gets to see an older state last. May block.
fn perform(app: &AppHandle, label: Option<&str>, origin: &InstallOrigin, task: Task) {
    let shell = app.state::<Shell>();
    let open_locally = app.state::<OpenLocally>();
    let trust = app.state::<Arc<TrustStore>>();
    shell.local_settings.perform(origin, &open_locally, &trust, task, |message| {
        tell_everyone(app, label, origin, message);
    });
}

/// Something in a section of Companion Settings has changed without them. `task` reads it again. May be
/// called on any thread, and while that section is locked.
pub fn section_changed(app: &AppHandle, task: Task) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let origin = {
            let shell = app.state::<Shell>();
            let state = shell.state();
            state.origin.clone().filter(|_| state.mains.latest().is_some())
        };
        if let Some(origin) = origin {
            perform(&app, None, &origin, task);
        }
    });
}

/// Resets because the user confirmed it in Companion Settings in the window `label`.
async fn reset_from_main(app: &AppHandle, label: &str, origin: &InstallOrigin) {
    // `setup` shows an unfinished reset, and a running one needs no second answer.
    if let Err(error @ ResetError::NotStarted) = reset(app).await {
        tell(app, label, origin, &Message::ResetFailed { message: error.message() });
    }
}

/// Does what the user asked for in Companion Settings in the window `label`, without making the
/// caller, other links or other sections wait. The page then shows the result.
fn follow_request(app: &AppHandle, label: &str, origin: InstallOrigin, request: Request) {
    let (own_app, own_label) = (app.clone(), label.to_owned());
    let tasks = match request {
        Request::Reset => {
            tauri::async_runtime::spawn(async move {
                reset_from_main(&own_app, &own_label, &origin).await;
            });
            return;
        }
        Request::SavedLogin(action) => {
            follow_login_request(app, own_label, action);
            return;
        }
        Request::Refresh => {
            if origin.is_https() {
                // The user may have unlocked it since, or deleted the login there.
                update_login(app, |login, _| login.want_vault());
            }
            dialogs::show_in(app, &own_label);
            show_saved_login_in(app, own_label, None);
            vec![
                Task::Handler(None),
                Task::Mappings(None),
                Task::SocialHandler(None),
                Task::SocialTrust(None),
            ]
        }
        Request::Change(task) => vec![task],
        Request::DetachedDialogs(enabled) => {
            dialogs::switch(app, &own_label, enabled);
            return;
        }
        Request::Detached(request) => {
            on_main_thread(app, move |app| detached::follow(app, &own_label, request));
            return;
        }
        Request::Media(request) => {
            on_main_thread(app, move |app| crate::media::follow(app, &own_label, request));
            return;
        }
        Request::Window(action) => {
            // Moving or closing a window inside of its WebView's event handler isn't allowed.
            on_main_thread(app, move |app| {
                if let Some(main) = app.get_webview_window(&own_label)
                    && let Err(error) = chrome::actions::perform(&main, action)
                {
                    note(format_args!("{own_label}: {action:?} failed: {error:?}"));
                }
            });
            return;
        }
    };
    for task in tasks {
        let (app, label, origin) = (app.clone(), label.to_owned(), origin.clone());
        tauri::async_runtime::spawn_blocking(move || perform(&app, Some(&label), &origin, task));
    }
}

/// The user has decided something about their saved login in the window `label`.
fn follow_login_request(app: &AppHandle, label: String, action: SavedLoginAction) {
    // Before anything can replace what they saw.
    let answer = app.state::<Shell>().answer(action);
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = answer.and_then(|answer| app.state::<Shell>().perform(&answer));
        if let Err(error) = result {
            note(format_args!("saved login: {action:?} failed: {error:?}"));
        }
        show_saved_login_in(&app, label, Some(ActionResult::new(action, result)));
    });
}

/// The same as [`show_saved_login_in`], for all windows. So a question that was answered in one of them
/// goes away in the others.
pub fn show_saved_login(app: &AppHandle) {
    on_main_thread(app, |app| {
        for label in app.state::<Shell>().mains() {
            tell_saved_login(app, &label, None);
        }
    });
}

/// Tells the page in the window `label` whether a login is or could be saved, as it is when this runs
/// on the main thread. So the latest call always shows the latest state.
fn show_saved_login_in(app: &AppHandle, label: String, result: Option<ActionResult>) {
    on_main_thread(app, move |app| tell_saved_login(app, &label, result));
}

/// Must run on the main thread. A second turn of it could put an older message behind a newer one.
fn tell_saved_login(app: &AppHandle, label: &str, result: Option<ActionResult>) {
    let document = app.get_webview_window(label).and_then(|main| main.url().ok());
    let shown = app.state::<Shell>().saved_login_for_main(document.as_ref());
    if let Some((origin, snapshot)) = shown {
        tell(app, label, &origin, &Message::SavedLogin(SavedLoginView { snapshot, result }));
    }
}

/// Tells the page in the window `label` whether that is maximized, as it is when this runs on the
/// main thread. May be called inside of window events.
fn show_window_state(app: &AppHandle, label: &str) {
    let label = label.to_owned();
    on_main_thread(app, move |app| {
        let origin = app.state::<Shell>().state().origin.clone();
        if let (Some(origin), Some(main)) = (origin, app.get_webview_window(&label)) {
            let maximized = chrome::server::is_maximized(&main);
            tell(app, &label, &origin, &Message::WindowState { maximized });
        }
    });
}

/// Tells the page in the window `label` whether one of its dialogs gets a window. May be called while
/// that is being created.
pub fn answer_detached(app: &AppHandle, label: &str, message: Message) {
    let label = label.to_owned();
    on_main_thread(app, move |app| {
        let origin = app.state::<Shell>().state().origin.clone();
        if let Some(origin) = origin {
            tell(app, &label, &origin, &message);
        }
    });
}

/// Tells the same script, but in the window `label` with a dialog. WebView2 would keep this from
/// `main` while that navigates. May be called inside of window events.
pub fn tell_dialog(app: &AppHandle, label: &str, message: Message) {
    let label = label.to_owned();
    on_main_thread(app, move |app| {
        if let Some(window) = app.get_webview_window(&label) {
            let script = app.state::<Shell>().settings_entry.dialog_message_script(&message);
            let _ = window.eval(script);
        }
    });
}

/// What the window `label` with one of the dialogs of the window `parent` asks for. Every other
/// navigation of it is refused anyway. Runs inside of a WebView event handler.
pub fn takes_over_from_dialog(app: &AppHandle, label: &str, parent: &str, target: &Url) -> bool {
    let shell = app.state::<Shell>();
    let Some(request) = shell.settings_entry.dialog_request(label, parent, target) else {
        return false;
    };
    match request {
        Ok((nonce, request)) => {
            let label = label.to_owned();
            on_main_thread(app, move |app| detached::follow_window(app, &label, &nonce, request));
        }
        Err(_) => note(format_args!("detached dialog: its window sent a malformed request")),
    }
    true
}

/// Where the WebView of `main` stores everything.
pub fn main_profile(app: &AppHandle) -> PathBuf {
    app.state::<Shell>().paths.main_profile()
}

/// The window `label` shows another page, see [`Event::Shown`]. May run inside a WebView event handler.
fn page_shown(app: &AppHandle, label: &str, document: Option<&Url>, status: Option<u16>) {
    let origin = app.state::<Shell>().state().origin.clone();
    detached::document_shown(app, label, origin.as_ref(), document);
    crate::media::document_shown(app, label, origin.as_ref(), document);
    let page = page_with_header(origin.as_ref(), document, status);
    let ordinary = page == Some(Page::App) && status.is_none_or(|status| status < 400);
    app.state::<Shell>().state().mains.page_shown(label, document, ordinary);
    windows::show_title(app, label);
    if let Some(main) = app.get_webview_window(label) {
        chrome::server::page_shown(&main, page);
        on_main_thread(app, move |_| chrome::server::update_title_bar(&main));
    }
}

/// `None` if Companion's script doesn't run in `document`, so that it can't have a header.
fn page_with_header(
    origin: Option<&InstallOrigin>,
    document: Option<&Url>,
    status: Option<u16>,
) -> Option<Page> {
    let document = document.filter(|document| origin.is_some_and(|it| it.is_origin_of(document)))?;
    Some(Page::of(document.path(), status))
}

/// Opens `target` in the user's browser if it leads out of CreatorCrate. If this returns true,
/// `main` must not open it, even if the browser won't either.
fn follow_external(
    app: &AppHandle,
    origin: Option<&InstallOrigin>,
    document: Option<&Url>,
    target: &Url,
    redirected: bool,
) -> bool {
    if !guard::leaves_creatorcrate(origin, document, target, redirected) {
        return false;
    }
    open_in_browser(app, target);
    true
}

/// Opens `target` in the user's browser if it is safe there.
fn open_in_browser(app: &AppHandle, target: &Url) {
    let Some(link) = ExternalLink::new(target) else {
        note(format_args!("an external link was refused"));
        return;
    };
    let (app, work) = (app.clone(), app.state::<Lifecycle>().begin());
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<ExternalLinks>().open(&link);
        drop(work);
    });
}

/// An Open locally link didn't work. `external` says whether another app followed it.
pub fn link_failed(app: &AppHandle, notice: Notice, external: bool) {
    let work = app.state::<Lifecycle>().begin();
    // There no window can open or close in between.
    on_main_thread(app, move |app| {
        report_link_failure(app, notice, external);
        drop(work);
    });
}

/// Another app followed an Open locally link that is too damaged to be an [`Activation`]. An open
/// window doesn't mention that, but without one nothing at all would happen.
pub fn damaged_link(app: &AppHandle) {
    let work = app.state::<Lifecycle>().begin();
    on_main_thread(app, move |app| {
        if !is_open(app) {
            let failure = Failure::Link(LinkError::MalformedParameter);
            report_link_failure(app, failure.notice(), true);
        }
        drop(work);
    });
}

/// Something that a reset removes may have appeared or gone. Only `setup` without an install URL
/// has to know. May be called on any thread and inside of window events.
pub fn local_state_changed(app: &AppHandle) {
    on_main_thread(app, |app| notify_setup(app, SetupEvent::LocalStateChanged));
}

/// Must run on the main thread.
fn report_link_failure(app: &AppHandle, notice: Notice, external: bool) {
    match app.state::<Shell>().route_link_failure(notice, external, is_open(app)) {
        FailureRoute::Window => show_link_failure(app),
        FailureRoute::Alert => {
            note(format_args!("Open locally failure shown without a window: {}", notice.code));
            app.state::<Alerts>().show(TITLE, notice.standalone_text());
        }
        FailureRoute::Nobody => {}
    }
}

/// Tells the user in the visible window. If CreatorCrate isn't open there yet, this runs again
/// when it is.
///
/// After a link from another app that window may be minimized or covered. It comes forward
/// only for this, never for a link that worked or one in the page itself.
fn show_link_failure(app: &AppHandle) {
    on_main_thread(app, |app| {
        let shell = app.state::<Shell>();
        let origin = shell.state().origin.clone();
        let main = origin.and_then(|origin| main_on(app, &origin));
        let document = main.as_ref().and_then(|main| main.url().ok());
        match (main, shell.link_failure_for_main(document.as_ref())) {
            (Some(main), Some((origin, notice, external))) => {
                let message = Message::LinkFailed(notice);
                let _ = main.eval(shell.settings_entry.message_script(&origin, &message));
                if external {
                    call_attention(&main);
                }
            }
            _ => {
                notify_setup(app, SetupEvent::LinkFailed);
                if let Some(setup) = app.get_webview_window(SETUP)
                    && setup.is_visible().unwrap_or(false)
                    && shell.setup_comes_forward()
                {
                    call_attention(&setup);
                }
            }
        }
    });
}

/// The window that was used last, of those that show a page of `origin`.
fn main_on(app: &AppHandle, origin: &InstallOrigin) -> Option<WebviewWindow> {
    mains(app).into_iter().find(|main| main.url().is_ok_and(|url| origin.is_origin_of(&url)))
}

/// Asks the server to end the session, which all windows share, from the page shown in one of them.
async fn sign_out(app: &AppHandle, origin: &InstallOrigin) -> SignOut {
    let Some(main) = main_on(app, origin) else {
        return SignOut::NotConnected;
    };
    let (sender, answer) = oneshot::channel();
    let sender = Mutex::new(Some(sender));
    let asked = main.eval_with_callback(reset::sign_out_script(origin), move |result| {
        if let Some(sender) = sender.lock().unwrap().take() {
            let _ = sender.send(result);
        }
    });
    if asked.is_err() {
        return SignOut::Failed;
    }
    reset::sign_out_result(answer, reset::SIGN_OUT_TIMEOUT).await
}

/// The part of a reset that a later launch has to repeat if it was interrupted.
async fn finish_reset(app: &AppHandle, patience: Duration) -> Result<(), ResetError> {
    let _work = app.state::<Lifecycle>().begin();
    let shell = app.state::<Shell>();
    let (sender, shown) = oneshot::channel();
    on_main_thread(app, |app| {
        show_reset_progress(app);
        let _ = sender.send(());
    });
    let _ = shown.await;

    let social_poster = app.state::<SocialPoster>().inner().clone();
    let stopped = tauri::async_runtime::spawn_blocking(move || social_poster.stop_all(SOCIAL_TIMEOUT));
    let social_poster = stopped.await.unwrap_or(false);
    note(format_args!("reset: Social Poster stopped: {social_poster}"));

    // As long as one of them exists, the profile is in use.
    let mut session_ended = windows::close(app, windows::uses_main_profile).await;

    let (sender, forgotten) = oneshot::channel();
    on_main_thread(app, move |_| {
        platform::forget_session(move |complete| {
            let _ = sender.send(complete);
        });
    });
    session_ended &= matches!(
        tokio::time::timeout(CLOSE_TIMEOUT, forgotten).await,
        Ok(Ok(true))
    );

    let vault_app = app.clone();
    let removed = tauri::async_runtime::spawn_blocking(move || {
        vault_app.state::<Shell>().remove_saved_logins()
    });
    let removed = match tokio::time::timeout(reset::VAULT_TIMEOUT, removed).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(VaultError::Failed),
        // It may still succeed later, but nobody can rely on that.
        Err(_) => Err(VaultError::Unavailable),
    };

    let ended = Ended {
        social_poster,
        session: session_ended,
        saved_logins: removed,
    };
    let complete = shell
        .conclude_reset(&app.state::<Activations>(), patience, ended)
        .await;
    on_main_thread(app, move |app| {
        notify_setup(app, SetupEvent::Changed);
        if complete && let Some(setup) = app.get_webview_window(SETUP) {
            bring_forward(&setup);
        }
    });
    if complete {
        Ok(())
    } else {
        Err(ResetError::Unfinished)
    }
}

/// Replaces `main` with `setup`, which keeps Companion running while `main` is closed.
fn show_reset_progress(app: &AppHandle) {
    if app.get_webview_window(SETUP).is_some() {
        return;
    }
    match open_setup(app) {
        Ok(()) => show_setup(app),
        // Companion ends when the reset does. If something is left behind, the next launch
        // continues it.
        Err(_) => note(format_args!("the progress of the reset can't be shown")),
    }
}

/// Handles a second launch of Companion. The single-instance plugin calls this on the main thread
/// on Windows and on another one on Linux.
pub fn relaunched(app: &AppHandle, arguments: &[String]) {
    // From here on Companion can't end before this launch has been dealt with.
    let Some(arriving) = app.state::<Lifecycle>().arrive(arguments) else {
        return;
    };
    // The file manager or Social Poster window a link opens should stay in front, so only
    // an ordinary launch or an unfinished reset brings Companion forward.
    let show = match activation::from_arguments(arguments) {
        Some(link) => dispatch::deliver(app, Source::SecondLaunch, link),
        None => true,
    };
    if show {
        let handle = app.clone();
        // At once if this is the main thread, because Windows only lets Companion take the
        // focus for a moment.
        let _ = app.run_on_main_thread(move || match visible_window(&handle) {
            Some(window) => bring_forward(&window),
            None => reopen(&handle, arriving),
        });
    }
}

/// Only links, windows of Social Poster, those of `media` or messages keep Companion running. They stay as
/// they are.
fn reopen(app: &AppHandle, arriving: Work) {
    on_main_thread(app, move |app| {
        if show_home(app, arriving).is_err() {
            note(format_args!("the setup window couldn't be opened"));
        }
    });
}

/// The windows of CreatorCrate, also hidden ones. The one that was used last comes first.
fn mains(app: &AppHandle) -> Vec<WebviewWindow> {
    let labels = app.state::<Shell>().mains();
    labels.iter().filter_map(|label| app.get_webview_window(label)).collect()
}

/// Whether one of them exists, even if it is hidden.
fn has_main_or_setup(app: &AppHandle) -> bool {
    app.get_webview_window(SETUP).is_some() || !mains(app).is_empty()
}

/// Whether `main` or `setup` is there for the user. Without `setup`, a hidden `main` is only a
/// leftover.
fn is_open(app: &AppHandle) -> bool {
    app.get_webview_window(SETUP).is_some() || visible_window(app).is_some()
}

/// Whether the user has any window, including those of Social Poster and those that show a video or
/// pictures on their own.
fn has_window(app: &AppHandle) -> bool {
    app.webview_windows()
        .iter()
        // If a window can't tell, it is closing, which leads here again.
        .any(|(label, window)| counts_as_open(label, || window.is_visible().unwrap_or(true)))
}

/// See [`is_open`].
fn counts_as_open(label: &str, is_visible: impl FnOnce() -> bool) -> bool {
    !guard::is_main_label(label) || is_visible()
}

/// Of several windows of CreatorCrate the one that was used last.
fn visible_window(app: &AppHandle) -> Option<WebviewWindow> {
    let is_visible = |label: &str| {
        let window = app.get_webview_window(label);
        window.is_some_and(|window| window.is_visible().unwrap_or(false))
    };
    let label = windows::in_use(app.state::<Shell>().mains(), is_visible)?;
    app.get_webview_window(&label)
}

fn bring_forward(window: &WebviewWindow) {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

/// The system may refuse to put a window in front of the one in use. Then its entry in the
/// taskbar still stands out.
pub fn call_attention(window: &WebviewWindow) {
    bring_forward(window);
    let _ = window.request_user_attention(Some(UserAttentionType::Informational));
}

/// Shows `setup` in place of CreatorCrate.
fn show_setup(app: &AppHandle) {
    detached::close_all(app);
    // The one in front last. Otherwise the system would turn to each of the others in between, as if
    // the user had used them.
    for main in mains(app).iter().rev() {
        let _ = main.hide();
    }
    if let Some(setup) = app.get_webview_window(SETUP) {
        bring_forward(&setup);
    }
}

/// Shows all windows of CreatorCrate in place of `setup`, and loads it in those that have no page
/// since recovery began.
fn show_mains(app: &AppHandle) {
    if let Some(setup) = app.get_webview_window(SETUP) {
        let _ = setup.hide();
    }
    let mains = mains(app);
    for main in mains.iter().rev() {
        if !main.is_visible().unwrap_or(true) {
            let _ = main.show();
        }
    }
    if let Some(latest) = mains.first() {
        bring_forward(latest);
    }
    for main in &mains {
        windows::size::shown(app, main.label());
    }
    let (origin, failed) = {
        let state = &mut *app.state::<Shell>().inner().state();
        let failed = state.mains.failed();
        for label in &failed {
            state.mains.set_failed(label, false);
        }
        (state.origin.clone(), failed)
    };
    for main in failed.iter().filter_map(|label| app.get_webview_window(label)) {
        if let Some(origin) = &origin {
            let _ = main.navigate(origin.url().clone());
        }
    }
}

/// Goes to Companion Settings in the window `label`, where the user has asked for it. Does nothing
/// before setup is complete or during a reset, when there is no origin.
fn open_settings(app: &AppHandle, label: String) {
    on_main_thread(app, move |app| {
        let connected = {
            let shell = app.state::<Shell>();
            let state = shell.state();
            let Some(origin) = state.origin.clone() else {
                return;
            };
            matches!(state.phase, Phase::Connected).then_some(origin)
        };
        match connected {
            Some(origin) if guard::is_main_label(&label) => {
                tell(app, &label, &origin, &Message::Open);
            }
            _ => notify_setup(app, SetupEvent::SettingsRequested),
        }
    });
}

/// A page that is still loading misses this. It asks for its state when it has loaded.
fn notify_setup(app: &AppHandle, event: SetupEvent) {
    if let Some(setup) = app.get_webview_window(SETUP) {
        let _ = setup.eval(event.script());
    }
}

/// The user or Companion is closing the window `label`. Returns whether it may close.
pub fn closing(app: &AppHandle, label: &str) -> bool {
    // Closing the last window would end Companion halfway. This takes seconds at most.
    if matches!(app.state::<Shell>().state().phase, Phase::Resetting) {
        return false;
    }
    if detached::is_label(label) {
        return detached::closing(app, label);
    }
    if crate::media::is_label(label) {
        return crate::media::closing(app, label);
    }
    if guard::is_main_label(label) {
        windows::size::closes(app, label);
    }
    if guard::is_main_label(label) || label == SETUP {
        // During an attempt only one window is visible, so nobody waits for it any more. The next
        // launch begins another one.
        app.state::<Shell>().abandon_connecting();
    }
    if label == SETUP {
        // CreatorCrate may exist hidden. That doesn't keep Companion running, but Social Poster may,
        // and its pages would go on unseen.
        let attempts = app.state::<Shell>().state().attempts;
        on_main_thread(app, move |app| {
            // A launch that has arrived since uses it again.
            let unused = app.state::<Shell>().state().attempts == attempts;
            if unused {
                for main in mains(app) {
                    let _ = main.destroy();
                }
            }
        });
    }
    true
}

/// The user has turned to the window `label` of CreatorCrate.
pub fn focused(app: &AppHandle, label: &str) {
    windows::size::focused(app, label);
}

/// The window `label` is gone, for whatever reason, and its label is free.
pub fn closed(app: &AppHandle, label: &str) {
    if guard::is_main_label(label) {
        detached::parent_closed(app, label);
        crate::media::parent_closed(app, label);
        if app.state::<Shell>().main_closed(label) {
            read_vault(app);
        }
    } else if detached::is_label(label) {
        detached::closed(app, label);
    } else if crate::media::is_label(label) {
        crate::media::closed(app, label);
    }
}

/// A window has closed or the last work has ended. May be called on any thread and doesn't block.
pub fn end_if_unused(app: &AppHandle) {
    // Only asks: the event loop then calls `exiting`, which decides.
    app.exit(0);
}

/// Companion could end, because its last window has closed or it asked for this itself. This only
/// lets it if nothing needs it any more, including launches that have arrived since. What Social
/// Poster has to tell its servers about cancelled posts holds that up for a few seconds at most.
///
/// Runs on the main thread, where also every window opens and closes.
pub fn exiting(app: &AppHandle, api: &ExitRequestApi) {
    // They don't exist yet if Companion couldn't start.
    let (Some(shell), Some(social_poster)) =
        (app.try_state::<Shell>(), app.try_state::<SocialPoster>())
    else {
        return;
    };
    let lifecycle = app.state::<Lifecycle>();
    match lifecycle.ask_to_end(has_window(app), social_poster.is_active()) {
        // The process ends without dropping anything.
        Verdict::End => {
            shell.save_window_size();
            shell.update_login(|login, _| login.forget_transient());
            return;
        }
        Verdict::Stay => {}
        Verdict::Settle => {
            let app = app.clone();
            let (lifecycle, social_poster) =
                (lifecycle.inner().clone(), social_poster.inner().clone());
            tauri::async_runtime::spawn_blocking(move || {
                let ended = social_poster.wind_down(SOCIAL_TIMEOUT);
                note(format_args!("Social Poster stopped before the end: {ended}"));
                lifecycle.settled();
                end_if_unused(&app);
            });
        }
    }
    api.prevent_exit();
}

/// The event loop has ended, and the process is about to. Launches that were still passed on to
/// this process instead of starting one of their own are repeated.
pub fn ended(app: &AppHandle) {
    // These have been sent, but the event loop no longer receives them.
    #[cfg(windows)]
    platform::receive_sent_messages();
    // From now on launches start their own process, and so must the repeated ones.
    tauri_plugin_single_instance::destroy(app);
    for arguments in app.state::<Lifecycle>().missed() {
        let repeated = std::env::current_exe()
            .and_then(|program| Command::new(program).args(arguments.iter().skip(1)).spawn());
        // The error may contain a path.
        note(format_args!("a launch during the end was repeated: {}", repeated.is_ok()));
    }
}

/// Ends the connection attempt `id` if it still is under way.
fn settle(app: &AppHandle, id: u64, result: Result<(), LoadFailure>) {
    app.state::<Shell>().end_connecting(id, result);
}

/// Receives what the native WebView of `main` reports. Runs inside its event handlers, so
/// it must return quickly and must not use windows directly.
struct MainObserver {
    app: AppHandle,
    /// Of the window that is observed.
    label: String,
}

impl platform::Observer for MainObserver {
    fn takes_over(&self, document: Option<&Url>, target: &Url, redirected: bool) -> bool {
        let shell = self.app.state::<Shell>();
        let origin = shell.state().origin.clone();
        // Only with the key of this window.
        let request =
            shell
                .settings_entry
                .request(&self.label, origin.as_ref(), document, target, redirected);
        match (origin, request) {
            (Some(origin), Some(Ok(request))) => {
                follow_request(&self.app, &self.label, origin, request);
            }
            (_, Some(_)) => note(format_args!("Companion Settings sent a malformed request")),
            (origin, None) => {
                return follow_external(&self.app, origin.as_ref(), document, target, redirected);
            }
        }
        true
    }

    fn opens_in_window(&self, document: Option<&Url>, target: &Url) -> bool {
        let shell = self.app.state::<Shell>();
        let origin = {
            let mut state = shell.state();
            // Whatever this link is, it is the one that the script has meant.
            if state.mains.takes_stay(&self.label, Instant::now()) {
                return false;
            }
            state.origin.clone()
        };
        guard::page_may_activate(origin.as_ref(), document, false)
            && origin.is_some_and(|origin| guard::may_open_in_window(&origin, target))
            && open_beside(&self.app, &self.label, target)
    }

    fn on_event(&self, event: Event) {
        match event {
            Event::Requested {
                id,
                document,
                target,
                redirected,
            } => match Url::parse(&target) {
                Ok(url) if guard::is_web_page(&url) => {
                    self.update_login(|login, origin| login.requested(&self.label, origin, id, &url));
                }
                Ok(url) if guard::main_may_navigate(&url) => {}
                _ => self.follow_link(document.as_ref(), &target, redirected),
            },
            Event::Submitted { target } => {
                // Before the request leaves, this also saves that the user has logged out.
                let logs_out = self
                    .update_login(|login, origin| login.submitted(&self.label, origin, &target));
                if logs_out {
                    keep_only(&self.app, &self.label);
                }
            }
            Event::Credentials(credentials) => {
                self.update_login(|login, _| login.captured(&self.label, credentials));
            }
            Event::Ended { id, url, outcome } => {
                let (confirmed, refreshes) = self.update_login(|login, origin| {
                    let confirmed = login.ended(&self.label, origin, id, url.as_ref(), outcome);
                    (confirmed, login.take_refreshes())
                });
                if confirmed {
                    note(format_args!("login confirmed in {}", self.label));
                }
                if !refreshes.is_empty() {
                    refresh_after_login(&self.app, refreshes);
                }
                on_load_ended(&self.app, &self.label, url, outcome);
            }
            Event::Shown { document, status } => {
                page_shown(&self.app, &self.label, document.as_ref(), status);
            }
            Event::Ready => {
                if self.app.state::<Shell>().page_ready(&self.label) {
                    read_vault(&self.app);
                }
                self.app.state::<Shell>().state().mains.page_ready(&self.label);
                windows::show_title(&self.app, &self.label);
                // Every page starts without knowing anything.
                show_saved_login_in(&self.app, self.label.clone(), None);
                show_window_state(&self.app, &self.label);
                dialogs::show_in(&self.app, &self.label);
                if self.app.state::<Shell>().state().link_failure.is_some() {
                    show_link_failure(&self.app);
                }
            }
        }
    }

    fn may_read_credentials(&self, page: &Url) -> bool {
        self.app.state::<Shell>().may_capture(page)
    }
}

impl MainObserver {
    fn follow_link(&self, document: Option<&Url>, target: &str, redirected: bool) {
        let origin = self.app.state::<Shell>().state().origin.clone();
        follow_protocol(&self.app, origin.as_ref(), document, target, redirected);
    }

    fn update_login<T>(
        &self,
        update: impl FnOnce(&mut SavedLogin, Option<&InstallOrigin>) -> T,
    ) -> T {
        update_login(&self.app, update)
    }
}

/// Follows a link that no WebView can show, if it is one of Companion's.
fn follow_protocol(
    app: &AppHandle,
    origin: Option<&InstallOrigin>,
    document: Option<&Url>,
    target: &str,
    redirected: bool,
) {
    let link = if guard::page_may_activate(origin, document, redirected) {
        Activation::parse(target)
    } else {
        Err(activation::Rejection::UntrustedPage)
    };
    dispatch::deliver(app, Source::Page, link);
}

/// May run inside a WebView event handler.
fn update_login<T>(
    app: &AppHandle,
    update: impl FnOnce(&mut SavedLogin, Option<&InstallOrigin>) -> T,
) -> T {
    let (result, wanted) = app.state::<Shell>().update_login(update);
    if wanted {
        read_vault(app);
    }
    result
}

/// The user is logging out in the window `label`, which ends the session of all of them. That window
/// goes on to the login page, and everything else closes.
fn keep_only(app: &AppHandle, label: &str) {
    let label = label.to_owned();
    on_main_thread(app, move |app| {
        detached::close_all(app);
        media::end_with_session(app);
        let others = app.state::<Shell>().state().mains.others_than(&label);
        for other in others.iter().filter_map(|label| app.get_webview_window(label)) {
            let _ = other.destroy();
        }
    });
}

/// Another window has logged in, so the login pages in `labels` have become pointless.
fn refresh_after_login(app: &AppHandle, labels: Vec<String>) {
    on_main_thread(app, move |app| {
        let origin = {
            let shell = app.state::<Shell>();
            let state = shell.state();
            state.origin.clone().filter(|_| matches!(state.phase, Phase::Connected))
        };
        let Some(origin) = origin else {
            return;
        };
        for main in labels.iter().filter_map(|label| app.get_webview_window(label)) {
            // The user may have left it since.
            let next = main.url().ok().and_then(|shown| login::page_after_login(&origin, &shown));
            if let Some(next) = next {
                let _ = main.navigate(next);
            }
        }
    });
}

/// Looks up the saved login without making anything wait, and submits it if the login page
/// still needs it then.
fn read_vault(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some((label, credentials)) = app.state::<Shell>().read_vault() {
            on_main_thread(&app, move |app| submit_login(app, &label, &credentials));
        }
    });
}

fn submit_login(app: &AppHandle, label: &str, credentials: &Credentials) {
    let origin = app.state::<Shell>().attempt_origin(label);
    let submitted = match (app.get_webview_window(label), origin) {
        (Some(main), Some(origin)) => {
            let (reporter, window) = (app.clone(), label.to_owned());
            // Tauri takes its own copy of the script, which can't be wiped.
            let script = login::submit_script(&origin, credentials);
            main.eval_with_callback(script.as_str(), move |result| {
                if result != "true" {
                    update_login(&reporter, |login, _| login.form_missing(&window));
                }
            })
            .is_ok()
        }
        _ => false,
    };
    if !submitted {
        update_login(app, |login, _| login.form_missing(label));
    }
}

fn on_load_ended(app: &AppHandle, label: &str, url: Option<Url>, outcome: LoadOutcome) {
    let shell = app.state::<Shell>();
    let loading = shell.loading().filter(|(_, window)| window == label);
    if let Some((id, _)) = loading {
        match react_while_connecting(outcome) {
            Reaction::Ignore => {}
            Reaction::Connected => settle(app, id, Ok(())),
            Reaction::Fail(failure) => settle(app, id, Err(failure)),
        }
    } else if shell.load_ended(label, url.as_ref(), outcome) {
        on_main_thread(app, show_current);
    }
}

/// Shows `main` when connected and setup otherwise. Reads the state at the time it runs,
/// so that calls queued by overlapping events all lead to the same window.
fn show_current(app: &AppHandle) {
    let connected = match app.state::<Shell>().state().phase {
        Phase::Connected => true,
        Phase::Idle => false,
        // Whatever ends these shows the right window itself.
        Phase::Connecting(_) | Phase::Resetting | Phase::ResetUnfinished(_) => return,
    };
    let setup = app.get_webview_window(SETUP);
    if connected {
        show_mains(app);
        if let Some(setup) = setup {
            let _ = setup.destroy();
        }
        return;
    }
    if let Some(setup) = setup {
        // It reports the failure itself, and `main` is already hidden.
        let _ = setup.set_focus();
        return;
    }
    match open_setup(app) {
        Ok(()) => show_setup(app),
        // Without a recovery window nothing usable is left on screen.
        Err(_) => {
            for main in mains(app) {
                let _ = main.hide();
            }
            app.exit(1);
        }
    }
}

/// Runs `task` in a later turn of the main thread's event loop.
///
/// Going through the async runtime matters when the caller already is on the main thread:
/// `run_on_main_thread` would then run at once, and creating a window inside a WebView2
/// event handler deadlocks.
pub fn on_main_thread(app: &AppHandle, task: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || task(&handle));
    });
}

/// Closes the windows that were created for another origin, also those with a video or pictures, and
/// waits until they are gone and their labels are free.
async fn close_outdated_mains(app: &AppHandle, origin: &InstallOrigin) {
    let current = origin.clone();
    media::close_and_wait(app, move |shown| *shown != current).await;
    let outdated = app.state::<Shell>().state().mains.outdated(origin);
    if !outdated.is_empty() {
        windows::close(app, move |label| outdated.iter().any(|it| it == label)).await;
    }
}

/// Loads the server in the window `label`, which is created if there is none.
fn load_main(app: &AppHandle, label: &str, origin: &InstallOrigin) -> tauri::Result<()> {
    let url = origin.url().clone();
    // While setup is open it reports progress, and `main` appears once it has loaded.
    let visible = app.get_webview_window(SETUP).is_none();
    if let Some(main) = app.get_webview_window(label) {
        if visible {
            bring_forward(&main);
        }
        return main.navigate(url);
    }

    windows::create(app, label, origin, url, visible, None)
}

/// Does what the page in the window `label` wants to open the popup `target` for, which itself never
/// opens. May run inside of a WebView event handler.
fn follow_popup(app: &AppHandle, label: &str, target: &Url) {
    let shell = app.state::<Shell>();
    let (origin, document) = {
        let state = shell.state();
        (state.origin.clone(), state.mains.document(label).cloned())
    };
    let (origin, document) = (origin.as_ref(), document.as_ref());
    match Popup::of(&shell.settings_entry, label, origin, document, target) {
        Popup::Window(target) => {
            open_beside(app, label, &target);
        }
        Popup::Stay => shell.state().mains.stay(label, Instant::now()),
        Popup::Menu(link) => shell.state().mains.menu_opens(label, link),
        Popup::Title(heading) => {
            shell.state().mains.set_heading(label, &heading);
            windows::show_title(app, label);
        }
        Popup::External => {
            follow_external(app, origin, document, target, false);
        }
        Popup::Protocol => follow_protocol(app, origin, document, target.as_str(), false),
        Popup::Refused => note(format_args!("{label}: a popup was refused")),
    }
}

/// Opens another window next to `label`, where the user has asked for it. Returns whether that is going
/// to happen. If that isn't one of CreatorCrate's, the new one opens next to the latest of those.
fn open_beside(app: &AppHandle, label: &str, target: &Url) -> bool {
    let latest = if guard::is_main_label(label) {
        None
    } else {
        app.state::<Shell>().state().mains.latest().map(str::to_owned)
    };
    let opened = open_main_window(app, target, Some(latest.as_deref().unwrap_or(label)));
    if let Err(refusal) = opened {
        note(format_args!("{label}: no other window: {refusal:?}"));
    }
    opened.is_ok()
}

/// Opens another window with the start page of CreatorCrate next to the window `label`, where the user
/// has asked for it. Does nothing while the page there has a question. May be called inside of WebView
/// event handlers.
fn open_home(app: &AppHandle, label: String) {
    on_main_thread(app, move |app| {
        let Some(main) = app.get_webview_window(&label) else {
            return;
        };
        let asked = app.clone();
        // Not to be called twice, whatever the WebView does.
        let label = Mutex::new(Some(label));
        let _ = main.eval_with_callback(HAS_QUESTION, move |answer| {
            let Some(label) = label.lock().unwrap().take() else {
                return;
            };
            let origin = asked.state::<Shell>().state().origin.clone();
            if let Some(origin) = origin.filter(|_| answer == "false") {
                open_beside(&asked, &label, origin.url());
            }
        });
    });
}

fn listen_for_shortcut(window: &WebviewWindow, wanted: &'static [Shortcut]) {
    let (app, label) = (window.app_handle().clone(), window.label().to_owned());
    let _ = window.with_webview(move |webview| {
        let activated = move |shortcut| match shortcut {
            Shortcut::Settings => open_settings(&app, label.clone()),
            Shortcut::NewWindow => open_home(&app, label.clone()),
        };
        if platform::on_shortcut(&webview, wanted, activated).is_err() {
            note(format_args!("the shortcuts are unavailable"));
        }
    });
}

fn observe_loads(main: &WebviewWindow) -> tauri::Result<()> {
    let app = main.app_handle().clone();
    let label = main.label().to_owned();
    main.with_webview(move |webview| {
        platform::remember_session(&webview);
        let observer = MainObserver { app: app.clone(), label: label.clone() };
        if platform::observe(&webview, observer).is_ok() {
            return;
        }
        // Unobserved failures would leave the user on a blank page.
        match app.state::<Shell>().loading() {
            Some((id, window)) if window == label => settle(&app, id, Err(LoadFailure::Unexpected)),
            // The other windows can go on.
            _ => on_main_thread(&app, move |app| {
                if let Some(window) = app.get_webview_window(&label) {
                    let _ = window.destroy();
                }
            }),
        }
    })
}

/// Creates the window for Companion's bundled page, which it can never leave for another
/// site. The caller has to show it with [`show_setup`].
fn open_setup(app: &AppHandle) -> tauri::Result<()> {
    let page = WebviewUrl::App("index.html".into());
    let setup = WebviewWindowBuilder::new(app, SETUP, page);
    // Including the header of the page.
    let setup = chrome::dialog(setup, (600.0, 690.0), (360.0, 400.0))
        .title(TITLE)
        .center()
        .visible(false)
        .data_directory(app.state::<Shell>().paths.local_profile())
        .on_navigation(guard::is_local_ui)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build()?;
    chrome::attach(&setup, chrome::Style::DIALOG)?;
    replace_context_menus(&setup, WindowRole::Setup)?;
    listen_for_shortcut(&setup, &[Shortcut::Settings]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;
    use crate::activation::Outcome;
    use crate::guard::MAIN;
    use crate::social::Stuck;
    use crate::test_dir::TempDir;
    use crate::vault::fake::FakeStore;

    /// What the next launch starts with. No test may use the real vault.
    fn launched(dir: &TempDir) -> Shell {
        Shell::new(dir.paths(), Vault::new(FakeStore::default()))
    }

    fn configured(dir: &TempDir) -> (Shell, Activations) {
        let paths = dir.paths();
        paths.create().unwrap();
        config::save(
            &paths.config_file(),
            &Config::new(InstallOrigin::parse("https://cc.example").unwrap()),
        )
        .unwrap();
        let activations = Activations::default();
        activations.open(Instant::now());
        (launched(dir), activations)
    }

    fn link() -> Activation {
        Activation::parse("creatorcrate-open://open?v=2&path=a").unwrap()
    }

    fn other_origin() -> InstallOrigin {
        InstallOrigin::parse("https://other.example").unwrap()
    }

    /// Everything else gets a title bar of the system, because Companion's script doesn't run
    /// there.
    #[test]
    fn only_pages_of_the_configured_origin_have_companions_header() {
        let origin = InstallOrigin::parse("https://cc.example").unwrap();
        let page = |document: &str, status| {
            let document = Url::parse(document).ok();
            page_with_header(Some(&origin), document.as_ref(), status)
        };
        assert_eq!(page("https://cc.example/projects?a#b", Some(200)), Some(Page::App));
        assert_eq!(page("https://cc.example/login?next=%2F", Some(200)), Some(Page::Login));
        // Of CreatorCrate or of a proxy in front of it.
        for status in [500, 502, 503, 504] {
            assert_eq!(page("https://cc.example/", Some(status)), Some(Page::Unknown));
        }
        for other in [
            "http://cc.example/",
            "https://auth.example/login",
            "https://cc.example:8443/",
            "about:blank",
            "chrome-error://chromewebdata/",
            "data:text/html,hi",
            "blob:https://evil.example/1",
            "",
        ] {
            assert_eq!(page(other, Some(200)), None, "{other}");
        }
        // During a reset.
        assert_eq!(page_with_header(None, Url::parse("https://cc.example/").ok().as_ref(), None), None);
    }

    /// Everything that would let CreatorCrate's pages in must fail.
    fn assert_blocked(shell: &Shell, activations: &Activations) {
        assert_eq!(
            shell.begin_connecting().unwrap_err(),
            ConnectError::Resetting
        );
        assert!(shell.save_origin(other_origin()).is_err());
        assert!(shell.setup_state().origin.is_none());
        assert_eq!(
            activations.accept(link(), Instant::now()),
            Outcome::Blocked
        );
    }

    #[test]
    fn a_reset_ends_the_connection_attempt_and_blocks_everything_else() {
        let dir = TempDir::new("shell-blocks");
        let (shell, activations) = configured(&dir);
        let mut attempt = shell.begin_connecting().unwrap();
        assert_eq!(shell.begin_connecting().unwrap_err(), ConnectError::Busy);

        // Not connected yet, so there is no session to end on the server.
        assert_eq!(shell.begin_reset(&activations), Ok(None));
        assert!(
            matches!(attempt.receiver.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
            "the time limit of the attempt must not stay active"
        );
        assert!(reset::is_unfinished(&dir.paths()));
        assert_blocked(&shell, &activations);
        // The attempt had just succeeded and now releases the links that waited for it.
        assert!(activations.open(Instant::now()).is_empty());
        assert_blocked(&shell, &activations);
    }

    #[test]
    fn a_second_reset_is_refused_while_one_is_running() {
        let dir = TempDir::new("shell-twice");
        let (shell, activations) = configured(&dir);
        shell.state().phase = Phase::Connected;
        let origin = shell.begin_reset(&activations).unwrap().unwrap();
        assert_eq!(origin.to_string(), "https://cc.example");
        for _ in 0..3 {
            assert_eq!(shell.begin_reset(&activations), Err(ResetError::Busy));
        }
        assert_blocked(&shell, &activations);
    }

    #[test]
    fn a_reset_that_cannot_be_recorded_changes_nothing() {
        let dir = TempDir::new("shell-unrecorded");
        let (shell, activations) = configured(&dir);
        shell.state().phase = Phase::Connected;
        // A directory can't be replaced by the marker file.
        fs::create_dir(dir.paths().reset_marker()).unwrap();
        assert_eq!(
            shell.begin_reset(&activations),
            Err(ResetError::NotStarted)
        );
        assert!(matches!(shell.state().phase, Phase::Connected));
        assert!(shell.setup_state().origin.is_some());
        assert!(matches!(
            activations.accept(link(), Instant::now()),
            Outcome::Dispatch(_)
        ));
    }

    #[test]
    fn a_complete_reset_leads_to_the_first_launch() {
        let dir = TempDir::new("shell-complete");
        let (shell, activations) = configured(&dir);
        shell.state().config_unusable = true;
        shell.state().failure = Some(LoadFailure::Offline);
        shell.begin_reset(&activations).unwrap();
        tauri::async_runtime::block_on(reset::remove_local_state(
            &dir.paths(),
            Duration::ZERO,
        ));
        assert!(shell.end_reset(&activations, Vec::new()));

        for shell in [&shell, &launched(&dir)] {
            let state = shell.setup_state();
            assert!(state.origin.is_none() && state.failure.is_none() && !state.config_unusable);
            assert!(shell.setup_state().leftovers.is_none());
            assert_eq!(
                shell.begin_connecting().unwrap_err(),
                ConnectError::NotConfigured
            );
        }
        assert_eq!(
            activations.accept(link(), Instant::now()),
            Outcome::Dispatch(link()),
            "links don't need an install URL"
        );
        shell.save_origin(other_origin()).unwrap();
        assert!(shell.begin_connecting().is_ok());
    }

    #[test]
    fn an_unfinished_reset_keeps_main_closed_in_this_run_and_the_next() {
        let dir = TempDir::new("shell-unfinished");
        let (shell, activations) = configured(&dir);
        shell.begin_reset(&activations).unwrap();
        // Neither the install URL nor the profile could be removed.
        let left = vec![Leftover::InstallUrl, Leftover::Profile];
        assert!(!shell.end_reset(&activations, left));
        assert_blocked(&shell, &activations);
        let reported = shell.setup_state().leftovers.unwrap();
        assert_eq!(
            reported,
            [
                (Leftover::InstallUrl, Some(dir.paths().config_file())),
                (Leftover::Profile, Some(dir.paths().main_profile())),
            ]
        );

        let relaunched = launched(&dir);
        assert!(dir.paths().config_file().exists());
        assert!(matches!(relaunched.state().phase, Phase::Resetting));
        assert!(relaunched.setup_state().origin.is_none());
        assert_eq!(
            relaunched.begin_connecting().unwrap_err(),
            ConnectError::Resetting
        );

        // Another reset may start, and succeeds once the files are gone.
        assert_eq!(shell.begin_reset(&activations), Ok(None));
        assert!(shell.setup_state().leftovers.is_none());
        assert!(shell.end_reset(&activations, Vec::new()));
        assert!(!reset::is_unfinished(&dir.paths()));
    }

    #[test]
    fn the_marker_on_disk_alone_keeps_main_closed() {
        let dir = TempDir::new("shell-marker");
        let (shell, _) = configured(&dir);
        reset::mark(&dir.paths(), &[]).unwrap();
        assert!(matches!(shell.state().phase, Phase::Idle));
        assert_eq!(
            shell.begin_connecting().unwrap_err(),
            ConnectError::Resetting
        );
    }

    #[test]
    fn a_marker_that_stays_is_a_failed_reset() {
        let dir = TempDir::new("shell-marker-stays");
        let (shell, activations) = configured(&dir);
        shell.begin_reset(&activations).unwrap();
        fs::remove_file(dir.paths().reset_marker()).unwrap();
        fs::create_dir(dir.paths().reset_marker()).unwrap();
        assert!(!shell.end_reset(&activations, Vec::new()));
        assert_eq!(shell.setup_state().leftovers.unwrap()[0].0, Leftover::Marker);
        assert_blocked(&shell, &activations);
    }

    #[test]
    fn a_retry_reuses_the_marker_and_reports_what_is_left() {
        let dir = TempDir::new("shell-retry-marker");
        let (shell, activations) = configured(&dir);
        shell.begin_reset(&activations).unwrap();
        assert!(!shell.end_reset(&activations, vec![Leftover::Profile]));

        // A marker that can't be written again still marks the reset.
        fs::remove_file(dir.paths().reset_marker()).unwrap();
        fs::create_dir(dir.paths().reset_marker()).unwrap();
        assert_eq!(shell.begin_reset(&activations), Ok(None));
        assert!(!shell.end_reset(&activations, vec![Leftover::Profile]));

        // Without a marker nothing may be deleted, but the first attempt has changed things.
        let config = dir.paths().reset_marker().parent().unwrap().to_owned();
        fs::remove_dir_all(&config).unwrap();
        fs::write(&config, "in the way").unwrap();
        if !reset::is_unfinished(&dir.paths()) {
            assert_eq!(
                shell.begin_reset(&activations),
                Err(ResetError::Unfinished)
            );
        }
        let state = shell.setup_state();
        assert!(!state.resetting && state.leftovers.is_some());
        assert_blocked(&shell, &activations);
    }

    /// Like `finish_reset` with this Social Poster and without other windows.
    fn finish(shell: &Shell, activations: &Activations, social: &Stuck) -> bool {
        let ended = Ended {
            social_poster: social.poster.stop_all(Duration::from_millis(200)),
            session: true,
            saved_logins: shell.remove_saved_logins(),
        };
        tauri::async_runtime::block_on(shell.conclude_reset(activations, Duration::ZERO, ended))
    }

    /// Everything on disk is gone, and yet Social Poster alone keeps the reset unfinished.
    fn assert_held_up_by_social_poster(dir: &TempDir, shell: &Shell, activations: &Activations) {
        assert_eq!(
            shell.setup_state().leftovers.unwrap(),
            [(Leftover::SocialPoster, None)]
        );
        assert!(!dir.paths().config_file().exists());
        assert!(reset::is_unfinished(&dir.paths()));
        assert_blocked(shell, activations);
    }

    fn assert_reset(dir: &TempDir, shell: &Shell, activations: &Activations) {
        assert!(!reset::is_unfinished(&dir.paths()));
        assert!(shell.setup_state().leftovers.is_none());
        assert_eq!(
            activations.accept(link(), Instant::now()),
            Outcome::Dispatch(link()),
            "links don't need an install URL"
        );
        shell.save_origin(other_origin()).unwrap();
        assert!(shell.begin_connecting().is_ok());
    }

    #[test]
    fn a_social_poster_session_that_does_not_end_keeps_the_reset_unfinished() {
        let dir = TempDir::new("shell-social-session");
        let (shell, activations) = configured(&dir);
        let mut social = Stuck::while_opening(&dir);
        shell.begin_reset(&activations).unwrap();
        assert!(!finish(&shell, &activations, &social));
        assert!(social.poster.is_active());
        assert_held_up_by_social_poster(&dir, &shell, &activations);
        // "Retry reset" while nothing has changed.
        shell.begin_reset(&activations).unwrap();
        assert!(!finish(&shell, &activations, &social));
        assert_held_up_by_social_poster(&dir, &shell, &activations);

        social.release();
        assert!(!social.poster.is_active());
        assert_held_up_by_social_poster(&dir, &shell, &activations);
        shell.begin_reset(&activations).unwrap();
        assert!(finish(&shell, &activations, &social));
        assert_reset(&dir, &shell, &activations);
    }

    #[test]
    fn a_social_poster_window_that_does_not_close_keeps_the_reset_unfinished() {
        let dir = TempDir::new("shell-social-window");
        let (shell, activations) = configured(&dir);
        let mut social = Stuck::while_closing(&dir);
        shell.begin_reset(&activations).unwrap();
        for _ in 0..2 {
            assert!(!finish(&shell, &activations, &social));
            // The session itself is over, and nothing else knows of the window any more.
            assert!(!social.poster.is_active());
            assert_eq!(social.windows(), 1);
            assert_held_up_by_social_poster(&dir, &shell, &activations);
            shell.begin_reset(&activations).unwrap();
        }
        social.release();
        assert_eq!(social.windows(), 1, "only the retry closes it");
        assert!(finish(&shell, &activations, &social));
        assert_eq!(social.windows(), 0);
        assert_reset(&dir, &shell, &activations);
    }

    /// What Social Poster and Open locally store without an install URL.
    fn store_standalone_state(dir: &TempDir) -> [PathBuf; 3] {
        let paths = dir.paths();
        let session = paths.social_staging().join("0123456789abcdef0123456789abcdef");
        fs::create_dir_all(session.join("7")).unwrap();
        fs::write(session.join("7/image.png"), "image").unwrap();
        fs::write(session.join(".companion-social-staging"), "companion-social-staging-v1").unwrap();
        paths.create_config_directory().unwrap();
        fs::write(paths.social_trust(), "{}").unwrap();
        fs::write(paths.open_locally_mappings(), "{}").unwrap();
        [paths.social_staging(), paths.social_trust(), paths.open_locally_mappings()]
    }

    #[test]
    fn only_the_first_launch_with_something_to_reset_offers_that() {
        let dir = TempDir::new("shell-resettable");
        let (shell, activations) = first_launch(&dir);
        assert!(!shell.setup_state().resettable);
        fs::create_dir_all(dir.paths().legacy_import_marker().parent().unwrap()).unwrap();
        fs::write(dir.paths().legacy_import_marker(), "").unwrap();
        assert!(!shell.setup_state().resettable);
        // While setup is open.
        store_standalone_state(&dir);
        assert!(shell.setup_state().resettable);

        shell.begin_reset(&activations).unwrap();
        assert!(!shell.setup_state().resettable, "it is being reset");
        assert!(!shell.end_reset(&activations, vec![Leftover::SocialStaging]));
        assert!(!shell.setup_state().resettable, "there is already a button to try again");
        shell.begin_reset(&activations).unwrap();
        assert!(shell.end_reset(&activations, Vec::new()));
        assert!(shell.setup_state().resettable);

        // From then on Companion Settings offers it.
        shell.save_origin(other_origin()).unwrap();
        assert!(!shell.setup_state().resettable);
        let _attempt = shell.begin_connecting().unwrap();
        assert!(!shell.setup_state().resettable);
    }

    #[test]
    fn a_reset_without_an_install_url_removes_what_links_left_behind() {
        let dir = TempDir::new("shell-standalone-reset");
        let (shell, activations) = first_launch(&dir);
        activations.open(Instant::now());
        let stored = store_standalone_state(&dir);
        fs::write(dir.paths().legacy_import_marker(), "imported").unwrap();
        // A window of Social Poster is open and doesn't close at first.
        let mut social = Stuck::while_closing(&dir);

        assert_eq!(shell.begin_reset(&activations), Ok(None), "no server to sign out from");
        assert!(!finish(&shell, &activations, &social));
        assert!(stored.iter().all(|path| !path.exists()));
        assert_held_up_by_social_poster(&dir, &shell, &activations);
        assert!(!shell.setup_state().resettable);

        // Another launch before that has worked has to finish the reset first.
        assert_eq!(launch(&launched(&dir), &[SOCIAL]), Launch::Reset);

        shell.begin_reset(&activations).unwrap();
        social.release();
        assert!(finish(&shell, &activations, &social));
        let kept = fs::read_to_string(dir.paths().legacy_import_marker()).unwrap();
        assert_eq!(kept, "imported");
        for shell in [&shell, &first_launch(&dir).0] {
            let state = shell.setup_state();
            assert!(state.origin.is_none() && state.leftovers.is_none() && !state.resettable);
        }
        assert_reset(&dir, &shell, &activations);
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_download_keeps_a_reset_without_an_install_url_unfinished() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TempDir::new("shell-standalone-locked");
        let (shell, activations) = first_launch(&dir);
        activations.open(Instant::now());
        let [staging, trust, _] = store_standalone_state(&dir);
        let image = staging.join("0123456789abcdef0123456789abcdef/7/image.png");
        let reading = fs::OpenOptions::new().read(true).share_mode(0).open(image).unwrap();
        let conclude = || {
            shell.begin_reset(&activations).unwrap();
            let ended = Ended {
                social_poster: true,
                session: true,
                saved_logins: shell.remove_saved_logins(),
            };
            tauri::async_runtime::block_on(shell.conclude_reset(
                &activations,
                Duration::ZERO,
                ended,
            ))
        };
        assert!(!conclude());
        let left = shell.setup_state().leftovers.unwrap();
        assert_eq!(left, [(Leftover::SocialStaging, Some(staging.clone()))]);
        assert!(!trust.exists(), "everything else is gone");
        assert_blocked(&shell, &activations);

        drop(reading);
        assert!(conclude());
        assert!(!staging.exists() && !shell.setup_state().resettable);
        assert_reset(&dir, &shell, &activations);
    }

    #[test]
    fn a_marker_that_cannot_be_used_is_not_replaced_by_a_new_reset() {
        let dir = TempDir::new("shell-marker-unusable");
        let (shell, activations) = configured(&dir);
        fs::write(dir.paths().reset_marker(), "{").unwrap();
        assert_eq!(shell.begin_reset(&activations), Err(ResetError::NotStarted));
        assert_eq!(fs::read(dir.paths().reset_marker()).unwrap(), b"{");
        assert!(shell.setup_state().origin.is_some());
        assert!(matches!(launched(&dir).state().phase, Phase::Resetting));
    }

    fn notice(failure: Failure) -> Notice {
        failure.notice()
    }

    #[test]
    fn a_failed_link_is_shown_once_in_main_on_the_configured_origin() {
        let dir = TempDir::new("shell-link-main");
        let (shell, _) = configured(&dir);
        shell.state().phase = Phase::Connected;
        let page = Url::parse("https://cc.example/projects/1").unwrap();
        assert!(shell.link_failure_for_main(Some(&page)).is_none());

        assert!(shell.record_link_failure(notice(Failure::NotFound), true));
        assert!(shell.record_link_failure(notice(Failure::NotAFile), false));
        // Neither another site nor the hidden setup may take it.
        for other in ["https://evil.example/", "http://cc.example/", "about:blank"] {
            let other = Url::parse(other).unwrap();
            assert!(shell.link_failure_for_main(Some(&other)).is_none());
        }
        assert!(shell.link_failure_for_main(None).is_none());
        assert!(shell.link_failure_for_setup().is_none());

        let (origin, shown, external) = shell.link_failure_for_main(Some(&page)).unwrap();
        assert_eq!(origin.to_string(), "https://cc.example");
        assert_eq!(shown, notice(Failure::NotAFile), "only the latest");
        assert!(!external);
        assert!(shell.link_failure_for_main(Some(&page)).is_none());
    }

    #[test]
    fn only_a_failed_link_from_another_app_brings_the_window_in_use_forward_once() {
        let dir = TempDir::new("shell-link-external");
        let (shell, _) = configured(&dir);
        let page = Url::parse("https://cc.example/").unwrap();
        let other = Url::parse("https://evil.example/").unwrap();
        assert!(!shell.setup_comes_forward());
        shell.record_link_failure(notice(Failure::NotFound), false);
        assert!(!shell.setup_comes_forward());
        shell.record_link_failure(notice(Failure::NotFound), true);
        assert!(shell.setup_comes_forward());
        assert!(!shell.setup_comes_forward());
        assert!(shell.link_failure_for_setup().is_some(), "it still shows it");

        shell.state().phase = Phase::Connected;
        for external in [true, false] {
            shell.record_link_failure(notice(Failure::NotFound), external);
            // Not while the failure can't be shown, and then not in the hidden setup.
            assert!(shell.link_failure_for_main(Some(&other)).is_none());
            assert!(!shell.setup_comes_forward());
            let shown = shell.link_failure_for_main(Some(&page)).unwrap();
            assert_eq!(shown.2, external);
        }
    }

    #[test]
    fn without_main_a_failed_link_is_shown_in_setup_and_not_again_later() {
        let dir = TempDir::new("shell-link-setup");
        let (shell, _) = configured(&dir);
        let page = Url::parse("https://cc.example/").unwrap();
        shell.record_link_failure(notice(Failure::NotFound), true);
        assert!(shell.link_failure_for_main(Some(&page)).is_none());
        let first = shell.link_failure_for_setup().unwrap();
        assert_eq!(first.1, notice(Failure::NotFound));
        assert_eq!(shell.link_failure_for_setup(), Some(first));
        // The same failure again is a new one.
        shell.record_link_failure(notice(Failure::NotFound), true);
        assert_ne!(shell.link_failure_for_setup().unwrap().0, first.0);
        shell.state().phase = Phase::Connected;
        assert!(shell.link_failure_for_main(Some(&page)).is_none());

        // While connecting it waits for whichever window comes next.
        shell.state().phase = Phase::Idle;
        let _attempt = shell.begin_connecting().unwrap();
        shell.record_link_failure(notice(Failure::NotAFolder), true);
        assert!(shell.link_failure_for_setup().is_none());
        assert!(shell.link_failure_for_main(Some(&page)).is_none());
        shell.state().phase = Phase::Connected;
        assert!(shell.link_failure_for_main(Some(&page)).is_some());
    }

    #[test]
    fn a_reset_forgets_failed_links() {
        let dir = TempDir::new("shell-link-reset");
        let (shell, activations) = configured(&dir);
        shell.record_link_failure(notice(Failure::NotFound), true);
        shell.begin_reset(&activations).unwrap();
        assert!(!shell.record_link_failure(notice(Failure::NotFound), true));
        assert!(shell.end_reset(&activations, Vec::new()));
        assert!(shell.link_failure_for_setup().is_none());
    }

    #[test]
    fn setup_can_tell_every_stage_of_a_reset() {
        let dir = TempDir::new("shell-stages");
        let (shell, activations) = configured(&dir);
        let stage = || {
            let state = shell.setup_state();
            (state.origin.is_some(), state.resetting, state.leftovers.is_some())
        };
        assert_eq!(stage(), (true, false, false));
        shell.begin_reset(&activations).unwrap();
        assert_eq!(stage(), (false, true, false));
        shell.end_reset(&activations, vec![Leftover::Session]);
        assert_eq!(stage(), (false, false, true));
        shell.begin_reset(&activations).unwrap();
        assert_eq!(stage(), (false, true, false));
        assert!(shell.end_reset(&activations, Vec::new()));
        assert_eq!(stage(), (false, false, false));
    }

    const OPEN: &str = "creatorcrate-open://open?v=2&path=D%3A%5CArt&select=0";
    const SOCIAL: &str =
        "creatorcrate-social://prepare?v=2&server=https%3A%2F%2Fcc.example&intent=abc";

    /// The files that [`Shell::browser_link`] could change are only ever those of a test.
    fn with_stand_in(mut shell: Shell, dir: &TempDir) -> Shell {
        shell.local_settings = LocalSettings::with_stand_in(dir.path().join("handler"));
        shell
    }

    #[test]
    fn setup_registers_each_browser_link_without_a_server() {
        let dir = TempDir::new("shell-links");
        let shell = with_stand_in(first_launch(&dir).0, &dir);
        assert!(shell.setup_state().origin.is_none());
        let status = |kind, seen| {
            let view = shell.browser_link(kind, seen).unwrap();
            serde_json::to_value(view).unwrap()
        };
        for kind in Kind::ALL {
            let view = status(kind, None);
            assert_eq!(view["status"], "unregistered");
            assert_eq!(view["result"], serde_json::Value::Null);
        }
        assert!(!dir.path().join("handler").exists(), "looking changes nothing");

        // The user saw something else than there is now.
        let view = status(Kind::OpenLocally, Some(HandlerStatus::LegacyOpenLocally));
        assert_eq!((&view["status"], &view["result"]["ok"]), (&"unregistered".into(), &false.into()));

        let view = status(Kind::OpenLocally, Some(HandlerStatus::Unregistered));
        assert_eq!((&view["status"], &view["result"]["ok"]), (&"companionCurrent".into(), &true.into()));
        let program = view["program"].as_str().unwrap();
        assert!(!program.is_empty() && !program.contains(['/', '\\']), "{program}");
        assert_eq!(status(Kind::SocialPoster, None)["status"], "unregistered");
        assert!(!shell.setup_state().resettable, "a registration is nothing to reset");
    }

    #[test]
    fn a_reset_keeps_setup_away_from_browser_links() {
        let dir = TempDir::new("shell-links-reset");
        let (shell, activations) = configured(&dir);
        let shell = with_stand_in(shell, &dir);
        let assert_refused = |shell: &Shell| {
            for kind in Kind::ALL {
                for seen in [None, Some(HandlerStatus::Unregistered)] {
                    assert_eq!(shell.browser_link(kind, seen), Err(ResetInProgress));
                }
            }
            assert!(!dir.path().join("handler").exists());
        };
        shell.begin_reset(&activations).unwrap();
        assert_refused(&shell);
        assert!(!shell.end_reset(&activations, vec![Leftover::Profile]));
        assert_refused(&shell);
        // The next launch continues that reset.
        assert_refused(&with_stand_in(launched(&dir), &dir));

        shell.begin_reset(&activations).unwrap();
        assert!(shell.end_reset(&activations, Vec::new()));
        let view = shell.browser_link(Kind::OpenLocally, Some(HandlerStatus::Unregistered));
        assert_eq!(serde_json::to_value(view.unwrap()).unwrap()["status"], "companionCurrent");
    }

    /// As when the user closes the loading window and starts Companion again at once.
    #[test]
    fn an_abandoned_attempt_cannot_touch_the_next_one() {
        let dir = TempDir::new("shell-attempts");
        let (shell, _) = configured(&dir);
        let closed = Err(oneshot::error::TryRecvError::Closed);
        let mut old = shell.begin_connecting().unwrap();
        // Before and after `main` was told to load the server.
        for loading in [false, true] {
            if loading {
                assert_eq!(shell.begin_loading(old.id).as_deref(), Some(MAIN));
            }
            assert!(shell.abandon_connecting());
            assert_eq!(old.receiver.try_recv(), closed, "its task ends at once, without a window");
            assert!(matches!(shell.state().phase, Phase::Idle));
            assert!(shell.setup_state().failure.is_none(), "closing a window is no failure");

            let mut new = shell.begin_connecting().unwrap();
            assert_ne!(new.id, old.id);
            assert_eq!(shell.begin_loading(old.id), None, "it must not load anything");
            assert_eq!(shell.loading(), None, "what main reports now isn't about the new one");
            for result in [Ok(()), Err(LoadFailure::TimedOut), Err(LoadFailure::Unexpected)] {
                assert!(!shell.end_connecting(old.id, result));
            }
            assert_eq!(new.receiver.try_recv(), Err(oneshot::error::TryRecvError::Empty));
            assert!(matches!(shell.home(), Home::Soon));
            old = new;
        }

        assert_eq!(shell.begin_loading(old.id).as_deref(), Some(MAIN));
        assert_eq!(shell.loading(), Some((old.id, MAIN.into())));
        assert!(shell.end_connecting(old.id, Ok(())));
        assert_eq!(old.receiver.try_recv(), Ok(Ok(())));
        // Neither its own time limit nor closing the window changes that any more.
        assert!(!shell.end_connecting(old.id, Err(LoadFailure::TimedOut)));
        assert!(!shell.abandon_connecting());
        assert!(matches!(shell.state().phase, Phase::Connected));
    }

    #[test]
    fn launches_that_follow_each_other_share_one_attempt() {
        let dir = TempDir::new("shell-double-launch");
        let (shell, _) = configured(&dir);
        let Home::Main(mut attempt) = shell.home() else {
            panic!("no attempt");
        };
        // The window of the first launch doesn't exist yet, so `show_home` must not take the
        // attempt for one whose window is gone.
        for _ in 0..3 {
            assert_eq!(shell.loading(), None);
            assert!(matches!(shell.home(), Home::Soon));
        }
        assert_eq!(shell.begin_loading(attempt.id).as_deref(), Some(MAIN), "it still opens the window");
        assert!(matches!(shell.home(), Home::Soon));
        assert_eq!(attempt.receiver.try_recv(), Err(oneshot::error::TryRecvError::Empty));

        // Many at once, each with its window closed again.
        assert!(shell.abandon_connecting());
        let ids: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| match shell.home() {
                        Home::Main(attempt) => {
                            shell.begin_loading(attempt.id);
                            shell.abandon_connecting();
                            Some(attempt.id)
                        }
                        _ => None,
                    })
                })
                .collect();
            threads.into_iter().filter_map(|thread| thread.join().unwrap()).collect()
        });
        assert!(!ids.is_empty() && !ids.contains(&attempt.id));
        assert!(ids.iter().all(|id| ids.iter().filter(|it| *it == id).count() == 1));
        assert!(matches!(shell.home(), Home::Main(_)), "nothing is left behind");
    }

    /// The state of [`Shell`] before the first window, with links as [`start`] treats them.
    fn first_launch(dir: &TempDir) -> (Shell, Activations) {
        dir.paths().create().unwrap();
        (launched(dir), Activations::default())
    }

    fn launch(shell: &Shell, arguments: &[&str]) -> Launch {
        let arguments: Vec<_> =
            ["companion"].iter().chain(arguments).map(ToString::to_string).collect();
        shell.launch(&arguments)
    }

    /// Which handler a link reaches now, if any, and whether a window is asked for instead.
    fn deliver(activations: &Activations, source: Source, link: &str) -> (Option<Kind>, bool) {
        let mut started = None;
        let show = dispatch::route(activations, source, Activation::parse(link), |activation| {
            started = Some(activation.kind());
        });
        (started, show)
    }

    #[test]
    fn a_launch_for_a_link_opens_no_window_with_or_without_an_install_url() {
        for (name, is_configured) in [("shell-cold-yes", true), ("shell-cold-no", false)] {
            for (link, kind) in [(OPEN, Kind::OpenLocally), (SOCIAL, Kind::SocialPoster)] {
                let dir = TempDir::new(name);
                let shell = if is_configured { configured(&dir).0 } else { first_launch(&dir).0 };
                let activations = Activations::default();
                assert_eq!(shell.setup_state().origin.is_some(), is_configured);
                let expected = Launch::Link(Ok(Activation::parse(link).unwrap()));
                assert_eq!(launch(&shell, &[link]), expected);

                assert!(activations.open(Instant::now()).is_empty());
                assert_eq!(deliver(&activations, Source::Startup, link), (Some(kind), false));
                // The browser may deliver the same click twice.
                assert_eq!(deliver(&activations, Source::SecondLaunch, link), (None, false));
                assert!(matches!(shell.state().phase, Phase::Idle), "nothing connects");
            }
        }
    }

    #[test]
    fn a_launch_for_a_refused_link_opens_no_window_either() {
        let dir = TempDir::new("shell-cold-refused");
        let (shell, _) = configured(&dir);
        for (arguments, expected) in [
            (&["creatorcrate-open://open"][..], Rejection::Malformed(Kind::OpenLocally)),
            (&["creatorcrate-social://x?v=2"], Rejection::Malformed(Kind::SocialPoster)),
            (&[OPEN, OPEN], Rejection::Ambiguous { social: false }),
            (&[OPEN, SOCIAL], Rejection::Ambiguous { social: true }),
        ] {
            assert_eq!(launch(&shell, arguments), Launch::Link(Err(expected)));
        }
    }

    #[test]
    fn an_ordinary_launch_opens_main_or_setup() {
        let ordinary: [&[&str]; 5] =
            [&[], &["--flag"], &[r"C:\Projects"], &["other-app://x"], &["a-b://x", "other-app://x"]];
        for arguments in ordinary {
            let dir = TempDir::new("shell-ordinary");
            let (shell, _) = first_launch(&dir);
            assert_eq!(launch(&shell, arguments), Launch::Ordinary);
            assert!(matches!(shell.home(), Home::Setup));

            let (shell, _) = configured(&dir);
            assert_eq!(launch(&shell, arguments), Launch::Ordinary);
            match shell.home() {
                Home::Main(attempt) => assert_eq!(attempt.origin.to_string(), "https://cc.example"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn an_unfinished_reset_comes_before_links_at_every_launch() {
        let dir = TempDir::new("shell-cold-reset");
        let (shell, activations) = configured(&dir);
        shell.begin_reset(&activations).unwrap();
        let assert_setup_only = |shell: &Shell, activations: &Activations| {
            for link in [OPEN, SOCIAL] {
                for source in [Source::Startup, Source::SecondLaunch] {
                    // The window that is asked for is the one that shows the reset.
                    assert_eq!(deliver(activations, source, link), (None, true));
                }
            }
            assert!(matches!(shell.home(), Home::Setup));
        };
        // While it runs, and when it is incomplete.
        assert_setup_only(&shell, &activations);
        assert!(!shell.end_reset(&activations, vec![Leftover::Profile]));
        assert_setup_only(&shell, &activations);
        assert!(shell.setup_state().leftovers.is_some());

        for arguments in [&[OPEN][..], &[SOCIAL], &["creatorcrate-open://open"], &[]] {
            let shell = launched(&dir);
            assert_eq!(launch(&shell, arguments), Launch::Reset);
            // As in `start`.
            let activations = Activations::default();
            activations.block();
            assert_setup_only(&shell, &activations);
            assert!(!shell.end_reset(&activations, vec![Leftover::Profile]));
            assert!(shell.setup_state().leftovers.is_some());
            assert_setup_only(&shell, &activations);
        }
    }

    #[test]
    fn an_ordinary_launch_beside_social_poster_opens_the_right_window() {
        let dir = TempDir::new("shell-reopen");
        let (shell, activations) = first_launch(&dir);
        assert_eq!(shell.begin_connecting().unwrap_err(), ConnectError::NotConfigured);
        assert!(matches!(shell.home(), Home::Setup), "it must not fail silently");

        shell.save_origin(other_origin()).unwrap();
        let attempt = shell.home();
        assert!(matches!(attempt, Home::Main(_)));
        assert!(matches!(shell.home(), Home::Soon), "only one attempt at a time");
        // As in `closing` when the user closes the window of that attempt.
        assert!(shell.abandon_connecting());
        assert!(matches!(shell.home(), Home::Main(_)));
        // `main` was closed while Social Poster was open.
        shell.state().phase = Phase::Connected;
        assert!(matches!(shell.home(), Home::Main(_)));

        shell.begin_reset(&activations).unwrap();
        assert!(!shell.end_reset(&activations, vec![Leftover::Profile]));
        assert!(matches!(shell.home(), Home::Setup));
    }

    #[test]
    fn a_failed_link_is_told_by_the_system_only_without_a_window() {
        let dir = TempDir::new("shell-link-route");
        let page = Url::parse("https://cc.example/").unwrap();
        for is_configured in [true, false] {
            let shell = if is_configured { configured(&dir).0 } else { first_launch(&dir).0 };
            let failed = notice(Failure::NoMapping);
            for external in [true, false] {
                assert_eq!(shell.route_link_failure(failed, external, false), FailureRoute::Alert);
            }
            assert!(shell.link_failure_for_setup().is_none(), "nothing repeats it later");

            assert_eq!(shell.route_link_failure(failed, true, true), FailureRoute::Window);
            assert_eq!(shell.link_failure_for_setup().unwrap().1, failed);
            assert!(shell.setup_comes_forward());
            if is_configured {
                shell.state().phase = Phase::Connected;
                assert_eq!(shell.route_link_failure(failed, true, true), FailureRoute::Window);
                assert_eq!(shell.link_failure_for_main(Some(&page)).unwrap().1, failed);
                fs::remove_file(dir.paths().config_file()).unwrap();
            }
        }

        let (shell, activations) = configured(&dir);
        shell.begin_reset(&activations).unwrap();
        for open in [true, false] {
            let failed = notice(Failure::NotFound);
            assert_eq!(shell.route_link_failure(failed, true, open), FailureRoute::Nobody);
        }
    }

    #[test]
    fn a_hidden_main_alone_does_not_count_as_a_window() {
        assert!(counts_as_open(MAIN, || true));
        assert!(!counts_as_open(MAIN, || false));
        // `setup` and Social Poster are created before they become visible.
        for label in [SETUP, "social-0123456789abcdef0123456789abcdef"] {
            assert!(counts_as_open(label, || panic!("not asked")));
        }
    }

    /// Links, windows, messages and launches as they follow each other. `windows` stands for
    /// what [`has_window`] sees.
    #[test]
    fn companion_ends_after_the_last_of_everything() {
        use std::sync::mpsc;

        let lifecycle = Lifecycle::default();
        let windows = Mutex::new(Vec::<&str>::new());
        let ask = || {
            let open = windows.lock().unwrap().iter().any(|label| counts_as_open(label, || true));
            lifecycle.ask_to_end(open, false)
        };
        let close = |label: &str| {
            windows.lock().unwrap().retain(|open| *open != label);
            ask()
        };
        // Like GTK, this returns while the message is still on screen.
        let (sender, messages) = mpsc::channel();
        let alerts = Alerts::with(lifecycle.clone(), move |title, text, work| {
            sender.send((title, text, work)).unwrap();
        });

        // A launch for a Social Poster link, whose window takes a while.
        let starting = lifecycle.begin();
        let opening = lifecycle.begin();
        lifecycle.started();
        drop(starting);
        assert_eq!(ask(), Verdict::Stay);
        windows.lock().unwrap().push("social-1");
        drop(opening);
        assert_eq!(ask(), Verdict::Stay);

        // The user opens and closes the other windows meanwhile.
        for label in [SETUP, MAIN] {
            let arriving = lifecycle.arrive(&["companion".into()]).unwrap();
            windows.lock().unwrap().push(label);
            drop(arriving);
            assert_eq!(close(label), Verdict::Stay);
        }

        // An Open locally link fails after the last window has closed.
        let arriving = lifecycle.arrive(&["companion".into(), OPEN.into()]).unwrap();
        let running = lifecycle.begin();
        drop(arriving);
        assert_eq!(close("social-1"), Verdict::Stay);
        alerts.show(TITLE, notice(Failure::NotFound).standalone_text());
        drop(running);
        let (title, text, on_screen) = messages.try_recv().unwrap();
        assert_eq!(title, "CreatorCrate Companion");
        assert!(text.contains("Code: not-found"));
        for _ in 0..3 {
            assert_eq!(ask(), Verdict::Stay, "the user hasn't read it yet");
        }
        drop(on_screen);
        assert_eq!(ask(), Verdict::End);
    }
}
