//! Defaults and the optional config file at `~/.config/pomo/config.toml`.

use std::path::PathBuf;
use std::time::Duration;
use std::{env, fs, io};

use serde::Deserialize;

use crate::timer::Plan;

/// How much the menu bar companion shows next to its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MenubarStyle {
    /// Countdown only: `🍅 12:34`.
    #[default]
    Small,
    /// Project name too: `🍅 qrm/ps5 12:34`.
    Large,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub work_min: u64,
    pub short_break_min: u64,
    pub long_break_min: u64,
    pub sessions_before_long_break: u32,
    /// Auto-spawn the menu bar companion on `pomo start`.
    pub menubar: bool,
    pub menubar_style: MenubarStyle,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            work_min: 25,
            short_break_min: 5,
            long_break_min: 15,
            sessions_before_long_break: 4,
            menubar: true,
            menubar_style: MenubarStyle::Small,
        }
    }
}

/// The config file: every field optional, unknown keys rejected so typos
/// fail loudly instead of silently doing nothing.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    work_min: Option<u64>,
    short_break_min: Option<u64>,
    long_break_min: Option<u64>,
    sessions_before_long_break: Option<u32>,
    menubar: Option<bool>,
    menubar_style: Option<MenubarStyle>,
}

pub fn config_path() -> Option<PathBuf> {
    env::home_dir().map(|home| home.join(".config/pomo/config.toml"))
}

impl Settings {
    /// Defaults, overridden by whatever the config file sets. A missing file
    /// is fine; a malformed one is an error.
    pub fn load() -> Result<Self, String> {
        let Some(path) = config_path() else {
            return Ok(Self::default());
        };
        match fs::read_to_string(&path) {
            Ok(text) => Self::from_toml(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("{}: {err}", path.display())),
        }
    }

    fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        let file: FileConfig = toml::from_str(text)?;
        let mut s = Self::default();
        if let Some(v) = file.work_min {
            s.work_min = v;
        }
        if let Some(v) = file.short_break_min {
            s.short_break_min = v;
        }
        if let Some(v) = file.long_break_min {
            s.long_break_min = v;
        }
        if let Some(v) = file.sessions_before_long_break {
            s.sessions_before_long_break = v;
        }
        if let Some(v) = file.menubar {
            s.menubar = v;
        }
        if let Some(v) = file.menubar_style {
            s.menubar_style = v;
        }
        Ok(s)
    }

    pub fn plan(&self) -> Plan {
        Plan {
            work: Duration::from_mins(self.work_min),
            short_break: Duration::from_mins(self.short_break_min),
            long_break: Duration::from_mins(self.long_break_min),
            sessions_before_long_break: self.sessions_before_long_break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Settings::from_toml("").unwrap(), Settings::default());
    }

    #[test]
    fn partial_file_overrides_only_named_fields() {
        let s =
            Settings::from_toml("long_break_min = 20\nsessions_before_long_break = 3\n").unwrap();
        assert_eq!(s.work_min, 25);
        assert_eq!(s.short_break_min, 5);
        assert_eq!(s.long_break_min, 20);
        assert_eq!(s.sessions_before_long_break, 3);
    }

    #[test]
    fn menubar_settings_parse() {
        let s = Settings::from_toml("menubar = false\nmenubar_style = \"large\"\n").unwrap();
        assert!(!s.menubar);
        assert_eq!(s.menubar_style, MenubarStyle::Large);
        // Defaults: on, small.
        let d = Settings::default();
        assert!(d.menubar);
        assert_eq!(d.menubar_style, MenubarStyle::Small);
    }

    #[test]
    fn unknown_key_is_an_error() {
        assert!(Settings::from_toml("work_minutes = 30\n").is_err());
    }

    #[test]
    fn malformed_toml_is_an_error() {
        assert!(Settings::from_toml("work_min = = 30").is_err());
    }
}
