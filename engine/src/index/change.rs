//! Keeps the index in step with the disk.

use std::collections::HashSet;
use std::sync::OnceLock;

use rayon::prelude::*;

use super::names::{self, Names, compare};
use super::slots::Slots;
use super::{Columns, GONE, Index, Info, ItemId, Slot, VOLUME_SHIFT, next_numbering};
use crate::scan::Flags;

/// One name of a file, in the folder with the number `parent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link<'a> {
    pub parent: Slot,
    pub name: &'a str,
}

/// The sorted order of an index, worked out while others still search it.
pub(super) struct Settled {
    version: u64,
    /// The old number of every item.
    order: Vec<ItemId>,
    names: Names,
    first: Vec<ItemId>,
}

impl Index {
    /// All names of a file or folder.
    pub(super) fn items_at(&self, slot: Slot) -> Vec<ItemId> {
        let more = self.second_names.get(&slot).into_iter().flatten().copied().filter(|&id| !self.is_gone(id));
        self.item_at(slot).into_iter().chain(more).collect()
    }

    fn set_items_at(&mut self, slot: Slot, items: &[ItemId]) {
        self.slots[(slot >> VOLUME_SHIFT) as usize].set(slot & ((1 << VOLUME_SHIFT) - 1), items.first().copied());
        if items.len() > 1 {
            self.second_names.insert(slot, items[1..].to_vec());
        } else {
            self.second_names.remove(&slot);
        }
    }

    /// Makes the index say what the disk says about one file or folder. `links` are its names in listed
    /// folders, and without any it goes. The size of a folder is its contents' business and is ignored.
    pub fn update(&mut self, slot: Slot, links: &[Link], size: u64, modified: u32, flags: Flags) {
        let before = self.items_at(slot);
        let mut wanted: Vec<Link> = links.to_vec();
        let mut items = Vec::new();
        // A folder that moves takes its contents along, which stay attached to its number.
        let folder_size = before.first().filter(|&&id| self.is_dir(id)).map(|&id| self.info(id).size);
        for &id in &before {
            let same = wanted.iter().position(|link| link.parent == self.parent_slot(id) && link.name == self.name(id));
            if let Some(at) = same {
                wanted.swap_remove(at);
                let is_dir = self.is_dir(id);
                let was = self.info(id).size;
                if !is_dir && was != size {
                    self.grow(id, size as i64 - was as i64);
                }
                let (columns, at) = self.column_mut(id);
                columns.modified[at] = modified;
                columns.flags[at] = flags;
                items.push(id);
            } else {
                self.grow_above(id, -(self.info(id).size as i64));
                self.remove(id);
            }
        }
        for link in wanted {
            let size = if flags.has(Flags::DIR) { folder_size.unwrap_or(0) } else { size };
            let id = self.all_ids().end;
            self.places.push(match self.names.find(link.name) {
                Ok(name) => self.first[name as usize + 1],
                Err(name) => self.first.get(name as usize).copied().unwrap_or(0),
            });
            self.recent_names.push(link.name);
            self.recent.push(Info { parent: link.parent, size, modified, flags });
            self.grow_above(id, size as i64);
            items.push(id);
        }
        if flags.has(Flags::DIR) && before != items {
            self.folders = OnceLock::new();
        }
        self.set_items_at(slot, &items);
        self.version += 1;
    }

    fn grow(&mut self, id: ItemId, by: i64) {
        let (columns, at) = self.column_mut(id);
        let size = columns.size(at).saturating_add_signed(by);
        columns.set_size(at, size);
        self.grow_above(id, by);
    }

    fn grow_above(&mut self, id: ItemId, by: i64) {
        if by == 0 {
            return;
        }
        for up in self.ancestors(id).collect::<Vec<_>>() {
            let (columns, at) = self.column_mut(up);
            let size = columns.size(at).saturating_add_signed(by);
            columns.set_size(at, size);
        }
    }

    /// What is right inside these folders.
    pub(super) fn right_inside(&self, folders: &HashSet<Slot>) -> Vec<ItemId> {
        let is_inside = |columns: &Columns, first: ItemId| -> Vec<ItemId> {
            let items = columns.parents.par_iter().zip(&columns.flags).enumerate().with_min_len(1 << 16);
            items.filter(|(_, (parent, flags))| !flags.has(GONE) && folders.contains(parent)).map(|(at, _)| first + at as u32).collect()
        };
        let mut inside = is_inside(&self.items, 0);
        inside.extend(is_inside(&self.recent, self.sorted_len()));
        inside
    }

    /// Removes what is left inside folders that are gone or no longer listed, such as one that moved to
    /// the recycle bin. Its contents never hear of that themselves.
    pub fn remove_inside(&mut self, folders: &[Slot]) {
        let mut folders: HashSet<Slot> = folders.iter().copied().filter(|&slot| self.item_at(slot).is_none()).collect();
        while !folders.is_empty() {
            let left = self.right_inside(&folders);
            let inner: HashSet<ItemId> = left.iter().copied().filter(|&id| self.is_dir(id)).collect();
            let volumes = self.slots.iter().enumerate().filter(|_| !inner.is_empty());
            let pairs = volumes.flat_map(|(at, slots)| slots.pairs(|id| inner.contains(&id), (at as u32) << VOLUME_SHIFT));
            folders = pairs.map(|(_, slot)| slot).collect();
            left.into_iter().for_each(|id| self.remove(id));
            self.version += 1;
            self.folders = OnceLock::new();
        }
        // A file that lost one of its names keeps the others.
        for slot in self.second_names.keys().copied().collect::<Vec<_>>() {
            let items = self.items_at(slot);
            self.set_items_at(slot, &items);
        }
    }

