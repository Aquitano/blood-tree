//! What the window knows and how it changes. Slow work runs on workers and lands in [`State::poll`].

mod items;
mod lists;
mod map;
mod scanning;
mod selecting;

use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use blood_tree_engine::actions::ActionError;
use blood_tree_engine::cleanup::Suggestion;
use blood_tree_engine::duplicates::{DuplicateGroup, MatchBy};
use blood_tree_engine::elevation::{self, ElevationError};
use blood_tree_engine::query::Matches;
use blood_tree_engine::report::Report;
use blood_tree_engine::saved::OpenError;
use blood_tree_engine::scan::{NodeId, Progress, ROOT, Tree};
use blood_tree_engine::snapshot::Change;
use blood_tree_engine::volumes::{Volume, volumes};
use rune::{Latest, Live, LiveText, PopupMenuRequest, TextEdit, Waker};
use rune_kit::list_nav::TypeAhead;
use rune_kit::TableState;

use crate::finder::Finder;
use crate::selection::Selection;
use crate::settings::{FastScan, Settings, Sort, Theme};
use crate::treemap::{MapRequest, Treemap};
#[cfg(test)]
pub use items::without_missing;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Folders,
    Files,
    Types,
    Duplicates,
    CleanUp,
    /// Only there after a comparison with an earlier scan.
    Changes,
}

impl Tab {
    pub const ALL: [Tab; 6] = [Tab::Folders, Tab::Files, Tab::Types, Tab::Duplicates, Tab::CleanUp, Tab::Changes];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Folders => "Folders",
            Tab::Files => "Files",
            Tab::Types => "Types",
            Tab::Duplicates => "Duplicates",
            Tab::CleanUp => "Clean up",
            Tab::Changes => "Changes",
        }
    }

    /// The key of the tab's table.
    pub fn table(self) -> &'static str {
        match self {
            Tab::Folders => "folders",
            Tab::Files => "files",
            Tab::Types => "types",
            Tab::Duplicates => "duplicates",
            Tab::CleanUp => "cleanup",
            Tab::Changes => "changes",
        }
    }
}

/// One visible line of a list that nests.
pub struct Row {
    pub key: String,
    pub depth: u32,
    pub content: RowContent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RowContent {
    Item(NodeId),
    /// Index of a duplicate group or a suggestion.
    Group(usize),
}

/// The key of an item's row. A list keeps its place by its keys, and ids change when items go, so the
/// key also says which scan it is from.
fn item_key(scan: u64, id: NodeId) -> String {
    format!("{scan}.{id}")
}

pub fn item_of_key(key: &str) -> Option<NodeId> {
    key.split_once('.')?.1.parse().ok()
}

impl Row {
    fn item(scan: u64, id: NodeId, depth: u32) -> Row {
        Row { key: item_key(scan, id), depth, content: RowContent::Item(id) }
    }

    fn group(index: usize) -> Row {
        Row { key: format!("g{index}"), depth: 0, content: RowContent::Group(index) }
    }

    fn item_id(&self) -> Option<NodeId> {
        match self.content {
            RowContent::Item(id) => Some(id),
            RowContent::Group(_) => None,
        }
    }
}

/// A list of expandable groups, filled by a worker.
pub struct Grouped<T: Send + 'static> {
    pub groups: Option<Vec<T>>,
    pub rows: Vec<Row>,
    pub expanded: HashSet<usize>,
    pub table: TableState,
    worker: Latest<Vec<T>>,
    /// The scan the groups are from.
    scan: u64,
}

