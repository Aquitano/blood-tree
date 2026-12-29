//! The search page: what is typed and what the live index finds.

mod keeping;
mod list;
mod program;
mod search;
pub mod view;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use blood_tree_engine::index::pipe::{self, HelperError};
use blood_tree_engine::index::{ItemId, Live, Order, SortBy};
use blood_tree_engine::scan::{Flags, Progress};
use blood_tree_engine::{elevation, shell_menu};
use rune::{AppHandle, Key, KeyEvent, Latest, ShortcutId, TextEdit, Tray, Tx, WakeKey, Waker};
use rune_kit::{SortDir, TableState};

use keeping::{Building, Setup, Shared};
pub use program::{attach, is_done};

use crate::selection::Selection;
use crate::settings::Settings;
use crate::state::State;

/// The keys of the search field and of the list below it.
pub const FIELD: &str = "find";
pub const TABLE: &str = "found";
/// The key of the button that deletes.
pub const REMOVE_BUTTON: &str = "confirm-found";

/// A list that keeps changing is searched again at most this often, and never for more than a tenth of the time.
const REFRESH: Duration = Duration::from_millis(400);
/// The window keeps a key for every row and compares them all when the list changes, which should not be felt.
const MOST_LISTED: usize = 10_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// Nobody has asked for an index yet.
    Missing,
    Loading,
    Ready,
    /// Another process of this program has it.
    Elsewhere,
}

/// What a row shows. Kept until the next search, because the numbers of items change under a drawn list.
#[derive(Clone)]
pub struct Row {
    pub name: String,
    pub folder: String,
    pub size: u64,
    pub modified: u32,
    pub flags: Flags,
}

/// Items waiting for the user to confirm that they go.
pub struct Removal {
    pub paths: Vec<PathBuf>,
    pub bytes: u64,
    pub folders: usize,
}

/// What a finished search hands over.
struct Answer {
    ids: Vec<ItemId>,
    total: usize,
    took: Duration,
    numbering: u64,
    is_new: bool,
}

enum Message {
    Loaded(Result<(), String>),
    Progress(Progress),
    Built(Result<(), HelperError>),
    Changed,
    Outdated,
    Renumbered { from: u64, to: u64, new_ids: Vec<ItemId> },
    Unsaved(String),
}

pub struct Finder {
    /// The window shows the search page, and not what uses the space of a disk.
    pub is_open: bool,
    pub status: Status,
    shared: Arc<Shared>,
    app: Option<AppHandle<State>>,
    /// The program is closing, so it cannot show its window to another start of it.
    is_ending: bool,
    /// When another start of the program last left because this one shows its window.
    promised: Option<Instant>,
    waker: Option<Waker>,
    messages: (Sender<Message>, Receiver<Message>),
    pub setup: Option<Setup>,
    pub building: Option<Building>,

    pub text: TextEdit,
    pub error: Option<String>,
    pub ids: Vec<ItemId>,
    pub total: usize,
    pub took: Duration,
    /// Which numbers the items in `ids` have.
    numbering: u64,
    pub table: TableState,
    pub selection: Selection,
    drawn: RefCell<HashMap<usize, Row>>,
    searcher: Latest<Answer>,
    /// An answer that counts in new numbers, which `ids` and the selection have yet to hear of.
    early: Option<Answer>,
    /// Ends the running search.
    stop: Arc<AtomicBool>,
    /// The index has changed since the last search.
    is_stale: bool,
    searched: Instant,
    /// The list has new contents, which are to be read from the top.
    pub is_new: bool,
    pub confirming: Option<Removal>,
    pub shows_syntax: bool,

    tray: Option<Tray>,
    hotkey: Option<ShortcutId>,
}

impl Finder {
    pub fn new(settings: &Settings) -> Finder {
        let mut table = TableState::new().key(TABLE);
        let order = settings.found_order;
        table.set_sort(column(order.by), direction(order));
        Finder {
            is_open: false,
            status: Status::Missing,
            shared: Arc::default(),
            app: None,
            is_ending: false,
            promised: None,
            waker: None,
            messages: mpsc::channel(),
            setup: None,
            building: None,
            text: TextEdit::new(""),
            error: None,
            ids: Vec::new(),
            total: 0,
            took: Duration::ZERO,
            numbering: 0,
            table,
            selection: Selection::default(),
            drawn: RefCell::default(),
            searcher: Latest::default(),
            early: None,
            stop: Arc::default(),
            is_stale: false,
            searched: Instant::now(),
            is_new: false,
            confirming: None,
            shows_syntax: false,
            tray: None,
            hotkey: None,
        }
    }

    pub fn app(&self) -> Option<AppHandle<State>> {
        self.app.clone()
    }

    /// Ends the program.
    fn quit(&mut self) {
        self.is_ending = true;
        self.app.iter().for_each(AppHandle::quit);
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.searcher.set_waker(waker.clone());
        self.waker = Some(waker);
    }

    pub fn live(&self) -> Option<Arc<Live>> {
        self.shared.live()
    }

    pub fn is_working(&self) -> bool {
        self.status == Status::Loading || self.building.is_some() || self.searcher.is_busy()
    }

