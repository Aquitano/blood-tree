//! What the lists beside the map show, and in which order.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use blood_tree_engine::duplicates::MatchBy;
use blood_tree_engine::query::Query;
use blood_tree_engine::report::Report;
use blood_tree_engine::scan::{NodeId, ROOT};
use rune::TextEdit;
use rune_kit::{SortDir, TableState};

use super::{Row, RowContent, State, Tab, item_key, suggested};
use crate::selection::Selection;
use crate::settings::{Sort, SortBy};

const SEARCH_LIMIT: usize = 5000;
const DUPLICATE_MIN_SIZE: u64 = 1 << 20;

impl State {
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

    pub(super) fn find_duplicates(&mut self) {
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

    pub(super) fn rebuild_rows(&mut self) {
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

    pub(super) fn list_files(&mut self) {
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
