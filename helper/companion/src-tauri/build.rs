fn main() {
    // Declaring the commands makes Tauri enforce its ACL on them. Without this list
    // every window with a local origin could call every command.
    let manifest = tauri_build::AppManifest::new().commands(&[
        "get_setup_state",
        "save_install_url",
        "retry_connection",
        "reset_app",
        "get_browser_link",
        "register_browser_link",
        "get_social_view",
        "confirm_social_view",
        "answer_social_question",
        "close_social_window",
        "copy_social_text",
        "copy_social_report",
        "get_social_preview",
        "arm_social_drag",
        "start_social_drag",
        "open_social_downloads",
        "load_social_release_link",
        "save_social_release_link",
        "resolve_social_link_conflict",
        "check_social_posting",
        "confirm_social_posted",
        "retry_social_confirmation",
        "sync_window_chrome",
        "start_window_drag",
        "start_window_resize",
        "minimize_window",
        "toggle_window_maximize",
        "close_window",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("failed to run tauri-build");
}