impl<T: Send + 'static> Grouped<T> {
    fn new(key: &str) -> Grouped<T> {
        Grouped {
            groups: None,
            rows: Vec::new(),
            expanded: HashSet::new(),
            table: TableState::new().key(key),
            worker: Latest::default(),
            scan: 0,
        }
    }

    fn reset(&mut self, scan: u64) {
        self.scan = scan;
        self.worker.cancel();
        self.groups = None;
        self.rows.clear();
        self.expanded.clear();
        self.table.reset_selection();
    }

    fn land(&mut self) -> bool {
        let Some(groups) = self.worker.take() else { return false };
        self.rows = (0..groups.len()).map(Row::group).collect();
        self.groups = Some(groups);
        true
    }

    /// Changes each group, or drops it when `change` returns nothing. Open groups stay open.
    fn update(&mut self, scan: u64, change: impl Fn(T) -> Option<T>, items: impl Fn(&T) -> Vec<NodeId>) {
        let Some(groups) = self.groups.take() else { return };
        self.scan = scan;
        let was_open = std::mem::take(&mut self.expanded);
        let mut left = Vec::new();
        self.rows.clear();
        for (old, group) in groups.into_iter().enumerate() {
            let Some(group) = change(group) else { continue };
            self.rows.push(Row::group(left.len()));
            if was_open.contains(&old) {
                self.expanded.insert(left.len());
                self.rows.extend(items(&group).into_iter().map(|id| Row::item(scan, id, 1)));
            }
            left.push(group);
        }
        self.groups = Some(left);
    }

    fn toggle(&mut self, index: usize, items: &[NodeId]) {
        let at = self.rows.iter().position(|r| r.content == RowContent::Group(index));
        let Some(at) = at else { return };
        if self.expanded.remove(&index) {
            self.rows.drain(at + 1..at + 1 + items.len());
        } else {
            self.expanded.insert(index);
            self.rows.splice(at + 1..at + 1, items.iter().map(|&id| Row::item(self.scan, id, 1)));
        }
    }
}

enum Message {
    Progress(Progress),
    Done(Box<Result<Report, String>>, Duration),
}

pub struct Comparison {
    /// When the older scan was made.
    pub since: String,
    /// Bytes on disk in the older scan.
    pub before: u64,
    pub changes: Vec<Change>,
    /// Where each change is in this scan, unless it is gone.
    pub ids: Vec<Option<NodeId>>,
}

pub struct Job {
    pub root: PathBuf,
    pub progress: Progress,
    is_saved: bool,
    messages: Receiver<Message>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

pub struct Map {
    pub drawn: Arc<Treemap>,
    pub root: NodeId,
    /// Folders shown before this one, and those left by going back.
    pub visited: Vec<NodeId>,
    undone: Vec<NodeId>,
    /// The view must not read this: moving the pointer changes only `outline` and [`State::pointed`].
    pub hovered: Option<NodeId>,
    pointer: Option<(f32, f32)>,
    pub outline: Live<[f32; 4]>,
    /// Width and height in points, and pixels per point.
    pub size: (f32, f32, f32),
    dark: bool,
    worker: Latest<Treemap>,
    requested: Option<MapRequest>,
}

/// What a finished background action reports.
enum Outcome {
    Opened(Result<(), ActionError>),
    Removed(Box<Removed>),
    Saved(PathBuf, io::Result<()>),
    Compared(Result<Comparison, OpenError>),
    /// The answer to the system's question whether to run as administrator, and the drive picked for it.
    Elevated(Option<PathBuf>, Result<(), ElevationError>),
}

/// What happened to the items the user wanted gone.
pub struct Removed {
    gone: Vec<NodeId>,
    /// The scan without them, and the new id of every old one.
    left: Option<(Report, Vec<Option<NodeId>>)>,
    error: Option<String>,
}

/// Items waiting for the user to confirm that they go.
pub struct Confirm {
    pub ids: Vec<NodeId>,
    /// How many selected items must not be deleted and stay.
    pub staying: usize,
}

/// A drive waiting for the user to choose between the fast and the normal scan.
pub struct Choice {
    pub root: PathBuf,
    /// The user said no when the system asked for administrator rights.
    pub is_declined: bool,
    /// Do the same for every drive from now on.
    pub is_remembered: bool,
}

/// What a rescan of the same folder should show again.
struct Place {
    root: PathBuf,
    expanded: Vec<PathBuf>,
    zoomed: PathBuf,
    selected: Vec<PathBuf>,
}

/// An outcome and the scan it belongs to.
type ScanOutcome = (u64, Outcome);

pub struct State {
    waker: Option<Waker>,
    pub settings: Settings,
    /// Nothing in tests and checks, which leave the user's settings alone.
    settings_file: Option<PathBuf>,
    elevated: bool,
    pub volumes: Vec<Volume>,
    volume_reader: Latest<Vec<Volume>>,
    outcomes: (Sender<ScanOutcome>, Receiver<ScanOutcome>),
    pub job: Option<Job>,
    pub report: Option<Arc<Report>>,
    /// The report was read from a file, so the disk may look different by now.
    is_saved: bool,
    /// Counts the scans shown, so that answers about an earlier one can be told apart.
    scan: u64,
    pub took: Duration,
    pub error: Option<String>,
    pub notice: Option<String>,
    /// An elevated window took over, so this one should close.
    pub replaced: bool,

