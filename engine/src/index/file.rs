//! Keeps the index in a file between two starts.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;

use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::names::Names;
use super::slots::Slots;
use super::{Columns, Excluded, Index, Reading, Volume, next_numbering};
use crate::scan::Flags;

/// The first bytes of every index file. The number goes up when the rest changes.
const MAGIC: &[u8; 24] = b"blood-tree live index 2\n";
/// Bytes that are packed as one, so that all cores can work on one column.
const PIECE: usize = 1 << 20;
/// The fastest level. Reading speed hardly depends on it.
const LEVEL: i32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Io(io::Error),
    #[error("the saved index is damaged or from another version")]
    Damaged,
}

impl From<io::Error> for FileError {
    fn from(error: io::Error) -> FileError {
        // A file that ends too early was not written to its end.
        if error.kind() == io::ErrorKind::UnexpectedEof { FileError::Damaged } else { FileError::Io(error) }
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    volumes: Vec<Volume>,
    #[serde(default)]
    read: Reading,
    #[serde(default)]
    inodes: usize,
    items: usize,
    names: u32,
    text: usize,
    blocks: usize,
    /// Sizes that do not fit into 32 bits.
    large: Vec<(u32, u64)>,
    /// Words, groups and items of every volume's numbers.
    slots: Vec<(usize, usize, usize)>,
    second_names: Vec<(u32, Vec<u32>)>,
    excluded: Excluded,
}

impl Index {
    /// Writes a settled index. `excluded` comes back from [`Index::load`].
    pub fn save(&self, excluded: &Excluded, mut out: impl Write) -> io::Result<()> {
        assert!(!self.is_changed(), "only a settled index can be saved");
        let header = Header {
            volumes: self.volumes.clone(),
            read: self.read,
            inodes: self.inodes.len(),
            items: self.items.flags.len(),
            names: self.names.count,
            text: self.names.text.len(),
            blocks: self.names.blocks.len(),
            large: self.items.large.iter().map(|(&at, &size)| (at, size)).collect(),
            slots: self.slots.iter().map(|s| (s.used.len(), s.before.len(), s.items.len())).collect(),
            second_names: self.second_names.iter().map(|(&slot, items)| (slot, items.clone())).collect(),
            excluded: excluded.clone(),
        };
        let header = serde_json::to_vec(&header)?;
        out.write_all(MAGIC)?;
        out.write_all(&(header.len() as u64).to_le_bytes())?;
        write_column(&mut out, &header)?;
        write_column(&mut out, &self.names.text)?;
        write_column(&mut out, &self.names.blocks)?;
        write_column(&mut out, &self.first)?;
        write_column(&mut out, &self.items.parents)?;
        write_column(&mut out, &self.items.sizes)?;
        write_column(&mut out, &self.items.modified)?;
        write_column(&mut out, &self.items.flags.par_iter().map(|flags| flags.0).collect::<Vec<u16>>())?;
        for slots in &self.slots {
            write_column(&mut out, &slots.used)?;
            write_column(&mut out, &slots.before)?;
            write_column(&mut out, &slots.items)?;
        }
        write_column(&mut out, &self.inodes.iter().map(|(slot, _)| *slot).collect::<Vec<u32>>())?;
        write_column(&mut out, &self.inodes.iter().map(|(_, inode)| *inode).collect::<Vec<u64>>())?;
        out.flush()
    }

    /// Writes a settled index to `file`, which is replaced as a whole.
    pub fn save_as(&self, excluded: &Excluded, file: &Path) -> io::Result<()> {
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        let new = file.with_extension("new");
        let mut options = File::options();
        options.create(true).truncate(true).write(true);
        // Others need not learn the names of someone's files.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        self.save(excluded, BufWriter::with_capacity(1 << 20, options.open(&new)?))?;
        fs::rename(new, file)
    }

