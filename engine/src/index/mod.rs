//! The live index: every file and folder of the chosen drives, small enough to stay in memory.
//!
//! Items are numbered in the order of their names, so whatever a search finds is already sorted. What
//! came since the index was built has its own small part behind that, until [`Index::settle`] sorts it in.

mod answer;
mod build;
mod change;
#[cfg(unix)]
mod dated;
mod excluded;
mod file;
mod folders;
#[cfg(windows)]
mod journal;
#[cfg(windows)]
mod live;
mod names;
#[cfg(windows)]
pub mod pipe;
#[cfg(test)]
mod properties;
mod reread;
mod search;
mod slots;
#[cfg(test)]
mod steps;
#[cfg(windows)]
mod watched;

use std::collections::HashMap;
use std::ops::Range;
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::prelude::*;

use crate::scan::{Flags, NodeId, ROOT, Tree};
use folders::Folders;
use names::{NameId, Names, compare};
pub use excluded::Excluded;
pub use file::FileError;
pub use answer::{Answer, Health, Request, Row};
pub use build::{HelperError, default_file, followed_drives, new_drives, read_drives};
#[cfg(windows)]
pub use build::create;
#[cfg(windows)]
pub use live::{Event, Live};
pub use search::{Found, Order, SortBy};
use slots::Slots;

/// Numbers an item until the next [`Index::settle`].
pub type ItemId = u32;

/// A file's number in its file system, with the volume in the upper bits. It outlives an [`ItemId`].
pub type Slot = u32;

const VOLUME_SHIFT: u32 = 28;
pub const MOST_VOLUMES: usize = 1 << (32 - VOLUME_SHIFT);
/// The parent of a volume's root.
const NO_SLOT: Slot = u32::MAX;
/// Marks an item that is gone, in the bits that [`Flags`] leaves free.
const GONE: Flags = Flags(1 << 15);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Volume {
    /// The path of its root without the separator at the end, such as `C:`, which is also the name of its first item.
    /// So the root of Linux and macOS has an empty one.
    pub name: String,
    /// The file system's change journal and how far it has been read, or 0 where there is none.
    pub journal: u64,
    /// On Linux and macOS, when it was last brought up to date, in nanoseconds since 1970.
    pub next: u64,
}

/// When all volumes were read whole, in nanoseconds since 1970, and how long that took.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reading {
    pub at: u64,
    pub took: u64,
}

impl Volume {
    /// The name to show.
    pub fn label(&self) -> &str {
        if self.name.is_empty() { MAIN_SEPARATOR_STR } else { &self.name }
    }

    /// The number of its root folder, which NTFS gives and we count from 0.
    fn root_number(&self) -> u32 {
        if self.has_journal() { 5 } else { 0 }
    }

    pub fn has_journal(&self) -> bool {
        self.journal != 0
    }

    /// The number of a node, which only a journal needs to be the one in the file system. Otherwise every name has its own.
    fn number(&self, tree: &Tree, id: NodeId) -> u32 {
        if self.has_journal() { tree.record(id) } else { id }
    }
}

/// A finished scan of a whole volume.
pub struct Source {
    pub volume: Volume,
    pub tree: Tree,
}

#[derive(Default)]
struct Columns {
    parents: Vec<Slot>,
    /// `u32::MAX` stands for a size in `large`.
    sizes: Vec<u32>,
    large: HashMap<u32, u64>,
    modified: Vec<u32>,
    flags: Vec<Flags>,
}

/// What is known about an item besides its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub parent: Slot,
    /// Everything inside, for a folder.
    pub size: u64,
    /// Seconds since 1970, or 0 when unknown.
    pub modified: u32,
    pub flags: Flags,
}

impl Columns {
    fn with_capacity(count: usize) -> Columns {
        Columns {
            parents: Vec::with_capacity(count),
            sizes: Vec::with_capacity(count),
            large: HashMap::new(),
            modified: Vec::with_capacity(count),
            flags: Vec::with_capacity(count),
        }
    }

