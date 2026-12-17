//! Local application preferences. No account data or toolkit types belong here.
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Whether this platform has Heya's notification-area icon, which keeping
/// Heya running and starting it at login rely on.
pub const TRAY: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

pub const THEMES: &[&str] = &[
    "Follow system",
    "Light",
    "Dark",
    "Catppuccin Latte",
    "Catppuccin",
    "Nord",
    "Ristretto",
    "Rose Pine Dawn",
    "Rose Pine Moon",
    "Rose Pine",
    "Tokyo Night",
];

/// The settings slider in `ui/settings.slint` ends here too.
pub const MAX_WALLPAPER_STRENGTH: u32 = 300;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub version: u32,
    pub theme: String,
    pub font: String,
    pub connect_automatically: bool,
    pub appear_offline: bool,
    pub enter_sends: bool,
    pub show_shortcut_hint: bool,
    pub show_wallpaper: bool,
    /// Opacity of the doodles, in percent of the theme's own.
    pub wallpaper_strength: u32,
    pub auto_download_photos: bool,
    pub send_receipts: bool,
    pub notifications: bool,
    pub notification_previews: bool,
    /// Closing the window leaves Heya in the notification area.
    pub keep_running: bool,
    /// Start Heya when the user signs in.
    pub start_at_login: bool,
    /// The one-time hint that Heya still runs after its window closed.
    pub tray_hint_shown: bool,
    pub audio: crate::audio_devices::Settings,
    pub download_directory: PathBuf,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            version: 1,
            theme: "Light".into(),
            // Linux installs Inter and Windows bundles it (font_emoji.rs); macOS
            // uses its system interface font.
            font: if cfg!(target_os = "macos") {
                "System"
            } else {
                "Inter"
            }
            .into(),
            connect_automatically: true,
            appear_offline: false,
            enter_sends: true,
            show_shortcut_hint: true,
            show_wallpaper: true,
            wallpaper_strength: 100,
            auto_download_photos: true,
            send_receipts: true,
            notifications: true,
            notification_previews: true,
            // Closing the window leaves Heya running by default.
            keep_running: TRAY,
            start_at_login: false,
            tray_hint_shown: false,
            audio: Default::default(),
            download_directory: default_download_directory(),
        }
    }
}

impl Preferences {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != 1 {
            return Err("Unsupported settings version");
        }
        if !THEMES.contains(&self.theme.as_str()) {
            return Err("Unknown theme");
        }
        if !["System", "Inter"].contains(&self.font.as_str()) {
            return Err("Unknown font");
        }
        if self.wallpaper_strength > MAX_WALLPAPER_STRENGTH {
            return Err("Invalid wallpaper strength");
        }
        if !self.audio.valid() || !self.download_directory.is_absolute() {
            return Err("Invalid media settings");
        }
        Ok(())
    }

    /// Reject invalid and unfinished controls at the application boundary too.
    pub fn change(&mut self, key: &str, value: i32) -> bool {
        match key {
            "theme" => match usize::try_from(value).ok().and_then(|i| THEMES.get(i)) {
                Some(name) => self.theme = (*name).into(),
                None => return false,
            },
            "font" if (0..=1).contains(&value) => {
                self.font = if value == 0 { "System" } else { "Inter" }.into()
            }
            "connect_automatically"
            | "appear_offline"
            | "enter_sends"
            | "show_shortcut_hint"
            | "show_wallpaper"
            | "auto_download_photos"
            | "send_receipts"
                if (0..=1).contains(&value) =>
            {
                let field = match key {
                    "connect_automatically" => &mut self.connect_automatically,
                    "appear_offline" => &mut self.appear_offline,
                    "send_receipts" => &mut self.send_receipts,
                    "auto_download_photos" => &mut self.auto_download_photos,
                    "enter_sends" => &mut self.enter_sends,
                    "show_shortcut_hint" => &mut self.show_shortcut_hint,
                    _ => &mut self.show_wallpaper,
                };
                *field = value == 1;
            }
            // Only platforms that show notifications offer these switches.
            "notifications" | "notification_previews"
                if crate::notifications::SUPPORTED && (0..=1).contains(&value) =>
            {
                let field = if key == "notifications" {
                    &mut self.notifications
                } else {
                    &mut self.notification_previews
                };
                *field = value == 1;
            }
            "keep_running" | "start_at_login" | "tray_hint_shown"
                if TRAY && (0..=1).contains(&value) =>
            {
                let field = match key {
                    "keep_running" => &mut self.keep_running,
                    "start_at_login" => &mut self.start_at_login,
                    _ => &mut self.tray_hint_shown,
                };
                *field = value == 1;
            }
            "wallpaper_strength" if (0..=MAX_WALLPAPER_STRENGTH as i32).contains(&value) => {
                self.wallpaper_strength = value as u32
            }
            "input_volume" if (0..=100).contains(&value) => self.audio.input_volume = value as u32,
            "output_volume" if (0..=100).contains(&value) => {
                self.audio.output_volume = value as u32
            }
            _ => return false,
        }
        true
    }
}

