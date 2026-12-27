//! Starting, following and ending a scan.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use blood_tree_engine::report::Report;
use blood_tree_engine::saved;
use blood_tree_engine::scan::{NodeId, Progress, ROOT};
use blood_tree_engine::volumes::Volume;

use super::{Choice, FAST_BUTTON, Job, Message, NORMAL_BUTTON, Place, State, Tab, item_key};
use crate::settings::FastScan;

impl State {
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

    pub(super) fn poll_scan(&mut self) -> bool {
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
            if let Ok(report) = &*result {
                self.is_saved = job.is_saved;
                self.read_volumes();
                // What a saved scan lists may be gone.
                if !self.is_saved && let Some(&file) = report.largest.first() {
                    self.warm_up_menu(report.tree.path(file));
                }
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
}
