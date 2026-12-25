//! Window management and the connection to the configured server.
//!
//! Either `main` or `setup` is visible, never both, next to any number of windows of Social
//! Poster, which `social::window` manages. `main` is only hidden during recovery,
//! because closing its WebView would end CreatorCrate's session cookies. It is replaced when
//! the install URL changes.
//!
//! Companion Settings is a part of both: `settings_entry` adds it to CreatorCrate's pages in
//! `main`, and `setup` contains it during recovery.
//!
//! A reset closes `main`, removes what it stored and starts over with `setup`, which also
//! shows the progress. Until it has succeeded only `setup` can be open, even after a restart.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, ExitRequestApi, Manager, Url, UserAttentionType, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use tokio::sync::oneshot;

use crate::activation::{self, Activation, Activations, Source};
use crate::config::{self, Loaded};
use crate::connection::{
    LoadFailure, LoadOutcome, Reaction, react_while_connected, react_while_connecting,
};
use crate::diagnostics::note;
use crate::dispatch;
use crate::guard::{self, MAIN, SETUP};
use crate::local_settings::LocalSettings;
use crate::login::{self, Credentials, SavedLogin};
use crate::open_locally::OpenLocally;
use crate::open_locally::failure::Notice;
use crate::origin::InstallOrigin;
use crate::paths::{DATA_DIR_VAR, Paths};
use crate::platform::{self, Event};
use crate::reset::{self, Leftover, SignOut};
use crate::settings_entry::{Message, Request, SettingsEntry};
use crate::social::{self, poster::SocialPoster};
use crate::social::trust::TrustStore;

const TITLE: &str = "CreatorCrate Companion";
/// A host that drops packets can keep the WebView waiting for minutes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// For a window to close and for WebKitGTK to clear its session. Both usually take
/// milliseconds.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// For Social Poster to tell the server that its sessions are cancelled, and to close files.
const SOCIAL_TIMEOUT: Duration = Duration::from_secs(5);
/// `username:password` for [`login_probe`].
const LOGIN_PROBE_VAR: &str = "CREATORCRATE_COMPANION_LOGIN_PROBE";

pub struct Shell {
    paths: Paths,
    settings_entry: SettingsEntry,
    local_settings: LocalSettings,
    state: Mutex<State>,
    ending: Mutex<Ending>,
}

/// Whether Companion is about to end. See [`exiting`].
#[derive(Default)]
enum Ending {
    #[default]
    No,
    /// For Social Poster.
    Waiting,
    Now,
}

