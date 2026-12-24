//! Saves finished scans to compact files and compares two of them.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;

use bytemuck::Pod;
use jiff::Timestamp;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::scan::{Flags, LayoutError, Node, NodeId, ROOT, Tree};

/// The first bytes of every snapshot file.
pub const MAGIC: &[u8] = b"blood-tree snapshot 1\n";

const LEVEL: i32 = 3;
const FRAME_BYTES: usize = 4 << 20;

#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("could not read the snapshot: {0}")]
    Io(#[from] io::Error),
    #[error("this file is not a blood-tree snapshot")]
    NotASnapshot,
    #[error("the snapshot is damaged or incomplete")]
    Damaged,
}

impl From<LayoutError> for SnapshotError {
    fn from(_: LayoutError) -> Self {
        SnapshotError::Damaged
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    root: String,
    saved: Timestamp,
    nodes: usize,
    name_bytes: usize,
}

pub struct Snapshot {
    pub tree: Tree,
    pub saved: Timestamp,
}

/// Writes one line of JSON, then each field of all nodes as frames of zstd with their lengths.
pub fn save(tree: &Tree, saved: Timestamp, mut out: impl Write) -> io::Result<()> {
    let names: String = tree.ids().filter(|&id| id != ROOT).map(|id| tree.name(id)).collect();
    let header = Header { root: tree.name(ROOT).to_owned(), saved, nodes: tree.ids().len(), name_bytes: names.len() };
    out.write_all(MAGIC)?;
    writeln!(out, "{}", serde_json::to_string(&header)?)?;

    write_block(&mut out, &column(tree, |_, n| n.size))?;
    write_block(&mut out, &column(tree, |_, n| n.allocated))?;
    write_block(&mut out, &column(tree, |_, n| n.first_child))?;
    write_block(&mut out, &column(tree, |_, n| n.child_count))?;
    write_block(&mut out, &column(tree, |_, n| n.files))?;
    write_block(&mut out, &column(tree, |_, n| n.dirs))?;
    write_block(&mut out, &column(tree, |_, n| n.modified))?;
    write_block(&mut out, &column(tree, |_, n| n.flags.0))?;
    write_block(&mut out, &column(tree, |id, _| if id == ROOT { 0 } else { tree.name(id).len() as u16 }))?;
    write_block(&mut out, names.as_bytes())?;
    out.flush()
}

fn column<T: Send>(tree: &Tree, field: impl Fn(NodeId, &Node) -> T + Sync) -> Vec<T> {
    tree.ids().into_par_iter().map(|id| field(id, tree.info(id))).collect()
}

fn write_block<T: Pod + Sync>(out: &mut impl Write, values: &[T]) -> io::Result<()> {
    let bytes: &[u8] = bytemuck::cast_slice(values);
    let frames: Vec<Vec<u8>> = bytes.par_chunks(FRAME_BYTES).map(|c| zstd::bulk::compress(c, LEVEL)).collect::<io::Result<_>>()?;
    frames.iter().try_for_each(|frame| {
        out.write_all(&(frame.len() as u32).to_le_bytes())?;
        out.write_all(frame)
    })
}

pub fn load(input: impl Read) -> Result<Snapshot, SnapshotError> {
    let mut input = BufReader::with_capacity(1 << 20, input);
    let mut magic = Vec::new();
    input.by_ref().take(MAGIC.len() as u64).read_to_end(&mut magic)?;
    if magic != MAGIC {
        return Err(SnapshotError::NotASnapshot);
    }
    let mut header = String::new();
    input.read_line(&mut header)?;
    let header: Header = serde_json::from_str(&header).map_err(|_| SnapshotError::Damaged)?;

    let n = header.nodes;
    let sizes: Vec<u64> = read_block(&mut input, n)?;
    let allocated: Vec<u64> = read_block(&mut input, n)?;
    let first_children: Vec<u32> = read_block(&mut input, n)?;
    let child_counts: Vec<u32> = read_block(&mut input, n)?;
    let files: Vec<u32> = read_block(&mut input, n)?;
    let dirs: Vec<u32> = read_block(&mut input, n)?;
    let modified: Vec<u32> = read_block(&mut input, n)?;
    let flags: Vec<u16> = read_block(&mut input, n)?;
    let name_lens: Vec<u16> = read_block(&mut input, n)?;
    let names = String::from_utf8(read_block(&mut input, header.name_bytes)?).map_err(|_| SnapshotError::Damaged)?;

    let mut name_start = 0u32;
    let mut nodes = Vec::with_capacity(n);
    for id in 0..n {
        nodes.push(Node {
            size: sizes[id],
            allocated: allocated[id],
            parent: u32::MAX,
            first_child: first_children[id],
            child_count: child_counts[id],
            files: files[id],
            dirs: dirs[id],
            modified: modified[id],
            flags: Flags(flags[id]),
            name_off: name_start,
            name_len: name_lens[id],
        });
        name_start = name_start.checked_add(name_lens[id].into()).ok_or(SnapshotError::Damaged)?;
    }
    for id in 0..n {
        let first = first_children[id] as usize;
        let children = nodes.get_mut(first..first + child_counts[id] as usize).ok_or(SnapshotError::Damaged)?;
        children.iter_mut().for_each(|c| c.parent = id as u32);
    }
    Ok(Snapshot { tree: Tree::from_nodes(PathBuf::from(header.root), nodes, names)?, saved: header.saved })
}

/// Reads exactly `count` values, never trusting the file about how much memory that takes.
fn read_block<T: Pod + Send>(input: &mut impl Read, count: usize) -> Result<Vec<T>, SnapshotError> {
    let expected = count.checked_mul(size_of::<T>()).ok_or(SnapshotError::Damaged)?;
    let mut frames = Vec::new();
    for _ in 0..expected.div_ceil(FRAME_BYTES) {
        let mut len = [0; 4];
        input.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len);
        let mut frame = Vec::new();
        if input.take(len.into()).read_to_end(&mut frame)? != len as usize {
            return Err(SnapshotError::Damaged);
        }
        frames.push(frame);
    }
    let frames: Vec<Vec<u8>> =
        frames.par_iter().map(|f| zstd::bulk::decompress(f, FRAME_BYTES)).collect::<io::Result<_>>().map_err(|_| SnapshotError::Damaged)?;
    let bytes = frames.concat();
    if bytes.len() != expected {
        return Err(SnapshotError::Damaged);
    }
    Ok(bytemuck::allocation::pod_collect_to_vec(&bytes))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Added,
    Removed,
    Grown,
    Shrunk,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Change {
    pub path: PathBuf,
    pub is_dir: bool,
    /// Bytes on disk in the older scan.
    pub before: u64,
    /// Bytes on disk in the newer scan.
    pub after: u64,
    pub kind: ChangeKind,
}

impl Change {
    pub fn delta(&self) -> i64 {
        self.after as i64 - self.before as i64
    }
}

/// What differs between two scans of the same folder, largest difference first.
///
/// New and removed folders are listed without their contents. A changed folder is left out when a
/// single item inside it accounts for nearly all of its change, because that item says more.
pub fn compare(before: &Tree, after: &Tree) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut level = vec![(ROOT, ROOT)];
    while !level.is_empty() {
        let compared: Vec<_> = level.par_iter().map(|&(old, new)| compare_folder(before, after, old, new)).collect();
        level.clear();
        for (found, folders) in compared {
            changes.extend(found);
            level.extend(folders);
        }
    }
    changes.par_sort_unstable_by(|a, b| {
        Reverse(a.delta().unsigned_abs()).cmp(&Reverse(b.delta().unsigned_abs())).then_with(|| a.path.cmp(&b.path))
    });
    changes
}

