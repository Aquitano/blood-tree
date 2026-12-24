//! Finds files that exist more than once.

use std::cmp::Reverse;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;

use crate::report::{Report, id_runs};
use crate::scan::{Flags, NodeId, ROOT, Tree};
use crate::volumes::has_seek_penalty;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MatchBy {
    NameAndSize,
    NameSizeAndDate,
    /// Compares what is in the files, so names and dates do not matter.
    Content,
}

/// Files that are the same according to a [`MatchBy`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DuplicateGroup {
    pub ids: Vec<NodeId>,
    /// Size of one file.
    pub size: u64,
    wasted: u64,
}

impl DuplicateGroup {
    pub fn new(tree: &Tree, mut ids: Vec<NodeId>) -> DuplicateGroup {
        ids.sort_unstable();
        let allocated = || ids.iter().map(|&id| tree.allocated(id));
        let wasted = allocated().sum::<u64>() - allocated().max().unwrap_or(0);
        DuplicateGroup { size: tree.size(ids[0]), wasted, ids }
    }

    /// Bytes on disk that keeping only one of the files frees.
    pub fn wasted(&self) -> u64 {
        self.wasted
    }
}

/// How far reading the files has come. Only [`MatchBy::Content`] reads anything.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct DuplicateProgress {
    pub bytes_read: u64,
    /// Shrinks when the first and last bytes of files already differ.
    pub bytes_total: u64,
}

/// Bytes read from each end of a file before reading all of it.
const SAMPLE_BYTES: u64 = 16 << 10;
const READ_BYTES: usize = 1 << 20;

impl Report {
    /// Lists files of at least `min_size` bytes that match, most wasted space first.
    ///
    /// `on_progress` runs on worker threads and returns `false` to cancel, which returns the groups
    /// that were confirmed by then. Files that only exist in the cloud are never downloaded.
    pub fn duplicates(
        &self,
        by: MatchBy,
        min_size: u64,
        on_progress: impl Fn(DuplicateProgress) -> bool + Sync,
    ) -> Vec<DuplicateGroup> {
        let tree = &self.tree;
        let mut files: Vec<NodeId> =
            id_runs(tree).flat_map_iter(|ids| ids.filter(|&id| is_candidate(tree, id, by, min_size))).collect();

        let mut groups: Vec<DuplicateGroup> = match by {
            MatchBy::Content => {
                files.par_sort_unstable_by_key(|&id| (tree.size(id), id));
                let same_size: Vec<&[NodeId]> =
                    files.chunk_by(|&a, &b| tree.size(a) == tree.size(b)).filter(|group| group.len() > 1).collect();
                same_content(tree, &same_size, &on_progress)
            }
            MatchBy::NameAndSize | MatchBy::NameSizeAndDate => {
                let date = |id| if by == MatchBy::NameSizeAndDate { tree.info(id).modified } else { 0 };
                let order = |&a: &NodeId, &b: &NodeId| {
                    (tree.size(a), date(a)).cmp(&(tree.size(b), date(b))).then_with(|| compare_names(tree.name(a), tree.name(b)))
                };
                files.par_sort_unstable_by(order);
                files
                    .par_chunk_by(|a, b| order(a, b).is_eq())
                    .filter(|group| group.len() > 1)
                    .map(|group| DuplicateGroup::new(tree, group.to_vec()))
                    .collect()
            }
        };
        groups.par_sort_unstable_by_key(|g| (Reverse(g.wasted), g.ids[0]));
        groups
    }
}

fn is_candidate(tree: &Tree, id: NodeId, by: MatchBy, min_size: u64) -> bool {
    let flags = tree.info(id).flags;
    let skipped = [Flags::DIR, Flags::LINK, Flags::HARD_LINK].iter().any(|&f| flags.has(f));
    let must_read = by == MatchBy::Content;
    !skipped && tree.size(id) >= min_size.max(1) && !(must_read && flags.has(Flags::OFFLINE))
}

