//! The search page: what is typed and what the live index finds.

mod keeping;
mod program;
pub mod view;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use blood_tree_engine::elevation::ElevationError;
use blood_tree_engine::index::pipe::{self, HelperError};
use blood_tree_engine::index::{Index, ItemId, Live, Order, SortBy};
use blood_tree_engine::query::{Dialect, Query};
use blood_tree_engine::scan::{Flags, Progress};
use blood_tree_engine::{actions, elevation, shell_menu};
use rune::{AppHandle, Key, KeyEvent, Latest, Mods, ShortcutId, TextEdit, Tray, Tx, WakeKey, Waker};
use rune_kit::{SortDir, TableState};

use keeping::{Building, Setup, Shared};
pub use program::{attach, is_done};

use crate::selection::Selection;
use crate::settings::Settings;
use crate::state::{BIN, State};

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

    // Searching

    fn search(&mut self, order: Order, is_new: bool) {
        self.stop.store(true, Ordering::Relaxed);
        self.is_stale = false;
        self.searched = Instant::now();
        if is_new {
            self.error = None;
        }
        let Some(live) = self.live().filter(|_| self.shared.is_shown.load(Ordering::Relaxed)) else { return };
        let query = match Query::parse_for(Dialect::Live, &self.text.text, SystemTime::now()) {
            Ok(query) => query,
            Err(error) => {
                self.searcher.cancel();
                self.error = Some(error.message);
                return;
            }
        };
        self.stop = Arc::new(AtomicBool::new(false));
        let stop = self.stop.clone();
        self.searcher.request((), move |()| {
            let index = live.read();
            let started = Instant::now();
            let found = index.search(&query, order, MOST_LISTED, &stop);
            let took = started.elapsed();
            Answer { ids: found.ids, total: found.total, took, numbering: index.numbering, is_new }
        });
    }

    fn land(&mut self, answer: Answer) {
        self.searched = Instant::now();
        (self.ids, self.total, self.took) = (answer.ids, answer.total, answer.took);
        self.drawn.borrow_mut().clear();
        if answer.is_new {
            self.selection.clear();
            self.table.reset_selection();
            self.is_new = true;
        } else {
            self.keep_listed_selected();
        }
    }

    /// Nothing may stay selected out of sight.
    fn keep_listed_selected(&mut self) {
        if !self.selection.is_empty() {
            let listed: HashSet<ItemId> = self.ids.iter().copied().collect();
            self.selection.renumber(|id| listed.contains(&id).then_some(id));
        }
        match self.selection.current().and_then(|id| self.ids.iter().position(|&at| at == id)) {
            Some(row) => {
                let key = row.to_string();
                if self.table.cursor() != Some(&key) {
                    self.table.select(key);
                }
            }
            None => self.table.reset_selection(),
        }
    }

    /// Returns whether rows went, because a click on a list that still shows them would pick others.
    fn renumber(&mut self, from: u64, to: u64, new_ids: &[ItemId]) -> bool {
        if from != self.numbering {
            return false;
        }
        let now = |id: ItemId| new_ids.get(id as usize).copied().filter(|&id| id != ItemId::MAX);
        let count = self.ids.len();
        self.ids = self.ids.iter().filter_map(|&id| now(id)).collect();
        self.selection.renumber(now);
        self.numbering = to;
        let has_fewer = self.ids.len() < count;
        if has_fewer {
            self.total -= count - self.ids.len();
            self.drawn.borrow_mut().clear();
            self.keep_listed_selected();
        }
        has_fewer
    }

    /// Takes in what the threads have to say. Returns whether anything visible changed.
    fn poll(&mut self, order: Order) -> bool {
        let mut changed = false;
        while let Ok(message) = self.messages.1.try_recv() {
            changed |= !matches!(message, Message::Changed | Message::Renumbered { .. });
            match message {
                Message::Progress(progress) => {
                    if let Some(building) = &mut self.building {
                        building.progress = progress;
                    }
                }
                Message::Loaded(Ok(())) => self.take_on(order),
                // The drives were read again in the meantime.
                Message::Loaded(Err(_)) if self.live().is_some() => {}
                Message::Loaded(Err(error)) => {
                    self.status = Status::Missing;
                    // Without an index there is nothing to wait with in the tray. A window may just not be there yet.
                    if program::is_background() && self.promised.is_none() && self.app.as_ref().is_some_and(|app| !app.is_visible()) {
                        self.quit();
                    }
                    self.open_setup();
                    if let Some(setup) = &mut self.setup {
                        setup.error = Some(format!("The saved index cannot be used. {error}"));
                    }
                }
                Message::Built(Ok(())) => {
                    (self.building, self.setup) = (None, None);
                    self.take_on(order);
                }
                Message::Built(Err(error)) => {
                    self.building = None;
                    let error = match error {
                        HelperError::Cancelled => None,
                        HelperError::Elevation(ElevationError::Declined) => Some("Administrator rights were declined. The slower way works without them.".to_owned()),
                        error => Some(error.to_string()),
                    };
                    *self.setup.as_mut().map_or(&mut self.error, |setup| &mut setup.error) = error;
                }
                Message::Changed => self.is_stale = true,
                Message::Outdated => self.rebuild(),
                Message::Renumbered { from, to, new_ids } => changed |= self.renumber(from, to, &new_ids),
                Message::Unsaved(error) => self.error = Some(format!("The index could not be saved, so the next start has to read the drives again. {error}")),
            }
        }
        if let Some(answer) = self.searcher.take().or_else(|| self.early.take()) {
            match answer.numbering.cmp(&self.numbering) {
                std::cmp::Ordering::Equal => {
                    self.land(answer);
                    changed = true;
                }
                std::cmp::Ordering::Greater => self.early = Some(answer),
                std::cmp::Ordering::Less => self.search(order, answer.is_new),
            }
        }
        changed
    }

    fn take_on(&mut self, order: Order) {
        let Some(live) = self.live() else { return };
        let is_first = std::mem::replace(&mut self.status, Status::Ready) != Status::Ready;
        live.set_watched(self.shared.is_shown.load(Ordering::Relaxed));
        self.clear_list();
        self.numbering = live.read().numbering;
        self.search(order, is_first);
        self.wait_shortly();
    }

    /// Most searches are done by then, so the list changes in the same picture as what caused it.
    fn wait_shortly(&self) {
        const PATIENCE: Duration = Duration::from_millis(15);
        while self.searcher.is_pending() && self.searched.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// How long until the list should be searched again, if it should.
    pub fn due(&self) -> Option<Duration> {
        let is_due = self.is_stale && !self.searcher.is_busy() && self.shared.is_shown.load(Ordering::Relaxed);
        is_due.then(|| REFRESH.max(self.took * 10).saturating_sub(self.searched.elapsed()))
    }

    // Reading the list

    /// What a row shows, or nothing for the moment in which its item has a number that is not known yet.
    pub fn row(&self, at: usize) -> Option<Row> {
        if let Some(row) = self.drawn.borrow().get(&at) {
            return Some(row.clone());
        }
        const MOST_DRAWN: usize = 4096;
        let row = self.with_index(|index| Some(read(index, *self.ids.get(at)?)))?;
        let mut drawn = self.drawn.borrow_mut();
        if drawn.len() >= MOST_DRAWN {
            drawn.clear();
        }
        drawn.insert(at, row.clone());
        Some(row)
    }

    /// Reads from the index while the numbers in `ids` are those of the index.
    fn with_index<T>(&self, read: impl FnOnce(&Index) -> Option<T>) -> Option<T> {
        let live = self.live()?;
        let index = live.read();
        if index.numbering == self.numbering { read(&index) } else { None }
    }

    /// The selected items from top to bottom.
    fn selected(&self) -> Vec<ItemId> {
        match self.selection.only() {
            Some(id) => vec![id],
            None => self.ids.iter().copied().filter(|&id| self.selection.contains(id)).collect(),
        }
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let selected = self.selected();
        self.with_index(|index| Some(selected.into_iter().map(|id| PathBuf::from(index.path(id))).collect())).unwrap_or_default()
    }

    /// The path and size of the one selected item.
    pub fn described(&self) -> Option<(String, Row)> {
        let id = self.selection.only()?;
        self.with_index(|index| Some((index.path(id), read(index, id))))
    }

    /// Takes a click or an arrow key that landed on a row.
    pub fn press_row(&mut self, key: &str, mods: Mods) {
        let Some(&id) = key.parse().ok().and_then(|at: usize| self.ids.get(at)) else { return };
        self.selection.pick(id, mods, if mods.shift { &self.ids } else { &[] });
    }

    /// Prepares a right click on a row: it keeps a selection that holds the row, else selects the row.
    pub fn aim_at_row(&mut self, at: usize) {
        if !self.ids.get(at).is_some_and(|&id| self.selection.contains(id)) {
            self.table.select(at.to_string());
            self.press_row(&at.to_string(), Mods::NONE);
        }
    }

    pub fn select_all(&mut self) {
        self.selection.set(self.ids.iter().copied());
    }

    pub fn select_current_only(&mut self) {
        if let Some(id) = self.selection.current().filter(|_| self.selection.len() > 1) {
            self.selection.pick(id, Mods::NONE, &[]);
        }
    }

    pub fn move_to_first_row(&mut self, tx: &mut Tx) {
        if !self.ids.is_empty() {
            self.table.reveal("0", tx);
            self.press_row("0", Mods::NONE);
        }
    }

    /// Everything selected that is not inside something else that is selected, or why it has to stay.
    fn removal(&self) -> Result<Removal, &'static str> {
        let selected = self.selected();
        let removal = self.with_index(|index| {
            let is_going = |id: ItemId| self.selection.contains(id) || index.ancestors(id).any(|up| self.selection.contains(up));
            if index.virtual_disks().into_iter().any(is_going) {
                return Some(Err("This holds the disk of Docker or a Linux system, which must not be deleted by hand."));
            }
            let is_inner = |id: ItemId| index.ancestors(id).any(|up| self.selection.contains(up));
            // A drive has no folder above it, and does not fit in the recycle bin.
            let ids: Vec<ItemId> = selected.into_iter().filter(|&id| index.parent(id).is_some() && !is_inner(id)).collect();
            (!ids.is_empty()).then(|| Ok(Removal {
                bytes: ids.iter().map(|&id| index.info(id).size).sum(),
                folders: ids.iter().filter(|&&id| index.is_dir(id)).count(),
                paths: ids.into_iter().map(|id| PathBuf::from(index.path(id))).collect(),
            }))
        });
        removal.unwrap_or(Err("Nothing here can be deleted. A drive has to stay."))
    }
}

