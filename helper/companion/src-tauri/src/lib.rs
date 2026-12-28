mod activation;
mod alert;
mod chrome;
mod commands;
mod config;
mod connection;
mod context_menu;
mod credentials;
mod detached;
mod diagnostics;
mod dispatch;
mod external_links;
mod files;
mod guard;
mod lifecycle;
mod local_settings;
mod login;
mod maintenance;
mod media;
mod open_locally;
mod origin;
mod paths;
mod platform;
mod reset;
mod settings_entry;
mod shell;
mod social;
#[cfg(test)]
mod test_dir;
mod vault;

// `#[implement]` from the `windows` crate generates paths into `windows_core`, which isn't a
// direct dependency. This lets them resolve to the imports below.
#[cfg(windows)]
extern crate self as windows_core;
#[cfg(windows)]
use windows::core::{
    AsImpl, ComObject, ComObjectInner, ComObjectInterface, DYNAMIC_CAST_IID, GUID, HRESULT,
    IInspectable, IInspectable_Vtbl, IUnknown, IUnknownImpl, Interface, InterfaceRef,
    StaticComObject, imp,
};

use std::sync::Arc;

use tauri::ipc::Invoke;
use tauri::{Manager, RunEvent, WindowEvent};

use activation::Activations;
use alert::Alerts;
use detached::DetachedDialogs;
use media::MediaWindows;
use external_links::ExternalLinks;
use lifecycle::Lifecycle;
use local_settings::Task;
pub use maintenance::maintain;
use open_locally::OpenLocally;
use paths::Paths;
use shell::Shell;
use social::trust::TrustStore;
use vault::Vault;

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let paths = Paths::from_environment()?;

    tauri::Builder::default()
        // Must stay the first plugin, so that a second launch exits before it can touch
        // the profile or open a window.
        .plugin(tauri_plugin_single_instance::init(|app, arguments, _cwd| {
            shell::relaunched(app, &arguments);
        }))
        // A second launch can call the plugin before `setup` has run.
        .manage(Activations::default())
        .manage(Lifecycle::default())
        .manage(chrome::Frames::default())
        .invoke_handler(commands())
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                if !shell::closing(window.app_handle(), window.label()) {
                    api.prevent_close();
                }
            }
            WindowEvent::Destroyed => {
                shell::closed(window.app_handle(), window.label());
                shell::end_if_unused(window.app_handle());
            }
            WindowEvent::Focused(true) if guard::is_main_label(window.label()) => {
                shell::focused(window.app_handle(), window.label());
            }
            // Catches whatever has happened to the files while the user was elsewhere.
            WindowEvent::Focused(true) if window.label() == guard::SETUP => {
                shell::local_state_changed(window.app_handle());
            }
            _ => {}
        })
        .setup(move |app| {
            paths.create()?;
            let lifecycle = app.state::<Lifecycle>().inner().clone();
            let handle = app.handle().clone();
            lifecycle.on_idle(move || shell::end_if_unused(&handle));
            app.manage(Alerts::new(app.handle(), lifecycle.clone()));
            let open_locally = OpenLocally::new(paths.clone());
            let (social_poster, trust) = social::new(&paths, &open_locally);
            // Before a link can ask whether its server is trusted.
            let imported = trust.clone();
            // A link that is dealt with quickly must not cut the import off.
            let importing = lifecycle.begin();
            let handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                imported.prepare();
                shell::local_state_changed(&handle);
                drop(importing);
            });
            social::add_windows(app.handle(), &social_poster, &paths);
            app.manage(open_locally);
            app.manage(social_poster);
            app.manage(trust);
            app.manage(Shell::new(paths, Vault::from_environment()));
            app.manage(ExternalLinks::from_environment());
            app.manage(DetachedDialogs::default());
            app.manage(MediaWindows::default());
            let handle = app.handle().clone();
            app.state::<OpenLocally>()
                .on_failure(move |notice, external| {
                    shell::link_failed(&handle, notice, external);
                });
            let handle = app.handle().clone();
            app.state::<Shell>()
                .on_saved_login_change(move |_| shell::show_saved_login(&handle));
            let handle = app.handle().clone();
            app.state::<Arc<TrustStore>>()
                .on_change(move || shell::section_changed(&handle, Task::SocialTrust(None)));
            // `args` would panic on arguments that aren't valid Unicode.
            let arguments: Vec<_> = std::env::args_os()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            shell::start(app.handle(), &arguments)?;
            Ok(())
        })
        .build(context())?
        .run(|app, event| match event {
            RunEvent::ExitRequested { api, .. } => shell::exiting(app, &api),
            RunEvent::Exit => shell::ended(app),
            _ => {}
        });
    Ok(())
}

/// Every command checks for itself which window calls it.
fn commands() -> impl Fn(Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        commands::get_setup_state,
        commands::save_install_url,
        commands::retry_connection,
        commands::reset_app,
        commands::get_browser_link,
        commands::register_browser_link,
        social::commands::get_social_view,
        social::commands::confirm_social_view,
        social::commands::answer_social_question,
        social::commands::close_social_window,
        social::commands::copy_social_text,
        social::commands::copy_social_report,
        social::commands::get_social_preview,
        social::commands::arm_social_drag,
        social::commands::start_social_drag,
        social::commands::open_social_downloads,
        social::commands::load_social_release_link,
        social::commands::save_social_release_link,
        social::commands::resolve_social_link_conflict,
        social::commands::check_social_posting,
        social::commands::confirm_social_posted,
        social::commands::retry_social_confirmation,
        chrome::commands::sync_window_chrome,
        chrome::commands::start_window_drag,
        chrome::commands::start_window_resize,
        chrome::commands::minimize_window,
        chrome::commands::toggle_window_maximize,
        chrome::commands::close_window,
    ]
}

