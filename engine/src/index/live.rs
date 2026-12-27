//! Builds the index, loads it, and follows the drives.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, TryLockError};
use std::time::Duration;

use rayon::prelude::*;

use super::change::Link;
use super::journal::{Change, Journal, Lost, Seen};
use super::pipe::{self, HelperError};
use super::{Excluded, FileError, Index, ItemId, MOST_VOLUMES, Slot, Source, VOLUME_SHIFT, Volume};
use crate::scan::{Flags, Method, Progress, ROOT, ScanError, ScanOptions, Tree};
use crate::volumes::{VolumeKind, volumes};

/// How long changes are collected before the changed files are looked at. Many files that come do not live longer.
const PAUSE: Duration = Duration::from_millis(400);
/// The same while nobody looks, which spares a file that is written all the time from being opened again and again.
const LONG_PAUSE: Duration = Duration::from_secs(5);
/// How long someone who asks waits for the latest changes.
const LONGEST_WAIT: Duration = Duration::from_millis(500);
/// Files changed under one lock, so that a search never waits long.
const FILES_PER_LOCK: usize = 256;
/// Windows keeps 32 MB of changes unless told otherwise. A new file is written well before they run out.
const JOURNAL_BYTES_PER_SAVE: u64 = 8 << 20;
/// The part of a file's number in the journal that is not its sequence.
const FILE_NUMBER: u64 = (1 << 48) - 1;

/// The drives that can be followed: built-in NTFS ones.
pub fn followed_drives() -> Vec<String> {
    let is_followed = |v: &crate::volumes::Volume| v.file_system == "NTFS" && v.kind == VolumeKind::Fixed;
    let name = |v: crate::volumes::Volume| v.root.to_string_lossy().trim_end_matches('\\').to_owned();
    volumes().into_iter().filter(is_followed).map(name).filter(|drive| Journal::open(drive).is_some_and(|j| j.end().is_some())).collect()
}

impl Volume {
    /// The drive `name` with everything up to now taken as read. `None` when it keeps no journal.
    pub fn at_end(name: String) -> Option<Volume> {
        let (journal, next) = Journal::open(&name)?.end()?;
        Some(Volume { name, journal, next })
    }
}

/// Reads whole drives into a new index. This takes seconds for an administrator and minutes for others.
pub fn scan(drives: &[String], excluded: &Excluded, mut on_progress: impl FnMut(Progress) -> bool) -> Result<Index, ScanError> {
    let mut sources = Vec::new();
    let mut before = Progress::default();
    for drive in drives {
        let root = PathBuf::from(format!("{drive}\\"));
        // What changes during the scan is read again from the journal.
        let volume = Volume::at_end(drive.clone()).ok_or_else(|| ScanError::Unreadable(root.clone()))?;
        // Listing a folder by folder is slow, so the ones that are left out by their path are not even opened.
        let exclude = excluded.folders.iter().filter(|folder| folder.contains('\\')).map(PathBuf::from).collect();
        let mut last = Progress::default();
        let tree = Tree::scan_with(&root, &ScanOptions { exclude, ..ScanOptions::default() }, |p| {
            last = p;
            on_progress(Progress { files: before.files + p.files, dirs: before.dirs + p.dirs, allocated: before.allocated + p.allocated, total: before.total + p.total })
        })?;
        if !tree.has_records() {
            return Err(ScanError::Unreadable(root));
        }
        before = Progress { files: before.files + last.files, dirs: before.dirs + last.dirs, allocated: before.allocated + last.allocated, total: before.total + last.total };
        sources.push(Source { volume, tree });
    }
    Ok(Index::new(sources, |tree, id| {
        excluded.has(tree.name(id), tree.info(id).flags, || tree.parent(id).map_or_else(String::new, |up| tree.path(up).display().to_string()))
    }))
}

