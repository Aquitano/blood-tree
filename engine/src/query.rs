//! WizTree's search language plus words that are easier to remember. `cli/README.md` lists every
//! term.

use std::ops::{Range, RangeInclusive};
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR};
use std::time::SystemTime;

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, Zoned};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};

use crate::kind::{Kind, extension};
use crate::names::{NameIndex, Needle, fold};
use crate::report::{Report, id_runs, keep_largest};
use crate::scan::{NodeId, ROOT, Tree};

/// The character that starts a regular expression: the slash that is not a path separator.
const REGEX_PREFIX: char = if MAIN_SEPARATOR == '\\' { '/' } else { '\\' };

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct QueryError {
    /// The bytes of the query that are wrong.
    pub range: Range<usize>,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct Query {
    /// Every term must match, and a term matches when one of its alternatives does.
    terms: Vec<Vec<Alternative>>,
    zone: TimeZone,
}

#[derive(Clone, Debug)]
struct Alternative {
    negated: bool,
    test: Test,
}

type Bounds = RangeInclusive<u64>;

#[derive(Clone, Debug)]
enum Test {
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
}

#[derive(Clone, Debug)]
enum Pattern {
    Text(Needle),
    /// Like [`Pattern::Text`], this sees text without accents.
    Wildcards(Regex),
    /// Written by the user, so it sees text exactly as it is.
    Regex(Regex),
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Matches {
    /// Largest first, at most as many as asked for.
    pub ids: Vec<NodeId>,
    pub total: usize,
    /// Space used by all matches, counting nothing twice.
    pub bytes: u64,
}

impl Query {
    pub fn parse(text: &str, now: SystemTime) -> Result<Query, QueryError> {
        let zone = TimeZone::system();
        let now = Timestamp::try_from(now).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned(zone.clone());
        let mut terms = split(text)
            .into_iter()
            .map(|term| term.into_iter().map(|word| parse_word(&word, &now)).collect::<Result<Vec<_>, _>>())
            .collect::<Result<Vec<_>, _>>()?;
        terms.sort_by_key(|term| term.iter().map(|a| a.test.cost()).max());
        Ok(Query { terms, zone })
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    fn uses(&self, is_used: impl Fn(&Test) -> bool) -> bool {
        self.terms.iter().flatten().any(|a| is_used(&a.test))
    }

    /// A term that the name index can answer on its own, and whether that settles the whole query.
    fn indexed_term(&self) -> Option<(Vec<&Needle>, bool)> {
        let needle = |a: &'_ Alternative| matches!(&a.test, Test::Name(Pattern::Text(n)) if !a.negated && !n.is_empty);
        let term = self.terms.iter().find(|term| term.iter().all(needle))?;
        let needles = term.iter().filter_map(|a| if let Test::Name(Pattern::Text(n)) = &a.test { Some(n) } else { None });
        Some((needles.collect(), self.terms.len() == 1))
    }

    fn matches(&self, item: &Item) -> bool {
        self.terms.iter().all(|term| term.iter().any(|a| a.test.matches(item, &self.zone) != a.negated))
    }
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
    if let Some((needles, is_whole_query)) = query.indexed_term() {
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
    let is_regex = |test: &Test| matches!(test, Test::Path(Pattern::Regex(_)));
    let needs_path = query.uses(|t| is_regex(t) || matches!(t, Test::PathLength(_)));
    let needs_folded = query.uses(|t| !is_regex(t) && matches!(t, Test::Path(_) | Test::Inside(_)));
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
        if query.matches(&Item { tree, id, name, names, folder: &folder }) {
            found.push(id);
        }
    }
    found
}

impl Test {
    /// How expensive the test is, so cheap ones can rule an item out first.
    fn cost(&self) -> u8 {
        match self {
            Test::Path(_) | Test::Inside(_) | Test::PathLength(_) => 3,
            Test::Name(Pattern::Regex(_) | Pattern::Wildcards(_)) => 2,
            Test::Name(_) | Test::NoExtension | Test::Extension(_) | Test::Kind(_) | Test::NameLength(_) | Test::TimeOfDay(_) => 1,
            Test::Size(_) | Test::Allocated(_) | Test::Modified(_) | Test::Folder(_) | Test::Empty { .. } => 0,
        }
    }

    fn matches(&self, item: &Item, zone: &TimeZone) -> bool {
        let node = item.tree.info(item.id);
        let is_dir = item.tree.is_dir(item.id);
        match self {
            Test::Name(Pattern::Text(needle)) => needle.is_in(item.names.name(item.id)),
            Test::Name(Pattern::Wildcards(regex)) => regex.is_match(item.names.name(item.id).trim_matches('\0')),
            Test::Name(Pattern::Regex(regex)) => regex.is_match(item.name),
            Test::Path(Pattern::Text(needle)) => needle.is_in(&item.folder.folded_path),
            Test::Path(Pattern::Wildcards(regex)) => regex.is_match(&item.folder.folded_path),
            Test::Path(Pattern::Regex(regex)) => regex.is_match(&item.folder.path),
            Test::Inside(needle) => needle.is_in(&item.folder.folded_path[..item.folder.folded_len]),
            Test::NoExtension => !item.name.contains('.'),
            Test::Extension(wanted) => {
                !is_dir && item.name.contains('.') && wanted.iter().any(|w| extension(item.name).eq_ignore_ascii_case(w))
            }
            Test::Kind(wanted) => !is_dir && wanted.contains(&Kind::of(item.name)),
            Test::Size(bounds) => bounds.contains(&node.size),
            Test::Allocated(bounds) => bounds.contains(&node.allocated),
            Test::Modified(bounds) => node.modified != 0 && bounds.contains(&node.modified.into()),
            Test::TimeOfDay(bounds) => node.modified != 0 && bounds.contains(&time_of_day(node.modified, zone)),
            Test::NameLength(bounds) => bounds.contains(&utf16_len(item.name)),
            Test::PathLength(bounds) => bounds.contains(&(item.folder.units + utf16_len(item.name))),
            Test::Folder(folder) => is_dir == *folder,
            Test::Empty { folder: true } => is_dir && node.files == 0 && node.dirs == 0 && !item.tree.is_link(item.id) && !item.tree.is_unreadable(item.id),
            Test::Empty { folder: false } => !is_dir && node.size == 0,
        }
    }
}

/// Windows counts path lengths in UTF-16 units.
fn utf16_len(text: &str) -> u64 {
    if text.is_ascii() { text.len() as u64 } else { text.encode_utf16().count() as u64 }
}

fn time_of_day(modified: u32, zone: &TimeZone) -> u64 {
    let offset = Timestamp::from_second(modified.into()).map_or(0, |t| zone.to_offset(t).seconds());
    (i64::from(modified) + i64::from(offset)).rem_euclid(86_400) as u64
}

impl Pattern {
    fn name(text: &str) -> Pattern {
        let folded = fold(text);
        let inner = folded.trim_matches('*');
        if inner.contains(['*', '?']) {
            return Pattern::Wildcards(wildcards(&folded, "^", "$"));
        }
        let (open_start, open_end) = (folded.starts_with('*'), folded.ends_with('*'));
        Pattern::Text(Needle::new(inner, !open_start && open_end, open_start && !open_end))
    }

    /// Paths match anywhere, but a wildcard pattern without a final `*` has to reach the end.
    fn path(text: &str) -> Pattern {
        let folded = fold(text);
        let inner = folded.trim_matches('*');
        if inner == folded.trim_start_matches('*') && (inner != folded || inner.contains(['*', '?'])) {
            return Pattern::Wildcards(wildcards(inner, "", r"[/\\]?$"));
        }
        if inner.contains(['*', '?']) {
            return Pattern::Wildcards(wildcards(inner, "", ""));
        }
        Pattern::Text(Needle::new(inner, false, false))
    }
}

fn wildcards(pattern: &str, start: &str, end: &str) -> Regex {
    let body: String = pattern
        .chars()
        .map(|c| match c {
            '*' => ".*".to_owned(),
            '?' => ".".to_owned(),
            c => regex::escape(c.encode_utf8(&mut [0; 4])),
        })
        .collect();
    build_regex(&format!("{start}{body}{end}")).expect("escaped text is a valid expression")
}

fn build_regex(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern).case_insensitive(true).dot_matches_new_line(true).build()
}

/// One alternative with its quotes and `!` removed.
struct Word {
    range: Range<usize>,
    text: String,
    /// Quotes around the whole word turn off everything except names, paths and wildcards.
    quoted: bool,
    negated: bool,
    regex: bool,
}

/// Spaces separate terms and `|` separates alternatives, except inside quotes.
fn split(text: &str) -> Vec<Vec<Word>> {
    let mut terms = Vec::new();
    let mut term: Vec<Word> = Vec::new();
    let mut word = Word::at(0);
    let mut in_quotes = false;
    for (at, c) in text.char_indices().chain([(text.len(), ' ')]) {
        let is_end = at == text.len();
        match c {
            '"' => {
                word.quoted |= word.text.is_empty() && !word.regex;
                in_quotes = !in_quotes;
            }
            c if is_end || (!in_quotes && (c.is_whitespace() || (c == '|' && !word.regex))) => {
                word.range.end = at;
                let done = std::mem::replace(&mut word, Word::at(at + c.len_utf8()));
                term.extend((!done.text.is_empty()).then_some(done));
                if c != '|' && !term.is_empty() {
                    terms.push(std::mem::take(&mut term));
                }
            }
            '!' if word.text.is_empty() && !word.quoted && !word.regex => word.negated = !word.negated,
            REGEX_PREFIX if word.text.is_empty() && !word.quoted && !word.regex => word.regex = true,
            c => word.text.push(c),
        }
    }
    terms
}

impl Word {
    fn at(start: usize) -> Word {
        Word { range: start..start, text: String::new(), quoted: false, negated: false, regex: false }
    }

    fn error(&self, message: impl Into<String>) -> QueryError {
        QueryError { range: self.range.clone(), message: message.into() }
    }
}

fn parse_word(word: &Word, now: &Zoned) -> Result<Alternative, QueryError> {
    let test = if word.regex {
        parse_regex(word, &word.text)?
    } else if word.quoted {
        name_or_path(&word.text)
    } else if let Some((field, comparison, value)) = split_comparison(&word.text) {
        parse_comparison(word, &field, comparison, value, now)?
    } else if let Some((key, value)) = split_key(&word.text) {
        parse_key(word, &key.to_ascii_lowercase(), value, now)?
    } else {
        name_or_path(&word.text)
    };
    Ok(Alternative { negated: word.negated, test })
}

/// `key:value`, but not `C:\` or a time.
fn split_key(text: &str) -> Option<(&str, &str)> {
    text.split_once(':').filter(|(key, _)| key.len() > 1 && key.bytes().all(|b| b.is_ascii_alphabetic()))
}

fn name_or_path(text: &str) -> Test {
    let text = if MAIN_SEPARATOR == '\\' { text.replace('/', "\\") } else { text.to_owned() };
    match text.as_str() {
        "*." => Test::NoExtension,
        t if t.contains(MAIN_SEPARATOR) => Test::Path(Pattern::path(t)),
        t => Test::Name(Pattern::name(t)),
    }
}

/// A regular expression searches the path when it mentions a separator.
fn parse_regex(word: &Word, text: &str) -> Result<Test, QueryError> {
    let regex = build_regex(text).map_err(|e| {
        let reason = e.to_string();
        let last_line = reason.lines().last().unwrap_or_default().trim_start_matches("error: ");
        word.error(format!("This regular expression does not work: {last_line}"))
    })?;
    let separator = if MAIN_SEPARATOR == '\\' { r"\\" } else { "/" };
    let pattern = Pattern::Regex(regex);
    Ok(if text.contains(separator) { Test::Path(pattern) } else { Test::Name(pattern) })
}

fn parse_key(word: &Word, key: &str, value: &str, now: &Zoned) -> Result<Test, QueryError> {
    if value.is_empty() {
        return Err(word.error(format!("Write a value straight after \"{key}:\"")));
    }
    let list = || value.split(',').filter(|v| !v.is_empty());
    match key {
        "name" => Ok(Test::Name(Pattern::name(value))),
        "path" => Ok(Test::Path(Pattern::path(value))),
        "regex" => parse_regex(word, value),
        "ext" => Ok(Test::Extension(list().map(|e| e.trim_start_matches(['*', '.']).to_owned()).collect())),
        "kind" => list().map(|k| parse_kind(word, k)).collect::<Result<_, _>>().map(Test::Kind),
        "in" => Ok(Test::Inside(Needle::new(&inside(value), false, false))),
        "type" => match value.to_ascii_lowercase().as_str() {
            "file" => Ok(Test::Folder(false)),
            "folder" => Ok(Test::Folder(true)),
            _ => Err(word.error("Use type:file or type:folder")),
        },
        "empty" => match value.to_ascii_lowercase().as_str() {
            "file" => Ok(Test::Empty { folder: false }),
            "folder" => Ok(Test::Empty { folder: true }),
            _ => Err(word.error("Use empty:file or empty:folder")),
        },
        "larger" | "smaller" => {
            let comparison = if key == "larger" { Comparison::AtLeast } else { Comparison::AtMost };
            let size = parse_size(value).ok_or_else(|| word.error(format!("\"{value}\" is not a size. Try {key}:500m or {key}:1g")))?;
            Ok(Test::Size(comparison.bounds(size, size)))
        }
        "older" | "newer" => {
            let moment = parse_age(value, now)
                .or_else(|| parse_date(value).and_then(|d| start_of(d, now)))
                .ok_or_else(|| word.error(format!("\"{value}\" is not an age. Try {key}:7d, {key}:3w, {key}:6m or {key}:1y")))?;
            let comparison = if key == "older" { Comparison::Below } else { Comparison::AtLeast };
            Ok(Test::Modified(comparison.bounds(moment, moment)))
        }
        _ => Err(word.error(format!("There is no filter called \"{key}:\". Put the word in quotes to search for it as a name"))),
    }
}

/// `downloads` means a folder with exactly that name, and a path means that path.
fn inside(value: &str) -> String {
    let separator = MAIN_SEPARATOR;
    let value = fold(&if separator == '\\' { value.replace('/', "\\") } else { value.to_owned() });
    let end = value.trim_end_matches(separator);
    if value.contains(separator) || value.ends_with(':') { format!("{end}{separator}") } else { format!("{separator}{end}{separator}") }
}

fn parse_kind(word: &Word, text: &str) -> Result<Kind, QueryError> {
    let wanted = text.to_ascii_lowercase();
    let is_wanted = |k: &Kind| {
        let label = k.label().to_ascii_lowercase();
        label == wanted || label.trim_end_matches('s') == wanted
    };
    Kind::ALL.into_iter().find(is_wanted).ok_or_else(|| {
        let known: Vec<_> = Kind::ALL.iter().map(|k| k.label().to_ascii_lowercase()).collect();
        word.error(format!("There is no kind \"{text}\". Use one of {}", known.join(", ")))
    })
}

#[derive(Clone, Copy)]
enum Comparison {
    Equal,
    Above,
    AtLeast,
    Below,
    AtMost,
}

impl Comparison {
    /// `first..=last` is everything the written value stands for, such as all seconds of a day.
    fn bounds(self, first: u64, last: u64) -> Bounds {
        // `1..=0` holds nothing.
        const NOTHING: Bounds = RangeInclusive::new(1, 0);
        match self {
            Comparison::Equal => first..=last,
            Comparison::Above => last.checked_add(1).map_or(NOTHING, |from| from..=u64::MAX),
            Comparison::AtLeast => first..=u64::MAX,
            Comparison::Below => first.checked_sub(1).map_or(NOTHING, |to| 0..=to),
            Comparison::AtMost => 0..=last,
        }
    }
}

/// Splits `a>=100m` into its field, comparison and value.
fn split_comparison(text: &str) -> Option<(String, Comparison, &str)> {
    let at = text.find(['=', '<', '>'])?;
    let field = text[..at].to_ascii_lowercase();
    if !matches!(field.as_str(), "" | "a" | "namelen" | "pathlen") {
        return None;
    }
    let rest = &text[at..];
    let (comparison, len) = match rest.as_bytes() {
        [b'>', b'=', ..] => (Comparison::AtLeast, 2),
        [b'<', b'=', ..] => (Comparison::AtMost, 2),
        [b'>', ..] => (Comparison::Above, 1),
        [b'<', ..] => (Comparison::Below, 1),
        _ => (Comparison::Equal, 1),
    };
    Some((field, comparison, &rest[len..]))
}

fn parse_comparison(word: &Word, field: &str, comparison: Comparison, value: &str, now: &Zoned) -> Result<Test, QueryError> {
    if value.is_empty() {
        return Err(word.error("Write the value straight after the sign, for example >=500m"));
    }
    let size = || parse_size(value).ok_or_else(|| word.error(format!("\"{value}\" is not a size. Try 500m or 1g")));
    match field {
        "a" => return size().map(|s| Test::Allocated(comparison.bounds(s, s))),
        "namelen" | "pathlen" => {
            let length = value.parse().map_err(|_| word.error(format!("\"{value}\" is not a whole number")))?;
            let bounds = comparison.bounds(length, length);
            return Ok(if field == "namelen" { Test::NameLength(bounds) } else { Test::PathLength(bounds) });
        }
        _ => {}
    }
    let lower = value.to_ascii_lowercase();
    if let (Comparison::Equal, "file" | "folder") = (comparison, lower.as_str()) {
        return Ok(Test::Folder(lower == "folder"));
    }
    if let Some((first, last)) = parse_moment(&lower, now) {
        return Ok(Test::Modified(comparison.bounds(first, last)));
    }
    if let Some(seconds) = parse_time(&lower) {
        return Ok(Test::TimeOfDay(comparison.bounds(seconds, seconds)));
    }
    parse_size(value).map(|s| Test::Size(comparison.bounds(s, s))).ok_or_else(|| {
        word.error(format!(
            "\"{value}\" is not a size, date or time. Try 500m, 2026/01/31, today-7 or 13:00, or put it in quotes to search for it as a name"
        ))
    })
}

/// Reads `500`, `500m` or `1.5gb` as bytes, where a kilobyte is 1024 bytes.
pub fn parse_size(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let number_len = lower.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(lower.len());
    let (number, unit) = lower.split_at(number_len);
    let power = match unit {
        "" | "b" => 0,
        "k" | "kb" => 1,
        "m" | "mb" => 2,
        "g" | "gb" => 3,
        "t" | "tb" => 4,
        _ => return None,
    };
    let scale = 1u64 << (10 * power);
    match number.parse::<u64>() {
        Ok(whole) => whole.checked_mul(scale),
        Err(_) => number.parse::<f64>().ok().map(|n| (n * scale as f64) as u64),
    }
}

fn parse_date(text: &str) -> Option<Date> {
    Date::strptime("%Y/%m/%d", text).or_else(|_| Date::strptime("%Y-%m-%d", text)).ok()
}

fn start_of(date: Date, now: &Zoned) -> Option<u64> {
    date.to_zoned(now.time_zone().clone()).ok().map(|z| seconds(&z))
}

fn seconds(moment: &Zoned) -> u64 {
    moment.timestamp().as_second().max(0) as u64
}

/// The first and last second that a date, `today-7` or `now-1h` stands for.
fn parse_moment(text: &str, now: &Zoned) -> Option<(u64, u64)> {
    let day = |date: Date| Some((start_of(date, now)?, start_of(date.tomorrow().ok()?, now)?.saturating_sub(1)));
    if let Some(date) = parse_date(text) {
        return day(date);
    }
    let (from_now, rest) = match (text.strip_prefix("now"), text.strip_prefix("today")) {
        (Some(rest), _) => (true, rest),
        (_, Some(rest)) => (false, rest),
        _ => return None,
    };
    if rest.is_empty() {
        return if from_now { Some((seconds(now), seconds(now))) } else { day(now.date()) };
    }
    let sign = if rest.starts_with('-') { -1 } else { 1 };
    let amount = rest.strip_prefix(['+', '-'])?;
    let (digits, unit) = amount.split_at(amount.find(|c: char| !c.is_ascii_digit()).unwrap_or(amount.len()));
    let count = sign * digits.parse::<i64>().ok()?;
    let exact = |span: Result<Span, jiff::Error>| {
        let moment = seconds(&now.checked_add(span.ok()?).ok()?);
        Some((moment, moment))
    };
    match unit {
        "s" => exact(Span::new().try_seconds(count)),
        "m" => exact(Span::new().try_minutes(count)),
        "h" => exact(Span::new().try_hours(count)),
        "" if from_now => exact(Span::new().try_minutes(count)),
        "" | "d" => day(now.date().checked_add(Span::new().try_days(count).ok()?).ok()?),
        _ => None,
    }
}

/// `1y` ago, counted by the calendar.
fn parse_age(text: &str, now: &Zoned) -> Option<u64> {
    let (digits, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let count: i64 = digits.parse().ok()?;
    let span = Span::new();
    let span = match unit.to_ascii_lowercase().as_str() {
        "h" => span.try_hours(count),
        "d" => span.try_days(count),
        "w" => span.try_weeks(count),
        "m" | "mo" => span.try_months(count),
        "y" => span.try_years(count),
        _ => return None,
    };
    now.checked_sub(span.ok()?).ok().map(|z| seconds(&z))
}

/// Seconds since midnight for `13:00`, `1:00pm` or `3am`.
fn parse_time(text: &str) -> Option<u64> {
    let time = ["%H:%M:%S", "%H:%M", "%I:%M:%S%p", "%I:%M%p", "%I%p"].iter().find_map(|f| Time::strptime(f, text).ok())?;
    Some(time.hour() as u64 * 3600 + time.minute() as u64 * 60 + time.second() as u64)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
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
    fn nested_matches_are_counted_once() {
        let r = report();
        let matches = r.search(&Query::parse("dance", now()).unwrap(), 1);
        assert_eq!((matches.ids.len(), matches.total), (1, 2));
        assert_eq!(r.search(&Query::parse("song|dance", now()).unwrap(), 9).bytes, 8192 + 4096);
    }

    #[test]
    fn a_mistake_says_where_it_is() {
        for (query, range) in [("music >=abc", 6..11), ("colour:red", 0..10), ("a |/[", 3..5), ("older:soon x", 0..10)] {
            assert_eq!(Query::parse(query, now()).err().map(|e| e.range), Some(range), "{query}");
        }
        assert!(Query::parse("  ", now()).unwrap().is_empty());
    }
}