    fn remove(&mut self, id: ItemId) {
        let (columns, at) = self.column_mut(id);
        columns.flags[at].0 |= GONE.0;
        self.gone += 1;
    }

    /// Whether anything came or went since the items were numbered.
    pub(super) fn is_changed(&self) -> bool {
        self.gone > 0 || !self.recent.flags.is_empty()
    }

    /// Whether [`Index::settle`] is worth its time.
    pub fn is_unsettled(&self) -> bool {
        const MOST_RECENT: usize = 50_000;
        self.recent.flags.len() > MOST_RECENT || self.gone as usize > MOST_RECENT.max(self.items.flags.len() / 16)
    }

    /// The recent items in the order of their names.
    pub(super) fn sort_recent(&self, ids: &mut [ItemId]) {
        let sorted = self.sorted_len();
        let place = |id: &ItemId| self.places[(id - sorted) as usize];
        ids.par_sort_unstable_by(|a, b| place(a).cmp(&place(b)).then_with(|| compare(self.name(*a), self.name(*b))).then(a.cmp(b)));
    }

    /// Sorts the recent items in and forgets the ones that are gone. Every item gets a new number.
    pub fn settle(&mut self) {
        self.take_settled(self.settled());
    }

    /// The slow part of [`Index::settle`], which changes nothing yet.
    pub(super) fn settled(&self) -> Settled {
        let (sorted, old_end) = (self.sorted_len(), self.all_ids().end);
        let mut recent: Vec<ItemId> = (sorted..old_end).filter(|&id| !self.is_gone(id)).collect();
        self.sort_recent(&mut recent);

        let mut order: Vec<ItemId> = Vec::with_capacity(self.len());
        let mut first = Vec::with_capacity(self.first.len());
        let mut names = Names::with_capacity(self.names.text.len() + self.recent_names.text.len());
        let mut recent = recent.into_iter().peekable();
        let mut new_names = |index: &Index, end: ItemId, order: &mut Vec<ItemId>, names: &mut Names, first: &mut Vec<u32>| {
            let mut last = None;
            while let Some(id) = recent.next_if(|&id| index.places[(id - sorted) as usize] <= end) {
                let name = index.name(id);
                // The items before may have the same name: the sorted ones, or another recent one.
                if last != Some(name) && !(order.last().is_some_and(|&up| index.name(up) == name)) {
                    first.push(order.len() as u32);
                    names.push(name);
                }
                last = Some(name);
                order.push(id);
            }
        };
        let mut id = 0;
        for run in 0..self.names.blocks.len() {
            let numbers = self.names.ids_of(&(run..run + 1));
            for (name, text) in numbers.zip(names::each_name(self.names.text_of(run..run + 1))) {
                new_names(self, id, &mut order, &mut names, &mut first);
                let end = self.first[name as usize + 1];
                let before = order.len();
                order.extend((id..end).filter(|&id| !self.items.flags[id as usize].has(GONE)));
                if order.len() > before {
                    first.push(before as u32);
                    names.push(text);
                }
                id = end;
            }
        }
        new_names(self, id, &mut order, &mut names, &mut first);
        first.push(order.len() as u32);
        names.text.shrink_to_fit();
        first.shrink_to_fit();
        Settled { version: self.version, order, names, first }
    }

    /// The new number of every item, [`Slots::NOTHING`] for the ones that are gone. `None` when the index
    /// has changed since.
    pub(super) fn take_settled(&mut self, settled: Settled) -> Option<Vec<ItemId>> {
        let Settled { version, order, names, first } = settled;
        if version != self.version {
            return None;
        }
        let (sorted, old_end) = (self.sorted_len(), self.all_ids().end);
        (self.names, self.first) = (names, first);
        self.items = {
            let (old, recent) = (std::mem::take(&mut self.items), std::mem::take(&mut self.recent));
            let place = |id: ItemId| (id as usize).checked_sub(sorted as usize);
            fn pick<T: Copy + Send + Sync>(order: &[ItemId], old: Vec<T>, recent: Vec<T>) -> Vec<T> {
                order.par_iter().map(|&id| old.get(id as usize).copied().unwrap_or_else(|| recent[id as usize - old.len()])).collect()
            }
            let large = order.iter().enumerate().filter_map(|(new, &id)| {
                let size = place(id).map_or_else(|| old.large.get(&id), |at| recent.large.get(&(at as u32)));
                Some((new as u32, *size?))
            });
            Columns {
                large: if old.large.is_empty() && recent.large.is_empty() { Default::default() } else { large.collect() },
                parents: pick(&order, old.parents, recent.parents),
                sizes: pick(&order, old.sizes, recent.sizes),
                modified: pick(&order, old.modified, recent.modified),
                flags: pick(&order, old.flags, recent.flags),
            }
        };
        (self.recent_names, self.places, self.gone) = Default::default();

        let mut new_ids = vec![Slots::NOTHING; old_end as usize];
        order.iter().enumerate().for_each(|(new, &id)| new_ids[id as usize] = new as ItemId);
        drop(order);
        for slots in &mut self.slots {
            slots.renumber(&new_ids);
        }
        for item in self.second_names.values_mut().flatten() {
            *item = new_ids[*item as usize];
        }
        self.folders = OnceLock::new();
        self.numbering = next_numbering();
        self.version += 1;
        Some(new_ids)
    }
}
