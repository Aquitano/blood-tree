//! blood-tree: shows what is using space on a disk.
//!
//! Blood scans the disk (`core/`), `engine/` interprets the result, and this crate draws the
//! window with Rune.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg_attr(not(windows), path = "no_finder.rs")]
mod finder;
mod format;
mod icons;
mod selection;
mod settings;
mod state;
mod theme;
mod treemap;
mod view;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use blood_tree_engine::report::Report;
use rune::{App, AppSpec, Key, KeyEvent, Tx, Waker};

use settings::Settings;
use state::{CONFIRM_BUTTON, FAST_BUTTON, NORMAL_BUTTON, REMEMBER_BOX, State, Tab};

const SANS: &str = if cfg!(windows) { "Segoe UI Variable Text, Segoe UI" } else { "system-ui, Inter" };

fn setup(s: &mut State, waker: Waker) {
    s.set_waker(waker);
    s.read_volumes();
    s.start_finder();
    match std::env::args_os().nth(1).map(PathBuf::from) {
        Some(folder) if folder.is_dir() => s.start_scan(folder),
        Some(saved) if saved.is_file() => s.open_saved(saved),
        _ => {}
    }
}

fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if s.shows_keys {
        s.shows_keys = !matches!(event.key, Key::Escape | Key::Enter | Key::Function(1));
        return !s.shows_keys;
    }
    if s.choosing.is_some() {
        match event.key {
            Key::Enter if tx.focused() == Some(FAST_BUTTON) => s.scan_fast(),
            Key::Enter if tx.focused() == Some(NORMAL_BUTTON) => s.scan_normally(),
            Key::Enter if tx.focused() == Some(REMEMBER_BOX) => s.toggle_remembered(),
            Key::Enter | Key::Escape => s.choosing = None,
            _ => return false,
        }
        return true;
    }
    if s.confirming.is_some() {
        match event.key {
            Key::Enter if tx.focused() == Some(CONFIRM_BUTTON) => s.confirm_removal(),
            Key::Enter | Key::Escape => s.cancel_removal(),
            _ => return false,
        }
        return true;
    }
    if let Some(is_used) = s.finder_key(event, tx) {
        return is_used;
    }
    if event.key == Key::Function(1) {
        s.shows_keys = true;
        return true;
    }
    if s.job.is_some() || s.report.is_none() {
        let cancels = event.key == Key::Escape && s.job.is_some();
        if cancels {
            s.cancel_scan();
        }
        return cancels;
    }
    if tx.text_focused() {
        return on_command(s, event, tx);
    }
    let mods = event.mods;
    match &event.key {
        Key::Left if mods.alt => s.zoom_back(),
        Key::Right if mods.alt => s.zoom_forward(),
        Key::BrowserBack => s.zoom_back(),
        Key::BrowserForward => s.zoom_forward(),
        Key::Up if mods.alt => s.zoom_out(),
        Key::Backspace => s.zoom_out(),
        Key::Enter if mods.alt => s.show_properties(),
        Key::Delete => s.ask_to_remove(),
        Key::Escape if s.error.is_some() => s.error = None,
        Key::Escape => s.clear_selection(),
        Key::ContextMenu => view::open_menu_at_cursor(s, tx),
        Key::Function(10) if mods.shift => view::open_menu_at_cursor(s, tx),
        Key::Command('c') => s.copy_paths(tx),
        Key::Command('e') => s.reveal_selected(),
        Key::Command('a') => s.select_all(),
        // As in WizTree. No file name worth typing starts with them.
        Key::Text(text) if text == "+" => s.zoom_to_selected(),
        Key::Text(text) if text == "-" => s.zoom_out(),
        Key::Text(text) => s.jump_to(text, tx),
        _ => return on_command(s, event, tx),
    }
    true
}

/// Keys that work wherever the keyboard is.
fn on_command(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Command('f') => {
            s.open_tab(Tab::Files);
            tx.focus("search", true);
        }
        Key::Function(5) => s.rescan(),
        Key::Command(c @ '1'..='5') => {
            s.open_tab(Tab::ALL[c as usize - '1' as usize]);
            s.focus_list();
        }
        _ => return false,
    }
    true
}

