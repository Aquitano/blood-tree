//! Restarting with administrator rights, which reads folders a normal account cannot open.

use std::ffi::OsString;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevationError {
    /// The user closed the system's prompt or answered no.
    Declined,
    /// This system has no prompt for it.
    Unsupported,
    Failed(String),
}

impl fmt::Display for ElevationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declined => write!(f, "Administrator rights were declined"),
            Self::Unsupported => write!(f, "This system cannot restart the app as administrator"),
            Self::Failed(reason) => write!(f, "Could not restart as administrator: {reason}"),
        }
    }
}

impl std::error::Error for ElevationError {}

impl From<std::io::Error> for ElevationError {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

/// Whether this process runs as administrator or root.
pub fn is_elevated() -> bool {
    platform::is_elevated()
}

/// Starts this executable with administrator rights through the system's prompt and returns once
/// the user has answered it. The current process keeps running.
pub fn relaunch_elevated(args: &[OsString]) -> Result<(), ElevationError> {
    platform::relaunch_elevated(args)
}

/// Like [`relaunch_elevated`], but without showing a window.
#[cfg(windows)]
pub(crate) fn run_elevated(args: &[OsString]) -> Result<(), ElevationError> {
    platform::start_elevated(args, false)
}

#[cfg(windows)]
mod platform {
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

    use super::ElevationError;

    pub fn is_elevated() -> bool {
        let mut token = null_mut();
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut length = 0;
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        // SAFETY: the out-pointers are valid, `size` matches the buffer, and the token is closed once.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let read = GetTokenInformation(token, TokenElevation, (&raw mut elevation).cast(), size, &mut length);
            CloseHandle(token);
            read != 0 && elevation.TokenIsElevated != 0
        }
    }

    pub fn relaunch_elevated(args: &[OsString]) -> Result<(), ElevationError> {
        start_elevated(args, true)
    }

    pub fn start_elevated(args: &[OsString], is_shown: bool) -> Result<(), ElevationError> {
        let verb = wide(OsStr::new("runas"));
        let program = wide(std::env::current_exe()?.as_os_str());
        let folder = wide(std::env::current_dir()?.as_os_str());
        let mut parameters = command_line(args);
        parameters.push(0);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            lpVerb: verb.as_ptr(),
            lpFile: program.as_ptr(),
            lpParameters: parameters.as_ptr(),
            lpDirectory: folder.as_ptr(),
            nShow: if is_shown { SW_SHOWNORMAL } else { SW_HIDE },
            ..Default::default()
        };
        // SAFETY: every string is NUL-terminated and outlives the call.
        if unsafe { ShellExecuteExW(&mut info) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_CANCELLED as i32) { Err(ElevationError::Declined) } else { Err(error.into()) }
    }

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    /// Quotes arguments the way `CommandLineToArgvW` and the C runtime split them.
    fn command_line(args: &[OsString]) -> Vec<u16> {
        const QUOTE: u16 = b'"' as u16;
        const BACKSLASH: u16 = b'\\' as u16;
        let mut line = Vec::new();
        for arg in args {
            if !line.is_empty() {
                line.push(u16::from(b' '));
            }
            line.push(QUOTE);
            let mut backslashes = 0;
            for unit in arg.encode_wide() {
                if unit == QUOTE {
                    // Backslashes before a quote are halved, and one more escapes the quote itself.
                    line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
                }
                backslashes = if unit == BACKSLASH { backslashes + 1 } else { 0 };
                line.push(unit);
            }
            line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
            line.push(QUOTE);
        }
        line
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

        #[test]
        fn windows_splits_the_command_line_back_into_the_same_arguments() {
            let args: Vec<OsString> =
                ["C:\\", "C:\\Program Files\\", "", "say \"hi\"", r#"a\\"b"#, r"\\server\share", "--flag", "tab\tend\\\\", "Gr\u{fc}\u{df}e \u{1F600}"]
                    .map(OsString::from)
                    .into();
            // The first word of a command line is the program, which follows other rules.
            let mut line = wide(OsStr::new("app.exe "));
            line.pop();
            line.extend(command_line(&args));
            line.push(0);

            let mut count = 0;
            // SAFETY: `line` is NUL-terminated; the array holds `count` NUL-terminated strings and is freed once.
            let split: Vec<OsString> = unsafe {
                let argv = CommandLineToArgvW(line.as_ptr(), &mut count);
                assert!(!argv.is_null());
                let split = (1..count as usize)
                    .map(|i| {
                        let start = *argv.add(i);
                        let length = (0..).take_while(|&at| *start.add(at) != 0).count();
                        OsString::from_wide(std::slice::from_raw_parts(start, length))
                    })
                    .collect();
                LocalFree(argv.cast());
                split
            };
            assert_eq!(split, args);
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::ffi::OsString;

    use super::ElevationError;

    pub fn is_elevated() -> bool {
        // SAFETY: the call has no arguments and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn relaunch_elevated(_args: &[OsString]) -> Result<(), ElevationError> {
        Err(ElevationError::Unsupported)
    }

    #[cfg(target_os = "linux")]
    pub fn relaunch_elevated(args: &[OsString]) -> Result<(), ElevationError> {
        use std::io::ErrorKind;
        use std::process::Command;
        use std::time::Duration;

        /// `pkexec` clears the environment, and without these a window cannot open.
        const DISPLAY_VARIABLES: [&str; 4] = ["DISPLAY", "XAUTHORITY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR"];
        const PKEXEC_DISMISSED: i32 = 126;

        let mut command = Command::new("pkexec");
        command.arg("env");
        for name in DISPLAY_VARIABLES {
            if let Some(value) = std::env::var_os(name) {
                let mut setting = OsString::from(name);
                setting.push("=");
                setting.push(value);
                command.arg(setting);
            }
        }
        let mut child = match command.arg(std::env::current_exe()?).args(args).spawn() {
            Ok(child) => child,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(ElevationError::Unsupported),
            Err(error) => return Err(error.into()),
        };
        // pkexec turns into the program once the user agrees, so its process name says when that happened.
        let name = format!("/proc/{}/comm", child.id());
        loop {
            if let Some(status) = child.try_wait()? {
                return match status.code() {
                    Some(0) => Ok(()),
                    Some(PKEXEC_DISMISSED) => Err(ElevationError::Declined),
                    _ => Err(ElevationError::Failed(format!("pkexec ended with {status}"))),
                };
            }
            if std::fs::read_to_string(&name).is_ok_and(|name| name.trim() != "pkexec") {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
