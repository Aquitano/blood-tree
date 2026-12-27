//! Brings a saved index up to date on Linux and macOS, which keep no list of changes. The date of a folder
//! moves whenever something in it comes, goes or gets another name, so only folders with a new date are read
//! again. A file that is written in place moves nothing, so the index can have an old size and date for it.

use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use super::build::now;
use super::reread::{Folder, Numbers, is_entered};
use super::{Answer, Excluded, Health, Index, NO_SLOT, Reading, Request, Slot, SortBy, VOLUME_SHIFT};
use crate::query::{Dialect, Query, QueryError, Test};
use crate::scan::{Flags, ROOT, Tree};

/// Some file systems only keep whole seconds, and even the others are a little behind the clock.
const SLACK: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(2) };
/// How long sizes are taken for how they are.
const TRUST: Duration = Duration::from_secs(60);
/// Reading the whole disk again takes at most one part in this many of the time.
const REST: u32 = 20;
/// Marks the number of a folder that shows another file system than the folder it is in.
const MOUNTED: u64 = 1 << 63;

impl Request {
    /// Whether the answer depends on what files are like, and not only on what is where.
    pub fn needs_sizes(&self) -> Result<bool, QueryError> {
        let is_of_file = |test: &Test| {
            matches!(test, Test::Size(_) | Test::Allocated(_) | Test::Modified(_) | Test::TimeOfDay(_) | Test::Attributes(_) | Test::SameSize | Test::Empty { folder: false })
        };
        let query = Query::parse_for(Dialect::Live, &self.query, SystemTime::now())?;
        Ok(matches!(self.order.by, SortBy::Size | SortBy::Modified) || query.expr.any(&is_of_file))
    }
}

/// What the kernel says about a listed folder.
#[derive(PartialEq)]
struct Seen {
    device: u64,
    inode: u64,
    /// When something in it came or went, in nanoseconds since 1970. Nobody can set this date, unlike the one that is shown.
    changed: u64,
    modified: u32,
}

fn seconds(modified: i64) -> u32 {
    modified.clamp(0, u32::MAX.into()) as u32
}

fn is_in_cloud(_folder: &Metadata) -> bool {
    #[cfg(target_os = "macos")]
    return std::os::macos::fs::MetadataExt::st_flags(_folder) & 0x4000_0000 != 0;
    #[cfg(not(target_os = "macos"))]
    false
}

impl Index {
    /// How old the sizes and dates of files can be.
    pub fn age_of_sizes(&self) -> Duration {
        Duration::from_nanos(now().saturating_sub(self.read.at))
    }

    /// Whether the whole disk is worth reading again for the sizes.
    pub fn has_old_sizes(&self) -> bool {
        self.age_of_sizes() >= TRUST.max(Duration::from_nanos(self.read.took) * REST)
    }

    /// Takes in what came, went or got another name since the last time, or reads everything again when `is_whole`.
    /// Returns how each volume is doing and how many folders were read for that.
    pub fn catch_up(&mut self, excluded: &Excluded, is_whole: bool) -> (Vec<Health>, usize) {
        let started = now();
        let mut count = 0;
        let mut health = Vec::new();
        for (at, folders) in self.changed_folders().into_iter().enumerate() {
            let Some(folders) = folders else {
                health.push(Health::Away);
                continue;
            };
            let slot = (at as u32) << VOLUME_SHIFT;
            count += self.read_again(excluded, slot, if is_whole { vec![Folder { slot, is_whole }] } else { folders });
            self.volumes[at].next = started;
            health.push(Health::Live);
        }
        if is_whole {
            self.read = Reading { at: started, took: now().saturating_sub(started) };
        }
        (health, count)
    }

