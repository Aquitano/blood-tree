//! Text to find inside files.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use regex::bytes::{Regex, RegexBuilder};

/// Text as UTF-8 or UTF-16. Without `case`, the letters A to Z match in both cases.
#[derive(Clone, Debug)]
pub struct Content {
    regex: Regex,
    /// Bytes of the longer of the two forms.
    longest: usize,
}

impl Content {
    /// `None` when the text is too long to look for.
    pub fn new(text: &str, case: bool) -> Option<Content> {
        let exact = |bytes: &[u8]| bytes.iter().map(|byte| format!(r"\x{byte:02X}")).collect::<String>();
        let form = |encode: &dyn Fn(char) -> Vec<u8>| -> String {
            let one = |c: char| match c {
                c if !case && c.is_ascii_alphabetic() => format!("(?:{}|{})", exact(&encode(c.to_ascii_lowercase())), exact(&encode(c.to_ascii_uppercase()))),
                c => exact(&encode(c)),
            };
            text.chars().map(one).collect()
        };
        let narrow = form(&|c| c.to_string().into_bytes());
        let wide = form(&|c| c.encode_utf16(&mut [0; 2]).iter().flat_map(|unit| unit.to_le_bytes()).collect());
        let regex = RegexBuilder::new(&format!("{narrow}|{wide}")).unicode(false).build().ok()?;
        Some(Content { regex, longest: text.len().max(text.encode_utf16().count() * 2) })
    }

    /// Whether a file holds the text. One that cannot be read holds nothing.
    pub fn is_in_file(&self, path: &Path) -> bool {
        const PIECE: usize = 1 << 20;
        let Ok(mut file) = File::open(path) else { return false };
        let mut piece = vec![0; PIECE + self.longest];
        let mut kept = 0;
        loop {
            let Ok(read) = file.read(&mut piece[kept..]) else { return false };
            if read == 0 {
                return false;
            }
            let end = kept + read;
            if self.regex.is_match(&piece[..end]) {
                return true;
            }
            // The text may begin in this piece and end in the next one.
            kept = end.min(self.longest);
            piece.copy_within(end - kept..end, 0);
        }
    }
}
