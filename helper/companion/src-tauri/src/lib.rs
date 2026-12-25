mod activation;
mod commands;
mod config;
mod connection;
mod credentials;
mod diagnostics;
mod dispatch;
mod files;
mod guard;
mod local_settings;
mod login;
mod maintenance;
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

use tauri::ipc::Invoke;
use tauri::{Manager, RunEvent, WindowEvent};

use activation::Activations;
pub use maintenance::maintain;
use open_locally::OpenLocally;
use paths::Paths;
use shell::Shell;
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
        .invoke_handler(commands())
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && !shell::closing(window.app_handle(), window.label())
            {
                api.prevent_close();
            }
        })
        .setup(move |app| {
            paths.create()?;
            let open_locally = OpenLocally::new(paths.clone());
            let (social_poster, trust) = social::new(&paths, &open_locally);
            // Before a link can ask whether its server is trusted.
            let imported = trust.clone();
            tauri::async_runtime::spawn_blocking(move || imported.prepare());
            social::add_windows(app.handle(), &social_poster, &paths);
            app.manage(open_locally);
            app.manage(social_poster);
            app.manage(trust);
            app.manage(Shell::new(paths, Vault::from_environment()));
            let handle = app.handle().clone();
            app.state::<OpenLocally>()
                .on_failure(move |notice, external| {
                    shell::link_failed(&handle, notice, external);
                });
            let handle = app.handle().clone();
            app.state::<Shell>()
                .on_saved_login_change(move |_| shell::show_saved_login(&handle, None));
            // `args` would panic on arguments that aren't valid Unicode.
            let arguments: Vec<_> = std::env::args_os()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            shell::start(app.handle(), &arguments)?;
            Ok(())
        })
        .build(context())?
        .run(|app, event| {
            if let RunEvent::ExitRequested { code, api, .. } = event {
                shell::exiting(app, code, &api);
            }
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
    ]
}

fn context() -> tauri::Context {
    tauri::generate_context!()
}

#[cfg(test)]
mod tests {
    use tauri::ipc::Origin;

    use super::guard::{MAIN, SETUP};

    /// Every session has one like it.
    const SOCIAL: &str = "social-0123456789abcdef0123456789abcdef";
    const COMMANDS: [(&str, &str); 20] = [
        (SETUP, "get_setup_state"),
        (SETUP, "save_install_url"),
        (SETUP, "retry_connection"),
        (SETUP, "reset_app"),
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
    ];
    /// The last one belonged to a window that no longer exists.
    const LABELS: [&str; 6] = [MAIN, SETUP, SOCIAL, "settings", "social", "main-social-1"];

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

        for (owner, command) in COMMANDS {
            for label in LABELS {
                assert_eq!(
                    allowed(command, label, &Origin::Local),
                    label == owner,
                    "{label}: {command}"
                );
                assert!(!allowed(command, label, &remote), "{label}: {command}");
            }
        }
        for command in [
            "plugin:event|listen",
            "plugin:event|emit",
            "plugin:window|create",
            "plugin:webview|create_webview_window",
            "plugin:path|resolve_directory",
            "plugin:app|version",
        ] {
            for label in LABELS {
                assert!(!allowed(command, label, &Origin::Local), "{command}");
                assert!(!allowed(command, label, &remote), "{command}");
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
            assert_eq!(capability["local"], true);
            assert!(capability.get("webviews").is_none());
            assert!(capability.get("remote").is_none());
        }
    }
}
