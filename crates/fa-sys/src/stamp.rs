//! When a file last changed, in a form a program cannot set back.
#![cfg_attr(windows, allow(unsafe_code))]

use std::fs::File;
use std::io;
use std::path::Path;

/// What the file system says about a regular file without reading it. Two equal stamps of one path
/// mean the file was not written in between, as long as [`Stamp::exact`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    /// The modification time. Any program may set it to whatever it likes, and tools that keep
    /// times when they rewrite a file do. Ticks of the platform, only good for comparing.
    pub modified: i64,
    /// The time of the last change to the content or the metadata (`ctime` on Unix, `ChangeTime`
    /// on Windows). The system sets it by itself, also when the modification time is put back.
    pub changed: i64,
    /// False on a file system that keeps no change time, or only whole seconds of it: a rewrite
    /// may then leave the stamp as it was.
    pub exact: bool,
}

impl Stamp {
    /// The stamp of the regular file at `path`. `None` for anything else: a folder, a link, a file
    /// that is missing or cannot be asked about.
    pub fn of(path: &Path) -> Option<Self> {
        platform::stamp(path)
    }

    /// A time written as seconds and nanoseconds since 1970, in the ticks of `modified`.
    pub(crate) fn ticks(seconds: u32, nanos: u32) -> i64 {
        platform::ticks(i64::from(seconds), i64::from(nanos))
    }

    /// Git can compare only the whole seconds of a modification time, even on NTFS.
    /// Keep exact timestamps for the clean-copy fast path.
    pub(crate) fn same_git_time(&self, modified: i64) -> bool {
        self.modified.div_euclid(platform::SECOND) == modified.div_euclid(platform::SECOND)
    }

    /// Written or touched since, but with size and time that Git may still trust.
    pub fn hides_a_change_from(&self, before: &Self) -> bool {
        self != before && self.len == before.len && self.same_git_time(before.modified)
    }

