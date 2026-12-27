//! Whether Windows starts the program when the user signs in.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW};

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "blood-tree";

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}

pub fn is_on() -> bool {
    let (key, name) = (wide(KEY), wide(NAME));
    // SAFETY: both strings end with a NUL and outlive the call, and the out-parameters may be null.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut()) == ERROR_SUCCESS }
}

/// Starts this very program file with `arg` from now on.
pub fn turn_on(arg: &str) -> io::Result<()> {
    let command = wide(format!("\"{}\" {arg}", std::env::current_exe()?.display()));
    let (key, name) = (wide(KEY), wide(NAME));
    // SAFETY: the strings end with a NUL and outlive the call, and the length is that of `command` in bytes.
    check(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, command.as_ptr().cast(), command.len() as u32 * 2) })
}

pub fn turn_off() -> io::Result<()> {
    let (key, name) = (wide(KEY), wide(NAME));
    // SAFETY: both strings end with a NUL and outlive the call.
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        code => check(code),
    }
}
