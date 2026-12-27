//! Text to find in names and paths: plain, with rules of its own, with wildcards, or as a regular expression.

use std::path::MAIN_SEPARATOR;

use regex::{Regex, RegexBuilder};

use super::Dialect;
use crate::names::{Needle, fold, without_accents};

#[derive(Clone, Debug)]
pub enum Pattern {
    Text(Needle),
    /// Text that has to match in case or accents, or as a whole word.
    Exact(Exact),
    /// Like [`Pattern::Text`], this sees text without accents.
    Wildcards(Wildcards),
    /// Written by the user, so it sees text exactly as it is.
    Regex(Regex),
}

#[derive(Clone, Debug)]
pub struct Wildcards {
    pub regex: Regex,
    /// Text that has to be in the name of every match.
    pub needle: Option<Needle>,
}

/// Text with rules of its own, so that it cannot use the fast search.
#[derive(Clone, Debug)]
pub struct Exact {
    text: String,
    how: How,
    /// Finds the text when it has wildcards.
    wildcards: Option<Regex>,
}

/// How text is compared, as Everything's `case:`, `diacritics:`, `ww:`, `startwith:` and `endwith:` say.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct How {
    pub case: bool,
    pub accents: bool,
    pub word: bool,
    pub at_start: bool,
    pub at_end: bool,
}

impl How {
    /// Drops the differences that do not count.
    fn fold(self, text: &str) -> String {
        match (self.case, self.accents) {
            (true, true) => text.to_owned(),
            (true, false) => without_accents(text).collect(),
            // Letter by letter like `fold`, because a whole word would give a final `Σ` another form.
            (false, true) => text.chars().flat_map(char::to_lowercase).collect(),
            (false, false) => fold(text),
        }
    }
}

impl Exact {
    pub fn name(text: &str, how: How) -> Exact {
        let wildcards = has_wildcards(text).then(|| wildcards(&how.fold(text), "^", "$"));
        Exact { text: text.to_owned(), how, wildcards }
    }

    pub fn path(text: &str, how: How, dialect: Dialect) -> Exact {
        let start = if how.at_start { "^" } else { "" };
        let wildcards = has_wildcards(text).then(|| path_wildcards(&how.fold(text), start, dialect));
        Exact { text: text.to_owned(), how, wildcards }
    }

    /// Text that has to be in every match.
    pub fn needle(&self) -> Needle {
        Needle::new(longest_part(&fold(&self.text)), false, false)
    }

    fn is_in(&self, text: &str) -> bool {
        let text = self.how.fold(text);
        if let Some(wildcards) = &self.wildcards {
            return wildcards.is_match(&text);
        }
        let wanted = self.how.fold(&self.text);
        let is_inside_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        // Places can overlap, as `aba` does in `ababa`.
        let mut places = (0..=text.len()).filter(|&at| text.as_bytes()[at..].starts_with(wanted.as_bytes()) && text.is_char_boundary(at));
        places.any(|at| {
            let (before, after) = (&text[..at], &text[at + wanted.len()..]);
            let is_word = !self.how.word || !(is_inside_word(before.chars().next_back()) || is_inside_word(after.chars().next()));
            is_word && (!self.how.at_start || before.is_empty()) && (!self.how.at_end || after.is_empty())
        })
    }
}

impl Pattern {
    /// `folded` is in the form that [`Needle`] wants.
    pub fn matches(&self, text: &str, folded: &str) -> bool {
        match self {
            Pattern::Text(needle) => needle.is_in(folded),
            Pattern::Exact(exact) => exact.is_in(text),
            Pattern::Wildcards(wildcards) => wildcards.regex.is_match(folded.trim_matches('\0')),
            Pattern::Regex(regex) => regex.is_match(text),
        }
    }

    pub fn name(text: &str) -> Pattern {
        let folded = fold(text);
        let inner = folded.trim_matches('*');
        if has_wildcards(inner) {
            let needle = Some(Needle::new(longest_part(&folded), false, false));
            return Pattern::Wildcards(Wildcards { regex: wildcards(&folded, "^", "$"), needle });
        }
        let (open_start, open_end) = (folded.starts_with('*'), folded.ends_with('*'));
        Pattern::Text(Needle::new(inner, !open_start && open_end, open_start && !open_end))
    }

    /// Paths match anywhere, but a wildcard pattern without a final `*` has to reach the end. As in
    /// Everything, `*` stays within one folder of the live index and `**` does not.
    pub fn path(text: &str, dialect: Dialect) -> Pattern {
        let folded = fold(text);
        let inner = folded.trim_matches('*');
        let has_open_end = folded.ends_with(if dialect == Dialect::Live { "**" } else { "*" });
        if !has_wildcards(inner) && (inner == folded || inner.is_empty() || has_open_end) {
            return Pattern::Text(Needle::new(inner, false, false));
        }
        // The end of the path is the end of the name, unless the text there has a folder in it.
        let end = inner.rsplit(['*', '?', MAIN_SEPARATOR]).next().filter(|_| !has_open_end && !inner.ends_with(MAIN_SEPARATOR));
        let needle = end.map(|text| Needle::new(text, false, !folded.ends_with('*')));
        Pattern::Wildcards(Wildcards { regex: path_wildcards(&folded, "", dialect), needle })
    }
}

fn has_wildcards(text: &str) -> bool {
    text.contains(['*', '?'])
}

/// The longest text between wildcards.
fn longest_part(text: &str) -> &str {
    text.split(['*', '?']).max_by_key(|part| part.len()).unwrap_or_default()
}

fn path_wildcards(pattern: &str, start: &str, dialect: Dialect) -> Regex {
    // A search does not need to know what comes before or after.
    let pattern = if start.is_empty() { pattern.trim_start_matches('*') } else { pattern };
    match dialect {
        Dialect::Scan if pattern.ends_with('*') => wildcards(pattern.trim_end_matches('*'), start, ""),
        Dialect::Scan => wildcards(pattern, start, r"[/\\]?$"),
        Dialect::Live => {
            let body = wildcard_body(pattern).replace(".*.*", "\0").replace(".*", r"[^\\]*").replace('\0', ".*");
            folded_regex(&format!("{start}{body}$"))
        }
    }
}

fn wildcards(pattern: &str, start: &str, end: &str) -> Regex {
    folded_regex(&format!("{start}{}{end}", wildcard_body(pattern)))
}

/// For text that is folded like the pattern. Ignoring case here too would make `s` match `ſ`, which folding keeps.
fn folded_regex(pattern: &str) -> Regex {
    RegexBuilder::new(pattern).dot_matches_new_line(true).build().expect("escaped text is a valid expression")
}

fn wildcard_body(pattern: &str) -> String {
    let part = |c: char| match c {
        '*' => ".*".to_owned(),
        '?' => ".".to_owned(),
        c => regex::escape(c.encode_utf8(&mut [0; 4])),
    };
    pattern.chars().map(part).collect()
}

pub fn build_regex(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern).case_insensitive(true).dot_matches_new_line(true).build()
}