    /// The folders of each volume to read again, or `None` for a volume that is away.
    fn changed_folders(&mut self) -> Vec<Option<Vec<Folder>>> {
        let (paths, folders) = (self.folder_paths(), self.folders());
        let volumes: HashSet<String> = self.volumes.iter().map(|v| format!("{}/", v.name)).collect();
        let look = |(place, path): (usize, &String)| {
            // Whether it could not be asked for its date.
            const CLOSED: bool = true;
            let id = self.item_at(folders.slot_at(place as u32)).ok_or(!CLOSED)?;
            // What is in a volume inside another one is listed there.
            if !is_entered(self.flags(id)) || self.parent_slot(id) != NO_SLOT && volumes.contains(path) {
                return Err(!CLOSED);
            }
            let path = if path == "/" { path } else { path.trim_end_matches('/') };
            // One that is gone shows in the folder it is in.
            let seen = fs::symlink_metadata(path).map_err(|error| error.kind() != io::ErrorKind::NotFound)?;
            if !seen.is_dir() || is_in_cloud(&seen) {
                return Err(!CLOSED);
            }
            let changed = seen.ctime().max(0) as u64 * 1_000_000_000 + seen.ctime_nsec().max(0) as u64;
            Ok(Seen { device: seen.dev(), inode: seen.ino() & !MOUNTED, changed, modified: seconds(seen.mtime()) })
        };
        let seen: Vec<Result<Seen, bool>> = paths.par_iter().enumerate().map(look).collect();

        let mut wanted: Vec<Option<Vec<Folder>>> = self.volumes.iter().map(|_| None).collect();
        let (mut inodes, mut dates, mut closed) = (Vec::with_capacity(seen.len()), Vec::new(), Vec::new());
        // Everything before these places is read with a folder above it, or shows another file system by now.
        let (mut covered, mut hidden) = (0, 0);
        for (place, now_there) in (0..).zip(&seen) {
            let slot = folders.slot_at(place);
            let known = self.inodes.binary_search_by_key(&slot, |one| one.0).ok().map(|at| self.inodes[at].1);
            let id = self.item_at(slot).expect("a listed folder is there");
            let there = match now_there {
                Ok(there) if place >= hidden => there,
                other => {
                    inodes.extend(known.map(|inode| (slot, inode)));
                    closed.extend((*other == Err(true)).then_some(id));
                    continue;
                }
            };
            let above = self.parent(id);
            let device = match above {
                Some(above) => folders.place(above).and_then(|above| seen[above as usize].as_ref().ok()).map(|above| above.device),
                None => fs::metadata(Path::new(&paths[place as usize]).join("..")).ok().map(|above| above.dev()),
            };
            let is_mounted = device.is_some_and(|device| device != there.device);
            // Something was mounted on a listed folder, or a drive is no longer where it was.
            let is_other_drive = if above.is_some() { is_mounted && !self.inodes.is_empty() && known.is_none_or(|known| known & MOUNTED == 0) } else { !is_mounted && known.is_some_and(|known| known & MOUNTED != 0) };
            if is_other_drive {
                hidden = folders.end(place);
                inodes.extend(known.map(|inode| (slot, inode)));
                continue;
            }
            let inode = there.inode | if is_mounted { MOUNTED } else { 0 };
            inodes.push((slot, inode));
            let wanted = wanted[(slot >> VOLUME_SHIFT) as usize].get_or_insert_default();
            let since = self.volumes[(slot >> VOLUME_SHIFT) as usize].next;
            // The clock may have been set back.
            let is_changed = since > now() || there.changed + SLACK.as_nanos() as u64 >= since;
            // Moving a folder leaves the dates inside it alone, so all of it has to be read when it is not the one it was.
            // One that came the last time has no number yet, but it should have the date that was listed.
            let is_replaced = known.map_or(above.is_some() && !is_changed && there.modified != self.info(id).modified, |known| known != inode);
            if place < covered {
                continue;
            }
            if is_replaced {
                covered = folders.end(place);
            }
            if is_replaced || is_changed || self.flags(id).has(Flags::UNREADABLE) {
                wanted.push(Folder { slot, is_whole: is_replaced });
                dates.push((id, there.modified));
            }
        }
        inodes.sort_unstable();
        self.inodes = inodes;
        for (id, modified) in dates {
            let (columns, at) = self.column_mut(id);
            columns.modified[at] = modified;
        }
        // These are read as soon as they can be, whatever their date is then.
        for id in closed {
            let (columns, at) = self.column_mut(id);
            columns.flags[at] = Flags(columns.flags[at].0 | Flags::UNREADABLE.0);
        }
        wanted
    }

