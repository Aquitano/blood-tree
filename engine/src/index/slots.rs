//! Finds an item by its number in the file system.

use std::collections::HashMap;

use rayon::prelude::*;

/// Bits that share one count of the used numbers before them.
const GROUP: u32 = 512;
const WORDS: usize = GROUP as usize / 64;

/// Numbers are used sparsely, because most drives hold far more files than are listed. One bit each and
/// a list of the used ones take half the memory of a plain table.
#[derive(Default)]
pub struct Slots {
    pub used: Vec<u64>,
    /// Used numbers before each group.
    pub before: Vec<u32>,
    pub items: Vec<u32>,
    /// Numbers that came into use since the table was built.
    pub added: HashMap<u32, u32>,
}

impl Slots {
    /// Stands for "no item" in [`Slots::items`].
    pub const NOTHING: u32 = u32::MAX;

    /// Takes `(number, item)` in the order of the numbers, each number once.
    pub fn new(sorted: impl Iterator<Item = (u32, u32)>, count: usize) -> Slots {
        let mut slots = Slots { items: Vec::with_capacity(count), ..Slots::default() };
        for (slot, item) in sorted {
            let word = slot as usize / 64;
            if slots.used.len() <= word {
                slots.used.resize(word + 1, 0);
            }
            slots.used[word] |= 1 << (slot % 64);
            slots.items.push(item);
        }
        slots.count();
        slots
    }

    /// Fills `before` from `used`.
    fn count(&mut self) {
        let ones = self.used.chunks(WORDS).map(|group| group.iter().map(|word| word.count_ones()).sum::<u32>());
        self.before = ones.scan(0, |total, ones| Some(std::mem::replace(total, *total + ones))).collect();
    }

    fn place(&self, slot: u32) -> Option<usize> {
        let word = slot as usize / 64;
        let bits = *self.used.get(word)?;
        if bits >> (slot % 64) & 1 == 0 {
            return None;
        }
        let group = (slot / GROUP) as usize;
        let earlier: u32 = self.used[group * WORDS..word].iter().map(|w| w.count_ones()).sum();
        Some((self.before[group] + earlier + (bits & ((1 << (slot % 64)) - 1)).count_ones()) as usize)
    }

    pub fn get(&self, slot: u32) -> Option<u32> {
        match self.place(slot) {
            Some(at) => Some(self.items[at]).filter(|&item| item != Slots::NOTHING),
            None if self.added.is_empty() => None,
            None => self.added.get(&slot).copied(),
        }
    }

    pub fn set(&mut self, slot: u32, item: Option<u32>) {
        match (self.place(slot), item) {
            (Some(at), item) => self.items[at] = item.unwrap_or(Slots::NOTHING),
            (None, Some(item)) => {
                self.added.insert(slot, item);
            }
            (None, None) => {
                self.added.remove(&slot);
            }
        }
    }

    /// Gives every item the number that `new_ids` has for it, and forgets the ones without.
    pub fn renumber(&mut self, new_ids: &[u32]) {
        for item in self.items.iter_mut().filter(|item| **item != Slots::NOTHING) {
            *item = new_ids[*item as usize];
        }
        if self.added.is_empty() {
            return;
        }
        let added = std::mem::take(&mut self.added).into_iter().map(|(slot, item)| (slot, new_ids[item as usize]));
        let mut all: Vec<_> = self.numbers().zip(self.items.iter().copied()).chain(added).filter(|&(_, item)| item != Slots::NOTHING).collect();
        all.sort_unstable();
        *self = Slots::new(all.iter().copied(), all.len());
    }

    /// The wanted items with their numbers, to which `base` is added.
    pub fn pairs(&self, is_wanted: impl Fn(u32) -> bool + Sync, base: u32) -> Vec<(u32, u32)> {
        const GROUPS: usize = 128;
        let task = |(at, words): (usize, &[u64])| {
            let mut found = Vec::new();
            let mut place = self.before[at * GROUPS] as usize;
            for (word, &bits) in words.iter().enumerate() {
                let mut left = bits;
                while left != 0 {
                    let item = self.items[place];
                    if item != Slots::NOTHING && is_wanted(item) {
                        found.push((item, base + ((at * GROUPS * WORDS + word) * 64) as u32 + left.trailing_zeros()));
                    }
                    place += 1;
                    left &= left - 1;
                }
            }
            found
        };
        let mut pairs = self.used.par_chunks(WORDS * GROUPS).enumerate().map(task).collect::<Vec<_>>().concat();
        pairs.extend(self.added.iter().filter(|(_, item)| is_wanted(**item)).map(|(&slot, &item)| (item, base + slot)));
        pairs
    }

    pub fn memory(&self) -> usize {
        self.used.capacity() * 8 + (self.before.capacity() + self.items.capacity()) * 4 + self.added.capacity() * 9
    }

    /// The numbers that belong to `items`, in the same order.
    fn numbers(&self) -> impl Iterator<Item = u32> {
        self.used.iter().enumerate().flat_map(|(at, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                let bit = (left != 0).then(|| left.trailing_zeros())?;
                left &= left - 1;
                Some(at as u32 * 64 + bit)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_items_by_number() {
        let pairs: Vec<(u32, u32)> = (0..5000).map(|i| (4 + i * 7, i)).collect();
        let mut sorted = pairs.clone();
        sorted.sort_unstable();
        let mut slots = Slots::new(sorted.iter().copied(), sorted.len());
        assert!(pairs.iter().all(|&(slot, item)| slots.get(slot) == Some(item)));
        assert_eq!(slots.get(3), None);

        slots.set(sorted[9].0, None);
        slots.set(3, Some(77));
        slots.set(90_000, Some(78));
        assert_eq!((slots.get(sorted[9].0), slots.get(3), slots.get(90_000)), (None, Some(77), Some(78)));
        let some = slots.pairs(|item| [77, sorted[5].1].contains(&item), 1);
        assert_eq!(some, [(sorted[5].1, sorted[5].0 + 1), (77, pairs[77].0 + 1), (77, 4)]);

        // Turns the order around and drops item 1.
        let new_ids: Vec<u32> = (0..5000).map(|id| if id == 1 { Slots::NOTHING } else { 5000 - id }).collect();
        let slot_of = |item| pairs.iter().find(|pair| pair.1 == item).unwrap().0;
        slots.set(sorted[9].0, Some(sorted[9].1));
        slots.renumber(&new_ids);
        assert_eq!((slots.get(slot_of(1)), slots.get(slot_of(2)), slots.get(90_000)), (None, Some(4998), Some(4922)));
    }
}
