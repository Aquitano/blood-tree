//! Brings a saved index up to date on Linux and macOS, which keep no list of changes. The date of a folder
//! moves whenever something in it comes, goes or gets another name, so only folders with a new date are read
//! again. A file that is written in place moves nothing, so the index can have an old size and date for it.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use super::build::now;
use super::reread::{Folder, Numbers, is_entered};
use super::{Answer, Excluded, Health, Index, NO_SLOT, Request, Slot, SortBy, VOLUME_SHIFT};
use crate::query::{Dialect, Query, QueryError, Test};
use crate::scan::Flags;

/// Some file systems only keep whole seconds, and even the others are a little behind the clock.
const SLACK: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(2) };
/// How long sizes are taken for how they are.
const TRUST: Duration = Duration::from_secs(60);
/// Reading the whole disk again takes at most one part in this many of the time.
const REST: u32 = 20;

impl Request {
    /// Whether the answer depends on the size or date of files, and not only on what is where.
    pub fn needs_sizes(&self) -> Result<bool, QueryError> {
        let is_of_file = |test: &Test| matches!(test, Test::Size(_) | Test::Allocated(_) | Test::Modified(_) | Test::TimeOfDay(_) | Test::SameSize | Test::Empty { folder: false });
        let query = Query::parse_for(Dialect::Live, &self.query, SystemTime::now())?;
        Ok(matches!(self.order.by, SortBy::Size | SortBy::Modified) || query.expr.any(&is_of_file))
    }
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

    /// Takes in what came, went or got another name since the last time. Returns how each volume is doing and how
    /// many folders were read for that.
    pub fn catch_up(&mut self, excluded: &Excluded) -> (Vec<Health>, usize) {
        let started = now();
        let changed = self.changed_folders();
        let count = changed.len();
        let mut health = Vec::new();
        for at in 0..self.volumes.len() {
            let root = (at as u32) << VOLUME_SHIFT;
            if !Path::new(self.volumes[at].label()).is_dir() {
                health.push(Health::Away);
                continue;
            }
            for &(slot, modified) in changed.iter().filter(|(slot, _)| slot >> VOLUME_SHIFT == at as u32) {
                if let Some(id) = self.item_at(slot) {
                    let (columns, at) = self.column_mut(id);
                    columns.modified[at] = modified;
                }
            }
            let folders = changed.iter().filter(|(slot, _)| slot >> VOLUME_SHIFT == at as u32);
            self.read_again(excluded, root, folders.map(|&(slot, _)| Folder { slot, is_whole: false }).collect());
            self.volumes[at].next = started;
            health.push(Health::Live);
        }
        (health, count)
    }

    /// The listed folders with a date after the last time, and when each was modified.
    fn changed_folders(&self) -> Vec<(Slot, u32)> {
        let paths = self.folder_paths();
        let volumes: HashSet<String> = self.volumes.iter().map(|v| format!("{}/", v.name)).collect();
        let look = |(place, path): (usize, &String)| {
            let slot = self.folders().slot_at(place as u32);
            let id = self.item_at(slot)?;
            // What is in a volume inside another one is listed there.
            if !is_entered(self.flags(id)) || self.parent_slot(id) != NO_SLOT && volumes.contains(path) {
                return None;
            }
            let path = if path == "/" { path } else { path.trim_end_matches('/') };
            // One that is gone or closed shows in the folder it is in.
            let seen = fs::symlink_metadata(path).ok().filter(fs::Metadata::is_dir)?;
            // Nobody can set the date of the last change, unlike the one that is shown.
            let changed = seen.ctime().max(0) as u64 * 1_000_000_000 + seen.ctime_nsec().max(0) as u64;
            let since = self.volumes[(slot >> VOLUME_SHIFT) as usize].next;
            // The clock may have been set back.
            let is_new = since > now() || changed + SLACK.as_nanos() as u64 >= since;
            is_new.then(|| (slot, seen.mtime().clamp(0, u32::MAX.into()) as u32))
        };
        paths.par_iter().enumerate().filter_map(look).collect()
    }

