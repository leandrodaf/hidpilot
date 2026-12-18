//! Settings of the Orbit app (start with the computer, open the window at login,
//! language), shared by the app and by `hidpilot app` so both edit the same file.

use anyhow::Result;
use std::path::PathBuf;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    /// Start Orbit when the user logs in (in the tray).
    pub autostart: bool,
    /// Also show the window when started at login; off = tray only.
    pub open_on_login: bool,
    /// UI language code (see gui/ui/i18n.js), or "auto" to follow the system.
    pub language: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        // At login Orbit starts in the tray; opening it from the app grid shows the window.
        AppSettings { autostart: true, open_on_login: false, language: "auto".into() }
    }
}

/// Languages the app speaks (gui/ui/i18n.js and the tray menu), besides "auto".
pub const LANGUAGES: &[&str] = &[
    "pt-BR", "en", "es", "fr", "de", "it", "nl", "pl", "cs", "sv", "ru", "uk", "tr", "id", "vi", "hi", "ja", "ko",
    "zh-CN", "zh-TW",
];

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_default()
}

pub fn settings_path() -> PathBuf {
    config_home().join("hidpilot/app.toml")
}

pub fn autostart_path() -> PathBuf {
    config_home().join("autostart/hidpilot.desktop")
}

pub fn load() -> AppSettings {
    std::fs::read_to_string(settings_path()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
}

/// The login entry for the app at `gui_exe`. `--login` lets the app tell a start at
/// login from one the user asked for.
pub fn autostart_entry(gui_exe: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Orbit\nComment=Logitech devices in the tray\n\
         Exec=\"{gui_exe}\" --login\nIcon=hidpilot\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// Writes the settings and makes the login entry match them. `gui_exe` is the full path
/// of hidpilot-gui: at login ~/.local/bin may not be on PATH yet.
pub fn apply(s: &AppSettings, gui_exe: &str) -> Result<()> {
    let p = settings_path();
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, toml::to_string(s)?)?;
    let entry = autostart_path();
    if s.autostart {
        std::fs::create_dir_all(entry.parent().unwrap())?;
        std::fs::write(&entry, autostart_entry(gui_exe))?;
    } else if entry.exists() {
        std::fs::remove_file(&entry)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_keys_take_the_defaults() {
        let s: AppSettings = toml::from_str("language = \"de\"").unwrap();
        assert!(s.autostart);
        assert!(!s.open_on_login, "at login the app stays in the tray unless asked");
        assert_eq!(s.language, "de");
    }

    #[test]
    fn entry_starts_the_app_marked_as_login() {
        let e = autostart_entry("/home/u/.local/bin/hidpilot-gui");
        assert!(e.contains("Exec=\"/home/u/.local/bin/hidpilot-gui\" --login\n"));
    }
}
