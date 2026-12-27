use std::fs;
use std::time::Instant;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;

use super::super::Source;
use super::*;

/// A step on a real drive: what to do, with which of the items there, and where to or how much.
type Step = (u8, usize, usize, &'static str);

fn step() -> impl Strategy<Value = Step> {
    (0..10u8, 0..1000usize, 0..1000usize, select(vec!["a", "b", "c ü", "d.txt", "node_modules"]))
}

/// Everything below a folder that `is_wanted`, with its size.
fn walk(folder: &Path, is_wanted: fn(&Path) -> bool) -> Vec<(PathBuf, u64)> {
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

/// Changes the drive. A step that Windows refuses, such as a folder moved into itself, does nothing.
fn take(root: &Path, (what, which, to, name): Step) {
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

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, max_shrink_iters: 40, failure_persistence: None, ..ProptestConfig::default() })]

    /// The follower sees many changes at once, so it only ever learns where they ended.
    #[test]
    fn any_changes_on_a_real_drive_end_up_in_the_index(rounds in vec(vec(step(), 1..20), 1..5)) {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let drive = crate::scan::display_path(&root).display().to_string();
        // The scanner gives its root the number of a drive's root, which this folder does not have.
        let top = root.join("top");
        let mut volume = Volume::at_end(drive.clone());
        if !volume.has_journal() {
            eprintln!("{drive} keeps no journal, so there is nothing to follow");
            return Ok(());
        }
        fs::create_dir(&top).unwrap();
        let tree = Tree::scan(&root, |_| true).unwrap();
        // The last news of the top folder itself, which would take it out of the list.
        let is_closed = |c: &Change| c.file as u32 == tree.record(1) && c.reason >> 31 == 1;
        let journal = Journal::open(&drive).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !journal.read(&mut volume).unwrap().iter().any(is_closed) {
            prop_assert!(Instant::now() < deadline, "the journal never told of the new folder");
        }
        all_end_up_in_the_index(&root, Source { volume, tree }, rounds)?;
    }

    #[test]
    fn any_changes_on_a_drive_without_a_journal_end_up_in_the_index(rounds in vec(vec(step(), 1..20), 1..5)) {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("top")).unwrap();
        let volume = Volume { name: crate::scan::display_path(&root).display().to_string(), journal: 0, next: 0 };
        let tree = Tree::scan(&root, |_| true).unwrap();
        // A folder only learns the new size of a file when that is written under the name it has there.
        let rounds = rounds.into_iter().map(|round| round.into_iter().filter(|step| step.0 != 6).collect()).collect();
        all_end_up_in_the_index(&root, Source { volume, tree }, rounds)?;
    }
}

/// Takes the steps in the folder `top` of `root`, and expects the index to show the same as the disk after each round.
fn all_end_up_in_the_index(root: &Path, source: Source, rounds: Vec<Vec<Step>>) -> Result<(), TestCaseError> {
    let (drive, top) = (source.volume.name.clone(), root.join("top"));
    let excluded = Excluded { folders: vec!["node_modules".to_owned()], ..Excluded::default() };
    let live = Live::new(Index::new(vec![source], |_, _| false), excluded, root.with_extension("index"));
    live.set_watched(true);
    let mut followers = [None];
    for round in rounds {
        round.into_iter().for_each(|step| take(&top, step));
        let on_disk = walk(&top, |path| !(path.is_dir() && path.ends_with("node_modules")));
        let mut expected: Vec<(String, u64)> = on_disk.iter().map(|(path, size)| (format!("{drive}\\{}", path.strip_prefix(root).unwrap().display()), *size)).collect();
        expected.sort();
        // Without a journal the whole drive is read again after 10 seconds. Only ReFS, which does not tell of every
        // deletion, may need that.
        let patience = if Volume::at_end(drive.clone()).has_journal() { 8 } else { 20 };
        let deadline = Instant::now() + Duration::from_secs(patience);
        loop {
            live.catch_up(&mut followers, &|_| {});
            let index = live.read();
            let left = index.all_ids().filter(|&id| !index.is_gone(id) && index.folder(id).starts_with(&format!("{drive}\\top")));
            let mut listed: Vec<(String, u64)> = left.map(|id| (index.path(id), index.info(id).size)).collect();
            listed.sort();
            if listed == expected {
                break;
            }
            // While another program, such as a virus scanner, has a file open, the journal tells of each kind of change once.
            prop_assert!(Instant::now() < deadline, "{:?} {:?} instead of {:?}", live.health(), listed, expected);
        }
    }
    Ok(())
}

