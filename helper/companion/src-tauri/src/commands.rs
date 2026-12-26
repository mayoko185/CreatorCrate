//! Commands of the local setup window.
//!
//! These are async because Tauri runs synchronous commands inside a WebView event handler,
//! where opening another window deadlocks on Windows.

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, Manager, WebviewWindow};

use crate::activation::Kind;
use crate::connection::{FailureText, LoadFailure};
use crate::guard;
use crate::local_settings::{HandlerView, Task};
use crate::open_locally::handler::HandlerStatus;
use crate::origin::InstallOrigin;
use crate::reset::Leftover;
use crate::shell::{self, ConnectError, ResetError, ResetInProgress, Shell};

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
    /// See [`shell::SetupState::resettable`].
    resettable: bool,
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
#[serde(rename_all = "camelCase")]
pub struct LeftoverView {
    text: &'static str,
    path: Option<String>,
    /// A login may still be in the password storage. Otherwise other programs may be in the way.
    saved_login: bool,
}

impl From<(Leftover, Option<PathBuf>)> for LeftoverView {
    fn from((leftover, path): (Leftover, Option<PathBuf>)) -> Self {
        Self {
            text: leftover.text(),
            path: path.map(|path| path.display().to_string()),
            saved_login: matches!(leftover, Leftover::SavedLogin(_) | Leftover::LoginRecord),
        }
    }
}

const RESET_FIRST: &str = "Finish resetting Companion first.";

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
        resettable: state.resettable,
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

/// Which app opens the links of `link`. Changes nothing.
#[tauri::command]
pub async fn get_browser_link(
    app: AppHandle,
    window: WebviewWindow,
    link: Kind,
) -> Result<HandlerView, CommandError> {
    authorize(&window)?;
    browser_link(app, link, None).await
}

/// Makes Companion the app that opens the links of `link`, because the user asked for it. `seen`
/// is what they agreed to replace. If that has changed, nothing else does.
#[tauri::command]
pub async fn register_browser_link(
    app: AppHandle,
    window: WebviewWindow,
    link: Kind,
    seen: HandlerStatus,
) -> Result<HandlerView, CommandError> {
    authorize(&window)?;
    browser_link(app, link, Some(seen)).await
}

/// The registry and files may answer slowly, and nothing else should have to wait for them.
async fn browser_link(
    app: AppHandle,
    link: Kind,
    seen: Option<HandlerStatus>,
) -> Result<HandlerView, CommandError> {
    let done = tauri::async_runtime::spawn_blocking(move || {
        let view = app.state::<Shell>().browser_link(link, seen);
        if view.is_ok() && seen.is_some() {
            // CreatorCrate may still have Companion Settings open, hidden behind `setup`.
            shell::section_changed(&app, match link {
                Kind::OpenLocally => Task::Handler(None),
                Kind::SocialPoster => Task::SocialHandler(None),
            });
        }
        view
    });
    match done.await {
        Ok(view) => view.map_err(|ResetInProgress| CommandError::general(RESET_FIRST)),
        Err(_) => Err(CommandError::general("Something went wrong. Try again.")),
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
            return Err(CommandError::general(RESET_FIRST));
        }
        Err(ConnectError::NotConfigured) => {
            return Err(CommandError::general("Enter an address first."));
        }
    };
    Ok(ConnectView { failure })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::VaultError;

    /// The capability alone would keep other windows out, but a mistake there must not be enough.
    #[test]
    fn every_command_checks_its_caller_before_anything_else() {
        let source = include_str!("commands.rs").split("#[cfg(test)]").next().unwrap();
        let commands: Vec<_> = source.split("#[tauri::command]").skip(1).collect();
        assert_eq!(commands.len(), 6);
        for command in commands {
            let (signature, body) = command.split_once('{').unwrap();
            assert!(signature.contains("window: WebviewWindow"), "{signature}");
            assert!(body.trim_start().starts_with("authorize(&window)?;"), "{signature}");
        }
    }

    /// What `setup.js` sends.
    #[test]
    fn browser_links_are_named_as_in_the_page() {
        let read = |name: &str| serde_json::from_value::<Kind>(name.into());
        assert_eq!(read("openLocally").unwrap(), Kind::OpenLocally);
        assert_eq!(read("socialPoster").unwrap(), Kind::SocialPoster);
        for unknown in ["", "OpenLocally", "creatorcrate-open", "https"] {
            assert!(read(unknown).is_err(), "{unknown}");
        }
        let script = include_str!("../../ui/setup.js");
        for part in [
            "createBrowserLink('openLocally', 'Open locally', 'creatorcrate-open://')",
            "createBrowserLink('socialPoster', 'Social Poster', 'creatorcrate-social://')",
            "invoke('get_browser_link', { link: link.name })",
            "invoke('register_browser_link', { link: link.name, seen })",
        ] {
            assert!(script.contains(part), "{part}");
        }
    }

    /// `setup` and Companion Settings in `main` can't share a script, but must say the same.
    #[test]
    fn browser_links_are_described_as_in_companion_settings() {
        let block = |script: &str| {
            let start = script.find("const createHandlers = (links) => ({").unwrap();
            let rest = &script[start..];
            let end = rest.find("const UNKNOWN_HANDLER = ").unwrap();
            let end = end + rest[end..].find(';').unwrap();
            rest[..end].lines().map(str::trim).collect::<Vec<_>>().join("\n")
        };
        assert_eq!(
            block(include_str!("../../ui/setup.js")),
            block(include_str!("settings_entry.js"))
        );
    }

    /// `setup.js` shows other advice for the password storage than for files.
    #[test]
    fn an_unfinished_reset_tells_the_saved_login_from_files() {
        let view = |leftover, path: Option<&str>| {
            serde_json::to_value(LeftoverView::from((leftover, path.map(PathBuf::from)))).unwrap()
        };
        for error in [VaultError::Locked, VaultError::Unavailable, VaultError::Failed] {
            let leftover = Leftover::SavedLogin(error);
            assert_eq!(
                view(leftover, None),
                serde_json::json!({ "text": leftover.text(), "path": null, "savedLogin": true })
            );
        }
        assert_eq!(view(Leftover::LoginRecord, Some("x"))["savedLogin"], true);
        for leftover in [
            Leftover::Profile,
            Leftover::Session,
            Leftover::InstallUrl,
            Leftover::LoginPause,
            Leftover::SocialPoster,
        ] {
            assert_eq!(view(leftover, Some("x"))["savedLogin"], false);
        }
        let script = include_str!("../../ui/setup.js");
        for part in [
            "element('unfinished-login').hidden = !leftovers.some(({ savedLogin }) => savedLogin);",
            "element('unfinished-files').hidden = leftovers.every(({ savedLogin }) => savedLogin);",
        ] {
            assert!(script.contains(part), "{part}");
        }
    }
}
