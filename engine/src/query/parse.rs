//! Reads what was typed.

use std::ops::{Range, RangeInclusive};
use std::path::MAIN_SEPARATOR;

use jiff::Zoned;

use super::moment::{parse_age, parse_date, parse_moment, parse_period, parse_time, start_of};
use super::pattern::{Exact, How, build_regex};
use super::{Bounds, Children, Content, Dialect, Expr, Pattern, QueryError, Test};
use crate::kind::Kind;
use crate::names::{Needle, fold};
use crate::scan::Flags;

/// The character that starts a regular expression: the slash that is not a path separator.
const REGEX_PREFIX: char = if MAIN_SEPARATOR == '\\' { '/' } else { '\\' };

pub fn expression(text: &str, now: &Zoned, dialect: Dialect) -> Result<Expr<Test>, QueryError> {
    Reader { text, at: 0, now, dialect }.group(false)
}

/// One word with its quotes removed.
struct Word {
    range: Range<usize>,
    text: String,
    /// Quotes around the whole word turn off everything except names, paths and wildcards.
    quoted: bool,
    regex: bool,
}

/// Reads terms from left to right. Spaces join them with "and", `|` with "or", which binds tighter, and
/// `<` and `>` hold a group together.
struct Reader<'a> {
    text: &'a str,
    at: usize,
    now: &'a Zoned,
    dialect: Dialect,
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn skip_spaces(&mut self) {
        let rest = &self.text[self.at..];
        self.at += rest.len() - rest.trim_start().len();
    }

    fn group(&mut self, is_inner: bool) -> Result<Expr<Test>, QueryError> {
        let mut all = Vec::new();
        let mut any = Vec::new();
        let mut is_or = false;
        loop {
            self.skip_spaces();
            match self.peek() {
                None => break,
                Some('|') => {
                    self.at += 1;
                    is_or = !any.is_empty();
                    continue;
                }
                Some('>') if is_inner && !self.is_comparison() => {
                    self.at += 1;
                    break;
                }
                _ => {}
            }
            if !std::mem::take(&mut is_or) {
                all.extend(joined(std::mem::take(&mut any)));
            }
            any.extend(self.term(is_inner)?);
        }
        all.extend(joined(any));
        Ok(if all.len() == 1 { all.remove(0) } else { Expr::All(all) })
    }

    fn term(&mut self, is_inner: bool) -> Result<Option<Expr<Test>>, QueryError> {
        let mut is_negated = false;
        while self.peek() == Some('!') {
            is_negated = !is_negated;
            self.at += 1;
        }
        let expr = if self.peek() == Some('<') && !self.is_comparison() {
            self.at += 1;
            Some(self.group(true)?).filter(|group| !matches!(group, Expr::All(parts) if parts.is_empty()))
        } else {
            let word = self.word(is_inner);
            if word.text.is_empty() { None } else { Some(parse_word(&word, self.now, self.dialect)?) }
        };
        Ok(expr.map(|expr| if is_negated { Expr::Not(Box::new(expr)) } else { expr }))
    }

    /// Whether the `<` or `>` here belongs to a size, date or time, as in `<2026/01/01`. A typing mistake
    /// such as `>=abc` counts too, so that it is reported.
    fn is_comparison(&self) -> bool {
        let value = &self.text[self.at + 1..];
        let end = value.find(|c: char| c.is_whitespace() || matches!(c, '|' | '<' | '>')).unwrap_or(value.len());
        let lower = value[..end].to_ascii_lowercase();
        value.starts_with('=') || parse_size(&lower).is_some() || parse_moment(&lower, self.now).is_some() || parse_time(&lower).is_some()
    }

    fn word(&mut self, is_inner: bool) -> Word {
        let mut word = Word { range: self.at..self.at, text: String::new(), quoted: false, regex: false };
        let mut in_quotes = false;
        while let Some(c) = self.peek() {
            // `size:>1g` goes on after its sign, but `<file:>` ends there.
            let has_value = self.text[self.at + c.len_utf8()..].starts_with(|c: char| !c.is_whitespace() && !matches!(c, '|' | '<' | '>'));
            let is_after_field = has_value && (matches!(word.text.as_str(), "" | "a" | "namelen" | "pathlen") || word.text.ends_with(':'));
            match c {
                '"' => {
                    word.quoted |= word.text.is_empty() && !word.regex;
                    in_quotes = !in_quotes;
                }
                _ if in_quotes => word.text.push(c),
                c if c.is_whitespace() || (c == '|' && !word.regex) => break,
                '>' if is_inner && !word.regex && !is_after_field => break,
                REGEX_PREFIX if word.text.is_empty() && !word.quoted && !word.regex => word.regex = true,
                c => word.text.push(c),
            }
            self.at += c.len_utf8();
        }
        word.range.end = self.at;
        word
    }
}

