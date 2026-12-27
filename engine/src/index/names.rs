//! Every distinct name once, in the order people expect a list in.

use std::cmp::Ordering;
use std::ops::Range;

use rayon::prelude::*;

use crate::names::{Needle, fold};

/// Names in one block, which is how far a lookup has to read.
const BLOCK: usize = 64;

/// Numbers a name by its place in the order.
pub type NameId = u32;

/// `text` holds a NUL, then every name followed by a NUL. No file system allows that character in a name.
#[derive(Default)]
pub struct Names {
    pub text: Vec<u8>,
    /// Where every 64th name starts.
    pub blocks: Vec<u32>,
    pub count: u32,
    /// The few names that are not plain ASCII, in the form that searches compare. The fast search only sees ASCII.
    folded: Vec<(NameId, String)>,
}

unsafe extern "C" {
    /// `find_names` in `core/names.blood`.
    fn bt_find_names(text: *const u8, len: usize, needle: *const u8, needle_len: usize, found: *mut u32, found_len: usize) -> u64;
}

impl Names {
    pub fn with_capacity(bytes: usize) -> Names {
        Names { text: Vec::with_capacity(bytes), ..Names::default() }
    }

    /// `sorted` holds distinct names in the order of [`compare`].
    pub fn new<'a>(sorted: impl Iterator<Item = &'a str>, bytes: usize) -> Names {
        let mut names = Names::with_capacity(bytes);
        sorted.for_each(|name| names.push(name));
        names
    }

    /// `None` when the parts do not fit each other.
    pub fn from_parts(text: Vec<u8>, blocks: Vec<u32>, count: u32) -> Option<Names> {
        let whole = str::from_utf8(&text).ok()?;
        if whole.is_empty() && count == 0 {
            return Some(Names::default());
        }
        let mut names = Names { count, ..Names::default() };
        let mut at = 1;
        let mut ids = 0..count;
        for name in whole.strip_prefix('\0')?.strip_suffix('\0')?.split('\0') {
            let id = ids.next()?;
            if (id as usize).is_multiple_of(BLOCK) && blocks.get(id as usize / BLOCK) != Some(&(at as u32)) {
                return None;
            }
            if !name.is_ascii() {
                names.folded.push((id, folded(name)));
            }
            at += name.len() + 1;
        }
        let is_whole = ids.is_empty() && blocks.len() == (count as usize).div_ceil(BLOCK);
        (names.text, names.blocks) = (text, blocks);
        is_whole.then_some(names)
    }

    pub fn push(&mut self, name: &str) {
        if self.text.is_empty() {
            self.text.push(0);
        }
        if (self.count as usize).is_multiple_of(BLOCK) {
            self.blocks.push(self.text.len() as u32);
        }
        self.text.extend_from_slice(name.as_bytes());
        self.text.push(0);
        if !name.is_ascii() {
            self.folded.push((self.count, folded(name)));
        }
        self.count += 1;
    }

    pub fn get(&self, id: NameId) -> &str {
        let block = self.blocks[id as usize / BLOCK] as usize;
        let mut rest = &self.text[block..];
        for _ in 0..id as usize % BLOCK {
            rest = &rest[end_of(rest) + 1..];
        }
        as_name(&rest[..end_of(rest)])
    }

    /// The text of the names in whole blocks, with the NUL before the first one.
    pub fn text_of(&self, blocks: Range<usize>) -> &[u8] {
        let end = self.blocks.get(blocks.end).map_or(self.text.len(), |&at| at as usize);
        &self.text[self.blocks[blocks.start] as usize - 1..end]
    }

    /// Runs of blocks for the workers of a search.
    pub fn runs(&self) -> impl IndexedParallelIterator<Item = Range<usize>> {
        const BLOCKS_PER_TASK: usize = 256;
        let blocks = self.blocks.len();
        (0..blocks.div_ceil(BLOCKS_PER_TASK)).into_par_iter().map(move |i| i * BLOCKS_PER_TASK..((i + 1) * BLOCKS_PER_TASK).min(blocks))
    }

    pub fn ids_of(&self, blocks: &Range<usize>) -> Range<NameId> {
        (blocks.start * BLOCK) as u32..((blocks.end * BLOCK) as u32).min(self.count)
    }

    /// The names in these blocks that hold one of the needles, in order.
    pub fn search(&self, blocks: &Range<usize>, needles: &[Needle]) -> Vec<NameId> {
        let ids = self.ids_of(blocks);
        let text = self.text_of(blocks.clone());
        let mut found: Vec<NameId> = Vec::new();
        for needle in needles.iter().map(Needle::bytes).filter(|needle| needle.is_ascii()) {
            let mut some: Vec<NameId> = vec![0; ids.len()];
            // SAFETY: the lengths belong to the pointers, `some` is not shared, and it has room for every name.
            let count = unsafe { bt_find_names(text.as_ptr(), text.len(), needle.as_ptr(), needle.len(), some.as_mut_ptr(), some.len()) };
            some.truncate(count as usize);
            some.iter_mut().for_each(|name| *name += ids.start);
            if found.is_empty() { found = some } else { found.append(&mut some) }
        }
        let special = self.folded.partition_point(|(name, _)| *name < ids.start)..self.folded.partition_point(|(name, _)| *name < ids.end);
        let before = found.len();
        found.extend(self.folded[special].iter().filter(|(_, text)| needles.iter().any(|needle| needle.is_in(text))).map(|(name, _)| *name));
        if needles.len() > 1 || found.len() > before {
            found.sort_unstable();
            found.dedup();
        }
        found
    }

    /// Where `name` is, or where it would go.
    pub fn find(&self, name: &str) -> Result<NameId, NameId> {
        let (mut from, mut to) = (0, self.count);
        while from < to {
            let middle = from + (to - from) / 2;
            match compare(self.get(middle), name) {
                Ordering::Equal => return Ok(middle),
                Ordering::Less => from = middle + 1,
                Ordering::Greater => to = middle,
            }
        }
        Err(from)
    }
}

