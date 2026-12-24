//! A finished scan plus everything derived from it once, off the UI thread.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;

use rayon::prelude::*;

use crate::kind::{Kind, extension};
use crate::names::NameIndex;
use crate::scan::{NodeId, Progress, ROOT, ScanError, ScanOptions, Tree};

const LARGEST_FILES: usize = 1000;
pub(crate) const IDS_PER_TASK: u32 = 1 << 16;

/// All files that share an extension.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TypeTotal {
    /// Lowercase and without the dot. Empty for files that have none.
    pub extension: String,
    pub kind: Kind,
    pub bytes: u64,
    pub files: u64,
}

pub struct Report {
    pub tree: Tree,
    /// Node ids where every folder's children are sorted by space used, largest first.
    by_size: Vec<NodeId>,
    pub largest: Vec<NodeId>,
    pub kinds: [u64; Kind::ALL.len()],
    pub unreadable: usize,
    /// Sorted by bytes, largest first.
    pub types: Vec<TypeTotal>,
    /// Built by the first search.
    names: OnceLock<NameIndex>,
}

impl Report {
    pub fn scan(root: &Path, on_progress: impl FnMut(Progress) -> bool) -> Result<Report, ScanError> {
        Tree::scan(root, on_progress).map(Report::new)
    }

    pub fn scan_with(root: &Path, options: &ScanOptions, on_progress: impl FnMut(Progress) -> bool) -> Result<Report, ScanError> {
        Tree::scan_with(root, options, on_progress).map(Report::new)
    }

    pub fn new(tree: Tree) -> Report {
        let (by_size, summary) = rayon::join(|| sort_by_size(&tree), || Summary::of(&tree));
        let mut types: Vec<TypeTotal> = summary
            .types
            .into_iter()
            .map(|(extension, (bytes, files))| TypeTotal { kind: Kind::of_extension(&extension), extension, bytes, files })
            .collect();
        types.par_sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.extension.cmp(&b.extension)));
        let mut kinds = [0; Kind::ALL.len()];
        for t in &types {
            kinds[t.kind as usize] += t.bytes;
        }
        Report { by_size, largest: summary.largest, kinds, unreadable: summary.unreadable, types, names: OnceLock::new(), tree }
    }

    pub(crate) fn names(&self) -> &NameIndex {
        self.names.get_or_init(|| NameIndex::new(&self.tree))
    }

    pub fn children_by_size(&self, id: NodeId) -> &[NodeId] {
        let children = self.tree.children(id);
        &self.by_size[children.start as usize..children.end as usize]
    }

    /// Space used as a fraction of the parent folder.
    pub fn share(&self, id: NodeId) -> f32 {
        let parent = self.tree.parent(id).unwrap_or(ROOT);
        match self.tree.allocated(parent) {
            0 => 0.0,
            total => (self.tree.counted(id) as f64 / total as f64) as f32,
        }
    }
}

/// Every id, cut into runs that are worth handing to another thread.
pub(crate) fn id_runs(tree: &Tree) -> impl IndexedParallelIterator<Item = Range<NodeId>> + use<> {
    let end = tree.ids().end;
    (0..end.div_ceil(IDS_PER_TASK)).into_par_iter().map(move |run| run * IDS_PER_TASK..end.min((run + 1) * IDS_PER_TASK))
}

/// Cuts `ids` down to the `limit` that use the most space, largest first.
pub(crate) fn keep_largest(tree: &Tree, ids: &mut Vec<NodeId>, limit: usize) {
    let order = |&id: &NodeId| (Reverse(tree.counted(id)), id);
    if ids.len() > limit {
        if limit > 0 {
            ids.select_nth_unstable_by_key(limit - 1, order);
        }
        ids.truncate(limit);
    }
    ids.par_sort_unstable_by_key(order);
}

fn sort_by_size(tree: &Tree) -> Vec<NodeId> {
    let mut ids: Vec<NodeId> = tree.ids().collect();
    // Siblings are contiguous, so a run with one parent is exactly one folder.
    ids[1..].par_chunk_by_mut(|&a, &b| tree.info(a).parent == tree.info(b).parent).for_each(|siblings| {
        siblings.sort_unstable_by_key(|&id| (Reverse(tree.counted(id)), id));
    });
    ids
}

#[derive(Default)]
struct Summary {
    /// Bytes and files for each lowercase extension.
    types: HashMap<String, (u64, u64)>,
    largest: Vec<NodeId>,
    unreadable: usize,
}

impl Summary {
    fn of(tree: &Tree) -> Summary {
        id_runs(tree)
            .fold(Summary::default, |summary, ids| summary.add(tree, ids))
            .reduce(Summary::default, |a, b| a.merge(tree, b))
    }

    fn add(mut self, tree: &Tree, ids: Range<NodeId>) -> Summary {
        let mut lowercase = String::new();
        for id in ids {
            self.unreadable += usize::from(tree.is_unreadable(id));
            if tree.is_dir(id) {
                continue;
            }
            self.largest.push(id);
            lowercase.clear();
            lowercase.push_str(extension(tree.name(id)));
            lowercase.make_ascii_lowercase();
            let bytes = tree.counted(id);
            match self.types.get_mut(lowercase.as_str()) {
                Some(total) => *total = (total.0 + bytes, total.1 + 1),
                None => {
                    self.types.insert(lowercase.clone(), (bytes, 1));
                }
            }
        }
        keep_largest(tree, &mut self.largest, LARGEST_FILES);
        self
    }

    fn merge(self, tree: &Tree, other: Summary) -> Summary {
        let (mut into, from) = if self.types.len() >= other.types.len() { (self, other) } else { (other, self) };
        for (extension, (bytes, files)) in from.types {
            let total = into.types.entry(extension).or_default();
            *total = (total.0 + bytes, total.1 + files);
        }
        into.largest.extend(from.largest);
        keep_largest(tree, &mut into.largest, LARGEST_FILES);
        into.unreadable += from.unreadable;
        into
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::sample_tree;

    #[test]
    fn totals_types_and_order_agree_with_the_tree() {
        let report = Report::new(sample_tree(
            r#""C:\r\",0,0,,16,0,0
"C:\r\a.TXT",10,4096,,32,0,0
"C:\r\sub\b.txt",20,8192,,32,0,0
"C:\r\sub\again.txt",20,08192,,32,0,0
"C:\r\movie.mkv",9000,12288,,32,0,0
"C:\r\noext",1,4096,,32,0,0"#,
        ));
        let name = |&id: &NodeId| report.tree.name(id).to_owned();

        assert_eq!(report.children_by_size(ROOT).iter().map(name).collect::<Vec<_>>(), ["movie.mkv", "sub", "a.TXT", "noext"]);
        assert_eq!(report.largest.iter().map(name).collect::<Vec<_>>(), ["movie.mkv", "b.txt", "a.TXT", "noext", "again.txt"]);
        let types: Vec<_> = report.types.iter().map(|t| (t.extension.as_str(), t.bytes, t.files)).collect();
        assert_eq!(types, [("mkv", 12288, 1), ("txt", 12288, 3), ("", 4096, 1)]);
        assert_eq!(report.kinds[Kind::Document as usize], 12288, "a second name for the same file adds nothing");
    }
}
