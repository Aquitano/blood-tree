//! All folders in the order of their paths, which puts everything inside a folder right behind it.

use rayon::prelude::*;

use super::slots::Slots;
use super::{Index, ItemId, Slot, VOLUME_SHIFT};

/// A folder's place in the list.
pub type Place = u32;

const NONE: u32 = u32::MAX;

pub struct Folders {
    /// The place of every folder's item.
    places: Slots,
    slots: Vec<Slot>,
    /// Where the folders inside each folder end.
    ends: Vec<Place>,
}

impl Folders {
    pub fn new(index: &Index) -> Folders {
        let in_volume = |(at, slots): (usize, &Slots)| slots.pairs(|id| index.is_dir(id) && !index.is_gone(id), (at as u32) << VOLUME_SHIFT);
        let mut pairs: Vec<(ItemId, Slot)> = index.slots.iter().enumerate().flat_map(in_volume).collect();
        pairs.par_sort_unstable();
        let numbers = Slots::new(pairs.iter().zip(0..).map(|(&(id, _), at)| (id, at)), pairs.len());
        let up: Vec<u32> = pairs.par_iter().map(|&(id, _)| index.parent(id).and_then(|up| numbers.get(up)).unwrap_or(NONE)).collect();

        // The folders in each folder as a linked list. The last one is put in first, so that it ends up last.
        let (mut inner, mut next) = (vec![NONE; pairs.len()], vec![NONE; pairs.len()]);
        let mut roots = Vec::new();
        let sorted = pairs.partition_point(|&(id, _)| id < index.sorted_len());
        let ids = |some: &[(ItemId, Slot)]| some.iter().map(|&(id, _)| id).collect();
        for id in index.with_recent(ids(&pairs[..sorted]), ids(&pairs[sorted..])).into_iter().rev() {
            let at = numbers.get(id).expect("every folder has a number") as usize;
            match up[at] {
                NONE => roots.push(at as u32),
                up => next[at] = std::mem::replace(&mut inner[up as usize], at as u32),
            }
        }
        let mut places = vec![NONE; pairs.len()];
        let mut folders = Folders { places: Slots::default(), slots: Vec::with_capacity(pairs.len()), ends: vec![0; pairs.len()] };
        // The folders whose inside is being listed.
        let mut open: Vec<Place> = Vec::new();
        for root in roots.into_iter().rev() {
            let mut at = root;
            loop {
                let place = folders.slots.len() as Place;
                places[at as usize] = place;
                folders.slots.push(pairs[at as usize].1);
                open.push(at);
                if inner[at as usize] != NONE {
                    at = inner[at as usize];
                    continue;
                }
                while let Some(done) = open.pop() {
                    folders.ends[places[done as usize] as usize] = folders.slots.len() as Place;
                    at = next[done as usize];
                    if at != NONE {
                        break;
                    }
                }
                if at == NONE {
                    break;
                }
            }
        }
        let listed = folders.slots.len();
        folders.ends.truncate(listed);
        let placed = pairs.iter().zip(&places).filter(|(_, place)| **place != NONE);
        folders.places = Slots::new(placed.map(|(&(id, _), &place)| (id, place)), listed);
        folders
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn place(&self, id: ItemId) -> Option<Place> {
        self.places.get(id)
    }

    pub fn slot(&self, id: ItemId) -> Option<Slot> {
        self.place(id).map(|place| self.slots[place as usize])
    }

    pub fn slot_at(&self, place: Place) -> Slot {
        self.slots[place as usize]
    }

    /// The place after everything below a folder.
    pub fn end(&self, place: Place) -> Place {
        self.ends[place as usize]
    }

    /// The folder and everything below it.
    pub fn below(&self, id: ItemId) -> &[Slot] {
        self.place(id).map_or(&[], |place| &self.slots[place as usize..self.ends[place as usize] as usize])
    }

    pub fn memory(&self) -> usize {
        self.places.memory() + (self.slots.capacity() + self.ends.capacity()) * 4
    }
}
