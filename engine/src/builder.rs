//! Lays out files and folders that arrive in any order the way [`Tree`] needs them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::scan::{Flags, LayoutError, Node, NodeId, ROOT, Tree};

struct Entry {
    node: Node,
    name_start: u32,
    name_len: u16,
    /// The totals in `node` are complete, so the children must not be added to them.
    has_totals: bool,
}

pub(crate) struct Builder {
    /// `node.parent` holds the parent's entry index until `finish`.
    entries: Vec<Entry>,
    names: String,
}

pub(crate) const TOP: usize = 0;

impl Builder {
    pub fn new() -> Builder {
        let mut builder = Builder { entries: Vec::new(), names: String::new() };
        builder.add_folder(TOP, "");
        builder
    }

    /// Adds an item whose `node` already holds its final numbers.
    pub fn add(&mut self, parent: usize, name: &str, node: Node) -> usize {
        let name_start = self.names.len() as u32;
        self.names.push_str(name);
        let node = Node { parent: parent as u32, first_child: 0, child_count: 0, ..node };
        self.entries.push(Entry { node, name_start, name_len: name.len() as u16, has_totals: true });
        self.entries.len() - 1
    }

    /// Adds a folder whose totals are the sum of what ends up inside it.
    pub fn add_folder(&mut self, parent: usize, name: &str) -> usize {
        let at = self.add(parent, name, Node { flags: Flags::DIR, ..Node::default() });
        self.entries[at].has_totals = false;
        at
    }

    pub fn set_totals(&mut self, at: usize, node: Node) {
        let entry = &mut self.entries[at];
        entry.node = Node { parent: entry.node.parent, ..node };
        entry.has_totals = true;
    }

    pub fn is_known(&self, at: usize) -> bool {
        self.entries[at].has_totals
    }

    /// The folder that is the only thing inside `at`.
    pub fn only_folder_in(&self, at: usize) -> Option<usize> {
        let mut inside = (1..self.entries.len()).filter(|&i| self.entries[i].node.parent as usize == at);
        let first = inside.next()?;
        (inside.next().is_none() && self.entries[first].node.flags.has(Flags::DIR)).then_some(first)
    }

    fn name(&self, at: usize) -> &str {
        let e = &self.entries[at];
        &self.names[e.name_start as usize..e.name_start as usize + e.name_len as usize]
    }

