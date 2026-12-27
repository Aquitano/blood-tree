//! Safe wrapper around the change journal in `core/journal.blood`.

use crate::scan::Flags;

use super::Volume;

/// Mirrors `Position` in `core/journal.blood`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Position {
    journal: u64,
    next: u64,
}

/// Mirrors `Change` in `core/journal.blood`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Change {
    pub file: u64,
    pub parent: u64,
    pub reason: u32,
    attributes: u32,
}

impl Change {
    const CREATED: u32 = 0x100;
    const DELETED: u32 = 0x200;

    const FOLDER: u32 = 0x10;

    pub fn is_dir(&self) -> bool {
        self.attributes & Change::FOLDER != 0
    }

    pub fn is_created(&self) -> bool {
        self.reason & Change::CREATED != 0
    }

    pub fn is_deleted(&self) -> bool {
        self.reason & Change::DELETED != 0
    }
}

/// Mirrors `Look` in `core/journal.blood`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawLook {
    size: u64,
    modified: u32,
    flags: Flags,
    links: u16,
    name_bytes: u32,
}

/// Mirrors `LinkAt` in `core/journal.blood`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LinkAt {
    parent: u32,
    name_len: u32,
}

unsafe extern "C" {
    fn bt_journal_open(root: *const u8, len: usize) -> u64;
    fn bt_journal_close(handle: u64);
    fn bt_journal_end(handle: u64, out: *mut Position) -> i32;
    fn bt_journal_read(handle: u64, at: *mut Position, out: *mut Change, out_len: usize) -> i32;
    fn bt_journal_look(handle: u64, file: u64, out: *mut RawLook, links: *mut LinkAt, links_len: usize, names: *mut u8, names_len: usize) -> i32;
}

/// NTFS allows this many names for one file.
const MOST_LINKS: usize = 1024;

/// What a file is right now.
#[derive(Clone, Debug)]
pub struct Look {
    pub size: u64,
    pub modified: u32,
    pub flags: Flags,
    /// The number of a folder and the name in it.
    pub links: Vec<(u32, String)>,
}

pub enum Seen {
    There(Look),
    Gone,
    /// Windows does not let this user ask, or the file is just being deleted.
    Hidden,
}

/// Why a journal cannot be followed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lost {
    /// The drive does not answer.
    Away,
    /// Changes were missed, so the drive has to be scanned again.
    Behind,
}

pub struct Journal(u64);

impl Drop for Journal {
    fn drop(&mut self) {
        // SAFETY: the handle came from `bt_journal_open` and is closed once.
        unsafe { bt_journal_close(self.0) }
    }
}

impl Journal {
    /// `volume` is a drive such as `C:`. `None` when it cannot be opened.
    pub fn open(volume: &str) -> Option<Journal> {
        let root = format!("{volume}\\");
        // SAFETY: the pointer and length describe `root`, which outlives the call.
        let handle = unsafe { bt_journal_open(root.as_ptr(), root.len()) };
        (handle != 0).then_some(Journal(handle))
    }

    /// Where the journal ends now, or `None` when the drive keeps none.
    pub fn end(&self) -> Option<(u64, u64)> {
        let mut at = Position::default();
        // SAFETY: `at` is a valid, exclusive `#[repr(C)]` out-parameter.
        (unsafe { bt_journal_end(self.0, &mut at) } == 1).then_some((at.journal, at.next))
    }

    /// The next changes, or none when `volume` is up to date. Moves its position.
    pub fn read(&self, volume: &mut Volume) -> Result<Vec<Change>, Lost> {
        let mut changes = vec![Change::default(); 1024];
        let mut at = Position { journal: volume.journal, next: volume.next };
        // SAFETY: both out-parameters are valid and exclusive, and the length belongs to `changes`.
        let count = unsafe { bt_journal_read(self.0, &mut at, changes.as_mut_ptr(), changes.len()) };
        match count {
            -2 => Err(Lost::Behind),
            count if count < 0 => Err(Lost::Away),
            count => {
                volume.next = at.next;
                changes.truncate(count as usize);
                Ok(changes)
            }
        }
    }

    pub fn look(&self, file: u64) -> Seen {
        // Hardly any file needs the second try, which has room for the longest names NTFS allows.
        self.look_with(file, 1 << 15).or_else(|| self.look_with(file, 1 << 20)).unwrap_or(Seen::Hidden)
    }

    /// `None` when the names of the file take more than `room` bytes.
    fn look_with(&self, file: u64, room: usize) -> Option<Seen> {
        let mut raw = RawLook::default();
        let mut links = [LinkAt::default(); MOST_LINKS];
        let mut names = vec![0u8; room];
        // SAFETY: the out-parameters are valid and exclusive, and the lengths belong to the pointers.
        let answer =
            unsafe { bt_journal_look(self.0, file, &mut raw, links.as_mut_ptr(), links.len(), names.as_mut_ptr(), names.len()) };
        match answer {
            1 => {}
            2 => return None,
            0 => return Some(Seen::Gone),
            _ => return Some(Seen::Hidden),
        }
        let mut rest = &names[..raw.name_bytes as usize];
        let name = |link: &LinkAt| (link.parent, String::from_utf8_lossy(rest.split_off(..link.name_len as usize).unwrap_or_default()).into_owned());
        Some(Seen::There(Look { size: raw.size, modified: raw.modified, flags: raw.flags, links: links[..raw.links as usize].iter().map(name).collect() }))
    }
}
