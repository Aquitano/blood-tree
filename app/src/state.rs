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
use rune::{Latest, Live, LiveText, TextEdit, Tx, Waker};
use rune_kit::{SortDir, TableState};

use crate::format::{bytes, counted, percent};
use crate::treemap::{ColorBy, Highlight, MapRequest, Treemap};

const SEARCH_LIMIT: usize = 5000;
const DUPLICATE_MIN_SIZE: u64 = 1 << 20;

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
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    Name,
    Allocated,
    Files,
    Modified,
}

impl SortBy {
    pub fn column(self) -> &'static str {
        match self {
            SortBy::Name => "name",
            SortBy::Allocated => "allocated",
            SortBy::Files => "files",
            SortBy::Modified => "modified",
        }
    }

    fn from_column(column: &str) -> SortBy {
        [SortBy::Name, SortBy::Files, SortBy::Modified]
            .into_iter()
            .find(|by| by.column() == column)
            .unwrap_or(SortBy::Allocated)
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

impl Row {
    fn item(id: NodeId, depth: u32) -> Row {
        Row { key: id.to_string(), depth, content: RowContent::Item(id) }
    }

    fn group(index: usize) -> Row {
        Row { key: format!("g{index}"), depth: 0, content: RowContent::Group(index) }
    }
}

/// A list of expandable groups, filled by a worker.
pub struct Grouped<T: Send + 'static> {
    pub groups: Option<Vec<T>>,
    pub rows: Vec<Row>,
    pub expanded: HashSet<usize>,
    pub table: TableState,
    worker: Latest<Vec<T>>,
}