/// The form that [`Needle`] wants.
pub fn folded(name: &str) -> String {
    format!("\0{}\0", fold(name))
}

/// Reads names one after the other without starting over for each.
pub struct Reader<'a> {
    names: &'a Names,
    next: NameId,
    at: usize,
    folded: String,
}

impl<'a> Reader<'a> {
    pub fn new(names: &'a Names) -> Reader<'a> {
        Reader { names, next: 0, at: 1, folded: String::new() }
    }

    /// The name as written and in the form that [`Needle`] wants.
    pub fn read(&mut self, id: NameId) -> (&'a str, &str) {
        if id < self.next || id as usize / BLOCK != self.next as usize / BLOCK {
            (self.next, self.at) = (id - id % BLOCK as u32, self.names.blocks[id as usize / BLOCK] as usize);
        }
        while self.next < id {
            self.at += end_of(&self.names.text[self.at..]) + 1;
            self.next += 1;
        }
        let end = self.at + end_of(&self.names.text[self.at..]);
        let name = as_name(&self.names.text[self.at..end]);
        self.folded.clear();
        if name.is_ascii() {
            self.folded.extend(["\0", name, "\0"]);
            self.folded.make_ascii_lowercase();
        } else {
            self.folded.push_str(&folded(name));
        }
        (name, &self.folded)
    }
}

/// Splits what [`Names::text_of`] returns.
pub fn each_name(text: &[u8]) -> impl Iterator<Item = &str> {
    let mut rest = text.get(1..).unwrap_or_default();
    std::iter::from_fn(move || {
        let end = memchr::memchr(0, rest)?;
        let name = as_name(&rest[..end]);
        rest = &rest[end + 1..];
        Some(name)
    })
}

fn end_of(text: &[u8]) -> usize {
    memchr::memchr(0, text).unwrap_or(text.len())
}

fn as_name(bytes: &[u8]) -> &str {
    // Only whole strings are ever pushed, and a loaded file is checked first.
    debug_assert!(str::from_utf8(bytes).is_ok());
    // SAFETY: as above, and a NUL is never part of another character.
    unsafe { str::from_utf8_unchecked(bytes) }
}

/// Orders names without regard to case, and digits by their value, so that `a9` comes before `a10`.
/// Only equal names are equal.
pub fn compare(a: &str, b: &str) -> Ordering {
    natural(a.as_bytes(), b.as_bytes()).then_with(|| a.cmp(b))
}

fn natural(a: &[u8], b: &[u8]) -> Ordering {
    let mut at = 0;
    loop {
        let (Some(&x), Some(&y)) = (a.get(at), b.get(at)) else { return a.len().cmp(&b.len()) };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let digits = |s: &[u8]| s[at..].iter().take_while(|c| c.is_ascii_digit()).count();
            let (m, n) = (digits(a), digits(b));
            let (p, q) = (&a[at..at + m], &b[at..at + n]);
            if p != q {
                let value = |s: &[u8]| s.iter().position(|&c| c != b'0').unwrap_or(s.len());
                let (p_value, q_value) = (&p[value(p)..], &q[value(q)..]);
                // The same number with more zeros in front comes first.
                return p_value.len().cmp(&q_value.len()).then_with(|| p_value.cmp(q_value)).then(n.cmp(&m));
            }
            at += m;
            continue;
        }
        match x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()) {
            Ordering::Equal => at += 1,
            different => return different,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_sort_like_in_explorer() {
        let mut names = ["img10", "IMG9", "img9", "a.txt", "0.0.11", "00_x", "0.0.5", "img", "img010", "B", "ä"];
        names.sort_by(|a, b| compare(a, b));
        assert_eq!(names, ["00_x", "0.0.5", "0.0.11", "a.txt", "B", "img", "IMG9", "img9", "img010", "img10", "ä"]);
    }

    #[test]
    fn every_name_is_found_again() {
        let mut all: Vec<String> = (0..1000).map(|i| format!("file {i}")).collect();
        all.sort_by(|a, b| compare(a, b));
        let names = Names::new(all.iter().map(String::as_str), 0);
        assert!((0..1000).all(|i| names.get(i) == all[i as usize] && names.find(&all[i as usize]) == Ok(i)));
        assert_eq!(names.find("file 12b"), Err(13));
        assert!(each_name(names.text_of(1..3)).eq(all[64..192].iter().map(String::as_str)));
    }
}
