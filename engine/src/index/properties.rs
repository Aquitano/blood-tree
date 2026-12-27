//! Compares the index with a plain list of files that goes through the same random changes.

use std::collections::BTreeMap;
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index as Pick, select};

use super::change::Link;
use super::names::compare;
use super::{Excluded, Index, Order, Slot, SortBy, Source, Volume};
use crate::import::sample_tree;
use crate::names::fold;
use crate::query::{Dialect, Query};
#[cfg(windows)]
use crate::report::Report;
use crate::scan::Flags;

const ROOT: Slot = 0;

#[derive(Clone, Debug, PartialEq)]
struct File {
    links: Vec<(Slot, String)>,
    size: u64,
    modified: u32,
    is_dir: bool,
}

/// What a disk holds, by file number.
#[derive(Clone, Debug)]
struct Disk {
    volume: String,
    files: BTreeMap<Slot, File>,
    next: Slot,
}

#[derive(Clone, Debug)]
enum Step {
    Create { parent: Pick, name: String, size: u64, is_dir: bool },
    Move { which: Pick, link: Pick, to: Pick, name: String },
    AddName { which: Pick, to: Pick, name: String },
    RemoveName { which: Pick, link: Pick },
    Resize { which: Pick, size: u64 },
    /// The folder leaves the listed part of the drive as a whole.
    Leave { which: Pick },
    Settle,
    SaveAndLoad,
}

fn name() -> impl Strategy<Value = String> {
    let piece = select(vec!["a", "A", "b", "ä", "a\u{308}", "Ü", "ß", "İ", "日", "🙂", "1", "01", "10", " ", ".", ".rs", ".TXT", "-", "!", "<", "|", "main"]);
    vec(piece, 1..4).prop_map(|parts| parts.concat()).prop_filter("Windows allows no such name", |name| !name.ends_with(['.', ' ']))
}

fn size() -> impl Strategy<Value = u64> {
    prop_oneof![4 => 0..3000u64, 1 => select(vec![u64::from(u32::MAX) - 1, u32::MAX.into(), 1 << 32, 5 << 32])]
}

fn step() -> impl Strategy<Value = Step> {
    let pick = any::<Pick>;
    prop_oneof![
        8 => (pick(), name(), size(), any::<bool>()).prop_map(|(parent, name, size, is_dir)| Step::Create { parent, name, size, is_dir }),
        3 => (pick(), pick(), pick(), name()).prop_map(|(which, link, to, name)| Step::Move { which, link, to, name }),
        3 => (pick(), pick(), name()).prop_map(|(which, to, name)| Step::AddName { which, to, name }),
        2 => (pick(), pick()).prop_map(|(which, link)| Step::RemoveName { which, link }),
        2 => (pick(), size()).prop_map(|(which, size)| Step::Resize { which, size }),
        1 => pick().prop_map(|which| Step::Leave { which }),
        1 => Just(Step::Settle),
        1 => Just(Step::SaveAndLoad),
    ]
}

impl Disk {
    fn new(volume: &str) -> Disk {
        let root = File { links: Vec::new(), size: 0, modified: 0, is_dir: true };
        Disk { volume: volume.to_owned(), files: BTreeMap::from([(ROOT, root)]), next: 1 }
    }

    fn folders(&self) -> Vec<Slot> {
        self.files.iter().filter(|(_, file)| file.is_dir).map(|(&slot, _)| slot).collect()
    }

    fn is_free(&self, parent: Slot, name: &str) -> bool {
        !self.files.values().any(|file| file.links.iter().any(|link| link.0 == parent && link.1 == name))
    }

    fn is_inside(&self, slot: Slot, folder: Slot) -> bool {
        slot == folder || self.files[&slot].links.iter().any(|&(up, _)| self.is_inside(up, folder))
    }