    fn push(&mut self, info: Info) {
        self.parents.push(info.parent);
        self.sizes.push(0);
        self.set_size(self.sizes.len() - 1, info.size);
        self.modified.push(info.modified);
        self.flags.push(info.flags);
    }

    fn size(&self, at: usize) -> u64 {
        match self.sizes[at] {
            u32::MAX => self.large[&(at as u32)],
            size => size.into(),
        }
    }

    fn set_size(&mut self, at: usize, size: u64) {
        if self.sizes[at] == u32::MAX {
            self.large.remove(&(at as u32));
        }
        self.sizes[at] = u32::try_from(size).unwrap_or(u32::MAX);
        if self.sizes[at] == u32::MAX {
            self.large.insert(at as u32, size);
        }
    }

    fn info(&self, at: usize) -> Info {
        Info { parent: self.parents[at], size: self.size(at), modified: self.modified[at], flags: self.flags[at] }
    }
}

fn next_numbering() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

#[derive(Default)]
pub struct Index {
    pub volumes: Vec<Volume>,
    read: Reading,
    /// On Linux and macOS, which folder of the file system each listed one is, in the order of the slots.
    inodes: Vec<(Slot, u64)>,
    names: Names,
    /// The first item with each name, and the number of items at the end.
    first: Vec<ItemId>,
    items: Columns,
    /// The names of the recent items, one each and unsorted.
    recent_names: Names,
    /// The sorted item that each recent one goes in front of.
    places: Vec<ItemId>,
    recent: Columns,
    /// One for each volume.
    slots: Vec<Slots>,
    /// The other names of files that have several.
    second_names: HashMap<Slot, Vec<ItemId>>,
    gone: u32,
    /// Made by the first search that needs it, and dropped when a folder comes, goes or moves.
    folders: OnceLock<Folders>,
    /// Goes up when items get new numbers. No two indexes ever share one, so numbers cannot be mixed up.
    pub numbering: u64,
    /// Goes up with every change.
    pub version: u64,
}

impl Index {
    /// Lists everything in the scans except the folders that `is_excluded` picks by name and path.
    pub fn new(sources: Vec<Source>, is_excluded: impl Fn(&Tree, NodeId) -> bool + Sync) -> Index {
        assert!(sources.len() <= MOST_VOLUMES);
        let kept: Vec<Kept> = sources.par_iter().map(|source| Kept::new(source, &is_excluded)).collect();
        let mut entries: Vec<(&str, u32, NodeId)> = Vec::with_capacity(kept.iter().map(|k| k.count).sum());
        for (at, (source, kept)) in sources.iter().zip(&kept).enumerate() {
            let name = |id| if id == ROOT { source.volume.name.as_str() } else { source.tree.name(id) };
            entries.extend(source.tree.ids().filter(|&id| kept.has(id)).map(|id| (name(id), at as u32, id)));
        }
        entries.par_sort_unstable_by(|a, b| compare(a.0, b.0).then_with(|| (a.1, a.2).cmp(&(b.1, b.2))));

        let mut index = Index { items: Columns::with_capacity(entries.len()), numbering: next_numbering(), ..Index::default() };
        let distinct = || entries.chunk_by(|a, b| a.0 == b.0);
        index.names = Names::new(distinct().map(|same| same[0].0), distinct().map(|same| same[0].0.len() + 1).sum::<usize>() + 1);
        index.first = Vec::with_capacity(index.names.count as usize + 1);
        index.first.push(0);
        index.first.extend(distinct().scan(0, |end, same| {
            *end += same.len() as u32;
            Some(*end)
        }));
        let mut numbered: Vec<Vec<(u32, ItemId)>> = kept.iter().map(|k| Vec::with_capacity(k.count)).collect();
        for (item, &(_, at, id)) in entries.iter().enumerate() {
            let (Source { tree, volume }, base) = (&sources[at as usize], at << VOLUME_SHIFT);
            let node = tree.info(id);
            let parent = tree.parent(id).map_or(NO_SLOT, |up| base | volume.number(tree, up));
            index.items.push(Info { parent, size: kept[at as usize].sizes[id as usize], modified: node.modified, flags: node.flags });
            numbered[at as usize].push((volume.number(tree, id), item as ItemId));
        }
        drop(entries);
        for (at, mut numbers) in numbered.into_iter().enumerate() {
            numbers.par_sort_unstable();
            let volume = (at as u32) << VOLUME_SHIFT;
            for same in numbers.chunk_by(|a, b| a.0 == b.0).filter(|same| same.len() > 1) {
                index.second_names.insert(volume | same[0].0, same[1..].iter().map(|&(_, item)| item).collect());
            }
            numbers.dedup_by_key(|&mut (number, _)| number);
            index.slots.push(Slots::new(numbers.iter().copied(), numbers.len()));
        }
        index.volumes = sources.into_iter().map(|source| source.volume).collect();
        index
    }