/// Alternatives as one term, or nothing when there are none.
fn joined(mut any: Vec<Expr<Test>>) -> Option<Expr<Test>> {
    if any.len() > 1 { Some(Expr::Any(any)) } else { any.pop() }
}

impl Word {
    fn error(&self, message: impl Into<String>) -> QueryError {
        QueryError { range: self.range.clone(), message: message.into() }
    }
}

fn parse_word(word: &Word, now: &Zoned, dialect: Dialect) -> Result<Expr<Test>, QueryError> {
    if word.regex {
        return parse_regex(word, &word.text).map(Expr::Is);
    }
    if word.quoted {
        return Ok(Expr::Is(name_or_path(&word.text, dialect)));
    }
    if let Some((field, comparison, value)) = split_comparison(&word.text) {
        if field == "a" && dialect == Dialect::Live {
            return Err(word.error("The live search does not know the size on disk. Try size:>1m"));
        }
        return parse_comparison(word, &field, comparison, value, now).map(Expr::Is);
    }
    parse_modified(word, &word.text, Modifiers::new(dialect), now)
}

/// What the words in front of a term, such as `case:` or `file:`, ask for.
#[derive(Clone, Copy)]
struct Modifiers {
    dialect: Dialect,
    how: How,
    /// Whether to look at the whole path.
    path: Option<bool>,
    folder: Option<bool>,
}

fn parse_modified(word: &Word, text: &str, mut with: Modifiers, now: &Zoned) -> Result<Expr<Test>, QueryError> {
    let only = |folder: Option<bool>, expr: Option<Expr<Test>>| {
        let mut parts: Vec<_> = folder.map(|folder| Expr::Is(Test::Folder(folder))).into_iter().chain(expr).collect();
        if parts.len() == 1 { parts.remove(0) } else { Expr::All(parts) }
    };
    let Some((key, value)) = split_key(text) else {
        let test = |text| if text == "*." { Test::NoExtension } else { with.text(text) };
        return Ok(only(with.folder, (!text.is_empty()).then(|| Expr::Is(test(text)))));
    };
    let key = key.to_ascii_lowercase();
    match key.as_str() {
        "file" | "files" => with.folder = Some(false),
        "folder" | "folders" => with.folder = Some(true),
        "case" => with.how.case = true,
        "diacritics" => with.how.accents = true,
        "ww" | "wholeword" | "wholewords" | "whole" => with.how.word = true,
        "startwith" | "startswith" => with.how.at_start = true,
        "endwith" | "endswith" => with.how.at_end = true,
        "wfn" | "wholefilename" | "exact" => (with.how.at_start, with.how.at_end) = (true, true),
        "path" => with.path = Some(true),
        "nopath" | "name" => with.path = Some(false),
        _ => {
            let test = parse_key(word, &key, value, now, with.dialect)?;
            return Ok(only(with.folder, Some(Expr::Is(test))));
        }
    }
    if value.is_empty() && !matches!(key.as_str(), "file" | "files" | "folder" | "folders") {
        return Err(no_value(word, &key));
    }
    parse_modified(word, value, with, now)
}

impl Modifiers {
    fn new(dialect: Dialect) -> Modifiers {
        Modifiers { dialect, how: How::default(), path: None, folder: None }
    }

