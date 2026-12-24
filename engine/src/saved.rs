//! Scans kept in files: snapshots of our own and CSV files from WizTree.

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;

use jiff::Timestamp;

use crate::import::{self, ImportError};
use crate::scan::{ROOT, Tree};
use crate::snapshot::{self, Snapshot, SnapshotError};

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("could not open the file: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
    #[error(transparent)]
    Csv(#[from] ImportError),
}

/// Reads a snapshot or a CSV, whichever the file holds. A CSV counts as saved when it was written.
pub fn open(path: &Path) -> Result<Snapshot, OpenError> {
    let mut start = Vec::new();
    File::open(path)?.take(snapshot::MAGIC.len() as u64).read_to_end(&mut start)?;
    let file = File::open(path)?;
    if start == snapshot::MAGIC {
        return Ok(snapshot::load(file)?);
    }
    let saved = file.metadata()?.modified()?.try_into().unwrap_or(Timestamp::UNIX_EPOCH);
    Ok(Snapshot { tree: import::read_csv(file)?, saved })
}

/// Writes through a buffer and replaces a file that is already there.
pub fn write(path: &Path, content: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(1 << 20, File::create(path)?);
    content(&mut out)?;
    out.flush()
}

/// `Users-2026-12-24`, a file name without its extension.
pub fn file_stem(tree: &Tree) -> String {
    let root = Path::new(tree.name(ROOT));
    let drive = || tree.name(ROOT).chars().filter(char::is_ascii_alphanumeric).collect::<String>();
    let name = root.file_name().map_or_else(drive, |n| n.to_string_lossy().into_owned());
    format!("{name}-{}", jiff::Zoned::now().date())
}