    fn sender(&self) -> impl Fn(Message) + Clone + Send + 'static {
        let (sender, waker) = (self.messages.0.clone(), self.waker.clone());
        move |message| {
            let _ = sender.send(message);
            waker.iter().for_each(|w| w());
        }
    }

    /// Asks for the frames that the page needs beyond this one.
    pub fn before_frame(&mut self, tx: &mut Tx) {
        const SEARCH_AGAIN: WakeKey = WakeKey::new(1);
        if std::mem::take(&mut self.is_new) {
            tx.scroll_into_view_in(TABLE, "0");
        }
        if let Some(due) = self.due() {
            tx.wake_after_key(SEARCH_AGAIN, due);
        }
    }

    fn set_shown(&self, is_shown: bool) {
        self.shared.is_shown.store(is_shown, Ordering::Relaxed);
        if let Some(live) = self.live() {
            live.set_watched(is_shown);
        }
    }

    /// Lets go of everything that only a window needs.
    pub fn hide(&mut self) {
        self.set_shown(false);
        self.stop.store(true, Ordering::Relaxed);
        self.searcher.cancel();
        self.early = None;
        self.text = TextEdit::new("");
        (self.error, self.confirming, self.shows_syntax, self.is_stale) = (None, None, false, false);
        self.clear_list();
        if self.building.is_none() {
            self.setup = None;
        }
    }

    /// Forgets every number of an item. Those of another index would mean other files.
    fn clear_list(&mut self) {
        (self.ids, self.total) = (Vec::new(), 0);
        self.drawn.borrow_mut().clear();
        self.selection.clear();
        self.table.reset_selection();
    }
}

pub fn column(by: SortBy) -> &'static str {
    match by {
        SortBy::Name => "name",
        SortBy::Path => "path",
        SortBy::Size => "size",
        SortBy::Modified => "modified",
        SortBy::Extension => "extension",
    }
}

fn direction(order: Order) -> SortDir {
    if order.is_descending { SortDir::Descending } else { SortDir::Ascending }
}

/// The part of the window's state that the search page works on together with the rest.
impl State {
    pub fn search_everything(&mut self) {
        self.finder.search(self.settings.found_order, true);
        self.finder.wait_shortly();
        self.finder.poll(self.settings.found_order);
        // Who has found something may want its menu next.
        if !self.finder.text.text.is_empty()
            && let Some(path) = self.finder.with_index(|index| self.finder.ids.first().map(|&id| index.path(id)))
        {
            self.warm_up_menu(path.into());
        }
    }

    /// Makes the first right click as fast as the later ones.
    pub fn warm_up_menu(&self, file: PathBuf) {
        if self.finder.app.is_some() && !elevation::is_elevated() {
            shell_menu::warm_up(file);
        }
    }

    /// Takes a key while the page is open. Returns whether it was one for the page.
    pub fn finder_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> Option<bool> {
        if !self.finder.is_open {
            return None;
        }
        if self.finder.shows_syntax {
            self.finder.shows_syntax = !matches!(event.key, Key::Escape | Key::Enter | Key::Function(1));
            return Some(!self.finder.shows_syntax);
        }
        if self.finder.confirming.is_none() {
            return Some(view::on_key(self, event, tx));
        }
        match event.key {
            Key::Enter if tx.focused() == Some(REMOVE_BUTTON) => self.remove_found(),
            Key::Enter | Key::Escape => self.cancel_removing_found(),
            _ => return Some(false),
        }
        Some(true)
    }

    pub fn poll_finder(&mut self) -> bool {
        let was = self.finder.status;
        if self.finder.due() == Some(Duration::ZERO) {
            self.finder.search(self.settings.found_order, false);
        }
        let changed = self.finder.poll(self.settings.found_order);
        if was != Status::Ready && self.finder.status == Status::Ready {
            // Without its window nothing else would show that it runs, or could end it.
            self.show_tray(self.settings.keeps_in_tray || program::is_background());
            self.set_hotkey(self.settings.hotkey.clone());
        }
        changed
    }

    /// Goes to the search page, or back to what uses the space.
    pub fn open_finder(&mut self, is_open: bool) {
        if is_open && self.finder.status == Status::Elsewhere && pipe::show() {
            return;
        }
        if is_open && matches!(self.finder.status, Status::Elsewhere) {
            self.finder.start();
        }
        if is_open && self.finder.is_open && self.finder.shared.is_shown.load(Ordering::Relaxed) {
            self.focus = Some(FIELD);
            return;
        }
        self.finder.is_open = is_open;
        self.settings.starts_with_search = is_open;
        if !is_open {
            self.finder.hide();
            self.focus_list();
            return;
        }
        self.finder.set_shown(true);
        self.finder.numbering = self.finder.live().map_or(0, |live| live.read().numbering);
        if self.finder.status == Status::Missing && self.finder.setup.is_none() {
            self.finder.open_setup();
        }
        self.focus = Some(FIELD);
        self.search_everything();
    }

    pub fn sort_found(&mut self, name: &str, dir: SortDir) {
        let by = [SortBy::Path, SortBy::Size, SortBy::Modified, SortBy::Extension].into_iter().find(|by| column(*by) == name).unwrap_or(SortBy::Name);
        // The first click on a number asks for the largest or the newest.
        let starts_high = by != self.settings.found_order.by && matches!(by, SortBy::Size | SortBy::Modified);
        let order = Order { by, is_descending: starts_high || dir == SortDir::Descending };
        self.settings.found_order = order;
        self.finder.table.set_sort(column(by), direction(order));
        self.finder.search(order, false);
        self.finder.is_new = true;
    }
}

#[cfg(test)]
mod tests;