    fn folders(&self) -> &Folders {
        self.folders.get_or_init(|| Folders::new(self))
    }

    /// How many files and folders there are.
    pub fn len(&self) -> usize {
        self.items.flags.len() + self.recent.flags.len() - self.gone as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The number of sorted items, after which the recent ones begin.
    fn sorted_len(&self) -> u32 {
        self.items.flags.len() as u32
    }

    fn all_ids(&self) -> Range<ItemId> {
        0..self.sorted_len() + self.recent.flags.len() as u32
    }

    fn column(&self, id: ItemId) -> (&Columns, usize) {
        match id.checked_sub(self.sorted_len()) {
            None => (&self.items, id as usize),
            Some(at) => (&self.recent, at as usize),
        }
    }

    fn column_mut(&mut self, id: ItemId) -> (&mut Columns, usize) {
        match id.checked_sub(self.sorted_len()) {
            None => (&mut self.items, id as usize),
            Some(at) => (&mut self.recent, at as usize),
        }
    }

    pub fn info(&self, id: ItemId) -> Info {
        let (columns, at) = self.column(id);
        columns.info(at)
    }

    pub fn flags(&self, id: ItemId) -> Flags {
        let (columns, at) = self.column(id);
        columns.flags[at]
    }

    pub fn is_dir(&self, id: ItemId) -> bool {
        self.flags(id).has(Flags::DIR)
    }

    fn is_gone(&self, id: ItemId) -> bool {
        self.flags(id).has(GONE)
    }

    fn parent_slot(&self, id: ItemId) -> Slot {
        let (columns, at) = self.column(id);
        columns.parents[at]
    }

    pub fn parent(&self, id: ItemId) -> Option<ItemId> {
        self.item_at(self.parent_slot(id))
    }

    /// The item with this number in the file system. A file with several names has several items, and this is one.
    pub fn item_at(&self, slot: Slot) -> Option<ItemId> {
        self.slots.get((slot >> VOLUME_SHIFT) as usize)?.get(slot & ((1 << VOLUME_SHIFT) - 1)).filter(|&id| !self.is_gone(id))
    }

    fn name_id(&self, id: ItemId) -> NameId {
        self.first.partition_point(|&first| first <= id) as NameId - 1
    }

    pub fn name(&self, id: ItemId) -> &str {
        match id.checked_sub(self.sorted_len()) {
            None => self.names.get(self.name_id(id)),
            Some(at) => self.recent_names.get(at),
        }
    }

    /// The folders above an item, from the inside out.
    pub fn ancestors(&self, id: ItemId) -> impl Iterator<Item = ItemId> {
        // A drive has no deeper folders, and a damaged index must not loop.
        const DEEPEST: usize = 20_000;
        std::iter::successors(self.parent(id), |&up| self.parent(up)).take(DEEPEST)
    }

    /// The path of the folder that holds an item, or nothing for a drive.
    pub fn folder(&self, id: ItemId) -> String {
        let mut parts: Vec<&str> = self.ancestors(id).map(|up| self.name(up)).collect();
        if parts.len() == 1 {
            // `C:` alone would mean the current folder on that drive.
            return format!("{}{MAIN_SEPARATOR}", parts[0]);
        }
        parts.reverse();
        parts.join(MAIN_SEPARATOR_STR)
    }

    pub fn path(&self, id: ItemId) -> String {
        let mut path = self.folder(id);
        if !path.is_empty() && !path.ends_with(MAIN_SEPARATOR) {
            path.push(MAIN_SEPARATOR);
        }
        path.push_str(self.name(id));
        if self.parent_slot(id) == NO_SLOT {
            path.push(MAIN_SEPARATOR);
        }
        path
    }

    /// Bytes of memory the index takes, for measurements.
    pub fn memory(&self) -> usize {
        let columns = |c: &Columns| (c.parents.capacity() + c.sizes.capacity() + c.modified.capacity()) * 4 + c.flags.capacity() * 2 + c.large.capacity() * 17;
        let names = |n: &Names| n.text.capacity() + n.blocks.capacity() * 4;
        columns(&self.items)
            + columns(&self.recent)
            + names(&self.names)
            + names(&self.recent_names)
            + (self.first.capacity() + self.places.capacity()) * 4
            + self.slots.iter().map(Slots::memory).sum::<usize>()
            + self.folders.get().map_or(0, Folders::memory)
            + self.second_names.values().map(|v| v.capacity() * 4 + 33).sum::<usize>()
    }
}

/// Which nodes of a scan are listed, and how much is in them without the rest.
struct Kept {
    is_kept: Vec<bool>,
    sizes: Vec<u64>,
    count: usize,
}

impl Kept {
    fn new(Source { tree, volume }: &Source, is_excluded: &(impl Fn(&Tree, NodeId) -> bool + Sync)) -> Kept {
        let mut kept = Kept { is_kept: vec![false; tree.ids().len()], sizes: vec![0; tree.ids().len()], count: 0 };
        // A folder comes before everything inside it.
        for id in tree.ids() {
            let is_inside = tree.parent(id).is_none_or(|up| kept.has(up));
            // The scanner makes up folders for lost files and for what NTFS keeps for itself.
            let is_real = (tree.record(id) | volume.number(tree, id)) >> VOLUME_SHIFT == 0;
            kept.is_kept[id as usize] = is_inside && is_real && (id == ROOT || !is_excluded(tree, id));
            kept.count += usize::from(kept.has(id));
        }
        for id in tree.ids().rev().filter(|&id| kept.is_kept[id as usize]) {
            if !tree.is_dir(id) {
                kept.sizes[id as usize] = tree.size(id);
            }
            if let Some(up) = tree.parent(id) {
                kept.sizes[up as usize] += kept.sizes[id as usize];
            }
        }
        kept
    }