    pub tab: Tab,
    pub width: f32,
    /// One for each tab.
    selections: [Selection; Tab::ALL.len()],
    typed: TypeAhead,
    /// The element that should take the keyboard in the next frame.
    pub focus: Option<&'static str>,
    /// The search has a new answer, which is to be read from the top.
    pub has_new_matches: bool,
    /// Describes the item under the pointer, or the selected one, or the whole scan.
    pub pointed: LiveText,
    /// Items on their way to the recycle bin.
    leaving: Vec<NodeId>,
    /// A scan during a removal could still count what is on its way out.
    rescans_after_removal: bool,
    pub confirming: Option<Confirm>,
    pub choosing: Option<Choice>,
    pub shows_keys: bool,
    /// The open menu on systems without menus of their own, such as Linux.
    pub popup: Option<PopupMenuRequest>,
    returning: Option<Place>,

    pub expanded: HashSet<NodeId>,
    pub rows: Vec<Row>,
    pub folders: TableState,

    pub search: TextEdit,
    pub search_error: Option<String>,
    pub matches: Option<Matches>,
    /// What the Files tab lists, from top to bottom.
    files_listed: Vec<NodeId>,
    pub match_keys: Vec<String>,
    pub files: TableState,
    searcher: Latest<Matches>,

    pub types: TableState,
    pub duplicates: Grouped<DuplicateGroup>,
    pub match_by: MatchBy,
    /// Bytes read so far and in total.
    pub duplicate_progress: Arc<(AtomicU64, AtomicU64)>,
    pub cleanup: Grouped<Suggestion>,
    pub comparison: Option<Comparison>,
    pub changes: TableState,

    pub map: Map,
    pub finder: Finder,
}

impl State {
    pub fn new() -> State {
        State::with_settings(Settings::default(), None)
    }

    #[cfg(test)]
    pub(crate) fn new_unelevated_for_test() -> State {
        let mut state = State::new();
        state.elevated = false;
        state
    }

    /// Starts as `settings` say, and keeps `file` up to date with what the user changes.
    pub fn with_settings(settings: Settings, file: Option<PathBuf>) -> State {
        let sorted_table = |key: &str, sort: Sort| {
            let mut table = TableState::new().key(key);
            table.set_sort(sort.by.column(), sort.dir());
            table
        };
        State {
            waker: None,
            settings_file: file,
            elevated: elevation::is_elevated(),
            volumes: Vec::new(),
            volume_reader: Latest::default(),
            outcomes: mpsc::channel(),
            job: None,
            report: None,
            is_saved: false,
            scan: 0,
            took: Duration::ZERO,
            error: None,
            notice: None,
            replaced: false,
            tab: Tab::Folders,
            width: 0.0,
            selections: Default::default(),
            typed: TypeAhead::Idle,
            focus: None,
            has_new_matches: false,
            pointed: LiveText::new(""),
            leaving: Vec::new(),
            rescans_after_removal: false,
            confirming: None,
            choosing: None,
            popup: None,
            shows_keys: false,
            returning: None,
            expanded: HashSet::new(),
            rows: Vec::new(),
            folders: sorted_table("folders", settings.folders_sort),
            search: TextEdit::new(""),
            search_error: None,
            matches: None,
            files_listed: Vec::new(),
            match_keys: Vec::new(),
            files: sorted_table("files", settings.files_sort),
            finder: Finder::new(&settings),
            settings,
            searcher: Latest::default().debounce(Duration::from_millis(40)),
            types: TableState::new().key("types"),
            duplicates: Grouped::new("duplicates"),
            match_by: MatchBy::NameAndSize,
            duplicate_progress: Arc::default(),
            cleanup: Grouped::new("cleanup"),
            comparison: None,
            changes: TableState::new().key("changes"),
            map: Map {
                drawn: Arc::default(),
                root: ROOT,
                visited: Vec::new(),
                undone: Vec::new(),
                hovered: None,
                pointer: None,
                outline: Live::new([0.0; 4]),
                size: (0.0, 0.0, 1.0),
                dark: true,
                worker: Latest::default(),
                requested: None,
            },
        }
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.volume_reader.set_waker(waker.clone());
        self.map.worker.set_waker(waker.clone());
        self.searcher.set_waker(waker.clone());
        self.duplicates.worker.set_waker(waker.clone());
        self.cleanup.worker.set_waker(waker.clone());
        self.finder.set_waker(waker.clone());
        self.waker = Some(waker);
    }

    pub fn read_volumes(&mut self) {
        self.volume_reader.request((), |()| volumes());
    }

