//! Whether some of CreatorCrate's dialogs open in windows of their own, see [`detached`] and [`media`].
//! The user switches this in Companion Settings, for all windows of CreatorCrate. Nothing else does.
//!
//! The scripts in the pages know it as well, so that nothing at all happens there while it is off. What
//! they know may be old, so Companion refuses such a window by itself. Windows that are open already stay
//! as they are.

use serde::Serialize;
use tauri::{AppHandle, Manager};

use super::{Phase, Shell, on_main_thread, tell, tell_everyone};
use crate::detached;
use crate::diagnostics::note;
use crate::media;
use crate::settings_entry::Message;

const NOT_SAVED: &str = "This couldn’t be changed, because Companion can’t save its settings. Make sure that Companion may write to its data folder, then try again.";
const RESETTING: &str = "This couldn’t be changed, because Companion is being reset.";

/// What the pages know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DialogsState {
    pub enabled: bool,
    /// Grows with every change, so that no page takes an older one for the latest.
    pub revision: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct DialogsView {
    #[serde(flatten)]
    pub state: DialogsState,
    /// How the change went that the user has asked for in this window.
    pub result: Option<DialogsResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DialogsResult {
    ok: bool,
    text: &'static str,
}

impl DialogsView {
    /// For the windows in which nobody has asked for a change.
    pub fn without_result(&self) -> Self {
        Self { state: self.state, result: None }
    }
}

impl Shell {
    pub fn detached_dialogs_enabled(&self) -> bool {
        self.dialogs().enabled
    }

    pub(super) fn dialogs(&self) -> DialogsState {
        let state = self.state();
        DialogsState { enabled: state.detached_dialogs_enabled, revision: state.dialogs_revision }
    }

    /// Only counts once it is saved. Otherwise everything stays as the file says, so that the next launch
    /// has no surprise. May block.
    fn switch_dialogs(&self, enabled: bool) -> Result<(), &'static str> {
        let mut state = self.state();
        if matches!(state.phase, Phase::Resetting | Phase::ResetUnfinished(_)) {
            return Err(RESETTING);
        }
        let before = state.detached_dialogs_enabled;
        state.detached_dialogs_enabled = enabled;
        let saved = self.sync_config(&mut state);
        if !saved {
            state.detached_dialogs_enabled =
                state.on_disk.as_ref().map_or(before, |config| config.detached_dialogs_enabled);
            // Unless something else waits to be saved, the file is up to date again.
            self.sync_config(&mut state);
        }
        if state.detached_dialogs_enabled != before {
            state.dialogs_revision += 1;
        }
        drop(state);
        self.saved_login_changed();
        if saved { Ok(()) } else { Err(NOT_SAVED) }
    }
}

/// The user has used the switch in the window `label`. This saves it before anything else happens, like a
/// logout, so that two changes can't overtake each other. May run inside of a WebView event handler.
pub(super) fn switch(app: &AppHandle, label: &str, enabled: bool) {
    let switched = app.state::<Shell>().switch_dialogs(enabled);
    note(format_args!("dialogs in windows of their own: {enabled}, {switched:?}"));
    if switched.is_ok() && !enabled {
        // What a page has asked for, but not got yet.
        detached::disarm(app);
        media::disarm(app);
    }
    let result = match switched {
        Ok(()) => DialogsResult { ok: true, text: "" },
        Err(text) => DialogsResult { ok: false, text },
    };
    let label = label.to_owned();
    on_main_thread(app, move |app| {
        let shell = app.state::<Shell>();
        let origin = shell.state().origin.clone();
        if let Some(origin) = origin {
            // As it is by now.
            let view = DialogsView { state: shell.dialogs(), result: Some(result) };
            tell_everyone(app, Some(&label), &origin, Message::DetachedDialogs(view));
        }
    });
}

/// Tells the page in the window `label`, as it is when this runs on the main thread. So the latest call
/// always shows the latest state.
pub(super) fn show_in(app: &AppHandle, label: &str) {
    let label = label.to_owned();
    on_main_thread(app, move |app| {
        let shell = app.state::<Shell>();
        let origin = shell.state().origin.clone();
        if let Some(origin) = origin {
            let view = DialogsView { state: shell.dialogs(), result: None };
            tell(app, &label, &origin, &Message::DetachedDialogs(view));
        }
    });
}

#[cfg(test)]
mod tests;
