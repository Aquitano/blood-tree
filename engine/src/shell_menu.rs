//! The menu that Explorer shows for files, with items of our own on top.

use std::cell::{Cell, OnceCell, RefCell};
use std::iter::once;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CMF_EXTENDEDVERBS, CMF_ITEMMENU, SEE_MASK_ASYNCOK, CMIC_MASK_CONTROL_DOWN, CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN, SEE_MASK_UNICODE, CMINVOKECOMMANDINFO,
    CMINVOKECOMMANDINFOEX, DefSubclassProc, GCS_VERBW, IContextMenu, IContextMenu3, RemoveWindowSubclass, SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder, SHParseDisplayName, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemID, HMENU, InsertMenuW, MF_BYPOSITION, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW, RemoveMenu, SW_SHOWNORMAL,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL,
};
use windows::core::{Interface, PCSTR, PCWSTR, PSTR};

use crate::actions::ActionError;

/// The window looks at this message after everything it is doing now. Its number belongs to nobody else.
const OPEN: u32 = WM_APP + 0x2B7;
const SUBCLASS: usize = 0xB700D;
/// Numbers of our own items start here, behind all of Explorer's.
const OWN: u32 = 0x7000;
/// What Explorer's menu would do without asking, or what our own items do already.
const LEFT_OUT: [&str; 3] = ["open", "delete", "copyaspath"];

/// Explorer looks at each item, which would stop the window for seconds. More only get our own items.
const MOST_ITEMS: usize = 500;

pub struct Item {
    pub id: String,
    /// Keys for the same go behind a tab.
    pub title: String,
    pub is_enabled: bool,
}

struct Menu {
    paths: Vec<PathBuf>,
    /// Lines separate these from each other and from Explorer's items.
    groups: Vec<Vec<Item>>,
    /// Where it opens, in the window's own units.
    at: (f32, f32),
    /// Draws and fills some submenus while the menu is open.
    explorer: OnceCell<IContextMenu3>,
    on_pick: RefCell<Option<OnPick>>,
}

/// Gets the id of the item of ours that was picked, or why there was no menu.
type OnPick = Box<dyn FnOnce(Result<String, ActionError>)>;

thread_local! {
    static IS_OPEN: Cell<bool> = const { Cell::new(false) };
}

/// Opens the menu over the active window of this thread as soon as that has finished its current work.
/// `on_pick` is not called when Explorer's own items are picked, or nothing.
pub fn show(paths: Vec<PathBuf>, groups: Vec<Vec<Item>>, at: (f32, f32), on_pick: impl FnOnce(Result<String, ActionError>) + 'static) {
    if IS_OPEN.replace(true) {
        return;
    }
    let menu = Box::into_raw(Box::new(Menu { paths, groups, at, explorer: OnceCell::new(), on_pick: RefCell::new(Some(Box::new(on_pick))) }));
    // SAFETY: `menu` stays valid until `follow` takes it back, which also takes itself off the window.
    unsafe {
        let window = GetActiveWindow();
        if SetWindowSubclass(window, Some(follow), SUBCLASS, menu as usize).as_bool() {
            if PostMessageW(Some(window), OPEN, WPARAM(0), LPARAM(0)).is_ok() {
                return;
            }
            let _ = RemoveWindowSubclass(window, Some(follow), SUBCLASS);
        }
        drop(Box::from_raw(menu));
    }
    IS_OPEN.set(false);
}

/// Loads what other programs add to the menus of files and folders, which takes up to seconds the first time.
/// Later calls do nothing.
pub fn warm_up(file: PathBuf) {
    static IS_WARM: AtomicBool = AtomicBool::new(false);
    if IS_WARM.swap(true, Relaxed) {
        return;
    }
    // SAFETY: the menu stays on the thread that made it. COM is never left, because that would unload everything again.
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Files and folders have different programs in their menus.
        let folder = file.parent().map(Path::to_owned);
        for path in once(file).chain(folder) {
            if let (Ok(explorer), Ok(list)) = (menu_of(&[path]), CreatePopupMenu()) {
                let list = OwnedMenu(list);
                let _ = explorer.QueryContextMenu(list.0, 0, 1, OWN - 1, CMF_ITEMMENU);
            }
        }
    });
}

/// Sees the window's messages first while the menu is on its way or open.
unsafe extern "system" fn follow(window: HWND, message: u32, w: WPARAM, l: LPARAM, _: usize, menu: usize) -> LRESULT {
    let raw = menu as *mut Menu;
    // SAFETY: `show` made it, and it is only taken back below, after the last message that it is for.
    let menu = unsafe { &*raw };
    match message {
        OPEN => {
            // SAFETY: this thread owns the window, and nothing uses `menu` after it is taken back.
            unsafe {
                let picked = menu.open(window);
                let _ = RemoveWindowSubclass(window, Some(follow), SUBCLASS);
                let on_pick = menu.on_pick.take();
                drop(Box::from_raw(raw));
                IS_OPEN.set(false);
                let picked = picked.map_err(|error| ActionError::Failed(format!("Explorer has no menu for this. {}", error.message()))).transpose();
                if let (Some(on_pick), Some(picked)) = (on_pick, picked) {
                    on_pick(picked);
                }
            }
            LRESULT(0)
        }
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR if menu.explorer.get().is_some() => {
            let mut answer = LRESULT(0);
            // SAFETY: the message is passed on as it came.
            let done = menu.explorer.get().map(|explorer| unsafe { explorer.HandleMenuMsg2(message, w, l, Some(&mut answer)) });
            if matches!(done, Some(Ok(()))) { answer } else { unsafe { DefSubclassProc(window, message, w, l) } }
        }
        // SAFETY: as Windows asks of every subclass.
        _ => unsafe { DefSubclassProc(window, message, w, l) },
    }
}