    /// Whether a worker still owes the window something.
    pub fn is_working(&self) -> bool {
        self.job.is_some()
            || self.volume_reader.is_busy()
            || self.map.worker.is_busy()
            || self.searcher.is_busy()
            || self.duplicates.worker.is_busy()
            || self.cleanup.worker.is_busy()
            || self.finder.is_working()
    }

    pub fn tree(&self) -> Option<&Tree> {
        self.report.as_ref().map(|r| &r.tree)
    }

    // Settings

    pub fn set_theme(&mut self, theme: Theme) {
        self.settings.theme = theme;
        self.save_settings_soon();
    }

    pub fn set_fast_scan(&mut self, fast_scan: FastScan) {
        self.settings.fast_scan = fast_scan;
        self.save_settings_soon();
    }

    /// Starts over with an empty window, which keeps only the live index and the settings.
    #[cfg(windows)]
    pub fn forget_scan(&mut self) {
        let fresh = State::with_settings(self.settings.clone(), self.settings_file.clone());
        let waker = self.waker.clone();
        let old = std::mem::replace(self, fresh);
        self.finder = old.finder;
        if let Some(waker) = waker {
            self.set_waker(waker);
        }
        self.read_volumes();
    }

    pub fn save_settings_soon(&self) {
        let save = self.settings_saver();
        std::thread::spawn(save);
    }

    /// Settings that cannot be written are not worth a message: the window works the same without them.
    pub fn settings_saver(&self) -> impl FnOnce() + Send + 'static {
        let (settings, file) = (self.settings.clone(), self.settings_file.clone());
        move || {
            let _ = file.map(|file| settings.save(&file));
        }
    }

    /// Takes in what the workers finished. Returns whether anything visible changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = self.poll_scan();
        if let Some(volumes) = self.volume_reader.take() {
            self.volumes = volumes;
            self.redraw_map();
            changed = true;
        }
        while let Ok((scan, outcome)) = self.outcomes.1.try_recv() {
            changed = true;
            match outcome {
                Outcome::Removed(removed) if scan != self.scan => self.error = removed.error,
                Outcome::Compared(_) if scan != self.scan => {}
                Outcome::Removed(removed) => self.land_removal(*removed),
                Outcome::Opened(Ok(())) => {}
                Outcome::Elevated(_, Ok(())) => self.replaced = true,
                Outcome::Elevated(Some(root), Err(ElevationError::Declined)) => self.choose_scan(root, true),
                Outcome::Elevated(_, Err(error)) => self.error = Some(error.to_string()),
                Outcome::Saved(path, Ok(())) => self.notice = Some(format!("Saved {}", path.display())),
                Outcome::Saved(path, Err(error)) => self.error = Some(format!("Could not write {}: {error}", path.display())),
                Outcome::Compared(Ok(comparison)) => {
                    self.notice = None;
                    self.comparison = Some(comparison);
                    self.changes.reset_selection();
                    self.selections[Tab::Changes as usize].clear();
                    self.open_tab(Tab::Changes);
                    self.focus_list();
                }
                Outcome::Compared(Err(error)) => {
                    self.notice = None;
                    self.error = Some(error.to_string());
                }
                Outcome::Opened(Err(error)) => self.error = Some(error.to_string()),
            }
        }
        if let Some(map) = self.map.worker.take() {
            self.map.drawn = Arc::new(map);
            self.map.hovered = None;
            self.point_at(self.map.pointer);
            changed = true;
        }
        if let Some(matches) = self.searcher.take() {
            self.matches = Some(matches);
            self.list_files();
            self.has_new_matches = true;
            self.redraw_map();
            changed = true;
        }
        changed |= self.poll_finder();
        changed |= self.duplicates.land();
        changed |= self.cleanup.land();
        changed
    }
}

/// The keys of the buttons that start the fast and the normal scan.
pub const FAST_BUTTON: &str = "scan-fast";
pub const NORMAL_BUTTON: &str = "scan-normal";

/// The key of the box that remembers which of them was pressed.
pub const REMEMBER_BOX: &str = "remember";

/// The key of the button that deletes.
pub const CONFIRM_BUTTON: &str = "confirm-remove";

pub const BIN: &str = if cfg!(windows) { "Recycle Bin" } else { "Trash" };

/// Everything a suggestion is about, including what only its own program should remove.
fn suggested(suggestion: &Suggestion) -> Vec<NodeId> {
    [suggestion.ids.as_slice(), &suggestion.keep].concat()
}
