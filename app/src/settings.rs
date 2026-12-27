//! What the window remembers from one start to the next, in one small file.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use blood_tree_engine::index::Order;
use rune::{ColorScheme, WindowPlacement};
use rune_kit::SortDir;
use serde::{Deserialize, Serialize};

use crate::treemap::ColorBy;

pub const DIVIDER_RANGE: std::ops::RangeInclusive<f32> = 0.25..=0.75;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub fast_scan: FastScan,
    /// Shows the free space of a whole drive beside its files.
    pub free_space: bool,
    pub color_by: ColorBy,
    /// Width of the lists as a fraction of the window.
    pub divider: f32,
    pub folders_sort: Sort,
    pub files_sort: Sort,
    pub window: Option<Window>,
    /// The page a new window opens with.
    pub starts_with_search: bool,
    pub found_order: Order,
    /// Closing the window leaves the live index running, once there is one.
    pub keeps_in_tray: bool,
    /// Opens the search from anywhere.
    pub hotkey: Option<String>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            theme: Theme::System,
            fast_scan: FastScan::Ask,
            free_space: false,
            color_by: ColorBy::Type,
            divider: 0.46,
            folders_sort: Sort::LARGEST_FIRST,
            files_sort: Sort::LARGEST_FIRST,
            window: None,
            starts_with_search: false,
            found_order: Order::default(),
            keeps_in_tray: true,
            hotkey: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Light,
    Dark,
}

impl Theme {
    pub fn is_dark(self, system: bool) -> bool {
        match self {
            Theme::System => system,
            Theme::Light => false,
            Theme::Dark => true,
        }
    }

    pub fn scheme(self) -> ColorScheme {
        match self {
            Theme::System => ColorScheme::System,
            Theme::Light => ColorScheme::Light,
            Theme::Dark => ColorScheme::Dark,
        }
    }
}

/// Whether to restart as administrator for a drive that scans much faster that way.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FastScan {
    Ask,
    Always,
    Never,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    Name,
    Folder,
    Allocated,
    Files,
    Modified,
}

impl SortBy {
    pub fn column(self) -> &'static str {
        match self {
            SortBy::Name => "name",
            SortBy::Folder => "folder",
            SortBy::Allocated => "allocated",
            SortBy::Files => "files",
            SortBy::Modified => "modified",
        }
    }

    pub fn from_column(column: &str) -> SortBy {
        [SortBy::Name, SortBy::Folder, SortBy::Files, SortBy::Modified]
            .into_iter()
            .find(|by| by.column() == column)
            .unwrap_or(SortBy::Allocated)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

impl Sort {
    const LARGEST_FIRST: Sort = Sort { by: SortBy::Allocated, descending: true };

    pub fn dir(self) -> SortDir {
        if self.descending { SortDir::Descending } else { SortDir::Ascending }
    }
}

/// Where the window was, in physical pixels. A maximized window keeps the frame it returns to.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Window {
    position: (i32, i32),
    size: (u32, u32),
    scale: f64,
    maximized: bool,
}

impl From<WindowPlacement> for Window {
    fn from(p: WindowPlacement) -> Window {
        let (position, size) = p.restore.unwrap_or((p.position, p.content_size));
        Window { position, size, scale: p.scale, maximized: p.maximized }
    }
}

impl From<Window> for WindowPlacement {
    fn from(w: Window) -> WindowPlacement {
        WindowPlacement { position: w.position, content_size: w.size, scale: w.scale, maximized: w.maximized, ..WindowPlacement::default() }
    }
}

impl Settings {
    /// The user's settings file, or nothing when the window runs for a check with one of Rune's flags.
    /// `BLOOD_TREE_SETTINGS` names another file.
    pub fn file() -> Option<PathBuf> {
        if let Some(file) = env::var_os("BLOOD_TREE_SETTINGS") {
            return Some(file.into());
        }
        let is_check = env::args_os().any(|arg| arg.to_string_lossy().starts_with("--") && arg != "--background");
        dirs::config_dir().filter(|_| !is_check).map(|folder| folder.join("blood-tree").join("settings.json"))
    }

    /// Reads the file. One that is missing or broken gives the defaults.
    pub fn load(file: &Path) -> Settings {
        let mut settings: Settings = fs::read(file).ok().and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default();
        settings.divider = settings.divider.clamp(*DIVIDER_RANGE.start(), *DIVIDER_RANGE.end());
        settings
    }

    /// Replaces the file as a whole, so that a window that opens meanwhile never reads half of it.
    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        let new = file.with_extension(format!("{}.new", std::process::id()));
        fs::write(&new, serde_json::to_vec_pretty(self)?)?;
        fs::rename(new, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unusable_file_means_defaults_and_an_older_one_keeps_what_it_has() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new folder").join("settings.json");
        assert_eq!(Settings::load(&file), Settings::default());

        let changed = Settings { theme: Theme::Dark, fast_scan: FastScan::Never, divider: 0.3, ..Settings::default() };
        changed.save(&file).unwrap();
        assert_eq!(Settings::load(&file), changed);

        for broken in ["", "{", "[]", r#"{"theme": "purple"}"#, "{\"divider\": \"wide\"}"] {
            fs::write(&file, broken).unwrap();
            assert_eq!(Settings::load(&file), Settings::default(), "{broken}");
        }
        fs::write(&file, r#"{"theme": "light", "divider": 7, "gone": true}"#).unwrap();
        assert_eq!(Settings::load(&file), Settings { theme: Theme::Light, divider: 0.75, ..Settings::default() });
    }
}
