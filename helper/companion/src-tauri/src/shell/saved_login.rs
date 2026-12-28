//! Connects the decisions in `login` with the vault, the configuration and the window.
//!
//! Only `gate` allows access to the vault. It is held for as long as the vault takes, always
//! by a background thread, and taken before the state, which is never locked meanwhile. What
//! the vault answers counts only if the install URL is still the same and no reset has begun.

use std::sync::{MutexGuard, PoisonError};
use std::{fmt, fs, io};

use serde::Serialize;
use tauri::Url;

use super::{Phase, Shell, State};
use crate::config::{self, Config};
use crate::credentials::Credentials;
use crate::diagnostics::note;
use crate::files::{self, Access};
use crate::login::{PendingSaveOffer, SavedLogin};
use crate::origin::InstallOrigin;
use crate::paths::Paths;
use crate::settings_entry::SavedLoginAction;
use crate::vault::{VaultError, VaultStatus};

/// Everything a user interface may know. Contains nothing that a user entered, except for
/// what they decided.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLoginSnapshot {
    /// Whether a login can be saved for this server at all.
    pub https_eligible: bool,
    pub has_saved_login: bool,
    pub pending_offer: PendingSaveOffer,
    /// The user logged out and hasn't signed in by hand since.
    pub auto_login_paused: bool,
    /// `None` until the vault has answered for the first time.
    pub vault_status: Option<VaultStatus>,
    /// A fixed text.
    pub last_error: Option<&'static str>,
}

/// What the page in `main` learns: the current state and, after the user asked for something,
/// how that went.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct SavedLoginView {
    #[serde(flatten)]
    pub snapshot: SavedLoginSnapshot,
    pub result: Option<ActionResult>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ActionResult {
    action: &'static str,
    ok: bool,
    /// Why it failed, a fixed text.
    text: Option<&'static str>,
}

impl ActionResult {
    pub fn new(action: SavedLoginAction, result: Result<(), SavedLoginError>) -> Self {
        Self {
            action: match action {
                SavedLoginAction::Accept(_) => "accept",
                SavedLoginAction::Dismiss(_) => "dismiss",
                SavedLoginAction::Forget => "forget",
            },
            ok: result.is_ok(),
            text: result.err().map(SavedLoginError::message),
        }
    }
}

/// What the user asked for, and what was on screen at that moment. By the time the vault is
/// free, another login could be offered or another server configured.
#[derive(Clone, Copy, Debug)]
pub struct Answer {
    action: SavedLoginAction,
    epoch: u64,
    offer: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedLoginError {
    /// The offer that the user saw doesn't exist, or not any more.
    NothingPending,
    /// The install URL was changed or Companion was reset meanwhile.
    Interrupted,
    /// Companion couldn't record in its configuration that the vault will contain a login. A
    /// reset might miss it then, so it wasn't saved.
    NotRecorded,
    Vault(VaultError),
}

impl SavedLoginError {
    pub fn message(self) -> &'static str {
        match self {
            Self::NothingPending => "There is no login to save. Sign in again.",
            Self::Interrupted => "Companion was reset or connected to another server meanwhile.",
            Self::NotRecorded => CONFIG_ERROR,
            Self::Vault(error) => error.message(),
        }
    }
}

impl fmt::Display for SavedLoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

const CONFIG_ERROR: &str = "Companion couldn’t save its settings. Make sure that it may write to its data folder.";

