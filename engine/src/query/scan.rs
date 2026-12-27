//! Answers queries from a finished scan.

use std::ops::Range;
use std::path::MAIN_SEPARATOR_STR;

use jiff::tz::TimeZone;
use rayon::prelude::*;

use super::{Pattern, Query, Test, file_contains, utf16_len};
use crate::names::{NameIndex, fold};
use crate::report::{Report, id_runs, keep_largest};
use crate::scan::{NodeId, ROOT, Tree};

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Matches {
    /// Largest first, at most as many as asked for.
    pub ids: Vec<NodeId>,
    pub total: usize,
    /// Space used by all matches, counting nothing twice.
    pub bytes: u64,
}

impl Report {
    /// Finds everything below the root that matches. An empty query matches everything.
    pub fn search(&self, query: &Query, limit: usize) -> Matches {
        let tree = &self.tree;
        let names = self.names();
        // Each worker gets its own copy because threads that share a `Regex` wait for each other.
        let mut found: Vec<Vec<NodeId>> =
            id_runs(tree).map_init(|| query.clone(), |query, ids| matching(tree, names, query, ids)).collect();

        let mut is_match = Vec::new();
        for &id in found.iter().flatten().filter(|&&id| tree.is_dir(id)) {
            is_match.resize(tree.ids().len(), false);
            is_match[id as usize] = true;
        }
        let inside_a_match = |id| {
            !is_match.is_empty() && std::iter::successors(tree.parent(id), |&up| tree.parent(up)).any(|up| is_match[up as usize])
        };
        let bytes = found.par_iter().flatten_iter().filter(|&&id| !inside_a_match(id)).map(|&id| tree.counted(id)).sum();
        let total = found.iter().map(Vec::len).sum();

        found.par_iter_mut().for_each(|ids| keep_largest(tree, ids, limit));
        let mut ids = found.concat();
        keep_largest(tree, &mut ids, limit);
        Matches { ids, total, bytes }
    }
}

struct Item<'a> {
    tree: &'a Tree,
    id: NodeId,
    name: &'a str,
    names: &'a NameIndex,
    folder: &'a Folder,
}

/// The paths around the current item. Each is filled in only if the query needs it.
#[derive(Default)]
struct Folder {
    id: Option<NodeId>,
    len: usize,
    /// UTF-16 units in the folder's path.
    units: u64,
    path: String,
    folded_len: usize,
    folded_path: String,
}

fn matching(tree: &Tree, names: &NameIndex, query: &Query, ids: Range<NodeId>) -> Vec<NodeId> {
    let mut found = Vec::new();
    if let Some((needles, is_whole_query)) = query.needles() {
        needles.iter().for_each(|needle| names.find(&ids, needle, &mut found));
        if needles.len() > 1 {
            found.sort_unstable();
            found.dedup();
        }
        return if is_whole_query { found } else { check(tree, names, query, found.into_iter()) };
    }
    check(tree, names, query, ids.filter(|&id| id != ROOT))
}

fn check(tree: &Tree, names: &NameIndex, query: &Query, ids: impl Iterator<Item = NodeId>) -> Vec<NodeId> {
    let is_exact = |test: &Test| matches!(test, Test::Path(Pattern::Regex(_) | Pattern::Exact(_)));
    let needs_path = query.expr.any(&|t| is_exact(t) || matches!(t, Test::PathLength(_)));
    let needs_folded = query.expr.any(&|t| !is_exact(t) && matches!(t, Test::Path(_) | Test::Inside(_)));
    let mut folder = Folder::default();
    let mut found = Vec::new();
    for id in ids {
        let name = tree.name(id);
        if needs_path || needs_folded {
            let parent = tree.parent(id);
            if folder.id != parent {
                let path = tree.folder_path(parent.unwrap_or(ROOT)).replace(tree.separator(), MAIN_SEPARATOR_STR);
                let folded_path = fold(&path);
                folder = Folder { id: parent, len: path.len(), units: utf16_len(&path), path, folded_len: folded_path.len(), folded_path };
            }
            let end = if tree.is_dir(id) { MAIN_SEPARATOR_STR } else { "" };
            if needs_path {
                folder.path.truncate(folder.len);
                folder.path.extend([name, end]);
            }
            if needs_folded {
                folder.folded_path.truncate(folder.folded_len);
                folder.folded_path.extend([names.name(id).trim_matches('\0'), end]);
            }
        }
        let item = Item { tree, id, name, names, folder: &folder };
        if query.expr.check(&mut |test| Some(test.matches(&item, &query.zone))) == Some(true) {
            found.push(id);
        }
    }
    found
}

impl Test {
    fn matches(&self, item: &Item, zone: &TimeZone) -> bool {
        let node = item.tree.info(item.id);
        let on_name = self.on_name(item.name, item.names.name(item.id));
        if let Some(answer) = on_name.or_else(|| self.on_info(node.size, node.modified, node.flags, zone)) {
            return answer;
        }
        match self {
            Test::Path(pattern) => pattern.matches(&item.folder.path, &item.folder.folded_path),
            Test::Inside(needle) => needle.is_in(&item.folder.folded_path[..item.folder.folded_len]),
            Test::Allocated(bounds) => bounds.contains(&node.allocated),
            Test::PathLength(bounds) => bounds.contains(&(item.folder.units + utf16_len(item.name))),
            Test::Empty { .. } => item.tree.is_dir(item.id) && node.files == 0 && node.dirs == 0 && !item.tree.is_link(item.id) && !item.tree.is_unreadable(item.id),
            Test::Depth(bounds) => bounds.contains(&(std::iter::successors(item.tree.parent(item.id), |&up| item.tree.parent(up)).count() as u64)),
            Test::Content { text, case } => !item.tree.is_dir(item.id) && file_contains(&item.tree.path(item.id), text, *case),
            _ => unreachable!("the parser keeps these for the live index"),
        }
    }
}
