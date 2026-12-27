//! What the user does with the selected items.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blood_tree_engine::actions::{self, ActionError};
use blood_tree_engine::duplicates::DuplicateGroup;
use blood_tree_engine::elevation;
use blood_tree_engine::report::Report;
use blood_tree_engine::saved;
use blood_tree_engine::scan::{NodeId, ROOT, Tree};
use blood_tree_engine::snapshot;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rune::Tx;

use super::{BIN, CONFIRM_BUTTON, Comparison, Confirm, Outcome, Removed, Row, State, Tab, item_key, suggested};
use crate::format::{bytes, counted};

/// More programs or windows at once would be a mistake rather than a wish.
const MOST_OPENED: usize = 10;

impl State {
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        if self.finder.is_open {
            return self.finder.selected_paths();
        }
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
            self.error = Some(format!("Only {MOST_OPENED} can be opened at once. {} are selected.", paths.len()));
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
        let paths = self.selected_paths();
        let [path] = paths.as_slice() else { return };
        // Its window belongs to the calling thread, so this one cannot go to a worker.
        if let Err(error) = actions::properties(path) {
            self.error = Some(error.to_string());
        }
    }

    /// Runs something slow whose failure the user should hear of.
    #[cfg(windows)]
    pub fn run_action(&self, run: impl FnOnce() -> Result<(), String> + Send + 'static) {
        self.spawn(move || Outcome::Opened(run().map_err(ActionError::Failed)));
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
        if self.finder.is_open {
            return self.ask_to_remove_found();
        }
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
pub fn total(tree: &Tree, ids: &[NodeId]) -> u64 {
    ids.iter().map(|&id| tree.counted(id)).sum()
}
