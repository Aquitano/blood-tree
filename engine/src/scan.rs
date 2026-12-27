//! Safe wrapper around the Blood scanner in `core/`.

use std::ffi::OsString;
use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::{slice, str};

/// What a node is, matching the `FLAG_*` constants in `core/scan.blood`.
#[repr(transparent)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Flags(pub u16);

impl Flags {
    pub const DIR: Flags = Flags(1);
    /// A junction, symlink or mount point, which is listed but never entered.
    pub const LINK: Flags = Flags(1 << 1);
    /// Another name for a file that is already counted.
    pub const HARD_LINK: Flags = Flags(1 << 2);
    /// The folder could not be listed completely.
    pub const UNREADABLE: Flags = Flags(1 << 3);
    pub const READ_ONLY: Flags = Flags(1 << 4);
    pub const HIDDEN: Flags = Flags(1 << 5);
    pub const SYSTEM: Flags = Flags(1 << 6);
    pub const ARCHIVE: Flags = Flags(1 << 7);
    pub const COMPRESSED: Flags = Flags(1 << 8);
    pub const ENCRYPTED: Flags = Flags(1 << 9);
    pub const SPARSE: Flags = Flags(1 << 10);
    /// Contents live in the cloud and are fetched on demand.
    pub const OFFLINE: Flags = Flags(1 << 11);

    pub const fn has(self, flag: Flags) -> bool {
        self.0 & flag.0 != 0
    }
}

/// One file or folder, laid out like `Node` in `core/scan.blood`. Folder numbers are totals.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Node {
    pub size: u64,
    /// Bytes on disk, which is what deleting the item frees.
    pub allocated: u64,
    pub parent: u32,
    pub first_child: u32,
    pub child_count: u32,
    pub(crate) name_off: u32,
    pub files: u32,
    pub dirs: u32,
    /// Seconds since 1970, or 0 when unknown.
    pub modified: u32,
    pub(crate) name_len: u16,
    pub flags: Flags,
}

/// Running totals, mirroring `Progress` in `core/scan.blood`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Progress {
    pub files: u64,
    pub dirs: u64,
    pub allocated: u64,
    /// What `allocated` should end up near, or 0 when unknown.
    pub total: u64,
}

/// Mirrors `View` in `core/abi.blood`.
#[repr(C)]
#[derive(Default)]
struct View {
    nodes: usize,
    node_count: usize,
    names: usize,
    name_bytes: usize,
    records: usize,
    method: u32,
}

unsafe extern "C" {
    fn bt_open(root: *const u8, len: usize, threads: u32, mode: u32) -> u64;
    fn bt_exclude(handle: u64, path: *const u8, len: usize) -> i32;
    fn bt_step(handle: u64, progress: *mut Progress) -> i32;
    fn bt_view(handle: u64, out: *mut View) -> i32;
    fn bt_close(handle: u64);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    /// The folder does not exist or cannot be opened.
    Unreadable(PathBuf),
    /// The path holds characters that are not valid Unicode.
    NotUnicode(PathBuf),
    /// The Blood scanner trapped.
    Scanner,
    Cancelled,
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(p) => write!(f, "Could not open {}", p.display()),
            Self::NotUnicode(p) => write!(f, "{} is not a valid Unicode path", p.display()),
            Self::Scanner => write!(f, "The scanner stopped unexpectedly"),
            Self::Cancelled => write!(f, "Scan cancelled"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// 0 picks a number that suits the disk.
    pub threads: usize,
    /// Absolute folders that are listed but not entered.
    pub exclude: Vec<PathBuf>,
    /// The same for every folder with one of these names, spelled as on disk.
    pub exclude_names: Vec<String>,
    /// Read the NTFS Master File Table directly when the root is a volume this process may read.
    pub raw: bool,
    /// List the root alone and enter none of its folders.
    pub is_shallow: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions { threads: 0, exclude: Vec::new(), exclude_names: Vec::new(), raw: true, is_shallow: false }
    }
}

/// How a tree was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Folder by folder, through the operating system.
    Walk,
    /// Straight from the NTFS Master File Table.
    Mft,
}

/// Why [`Tree::from_nodes`] refused a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    /// There is no node 0, or it is not a folder.
    NoRoot,
    /// This node has a wrong parent, or its children are not one block after it.
    Misplaced(NodeId),
    /// This node's name lies outside `names` or splits a character.
    BadName(NodeId),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRoot => write!(f, "The tree has no root folder"),
            Self::Misplaced(id) => write!(f, "Item {id} is not where its folder says it is"),
            Self::BadName(id) => write!(f, "Item {id} has a broken name"),
        }
    }
}

struct Handle(u64);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from `bt_open` and is closed once.
        unsafe { bt_close(self.0) }
    }
}