    /// Make a hidden write visible to Git. The caller checks the parent folders.
    /// Check the final component and update the timestamp on the same handle.
    pub fn reveal_to_git(path: &Path) -> io::Result<()> {
        let (file, private) = platform::open_for_retime(path)?;
        if !private {
            return Err(io::Error::other("expected a regular file with exactly one link"));
        }
        let old = file.metadata()?.modified()?;
        let earlier =
            old.checked_sub(std::time::Duration::from_secs(2)).ok_or_else(|| io::Error::other("invalid file time"))?;
        file.set_modified(earlier)
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    pub(super) const SECOND: i64 = 1_000_000_000;

    pub(super) fn open_for_retime(path: &Path) -> io::Result<(File, bool)> {
        let file = File::options().write(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
        let meta = file.metadata()?;
        Ok((file, meta.is_file() && meta.nlink() == 1))
    }

    pub fn ticks(seconds: i64, nanos: i64) -> i64 {
        seconds * SECOND + nanos
    }

    pub fn stamp(path: &Path) -> Option<Stamp> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.is_file().then(|| Stamp {
            len: meta.len(),
            modified: meta.mtime().wrapping_mul(SECOND).wrapping_add(meta.mtime_nsec()),
            changed: meta.ctime().wrapping_mul(SECOND).wrapping_add(meta.ctime_nsec()),
            exact: meta.ctime_nsec() != 0,
        })
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::{c_char, c_void};
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileStandardInfo, GetFileInformationByHandleEx,
    };

    /// Ticks of 100 ns in one second.
    pub(super) const SECOND: i64 = 10_000_000;
    /// Seconds from 1601, where Windows starts to count, to 1970.
    const EPOCH: i64 = 11_644_473_600;

    pub fn ticks(seconds: i64, nanos: i64) -> i64 {
        (seconds + EPOCH) * SECOND + nanos / 100
    }

    // The Windows SDK's FILE_STAT_BASIC_INFORMATION (winnt.h). The windows-sys version we use
    // does not yet include GetFileInformationByName or its result types.
    #[repr(C)]
    #[derive(Default)]
    struct FileStatBasic {
        file_id: i64,
        creation_time: i64,
        last_access_time: i64,
        last_write_time: i64,
        change_time: i64,
        allocation_size: i64,
        end_of_file: i64,
        file_attributes: u32,
        reparse_tag: u32,
        number_of_links: u32,
        device_type: u32,
        device_characteristics: u32,
        reserved: u32,
        volume_serial_number: i64,
        file_id_128: [u8; 16],
    }
    const _: () = assert!(size_of::<FileStatBasic>() == 104);

    type Query = unsafe extern "system" fn(*const u16, i32, *mut c_void, u32) -> i32;

    // Optional on older Windows. Kernel32 is already loaded for the life of this process.
    fn query_by_name() -> Option<Query> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *const c_void;
        }
        static QUERY: OnceLock<Option<Query>> = OnceLock::new();
        // SAFETY: both names are nul-terminated, the module stays loaded, and Query has the ABI
        // and signature of GetFileInformationByName in WinBase.h.
        *QUERY.get_or_init(|| unsafe {
            let module = GetModuleHandleA(c"kernel32.dll".as_ptr());
            if module.is_null() {
                return None;
            }
            let address = GetProcAddress(module, c"GetFileInformationByName".as_ptr());
            (!address.is_null()).then(|| std::mem::transmute::<*const c_void, Query>(address))
        })
    }

    // One query per tracked file instead of opening a handle, querying twice and closing it.
    fn by_name(path: &Path) -> Option<Stamp> {
        const FILE_STAT_BASIC_BY_NAME_INFO: i32 = 3;
        // A sandbox may block this call for every path. Do not retry it for every file.
        static DISABLED: AtomicBool = AtomicBool::new(false);
        if DISABLED.load(Ordering::Relaxed) {
            return None;
        }
        let query = query_by_name()?;
        if path.as_os_str().as_encoded_bytes().contains(&0) {
            return None;
        }
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut info = FileStatBasic::default();
        let size = u32::try_from(size_of::<FileStatBasic>()).ok()?;
        // SAFETY: name is nul-terminated and lives through the call. The output buffer has
        // the size and layout requested by FileStatBasicByNameInfo.
        let known = unsafe { query(name.as_ptr(), FILE_STAT_BASIC_BY_NAME_INFO, (&raw mut info).cast(), size) != 0 };
        if !known {
            use std::io::ErrorKind::{PermissionDenied, Unsupported};
            if matches!(std::io::Error::last_os_error().kind(), PermissionDenied | Unsupported) {
                DISABLED.store(true, Ordering::Relaxed);
            }
            return None;
        }
        regular(info.file_attributes, info.end_of_file, info.last_write_time, info.change_time)
    }

    pub fn stamp(path: &Path) -> Option<Stamp> {
        by_name(path).or_else(|| by_handle(path))
    }

    pub(super) fn open_for_retime(path: &Path) -> io::Result<(File, bool)> {
        let file = File::options()
            .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let private = matches!(opened_stamp(&file), Some((_, 1)));
        Ok((file, private))
    }

    fn by_handle(path: &Path) -> Option<Stamp> {
        // Only the right to ask about the file: this opens a file another program has locked, and
        // the link itself instead of what it points to.
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()?;
        opened_stamp(&file).map(|(stamp, _)| stamp)
    }

    fn opened_stamp(file: &File) -> Option<(Stamp, u32)> {
        let handle = file.as_raw_handle();
        let mut basic = FILE_BASIC_INFO::default();
        let mut standard = FILE_STANDARD_INFO::default();
        let basic_size = u32::try_from(size_of::<FILE_BASIC_INFO>()).ok()?;
        let standard_size = u32::try_from(size_of::<FILE_STANDARD_INFO>()).ok()?;
        // SAFETY: the handle is open for the whole block, and each buffer is a live, writable
        // structure of the type its class asks for, passed with its own size.
        let known = unsafe {
            GetFileInformationByHandleEx(handle, FileBasicInfo, (&raw mut basic).cast(), basic_size) != 0
                && GetFileInformationByHandleEx(handle, FileStandardInfo, (&raw mut standard).cast(), standard_size)
                    != 0
        };
        if !known {
            return None;
        }
        let stamp = regular(basic.FileAttributes, standard.EndOfFile, basic.LastWriteTime, basic.ChangeTime)?;
        Some((stamp, standard.NumberOfLinks))
    }

    fn regular(attributes: u32, length: i64, modified: i64, changed: i64) -> Option<Stamp> {
        if attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return None;
        }
        Some(Stamp { len: u64::try_from(length).ok()?, modified, changed, exact: changed % SECOND != 0 })
    }

    #[test]
    fn stamps_match_the_open_file_including_long_names_and_a_locked_file() {
        let dir = tempfile::tempdir().unwrap();
        let long = dir.path().join("x".repeat(140)).join("y".repeat(140));
        std::fs::create_dir_all(&long).unwrap();
        for parent in [dir.path(), long.as_path()] {
            let path = parent.join("日本 é 🐈.txt");
            std::fs::write(&path, "abc").unwrap();
            let old = by_handle(&path).unwrap();
            assert_eq!(stamp(&path), Some(old));
            let _locked = std::fs::File::options().read(true).share_mode(0).open(&path).unwrap();
            assert_eq!(stamp(&path), Some(old));
            assert_eq!(stamp(&parent.join("日本 é 🐈.txt\0tail")), None);
        }
    }

    #[test]
    fn no_stamp_for_a_reparse_point() {
        assert_eq!(regular(FILE_ATTRIBUTE_REPARSE_POINT, 1, 2, 3), None);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("file");
        let link = dir.path().join("link");
        std::fs::write(&target, "test").unwrap();
        // Creating a file symlink needs developer mode or a special right.
        if std::os::windows::fs::symlink_file(&target, &link).is_ok() {
            assert_eq!(stamp(&link), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_rewrite_that_puts_the_time_back_still_changes_the_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "safe").unwrap();
        let before = Stamp::of(&file).unwrap();
        assert_eq!(Stamp::of(&file), Some(before), "reading the stamp must not change it");
        assert_eq!(fs::read(&file).unwrap(), b"safe");
        assert_eq!(Stamp::of(&file), Some(before), "reading the file must not change it");
        if !before.exact {
            return; // this file system cannot tell, and says so
        }
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&file, "oops").unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
        let after = Stamp::of(&file).unwrap();
        assert_eq!((after.len, after.modified), (before.len, before.modified));
        assert_ne!(after, before);
        assert!(after.hides_a_change_from(&before));
        fs::write(&file, "longer").unwrap();
        assert!(!Stamp::of(&file).unwrap().hides_a_change_from(&before), "git sees this one by itself");
    }

    #[test]
    fn git_can_miss_subsecond_edits_within_one_second() {
        let before = Stamp { len: 4, modified: Stamp::ticks(10, 125_000_000), changed: 1, exact: true };
        let within = Stamp { modified: Stamp::ticks(10, 999_999_900), ..before };
        let next = Stamp { modified: Stamp::ticks(11, 0), ..before };
        assert!(within.hides_a_change_from(&before));
        assert!(before.hides_a_change_from(&within));
        assert!(!before.hides_a_change_from(&before));
        assert!(!next.hides_a_change_from(&within));
        assert!(!Stamp { len: 5, ..within }.hides_a_change_from(&before));
    }

    #[test]
    fn only_a_regular_file_has_a_stamp() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Stamp::of(dir.path()), None);
        assert_eq!(Stamp::of(&dir.path().join("missing")), None);
    }
}