impl<T: Send + 'static> Grouped<T> {
    fn new(key: &str) -> Grouped<T> {
        Grouped {
            groups: None,
            rows: Vec::new(),
            expanded: HashSet::new(),
            table: TableState::new().key(key),
            worker: Latest::default(),
        }
    }

    fn reset(&mut self) {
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

    fn toggle(&mut self, index: usize, items: &[NodeId]) {
        let at = self.rows.iter().position(|r| r.content == RowContent::Group(index));
        let Some(at) = at else { return };
        if self.expanded.remove(&index) {
            self.rows.drain(at + 1..at + 1 + items.len());
        } else {
            self.expanded.insert(index);
            self.rows.splice(at + 1..at + 1, items.iter().map(|&id| Row::item(id, 1)));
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
    pub color_by: ColorBy,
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
    Trashed(NodeId, Result<(), ActionError>),
    Saved(PathBuf, io::Result<()>),
    Compared(Result<Comparison, OpenError>),
    /// The answer to the system's question whether to run as administrator.
    Elevated(Result<(), ElevationError>),
}

/// An outcome and the scan it belongs to.
type ScanOutcome = (u64, Outcome);

pub struct State {
    waker: Option<Waker>,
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
    /// Width of the lists as a fraction of the window.
    pub split: f32,
    pub width: f32,
    pub selected: Option<NodeId>,
    /// Describes the item under the pointer, or the selected one, or the whole scan.
    pub pointed: LiveText,
    /// Items moved to the recycle bin since the scan.
    pub removed: HashSet<NodeId>,
    /// An item waiting for the user to confirm its removal.
    pub confirming: Option<NodeId>,

    sort: (SortBy, SortDir),
    pub expanded: HashSet<NodeId>,
    pub rows: Vec<Row>,
    pub folders: TableState,

    pub search: TextEdit,
    pub search_error: Option<String>,
    pub matches: Option<Matches>,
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
        let mut folders = TableState::new().key("folders");
        folders.set_sort(SortBy::Allocated.column(), SortDir::Descending);
        State {
            waker: None,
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
            split: 0.46,
            width: 0.0,
            selected: None,
            pointed: LiveText::new(""),
            removed: HashSet::new(),
            confirming: None,
            sort: (SortBy::Allocated, SortDir::Descending),
            expanded: HashSet::new(),
            rows: Vec::new(),
            folders,
            search: TextEdit::new(""),
            search_error: None,
            matches: None,
            match_keys: Vec::new(),
            files: TableState::new().key("files"),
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
                color_by: ColorBy::Type,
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
            || self.volume_reader.is_pending()
            || self.map.worker.is_pending()
            || self.searcher.is_pending()
            || self.duplicates.worker.is_pending()
            || self.cleanup.worker.is_pending()
    }

    pub fn tree(&self) -> Option<&Tree> {
        self.report.as_ref().map(|r| &r.tree)
    }

    // Scanning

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
        self.job = Some(Job { root, progress: Progress::default(), is_saved, messages, cancelled });
    }

    pub fn rescan(&mut self) {
        if let Some(root) = self.tree().map(|t| PathBuf::from(t.name(ROOT))) {
            self.start_scan(root);
        }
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
            changed = true;
        }
        while let Ok((scan, outcome)) = self.outcomes.1.try_recv() {
            changed = true;
            match outcome {
                Outcome::Trashed(_, Ok(())) | Outcome::Compared(_) if scan != self.scan => {}
                Outcome::Trashed(id, Ok(())) => {
                    self.removed.insert(id);
                }
                Outcome::Opened(Ok(())) | Outcome::Elevated(Err(ElevationError::Declined)) => {}
                Outcome::Elevated(Ok(())) => self.replaced = true,
                Outcome::Elevated(Err(error)) => self.error = Some(error.to_string()),
                Outcome::Saved(path, Ok(())) => self.notice = Some(format!("Saved {}", path.display())),
                Outcome::Saved(path, Err(error)) => self.error = Some(format!("Could not write {}: {error}", path.display())),
                Outcome::Compared(Ok(comparison)) => {
                    self.notice = None;
                    self.comparison = Some(comparison);
                    self.changes.reset_selection();
                    self.open_tab(Tab::Changes);
                }
                Outcome::Compared(Err(error)) => {
                    self.notice = None;
                    self.error = Some(error.to_string());
                }
                Outcome::Opened(Err(error)) | Outcome::Trashed(_, Err(error)) => self.error = Some(error.to_string()),
            }
        }
        if let Some(map) = self.map.worker.take() {
            self.map.drawn = Arc::new(map);
            self.map.hovered = None;
            self.point_at(self.map.pointer);
            changed = true;
        }
        if let Some(matches) = self.searcher.take() {
            self.match_keys = matches.ids.iter().map(NodeId::to_string).collect();
            self.matches = Some(matches);
            self.files.reset_selection();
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
                self.selected = None;
                self.removed.clear();
                self.confirming = None;
                self.folders.reset_selection();
                self.types.reset_selection();
                self.duplicates.reset();
                self.cleanup.reset();
                self.comparison = None;
                if self.tab == Tab::Changes {
                    self.tab = Tab::Folders;
                }
                self.map.root = ROOT;
                self.hover(None);
                self.map.requested = None;
                self.rebuild_rows();
                self.search_changed();
                self.open_tab(self.tab);
            }
            Err(error) => self.error = Some(error),
        }
    }

    // Lists

    pub fn open_tab(&mut self, tab: Tab) {
        self.tab = tab;
        match tab {
            Tab::Duplicates if self.duplicates.groups.is_none() => self.find_duplicates(),
            Tab::CleanUp if self.cleanup.groups.is_none() => {
                if let Some(report) = self.report.clone() {
                    self.cleanup.worker.request(report, |r| r.suggestions());
                }
            }
            _ => {}
        }
        self.redraw_map();
    }

    pub fn set_match_by(&mut self, by: MatchBy) {
        self.match_by = by;
        self.find_duplicates();
    }

    fn find_duplicates(&mut self) {
        let Some(report) = self.report.clone() else { return };
        self.duplicates.reset();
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
            self.rows.push(Row::item(id, depth));
            if self.expanded.contains(&id) {
                pending.extend(sorted_children(report, id, self.sort).into_iter().rev().map(|c| (c, depth + 1)));
            }
        }
    }

    pub fn set_expanded(&mut self, id: NodeId, open: bool) {
        if open { self.expanded.insert(id) } else { self.expanded.remove(&id) };
        self.rebuild_rows();
    }

    pub fn set_sort(&mut self, column: &str, dir: SortDir) {
        self.sort = (SortBy::from_column(column), dir);
        self.rebuild_rows();
    }

    pub fn toggle_group(&mut self, index: usize) {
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
    }

    pub fn search_changed(&mut self) {
        self.search_error = None;
        let Some(report) = self.report.clone() else { return };
        match Query::parse(&self.search.text, SystemTime::now()) {
            Ok(query) if query.is_empty() => {
                self.searcher.cancel();
                self.match_keys = report.largest.iter().map(NodeId::to_string).collect();
                self.matches = None;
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
    }

    // Selection

    pub fn select(&mut self, id: NodeId) {
        self.selected = Some(id);
        self.describe_pointed();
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
        let description = match self.map.hovered.or(self.selected) {
            Some(id) => {
                let share = percent(tree.counted(id) as f32 / tree.allocated(ROOT).max(1) as f32);
                let files = if tree.is_dir(id) { format!(", {}", files(id)) } else { String::new() };
                let (on_disk, content) = (bytes(tree.allocated(id)), bytes(tree.size(id)));
                let size = if on_disk == content { on_disk } else { format!("{on_disk} on disk for {content} of data") };
                format!("{}    {size}{files}, {share} of the scan", tree.path(id).display())
            }
            None => format!("{} in {}, scanned in {:.1} s", bytes(tree.allocated(ROOT)), files(ROOT), self.took.as_secs_f32()),
        };
        self.pointed.set(description);
    }

    /// Selects an item and opens the folders above it so its row is visible.
    pub fn reveal(&mut self, id: NodeId, tx: &mut Tx) {
        let Some(report) = &self.report else { return };
        let mut at = id;
        while let Some(parent) = report.tree.parent(at) {
            self.expanded.insert(parent);
            at = parent;
        }
        self.select(id);
        self.rebuild_rows();
        if self.tab != Tab::Folders {
            self.open_tab(Tab::Folders);
        }
        self.folders.reveal(id.to_string(), tx);
    }

    // Treemap

    pub fn zoom_to(&mut self, id: NodeId) {
        let Some(tree) = self.tree() else { return };
        let folder = if tree.is_dir(id) { Some(id) } else { tree.parent(id) };
        self.map.root = folder.unwrap_or(ROOT);
        self.redraw_map();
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
        self.map.color_by = color_by;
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
            color_by: self.map.color_by,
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
            Tab::Changes => {
                let report = self.report.as_ref()?;
                let change = self.comparison.as_ref()?.changes.get(self.changes.cursor()?.parse::<usize>().ok()?)?;
                sorted(&[report.tree.find_path(&change.path)?])
            }
            Tab::Files => sorted(&self.matches.as_ref()?.ids),
            Tab::Types => self.types.cursor().map(|key| Highlight::Extension(key[1..].to_owned())),
            Tab::Duplicates => sorted(&self.duplicates.groups.as_ref()?.get(group(&self.duplicates.table)?)?.ids),
            Tab::CleanUp => sorted(&suggested(self.cleanup.groups.as_ref()?.get(group(&self.cleanup.table)?)?)),
        }
    }

    // Actions on items

    pub fn act(&self, id: NodeId, action: fn(&Path) -> Result<(), ActionError>) {
        self.in_background(id, move |path| Outcome::Opened(action(&path)));
    }

    pub fn show_properties(&mut self, id: NodeId) {
        let Some(path) = self.tree().map(|t| t.path(id)) else { return };
        if let Err(error) = actions::properties(&path) {
            self.error = Some(error.to_string());
        }
    }

    /// Runs a call into the system that may take long, such as one to a sleeping disk.
    fn in_background(&self, id: NodeId, run: impl FnOnce(PathBuf) -> Outcome + Send + 'static) {
        if let Some(path) = self.tree().map(|t| t.path(id)) {
            self.spawn(move || run(path));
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
            Outcome::Compared(saved::open(&file).map(|before| Comparison {
                since: before.saved.to_zoned(TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string(),
                before: before.tree.allocated(ROOT),
                changes: snapshot::compare(&before.tree, &report.tree),
            }))
        });
    }

    /// Whether running as administrator would let a scan of a whole NTFS drive go faster.
    pub fn can_elevate(&self) -> bool {
        cfg!(windows) && !self.elevated
    }

    /// Asks the system to start blood-tree again as administrator, on the drive that is open.
    pub fn elevate(&self) {
        let root = self.tree().map(|t| OsString::from(t.name(ROOT)));
        self.spawn(move || Outcome::Elevated(elevation::relaunch_elevated(root.as_slice())));
    }

    /// Whether the window may offer to delete an item.
    pub fn can_remove(&self, id: NodeId) -> bool {
        let is_kept = || self.cleanup.groups.iter().flatten().any(|suggestion| suggestion.keep.contains(&id));
        id != ROOT && !self.is_saved && !self.is_removed(id) && !is_kept()
    }

    /// Opens the question whether to delete an item.
    pub fn ask_to_remove(&mut self, id: NodeId) {
        if self.can_remove(id) {
            self.confirming = Some(id);
        }
    }

    pub fn confirm_removal(&mut self) {
        let Some(id) = self.confirming.take().filter(|&id| self.can_remove(id)) else { return };
        self.in_background(id, move |path| Outcome::Trashed(id, actions::trash(&[path])));
    }

    pub fn is_removed(&self, id: NodeId) -> bool {
        let Some(tree) = self.tree() else { return false };
        !self.removed.is_empty()
            && std::iter::successors(Some(id), |&at| tree.parent(at)).any(|at| self.removed.contains(&at))
    }
}

/// Everything a suggestion is about, including what only its own program should remove.
fn suggested(suggestion: &Suggestion) -> Vec<NodeId> {
    [suggestion.ids.as_slice(), &suggestion.keep].concat()
}

fn sorted_children(report: &Report, id: NodeId, (by, dir): (SortBy, SortDir)) -> Vec<NodeId> {
    let tree = &report.tree;
    let mut children = report.children_by_size(id).to_vec();
    match (by, dir) {
        (SortBy::Allocated, SortDir::Descending) => {}
        (SortBy::Allocated, SortDir::Ascending) => children.reverse(),
        (SortBy::Name, _) => children.sort_by(|&a, &b| dir.apply(rune_kit::natural_cmp(tree.name(a), tree.name(b)))),
        (SortBy::Files, _) => children.sort_by_key(|&c| tree.files(c)),
        (SortBy::Modified, _) => children.sort_by_key(|&c| tree.info(c).modified),
    }
    if dir == SortDir::Descending && matches!(by, SortBy::Files | SortBy::Modified) {
        children.reverse();
    }
    children
}