/// Headless snapshots run on a virtual clock, so these scenes scan before the first frame.
fn scanned(s: &mut State) {
    let root = std::env::var_os("BLOOD_TREE_SCENE_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let started = Instant::now();
    let result = Report::scan(&root, |_| true).map_err(|e| e.to_string());
    s.finish(result, started.elapsed());
}

fn scanned_tab(s: &mut State, tab: Tab) {
    scanned(s);
    s.open_tab(tab);
    settle(s, State::is_working);
}

fn settle(s: &mut State, waiting: fn(&State) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while waiting(s) && Instant::now() < deadline {
        s.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn app() -> App<State> {
    App::new(AppSpec {
        min_size: Some((820.0, 480.0)),
        families: (SANS, "ui-monospace"),
        setup: Some(setup),
        poll: Some(|s: &mut State, _, tx| {
            let changed = s.poll();
            if std::mem::take(&mut s.replaced) {
                // The live index stays, if there is one.
                tx.close_window();
            }
            s.finder.before_frame(tx);
            // Else the list would keep the row that was on top in its place.
            if std::mem::take(&mut s.has_new_matches)
                && let Some(first) = s.match_keys.first()
            {
                tx.scroll_into_view_in(Tab::Files.table(), first.as_str());
            }
            if let Some(key) = s.focus.take() {
                let is_button = [CONFIRM_BUTTON, FAST_BUTTON, NORMAL_BUTTON, finder::REMOVE_BUTTON].contains(&key);
                tx.focus_when_shown(key, is_button);
                if let Some(row) = s.cursor_key().filter(|_| !is_button && key == s.tab.table()) {
                    tx.scroll_into_view_in(key, row);
                }
            }
            changed
        }),
        on_key: Some(on_key),
        scenes: &[
            ("speed", |s| s.choose_scan(PathBuf::from(r"C:\"), false)),
            ("declined", |s| s.choose_scan(PathBuf::from(r"C:\"), true)),
            ("folders", scanned),
            ("files", |s| scanned_tab(s, Tab::Files)),
            ("types", |s| scanned_tab(s, Tab::Types)),
            ("duplicates", |s| scanned_tab(s, Tab::Duplicates)),
            ("cleanup", |s| scanned_tab(s, Tab::CleanUp)),
            #[cfg(windows)]
            ("setup", |s| {
                s.finder.is_open = true;
                s.finder.open_setup();
            }),
            #[cfg(windows)]
            ("search", |s| {
                s.finder.start();
                s.open_finder(true);
                s.finder.text = rune::TextEdit::new(std::env::var("BLOOD_TREE_SCENE_SEARCH").unwrap_or_default());
                settle(s, State::is_working);
            }),
            ("changes", |s| {
                scanned(s);
                if let Some(file) = std::env::var_os("BLOOD_TREE_SCENE_SAVED") {
                    s.compare_with(file.into());
                }
                settle(s, |s| s.comparison.is_none());
            }),
        ],
        ..AppSpec::new("blood-tree", (1320.0, 820.0), State::new, view::view)
    })
    .wheel_glide(false)
    .on_popup_menu(|s: &mut State, request, _| s.popup = Some(request))
    .on_placement(|s, placement, _| {
        s.settings.window = Some(placement.into());
        false
    })
    // Drawing with the processor is as fast here, opens the window sooner, and keeps the graphics driver
    // with its 100 MB out of a program that waits in the tray all day.
    .cpu_first(if cfg!(windows) { rune::CpuFirst::Only } else { rune::CpuFirst::Auto })
    .keep_running()
    .release_gpu_when_closed()
    .on_close(|s, tx| {
        if s.close_window() {
            tx.quit();
        }
    })
    .on_quit(|s, _| {
        s.settings_saver()();
        s.finder.finish();
    })
}

fn main() {
    if finder::is_done() {
        return;
    }
    let file = Settings::file();
    let settings = file.as_deref().map(Settings::load).unwrap_or_default();
    let mut app = app().color_scheme(settings.theme.scheme());
    if let Some(window) = settings.window {
        app = app.window_placement(window.into());
    }
    let mut state = State::with_settings(settings, file);
    let app = finder::attach(app, &mut state);
    app.with_state(state).run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::FastScan;
    use blood_tree_engine::volumes::{Volume, VolumeKind};
    use blood_tree_engine::scan::{NodeId, ROOT};
    use rune::{Env, Mods, Runtime, WheelEvent};
    use std::fs;
    use std::path::Path;

    /// A window that shows a finished scan of `root`, map included.
    fn window(root: &Path) -> Runtime<State> {
        let mut rt = app().headless_runtime((1000.0, 700.0), Env { system_dark: true, scale: 1.0 });
        rt.state.finish(Report::scan(root, |_| true).map_err(|e| e.to_string()), Duration::ZERO);
        // The map is asked for once the layout has given it a size, which takes a frame or two.
        while rt.state.map.size.0 == 0.0 {
            rt.frame(1.0 / 60.0);
        }
        rest(&mut rt);
        rt
    }

    /// Draws frames until no worker owes the window anything.
    fn rest(rt: &mut Runtime<State>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        rt.frame(1.0);
        while rt.state.is_working() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
            rt.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn clicking_a_treemap_tile_reveals_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("one").join("two");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("movie.mkv"), vec![1u8; 4 << 20]).unwrap();

        let mut rt = window(dir.path());
        assert_eq!(rt.state.rows.len(), 2, "only the root is open at first");

        let (x, y) = rt.find("map").unwrap();
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);

        let tree = rt.state.tree().unwrap();
        assert_eq!(rt.state.selection().only().map(|id| tree.name(id)), Some("movie.mkv"));
        assert_eq!(rt.state.rows.len(), 4, "every folder above the file is open");
    }

    #[test]
    fn several_selected_rows_are_dragged_together_and_a_click_picks_one() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(dir.path().join(name), name).unwrap();
        }
        let mut rt = window(dir.path());
        let middle = |rt: &Runtime<State>, name: &str| {
            let id = find(&rt.state, name);
            let key = &rt.state.rows.iter().find(|row| state::item_of_key(&row.key) == Some(id)).unwrap().key;
            rt.find(key).expect("the row is shown")
        };
        rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::NONE } });
        rt.frame(1.0 / 60.0);
        let selected = rt.state.selection().len();
        assert!(selected >= 3);

        let (x, y) = middle(&rt, "b.txt");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_move(x + 30.0, y + 30.0);
        assert!(rt.events.iter().any(|event| event.starts_with("drag-out")), "{:?}", rt.events);
        // From here on the system has the mouse.
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selection().len(), selected, "all of them go along");

        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        let tree = rt.state.tree().unwrap();
        assert_eq!(rt.state.selection().only().map(|id| tree.name(id)), Some("b.txt"));
    }

    #[test]
    fn every_input_shows_its_final_picture_in_the_next_frame() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..60 {
            fs::create_dir(dir.path().join(format!("{i}"))).unwrap();
            fs::write(dir.path().join(format!("{i}")).join("a.bin"), b"abc").unwrap();
        }
        let mut rt = window(dir.path());

        type Input = fn(&mut Runtime<State>);
        let press = |rt: &mut Runtime<State>, key| rt.key(KeyEvent { key, mods: Mods::NONE });
        let click: Input = |rt| {
            rt.pointer_move(200.0, 170.0);
            rt.pointer_down(200.0, 170.0);
            rt.pointer_up(200.0, 170.0);
        };
        // Without the pointer, because the row that scrolls under it lights up a little later.
        let wheel: Input = |rt| {
            rt.pointer_leave();
            let mut notch = WheelEvent::new(0.0, -100.0).precise(false).notch(true);
            (notch.x, notch.y) = (200.0, 170.0);
            rt.wheel_event(notch);
        };
        let open_tab: Input = |rt| {
            let (x, y) = rt.find("tab-Types").unwrap();
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
        };
        let mut check = |name: &str, input: &dyn Fn(&mut Runtime<State>)| {
            rest(&mut rt);
            input(&mut rt);
            let next = rt.frame_snapshot(1.0 / 60.0).snapshot;
            assert!(next == rt.frame_snapshot(1.0).snapshot, "{name} is still moving");
        };
        check("a click", &click);
        check("opening a folder", &|rt| press(rt, Key::Right));
        check("the wheel", &wheel);
        check("End", &|rt| press(rt, Key::End));
        check("a tab", &open_tab);
    }

    #[test]
    fn the_map_follows_the_theme() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("folder")).unwrap();
        fs::write(dir.path().join("folder").join("a.bin"), vec![1u8; 1 << 20]).unwrap();
        let mut rt = window(dir.path());
        let dark = rt.state.map.drawn.clone();
        rt.state.set_theme(settings::Theme::Light);
        rt.key(KeyEvent { key: Key::Down, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rest(&mut rt);
        assert!(!std::sync::Arc::ptr_eq(&dark, &rt.state.map.drawn));
    }

    fn find(state: &State, name: &str) -> NodeId {
        let tree = state.tree().unwrap();
        tree.ids().find(|&id| id != ROOT && tree.name(id) == name).unwrap()
    }

    #[test]
    fn only_items_of_a_live_scan_can_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("distro")).unwrap();
        fs::write(dir.path().join("distro").join("ext4.vhdx"), vec![1u8; 64 << 10]).unwrap();
        fs::write(dir.path().join("a.bin"), b"abc").unwrap();
        let saved = dir.path().join("scan.btsnap");

        let mut state = State::new();
        state.finish(Report::scan(dir.path(), |_| true).map_err(|e| e.to_string()), Duration::ZERO);
        assert!(!state.can_remove(find(&state, "a.bin")), "nothing goes before it is known what must stay");
        settle(&mut state, State::is_working);
        assert!(!state.can_remove(ROOT));
        assert!(state.can_remove(find(&state, "a.bin")));
        assert!(!state.can_remove(find(&state, "ext4.vhdx")));
        assert!(!state.can_remove(find(&state, "distro")), "it would take the disk inside with it");

        let report = state.report.clone().unwrap();
        blood_tree_engine::saved::write(&saved, |out| report.write_csv(out)).unwrap();
        state.open_saved(saved);
        settle(&mut state, State::is_working);
        assert!(!state.can_remove(find(&state, "a.bin")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn menus_open_inside_the_window() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), vec![1u8; 4 << 20]).unwrap();
        let mut rt = window(dir.path());
        let (x, y) = rt.find("more").unwrap();
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert!(rt.state.popup.is_some());
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(0.1);
        assert!(rt.state.popup.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_text_cannot_be_deleted() {
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(std::ffi::OsStr::from_bytes(b"a\xff")), b"abc").unwrap();
        fs::write(dir.path().join("b"), b"abc").unwrap();
        let mut state = State::new();
        state.start_scan(dir.path().to_owned());
        settle(&mut state, |s| s.job.is_some());
        settle(&mut state, State::is_working);
        assert!(state.can_remove(find(&state, "b")));
        assert!(!state.can_remove(find(&state, "a\u{fffd}")));
    }

    #[test]
    fn deleting_takes_the_selection_and_updates_what_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        for (path, size) in [("old/inner/x.log", 3 << 20), ("old/y.log", 1 << 20), ("keep/z.log", 2 << 20), ("w.log", 1 << 10)] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![1u8; size]).unwrap();
        }
        let mut rt = window(dir.path());
        let (old, inner, w) = (find(&rt.state, "old"), find(&rt.state, "inner"), find(&rt.state, "w.log"));
        let press = |rt: &mut Runtime<State>, key, mods| {
            rt.physical_input(rune::PhysicalInput::Modifiers(mods));
            rt.key(KeyEvent { key, mods });
            rt.frame(0.1);
        };
        let shift = Mods { shift: true, ..Mods::NONE };
        press(&mut rt, Key::Down, Mods::NONE);
        press(&mut rt, Key::Down, Mods::NONE);
        press(&mut rt, Key::Right, Mods::NONE);
        press(&mut rt, Key::Down, shift);
        assert_eq!(rt.state.selection().sorted(), { let mut ids = [old, inner]; ids.sort(); ids });
        assert_eq!(rt.state.selected_bytes(), 4 << 20, "the inner folder is part of the outer one");

        rt.state.zoom_to(inner);
        press(&mut rt, Key::Delete, Mods::NONE);
        assert_eq!(rt.state.confirming.as_ref().map(|c| c.ids.clone()), Some(vec![old]));
        press(&mut rt, Key::Tab, shift);
        press(&mut rt, Key::Enter, Mods::NONE);
        assert!(rt.state.confirming.is_none() && !rt.state.is_leaving(old), "Enter on Cancel cancels");
        press(&mut rt, Key::Down, Mods::NONE);
        assert_ne!(rt.state.selection().only(), None, "the list has the keyboard again");

        let ctrl = Mods { cmd: true, ctrl: true, ..Mods::NONE };
        press(&mut rt, Key::Command('2'), ctrl);
        press(&mut rt, Key::Down, Mods::NONE);
        press(&mut rt, Key::Down, Mods::NONE);
        assert_eq!(rt.state.selection().only(), Some(find(&rt.state, "z.log")));
        press(&mut rt, Key::Command('1'), ctrl);

        // The recycle bin itself is the engine's business.
        fs::remove_dir_all(dir.path().join("old")).unwrap();
        let report = rt.state.report.clone().unwrap();
        rt.state.land_removal(state::without_missing(&report, vec![old, w]));
        rest(&mut rt);

        let s = &rt.state;
        let tree = s.tree().unwrap();
        assert_eq!((tree.files(ROOT), tree.allocated(ROOT)), (2, tree.allocated(find(s, "keep")) + tree.allocated(find(s, "w.log"))));
        assert_eq!(s.rows.len(), 3);
        assert_eq!(s.match_keys.len(), 2);
        assert_eq!(s.map.root, ROOT, "the folder it showed is gone");
        assert!(s.selection().is_empty() && s.map.drawn.tile(find(s, "z.log")).is_some());
        assert_eq!(s.selection().current(), Some(find(s, "keep")), "the keyboard goes on from the next row");
        assert!(s.error.as_deref().is_some_and(|error| error.starts_with("w.log could not be moved")));

        rt.state.open_tab(state::Tab::Files);
        let at = rt.state.cursor_key().and_then(state::item_of_key);
        assert_eq!(at, Some(find(&rt.state, "z.log")), "the other lists stay on their row");
    }

    #[test]
    fn the_last_copy_does_not_stay_selected_out_of_sight() {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["a", "b"] {
            fs::create_dir(dir.path().join(folder)).unwrap();
            fs::write(dir.path().join(folder).join("same.bin"), vec![1u8; 4 << 20]).unwrap();
        }
        let mut state = State::new();
        state.start_scan(dir.path().to_owned());
        settle(&mut state, State::is_working);
        state.open_tab(state::Tab::Duplicates);
        settle(&mut state, State::is_working);
        state.toggle_group(0);
        let (first, last) = (state.duplicates.rows[1].key.clone(), state.duplicates.rows[2].key.clone());
        state.press_row(&last, Mods::NONE);
        assert_eq!(state.selection().len(), 1);

        let gone = state::item_of_key(&first).unwrap();
        let report = state.report.clone().unwrap();
        fs::remove_file(report.tree.path(gone)).unwrap();
        state.land_removal(state::without_missing(&report, vec![gone]));
        assert!(state.duplicates.rows.is_empty() && state.selection().is_empty());
    }

    #[test]
    fn a_drive_that_is_faster_for_an_administrator_asks_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let volume = |is_faster_as_admin| Volume {
            root: root.clone(),
            label: String::new(),
            file_system: "NTFS".to_owned(),
            total: 1,
            free: 0,
            kind: VolumeKind::Fixed,
            is_faster_as_admin,
        };
        let mut state = State::new_unelevated_for_test();
        state.volumes = vec![volume(true)];
        state.scan_picked(root.clone());
        assert!(state.choosing.is_some() && state.job.is_none());
        state.scan_normally();
        assert!(state.choosing.is_none() && state.job.is_some());
        assert_eq!(state.settings.fast_scan, FastScan::Ask);

        state.cancel_scan();
        state.scan_picked(root.clone());
        state.choosing.as_mut().unwrap().is_remembered = true;
        state.scan_normally();
        state.cancel_scan();
        state.scan_picked(root.clone());
        assert!(state.choosing.is_none() && state.job.is_some(), "the choice was to be remembered");

        let mut state = State::new();
        state.volumes = vec![volume(false)];
        state.scan_picked(root.clone());
        assert!(state.choosing.is_none() && state.job.is_some());
    }
}