    /// Makes the index say what is in the folders, and then in the new ones that were found there.
    fn read_again(&mut self, excluded: &Excluded, root: Slot, mut folders: Vec<Folder>) {
        let mut numbers = Numbers::default();
        while !folders.is_empty() {
            let read = |folder: Folder| {
                let tree = folder.read(&self.path(self.item_at(folder.slot)?), excluded, || false)?;
                Some((folder, tree))
            };
            let read = folders.into_par_iter().filter_map(read).collect();
            let found = numbers.compare(self, excluded, root, read, false);
            found.gone.iter().for_each(|&slot| self.update(slot, &[], 0, 0, Flags::default()));
            // Before anything new can get the number of a folder that went, and with it what was inside.
            if !found.gone_folders.is_empty() {
                self.remove_inside(&found.gone_folders);
            }
            found.updates.iter().for_each(|update| update.apply(self));
            folders = found.new;
        }
    }

    /// Keeps the index in `file`, unless another process is just writing it.
    pub fn keep(&mut self, excluded: &Excluded, file: &Path) -> io::Result<()> {
        let Ok(_lock) = super::build::lock(file) else { return Ok(()) };
        self.settle();
        self.save_as(excluded, file)
    }
}

impl Answer {
    /// Gives the rows the sizes and dates that the files have now.
    pub fn look_again(&mut self) {
        self.rows.par_iter_mut().filter(|row| !row.flags().has(Flags::DIR)).for_each(|row| {
            if let Ok(now) = fs::symlink_metadata(&row.path) {
                (row.size, row.modified) = (now.len(), now.mtime().clamp(0, u32::MAX.into()) as u32);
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

    proptest! {
        #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

        #[test]
        fn any_changes_since_the_last_time_are_caught_up(rounds in vec(vec(step(), 0..20), 1..5)) {
            let dir = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let file = root.with_extension("index");
            let excluded = Excluded { folders: vec!["node_modules".to_owned()], ..Excluded::default() };
            scan(&[root.display().to_string()], &excluded, |_| true).unwrap().keep(&excluded, &file).unwrap();
            for round in rounds {
                // Only what happens before the last time may be seen twice.
                std::thread::sleep(SLACK * 2);
                // A file that is written in place is the one thing that no folder tells of.
                round.into_iter().filter(|step: &Step| step.0 != 5).for_each(|step| take(&root, step));
                let folders = walk(&root, |_| true).into_iter().map(|(path, _)| path).filter(|path| path.is_dir());
                // Unpacking an archive does this.
                folders.chain([root.clone()]).for_each(|folder| fs::File::open(folder).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap());

                let (mut index, _) = Index::load(fs::File::open(&file).unwrap()).unwrap();
                prop_assert_eq!(index.catch_up(&excluded).0, [Health::Live]);
                let mut listed: Vec<(PathBuf, u64)> = index.all_ids().filter(|&id| !index.is_gone(id)).map(|id| (index.path(id).into(), index.info(id).size)).collect();
                listed.sort();
                let mut expected = walk(&root, |path| !(path.is_dir() && path.ends_with("node_modules")));
                expected.push((root.join(""), expected.iter().filter(|(path, _)| path.is_file()).map(|(_, size)| size).sum()));
                expected.sort();
                prop_assert_eq!(listed, expected);
                index.keep(&excluded, &file).unwrap();
            }
            let _ = (fs::remove_file(&file), fs::remove_file(file.with_extension("lock")));
        }
    }

    #[test]
    fn a_volume_inside_another_one_stays_apart() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("inner")).unwrap();
        let drives = [root.display().to_string(), root.join("inner").display().to_string()];
        let mut index = scan(&drives, &Excluded::default(), |_| true).unwrap();
        fs::write(root.join("inner").join("a"), b"a").unwrap();
        index.catch_up(&Excluded::default());
        assert_eq!(index.all_ids().filter(|&id| index.name(id) == "a").count(), 1);
    }
}