#[test]
fn folders_without_a_journal_keep_their_own_contents() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let inside = |path: &str| root.join(path);
    for (folder, file) in [("a", "in a"), ("b", "in b")] {
        fs::create_dir(inside(folder)).unwrap();
        fs::write(inside(folder).join(file), b"abc").unwrap();
    }
    fs::create_dir_all(inside("old/deep")).unwrap();
    let volume = Volume { name: crate::scan::display_path(&root).display().to_string(), journal: 0, next: 0 };
    let length = volume.name.len() + 1;
    let tree = Tree::scan(&root, |_| true).unwrap();
    let live = Live::new(Index::new(vec![Source { volume, tree }], |_, _| false), Excluded::default(), root.with_extension("index"));
    let mut followers = [None];
    let mut expect = |wanted: &[&str]| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            live.catch_up(&mut followers, &|_| {});
            let index = live.read();
            let mut listed: Vec<String> = index.all_ids().filter(|&id| !index.is_gone(id)).map(|id| index.path(id)[length..].to_owned()).collect();
            listed.sort();
            if listed == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "{listed:?} instead of {wanted:?}");
        }
    };
    // What is new must not take over what was in a folder that went at the same time.
    fs::remove_dir_all(inside("old")).unwrap();
    fs::write(inside("a/new"), b"abc").unwrap();
    expect(&["", "a", r"a\in a", r"a\new", "b", r"b\in b"]);
    fs::remove_file(inside("a/new")).unwrap();
    // Folders that trade names look the same from above.
    for (from, to) in [("a", "c"), ("b", "a"), ("c", "b")] {
        fs::rename(inside(from), inside(to)).unwrap();
    }
    expect(&["", "a", r"a\in b", "b", r"b\in a"]);
    fs::remove_dir_all(inside("a")).unwrap();
    fs::write(inside("a"), b"a file now").unwrap();
    expect(&["", "a", "b", r"b\in a"]);
}