    fn has(&self, id: NodeId) -> bool {
        self.is_kept[id as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::change::Link;
    use super::*;
    use crate::import::sample_tree;

    fn index(rows: &str, excluded: &str) -> Index {
        let volume = Volume { name: "C:".to_owned(), journal: 0, next: 0 };
        Index::new(vec![Source { volume, tree: sample_tree(rows) }], |tree, id| tree.name(id) == excluded)
    }

    fn as_on_windows(index: &Index, id: ItemId) -> String {
        index.path(id).replace(MAIN_SEPARATOR, "\\")
    }

    /// Every item as the disk would show it, in the index's order.
    fn listed(index: &Index) -> Vec<(String, u64)> {
        let mut ids: Vec<ItemId> = index.all_ids().filter(|&id| !index.is_gone(id)).collect();
        let recent = ids.partition_point(|&id| id < index.sorted_len());
        index.sort_recent(&mut ids[recent..]);
        assert_eq!(ids.len(), index.len());
        ids.iter().map(|&id| (as_on_windows(index, id), index.info(id).size)).collect()
    }

    fn slot(index: &Index, path: &str) -> Slot {
        let id = index.all_ids().find(|&id| !index.is_gone(id) && as_on_windows(index, id) == path).unwrap();
        (0..1000).find(|&slot| index.items_at(slot).contains(&id)).unwrap()
    }

    #[test]
    fn lists_names_in_order_with_their_paths_and_sizes() {
        let index = index("\"C:\\b\\x10\",5,0,,32,0,0\n\"C:\\b\\x9\",5000000000,0,,32,0,0\n\"C:\\a\\x9\",1,0,,32,0,0\n\"C:\\no\\y\",9,0,,32,0,0", "no");
        let expected = [(r"C:\a", 1), (r"C:\b", 5_000_000_005), (r"C:\", 5_000_000_006), (r"C:\a\x9", 1), (r"C:\b\x9", 5_000_000_000), (r"C:\b\x10", 5)];
        let mut found = listed(&index);
        found[3..5].sort();
        assert_eq!(found, expected.map(|(path, size)| (path.to_owned(), size)));
    }

    #[test]
    fn changes_keep_paths_and_totals_right_before_and_after_settling() {
        let mut index = index("\"C:\\a\\in\\1.txt\",10,0,,32,0,0\n\"C:\\a\\2.txt\",20,0,,32,0,0\n\"C:\\b\\3.txt\",40,0,,32,0,0", "");
        let (a, b, inner) = (slot(&index, r"C:\a"), slot(&index, r"C:\b"), slot(&index, r"C:\a\in"));
        let (one, two, three) = (slot(&index, r"C:\a\in\1.txt"), slot(&index, r"C:\a\2.txt"), slot(&index, r"C:\b\3.txt"));
        let file = |index: &mut Index, slot, links: &[Link], size| index.update(slot, links, size, 7, Flags::ARCHIVE);
        // A folder moves with its contents, a file grows, gets a second name, and new ones come.
        index.update(inner, &[Link { parent: b, name: "moved" }], 0, 7, Flags::DIR);
        file(&mut index, one, &[Link { parent: inner, name: "1.txt" }], 11);
        file(&mut index, two, &[Link { parent: a, name: "2.txt" }, Link { parent: inner, name: "2.txt" }], 20);
        file(&mut index, 900, &[Link { parent: inner, name: "0.txt" }], 5_000_000_000);
        file(&mut index, 901, &[Link { parent: b, name: "zz" }], 3);
        file(&mut index, 901, &[], 0);
        let expected = [
            (r"C:\b\moved\0.txt", 5_000_000_000),
            (r"C:\b\moved\1.txt", 11),
            (r"C:\a\2.txt", 20),
            (r"C:\b\moved\2.txt", 20),
            (r"C:\b\3.txt", 40),
            (r"C:\a", 20),
            (r"C:\b", 5_000_000_071),
            (r"C:\", 5_000_000_091),
            (r"C:\b\moved", 5_000_000_031),
        ];
        let sorted = |mut all: Vec<(String, u64)>| { all.sort(); all };
        let expected = sorted(expected.map(|(path, size)| (path.to_owned(), size)).to_vec());
        assert_eq!(sorted(listed(&index)), expected);
        index.settle();
        assert_eq!(sorted(listed(&index)), expected);
        assert_eq!(listed(&index).iter().map(|(path, _)| path.rsplit('\\').next().unwrap()).collect::<Vec<_>>(), ["0.txt", "1.txt", "2.txt", "2.txt", "3.txt", "a", "b", "", "moved"]);
        assert_eq!((index.names.count, index.items_at(two).len(), index.recent.flags.len()), (8, 2, 0));

        // The folder leaves the listed part of the drive, and its contents with it.
        index.update(b, &[], 0, 0, Flags::DIR);
        index.remove_inside(&[b]);
        let expected = sorted([(r"C:\", 20), (r"C:\a", 20), (r"C:\a\2.txt", 20)].map(|(path, size)| (path.to_owned(), size)).to_vec());
        assert_eq!(sorted(listed(&index)), expected);
        index.settle();
        assert_eq!(sorted(listed(&index)), expected);
        assert_eq!((index.item_at(three), index.item_at(inner)), (None, None));
    }
}