/// Who keeps the memory behind `Tree::nodes` and `Tree::names` alive.
enum Owner {
    Blood(#[expect(dead_code, reason = "dropping it frees the tree")] Handle),
    Rust(Vec<Node>, String),
}

/// Index of a file or folder in a [`Tree`]. The root is `0`.
pub type NodeId = u32;

pub const ROOT: NodeId = 0;

/// A finished scan. A folder's children are contiguous and come after the folder.
pub struct Tree {
    root: PathBuf,
    method: Method,
    nodes: NonNull<[Node]>,
    names: NonNull<str>,
    /// The number of each node in the file system, where there are such numbers.
    records: Option<NonNull<[u32]>>,
    _owner: Owner,
}

// SAFETY: a finished tree is never written again, and `bt_open` makes handles that any thread may close.
unsafe impl Send for Tree {}
// SAFETY: as above, every method only reads.
unsafe impl Sync for Tree {}

impl Tree {
    /// Scans `root` on the current thread. With `raw`, it may also be an NTFS image or a saved
    /// Master File Table. `on_progress` runs several times a second and returns
    /// `false` to cancel.
    pub fn scan(root: &Path, on_progress: impl FnMut(Progress) -> bool) -> Result<Tree, ScanError> {
        Tree::scan_with(root, &ScanOptions::default(), on_progress)
    }

    pub fn scan_with(root: &Path, options: &ScanOptions, mut on_progress: impl FnMut(Progress) -> bool) -> Result<Tree, ScanError> {
        let verbatim = root.canonicalize().map_err(|_| ScanError::Unreadable(root.to_owned()))?;
        let path = verbatim.to_str().ok_or_else(|| ScanError::NotUnicode(root.to_owned()))?;

        let mode = if options.is_shallow { 2 } else { options.raw.into() };
        // SAFETY: the pointer and length describe `path`, which outlives the call.
        let handle = Handle(unsafe { bt_open(path.as_ptr(), path.len(), options.threads as u32, mode) });
        let anywhere = options.exclude_names.iter().map(|name| format!("/{name}"));
        for folder in options.exclude.iter().filter_map(|folder| relative_to(&verbatim, folder)).chain(anywhere) {
            // SAFETY: the pointer and length describe `folder`, which outlives the call.
            if unsafe { bt_exclude(handle.0, folder.as_ptr(), folder.len()) } != 1 {
                return Err(ScanError::Scanner);
            }
        }

        let mut progress = Progress::default();
        loop {
            // SAFETY: `progress` is a valid, exclusive `#[repr(C)]` out-parameter.
            match unsafe { bt_step(handle.0, &mut progress) } {
                1 if on_progress(progress) => {}
                1 => return Err(ScanError::Cancelled),
                2 => break,
                _ => return Err(ScanError::Scanner),
            }
        }
        if !on_progress(progress) {
            return Err(ScanError::Cancelled);
        }

        let mut view = View::default();
        // SAFETY: `view` is a valid, exclusive `#[repr(C)]` out-parameter.
        if unsafe { bt_view(handle.0, &mut view) } != 1 {
            return Err(ScanError::Scanner);
        }
        // SAFETY: `bt_view` describes initialized memory that stays unchanged until `bt_close`,
        // which only `handle` calls. The tree keeps `handle` for as long as it keeps the pointers.
        let (nodes, names) = unsafe {
            (slice::from_raw_parts(view.nodes as *const Node, view.node_count), slice::from_raw_parts(view.names as *const u8, view.name_bytes))
        };
        let names = str::from_utf8(names).map_err(|_| ScanError::Scanner)?;
        let method = if view.method == 1 { Method::Mft } else { Method::Walk };
        let records = NonNull::new(view.records as *mut u32).map(|first| NonNull::slice_from_raw_parts(first, view.node_count));
        let tree = Tree { root: display_path(&verbatim), method, nodes: nodes.into(), names: names.into(), records, _owner: Owner::Blood(handle) };
        if tree.is_unreadable(ROOT) && tree.children(ROOT).is_empty() {
            return Err(ScanError::Unreadable(root.to_owned()));
        }
        Ok(tree)
    }

    /// Builds a tree from a list where node 0 is the root folder and every folder's children are
    /// one block after it. Folder numbers must already be totals.
    pub fn from_nodes(root: PathBuf, nodes: Vec<Node>, names: String) -> Result<Tree, LayoutError> {
        check_layout(&nodes, &names)?;
        let owner = Owner::Rust(nodes, names);
        let Owner::Rust(nodes, names) = &owner else { unreachable!() };
        Ok(Tree { root, method: Method::Walk, nodes: nodes.as_slice().into(), names: names.as_str().into(), records: None, _owner: owner })
    }

