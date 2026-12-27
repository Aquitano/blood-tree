//! The search language of WizTree and Everything plus words that are easier to remember.
//! `cli/README.md` lists every term.

mod content;
mod moment;
mod parse;
mod pattern;
mod scan;

use std::ops::{Range, RangeInclusive};
use std::time::SystemTime;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::kind::{Kind, extension};
use crate::names::{Needle, fold};
use crate::scan::Flags;
pub(crate) use content::Content;
pub use parse::parse_size;
pub(crate) use pattern::Pattern;
pub use scan::Matches;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct QueryError {
    /// The bytes of the query that are wrong.
    pub range: Range<usize>,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub(crate) expr: Expr<Test>,
    pub(crate) zone: TimeZone,
}

/// Tests joined by "and", "or" and "not".
#[derive(Clone, Debug)]
pub(crate) enum Expr<T> {
    All(Vec<Expr<T>>),
    Any(Vec<Expr<T>>),
    Not(Box<Expr<T>>),
    Is(T),
}

impl<T> Expr<T> {
    /// `test` answers `None` when it cannot tell yet, and so does this when that matters.
    pub fn check(&self, test: &mut impl FnMut(&T) -> Option<bool>) -> Option<bool> {
        let mut decided_by = |parts: &[Expr<T>], decisive: bool| {
            let mut answer = Some(!decisive);
            for part in parts {
                match part.check(test) {
                    Some(found) if found == decisive => return Some(decisive),
                    Some(_) => {}
                    None => answer = None,
                }
            }
            answer
        };
        match self {
            Expr::All(parts) => decided_by(parts, false),
            Expr::Any(parts) => decided_by(parts, true),
            Expr::Not(part) => part.check(test).map(|found| !found),
            Expr::Is(leaf) => test(leaf),
        }
    }

    pub fn map<'a, U>(&'a self, change: &mut impl FnMut(&'a T) -> U) -> Expr<U> {
        match self {
            Expr::All(parts) => Expr::All(parts.iter().map(|part| part.map(change)).collect()),
            Expr::Any(parts) => Expr::Any(parts.iter().map(|part| part.map(change)).collect()),
            Expr::Not(part) => Expr::Not(Box::new(part.map(change))),
            Expr::Is(leaf) => Expr::Is(change(leaf)),
        }
    }

    pub fn any(&self, is_wanted: &impl Fn(&T) -> bool) -> bool {
        match self {
            Expr::All(parts) | Expr::Any(parts) => parts.iter().any(|part| part.any(is_wanted)),
            Expr::Not(part) => part.any(is_wanted),
            Expr::Is(leaf) => is_wanted(leaf),
        }
    }
}

impl Expr<Test> {
    /// Puts cheap tests first, so that they can rule an item out.
    fn sort(&mut self) {
        match self {
            Expr::All(parts) | Expr::Any(parts) => {
                parts.iter_mut().for_each(Expr::sort);
                parts.sort_by_key(Expr::cost);
            }
            Expr::Not(part) => part.sort(),
            Expr::Is(_) => {}
        }
    }

    fn cost(&self) -> u8 {
        match self {
            Expr::All(parts) | Expr::Any(parts) => parts.iter().map(Expr::cost).max().unwrap_or(0),
            Expr::Not(part) => part.cost(),
            Expr::Is(test) => test.cost(),
        }
    }
}

pub(crate) type Bounds = RangeInclusive<u64>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Children {
    All,
    Files,
    Folders,
}

