fn main() {
    // The deprecated STATIC_VCRUNTIME env var makes tauri-build emit a warning.
    // The setting now lives in tauri.conf.json (build.windows.staticVCRuntime).
    // SAFETY: build scripts run single-threaded before any worker threads exist.
    unsafe {
        std::env::remove_var("STATIC_VCRUNTIME");
    }
    // Generate `allow-update-layout-container-bounds` / `deny-...` so the lyrics
    // page (a remote origin) may report the lyric container's rect. Remote IPC
    // for app commands is only allowed through an explicit permission.
    let attributes = tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&["update_layout_container_bounds"]),
    );
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
