//! Follows a drive that keeps no change journal. The system tells which folders changed while this runs,
//! and those are listed again at once. It does not tell everything: on ReFS, a file that is deleted while
//! some program has it open goes silently. So the whole drive is read again now and then while someone looks.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use notify::event::{EventKind, ModifyKind};
use notify::{Config, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use rayon::prelude::*;

use super::change::Link;
use super::journal::Lost;
use super::live::Live;
use super::{Index, ItemId, Slot, VOLUME_SHIFT};
use crate::scan::{Flags, NodeId, ROOT, ScanOptions, Tree};

/// How long the system's word is taken for how the drive is.
const TRUST: Duration = Duration::from_secs(10);
/// Reading the drive again takes at most one part in this many of the time.
const REST: u32 = 20;

/// What to look at in a folder.
#[derive(Default)]
struct Plan {
    /// Something in it came, went or changed.
    is_changed: bool,
    /// It may be another folder than before, so everything in it is read.
    is_new: bool,
    inside: HashMap<String, Plan>,
}

impl Plan {
    /// The plan for the folder at `path` below this one.
    fn at(&mut self, path: &Path) -> &mut Plan {
        path.iter().fold(self, |plan, name| plan.inside.entry(name.to_string_lossy().into_owned()).or_default())
    }

    fn is_empty(&self) -> bool {
        !self.is_changed && !self.is_new && self.inside.is_empty()
    }
}

/// What the system told since the last look.
#[derive(Default)]
struct News {
    plan: Plan,
    /// There were too many changes to tell of each.
    is_behind: bool,
    /// Nothing more will come.
    is_over: bool,
}

impl News {
    fn add(&mut self, root: &Path, event: notify::Result<notify::Event>) {
        let Ok(event) = event else {
            self.is_over = true;
            return;
        };
        self.is_behind |= event.need_rescan();
        // A folder that only changed still holds the same.
        let is_same = matches!(event.kind, EventKind::Modify(kind) if !matches!(kind, ModifyKind::Name(_)));
        for path in event.paths.iter().filter_map(|path| path.strip_prefix(root).ok()) {
            match path.parent() {
                Some(folder) => {
                    self.plan.at(folder).is_changed = true;
                    if !is_same {
                        self.plan.at(path).is_new = true;
                    }
                }
                None => self.is_over |= event.kind.is_remove(),
            }
        }
    }
}

pub struct Watched {
    _watcher: RecommendedWatcher,
    news: Arc<Mutex<News>>,
    is_behind: bool,
    /// When the whole drive was read last, and how long that took.
    read: Option<(Instant, Duration)>,
    last_number: u32,
}

/// A listed folder that is looked at, and what a scan found in it.
struct Folder {
    slot: Slot,
    plan: Plan,
    seen: Option<Seen>,
}

#[derive(Clone)]
struct Seen {
    tree: Arc<Tree>,
    node: NodeId,
    /// The tree also has what is in the folders below.
    is_whole: bool,
}

struct Update {
    slot: Slot,
    parent: Slot,
    name: String,
    size: u64,
    modified: u32,
    flags: Flags,
}

/// What one look at some folders found.
#[derive(Default)]
struct Found {
    gone: Vec<Slot>,
    updates: Vec<Update>,
    inner: Vec<Folder>,
}

impl Watched {
    /// `None` when nobody can tell what happens on the drive, because it is away.
    pub fn open(drive: &str) -> Option<Watched> {
        let root = PathBuf::from(format!("{drive}\\"));
        let news = Arc::new(Mutex::new(News::default()));
        let (told, below) = (news.clone(), root.clone());
        let on_event = move |event| told.lock().unwrap_or_else(PoisonError::into_inner).add(&below, event);
        let config = Config::default().with_event_kinds(EventKindMask::CORE).with_follow_symlinks(false);
        let mut watcher = RecommendedWatcher::new(on_event, config).ok()?;
        watcher.watch(&root, RecursiveMode::Recursive).ok()?;
        Some(Watched { _watcher: watcher, news, is_behind: false, read: None, last_number: 0 })
    }

    /// Takes in everything that happened up to now.
    pub fn follow(&mut self, live: &Live, volume: u32) -> Result<(), Lost> {
        let news = std::mem::take(&mut *self.news.lock().unwrap_or_else(PoisonError::into_inner));
        if news.is_over {
            return Err(Lost::Away);
        }
        self.is_behind |= news.is_behind;
        let is_due = self.read.is_none_or(|(at, took)| {
            let rest = if self.is_behind { Duration::ZERO } else { TRUST };
            live.is_wanted() && at.elapsed() >= rest.max(took * REST)
        });
        if !is_due {
            return self.look(live, volume, news.plan);
        }
        let started = Instant::now();
        self.look(live, volume, Plan { is_new: true, ..Plan::default() })?;
        self.is_behind = false;
        self.read = Some((Instant::now(), started.elapsed()));
        Ok(())
    }

    /// Goes from the root down, one level of folders at a time.
    fn look(&mut self, live: &Live, volume: u32, plan: Plan) -> Result<(), Lost> {
        let mut folders = vec![Folder { slot: volume << VOLUME_SHIFT, plan, seen: None }];
        let mut is_root = true;
        while !folders.is_empty() {
            let is_listed = |folder: &mut Folder| {
                if folder.seen.is_none() && (folder.plan.is_new || folder.plan.is_changed) {
                    folder.seen = list(live, folder.slot, folder.plan.is_new);
                    return folder.seen.is_some();
                }
                true
            };
            let are_all_listed = folders.par_iter_mut().map(is_listed).reduce(|| true, |a, b| a && b);
            if live.is_stopped() {
                break;
            }
            // Another folder can be gone by now, which the next news tell.
            if is_root && !are_all_listed {
                return Err(Lost::Away);
            }
            is_root = false;
            let found = self.compare(live, &live.read(), folders);
            let is_folder = |index: &Index, slot| index.item_at(slot).is_some_and(|id| index.is_dir(id));
            let left: Vec<Slot> = { let index = live.read(); found.gone.iter().copied().filter(|&slot| is_folder(&index, slot)).collect() };
            live.in_steps(&found.gone, |index, &slot| index.update(slot, &[], 0, 0, Flags::default()));
            // Before anything new can get the number of a folder that went, and with it what was inside.
            live.remove_inside(&left);
            live.in_steps(&found.updates, |index, new| index.update(new.slot, &[Link { parent: new.parent, name: &new.name }], new.size, new.modified, new.flags));
            folders = found.inner;
        }
        Ok(())
    }

    /// Finds what is listed differently than it was seen.
    fn compare(&mut self, live: &Live, index: &Index, folders: Vec<Folder>) -> Found {
        let mut found = Found::default();
        let mut listed = by_folder(index, &folders);
        for Folder { slot: parent, mut plan, seen } in folders {
            let mut listed = listed.remove(&parent).unwrap_or_default();
            let Some(Seen { tree, node, is_whole }) = seen.filter(|seen| !seen.tree.is_unreadable(seen.node)) else {
                for (name, plan) in plan.inside {
                    if let Some(&(slot, _)) = listed.get(name.as_str()).filter(|(_, id)| is_entered(index.flags(*id))) {
                        found.inner.push(Folder { slot, plan, seen: None });
                    }
                }
                continue;
            };
            let path = index.item_at(parent).map(|id| index.path(id)).unwrap_or_default();
            for id in tree.children(node) {
                let (name, seen) = (tree.name(id), tree.info(id));
                if live.excluded.has(name, seen.flags, || path.clone()) {
                    continue;
                }
                let is_dir = seen.flags.has(Flags::DIR);
                let known = listed.remove(name);
                let same = known.filter(|(_, id)| (index.is_dir(*id), is_entered(index.flags(*id))) == (is_dir, is_entered(seen.flags)));
                found.gone.extend(known.filter(|_| same.is_none()).map(|(slot, _)| slot));
                let slot = same.map_or_else(|| self.new_slot(index, parent), |(slot, _)| slot);
                // Which name of a file comes first is chance, and only opening a folder tells whether it can be read.
                let kept = if is_whole { 0 } else { same.map_or(0, |(_, id)| index.flags(id).0 & Flags::UNREADABLE.0) };
                let flags = Flags(seen.flags.0 & !Flags::HARD_LINK.0 | kept);
                let is_known = same.is_some_and(|(_, id)| {
                    let info = index.info(id);
                    (info.modified, info.flags) == (seen.modified, flags) && (is_dir || info.size == seen.size)
                });
                if !is_known {
                    found.updates.push(Update { slot, parent, name: name.to_owned(), size: if is_dir { 0 } else { seen.size }, modified: seen.modified, flags });
                }
                if !is_entered(seen.flags) {
                    continue;
                }
                let mut plan = plan.inside.remove(name).unwrap_or_default();
                plan.is_new |= same.is_none();
                let seen = is_whole.then(|| Seen { tree: tree.clone(), node: id, is_whole });
                if seen.is_some() || !plan.is_empty() {
                    found.inner.push(Folder { slot, plan, seen });
                }
            }
            found.gone.extend(listed.into_values().map(|(slot, _)| slot));
        }
        found
    }

    /// A number that nothing on the volume of `near` has.
    fn new_slot(&mut self, index: &Index, near: Slot) -> Slot {
        // The very last number of the last volume stands for none.
        const NUMBERS: u32 = (1 << VOLUME_SHIFT) - 1;
        let volume = near >> VOLUME_SHIFT << VOLUME_SHIFT;
        loop {
            self.last_number = (self.last_number + 1) % NUMBERS;
            if index.item_at(volume | self.last_number).is_none() {
                return volume | self.last_number;
            }
        }
    }
}

/// Whether what is in a folder belongs to it, which is not so for a link to another one.
fn is_entered(flags: Flags) -> bool {
    flags.has(Flags::DIR) && !flags.has(Flags::LINK)
}

/// Reads one listed folder, `is_whole` with everything below. `None` when that is not possible now.
fn list(live: &Live, slot: Slot, is_whole: bool) -> Option<Seen> {
    let path = {
        let index = live.read();
        index.path(index.item_at(slot)?)
    };
    let options = ScanOptions { threads: usize::from(!is_whole), exclude: if is_whole { live.excluded.paths() } else { Vec::new() }, raw: false, is_shallow: !is_whole };
    let tree = Tree::scan_with(Path::new(&path), &options, |_| !live.is_stopped()).ok()?;
    Some(Seen { tree: Arc::new(tree), node: ROOT, is_whole })
}

/// What the index lists in each of the folders, by name.
fn by_folder<'a>(index: &'a Index, folders: &[Folder]) -> HashMap<Slot, HashMap<&'a str, (Slot, ItemId)>> {
    let Some(volume) = folders.first().map(|folder| folder.slot >> VOLUME_SHIFT) else { return HashMap::new() };
    let items: HashSet<ItemId> = index.right_inside(&folders.iter().map(|folder| folder.slot).collect()).into_iter().collect();
    let mut by_folder: HashMap<Slot, HashMap<&str, (Slot, ItemId)>> = HashMap::new();
    for (id, slot) in index.slots[volume as usize].pairs(|id| items.contains(&id), volume << VOLUME_SHIFT) {
        by_folder.entry(index.parent_slot(id)).or_default().insert(index.name(id), (slot, id));
    }
    by_folder
}