    /// Does the same to the disk and to its index.
    fn take(&mut self, step: &Step, index: &mut Index) {
        let folders = self.folders();
        let others: Vec<Slot> = self.files.keys().copied().filter(|&slot| slot != ROOT).collect();
        let plain: Vec<Slot> = others.iter().copied().filter(|slot| !self.files[slot].is_dir).collect();
        let changed = match step {
            Step::Create { parent, name, size, is_dir } => {
                let parent = *parent.get(&folders);
                if !self.is_free(parent, name) {
                    return;
                }
                let file = File { links: vec![(parent, name.clone())], size: if *is_dir { 0 } else { *size }, modified: self.next * 1_000_000, is_dir: *is_dir };
                self.files.insert(self.next, file);
                self.next += 1;
                self.next - 1
            }
            Step::Move { which, link, to, name } if !others.is_empty() => {
                let (which, to) = (*which.get(&others), *to.get(&folders));
                if !self.is_free(to, name) || self.is_inside(to, which) {
                    return;
                }
                let links = &mut self.files.get_mut(&which).unwrap().links;
                let at = link.index(links.len());
                links[at] = (to, name.clone());
                which
            }
            Step::AddName { which, to, name } if !plain.is_empty() => {
                let (which, to) = (*which.get(&plain), *to.get(&folders));
                if !self.is_free(to, name) {
                    return;
                }
                self.files.get_mut(&which).unwrap().links.push((to, name.clone()));
                which
            }
            Step::RemoveName { which, link } if !plain.is_empty() => {
                let which = *which.get(&plain);
                let links = &mut self.files.get_mut(&which).unwrap().links;
                links.remove(link.index(links.len()));
                which
            }
            Step::Resize { which, size } if !plain.is_empty() => {
                let which = *which.get(&plain);
                self.files.get_mut(&which).unwrap().size = *size;
                which
            }
            Step::Leave { which } if !others.is_empty() => {
                let which = *which.get(&others);
                self.files.get_mut(&which).unwrap().links.clear();
                which
            }
            Step::Settle => return index.settle(),
            Step::SaveAndLoad => {
                index.settle();
                let mut saved = Vec::new();
                index.save(&Excluded::default(), &mut saved).unwrap();
                *index = Index::load(saved.as_slice()).unwrap().0;
                return;
            }
            _ => return,
        };
        let file = &self.files[&changed];
        let links: Vec<Link> = file.links.iter().map(|(parent, name)| Link { parent: *parent, name }).collect();
        index.update(changed, &links, file.size, file.modified, if file.is_dir { Flags::DIR } else { Flags::default() });
        if links.is_empty() {
            self.forget(changed);
            index.remove_inside(&[changed]);
        }
    }

    fn forget(&mut self, slot: Slot) {
        self.files.remove(&slot);
        for inner in self.files.keys().copied().collect::<Vec<_>>() {
            let Some(file) = self.files.get_mut(&inner) else { continue };
            let count = file.links.len();
            file.links.retain(|link| link.0 != slot);
            if file.links.is_empty() && count > 0 {
                self.forget(inner);
            }
        }
    }

