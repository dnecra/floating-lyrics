fn main() {
    // The deprecated STATIC_VCRUNTIME env var makes tauri-build emit a warning.
    // The setting now lives in tauri.conf.json (build.windows.staticVCRuntime).
    // SAFETY: build scripts run single-threaded before any worker threads exist.
    unsafe {
        std::env::remove_var("STATIC_VCRUNTIME");
    }
    // Generate `allow-*` / `deny-*` permissions so the lyrics page (a remote
    // origin) may report the lyric container's rect and pause state, and close
    // tray-latched Lyric Control. Remote IPC for app commands is only allowed
    // through an explicit permission.
    let attributes = tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "update_layout_container_bounds",
            "set_lyrics_window_hidden",
            "close_lyric_control",
            "set_disable_hover_hide",
            "set_disable_tips_intro",
            "quit_app",
        ]),
    );
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