    pub fn method(&self) -> Method {
        self.method
    }

    fn nodes(&self) -> &[Node] {
        // SAFETY: `_owner` keeps this memory alive and unchanged for as long as `self`.
        unsafe { self.nodes.as_ref() }
    }

    fn names(&self) -> &str {
        // SAFETY: as in `nodes`, and it was checked to be UTF-8 when the tree was made.
        unsafe { self.names.as_ref() }
    }

    /// The low 32 bits of a file's number on its NTFS volume. Elsewhere this is only the node's id.
    /// The root always has the number that the root of a volume has, even when it is some other folder.
    pub fn record(&self, id: NodeId) -> u32 {
        // SAFETY: as in `nodes`. `bt_view` gives as many numbers as nodes.
        self.records.map_or(id, |records| unsafe { records.as_ref() }[id as usize])
    }

    pub fn has_records(&self) -> bool {
        self.records.is_some()
    }

    pub fn ids(&self) -> Range<NodeId> {
        0..self.nodes().len() as NodeId
    }

    pub fn info(&self, id: NodeId) -> &Node {
        &self.nodes()[id as usize]
    }

    pub fn children(&self, id: NodeId) -> Range<NodeId> {
        let n = self.info(id);
        n.first_child..n.first_child + n.child_count
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        (id != ROOT).then(|| self.info(id).parent)
    }

    /// The file name, or the whole path for the root.
    pub fn name(&self, id: NodeId) -> &str {
        if id == ROOT {
            return self.root.to_str().unwrap_or_default();
        }
        let n = self.info(id);
        &self.names()[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }

    /// What separates folders in this scan's paths. A scan read from a file may come from another system.
    pub fn separator(&self) -> &'static str {
        if self.name(ROOT).starts_with('/') { "/" } else { "\\" }
    }

    pub fn path(&self, id: NodeId) -> PathBuf {
        match self.parent(id) {
            Some(folder) => PathBuf::from(self.folder_path(folder) + self.name(id)),
            None => self.root.clone(),
        }
    }

    pub fn size(&self, id: NodeId) -> u64 {
        self.info(id).size
    }

    /// Bytes on disk, which is what deleting the item frees.
    pub fn allocated(&self, id: NodeId) -> u64 {
        self.info(id).allocated
    }

    /// Bytes on disk this item adds to its parent: zero for a second name of a counted file.
    pub fn counted(&self, id: NodeId) -> u64 {
        if self.is_hard_link(id) { 0 } else { self.allocated(id) }
    }

    pub fn files(&self, id: NodeId) -> u32 {
        self.info(id).files
    }

    pub fn is_dir(&self, id: NodeId) -> bool {
        self.info(id).flags.has(Flags::DIR)
    }

    pub fn is_link(&self, id: NodeId) -> bool {
        self.info(id).flags.has(Flags::LINK)
    }

    pub fn is_hard_link(&self, id: NodeId) -> bool {
        self.info(id).flags.has(Flags::HARD_LINK)
    }

    pub fn is_unreadable(&self, id: NodeId) -> bool {
        self.info(id).flags.has(Flags::UNREADABLE)
    }
}

fn check_layout(nodes: &[Node], names: &str) -> Result<(), LayoutError> {
    if !nodes.first().is_some_and(|root| root.flags.has(Flags::DIR)) {
        return Err(LayoutError::NoRoot);
    }
    let mut next = 1;
    for (id, node) in nodes.iter().enumerate() {
        let id = id as NodeId;
        let name = node.name_off as usize..node.name_off as usize + node.name_len as usize;
        if names.get(name).is_none() {
            return Err(LayoutError::BadName(id));
        }
        if id != ROOT && !nodes.get(node.parent as usize).is_some_and(|p| p.first_child <= id && id - p.first_child < p.child_count) {
            return Err(LayoutError::Misplaced(id));
        }
        next += u64::from(node.child_count);
        if node.child_count > 0 && (node.first_child <= id || u64::from(node.first_child) + u64::from(node.child_count) > nodes.len() as u64) {
            return Err(LayoutError::Misplaced(id));
        }
    }
    // Every node sits in its parent's block, so equal sums mean the blocks do not overlap.
    if next == nodes.len() as u64 { Ok(()) } else { Err(LayoutError::Misplaced(ROOT)) }
}

/// Spells `folder` the way `Scan.exclude` wants it, or `None` when it is not below `root`.
fn relative_to(root: &Path, folder: &Path) -> Option<String> {
    let verbatim = folder.canonicalize().ok()?;
    let parts: Option<Vec<&str>> = verbatim.strip_prefix(root).ok()?.iter().map(|part| part.to_str()).collect();
    parts.filter(|parts| !parts.is_empty()).map(|parts| parts.join("/"))
}

/// Drops the `\\?\` prefix that `canonicalize` adds.
pub(crate) fn display_path(verbatim: &Path) -> PathBuf {
    let text = verbatim.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(OsString::from(format!(r"\\{share}")));
    }
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn scans_a_real_folder_through_the_dll() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("photos").join("2026 \u{1F600}");
        fs::create_dir_all(&nested).unwrap();
        fs::write(dir.path().join("a.bin"), vec![1u8; 100_000]).unwrap();
        fs::write(nested.join("b.bin"), vec![1u8; 50_000]).unwrap();
        fs::hard_link(dir.path().join("a.bin"), nested.join("a again.bin")).unwrap();

