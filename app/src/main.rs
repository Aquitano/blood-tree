//! blood-tree: shows what is using space on a disk.
//!
//! Blood scans the disk (`core/`), `engine/` interprets the result, and this crate draws the
//! window with Rune.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg_attr(not(windows), path = "finder/none.rs")]
mod finder;
mod format;
mod icons;
mod keys;
mod selection;
mod settings;
mod state;
mod theme;
mod treemap;
mod view;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use blood_tree_engine::report::Report;
use rune::{App, AppSpec, Waker};

use settings::Settings;
use state::{CONFIRM_BUTTON, FAST_BUTTON, NORMAL_BUTTON, State, Tab};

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
        on_key: Some(keys::on_key),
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
mod tests;
