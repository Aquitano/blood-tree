//! Random changes to a real drive, for the tests that follow one.

use std::fs;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use proptest::sample::select;

/// A step on a real drive: what to do, with which of the items there, and where to or how much.
pub type Step = (u8, usize, usize, &'static str);

pub fn step() -> impl Strategy<Value = Step> {
    (0..10u8, 0..1000usize, 0..1000usize, select(vec!["a", "b", "c ü", "d.txt", "node_modules"]))
}

/// Everything below a folder that `is_wanted`, with its size.
pub fn walk(folder: &Path, is_wanted: fn(&Path) -> bool) -> Vec<(PathBuf, u64)> {
    let mut all = Vec::new();
    for path in fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).filter(|path| is_wanted(path)) {
        let inner = if path.is_dir() { walk(&path, is_wanted) } else { Vec::new() };
        let files = inner.iter().filter(|(path, _)| path.is_file()).map(|(_, size)| size).sum();
        all.push((path.clone(), if path.is_dir() { files } else { fs::metadata(&path).unwrap().len() }));
        all.extend(inner);
    }
    all.sort();
    all
}

/// Changes the drive. A step that the system refuses, such as a folder moved into itself, does nothing.
pub fn take(root: &Path, (what, which, to, name): Step) {
    let items: Vec<PathBuf> = walk(root, |_| true).into_iter().map(|(path, _)| path).collect();
    let folders: Vec<&Path> = std::iter::once(root).chain(items.iter().map(PathBuf::as_path).filter(|path| path.is_dir())).collect();
    let target = folders[to % folders.len()].join(name);
    let item = (!items.is_empty()).then(|| &items[which % items.len()]);
    let _ = match (what, item) {
        (0..=1, _) => fs::create_dir(target),
        (2..=4, _) if !target.exists() => fs::write(target, vec![0; which]),
        (5, Some(item)) if item.is_file() => fs::write(item, vec![0; to]),
        (6, Some(item)) => fs::hard_link(item, target),
        (7..=8, Some(item)) if !target.exists() => fs::rename(item, target),
        (9, Some(item)) => if item.is_dir() { fs::remove_dir_all(item) } else { fs::remove_file(item) },
        _ => Ok(()),
    };
}