#[derive(Clone, Debug)]
pub(crate) enum Test {
    Name(Pattern),
    /// Folders end with a separator, as they do in WizTree.
    Path(Pattern),
    /// Matches the path of the folder that holds the item.
    Inside(Needle),
    NoExtension,
    Extension(Vec<String>),
    Kind(Vec<Kind>),
    Size(Bounds),
    Allocated(Bounds),
    Modified(Bounds),
    /// Seconds since local midnight.
    TimeOfDay(Bounds),
    NameLength(Bounds),
    PathLength(Bounds),
    Folder(bool),
    Empty { folder: bool },
    Attributes(Flags),
    /// Folders between the item and its drive.
    Depth(Bounds),
    Content(Content),
    // Only the live index answers these.
    /// Directly in the folder with this path.
    Parent(String),
    /// Directly in a folder whose path, with a separator at the end, ends with this.
    DirectlyIn(Needle),
    /// Holds an item with such a name.
    Child(Pattern),
    ChildCount(Children, Bounds),
    SameName,
    SameSize,
}

/// What reads a query. A finished scan knows less about names than the live index does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dialect {
    Scan,
    Live,
}

impl Query {
    /// Reads a query for [`Report::search`].
    pub fn parse(text: &str, now: SystemTime) -> Result<Query, QueryError> {
        Query::parse_for(Dialect::Scan, text, now)
    }

    pub fn parse_for(dialect: Dialect, text: &str, now: SystemTime) -> Result<Query, QueryError> {
        // Far more wildcards than this would not fit into a regular expression.
        const LONGEST: usize = 4000;
        if text.len() > LONGEST {
            return Err(QueryError { range: 0..0, message: format!("This search is too long. Use up to {LONGEST} characters") });
        }
        let zone = TimeZone::system();
        let now = Timestamp::try_from(now).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned(zone.clone());
        let mut expr = parse::expression(text, &now, dialect)?;
        expr.sort();
        Ok(Query { expr, zone })
    }

    pub fn is_empty(&self) -> bool {
        matches!(&self.expr, Expr::All(parts) if parts.is_empty())
    }

    /// Text of which one has to be in the name of every match, and whether that settles the whole query.
    pub(crate) fn needles(&self) -> Option<(Vec<Needle>, bool)> {
        fn text(expr: &Expr<Test>) -> Option<(Vec<Needle>, bool)> {
            match expr {
                Expr::Is(test) => test.needles(),
                Expr::Any(parts) => {
                    let (needles, settled): (Vec<_>, Vec<_>) = parts.iter().map(text).collect::<Option<Vec<_>>>()?.into_iter().unzip();
                    Some((needles.concat(), settled.into_iter().all(|is_settled| is_settled)))
                }
                Expr::All(parts) => {
                    let shortest = |(needles, _): &(Vec<Needle>, bool)| (std::cmp::Reverse(needles.len()), needles.iter().map(Needle::len).min());
                    let (needles, is_settled) = parts.iter().filter_map(text).max_by_key(shortest)?;
                    Some((needles, is_settled && parts.len() == 1))
                }
                Expr::Not(_) => None,
            }
        }
        text(&self.expr)
    }
}

impl Test {
    /// As [`Query::needles`], for this test alone.
    fn needles(&self) -> Option<(Vec<Needle>, bool)> {
        let useful = |needle: Needle| (!needle.is_empty()).then(|| vec![needle]);
        match self {
            Test::Name(Pattern::Text(needle)) => Some((useful(needle.clone())?, true)),
            Test::Name(Pattern::Exact(exact)) => Some((useful(exact.needle())?, false)),
            Test::Name(Pattern::Wildcards(wildcards)) | Test::Path(Pattern::Wildcards(wildcards)) => Some((useful(wildcards.needle.clone()?)?, false)),
            Test::Extension(wanted) if wanted.iter().all(|w| !w.is_empty()) => {
                Some((wanted.iter().map(|w| Needle::new(&fold(&format!(".{w}")), false, true)).collect(), false))
            }
            _ => None,
        }
    }

    /// How expensive the test is, so cheap ones can rule an item out first.
    fn cost(&self) -> u8 {
        match self {
            Test::Content(_) => 4,
            Test::Path(_) | Test::Inside(_) | Test::PathLength(_) | Test::Depth(_) => 3,
            Test::Name(Pattern::Regex(_) | Pattern::Wildcards(_) | Pattern::Exact(_)) => 2,
            Test::Name(_) | Test::NoExtension | Test::Extension(_) | Test::Kind(_) | Test::NameLength(_) | Test::TimeOfDay(_) => 1,
            _ => 0,
        }
    }

