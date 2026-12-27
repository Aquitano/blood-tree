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

use super::journal::Lost;
use super::live::Live;
use super::reread::{Folder, Numbers, is_entered};
use super::{Index, ItemId, Slot, VOLUME_SHIFT};
use crate::scan::{Flags, Tree};

/// How long the system's word is taken for how the drive is.
const TRUST: Duration = Duration::from_secs(10);
/// Reading the drive again takes at most one part in this many of the time.
const REST: u32 = 20;

/// What the system told since the last look. The paths start below the drive.
#[derive(Default)]
struct News {
    /// Folders in which something came, went or changed.
    changed: HashSet<PathBuf>,
    /// What may be another folder than before, so everything in it is read.
    new: HashSet<PathBuf>,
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
            let Some(folder) = path.parent() else {
                self.is_over |= event.kind.is_remove();
                continue;
            };
            if !self.changed.contains(folder) {
                self.changed.insert(folder.to_owned());
            }
            if !is_same {
                self.new.insert(path.to_owned());
            }
        }
    }

    /// The listed folders to look at. What is not listed yet comes up when the folder it is in is read.
    fn folders(&self, index: &Index, root: Slot) -> Vec<Folder> {
        if self.changed.is_empty() {
            return Vec::new();
        }
        let listed = index.slots[(root >> VOLUME_SHIFT) as usize].pairs(|id| is_entered(index.flags(id)), root);
        let mut listed: Vec<(Slot, ItemId, Slot)> = listed.into_iter().map(|(id, slot)| (index.parent_slot(id), id, slot)).collect();
        listed.par_sort_unstable();
        let inside = |folder: Slot| listed[listed.partition_point(|one| one.0 < folder)..].iter().take_while(move |one| one.0 == folder);
        // Looking up names takes the most time, so only the folders on the way get theirs.
        let mut by_name: HashMap<Slot, HashMap<&str, Slot>> = HashMap::new();
        let mut find = |path: &Path| {
            path.iter().try_fold(root, |above, name| {
                let names = by_name.entry(above).or_insert_with(|| inside(above).map(|&(_, id, slot)| (index.name(id), slot)).collect());
                names.get(&*name.to_string_lossy()).copied()
            })
        };

        let whole: HashMap<&Path, Slot> = self.new.iter().filter_map(|path| Some((path.as_path(), find(path)?))).collect();
        let is_inside_whole = |path: &Path| path.ancestors().skip(1).any(|above| whole.contains_key(above));
        let alone = self.changed.iter().filter(|path| !whole.contains_key(path.as_path()) && !is_inside_whole(path));
        let alone = alone.filter_map(|path| Some(Folder { slot: find(path)?, is_whole: false }));
        let whole = whole.iter().filter(|(path, _)| !is_inside_whole(path)).map(|(_, &slot)| Folder { slot, is_whole: true });
        whole.chain(alone).collect()
    }
}

pub struct Watched {
    _watcher: RecommendedWatcher,
    news: Arc<Mutex<News>>,
    is_behind: bool,
    /// When the whole drive was read last, and how long that took.
    read: Option<(Instant, Duration)>,
    numbers: Numbers,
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
        Some(Watched { _watcher: watcher, news, is_behind: false, read: None, numbers: Numbers::default() })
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
        let root = volume << VOLUME_SHIFT;
        if !is_due {
            let folders = news.folders(&live.read(), root);
            return self.look(live, root, folders);
        }
        let started = Instant::now();
        self.look(live, root, vec![Folder { slot: root, is_whole: true }])?;
        self.is_behind = false;
        self.read = Some((Instant::now(), started.elapsed()));
        Ok(())
    }

    /// Makes the index say what is in the folders, and then in the new ones that were found there.
    fn look(&mut self, live: &Live, root: Slot, mut folders: Vec<Folder>) -> Result<(), Lost> {
        // Something may be listed at any depth below a folder that is read whole, but nothing in a new one.
        let mut is_all_known = folders.iter().any(|folder| folder.is_whole);
        while !folders.is_empty() {
            let trees: Vec<Option<Tree>> = folders.par_iter().map(|folder| read(live, folder)).collect();
            if live.is_stopped() {
                break;
            }
            // Another folder can be gone by now, which the next news tell.
            if folders.iter().zip(&trees).any(|(folder, tree)| folder.slot == root && tree.is_none()) {
                return Err(Lost::Away);
            }
            let read: Vec<(Folder, Tree)> = folders.into_iter().zip(trees).filter_map(|(folder, tree)| Some((folder, tree?))).collect();
            let within = (!is_all_known).then(|| read.iter().map(|(folder, _)| folder.slot).collect());
            let found = self.numbers.compare(&live.read(), &live.excluded, root, &read, within.as_ref());
            is_all_known = false;
            live.in_steps(&found.gone, |index, &slot| index.update(slot, &[], 0, 0, Flags::default()));
            // Before anything new can get the number of a folder that went, and with it what was inside.
            live.remove_inside(&found.gone_folders);
            live.in_steps(&found.updates, |index, update| update.apply(index));
            folders = found.new;
        }
        Ok(())
    }
}

fn read(live: &Live, folder: &Folder) -> Option<Tree> {
    let path = {
        let index = live.read();
        index.path(index.item_at(folder.slot)?)
    };
    folder.read(&path, || live.excluded.scan_options(), || live.is_stopped())
}