    /// Makes the index say what is in the folders, and then in the new ones that were found there. Returns how many
    /// were read.
    fn read_again(&mut self, excluded: &Excluded, root: Slot, mut folders: Vec<Folder>) -> usize {
        let mut numbers = Numbers::default();
        let mut count = 0;
        while !folders.is_empty() {
            let options = || {
                let mut options = excluded.scan_options();
                // What is in another volume is listed there.
                options.exclude.extend(self.volumes.iter().map(|volume| format!("{}/", volume.name).into()));
                options
            };
            let read = |folder: Folder| {
                let tree = folder.read(&self.path(self.item_at(folder.slot)?), options, || false);
                Some((folder, tree))
            };
            let read: Vec<(Folder, Option<Tree>)> = folders.into_par_iter().filter_map(read).collect();
            // One that is closed now can be open the next time, or to another program.
            for (folder, tree) in &read {
                if let Some(id) = self.item_at(folder.slot) {
                    let is_closed = tree.as_ref().is_none_or(|tree| tree.is_unreadable(ROOT));
                    let (columns, at) = self.column_mut(id);
                    columns.flags[at] = Flags(columns.flags[at].0 & !Flags::UNREADABLE.0 | if is_closed { Flags::UNREADABLE.0 } else { 0 });
                }
            }
            let read: Vec<(Folder, Tree)> = read.into_iter().filter_map(|(folder, tree)| Some((folder, tree?))).collect();
            count += read.iter().map(|(_, tree)| 1 + tree.info(ROOT).dirs as usize).sum::<usize>();
            let is_all = read.iter().any(|(folder, _)| folder.slot == root && folder.is_whole);
            let within = (!is_all).then(|| {
                let inside = |folder: &Folder| if folder.is_whole { self.item_at(folder.slot).map_or(&[][..], |id| self.folders().below(id)).to_vec() } else { Vec::new() };
                read.iter().flat_map(|(folder, _)| [vec![folder.slot], inside(folder)].concat()).collect()
            });
            let found = numbers.compare(self, excluded, root, &read, within.as_ref());
            found.gone.iter().for_each(|&slot| self.update(slot, &[], 0, 0, Flags::default()));
            // Before anything new can get the number of a folder that went, and with it what was inside.
            if !found.gone_folders.is_empty() {
                self.remove_inside(&found.gone_folders);
            }
            found.updates.iter().for_each(|update| update.apply(self));
            folders = found.new;
        }
        count
    }

    /// Keeps the index in `file`. Fails when another process is just writing it.
    pub fn keep(&mut self, excluded: &Excluded, file: &Path) -> io::Result<()> {
        let _lock = super::build::lock(file).map_err(io::Error::other)?;
        self.settle();
        self.save_as(excluded, file)
    }
}

