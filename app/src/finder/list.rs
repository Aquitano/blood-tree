//! What the list shows, what is selected in it, and what of that may go to the recycle bin.

use std::path::{Path, PathBuf};

use blood_tree_engine::actions;
use blood_tree_engine::index::{Index, ItemId};
use rune::{Mods, Tx};

use super::{Finder, REMOVE_BUTTON, Removal, Row, TABLE};
use crate::state::{BIN, State};

impl Finder {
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
    pub(super) fn with_index<T>(&self, read: impl FnOnce(&Index) -> Option<T>) -> Option<T> {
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
    pub(super) fn removal(&self) -> Result<Removal, &'static str> {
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

impl State {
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