/// Scans the drives into an index that [`Live::save`] will keep in `file`. Asks for administrator rights when those make it
/// faster, unless `without_admin` says to take the slow way.
pub fn create(file: &Path, drives: &[String], excluded: &Excluded, without_admin: bool, on_progress: impl FnMut(Progress) -> bool) -> Result<Live, HelperError> {
    let is_wanted = |drive: &&String| !excluded.folders.iter().any(|folder| folder.trim_end_matches('\\').eq_ignore_ascii_case(drive));
    let drives: Vec<String> = drives.iter().filter(is_wanted).cloned().collect();
    if drives.is_empty() {
        return Err(HelperError::Failed("Every drive is left out, so there is nothing to list".to_owned()));
    }
    if drives.len() > MOST_VOLUMES {
        return Err(HelperError::Failed(format!("The index holds up to {MOST_VOLUMES} drives, and these are {}. Leave some out, such as {}\\", drives.len(), drives[drives.len() - 1])));
    }
    let index = if without_admin || is_fast(&drives) {
        scan(&drives, excluded, on_progress).map_err(|error| HelperError::Failed(error.to_string()))?
    } else {
        pipe::scan_as_admin(&drives, excluded, on_progress)?
    };
    Ok(Live::new(index, excluded.clone(), file.to_owned()))
}

/// Where the index of this user is kept.
pub fn default_file() -> Option<PathBuf> {
    let kept = std::env::var_os("BLOOD_TREE_INDEX").map(PathBuf::from);
    kept.or_else(|| Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("blood-tree").join("live.index")))
}

/// Whether a scan of these drives by this process would read the file tables, which takes seconds.
fn is_fast(drives: &[String]) -> bool {
    volumes().iter().filter(|v| drives.iter().any(|drive| v.root == Path::new(&format!("{drive}\\")))).all(|v| !v.is_faster_as_admin)
}

/// How a drive is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Live,
    /// Unplugged or locked. What was on it stays listed.
    Away,
    /// Too much changed while nobody watched, so only a new scan can tell what is on it.
    Outdated,
}

/// What [`Live::follow`] tells.
pub enum Event {
    /// Something came, went or changed, or a drive is doing differently.
    Changed,
    /// The journal no longer reaches back far enough, so what a drive holds has to be read again.
    Outdated,
    /// Every item has a new number, which `new_ids` lists by the old one. `u32::MAX` stands for one that is gone.
    Renumbered { from: u64, to: u64, new_ids: Vec<ItemId> },
}

/// An index that follows its drives.
pub struct Live {
    index: RwLock<Index>,
    pub excluded: Excluded,
    file: PathBuf,
    health: Mutex<Vec<Health>>,
    is_stopped: AtomicBool,
    is_watched: AtomicBool,
    /// Held while changes are taken in, which must not be saved half done.
    taking_in: Mutex<()>,
    /// Wakes the follower early, and those who wait for it.
    rounds: (Mutex<Rounds>, Condvar),
}

/// Counts how often someone wanted the latest changes, and how many of those wishes are fulfilled.
#[derive(Default)]
struct Rounds {
    asked: u64,
    done: u64,
}

impl Live {
    /// `file` is where the index is kept.
    pub fn new(index: Index, excluded: Excluded, file: PathBuf) -> Live {
        let health = vec![Health::Live; index.volumes.len()];
        Live { index: RwLock::new(index), excluded, file, health: Mutex::new(health), is_stopped: AtomicBool::new(false), is_watched: AtomicBool::new(false), taking_in: Mutex::new(()), rounds: Default::default() }
    }

    pub fn open(file: &Path) -> Result<Live, FileError> {
        let (index, excluded) = Index::load(File::open(file)?)?;
        Ok(Live::new(index, excluded, file.to_owned()))
    }