pub fn default_download_directory() -> PathBuf {
    let base = directories::UserDirs::new()
        .map(|u| {
            u.download_dir()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| u.home_dir().join("Downloads"))
        })
        .unwrap_or_else(std::env::temp_dir);
    download_subdirectory(&base)
}
fn download_subdirectory(base: &Path) -> PathBuf {
    if base
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("Heya"))
    {
        base.to_path_buf()
    } else {
        base.join("Heya")
    }
}

pub fn path() -> Option<PathBuf> {
    directories::ProjectDirs::from("org", "heya", "Heya")
        .map(|dirs| dirs.config_dir().join("settings.json"))
}

pub fn load(path: &Path) -> anyhow::Result<Preferences> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Preferences::default());
        }
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(65_537).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 65_536, "Settings file is too large");
    let preferences: Preferences = serde_json::from_slice(&bytes)?;
    preferences.validate().map_err(anyhow::Error::msg)?;
    Ok(preferences)
}

/// Replacement is atomic; a failed save leaves the previous file intact.
/// Called on a worker, never by a Slint event handler.
pub fn save(path: &Path, preferences: &Preferences) -> anyhow::Result<()> {
    preferences.validate().map_err(anyhow::Error::msg)?;
    let directory = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("No settings directory"))?;
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(&mut file, preferences)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    crate::atomic_replace::persist(file, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preferences_roundtrip_and_reject_unsupported_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(load(&path).unwrap().theme, "Light");
        let mut settings = Preferences::default();
        assert_eq!(
            download_subdirectory(Path::new("/tmp/Downloads")),
            Path::new("/tmp/Downloads/Heya")
        );
        assert_eq!(
            download_subdirectory(Path::new("/tmp/Downloads/Heya")),
            Path::new("/tmp/Downloads/Heya")
        );
        settings.download_directory = dir.path().join("Chosen downloads");
        settings.audio.input = crate::audio_devices::Selection {
            id: "synthetic-input".into(),
            name: "Synthetic microphone".into(),
        };
        assert!(settings.change("input_volume", 65));
        assert!(settings.change("output_volume", 35));
        assert!(!settings.change("input_volume", 101));
        assert_eq!(settings.wallpaper_strength, 100);
        assert!(!settings.change("wallpaper_strength", -5));
        assert!(!settings.change("wallpaper_strength", 305));
        assert!(settings.change("wallpaper_strength", 300));
        for index in 0..THEMES.len() {
            assert!(settings.change("theme", index as i32));
            save(&path, &settings).unwrap();
            assert_eq!(load(&path).unwrap(), settings);
        }
        assert!(!settings.change("theme", -1));
        assert!(!settings.change("theme", THEMES.len() as i32));
        assert!(!settings.change("send_read_receipts", 1));
        assert!(settings.change("send_receipts", 0));
        save(&path, &settings).unwrap();
        assert!(!load(&path).unwrap().send_receipts);
        assert!(!settings.change("send_receipts", 2));
        assert!(settings.change("send_receipts", 1));
        assert!(!settings.change("enter_sends", 2));
        assert!(settings.change("auto_download_photos", 0));
        save(&path, &settings).unwrap();
        assert!(!load(&path).unwrap().auto_download_photos);
        assert!(!settings.change("auto_download_photos", 2));
        let supported = crate::notifications::SUPPORTED;
        assert_eq!(settings.change("notification_previews", 0), supported);
        assert_eq!(settings.notification_previews, !supported);
        assert!(!settings.change("notifications", 2));
        assert!(settings.notifications);
        assert!(settings.connect_automatically);
        assert!(settings.change("connect_automatically", 0));
        save(&path, &settings).unwrap();
        assert!(!load(&path).unwrap().connect_automatically);
        assert!(!settings.change("connect_automatically", 2));
        // Where Heya has a tray icon, it stays there unless switched off.
        assert_eq!(Preferences::default().keep_running, TRAY);
        // Keeping Heya running and starting it at login need its tray icon.
        for key in ["keep_running", "start_at_login", "tray_hint_shown"] {
            assert_eq!(settings.change(key, 1), TRAY);
            assert!(!settings.change(key, 2));
        }
        save(&path, &settings).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.keep_running, TRAY);
        assert_eq!(loaded.start_at_login, TRAY);
        let previous = std::fs::read(&path).unwrap();
        settings.version = 2;
        assert!(save(&path, &settings).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), previous);
        for invalid in [
            "{broken",
            "{\"version\":2}",
            "{\"theme\":\"missing\"}",
            "{\"wallpaper_strength\":301}",
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(load(&path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        }
    }

    #[test]
    fn existing_settings_keep_automatic_connection_enabled() {
        let mut previous = serde_json::to_value(Preferences::default()).unwrap();
        previous
            .as_object_mut()
            .unwrap()
            .remove("connect_automatically");
        let restored: Preferences = serde_json::from_value(previous).unwrap();
        assert!(restored.connect_automatically);
    }
}