fn compare_names(a: &str, b: &str) -> std::cmp::Ordering {
    let lowercase = |name: &str| name.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
    if a.is_ascii() && b.is_ascii() {
        a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        lowercase(a).cmp(&lowercase(b))
    }
}

struct Reading<'a, F> {
    read: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    /// Held while reading a whole file from a disk that would otherwise seek between several.
    turn: Option<Mutex<()>>,
    on_progress: &'a F,
}

impl<F: Fn(DuplicateProgress) -> bool + Sync> Reading<'_, F> {
    /// Records bytes as done and returns whether to go on.
    fn advance(&self, bytes: u64) -> bool {
        let bytes_read = self.read.fetch_add(bytes, Ordering::Relaxed) + bytes;
        let progress = DuplicateProgress { bytes_read, bytes_total: self.total.load(Ordering::Relaxed) };
        if !(self.on_progress)(progress) {
            self.cancelled.store(true, Ordering::Relaxed);
        }
        !self.is_cancelled()
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// `same_size` holds groups of files whose sizes are equal.
fn same_content<F: Fn(DuplicateProgress) -> bool + Sync>(
    tree: &Tree,
    same_size: &[&[NodeId]],
    on_progress: &F,
) -> Vec<DuplicateGroup> {
    let sample_len = |size: u64| size.min(2 * SAMPLE_BYTES);
    let bytes = |group: &[NodeId], len: fn(u64) -> u64| len(tree.size(group[0])) * group.len() as u64;
    let reading = Reading {
        read: AtomicU64::new(0),
        total: AtomicU64::new(same_size.iter().map(|g| bytes(g, |size| size.min(2 * SAMPLE_BYTES))).sum()),
        cancelled: AtomicBool::new(false),
        turn: has_seek_penalty(Path::new(tree.name(ROOT))).then(Mutex::default),
        on_progress,
    };

    let same_ends: Vec<Vec<NodeId>> = same_size
        .par_iter()
        .flat_map(|group| {
            group_by_hash(tree, group, &reading, |path, size| {
                let hash = hash_ends(path, size).ok();
                reading.advance(sample_len(size)).then_some(hash).flatten()
            })
        })
        .collect();

    // The ends are everything there is to compare in a small file.
    let (small, large): (Vec<_>, Vec<_>) = same_ends.into_par_iter().partition(|g| tree.size(g[0]) <= 2 * SAMPLE_BYTES);
    reading.total.fetch_add(large.iter().map(|g| bytes(g, |size| size)).sum(), Ordering::Relaxed);
    let confirmed: Vec<Vec<NodeId>> = large
        .par_iter()
        .flat_map(|group| group_by_hash(tree, group, &reading, |path, size| hash_all(path, size, &reading).ok().flatten()))
        .collect();
    small.into_iter().chain(confirmed).map(|ids| DuplicateGroup::new(tree, ids)).collect()
}

/// Splits a group by hash and keeps the parts with more than one file. Files that cannot be read
/// drop out.
fn group_by_hash<F: Fn(DuplicateProgress) -> bool + Sync>(
    tree: &Tree,
    group: &[NodeId],
    reading: &Reading<F>,
    hash: impl Fn(&Path, u64) -> Option<blake3::Hash> + Sync,
) -> Vec<Vec<NodeId>> {
    if reading.is_cancelled() {
        return Vec::new();
    }
    let mut hashed: Vec<([u8; 32], NodeId)> = group
        .par_iter()
        .filter_map(|&id| hash(&tree.path(id), tree.size(id)).map(|h| (*h.as_bytes(), id)))
        .collect();
    hashed.sort_unstable();
    hashed.chunk_by(|a, b| a.0 == b.0).filter(|same| same.len() > 1).map(|same| same.iter().map(|&(_, id)| id).collect()).collect()
}

/// Opens a file only if it still has the size the scan saw and its contents are on this disk.
fn open_local(path: &Path, size: u64) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const OPEN_NO_RECALL: u32 = 0x0010_0000;
        const SEQUENTIAL_SCAN: u32 = 0x0800_0000;
        options.custom_flags(OPEN_NO_RECALL | SEQUENTIAL_SCAN);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const OFFLINE_OR_RECALL: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;
        if metadata.file_attributes() & OFFLINE_OR_RECALL != 0 {
            return Err(io::Error::other("the contents are in the cloud"));
        }
    }
    if metadata.len() != size {
        return Err(io::Error::other("the file changed after the scan"));
    }
    Ok(file)
}