        let mut last = Progress::default();
        let tree = Tree::scan(dir.path(), |p| {
            last = p;
            true
        })
        .unwrap();

        assert_eq!(tree.size(ROOT), 150_000);
        assert_eq!(tree.files(ROOT), 3);
        assert_eq!((last.files, last.dirs), (3, 3));
        let b = tree.ids().find(|&id| tree.name(id) == "b.bin").unwrap();
        assert_eq!(tree.path(b), display_path(&nested.canonicalize().unwrap()).join("b.bin"));
        assert_eq!(tree.ids().filter(|&id| tree.is_hard_link(id)).count(), 1);
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let missing = Path::new(r"C:\no\such\folder\here");
        assert_eq!(Tree::scan(missing, |_| true).err(), Some(ScanError::Unreadable(missing.to_owned())));
    }

    #[test]
    fn returning_false_cancels() {
        let large = Path::new(if cfg!(windows) { r"C:\Windows" } else { "/usr" });
        assert_eq!(Tree::scan(large, |_| false).err(), Some(ScanError::Cancelled));
    }

    #[test]
    fn an_excluded_folder_is_listed_but_not_entered() {
        let dir = tempfile::tempdir().unwrap();
        let skipped = dir.path().join("keep").join("skip");
        fs::create_dir_all(&skipped).unwrap();
        fs::create_dir_all(dir.path().join("skip")).unwrap();
        for folder in [&skipped, &dir.path().join("skip")] {
            fs::write(folder.join("a.bin"), vec![1u8; 10_000]).unwrap();
        }

        let options = ScanOptions { exclude: vec![skipped], ..ScanOptions::default() };
        let tree = Tree::scan_with(dir.path(), &options, |_| true).unwrap();
        assert_eq!((tree.files(ROOT), tree.info(ROOT).dirs, tree.size(ROOT)), (1, 3, 10_000));
        let options = ScanOptions { exclude_names: vec!["skip".to_owned()], ..ScanOptions::default() };
        let tree = Tree::scan_with(dir.path(), &options, |_| true).unwrap();
        assert_eq!((tree.files(ROOT), tree.info(ROOT).dirs), (0, 3));

        let alone = Tree::scan_with(dir.path(), &ScanOptions { is_shallow: true, ..ScanOptions::default() }, |_| true).unwrap();
        assert_eq!((alone.files(ROOT), alone.info(ROOT).dirs), (0, 2));
    }

    #[test]
    fn a_tree_can_be_read_and_dropped_on_another_thread() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), b"abc").unwrap();
        let tree = Tree::scan(dir.path(), |_| true).unwrap();
        let name = std::thread::spawn(move || tree.name(1).to_owned()).join().unwrap();
        assert_eq!(name, "a.bin");
    }

    #[test]
    fn imported_nodes_are_checked() {
        let folder = Node { flags: Flags::DIR, ..Node::default() };
        let file = Node { size: 5, allocated: 4096, name_len: 1, ..Node::default() };
        let nodes = vec![
            Node { first_child: 1, child_count: 2, size: 10, ..folder },
            Node { first_child: 3, child_count: 1, name_len: 1, size: 5, ..folder },
            file,
            Node { parent: 1, name_off: 1, ..file },
        ];
        let import = |nodes: &[Node]| Tree::from_nodes(PathBuf::from("C:\\"), nodes.to_vec(), "ab".to_owned());

        let tree = import(&nodes).unwrap();
        assert_eq!(tree.size(ROOT), 10);
        assert_eq!(tree.path(3), Path::new(r"C:\a\b"));

        let mut looping = nodes.clone();
        looping[1].first_child = 1;
        assert_eq!(import(&looping).err(), Some(LayoutError::Misplaced(1)));
        let mut unnamed = nodes;
        unnamed[3].name_len = 9;
        assert_eq!(import(&unnamed).err(), Some(LayoutError::BadName(3)));
        assert_eq!(import(&[]).err(), Some(LayoutError::NoRoot));
    }
}
