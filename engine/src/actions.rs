//! What a user can do with a file or folder in the tree.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionError {
    /// This system has no such action.
    Unsupported,
    /// The system refused, with its own explanation.
    Failed(String),
}

impl fmt::Display for ActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "This system does not support the action"),
            Self::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for ActionError {}

impl From<io::Error> for ActionError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<opener::OpenError> for ActionError {
    fn from(error: opener::OpenError) -> Self {
        Self::Failed(error.to_string())
    }
}

/// Moves items to the recycle bin or trash. An item the bin cannot take stays where it is, but the
/// others may already have moved when this returns an error.
pub fn trash(paths: &[PathBuf]) -> Result<(), ActionError> {
    #[cfg_attr(not(target_os = "macos"), expect(unused_mut))]
    let mut context = trash::TrashContext::default();
    // Finder, the default, needs the user's permission for automation and may delete for good.
    #[cfg(target_os = "macos")]
    trash::macos::TrashContextExtMacos::set_delete_method(&mut context, trash::macos::DeleteMethod::NsFileManager);
    // There the crate stops at the first item it cannot move.
    let moved = if cfg!(target_os = "linux") {
        paths.iter().map(|path| context.delete(path)).fold(Ok(()), Result::and)
    } else {
        context.delete_all(paths)
    };
    moved.map_err(|error| ActionError::Failed(error.to_string()))
}

/// Opens the folder that holds `path` in the file manager and selects it.
pub fn reveal(path: &Path) -> Result<(), ActionError> {
    Ok(opener::reveal(path)?)
}

/// Opens `path` with its default program.
pub fn open(path: &Path) -> Result<(), ActionError> {
    Ok(opener::open(path)?)
}

/// Opens a terminal in `path`, or in the folder that holds it when it is a file.
pub fn terminal_here(path: &Path) -> Result<(), ActionError> {
    let folder = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    let mut last = ActionError::Unsupported;
    for mut terminal in terminals(folder) {
        match terminal.current_dir(folder).spawn() {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => last = error.into(),
        }
    }
    Err(last)
}

/// Terminals to try in order. Each starts in its working directory.
#[cfg(windows)]
fn terminals(_folder: &Path) -> Vec<Command> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;

    let mut windows_terminal = Command::new("wt.exe");
    // `.` instead of the path, because Windows Terminal splits its arguments at semicolons.
    windows_terminal.args(["-d", "."]);
    let mut powershell = Command::new("powershell.exe");
    powershell.creation_flags(CREATE_NEW_CONSOLE);
    vec![windows_terminal, powershell]
}

#[cfg(target_os = "macos")]
fn terminals(folder: &Path) -> Vec<Command> {
    let mut terminal = Command::new("open");
    terminal.args(["-a", "Terminal"]).arg(folder);
    vec![terminal]
}

#[cfg(target_os = "linux")]
fn terminals(_folder: &Path) -> Vec<Command> {
    let preferred = std::env::var_os("TERMINAL").filter(|name| !name.is_empty());
    let known = ["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "kitty", "alacritty", "foot", "xterm"];
    preferred.into_iter().chain(known.map(Into::into)).map(Command::new).collect()
}

/// Shows the system's properties window. On Windows the window belongs to the calling thread, so
/// call this from one that keeps running.
#[cfg(windows)]
pub fn properties(path: &Path) -> Result<(), ActionError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is NUL-terminated, and the window and page name are optional.
    let shown = unsafe { SHObjectProperties(std::ptr::null_mut(), SHOP_FILEPATH as u32, wide.as_ptr(), std::ptr::null()) };
    if shown != 0 { Ok(()) } else { Err(ActionError::Failed(format!("Windows could not show the properties of {}", path.display()))) }
}

#[cfg(target_os = "macos")]
pub fn properties(path: &Path) -> Result<(), ActionError> {
    const SCRIPT: &str = "on run argv
tell application \"Finder\"
activate
open information window of (POSIX file (item 1 of argv) as alias)
end tell
end run";
    let output = Command::new("osascript").args(["-e", SCRIPT]).arg(path).output()?;
    if output.status.success() { Ok(()) } else { Err(ActionError::Failed(String::from_utf8_lossy(&output.stderr).trim().to_owned())) }
}

#[cfg(target_os = "linux")]
pub fn properties(_path: &Path) -> Result<(), ActionError> {
    Err(ActionError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_item_cannot_be_trashed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(trash(&[dir.path().join("missing")]), Err(ActionError::Failed(_))));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_item_that_cannot_be_trashed_does_not_keep_the_others() {
        let dir = tempfile::Builder::new().prefix("blood-tree-trash-test-").tempdir().unwrap();
        let file = dir.path().join("goes.txt");
        std::fs::write(&file, "gone").unwrap();
        assert!(trash(&[dir.path().join("missing"), file.clone()]).is_err());
        assert!(!file.exists());

        let ours = trash::os_limited::list().unwrap().into_iter().filter(|item| item.original_parent == dir.path());
        trash::os_limited::purge_all(ours).unwrap();
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn trashed_items_can_be_restored() {
        let dir = tempfile::Builder::new().prefix("blood-tree-trash-test-").tempdir().unwrap();
        // The bin lists original folders without the short names and links a temp path can hold.
        let folder = dir.path().canonicalize().unwrap();
        let file = folder.join("trash me.txt");
        std::fs::write(&file, "still here").unwrap();

        trash(std::slice::from_ref(&file)).unwrap();
        assert!(!file.exists());

        let unique = dir.path().file_name().unwrap();
        let ours: Vec<_> = trash::os_limited::list()
            .unwrap()
            .into_iter()
            .filter(|item| item.original_parent.file_name() == Some(unique))
            .collect();
        assert_eq!(ours.len(), 1);
        trash::os_limited::restore_all(ours).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "still here");
    }
}