/// Follows the real drive that holds a temporary folder, but lists only that folder.
#[test]
fn follows_what_happens_on_a_real_drive() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let inside = |path: &str| root.join(path);
    fs::create_dir_all(inside("listed/old")).unwrap();
    fs::create_dir_all(inside("node_modules/pkg")).unwrap();
    fs::write(inside("listed/old/a.txt"), b"abc").unwrap();
    fs::write(inside("node_modules/pkg/in.js"), b"abcd").unwrap();

    // The index takes the temporary folder for the drive, so nothing outside of it is listed.
    let drive = crate::scan::display_path(&root).display().to_string();
    let length = drive.len() + 1;
    let volume = Volume::at_end(drive.clone());
    if !volume.has_journal() {
        eprintln!("{drive} keeps no journal, so there is nothing to follow");
        return;
    }
    let tree = Tree::scan(&root, |_| true).unwrap();
    let excluded = Excluded { folders: vec!["node_modules".to_owned()], ..Excluded::default() };
    let source = Source { volume, tree };
    let index = Index::new(vec![source], |tree, id| excluded.has(tree.name(id), tree.info(id).flags, String::new));
    let live = Live::new(index, excluded, inside("index"));
    let listed = || {
        let index = live.read();
        let mut all: Vec<(String, u64)> = index.all_ids().filter(|&id| !index.is_gone(id) && index.folder(id).contains("\\listed")).map(|id| (index.path(id)[length..].to_owned(), index.info(id).size)).collect();
        all.sort();
        all
    };
    let expect = |wanted: &[(&str, u64)], what: &str| {
        let mut wanted: Vec<(String, u64)> = wanted.iter().map(|(path, size)| (path.replace('/', "\\"), *size)).collect();
        wanted.sort();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            live.catch_up_once();
            if listed() == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {:?} instead of {wanted:?}", listed());
        }
    };
    expect(&[("listed/old", 3), ("listed/old/a.txt", 3)], "nothing changed");

    fs::write(inside("listed/old/a.txt"), b"abcdef").unwrap();
    fs::create_dir_all(inside("listed/new/deep")).unwrap();
    fs::write(inside("listed/new/deep/b ü.txt"), b"12").unwrap();
    fs::hard_link(inside("listed/old/a.txt"), inside("listed/new/again.txt")).unwrap();
    fs::write(inside("listed/new/short"), b"1").unwrap();
    fs::remove_file(inside("listed/new/short")).unwrap();
    let grown = [("listed/old", 6), ("listed/old/a.txt", 6), ("listed/new", 8), ("listed/new/deep", 2), ("listed/new/deep/b ü.txt", 2), ("listed/new/again.txt", 6)];
    expect(&grown, "new files, a second name and a change");

    fs::rename(inside("listed/new"), inside("listed/old/moved")).unwrap();
    fs::remove_file(inside("listed/old/a.txt")).unwrap();
    let moved = [("listed/old", 8), ("listed/old/moved", 8), ("listed/old/moved/deep", 2), ("listed/old/moved/deep/b ü.txt", 2), ("listed/old/moved/again.txt", 6)];
    expect(&moved, "a folder moved and one name went");

    fs::rename(inside("listed/old/moved"), inside("node_modules/away")).unwrap();
    expect(&[("listed/old", 0)], "a folder went where nothing is listed");
    fs::rename(inside("node_modules/away"), inside("listed/back")).unwrap();
    fs::rename(inside("node_modules/pkg"), inside("listed/pkg")).unwrap();
    let back = [("listed/old", 0), ("listed/back", 8), ("listed/back/deep", 2), ("listed/back/deep/b ü.txt", 2), ("listed/back/again.txt", 6), ("listed/pkg", 4), ("listed/pkg/in.js", 4)];
    expect(&back, "and came back with its contents");

    // Quitting while a folder that came is still being read.
    fs::rename(inside("listed/pkg"), inside("node_modules/pkg")).unwrap();
    expect(&back[..5], "it went again");
    let mut volume = live.read().volumes[0].clone();
    let journal = Journal::open(&drive).unwrap();
    fs::rename(inside("node_modules/pkg"), inside("listed/pkg")).unwrap();
    let mut changed = HashMap::new();
    let is_pkg = |seen: &Seen| matches!(seen, Seen::There(look) if look.links.iter().any(|(_, name)| name == "pkg"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !changed.values().any(|change: &Change| change.is_dir() && is_pkg(&journal.look(change.file))) {
        assert!(Instant::now() < deadline, "the journal never told of the folder");
        changed.extend(journal.read(&mut volume).unwrap().into_iter().map(|change| (change.file, change)));
    }
    live.stop();
    assert!(!live.take_in(0, &journal, changed, &HashMap::new()));
    assert!(!listed().iter().any(|(path, _)| path.contains("pkg")), "without its contents it is not listed");
    live.is_stopped.store(false, Relaxed);
    expect(&back, "the next start reads it whole");

    fs::remove_dir_all(inside("listed/back")).unwrap();
    live.save().unwrap();
    fs::remove_dir_all(inside("listed/pkg")).unwrap();
    fs::write(inside("listed/old/late"), b"1").unwrap();
    let live = Live::open(&inside("index")).unwrap();
    live.catch_up_once();
    let index = live.read();
    let name = |name: &str| index.all_ids().filter(|&id| !index.is_gone(id) && index.name(id) == name).count();
    assert_eq!((name("late"), name("pkg"), name("back"), name("in.js")), (1, 0, 0, 0), "what happened while nobody followed is caught up");
}

#[test]
fn only_one_process_builds_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("new").join("live.index");
    let held = super::super::build::lock(&file).unwrap();
    let build = || super::super::create(&file, &["?:".to_owned()], &Excluded::default(), true, |_| true).err().unwrap().to_string();
    assert!(build().contains("already reading"));
    drop(held);
    assert!(!build().contains("already reading"), "it goes on to open the drive");
}