    /// Entry indices grouped by parent, and where each parent's group starts.
    fn by_parent(&self) -> (Vec<u32>, Vec<u32>) {
        let mut starts = vec![0u32; self.entries.len() + 1];
        for e in &self.entries[1..] {
            starts[e.node.parent as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut next = starts.clone();
        let mut grouped = vec![0u32; self.entries.len() - 1];
        for (at, e) in self.entries.iter().enumerate().skip(1) {
            let slot = &mut next[e.node.parent as usize];
            grouped[*slot as usize] = at as u32;
            *slot += 1;
        }
        (grouped, starts)
    }

    /// Builds the tree below `top`, which becomes the root and is shown as `root`.
    pub fn finish(self, top: usize, root: &Path) -> Result<Tree, LayoutError> {
        let (grouped, starts) = self.by_parent();
        let mut nodes = vec![Node { parent: u32::MAX, name_off: 0, name_len: 0, ..self.entries[top].node }];
        let mut order = vec![top as u32];
        let mut names = String::with_capacity(self.names.len());
        let mut at = 0;
        while at < order.len() {
            let entry = order[at] as usize;
            let children = &grouped[starts[entry] as usize..starts[entry + 1] as usize];
            nodes[at].first_child = nodes.len() as u32;
            nodes[at].child_count = children.len() as u32;
            for &child in children {
                let e = &self.entries[child as usize];
                nodes.push(Node { parent: at as NodeId, name_off: names.len() as u32, name_len: e.name_len, ..e.node });
                names.push_str(self.name(child as usize));
            }
            order.extend_from_slice(children);
            at += 1;
        }
        for id in (1..nodes.len()).rev() {
            let n = nodes[id];
            let parent = n.parent as usize;
            if self.entries[order[parent] as usize].has_totals {
                continue;
            }
            let up = &mut nodes[parent];
            up.files += n.files;
            up.dirs += n.dirs + u32::from(n.flags.has(Flags::DIR));
            up.modified = up.modified.max(n.modified);
            if !n.flags.has(Flags::HARD_LINK) {
                up.size += n.size;
                up.allocated += n.allocated;
            }
        }
        Tree::from_nodes(PathBuf::from(root), nodes, names)
    }
}

impl Tree {
    /// The path with a separator at its end.
    pub(crate) fn folder_path(&self, id: NodeId) -> String {
        let mut above: Vec<&str> = std::iter::successors(Some(id), |&up| self.parent(up)).map(|up| self.name(up)).collect();
        let mut path = above.pop().unwrap_or_default().to_owned();
        let separator = self.separator();
        if !path.ends_with(separator) {
            path.push_str(separator);
        }
        for name in above.into_iter().rev() {
            path.push_str(name);
            path.push_str(separator);
        }
        path
    }

    /// The folder at `path`, given in full or relative to the root. Paths from Windows ignore ASCII case.
    pub fn find_path(&self, path: &Path) -> Option<NodeId> {
        let is_windows = self.separator() == "\\";
        let is_separator = |c| c == '/' || (is_windows && c == '\\');
        let is_part = |part: &&str| !matches!(*part, "" | ".");
        let same = |a: &str, b: &str| if is_windows { a.eq_ignore_ascii_case(b) } else { a == b };

        let path = path.to_str()?;
        let mut wanted = path.split(is_separator).filter(is_part);
        if path.starts_with(is_separator) || (is_windows && path.contains(':')) {
            let mut root = self.name(ROOT).split(is_separator).filter(is_part);
            if !root.all(|part| wanted.next().is_some_and(|w| same(part, w))) {
                return None;
            }
        }
        wanted.try_fold(ROOT, |at, part| self.children(at).find(|&child| same(self.name(child), part)))
    }

    /// Copies one folder out as a tree of its own.
    pub fn subtree(&self, folder: NodeId) -> Result<Tree, LayoutError> {
        let mut builder = Builder::new();
        builder.set_totals(TOP, *self.info(folder));
        let mut pending = vec![(folder, TOP)];
        while let Some((id, parent)) = pending.pop() {
            for child in self.children(id) {
                let at = builder.add(parent, self.name(child), *self.info(child));
                if self.is_dir(child) {
                    pending.push((child, at));
                }
            }
        }
        builder.finish(TOP, &self.path(folder))
    }

    /// Copies the tree without `gone` and everything inside them, and lists the new id of each old one.
    /// The root always stays.
    pub fn without(&self, gone: &[NodeId]) -> Result<(Tree, Vec<Option<NodeId>>), LayoutError> {
        let gone: HashSet<NodeId> = gone.iter().copied().collect();
        let mut nodes = vec![*self.info(ROOT)];
        nodes[0].child_count = 0;
        let mut names = String::new();
        let mut ids = vec![Some(ROOT)];
        let mut uncounted: HashMap<_, u32> = HashMap::new();
        for id in self.ids().skip(1) {
            let node = self.info(id);
            let is_gone = gone.contains(&id) || ids[node.parent as usize].is_none();
            if is_gone && !node.flags.has(Flags::DIR) && !node.flags.has(Flags::HARD_LINK) {
                *uncounted.entry(same_file(node)).or_default() += 1;
            }
            // Folders come before what is in them, so the parent already has its new id.
            let Some(parent) = ids[node.parent as usize] else {
                ids.push(None);
                continue;
            };
            if gone.contains(&id) {
                ids.push(None);
                let is_dir = u32::from(node.flags.has(Flags::DIR));
                let bytes = if node.flags.has(Flags::HARD_LINK) { (0, 0) } else { (node.size, node.allocated) };
                let mut above = Some(parent);
                while let Some(at) = above {
                    let folder = &mut nodes[at as usize];
                    folder.files = folder.files.saturating_sub(node.files);
                    folder.dirs = folder.dirs.saturating_sub(node.dirs + is_dir);
                    folder.size = folder.size.saturating_sub(bytes.0);
                    folder.allocated = folder.allocated.saturating_sub(bytes.1);
                    above = (at != ROOT).then_some(folder.parent);
                }
                continue;
            }
            let new = nodes.len() as NodeId;
            ids.push(Some(new));
            let folder = &mut nodes[parent as usize];
            if folder.child_count == 0 {
                folder.first_child = new;
            }
            folder.child_count += 1;
            nodes.push(Node { parent, first_child: 0, child_count: 0, name_off: names.len() as u32, ..*node });
            names.push_str(self.name(id));
        }
        // A file whose counted name went still takes its space under another name. The scan does not say
        // which names belong together, so this goes by what all names of a file share.
        for at in 1..nodes.len() {
            let node = nodes[at];
            if !node.flags.has(Flags::HARD_LINK) {
                continue;
            }
            let Some(left) = uncounted.get_mut(&same_file(&node)).filter(|left| **left > 0) else { continue };
            *left -= 1;
            nodes[at].flags = Flags(node.flags.0 & !Flags::HARD_LINK.0);
            let mut above = Some(node.parent);
            while let Some(up) = above {
                let folder = &mut nodes[up as usize];
                folder.size += node.size;
                folder.allocated += node.allocated;
                above = (up != ROOT).then_some(folder.parent);
            }
        }
        Ok((Tree::from_nodes(self.path(ROOT), nodes, names)?, ids))
    }
}

fn same_file(node: &Node) -> (u64, u64, u32) {
    (node.size, node.allocated, node.modified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::sample_tree;

    #[test]
    fn folders_are_found_by_the_rules_of_the_system_that_was_scanned() {
        let windows = sample_tree("\"C:\\r\\Foo\\a.txt\",1,1,,32,0,0\n\"C:\\r\\b.txt\",1,1,,32,0,0");
        let foo = windows.find_path(Path::new(r"c:\R\foo")).unwrap();
        assert_eq!((windows.find_path(Path::new("foo")), windows.path(foo)), (Some(foo), PathBuf::from(r"C:\r\Foo")));
        assert_eq!(windows.find_path(Path::new(r"D:\r\Foo")), None);

        let linux = sample_tree("\"/r/Foo/a.txt\",1,1,,32,0,0\n\"/r/foo/b\\c.txt\",1,1,,32,0,0");
        for path in ["/r/Foo", "/r/foo", "/r/foo/b\\c.txt"] {
            assert_eq!(linux.path(linux.find_path(Path::new(path)).unwrap()), PathBuf::from(path));
        }
        assert_eq!(linux.find_path(Path::new("FOO")), None);
    }

    #[test]
    fn removed_items_leave_the_totals_above_them() {
        let tree = sample_tree(
            r#""C:\r\",100,16384,,16,3,2
"C:\r\a\",80,12288,,16,2,1
"C:\r\a\b\",50,8192,,16,1,0
"C:\r\a\b\deep.bin",50,8192,,32,0,0
"C:\r\a\next.bin",30,4096,,32,0,0
"C:\r\last.bin",20,4096,,32,0,0"#,
        );
        let find = |tree: &Tree, name: &str| tree.ids().find(|&id| tree.name(id) == name);
        let (b, deep, last) = (find(&tree, "b").unwrap(), find(&tree, "deep.bin").unwrap(), find(&tree, "last.bin").unwrap());

        let (left, ids) = tree.without(&[deep, b]).unwrap();
        assert_eq!((left.size(ROOT), left.allocated(ROOT), left.files(ROOT), left.info(ROOT).dirs), (50, 8192, 2, 1));
        assert_eq!((ids[b as usize], ids[deep as usize]), (None, None));
        assert_eq!(ids[last as usize], find(&left, "last.bin"));
        let a = find(&left, "a").unwrap();
        assert_eq!(left.children(a).map(|id| left.name(id)).collect::<Vec<_>>(), ["next.bin"]);
        assert_eq!(left.size(a), 30);
    }

    #[test]
    fn a_file_counts_until_its_last_name_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["a", "b"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        std::fs::write(dir.path().join("a").join("one.bin"), vec![1u8; 64 << 10]).unwrap();
        std::fs::hard_link(dir.path().join("a").join("one.bin"), dir.path().join("b").join("two.bin")).unwrap();
        let tree = Tree::scan(dir.path(), |_| true).unwrap();
        let bytes = 64 << 10;
        assert_eq!(tree.size(ROOT), bytes);

        let counted = tree.ids().find(|&id| !tree.is_dir(id) && !tree.is_hard_link(id)).unwrap();
        let (left, _) = tree.without(&[tree.parent(counted).unwrap()]).unwrap();
        let other = left.ids().find(|&id| !left.is_dir(id)).unwrap();
        assert_eq!((left.size(ROOT), left.size(left.parent(other).unwrap()), left.is_hard_link(other)), (bytes, bytes, false));

        let (left, _) = left.without(&[other]).unwrap();
        assert_eq!(left.size(ROOT), 0);
    }
}
