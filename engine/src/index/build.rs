//! Reads whole drives into a new index.

use std::fs::{self, File, TryLockError};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{Excluded, Index, MOST_VOLUMES, Reading, Source, Volume};
use crate::elevation::ElevationError;
use crate::scan::{Progress, ScanError, Tree};
#[cfg(windows)]
use crate::volumes::volumes;
use crate::volumes::{VolumeKind, mounted_parts};

/// Nanoseconds since 1970, which is how Linux and macOS date a folder.
pub(super) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_nanos() as u64)
}

/// The built-in drives.
pub fn followed_drives() -> Vec<String> {
    // Google Drive and its like pretend to be a built-in FAT32 drive, and reading them asks a server for every folder.
    let is_followed = |v: &crate::volumes::Volume| v.kind == VolumeKind::Fixed && v.file_system != "FAT32";
    let name = |v: crate::volumes::Volume| v.root.to_string_lossy().trim_end_matches(MAIN_SEPARATOR).to_owned();
    let drives: Vec<String> = mounted_parts().into_iter().filter(is_followed).filter(|v| fs::read_dir(&v.root).is_ok()).map(name).collect();
    // A container has no drive of its own, only a root folder that is put together from others.
    if cfg!(unix) && drives.is_empty() { vec![String::new()] } else { drives }
}

/// The built-in drives that are neither `known` nor left out.
pub fn new_drives(known: &[String], excluded: &Excluded) -> Vec<String> {
    followed_drives().into_iter().filter(|drive| !known.contains(drive) && !excluded.has_drive(drive)).collect()
}

impl Volume {
    /// The drive `name` with everything up to now taken as read.
    pub fn at_end(name: String) -> Volume {
        #[cfg(windows)]
        let (journal, next) = super::journal::Journal::open(&name).and_then(|journal| journal.end()).unwrap_or_default();
        #[cfg(not(windows))]
        let (journal, next) = (0, now());
        Volume { name, journal, next }
    }
}

/// Reads whole drives into a new index. This takes seconds for an administrator and minutes for others.
pub fn scan(drives: &[String], excluded: &Excluded, mut on_progress: impl FnMut(Progress) -> bool) -> Result<Index, ScanError> {
    let mut sources = Vec::new();
    let mut before = Progress::default();
    let started = now();
    for drive in drives {
        let root = PathBuf::from(format!("{drive}{MAIN_SEPARATOR}"));
        // What changes during the scan is read again, from the journal where there is one.
        let mut volume = Volume::at_end(drive.clone());
        let mut options = excluded.scan_options();
        // A folder that is listed on its own must not be listed again as a part of another one.
        options.exclude.extend(drives.iter().filter(|other| *other != drive).map(|other| PathBuf::from(format!("{other}{MAIN_SEPARATOR}"))));
        let mut last = Progress::default();
        let tree = Tree::scan_with(&root, &options, |p| {
            last = p;
            on_progress(Progress { files: before.files + p.files, dirs: before.dirs + p.dirs, allocated: before.allocated + p.allocated, total: before.total + p.total })
        })?;
        if volume.has_journal() && !tree.has_records() {
            // A Dev Drive can keep a journal too, but its numbers do not fit. So it is watched like one without.
            (volume.journal, volume.next) = (0, 0);
        }
        before = Progress { files: before.files + last.files, dirs: before.dirs + last.dirs, allocated: before.allocated + last.allocated, total: before.total + last.total };
        sources.push(Source { volume, tree });
    }
    let mut index = Index::new(sources, |tree, id| {
        excluded.has(tree.name(id), tree.info(id).flags, || tree.parent(id).map_or_else(String::new, |up| tree.path(up).display().to_string()))
    });
    index.read = Reading { at: started, took: now().saturating_sub(started) };
    Ok(index)
}

