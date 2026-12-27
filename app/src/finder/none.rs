//! Stands in for the search page where there is none: only Windows tells everyone what changes on a whole drive.

use std::path::PathBuf;

use rune::{App, KeyEvent, Tx, Waker};

use crate::settings::Settings;
use crate::state::State;

pub const REMOVE_BUTTON: &str = "";

pub struct Finder {
    pub is_open: bool,
}

pub fn is_done() -> bool {
    false
}

pub fn attach(app: App<State>, _: &mut State) -> App<State> {
    app
}

impl Finder {
    pub fn new(_: &Settings) -> Finder {
        Finder { is_open: false }
    }

    pub fn set_waker(&mut self, _: Waker) {}

    pub fn is_working(&self) -> bool {
        false
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn before_frame(&mut self, _: &mut Tx) {}

    pub fn finish(&mut self) {}
}

impl State {
    pub fn start_finder(&mut self) {}

    pub fn open_finder(&mut self, _: bool) {}

    pub fn finder_key(&mut self, _: &KeyEvent, _: &mut Tx) -> Option<bool> {
        None
    }

    pub fn poll_finder(&mut self) -> bool {
        false
    }

    pub fn ask_to_remove_found(&mut self) {}

    pub fn warm_up_menu(&self, _: PathBuf) {}

    pub fn close_window(&mut self) -> bool {
        true
    }
}

pub mod view {
    use rune::{El, PopupMenu, el};
    use rune_kit::Kit;

    use crate::state::State;

    pub fn page(_: &State, _: &Kit, _: &mut Vec<El>) -> Option<El> {
        None
    }

    pub fn switch(_: &State, _: &Kit) -> El {
        el()
    }

    pub fn start_rows(_: &Kit) -> Option<El> {
        None
    }

    pub fn more_items(_: &State, menu: PopupMenu) -> PopupMenu {
        menu
    }

    pub fn pick_more(_: &mut State, _: &str) {}
}