    fn text(&self, text: &str) -> Test {
        let text = &with_separators(text);
        let is_path = self.path.unwrap_or(text.contains(MAIN_SEPARATOR));
        // `*` stays within one folder of the live index.
        let folder = text.strip_suffix('*').filter(|folder| folder.ends_with(MAIN_SEPARATOR) && self.dialect == Dialect::Live && self.how == How::default());
        if let Some(folder) = folder.map(|folder| folder.trim_start_matches('*')).filter(|folder| is_path && !folder.contains(['*', '?'])) {
            return Test::DirectlyIn(Needle::new(&fold(folder), false, false));
        }
        let pattern = if self.how != How::default() {
            Pattern::Exact(if is_path { Exact::path(text, self.how, self.dialect) } else { Exact::name(text, self.how) })
        } else if is_path {
            Pattern::path(text, self.dialect)
        } else {
            Pattern::name(text)
        };
        if is_path { Test::Path(pattern) } else { Test::Name(pattern) }
    }
}

fn no_value(word: &Word, key: &str) -> QueryError {
    word.error(format!("Write a value straight after \"{key}:\""))
}

/// `key:value`, but not `C:\` or a time.
fn split_key(text: &str) -> Option<(&str, &str)> {
    text.split_once(':').filter(|(key, _)| key.len() > 1 && key.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-'))
}

fn name_or_path(text: &str, dialect: Dialect) -> Test {
    if text == "*." { Test::NoExtension } else { Modifiers::new(dialect).text(text) }
}

fn with_separators(text: &str) -> String {
    if MAIN_SEPARATOR == '\\' { text.replace('/', "\\") } else { text.to_owned() }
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

fn parse_key(word: &Word, key: &str, value: &str, now: &Zoned, dialect: Dialect) -> Result<Test, QueryError> {
    let needs_live = matches!(key, "parent" | "infolder" | "child" | "childcount" | "childfilecount" | "childfoldercount" | "dupe" | "namedupe" | "sizedupe");
    if needs_live && dialect != Dialect::Live {
        return Err(word.error(format!("Only the live search knows \"{key}:\", not a scan")));
    }
    // Everything's lists of file types, and what needs no value.
    match (key, value) {
        ("video", "") => return Ok(Test::Kind(vec![Kind::Video])),
        ("audio", "") => return Ok(Test::Kind(vec![Kind::Audio])),
        ("pic", "") => return Ok(Test::Kind(vec![Kind::Image])),
        ("doc", "") => return Ok(Test::Kind(vec![Kind::Document])),
        ("zip", "") => return Ok(Test::Kind(vec![Kind::Archive])),
        ("exe", "") => return Ok(Test::Extension(["exe", "msi", "bat", "cmd", "com", "scr", "msp", "ps1"].map(String::from).to_vec())),
        ("empty", "") => return Ok(Test::Empty { folder: true }),
        ("root", "") => return Ok(Test::Depth(0..=0)),
        ("dupe" | "namedupe", "") => return Ok(Test::SameName),
        ("sizedupe", "") => return Ok(Test::SameSize),
        (_, "") => return Err(no_value(word, key)),
        _ => {}
    }
    let list = || value.split([',', ';']).filter(|v| !v.is_empty());
    let number = |text: &str| text.parse::<u64>().ok().map(|n| (n, n));
    let numbers = || parse_range(value, number).ok_or_else(|| word.error(format!("\"{value}\" is not a whole number")));
    match key {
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
        // As in Everything, `size:2kb` stands for everything from 2 KB to just below 3 KB.
        "size" => whole_units(value)
            .map(|(first, last)| first..=last)
            .or_else(|| parse_range(value, |text| named_size(text).or_else(|| parse_size(text).map(|size| (size, size)))))
            .map(Test::Size)
            .ok_or_else(|| word.error(format!("\"{value}\" is not a size. Try size:>500m, size:1m..10m or size:huge"))),
        "dm" | "datemodified" => parse_range(value, |text| parse_period(text, now))
            .map(Test::Modified)
            .ok_or_else(|| word.error(format!("\"{value}\" is not a date. Try dm:today, dm:lastweek, dm:2026-12, dm:last3days or dm:>2026-01-31"))),
        "len" | "namelen" => numbers().map(Test::NameLength),
        "pathlen" => numbers().map(Test::PathLength),
        "parents" | "depth" => numbers().map(Test::Depth),
        "attrib" | "attributes" => value
            .chars()
            .try_fold(Flags(0), |all, letter| Some(Flags(all.0 | attribute(letter)?.0)))
            .map(Test::Attributes)
            .ok_or_else(|| word.error("Use the letters D, L, R, H, S, A, C, E, P or O after attrib:")),
        "content" | "case-content" => {
            Content::new(value, key != "content").map(Test::Content).ok_or_else(|| word.error("This text is too long to look for in files"))
        }
        "parent" | "infolder" => Ok(Test::Parent(with_separators(value).trim_end_matches(MAIN_SEPARATOR).to_owned())),
        "child" => Ok(Test::Child(Pattern::name(value))),
        "childcount" => numbers().map(|n| Test::ChildCount(Children::All, n)),
        "childfilecount" => numbers().map(|n| Test::ChildCount(Children::Files, n)),
        "childfoldercount" => numbers().map(|n| Test::ChildCount(Children::Folders, n)),
        "dc" | "datecreated" | "da" | "dateaccessed" => Err(word.error("Only the date modified is known. Use dm:")),
        _ => Err(word.error(format!("There is no filter called \"{key}:\". Put the word in quotes to search for it as a name"))),
    }
}

/// `a..b`, `a..`, `>a`, `<=a` or just `a`. `parse` gives the first and last value that a text stands for.
fn parse_range(text: &str, parse: impl Fn(&str) -> Option<(u64, u64)>) -> Option<Bounds> {
    if let Some((first, last)) = text.split_once("..") {
        let first = if first.is_empty() { 0 } else { parse(first)?.0 };
        let last = if last.is_empty() { u64::MAX } else { parse(last)?.1 };
        return Some(first..=last);
    }
    let (comparison, len) = comparison_at(text).unwrap_or((Comparison::Equal, 0));
    let (first, last) = parse(&text[len..])?;
    Some(comparison.bounds(first, last))
}

fn whole_units(text: &str) -> Option<(u64, u64)> {
    let count: u64 = text[..text.find(|c: char| !c.is_ascii_digit())?].parse().ok().filter(|&n| n > 0)?;
    let size = parse_size(text)?;
    Some((size, size.checked_add(size / count - 1)?))
}

/// Everything's names for sizes.
fn named_size(text: &str) -> Option<(u64, u64)> {
    const KB: u64 = 1 << 10;
    const MB: u64 = 1 << 20;
    Some(match text.to_ascii_lowercase().as_str() {
        "empty" => (0, 0),
        "tiny" => (1, 10 * KB),
        "small" => (10 * KB + 1, 100 * KB),
        "medium" => (100 * KB + 1, MB),
        "large" => (MB + 1, 16 * MB),
        "huge" => (16 * MB + 1, 128 * MB),
        "gigantic" => (128 * MB + 1, u64::MAX),
        _ => return None,
    })
}

/// The letters that `attrib` and Explorer use.
fn attribute(letter: char) -> Option<Flags> {
    Some(match letter.to_ascii_uppercase() {
        'D' => Flags::DIR,
        'L' => Flags::LINK,
        'R' => Flags::READ_ONLY,
        'H' => Flags::HIDDEN,
        'S' => Flags::SYSTEM,
        'A' => Flags::ARCHIVE,
        'C' => Flags::COMPRESSED,
        'E' => Flags::ENCRYPTED,
        'P' => Flags::SPARSE,
        'O' => Flags::OFFLINE,
        _ => return None,
    })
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
    let (comparison, len) = comparison_at(rest)?;
    Some((field, comparison, &rest[len..]))
}

fn comparison_at(text: &str) -> Option<(Comparison, usize)> {
    Some(match text.as_bytes() {
        [b'>', b'=', ..] => (Comparison::AtLeast, 2),
        [b'<', b'=', ..] => (Comparison::AtMost, 2),
        [b'>', ..] => (Comparison::Above, 1),
        [b'<', ..] => (Comparison::Below, 1),
        [b'=', ..] => (Comparison::Equal, 1),
        _ => return None,
    })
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