    pub fn read(&self) -> RwLockReadGuard<'_, Index> {
        self.index.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until nobody reads instead of queueing, because a queued change would also hold up everyone
    /// who comes to read, such as the window during a long search.
    fn change<T>(&self, work: impl FnOnce(&mut Index) -> T) -> T {
        loop {
            match self.index.try_write() {
                Ok(mut index) => return work(&mut index),
                Err(TryLockError::Poisoned(index)) => return work(&mut index.into_inner()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// Sorts in what is new. Searches go on meanwhile and only wait for the last few milliseconds.
    fn settle(&self) -> Event {
        loop {
            let settled = self.read().settled();
            let renumbered = self.change(|index| {
                let from = index.numbering;
                let new_ids = index.take_settled(settled)?;
                Some(Event::Renumbered { from, to: index.numbering, new_ids })
            });
            if let Some(renumbered) = renumbered {
                return renumbered;
            }
        }
    }

    pub fn health(&self) -> Vec<Health> {
        self.health.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Follows the drives until [`Live::stop`].
    pub fn follow(&self, on_event: impl Fn(Event)) {
        let mut saved: Vec<u64> = self.read().volumes.iter().map(|v| v.next).collect();
        let mut journals: Vec<Option<Journal>> = saved.iter().map(|_| None).collect();
        while !self.is_stopped.load(Relaxed) {
            let asked = self.rounds().asked;
            if self.catch_up(&mut journals, &on_event) {
                on_event(Event::Changed);
            }
            let next: Vec<u64> = self.read().volumes.iter().map(|v| v.next).collect();
            if next.iter().zip(&saved).any(|(next, saved)| next - saved > JOURNAL_BYTES_PER_SAVE) {
                // Without the file the next start only takes longer.
                let _saving = saving();
                if !self.is_stopped.load(Relaxed) {
                    let _ = self.write(&on_event);
                }
                saved = next;
            }
            let mut rounds = self.rounds();
            rounds.done = asked;
            self.rounds.1.notify_all();
            let pause = if self.is_watched.load(Relaxed) { PAUSE } else { LONG_PAUSE };
            let _ = self.rounds.1.wait_timeout_while(rounds, pause, |rounds| rounds.asked == rounds.done && !self.is_stopped.load(Relaxed));
        }
    }

    fn rounds(&self) -> MutexGuard<'_, Rounds> {
        self.rounds.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Follows closely while somebody looks at the index, and lazily while not.
    pub fn set_watched(&self, is_watched: bool) {
        self.is_watched.store(is_watched, Relaxed);
        if is_watched {
            self.rounds().asked += 1;
            self.rounds.1.notify_all();
        }
    }

    /// Waits until the follower has taken in everything that happened before this call, but not for long.
    pub fn catch_up_soon(&self) {
        let mut rounds = self.rounds();
        rounds.asked += 1;
        let mine = rounds.asked;
        self.rounds.1.notify_all();
        let _ = self.rounds.1.wait_timeout_while(rounds, LONGEST_WAIT, |rounds| rounds.done < mine && !self.is_stopped.load(Relaxed));
    }

    pub fn stop(&self) {
        let _rounds = self.rounds();
        self.is_stopped.store(true, Relaxed);
        self.rounds.1.notify_all();
    }

    /// Takes in everything that happened up to now, once. Returns whether that changed anything.
    pub fn catch_up_once(&self) -> bool {
        let mut journals: Vec<Option<Journal>> = self.health().iter().map(|_| None).collect();
        self.catch_up(&mut journals, &|_| {})
    }

    fn catch_up(&self, journals: &mut [Option<Journal>], on_event: &dyn Fn(Event)) -> bool {
        let _taking_in = self.taking_in.lock().unwrap_or_else(PoisonError::into_inner);
        let before = (self.read().version, self.health());
        for (at, journal) in journals.iter_mut().enumerate() {
            let volume = self.read().volumes[at].clone();
            if before.1[at] == Health::Outdated {
                continue;
            }
            let opened = journal.take().or_else(|| Journal::open(&volume.name));
            let health = match opened.as_ref().map_or(Err(Lost::Away), |journal| self.follow_volume(at as u32, volume, journal)) {
                Ok(()) => {
                    *journal = opened;
                    Health::Live
                }
                Err(Lost::Away) => Health::Away,
                Err(Lost::Behind) => Health::Outdated,
            };
            self.health.lock().unwrap_or_else(PoisonError::into_inner)[at] = health;
            if health == Health::Outdated {
                on_event(Event::Outdated);
            }
        }
        if self.read().is_unsettled() {
            on_event(self.settle());
        }
        before != (self.read().version, self.health())
    }

    fn follow_volume(&self, at: u32, mut volume: Volume, journal: &Journal) -> Result<(), Lost> {
        // A drive letter can come back as another drive.
        if journal.end().ok_or(Lost::Away)?.0 != volume.journal {
            return Err(Lost::Behind);
        }
        loop {
            const MOST_AT_ONCE: usize = 100_000;
            let mut changed: HashMap<u64, Change> = HashMap::new();
            // The other folders of files that moved or have names in several.
            let mut also_in: HashMap<u64, Vec<u64>> = HashMap::new();
            let mut is_done = false;
            while !is_done && changed.len() < MOST_AT_ONCE && !self.is_stopped.load(Relaxed) {
                let changes = journal.read(&mut volume)?;
                is_done = changes.is_empty();
                // The scan leaves out files with larger numbers too, which only a drive with 268 million files has.
                for change in changes.into_iter().filter(|change| (change.file & FILE_NUMBER) >> VOLUME_SHIFT == 0) {
                    let known = changed.entry(change.file).or_insert(change);
                    if known.parent != change.parent {
                        also_in.entry(change.file).or_default().push(known.parent);
                    }
                    (known.parent, known.reason) = (change.parent, known.reason | change.reason);
                }
            }
            if !self.take_in(at, journal, changed, &also_in) {
                // The next start begins with the same changes.
                return Ok(());
            }
            self.change(|index| index.volumes[at as usize].next = volume.next);
            if is_done || self.is_stopped.load(Relaxed) {
                return Ok(());
            }
        }
    }

    /// Brings the changed files up to date. What a change was hardly matters, because each file is asked what it is now.
    /// Returns whether it was done before [`Live::stop`].
    fn take_in(&self, volume: u32, journal: &Journal, changed: HashMap<u64, Change>, also_in: &HashMap<u64, Vec<u64>>) -> bool {
        let slot = |number: u64| volume << VOLUME_SHIFT | (number as u32 & ((1 << VOLUME_SHIFT) - 1));
        let is_known = |index: &Index, change: &Change| !index.items_at(slot(change.file)).is_empty();
        let (deleted, rest): (Vec<Change>, Vec<Change>) = changed.into_values().partition(Change::is_deleted);
        // First, because a new file can already have the number of a deleted one.
        let deleted: Vec<Slot> = { let index = self.read(); deleted.iter().filter(|c| is_known(&index, c)).map(|c| slot(c.file)).collect() };
        let folders: Vec<Slot> = { let index = self.read(); deleted.iter().copied().filter(|&slot| index.item_at(slot).is_some_and(|id| index.is_dir(id))).collect() };
        self.in_steps(&deleted, |index, &slot| index.update(slot, &[], 0, 0, Flags::default()));
        // What was in them must not end up in a new folder with the same number.
        self.remove_inside(&folders);
        // Folders that are no longer listed, whose contents have to go too.
        let mut left: Vec<Slot> = Vec::new();

        // Folders come before the files in them, and outer folders before inner ones.
        let (mut folders, files): (Vec<Change>, Vec<Change>) = rest.into_iter().partition(|c| c.is_dir() && slot(c.file) != slot(ROOT_NUMBER));
        let mut listed: HashMap<Slot, Change> = HashMap::new();
        loop {
            let index = self.read();
            let count = listed.len();
            folders.retain(|change| {
                let is_listed = is_known(&index, change) || index.item_at(slot(change.parent)).is_some() || listed.contains_key(&slot(change.parent));
                if is_listed {
                    listed.insert(slot(change.file), *change);
                }
                !is_listed
            });
            if listed.len() == count {
                break;
            }
        }
        let mut arrived = Vec::new();
        self.in_steps(&outer_first(self.look(journal, listed.into_values()), slot), |index, (change, seen)| {
            let slot = slot(change.file);
            let was_listed = index.item_at(slot).is_some();
            let Some(is_listed) = self.apply(index, slot, seen) else { return };
            if !is_listed {
                left.push(slot);
            } else if !was_listed && !change.is_created() && !index.flags(index.item_at(slot).expect("it is listed")).has(Flags::LINK) {
                arrived.push((slot, index.item_at(slot).map(|id| index.path(id)).unwrap_or_default()));
            }
        });
        for (slot, path) in &arrived {
            self.add_inside(*slot, Path::new(path));
        }
        if self.is_stopped.load(Relaxed) {
            // Some may lack their contents, so they have to look new to whoever takes in these changes again.
            self.in_steps(&arrived, |index, (slot, _)| index.update(*slot, &[], 0, 0, Flags::default()));
            left.extend(arrived.iter().map(|(slot, _)| slot));
            self.remove_inside(&left);
            return false;
        }

        // Most changes happen where nobody searches, and those files are not even opened.
        let files: Vec<Change> = {
            let index = self.read();
            let is_near = |c: &Change| also_in.get(&c.file).into_iter().flatten().chain([&c.parent]).any(|&parent| index.item_at(slot(parent)).is_some());
            files.into_iter().filter(|c| !c.is_dir() && (is_near(c) || is_known(&index, c))).collect()
        };
        self.in_steps(&self.look(journal, files.into_iter()), |index, (change, seen)| {
            self.apply(index, slot(change.file), seen);
        });
        self.remove_inside(&left);
        true
    }

    fn remove_inside(&self, folders: &[Slot]) {
        if !folders.is_empty() {
            self.change(|index| index.remove_inside(folders));
        }
    }

    fn look(&self, journal: &Journal, changes: impl Iterator<Item = Change>) -> Vec<(Change, Seen)> {
        changes.collect::<Vec<_>>().into_par_iter().with_min_len(8).map(|change| (change, journal.look(change.file))).collect()
    }

    /// Updates one file and returns whether it is listed now, or `None` when nobody knows.
    fn apply(&self, index: &mut Index, slot: Slot, seen: &Seen) -> Option<bool> {
        let look = match seen {
            Seen::There(look) => look,
            Seen::Gone => {
                index.update(slot, &[], 0, 0, Flags::default());
                return Some(false);
            }
            Seen::Hidden => return None,
        };
        let links = look.links.iter().filter(|(parent, _)| parent >> VOLUME_SHIFT == 0).map(|(parent, name)| Link { parent: slot >> VOLUME_SHIFT << VOLUME_SHIFT | parent, name });
        let is_listed = |link: &Link| {
            let above = index.item_at(link.parent);
            above.is_some_and(|above| index.is_dir(above) && !self.excluded.has(link.name, look.flags, || index.path(above)))
        };
        let links: Vec<Link> = links.filter(is_listed).collect();
        index.update(slot, &links, look.size, look.modified, look.flags);
        Some(!links.is_empty())
    }

    fn in_steps<T>(&self, all: &[T], mut work: impl FnMut(&mut Index, &T)) {
        for some in all.chunks(FILES_PER_LOCK) {
            self.change(|index| some.iter().for_each(|one| work(index, one)));
        }
    }

    /// Lists the contents of a folder that moved here from a place that is not listed. The journal only tells of the folder.
    fn add_inside(&self, folder: Slot, path: &Path) {
        let Ok(tree) = Tree::scan_with(path, &ScanOptions { raw: false, ..ScanOptions::default() }, |_| !self.is_stopped.load(Relaxed)) else { return };
        if !tree.has_records() || tree.method() != Method::Walk {
            return;
        }
        let slot = |id| if id == ROOT { folder } else { folder >> VOLUME_SHIFT << VOLUME_SHIFT | tree.record(id) };
        let mut skipped = HashSet::new();
        let mut kept = Vec::new();
        for id in tree.ids().skip(1) {
            let Some(up) = tree.parent(id) else { continue };
            let is_excluded = || self.excluded.has(tree.name(id), tree.info(id).flags, || tree.path(up).display().to_string());
            if skipped.contains(&up) || is_excluded() { skipped.insert(id) } else { kept.push((id, up)); true };
        }
        self.in_steps(&kept, |index, &(id, up)| {
            let node = tree.info(id);
            let known: Vec<(Slot, String)> = index.items_at(slot(id)).into_iter().map(|id| (index.parent_slot(id), index.name(id).to_owned())).collect();
            let mut links: Vec<Link> = known.iter().map(|(parent, name)| Link { parent: *parent, name }).collect();
            let link = Link { parent: slot(up), name: tree.name(id) };
            if !links.contains(&link) {
                links.push(link);
            }
            index.update(slot(id), &links, if tree.is_dir(id) { 0 } else { node.size }, node.modified, node.flags);
        });
    }

    /// Writes the index to its file, which is replaced as a whole.
    pub fn save(&self) -> io::Result<()> {
        self.save_with(&|_| {})
    }

    /// Saving gives items new numbers, which `on_event` hears of.
    pub fn save_with(&self, on_event: &dyn Fn(Event)) -> io::Result<()> {
        let _taking_in = self.taking_in.lock().unwrap_or_else(PoisonError::into_inner);
        let _saving = saving();
        self.write(on_event)
    }

    fn write(&self, on_event: &dyn Fn(Event)) -> io::Result<()> {
        let index = loop {
            // While this one is read nobody can change it.
            let index = self.read();
            if !index.is_changed() {
                break index;
            }
            drop(index);
            on_event(self.settle());
        };
        if let Some(folder) = self.file.parent() {
            fs::create_dir_all(folder)?;
        }
        let new = self.file.with_extension("new");
        let out = BufWriter::with_capacity(1 << 20, File::create(&new)?);
        index.save(&self.excluded, out)?;
        drop(index);
        fs::rename(new, &self.file)
    }
}

/// All indexes of a process go to the same file, so only one is written at a time.
fn saving() -> MutexGuard<'static, ()> {
    static SAVING: Mutex<()> = Mutex::new(());
    SAVING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Puts every folder behind the one it is in.
fn outer_first(looked: Vec<(Change, Seen)>, slot: impl Fn(u64) -> Slot) -> Vec<(Change, Seen)> {
    let mut waiting: HashMap<Slot, (Change, Seen)> = looked.into_iter().map(|one| (slot(one.0.file), one)).collect();
    let mut sorted = Vec::with_capacity(waiting.len());
    for start in waiting.keys().copied().collect::<Vec<_>>() {
        let mut chain = Vec::new();
        let mut next = Some(start);
        while let Some(one) = next.and_then(|at| waiting.remove(&at)) {
            next = if let Seen::There(look) = &one.1 { look.links.first().map(|(parent, _)| slot((*parent).into())) } else { None };
            chain.push(one);
        }
        sorted.extend(chain.into_iter().rev());
    }
    sorted
}

/// The number of a volume's root folder.
const ROOT_NUMBER: u64 = 5;

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use proptest::collection::vec;
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;

    /// A step on a real drive: what to do, with which of the items there, and where to or how much.
    type Step = (u8, usize, usize, &'static str);

    fn step() -> impl Strategy<Value = Step> {
        (0..10u8, 0..1000usize, 0..1000usize, select(vec!["a", "b", "c ü", "d.txt", "node_modules"]))
    }

    /// Everything below a folder that `is_wanted`, with its size.
    fn walk(folder: &Path, is_wanted: fn(&Path) -> bool) -> Vec<(PathBuf, u64)> {
        let mut all = Vec::new();
        for path in fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).filter(|path| is_wanted(path)) {
            let inner = if path.is_dir() { walk(&path, is_wanted) } else { Vec::new() };
            let files = inner.iter().filter(|(path, _)| path.is_file()).map(|(_, size)| size).sum();
            all.push((path.clone(), if path.is_dir() { files } else { fs::metadata(&path).unwrap().len() }));
            all.extend(inner);
        }
        all.sort();
        all
    }

    /// Changes the drive. A step that Windows refuses, such as a folder moved into itself, does nothing.
    fn take(root: &Path, (what, which, to, name): Step) {
        let items: Vec<PathBuf> = walk(root, |_| true).into_iter().map(|(path, _)| path).collect();
        let folders: Vec<&Path> = std::iter::once(root).chain(items.iter().map(PathBuf::as_path).filter(|path| path.is_dir())).collect();
        let target = folders[to % folders.len()].join(name);
        let item = (!items.is_empty()).then(|| &items[which % items.len()]);
        let _ = match (what, item) {
            (0..=1, _) => fs::create_dir(target),
            (2..=4, _) if !target.exists() => fs::write(target, vec![0; which]),
            (5, Some(item)) if item.is_file() => fs::write(item, vec![0; to]),
            (6, Some(item)) => fs::hard_link(item, target),
            (7..=8, Some(item)) if !target.exists() => fs::rename(item, target),
            (9, Some(item)) => if item.is_dir() { fs::remove_dir_all(item) } else { fs::remove_file(item) },
            _ => Ok(()),
        };
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 24, max_shrink_iters: 40, failure_persistence: None, ..ProptestConfig::default() })]

        /// The follower sees many changes at once, so it only ever learns where they ended.
        #[test]
        fn any_changes_on_a_real_drive_end_up_in_the_index(rounds in vec(vec(step(), 1..20), 1..5)) {
            let dir = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let drive = crate::scan::display_path(&root).display().to_string();
            // The scanner gives its root the number of a drive's root, which this folder does not have.
            let top = root.join("top");
            let Some(mut volume) = Volume::at_end(drive.clone()) else {
                eprintln!("{drive} keeps no journal, so there is nothing to follow");
                return Ok(());
            };
            fs::create_dir(&top).unwrap();
            let tree = Tree::scan(&root, |_| true).unwrap();
            // The last news of the top folder itself, which would take it out of the list.
            let is_closed = |c: &Change| c.file as u32 == tree.record(1) && c.reason >> 31 == 1;
            let journal = Journal::open(&drive).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !journal.read(&mut volume).unwrap().iter().any(is_closed) {
                prop_assert!(Instant::now() < deadline, "the journal never told of the new folder");
            }
            let excluded = Excluded { folders: vec!["node_modules".to_owned()], ..Excluded::default() };
            let source = Source { volume, tree };
            let live = Live::new(Index::new(vec![source], |_, _| false), excluded, dir.path().with_extension("index"));
            for round in rounds {
                round.into_iter().for_each(|step| take(&top, step));
                let on_disk = walk(&top, |path| !(path.is_dir() && path.ends_with("node_modules")));
                let mut expected: Vec<(String, u64)> = on_disk.iter().map(|(path, size)| (format!("{drive}\\{}", path.strip_prefix(&root).unwrap().display()), *size)).collect();
                expected.sort();
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    live.catch_up_once();
                    let index = live.read();
                    let left = index.all_ids().filter(|&id| !index.is_gone(id) && index.folder(id).starts_with(&format!("{drive}\\top")));
                    let mut listed: Vec<(String, u64)> = left.map(|id| (index.path(id), index.info(id).size)).collect();
                    listed.sort();
                    if listed == expected {
                        break;
                    }
                    // Windows can take a moment to write its journal.
                    prop_assert!(Instant::now() < deadline, "{:?} {:?} instead of {:?}", live.health(), listed, expected);
                }
            }
        }
    }