/// Returns the changes directly inside a folder, and the folders inside it that exist in both scans.
fn compare_folder(before: &Tree, after: &Tree, old: NodeId, new: NodeId) -> (Vec<Change>, Vec<(NodeId, NodeId)>) {
    let mut gone: HashMap<(&str, bool), NodeId> = before.children(old).map(|id| ((before.name(id), before.is_dir(id)), id)).collect();
    let mut changes = Vec::new();
    let mut folders = Vec::new();
    let mut largest_inside = 0;
    let mut note = |tree: &Tree, id: NodeId, was: u64, is: u64, kind: ChangeKind, listed: bool| {
        let change = is as i64 - was as i64;
        if change.unsigned_abs() > i64::unsigned_abs(largest_inside) {
            largest_inside = change;
        }
        if listed && change != 0 {
            changes.push(Change { path: tree.path(id), is_dir: tree.is_dir(id), before: was, after: is, kind });
        }
    };
    for id in after.children(new) {
        match gone.remove(&(after.name(id), after.is_dir(id))) {
            None => note(after, id, 0, after.counted(id), ChangeKind::Added, true),
            Some(was) => {
                // Which name of a hard-linked file gets counted can differ from scan to scan.
                let (was_bytes, is_bytes) = (before.allocated(was), after.allocated(id));
                let kind = if is_bytes > was_bytes { ChangeKind::Grown } else { ChangeKind::Shrunk };
                note(after, id, was_bytes, is_bytes, kind, !after.is_dir(id));
                if after.is_dir(id) {
                    folders.push((was, id));
                }
            }
        }
    }
    for id in gone.into_values() {
        note(before, id, before.counted(id), 0, ChangeKind::Removed, true);
    }

    let (was, is) = (before.allocated(old), after.allocated(new));
    let change = is as i64 - was as i64;
    let is_explained = largest_inside.signum() == change.signum() && largest_inside.unsigned_abs() >= change.unsigned_abs() / 10 * 9;
    if new != ROOT && change != 0 && !is_explained {
        let kind = if change > 0 { ChangeKind::Grown } else { ChangeKind::Shrunk };
        changes.push(Change { path: after.path(new), is_dir: true, before: was, after: is, kind });
    }
    (changes, folders)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::import::sample_tree;

    const BEFORE: &str = r#""C:\r\logs\a.log",100,1000,2026/12/24 12:12:33,32,0,0
"C:\r\logs\b.log",100,1000,,34,0,0
"C:\r\deep\er\film.mkv",100,5000,,32,0,0
"C:\r\old\x.zip",100,700,,32,0,0
"C:\r\same ü.txt",100,4096,,32,0,0"#;

    #[test]
    fn a_saved_scan_loads_unchanged() {
        let tree = sample_tree(BEFORE);
        let saved = Timestamp::from_second(1_800_000_000).unwrap();
        let mut file = Vec::new();
        save(&tree, saved, &mut file).unwrap();
        let loaded = load(file.as_slice()).unwrap();

        assert_eq!(loaded.saved, saved);
        let describe = |t: &Tree| t.ids().map(|id| (t.path(id), format!("{:?}", t.info(id)))).collect::<Vec<_>>();
        assert_eq!(describe(&loaded.tree), describe(&tree));
        assert!(matches!(load(&file[..file.len() - 9]), Err(SnapshotError::Damaged | SnapshotError::Io(_))));
        assert!(matches!(load(&b"File Name,Size"[..]), Err(SnapshotError::NotASnapshot)));
    }

    #[test]
    fn comparing_names_the_most_specific_cause() {
        let after = sample_tree(
            r#""C:\r\logs\a.log",100,3000,,32,0,0
"C:\r\logs\b.log",100,3000,,32,0,0
"C:\r\deep\er\film.mkv",100,9000,,32,0,0
"C:\r\new\y.zip",100,600,,32,0,0
"C:\r\same ü.txt",100,4096,,32,0,0"#,
        );
        let changes = compare(&sample_tree(BEFORE), &after);
        let short: Vec<_> = changes.iter().map(|c| (c.path.to_str().unwrap(), c.kind, c.delta())).collect();
        assert_eq!(
            short,
            [
                (r"C:\r\deep\er\film.mkv", ChangeKind::Grown, 4000),
                (r"C:\r\logs", ChangeKind::Grown, 4000),
                (r"C:\r\logs\a.log", ChangeKind::Grown, 2000),
                (r"C:\r\logs\b.log", ChangeKind::Grown, 2000),
                (r"C:\r\old", ChangeKind::Removed, -700),
                (r"C:\r\new", ChangeKind::Added, 600),
            ]
        );
    }
}