struct State {
    origin: Option<InstallOrigin>,
    config_unusable: bool,
    failure: Option<LoadFailure>,
    phase: Phase,
    login: SavedLogin,
    /// The origin `main` was created for. Its script can't be changed afterwards.
    main_origin: Option<InstallOrigin>,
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
    /// Dropping the sender ends the attempt.
    Connecting(oneshot::Sender<Result<(), LoadFailure>>),
    Connected,
    Resetting,
    /// The last reset left something behind, so `main` must not open.
    ResetUnfinished(Vec<Leftover>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConnectError {
    NotConfigured,
    Busy,
    Resetting,
    Failed(LoadFailure),
}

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

pub struct SetupState {
    pub origin: Option<InstallOrigin>,
    pub config_unusable: bool,
    pub failure: Option<LoadFailure>,
    pub resetting: bool,
    /// What the last reset couldn't remove and where that is, or `None` if it succeeded.
    pub leftovers: Option<Vec<(Leftover, Option<PathBuf>)>>,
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
}

impl SetupEvent {
    fn script(self) -> &'static str {
        match self {
            Self::Changed => "window.dispatchEvent(new Event('companion:changed'))",
            Self::SettingsRequested => "window.dispatchEvent(new Event('companion:settings'))",
            Self::LinkFailed => "window.dispatchEvent(new Event('companion:link-failed'))",
        }
    }
}

impl Shell {
    pub fn new(paths: Paths) -> Self {
        // `start` continues the reset, and what it left behind must not be used.
        let resetting = reset::is_unfinished(&paths);
        let loaded = if resetting {
            Loaded::Missing
        } else {
            config::load(&paths.config_file())
        };
        let (origin, config_unusable) = match loaded {
            Loaded::Configured(origin) => (Some(origin), false),
            Loaded::Missing => (None, false),
            Loaded::Unusable => (None, true),
        };
        let login = SavedLogin::new(origin.as_ref().and_then(login_probe));
        Self {
            paths,
            settings_entry: SettingsEntry::new(),
            local_settings: LocalSettings::from_environment(),
            ending: Mutex::default(),
            state: Mutex::new(State {
                origin,
                config_unusable,
                failure: None,
                phase: if resetting {
                    Phase::Resetting
                } else {
                    Phase::Idle
                },
                login,
                main_origin: None,
                link_failure: None,
                link_failures: 0,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn setup_state(&self) -> SetupState {
        let state = self.state();
        let with_path = |leftover: &Leftover| (*leftover, leftover.path(&self.paths));
        SetupState {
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
        }
    }

    pub fn save_origin(&self, origin: InstallOrigin) -> std::io::Result<()> {
        let mut state = self.state();
        if matches!(state.phase, Phase::Resetting | Phase::ResetUnfinished(_)) {
            return Err(std::io::ErrorKind::ResourceBusy.into());
        }
        config::save(&self.paths.config_file(), &origin)?;
        if state.origin.as_ref() != Some(&origin) {
            state.login = SavedLogin::default();
        }
        state.origin = Some(origin);
        state.config_unusable = false;
        Ok(())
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
    fn begin_connecting(
        &self,
    ) -> Result<(InstallOrigin, oneshot::Receiver<Result<(), LoadFailure>>), ConnectError> {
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
        state.phase = Phase::Connecting(sender);
        Ok((origin, receiver))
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
        // The marker of the reset that is repeated serves as well as a new one.
        if reset::mark(&self.paths).is_err()
            && !(retrying && reset::is_unfinished(&self.paths))
        {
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
        state.login = SavedLogin::default();
        let origin = state.origin.take();
        Ok(origin.filter(|_| matches!(before, Phase::Connected)))
    }

    /// Ends the reset. Only if nothing is left can Companion be set up again.
    fn end_reset(&self, activations: &Activations, mut leftovers: Vec<Leftover>) -> bool {
        if leftovers.is_empty() && reset::unmark(&self.paths).is_err() {
            leftovers.push(Leftover::Marker);
        }
        let mut state = self.state();
        if !leftovers.is_empty() {
            state.phase = Phase::ResetUnfinished(leftovers);
            return false;
        }
        state.phase = Phase::Idle;
        activations.restart();
        true
    }
}

/// Credentials for testing automatic login against a fixture server.
///
/// Users can't save a login yet, so this is the only source of credentials. It needs a
/// debug build, an isolated data directory and a server on this computer.
fn login_probe(origin: &InstallOrigin) -> Option<Credentials> {
    if !cfg!(debug_assertions)
        || std::env::var_os(DATA_DIR_VAR).is_none()
        || !origin.is_loopback()
    {
        return None;
    }
    let value = std::env::var(LOGIN_PROBE_VAR).ok()?;
    let (username, password) = value.split_once(':')?;
    Some(Credentials {
        username: username.into(),
        password: password.into(),
    })
}

/// Opens the first window. Must run on the main thread.
pub fn start(app: &AppHandle, arguments: &[String]) -> tauri::Result<()> {
    let (configured, resetting) = {
        let shell = app.state::<Shell>();
        let state = shell.state();
        (
            state.origin.is_some(),
            matches!(state.phase, Phase::Resetting),
        )
    };
    if resetting {
        // Links are refused, including one this launch was meant for.
        app.state::<Activations>().block();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = finish_reset(&app, reset::LAUNCH_PATIENCE).await;
        });
        return Ok(());
    }
    // Protocol links don't depend on the server being reachable. Before setup they wait
    // until Companion has connected to a server for the first time.
    if configured {
        dispatch::open(app);
    }
    if let Some(link) = activation::from_arguments(arguments) {
        dispatch::deliver(app, Source::Startup, link);
    }
    if !configured {
        open_setup(app)?;
        switch_to(app, SETUP);
        return Ok(());
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = connect(&app).await;
    });
    Ok(())
}

/// Loads the configured server in `main` and shows whichever window matches the result.
pub async fn connect(app: &AppHandle) -> Result<(), ConnectError> {
    let (origin, mut receiver) = app.state::<Shell>().begin_connecting()?;

    close_outdated_main(app, &origin).await;
    on_main_thread(app, move |app| {
        // A reset may have ended the attempt since. It closes `main` on this thread, so it
        // also catches a window that is being created right now.
        let current = matches!(
            app.state::<Shell>().state().phase,
            Phase::Connecting(_)
        );
        if current && load_main(app, &origin).is_err() {
            settle(app, Err(LoadFailure::Unexpected));
        }
    });

    let result = match tokio::time::timeout(CONNECT_TIMEOUT, &mut receiver).await {
        Ok(result) => result.unwrap_or(Err(LoadFailure::Unexpected)),
        Err(_) => {
            settle(app, Err(LoadFailure::TimedOut));
            // A result that arrived just before the time limit still counts.
            receiver
                .try_recv()
                .unwrap_or(Err(LoadFailure::TimedOut))
        }
    };
    on_main_thread(app, show_current);
    result.map_err(ConnectError::Failed)
}

/// Ends the session, removes everything Companion stored for the server and shows setup.
///
/// If something can't be removed, setup reports it instead and `main` stays closed until
/// another reset succeeds.
pub async fn reset(app: &AppHandle) -> Result<(), ResetError> {
    let connected = app
        .state::<Shell>()
        .begin_reset(&app.state::<Activations>())?;
    let signed_out = match connected {
        Some(origin) => sign_out(app, &origin).await,
        None => SignOut::NotConnected,
    };
    note(format_args!("reset: signing out on the server: {signed_out:?}"));
    finish_reset(app, reset::PATIENCE).await
}

/// Resets because the user confirmed it in Companion Settings in `main`.
async fn reset_from_main(app: &AppHandle, origin: &InstallOrigin) {
    // `setup` shows an unfinished reset, and a running one needs no second answer.
    if let Err(error @ ResetError::NotStarted) = reset(app).await
        && let Some(main) = app.get_webview_window(MAIN)
    {
        let entry = &app.state::<Shell>().settings_entry;
        let message = Message::ResetFailed {
            message: error.message(),
        };
        let _ = main.eval(entry.message_script(origin, &message));
    }
}

/// Does what the user asked for in Companion Settings in `main`, without making the caller,
/// other links or other sections wait. The page then shows the result.
fn follow_request(app: &AppHandle, origin: InstallOrigin, request: Request) {
    let tasks = match request {
        Request::Reset => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move { reset_from_main(&app, &origin).await });
            return;
        }
        Request::Settings(tasks) => tasks,
    };
    for task in tasks {
        let (app, origin) = (app.clone(), origin.clone());
        tauri::async_runtime::spawn_blocking(move || {
            let shell = app.state::<Shell>();
            let open_locally = app.state::<OpenLocally>();
            let trust = app.state::<Arc<TrustStore>>();
            shell.local_settings.perform(&origin, &open_locally, &trust, task, |message| {
                if let Some(main) = app.get_webview_window(MAIN) {
                    let _ = main.eval(shell.settings_entry.message_script(&origin, &message));
                }
            });
        });
    }
}

/// An Open locally link didn't work. `external` says whether another app followed it. Called
/// on a background thread.
pub fn link_failed(app: &AppHandle, notice: Notice, external: bool) {
    if app.state::<Shell>().record_link_failure(notice, external) {
        if [MAIN, SETUP].iter().any(|label| app.get_webview_window(label).is_some()) {
            show_link_failure(app);
        } else {
            // It appears there once the page has loaded.
            reopen(app);
        }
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
        let main = app.get_webview_window(MAIN);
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

/// Asks the server to end the session of the page shown in `main`.
async fn sign_out(app: &AppHandle, origin: &InstallOrigin) -> SignOut {
    let main = app
        .get_webview_window(MAIN)
        .filter(|main| main.url().is_ok_and(|url| origin.is_origin_of(&url)));
    let Some(main) = main else {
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
    let shell = app.state::<Shell>();
    let (sender, shown) = oneshot::channel();
    on_main_thread(app, |app| {
        show_reset_progress(app);
        let _ = sender.send(());
    });
    let _ = shown.await;

    let social_poster = app.state::<SocialPoster>().inner().clone();
    let stopped = tauri::async_runtime::spawn_blocking(move || social_poster.stop_all(SOCIAL_TIMEOUT));
    // Files that are still open are reported below.
    let stopped = stopped.await.unwrap_or(false);
    note(format_args!("reset: Social Poster stopped: {stopped}"));

    let mut session_ended = close_window(app, MAIN).await;
    if session_ended {
        shell.state().main_origin = None;
    }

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

    let mut leftovers = reset::remove_local_state(&shell.paths, patience).await;
    if !session_ended {
        leftovers.push(Leftover::Session);
    }
    note(format_args!("reset: left behind: {leftovers:?}"));
    let complete = shell.end_reset(&app.state::<Activations>(), leftovers);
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
        Ok(()) => switch_to(app, SETUP),
        // Without it nothing usable is left on screen. The next launch continues the reset.
        Err(_) => app.exit(1),
    }
}

/// Closes a window without asking [`closing`] and waits until its label is free. Returns
/// whether it is gone.
async fn close_window(app: &AppHandle, label: &'static str) -> bool {
    let (sender, closed) = oneshot::channel();
    on_main_thread(app, move |app| {
        let Some(window) = app.get_webview_window(label) else {
            let _ = sender.send(());
            return;
        };
        let sender = Mutex::new(Some(sender));
        window.on_window_event(move |event| {
            if matches!(event, WindowEvent::Destroyed)
                && let Some(sender) = sender.lock().unwrap().take()
            {
                let _ = sender.send(());
            }
        });
        let _ = window.destroy();
    });
    matches!(
        tokio::time::timeout(CLOSE_TIMEOUT, closed).await,
        Ok(Ok(()))
    )
}

/// Handles a second launch of Companion.
pub fn relaunched(app: &AppHandle, arguments: &[String]) {
    // The file manager or Social Poster window a link opens should stay in front, so only
    // an ordinary launch or an unfinished setup or reset brings Companion forward.
    let show = match activation::from_arguments(arguments) {
        Some(link) => dispatch::deliver(app, Source::SecondLaunch, link),
        None => true,
    };
    if show {
        match visible_window(app) {
            Some(window) => bring_forward(&window),
            None => reopen(app),
        }
    }
}

/// Only windows of Social Poster are left, which keep Companion running. Does nothing while
/// Companion is starting or connecting, because a window is about to appear then.
fn reopen(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = connect(&app).await;
    });
}

fn visible_window(app: &AppHandle) -> Option<WebviewWindow> {
    [MAIN, SETUP]
        .into_iter()
        .filter_map(|label| app.get_webview_window(label))
        .find(|window| window.is_visible().unwrap_or(false))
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

/// Shows the window `label` in place of the other one, so that there is never more than one
/// on screen.
fn switch_to(app: &AppHandle, label: &str) {
    let other = if label == MAIN { SETUP } else { MAIN };
    if let Some(other) = app.get_webview_window(other) {
        let _ = other.hide();
    }
    if let Some(window) = app.get_webview_window(label) {
        bring_forward(&window);
    }
}

/// Goes to Companion Settings in the visible window. Does nothing before setup is complete
/// or during a reset, when there is no origin.
fn open_settings(app: &AppHandle) {
    on_main_thread(app, |app| {
        let shell = app.state::<Shell>();
        let connected = {
            let state = shell.state();
            let Some(origin) = state.origin.clone() else {
                return;
            };
            matches!(state.phase, Phase::Connected).then_some(origin)
        };
        match (connected, app.get_webview_window(MAIN)) {
            (Some(origin), Some(main)) => {
                let _ = main.eval(shell.settings_entry.message_script(&origin, &Message::Open));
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
    if label == SETUP {
        // `main` may exist hidden and would keep the process running.
        if social::has_windows(app) {
            on_main_thread(app, |app| {
                if let Some(main) = app.get_webview_window(MAIN) {
                    let _ = main.destroy();
                }
            });
        } else {
            app.exit(0);
        }
    }
    true
}

/// Companion is about to end. If Social Poster is still preparing something, this holds that up
/// until its servers know that it is cancelled, for a few seconds at most.
pub fn exiting(app: &AppHandle, code: Option<i32>, api: &ExitRequestApi) {
    // They don't exist yet if Companion couldn't start.
    let (Some(shell), Some(social_poster)) =
        (app.try_state::<Shell>(), app.try_state::<SocialPoster>())
    else {
        return;
    };
    let mut ending = shell.ending.lock().unwrap();
    match *ending {
        Ending::No if social_poster.is_active() => {
            *ending = Ending::Waiting;
            let (app, social_poster) = (app.clone(), social_poster.inner().clone());
            tauri::async_runtime::spawn_blocking(move || {
                let stopped = social_poster.stop_all(SOCIAL_TIMEOUT);
                note(format_args!("Social Poster stopped before the end: {stopped}"));
                *app.state::<Shell>().ending.lock().unwrap() = Ending::Now;
                app.exit(code.unwrap_or(0));
            });
        }
        // Closing the last window asks again.
        Ending::Waiting => {}
        Ending::No | Ending::Now => return,
    }
    api.prevent_exit();
}

/// Ends the current connection attempt, if there is one.
fn settle(app: &AppHandle, result: Result<(), LoadFailure>) {
    let shell = app.state::<Shell>();
    let mut state = shell.state();
    if !matches!(state.phase, Phase::Connecting(_)) {
        return;
    }
    state.failure = result.err();
    let next = match result {
        Ok(()) => Phase::Connected,
        Err(_) => Phase::Idle,
    };
    if let Phase::Connecting(sender) = std::mem::replace(&mut state.phase, next) {
        let _ = sender.send(result);
    }
    drop(state);
    if result.is_ok() {
        dispatch::open(app);
    }
}

/// Receives what the native WebView of `main` reports. Runs inside its event handlers, so
/// it must return quickly and must not use windows directly.
struct MainObserver(AppHandle);

impl platform::Observer for MainObserver {
    fn takes_over(&self, document: Option<&Url>, target: &Url, redirected: bool) -> bool {
        let shell = self.0.state::<Shell>();
        let origin = shell.state().origin.clone();
        let request =
            shell
                .settings_entry
                .request(origin.as_ref(), document, target, redirected);
        match (origin, request) {
            (Some(origin), Some(Ok(request))) => follow_request(&self.0, origin, request),
            (_, Some(_)) => note(format_args!("Companion Settings sent a malformed request")),
            (_, None) => return false,
        }
        true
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
                    self.update_login(|login, _| login.requested(id, &url));
                }
                Ok(url) if guard::main_may_navigate(&url) => {}
                _ => self.follow_link(document.as_ref(), &target, redirected),
            },
            Event::Submitted { target } => {
                self.update_login(|login, origin| login.submitted(origin, &target));
            }
            Event::Credentials(credentials) => {
                self.update_login(|login, _| login.captured(credentials));
            }
            Event::Ended { id, url, outcome } => {
                let confirmed = self
                    .update_login(|login, origin| login.ended(origin, id, url.as_ref(), outcome));
                if let Some(confirmed) = confirmed {
                    note(format_args!(
                        "login confirmed, credentials captured: {}",
                        confirmed.credentials.is_some()
                    ));
                }
                on_load_ended(&self.0, url, outcome);
            }
            Event::Ready => {
                if let Some(credentials) = self.update_login(|login, _| login.page_ready()) {
                    on_main_thread(&self.0, move |app| submit_login(app, &credentials));
                }
                if self.0.state::<Shell>().state().link_failure.is_some() {
                    show_link_failure(&self.0);
                }
            }
        }
    }

    fn may_read_credentials(&self, page: &Url) -> bool {
        let shell = self.0.state::<Shell>();
        let state = shell.state();
        state.login.may_capture(state.origin.as_ref(), page)
    }
}

impl MainObserver {
    fn follow_link(&self, document: Option<&Url>, target: &str, redirected: bool) {
        let origin = self.0.state::<Shell>().state().origin.clone();
        let link = if guard::page_may_activate(origin.as_ref(), document, redirected) {
            Activation::parse(target)
        } else {
            Err(activation::Rejection::UntrustedPage)
        };
        dispatch::deliver(&self.0, Source::Page, link);
    }

    fn update_login<T>(
        &self,
        update: impl FnOnce(&mut SavedLogin, Option<&InstallOrigin>) -> T,
    ) -> T {
        update_login(&self.0, update)
    }
}

fn update_login<T>(
    app: &AppHandle,
    update: impl FnOnce(&mut SavedLogin, Option<&InstallOrigin>) -> T,
) -> T {
    let shell = app.state::<Shell>();
    let state = &mut *shell.state();
    let before = state.login.state();
    let result = update(&mut state.login, state.origin.as_ref());
    let after = state.login.state();
    if before != after {
        note(format_args!("automatic login: {after:?}"));
    }
    result
}

fn submit_login(app: &AppHandle, credentials: &Credentials) {
    let origin = app.state::<Shell>().state().origin.clone();
    let submitted = match (app.get_webview_window(MAIN), origin) {
        (Some(main), Some(origin)) => {
            let reporter = app.clone();
            main.eval_with_callback(login::submit_script(&origin, credentials), move |result| {
                if result != "true" {
                    update_login(&reporter, |login, _| login.form_missing());
                }
            })
            .is_ok()
        }
        _ => false,
    };
    if !submitted {
        update_login(app, |login, _| login.form_missing());
    }
}

fn on_load_ended(app: &AppHandle, url: Option<Url>, outcome: LoadOutcome) {
    let shell = app.state::<Shell>();
    let mut state = shell.state();
    match state.phase {
        Phase::Idle | Phase::Resetting | Phase::ResetUnfinished(_) => {}
        Phase::Connecting(_) => {
            drop(state);
            match react_while_connecting(outcome) {
                Reaction::Ignore => {}
                Reaction::Connected => settle(app, Ok(())),
                Reaction::Fail(failure) => settle(app, Err(failure)),
            }
        }
        Phase::Connected => {
            let on_configured_host = match (&state.origin, &url) {
                (Some(origin), Some(url)) => origin.same_host(url),
                _ => true,
            };
            if let Reaction::Fail(failure) = react_while_connected(outcome, on_configured_host) {
                state.failure = Some(failure);
                state.phase = Phase::Idle;
                drop(state);
                on_main_thread(app, show_current);
            }
        }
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
        switch_to(app, MAIN);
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
        Ok(()) => switch_to(app, SETUP),
        // Without a recovery window nothing usable is left on screen.
        Err(_) => app.exit(1),
    }
}

/// Runs `task` in a later turn of the main thread's event loop.
///
/// Going through the async runtime matters when the caller already is on the main thread:
/// `run_on_main_thread` would then run at once, and creating a window inside a WebView2
/// event handler deadlocks.
fn on_main_thread(app: &AppHandle, task: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || task(&handle));
    });
}

/// Closes `main` if it was created for another origin, and waits until its label is free.
async fn close_outdated_main(app: &AppHandle, origin: &InstallOrigin) {
    let outdated = app
        .state::<Shell>()
        .state()
        .main_origin
        .take_if(|created_for| created_for != origin)
        .is_some();
    if outdated {
        close_window(app, MAIN).await;
    }
}

fn load_main(app: &AppHandle, origin: &InstallOrigin) -> tauri::Result<()> {
    let url = origin.url().clone();
    if let Some(main) = app.get_webview_window(MAIN) {
        return main.navigate(url);
    }

    let shell = app.state::<Shell>();
    shell.paths.create()?;
    // While setup is open it reports progress, and `main` appears once it has loaded.
    let visible = app.get_webview_window(SETUP).is_none();
    let main = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::External(url))
        .title(TITLE)
        .inner_size(1280.0, 860.0)
        .min_inner_size(480.0, 400.0)
        .center()
        .visible(visible)
        .data_directory(shell.paths.main_profile())
        .initialization_script(
            shell
                .settings_entry
                .script(origin, shell.local_settings.offers_mappings(origin)),
        )
        // Tauri's handler would send local file paths to the page and break HTML file drops.
        .disable_drag_drop_handler()
        // Companion offers its own saved login, and two password managers would compete.
        .general_autofill_enabled(false)
        .on_navigation(guard::main_may_navigate)
        .build()?;
    shell.state().main_origin = Some(origin.clone());
    listen_for_shortcut(&main);
    observe_loads(&main)
}