    /// Follows the real drive that holds a temporary folder, but lists only that folder.
    #[test]
    fn follows_what_happens_on_a_real_drive() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let inside = |path: &str| root.join(path);
        fs::create_dir_all(inside("listed/old")).unwrap();
        fs::create_dir_all(inside("node_modules/pkg")).unwrap();
        fs::write(inside("listed/old/a.txt"), b"abc").unwrap();
        fs::write(inside("node_modules/pkg/in.js"), b"abcd").unwrap();

        // The index takes the temporary folder for the drive, so nothing outside of it is listed.
        let drive = crate::scan::display_path(&root).display().to_string();
        let length = drive.len() + 1;
        let Some(volume) = Volume::at_end(drive.clone()) else {
            eprintln!("{drive} keeps no journal, so there is nothing to follow");
            return;
        };
        let tree = Tree::scan(&root, |_| true).unwrap();
        let excluded = Excluded { folders: vec!["node_modules".to_owned()], ..Excluded::default() };
        let source = Source { volume, tree };
        let index = Index::new(vec![source], |tree, id| excluded.has(tree.name(id), tree.info(id).flags, String::new));
        let live = Live::new(index, excluded, inside("index"));
        let listed = || {
            let index = live.read();
            let mut all: Vec<(String, u64)> = index.all_ids().filter(|&id| !index.is_gone(id) && index.folder(id).contains("\\listed")).map(|id| (index.path(id)[length..].to_owned(), index.info(id).size)).collect();
            all.sort();
            all
        };
        let expect = |wanted: &[(&str, u64)], what: &str| {
            let mut wanted: Vec<(String, u64)> = wanted.iter().map(|(path, size)| (path.replace('/', "\\"), *size)).collect();
            wanted.sort();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                live.catch_up_once();
                if listed() == wanted {
                    return;
                }
                assert!(Instant::now() < deadline, "{what}: {:?} instead of {wanted:?}", listed());
            }
        };
        expect(&[("listed/old", 3), ("listed/old/a.txt", 3)], "nothing changed");

        fs::write(inside("listed/old/a.txt"), b"abcdef").unwrap();
        fs::create_dir_all(inside("listed/new/deep")).unwrap();
        fs::write(inside("listed/new/deep/b ü.txt"), b"12").unwrap();
        fs::hard_link(inside("listed/old/a.txt"), inside("listed/new/again.txt")).unwrap();
        fs::write(inside("listed/new/short"), b"1").unwrap();
        fs::remove_file(inside("listed/new/short")).unwrap();
        let grown = [("listed/old", 6), ("listed/old/a.txt", 6), ("listed/new", 8), ("listed/new/deep", 2), ("listed/new/deep/b ü.txt", 2), ("listed/new/again.txt", 6)];
        expect(&grown, "new files, a second name and a change");

        fs::rename(inside("listed/new"), inside("listed/old/moved")).unwrap();
        fs::remove_file(inside("listed/old/a.txt")).unwrap();
        let moved = [("listed/old", 8), ("listed/old/moved", 8), ("listed/old/moved/deep", 2), ("listed/old/moved/deep/b ü.txt", 2), ("listed/old/moved/again.txt", 6)];
        expect(&moved, "a folder moved and one name went");

        fs::rename(inside("listed/old/moved"), inside("node_modules/away")).unwrap();
        expect(&[("listed/old", 0)], "a folder went where nothing is listed");
        fs::rename(inside("node_modules/away"), inside("listed/back")).unwrap();
        fs::rename(inside("node_modules/pkg"), inside("listed/pkg")).unwrap();
        let back = [("listed/old", 0), ("listed/back", 8), ("listed/back/deep", 2), ("listed/back/deep/b ü.txt", 2), ("listed/back/again.txt", 6), ("listed/pkg", 4), ("listed/pkg/in.js", 4)];
        expect(&back, "and came back with its contents");

        // Quitting while a folder that came is still being read.
        fs::rename(inside("listed/pkg"), inside("node_modules/pkg")).unwrap();
        expect(&back[..5], "it went again");
        let mut volume = live.read().volumes[0].clone();
        let journal = Journal::open(&drive).unwrap();
        fs::rename(inside("node_modules/pkg"), inside("listed/pkg")).unwrap();
        let mut changed = HashMap::new();
        let is_pkg = |seen: &Seen| matches!(seen, Seen::There(look) if look.links.iter().any(|(_, name)| name == "pkg"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !changed.values().any(|change: &Change| change.is_dir() && is_pkg(&journal.look(change.file))) {
            assert!(Instant::now() < deadline, "the journal never told of the folder");
            changed.extend(journal.read(&mut volume).unwrap().into_iter().map(|change| (change.file, change)));
        }
        live.stop();
        assert!(!live.take_in(0, &journal, changed, &HashMap::new()));
        assert!(!listed().iter().any(|(path, _)| path.contains("pkg")), "without its contents it is not listed");
        live.is_stopped.store(false, Relaxed);
        expect(&back, "the next start reads it whole");

        fs::remove_dir_all(inside("listed/back")).unwrap();
        live.save().unwrap();
        fs::remove_dir_all(inside("listed/pkg")).unwrap();
        fs::write(inside("listed/old/late"), b"1").unwrap();
        let live = Live::open(&inside("index")).unwrap();
        live.catch_up_once();
        let index = live.read();
        let name = |name: &str| index.all_ids().filter(|&id| !index.is_gone(id) && index.name(id) == name).count();
        assert_eq!((name("late"), name("pkg"), name("back"), name("in.js")), (1, 0, 0, 0), "what happened while nobody followed is caught up");
    }
}
