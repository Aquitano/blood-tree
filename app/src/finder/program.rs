//! The program around the search: how it starts, waits in the tray without a window, and comes back.

use std::sync::atomic::Ordering;
use std::time::Duration;

use blood_tree_engine::index::{self, pipe};
use blood_tree_engine::{autostart, elevation};
use rune::{App, AppHandle, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec, Tx};

use super::{FIELD, Status};
use crate::state::State;

/// Starts the program in the tray, without a window.
pub const BACKGROUND_FLAG: &str = "--background";
/// Whether nothing is left to do for this start of the program: it only helped another process, a window
/// that was open already came to the front, or there is nothing to wait with in the tray.
pub fn is_done() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if let [_, flag, pipe] = args.as_slice()
        && flag == pipe::HELPER_FLAG
    {
        std::process::exit(pipe::run_helper(pipe).is_err().into());
    }
    if is_background() {
        return !index::default_file().is_some_and(|file| file.exists());
    }
    !is_guest() && pipe::show_or_wait()
}

pub fn is_background() -> bool {
    std::env::args_os().nth(1).is_some_and(|arg| arg == BACKGROUND_FLAG)
}

/// Whether this process leaves the live index to another one: it was started for one folder, for a check,
/// or with rights that `bt` does not have.
fn is_guest() -> bool {
    std::env::args_os().len() > 1 && !is_background() || elevation::is_elevated()
}

pub fn attach(app: App<State>, state: &mut State) -> App<State> {
    state.finder.app = Some(app.handle());
    if is_guest() {
        state.finder.status = Status::Elsewhere;
    }
    // The number winresource gives the icon.
    rune::set_app_icon_resource(1);
    if is_background() { app.windowless().args([]) } else { app }
}

impl State {
    pub fn start_finder(&mut self) {
        if is_guest() {
            return;
        }
        if !self.finder.start() {
            // Another start of the program was faster.
            if pipe::show_or_wait() {
                self.finder.quit();
            } else {
                self.finder.start();
            }
        }
        if self.settings.starts_with_search && !is_background() && self.finder.status != Status::Elsewhere {
            self.open_finder(true);
        }
    }

    /// Prepares the window for coming back from the tray, or to the front.
    pub fn show_window(&mut self, tx: &mut Tx) {
        if self.settings.starts_with_search {
            if self.finder.is_open && self.finder.shared.is_shown.load(Ordering::Relaxed) {
                tx.select_all_text(FIELD);
            } else {
                self.open_finder(true);
            }
            tx.focus_when_shown(FIELD, false);
        }
    }

    /// The window is gone. Returns whether the program should be, too.
    pub fn close_window(&mut self) -> bool {
        const ON_ITS_WAY: Duration = Duration::from_millis(500);
        self.finder.hide();
        if self.finder.promised.take().is_some_and(|at| at.elapsed() < ON_ITS_WAY) {
            // The user closed the window and then started the program again, but the start was heard first.
            if let Some(app) = self.finder.app() {
                let open = app.clone();
                app.update(move |s, tx| {
                    s.show_window(tx);
                    open.open();
                });
            }
            return false;
        }
        // A scan can take more memory than the index, and nobody looks at it anymore.
        self.forget_scan();
        self.finder.is_ending = !(self.settings.keeps_in_tray && self.finder.tray.is_some());
        if !self.finder.is_ending {
            // From the tray the program may be stopped by force, such as by the end of Windows or an update.
            self.save_settings_soon();
        }
        self.finder.is_ending
    }

    /// Keeps the program in the tray when its window closes, or no longer.
    pub fn set_background(&mut self, is_on: bool) {
        self.settings.keeps_in_tray = is_on;
        self.show_tray(is_on);
    }

    pub fn show_tray(&mut self, is_on: bool) {
        self.finder.tray = None;
        let Some(app) = self.finder.app.clone().filter(|_| is_on) else { return };
        let Ok(icon) = TrayIcon::from_png_resized(include_bytes!("../../../assets/tree.png"), 32) else { return };
        let menu = vec![TrayItem::action("search", "Search"), TrayItem::action("disk", "Disk usage"), TrayItem::Separator, TrayItem::action("quit", "Quit")];
        let show = |app: &AppHandle<State>, finds: bool| {
            app.update(move |s, tx| {
                s.settings.starts_with_search = finds;
                if finds { s.show_window(tx) } else { s.open_finder(false) }
            });
            app.open();
        };
        let tray = Tray::new(TraySpec::new("blood-tree", "blood-tree", icon).tooltip("blood-tree").menu(menu), move |event| match event {
            TrayEvent::Activate { .. } => show(&app, true),
            TrayEvent::Menu(id) if id == "quit" => app.update(|s, _| s.finder.quit()),
            TrayEvent::Menu(id) => show(&app, id == "search"),
            _ => {}
        });
        match tray {
            Ok(tray) => self.finder.tray = Some(tray),
            Err(error) => self.error = Some(format!("Could not show the tray icon. {error}")),
        }
    }

    pub fn starts_with_windows(&self) -> bool {
        autostart::is_on()
    }

    pub fn toggle_autostart(&mut self) {
        let done = if autostart::is_on() { autostart::turn_off() } else { autostart::turn_on(BACKGROUND_FLAG) };
        if let Err(error) = done {
            self.error = Some(format!("Windows did not change this setting. {error}"));
        }
    }

    /// Opens the search from anywhere with these keys, such as `ctrl+alt+f`.
    pub fn set_hotkey(&mut self, keys: Option<String>) {
        let Some(app) = self.finder.app.clone() else { return };
        if let Some(old) = self.finder.hotkey.take() {
            let _ = app.unregister_shortcut(old);
        }
        self.settings.hotkey = keys.clone();
        let Some(keys) = keys else { return };
        let window = app.clone();
        let on_press = move |s: &mut State, tx: &mut Tx| {
            s.settings.starts_with_search = true;
            s.show_window(tx);
            window.open();
        };
        match keys.parse().and_then(|shortcut| app.register_shortcut(shortcut, on_press)) {
            Ok(id) => self.finder.hotkey = Some(id),
            Err(error) => self.error = Some(format!("{keys} cannot open search. {error}")),
        }
    }
}