#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error(transparent)]
    Elevation(#[from] ElevationError),
    #[error("the scan was cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

impl From<std::io::Error> for HelperError {
    fn from(error: std::io::Error) -> Self {
        HelperError::Failed(format!("the scan with administrator rights ended early: {error}"))
    }
}

/// Scans the drives into an index that [`Live::save`] will keep in `file`.
#[cfg(windows)]
pub fn create(file: &Path, drives: &[String], excluded: &Excluded, without_admin: bool, on_progress: impl FnMut(Progress) -> bool) -> Result<super::Live, HelperError> {
    Ok(super::Live::new(read_drives(file, drives, excluded, without_admin, on_progress)?, excluded.clone(), file.to_owned()))
}

/// Scans the drives into an index that will be kept in `file`. Asks for administrator rights on Windows when those make it
/// faster, unless `without_admin` says to take the slow way.
pub fn read_drives(file: &Path, drives: &[String], excluded: &Excluded, without_admin: bool, on_progress: impl FnMut(Progress) -> bool) -> Result<Index, HelperError> {
    let _lock = lock(file)?;
    let drives: Vec<String> = drives.iter().filter(|drive| !excluded.has_drive(drive)).cloned().collect();
    if drives.is_empty() {
        return Err(HelperError::Failed("Every drive is left out, so there is nothing to list".to_owned()));
    }
    if drives.len() > MOST_VOLUMES {
        return Err(HelperError::Failed(format!("The index holds up to {MOST_VOLUMES} drives, and these are {}. Leave some out, such as {}{MAIN_SEPARATOR}", drives.len(), drives[drives.len() - 1])));
    }
    #[cfg(windows)]
    if !without_admin && !is_fast(&drives) {
        return super::pipe::scan_as_admin(&drives, excluded, on_progress);
    }
    #[cfg(not(windows))]
    let _ = without_admin;
    scan(&drives, excluded, on_progress).map_err(|error| HelperError::Failed(error.to_string()))
}

/// Keeps other processes from building an index in the same place at the same time, which would replace this one.
pub(super) fn lock(file: &Path) -> Result<File, HelperError> {
    let failed = |error: std::io::Error| HelperError::Failed(format!("{} cannot be written: {error}", file.display()));
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder).map_err(failed)?;
    }
    let lock = File::options().create(true).truncate(false).write(true).open(file.with_extension("lock")).map_err(failed)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(HelperError::Failed("another blood-tree is already reading the drives. Try again when it is done".to_owned())),
        Err(TryLockError::Error(error)) => Err(failed(error)),
    }
}

/// Where the index of this user is kept.
pub fn default_file() -> Option<PathBuf> {
    let kept = std::env::var_os("BLOOD_TREE_INDEX").map(PathBuf::from);
    let folder = |variable: &str, inside: &str| Some(PathBuf::from(std::env::var_os(variable).filter(|folder| !folder.is_empty())?).join(inside));
    let cache = if cfg!(windows) {
        folder("LOCALAPPDATA", "")
    } else if cfg!(target_os = "macos") {
        folder("HOME", "Library/Caches")
    } else {
        folder("XDG_CACHE_HOME", "").or_else(|| folder("HOME", ".cache"))
    };
    kept.or_else(|| Some(cache?.join("blood-tree").join("live.index")))
}

/// Whether a scan of these drives by this process would read the file tables, which takes seconds.
#[cfg(windows)]
fn is_fast(drives: &[String]) -> bool {
    volumes().iter().filter(|v| drives.iter().any(|drive| v.root == Path::new(&format!("{drive}\\")))).all(|v| !v.is_faster_as_admin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_is_new_unless_it_is_known_or_left_out() {
        let all = followed_drives();
        assert_eq!(new_drives(&[], &Excluded::default()), all);
        assert_eq!(new_drives(&all, &Excluded::default()), [""; 0]);
        let folders = all.iter().map(|drive| format!("{drive}{MAIN_SEPARATOR}").to_lowercase()).collect();
        assert_eq!(new_drives(&[], &Excluded { folders, ..Excluded::default() }), [""; 0]);
    }
}
