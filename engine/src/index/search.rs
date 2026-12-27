//! Answers queries from the live index.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{MAIN_SEPARATOR, Path};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::names::{NameId, Reader, folded};
use super::folders::Place;
use super::{Index, Info, ItemId, Slot, VOLUME_SHIFT};
use crate::cleanup::{VIRTUAL_DISKS, is_system_path};
use crate::kind::extension;
use crate::names::{Needle, fold};
use crate::query::{Bounds, Children, Content, Expr, Pattern, Query, Test, utf16_len};
use crate::scan::Flags;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    #[default]
    Name,
    Path,
    Size,
    Modified,
    Extension,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Order {
    pub by: SortBy,
    pub is_descending: bool,
}

#[derive(Default, Debug)]
pub struct Found {
    /// At most as many as asked for.
    pub ids: Vec<ItemId>,
    pub total: usize,
}

/// One bit per file number, for each volume.
#[derive(Default)]
struct SlotSet(Vec<Vec<u64>>);

impl SlotSet {
    fn from_slots(slots: impl Iterator<Item = Slot>) -> SlotSet {
        let mut set = SlotSet::default();
        for slot in slots {
            let (volume, number) = ((slot >> VOLUME_SHIFT) as usize, slot & ((1 << VOLUME_SHIFT) - 1));
            set.0.resize_with(set.0.len().max(volume + 1), Vec::new);
            let (bits, word) = (&mut set.0[volume], number as usize / 64);
            if bits.len() <= word {
                bits.resize(word + 1, 0);
            }
            bits[word] |= 1 << (number % 64);
        }
        set
    }

    fn has(&self, slot: Slot) -> bool {
        let number = slot & ((1 << VOLUME_SHIFT) - 1);
        let word = self.0.get((slot >> VOLUME_SHIFT) as usize).and_then(|bits| bits.get(number as usize / 64));
        word.is_some_and(|word| word >> (number % 64) & 1 != 0)
    }
}

/// One bit per item.
struct ItemSet(Vec<u64>);

impl ItemSet {
    fn new(count: usize, is_in: impl Fn(ItemId) -> bool + Sync) -> ItemSet {
        let word = |at: usize| (at * 64..count.min(at * 64 + 64)).filter(|&id| is_in(id as u32)).fold(0, |bits, id| bits | 1 << (id % 64));
        ItemSet((0..count.div_ceil(64)).into_par_iter().with_min_len(512).map(word).collect())
    }