fn listen_for_shortcut(window: &WebviewWindow) {
    let app = window.app_handle().clone();
    let _ = window.with_webview(move |webview| {
        if platform::on_settings_shortcut(&webview, move || open_settings(&app)).is_err() {
            note(format_args!("the settings shortcut is unavailable"));
        }
    });
}

fn observe_loads(main: &WebviewWindow) -> tauri::Result<()> {
    let app = main.app_handle().clone();
    main.with_webview(move |webview| {
        platform::remember_session(&webview);
        let observed = platform::observe(&webview, MainObserver(app.clone()));
        // Unobserved failures would leave the user on a blank page.
        if observed.is_err() {
            settle(&app, Err(LoadFailure::Unexpected));
        }
    })
}

/// Creates the window for Companion's bundled page, which it can never leave for another
/// site. The caller has to show it with [`switch_to`].
fn open_setup(app: &AppHandle) -> tauri::Result<()> {
    let setup = WebviewWindowBuilder::new(app, SETUP, WebviewUrl::App("index.html".into()))
        .title(TITLE)
        .inner_size(600.0, 640.0)
        .min_inner_size(360.0, 360.0)
        .center()
        .visible(false)
        .data_directory(app.state::<Shell>().paths.local_profile())
        .on_navigation(guard::is_local_ui)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build()?;
    listen_for_shortcut(&setup);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;
    use crate::activation::Outcome;
    use crate::open_locally::failure::Failure;
    use crate::test_dir::TempDir;

    fn configured(dir: &TempDir) -> (Shell, Activations) {
        let paths = dir.paths();
        paths.create().unwrap();
        config::save(
            &paths.config_file(),
            &InstallOrigin::parse("https://cc.example").unwrap(),
        )
        .unwrap();
        let activations = Activations::default();
        activations.open(Instant::now());
        (Shell::new(paths), activations)
    }

    fn link() -> Activation {
        Activation::parse("creatorcrate-open://open?v=2&path=a").unwrap()
    }

    fn other_origin() -> InstallOrigin {
        InstallOrigin::parse("https://other.example").unwrap()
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
        let (_, mut attempt) = shell.begin_connecting().unwrap();
        assert_eq!(shell.begin_connecting().unwrap_err(), ConnectError::Busy);

        // Not connected yet, so there is no session to end on the server.
        assert_eq!(shell.begin_reset(&activations), Ok(None));
        assert!(
            matches!(attempt.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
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

        for shell in [&shell, &Shell::new(dir.paths())] {
            let state = shell.setup_state();
            assert!(state.origin.is_none() && state.failure.is_none() && !state.config_unusable);
            assert!(shell.setup_state().leftovers.is_none());
            assert_eq!(
                shell.begin_connecting().unwrap_err(),
                ConnectError::NotConfigured
            );
        }
        assert_eq!(activations.accept(link(), Instant::now()), Outcome::Held);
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

        let relaunched = Shell::new(dir.paths());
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
        reset::mark(&dir.paths()).unwrap();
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
}