fn read(index: &Index, id: ItemId) -> Row {
    let info = index.info(id);
    Row { name: index.name(id).to_owned(), folder: index.folder(id), size: info.size, modified: info.modified, flags: info.flags }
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
        if self.finder.app.is_some() && !self.finder.text.text.is_empty() && !elevation::is_elevated()
            && let Some(path) = self.finder.with_index(|index| self.finder.ids.first().map(|&id| index.path(id)))
        {
            shell_menu::warm_up(path.into());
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
            self.set_background(self.settings.keeps_in_tray);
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

    pub fn ask_to_remove_found(&mut self) {
        if self.finder.selection.is_empty() {
            return;
        }
        match self.finder.removal() {
            Ok(removal) => (self.finder.confirming, self.focus) = (Some(removal), Some(REMOVE_BUTTON)),
            Err(reason) => self.error = Some(reason.to_owned()),
        }
    }

    pub fn cancel_removing_found(&mut self) {
        self.finder.confirming = None;
        self.focus = Some(TABLE);
    }

    pub fn remove_found(&mut self) {
        self.focus = Some(TABLE);
        let Some(Removal { paths, .. }) = self.finder.confirming.take() else { return };
        self.run_action(move || {
            // The answer goes by what is on the disk afterwards, because Windows may move some and refuse others.
            let _ = actions::trash(&paths);
            let stayed: Vec<&PathBuf> = paths.iter().filter(|path| path.symlink_metadata().is_ok()).collect();
            let who = match stayed.as_slice() {
                [] => return Ok(()),
                [one] => name_of(one),
                several => format!("{} of {} items", several.len(), paths.len()),
            };
            Err(format!("{who} could not be moved to the {BIN}. A program may still use it, or it takes administrator rights."))
        });
    }

}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use blood_tree_engine::index::{Excluded, Source, Volume};
    use blood_tree_engine::scan::Tree;

    use super::keeping::{follow, teller};
    use super::*;

    /// Lists a folder as if it were a drive, and follows the real drive it is on.
    fn listing(root: &Path) -> (State, Arc<Live>) {
        let volume = Volume::at_end(root.display().to_string()).expect("Windows keeps a journal of this drive");
        let source = Source { volume, tree: Tree::scan(root, |_| true).unwrap() };
        let live = Arc::new(Live::new(Index::new(vec![source], |_, _| false), Excluded::default(), root.join("index")));
        let mut state = State::new();
        state.finder.shared.set_live(Some(live.clone()));
        state.finder.status = Status::Ready;
        state.open_finder(true);
        let (follower, shared, send) = (live.clone(), state.finder.shared.clone(), state.finder.sender());
        std::thread::spawn(move || follow(&follower, &shared, send));
        (state, live)
    }

    fn wait(state: &mut State, what: &str, is_done: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is_done(state) {
            assert!(Instant::now() < deadline, "{what}");
            state.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_selection_stays_on_its_file_while_the_list_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let root = PathBuf::from(root.display().to_string().trim_start_matches(r"\\?\"));
        let folder = root.join("folder");
        fs::create_dir(&folder).unwrap();
        for name in ["b.txt", "c.txt", "d.txt"] {
            fs::write(folder.join(name), name).unwrap();
        }
        let (mut state, live) = listing(&root);
        state.finder.text = TextEdit::new(".txt");
        state.search_everything();
        wait(&mut state, "the files are found", |s| s.finder.total == 3);
        state.finder.press_row("1", Mods::NONE);
        state.finder.table.select("1");
        assert_eq!(state.finder.selected_paths(), [folder.join("c.txt")]);

        // Writing the index gives every item a new number.
        fs::write(folder.join("a.txt"), b"a").unwrap();
        wait(&mut state, "a new file is listed", |s| s.finder.total == 4);
        live.save_with(&teller(&state.finder.shared, state.finder.sender())).unwrap();
        fs::write(folder.join("a2.txt"), b"a").unwrap();
        wait(&mut state, "another file is listed", |s| s.finder.total == 5);
        assert_eq!(state.finder.selected_paths(), [folder.join("c.txt")]);
        assert_eq!(state.finder.table.cursor(), Some("3"));

        fs::remove_file(folder.join("c.txt")).unwrap();
        wait(&mut state, "the file is gone from the list", |s| s.finder.total == 4);
        assert!(state.finder.selection.is_empty() && state.finder.table.cursor().is_none());
        live.stop();
    }

    #[test]
    fn what_is_gone_or_out_of_the_list_cannot_be_picked_and_disks_have_to_stay() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let root = PathBuf::from(root.display().to_string().trim_start_matches(r"\\?\"));
        fs::create_dir_all(root.join("distro")).unwrap();
        for name in ["a.txt", "b.txt", "distro/EXT4.vhdx"] {
            fs::write(root.join(name), name).unwrap();
        }
        let (mut state, live) = listing(&root);
        state.search_everything();
        wait(&mut state, "everything is found", |s| s.finder.total == 5);
        let pick = |state: &mut State, name: &str| {
            let at = (0..state.finder.ids.len()).find(|&at| state.finder.row(at).is_some_and(|row| row.name == name)).unwrap();
            state.finder.press_row(&at.to_string(), Mods::NONE);
        };
        for name in ["EXT4.vhdx", "distro"] {
            pick(&mut state, name);
            state.ask_to_remove();
            assert!(state.finder.confirming.is_none() && state.error.take().is_some(), "{name}");
        }
        pick(&mut state, "a.txt");
        state.ask_to_remove();
        assert_eq!(state.finder.confirming.take().unwrap().paths, [root.join("a.txt")]);

        // As when the index is written while a file goes.
        let gone = state.finder.ids[0];
        let (from, new_ids) = (state.finder.numbering, (0..=state.finder.ids.iter().copied().max().unwrap()).map(|id| if id == gone { ItemId::MAX } else { id }).collect::<Vec<_>>());
        assert!(state.finder.renumber(from, from, &new_ids));
        state.finder.select_all();
        assert_eq!((state.finder.total, state.finder.selected_paths().len()), (4, 4));

        // An answer that no longer lists what was picked while it was on its way.
        let kept = state.finder.ids[1];
        state.finder.land(Answer { ids: vec![kept], total: 1, took: Duration::ZERO, numbering: from, is_new: false });
        assert_eq!(state.finder.selection.sorted(), [kept]);
        live.stop();
    }

    #[test]
    fn a_close_that_was_on_its_way_does_not_end_a_program_that_promised_its_window() {
        let mut state = State::new();
        state.finder.promised = Some(Instant::now());
        assert!(!state.close_window() && !state.finder.is_ending);
        state.finder.promised = Instant::now().checked_sub(Duration::from_secs(5));
        assert!(state.close_window() && state.finder.is_ending);
    }
}
