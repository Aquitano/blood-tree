//! blood-tree: shows what is using space on a disk.
//!
//! Blood scans the disk (`core/`), `engine/` interprets the result, and this crate draws the
//! window with Rune.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod format;
mod icons;
mod state;
mod theme;
mod treemap;
mod view;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use blood_tree_engine::actions;
use blood_tree_engine::report::Report;
use rune::{App, AppSpec, Key, KeyEvent, Tx, Waker};

use state::{State, Tab};

const SANS: &str = if cfg!(windows) { "Segoe UI Variable Text, Segoe UI" } else { "system-ui, Inter" };

/// The folder given on the command line, if any.
fn path_argument() -> Option<PathBuf> {
    std::env::args_os().nth(1).map(PathBuf::from).filter(|p| p.is_dir())
}

fn setup(s: &mut State, waker: Waker) {
    s.set_waker(waker);
    s.read_volumes();
    if let Some(root) = path_argument() {
        s.start_scan(root);
    }
}

fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let command = |c: char| event.key == Key::Command(c);
    match (&event.key, s.selected) {
        _ if s.confirming.is_some() => match event.key {
            Key::Enter => s.confirm_removal(),
            Key::Escape => s.confirming = None,
            _ => return false,
        },
        _ if command('f') => {
            s.open_tab(Tab::Files);
            tx.focus("search", true);
        }
        (Key::Function(5), _) => s.rescan(),
        (Key::Command(c @ '1'..='5'), _) => s.open_tab(Tab::ALL[*c as usize - '1' as usize]),
        (Key::Backspace, _) => s.zoom_out(),
        (Key::Delete, Some(id)) => s.ask_to_remove(id),
        (Key::Command('c'), Some(id)) => view::copy_path(s, id, tx),
        (Key::Command('e'), Some(id)) => s.act(id, actions::reveal),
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
            if s.replaced {
                tx.quit();
            }
            changed
        }),
        on_key: Some(on_key),
        scenes: &[
            ("folders", scanned),
            ("files", |s| scanned_tab(s, Tab::Files)),
            ("types", |s| scanned_tab(s, Tab::Types)),
            ("duplicates", |s| scanned_tab(s, Tab::Duplicates)),
            ("cleanup", |s| scanned_tab(s, Tab::CleanUp)),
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
}

fn main() {
    app().run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use blood_tree_engine::scan::ROOT;
    use rune::{Env, Mods, Runtime, WheelEvent};
    use std::fs;
    use std::path::Path;

    /// A window that shows a finished scan of `root`, map included.
    fn window(root: &Path) -> Runtime<State> {
        let mut rt = app().headless_runtime((1000.0, 700.0), Env { system_dark: true, scale: 1.0 });
        rt.state.finish(Report::scan(root, |_| true).map_err(|e| e.to_string()), Duration::ZERO);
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
        assert_eq!(rt.state.selected.map(|id| tree.name(id)), Some("movie.mkv"));
        assert_eq!(rt.state.rows.len(), 4, "every folder above the file is open");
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
    fn only_items_of_a_live_scan_can_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), b"abc").unwrap();
        let saved = dir.path().join("scan.btsnap");
        let settled = |s: &mut State| settle(s, |s| s.job.is_some());

        let mut state = State::new();
        state.start_scan(dir.path().to_owned());
        settled(&mut state);
        assert!(!state.can_remove(ROOT));
        assert!(state.can_remove(1));

        let report = state.report.clone().unwrap();
        blood_tree_engine::saved::write(&saved, |out| report.write_csv(out)).unwrap();
        state.open_saved(saved);
        settled(&mut state);
        assert!(!state.can_remove(1));
    }
}