    fn from_ids(count: usize, ids: impl ParallelIterator<Item = ItemId>) -> ItemSet {
        let words: Vec<AtomicU64> = (0..count.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        ids.for_each(|id| {
            words[id as usize / 64].fetch_or(1 << (id % 64), Relaxed);
        });
        ItemSet(words.into_iter().map(AtomicU64::into_inner).collect())
    }

    fn has(&self, id: ItemId) -> bool {
        self.0[id as usize / 64] >> (id % 64) & 1 != 0
    }
}

/// A test with everything looked up that does not depend on the single item.
enum Leaf<'q> {
    /// The item's name and numbers are enough.
    Own(&'q Test),
    /// In one of these folders.
    In(SlotSet),
    /// In one of the folders `inside`, or its own name ends the path below one of the folders after it. The name of
    /// a volume can hold the whole path.
    Path { inside: SlotSet, end: Option<(Pattern, Option<SlotSet>)>, volumes: Vec<ItemId> },
    /// Needs the path written out. The paths of all folders are there when many items have to be looked at.
    PathText(&'q Pattern, Option<Vec<String>>),
    /// With the length of every folder's path.
    PathLength(&'q Bounds, Vec<u32>),
    /// With the depth of every folder.
    Depth(&'q Bounds, Vec<u32>),
    Parent(Option<Slot>),
    Items(ItemSet),
    Content(&'q Content),
}

impl Index {
    /// Finds everything that matches, in the given order. `stop` makes it return early with nothing.
    pub fn search(&self, query: &Query, order: Order, limit: usize, stop: &AtomicBool) -> Found {
        let mut ids = if query.is_empty() { self.everything() } else { self.matching(query, stop) };
        if stop.load(Relaxed) {
            return Found::default();
        }
        let total = ids.len();
        self.sort(&mut ids, order, limit);
        Found { ids, total }
    }

    fn everything(&self) -> Vec<ItemId> {
        let is_left = |&id: &ItemId| self.gone == 0 || !self.is_gone(id);
        let sorted = (0..self.sorted_len()).into_par_iter().filter(is_left).collect();
        self.with_recent(sorted, (self.sorted_len()..self.all_ids().end).filter(is_left).collect())
    }

    fn matching(&self, query: &Query, stop: &AtomicBool) -> Vec<ItemId> {
        let needles = query.needles();
        let plan = query.expr.map(&mut |test| self.prepare(test, needles.is_some()));
        // Without a test of the name there is no need to read any.
        let is_blind = needles.is_none() && !plan.any(&|leaf| matches!(leaf, Leaf::Path { .. } | Leaf::PathText(..) | Leaf::PathLength(..)) || matches!(leaf, Leaf::Own(test) if test.needs_name()));
        let sorted: Vec<Vec<ItemId>> = self
            .names
            .runs()
            .map(|run| {
                let mut found = Vec::new();
                match &needles {
                    _ if stop.load(Relaxed) => {}
                    None if is_blind => {
                        let names = self.names.ids_of(&run);
                        let items = self.first[names.start as usize]..self.first[names.end as usize];
                        found.extend(items.filter(|&id| !stop.load(Relaxed) && self.is_match(&plan, query, id, "", "")));
                    }
                    None => self.check(&plan, query, self.names.ids_of(&run), stop, &mut found),
                    Some((needles, true)) => {
                        let names = self.names.search(&run, needles);
                        found.reserve(names.len());
                        names.into_iter().for_each(|name| found.extend(self.first[name as usize]..self.first[name as usize + 1]));
                    }
                    Some((needles, false)) => self.check(&plan, query, self.names.search(&run, needles).into_iter(), stop, &mut found),
                }
                if self.gone > 0 {
                    found.retain(|&id| !self.is_gone(id));
                }
                found
            })
            .collect();

        let recent: Vec<ItemId> = (self.sorted_len()..self.all_ids().end)
            .into_par_iter()
            .with_min_len(1024)
            .filter(|&id| !self.is_gone(id) && !stop.load(Relaxed))
            .filter(|&id| {
                let name = self.name(id);
                self.is_match(&plan, query, id, name, &folded(name))
            })
            .collect();
        self.with_recent(sorted.concat(), recent)
    }

    fn check(&self, plan: &Expr<Leaf>, query: &Query, names: impl Iterator<Item = NameId>, stop: &AtomicBool, found: &mut Vec<ItemId>) {
        let mut reader = Reader::new(&self.names);
        for id in names {
            let (name, folded) = reader.read(id);
            let on_name = plan.check(&mut |leaf| if let Leaf::Own(test) = leaf { test.on_name(name, folded) } else { None });
            let items = self.first[id as usize]..self.first[id as usize + 1];
            match on_name {
                Some(false) => {}
                Some(true) => found.extend(items),
                None => found.extend(items.filter(|&id| !stop.load(Relaxed) && self.is_match(plan, query, id, name, folded))),
            }
        }
    }

    fn is_match(&self, plan: &Expr<Leaf>, query: &Query, id: ItemId, name: &str, folded: &str) -> bool {
        let Info { parent, size, modified, flags } = self.info(id);
        let of_folder = |all: &[u32]| self.item_at(parent).and_then(|up| self.folders().place(up)).map_or(0, |place| all[place as usize].into());
        let on_item = |leaf: &Leaf| match leaf {
            Leaf::Own(test) => test.on_name(name, folded).or_else(|| test.on_info(size, modified, flags, &query.zone)).unwrap_or(false),
            Leaf::In(inside) => inside.has(parent),
            Leaf::Path { inside, end, volumes } => {
                let is_end = |(end, above): &(Pattern, Option<SlotSet>)| end.matches(name, folded) && above.as_ref().is_none_or(|above| above.has(parent));
                inside.has(parent) || volumes.contains(&id) || end.as_ref().is_some_and(is_end)
            }
            Leaf::PathText(pattern, folders) => {
                let folder = folders.as_ref().and_then(|folders| Some(&folders[self.folders().place(self.parent(id)?)? as usize]));
                let path = folder.map_or_else(|| self.path(id), |folder| [folder, name].concat());
                pattern.matches(&path, &fold(&path))
            }
            Leaf::PathLength(bounds, folders) => bounds.contains(&(of_folder(folders) + utf16_len(name))),
            Leaf::Depth(bounds, folders) => bounds.contains(&of_folder(folders)),
            Leaf::Parent(slot) => *slot == Some(parent),
            Leaf::Items(items) => items.has(id),
            Leaf::Content(content) => !flags.has(Flags::DIR) && !flags.has(Flags::OFFLINE) && content.is_in_file(Path::new(&self.path(id))),
        };
        plan.check(&mut |leaf| Some(on_item(leaf))) == Some(true)
    }

    fn prepare<'q>(&self, test: &'q Test, is_narrow: bool) -> Leaf<'q> {
        let count = self.all_ids().end as usize;
        match test {
            Test::Path(Pattern::Text(needle)) => self.path_leaf(str::from_utf8(needle.bytes()).unwrap_or_default()),
            Test::Path(pattern) => Leaf::PathText(pattern, (!is_narrow).then(|| self.folder_paths())),
            Test::Inside(needle) => Leaf::In(self.folders_with(str::from_utf8(needle.bytes()).unwrap_or_default())),
            Test::PathLength(bounds) => Leaf::PathLength(bounds, self.pass_down(0, |name| utf16_len(name) as u32 + 1, |above, own| above + own)),
            Test::Depth(bounds) => Leaf::Depth(bounds, self.pass_down(0, |_| 1, |above, own| above + own)),
            Test::Parent(path) => Leaf::Parent(self.find_folder(path)),
            Test::DirectlyIn(needle) => {
                let names: Vec<&str> = str::from_utf8(needle.bytes()).unwrap_or_default().trim_end_matches(MAIN_SEPARATOR).split(MAIN_SEPARATOR).collect();
                Leaf::In(self.only(&self.folders_at(&names)))
            }
            Test::Content(content) => Leaf::Content(content),
            Test::Child(Pattern::Text(needle)) if !needle.is_empty() => {
                Leaf::Items(ItemSet::from_ids(count, self.named(needle).into_par_iter().filter_map(|id| self.parent(id))))
            }
            Test::Child(pattern) => {
                let holds = |id: &ItemId| !self.is_gone(*id) && pattern.matches(self.name(*id), &folded(self.name(*id)));
                Leaf::Items(ItemSet::from_ids(count, self.par_ids().filter(holds).filter_map(|id| self.parent(id))))
            }
            Test::ChildCount(which, bounds) => {
                let counts = self.child_counts(*which);
                Leaf::Items(ItemSet::new(count, |id| self.is_dir(id) && bounds.contains(&counts[id as usize].load(Relaxed).into())))
            }
            Test::Empty { folder: true } => {
                let counts = self.child_counts(Children::All);
                let is_folder = |id| self.is_dir(id) && !self.flags(id).has(Flags::LINK) && !self.flags(id).has(Flags::UNREADABLE);
                Leaf::Items(ItemSet::new(count, |id| is_folder(id) && counts[id as usize].load(Relaxed) == 0))
            }
            Test::SameName => {
                // Names that differ only in case lie next to each other, but the recent ones are apart.
                Leaf::Items(self.repeated(&self.everything(), |a, b| self.name(a).eq_ignore_ascii_case(self.name(b))))
            }
            Test::SameSize => {
                let mut all: Vec<ItemId> = self.par_ids().filter(|&id| !self.is_gone(id) && !self.is_dir(id)).collect();
                self.sort(&mut all, Order { by: SortBy::Size, is_descending: false }, usize::MAX);
                Leaf::Items(self.repeated(&all, |a, b| self.info(a).size == self.info(b).size))
            }
            // The index does not know the size on disk.
            _ => Leaf::Own(test),
        }
    }

    fn par_ids(&self) -> impl IndexedParallelIterator<Item = ItemId> {
        self.all_ids().into_par_iter()
    }

    /// The items that equal a neighbour in `sorted`.
    fn repeated(&self, sorted: &[ItemId], is_same: impl Fn(ItemId, ItemId) -> bool + Sync) -> ItemSet {
        let pairs = sorted.par_windows(2).filter(|pair| is_same(pair[0], pair[1])).flat_map_iter(|pair| [pair[0], pair[1]]);
        ItemSet::from_ids(self.all_ids().end as usize, pairs)
    }

    fn child_counts(&self, which: Children) -> Vec<AtomicU32> {
        let counts: Vec<AtomicU32> = self.all_ids().map(|_| AtomicU32::new(0)).collect();
        let is_counted = |id: &ItemId| !self.is_gone(*id) && (which == Children::All || self.is_dir(*id) == (which == Children::Folders));
        self.par_ids().filter(is_counted).filter_map(|id| self.parent(id)).for_each(|up| {
            counts[up as usize].fetch_add(1, Relaxed);
        });
        counts
    }

    /// Works something out for every folder from its name and what its parent has, in the order of their places.
    fn pass_down<N: Send, T>(&self, root: T, own: impl Fn(&str) -> N + Sync, join: impl Fn(&T, N) -> T) -> Vec<T> {
        let folders = self.folders();
        let own = |place| self.item_at(folders.slot_at(place)).map(|id| own(self.name(id))).expect("a listed folder is there");
        let own: Vec<N> = (0..folders.len() as u32).into_par_iter().map(own).collect();
        let mut all: Vec<T> = Vec::with_capacity(folders.len());
        // The folders that the current one is in.
        let mut open: Vec<Place> = Vec::new();
        for (place, own) in own.into_iter().enumerate() {
            while open.pop_if(|up| folders.end(*up) <= place as Place).is_some() {}
            all.push(join(open.last().map_or(&root, |&up| &all[up as usize]), own));
            open.push(place as Place);
        }
        all
    }

    /// Every folder's path with a separator at the end.
    pub(super) fn folder_paths(&self) -> Vec<String> {
        self.pass_down(String::new(), |name| format!("{name}{MAIN_SEPARATOR}"), |above, name| [above, name.as_str()].concat())
    }

    fn slot_of_child(&self, parent: Slot, name: &str) -> Option<Slot> {
        let wanted = fold(name);
        let is_child = |id: &ItemId| self.parent_slot(*id) == parent && self.is_dir(*id);
        self.named(&Needle::new(&wanted, true, true)).into_iter().find(is_child).and_then(|id| self.folders().slot(id))
    }

    pub fn find_folder(&self, path: &str) -> Option<Slot> {
        let path = fold(path);
        // One volume can be inside another, and then the inner one holds the folder.
        let roots = self.roots().filter_map(|id| Some((id, path.strip_prefix(&fold(self.name(id)))?)));
        let (root, rest) = roots.filter(|(_, rest)| rest.is_empty() || rest.starts_with(MAIN_SEPARATOR)).min_by_key(|(_, rest)| rest.len())?;
        rest.split(MAIN_SEPARATOR).filter(|part| !part.is_empty()).try_fold(self.folders().slot(root)?, |parent, name| self.slot_of_child(parent, name))
    }

    /// The first item of every volume.
    fn roots(&self) -> impl Iterator<Item = ItemId> {
        self.volumes.iter().zip(0..).filter_map(|(volume, at): (_, u32)| self.item_at(at << VOLUME_SHIFT | volume.root_number()))
    }

    /// Items whose name holds the needle.
    fn named(&self, needle: &Needle) -> Vec<ItemId> {
        let items = |name: NameId| self.first[name as usize]..self.first[name as usize + 1];
        let mut ids: Vec<ItemId> = self.names.runs().flat_map_iter(|run| self.names.search(&run, std::slice::from_ref(needle)).into_iter().flat_map(items)).collect();
        ids.extend((self.sorted_len()..self.all_ids().end).filter(|&id| needle.is_in(&folded(self.name(id)))));
        ids.retain(|&id| !self.is_gone(id));
        ids
    }

    /// The disks of Docker and of Linux systems, which must not be deleted by hand.
    pub fn virtual_disks(&self) -> Vec<ItemId> {
        let mut disks: Vec<ItemId> = VIRTUAL_DISKS.iter().flat_map(|name| self.named(&Needle::new(name, true, true))).collect();
        // Installed programs bring empty ones along.
        disks.retain(|&id| !self.is_dir(id) && !is_system_path(&self.path(id)));
        disks
    }

    /// Folders whose path ends with these names. Only the last part of the first name has to match.
    fn folders_at(&self, names: &[&str]) -> Vec<ItemId> {
        let (last, above) = match names {
            // Every path ends with nothing.
            [""] => return self.par_ids().filter(|&id| !self.is_gone(id) && self.is_dir(id)).collect(),
            [] | [.., ""] => return Vec::new(),
            [above @ .., last] => (last, above),
        };
        let mut found = self.named(&Needle::new(last, !above.is_empty(), true));
        found.extend(self.roots().filter(|&id| self.name(id).contains(MAIN_SEPARATOR)));
        found.retain(|&id| {
            // The name of a volume can be a path itself.
            let mut parts = std::iter::once(id).chain(self.ancestors(id)).flat_map(|id| self.name(id).rsplit(MAIN_SEPARATOR));
            let is_part = |(at, name): (usize, &&str)| parts.next().is_some_and(|part| if at == 0 { fold(part).ends_with(name) } else { fold(part) == *name });
            self.is_dir(id) && names.iter().enumerate().rev().all(is_part)
        });
        found.sort_unstable();
        found.dedup();
        found
    }

    /// A path term without the need to write out a single path.
    fn path_leaf<'q>(&self, text: &str) -> Leaf<'q> {
        let names: Vec<&str> = text.split(MAIN_SEPARATOR).collect();
        let (last, above) = names.split_last().expect("splitting always gives a part");
        let volumes: Vec<ItemId> = self.roots().filter(|&id| self.name(id).contains(MAIN_SEPARATOR) && fold(self.name(id)).contains(text)).collect();
        if last.is_empty() {
            let inside = self.inside(&[self.folders_at(above), volumes.clone()].concat());
            return Leaf::Path { inside, end: None, volumes };
        }
        let needle = Needle::new(last, !above.is_empty(), false);
        let above = (!above.is_empty()).then(|| self.only(&self.folders_at(above)));
        let mut ends = self.named(&needle);
        ends.retain(|&id| self.is_dir(id) && above.as_ref().is_none_or(|above| above.has(self.parent_slot(id))));
        ends.extend(&volumes);
        Leaf::Path { inside: self.inside(&ends), end: Some((Pattern::Text(needle), above)), volumes }
    }

    /// The folders whose path, written with a separator at the end, holds the text.
    fn folders_with(&self, text: &str) -> SlotSet {
        let Leaf::Path { inside, .. } = self.path_leaf(text) else { unreachable!("that is what a path term becomes") };
        inside
    }

    fn only(&self, folders: &[ItemId]) -> SlotSet {
        SlotSet::from_slots(folders.iter().filter_map(|&id| self.folders().slot(id)))
    }

    /// The given folders and all folders below them.
    fn inside(&self, folders: &[ItemId]) -> SlotSet {
        let mut places: Vec<ItemId> = folders.to_vec();
        places.sort_unstable_by_key(|&id| self.folders().place(id));
        let mut end = 0;
        // A folder below the one before is already in.
        places.retain(|&id| {
            let Some(place) = self.folders().place(id).filter(|&place| place >= end) else { return false };
            end = place + self.folders().below(id).len() as u32;
            true
        });
        SlotSet::from_slots(places.iter().flat_map(|&id| self.folders().below(id)).copied())
    }

    /// Puts the recent items between the sorted ones.
    pub(super) fn with_recent(&self, sorted: Vec<ItemId>, mut recent: Vec<ItemId>) -> Vec<ItemId> {
        if recent.is_empty() {
            return sorted;
        }
        self.sort_recent(&mut recent);
        let mut all = Vec::with_capacity(sorted.len() + recent.len());
        let mut from = 0;
        for id in recent {
            let place = self.places[(id - self.sorted_len()) as usize];
            let to = from + sorted[from..].partition_point(|&id| id < place);
            all.extend_from_slice(&sorted[from..to]);
            all.push(id);
            from = to;
        }
        all.extend_from_slice(&sorted[from..]);
        all
    }

    /// Takes ids in the order of their names, which also settles ties.
    fn sort(&self, ids: &mut Vec<ItemId>, order: Order, limit: usize) {
        let keyed = |key: &(dyn Fn(ItemId) -> u32 + Sync)| -> Vec<u64> {
            let key = |(at, &id)| {
                let key = if order.is_descending { !key(id) } else { key(id) };
                u64::from(key) << 32 | at as u64
            };
            ids.par_iter().enumerate().map(key).collect()
        };
        // The key in the upper half and the place in `ids` in the lower one.
        let mut keys = match order.by {
            SortBy::Name => {
                if order.is_descending {
                    ids.reverse();
                }
                ids.truncate(limit);
                return;
            }
            SortBy::Path => {
                let folders = self.folders();
                keyed(&|id| self.parent(id).and_then(|up| folders.place(up)).map_or(0, |place| place + 1))
            }
            SortBy::Size => keyed(&|id| self.info(id).size.try_into().unwrap_or(u32::MAX)),
            SortBy::Modified => keyed(&|id| self.info(id).modified),
            SortBy::Extension => {
                let of = |id: ItemId| if self.is_dir(id) { "" } else { extension(self.name(id)) };
                let distinct = |some: &[ItemId]| some.iter().map(|&id| of(id)).collect::<HashSet<&str>>();
                let all = ids.par_chunks(1 << 14).map(distinct).reduce(HashSet::new, |a, b| if a.len() < b.len() { &b | &a } else { &a | &b });
                let lowercase = |text: &&str| text.to_ascii_lowercase();
                let mut sorted: Vec<&str> = all.into_iter().collect();
                sorted.par_sort_by_cached_key(lowercase);
                let mut places = HashMap::new();
                let mut place = 0;
                for (at, text) in sorted.iter().enumerate() {
                    place += u32::from(at > 0 && !text.eq_ignore_ascii_case(sorted[at - 1]));
                    places.insert(*text, place);
                }
                keyed(&|id| places[of(id)])
            }
        };
        if limit < keys.len() / 16 {
            let smallest = |some: &mut [u64]| {
                let count = limit.min(some.len());
                if count > 0 && count < some.len() {
                    some.select_nth_unstable(count - 1);
                }
                some[..count].to_vec()
            };
            // The keys of huge files are all the same, so the first of them are only known once their sizes are compared.
            let huge = if order.is_descending { 0 } else { u32::MAX.into() };
            let count = if order.by == SortBy::Size { keys.par_iter().filter(|&&key| key >> 32 == huge).count() } else { 0 };
            if count == 0 || if order.is_descending { count <= limit } else { keys.len() - count >= limit } {
                keys = keys.par_chunks_mut(1 << 16).map(smallest).collect::<Vec<_>>().concat();
            }
        }
        keys.par_sort_unstable();
        let mut sorted: Vec<ItemId> = keys.into_iter().map(|key| ids[key as u32 as usize]).collect();
        if order.by == SortBy::Size {
            let is_large = |id: &ItemId| self.info(*id).size >= u32::MAX.into();
            if order.is_descending {
                let count = sorted.partition_point(is_large);
                sorted[..count].sort_by_key(|&id| Reverse(self.info(id).size));
            } else {
                let count = sorted.partition_point(|id| !is_large(id));
                sorted[count..].sort_by_key(|&id| self.info(id).size);
            }
        }
        sorted.truncate(limit);
        *ids = sorted;
    }
}

// Queries take the separator of the system they run on, and the live index has paths of Windows.
#[cfg(all(test, windows))]
mod tests {
    use std::time::SystemTime;

    use super::super::change::Link;
    use super::super::{Source, Volume};
    use super::*;
    use crate::import::sample_tree;
    use crate::query::Dialect;
    use crate::report::Report;

    /// The sizes, names and dates repeat with different periods, so that every query finds something.
    fn rows() -> String {
        let folders = [r"C:\src", r"C:\src\app", r"C:\src\app\Über", r"C:\docs", r"C:\docs\src", r"C:\big one"];
        let names = ["main.rs", "Main.RS", "readme.md", "Übersicht.txt", "a.b.c", "noext", "img_12.png", "img_9.png", "x"];
        let row = |i: usize| {
            let size = if i.is_multiple_of(29) { 5 << 30 | i } else { i * 37 % 4999 % 2000 };
            let name = if i < 18 { names[i % 9].to_owned() } else { format!("{}{i}", names[i % 9]) };
            format!("\"{}\\{name}\",{size},0,2026/{:02}/11 00:00:{:02},{},0,0", folders[i % 6], i % 12 + 1, i % 60, 32 + i % 3)
        };
        (0..300).map(row).collect::<HashSet<_>>().into_iter().collect::<Vec<_>>().join("\n")
    }

    fn index() -> Index {
        Index::new(vec![Source { volume: Volume { name: "C:".to_owned(), journal: 0, next: 0 }, tree: sample_tree(&rows()) }], |_, _| false)
    }

    fn find(index: &Index, query: &str, by: SortBy, is_descending: bool, limit: usize) -> Vec<String> {
        let query = Query::parse_for(Dialect::Live, query, SystemTime::now()).unwrap();
        index.search(&query, Order { by, is_descending }, limit, &AtomicBool::new(false)).ids.into_iter().map(|id| index.path(id)).collect()
    }

    #[test]
    fn finds_the_same_as_a_search_through_a_scan() {
        let report = Report::new(sample_tree(&rows()));
        let index = index();
        for query in [
            "main", "MAIN", "über", "uber txt", "*.rs", "img_*", "i?g*", "a|x", "<a|x> !main", "ext:rs,md", "kind:image", "size:>2k", "size:gigantic", "src\\", "src\\app",
            r"C:\src\ main", r"\app\", r"\docs", "path:src", "path:uber\\readme", r"path:**src**\**.rs", "in:src", r"in:C:\docs", "case:Main", "ww:main", "startwith:img",
            "regex:^img_\\d+", r"regex:app\\.*rs", "dm:march", "attrib:h", "len:>9", "pathlen:>20", "depth:3", "*.", "file:x", "folder:src", "!file:", "one",
        ] {
            let query = if query.starts_with("regex:app") { query.to_owned() } else { query.replace("\\\\", "\\") };
            let scan = Query::parse(&query, SystemTime::now()).unwrap();
            let mut expected: Vec<String> = report.search(&scan, usize::MAX).ids.iter().map(|&id| report.tree.path(id).display().to_string()).collect();
            let mut found = find(&index, &query, SortBy::Name, false, usize::MAX);
            // A scan lists what is in its root. It also reads `src\` as the folder itself, as WizTree does.
            found.retain(|path| path != r"C:\");
            let is_folder_itself = |path: &String| query.ends_with('\\') && path.to_lowercase().ends_with(query.trim_end_matches('\\'));
            expected.retain(|path| !is_folder_itself(path) || found.contains(path));
            expected.sort();
            found.sort();
            assert!(!found.is_empty(), "{query} finds nothing");
            assert_eq!(found, expected, "{query}");
        }
    }

    #[test]
    fn relations_between_items() {
        let index = index();
        assert_eq!(find(&index, r"parent:c:\DOCS folder:", SortBy::Name, false, 9), [r"C:\docs\src"]);
        assert_eq!(find(&index, "child:app", SortBy::Name, false, 9), [r"C:\src"]);
        assert_eq!(find(&index, "childfoldercount:3 | childfoldercount:1", SortBy::Path, false, 9), [r"C:\", r"C:\docs", r"C:\src", r"C:\src\app"]);
        assert_eq!(find(&index, "dupe: folder:", SortBy::Path, false, 9), [r"C:\src", r"C:\docs\src"]);
        let same = find(&index, "sizedupe:", SortBy::Size, false, usize::MAX);
        assert!(same.len() > 10 && same.len() < 300);
        assert_eq!(find(&index, r"C:\*", SortBy::Path, false, 9), [r"C:\big one", r"C:\docs", r"C:\src"]);
        assert_eq!(find(&index, r"C:\src\* folder:", SortBy::Path, false, 9), [r"C:\src\app"]);
        assert_eq!(find(&index, r"C:\s*\* folder:", SortBy::Path, false, 9), [r"C:\src\app"]);
        assert_eq!(find(&index, r"C:\src\** folder:", SortBy::Path, false, 9), [r"C:\src\app", r"C:\src\app\Über"]);
        assert!(find(&index, r"C:\**.rs", SortBy::Name, false, 99).len() > find(&index, r"C:\*\*.rs", SortBy::Name, false, 99).len());
    }

    #[test]
    fn every_order_holds_with_and_without_a_limit_and_with_recent_items() {
        let mut index = index();
        let src = index.find_folder(r"C:\src").unwrap();
        for (i, name) in ["aaa.rs", "main 2.rs", "zzz.rs", "b new folder"].into_iter().enumerate() {
            let flags = if name.contains("folder") { Flags::DIR } else { Flags::default() };
            index.update(9000 + i as u32, &[Link { parent: src, name }], 5 << 31, 77, flags);
        }
        index.update(9100, &[Link { parent: 9003, name: "in it" }], 1, 1, Flags::default());
        let info = |path: &String| {
            let id = index.all_ids().find(|&id| index.path(id) == *path).unwrap();
            (index.info(id), index.name(id).to_owned())
        };
        for descending in [false, true] {
            let all = |by| find(&index, "", by, descending, usize::MAX);
            let is_ordered = |ordered: bool, by| assert!(ordered, "{by:?} {descending}");
            let ordered = |a: std::cmp::Ordering| if descending { a.is_ge() } else { a.is_le() };
            is_ordered(all(SortBy::Size).is_sorted_by(|a, b| ordered(info(a).0.size.cmp(&info(b).0.size))), SortBy::Size);
            is_ordered(all(SortBy::Modified).is_sorted_by(|a, b| ordered(info(a).0.modified.cmp(&info(b).0.modified))), SortBy::Modified);
            is_ordered(all(SortBy::Name).is_sorted_by(|a, b| ordered(super::super::names::compare(&info(a).1, &info(b).1))), SortBy::Name);
            for by in [SortBy::Name, SortBy::Path, SortBy::Size, SortBy::Modified, SortBy::Extension] {
                assert_eq!(find(&index, "", by, descending, 7), all(by)[..7], "{by:?} {descending}");
                assert_eq!(all(by).len(), index.len());
            }
        }
        assert_eq!(find(&index, r"src\b", SortBy::Path, false, 9), [r"C:\src\b new folder", r"C:\src\b new folder\in it"]);
    }

    #[test]
    fn a_limit_keeps_the_smallest_of_many_huge_files() {
        let mut index = Index::new(vec![Source { volume: Volume { name: "C:".to_owned(), journal: 0, next: 0 }, tree: sample_tree(&rows()) }], |_, _| false);
        let src = index.find_folder(r"C:\src").unwrap();
        for i in 0..64u64 {
            index.update(9000 + i as u32, &[Link { parent: src, name: &format!("{i:02}.huge") }], (100 - i) << 32, 77, Flags::default());
        }
        for descending in [false, true] {
            assert_eq!(find(&index, ".huge", SortBy::Size, descending, 1), find(&index, ".huge", SortBy::Size, descending, 99)[..1]);
        }
    }

    #[test]
    fn a_pattern_answers_the_same_before_and_after_it_is_sorted_in() {
        let mut index = index();
        let src = index.find_folder(r"C:\src").unwrap();
        for (i, name) in ["ſx", "sx", "ababa", "ΟΣ"].into_iter().enumerate() {
            index.update(9000 + i as u32, &[Link { parent: src, name }], 1, 77, Flags::default());
        }
        let ask = |index: &Index| ["s?", "endwith:aba", "endwith:ba", "diacritics:*ος", "ος"].map(|query| find(index, query, SortBy::Name, false, 9));
        let before = ask(&index);
        let settled = index.settled();
        index.take_settled(settled).unwrap();
        assert_eq!(ask(&index), before);
        assert_eq!(before, [vec![r"C:\src\sx"], vec![r"C:\src\ababa"], vec![r"C:\src\ababa"], vec!["C:\\src\\ΟΣ"], vec!["C:\\src\\ΟΣ"]]);
    }
}

#[cfg(test)]
mod path_tests {
    use std::fs;
    use std::path::MAIN_SEPARATOR_STR;

    use super::super::{Request, Source, Volume};
    use crate::index::{Excluded, Health, Index, Order};
    use crate::scan::{Tree, display_path};

    #[test]
    fn a_folder_inside_another_one_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("inner")).unwrap();
        fs::write(dir.path().join("inner").join("a.txt"), b"a").unwrap();
        let root = display_path(&dir.path().canonicalize().unwrap()).display().to_string();
        let index = crate::index::build::scan(&[root.clone(), format!("{root}{MAIN_SEPARATOR_STR}inner")], &Excluded::default(), |_| true).unwrap();
        let request = Request { query: "a.txt".to_owned(), order: Order::default(), limit: 9 };
        assert_eq!(index.answer(&request, &[Health::Live; 2]).unwrap().total, 1);
    }

    /// Off Windows a volume can be named like a folder, or not at all.
    #[test]
    fn a_volume_is_found_by_its_whole_path() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("Docs").join("new")).unwrap();
        fs::write(dir.path().join("Docs").join("new").join("a.txt"), b"a").unwrap();
        fs::write(dir.path().join("Docs").join("b.txt"), b"b").unwrap();
        let root = display_path(&dir.path().canonicalize().unwrap());
        let last = root.file_name().unwrap().to_str().unwrap();
        for name in [root.to_str().unwrap(), ""] {
            let volume = Volume { name: name.to_owned(), journal: 0, next: 0 };
            let index = Index::new(vec![Source { volume, tree: Tree::scan(&root, |_| true).unwrap() }], |_, _| false);
            let file = dir.path().with_extension("index");
            index.save_as(&Excluded::default(), &file).unwrap();
            let (index, _) = Index::load(fs::File::open(&file).unwrap()).unwrap();
            fs::remove_file(&file).unwrap();
            let found = |query: &str| {
                let request = Request { query: query.replace('|', MAIN_SEPARATOR_STR), order: Order::default(), limit: 100 };
                let rows = index.answer(&request, &[Health::Live]).unwrap().rows;
                let mut paths: Vec<String> = rows.iter().map(|row| row.path.strip_prefix(name).unwrap().replace(MAIN_SEPARATOR_STR, "|")).collect();
                paths.sort();
                paths
            };
            assert_eq!(found(""), ["|", "|Docs", "|Docs|b.txt", "|Docs|new", "|Docs|new|a.txt"]);
            assert_eq!(found("docs|new|"), ["|Docs|new|a.txt"]);
            assert_eq!(found("in:docs"), ["|Docs|b.txt", "|Docs|new", "|Docs|new|a.txt"]);
            assert_eq!(found("docs|*.txt"), ["|Docs|b.txt"]);
            assert_eq!(found(&format!("parent:{name}|docs")), ["|Docs|b.txt", "|Docs|new"]);
            assert_eq!(found(&format!("parent:{name}|")), ["|Docs"]);
            if !name.is_empty() {
                assert_eq!(found(&format!("{last}|docs|n")), ["|Docs|new", "|Docs|new|a.txt"]);
            }
        }
    }
}
