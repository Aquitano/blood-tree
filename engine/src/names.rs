//! All names in one searchable form, so that looking for text does not visit every node.

use std::ops::Range;

use memchr::memmem::Finder;
use rayon::prelude::*;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::report::{IDS_PER_TASK, id_runs};
use crate::scan::{NodeId, ROOT, Tree};

/// No file system allows this character in a name.
const END: char = '\0';

/// Lowercase without accents, so `u` finds `Ü` like it does in WizTree.
pub(crate) fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    without_accents(text).flat_map(lowercase).collect()
}

/// A letter as folded text has it. The two small forms of the Greek `Σ` are one, because only its place in a word decides between them.
pub(crate) fn lowercase(letter: char) -> impl Iterator<Item = char> {
    letter.to_lowercase().map(|c| if c == 'ς' { 'σ' } else { c })
}

pub(crate) fn without_accents(text: &str) -> impl Iterator<Item = char> {
    text.nfd().filter(|c| !is_combining_mark(*c))
}

/// Text to look for in folded names. The needle carries an [`END`] where it touches an edge.
#[derive(Clone, Debug)]
pub(crate) struct Needle {
    finder: Box<Finder<'static>>,
    at_start: bool,
    at_end: bool,
}

impl Needle {
    pub fn new(folded: &str, at_start: bool, at_end: bool) -> Needle {
        let edge = |wanted| if wanted { "\0" } else { "" };
        let bytes = format!("{}{folded}{}", edge(at_start), edge(at_end));
        Needle { finder: Box::new(Finder::new(&bytes).into_owned()), at_start, at_end }
    }

    /// The text to look for, with its [`END`]s.
    pub fn bytes(&self) -> &[u8] {
        self.finder.needle()
    }

    /// Without the [`END`]s.
    pub fn len(&self) -> usize {
        self.bytes().len() - usize::from(self.at_start) - usize::from(self.at_end)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_in(&self, folded: &str) -> bool {
        self.finder.find(folded.as_bytes()).is_some()
    }
}

/// Folded names of the ids in one task.
struct Run {
    first: NodeId,
    /// Every name with an [`END`] before and after it.
    text: String,
    /// Where each name starts, plus where the next one would.
    starts: Vec<u32>,
}

pub(crate) struct NameIndex {
    runs: Vec<Run>,
}

impl NameIndex {
    pub fn new(tree: &Tree) -> NameIndex {
        let run = |ids: Range<NodeId>| {
            let mut run = Run { first: ids.start, text: END.to_string(), starts: Vec::with_capacity(ids.len() + 1) };
            for id in ids {
                run.starts.push(run.text.len() as u32);
                let name = if id == ROOT { "" } else { tree.name(id) };
                let start = run.text.len();
                if name.is_ascii() {
                    run.text.push_str(name);
                    run.text[start..].make_ascii_lowercase();
                } else {
                    run.text.push_str(&fold(name));
                }
                run.text.push(END);
            }
            run.starts.push(run.text.len() as u32);
            run
        };
        NameIndex { runs: id_runs(tree).map(run).collect() }
    }

    /// The folded name between its two [`END`]s.
    pub fn name(&self, id: NodeId) -> &str {
        let run = &self.runs[(id / IDS_PER_TASK) as usize];
        let at = (id - run.first) as usize;
        &run.text[run.starts[at] as usize - 1..run.starts[at + 1] as usize]
    }

    /// Ids within one task's `ids` whose name holds the needle, in order.
    pub fn find(&self, ids: &Range<NodeId>, needle: &Needle, found: &mut Vec<NodeId>) {
        let run = &self.runs[(ids.start / IDS_PER_TASK) as usize];
        let mut from = 0;
        while let Some(hit) = needle.finder.find(&run.text.as_bytes()[from..]) {
            let at = (from + hit + usize::from(needle.at_start)) as u32;
            let index = run.starts.partition_point(|&start| start <= at) - 1;
            found.push(run.first + index as NodeId);
            from = run.starts[index + 1] as usize - 1;
        }
    }
}