fn hash_ends(path: &Path, size: u64) -> io::Result<blake3::Hash> {
    let mut file = open_local(path, size)?;
    let mut ends = Vec::with_capacity(2 * SAMPLE_BYTES as usize);
    if size <= 2 * SAMPLE_BYTES {
        file.read_to_end(&mut ends)?;
    } else {
        file.by_ref().take(SAMPLE_BYTES).read_to_end(&mut ends)?;
        file.seek(SeekFrom::End(-(SAMPLE_BYTES as i64)))?;
        file.take(SAMPLE_BYTES).read_to_end(&mut ends)?;
    }
    Ok(blake3::hash(&ends))
}

/// Returns `None` when cancelled.
fn hash_all<F: Fn(DuplicateProgress) -> bool + Sync>(
    path: &Path,
    size: u64,
    reading: &Reading<F>,
) -> io::Result<Option<blake3::Hash>> {
    let _turn = reading.turn.as_ref().map(|turn| turn.lock().unwrap_or_else(PoisonError::into_inner));
    let mut file = open_local(path, size)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; READ_BYTES.min(size as usize)];
    loop {
        let len = file.read(&mut buffer)?;
        if len == 0 {
            return Ok(Some(hasher.finalize()));
        }
        hasher.update(&buffer[..len]);
        if !reading.advance(len as u64) {
            return Ok(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn content_finds_copies_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let mut big = vec![7u8; 300_000];
        fs::write(dir.path().join("one.bin"), &big).unwrap();
        fs::write(dir.path().join("renamed copy.dat"), &big).unwrap();
        fs::hard_link(dir.path().join("one.bin"), dir.path().join("second name.bin")).unwrap();
        // Same size and same ends, so only reading the whole file tells it apart.
        big[150_000] = 8;
        fs::write(dir.path().join("almost.bin"), &big).unwrap();
        fs::write(dir.path().join("small a"), "hello").unwrap();
        fs::write(dir.path().join("small b"), "hello").unwrap();
        fs::write(dir.path().join("small c"), "help!").unwrap();

        let report = Report::scan(dir.path(), |_| true).unwrap();
        let groups = report.duplicates(MatchBy::Content, 0, |_| true);
        assert_eq!(groups.iter().map(|g| (g.size, g.ids.len())).collect::<Vec<_>>(), [(300_000, 2), (5, 2)]);
        assert_eq!(groups[0].wasted(), report.tree.allocated(groups[0].ids[0]));
        assert!(!groups[0].ids.iter().any(|&id| report.tree.name(id) == "almost.bin"));

        assert_eq!(report.duplicates(MatchBy::Content, 1000, |_| true).len(), 1);
        assert_eq!(report.duplicates(MatchBy::Content, 0, |_| false), []);
    }

    #[test]
    fn names_ignore_case_and_dates_can_matter() {
        let report = Report::new(crate::import::sample_tree(
            r#""C:\r\a\Song.mp3",10,4096,2026/12/24 12:12:33,32,0,0
"C:\r\b\song.MP3",10,4096,2025/12/24 12:12:33,32,0,0
"C:\r\c\song.mp3",11,4096,2026/12/24 12:12:33,32,0,0
"C:\r\d\song.mp3",10,04096,2026/12/24 12:12:33,32,0,0"#,
        ));
        let groups = report.duplicates(MatchBy::NameAndSize, 0, |_| true);
        assert_eq!(groups.iter().map(|g| (g.ids.len(), g.wasted())).collect::<Vec<_>>(), [(2, 4096)]);
        assert_eq!(report.duplicates(MatchBy::NameSizeAndDate, 0, |_| true), []);
    }
}