/// Whether the user logged out in an earlier run that couldn't save it in the configuration.
/// If that can't be told, it counts as noted.
pub(super) fn is_pause_noted(paths: &Paths) -> bool {
    match fs::symlink_metadata(paths.login_pause()) {
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

type Listener = Box<dyn Fn(&SavedLoginSnapshot) + Send>;

#[derive(Default)]
pub(super) struct Notifier {
    listener: Option<Listener>,
    latest: Option<SavedLoginSnapshot>,
}

impl State {
    /// What has to be in the configuration file.
    pub(super) fn config(&self) -> Option<Config> {
        Some(Config {
            origin: self.origin.clone()?,
            auto_login_paused: self.login.is_paused(),
            saved_logins: self.saved_logins.clone(),
            main_window: self.main_window,
            detached_dialogs_enabled: self.detached_dialogs_enabled,
        })
    }

    fn secure_origin(&self) -> Option<InstallOrigin> {
        self.origin.clone().filter(InstallOrigin::is_https)
    }

    fn record(&mut self, origin: &InstallOrigin) {
        if !self.saved_logins.contains(origin) {
            self.saved_logins.push(origin.clone());
        }
    }

    fn unrecord(&mut self, origin: &InstallOrigin) {
        self.saved_logins.retain(|recorded| recorded != origin);
    }

    /// Whether `answer` still means what the user saw.
    fn check(&self, answer: &Answer) -> Result<(), SavedLoginError> {
        if self.epoch != answer.epoch {
            return Err(SavedLoginError::Interrupted);
        }
        match answer.action {
            SavedLoginAction::Forget => Ok(()),
            SavedLoginAction::Accept(_) | SavedLoginAction::Dismiss(_)
                if answer.offer.is_some() && self.login.offer_number() == answer.offer =>
            {
                Ok(())
            }
            _ => Err(SavedLoginError::NothingPending),
        }
    }

    fn snapshot(&self) -> SavedLoginSnapshot {
        let Some(origin) = &self.origin else {
            return SavedLoginSnapshot::default();
        };
        let knowledge = self.login.knowledge();
        let config_error = self.config_unsaved.then_some(CONFIG_ERROR);
        SavedLoginSnapshot {
            https_eligible: origin.is_https(),
            has_saved_login: knowledge
                .exists
                .unwrap_or_else(|| self.saved_logins.contains(origin)),
            pending_offer: self.login.pending_offer(),
            auto_login_paused: self.login.is_paused(),
            vault_status: knowledge.status,
            last_error: knowledge.error.map(VaultError::message).or(config_error),
        }
    }
}

impl Shell {
    fn gate(&self) -> MutexGuard<'_, ()> {
        // It protects no data that a panic could have left incomplete.
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the login state and saves what has to outlast a restart, before anything else
    /// happens: a logout is recorded before its request leaves. Returns whether the caller has
    /// to call [`Self::read_vault`].
    pub(super) fn update_login<T>(
        &self,
        update: impl FnOnce(&mut SavedLogin, Option<&InstallOrigin>) -> T,
    ) -> (T, bool) {
        let mut state = self.state();
        let result = self.update(&mut state, update);
        let wanted = state.login.take_vault_request();
        drop(state);
        self.saved_login_changed();
        (result, wanted)
    }

    fn update<T>(
        &self,
        state: &mut State,
        update: impl FnOnce(&mut SavedLogin, Option<&InstallOrigin>) -> T,
    ) -> T {
        let before = state.login.state();
        let result = update(&mut state.login, state.origin.as_ref());
        let after = state.login.state();
        if before != after {
            note(format_args!("automatic login: {after:?}"));
        }
        self.sync_config(state);
        result
    }

    /// Writes the configuration if it has changed. After a failure every later call tries
    /// again. Returns whether the file is up to date.
    ///
    /// If it can't be replaced, the old one may still allow signing in automatically. So that
    /// this doesn't happen after a restart, a logout is noted in a file of its own then.
    pub(super) fn sync_config(&self, state: &mut State) -> bool {
        if matches!(state.phase, Phase::Resetting | Phase::ResetUnfinished(_)) {
            return false;
        }
        let Some(config) = state.config() else {
            return false;
        };
        let saved = state.on_disk.as_ref() == Some(&config)
            || config::save(&self.paths.config_file(), &config).is_ok();
        if saved {
            state.on_disk = Some(config);
            self.remove_pause_note(state);
        } else {
            if !state.config_unsaved {
                note(format_args!("the configuration can't be saved"));
            }
            if config.auto_login_paused && !state.pause_noted {
                let noted = files::replace(&self.paths.login_pause(), b"", Access::Default);
                state.pause_noted = noted.is_ok();
                note(format_args!("the logout is noted separately: {}", state.pause_noted));
            }
        }
        state.config_unsaved = !saved;
        saved
    }

    /// The configuration is up to date, so it alone decides. If the note can't be deleted, the
    /// next launch doesn't sign in automatically, and every later call tries again.
    pub(super) fn remove_pause_note(&self, state: &mut State) {
        if state.pause_noted {
            state.pause_noted = files::remove(&self.paths.login_pause()).is_err();
        }
    }

    /// The document of `window` is complete. It only counts while CreatorCrate is shown: a page
    /// that arrives after the time limit stays hidden and must not sign anyone in.
    pub(super) fn page_ready(&self, window: &str) -> bool {
        let connected = matches!(self.state().phase, Phase::Connected);
        let ((), wanted) = self.update_login(|login, _| {
            if connected {
                login.page_ready(window);
            } else {
                login.leave_page(window);
            }
        });
        wanted
    }

    pub(super) fn may_capture(&self, page: &tauri::Url) -> bool {
        let state = self.state();
        matches!(state.phase, Phase::Connected)
            && state.login.may_capture(state.origin.as_ref(), page)
    }

    /// Whether credentials that [`Self::read_vault`] returned for `window` may still be submitted
    /// there.
    pub(super) fn attempt_origin(&self, window: &str) -> Option<InstallOrigin> {
        let state = self.state();
        let current = matches!(state.phase, Phase::Connected)
            && state.login.attempting_window() == Some(window);
        state.secure_origin().filter(|_| current)
    }

    /// Looks up the login of the configured server. Returns it if it has to be submitted now, and
    /// the only window where. May block.
    pub(super) fn read_vault(&self) -> Option<(String, Credentials)> {
        let _gate = self.gate();
        let (origin, epoch) = {
            let state = self.state();
            (state.secure_origin()?, state.epoch)
        };
        let result = self.vault.load(&origin.to_string());
        let status = match &result {
            Err(VaultError::Locked) => VaultStatus::Locked,
            Err(VaultError::Unavailable) => VaultStatus::Unavailable,
            _ => self.vault.status(),
        };
        let credentials = {
            let state = &mut *self.state();
            if state.epoch != epoch {
                return None;
            }
            let credentials =
                self.update(state, |login, _| login.vault_answered(result, status));
            match state.login.knowledge().exists {
                Some(true) => state.record(&origin),
                Some(false) => state.unrecord(&origin),
                None => {}
            }
            self.sync_config(state);
            credentials
        };
        self.saved_login_changed();
        credentials
    }

    /// The part of a reset that needs the vault. Tries every login, whatever happens to the
    /// others. May block.
    pub(super) fn remove_saved_logins(&self) -> Result<(), VaultError> {
        // Waits for a login that is being saved right now, so that it is found.
        let _gate = self.gate();
        let targets = self.state().reset_targets.clone();
        let mut result = Ok(());
        for target in targets {
            result = result.and(self.vault.remove(&target.origin.to_string(), target.recorded));
        }
        result
    }

    /// Calls the listener if anything has changed. The state must not be locked.
    pub(super) fn saved_login_changed(&self) {
        let mut notifier = self.notifier.lock().unwrap_or_else(PoisonError::into_inner);
        if notifier.listener.is_none() {
            return;
        }
        // While the notifier is locked, so that the latest snapshot is also reported last.
        let snapshot = self.state().snapshot();
        if notifier.latest.as_ref() != Some(&snapshot) {
            if let Some(listener) = &notifier.listener {
                listener(&snapshot);
            }
            notifier.latest = Some(snapshot);
        }
    }
}

/// For Companion Settings and the question whether to save a login.
impl Shell {
    /// What to tell the page `document` in `main`: nothing unless it is CreatorCrate's, and
    /// CreatorCrate is shown.
    pub(super) fn saved_login_for_main(
        &self,
        document: Option<&Url>,
    ) -> Option<(InstallOrigin, SavedLoginSnapshot)> {
        let state = self.state();
        let origin = state.origin.clone()?;
        let shown = matches!(state.phase, Phase::Connected)
            && document.is_some_and(|document| origin.is_origin_of(document));
        shown.then(|| (origin, state.snapshot()))
    }

    /// `listener` gets the current snapshot at once and then every different one, on any
    /// thread, possibly inside a WebView event handler. It must return quickly and must not
    /// call the shell.
    pub fn on_saved_login_change(
        &self,
        listener: impl Fn(&SavedLoginSnapshot) + Send + 'static,
    ) {
        *self.notifier.lock().unwrap_or_else(PoisonError::into_inner) = Notifier {
            listener: Some(Box::new(listener)),
            latest: None,
        };
        self.saved_login_changed();
    }

    /// Has to be called at once when the user asks for `action`. Refuses to answer an offer
    /// that isn't the one they saw.
    pub(super) fn answer(&self, action: SavedLoginAction) -> Result<Answer, SavedLoginError> {
        let state = self.state();
        if let SavedLoginAction::Accept(seen) | SavedLoginAction::Dismiss(seen) = action
            && (seen == PendingSaveOffer::None || seen != state.login.pending_offer())
        {
            return Err(SavedLoginError::NothingPending);
        }
        if !matches!(state.phase, Phase::Connected) {
            return Err(SavedLoginError::Interrupted);
        }
        Ok(Answer {
            action,
            epoch: state.epoch,
            offer: state.login.offer_number(),
        })
    }

    /// Does what the user asked for. May block, except for [`SavedLoginAction::Dismiss`].
    pub(super) fn perform(&self, answer: &Answer) -> Result<(), SavedLoginError> {
        let result = match answer.action {
            SavedLoginAction::Accept(_) => self.save_offered(answer),
            SavedLoginAction::Dismiss(_) => self.dismiss_offered(answer),
            SavedLoginAction::Forget => self.forget(answer),
        };
        self.saved_login_changed();
        result
    }

    /// The user agreed to save the offered login. If that fails, the offer stays, so that they
    /// can try again.
    fn save_offered(&self, answer: &Answer) -> Result<(), SavedLoginError> {
        let _gate = self.gate();
        let (origin, epoch, credentials, known) = {
            let state = &mut *self.state();
            state.check(answer)?;
            let origin = state.secure_origin().ok_or(SavedLoginError::NothingPending)?;
            let offered = state.login.offered().cloned();
            let credentials = offered.ok_or(SavedLoginError::NothingPending)?;
            // Before the vault, so that no interruption can leave a login that a reset
            // doesn't know about.
            let known = state.saved_logins.contains(&origin);
            state.record(&origin);
            if !self.sync_config(state) {
                if !known {
                    state.unrecord(&origin);
                }
                return Err(SavedLoginError::NotRecorded);
            }
            (origin, state.epoch, credentials, known)
        };
        let result = self.vault.save(&origin.to_string(), &credentials);
        let state = &mut *self.state();
        // Otherwise a reset would insist on deleting a login that doesn't exist. `gate` is
        // still held, so no other login can have been saved for this server meanwhile. That is
        // why this also holds if another server was configured. A reset that has begun keeps
        // its own list, which stays as it is.
        if !known && result.is_err_and(VaultError::definitely_unwritten) {
            state.unrecord(&origin);
            self.sync_config(state);
        }
        if state.epoch != epoch {
            return Err(SavedLoginError::Interrupted);
        }
        self.update(state, |login, _| match result {
            Ok(()) => login.saved(),
            Err(error) => login.vault_failed(error),
        });
        result.map_err(SavedLoginError::Vault)
    }

    /// The user doesn't want to save the offered login.
    fn dismiss_offered(&self, answer: &Answer) -> Result<(), SavedLoginError> {
        let state = &mut *self.state();
        state.check(answer)?;
        self.update(state, |login, _| login.withdraw_offer());
        Ok(())
    }

    /// The user wants the saved login deleted. Even if that fails, it isn't used any more.
    fn forget(&self, answer: &Answer) -> Result<(), SavedLoginError> {
        let paused = {
            let state = &mut *self.state();
            state.check(answer)?;
            let paused = state.login.is_paused();
            // At once, even if something else is using the vault.
            self.update(state, |login, _| login.forget());
            paused
        };
        self.saved_login_changed();
        self.remove_configured(answer, paused)
    }

    fn remove_configured(&self, answer: &Answer, paused: bool) -> Result<(), SavedLoginError> {
        let _gate = self.gate();
        let (origin, epoch, recorded) = {
            let state = self.state();
            state.check(answer)?;
            let Some(origin) = state.secure_origin() else {
                // Nothing was ever saved for it.
                return Ok(());
            };
            let recorded = state.saved_logins.contains(&origin);
            (origin, state.epoch, recorded)
        };
        let result = self.vault.remove(&origin.to_string(), recorded);
        let state = &mut *self.state();
        if state.epoch != epoch {
            return Err(SavedLoginError::Interrupted);
        }
        if result.is_ok() {
            state.unrecord(&origin);
        }
        self.update(state, |login, _| match result {
            Ok(()) => login.forgotten(paused),
            Err(error) => login.vault_failed(error),
        });
        result.map_err(SavedLoginError::Vault)
    }
}

#[cfg(test)]
mod tests;