fn context() -> tauri::Context {
    tauri::generate_context!()
}

#[cfg(test)]
mod tests {
    use tauri::ipc::Origin;

    use super::guard::{MAIN, SETUP, main_labels};

    /// Every session has one like it.
    const SOCIAL: &str = "social-0123456789abcdef0123456789abcdef";
    const COMMANDS: [(&str, &str); 23] = [
        (SETUP, "get_setup_state"),
        (SETUP, "save_install_url"),
        (SETUP, "retry_connection"),
        (SETUP, "reset_app"),
        (SETUP, "get_browser_link"),
        (SETUP, "register_browser_link"),
        (SOCIAL, "get_social_view"),
        (SOCIAL, "confirm_social_view"),
        (SOCIAL, "answer_social_question"),
        (SOCIAL, "close_social_window"),
        (SOCIAL, "copy_social_text"),
        (SOCIAL, "copy_social_report"),
        (SOCIAL, "get_social_preview"),
        (SOCIAL, "arm_social_drag"),
        (SOCIAL, "start_social_drag"),
        (SOCIAL, "open_social_downloads"),
        (SOCIAL, "load_social_release_link"),
        (SOCIAL, "save_social_release_link"),
        (SOCIAL, "resolve_social_link_conflict"),
        (SOCIAL, "check_social_posting"),
        (SOCIAL, "confirm_social_posted"),
        (SOCIAL, "retry_social_confirmation"),
        // `setup` only has a button that closes it.
        (SOCIAL, "minimize_window"),
    ];
    /// Of every window with a header of its own.
    const CHROME: [&str; 5] = [
        "sync_window_chrome",
        "start_window_drag",
        "start_window_resize",
        "toggle_window_maximize",
        "close_window",
    ];
    /// See `detached`.
    const DIALOG: &str = "dialog-0123456789abcdef0123456789abcdef";
    /// See `media`.
    const MEDIA: &str = "media-0123456789abcdef0123456789abcdef";
    /// The last one belonged to a window that no longer exists.
    const LABELS: [&str; 8] =
        [MAIN, SETUP, SOCIAL, DIALOG, MEDIA, "settings", "social", "main-social-1"];

    /// Resolves access exactly as Tauri does for an incoming call, from the capabilities
    /// compiled into the application.
    #[test]
    fn capabilities_grant_commands_only_to_their_window() {
        let mut context = super::context();
        let authority = context.runtime_authority_mut();
        let remote = Origin::Remote {
            url: "https://cc.example/".parse().unwrap(),
        };
        let allowed = |command: &str, label: &str, origin: &Origin| {
            authority
                .resolve_access(command, label, label, origin)
                .is_some()
        };

        let own = COMMANDS.map(|(owner, command)| (vec![owner], command));
        let shared = CHROME.map(|command| (vec![SETUP, SOCIAL], command));
        for (owners, command) in own.into_iter().chain(shared) {
            for label in LABELS {
                assert_eq!(
                    allowed(command, label, &Origin::Local),
                    owners.contains(&label),
                    "{label}: {command}"
                );
                assert!(!allowed(command, label, &remote), "{label}: {command}");
            }
            for label in main_labels() {
                for origin in [&Origin::Local, &remote] {
                    assert!(!allowed(command, &label, origin), "{label}: {command}");
                }
            }
        }
        for command in [
            "plugin:event|listen",
            "plugin:event|emit",
            "plugin:window|create",
            "plugin:window|minimize",
            "plugin:window|toggle_maximize",
            "plugin:window|close",
            "plugin:window|start_dragging",
            "plugin:window|start_resize_dragging",
            "plugin:window|internal_toggle_maximize",
            "plugin:webview|create_webview_window",
            "plugin:path|resolve_directory",
            "plugin:app|version",
        ] {
            let mains: Vec<_> = main_labels().collect();
            for label in LABELS.into_iter().chain(mains.iter().map(String::as_str)) {
                assert!(!allowed(command, label, &Origin::Local), "{label}: {command}");
                assert!(!allowed(command, label, &remote), "{label}: {command}");
            }
        }
    }

    #[test]
    fn no_capability_can_reach_main_or_a_remote_origin() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            config["app"]["security"]["capabilities"],
            serde_json::json!([SETUP, "social-poster"])
        );
        assert_eq!(config["app"]["withGlobalTauri"], false);
        // Pages may only show what is bundled and the previews that they got from Companion.
        assert_eq!(
            config["app"]["security"]["csp"],
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src ipc: http://ipc.localhost; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
        );
        assert!(config["app"]["security"].get("assetProtocol").is_none());

        let mut files: Vec<_> = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        files.sort();
        assert_eq!(files, ["setup.json", "social-poster.json"]);
        for (label, capability) in [
            (SETUP, include_str!("../capabilities/setup.json")),
            ("social-*", include_str!("../capabilities/social-poster.json")),
        ] {
            let capability: serde_json::Value = serde_json::from_str(capability).unwrap();
            assert_eq!(capability["windows"], serde_json::json!([label]));
            assert!(!capability["permissions"].to_string().contains(MAIN));
            // Neither by its name nor by a pattern.
            for main in main_labels() {
                assert!(!main.starts_with(label.trim_end_matches('*')), "{main}: {label}");
            }
            assert!(!capability.to_string().contains("dialog-"));
            assert!(!capability.to_string().contains("media-"));
            assert_eq!(capability["local"], true);
            assert!(capability.get("webviews").is_none());
            assert!(capability.get("remote").is_none());
            let minimizes = capability["permissions"]
                .as_array()
                .unwrap()
                .contains(&"allow-minimize-window".into());
            assert_eq!(minimizes, label == "social-*", "{label}");
        }
    }
}
