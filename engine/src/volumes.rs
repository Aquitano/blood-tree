//! The disks a scan can start from.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub root: PathBuf,
    pub label: String,
    pub file_system: String,
    /// Zero when the volume did not answer in time.
    pub total: u64,
    pub free: u64,
    pub kind: VolumeKind,
    /// An administrator could scan this volume much faster, by reading its file table.
    pub is_faster_as_admin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Other,
}

/// Every mounted volume except pseudo file systems and drives without a medium.
pub fn volumes() -> Vec<Volume> {
    platform::volumes()
}

/// The same, but with every part of a disk that is mounted on its own, such as `/home` on btrfs.
pub(crate) fn mounted_parts() -> Vec<Volume> {
    #[cfg(target_os = "linux")]
    return platform::mounted_parts();
    #[cfg(not(target_os = "linux"))]
    volumes()
}

/// Whether the disk behind `path` has to move a head between two places. Only Windows is asked.
pub(crate) fn has_seek_penalty(path: &Path) -> bool {
    #[cfg(windows)]
    return platform::has_seek_penalty(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Measures all volumes at once, so dead network drives together delay the list by at most `PATIENCE`.
#[cfg(any(windows, target_os = "linux"))]
fn measure_all<C: Clone + Send + 'static>(
    candidates: Vec<C>,
    measure: fn(&C) -> Option<Volume>,
    unresponsive: fn(&C) -> Volume,
) -> Vec<Volume> {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const PATIENCE: Duration = Duration::from_millis(1500);

    let deadline = Instant::now() + PATIENCE;
    let waiting: Vec<_> = candidates
        .into_iter()
        .map(|candidate| {
            let (sender, receiver) = mpsc::channel();
            let probe = candidate.clone();
            // The system call cannot be cancelled, so a thread stuck on a dead drive is left behind.
            std::thread::spawn(move || sender.send(measure(&probe)));
            (candidate, receiver)
        })
        .collect();
    waiting
        .into_iter()
        .filter_map(|(candidate, receiver)| {
            let left = deadline.saturating_duration_since(Instant::now());
            receiver.recv_timeout(left).unwrap_or_else(|_| Some(unresponsive(&candidate)))
        })
        .collect()
}

#[cfg(windows)]
mod platform {
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::ptr::{from_mut, from_ref, null_mut};

    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE};

    use super::{Volume, VolumeKind, measure_all};

    pub fn volumes() -> Vec<Volume> {
        // SAFETY: the call takes no arguments and returns a bit per drive letter.
        let mounted = unsafe { GetLogicalDrives() };
        let letters = (b'A'..=b'Z').filter(|letter| mounted & (1 << (letter - b'A')) != 0).collect();
        measure_all(letters, measure, |&letter| Volume {
            root: root(letter),
            label: String::new(),
            file_system: String::new(),
            total: 0,
            free: 0,
            kind: VolumeKind::Network,
            is_faster_as_admin: false,
        })
    }

    pub fn has_seek_penalty(path: &Path) -> bool {
        let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else { return false };
        // Asking for no access works without administrator rights.
        let Ok(drive) = File::options().access_mode(0).open(volume(letter)) else { return false };
        let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceSeekPenaltyProperty, ..Default::default() };
        let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut written = 0;
        // SAFETY: both structs outlive the call and are passed with their own sizes.
        let answered = unsafe {
            DeviceIoControl(
                drive.as_raw_handle(),
                IOCTL_STORAGE_QUERY_PROPERTY,
                from_ref(&query).cast(),
                size_of_val(&query) as u32,
                from_mut(&mut answer).cast(),
                size_of_val(&answer) as u32,
                &mut written,
                null_mut(),
            )
        };
        answered != 0 && answer.IncursSeekPenalty
    }

    fn volume(letter: u8) -> String {
        format!(r"\\.\{}:", letter as char)
    }

    fn root(letter: u8) -> PathBuf {
        PathBuf::from(format!("{}:\\", letter as char))
    }

    fn measure(&letter: &u8) -> Option<Volume> {
        let path = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        let mut label = [0u16; 261];
        let mut file_system = [0u16; 261];
        let (mut free, mut total) = (0, 0);
        // SAFETY: `path` is NUL-terminated, the lengths match the buffers, and null out-pointers are optional.
        let (kind, answered) = unsafe {
            // Without this an empty card reader opens an "insert a disk" dialog.
            SetThreadErrorMode(SEM_FAILCRITICALERRORS, null_mut());
            let kind = match GetDriveTypeW(path.as_ptr()) {
                DRIVE_FIXED => VolumeKind::Fixed,
                DRIVE_REMOVABLE => VolumeKind::Removable,
                DRIVE_REMOTE => VolumeKind::Network,
                DRIVE_CDROM => VolumeKind::Optical,
                _ => VolumeKind::Other,
            };
            let answered = GetVolumeInformationW(
                path.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                null_mut(),
                null_mut(),
                null_mut(),
                file_system.as_mut_ptr(),
                file_system.len() as u32,
            ) != 0
                && GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, null_mut()) != 0;
            (kind, answered)
        };
        // A mapped drive whose server is gone stays in the list; an empty reader does not.
        let file_system = text(&file_system);
        let is_locked = || File::open(volume(letter)).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        (answered || kind == VolumeKind::Network).then(|| Volume {
            is_faster_as_admin: file_system == "NTFS" && kind != VolumeKind::Network && is_locked(),
            root: root(letter),
            label: text(&label),
            file_system,
            total,
            free,
            kind,
        })
    }

    fn text(buffer: &[u16]) -> String {
        let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::ffi::{CString, OsString};
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use super::{Volume, VolumeKind, measure_all};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct Mount {
        device: String,
        /// The folder of the file system that is mounted.
        part: PathBuf,
        pub(super) root: PathBuf,
        file_system: String,
        pub(super) kind: VolumeKind,
    }

    pub fn volumes() -> Vec<Volume> {
        let table = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
        measure_all(parse_mounts(&table), measure, |mount| describe(mount, 0, 0))
    }

    /// One entry per device, at the mount point with the shortest path.
    pub(super) fn parse_mounts(table: &[u8]) -> Vec<Mount> {
        let mut mounts = parse_parts(table);
        let mut seen = std::collections::HashSet::new();
        mounts.retain(|mount| seen.insert(mount.device.clone()));
        mounts
    }

    pub fn mounted_parts() -> Vec<Volume> {
        let table = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
        measure_all(parse_parts(&table), measure, |mount| describe(mount, 0, 0))
    }

    /// Every mount that shows something no shorter path does.
    pub(super) fn parse_parts(table: &[u8]) -> Vec<Mount> {
        let mut mounts: Vec<Mount> = table.split(|&b| b == b'\n').filter_map(parse_mount).collect();
        mounts.sort_by_key(|mount| mount.root.as_os_str().len());
        let mut kept: Vec<Mount> = Vec::new();
        for mount in mounts {
            if !kept.iter().any(|other| other.device == mount.device && mount.part.starts_with(&other.part)) {
                kept.push(mount);
            }
        }
        kept
    }

    /// `ID PARENT MAJOR:MINOR ROOT MOUNT_POINT OPTIONS... - TYPE SOURCE SUPER_OPTIONS`, see proc(5).
    fn parse_mount(line: &[u8]) -> Option<Mount> {
        let mut fields = line.split(|&b| b == b' ');
        let device = String::from_utf8_lossy(fields.nth(2)?).into_owned();
        let part = PathBuf::from(OsString::from_vec(unescape(fields.next()?)));
        let root = PathBuf::from(OsString::from_vec(unescape(fields.next()?)));
        let mut fields = fields.skip_while(|field| *field != b"-").skip(1);
        let file_system = String::from_utf8_lossy(fields.next()?).into_owned();
        let source = fields.next()?;
        let kind = match file_system.as_str() {
            "nfs" | "nfs4" | "cifs" | "smb3" | "9p" | "ceph" | "glusterfs" | "fuse.sshfs" | "fuse.rclone" => VolumeKind::Network,
            "iso9660" | "udf" => VolumeKind::Optical,
            // Snap packages mount one read-only image each.
            "squashfs" => return None,
            _ if source.starts_with(b"/dev/") => block_device_kind(&device),
            "zfs" | "bcachefs" | "virtiofs" => VolumeKind::Fixed,
            _ if root == Path::new("/") => VolumeKind::Other,
            _ => return None,
        };
        Some(Mount { device, part, root, file_system, kind })
    }

    /// Spaces, tabs, newlines and backslashes appear as three octal digits.
    fn unescape(field: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(field.len());
        let mut rest = field;
        while let Some((&byte, tail)) = rest.split_first() {
            let code = tail.get(..3).filter(|_| byte == b'\\').and_then(|digits| std::str::from_utf8(digits).ok());
            if let Some(code) = code.and_then(|digits| u8::from_str_radix(digits, 8).ok()) {
                out.push(code);
                rest = &tail[3..];
            } else {
                out.push(byte);
                rest = tail;
            }
        }
        out
    }

    fn block_device_kind(device: &str) -> VolumeKind {
        let Ok(path) = std::fs::canonicalize(format!("/sys/dev/block/{device}")) else {
            return VolumeKind::Fixed;
        };
        let is_usb = path.components().any(|part| part.as_os_str().as_bytes().starts_with(b"usb"));
        // A partition's directory sits inside its disk's.
        let is_removable = path.ancestors().take(2).any(|dir| std::fs::read(dir.join("removable")).is_ok_and(|flag| flag.starts_with(b"1")));
        if is_usb || is_removable { VolumeKind::Removable } else { VolumeKind::Fixed }
    }

    fn measure(mount: &Mount) -> Option<Volume> {
        // Containers mount single files, such as /etc/hosts.
        if mount.root.is_file() {
            return None;
        }
        let path = CString::new(mount.root.as_os_str().as_bytes()).ok()?;
        let mut stat = MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path` is NUL-terminated and `stat` is only read after the call filled it.
        let stat = unsafe {
            if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
                return Some(describe(mount, 0, 0));
            }
            stat.assume_init()
        };
        (stat.f_blocks > 0).then(|| describe(mount, stat.f_blocks * stat.f_frsize, stat.f_bavail * stat.f_frsize))
    }

    fn describe(mount: &Mount, total: u64, free: u64) -> Volume {
        let label = mount.root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        Volume { root: mount.root.clone(), label, file_system: mount.file_system.clone(), total, free, kind: mount.kind, is_faster_as_admin: false }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{CStr, OsStr, c_char};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr::null_mut;

    use super::{Volume, VolumeKind};

    /// `MNT_REMOVABLE` in `<sys/mount.h>`, which the libc crate leaves out.
    const MNT_REMOVABLE: u32 = 0x200;

    /// `MNT_NOWAIT` returns the kernel's cached numbers, so a dead server cannot block the list.
    pub fn volumes() -> Vec<Volume> {
        // SAFETY: a null buffer asks only for the number of mounts.
        let count = unsafe { libc::getfsstat(null_mut(), 0, libc::MNT_NOWAIT) };
        let mut mounts: Vec<libc::statfs> = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        let bytes = mounts.capacity() * size_of::<libc::statfs>();
        // SAFETY: the kernel fills at most `bytes` bytes and returns how many records it wrote.
        unsafe {
            let filled = libc::getfsstat(mounts.as_mut_ptr(), bytes as libc::c_int, libc::MNT_NOWAIT);
            mounts.set_len(usize::try_from(filled).unwrap_or(0).min(mounts.capacity()));
        }
        mounts.iter().filter_map(describe).collect()
    }

    fn describe(mount: &libc::statfs) -> Option<Volume> {
        let has = |flag: u32| mount.f_flags & flag != 0;
        // The parts of the system disk under /System/Volumes are hidden this way, because `/` shows them.
        if has(libc::MNT_DONTBROWSE as u32) || mount.f_blocks == 0 {
            return None;
        }
        let root = PathBuf::from(OsStr::from_bytes(c_text(&mount.f_mntonname)));
        let file_system = String::from_utf8_lossy(c_text(&mount.f_fstypename)).into_owned();
        let kind = match file_system.as_str() {
            "cd9660" | "udf" => VolumeKind::Optical,
            _ if !has(libc::MNT_LOCAL as u32) => VolumeKind::Network,
            _ if has(MNT_REMOVABLE) => VolumeKind::Removable,
            _ => VolumeKind::Fixed,
        };
        let label = root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let block = u64::from(mount.f_bsize);
        Some(Volume { root, label, file_system, total: mount.f_blocks * block, free: mount.f_bavail * block, kind, is_faster_as_admin: false })
    }

    fn c_text(field: &[c_char]) -> &[u8] {
        // SAFETY: the kernel NUL-terminates every name in `statfs`.
        unsafe { CStr::from_ptr(field.as_ptr()) }.to_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_holding_this_test_is_listed() {
        let here = std::env::current_dir().unwrap();
        let found = volumes();
        let home = found.iter().filter(|v| here.starts_with(&v.root)).max_by_key(|v| v.root.as_os_str().len());
        let home = home.unwrap_or_else(|| panic!("no volume holds {here:?} in {found:#?}"));
        assert!(home.total > 0 && home.free <= home.total && !home.file_system.is_empty(), "{home:?}");
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_drive_that_never_answers_is_still_listed_in_time() {
        let started = std::time::Instant::now();
        let dead = |name: &&'static str| Volume {
            root: name.into(),
            label: String::new(),
            file_system: String::new(),
            total: 0,
            free: 0,
            kind: VolumeKind::Network,
            is_faster_as_admin: false,
        };
        let hang = |_: &&'static str| {
            std::thread::sleep(std::time::Duration::from_secs(30));
            None
        };
        assert_eq!(measure_all(vec!["one", "two"], hang, dead).len(), 2);
        assert!(started.elapsed().as_secs() < 3);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mount_table_keeps_disks_once_and_drops_pseudo_file_systems() {
        let table = br"22 1 8:1 / / rw shared:1 - ext4 /dev/sda1 rw
23 22 0:5 / /proc rw - proc proc rw
24 22 0:6 / /run rw - tmpfs tmpfs rw
25 22 7:3 / /snap/core/1 ro - squashfs /dev/loop3 ro
26 22 8:1 /home /srv/home rw - ext4 /dev/sda1 rw
27 22 0:50 / /mnt/my\040share rw - nfs4 server:/x rw";
        let roots: Vec<_> = platform::parse_mounts(table).into_iter().map(|m| (m.root, m.kind)).collect();
        assert_eq!(roots.len(), 2, "{roots:?}");
        assert_eq!(roots[0].0, PathBuf::from("/"));
        assert_eq!(roots[1], (PathBuf::from("/mnt/my share"), VolumeKind::Network));

        let btrfs = br"22 1 0:30 /root / rw shared:1 - btrfs /dev/sda3 rw
23 22 0:30 /home /home rw - btrfs /dev/sda3 rw
24 22 0:30 /home/me /srv/me rw - btrfs /dev/sda3 rw";
        let parts: Vec<_> = platform::parse_parts(btrfs).into_iter().map(|m| m.root).collect();
        assert_eq!(parts, [PathBuf::from("/"), PathBuf::from("/home")]);
        assert_eq!(platform::parse_mounts(btrfs).len(), 1);
    }
}