    /// Reads what [`Index::save`] wrote, and what was left out of it.
    pub fn load(mut input: impl Read) -> Result<(Index, Excluded), FileError> {
        let mut start = [0; MAGIC.len() + 8];
        input.read_exact(&mut start)?;
        let (magic, length) = start.split_at(MAGIC.len());
        let length = u64::from_le_bytes(length.try_into().expect("8 bytes are left"));
        if magic != MAGIC || length > 1 << 30 {
            return Err(FileError::Damaged);
        }
        let input = &mut input;
        let header: Vec<u8> = read_column(input, length as usize)?;
        let header: Header = serde_json::from_slice(&header).map_err(|_| FileError::Damaged)?;
        let mut index = Index { volumes: header.volumes, read: header.read, numbering: next_numbering(), ..Index::default() };
        index.names = Names::from_parts(read_column(input, header.text)?, read_column(input, header.blocks)?, header.names).ok_or(FileError::Damaged)?;
        index.first = read_column(input, header.names as usize + 1)?;
        index.items = Columns {
            parents: read_column(input, header.items)?,
            sizes: read_column(input, header.items)?,
            large: header.large.into_iter().collect(),
            modified: read_column(input, header.items)?,
            flags: read_column::<u16>(input, header.items)?.into_par_iter().map(Flags).collect(),
        };
        for (words, groups, items) in header.slots {
            let slots = Slots { used: read_column(input, words)?, before: read_column(input, groups)?, items: read_column(input, items)?, added: HashMap::new() };
            index.slots.push(slots);
        }
        index.inodes = read_column::<u32>(input, header.inodes)?.into_iter().zip(read_column::<u64>(input, header.inodes)?).collect();
        index.second_names = header.second_names.into_iter().collect();
        Ok((index, header.excluded))
    }
}

/// Writes the packed length of every piece and then the pieces. Each carries a checksum, so a damaged file never loads.
fn write_column<T: Pod + Sync>(out: &mut impl Write, values: &[T]) -> io::Result<()> {
    let bytes: &[u8] = bytemuck::cast_slice(values);
    let pack = |piece| {
        let mut packer = zstd::bulk::Compressor::new(LEVEL)?;
        packer.include_checksum(true)?;
        packer.compress(piece)
    };
    let pieces: Vec<Vec<u8>> = bytes.par_chunks(PIECE).map(pack).collect::<io::Result<_>>()?;
    let lengths: Vec<u32> = pieces.iter().map(|piece| piece.len() as u32).collect();
    out.write_all(bytemuck::cast_slice(&lengths))?;
    pieces.iter().try_for_each(|piece| out.write_all(piece))
}

fn read_column<T: Pod + Zeroable + Send>(input: &mut impl Read, count: usize) -> Result<Vec<T>, FileError> {
    // Every count is below 2^32, so a file cannot ask for more than a drive can fill.
    let size = count.checked_mul(size_of::<T>()).filter(|_| u32::try_from(count).is_ok()).ok_or(FileError::Damaged)?;
    let mut lengths = vec![0u32; size.div_ceil(PIECE)];
    input.read_exact(bytemuck::cast_slice_mut(&mut lengths))?;
    if lengths.iter().any(|&length| length as usize > zstd::zstd_safe::compress_bound(PIECE)) {
        return Err(FileError::Damaged);
    }
    let mut packed = vec![0u8; lengths.iter().map(|&length| length as usize).sum()];
    input.read_exact(&mut packed)?;
    let mut rest = packed.as_slice();
    let pieces: Vec<&[u8]> = lengths.iter().map(|&length| rest.split_off(..length as usize).expect("the lengths add up")).collect();

    let mut values: Vec<T> = bytemuck::allocation::zeroed_vec(count);
    let unpacked = bytemuck::cast_slice_mut::<T, u8>(&mut values).par_chunks_mut(PIECE).zip(pieces);
    let is_whole = |(into, piece): (&mut [u8], &[u8])| zstd::bulk::decompress_to_buffer(piece, into).is_ok_and(|written| written == into.len());
    if unpacked.all(is_whole) { Ok(values) } else { Err(FileError::Damaged) }
}

#[cfg(test)]
mod tests {
    use super::super::Source;
    use super::*;
    use crate::import::sample_tree;

    #[test]
    fn a_saved_index_comes_back_and_a_damaged_one_is_refused() {
        let rows = "\"C:\\a\\Über.txt\",5000000000,0,2026/01/01 00:00:00,32,0,0\n\"C:\\a\\b\\x9\",5,0,,34,0,0\n\"C:\\c\",1,0,,32,0,0";
        let volume = Volume { name: "C:".to_owned(), journal: 7, next: 8 };
        let index = Index::new(vec![Source { volume, tree: sample_tree(rows) }], |_, _| false);
        let mut file = Vec::new();
        let left_out = Excluded { hidden: true, ..Excluded::default() };
        index.save(&left_out, &mut file).unwrap();
        let (loaded, excluded) = Index::load(file.as_slice()).unwrap();
        let listed = |index: &Index| index.all_ids().map(|id| (index.path(id), index.info(id))).collect::<Vec<_>>();
        assert_eq!((listed(&loaded), &loaded.volumes, excluded), (listed(&index), &index.volumes, left_out));

        assert!(Index::load(&file[..file.len() - 1]).is_err());
        for at in 0..file.len() {
            let mut damaged = file.clone();
            damaged[at] ^= 0x55;
            assert!(Index::load(damaged.as_slice()).is_err(), "byte {at}");
        }
    }
}
