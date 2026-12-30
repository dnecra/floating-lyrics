//! Tiny persisted overlay settings with atomic writes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

const SETTINGS_FILE: &str = "overlay-settings.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlaySettings {
    #[serde(default)]
    pub monitor_index: usize,
    #[serde(default = "default_true")]
    pub always_on_top: bool,
    #[serde(default)]
    pub disable_hover_hide: bool,
    #[serde(default)]
    pub disable_tips_intro: bool,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            monitor_index: 0,
            always_on_top: true,
            disable_hover_hide: false,
            disable_tips_intro: false,
        }
    }
}

fn default_true() -> bool {
    true
}

fn settings_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|dir| dir.join(SETTINGS_FILE))
}

pub fn load(app: &AppHandle) -> OverlaySettings {
    settings_path(app)
        .map(|path| load_from(&path))
        .unwrap_or_default()
}

pub fn save(app: &AppHandle, settings: &OverlaySettings) {
    if let Some(path) = settings_path(app) {
        let _ = save_to(&path, settings);
    }
}

fn load_from(path: &Path) -> OverlaySettings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok())
        .unwrap_or_default()
}

fn save_to(path: &Path, settings: &OverlaySettings) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &json)?;
    if std::fs::rename(&tmp, path).is_err() {
        // On Windows, `rename` fails if the destination already exists.
        let _ = std::fs::remove_file(path);
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(path, json)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fl-settings-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        dir.join(SETTINGS_FILE)
    }

    #[test]
    fn roundtrips_settings_atomically() {
        let path = temp_path("roundtrip");
        let value = OverlaySettings {
            monitor_index: 2,
            always_on_top: false,
            disable_hover_hide: true,
            disable_tips_intro: true,
        };
        save_to(&path, &value).unwrap();
        assert_eq!(load_from(&path), value);
        assert!(!path.with_extension("json.tmp").exists());

        // Overwriting an existing file also works cleanly.
        let updated = OverlaySettings {
            monitor_index: 1,
            always_on_top: true,
            disable_hover_hide: false,
            disable_tips_intro: false,
        };
        save_to(&path, &updated).unwrap();
        assert_eq!(load_from(&path), updated);

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn falls_back_to_defaults_on_missing_or_corrupt_file() {
        let path = temp_path("corrupt");
        assert_eq!(load_from(&path), OverlaySettings::default());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not valid json").unwrap();
        assert_eq!(load_from(&path), OverlaySettings::default());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