    /// Every name as the index should list it.
    fn items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        let mut open = vec![(ROOT, self.volume.clone())];
        while let Some((folder, path)) = open.pop() {
            for (&slot, file) in &self.files {
                for (_, name) in file.links.iter().filter(|link| link.0 == folder) {
                    let path = format!("{path}{MAIN_SEPARATOR}{name}");
                    items.push(Item { path: path.clone(), name: name.clone(), size: self.size(slot), modified: file.modified, is_dir: file.is_dir });
                    if file.is_dir {
                        open.push((slot, path));
                    }
                }
            }
        }
        items.push(Item { path: self.volume.clone(), name: self.volume.clone(), size: self.size(ROOT), modified: 0, is_dir: true });
        items.sort();
        items
    }

    fn size(&self, slot: Slot) -> u64 {
        let file = &self.files[&slot];
        if !file.is_dir {
            return file.size;
        }
        self.files.iter().map(|(&inner, file)| file.links.iter().filter(|link| link.0 == slot).count() as u64 * if file.links.iter().any(|link| link.0 == slot) { self.size(inner) } else { 0 }).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Item {
    path: String,
    name: String,
    size: u64,
    modified: u32,
    is_dir: bool,
}

fn new_index(volume: &str) -> Index {
    let volume = Volume { name: volume.to_owned(), journal: 0, next: 0 };
    let mut index = Index::new(vec![Source { volume, tree: sample_tree("\"C:\\gone\",0,0,,32,0,0") }], |tree, id| tree.name(id) == "gone");
    index.settle();
    index
}

fn found(index: &Index, query: &str, order: Order, limit: usize) -> Vec<Item> {
    let query = Query::parse_for(Dialect::Live, query, SystemTime::now()).unwrap_or_else(|e| panic!("{query:?}: {e}"));
    let found = index.search(&query, order, limit, &AtomicBool::new(false));
    let item = |&id: &u32| {
        let info = index.info(id);
        Item { path: index.path(id).trim_end_matches(MAIN_SEPARATOR).to_owned(), name: index.name(id).to_owned(), size: info.size, modified: info.modified, is_dir: index.is_dir(id) }
    };
    assert!(found.ids.len() == found.total.min(limit), "{} of {}", found.ids.len(), found.total);
    found.ids.iter().map(item).collect()
}

fn sorted(mut items: Vec<Item>) -> Vec<Item> {
    items.sort();
    items
}

/// Off Windows a volume can be named like a folder, or not at all.
fn volume() -> impl Strategy<Value = String> {
    select(vec!["C:", "", "|a", "|main|b.rs"]).prop_map(|name| name.replace('|', MAIN_SEPARATOR_STR))
}

fn disk_after(volume: &str, steps: &[Step]) -> (Disk, Index) {
    let (mut disk, mut index) = (Disk::new(volume), new_index(volume));
    steps.iter().for_each(|step| disk.take(step, &mut index));
    (disk, index)
}

/// A query with what it means, written down without any of the shortcuts that the search takes.
#[derive(Clone, Debug)]
enum Asked {
    Name(String),
    Starts(String),
    Ends(String),
    Path(String),
    Extension(String),
    Folder(bool),
    Larger(u64),
    Length(u64),
    Not(Box<Asked>),
    All(Vec<Asked>),
    Any(Vec<Asked>),
}

impl Asked {
    fn text(&self) -> String {
        let join = |parts: &[Asked], by: &str| format!("<{}>", parts.iter().map(Asked::text).collect::<Vec<_>>().join(by));
        match self {
            Asked::Name(text) | Asked::Path(text) => format!("\"{text}\""),
            Asked::Starts(text) => format!("\"{text}*\""),
            Asked::Ends(text) => format!("\"*{text}\""),
            Asked::Extension(text) => format!("ext:{text}"),
            Asked::Folder(is_dir) => if *is_dir { "folder:" } else { "file:" }.to_owned(),
            Asked::Larger(size) => format!("size:>{size}"),
            Asked::Length(length) => format!("len:{length}"),
            Asked::Not(asked) => format!("!<{}>", asked.text()),
            Asked::All(parts) => join(parts, " "),
            Asked::Any(parts) => join(parts, "|"),
        }
    }

    fn fits(&self, item: &Item, path: &str) -> bool {
        match self {
            Asked::Name(text) => fold(&item.name).contains(&fold(text)),
            Asked::Starts(text) => fold(&item.name).starts_with(&fold(text)),
            Asked::Ends(text) => fold(&item.name).ends_with(&fold(text)),
            Asked::Path(text) => fold(path).contains(&fold(text)),
            Asked::Extension(text) => !item.is_dir && item.name.rsplit_once('.').is_some_and(|(_, end)| end.eq_ignore_ascii_case(text)),
            Asked::Folder(is_dir) => item.is_dir == *is_dir,
            Asked::Larger(size) => item.size > *size,
            Asked::Length(length) => item.name.encode_utf16().count() as u64 == *length,
            Asked::Not(asked) => !asked.fits(item, path),
            Asked::All(parts) => parts.iter().all(|part| part.fits(item, path)),
            Asked::Any(parts) => parts.iter().any(|part| part.fits(item, path)),
        }
    }
}

fn asked() -> impl Strategy<Value = Asked> {
    let one = prop_oneof![
        4 => name().prop_map(Asked::Name),
        2 => name().prop_map(Asked::Starts),
        2 => name().prop_map(Asked::Ends),
        3 => vec(name(), 2..4).prop_map(|names| Asked::Path(names.join(MAIN_SEPARATOR_STR))),
        1 => name().prop_map(|name| Asked::Path(format!("{name}{MAIN_SEPARATOR}"))),
        1 => name().prop_map(|name| Asked::Path(format!("{MAIN_SEPARATOR}{name}"))),
        1 => select(vec!["rs", "txt", "b"]).prop_map(|text| Asked::Extension(text.to_owned())),
        1 => any::<bool>().prop_map(Asked::Folder),
        1 => size().prop_map(Asked::Larger),
        1 => (1..5u64).prop_map(Asked::Length),
    ];
    one.prop_recursive(3, 8, 3, |inner| {
        prop_oneof![
            inner.clone().prop_map(|asked| Asked::Not(Box::new(asked))),
            vec(inner.clone(), 1..4).prop_map(Asked::All),
            vec(inner, 1..4).prop_map(Asked::Any),
        ]
    })
}

/// One word of a query with wildcards and modifiers.
fn term() -> impl Strategy<Value = String> {
    let modifier = select(vec!["", "", "", "case:", "diacritics:", "ww:", "startwith:", "endwith:", "exact:", "path:", "nopath:", "file:", "folder:", "case:path:", "ext:", "in:", "regex:"]);
    let piece = select(vec!["a", "A", "b", "ä", "Ü", "ß", "İ", "日", "1", "10", ".", ".rs", "txt", "*", "**", "?", MAIN_SEPARATOR_STR, "-", "main"]);
    (modifier, vec(piece, 1..5)).prop_map(|(modifier, parts)| match modifier {
        "regex:" => format!("regex:^.*{}", parts.concat().replace(['*', '?', MAIN_SEPARATOR], ".")),
        _ => format!("{modifier}\"{}\"", parts.concat()),
    })
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_index_always_lists_what_is_on_the_disk(volume in volume(), steps in vec(step(), 1..40)) {
        let (mut disk, mut index) = (Disk::new(&volume), new_index(&volume));
        for step in &steps {
            disk.take(step, &mut index);
            let all = found(&index, "", Order::default(), usize::MAX);
            prop_assert!(all.is_sorted_by(|a, b| compare(&a.name, &b.name).is_le()));
            prop_assert_eq!(all.len(), index.len());
            prop_assert_eq!(sorted(all), disk.items(), "after {:?}", step);
        }
    }

    #[test]
    fn a_search_finds_what_it_says(volume in volume(), steps in vec(step(), 10..60), asked in vec(asked(), 8)) {
        let (disk, index) = disk_after(&volume, &steps);
        let items = disk.items();
        for asked in asked {
            let expected: Vec<Item> = items.iter().filter(|item| asked.fits(item, &item.path)).cloned().collect();
            prop_assert_eq!(sorted(found(&index, &asked.text(), Order::default(), usize::MAX)), expected, "{}", asked.text());
        }
    }

    /// A list of files from Windows, which is the only kind there is, has its paths.
    #[cfg(windows)]
    #[test]
    fn a_scan_finds_the_same(steps in vec(step(), 10..60), asked in vec(asked(), 8)) {
        let items = disk_after("C:", &steps).0.items();
        let row = |item: &Item| format!("\"{}{}\",{},0,,{},0,0", item.path, if item.is_dir { "\\" } else { "" }, item.size, if item.is_dir { 16 } else { 32 });
        let report = Report::new(sample_tree(&items.iter().map(row).collect::<Vec<_>>().join("\n")));
        for asked in asked {
            let query = Query::parse(&asked.text(), SystemTime::now()).unwrap();
            let mut found: Vec<String> = report.search(&query, usize::MAX).ids.iter().map(|&id| report.tree.path(id).display().to_string()).collect();
            found.sort();
            // A scan writes a separator behind folders, as WizTree does.
            let path = |item: &Item| if item.is_dir { format!("{}\\", item.path) } else { item.path.clone() };
            let expected: Vec<String> = items.iter().filter(|item| item.path != "C:" && asked.fits(item, &path(item))).map(|item| item.path.clone()).collect();
            prop_assert_eq!(found, expected, "{}", asked.text());
        }
    }

    /// Only the inner query can use the fast ways to rule names out.
    #[test]
    fn the_fast_ways_lose_nothing(volume in volume(), steps in vec(step(), 10..60), terms in vec(term(), 8)) {
        let index = disk_after(&volume, &steps).1;
        for term in terms {
            let slow = format!("!<!<{term}>>");
            prop_assert_eq!(found(&index, &term, Order::default(), usize::MAX), found(&index, &slow, Order::default(), usize::MAX), "{}", term);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_fast_ways_of_a_scan_lose_nothing(steps in vec(step(), 10..60), terms in vec(term(), 8)) {
        let row = |item: &Item| format!("\"{}{}\",{},0,,{},0,0", item.path, if item.is_dir { "\\" } else { "" }, item.size, if item.is_dir { 16 } else { 32 });
        let report = Report::new(sample_tree(&disk_after("C:", &steps).0.items().iter().map(row).collect::<Vec<_>>().join("\n")));
        let scan = |text: &str| report.search(&Query::parse(text, SystemTime::now()).unwrap(), usize::MAX).ids;
        for term in terms {
            prop_assert_eq!(scan(&term), scan(&format!("!<!<{term}>>")), "{}", term);
        }
    }

    #[test]
    fn a_limit_keeps_the_first_of_every_order(steps in vec(step(), 10..80), limit in 0..20usize, is_descending: bool) {
        let index = disk_after("C:", &steps).1;
        for by in [SortBy::Name, SortBy::Path, SortBy::Size, SortBy::Modified, SortBy::Extension] {
            let order = Order { by, is_descending };
            let all = found(&index, "", order, usize::MAX);
            let in_order = |a: std::cmp::Ordering| if is_descending { a.is_ge() } else { a.is_le() };
            match by {
                SortBy::Size => prop_assert!(all.is_sorted_by(|a, b| in_order(a.size.cmp(&b.size)))),
                SortBy::Modified => prop_assert!(all.is_sorted_by(|a, b| in_order(a.modified.cmp(&b.modified)))),
                _ => {}
            }
            prop_assert_eq!(&found(&index, "", order, limit)[..], &all[..limit.min(all.len())], "{:?}", by);
        }
    }

    #[test]
    fn names_have_one_order(a in name(), b in name(), c in name()) {
        prop_assert_eq!(compare(&a, &b), compare(&b, &a).reverse());
        prop_assert_eq!(compare(&a, &b).is_eq(), a == b);
        if compare(&a, &b).is_le() && compare(&b, &c).is_le() {
            prop_assert!(compare(&a, &c).is_le());
        }
    }

    #[test]
    fn any_text_is_a_query_or_a_mistake_in_it(parts in vec(select(vec![
        "a", "ü", "\"", "<", ">", "|", "!", " ", ":", "*", "?", "\\", "/", "=", ".", "..", "-", "size", "dm", "ext", "regex:", "path:", "case:", "file:", "a>", "namelen", "older:", "in:",
        "today", "now", "last", "2026", "12", "99999999999999999999", "1.5", "kb", "m", "days", "13:00", "parent:", "child:", "kind:", "(", "[", "🙂", "\t", "attrib:", "content:",
    ]), 0..10)) {
        let text = parts.concat();
        let index = new_index("C:");
        for dialect in [Dialect::Live, Dialect::Scan] {
            match Query::parse_for(dialect, &text, SystemTime::now()) {
                Ok(query) if dialect == Dialect::Live => drop(index.search(&query, Order::default(), 9, &AtomicBool::new(false))),
                Ok(_) => {}
                Err(e) => prop_assert!(text.get(e.range.clone()).is_some_and(|wrong| !wrong.is_empty()), "{:?} {:?}", e, text),
            }
        }
    }
}