    /// Answers from the name alone, as written and as [`Needle`] wants it. `None` when that is not enough.
    pub(crate) fn on_name(&self, name: &str, folded: &str) -> Option<bool> {
        // Whether these are files is not known yet.
        let if_file = |found: bool| if found { None } else { Some(false) };
        match self {
            Test::Name(pattern) => Some(pattern.matches(name, folded)),
            Test::NoExtension => Some(!name.contains('.')),
            Test::Extension(wanted) => if_file(name.contains('.') && wanted.iter().any(|w| extension(name).eq_ignore_ascii_case(w))),
            Test::Kind(wanted) => if_file(wanted.contains(&Kind::of(name))),
            Test::NameLength(bounds) => Some(bounds.contains(&utf16_len(name))),
            _ => None,
        }
    }

    pub(crate) fn needs_name(&self) -> bool {
        matches!(self, Test::Name(_) | Test::NoExtension | Test::Extension(_) | Test::Kind(_) | Test::NameLength(_))
    }

    /// Answers from an item's own numbers. Only asked when the name was not enough.
    pub(crate) fn on_info(&self, size: u64, modified: u32, flags: Flags, zone: &TimeZone) -> Option<bool> {
        let is_dir = flags.has(Flags::DIR);
        Some(match self {
            Test::Extension(_) | Test::Kind(_) => !is_dir,
            Test::Size(bounds) => bounds.contains(&size),
            Test::Modified(bounds) => modified != 0 && bounds.contains(&modified.into()),
            Test::TimeOfDay(bounds) => modified != 0 && bounds.contains(&time_of_day(modified, zone)),
            Test::Folder(folder) => is_dir == *folder,
            Test::Empty { folder: false } => !is_dir && size == 0,
            Test::Attributes(wanted) => flags.0 & wanted.0 == wanted.0,
            _ => return None,
        })
    }
}

/// Windows counts path lengths in UTF-16 units.
pub(crate) fn utf16_len(text: &str) -> u64 {
    if text.is_ascii() { text.len() as u64 } else { text.encode_utf16().count() as u64 }
}

