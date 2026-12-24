mod activation;
mod commands;
mod config;
mod connection;
mod diagnostics;
mod dispatch;
mod files;
mod guard;
mod local_settings;
mod login;
mod open_locally;
mod origin;
mod paths;
mod platform;
mod reset;
mod settings_entry;
mod shell;
#[cfg(test)]
mod test_dir;

use tauri::{Manager, WindowEvent};

use activation::Activations;
use open_locally::OpenLocally;
use paths::Paths;
use shell::Shell;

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
        .invoke_handler(tauri::generate_handler![
            commands::get_setup_state,
            commands::save_install_url,
            commands::retry_connection,
            commands::reset_app,
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && !shell::closing(window.app_handle(), window.label())
            {
                api.prevent_close();
            }
        })
        .setup(move |app| {
            paths.create()?;
            app.manage(OpenLocally::new(paths.clone()));
            app.manage(Shell::new(paths));
            let handle = app.handle().clone();
            app.state::<OpenLocally>()
                .on_failure(move |notice, external| {
                    shell::link_failed(&handle, notice, external);
                });
            // `args` would panic on arguments that aren't valid Unicode.
            let arguments: Vec<_> = std::env::args_os()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            shell::start(app.handle(), &arguments)?;
            Ok(())
        })
        .run(tauri::generate_context!())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tauri::ipc::Origin;

    use super::guard::{MAIN, SETUP};

    const COMMANDS: [&str; 4] = [
        "get_setup_state",
        "save_install_url",
        "retry_connection",
        "reset_app",
    ];
    /// The last one belonged to a window that no longer exists.
    const LABELS: [&str; 3] = [MAIN, SETUP, "settings"];

    /// Resolves access exactly as Tauri does for an incoming call, from the capabilities
    /// compiled into the application.
    #[test]
    fn capabilities_grant_commands_only_to_setup() {
        let mut context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let authority = context.runtime_authority_mut();
        let remote = Origin::Remote {
            url: "https://cc.example/".parse().unwrap(),
        };
        let allowed = |command: &str, label: &str, origin: &Origin| {
            authority
                .resolve_access(command, label, label, origin)
                .is_some()
        };

        for command in COMMANDS {
            for label in LABELS {
                assert_eq!(
                    allowed(command, label, &Origin::Local),
                    label == SETUP,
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
            serde_json::json!(["setup"])
        );
        assert_eq!(config["app"]["withGlobalTauri"], false);

        let files: Vec<_> = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(files, ["setup.json"]);
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/setup.json")).unwrap();
        assert_eq!(capability["windows"], serde_json::json!([SETUP]));
        assert!(capability.get("webviews").is_none());
        assert!(capability.get("remote").is_none());
    }
}
