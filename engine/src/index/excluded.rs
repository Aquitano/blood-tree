//! What the live index leaves out.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scan::{Flags, ScanOptions};

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Excluded {
    /// Names such as `node_modules`, which count anywhere, or whole paths such as `C:\Windows`.
    pub folders: Vec<String>,
    /// Everything that Windows marks as hidden.
    pub hidden: bool,
    /// Everything that Windows marks as part of the system, such as the page file.
    pub system: bool,
}

impl Excluded {
    /// Whether a whole drive is left out, which is written like a folder.
    pub fn has_drive(&self, drive: &str) -> bool {
        self.folders.iter().any(|folder| folder.trim_end_matches(MAIN_SEPARATOR).eq_ignore_ascii_case(drive))
    }

    /// `folder` is the path of the folder the item is in, and only asked for when it matters.
    pub fn has(&self, name: &str, flags: Flags, folder: impl FnOnce() -> String) -> bool {
        if self.hidden && flags.has(Flags::HIDDEN) || self.system && flags.has(Flags::SYSTEM) {
            return true;
        }
        if !flags.has(Flags::DIR) {
            return false;
        }
        let mut above = None;
        let mut folder = Some(folder);
        self.folders.iter().any(|excluded| match excluded.trim_end_matches(MAIN_SEPARATOR).rsplit_once(MAIN_SEPARATOR) {
            None => excluded.eq_ignore_ascii_case(name),
            Some((path, last)) if last.eq_ignore_ascii_case(name) => {
                let above = above.get_or_insert_with(|| folder.take().map(|folder| folder()).unwrap_or_default());
                above.trim_end_matches(MAIN_SEPARATOR).eq_ignore_ascii_case(path)
            }
            Some(_) => false,
        })
    }

    /// Spares a scan from opening folders that are left out anyway. Those spelled in another case it still opens.
    pub fn scan_options(&self) -> ScanOptions {
        let (paths, names): (Vec<&String>, Vec<&String>) = self.folders.iter().partition(|folder| folder.contains(MAIN_SEPARATOR));
        // No name holds a slash, which means something else to the scanner.
        let names = names.into_iter().filter(|name| !name.contains('/')).cloned().collect();
        ScanOptions { exclude: paths.into_iter().map(PathBuf::from).collect(), exclude_names: names, ..ScanOptions::default() }
    }

    /// What this user leaves out in Everything, or else only what belongs to the system.
    pub fn of_this_user() -> Excluded {
        let ini = std::env::var_os("APPDATA").map(|folder| Path::new(&folder).join("Everything").join("Everything.ini"));
        ini.and_then(|ini| Excluded::from_everything(&ini)).unwrap_or_else(|| Excluded { system: true, ..Excluded::default() })
    }

    /// The choices made in Everything, for someone who comes from there.
    pub fn from_everything(ini: &Path) -> Option<Excluded> {
        let bytes = std::fs::read(ini).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('=')).unwrap_or_default().trim();
        if value("exclude_list_enabled") == "0" {
            return Some(Excluded::default());
        }
        // Folders are separated by commas, and quoted when they hold one themselves.
        let mut reader = csv::ReaderBuilder::new().has_headers(false).from_reader(value("exclude_folders").as_bytes());
        let folders = reader.records().flatten().flat_map(|row| row.iter().map(|folder| folder.trim().to_owned()).collect::<Vec<_>>());
        Some(Excluded {
            folders: folders.filter(|folder| !folder.is_empty()).collect(),
            hidden: value("exclude_hidden_files_and_folders") == "1",
            system: value("exclude_system_files_and_folders") == "1",
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn takes_over_what_everything_leaves_out() {
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("Everything.ini");
        std::fs::write(&ini, "exclude_list_enabled=1\r\nexclude_system_files_and_folders=1\r\nexclude_folders=.git,\"D:\\a, b\",C:\\Windows\r\n").unwrap();
        let excluded = Excluded::from_everything(&ini).unwrap();
        assert_eq!(excluded, Excluded { folders: [".git", r"D:\a, b", r"C:\Windows"].map(String::from).into(), hidden: false, system: true });

        let has = |name, flags, folder: &str| excluded.has(name, flags, || folder.to_owned());
        assert!(has(".GIT", Flags::DIR, r"C:\x") && has("windows", Flags::DIR, r"C:\") && has("pagefile.sys", Flags::SYSTEM, r"C:\"));
        assert!(!has(".git", Flags::ARCHIVE, r"C:\x") && !has("windows", Flags::DIR, r"C:\x") && !has("x", Flags::HIDDEN, r"C:\"));
    }
}