impl Answer {
    /// Gives the rows the sizes and dates that the files have now.
    pub fn look_again(&mut self) {
        self.rows.par_iter_mut().filter(|row| !row.flags().has(Flags::DIR)).for_each(|row| {
            if let Ok(now) = fs::symlink_metadata(&row.path) {
                (row.size, row.modified) = (now.len(), seconds(now.mtime()));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::super::build::scan;
    use super::super::steps::{Step, step, take, walk};
    use super::*;

    /// Every item with its size, as the index lists them and as they are.
    fn listed_and_there(index: &Index, root: &Path) -> [Vec<(PathBuf, u64)>; 2] {
        let mut listed: Vec<(PathBuf, u64)> = index.all_ids().filter(|&id| !index.is_gone(id)).map(|id| (index.path(id).into(), index.info(id).size)).collect();
        let mut there = walk(root, |path| !(path.is_dir() && path.ends_with("node_modules")));
        there.push((root.join(""), there.iter().filter(|(path, _)| path.is_file()).map(|(_, size)| size).sum()));
        listed.sort();
        there.sort();
        [listed, there]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

        /// A round ends with two folders that trade places, and with a folder that gets an old date as an archive gives it.
        #[test]
        fn any_changes_since_the_last_time_are_caught_up(rounds in vec((vec(step(), 0..8), 0..1000usize, 0..1000usize, any::<bool>()), 1..6)) {
            let dir = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let file = root.with_extension("index");
            let excluded = Excluded { folders: vec!["node_modules".to_owned()], ..Excluded::default() };
            scan(&[root.display().to_string()], &excluded, |_| true).unwrap().keep(&excluded, &file).unwrap();
            for (steps, one, other, is_whole) in rounds {
                // What happened before the last time must not look new, because that would hide what is missed.
                std::thread::sleep(SLACK * 2);
                // A file that is written in place is the one thing that no folder tells of.
                steps.into_iter().filter(|step: &Step| step.0 != 5 || is_whole).for_each(|step| take(&root, step));
                let folders: Vec<PathBuf> = walk(&root, |_| true).into_iter().map(|(path, _)| path).filter(|path| path.is_dir()).collect();
                if !folders.is_empty() {
                    let (one, other) = (&folders[one % folders.len()], &folders[other % folders.len()]);
                    fs::File::open(one).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
                    if !one.starts_with(other) && !other.starts_with(one) {
                        let aside = root.join("aside");
                        for (from, to) in [(one, &aside), (other, one), (&aside, other)] {
                            fs::rename(from, to).unwrap();
                        }
                    }
                }
                let (mut index, _) = Index::load(fs::File::open(&file).unwrap()).unwrap();
                prop_assert_eq!(index.catch_up(&excluded, is_whole).0, [Health::Live]);
                let [listed, there] = listed_and_there(&index, &root);
                prop_assert_eq!(listed, there);
                index.keep(&excluded, &file).unwrap();
            }
            let _ = (fs::remove_file(&file), fs::remove_file(file.with_extension("lock")));
        }
    }

    #[test]
    fn a_folder_that_takes_the_place_of_another_one_is_read_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for (folder, name) in [("app", "old"), ("app.new", "new")] {
            fs::create_dir_all(root.join(folder).join("src")).unwrap();
            fs::write(root.join(folder).join("src").join(name), b"a").unwrap();
        }
        let mut index = scan(&[root.display().to_string()], &Excluded::default(), |_| true).unwrap();
        std::thread::sleep(SLACK * 2);
        index.catch_up(&Excluded::default(), false);
        std::thread::sleep(SLACK * 2);
        fs::rename(root.join("app"), root.join("app.old")).unwrap();
        fs::rename(root.join("app.new"), root.join("app")).unwrap();
        index.catch_up(&Excluded::default(), false);
        let [listed, there] = listed_and_there(&index, &root);
        assert_eq!(listed, there);
    }

    #[test]
    fn a_volume_inside_another_one_stays_apart() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("inner")).unwrap();
        let drives = [root.display().to_string(), root.join("inner").display().to_string()];
        let mut index = scan(&drives, &Excluded::default(), |_| true).unwrap();
        fs::write(root.join("inner").join("a"), b"a").unwrap();
        for is_whole in [false, true] {
            index.catch_up(&Excluded::default(), is_whole);
            assert_eq!(index.all_ids().filter(|&id| !index.is_gone(id) && index.name(id) == "a").count(), 1);
        }
    }

    #[test]
    fn a_folder_that_was_closed_is_read_once_it_is_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(root.join("closed").join("inside")).unwrap();
        let mut index = scan(&[root.display().to_string()], &Excluded::default(), |_| true).unwrap();
        fs::write(root.join("closed").join("a"), b"a").unwrap();
        fs::write(root.join("closed").join("inside").join("b"), b"b").unwrap();
        fs::set_permissions(root.join("closed"), fs::Permissions::from_mode(0o0)).unwrap();
        index.catch_up(&Excluded::default(), false);
        fs::set_permissions(root.join("closed"), fs::Permissions::from_mode(0o755)).unwrap();
        // As if the folder had been open to another program all the time, so that its date says nothing.
        index.volumes[0].next = now() + SLACK.as_nanos() as u64 * 2;
        std::thread::sleep(SLACK * 3);
        index.catch_up(&Excluded::default(), false);
        let [listed, there] = listed_and_there(&index, &root);
        assert_eq!(listed, there);
    }
}
