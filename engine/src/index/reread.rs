//! Reads folders again and finds what is listed differently.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rayon::prelude::*;

use super::change::Link;
use super::{Excluded, Index, ItemId, Slot, VOLUME_SHIFT};
use crate::scan::{Flags, ROOT, ScanOptions, Tree};

/// A listed folder to read, `is_whole` with everything below.
pub struct Folder {
    pub slot: Slot,
    pub is_whole: bool,
}

pub struct Update {
    slot: Slot,
    parent: Slot,
    name: String,
    size: u64,
    modified: u32,
    flags: Flags,
}

/// What is different than it was listed.
#[derive(Default)]
pub struct Found {
    pub gone: Vec<Slot>,
    /// The ones of them that are folders.
    pub gone_folders: Vec<Slot>,
    /// Outer folders come before what is in them.
    pub updates: Vec<Update>,
    /// Folders whose contents are not read yet.
    pub new: Vec<Folder>,
}

impl Found {
    fn add_gone(&mut self, index: &Index, (slot, id): (Slot, ItemId)) {
        self.gone.push(slot);
        if index.is_dir(id) {
            self.gone_folders.push(slot);
        }
    }
}

impl Update {
    pub fn apply(&self, index: &mut Index) {
        // A folder can go while others are read.
        if index.item_at(self.parent).is_some() {
            index.update(self.slot, &[Link { parent: self.parent, name: &self.name }], self.size, self.modified, self.flags);
        }
    }
}

impl Folder {
    /// `None` when the folder cannot be read now.
    pub fn read(&self, path: &str, excluded: &Excluded, is_stopped: impl Fn() -> bool) -> Option<Tree> {
        let options = if self.is_whole { excluded.scan_options() } else { ScanOptions { threads: 1, is_shallow: true, ..ScanOptions::default() } };
        Tree::scan_with(Path::new(path), &ScanOptions { raw: false, ..options }, |_| !is_stopped()).ok()
    }
}

/// Gives numbers to what is new. Holds the last one.
#[derive(Default)]
pub struct Numbers(u32);

impl Numbers {
    /// Finds what is listed differently than it was read.
    pub fn compare(&mut self, index: &Index, excluded: &Excluded, root: Slot, read: Vec<(Folder, Tree)>, is_all_known: bool) -> Found {
        let mut found = Found::default();
        let mut entered: HashSet<Slot> = read.iter().map(|(folder, _)| folder.slot).collect();
        // What is listed, by its folder and name.
        let known = index.slots[(root >> VOLUME_SHIFT) as usize].pairs(|id| is_all_known || entered.contains(&index.parent_slot(id)), root);
        let mut known: HashMap<(Slot, &str), (Slot, ItemId)> = known.into_par_iter().map(|(id, slot)| ((index.parent_slot(id), index.name(id)), (slot, id))).collect();
        entered.clear();
        for (Folder { slot, is_whole }, tree) in &read {
            // The numbers of the folders whose contents count.
            let mut slots: Vec<Option<Slot>> = vec![None; tree.ids().len()];
            slots[ROOT as usize] = (!tree.is_unreadable(ROOT)).then_some(*slot);
            entered.extend(slots[ROOT as usize]);
            for id in tree.ids().skip(1) {
                let above = tree.parent(id).expect("only the root has no parent");
                let Some(parent) = slots[above as usize] else { continue };
                let (name, info) = (tree.name(id), tree.info(id));
                if excluded.has(name, info.flags, || tree.path(above).display().to_string()) {
                    continue;
                }
                let is_dir = info.flags.has(Flags::DIR);
                let mut same = known.remove(&(parent, name));
                if let Some(other) = same.take_if(|(_, id)| (index.is_dir(*id), is_entered(index.flags(*id))) != (is_dir, is_entered(info.flags))) {
                    found.add_gone(index, other);
                }
                let slot = same.map_or_else(|| self.next(index, root), |(slot, _)| slot);
                // Which name of a file comes first is chance, and only opening a folder tells whether it can be read.
                let kept = if *is_whole { 0 } else { same.map_or(0, |(_, id)| index.flags(id).0 & Flags::UNREADABLE.0) };
                let flags = Flags(info.flags.0 & !Flags::HARD_LINK.0 | kept);
                let is_known = same.is_some_and(|(_, id)| {
                    let listed = index.info(id);
                    (listed.modified, listed.flags) == (info.modified, flags) && (is_dir || listed.size == info.size)
                });
                if !is_known {
                    found.updates.push(Update { slot, parent, name: name.to_owned(), size: if is_dir { 0 } else { info.size }, modified: info.modified, flags });
                }
                if !is_entered(info.flags) {
                    continue;
                }
                if *is_whole {
                    slots[id as usize] = (!tree.is_unreadable(id)).then_some(slot);
                    entered.extend(slots[id as usize]);
                } else if same.is_none() {
                    found.new.push(Folder { slot, is_whole: true });
                }
            }
        }
        known.into_iter().filter(|((parent, _), _)| entered.contains(parent)).for_each(|(_, one)| found.add_gone(index, one));
        found
    }

    /// A number that nothing on the volume has.
    fn next(&mut self, index: &Index, root: Slot) -> Slot {
        // The very last number of the last volume stands for none.
        const NUMBERS: u32 = (1 << VOLUME_SHIFT) - 1;
        loop {
            self.0 = (self.0 + 1) % NUMBERS;
            if index.item_at(root | self.0).is_none() {
                return root | self.0;
            }
        }
    }
}

/// Whether what is in a folder belongs to it, which is not so for a link to another one.
pub fn is_entered(flags: Flags) -> bool {
    flags.has(Flags::DIR) && !flags.has(Flags::LINK)
}
