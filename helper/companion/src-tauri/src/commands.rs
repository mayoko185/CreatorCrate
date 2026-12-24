//! Commands of the local setup window.
//!
//! These are async because Tauri runs synchronous commands inside a WebView event handler,
//! where opening another window deadlocks on Windows.

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, Manager, WebviewWindow};

use crate::connection::{FailureText, LoadFailure};
use crate::guard;
use crate::origin::InstallOrigin;
use crate::reset::Leftover;
use crate::shell::{self, ConnectError, ResetError, Shell};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupView {
    install_url: Option<String>,
    version: &'static str,
    config_unusable: bool,
    failure: Option<FailureText>,
    resetting: bool,
    /// What an unfinished reset left behind.
    reset_leftovers: Option<Vec<LeftoverView>>,
    link_failure: Option<LinkFailureView>,
}

/// Why the latest Open locally link didn't work.
#[derive(Serialize)]
pub struct LinkFailureView {
    /// Tells it from an earlier one with the same text, which may have been dismissed.
    id: u64,
    message: &'static str,
}

/// `failure` is `None` when `main` has taken over and this window is closing.
#[derive(Serialize)]
pub struct ConnectView {
    failure: Option<FailureText>,
}

#[derive(Serialize)]
pub struct LeftoverView {
    text: &'static str,
    path: Option<String>,
}

impl From<(Leftover, Option<PathBuf>)> for LeftoverView {
    fn from((leftover, path): (Leftover, Option<PathBuf>)) -> Self {
        Self {
            text: leftover.text(),
            path: path.map(|path| path.display().to_string()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CommandError {
    /// The text belongs to the address field.
    invalid: bool,
    message: &'static str,
}

impl CommandError {
    fn general(message: &'static str) -> Self {
        Self {
            invalid: false,
            message,
        }
    }
}

/// Accepts only calls from Companion's own page in `setup`.
fn authorize(window: &WebviewWindow) -> Result<(), CommandError> {
    match window.url() {
        Ok(url) if guard::is_authorized_caller(window.label(), &url) => Ok(()),
        _ => Err(CommandError::general("Not allowed.")),
    }
}

#[tauri::command]
pub async fn get_setup_state(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<SetupView, CommandError> {
    authorize(&window)?;
    let shell = app.state::<Shell>();
    let state = shell.setup_state();
    Ok(SetupView {
        install_url: state.origin.map(|origin| origin.to_string()),
        version: env!("CARGO_PKG_VERSION"),
        config_unusable: state.config_unusable,
        failure: state.failure.map(LoadFailure::text),
        resetting: state.resetting,
        reset_leftovers: state
            .leftovers
            .map(|leftovers| leftovers.into_iter().map(LeftoverView::from).collect()),
        link_failure: shell.link_failure_for_setup().map(|(id, notice)| LinkFailureView {
            id,
            message: notice.message,
        }),
    })
}

#[tauri::command]
pub async fn save_install_url(
    app: AppHandle,
    window: WebviewWindow,
    url: String,
) -> Result<ConnectView, CommandError> {
    authorize(&window)?;
    let origin = InstallOrigin::parse(&url).map_err(|error| CommandError {
        invalid: true,
        message: error.message(),
    })?;
    app.state::<Shell>().save_origin(origin).map_err(|_| {
        CommandError::general(
            "The address couldn’t be saved. Check that this computer has free disk space, then try again.",
        )
    })?;
    connect(&app).await
}

#[tauri::command]
pub async fn retry_connection(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<ConnectView, CommandError> {
    authorize(&window)?;
    connect(&app).await
}

/// If the reset is unfinished, `get_setup_state` tells what is left.
#[tauri::command]
pub async fn reset_app(app: AppHandle, window: WebviewWindow) -> Result<(), CommandError> {
    authorize(&window)?;
    match shell::reset(&app).await {
        Ok(()) | Err(ResetError::Unfinished) => Ok(()),
        Err(error) => Err(CommandError::general(error.message())),
    }
}

async fn connect(app: &AppHandle) -> Result<ConnectView, CommandError> {
    let failure = match shell::connect(app).await {
        Ok(()) => None,
        Err(ConnectError::Failed(failure)) => Some(failure.text()),
        Err(ConnectError::Busy) => {
            return Err(CommandError::general("Companion is already connecting."));
        }
        Err(ConnectError::Resetting) => {
            return Err(CommandError::general("Finish resetting Companion first."));
        }
        Err(ConnectError::NotConfigured) => {
            return Err(CommandError::general("Enter an address first."));
        }
    };
    Ok(ConnectView { failure })
}
