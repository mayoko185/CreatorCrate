fn main() {
    // Declaring the commands makes Tauri enforce its ACL on them. Without this list
    // every window with a local origin could call every command.
    let manifest = tauri_build::AppManifest::new().commands(&[
        "get_setup_state",
        "save_install_url",
        "retry_connection",
        "reset_app",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("failed to run tauri-build");
}
