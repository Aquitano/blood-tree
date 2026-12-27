//! What is selected, by whom, and where the keyboard is.

use blood_tree_engine::scan::{NodeId, ROOT};
use rune::{Mods, Tx};
use rune_kit::list_nav::type_select;
use rune_kit::TableState;

use super::items::total;
use super::{Row, RowContent, State, Tab, item_key, item_of_key, suggested};
use crate::format::{bytes, counted, percent};
use crate::selection::Selection;

impl State {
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

    pub(super) fn table_mut(&mut self) -> &mut TableState {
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
    pub(super) fn listed(&self) -> Vec<NodeId> {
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
    pub(super) fn select_row(&mut self, key: &str) {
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

    pub(super) fn hover(&mut self, id: Option<NodeId>) {
        if id == self.map.hovered && id.is_some() {
            return;
        }
        self.map.hovered = id;
        let tile = id.and_then(|id| self.map.drawn.tile(id));
        self.map.outline.snap(tile.map_or([0.0; 4], |t| [t.x, t.y, t.w, t.h]));
        self.describe_pointed();
    }

    pub(super) fn describe_pointed(&self) {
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
}