impl Menu {
    /// Returns the id of the item of ours that was picked, if it was one.
    ///
    /// SAFETY: the calling thread must own the window.
    unsafe fn open(&self, window: HWND) -> windows::core::Result<Option<String>> {
        unsafe {
            // Never undone, because programs that the menu started may still need this thread's COM.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let list = OwnedMenu(CreatePopupMenu()?);
            let is_down = |key: u16| GetKeyState(key.into()) < 0;
            let explorer = if self.paths.len() > MOST_ITEMS { Err(E_FAIL.into()) } else { menu_of(&self.paths) };
            if let Ok(explorer) = &explorer {
                let more = if is_down(VK_SHIFT.0) { CMF_EXTENDEDVERBS } else { 0 };
                explorer.QueryContextMenu(list.0, 0, 1, OWN - 1, CMF_ITEMMENU | more).ok()?;
                leave_out(explorer, list.0);
                if let Ok(explorer) = explorer.cast() {
                    let _ = self.explorer.set(explorer);
                }
            }
            self.insert_own(list.0)?;

            let scale = GetDpiForWindow(window) as f32 / 96.0;
            let mut at = POINT { x: (self.at.0 * scale) as i32, y: (self.at.1 * scale) as i32 };
            let _ = ClientToScreen(window, &mut at);
            let picked = TrackPopupMenuEx(list.0, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, window, None).0 as u32;
            // Else the menu could hang on to the keyboard.
            let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
            if picked >= OWN {
                return Ok(self.groups.iter().flatten().nth((picked - OWN) as usize).map(|item| item.id.clone()));
            }
            if picked == 0 {
                return Ok(None);
            }
            let folder: Vec<u16> = self.paths.first().and_then(|path| path.parent()).map(wide).unwrap_or_default();
            let number = (picked - 1) as usize;
            let command = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE | SEE_MASK_ASYNCOK | if is_down(VK_SHIFT.0) { CMIC_MASK_SHIFT_DOWN } else { 0 } | if is_down(VK_CONTROL.0) { CMIC_MASK_CONTROL_DOWN } else { 0 },
                hwnd: window,
                lpVerb: PCSTR(number as *const u8),
                lpVerbW: PCWSTR(number as *const u16),
                lpDirectoryW: if folder.is_empty() { PCWSTR::null() } else { PCWSTR(folder.as_ptr()) },
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: at,
                ..Default::default()
            };
            // What goes wrong here, Explorer's items tell the user themselves.
            let _ = explorer?.InvokeCommand((&raw const command).cast::<CMINVOKECOMMANDINFO>());
            Ok(None)
        }
    }

    unsafe fn insert_own(&self, list: HMENU) -> windows::core::Result<()> {
        let mut number = OWN;
        let mut at = 0;
        for group in self.groups.iter().filter(|group| !group.is_empty()) {
            for item in group {
                let title = wide(Path::new(&item.title.replace('&', "&&")));
                let state = if item.is_enabled { MF_STRING } else { MF_GRAYED };
                // SAFETY: the title ends with a NUL and is copied.
                unsafe { InsertMenuW(list, at, MF_BYPOSITION | state, number as usize, PCWSTR(title.as_ptr()))? };
                number += 1;
                at += 1;
            }
            // SAFETY: a separator has no text.
            unsafe { InsertMenuW(list, at, MF_BYPOSITION | MF_SEPARATOR, 0, None)? };
            at += 1;
        }
        Ok(())
    }
}

struct OwnedMenu(HMENU);

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        // SAFETY: nothing else has this menu.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: `SHParseDisplayName` allocates it this way.
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}

/// Explorer's menu, which has less in it for items from different folders.
///
/// SAFETY: the calling thread must have entered COM.
unsafe fn menu_of(paths: &[PathBuf]) -> windows::core::Result<IContextMenu> {
    let parse = |path: &PathBuf| {
        let mut pidl = std::ptr::null_mut();
        // SAFETY: the name ends with a NUL, and `pidl` is a valid place for the answer.
        unsafe { SHParseDisplayName(PCWSTR(wide(path).as_ptr()), None, &mut pidl, 0, None) }.map(|()| Pidl(pidl))
    };
    let pidls: Vec<Pidl> = paths.iter().map(parse).collect::<windows::core::Result<_>>()?;
    let raw: Vec<*const ITEMIDLIST> = pidls.iter().map(|pidl| pidl.0.cast_const()).collect();
    // SAFETY: the lists live until the end of this function, and what is made from them copies them.
    unsafe {
        let of_one_folder = SHCreateShellItemArrayFromIDLists(&raw).and_then(|items| items.BindToHandler(None, &BHID_SFUIObject));
        of_one_folder.or_else(|_| SHGetDesktopFolder()?.GetUIObjectOf(HWND::default(), &raw, None))
    }
}

/// SAFETY: `list` must have been filled by `explorer`, with numbers from 1 on.
unsafe fn leave_out(explorer: &IContextMenu, list: HMENU) {
    unsafe {
        for at in (0..GetMenuItemCount(Some(list))).rev() {
            let number = GetMenuItemID(list, at);
            // Submenus and lines have no number.
            if number == 0 || number >= OWN {
                continue;
            }
            let mut verb = [0u16; 64];
            let has_verb = explorer.GetCommandString((number - 1) as usize, GCS_VERBW, None, PSTR(verb.as_mut_ptr().cast()), verb.len() as u32 - 1).is_ok();
            let verb = String::from_utf16_lossy(&verb);
            if has_verb && LEFT_OUT.contains(&verb.trim_end_matches('\0')) {
                let _ = RemoveMenu(list, at as u32, MF_BYPOSITION);
            }
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(once(0)).collect()
}