fn time_of_day(modified: u32, zone: &TimeZone) -> u64 {
    let offset = Timestamp::from_second(modified.into()).map_or(0, |t| zone.to_offset(t).seconds());
    (i64::from(modified) + i64::from(offset)).rem_euclid(86_400) as u64
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::report::Report;
    use crate::import::sample_tree;

    fn report() -> Report {
        Report::new(sample_tree(
            r#""C:\q\da",10,0,2026/01/01 00:00:00,32,0,0
"C:\q\dab.txt",50,0,2025/12/31 23:59:59,32,0,0
"C:\q\noext",100,0,2026/01/01 13:00:00,32,0,0
"C:\q\.mp3",5,0,2026/12/24 11:58:00,32,0,0
"C:\q\DANCE.mp3",5000,8192,2026/12/24 09:00:00,32,0,0
"C:\q\a=0b.txt",0,0,2026/12/24 09:00:00,32,0,0
"C:\q\dance hits\song.wav",1024,4096,2026/12/24 09:00:00,32,0,0
"C:\q\Music\one two.txt",99,0,2026/12/24 09:00:00,32,0,0
"C:\q\Music\ünicode.TXT",1,0,2026/12/24 09:00:00,32,0,0
"C:\q\empty\",0,0,2026/12/24 09:00:00,16,0,0"#,
        ))
    }

    fn now() -> SystemTime {
        "2026-12-24T12:00:00".parse::<jiff::civil::DateTime>().unwrap().to_zoned(TimeZone::system()).unwrap().into()
    }

    fn found(report: &Report, query: &str) -> Vec<String> {
        let query = Query::parse(query, now()).unwrap();
        let mut names: Vec<_> = report.search(&query, 100).ids.iter().map(|&id| report.tree.name(id).to_owned()).collect();
        names.sort();
        names
    }

    /// The expected results come from running WizTree 4.33 on the same files.
    #[test]
    fn answers_like_wiztree() {
        let r = report();
        for (query, expected) in [
            ("=file da*", &["DANCE.mp3", "da", "dab.txt"][..]),
            ("*.mp3", &[".mp3", "DANCE.mp3"]),
            ("=file *.", &["da", "noext"]),
            ("\"=0\"", &["a=0b.txt"]),
            ("=1k =file", &["song.wav"]),
            ("<=2026/01/01", &["da", "dab.txt", "noext"]),
            ("<2026/01/01", &["dab.txt"]),
            ("=1:00pm", &["noext"]),
            ("<=3am", &["da"]),
            ("Music\\", &["Music", "one two.txt", "ünicode.TXT"]),
            ("*Music\\*", &["Music", "one two.txt", "ünicode.TXT"]),
            ("*\\one*", &["one two.txt"]),
            ("\"one two\"", &["one two.txt"]),
            ("=folder music", &["Music"]),
            ("=file !*.mp3|D* >0 !*.txt", &["DANCE.mp3", "da", "noext", "song.wav"]),
            ("u* =file", &["ünicode.TXT"]),
            ("/^d.*3$", &["DANCE.mp3"]),
            ("dance !hits", &["DANCE.mp3"]),
            ("*.mp3|*.wav", &[".mp3", "DANCE.mp3", "song.wav"]),
            ("namelen=2", &["da"]),
            (">NOW-5", &[".mp3"]),
            (">today", &[]),
            ("a=0 >0 *.txt", &["dab.txt", "one two.txt", "ünicode.TXT"]),
        ] {
            assert_eq!(found(&r, query), expected, "{query}");
        }
    }

    #[test]
    fn friendly_words_narrow_the_search() {
        let r = report();
        for (query, expected) in [
            ("kind:audio in:\"dance hits\"", &["song.wav"][..]),
            ("ext:mp3,wav larger:1k", &["DANCE.mp3", "song.wav"]),
            ("older:11m type:file", &["da", "dab.txt", "noext"]),
            ("newer:1h", &[".mp3"]),
            ("empty:folder", &["empty"]),
            ("in:c:\\q\\music", &["one two.txt", "ünicode.TXT"]),
            ("in:mus", &[]),
        ] {
            assert_eq!(found(&r, query), expected, "{query}");
        }
    }

    #[test]
    fn understands_everythings_functions() {
        let r = report();
        for (query, expected) in [
            ("<dance !hits>|<ext:wav>", &["DANCE.mp3", "song.wav"][..]),
            ("<dance size:>1k>", &["DANCE.mp3"]),
            ("!<*.txt|*.mp3> >0 file:", &["da", "noext", "song.wav"]),
            ("<=2026/01/01 <da|noext>", &["da", "dab.txt", "noext"]),
            ("case:DANCE", &["DANCE.mp3"]),
            ("case:dance", &["dance hits"]),
            ("case:DA*", &["DANCE.mp3"]),
            ("case:*.txt", &["a=0b.txt", "dab.txt", "one two.txt"]),
            ("diacritics:unicode*", &[]),
            ("diacritics:ünicode*", &["ünicode.TXT"]),
            ("ww:da", &["da"]),
            ("startwith:one", &["one two.txt"]),
            ("endwith:two.txt", &["one two.txt"]),
            ("diacritics:ünicode", &["ünicode.TXT"]),
            ("diacritics:unicode", &[]),
            ("file:path:music", &["one two.txt", "ünicode.TXT"]),
            ("folder:music", &["Music"]),
            ("ext:mp3;wav size:tiny", &[".mp3", "DANCE.mp3", "song.wav"]),
            ("file: size:99..100", &["noext", "one two.txt"]),
            ("file: size:1k", &["song.wav"]),
            ("file: size:4k", &["DANCE.mp3"]),
            ("file: size:5b", &[".mp3"]),
            ("dm:2025", &["dab.txt"]),
            ("dm:2026-01", &["da", "noext"]),
            ("dm:last5mins", &[".mp3"]),
            ("dm:last1day !dm:prevyear file:", &[".mp3", "DANCE.mp3", "a=0b.txt", "one two.txt", "song.wav", "ünicode.TXT"]),
            ("dm:31.12.2025", &["dab.txt"]),
            ("dm:thisweek pic:|audio:", &[".mp3", "DANCE.mp3", "song.wav"]),
            ("dm:2025-12-31..2026-01-01", &["da", "dab.txt", "noext"]),
            ("len:2", &["da"]),
            ("depth:2", &["one two.txt", "song.wav", "ünicode.TXT"]),
            ("empty:", &["empty"]),
        ] {
            assert_eq!(found(&r, query), expected, "{query}");
        }
        assert!(Query::parse("dupe:", now()).is_err(), "a scan cannot answer this");
        assert!(Query::parse_for(Dialect::Live, "a>1m", now()).is_err(), "the live index cannot answer this");
    }

    #[test]
    fn finds_text_inside_files() {
        let dir = tempfile::tempdir().unwrap();
        // The first read takes 1 MB and the longer form of the text, so each of these begins in it and ends in the next.
        let long = "x".repeat((1 << 20) + 9) + "Needle in a file";
        let wide: Vec<u8> = "a needle".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let polish: Vec<u8> = "zaŻółĆ".encode_utf16().flat_map(u16::to_le_bytes).collect();
        // Longer as UTF-8 than as UTF-16, and only its last byte is in the second read.
        let japanese = "x".repeat((1 << 20) + 1) + "日本";
        for (name, text) in [("across.txt", long.as_bytes()), ("wide.txt", &wide), ("polish.txt", &polish), ("japanese.txt", japanese.as_bytes()), ("other.txt", b"nothing")] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let r = Report::scan(dir.path(), |_| true).unwrap();
        for (query, expected) in [
            ("content:NEEDLE", &["across.txt", "wide.txt"][..]),
            ("case-content:Needle", &["across.txt"]),
            ("content:ZAŻółĆ", &["polish.txt"]),
            ("content:łć", &[]),
            ("content:日本", &["japanese.txt"]),
        ] {
            assert_eq!(found(&r, query), expected, "{query}");
        }
    }

    #[test]
    fn nested_matches_are_counted_once() {
        let r = report();
        let matches = r.search(&Query::parse("dance", now()).unwrap(), 1);
        assert_eq!((matches.ids.len(), matches.total), (1, 2));
        assert_eq!(r.search(&Query::parse("song|dance", now()).unwrap(), 9).bytes, 8192 + 4096);
    }

    #[test]
    fn the_longest_searches_work_and_longer_ones_are_a_mistake() {
        for part in ["?", "*a", "*ü", "?*", "\\*", "*\\?", "a|", "日*"] {
            for dialect in [Dialect::Scan, Dialect::Live] {
                for before in ["", "case:", "path:", "diacritics:path:", "child:"] {
                    let parse = |length: usize| Query::parse_for(dialect, &format!("{before}{}", part.repeat((length - before.len()) / part.len())), now());
                    assert!(parse(4000).is_ok() || before == "child:" && dialect == Dialect::Scan, "{before}{part}");
                    assert!(parse(5000).is_err());
                }
            }
        }
    }

    #[test]
    fn a_mistake_says_where_it_is() {
        for (query, range) in [("music >=abc", 6..11), ("colour:red", 0..10), ("a |/[", 3..5), ("older:soon x", 0..10)] {
            assert_eq!(Query::parse(query, now()).err().map(|e| e.range), Some(range), "{query}");
        }
        assert!(Query::parse("  ", now()).unwrap().is_empty());
    }
}
