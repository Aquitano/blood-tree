//! Reads whole drives into a new index.

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

use super::journal::Journal;
use super::live::Live;
use super::pipe::{self, HelperError};
use super::{Excluded, Index, MOST_VOLUMES, Source, Volume};
use crate::scan::{Progress, ScanError, ScanOptions, Tree};
use crate::volumes::{VolumeKind, volumes};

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
    let _lock = lock(file)?;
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
    kept.or_else(|| Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("blood-tree").join("live.index")))
}

/// Whether a scan of these drives by this process would read the file tables, which takes seconds.
fn is_fast(drives: &[String]) -> bool {
    volumes().iter().filter(|v| drives.iter().any(|drive| v.root == Path::new(&format!("{drive}\\")))).all(|v| !v.is_faster_as_admin)
}
