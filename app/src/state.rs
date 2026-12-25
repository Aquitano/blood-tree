//! What the window knows and how it changes. Slow work runs on workers and lands in [`State::poll`].

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blood_tree_engine::actions::{self, ActionError};
use blood_tree_engine::cleanup::Suggestion;
use blood_tree_engine::duplicates::{DuplicateGroup, MatchBy};
use blood_tree_engine::elevation::{self, ElevationError};
use blood_tree_engine::query::{Matches, Query};
use blood_tree_engine::report::Report;
use blood_tree_engine::saved::{self, OpenError};
use blood_tree_engine::scan::{NodeId, Progress, ROOT, Tree};
use blood_tree_engine::snapshot::{self, Change};
use blood_tree_engine::volumes::{Volume, volumes};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rune::{Latest, Live, LiveText, Mods, PopupMenuRequest, TextEdit, Tx, Waker};
use rune_kit::list_nav::{TypeAhead, type_select};
use rune_kit::{SortDir, TableState};

use crate::format::{bytes, counted, percent};
use crate::selection::Selection;
use crate::settings::{FastScan, Settings, Sort, SortBy, Theme};
use crate::treemap::{ColorBy, Highlight, MapRequest, Treemap};

const SEARCH_LIMIT: usize = 5000;
const DUPLICATE_MIN_SIZE: u64 = 1 << 20;
/// More programs or windows at once would be a mistake rather than a wish.
const MOST_OPENED: usize = 10;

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

    fn save_settings_soon(&self) {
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

    // Scanning

    /// Scans what the user picked. Where an administrator would get a much faster scan, the settings
    /// decide, or the user does.
    pub fn scan_picked(&mut self, root: PathBuf) {
        let is_faster = !self.elevated && self.volumes.iter().any(|v| v.is_faster_as_admin && v.root == root);
        match self.settings.fast_scan {
            FastScan::Ask if is_faster => self.choose_scan(root, false),
            FastScan::Always if is_faster => self.elevate(Some(root.clone()), Some(root)),
            _ => self.start_scan(root),
        }
    }

    /// Asks how to scan a drive.
    pub fn choose_scan(&mut self, root: PathBuf, is_declined: bool) {
        self.choosing = Some(Choice { root, is_declined, is_remembered: false });
        self.focus = Some(if is_declined { NORMAL_BUTTON } else { FAST_BUTTON });
    }

    pub fn toggle_remembered(&mut self) {
        if let Some(choice) = &mut self.choosing {
            choice.is_remembered = !choice.is_remembered;
        }
    }

    pub fn scan_fast(&mut self) {
        let Some(choice) = self.choosing.take() else { return };
        if choice.is_remembered {
            self.set_fast_scan(FastScan::Always);
        }
        self.elevate(Some(choice.root.clone()), Some(choice.root));
    }

    pub fn scan_normally(&mut self) {
        let Some(choice) = self.choosing.take() else { return };
        if choice.is_remembered {
            self.set_fast_scan(FastScan::Never);
        }
        self.start_scan(choice.root);
    }

    /// The drive this scan covers from its top. A scan from a file says nothing about a drive of today.
    pub fn volume(&self) -> Option<&Volume> {
        let root = self.tree().filter(|_| !self.is_saved)?.path(ROOT);
        self.volumes.iter().find(|v| v.root == root)
    }

    pub fn start_scan(&mut self, root: PathBuf) {
        let path = root.clone();
        self.start_job(root, false, move |on_progress| Report::scan(&path, on_progress).map_err(|e| e.to_string()));
    }

    /// Shows a scan that was saved to a file.
    pub fn open_saved(&mut self, file: PathBuf) {
        let path = file.clone();
        self.start_job(file, true, move |_| saved::open(&path).map(|s| Report::new(s.tree)).map_err(|e| e.to_string()));
    }

    fn start_job(&mut self, root: PathBuf, is_saved: bool, work: impl FnOnce(&mut dyn FnMut(Progress) -> bool) -> Result<Report, String> + Send + 'static) {
        let (sender, messages) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (stop, waker) = (cancelled.clone(), self.waker.clone());
        let started = Instant::now();
        std::thread::spawn(move || {
            let wake = || waker.iter().for_each(|w| w());
            let mut reported = Instant::now();
            let result = work(&mut |progress| {
                if reported.elapsed() >= Duration::from_millis(33) {
                    reported = Instant::now();
                    let _ = sender.send(Message::Progress(progress));
                    wake();
                }
                !stop.load(Ordering::Relaxed)
            });
            let _ = sender.send(Message::Done(Box::new(result), started.elapsed()));
            wake();
        });
        self.error = None;
        self.notice = None;
        self.returning = None;
        self.job = Some(Job { root, progress: Progress::default(), is_saved, messages, cancelled });
    }

    /// Scans the same folder again and then shows the same place.
    pub fn rescan(&mut self) {
        self.rescans_after_removal = !self.leaving.is_empty();
        if self.rescans_after_removal {
            return;
        }
        let Some(tree) = self.tree() else { return };
        let paths = |ids: &mut dyn Iterator<Item = NodeId>| ids.map(|id| tree.path(id)).collect();
        let place = Place {
            root: tree.path(ROOT),
            expanded: paths(&mut self.expanded.iter().copied()),
            zoomed: tree.path(self.map.root),
            selected: paths(&mut self.selections[Tab::Folders as usize].sorted().into_iter()),
        };
        self.start_scan(place.root.clone());
        self.returning = Some(place);
    }

    fn return_to(&mut self, place: &Place) {
        let Some(tree) = self.tree().filter(|tree| tree.path(ROOT) == place.root) else { return };
        let find = |paths: &[PathBuf]| paths.iter().filter_map(|path| tree.find_path(path)).collect::<Vec<_>>();
        let (expanded, selected) = (find(&place.expanded), find(&place.selected));
        let zoomed = place.zoomed.ancestors().find_map(|path| tree.find_path(path));
        self.expanded.extend(expanded);
        let selection = &mut self.selections[Tab::Folders as usize];
        if let Some(&first) = selected.first() {
            selection.move_to(first);
            self.folders.select(item_key(self.scan, first));
        }
        selection.set(selected);
        self.map.root = zoomed.unwrap_or(ROOT);
    }

    /// Back to what was shown before the scan.
    pub fn cancel_scan(&mut self) {
        self.job = None;
        self.focus_list();
    }

    /// Back to the list of drives.
    pub fn close(&mut self) {
        self.job = None;
        self.report = None;
        self.read_volumes();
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
        changed |= self.duplicates.land();
        changed |= self.cleanup.land();
        changed
    }

    fn poll_scan(&mut self) -> bool {
        let Some(job) = &mut self.job else { return false };
        let mut changed = false;
        let mut done = None;
        for message in job.messages.try_iter() {
            changed = true;
            match message {
                Message::Progress(p) => job.progress = p,
                Message::Done(result, took) => done = Some((result, took)),
            }
        }
        if let Some((result, took)) = done {
            if result.is_ok() {
                self.is_saved = job.is_saved;
                self.read_volumes();
            }
            self.job = None;
            self.finish(*result, took);
        }
        changed
    }

    pub fn finish(&mut self, result: Result<Report, String>, took: Duration) {
        match result {
            Ok(report) => {
                self.report = Some(Arc::new(report));
                // Item ids from the previous scan mean something else in this one.
                self.scan += 1;
                self.map.worker.cancel();
                self.map.drawn = Arc::default();
                self.searcher.cancel();
                self.matches = None;
                self.match_keys.clear();
                self.took = took;
                self.expanded = HashSet::from([ROOT]);
                self.selections = Default::default();
                self.leaving.clear();
                self.rescans_after_removal = false;
                self.confirming = None;
                self.folders.reset_selection();
                self.types.reset_selection();
                self.duplicates.reset(self.scan);
                self.cleanup.reset(self.scan);
                self.comparison = None;
                if self.tab == Tab::Changes {
                    self.tab = Tab::Folders;
                }
                self.map.root = ROOT;
                self.map.visited.clear();
                self.map.undone.clear();
                self.hover(None);
                self.map.requested = None;
                if let Some(place) = self.returning.take() {
                    self.return_to(&place);
                }
                self.rebuild_rows();
                self.search_changed();
                self.open_tab(self.tab);
                self.focus_list();
                // Not only for its tab: it also knows what must never be deleted.
                if let Some(report) = self.report.clone() {
                    self.cleanup.worker.request(report, |r| r.suggestions());
                }
            }
            Err(error) => self.error = Some(error),
        }
    }

    // Lists

    pub fn open_tab(&mut self, tab: Tab) {
        self.tab = tab;
        if tab == Tab::Duplicates && self.duplicates.groups.is_none() {
            self.find_duplicates();
        }
        self.describe_pointed();
        self.redraw_map();
    }

    pub fn set_match_by(&mut self, by: MatchBy) {
        self.match_by = by;
        self.find_duplicates();
    }

    fn find_duplicates(&mut self) {
        let Some(report) = self.report.clone() else { return };
        self.duplicates.reset(self.scan);
        self.selections[Tab::Duplicates as usize].clear();
        let progress = Arc::new((AtomicU64::new(0), AtomicU64::new(0)));
        self.duplicate_progress = progress.clone();
        let (by, waker) = (self.match_by, self.waker.clone());
        self.duplicates.worker.request(report, move |r| {
            r.duplicates(by, DUPLICATE_MIN_SIZE, |p| {
                progress.0.store(p.bytes_read, Ordering::Relaxed);
                progress.1.store(p.bytes_total, Ordering::Relaxed);
                waker.iter().for_each(|w| w());
                // Only this worker and the window hold the counter, so a new search drops ours.
                Arc::strong_count(&progress) > 1
            })
        });
    }

    fn rebuild_rows(&mut self) {
        let Some(report) = &self.report else { return };
        self.rows.clear();
        let mut pending = vec![(ROOT, 0)];
        while let Some((id, depth)) = pending.pop() {
            self.rows.push(Row::item(self.scan, id, depth));
            if self.expanded.contains(&id) {
                pending.extend(sorted(report, report.children_by_size(id), self.settings.folders_sort).into_iter().rev().map(|c| (c, depth + 1)));
            }
        }
    }

    pub fn set_expanded(&mut self, id: NodeId, open: bool) {
        if open { self.expanded.insert(id) } else { self.expanded.remove(&id) };
        self.rebuild_rows();
        // Nothing may stay selected out of sight.
        if !open && self.selects_inside(id) {
            self.select_row(&item_key(self.scan, id));
        }
    }

    /// Sets the width of the window and the part of it that the lists take.
    pub fn set_widths(&mut self, width: f32, divider: f32) {
        (self.width, self.settings.divider) = (width, divider);
        // A number cut in half says nothing, so a column goes when the list is narrower than this.
        let list = width * divider;
        let hide = |table: &mut TableState, column: &str, needs: f32| table.set_column_hidden(column, list < needs);
        hide(&mut self.folders, "modified", 518.0);
        hide(&mut self.folders, "files", 400.0);
        hide(&mut self.files, "modified", 470.0);
        hide(&mut self.types, "kind", 470.0);
        hide(&mut self.types, "files", 370.0);
        hide(&mut self.changes, "before", 505.0);
        hide(&mut self.changes, "after", 425.0);
    }

    /// Takes a click on a column header of the open list.
    pub fn set_sort(&mut self, column: &str, dir: SortDir) {
        let by = SortBy::from_column(column);
        let before = if self.tab == Tab::Files { self.settings.files_sort } else { self.settings.folders_sort };
        // The first click on a number asks for the largest or the newest.
        let starts_high = by != before.by && matches!(by, SortBy::Allocated | SortBy::Files | SortBy::Modified);
        let sort = Sort { by, descending: starts_high || dir == SortDir::Descending };
        self.table_mut().set_sort(by.column(), sort.dir());
        if self.tab == Tab::Files {
            self.settings.files_sort = sort;
            self.list_files();
        } else {
            self.settings.folders_sort = sort;
            self.rebuild_rows();
        }
    }

    fn selects_inside(&self, folder: NodeId) -> bool {
        let Some(tree) = self.tree() else { return false };
        let is_inside = |id| std::iter::successors(tree.parent(id), |&up| tree.parent(up)).any(|up| up == folder);
        self.selection().sorted().into_iter().any(is_inside)
    }

    pub fn toggle_group(&mut self, index: usize) {
        let holds_selected = |rows: &[Row], selection: &Selection| {
            let at = rows.iter().position(|r| r.content == RowContent::Group(index)).map_or(rows.len(), |at| at + 1);
            rows[at..].iter().map_while(|r| r.item_id()).any(|id| selection.contains(id))
        };
        let selection = &self.selections[self.tab as usize];
        let hides_selected = match self.tab {
            Tab::Duplicates => holds_selected(&self.duplicates.rows, selection),
            Tab::CleanUp => holds_selected(&self.cleanup.rows, selection),
            _ => false,
        };
        match self.tab {
            Tab::Duplicates => {
                let ids = self.duplicates.groups.as_ref().and_then(|g| g.get(index)).map(|g| g.ids.clone());
                self.duplicates.toggle(index, &ids.unwrap_or_default());
            }
            Tab::CleanUp => {
                let ids = self.cleanup.groups.as_ref().and_then(|g| g.get(index)).map(suggested);
                self.cleanup.toggle(index, &ids.unwrap_or_default());
            }
            _ => {}
        }
        if hides_selected {
            self.select_row(&format!("g{index}"));
        }
    }

    pub fn search_changed(&mut self) {
        self.search_error = None;
        let Some(report) = self.report.clone() else { return };
        match Query::parse(&self.search.text, SystemTime::now()) {
            Ok(query) if query.is_empty() => {
                self.searcher.cancel();
                self.matches = None;
                self.list_files();
                self.has_new_matches = true;
                self.redraw_map();
            }
            Ok(query) => self.searcher.request((report, query), |(r, q)| r.search(&q, SEARCH_LIMIT)),
            Err(error) => self.search_error = Some(error.message),
        }
    }

    /// Lists the files of one type.
    pub fn search_for(&mut self, query: String) {
        self.search = TextEdit::new(query);
        self.search_changed();
        self.open_tab(Tab::Files);
        self.focus_list();
    }

    fn list_files(&mut self) {
        let Some(report) = &self.report else { return };
        let largest_first = self.matches.as_ref().map_or(&report.largest, |matches| &matches.ids);
        self.files_listed = sorted(report, largest_first, self.settings.files_sort);
        self.match_keys = self.files_listed.iter().map(|&id| item_key(self.scan, id)).collect();
        let listed: HashSet<NodeId> = self.files_listed.iter().copied().collect();
        self.selections[Tab::Files as usize].renumber(|id| listed.contains(&id).then_some(id));
        if self.files.cursor().is_some_and(|key| !self.match_keys.iter().any(|k| k == key)) {
            self.files.reset_selection();
        }
        self.describe_pointed();
    }

    // Selection

    /// Gives the keyboard to the open list.
    pub fn focus_list(&mut self) {
        self.focus = Some(self.tab.table());
    }

    /// What is selected in the open list. The map, the status line and every action go by it.
    pub fn selection(&self) -> &Selection {
        &self.selections[self.tab as usize]
    }

    fn table(&self) -> &TableState {
        match self.tab {
            Tab::Folders => &self.folders,
            Tab::Files => &self.files,
            Tab::Types => &self.types,
            Tab::Duplicates => &self.duplicates.table,
            Tab::CleanUp => &self.cleanup.table,
            Tab::Changes => &self.changes,
        }
    }

    /// The key of the row the keyboard is on.
    pub fn cursor_key(&self) -> Option<&str> {
        self.table().cursor()
    }

    fn table_mut(&mut self) -> &mut TableState {
        match self.tab {
            Tab::Folders => &mut self.folders,
            Tab::Files => &mut self.files,
            Tab::Types => &mut self.types,
            Tab::Duplicates => &mut self.duplicates.table,
            Tab::CleanUp => &mut self.cleanup.table,
            Tab::Changes => &mut self.changes,
        }
    }

    fn row_count(&self) -> usize {
        match self.tab {
            Tab::Folders => self.rows.len(),
            Tab::Files => self.match_keys.len(),
            Tab::Types => self.report.as_ref().map_or(0, |r| r.types.len()),
            Tab::Duplicates => self.duplicates.rows.len(),
            Tab::CleanUp => self.cleanup.rows.len(),
            Tab::Changes => self.comparison.as_ref().map_or(0, |c| c.ids.len()),
        }
    }

    /// The key and the name of a row in the open list.
    fn row<'a>(&'a self, i: usize) -> Option<(String, &'a str)> {
        let report = self.report.as_ref()?;
        let nested = |row: &Row, title: &dyn Fn(usize) -> Option<&'a str>| {
            let name = match row.content {
                RowContent::Item(id) => report.tree.name(id),
                RowContent::Group(g) => title(g)?,
            };
            Some((row.key.clone(), name))
        };
        match self.tab {
            Tab::Folders => nested(self.rows.get(i)?, &|_| None),
            Tab::Files => self.files_listed.get(i).map(|&id| (item_key(self.scan, id), report.tree.name(id))),
            Tab::Types => report.types.get(i).map(|t| (format!(".{}", t.extension), t.extension.as_str())),
            Tab::Duplicates => nested(self.duplicates.rows.get(i)?, &|g| Some(report.tree.name(*self.duplicates.groups.as_ref()?.get(g)?.ids.first()?))),
            Tab::CleanUp => nested(self.cleanup.rows.get(i)?, &|g| Some(self.cleanup.groups.as_ref()?.get(g)?.title.as_str())),
            Tab::Changes => {
                let change = self.comparison.as_ref()?.changes.get(i)?;
                Some((i.to_string(), change.path.file_name().and_then(|n| n.to_str()).unwrap_or_default()))
            }
        }
    }

    /// The items of the open list from top to bottom.
    fn listed(&self) -> Vec<NodeId> {
        let items = |rows: &[Row]| rows.iter().filter_map(Row::item_id).collect();
        match self.tab {
            Tab::Folders => items(&self.rows),
            Tab::Files => self.files_listed.to_vec(),
            Tab::Types => Vec::new(),
            Tab::Duplicates => items(&self.duplicates.rows),
            Tab::CleanUp => items(&self.cleanup.rows),
            Tab::Changes => self.comparison.iter().flat_map(|c| &c.ids).filter_map(|&id| id).collect(),
        }
    }

    /// The item behind a row's key in the open list.
    fn item_of(&self, key: &str) -> Option<NodeId> {
        match self.tab {
            Tab::Types => None,
            Tab::Changes => *self.comparison.as_ref()?.ids.get(key.parse::<usize>().ok()?)?,
            _ => item_of_key(key),
        }
    }

    /// Takes a click or an arrow key that landed on a row.
    pub fn press_row(&mut self, key: &str, mods: Mods) {
        let listed = if mods.shift { self.listed() } else { Vec::new() };
        let item = self.item_of(key);
        let suggestion = key.strip_prefix('g').and_then(|g| self.cleanup.groups.as_ref()?.get(g.parse::<usize>().ok()?));
        // A suggestion stands for what it suggests. Copies are only picked one by one, or all of them could go.
        let group = suggestion.filter(|_| self.tab == Tab::CleanUp).map(suggested);
        self.error = None;
        self.focus_list();
        let selection = &mut self.selections[self.tab as usize];
        match item {
            Some(id) => selection.pick(id, mods, &listed),
            None => {
                selection.clear();
                selection.set(group.unwrap_or_default());
            }
        }
        self.describe_pointed();
        self.redraw_map();
    }

    /// Selects one row, whoever asked for it.
    fn select_row(&mut self, key: &str) {
        self.table_mut().select(key);
        self.press_row(key, Mods::NONE);
    }

    /// Prepares a right click on a row: it keeps a selection that holds the row, else selects the row.
    pub fn aim_at_row(&mut self, key: &str) {
        self.focus_list();
        if !self.item_of(key).is_some_and(|id| self.selection().contains(id)) {
            self.select_row(key);
        }
    }

    pub fn select_all(&mut self) {
        let Some(report) = &self.report else { return };
        let ids = match self.tab {
            // All rows would include the folder that was scanned, so this takes one folder's contents.
            Tab::Folders => {
                let folder = self.selection().current().and_then(|id| report.tree.parent(id)).unwrap_or(ROOT);
                report.children_by_size(folder).to_vec()
            }
            Tab::Files => self.files_listed.to_vec(),
            // These hold every copy of a file, or things to look at first.
            Tab::Types | Tab::Duplicates | Tab::CleanUp | Tab::Changes => return,
        };
        self.selections[self.tab as usize].set(ids);
        self.describe_pointed();
    }

    pub fn select_current_only(&mut self) {
        let selection = &mut self.selections[self.tab as usize];
        if let Some(id) = selection.current().filter(|_| selection.len() > 1) {
            selection.pick(id, Mods::NONE, &[]);
            self.redraw_map();
        }
    }

    pub fn clear_selection(&mut self) {
        self.selections[self.tab as usize].clear();
        self.table_mut().reset_selection();
        self.describe_pointed();
        self.redraw_map();
    }

    /// Moves to the next row whose name starts with what was typed.
    pub fn jump_to(&mut self, text: &str, tx: &mut Tx) {
        let prefix = self.typed.step(text, tx.clock());
        let count = self.row_count();
        let at = self.table().cursor().and_then(|key| (0..count).find(|&i| self.row(i).is_some_and(|(k, _)| k == key)));
        let found = type_select(&prefix, at, count, |i| self.row(i).map_or("", |(_, name)| name));
        if let Some((key, _)) = found.and_then(|i| self.row(i)) {
            self.table_mut().reveal(key.clone(), tx);
            self.press_row(&key, Mods::NONE);
        }
    }

    pub fn move_to_first_row(&mut self, tx: &mut Tx) {
        if let Some((key, _)) = self.row(0) {
            self.table_mut().reveal(key.clone(), tx);
            self.press_row(&key, Mods::NONE);
        }
    }

    /// Bytes on disk of everything selected, counting nothing twice.
    pub fn selected_bytes(&self) -> u64 {
        self.tree().map_or(0, |tree| total(tree, &self.selection().topmost(tree)))
    }

    /// Outlines what is under the pointer in the map without rebuilding the view.
    pub fn point_at(&mut self, pointer: Option<(f32, f32)>) {
        self.map.pointer = pointer;
        self.hover(pointer.and_then(|(x, y)| self.map.drawn.at(x, y)));
    }

    fn hover(&mut self, id: Option<NodeId>) {
        if id == self.map.hovered && id.is_some() {
            return;
        }
        self.map.hovered = id;
        let tile = id.and_then(|id| self.map.drawn.tile(id));
        self.map.outline.snap(tile.map_or([0.0; 4], |t| [t.x, t.y, t.w, t.h]));
        self.describe_pointed();
    }

    fn describe_pointed(&self) {
        let Some(tree) = self.tree() else { return };
        let files = |id| counted(u64::from(tree.files(id)), "file");
        let description = match self.map.hovered.or(self.selection().current()) {
            Some(id) => {
                let share = percent(tree.counted(id) as f32 / tree.allocated(ROOT).max(1) as f32);
                let files = if tree.is_dir(id) { format!(", {}", files(id)) } else { String::new() };
                let (on_disk, content) = (bytes(tree.allocated(id)), bytes(tree.size(id)));
                let size = if on_disk == content { on_disk } else { format!("{on_disk} on disk for {content} of data") };
                format!("{}    {size}{files}, {share} of the scan", tree.path(id).display())
            }
            None => {
                let source = if self.is_saved { "from a saved scan".to_owned() } else { format!("scanned in {:.1} s", self.took.as_secs_f32().max(0.1)) };
                format!("{} in {}, {source}", bytes(tree.allocated(ROOT)), files(ROOT))
            }
        };
        self.pointed.set(description);
    }

    /// Selects an item in the folder list, with the folders above it open.
    pub fn reveal(&mut self, id: NodeId, tx: &mut Tx) {
        self.reveal_with(id, Mods::NONE, tx);
    }

    fn reveal_with(&mut self, id: NodeId, mods: Mods, tx: &mut Tx) {
        let Some(report) = &self.report else { return };
        let mut at = id;
        while let Some(parent) = report.tree.parent(at) {
            self.expanded.insert(parent);
            at = parent;
        }
        self.rebuild_rows();
        if self.tab != Tab::Folders {
            self.open_tab(Tab::Folders);
        }
        let key = item_key(self.scan, id);
        self.folders.reveal(key.clone(), tx);
        self.press_row(&key, mods);
    }

    /// Takes a click in the map. It selects in the open list if the item is there, else in the folder list.
    pub fn press_tile(&mut self, id: NodeId, mods: Mods, tx: &mut Tx) {
        // Tiles have no order, so Shift adds one like Ctrl does.
        let mods = if mods.shift || mods.cmd { Mods { cmd: true, ..Mods::NONE } } else { Mods::NONE };
        if matches!(self.tab, Tab::Folders | Tab::Types | Tab::Changes) || !self.listed().contains(&id) {
            self.reveal_with(id, mods, tx);
        } else {
            let key = item_key(self.scan, id);
            self.table_mut().reveal(key.clone(), tx);
            self.press_row(&key, mods);
        }
    }

    // Treemap

    pub fn zoom_to(&mut self, id: NodeId) {
        let Some(tree) = self.tree() else { return };
        let folder = if tree.is_dir(id) { Some(id) } else { tree.parent(id) };
        let folder = folder.unwrap_or(ROOT);
        if folder != self.map.root {
            self.map.visited.push(self.map.root);
            self.map.undone.clear();
            self.map.root = folder;
            self.redraw_map();
        }
    }

    /// Shows the folder that was in the map before.
    pub fn zoom_back(&mut self) {
        if let Some(folder) = self.map.visited.pop() {
            self.map.undone.push(std::mem::replace(&mut self.map.root, folder));
            self.redraw_map();
        }
    }

    pub fn zoom_forward(&mut self) {
        if let Some(folder) = self.map.undone.pop() {
            self.map.visited.push(std::mem::replace(&mut self.map.root, folder));
            self.redraw_map();
        }
    }

    pub fn zoom_to_selected(&mut self) {
        if let Some(id) = self.selection().only() {
            self.zoom_to(id);
        }
    }

    pub fn zoom_out(&mut self) {
        if let Some(parent) = self.tree().and_then(|t| t.parent(self.map.root)) {
            self.zoom_to(parent);
        }
    }

    pub fn resize_map(&mut self, w: f32, h: f32, scale: f32) {
        self.map.size = (w, h, scale);
        self.redraw_map();
    }

    pub fn set_dark(&mut self, dark: bool) {
        self.map.dark = dark;
        self.redraw_map();
    }

    pub fn set_color_by(&mut self, color_by: ColorBy) {
        self.settings.color_by = color_by;
        self.redraw_map();
    }

    pub fn toggle_free_space(&mut self) {
        self.settings.free_space = !self.settings.free_space;
        self.redraw_map();
    }

    /// Asks a worker for a new map if anything it shows changed.
    pub fn redraw_map(&mut self) {
        let Some(report) = &self.report else { return };
        let (width, height, scale) = self.map.size;
        if width < 1.0 || height < 1.0 {
            return;
        }
        let request = MapRequest {
            root: self.map.root,
            width,
            height,
            scale,
            dark: self.map.dark,
            color_by: self.settings.color_by,
            free: self.volume().filter(|_| self.settings.free_space && self.map.root == ROOT).map_or(0, |v| v.free),
            highlight: self.highlight(),
            now: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_secs() / 3600 * 3600) as u32),
        };
        if self.map.requested.as_ref() == Some(&request) {
            return;
        }
        self.map.requested = Some(request.clone());
        self.map.worker.request((report.clone(), request), |(report, request)| Treemap::new(&report, &request));
    }

    /// What the open list points at in the map.
    fn highlight(&self) -> Option<Highlight> {
        let sorted = |ids: &[NodeId]| {
            let mut ids = ids.to_vec();
            ids.sort_unstable();
            Some(Highlight::Items(Arc::new(ids)))
        };
        let group = |table: &TableState| table.cursor()?.strip_prefix('g')?.parse::<usize>().ok();
        match self.tab {
            Tab::Folders => None,
            Tab::Changes => sorted(&[self.selection().current()?]),
            Tab::Files => sorted(&self.matches.as_ref()?.ids),
            Tab::Types => self.types.cursor().map(|key| Highlight::Extension(key[1..].to_owned())),
            Tab::Duplicates => sorted(&self.duplicates.groups.as_ref()?.get(group(&self.duplicates.table)?)?.ids),
            Tab::CleanUp => sorted(&suggested(self.cleanup.groups.as_ref()?.get(group(&self.cleanup.table)?)?)),
        }
    }

    // Actions on items

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.tree().map(|tree| self.selection().sorted().into_iter().map(|id| tree.path(id)).collect()).unwrap_or_default()
    }

    /// Opens files in their programs and folders in the file manager.
    pub fn open_selected(&mut self) {
        self.act(self.selected_paths(), actions::open);
    }

    /// Shows the selected items in the file manager, with one window for each folder that holds some.
    pub fn reveal_selected(&mut self) {
        let mut paths = self.selected_paths();
        let mut folders = HashSet::new();
        paths.retain(|path| folders.insert(path.parent().map(Path::to_owned)));
        self.act(paths, actions::reveal);
    }

    pub fn open_terminal(&mut self) {
        self.act(self.selected_paths(), actions::terminal_here);
    }

    fn act(&mut self, paths: Vec<PathBuf>, action: fn(&Path) -> Result<(), ActionError>) {
        if paths.len() > MOST_OPENED {
            self.error = Some(format!("Only {MOST_OPENED} can be opened at once. {} are selected.", self.selection().len()));
            return;
        }
        for path in paths {
            // The system may take long, for example to wake a disk.
            self.spawn(move || Outcome::Opened(action(&path)));
        }
    }

    pub fn copy_paths(&self, tx: &mut Tx) {
        let lines: Vec<String> = self.selected_paths().iter().map(|path| path.display().to_string()).collect();
        if !lines.is_empty() {
            tx.copy(lines.join(if cfg!(windows) { "\r\n" } else { "\n" }));
        }
    }

    pub fn show_properties(&mut self) {
        let Some(path) = self.selection().only().and_then(|id| Some(self.tree()?.path(id))) else { return };
        // Its window belongs to the calling thread, so this one cannot go to a worker.
        if let Err(error) = actions::properties(&path) {
            self.error = Some(error.to_string());
        }
    }

    fn spawn(&self, run: impl FnOnce() -> Outcome + Send + 'static) {
        let (sender, waker, scan) = (self.outcomes.0.clone(), self.waker.clone(), self.scan);
        std::thread::spawn(move || {
            let _ = sender.send((scan, run()));
            waker.iter().for_each(|w| w());
        });
    }

    pub fn save_snapshot(&mut self, path: PathBuf) {
        self.save(path, |report, out| snapshot::save(&report.tree, Timestamp::now(), out));
    }

    pub fn export_csv(&mut self, path: PathBuf) {
        self.save(path, |report, out| report.write_csv(out));
    }

    fn save(&mut self, path: PathBuf, write: fn(&Report, &mut BufWriter<File>) -> io::Result<()>) {
        let Some(report) = self.report.clone() else { return };
        self.notice = Some("Saving...".to_owned());
        self.spawn(move || {
            let written = saved::write(&path, |out| write(&report, out));
            Outcome::Saved(path, written)
        });
    }

    /// Lists what changed since an earlier scan in `file`.
    pub fn compare_with(&mut self, file: PathBuf) {
        let Some(report) = self.report.clone() else { return };
        self.notice = Some("Comparing...".to_owned());
        self.spawn(move || {
            Outcome::Compared(saved::open(&file).map(|before| {
                let changes = snapshot::compare(&before.tree, &report.tree);
                Comparison {
                    since: before.saved.to_zoned(TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string(),
                    before: before.tree.allocated(ROOT),
                    ids: changes.iter().map(|change| report.tree.find_path(&change.path)).collect(),
                    changes,
                }
            }))
        });
    }

    /// Whether running as administrator would let a scan of a whole NTFS drive go faster.
    pub fn can_elevate(&self) -> bool {
        cfg!(windows) && !self.elevated
    }

    /// Whether Windows lets the user drop a folder from Explorer, which has fewer rights than an elevated window.
    pub fn takes_drops(&self) -> bool {
        !(cfg!(windows) && self.elevated)
    }

    /// Asks the system to start blood-tree again as administrator, which then scans `root`. When the user
    /// says no, the window offers the normal scan of `picked`.
    pub fn elevate(&self, root: Option<PathBuf>, picked: Option<PathBuf>) {
        let (root, save) = (root.map(OsString::from), self.settings_saver());
        self.spawn(move || {
            // The new window reads them when it opens.
            save();
            Outcome::Elevated(picked, elevation::relaunch_elevated(root.as_slice()))
        });
    }

    /// Why an item has to stay, or nothing when the window may offer to delete it.
    fn reason_to_stay(&self, id: NodeId) -> Option<&'static str> {
        let (Some(tree), Some(suggestions)) = (self.tree(), &self.cleanup.groups) else {
            return Some("Still checking what must not be deleted. Try again in a moment.");
        };
        let holds = |kept: &NodeId| std::iter::successors(Some(*kept), |&at| tree.parent(at)).any(|at| at == id);
        if id == ROOT {
            Some("The folder that was scanned cannot be deleted here.")
        } else if self.is_saved {
            Some("This scan was read from a file, so nothing can be deleted from here.")
        } else if !self.leaving.is_empty() {
            Some("Other items are still being deleted.")
        } else if tree.path(id).to_string_lossy().contains(char::REPLACEMENT_CHARACTER) {
            // The scan keeps names as text, so nothing on the disk has this path.
            Some("The name is not valid text, so this cannot be deleted here.")
        } else if suggestions.iter().flat_map(|s| &s.keep).any(holds) {
            Some("This holds the disk of Docker or a Linux system, which must not be deleted by hand.")
        } else {
            None
        }
    }

    /// Whether the window may offer to delete an item.
    pub fn can_remove(&self, id: NodeId) -> bool {
        self.reason_to_stay(id).is_none()
    }

    /// Opens the question whether to delete what is selected.
    pub fn ask_to_remove(&mut self) {
        let Some(tree) = self.tree() else { return };
        let (ids, staying): (Vec<NodeId>, Vec<NodeId>) = self.selection().topmost(tree).into_iter().partition(|&id| self.can_remove(id));
        if ids.is_empty() {
            self.error = staying.first().and_then(|&id| self.reason_to_stay(id)).map(str::to_owned);
        } else {
            self.confirming = Some(Confirm { ids, staying: staying.len() });
            self.focus = Some(CONFIRM_BUTTON);
        }
    }

    /// How many files with known duplicates would lose their last copy.
    pub fn lost_with(&self, ids: &[NodeId]) -> usize {
        let Some(tree) = self.tree() else { return 0 };
        let going: HashSet<NodeId> = ids.iter().copied().collect();
        let goes = |id: &NodeId| std::iter::successors(Some(*id), |&at| tree.parent(at)).any(|at| going.contains(&at));
        self.duplicates.groups.iter().flatten().filter(|group| group.ids.iter().all(goes)).count()
    }

    pub fn cancel_removal(&mut self) {
        self.confirming = None;
        self.focus_list();
    }

    pub fn confirm_removal(&mut self) {
        self.focus_list();
        let Some(Confirm { mut ids, .. }) = self.confirming.take() else { return };
        ids.retain(|&id| self.can_remove(id));
        let Some(report) = self.report.clone().filter(|_| !ids.is_empty()) else { return };
        self.leaving = ids.clone();
        self.notice = Some(format!("Moving {} to the {BIN}...", counted(ids.len() as u64, "item")));
        self.spawn(move || Outcome::Removed(Box::new(remove(&report, ids))));
    }

    /// Whether an item is on its way to the recycle bin.
    pub fn is_leaving(&self, id: NodeId) -> bool {
        let Some(tree) = self.tree() else { return false };
        !self.leaving.is_empty() && std::iter::successors(Some(id), |&at| tree.parent(at)).any(|at| self.leaving.contains(&at))
    }

    pub fn land_removal(&mut self, removed: Removed) {
        self.leaving.clear();
        self.notice = None;
        self.error = removed.error;
        let Some(tree) = self.tree() else { return };
        if !removed.gone.is_empty() {
            let (count, bytes) = (counted(removed.gone.len() as u64, "item"), bytes(total(tree, &removed.gone)));
            self.notice = Some(format!("Moved {count} ({bytes}) to the {BIN}"));
        }
        if let Some((report, ids)) = removed.left {
            self.replace_report(report, &ids);
        }
        if self.rescans_after_removal {
            let error = self.error.take();
            self.rescan();
            self.error = error;
        }
    }

    /// Swaps in the same scan without some of its items. Everything that holds an id has to follow.
    fn replace_report(&mut self, report: Report, ids: &[Option<NodeId>]) {
        let listed = self.listed();
        let Some(old) = self.report.take() else { return };
        let now = |id: NodeId| ids[id as usize];
        let first_gone = listed.iter().position(|&id| now(id).is_none()).unwrap_or(listed.len());
        let (before, after) = listed.split_at(first_gone);
        let next = after.iter().find_map(|&id| now(id)).or_else(|| before.iter().rev().find_map(|&id| now(id)));

        self.scan += 1;
        self.expanded = self.expanded.iter().filter_map(|&id| now(id)).collect();
        self.selections.iter_mut().for_each(|selection| selection.renumber(now));
        if let Some(matches) = &mut self.matches {
            matches.ids = matches.ids.iter().filter_map(|&id| now(id)).collect();
        }
        if let Some(comparison) = &mut self.comparison {
            comparison.ids.iter_mut().for_each(|id| *id = id.and_then(now));
        }
        let left = |old: &[NodeId]| old.iter().filter_map(|&id| now(id)).collect::<Vec<_>>();
        self.duplicates.update(self.scan, |group| Some(left(&group.ids)).filter(|ids| ids.len() > 1).map(|ids| DuplicateGroup::new(&report.tree, ids)), |group| group.ids.clone());
        self.cleanup.update(
            self.scan,
            |mut suggestion| {
                (suggestion.ids, suggestion.keep) = (left(&suggestion.ids), left(&suggestion.keep));
                suggestion.bytes = suggested(&suggestion).iter().map(|&id| report.tree.counted(id)).sum();
                (suggestion.bytes > 0).then_some(suggestion)
            },
            suggested,
        );

        let map = &mut self.map;
        map.root = std::iter::successors(Some(map.root), |&at| old.tree.parent(at)).find_map(now).unwrap_or(ROOT);
        (map.visited, map.undone) = (left(&map.visited), left(&map.undone));
        map.worker.cancel();
        map.requested = None;
        map.hovered = None;
        map.drawn = Arc::new(map.drawn.renumbered(now));
        self.report = Some(Arc::new(report));

        self.rebuild_rows();
        self.list_files();
        self.search_changed();
        if self.duplicates.groups.is_none() && self.duplicates.worker.is_busy() {
            self.find_duplicates();
        }
        // A group that is gone or closed no longer shows its items, and nothing may stay selected out of sight.
        for (rows, tab) in [(&self.duplicates.rows, Tab::Duplicates), (&self.cleanup.rows, Tab::CleanUp)] {
            let shown: HashSet<NodeId> = rows.iter().filter_map(Row::item_id).collect();
            self.selections[tab as usize].renumber(|id| shown.contains(&id).then_some(id));
        }
        for (table, tab) in [
            (&mut self.folders, Tab::Folders),
            (&mut self.files, Tab::Files),
            (&mut self.duplicates.table, Tab::Duplicates),
            (&mut self.cleanup.table, Tab::CleanUp),
        ] {
            match self.selections[tab as usize].current() {
                Some(id) => table.select(item_key(self.scan, id)),
                None => table.reset_selection(),
            }
        }
        if let Some(next) = next.filter(|_| self.tab != Tab::Changes) {
            let key = item_key(self.scan, next);
            self.table_mut().select(key);
            self.selections[self.tab as usize].move_to(next);
        }
        self.point_at(self.map.pointer);
        self.redraw_map();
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

/// Moves items to the recycle bin. The answer goes by what is on the disk afterwards, because the system
/// may move some items and refuse others.
fn remove(report: &Report, ids: Vec<NodeId>) -> Removed {
    let paths: Vec<PathBuf> = ids.iter().map(|&id| report.tree.path(id)).collect();
    let _ = actions::trash(&paths);
    without_missing(report, ids)
}

/// The scan without those of the items that are no longer on the disk.
pub fn without_missing(report: &Report, ids: Vec<NodeId>) -> Removed {
    let count = ids.len();
    let is_gone = |&id: &NodeId| report.tree.path(id).symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    let (gone, stayed): (Vec<NodeId>, Vec<NodeId>) = ids.into_iter().partition(is_gone);
    let who = match stayed.as_slice() {
        [] => None,
        [one] => Some(report.tree.name(*one).to_owned()),
        several => Some(format!("{} of {}", several.len(), counted(count as u64, "item"))),
    };
    let error = who.map(|who| format!("{who} could not be moved to the {BIN}. A program may still use it, or it takes administrator rights."));
    if gone.is_empty() {
        return Removed { gone, left: None, error };
    }
    match report.tree.without(&gone) {
        Ok((tree, ids)) => Removed { gone, left: Some((Report::new(tree), ids)), error },
        Err(broken) => Removed { gone, left: None, error: Some(format!("Rescan to update the lists. {broken}")) },
    }
}

/// Bytes on disk of items that do not contain each other.
fn total(tree: &Tree, ids: &[NodeId]) -> u64 {
    ids.iter().map(|&id| tree.counted(id)).sum()
}

/// Everything a suggestion is about, including what only its own program should remove.
fn suggested(suggestion: &Suggestion) -> Vec<NodeId> {
    [suggestion.ids.as_slice(), &suggestion.keep].concat()
}

/// Puts items that come largest first in another order.
fn sorted(report: &Report, largest_first: &[NodeId], sort: Sort) -> Vec<NodeId> {
    let (tree, by, dir) = (&report.tree, sort.by, sort.dir());
    let mut ids = largest_first.to_vec();
    match by {
        SortBy::Name => ids.sort_by(|&a, &b| dir.apply(rune_kit::natural_cmp(tree.name(a), tree.name(b)))),
        SortBy::Folder => {
            ids.sort_by_cached_key(|&id| tree.parent(id).map(|folder| tree.path(folder)));
            if dir == SortDir::Descending {
                ids.reverse();
            }
        }
        SortBy::Allocated if dir == SortDir::Descending => {}
        SortBy::Allocated => ids.reverse(),
        SortBy::Files => ids.sort_by_key(|&id| tree.files(id)),
        SortBy::Modified => ids.sort_by_key(|&id| tree.info(id).modified),
    }
    if dir == SortDir::Descending && matches!(by, SortBy::Files | SortBy::Modified) {
        ids.reverse();
    }
    ids
}
