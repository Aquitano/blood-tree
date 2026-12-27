//! The folder that the map shows, and how.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use blood_tree_engine::scan::{NodeId, ROOT};
use rune_kit::TableState;

use super::{State, Tab, suggested};
use crate::treemap::{ColorBy, Highlight, MapRequest, Treemap};

impl State {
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
}
